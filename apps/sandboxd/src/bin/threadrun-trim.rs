//! Shortens noisy command output for the agent, to save model tokens. sandboxd links this binary under the names of
//! noisy commands (`ls`, `cargo`, `npm`…) in a directory only the agent's PATH has. It runs the real command and
//! filters its output line by line, only when that output goes straight back to the agent's tool: in a pipe,
//! `$(…)`, a redirect or a program that captures it, the output stays exactly as the command printed it. Errors
//! are never hidden, and the full output is kept in a file the note points to. `THREADRUN_RAW=1` turns it off.
//!
//! Commands with no filter of their own still get a `Filter::Budget` when their output is long and text-like
//! (`git status`, `rg`, `find`, `gh`, `docker`, `make`…): the first and last lines are kept, error lines are kept,
//! and the rest is replaced by a count. Patch-producing output (`git diff`, `git show`) is never budgeted.
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

/// Full outputs of shortened runs (the newest few), and totals for the thread's Activity log.
const OUT: &str = "/tmp/threadrun/out";
const STATS: &str = "/tmp/threadrun/trim.log";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Filter {
    /// `ls -l`: mode, size and name; no link count, owner, group or date.
    Long,
    /// cargo build/test…: no per-crate progress, no passing tests.
    Cargo,
    /// npm/pnpm/yarn/bun install: no deprecation warnings, progress or funding notes.
    Install,
    /// pip and uv installs: no per-package download lines.
    Pip,
    /// pytest -v: no passing tests.
    Pytest,
    /// go test -v and go build: no RUN/PASS lines, no downloads.
    Go,
    /// No filter of its own: keep the head and tail, and every error line, when the output is long.
    Budget,
}

/// Commands whose long text output is worth a generic budget. Patch producers are left whole: a later command may
/// consume the exact bytes.
fn wants_budget(cmd: &str, args: &[String]) -> bool {
    let sub = args.iter().find(|a| !a.starts_with(['-', '+'])).map(String::as_str).unwrap_or("");
    let patch = args.iter().any(|a| a == "-p" || a == "--patch" || a.starts_with("--patch="));
    match cmd {
        "git" => matches!(sub, "status" | "log" | "branch" | "remote" | "stash") && !patch,
        "rg" | "grep" | "find" | "tree" | "gh" | "docker" | "make" | "cmake" | "mvn" | "gradle" | "dotnet"
        | "bundle" | "composer" | "curl" | "wget" => true,
        _ => false,
    }
}

fn choose(cmd: &str, args: &[String]) -> Option<Filter> {
    let sub = args.iter().find(|a| !a.starts_with(['-', '+'])).map(String::as_str).unwrap_or("");
    Some(match cmd {
        "ls" if args.iter().any(|a| a.starts_with('-') && !a.starts_with("--") && a.contains('l')) => Filter::Long,
        "cargo"
            if matches!(
                sub,
                "build"
                    | "b"
                    | "check"
                    | "c"
                    | "test"
                    | "t"
                    | "clippy"
                    | "run"
                    | "r"
                    | "doc"
                    | "bench"
                    | "install"
                    | "nextest"
            ) =>
        {
            Filter::Cargo
        }
        "npm" | "pnpm" | "yarn" | "bun" if matches!(sub, "install" | "i" | "ci" | "add" | "update" | "up" | "") => {
            Filter::Install
        }
        "pip" | "pip3" if sub == "install" => Filter::Pip,
        "uv" if matches!(sub, "pip" | "add" | "sync" | "tool") => Filter::Pip,
        "pytest" => Filter::Pytest,
        "go" if matches!(sub, "test" | "build" | "get" | "install" | "mod" | "run" | "vet") => Filter::Go,
        _ => return None,
    })
}

