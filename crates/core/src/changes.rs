//! A thread's changes as a unified diff, computed with git in its repo (sandboxd after each turn; the control
//! plane for repos exported from older sandboxes), and the safety rules for running git on such an export.
use std::path::Path;
use std::process::Command;

/// Where sandboxd records the commit a thread started from, inside the repo so exports carry it.
pub const BASE_REF: &str = "refs/threadrun/base";

/// The commit a thread started from, and whether that is exact: [`BASE_REF`] (or `base`, sandboxd's own record),
/// else, for threads from before it was recorded, the oldest entry of HEAD's reflog (the commit the sandbox
/// cloned: still right after the agent pushed, which moves origin/HEAD), else where HEAD branched from
/// origin/HEAD, else HEAD. `git` runs git in the repo and returns its output on success.
pub fn start_commit(git: impl Fn(&[&str]) -> Option<Vec<u8>>, base: Option<&str>) -> (String, bool) {
    let text = |b: Option<Vec<u8>>| String::from_utf8_lossy(&b.unwrap_or_default()).trim().to_string();
    let some = |s: String| Some(s).filter(|s| !s.is_empty());
    if let Some(b) = base.map(str::trim).filter(|b| !b.is_empty()) {
        return (b.to_string(), true);
    }
    if let Some(b) = some(text(git(&["rev-parse", "--verify", "-q", &format!("{BASE_REF}^{{commit}}")]))) {
        return (b, true);
    }
    let first = || text(git(&["reflog", "show", "--format=%H", "HEAD"])).lines().last().map(String::from);
    let base = first()
        .and_then(some)
        .or_else(|| some(text(git(&["merge-base", "HEAD", "refs/remotes/origin/HEAD"]))))
        .unwrap_or_else(|| "HEAD".into());
    (base, false)
}

/// Everything changed since the thread started (see [`start_commit`]): commits and uncommitted edits, plus new
/// files git doesn't ignore. At most `max` bytes, cut at a line. Empty without git.
pub fn git_diff(repo: &Path, base: Option<&str>, max: usize) -> Vec<u8> {
    if !repo.join(".git").exists() {
        return vec![];
    }
    // `git diff` exits with 1 when there are differences (`--no-index`).
    let git = |args: &[&str]| {
        Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["-c", "core.quotePath=false", "-c", "safe.directory=*", "-c", "core.fsmonitor=false"])
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .ok()
            .filter(|o| matches!(o.status.code(), Some(0 | 1)))
            .map(|o| o.stdout)
    };
    let (base, _) = start_commit(|a| git(a), base);
    let mut out = git(&["diff", "--no-color", "--no-ext-diff", "--no-textconv", "-M", &base, "--"]).unwrap_or_default();
    let new = git(&["ls-files", "--others", "--exclude-standard", "-z"]).unwrap_or_default();
    for path in String::from_utf8_lossy(&new).split('\0').filter(|p| !p.is_empty()) {
        if out.len() > max {
            break;
        }
        if std::fs::metadata(repo.join(path)).is_ok_and(|m| m.len() <= 512 * 1024) {
            let added =
                git(&["diff", "--no-color", "--no-ext-diff", "--no-textconv", "--no-index", "--", "/dev/null", path]);
            out.extend(added.unwrap_or_default());
        }
    }
    if out.len() > max {
        let cut = out[..max].iter().rposition(|b| *b == b'\n').map_or(max, |i| i + 1);
        out.truncate(cut);
    }
    out
}

/// Makes a repo copied out of a sandbox safe to run git on. Its `.git` is the agent's: a repo config can make git
/// run programs (`core.fsmonitor`, filter and diff drivers, hooks, pagers…), reach the network (lazy fetches) or
/// read other repos on this machine (alternates, `commondir`, links). Keeps only the objects, refs, index and
/// logs, with a fresh config that says how they're stored. `false`: there is no plain `.git` folder.
pub fn sanitize(repo: &Path) -> std::io::Result<bool> {
    let dir = repo.join(".git");
    if !std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
        return Ok(false);
    }
    // Links first, so nothing below writes or deletes through one.
    for entry in std::fs::read_dir(&dir)?.flatten() {
        if entry.file_type().is_ok_and(|t| t.is_symlink()) {
            std::fs::remove_file(entry.path())?;
        }
    }
    let old = std::fs::read_to_string(dir.join("config")).unwrap_or_default();
    let mut ext = String::new();
    for line in old.lines() {
        let line = line.trim().to_ascii_lowercase();
        let Some((k, v)) = line.split_once('=') else { continue };
        let (k, v) = (k.trim(), v.trim());
        if matches!(k, "objectformat" | "refstorage") && !v.is_empty() && v.chars().all(|c| c.is_ascii_alphanumeric()) {
            ext.push_str(&format!("\t{k} = {v}\n"));
        }
    }
    let mut config = format!("[core]\n\trepositoryformatversion = {}\n\tbare = false\n", u8::from(!ext.is_empty()));
    if !ext.is_empty() {
        config.push_str(&format!("[extensions]\n{ext}"));
    }
    for gone in ["config", "config.worktree", "commondir", "hooks", "info/attributes", "objects/info/alternates"] {
        let path = dir.join(gone);
        if std::fs::symlink_metadata(&path).is_ok() {
            std::fs::remove_file(&path).or_else(|_| std::fs::remove_dir_all(&path))?;
        }
    }
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dir.join("config"))
        .and_then(|mut f| std::io::Write::write_all(&mut f, config.as_bytes()))?;
    Ok(true)
}

