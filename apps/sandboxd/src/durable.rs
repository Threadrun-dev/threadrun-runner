//! Durable turns: a turn cut off by a crash (the agent exiting, the sandbox or its host restarting) is resumed
//! from the last checkpoint instead of being lost.
//!
//! - **Checkpoints.** The workspace is snapshotted into a private git directory (`/work/.threadrun/checkpoints.git`,
//!   worktree `/work/repo`) at turn start, before each tool the agent asks permission for, and after each
//!   completed edit or command. The project's own `.git`, branches and index are never touched; `.gitignore`d files
//!   aren't captured.
//! - **Detection.** The event log is the journal: a request with no turn end after it (and no clear) was
//!   interrupted. Tool calls with a recorded result are done; the others were in flight.
//! - **Recovery.** If an edit, delete, move or command was in flight, the workspace goes back to the checkpoint
//!   taken after the last completed one, so a half-done change never stays. Then the agent is told what finished,
//!   what was cut off and undone, and continues. Completed calls never run again; an interrupted command is never
//!   rerun by Threadrun, because what it did outside the workspace (a push, an API call) can't be known or undone.
use std::path::{Path, PathBuf};
use threadrun_core::{Event, Id, Kind, Status};

/// The visible message of an automatic resume.
pub const RESUME_TEXT: &str = "Continue where you left off (resumed automatically after an interruption).";
/// Automatic resumes of one request before it waits for the user.
pub const MAX_RESUMES: usize = 2;

/// Tool kinds that change nothing: an interrupted one needs no undo.
const SAFE: [&str; 5] = ["read", "search", "fetch", "think", "switch_mode"];

pub fn mutating(kind: &str) -> bool {
    !SAFE.contains(&kind)
}

/// A turn that was cut off.
#[derive(Debug, PartialEq)]
pub struct Interrupted {
    /// The request the turn was working on (the user's, not an automatic resume's).
    pub request: String,
    /// Automatic resumes of it so far.
    pub attempts: usize,
    /// Tool calls that finished: `(title, kind, failed)`.
    pub done: Vec<(String, String, bool)>,
    /// Tool calls without a result: `(title, kind)`.
    pub in_flight: Vec<(String, String)>,
    /// `seq` of the last completed edit or command in the session (0: none): a checkpoint older than it would undo
    /// finished work, so it can't be restored.
    pub last_change: u64,
}

impl Interrupted {
    /// An edit or command may have been cut off half-way.
    pub fn dirty(&self) -> bool {
        self.in_flight.iter().any(|(_, k)| mutating(k))
    }
}