/// What a line becomes: `None` drops it. `hidden` counts the routine lines dropped.
fn line(f: Filter, raw: &str, hidden: &mut usize) -> Option<String> {
    // Progress bars redraw with \r: only the final state matters. Colours are noise.
    let text = strip_ansi(raw.rsplit('\r').next().unwrap_or(raw));
    let t = text.trim();
    let starts = |prefixes: &[&str]| prefixes.iter().any(|p| t.starts_with(p));
    let routine = match f {
        Filter::Long => return long(&text),
        Filter::Cargo => {
            starts(&[
                "Compiling ",
                "Checking ",
                "Downloaded ",
                "Downloading ",
                "Fresh ",
                "Locking ",
                "Adding ",
                "Updating ",
                "Blocking waiting",
                "Documenting ",
                "Packaging ",
                "Unpacking ",
            ]) || (t.starts_with("test ") && t.ends_with(" ... ok"))
                || t == "running 0 tests"
                || t.starts_with("test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured")
        }
        Filter::Install => {
            let l = t.to_lowercase();
            l.contains("warn deprecated")
                || l.starts_with("npm notice")
                || l.contains("packages are looking for funding")
                || l.starts_with("run `npm fund`")
                || starts(&["Progress: resolved", "Downloading "])
        }
        Filter::Pip => starts(&[
            "Collecting ",
            "Downloading ",
            "Using cached ",
            "Requirement already satisfied",
            "Obtaining ",
            "Preparing metadata",
            "Building wheel",
            "Created wheel",
            "Stored in directory",
            "Installing build dependencies",
            "Getting requirements",
            "+ ",
            "━",
        ]),
        Filter::Pytest => t.contains("::") && t.contains(" PASSED"),
        Filter::Go => starts(&[
            "=== RUN",
            "=== PAUSE",
            "=== CONT",
            "=== NAME",
            "--- PASS:",
            "go: downloading",
            "go: finding",
            "go: extracting",
        ]),
        // The budget drops nothing by line shape; `pump` handles it separately.
        Filter::Budget => false,
    };
    if routine {
        *hidden += 1;
        return None;
    }
    Some(text)
}

/// `-rw-r--r-- 1 agent agent 1234 Nov 11 23:05 Cargo.toml` → `-rw-r--r-- 1.2K Cargo.toml`, without `total`, `.`
/// and `..`. Lines in any other shape (headers, device files, other time styles) stay as they are.
fn long(text: &str) -> Option<String> {
    let t = text.trim_end();
    if t.strip_prefix("total ").is_some_and(|n| !n.is_empty() && !n.contains(' ')) {
        return None;
    }
    let mut fields = vec![];
    let mut rest = t;
    for _ in 0..8 {
        let s = rest.trim_start();
        let end = s.find(char::is_whitespace).unwrap_or(s.len());
        fields.push(&s[..end]);
        rest = &s[end..];
    }
    let name = rest.strip_prefix(' ').unwrap_or(rest);
    let [mode, _links, _owner, _group, size, month, day, time] = fields[..] else { return Some(text.into()) };
    let typed = mode.len() >= 10 && mode.starts_with(['-', 'd', 'l', 'p', 's']);
    let date = month.len() == 3
        && month.chars().all(|c| c.is_ascii_alphabetic())
        && day.parse::<u8>().is_ok()
        && (time.contains(':') || time.parse::<u16>().is_ok());
    if !typed || !date || name.is_empty() {
        return Some(text.into());
    }
    if name == "." || name == ".." {
        return None;
    }
    Some(format!("{mode} {} {name}", human(size)))
}

fn human(size: &str) -> String {
    let Ok(n) = size.parse::<f64>() else { return size.into() };
    let units = ["", "K", "M", "G", "T"];
    let (mut v, mut u) = (n, 0);
    while v >= 1024.0 && u < units.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    match u {
        0 => size.into(),
        _ if v < 10.0 => format!("{v:.1}{}", units[u]),
        _ => format!("{v:.0}{}", units[u]),
    }
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            out.push(c);
        } else if chars.next() == Some('[') {
            for c in chars.by_ref() {
                if ('@'..='~').contains(&c) {
                    break;
                }
            }
        }
    }
    out
}