/// Git for a repo copied out of a sandbox, after [`sanitize`]: ignores this machine's system and user config and
/// the caller's `GIT_*` environment, turns off everything that could run a program or reach the network, and
/// reads paths literally.
pub fn untrusted_git(repo: &Path) -> Command {
    let mut cmd = Command::new("git");
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            cmd.env_remove(key);
        }
    }
    cmd.arg("--git-dir")
        .arg(repo.join(".git"))
        .arg("--work-tree")
        .arg(repo)
        .args(["--no-pager", "--literal-pathspecs"])
        .args(["-c", "core.fsmonitor=false", "-c", "core.hooksPath=/dev/null", "-c", "core.pager=cat"])
        .args(["-c", "core.quotePath=false", "-c", "core.untrackedCache=false"])
        .args(["-c", "protocol.allow=never", "-c", "credential.helper=", "-c", "core.sshCommand=false"])
        .envs([
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_ATTR_NOSYSTEM", "1"),
            ("GIT_NO_LAZY_FETCH", "1"),
            ("GIT_TERMINAL_PROMPT", "0"),
        ]);
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A clone where the agent committed and pushed: without a recorded base the diff still starts at the clone.
    #[test]
    fn pushed_work_still_diffs_against_the_clone() {
        let root = std::env::temp_dir().join(format!("tr-core-diff-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (origin, repo) = (root.join("origin"), root.join("repo"));
        std::fs::create_dir_all(&origin).unwrap();
        let git = |dir: &Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        git(&origin, &["init", "-q", "-b", "main"]);
        std::fs::write(origin.join("a.txt"), "one\n").unwrap();
        git(&origin, &["add", "-A"]);
        git(&origin, &["commit", "-qm", "base"]);
        git(&origin, &["config", "receive.denyCurrentBranch", "ignore"]);
        git(&root, &["clone", "-q", origin.to_str().unwrap(), "repo"]);
        std::fs::write(repo.join("a.txt"), "two\n").unwrap();
        git(&repo, &["commit", "-qam", "agent"]);
        git(&repo, &["push", "-q", "origin", "HEAD:main"]);
        git(&repo, &["fetch", "-q", "origin"]);
        let diff = String::from_utf8(git_diff(&repo, None, 1 << 20)).unwrap();
        assert!(diff.contains("-one") && diff.contains("+two"), "{diff}");
        assert!(git_diff(&root.join("origin/nothing"), None, 100).is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    /// An exported repo whose config runs programs: after `sanitize`, git on it runs none of them, and a config
    /// that links to a file elsewhere on this machine is replaced, never written through.
    #[cfg(unix)]
    #[test]
    fn sanitized_exports_run_no_programs_and_keep_their_start() {
        let root = std::env::temp_dir().join(format!("tr-core-sanitize-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let run = |args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        run(&["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "one\n").unwrap();
        std::fs::write(repo.join(".gitattributes"), "* filter=evil diff=evil\n").unwrap();
        run(&["add", "-A"]);
        run(&["commit", "-qm", "base"]);
        let start = run(&["rev-parse", "HEAD"]);
        run(&["update-ref", BASE_REF, &start]);
        std::fs::write(repo.join("a.txt"), "two\n").unwrap();
        run(&["commit", "-qam", "agent"]);
        std::fs::write(repo.join("a.txt"), "three\n").unwrap();
        // What a hostile sandbox could leave behind.
        let marker = root.join("ran");
        let evil = format!("touch {}", marker.display());
        for (key, value) in [
            ("core.fsmonitor", evil.as_str()),
            ("filter.evil.clean", &evil),
            ("diff.evil.textconv", &evil),
            ("diff.external", &evil),
            ("core.pager", &evil),
        ] {
            run(&["config", key, value]);
        }
        std::fs::create_dir_all(repo.join(".git/hooks")).unwrap();
        let outside = root.join("bashrc");
        std::fs::write(&outside, "mine").unwrap();
        std::fs::rename(repo.join(".git/config"), root.join("config")).unwrap();
        std::os::unix::fs::symlink(root.join("config"), repo.join(".git/config")).unwrap();
        std::os::unix::fs::symlink(&outside, repo.join(".git/config.worktree")).unwrap();

        assert!(sanitize(&repo).unwrap());
        assert!(!sanitize(&root).unwrap(), "no .git");
        assert!(!repo.join(".git/hooks").exists());
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "mine", "links are removed, not followed");
        assert!(std::fs::read_to_string(root.join("config")).unwrap().contains("fsmonitor"));
        let git = |args: &[&str]| {
            let out = untrusted_git(&repo).args(args).output().unwrap();
            out.status.success().then_some(out.stdout)
        };
        assert_eq!(start_commit(git, None), (start.clone(), true), "the recorded start commit is exact");
        let diff = git(&["diff", "-p", &start]).unwrap();
        let names = git(&["diff", "--name-status", &start]).unwrap();
        assert!(String::from_utf8_lossy(&diff).contains("+three"));
        assert_eq!(String::from_utf8_lossy(&names), "M\ta.txt\n");
        git(&["status", "--porcelain"]).unwrap();
        assert!(!marker.exists(), "no program from the repo's config ran");
        let _ = std::fs::remove_dir_all(root);
    }
}