/// The interrupted turn at the end of `thread`'s log, if any. A turn that ended, was cancelled, or failed with an
/// error the agent reported (a wrong model, a quota) isn't interrupted; one cut off by the agent exiting, or with
/// no ending at all (the sandbox stopped), is.
pub fn interrupted(log: &[Event], thread: &Id) -> Option<Interrupted> {
    let events: Vec<&Event> = log.iter().filter(|e| e.thread == *thread && e.seq != 0).collect();
    let from = events.iter().rposition(|e| e.kind == Kind::Cleared).map_or(0, |i| i + 1);
    let events = &events[from..];
    let last_user = events.iter().rposition(|e| matches!(e.kind, Kind::User(_)))?;
    // The request: walk back over automatic resumes to the user's own message.
    let mut start = last_user;
    let mut attempts = 0;
    while let Kind::User(t) = &events[start].kind {
        if t != RESUME_TEXT {
            break;
        }
        attempts += 1;
        start = events[..start].iter().rposition(|e| matches!(e.kind, Kind::User(_)))?;
    }
    let Kind::User(request) = &events[start].kind else { return None };
    let tail = &events[last_user..];
    let ended = tail.iter().any(|e| matches!(e.kind, Kind::TurnEnd(_)));
    let crashed = tail.iter().any(|e| matches!(&e.kind, Kind::Error(m) if m == "agent exited"));
    let reported = tail.iter().any(|e| matches!(&e.kind, Kind::Error(m) if m != "agent exited"))
        && tail.iter().any(|e| matches!(e.kind, Kind::State(threadrun_core::State::Idle)));
    if ended || (reported && !crashed) {
        return None;
    }
    let mut calls: Vec<(String, String, String, Status, u64)> = vec![];
    let mut kinds: std::collections::HashMap<&str, &str> = Default::default();
    let mut last_change = 0;
    for e in events.iter() {
        if let Kind::Tool { call, kind, status, .. } = &e.kind {
            if !kind.is_empty() {
                kinds.insert(call, kind);
            }
            if matches!(status, Status::Done | Status::Failed)
                && mutating(kinds.get(call.as_str()).copied().unwrap_or(""))
            {
                last_change = e.seq;
            }
        }
    }
    for e in &events[start..] {
        if let Kind::Tool { call, title, kind, status, .. } = &e.kind {
            match calls.iter_mut().find(|c| c.0 == *call) {
                Some(c) => {
                    if !title.is_empty() {
                        c.1.clone_from(title);
                    }
                    if !kind.is_empty() {
                        c.2.clone_from(kind);
                    }
                    (c.3, c.4) = (*status, e.seq);
                }
                None => calls.push((call.clone(), title.clone(), kind.clone(), *status, e.seq)),
            }
        }
    }
    let finished = |s: &Status| matches!(s, Status::Done | Status::Failed);
    Some(Interrupted {
        request: request.clone(),
        attempts,
        done: calls
            .iter()
            .filter(|c| finished(&c.3))
            .map(|c| (c.1.clone(), c.2.clone(), c.3 == Status::Failed))
            .collect(),
        in_flight: calls.iter().filter(|c| !finished(&c.3)).map(|c| (c.1.clone(), c.2.clone())).collect(),
        last_change,
    })
}

/// What the agent is told when its turn resumes. `restored`: the workspace went back to the last checkpoint.
pub fn note(i: &Interrupted, restored: Option<bool>) -> String {
    let mut out = String::from(
        "[Threadrun: your previous turn was interrupted (the agent or its sandbox stopped) and is resuming now. \
         Don't start over: continue the task from where it stopped.]\n\n## The task\n",
    );
    out.push_str(i.request.trim());
    out.push('\n');
    if !i.done.is_empty() {
        out.push_str("\n## Already done (don't repeat these)\n");
        let skip = i.done.len().saturating_sub(30);
        for (title, kind, failed) in &i.done[skip..] {
            let kind = if kind.is_empty() { "tool" } else { kind };
            out.push_str(&format!("- {kind}: {title}{}\n", if *failed { " (failed)" } else { "" }));
        }
    }
    if !i.in_flight.is_empty() {
        out.push_str("\n## Cut off before it finished\n");
        for (title, kind) in &i.in_flight {
            let kind = if kind.is_empty() { "tool" } else { kind };
            out.push_str(&format!("- {kind}: {title}\n"));
        }
        out.push_str(match restored {
            Some(true) => {
                "\nThe workspace files were restored to their state before these calls, so none of their changes \
                 to files remain. Git history (commits, branches) and anything outside the workspace were not \
                 rolled back.\n"
            }
            Some(false) => {
                "\nThe workspace could not be restored to a checkpoint: check the files these calls touched before \
                 you continue.\n"
            }
            None => "",
        });
        if i.in_flight.iter().any(|(_, k)| k == "execute" || k.is_empty()) {
            out.push_str(
                "\nA command may have run partly or fully before it was cut off. Anything it did outside the \
                 workspace (a git push, a pull request, an API call, a deployment) may already have happened: check \
                 for it (for example `git log`, `git ls-remote`, `gh pr list`) before you run it again.\n",
            );
        }
    }
    out
}

/// The private git directory that holds checkpoints of `<work>/repo`.
pub struct Checkpoints {
    git_dir: PathBuf,
    repo: PathBuf,
    state: PathBuf,
}

/// Directories never checkpointed: version control and rebuildable dependencies.
const EXCLUDE: &str = "/.git/\nnode_modules/\ntarget/\n.venv/\n__pycache__/\n.next/\n.turbo/\n";