/// Whether our stdout goes straight to the harness's tool, possibly through shells that pass it on. Walks up from
/// our parent to the harness (the process whose parent is sandboxd, `root`): the first ancestor that writes
/// somewhere else is the one reading us, and it must be the harness. A shell capturing `$(…)`, a pipeline's shell,
/// or a script capturing a subprocess each write somewhere other than the harness.
fn direct(root: u32) -> bool {
    let fd1 = |pid: &str| std::fs::read_link(format!("/proc/{pid}/fd/1")).ok();
    let ppid = |pid: u32| -> Option<u32> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()
    };
    // Harnesses read tools through a pipe or a terminal. Anything else is a redirect, which a shell may apply to
    // itself before starting the command, so the walk below wouldn't see it.
    let stream = |f: &PathBuf| f.to_str().is_some_and(|f| f.starts_with("pipe:") || f.starts_with("/dev/pts/"));
    let Some(mine) = fd1("self").filter(stream) else {
        return false;
    };
    let mut chain = vec![];
    let mut pid = std::process::id();
    loop {
        let Some(parent) = ppid(pid) else { return false };
        if parent == root {
            break;
        }
        if parent <= 1 {
            return false;
        }
        chain.push(parent);
        pid = parent;
    }
    let Some(harness) = chain.last().and_then(|p| fd1(&p.to_string())) else { return false };
    chain.iter().find_map(|p| fd1(&p.to_string()).filter(|f| *f != mine)).is_some_and(|reader| reader == harness)
}

/// The real command: the first match on PATH that isn't a shim.
fn real(cmd: &str) -> Option<PathBuf> {
    let me = std::env::current_exe().ok()?.canonicalize().ok()?;
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|d| d.join(cmd))
        .find(|p| p.is_file() && p.canonicalize().is_ok_and(|p| p != me))
}

fn main() -> ExitCode {
    let mut argv = std::env::args();
    let arg0 = argv.next().unwrap_or_default();
    let cmd = Path::new(&arg0).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let args: Vec<String> = argv.collect();
    let Some(bin) = real(&cmd) else {
        eprintln!("{cmd}: command not found");
        return ExitCode::from(127);
    };
    let raw = std::env::var_os("THREADRUN_RAW").is_some_and(|v| !v.is_empty());
    let root = std::env::var("THREADRUN_TRIM").ok().and_then(|r| r.parse().ok());
    let filter = if raw || !root.is_some_and(direct) {
        None
    } else {
        choose(&cmd, &args).or_else(|| wants_budget(&cmd, &args).then_some(Filter::Budget))
    };
    let Some(filter) = filter else { return passthrough(&bin, &cmd, &args) };
    let mut child = match Command::new(&bin).args(&args).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{cmd}: {e}");
            return ExitCode::from(126);
        }
    };
    let _ = std::fs::create_dir_all(OUT);
    let full = Path::new(OUT).join(format!("{cmd}-{}.log", std::process::id()));
    let copy = std::fs::File::create(&full).ok().map(|f| std::sync::Arc::new(std::sync::Mutex::new(f)));
    let (out, err) = (child.stdout.take().expect("piped"), child.stderr.take().expect("piped"));
    let copy2 = copy.clone();
    let errs = std::thread::spawn(move || pump(filter, err, std::io::stderr(), copy2));
    let (mut hidden, mut bytes) = pump(filter, out, std::io::stdout(), copy);
    let (h, b) = errs.join().unwrap_or_default();
    (hidden, bytes) = (hidden + h, (bytes.0 + b.0, bytes.1 + b.1));
    let status = child.wait();
    if hidden > 0 {
        let note =
            format!("[threadrun: shortened the output ({hidden} lines left out); full output in {}]\n", full.display());
        bytes.1 += note.len();
        let _ = std::io::stdout().write_all(note.as_bytes());
        prune();
    } else {
        let _ = std::fs::remove_file(&full);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().append(true).create(true).open(STATS) {
        let _ = writeln!(f, "{cmd} {} {}", bytes.0, bytes.1);
    }
    status.map_or(ExitCode::FAILURE, exit_code)
}

type Copy = Option<std::sync::Arc<std::sync::Mutex<std::fs::File>>>;

/// Copies `input` to `output` through the filter, and all of it to `copy`; returns (hidden lines, (bytes in, out)).
fn pump(filter: Filter, input: impl Read, mut output: impl Write, copy: Copy) -> (usize, (usize, usize)) {
    if filter == Filter::Budget {
        return budget(input, output, copy);
    }
    let (mut hidden, mut bytes, mut blank) = (0, (0, 0), false);
    let mut reader = BufReader::new(input);
    let mut buf = vec![];
    while reader.read_until(b'\n', &mut buf).is_ok_and(|n| n > 0) {
        bytes.0 += buf.len();
        if let Some(f) = &copy {
            let _ = f.lock().unwrap_or_else(|e| e.into_inner()).write_all(&buf);
        }
        let raw = String::from_utf8_lossy(&buf);
        let ended = raw.ends_with('\n');
        if let Some(text) = line(filter, raw.trim_end_matches(['\n', '\r']), &mut hidden) {
            // Dropped lines leave runs of blank lines behind.
            let is_blank = text.trim().is_empty();
            if !(is_blank && blank) {
                let out = if ended { format!("{text}\n") } else { text };
                bytes.1 += out.len();
                let _ = output.write_all(out.as_bytes()).and_then(|_| output.flush());
            }
            blank = is_blank;
        }
        buf.clear();
    }
    (hidden, bytes)
}

/// Lines kept from the start and the end of a long output.
const HEAD: usize = 80;
const TAIL: usize = 80;
/// Error lines kept from the middle, so a failure is never hidden by the budget.
const MAX_ERRORS: usize = 40;

/// A line that must survive the budget: anything a reader would call a failure or a verdict.
fn is_error(text: &str) -> bool {
    let l = text.to_lowercase();
    ["error", "failed", "panic", "fatal", "test result:"].iter().any(|m| l.contains(m))
}

/// The generic budget: head, error lines and tail; the rest is one count. The full output stays in the file the
/// caller names, so the agent can read what it needs deliberately.
fn budget(input: impl Read, mut output: impl Write, copy: Copy) -> (usize, (usize, usize)) {
    let (mut lines, mut kept_out, mut bytes) = (0usize, 0usize, (0usize, 0usize));
    let mut tail: VecDeque<String> = VecDeque::new();
    let mut errors: Vec<(usize, String)> = vec![];
    let mut reader = BufReader::new(input);
    let mut buf = vec![];
    let mut emit = |text: &str, bytes: &mut (usize, usize), kept_out: &mut usize| {
        let out = format!("{text}\n");
        bytes.1 += out.len();
        *kept_out += 1;
        let _ = output.write_all(out.as_bytes()).and_then(|_| output.flush());
    };
    while reader.read_until(b'\n', &mut buf).is_ok_and(|n| n > 0) {
        bytes.0 += buf.len();
        if let Some(f) = &copy {
            let _ = f.lock().unwrap_or_else(|e| e.into_inner()).write_all(&buf);
        }
        let text = strip_ansi(String::from_utf8_lossy(&buf).trim_end_matches(['\n', '\r']));
        lines += 1;
        if lines <= HEAD {
            emit(&text, &mut bytes, &mut kept_out);
        } else {
            if errors.len() < MAX_ERRORS && is_error(&text) {
                errors.push((lines, text.clone()));
            }
            tail.push_back(text);
            if tail.len() > TAIL {
                tail.pop_front();
            }
        }
        buf.clear();
    }
    // Error lines that are also in the tail are printed once, as part of the tail.
    let in_tail = lines.saturating_sub(tail.len());
    let errors: Vec<&String> = errors.iter().filter(|(n, _)| *n <= in_tail).map(|(_, t)| t).collect();
    let hidden = lines.saturating_sub(HEAD + tail.len() + errors.len());
    if hidden > 0 {
        emit(&format!("[threadrun: left out {hidden} lines]"), &mut bytes, &mut kept_out);
        for text in &errors {
            emit(text, &mut bytes, &mut kept_out);
        }
        for text in &tail {
            emit(text, &mut bytes, &mut kept_out);
        }
        prune();
    } else {
        // Short enough: no budget after all. Anything held back goes out as it was.
        for text in &tail {
            emit(text, &mut bytes, &mut kept_out);
        }
    }
    (hidden, bytes)
}