impl Checkpoints {
    pub fn new(work: &Path) -> Self {
        let dir = work.join(".threadrun");
        Checkpoints { git_dir: dir.join("checkpoints.git"), repo: work.join("repo"), state: dir.join("checkpoint") }
    }

    fn git(&self, args: &[&str]) -> std::io::Result<std::process::Output> {
        std::process::Command::new("git")
            .args(args)
            .env("GIT_DIR", &self.git_dir)
            .env("GIT_WORK_TREE", &self.repo)
            .env("GIT_INDEX_FILE", self.git_dir.join("index"))
            .env("GIT_AUTHOR_NAME", "threadrun")
            .env("GIT_AUTHOR_EMAIL", "checkpoint@threadrun")
            .env("GIT_COMMITTER_NAME", "threadrun")
            .env("GIT_COMMITTER_EMAIL", "checkpoint@threadrun")
            .env_remove("GIT_CONFIG_GLOBAL")
            .current_dir(&self.repo)
            .output()
    }

    fn ok(&self, args: &[&str]) -> Option<String> {
        let out = self.git(args).ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// Snapshots the workspace; `seq` is the last logged event it follows. Returns the checkpoint's id.
    pub fn take(&self, seq: u64) -> Option<String> {
        if !self.repo.is_dir() {
            return None;
        }
        if !self.git_dir.join("HEAD").exists() {
            let dir = self.git_dir.to_string_lossy().into_owned();
            let out = std::process::Command::new("git").args(["init", "-q", "--bare", &dir]).output().ok()?;
            if !out.status.success() {
                return None;
            }
            std::fs::create_dir_all(self.git_dir.join("info")).ok()?;
            std::fs::write(self.git_dir.join("info/exclude"), EXCLUDE).ok()?;
        }
        self.ok(&["add", "-A", "--ignore-errors", "."])?;
        let tree = self.ok(&["write-tree"])?;
        let commit = self.ok(&["commit-tree", &tree, "-m", &format!("checkpoint after event {seq}")])?;
        self.ok(&["update-ref", "refs/threadrun/last", &commit])?;
        let tmp = self.state.with_extension("tmp");
        std::fs::write(&tmp, format!("{commit} {seq}")).ok()?;
        std::fs::File::open(&tmp).and_then(|f| f.sync_all()).ok()?;
        std::fs::rename(&tmp, &self.state).ok()?;
        Some(commit)
    }

    /// The latest checkpoint and the event it follows.
    pub fn last(&self) -> Option<(String, u64)> {
        let s = std::fs::read_to_string(&self.state).ok()?;
        let (id, seq) = s.trim().split_once(' ')?;
        Some((id.to_string(), seq.parse().ok()?))
    }

    /// Puts the workspace back to checkpoint `id`: changed and deleted files come back, files added since are
    /// removed. Ignored files and the project's `.git` stay as they are.
    pub fn restore(&self, id: &str) -> bool {
        self.ok(&["read-tree", id]).is_some()
            && self.ok(&["checkout-index", "-a", "-f"]).is_some()
            && self.ok(&["clean", "-fdq"]).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use threadrun_core::State;

    fn log(kinds: Vec<Kind>) -> (Id, Vec<Event>) {
        let t = Id::new("t1").unwrap();
        let events = kinds.into_iter().enumerate().map(|(i, kind)| Event {
            thread: t.clone(),
            seq: i as u64 + 1,
            at_ms: 0,
            kind,
        });
        (t.clone(), events.collect())
    }

    fn tool(call: &str, kind: &str, status: Status) -> Kind {
        Kind::Tool {
            call: call.into(),
            title: format!("{kind} {call}"),
            kind: kind.into(),
            status,
            input: None,
            output: None,
            parent: None,
        }
    }

    #[test]
    fn finds_turns_cut_off_by_a_crash_and_what_was_in_flight() {
        let (t, l) = log(vec![
            Kind::User("first".into()),
            Kind::TurnEnd("end_turn".into()),
            Kind::User("add tests".into()),
            Kind::State(State::Running),
            tool("a", "read", Status::Running),
            tool("a", "read", Status::Done),
            tool("b", "edit", Status::Done),
            tool("c", "execute", Status::Running),
        ]);
        let i = interrupted(&l, &t).unwrap();
        assert_eq!(i.request, "add tests");
        assert_eq!((i.attempts, i.done.len(), i.last_change), (0, 2, 7));
        assert_eq!(i.in_flight, [("execute c".to_string(), "execute".to_string())]);
        assert!(i.dirty());
        let n = note(&i, Some(true));
        assert!(n.contains("add tests") && n.contains("edit: edit b") && n.contains("were restored"));
        assert!(n.contains("git ls-remote"), "commands are flagged as possibly done");
    }

    #[test]
    fn ended_cancelled_and_reported_failures_are_not_interrupted() {
        let ended = log(vec![Kind::User("x".into()), Kind::TurnEnd("cancelled".into())]);
        assert_eq!(interrupted(&ended.1, &ended.0), None);
        let quota = log(vec![Kind::User("x".into()), Kind::Error("free usage limit".into()), Kind::State(State::Idle)]);
        assert_eq!(interrupted(&quota.1, &quota.0), None, "the agent said why: the user decides");
        let cleared = log(vec![Kind::User("x".into()), Kind::Cleared]);
        assert_eq!(interrupted(&cleared.1, &cleared.0), None);
        let exited = log(vec![
            Kind::User("x".into()),
            Kind::Error("agent exited".into()),
            Kind::State(State::Idle),
            Kind::State(State::Failed),
        ]);
        assert!(interrupted(&exited.1, &exited.0).is_some(), "the agent exiting is a crash");
    }

    #[test]
    fn automatic_resumes_count_against_the_users_request() {
        let (t, l) = log(vec![
            Kind::User("deploy docs".into()),
            tool("a", "read", Status::Done),
            Kind::Error("agent exited".into()),
            Kind::User(RESUME_TEXT.into()),
            tool("b", "search", Status::Running),
        ]);
        let i = interrupted(&l, &t).unwrap();
        assert_eq!((i.request.as_str(), i.attempts), ("deploy docs", 1));
        assert!(!i.dirty(), "only a search was in flight: nothing to undo");
    }

    #[test]
    fn checkpoints_restore_the_workspace_and_leave_dot_git_alone() {
        let work = std::env::temp_dir().join(format!("tr-ckpt-{}", rand_suffix()));
        let repo = work.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(work.join(".threadrun")).unwrap();
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(repo.join(".gitignore"), "build/\n").unwrap();
        std::fs::write(repo.join("a.txt"), "one\n").unwrap();
        std::fs::create_dir_all(repo.join("build")).unwrap();
        std::fs::write(repo.join("build/out"), "cache\n").unwrap();
        let ck = Checkpoints::new(&work);
        let id = ck.take(7).expect("checkpoint");
        assert_eq!(ck.last(), Some((id.clone(), 7)));
        // A half-done edit: one file changed, one deleted, one added; the project's own .git changes too.
        std::fs::write(repo.join("a.txt"), "half\n").unwrap();
        std::fs::remove_file(repo.join(".gitignore")).unwrap();
        std::fs::write(repo.join("new.txt"), "partial\n").unwrap();
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/other\n").unwrap();
        assert!(ck.restore(&id));
        assert_eq!(std::fs::read_to_string(repo.join("a.txt")).unwrap(), "one\n");
        assert!(repo.join(".gitignore").exists() && !repo.join("new.txt").exists());
        assert_eq!(std::fs::read_to_string(repo.join("build/out")).unwrap(), "cache\n", "ignored files stay");
        assert_eq!(std::fs::read_to_string(repo.join(".git/HEAD")).unwrap(), "ref: refs/heads/other\n");
        let _ = std::fs::remove_dir_all(&work);
    }

    fn rand_suffix() -> u64 {
        std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_nanos() as u64)
    }
}