/// Keeps the 20 newest full outputs: /tmp is small.
fn prune() {
    let Ok(dir) = std::fs::read_dir(OUT) else { return };
    let mut files: Vec<_> =
        dir.flatten().filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path()))).collect();
    files.sort();
    for (_, path) in files.iter().rev().skip(20) {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(unix)]
fn passthrough(bin: &Path, cmd: &str, args: &[String]) -> ExitCode {
    use std::os::unix::process::CommandExt;
    let e = Command::new(bin).arg0(cmd).args(args).exec();
    eprintln!("{cmd}: {e}");
    ExitCode::from(126)
}

#[cfg(not(unix))]
fn passthrough(bin: &Path, _cmd: &str, args: &[String]) -> ExitCode {
    Command::new(bin).args(args).status().map_or(ExitCode::from(126), exit_code)
}

fn exit_code(s: std::process::ExitStatus) -> ExitCode {
    #[cfg(unix)]
    if let Some(sig) = std::os::unix::process::ExitStatusExt::signal(&s) {
        return ExitCode::from(128u8.saturating_add(sig as u8));
    }
    ExitCode::from(s.code().unwrap_or(1) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(f: Filter, text: &str) -> (String, usize) {
        let mut out = vec![];
        let (hidden, _) = pump(f, text.as_bytes(), &mut out, None);
        (String::from_utf8(out).unwrap(), hidden)
    }

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn chooses_only_noisy_invocations() {
        assert_eq!(choose("ls", &args(&["-la", "src"])), Some(Filter::Long));
        assert_eq!(choose("ls", &args(&["src"])), None);
        assert_eq!(choose("ls", &args(&["--color=never"])), None);
        assert_eq!(choose("cargo", &args(&["+nightly", "test", "--workspace"])), Some(Filter::Cargo));
        assert_eq!(choose("cargo", &args(&["fmt"])), None);
        assert_eq!(choose("npm", &args(&["ci"])), Some(Filter::Install));
        assert_eq!(choose("npm", &args(&["test"])), None);
        assert_eq!(choose("go", &args(&["test", "-v", "./..."])), Some(Filter::Go));
    }

    #[test]
    fn a_generic_budget_keeps_head_errors_and_tail() {
        let head: String = (0..200).map(|i| format!("line {i}\n")).collect();
        let tail: String = (0..200).map(|i| format!("tail {i}\n")).collect();
        let text = format!("{head}error: boom\n{tail}");
        let mut out = vec![];
        let (hidden, _) = budget(text.as_bytes(), &mut out, None);
        let out = String::from_utf8(out).unwrap();
        assert!(hidden > 0, "the middle is left out");
        assert!(out.contains("left out"), "{out}");
        assert!(out.contains("error: boom"), "an error line survives");
        assert!(out.starts_with("line 0\n"));
        assert!(out.contains("tail 199"));
        assert!(!out.contains("line 150"), "the middle is dropped");
    }

    #[test]
    fn a_short_output_is_untouched_by_the_budget() {
        let mut out = vec![];
        let (hidden, _) = budget(&b"a\nb\nc\n"[..], &mut out, None);
        assert_eq!(hidden, 0);
        assert_eq!(out, b"a\nb\nc\n");
    }

    #[test]
    fn patch_producers_are_not_budgeted() {
        assert!(!wants_budget("git", &args(&["diff"])));
        assert!(!wants_budget("git", &args(&["log", "-p"])));
        assert!(!wants_budget("git", &args(&["show", "HEAD"])));
        assert!(wants_budget("git", &args(&["status"])));
        assert!(wants_budget("rg", &args(&["todo", "."])));
        assert!(wants_budget("docker", &args(&["compose", "logs"])));
        assert!(!wants_budget("cargo", &args(&["test"])), "cargo has its own filter");
    }

    #[test]
    fn long_listings_keep_mode_size_and_name() {
        let ls = "total 24\n\
                  drwxr-xr-x  5 agent agent   4096 Nov 11 23:05 .\n\
                  drwxr-xr-x  3 agent agent   4096 Nov  1  2025 ..\n\
                  -rw-r--r--  1 agent agent 123456 Nov 11 23:05 my file.txt\n\
                  lrwxrwxrwx  1 agent agent      7 Nov 11 23:05 l -> target\n\
                  crw-rw-rw-  1 root  root  1,   3 Nov 11 23:05 null\n\
                  -rw-r--r-- 1 agent agent 9 2026-11-11 23:05 iso\n\nsrc:\n";
        let (out, hidden) = run(Filter::Long, ls);
        assert_eq!(
            out,
            "-rw-r--r-- 121K my file.txt\nlrwxrwxrwx 7 l -> target\ncrw-rw-rw-  1 root  root  1,   3 Nov 11 23:05 null\n\
             -rw-r--r-- 1 agent agent 9 2026-11-11 23:05 iso\n\nsrc:\n"
        );
        assert_eq!(hidden, 0, "a shorter listing hides nothing");
    }

    #[test]
    fn cargo_keeps_errors_and_results() {
        let log = "   Compiling a v0.1.0\n\x1b[1m\x1b[32m   Compiling\x1b[0m b v0.1.0\nerror[E0425]: cannot find value `x`\n\n\n\
                   running 2 tests\ntest it_works ... ok\ntest it_fails ... FAILED\n\nrunning 0 tests\n\n\
                   test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n\
                   test result: FAILED. 1 passed; 1 failed\n    Finished `test` profile";
        let (out, hidden) = run(Filter::Cargo, log);
        assert_eq!(
            out,
            "error[E0425]: cannot find value `x`\n\nrunning 2 tests\ntest it_fails ... FAILED\n\n\
             test result: FAILED. 1 passed; 1 failed\n    Finished `test` profile"
        );
        assert_eq!(hidden, 5);
    }

    #[test]
    fn installs_and_test_runners_drop_routine_lines() {
        let npm = "npm warn deprecated inflight@1.0.6: leaks memory\nProgress: resolved 10\rProgress: resolved 200\n\
                   added 312 packages in 9s\n\n58 packages are looking for funding\n  run `npm fund` for details\n";
        assert_eq!(run(Filter::Install, npm), ("added 312 packages in 9s\n\n".into(), 4));
        let pip = "Collecting requests\n  Downloading requests-2.32.whl (64 kB)\nERROR: No matching distribution\n";
        assert_eq!(run(Filter::Pip, pip), ("ERROR: No matching distribution\n".into(), 2));
        let go = "=== RUN   TestA\n--- PASS: TestA (0.00s)\n--- FAIL: TestB (0.01s)\nFAIL\n";
        assert_eq!(run(Filter::Go, go).0, "--- FAIL: TestB (0.01s)\nFAIL\n");
        let py = "tests/test_a.py::test_one PASSED  [ 50%]\ntests/test_a.py::test_two FAILED  [100%]\n";
        assert_eq!(run(Filter::Pytest, py).0, "tests/test_a.py::test_two FAILED  [100%]\n");
    }
}
