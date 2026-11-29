use anyhow::{Context, Result, bail, ensure};
use futures_util::{Sink, SinkExt, Stream, StreamExt};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::AtomicU64, atomic::Ordering::SeqCst};
use threadrun_core::Profile;
use threadrun_core::{
    Cmd, Command, Event, GitAction, GitState, Id, Kind, MergeStage, Msg, State as ThreadState, decode, encode,
};
use threadrun_runner::{Launch, Runner, agent_command};
use tokio_tungstenite::tungstenite::{Error as WsError, Message, client::IntoClientRequest};

mod durable;
mod forward;
mod hygiene;
mod login;
mod toolchain;
use tokio::io::AsyncWriteExt;
use tokio::sync::{Mutex, mpsc};

type Handoff = Arc<std::sync::Mutex<Option<HandoffTo>>>;

/// Where a factory stage hands its work to the next stages: its own branch, committed and pushed at every turn's end.
#[derive(Clone)]
struct HandoffTo {
    dir: PathBuf,
    env: Vec<(String, String)>,
    branch: String,
    run: Id,
    stage: String,
    /// Why it can't push, if it can't (e.g. no GitHub login).
    no_push: Option<String>,
}

#[derive(Clone)]
struct Spec {
    harness: String,
    repo: Option<String>,
    env: Vec<(String, String)>,
    options: Vec<(String, String)>,
    profile: Profile,
}

/// Names of the skills among profile files (`…/skills/<name>/SKILL.md`, OpenCode's `…/skill/<name>/SKILL.md`).
fn skill_names(files: &[(String, Vec<u8>)]) -> Vec<String> {
    let mut names: Vec<String> = files
        .iter()
        .filter_map(|(path, _)| {
            let parts: Vec<&str> = path.split('/').collect();
            let i = parts.iter().rposition(|p| *p == "SKILL.md")?;
            (i >= 2 && matches!(parts[i - 2], "skills" | "skill")).then(|| parts[i - 1].to_string())
        })
        .collect();
    names.sort();
    names.dedup();
    names
}

/// Writes profile files under `$HOME`; only plain relative paths are accepted.
fn install(home: &Path, files: &[(String, Vec<u8>)]) -> Result<usize> {
    for (rel, bytes) in files {
        let rel = Path::new(rel);
        let safe = rel.components().all(|c| matches!(c, std::path::Component::Normal(_)));
        ensure!(safe && !rel.as_os_str().is_empty(), "refusing profile path {}", rel.display());
        let path = home.join(rel);
        std::fs::create_dir_all(path.parent().unwrap_or(home))?;
        std::fs::write(path, bytes)?;
    }
    Ok(files.len())
}

enum Session {
    Agent(Runner),
    Login(login::Login),
    /// A loop's check script ran (it is already done).
    Check,
}

/// One sandbox serves one thread. It is the single writer of the thread's `seq` and keeps an
/// append-only log under `<work>/.threadrun/events` so it can replay after reconnects or restarts.
struct Sandbox {
    work: PathBuf,
    events: mpsc::UnboundedSender<Event>,
    last_seq: Arc<AtomicU64>,
    session: Mutex<Option<(Id, Session)>>,
    /// The harness restarted mid-conversation (sleep, restore, crash): what happened so far, for its next prompt.
    recap: Mutex<Option<String>>,
    out: Arc<Mutex<Option<mpsc::UnboundedSender<Msg>>>>,
    /// Factory stages hand code to each other as commits on their own branches.
    handoff: Handoff,
    /// Local forwards of the TCP services the egress policy allows, and whether the agent still has to be told.
    forwards: Mutex<forward::Forwards>,
    /// How the agent was started, to start it again in a fresh session.
    spec: Mutex<Option<Spec>>,
    network_news: std::sync::atomic::AtomicBool,
    /// Checkpoints of the workspace, to undo a change cut off by a crash.
    checkpoints: durable::Checkpoints,
    /// A turn cut off by a crash, waiting to resume: what the agent is told, and which attempt this is.
    resume: Mutex<Option<(String, usize)>>,
    /// One git operation at a time on the checkout (a fetch while a push runs would fight over the index/refs).
    git: Arc<Mutex<()>>,
    ctl: mpsc::UnboundedSender<Ctl>,
}

/// Work the sandbox does on its own, outside a command from the control plane.
enum Ctl {
    /// The agent exited mid-turn: start it again and resume.
    Crashed(Id),
    /// Send the waiting resume, unless a message from the user already took it.
    Resume(Id),
}

/// The agent's own session, to reload it after a restart: `(harness, session id, seq when it started)`.
fn session_path(work: &Path) -> PathBuf {
    work.join(".threadrun/session")
}

fn saved_session(work: &Path) -> Option<(String, String, u64)> {
    let s = std::fs::read_to_string(session_path(work)).ok()?;
    let mut lines = s.lines();
    Some((lines.next()?.into(), lines.next()?.into(), lines.next()?.parse().ok()?))
}

/// What a session spent so far, as logged: agents report cost per session, cumulatively.
fn session_cost(log: &[Event], thread: &Id, since: u64) -> f64 {
    log.iter()
        .filter(|e| e.thread == *thread && e.seq > since)
        .filter_map(|e| match &e.kind {
            Kind::Usage(u) => u.cost,
            _ => None,
        })
        .sum()
}

/// The note the runner adds when the agent dies; an automatic resume makes it untrue.
const BROKEN_NOTE: &str = "The agent stopped working: your next message restarts it";

/// The sandbox accepts no connections: it dials out to the control plane (the only route it has) and
/// keeps redialing, so it survives control-plane restarts and `docker stop`/`start`.
#[tokio::main]
async fn main() -> Result<()> {
    // The harness spawns us this way for the `install_toolchain` MCP server.
    if std::env::args().nth(1).as_deref() == Some("toolchain-mcp") {
        return toolchain::mcp();
    }
    let token = std::env::var("THREADRUN_TOKEN").context("THREADRUN_TOKEN is required")?;
    let control = std::env::var("THREADRUN_CONTROL").context("THREADRUN_CONTROL is required")?;
    let work = std::env::var("THREADRUN_WORK").unwrap_or_else(|_| "/work".into());
    // The agent runs as the same user; non-dumpable keeps it from reading our token via /proc/<pid>/environ.
    #[cfg(target_os = "linux")]
    nix::sys::prctl::set_dumpable(false)?;
    dial(Sandbox::new(work.into())?, &control, &token).await
}

async fn dial(sb: Arc<Sandbox>, url: &str, token: &str) -> Result<()> {
    let mut backoff = 50;
    // A thread's setup (skills, MCP servers) can be large; the default 16 MiB frame would drop the claim.
    let limit = threadrun_core::MAX_WIRE;
    let config = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default()
        .max_message_size(Some(limit))
        .max_frame_size(Some(limit));
    loop {
        let mut req = url.into_client_request()?;
        req.headers_mut().insert("authorization", format!("Bearer {token}").parse()?);
        match tokio_tungstenite::connect_async_with_config(req, Some(config), false).await {
            Ok((ws, _)) => {
                backoff = 50;
                serve(ws, sb.clone()).await;
            }
            Err(e) => eprintln!("control plane unreachable: {e}"),
        }
        tokio::time::sleep(std::time::Duration::from_millis(backoff)).await;
        backoff = (backoff * 2).min(2000);
    }
}

fn log_path(work: &Path) -> PathBuf {
    work.join(".threadrun/events")
}

fn read_log(work: &Path) -> Vec<Event> {
    let mut buf = vec![];
    let _ = std::fs::File::open(log_path(work)).and_then(|mut f| f.read_to_end(&mut buf));
    let (mut rest, mut out) = (&buf[..], vec![]);
    while rest.len() >= 4 {
        let n = u32::from_le_bytes(rest[..4].try_into().expect("4 bytes")) as usize;
        let Some(frame) = rest.get(4..4 + n) else {
            break;
        };
        out.extend(decode::<Event>(frame).ok());
        rest = &rest[4 + n..];
    }
    out
}

impl Sandbox {
    fn new(work: PathBuf) -> Result<Arc<Sandbox>> {
        std::fs::create_dir_all(work.join(".threadrun"))?;
        let mut logged = read_log(&work).last().map_or(0, |e| e.seq);
        let last_seq = Arc::new(AtomicU64::new(logged));
        let mut file = std::fs::OpenOptions::new().create(true).append(true).open(log_path(&work))?;
        let (events, mut rx) = mpsc::unbounded_channel::<Event>();
        let out: Arc<Mutex<Option<mpsc::UnboundedSender<Msg>>>> = Arc::default();
        let handoff: Handoff = Arc::default();
        let (seq, current, push) = (last_seq.clone(), out.clone(), handoff.clone());
        let repo = work.join("repo");
        let (ctl, mut ctl_rx) = mpsc::unbounded_channel::<Ctl>();
        let (crash, dir) = (ctl.clone(), work.clone());
        tokio::spawn(async move {
            // The agent exited mid-turn and will be resumed: its "failed" end isn't the turn's end.
            let mut resuming = false;
            while let Some(ev) = rx.recv().await {
                match &ev.kind {
                    Kind::Error(m) if m == "agent exited" && !resuming => {
                        let log = read_log(&dir);
                        let next = durable::interrupted(&log, &ev.thread).filter(|i| i.attempts < durable::MAX_RESUMES);
                        if next.is_some() {
                            resuming = true;
                            let _ = crash.send(Ctl::Crashed(ev.thread.clone()));
                        }
                    }
                    Kind::Error(m) if m == "agent exited" => continue,
                    Kind::Note(n) if resuming && n == BROKEN_NOTE => continue,
                    Kind::State(ThreadState::Idle | ThreadState::Failed) if resuming => continue,
                    Kind::State(ThreadState::Starting) => resuming = false,
                    _ => {}
                }
                let changed = match &ev.kind {
                    Kind::TurnEnd(_) => true,
                    Kind::Tool { kind, status: threadrun_core::Status::Done, .. } => {
                        matches!(kind.as_str(), "edit" | "delete" | "move" | "execute")
                    }
                    _ => false,
                };
                if changed {
                    let repo = repo.clone();
                    tokio::task::spawn_blocking(move || {
                        write_index(&repo);
                        write_changes(&repo);
                    });
                }
                // The state after each completed change: what a crash during the next one goes back to.
                let change = matches!(&ev.kind, Kind::Tool { kind, status: threadrun_core::Status::Done | threadrun_core::Status::Failed, .. }
                    if durable::mutating(kind));
                if change {
                    let (work, at) = (dir.clone(), logged + 1);
                    let _ = tokio::task::spawn_blocking(move || durable::Checkpoints::new(&work).take(at)).await;
                }
                // A factory stage's turn ends only once its work is handed off: the commit is logged first.
                let handoff = push.lock().unwrap_or_else(|e| e.into_inner()).clone();
                if let Some(h) = handoff.filter(|_| matches!(ev.kind, Kind::TurnEnd(_))) {
                    let kind = hand_off(&h).await;
                    let done = Event { thread: ev.thread.clone(), seq: 1, at_ms: now_ms(), kind };
                    deliver(done, &mut file, &mut logged, &seq, &current).await;
                }
                let turn_end = matches!(ev.kind, Kind::TurnEnd(_)).then(|| ev.thread.clone());
                // The agent's commits changed what's unpushed: refresh the Push and Pull counts.
                if turn_end.is_some() && repo.join(".git").exists() {
                    let dir = repo.clone();
                    let state = tokio::task::spawn_blocking(move || local_git(&dir)).await.unwrap_or_default();
                    let git = Event { thread: ev.thread.clone(), seq: 1, at_ms: now_ms(), kind: Kind::Git(state) };
                    deliver(git, &mut file, &mut logged, &seq, &current).await;
                }
                deliver(ev, &mut file, &mut logged, &seq, &current).await;
                if let Some(line) = turn_end.and_then(|thread| Some((thread, trim_savings()?))) {
                    let saved = Event { thread: line.0, seq: 1, at_ms: now_ms(), kind: Kind::Log(line.1) };
                    deliver(saved, &mut file, &mut logged, &seq, &current).await;
                }
            }
        });
        let recap = Mutex::default();
        let sb = Arc::new(Sandbox {
            checkpoints: durable::Checkpoints::new(&work),
            work,
            events,
            last_seq,
            session: Mutex::default(),
            recap,
            out,
            handoff,
            forwards: Mutex::default(),
            spec: Mutex::default(),
            network_news: Default::default(),
            resume: Mutex::default(),
            git: Default::default(),
            ctl,
        });
        let me = Arc::downgrade(&sb);
        tokio::spawn(async move {
            while let Some(c) = ctl_rx.recv().await {
                let Some(sb) = me.upgrade() else { return };
                match c {
                    Ctl::Crashed(thread) => sb.restart_after_crash(&thread).await,
                    Ctl::Resume(thread) => {
                        // A message the user sends meanwhile carries the resume instead.
                        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                        sb.resume_now(&thread).await;
                    }
                }
            }
        });
        Ok(sb)
    }

    /// The agent exited mid-turn: start a new one (which restores the workspace and reloads the session where it
    /// can), then resume the turn.
    async fn restart_after_crash(&self, thread: &Id) {
        let mut session = self.session.lock().await;
        let Some((t, Session::Agent(old))) = &*session else { return };
        if t != thread {
            return;
        }
        old.stop().await;
        let emit = self.emitter(thread);
        emit(Kind::Log("The agent stopped mid-turn: starting it again to resume".into()), false);
        let spec = self.spec.lock().await.clone();
        let started = match spec {
            Some(spec) => self.start(thread, spec).await,
            None => Err(anyhow::anyhow!("no agent to restart")),
        };
        match started {
            Ok(Some(fresh)) => {
                *session = Some((thread.clone(), Session::Agent(fresh)));
                drop(session);
                self.resume_now(thread).await;
            }
            Ok(None) => {}
            Err(e) => {
                emit(Kind::Error(format!("Couldn't restart the agent: {e:#}")), false);
                emit(Kind::State(ThreadState::Failed), false);
            }
        }
    }

    /// Sends the waiting resume to the agent, if it's still waiting.
    async fn resume_now(&self, thread: &Id) {
        let Some((note, attempt)) = self.resume.lock().await.take() else { return };
        let session = self.session.lock().await;
        let Some((t, Session::Agent(agent))) = &*session else { return };
        if t != thread {
            return;
        }
        self.emitter(thread)(
            Kind::Note(format!(
                "The turn was interrupted: resuming it automatically (attempt {attempt} of {})",
                durable::MAX_RESUMES
            )),
            false,
        );
        let context = match self.recap.lock().await.take() {
            Some(r) => format!("{r}\n\n{note}"),
            None => note,
        };
        if let Err(e) = agent.prompt_with(durable::RESUME_TEXT.into(), Some(context), vec![]).await {
            self.emitter(thread)(Kind::Error(format!("Couldn't resume the turn: {e:#}")), false);
        }
    }
}

/// Logs (unless transient) and forwards an event. This loop numbers the logged events, so events from the
/// harness, the sandbox and handoffs never share a `seq`.
async fn deliver(
    mut ev: Event,
    file: &mut std::fs::File,
    logged: &mut u64,
    seq: &AtomicU64,
    current: &Mutex<Option<mpsc::UnboundedSender<Msg>>>,
) {
    if ev.seq != 0 {
        *logged += 1;
        ev.seq = *logged;
    }
    let Ok(frame) = encode(&ev) else { return };
    if ev.seq != 0 {
        let _ = file.write_all(&[&(frame.len() as u32).to_le_bytes()[..], &frame].concat());
        // The journal survives a power loss at the points recovery depends on.
        let boundary = matches!(
            ev.kind,
            Kind::User(_)
                | Kind::TurnEnd(_)
                | Kind::State(_)
                | Kind::Error(_)
                | Kind::Tool { status: threadrun_core::Status::Done | threadrun_core::Status::Failed, .. }
        );
        if boundary {
            let _ = file.sync_data();
        }
    }
    seq.fetch_max(ev.seq, SeqCst);
    if let Some(tx) = &*current.lock().await {
        let _ = tx.send(Msg::Event(ev));
    }
}

/// What the conversation was about, for a harness that restarted and lost it: each request and the final reply.
fn recap(log: &[Event], thread: &Id) -> Option<String> {
    let mut turns: Vec<(String, String)> = vec![];
    // A cleared context starts over: only what came after counts.
    let events: Vec<&Event> = log.iter().filter(|e| e.thread == *thread).collect();
    let from = events.iter().rposition(|e| e.kind == Kind::Cleared).map_or(0, |i| i + 1);
    for ev in &events[from..] {
        match &ev.kind {
            Kind::User(u) => turns.push((u.clone(), String::new())),
            Kind::Text(t) => {
                if let Some(last) = turns.last_mut() {
                    last.1.push_str(t);
                }
            }
            _ => {}
        }
    }
    if turns.is_empty() {
        return None;
    }
    let clip = |s: &str, n: usize| -> String {
        let s = s.trim();
        if s.chars().count() <= n { s.into() } else { format!("{}…", s.chars().take(n).collect::<String>()) }
    };
    let mut out = String::from(
        "[Your session restarted, so you lost the conversation. Here is what happened so far; files you already \
         changed are still in the workspace. Continue from here.]\n",
    );
    let skip = turns.len().saturating_sub(6);
    for (n, (user, reply)) in turns.iter().enumerate().skip(skip) {
        // The first request carries the task, so it is kept long.
        out.push_str(&format!("\n## Request\n{}\n", clip(user, if n == 0 { 6000 } else { 1500 })));
        let reply = if reply.trim().is_empty() { "(no reply: the turn was interrupted)" } else { reply };
        out.push_str(&format!("## Your reply\n{}\n", clip(reply, 1500)));
    }
    Some(out)
}

/// Directories the file explorer never lists: version control internals and rebuildable dependencies.
const UNLISTED: [&str; 7] = [".git", "node_modules", "target", ".venv", "__pycache__", ".next", ".turbo"];

/// Writes `<work>/.threadrun/files.json` (`[[path, size], …]`, at most 5000 files) so the control plane can
/// show the workspace without waking the sandbox.
fn write_index(repo: &Path) {
    let mut files: Vec<(String, u64, u64)> = vec![];
    let mut dirs = vec![repo.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let (path, Ok(meta)) = (e.path(), e.metadata()) else { continue };
            let name = e.file_name();
            if meta.is_dir() {
                if !UNLISTED.contains(&name.to_string_lossy().as_ref()) {
                    dirs.push(path);
                }
            } else if files.len() < 5000
                && let Ok(rel) = path.strip_prefix(repo)
            {
                let modified = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
                files.push((
                    rel.to_string_lossy().into_owned(),
                    meta.len(),
                    modified.map_or(0, |d| d.as_millis() as u64),
                ));
            }
        }
    }
    files.sort();
    let Some(index) = repo.parent().map(|w| w.join(".threadrun/files.json")) else { return };
    let tmp = index.with_extension("tmp");
    if std::fs::write(&tmp, serde_json::to_vec(&files).unwrap_or_default()).is_ok() {
        let _ = std::fs::rename(tmp, index);
    }
}

/// Largest diff kept for the desktop's diff view.
const MAX_DIFF: usize = 4 << 20;

/// What the thread changed, as a unified diff next to the file index (see `threadrun_core::changes`).
fn write_changes(repo: &Path) {
    let Some(state) = repo.parent().map(|w| w.join(".threadrun")) else { return };
    if !repo.join(".git").exists() {
        return;
    }
    let base = std::fs::read_to_string(state.join("base")).ok();
    let out = threadrun_core::changes::git_diff(repo, base.as_deref(), MAX_DIFF);
    let file = state.join("changes.diff");
    let tmp = file.with_extension("tmp");
    if std::fs::write(&tmp, &out).is_ok() {
        let _ = std::fs::rename(tmp, file);
    }
}

/// Commits the stage's work (only if anything changed, so a retry never duplicates a commit) and pushes it to the
/// stage's own branch unless the remote already has that commit. Never pulls or rebases: nobody else writes there.
async fn hand_off(h: &HandoffTo) -> Kind {
    let (dir, env) = (&h.dir, &h.env);
    let work = async {
        if !dir.join(".git").exists() {
            return Ok((String::new(), String::new()));
        }
        git(dir, env, &["add", "-A"]).await?;
        if git(dir, env, &["diff", "--cached", "--quiet"]).await.is_err() {
            git(dir, env, &["commit", "-qm", &format!("threadrun: {} handoff", h.stage)]).await?;
        }
        let sha = git_out(dir, env, &["rev-parse", "HEAD"]).await?;
        let mine = format!("refs/remotes/origin/{}", h.branch);
        if git_out(dir, env, &["rev-parse", "-q", "--verify", &mine]).await.ok().as_deref() == Some(sha.as_str()) {
            return Ok((sha, h.branch.clone()));
        }
        // Unchanged work from the default branch or an earlier stage is already there.
        let contains = ["for-each-ref", "--contains", &sha, "--format=%(refname)", "refs/remotes/origin"];
        let on = git_out(dir, env, &contains).await.unwrap_or_default();
        if let Some(b) = on.lines().filter_map(|r| r.strip_prefix("refs/remotes/origin/")).find(|b| *b != "HEAD") {
            return Ok((sha, b.to_string()));
        }
        if let Some(why) = &h.no_push {
            bail!("{why}");
        }
        git(dir, env, &["push", "-q", "origin", &format!("HEAD:refs/heads/{}", h.branch)]).await?;
        Ok((sha, h.branch.clone()))
    };
    let r = tokio::time::timeout(std::time::Duration::from_secs(300), work)
        .await
        .unwrap_or_else(|_| Err(anyhow::anyhow!("timed out")));
    let (sha, branch, error) = match r {
        Ok((sha, branch)) => (sha, branch, None),
        Err(e) => {
            let sha = git_out(dir, env, &["rev-parse", "HEAD"]).await.unwrap_or_default();
            (sha, String::new(), Some(format!("{e:#}")))
        }
    };
    Kind::HandoffReady { run: h.run.clone(), stage: h.stage.clone(), sha, branch, error }
}

/// Starts a stage from the exact commits of the stages it waits for (`THREADRUN_BASE`, `sha:branch` each):
/// checks out the first on the stage's own branch and merges the others. A conflicting merge is undone and
/// returned as a note for the agent, which finishes it with the full context; a missing commit is an error.
async fn start_from(dir: &Path, env: &[(String, String)], branch: &str, base: &str) -> Result<Option<String>> {
    let mut conflicts = vec![];
    for (n, item) in base.split_whitespace().enumerate() {
        let (sha, from) = item.split_once(':').unwrap_or((item, ""));
        let commit = format!("{sha}^{{commit}}");
        let check = ["cat-file", "-e", commit.as_str()];
        let has = || git(dir, env, &check);
        if has().await.is_err() && !from.is_empty() {
            let _ =
                git(dir, env, &["fetch", "-q", "origin", &format!("+refs/heads/{from}:refs/remotes/origin/{from}")])
                    .await;
        }
        if has().await.is_err() {
            let _ = git(dir, env, &["fetch", "-q", "origin", sha]).await;
        }
        has().await.with_context(|| format!("commit {sha} handed off on {from} is not in the repository"))?;
        if n == 0 {
            git(dir, env, &["checkout", "-qB", branch, sha]).await?;
        } else if git(dir, env, &["merge", "-q", "--no-edit", "-m", &format!("threadrun: merge {from}"), sha])
            .await
            .is_err()
        {
            let _ = git(dir, env, &["merge", "--abort"]).await;
            conflicts.push(format!("{sha} ({from})"));
        }
    }
    Ok((!conflicts.is_empty()).then(|| {
        format!(
            "[Merging the work of the stages you wait for conflicted for commit {}. Your workspace has the other \
             commits merged. Run `git merge <commit>`, resolve the conflicts so both changes work together, and \
             commit before anything else.]",
            conflicts.join(", ")
        )
    }))
}

/// Commands are handled in order, so a `Prompt` sent right after `Claim` waits for the harness.
async fn serve<S>(mut ws: S, sb: Arc<Sandbox>)
where
    S: Stream<Item = Result<Message, WsError>> + Sink<Message> + Unpin,
{
    let (tx, mut rx) = mpsc::unbounded_channel();
    *sb.out.lock().await = Some(tx.clone());
    loop {
        tokio::select! {
            Some(msg) = rx.recv() => {
                let Ok(frame) = encode(&msg) else { continue };
                if ws.send(Message::Binary(frame.into())).await.is_err() {
                    break;
                }
            }
            m = ws.next() => match m {
                Some(Ok(Message::Binary(b))) => {
                    let Ok(cmd) = decode::<Command>(&b) else { continue };
                    let r = sb.handle(cmd.body, &tx).await;
                    let error = r.err().map(|e| format!("{e:#}"));
                    let _ = tx.send(Msg::Ack { id: cmd.id, ok: error.is_none(), error });
                }
                Some(Ok(_)) => {}
                _ => break,
            },
        }
    }
}

impl Sandbox {
    async fn handle(&self, body: Cmd, out: &mpsc::UnboundedSender<Msg>) -> Result<()> {
        let mut session = self.session.lock().await;
        // A harness that crashed or keeps failing internally is replaced; the recap carries the conversation.
        if let Cmd::Prompt { thread, .. } = &body
            && let Some((t, Session::Agent(r))) = &*session
            && t == thread
            && r.broken()
        {
            r.stop().await;
            self.emitter(thread)(Kind::Log("Restarting the agent".into()), false);
            let spec = self.spec.lock().await.clone().context("no agent to restart")?;
            let fresh = self.start(thread, spec).await?.context("no agent to restart")?;
            *session = Some((thread.clone(), Session::Agent(fresh)));
        }
        let agent = |thread: &Id| match &*session {
            Some((t, Session::Agent(r))) if t == thread => Ok(r),
            _ => bail!("thread {thread} has no running agent here"),
        };
        match body {
            Cmd::Prompt { thread, text, attachments } => match &*session {
                Some((t, Session::Login(l))) if *t == thread => l.input(&text).await,
                _ => {
                    let agent = agent(&thread)?;
                    let files = save_attachments(&self.work.join("repo"), attachments)?;
                    self.checkpoint().await;
                    let mut context = self.recap.lock().await.take();
                    if let Some((note, _)) = self.resume.lock().await.take() {
                        context = Some(context.map_or(note.clone(), |c| format!("{c}\n\n{note}")));
                    }
                    if self.network_news.swap(false, SeqCst)
                        && let Some(note) = self.forwards.lock().await.note()
                    {
                        context = Some(context.map_or(note.clone(), |c| format!("{c}\n\n{note}")));
                    }
                    agent.prompt_with(text, context, files).await
                }
            },
            Cmd::Cancel { thread } => agent(&thread)?.cancel().await,
            Cmd::Permit { thread, permission, option, by } => {
                let agent = agent(&thread)?;
                // The tool runs once allowed: the state before it is what a crash during it goes back to.
                self.checkpoint().await;
                agent.permit(permission, option, by).await
            }
            Cmd::Configure { thread, option, value } => agent(&thread)?.configure(option, value).await,
            Cmd::Close { thread } => {
                match session.take() {
                    Some((t, Session::Agent(r))) if t == thread => r.close().await?,
                    Some((t, Session::Login(l))) if t == thread => l.close().await,
                    other => *session = other,
                }
                Ok(())
            }
            Cmd::Claim { thread, harness, repo, env, options, profile } => {
                for ev in read_log(&self.work).into_iter().filter(|e| e.thread == thread) {
                    let _ = out.send(Msg::Event(ev));
                }
                self.network(&env, Some(&thread)).await;
                if let Some((t, _)) = &*session {
                    ensure!(*t == thread, "sandbox already serves {t}");
                    github(&mut env.clone())?;
                    return Ok(());
                }
                let started = match harness.strip_prefix("login-") {
                    Some(h) => login::Login::start(h, self.work.clone(), self.emitter(&thread)).map(Session::Login),
                    None => {
                        let spec = Spec { harness, repo, env, options, profile };
                        *self.spec.lock().await = Some(spec.clone());
                        self.start(&thread, spec).await.map(|r| r.map_or(Session::Check, Session::Agent))
                    }
                };
                match started {
                    Ok(s) => {
                        *session = Some((thread.clone(), s));
                        if self.resume.lock().await.is_some() {
                            let _ = self.ctl.send(Ctl::Resume(thread));
                        }
                        Ok(())
                    }
                    Err(e) => {
                        let emit = self.emitter(&thread);
                        emit(Kind::Error(format!("{e:#}")), false);
                        emit(Kind::State(ThreadState::Failed), false);
                        Err(e)
                    }
                }
            }
            Cmd::ClearContext { thread } => {
                let runner = agent(&thread)?;
                runner.stop().await;
                let _ = std::fs::remove_file(session_path(&self.work));
                *self.resume.lock().await = None;
                self.emitter(&thread)(Kind::Cleared, false);
                let spec = self.spec.lock().await.clone().context("no agent to restart")?;
                let fresh = self.start(&thread, spec).await?.context("no agent to restart")?;
                *session = Some((thread, Session::Agent(fresh)));
                Ok(())
            }
            Cmd::Record { thread, line } => {
                self.emitter(&thread)(Kind::Log(line), false);
                Ok(())
            }
            Cmd::GitSync { thread, action } => {
                // Off the command loop: fetching a big repository must not stall the agent's prompts.
                let (work, emit, gate) = (self.work.clone(), self.emitter(&thread), self.git.clone());
                let spec = self.spec.lock().await.clone();
                tokio::spawn(async move {
                    let _one_at_a_time = gate.lock().await;
                    let mut env = spec.as_ref().map(|s| s.env.clone()).unwrap_or_default();
                    let login = github(&mut env).unwrap_or(false);
                    env.extend(git_env(&env, login));
                    let repo = spec.as_ref().and_then(|s| s.repo.clone());
                    let state = sync_git(&work.join("repo"), &env, action, login, repo.as_deref()).await;
                    emit(Kind::Git(state), false);
                });
                Ok(())
            }
            Cmd::MergeStages { thread, run, target, stages } => {
                // Off the command loop, like GitSync: fetching and cherry-picking a big repository takes a while.
                let (work, emit, gate) = (self.work.clone(), self.emitter(&thread), self.git.clone());
                let spec = self.spec.lock().await.clone();
                tokio::spawn(async move {
                    let _one_at_a_time = gate.lock().await;
                    let mut env = spec.as_ref().map(|s| s.env.clone()).unwrap_or_default();
                    let login = github(&mut env).unwrap_or(false);
                    env.extend(git_env(&env, login));
                    let repo = spec.as_ref().and_then(|s| s.repo.clone());
                    let kind = merge_stages(&work, &env, login, repo.as_deref(), &run, &target, &stages).await;
                    emit(kind, false);
                });
                Ok(())
            }
            Cmd::SetCredentials { mut env } => {
                let thread = session.as_ref().map(|(t, _)| t.clone());
                self.network(&env, thread.as_ref()).await;
                github(&mut env).map(drop)
            }
            _ => bail!("unsupported command"),
        }
    }

    async fn checkpoint(&self) {
        let (work, at) = (self.work.clone(), self.last_seq.load(SeqCst));
        let _ = tokio::task::spawn_blocking(move || durable::Checkpoints::new(&work).take(at)).await;
    }

    /// Applies the TCP services the policy allows (`THREADRUN_TCP`); changes are logged on the thread and told to
    /// the agent with its next prompt.
    async fn network(&self, env: &[(String, String)], thread: Option<&Id>) {
        let Some((_, targets)) = env.iter().find(|(k, _)| k == "THREADRUN_TCP") else { return };
        let Some(lines) = self.forwards.lock().await.apply(targets).await else { return };
        self.network_news.store(true, SeqCst);
        if let Some(thread) = thread {
            let emit = self.emitter(thread);
            for line in lines {
                emit(Kind::Log(line), false);
            }
        }
    }

    fn emitter(&self, thread: &Id) -> login::Emit {
        let (events, seq, thread) = (self.events.clone(), self.last_seq.clone(), thread.clone());
        Arc::new(move |kind, transient| {
            let seq = if transient { 0 } else { seq.fetch_add(1, SeqCst) + 1 };
            let _ = events.send(Event { thread: thread.clone(), seq, at_ms: now_ms(), kind });
        })
    }

    /// Prepares the workspace and starts the harness; the `check` harness runs a loop's check script instead.
    async fn start(&self, thread: &Id, spec: Spec) -> Result<Option<Runner>> {
        let Spec { harness, repo, mut env, options, profile } = spec;
        let (log, t0) = (self.emitter(thread), std::time::Instant::now());
        let log = move |line: String| log(Kind::Log(line), false);
        let harness = harness.as_str();
        let cmd = match harness {
            "check" => None,
            h => Some(agent_command(h).with_context(|| format!("unknown harness {h:?}"))?),
        };
        harness_logins(&mut env, &self.work).await?;
        if harness == "opencode" {
            // Every edit/command goes through ACP permission requests, so the control plane's policy decides.
            let rules =
                env.iter().find(|(k, _)| k == "THREADRUN_TOOL_RULES").map(|(_, v)| v.clone()).unwrap_or_default();
            env.retain(|(k, _)| k != "THREADRUN_TOOL_RULES");
            env.push(("OPENCODE_CONFIG_CONTENT".into(), opencode_permissions(&rules).to_string()));
        }
        let github_login = github(&mut env)?;
        if repo.as_deref().is_some_and(|r| r.contains("github.com")) && !github_login {
            log("No GitHub login: the agent can read public repos but can't push or open pull requests. Connect \
                 GitHub in Settings → Accounts."
                .into());
        }
        env.extend(git_env(&env, github_login));
        let branch = env.iter().find(|(k, _)| k == "THREADRUN_BRANCH").map(|(_, v)| v.clone());
        let installed = install(&self.work, &profile.files)?;
        if installed > 0 {
            log(format!("Installed {installed} files from your local {harness} setup (skills, agents, instructions)"));
        }
        // After the profile files: a login copied from the user's own setup is removed too.
        let added = hygiene::prepare(harness, &self.work, &mut env)?;
        env.extend(added);
        let unset = std::env::vars().map(|(k, _)| k).filter(|k| hygiene::blocked(harness, k)).collect();
        // Toolchains the agent enabled in an earlier turn: their variables and bin directories.
        env.extend(toolchain_env(&self.work));
        let skills = skill_names(&profile.files);
        if !skills.is_empty() {
            log(format!("Skills: {}", skills.join(", ")));
        }
        let dir = self.work.join("repo");
        let mut merge_note = None;
        let is_github = repo.as_deref().is_some_and(|r| r.contains("github.com"));
        if !dir.exists() {
            match repo {
                Some(url) => {
                    log(format!("Cloning {url} …"));
                    let t = std::time::Instant::now();
                    git(&self.work, &env, &["clone", "--filter=blob:none", &url, "repo"]).await?;
                    let name = branch.clone().unwrap_or_else(|| format!("thread/{thread}"));
                    let base = env.iter().find(|(k, _)| k == "THREADRUN_BASE").map(|(_, v)| v.as_str()).unwrap_or("");
                    if base.trim().is_empty() {
                        git(&dir, &env, &["checkout", "-qB", &name, "HEAD"]).await?;
                    } else {
                        merge_note = start_from(&dir, &env, &name, base).await?;
                        let n = base.split_whitespace().count();
                        log(format!(
                            "Started from {} handed off by earlier stages",
                            if n == 1 { "the commit".into() } else { format!("a merge of {n} commits") }
                        ));
                        if let Some(note) = &merge_note {
                            log(note.trim_matches(['[', ']']).to_string());
                        }
                    }
                    log(format!("Cloned in {:.1}s on branch {name}", t.elapsed().as_secs_f32()));
                }
                None => std::fs::create_dir_all(&dir)?,
            }
        }
        // The branch and its remote, so a Git client's Push and Pull have something to show before any fetch.
        if dir.join(".git").exists() {
            self.emitter(thread)(Kind::Git(local_git(&dir)), false);
        }
        let Some(cmd) = cmd else {
            let script =
                env.iter().find(|(k, _)| k == "THREADRUN_CHECK_SCRIPT").map(|(_, v)| v.clone()).unwrap_or_default();
            let emit = self.emitter(thread);
            let out = tokio::process::Command::new("sh")
                .args(["-c", &script])
                .envs(env.iter().filter(|(k, _)| k != "THREADRUN_CHECK_SCRIPT").cloned())
                .current_dir(&dir)
                .kill_on_drop(true)
                .output();
            let out =
                tokio::time::timeout(std::time::Duration::from_secs(120), out).await.context("check timed out")??;
            let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
            if !out.status.success() {
                text.push_str(&format!("\n[exit {}] {}", out.status, String::from_utf8_lossy(&out.stderr)));
            }
            let text: String = text.chars().take(8_000).collect();
            log(format!("Check finished in {:.1}s ({} bytes of output)", t0.elapsed().as_secs_f32(), text.len()));
            if !text.trim().is_empty() {
                emit(Kind::Text(text), false);
            }
            emit(Kind::State(ThreadState::Closed), false);
            return Ok(None);
        };
        // Files changed after this point are the thread's outputs (survives sleep and restore: it's in /work).
        let baseline = self.work.join(".threadrun/baseline");
        if !baseline.exists() {
            std::fs::write(&baseline, now_ms().to_string())?;
            // The commit the thread starts from: its diff view compares against it.
            if let Ok(out) = std::process::Command::new("git").arg("-C").arg(&dir).args(["rev-parse", "HEAD"]).output()
                && out.status.success()
            {
                std::fs::write(self.work.join(".threadrun/base"), &out.stdout)?;
            }
        }
        // Also inside the repo, so its exports (the desktop's copy, older threads' diffs) know the exact start.
        if let Ok(base) = std::fs::read_to_string(self.work.join(".threadrun/base")) {
            let _ = std::process::Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(["update-ref", threadrun_core::changes::BASE_REF, base.trim()])
                .output();
        }
        let journal = read_log(&self.work);
        if let Some(i) = durable::interrupted(&journal, thread) {
            let restored = i.dirty().then(|| match self.checkpoints.last() {
                Some((id, at)) if at >= i.last_change && self.checkpoints.restore(&id) => {
                    log(format!(
                        "Restored the workspace to checkpoint {} (before the interrupted change)",
                        id.get(..10).unwrap_or(&id)
                    ));
                    write_changes(&dir);
                    true
                }
                _ => {
                    log("No checkpoint to restore: the files an interrupted change touched may be half-changed".into());
                    false
                }
            });
            if i.attempts < durable::MAX_RESUMES {
                *self.resume.lock().await = Some((durable::note(&i, restored), i.attempts + 1));
            } else {
                self.emitter(thread)(
                    Kind::Note(format!(
                        "The turn was interrupted again after {} automatic resumes: send a message to continue",
                        i.attempts
                    )),
                    false,
                );
            }
        }
        write_index(&dir);
        let recap = recap(&journal, thread);
        *self.recap.lock().await = match (merge_note, recap) {
            (Some(m), Some(r)) => Some(format!("{m}\n\n{r}")),
            (m, r) => m.or(r),
        };
        let servers: Vec<String> = serde_json::from_str::<Vec<serde_json::Value>>(&profile.mcp)
            .unwrap_or_default()
            .iter()
            .filter_map(|s| s["name"].as_str().map(String::from))
            .collect();
        if !servers.is_empty() {
            log(format!("MCP servers: {}", servers.join(", ")));
        }
        log(format!("Starting {} …", cmd.join(" ")));
        if let Some(branch) = branch {
            let var = |k: &str| env.iter().find(|(e, _)| e == k).map(|(_, v)| v.clone());
            let no_push = (is_github && !github_login).then(|| {
                "No GitHub login: the stage's commit can't be pushed. Connect GitHub in Settings → Accounts."
                    .to_string()
            });
            log(format!("Work is committed and pushed to {branch} at the end of every turn"));
            *self.handoff.lock().unwrap_or_else(|e| e.into_inner()) = Some(HandoffTo {
                dir: dir.clone(),
                env: env.clone(),
                branch,
                run: var("THREADRUN_RUN").and_then(|r| Id::new(r).ok()).unwrap_or_else(|| thread.clone()),
                stage: var("THREADRUN_STAGE").unwrap_or_default(),
                no_push,
            });
        }
        let shimmed = shims(&env);
        env.extend(shimmed);
        let start = self.last_seq.load(SeqCst);
        let resume = saved_session(&self.work)
            .filter(|(h, ..)| h == harness)
            .map(|(_, id, since)| (id, session_cost(&journal, thread, since)));
        let launch = Launch { cmd, cwd: dir, env, options, mcp: profile.mcp, unset, resume };
        let runner = Runner::spawn(thread.clone(), launch, start, self.events.clone()).await?;
        if runner.reloaded() {
            // The agent remembers the conversation itself: no recap.
            *self.recap.lock().await = None;
        } else {
            let saved = format!("{harness}\n{}\n{}\n", runner.session_id(), self.last_seq.load(SeqCst));
            let _ = std::fs::write(session_path(&self.work), saved);
        }
        if harness == "opencode" {
            watch_opencode(self.work.join(".local/share/opencode/log/opencode.log"), runner.downgrade());
        }
        log(format!("{harness} ready in {:.1}s", t0.elapsed().as_secs_f32()));
        Ok(Some(runner))
    }
}

/// The toolchains enabled in this workspace: their variables, and their bin directories first on PATH. Written by
/// the `install_toolchain` MCP server, so a toolchain enabled in one turn is there for the next agent start.
fn toolchain_env(work: &Path) -> Vec<(String, String)> {
    let Ok(text) = std::fs::read_to_string(work.join(".toolchains/env")) else { return vec![] };
    let mut vars = vec![];
    let mut bins = vec![];
    for line in text.lines() {
        let Some((k, v)) = line.trim().split_once('=') else { continue };
        let (k, v) = (k.trim(), v.trim());
        if k.is_empty() || !k.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_') {
            continue;
        }
        if k.ends_with("_BIN") {
            bins.push(v.to_string());
        }
        vars.push((k.to_string(), v.to_string()));
    }
    if !bins.is_empty() {
        let mut path = bins.join(":");
        path.push(':');
        path.push_str(&std::env::var("PATH").unwrap_or_default());
        vars.retain(|(k, _)| k != "PATH");
        vars.push(("PATH".into(), path));
    }
    vars
}

/// Commands whose output `threadrun-trim` shortens for the agent.
const NOISY: [&str; 11] = ["ls", "cargo", "npm", "pnpm", "yarn", "bun", "pip", "pip3", "uv", "pytest", "go"];
const SHIMS: &str = "/tmp/threadrun/shims";
const TRIM_STATS: &str = "/tmp/threadrun/trim.log";

/// Links `threadrun-trim` (next to this binary) as each noisy command that is installed, and returns the agent's
/// environment for it: the shims first on its PATH, and our pid so a shim can tell the harness's own tool calls
/// apart. Tools the agent installs later run as they are until the next start.
fn shims(env: &[(String, String)]) -> Vec<(String, String)> {
    let Some(trim) = std::env::current_exe().ok().and_then(|e| Some(e.parent()?.join("threadrun-trim"))) else {
        return vec![];
    };
    let path = match env.iter().rfind(|(k, _)| k == "PATH") {
        Some((_, p)) => p.into(),
        None => std::env::var_os("PATH").unwrap_or_default(),
    };
    let dir = Path::new(SHIMS);
    if !trim.is_file() || std::fs::create_dir_all(dir).is_err() {
        return vec![];
    }
    #[cfg(unix)]
    for name in NOISY {
        let link = dir.join(name);
        let installed = std::env::split_paths(&path).filter(|d| d != dir).any(|d| d.join(name).is_file());
        if installed && std::fs::symlink_metadata(&link).is_err() {
            let _ = std::os::unix::fs::symlink(&trim, &link);
        }
    }
    let mut dirs = vec![dir.to_path_buf()];
    dirs.extend(std::env::split_paths(&path).filter(|d| d != dir));
    let Ok(path) = std::env::join_paths(dirs) else { return vec![] };
    vec![
        ("PATH".into(), path.to_string_lossy().into_owned()),
        ("THREADRUN_TRIM".into(), std::process::id().to_string()),
    ]
}

/// What the shims saved since the last turn, for the Activity log (and resets the count).
fn trim_savings() -> Option<String> {
    let text = std::fs::read_to_string(TRIM_STATS).ok()?;
    let _ = std::fs::remove_file(TRIM_STATS);
    let (mut runs, mut before, mut after) = (0, 0u64, 0u64);
    for line in text.lines() {
        let mut f = line.split_whitespace().skip(1).map(|n| n.parse::<u64>().unwrap_or(0));
        let (b, a) = (f.next().unwrap_or(0), f.next().unwrap_or(0));
        (runs, before, after) = (runs + 1, before + b, after + a.min(b));
    }
    let saved = before - after;
    // Roughly 4 bytes per token.
    (saved >= 1024).then(|| {
        format!(
            "Shortened the output of {runs} command{} for the agent: {} KB → {} KB, about {} tokens saved",
            if runs == 1 { "" } else { "s" },
            before.div_ceil(1024),
            after.div_ceil(1024),
            saved / 4
        )
    })
}

/// OpenCode reports model errors (a free model's usage limit, a provider outage…) only in its log and leaves the
/// turn open. Watch the log: show the error on the thread and end the turn, instead of "Working…" until the
/// watchdog gives up.
fn watch_opencode(log: PathBuf, runner: threadrun_runner::WeakRunner) {
    tokio::spawn(async move {
        let mut offset = std::fs::metadata(&log).map_or(0, |m| m.len());
        let mut last: Option<(String, std::time::Instant)> = None;
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            let Some(runner) = runner.upgrade() else { break };
            let len = std::fs::metadata(&log).map_or(0, |m| m.len());
            if len < offset {
                offset = 0;
            }
            if len == offset {
                continue;
            }
            let mut text = String::new();
            if let Ok(mut f) = std::fs::File::open(&log) {
                use std::io::Seek;
                let _ = f.seek(std::io::SeekFrom::Start(offset));
                let _ = f.take(len - offset).read_to_string(&mut text);
            }
            offset = len;
            for line in text.lines().filter_map(mcp_failure) {
                runner.log(line);
            }
            for error in text.lines().filter_map(model_error) {
                let repeat = last.as_ref().is_some_and(|(e, at)| *e == error && at.elapsed().as_secs() < 60);
                if !repeat {
                    let msg = format!(
                        "The model returned an error: {error}\nChoose another model for this thread, or connect a \
                         provider in Settings → Accounts."
                    );
                    let _ = runner.fail_turn(msg).await;
                    last = Some((error, std::time::Instant::now()));
                }
            }
        }
    });
}

/// What an OpenCode `server unavailable` log line says about an MCP server, as an Activity line.
fn mcp_failure(line: &str) -> Option<String> {
    if !line.contains("message=\"server unavailable\"") {
        return None;
    }
    let field = |k: &str| line.split_whitespace().find_map(|w| w.strip_prefix(k));
    let name = field("key=")?;
    Some(match field("status=").unwrap_or("failed") {
        "needs_auth" | "needs_client_registration" => {
            format!("MCP server {name} needs authentication: add its API key as a header in Settings → Skills & MCP")
        }
        "failed" => format!("MCP server {name} failed to connect"),
        other => format!("MCP server {name} is unavailable ({other})"),
    })
}

/// OpenCode's permission config. The agent itself asks Threadrun about every edit, command and fetch; a subagent's
/// request never reaches Threadrun, so it would wait forever. Subagents may use what the policy allows and get
/// everything else refused, and the task returns.
fn opencode_permissions(rules: &str) -> serde_json::Value {
    let rule = |tool: &str| {
        rules.split(',').find_map(|pair| pair.split_once('=')).filter(|(k, _)| *k == tool).map_or("deny", |(_, v)| v)
    };
    let subagent = |tool: &str| if rule(tool) == "allow" { "allow" } else { "deny" };
    let permission =
        || serde_json::json!({"edit": subagent("edit"), "bash": subagent("bash"), "webfetch": subagent("webfetch")});
    serde_json::json!({
        "permission": {"edit": "ask", "bash": "ask", "webfetch": "ask"},
        "agent": {
            "general": {"permission": permission()},
            "explore": {"permission": permission()},
        },
    })
}

/// The message of an OpenCode `stream error` log line.
fn model_error(line: &str) -> Option<String> {
    if !line.contains("level=ERROR") || !line.contains("message=\"stream error\"") {
        return None;
    }
    let raw = line.split_once("error.error=\"")?.1.trim_end().trim_end_matches('"');
    Some(raw.trim_start_matches("AI_APICallError: ").to_string()).filter(|e| !e.is_empty())
}

/// Saves attachments under the repo's `.threadrun/attachments` (excluded from git, so they are never committed
/// or counted as the thread's output); returns them named by their path relative to the repo.
fn save_attachments(repo: &Path, files: Vec<threadrun_core::Attachment>) -> Result<Vec<threadrun_core::Attachment>> {
    if files.is_empty() {
        return Ok(files);
    }
    let dir = repo.join(threadrun_core::ATTACHMENTS_DIR);
    std::fs::create_dir_all(&dir)?;
    let exclude = repo.join(".git/info/exclude");
    if repo.join(".git").is_dir() && !std::fs::read_to_string(&exclude).unwrap_or_default().contains(".threadrun/") {
        std::fs::create_dir_all(exclude.parent().context("no parent")?)?;
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&exclude)?;
        f.write_all(b"\n.threadrun/\n")?;
    }
    let mut saved = vec![];
    for mut f in files {
        let clean: String =
            f.name.rsplit(['/', '\\']).next().unwrap_or_default().chars().filter(|c| !c.is_control()).collect();
        let clean = clean.trim_start_matches('.').trim();
        let clean = if clean.is_empty() { "attachment" } else { clean };
        // A new file with the same name doesn't replace an earlier one.
        let (stem, ext) = clean.rsplit_once('.').map_or((clean, String::new()), |(s, e)| (s, format!(".{e}")));
        let mut name = clean.to_string();
        let mut n = 2;
        while dir.join(&name).exists() && std::fs::read(dir.join(&name)).ok().as_deref() != Some(f.data.as_slice()) {
            name = format!("{stem}-{n}{ext}");
            n += 1;
        }
        std::fs::write(dir.join(&name), &f.data)?;
        f.name = format!("{}/{name}", threadrun_core::ATTACHMENTS_DIR);
        saved.push(f);
    }
    Ok(saved)
}

/// Logins from login threads become the harness's own auth files; they never stay in the env. They are written on
/// every start (a restored workspace has none: archives leave them out) from the thread's setup, which the control
/// plane keeps encrypted.
async fn harness_logins(env: &mut Vec<(String, String)>, home: &Path) -> Result<()> {
    use threadrun_core::security::{CODEX_AUTH, OPENCODE_AUTH};
    let codex = home.join(CODEX_AUTH);
    if secret_file(env, "CODEX_AUTH_JSON", &codex)? {
        env.push(("CODEX_HOME".into(), codex.parent().context("no parent")?.display().to_string()));
    }
    if let Some((_, auth)) = env.iter_mut().find(|(k, _)| k == "OPENCODE_AUTH_JSON") {
        *auth = hygiene::opencode_auth(auth);
    }
    let auth = env.iter().find(|(k, _)| k == "OPENCODE_AUTH_JSON").map(|(_, v)| v.clone());
    secret_file(env, "OPENCODE_AUTH_JSON", &home.join(OPENCODE_AUTH))?;
    if let Some(auth) = auth {
        // `auth.json` is what older OpenCode read; 2.x reads its own database, which only the app can create.
        if let Err(e) = opencode_database(home, &auth).await {
            eprintln!("OpenCode's login database wasn't written: {e:#}");
        }
    }
    Ok(())
}

/// Stores the thread's OpenCode logins in OpenCode 2.x's database (`opencode.db`, the `credential` table), where it
/// looks for them from version 2 on; `auth.json` alone is ignored there. The database has to exist first: OpenCode
/// creates it, its schema is its own, and a table added to an empty file stops it from starting.
async fn opencode_database(home: &Path, auth: &str) -> Result<()> {
    let Some(sql) = credential_sql(auth, now_ms()) else { return Ok(()) };
    let db = home.join(threadrun_core::security::OPENCODE_AUTH).with_file_name("opencode.db");
    if !db.exists() {
        // Starts and stops OpenCode's own server, which creates the database and its schema.
        let status = tokio::time::timeout(
            std::time::Duration::from_secs(60),
            tokio::process::Command::new("opencode")
                .args(["auth", "list", "--standalone"])
                .env("HOME", home)
                .current_dir(home)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status(),
        )
        .await
        .context("OpenCode didn't create its database in a minute")?
        .context("opencode auth list didn't run")?;
        anyhow::ensure!(db.exists(), "opencode auth list exited {status} without a database");
    }
    let mut child = tokio::process::Command::new("sqlite3")
        .arg(&db)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .context("sqlite3 isn't installed")?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(sql.as_bytes()).await.context("writing the login to sqlite3")?;
    }
    let out = child.wait_with_output().await?;
    anyhow::ensure!(out.status.success(), "sqlite3: {}", String::from_utf8_lossy(&out.stderr).trim());
    Ok(())
}

/// The `credential` rows for OpenCode 2.x's database, one per login, or `None` without a login. A key becomes the
/// `{"type":"key"}` shape that table holds; sign-ins pass through as they are.
fn credential_sql(auth: &str, now: u64) -> Option<String> {
    let logins: serde_json::Map<String, serde_json::Value> = serde_json::from_str(auth).ok()?;
    let rows: String = logins
        .iter()
        .map(|(provider, value)| {
            let value = match value["type"].as_str() {
                Some("api" | "key") => serde_json::json!({"type": "key", "key": value["key"]}),
                _ => value.clone(),
            };
            let (id, label) = (sql_text(provider), sql_text(provider));
            format!(
                "insert or replace into credential (id, integration_id, label, value, active, time_created, \
                 time_updated) values ({id}, {id}, {label}, {}, 1, {now}, {now});\n",
                sql_text(&value.to_string())
            )
        })
        .collect();
    (!rows.is_empty()).then_some(rows)
}

/// A SQL string literal: quotes doubled, so a key with a quote can't end the literal.
fn sql_text(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Moves `key` from the env into a 0600 file at `path`.
fn secret_file(env: &mut Vec<(String, String)>, key: &str, path: &Path) -> Result<bool> {
    let Some(i) = env.iter().position(|(k, _)| k == key) else { return Ok(false) };
    std::fs::create_dir_all(path.parent().context("no parent")?)?;
    let mut file = std::os::unix::fs::OpenOptionsExt::mode(
        std::fs::OpenOptions::new().write(true).create(true).truncate(true),
        0o600,
    )
    .open(path)?;
    file.write_all(env.remove(i).1.as_bytes())?;
    Ok(true)
}

/// The GitHub token lives in a 0600 file on the sandbox's tmpfs (never in the workspace or its archives), so a
/// newer login from the control plane reaches an agent that is already running: git's credential helper and the
/// `gh` wrapper read it on every use.
fn gh_token_file() -> PathBuf {
    PathBuf::from(std::env::var("THREADRUN_SECRETS").unwrap_or_else(|_| "/tmp/threadrun".into())).join("gh-token")
}

/// Moves `GH_TOKEN` from `env` into the token file; returns whether the sandbox has a GitHub login.
fn github(env: &mut Vec<(String, String)>) -> Result<bool> {
    let path = gh_token_file();
    secret_file(env, "GH_TOKEN", &path)?;
    Ok(path.exists())
}

/// Never prompt; with a GitHub login, authenticate GitHub over HTTPS with a credential helper that reads the
/// token file, for the initial clone and for the agent's own pushes. Commits are the user's (their GitHub
/// identity) when the app sends it, else threadrun's.
fn git_env(env: &[(String, String)], github_login: bool) -> Vec<(String, String)> {
    let mut out = vec![("GIT_TERMINAL_PROMPT".to_string(), "0".to_string()), ("GH_PROMPT_DISABLED".into(), "1".into())];
    let has = |k: &str| env.iter().any(|(e, _)| e == k);
    for (k, default) in [
        ("GIT_AUTHOR_NAME", "threadrun"),
        ("GIT_COMMITTER_NAME", "threadrun"),
        ("GIT_AUTHOR_EMAIL", "agent@threadrun.local"),
        ("GIT_COMMITTER_EMAIL", "agent@threadrun.local"),
    ] {
        if !has(k) {
            out.push((k.into(), default.into()));
        }
    }
    // `git status` hints ("use git add…") cost the agent tokens on every call and tell it nothing new.
    let mut config = vec![("advice.statusHints".to_string(), "false".to_string())];
    if github_login {
        let helper = format!(
            r#"!f() {{ echo username=x-access-token; echo "password=$(cat {})"; }}; f"#,
            gh_token_file().display()
        );
        config.push(("credential.https://github.com.helper".into(), helper));
    }
    out.push(("GIT_CONFIG_COUNT".into(), config.len().to_string()));
    for (i, (k, v)) in config.into_iter().enumerate() {
        out.push((format!("GIT_CONFIG_KEY_{i}"), k));
        out.push((format!("GIT_CONFIG_VALUE_{i}"), v));
    }
    out
}

async fn git(cwd: &Path, env: &[(String, String)], args: &[&str]) -> Result<()> {
    let out = tokio::process::Command::new("git")
        .args(args)
        .envs(env.iter().cloned())
        .current_dir(cwd)
        .kill_on_drop(true)
        .output()
        .await?;
    ensure!(out.status.success(), "git {}: {}", args[0], String::from_utf8_lossy(&out.stderr).trim());
    Ok(())
}

async fn git_bytes(cwd: &Path, env: &[(String, String)], args: &[&str]) -> Result<Vec<u8>> {
    let out = tokio::process::Command::new("git")
        .args(args)
        .envs(env.iter().cloned())
        .current_dir(cwd)
        .kill_on_drop(true)
        .output()
        .await?;
    ensure!(out.status.success(), "git {}: {}", args[0], String::from_utf8_lossy(&out.stderr).trim());
    Ok(out.stdout)
}

async fn git_out(cwd: &Path, env: &[(String, String)], args: &[&str]) -> Result<String> {
    let out = tokio::process::Command::new("git")
        .args(args)
        .envs(env.iter().cloned())
        .current_dir(cwd)
        .kill_on_drop(true)
        .output()
        .await?;
    ensure!(out.status.success(), "git {}: {}", args[0], String::from_utf8_lossy(&out.stderr).trim());
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The branch, its remote branch and how far apart they are, and uncommitted files: what a Git client shows next
/// to Push and Pull. Reads only (no network): behind counts commits fetched last time.
fn local_git(dir: &Path) -> GitState {
    let read = |args: &[&str]| -> Option<String> {
        std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "core.fsmonitor=false"])
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
    };
    let mut st = GitState { at_ms: now_ms(), ..Default::default() };
    st.branch = read(&["symbolic-ref", "--short", "-q", "HEAD"]).unwrap_or_default();
    if st.branch.is_empty() {
        return st;
    }
    let track = format!("refs/remotes/origin/{}", st.branch);
    if read(&["rev-parse", "-q", "--verify", &format!("{track}^{{commit}}")]).is_some() {
        st.upstream = format!("origin/{}", st.branch);
        if let Some(counts) = read(&["rev-list", "--left-right", "--count", &format!("HEAD...{track}")]) {
            let mut n = counts.split_whitespace().filter_map(|n| n.parse().ok());
            st.ahead = n.next().unwrap_or(0);
            st.behind = n.next().unwrap_or(0);
        }
    }
    st.changed =
        read(&["status", "--porcelain"]).map_or(0, |s| s.lines().filter(|l| !l.trim().is_empty()).count() as u32);
    st
}

/// `false` when the remote has no such branch yet (a branch nobody pushed).
async fn fetch_branch(dir: &Path, env: &[(String, String)], branch: &str) -> Result<bool> {
    if git_out(dir, env, &["ls-remote", "--heads", "origin", branch]).await?.is_empty() {
        return Ok(false);
    }
    let refspec = format!("+refs/heads/{branch}:refs/remotes/origin/{branch}");
    git(dir, env, &["fetch", "-q", "origin", &refspec]).await?;
    Ok(true)
}

/// Syncs the thread's branch with `origin/<branch>`: fetch and report, push, or merge the remote's commits in.
/// A conflicting merge is undone, so the workspace is never left half-merged; the conflicting files are reported
/// and the user can have the agent do the merge. Always returns a state to log, error included.
async fn sync_git(
    dir: &Path,
    env: &[(String, String)],
    action: GitAction,
    login: bool,
    repo: Option<&str>,
) -> GitState {
    let mut st = local_git(dir);
    if !dir.join(".git").exists() {
        st.error = Some(match repo {
            Some(_) => "The workspace has no git repository yet".into(),
            None => "This thread has no repository: start it from a project to push and pull".into(),
        });
        return st;
    }
    if st.branch.is_empty() {
        st.error = Some("HEAD is detached: there is no branch to sync".into());
        return st;
    }
    let branch = st.branch.clone();
    let target = format!("origin/{branch}");
    match action {
        GitAction::Fetch => match fetch_branch(dir, env, &branch).await {
            Ok(_) => {}
            Err(e) => st.error = Some(format!("Couldn't reach origin: {e}")),
        },
        GitAction::Push { force } => {
            // A GitHub project needs the login; any other remote may not.
            if !login && repo.is_some_and(|r| r.contains("github.com")) {
                st.error = Some("No GitHub login: connect GitHub in Settings → Accounts".into());
            } else {
                let refspec = format!("HEAD:refs/heads/{branch}");
                let args = if force {
                    vec!["push", "-q", "--force-with-lease", "origin", refspec.as_str()]
                } else {
                    vec!["push", "-q", "origin", refspec.as_str()]
                };
                match git(dir, env, &args).await {
                    Ok(()) => {
                        // The remote now has this commit: don't show it as unpushed until the next fetch.
                        let refname = format!("refs/remotes/{target}");
                        let _ = git(dir, env, &["update-ref", &refname, "HEAD"]).await;
                    }
                    Err(e) => {
                        let rejected = e.to_string();
                        st.error = Some(if rejected.contains("non-fast-forward") || rejected.contains("fetch first") {
                            format!(
                                "{target} has commits this branch doesn't have: pull them in first, or force push \
                                 (that replaces them)"
                            )
                        } else {
                            format!("Couldn't push: {rejected}")
                        });
                    }
                }
            }
        }
        GitAction::Pull => match fetch_branch(dir, env, &branch).await {
            Ok(false) => st.error = Some(format!("{target} doesn't exist yet: push the branch first")),
            Ok(true) => {
                let message = format!("threadrun: merge {target}");
                if let Err(e) = git(dir, env, &["merge", "-q", "--no-edit", "-m", &message, &target]).await {
                    let files =
                        git_out(dir, env, &["diff", "--name-only", "--diff-filter=U"]).await.unwrap_or_default();
                    let _ = git(dir, env, &["merge", "--abort"]).await;
                    st.conflicts = files.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect();
                    st.error = Some(if st.conflicts.is_empty() {
                        format!("Couldn't merge {target}: {e}")
                    } else {
                        format!(
                            "Merging {target} conflicted, so the merge was undone. Ask the agent to merge it \
                             (it can resolve the conflicts) and then push."
                        )
                    });
                }
            }
            Err(e) => st.error = Some(format!("Couldn't reach origin: {e}")),
        },
    }
    let (error, conflicts) = (st.error.take(), std::mem::take(&mut st.conflicts));
    let mut done = local_git(dir);
    (done.error, done.conflicts) = (error, conflicts);
    done
}

/// The commit a stage started from: walk its first-parent chain and take the newest commit whose parents are all
/// ancestors of the stage's base commits (the start merge of several dependencies, or the default branch for a root
/// stage). An agent's own merge has a parent from its own work, so it isn't mistaken for the start.
async fn stage_start(dir: &Path, env: &[(String, String)], sha: &str, base: &[String], name: &str) -> Result<String> {
    let chain = git_out(dir, env, &["rev-list", "--first-parent", sha]).await?;
    for commit in chain.lines() {
        // The base commit itself (a single-parent stage) or the merge that combined several base commits.
        let mut ancestor = false;
        for base in base {
            if git(dir, env, &["merge-base", "--is-ancestor", commit, base]).await.is_ok() {
                ancestor = true;
                break;
            }
        }
        if ancestor {
            return Ok(commit.to_string());
        }
        let parents = git_out(dir, env, &["rev-list", "--parents", "-n", "1", commit]).await?;
        let parents: Vec<&str> = parents.split_whitespace().skip(1).collect();
        if parents.len() < 2 {
            continue;
        }
        let mut start = true;
        for parent in parents {
            let mut from_base = false;
            for base in base {
                if git(dir, env, &["merge-base", "--is-ancestor", parent, base]).await.is_ok() {
                    from_base = true;
                    break;
                }
            }
            if !from_base {
                start = false;
                break;
            }
        }
        if start {
            return Ok(commit.to_string());
        }
    }
    bail!("Couldn't find where \"{name}\" started")
}

/// Merges a factory run's selected stages onto a branch on origin. Each selected stage contributes only its own
/// commits (its changes since the stages it started from), applied in run order onto the remote branch: stages left
/// out are left out entirely, even when a later stage was built on them. Uses a scratch worktree so the stage's own
/// checkout and branch are untouched; a conflict is undone and reported, like a pull.
async fn merge_stages(
    work: &Path,
    env: &[(String, String)],
    login: bool,
    repo: Option<&str>,
    run: &Id,
    target: &str,
    stages: &[MergeStage],
) -> Kind {
    let dir = work.join("repo");
    let scratch = work.join("merge");
    let scratch_arg = scratch.to_string_lossy().to_string();
    let skipped: Vec<String> = stages.iter().filter(|s| !s.include).map(|s| s.name.clone()).collect();
    let mut branch = target.trim().to_string();
    let mut merged: Vec<String> = vec![];
    let mut conflicts: Vec<String> = vec![];
    let mut sha = String::new();
    let merge = async {
        ensure!(dir.join(".git").exists(), "The workspace has no git repository");
        if !login && repo.is_some_and(|r| r.contains("github.com")) {
            bail!("No GitHub login: connect GitHub in Settings → Accounts");
        }
        git(&dir, env, &["fetch", "-q", "origin"]).await.context("Couldn't reach origin")?;
        // The clone's default branch: a root stage started from it, whatever branch the merge targets.
        let mut default = git_out(&dir, env, &["symbolic-ref", "--short", "-q", "refs/remotes/origin/HEAD"])
            .await
            .ok()
            .map(|b| b.trim_start_matches("origin/").to_string())
            .filter(|b| !b.is_empty());
        if default.is_none() {
            for name in ["main", "master"] {
                let verify = format!("origin/{name}^{{commit}}");
                if git_out(&dir, env, &["rev-parse", "-q", "--verify", &verify]).await.is_ok() {
                    default = Some(name.to_string());
                    break;
                }
            }
        }
        if branch.is_empty() {
            branch = default.clone().unwrap_or_else(|| "main".to_string());
        }
        git(&dir, env, &["check-ref-format", "--branch", &branch])
            .await
            .with_context(|| format!("\"{branch}\" is not a valid branch name"))?;
        let remote = format!("origin/{branch}");
        git(&dir, env, &["rev-parse", "-q", "--verify", &format!("{remote}^{{commit}}")])
            .await
            .with_context(|| format!("origin has no branch \"{branch}\""))?;
        let _ = git(&dir, env, &["worktree", "remove", "--force", &scratch_arg]).await;
        let _ = std::fs::remove_dir_all(&scratch);
        git(&dir, env, &["worktree", "add", "--detach", &scratch_arg, &remote])
            .await
            .context("Couldn't check out the remote branch")?;
        let patch_file = work.join("merge.patch");
        for stage in stages.iter().filter(|s| s.include && !s.sha.is_empty()) {
            // Where the stage started: the base commits it was built on, or the project's default branch for a root
            // stage. Its change is the tree difference from there, so a later stage built on an excluded one does
            // not carry that one's files, and a merge the agent made (a conflict resolution) is included.
            let base: Vec<String> = if stage.base.is_empty() {
                vec![format!("origin/{}", default.as_deref().unwrap_or("main"))]
            } else {
                stage.base.clone()
            };
            let start = stage_start(&dir, env, &stage.sha, &base, &stage.name).await?;
            let patch = git_bytes(&dir, env, &["diff", "--binary", start.as_str(), stage.sha.as_str()]).await?;
            if patch.is_empty() {
                continue;
            }
            tokio::fs::write(&patch_file, &patch).await?;
            if let Err(e) = git(&scratch, env, &["apply", "--index", "--3way", &patch_file.to_string_lossy()]).await {
                conflicts = git_out(&scratch, env, &["diff", "--name-only", "--diff-filter=U"])
                    .await
                    .unwrap_or_default()
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(String::from)
                    .collect();
                if conflicts.is_empty() {
                    bail!("Couldn't apply \"{}\": {e}", stage.name);
                }
                bail!("Merging \"{}\" conflicted", stage.name);
            }
            if git(&scratch, env, &["diff", "--cached", "--quiet"]).await.is_ok() {
                continue;
            }
            git(&scratch, env, &["commit", "-qm", &format!("threadrun: {} handoff", stage.name)]).await?;
            merged.push(stage.name.clone());
        }
        let _ = std::fs::remove_file(&patch_file);
        sha = git_out(&scratch, env, &["rev-parse", "HEAD"]).await?;
        let remote_now = git_out(&dir, env, &["rev-parse", &format!("{remote}^{{commit}}")]).await.unwrap_or_default();
        if sha != remote_now {
            let refspec = format!("HEAD:refs/heads/{branch}");
            if let Err(e) = git(&scratch, env, &["push", "-q", "origin", &refspec]).await {
                let why = e.to_string();
                bail!(
                    "Couldn't push to origin/{branch}: {}",
                    if why.contains("non-fast-forward") || why.contains("fetch first") {
                        "it moved while the merge ran; try again".to_string()
                    } else {
                        why
                    }
                );
            }
        }
        Ok(())
    };
    let merge = match tokio::time::timeout(std::time::Duration::from_secs(600), merge).await {
        Ok(result) => result,
        Err(_) => Err(anyhow::anyhow!("The merge took too long and was stopped")),
    };
    let _ = git(&dir, env, &["worktree", "remove", "--force", &scratch_arg]).await;
    let _ = std::fs::remove_dir_all(&scratch);
    let _ = git(&dir, env, &["worktree", "prune"]).await;
    Kind::Merged {
        run: run.clone(),
        branch,
        sha,
        merged,
        skipped,
        error: merge.err().map(|e| format!("{e:#}")),
        conflicts,
    }
}

fn now_ms() -> u64 {
    std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git_at(cwd: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(cwd)
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// A project whose remote `main` has `base.txt`, and two stages on branches: "a" adds `a.txt`, then "b" is
    /// built on "a" and adds `b.txt` (the usual pipeline shape).
    fn merge_fixture(name: &str) -> (PathBuf, PathBuf, String, String) {
        let work = std::env::temp_dir().join(format!("sandboxd-{name}-{}", now_ms()));
        let origin = work.join("origin.git");
        let seed = work.join("seed");
        std::fs::create_dir_all(&work).unwrap();
        git_at(&work, &["init", "--bare", origin.to_str().unwrap()]);
        git_at(&work, &["clone", origin.to_str().unwrap(), seed.to_str().unwrap()]);
        git_at(&seed, &["checkout", "-b", "main"]);
        std::fs::write(seed.join("base.txt"), "base\n").unwrap();
        git_at(&seed, &["add", "-A"]);
        git_at(&seed, &["commit", "-qm", "base"]);
        git_at(&seed, &["push", "-q", "origin", "main"]);
        git_at(&origin, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        let repo = work.join("repo");
        git_at(&work, &["clone", "-q", origin.to_str().unwrap(), repo.to_str().unwrap()]);
        git_at(&repo, &["checkout", "-qB", "factory/run/a", "main"]);
        std::fs::write(repo.join("a.txt"), "a\n").unwrap();
        git_at(&repo, &["add", "-A"]);
        git_at(&repo, &["commit", "-qm", "threadrun: a handoff"]);
        let a = git_at(&repo, &["rev-parse", "HEAD"]);
        git_at(&repo, &["push", "-q", "origin", "factory/run/a"]);
        git_at(&repo, &["checkout", "-qB", "factory/run/b", "factory/run/a"]);
        std::fs::write(repo.join("b.txt"), "b\n").unwrap();
        git_at(&repo, &["add", "-A"]);
        git_at(&repo, &["commit", "-qm", "threadrun: b handoff"]);
        let b = git_at(&repo, &["rev-parse", "HEAD"]);
        git_at(&repo, &["push", "-q", "origin", "factory/run/b"]);
        git_at(&repo, &["checkout", "-q", "main"]);
        (work, origin, a, b)
    }

    fn merge_env() -> Vec<(String, String)> {
        ["GIT_AUTHOR_NAME", "GIT_AUTHOR_EMAIL", "GIT_COMMITTER_NAME", "GIT_COMMITTER_EMAIL"]
            .into_iter()
            .map(|k| (k.into(), if k.ends_with("EMAIL") { "test@example.com".into() } else { "test".into() }))
            .collect()
    }

    fn merge_stage(name: &str, sha: &str, base: &[&str], include: bool) -> MergeStage {
        MergeStage { name: name.into(), sha: sha.into(), base: base.iter().map(|b| (*b).into()).collect(), include }
    }

    fn merged(kind: Kind) -> (Vec<String>, Vec<String>, Option<String>) {
        match kind {
            Kind::Merged { merged, skipped, error, .. } => (merged, skipped, error),
            other => panic!("expected a merge result, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn merges_selected_stages_onto_the_remote_branch() {
        let (work, origin, a, b) = merge_fixture("merge-all");
        let stages = [merge_stage("a", &a, &[], true), merge_stage("b", &b, &[&a], true)];
        let env = merge_env();
        let kind = merge_stages(&work, &env, false, None, &Id::new("run").unwrap(), "main", &stages).await;
        assert_eq!(merged(kind), (vec!["a".into(), "b".into()], vec![], None));
        assert_eq!(git_at(&origin, &["show", "main:a.txt"]), "a");
        assert_eq!(git_at(&origin, &["show", "main:b.txt"]), "b");
        let _ = std::fs::remove_dir_all(work);
    }

    /// Two parallel stages from `main`, then a stage that started from a merge of both (as `start_from` does).
    fn merge_multi_fixture(name: &str) -> (PathBuf, PathBuf, String, String, String) {
        let work = std::env::temp_dir().join(format!("sandboxd-{name}-{}", now_ms()));
        let origin = work.join("origin.git");
        let seed = work.join("seed");
        std::fs::create_dir_all(&work).unwrap();
        git_at(&work, &["init", "--bare", origin.to_str().unwrap()]);
        git_at(&work, &["clone", origin.to_str().unwrap(), seed.to_str().unwrap()]);
        git_at(&seed, &["checkout", "-b", "main"]);
        std::fs::write(seed.join("base.txt"), "base\n").unwrap();
        git_at(&seed, &["add", "-A"]);
        git_at(&seed, &["commit", "-qm", "base"]);
        git_at(&seed, &["push", "-q", "origin", "main"]);
        git_at(&origin, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        let repo = work.join("repo");
        git_at(&work, &["clone", "-q", origin.to_str().unwrap(), repo.to_str().unwrap()]);
        let stage = |branch: &str, file: &str, body: &str| {
            git_at(&repo, &["checkout", "-qB", branch, "main"]);
            std::fs::write(repo.join(file), body).unwrap();
            git_at(&repo, &["add", "-A"]);
            git_at(&repo, &["commit", "-qm", &format!("threadrun: {file} handoff")]);
            let sha = git_at(&repo, &["rev-parse", "HEAD"]);
            git_at(&repo, &["push", "-q", "origin", branch]);
            sha
        };
        let a = stage("factory/run/a", "a.txt", "a\n");
        let c = stage("factory/run/c", "c.txt", "c\n");
        git_at(&repo, &["checkout", "-qB", "factory/run/d", &a]);
        git_at(&repo, &["merge", "-q", "--no-edit", "-m", "threadrun: merge c", &c]);
        std::fs::write(repo.join("d.txt"), "d\n").unwrap();
        git_at(&repo, &["add", "-A"]);
        git_at(&repo, &["commit", "-qm", "threadrun: d handoff"]);
        let d = git_at(&repo, &["rev-parse", "HEAD"]);
        git_at(&repo, &["push", "-q", "origin", "factory/run/d"]);
        git_at(&repo, &["checkout", "-q", "main"]);
        (work, origin, a, c, d)
    }

    #[tokio::test]
    async fn merges_a_stage_that_started_from_two_dependencies() {
        let (work, origin, a, c, d) = merge_multi_fixture("merge-multi");
        let stages =
            [merge_stage("a", &a, &[], true), merge_stage("c", &c, &[], true), merge_stage("d", &d, &[&a, &c], true)];
        let env = merge_env();
        let kind = merge_stages(&work, &env, false, None, &Id::new("run").unwrap(), "main", &stages).await;
        assert_eq!(merged(kind), (vec!["a".into(), "c".into(), "d".into()], vec![], None));
        for (file, body) in [("a.txt", "a"), ("c.txt", "c"), ("d.txt", "d")] {
            assert_eq!(git_at(&origin, &["show", &format!("main:{file}")]), body);
        }
        let _ = std::fs::remove_dir_all(work);
    }

    #[tokio::test]
    async fn a_merge_stage_does_not_carry_an_excluded_dependency() {
        let (work, origin, a, c, d) = merge_multi_fixture("merge-multi-skip");
        let stages =
            [merge_stage("a", &a, &[], true), merge_stage("c", &c, &[], false), merge_stage("d", &d, &[&a, &c], true)];
        let env = merge_env();
        let kind = merge_stages(&work, &env, false, None, &Id::new("run").unwrap(), "main", &stages).await;
        assert_eq!(merged(kind), (vec!["a".into(), "d".into()], vec!["c".into()], None));
        assert_eq!(git_at(&origin, &["show", "main:a.txt"]), "a");
        assert_eq!(git_at(&origin, &["show", "main:d.txt"]), "d");
        assert!(
            std::process::Command::new("git")
                .args(["show", "main:c.txt"])
                .current_dir(&origin)
                .output()
                .is_ok_and(|o| !o.status.success()),
            "the left-out parallel stage is not on the branch"
        );
        let _ = std::fs::remove_dir_all(work);
    }

    #[tokio::test]
    async fn a_root_stage_does_not_carry_unrelated_default_branch_commits() {
        // The project's default branch owns an extra commit that the merge target does not have. A root stage
        // started from the default branch; its own work must not drag that unrelated commit onto the target.
        let work = std::env::temp_dir().join(format!("sandboxd-merge-root-{}", now_ms()));
        let origin = work.join("origin.git");
        let seed = work.join("seed");
        std::fs::create_dir_all(&work).unwrap();
        git_at(&work, &["init", "--bare", origin.to_str().unwrap()]);
        git_at(&work, &["clone", origin.to_str().unwrap(), seed.to_str().unwrap()]);
        git_at(&seed, &["checkout", "-b", "main"]);
        std::fs::write(seed.join("base.txt"), "base\n").unwrap();
        git_at(&seed, &["add", "-A"]);
        git_at(&seed, &["commit", "-qm", "base"]);
        git_at(&seed, &["push", "-q", "origin", "main"]);
        git_at(&seed, &["checkout", "-b", "release"]);
        git_at(&seed, &["push", "-q", "origin", "release"]);
        git_at(&origin, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        git_at(&seed, &["checkout", "-q", "main"]);
        std::fs::write(seed.join("unrelated.txt"), "main only\n").unwrap();
        git_at(&seed, &["add", "-A"]);
        git_at(&seed, &["commit", "-qm", "main only"]);
        git_at(&seed, &["push", "-q", "origin", "main"]);
        let repo = work.join("repo");
        git_at(&work, &["clone", "-q", origin.to_str().unwrap(), repo.to_str().unwrap()]);
        git_at(&repo, &["checkout", "-qB", "factory/run/a", "main"]);
        std::fs::write(repo.join("stage.txt"), "stage\n").unwrap();
        git_at(&repo, &["add", "-A"]);
        git_at(&repo, &["commit", "-qm", "threadrun: a handoff"]);
        let sha = git_at(&repo, &["rev-parse", "HEAD"]);
        git_at(&repo, &["push", "-q", "origin", "factory/run/a"]);
        let stages = [merge_stage("a", &sha, &[], true)];
        let env = merge_env();
        let kind = merge_stages(&work, &env, false, None, &Id::new("run").unwrap(), "release", &stages).await;
        assert_eq!(merged(kind), (vec!["a".into()], vec![], None));
        assert_eq!(git_at(&origin, &["show", "release:stage.txt"]), "stage");
        assert!(
            std::process::Command::new("git")
                .args(["show", "release:unrelated.txt"])
                .current_dir(&origin)
                .output()
                .is_ok_and(|o| !o.status.success()),
            "the default branch's unrelated commit is not replayed onto release"
        );
        let _ = std::fs::remove_dir_all(work);
    }

    #[tokio::test]
    async fn leaves_a_stage_out_even_when_a_later_stage_was_built_on_it() {
        let (work, origin, a, b) = merge_fixture("merge-skip");
        let stages = [merge_stage("a", &a, &[], false), merge_stage("b", &b, &[&a], true)];
        let env = merge_env();
        let kind = merge_stages(&work, &env, false, None, &Id::new("run").unwrap(), "main", &stages).await;
        assert_eq!(merged(kind), (vec!["b".into()], vec!["a".into()], None));
        assert_eq!(git_at(&origin, &["show", "main:b.txt"]), "b");
        assert!(
            std::process::Command::new("git")
                .args(["show", "main:a.txt"])
                .current_dir(&origin)
                .output()
                .is_ok_and(|o| !o.status.success()),
            "the left-out stage's file is not on the remote branch"
        );
        let _ = std::fs::remove_dir_all(work);
    }

    #[test]
    fn indexes_the_workspace_for_the_file_explorer() {
        let work = std::env::temp_dir().join(format!("sandboxd-index-{}", now_ms()));
        let repo = work.join("repo");
        for (path, body) in
            [("index.html", "<h1>hi</h1>"), ("src/app.js", "x"), ("node_modules/m/i.js", "y"), (".git/HEAD", "z")]
        {
            std::fs::create_dir_all(repo.join(path).parent().unwrap()).unwrap();
            std::fs::write(repo.join(path), body).unwrap();
        }
        std::fs::create_dir_all(work.join(".threadrun")).unwrap();
        write_index(&repo);
        let files: Vec<(String, u64, u64)> =
            serde_json::from_slice(&std::fs::read(work.join(".threadrun/files.json")).unwrap()).unwrap();
        let names: Vec<(&str, u64)> = files.iter().map(|f| (f.0.as_str(), f.1)).collect();
        assert_eq!(names, [("index.html", 11), ("src/app.js", 1)]);
        assert!(files[0].2 > 1_700_000_000_000, "modification time in ms");
        let _ = std::fs::remove_dir_all(work);
    }

    #[test]
    fn recap_restores_the_task_after_a_restart() {
        let t = Id::new("t").unwrap();
        let ev = |kind| Event { thread: t.clone(), seq: 1, at_ms: 0, kind };
        let log = [
            ev(Kind::User("Review the latest commit, output an HTML report".into())),
            ev(Kind::Text("Looking at ".into())),
            ev(Kind::Text("the diff.".into())),
            ev(Kind::User("retry".into())),
        ];
        let r = recap(&log, &t).unwrap();
        assert!(r.contains("output an HTML report") && r.contains("Looking at the diff."), "{r}");
        assert!(r.contains("(no reply: the turn was interrupted)"));
        assert_eq!(recap(&[], &t), None);
    }

    #[test]
    fn opencode_logins_become_database_rows() {
        let auth =
            r#"{"opencode-go":{"type":"api","key":"oc_sk_a'b"},"github-copilot":{"type":"oauth","refresh":"r"}}"#;
        let sql = super::credential_sql(auth, 7).expect("rows");
        assert!(sql.contains("values ('opencode-go', 'opencode-go', 'opencode-go', '"), "{sql}");
        assert!(sql.contains(r#""key":"oc_sk_a''b""#), "a key, with its quote escaped: {sql}");
        assert!(sql.contains(r#""type":"oauth""#), "a sign-in passes through: {sql}");
        assert!(sql.contains(", 1, 7, 7);"), "{sql}");
        assert_eq!(super::credential_sql("{}", 7), None);
        assert_eq!(super::credential_sql("nonsense", 7), None);
    }

    #[tokio::test]
    async fn logins_are_written_again_into_a_restored_workspace() {
        use std::os::unix::fs::PermissionsExt;
        let home = std::env::temp_dir().join(format!("sandboxd-logins-{}", now_ms()));
        let mut env = vec![
            ("CODEX_AUTH_JSON".to_string(), "{\"codex\":1}".to_string()),
            ("OPENCODE_AUTH_JSON".to_string(), "{\"openai\":{}}".to_string()),
            ("OTHER".to_string(), "x".to_string()),
        ];
        harness_logins(&mut env, &home).await.unwrap();
        for (file, body) in
            [(".codex/auth.json", "{\"codex\":1}"), (".local/share/opencode/auth.json", "{\"openai\":{}}")]
        {
            let path = home.join(file);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), body);
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
            assert!(threadrun_core::security::is_credential(Path::new("work").join(file).as_path()), "never archived");
        }
        let codex_home = home.join(".codex").display().to_string();
        assert_eq!(env, [("OTHER".to_string(), "x".to_string()), ("CODEX_HOME".to_string(), codex_home)]);
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn profile_files_stay_inside_home() {
        let home = std::env::temp_dir().join(format!("sandboxd-home-{}", now_ms()));
        let file = |p: &str| vec![(p.to_string(), b"x".to_vec())];
        assert_eq!(install(&home, &file(".claude/skills/a/SKILL.md")).unwrap(), 1);
        assert!(home.join(".claude/skills/a/SKILL.md").exists());
        assert!(install(&home, &file("../escape")).is_err());
        assert!(install(&home, &file("/etc/passwd")).is_err());
        let _ = std::fs::remove_dir_all(home);
    }

    /// The folder holding the fake agent: next to the test binaries (cargo's `deps`, or a `build/…/out` layout on
    /// runners that put them there). `cargo test` builds it as a test harness; the binary itself needs a
    /// `cargo build -p threadrun-runner`.
    fn agent_dir() -> PathBuf {
        let name = format!("fake-agent{}", std::env::consts::EXE_SUFFIX);
        let mut dir = std::env::current_exe().expect("the test binary's path");
        for _ in 0..8 {
            dir.pop();
            if dir.join(&name).is_file() {
                return dir;
            }
        }
        panic!("build the test agent first: cargo build -p threadrun-runner");
    }

    #[tokio::test]
    async fn a_turn_cut_off_mid_edit_is_restored_and_resumed() {
        let bins = agent_dir();
        let work = std::env::temp_dir().join(format!("sandboxd-durable-{}", now_ms()));
        std::fs::create_dir_all(work.join("repo")).unwrap();
        std::fs::write(work.join("repo/f.txt"), "a\n").unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/sandbox", listener.local_addr().unwrap());
        let sb = Sandbox::new(work.clone()).unwrap();
        tokio::spawn(async move { dial(sb, &url, "tok").await });
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        let t = Id::new("t1").unwrap();
        let path = format!("{}:{}", bins.display(), std::env::var("PATH").unwrap_or_default());
        let send =
            |id: &str, body: Cmd| Message::Binary(encode(&Command { id: Id::new(id).unwrap(), body }).unwrap().into());
        let claim = Cmd::Claim {
            thread: t.clone(),
            harness: "fake".into(),
            repo: None,
            env: vec![("PATH".into(), path)],
            options: vec![],
            profile: Profile::default(),
        };
        ws.send(send("c1", claim)).await.unwrap();
        let mut kinds = vec![];
        async fn next<S: Stream<Item = Result<Message, WsError>> + Unpin>(
            ws: &mut S,
            kinds: &mut Vec<Kind>,
            until: &dyn Fn(&Kind) -> bool,
        ) {
            loop {
                let frame = tokio::time::timeout(std::time::Duration::from_secs(20), ws.next()).await.unwrap();
                if let Ok(Msg::Event(ev)) = decode::<Msg>(&frame.unwrap().unwrap().into_data()) {
                    let done = until(&ev.kind);
                    kinds.push(ev.kind);
                    if done {
                        return;
                    }
                }
            }
        }
        next(&mut ws, &mut kinds, &|k| *k == Kind::State(ThreadState::Idle)).await;
        let prompt = Cmd::Prompt { thread: t.clone(), text: "die mid-edit".into(), attachments: vec![] };
        ws.send(send("p1", prompt)).await.unwrap();
        next(&mut ws, &mut kinds, &|k| matches!(k, Kind::TurnEnd(_))).await;
        assert_eq!(std::fs::read_to_string(work.join("repo/f.txt")).unwrap(), "a\n", "the half-done edit is undone");
        assert!(kinds.contains(&Kind::User(durable::RESUME_TEXT.into())), "{kinds:?}");
        assert!(kinds.iter().any(|k| matches!(k, Kind::Note(n) if n.contains("attempt 1 of 2"))));
        assert!(kinds.iter().any(|k| matches!(k, Kind::Log(l) if l.starts_with("Restored the workspace"))));
        assert!(!kinds.contains(&Kind::State(ThreadState::Failed)), "a resumed turn never shows as failed");
        assert!(!kinds.iter().any(|k| matches!(k, Kind::Note(n) if n == BROKEN_NOTE)));
        let _ = std::fs::remove_dir_all(&work);
    }

    #[tokio::test]
    async fn dials_out_claims_and_replays_after_reconnect() {
        let work = std::env::temp_dir().join(format!("sandboxd-test-{}", now_ms()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/sandbox", listener.local_addr().unwrap());
        let sb = Sandbox::new(work.clone()).unwrap();
        tokio::spawn(async move { dial(sb, &url, "tok").await });

        let claim = |id: &str| {
            let body = Cmd::Claim {
                thread: Id::new("t1").unwrap(),
                harness: "nope".into(),
                repo: None,
                env: vec![],
                options: vec![],
                profile: Profile::default(),
            };
            Message::Binary(encode(&Command { id: Id::new(id).unwrap(), body }).unwrap().into())
        };
        for (id, expected_events) in [("r1", 2), ("r2", 4)] {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            ws.send(claim(id)).await.unwrap();
            let (mut events, mut acked) = (vec![], false);
            while !acked || events.len() < expected_events {
                let frame = tokio::time::timeout(std::time::Duration::from_secs(5), ws.next()).await.unwrap();
                match decode::<Msg>(&frame.unwrap().unwrap().into_data()).unwrap() {
                    Msg::Ack { ok, error, .. } => {
                        assert!(!ok && error.unwrap().contains("unknown harness"));
                        acked = true;
                    }
                    Msg::Event(ev) => events.push(ev.seq),
                    Msg::Hello { .. }
                    | Msg::Loops(_)
                    | Msg::Files { .. }
                    | Msg::File { .. }
                    | Msg::Changes { .. }
                    | Msg::Runtime(_)
                    | Msg::Phone { .. } => {}
                    _ => {}
                }
            }
            // After redialing, the claim replays the logged error + failed state (seq 1-2) and appends two more.
            assert_eq!(events, (1..=expected_events as u64).collect::<Vec<_>>());
        }
        let _ = std::fs::remove_dir_all(work);
    }

    #[test]
    fn reads_model_errors_from_opencodes_log() {
        let line = r#"timestamp=2026-11-06T13:14:41.936Z level=ERROR run=a8 message="stream error" providerID=opencode modelID=big-pickle error.error="AI_APICallError: Free usage limit reached. Subscribe to keep going: https://opencode.ai/go""#;
        assert_eq!(
            model_error(line).as_deref(),
            Some("Free usage limit reached. Subscribe to keep going: https://opencode.ai/go")
        );
        assert!(model_error("timestamp=x level=INFO message=stream providerID=opencode").is_none());
        let mcp = r#"timestamp=x level=WARN run=1 message="server unavailable" key=deepwiki type=remote status=failed"#;
        assert_eq!(mcp_failure(mcp).as_deref(), Some("MCP server deepwiki failed to connect"));
        let auth = r#"timestamp=x level=WARN message="server unavailable" key=weather type=remote status=needs_auth"#;
        assert!(mcp_failure(auth).unwrap().starts_with("MCP server weather needs authentication"));
    }

    #[test]
    fn diffs_everything_the_thread_changed_since_it_started() {
        let work = std::env::temp_dir().join(format!("tr-changes-{}-{}", std::process::id(), now_ms()));
        let repo = work.join("repo");
        std::fs::create_dir_all(work.join(".threadrun")).unwrap();
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        git(&["init", "-q"]);
        std::fs::write(repo.join("a.txt"), "one\ntwo\n").unwrap();
        std::fs::write(repo.join("gone.txt"), "bye\n").unwrap();
        std::fs::write(repo.join("b.txt"), "keep\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-qm", "base"]);
        std::fs::write(work.join(".threadrun/base"), git(&["rev-parse", "HEAD"])).unwrap();
        // The agent commits one change and leaves the rest uncommitted.
        std::fs::write(repo.join("a.txt"), "one\n2\n").unwrap();
        git(&["commit", "-qam", "agent"]);
        std::fs::write(repo.join("b.txt"), "keep\nmore\n").unwrap();
        std::fs::remove_file(repo.join("gone.txt")).unwrap();
        std::fs::write(repo.join("new.md"), "# new\n").unwrap();
        write_changes(&repo);
        let diff = std::fs::read_to_string(work.join(".threadrun/changes.diff")).unwrap();
        for want in ["+++ b/a.txt", "-two", "+2", "+++ b/b.txt", "+more", "deleted file mode", "+++ b/new.md", "+# new"]
        {
            assert!(diff.contains(want), "{want} missing in:\n{diff}");
        }
        let _ = std::fs::remove_dir_all(work);
    }

    #[test]
    fn lists_installed_skills() {
        let f = |p: &str| (p.to_string(), vec![]);
        let files = [
            f(".claude/skills/pdf/SKILL.md"),
            f(".claude/skills/pdf/forms.md"),
            f(".config/opencode/skill/review/SKILL.md"),
            f(".claude/CLAUDE.md"),
        ];
        assert_eq!(skill_names(&files), ["pdf", "review"]);
    }

    /// Scratch space under the target dir, not the system temp dir.
    fn scratch(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../../target/test-work/{name}-{}", now_ms()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sh(dir: &Path, args: &[&str]) -> String {
        let out =
            std::process::Command::new("git").args(args).envs(git_env(&[], false)).current_dir(dir).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// A stage's checkout of `origin`, on its own branch, starting from `base`.
    async fn stage(root: &Path, origin: &Path, name: &str, base: &str) -> (PathBuf, Option<String>, HandoffTo) {
        let dir = root.join(name);
        sh(root, &["clone", "-q", origin.to_str().unwrap(), name]);
        let env = git_env(&[], false);
        let branch = format!("factory/r1/{name}");
        let note = if base.is_empty() {
            sh(&dir, &["checkout", "-qB", &branch]);
            None
        } else {
            start_from(&dir, &env, &branch, base).await.unwrap()
        };
        let h =
            HandoffTo { dir: dir.clone(), env, branch, run: Id::new("r1").unwrap(), stage: name.into(), no_push: None };
        (dir, note, h)
    }

    fn handed(k: Kind) -> (String, String, Option<String>) {
        match k {
            Kind::HandoffReady { sha, branch, error, .. } => (sha, branch, error),
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn stages_hand_off_exact_commits_on_their_own_branches_and_merge_them() {
        let root = scratch("handoff");
        let origin = root.join("origin.git");
        sh(&root, &["init", "-q", "--bare", "origin.git"]);
        sh(&root, &["clone", "-q", "origin.git", "seed"]);
        std::fs::write(root.join("seed/README"), "base\n").unwrap();
        sh(&root.join("seed"), &["add", "-A"]);
        sh(&root.join("seed"), &["commit", "-qm", "base"]);
        sh(&root.join("seed"), &["push", "-q", "origin", "HEAD"]);

        // Parallel builders push to their own branches: neither overwrites the other.
        let (a, _, ha) = stage(&root, &origin, "a", "").await;
        std::fs::write(a.join("a.txt"), "a\n").unwrap();
        let (sha_a, branch_a, err) = handed(hand_off(&ha).await);
        assert_eq!((branch_a.as_str(), err), ("factory/r1/a", None));
        let (b, _, hb) = stage(&root, &origin, "b", "").await;
        std::fs::write(b.join("b.txt"), "b\n").unwrap();
        let (sha_b, branch_b, _) = handed(hand_off(&hb).await);
        assert_eq!(sh(&root, &["--git-dir", origin.to_str().unwrap(), "rev-parse", "factory/r1/a"]), sha_a);
        assert_eq!(sh(&root, &["--git-dir", origin.to_str().unwrap(), "rev-parse", "factory/r1/b"]), sha_b);

        // Handing off again (a retry) adds no commit.
        let count = sh(&a, &["rev-list", "--count", "HEAD"]);
        assert_eq!(handed(hand_off(&ha).await).0, sha_a);
        assert_eq!(sh(&a, &["rev-list", "--count", "HEAD"]), count);

        // The integration stage starts from a merge of exactly both commits.
        let base = format!("{sha_a}:{branch_a} {sha_b}:{branch_b}");
        let (c, note, _) = stage(&root, &origin, "c", &base).await;
        assert_eq!(note, None);
        assert!(c.join("a.txt").exists() && c.join("b.txt").exists());
        let parents = sh(&c, &["rev-list", "--parents", "-n", "1", "HEAD"]);
        assert!(parents.contains(&sha_a) && parents.contains(&sha_b), "{parents}");
        assert_eq!(sh(&c, &["rev-parse", "--abbrev-ref", "HEAD"]), "factory/r1/c");

        // Conflicting builders: the merge is undone and the agent is told which commit to merge.
        let (d, _, hd) = stage(&root, &origin, "d", "").await;
        std::fs::write(d.join("README"), "d\n").unwrap();
        let (sha_d, branch_d, _) = handed(hand_off(&hd).await);
        let (e, _, he) = stage(&root, &origin, "e", "").await;
        std::fs::write(e.join("README"), "e\n").unwrap();
        let (sha_e, branch_e, _) = handed(hand_off(&he).await);
        let (f, note, _) = stage(&root, &origin, "f", &format!("{sha_d}:{branch_d} {sha_e}:{branch_e}")).await;
        assert!(note.unwrap().contains(&sha_e));
        assert_eq!(std::fs::read_to_string(f.join("README")).unwrap(), "d\n");
        assert!(!f.join(".git/MERGE_HEAD").exists(), "no merge left half done");

        // A commit that isn't in the repository is an error, not a silent fresh start.
        let missing = format!("{}:factory/r1/nope", "0".repeat(40));
        let g = root.join("g");
        sh(&root, &["clone", "-q", origin.to_str().unwrap(), "g"]);
        assert!(start_from(&g, &git_env(&[], false), "factory/r1/g", &missing).await.is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn a_failed_push_is_reported_and_retried_without_a_new_commit() {
        let root = scratch("push-fail");
        let origin = root.join("origin.git");
        sh(&root, &["init", "-q", "--bare", "origin.git"]);
        let (dir, _, mut h) = stage(&root, &origin, "a", "").await;
        std::fs::write(dir.join("x.txt"), "x\n").unwrap();
        sh(&dir, &["remote", "set-url", "origin", root.join("gone.git").to_str().unwrap()]);
        let (sha, branch, error) = handed(hand_off(&h).await);
        assert!(error.is_some() && branch.is_empty() && !sha.is_empty());
        assert_eq!(handed(hand_off(&h).await).0, sha, "the retry pushes the same commit");
        sh(&dir, &["remote", "set-url", "origin", origin.to_str().unwrap()]);
        assert_eq!(handed(hand_off(&h).await), (sha.clone(), "factory/r1/a".into(), None));
        assert_eq!(sh(&root, &["--git-dir", origin.to_str().unwrap(), "rev-parse", "factory/r1/a"]), sha);

        // Without a login there is no push attempt, and the reason is clear.
        std::fs::write(dir.join("y.txt"), "y\n").unwrap();
        h.no_push = Some("No GitHub login".into());
        assert_eq!(handed(hand_off(&h).await).2.as_deref(), Some("No GitHub login"));
        // Without a repository there is nothing to hand off.
        h.dir = root.join("plain");
        std::fs::create_dir_all(&h.dir).unwrap();
        assert_eq!(handed(hand_off(&h).await), (String::new(), String::new(), None));
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn git_sync_publishes_pushes_merges_and_reports_conflicts() {
        let root = scratch("git-sync");
        let origin = root.join("origin.git");
        sh(&root, &["init", "-q", "--bare", "origin.git"]);
        sh(&root, &["clone", "-q", "origin.git", "seed"]);
        std::fs::write(root.join("seed/README"), "base\n").unwrap();
        sh(&root.join("seed"), &["add", "-A"]);
        sh(&root.join("seed"), &["commit", "-qm", "base"]);
        sh(&root.join("seed"), &["push", "-q", "origin", "HEAD"]);
        // The thread's checkout, on its own branch.
        sh(&root, &["clone", "-q", "origin.git", "repo"]);
        let dir = root.join("repo");
        sh(&dir, &["checkout", "-qB", "thread/t1"]);
        let env = git_env(&[], false);

        // Not on origin yet: nothing ahead or behind, and no upstream.
        let st = sync_git(&dir, &env, GitAction::Fetch, false, None).await;
        assert_eq!(st.branch, "thread/t1");
        assert_eq!((st.upstream.as_str(), st.ahead, st.behind), ("", 0, 0));
        assert_eq!(st.error, None);

        // A commit here: publishing it makes the branch and its upstream agree.
        std::fs::write(dir.join("b.txt"), "b\n").unwrap();
        sh(&dir, &["add", "-A"]);
        sh(&dir, &["commit", "-qm", "b"]);
        let st = sync_git(&dir, &env, GitAction::Push { force: false }, false, None).await;
        assert_eq!(st.error, None);
        assert_eq!((st.upstream.as_str(), st.ahead, st.behind), ("origin/thread/t1", 0, 0));
        let pushed = sh(&root, &["--git-dir", origin.to_str().unwrap(), "rev-parse", "thread/t1"]);
        assert_eq!(pushed, sh(&dir, &["rev-parse", "HEAD"]));

        // Someone else pushes: fetch reports it, pull merges it in.
        sh(&root, &["clone", "-q", "-b", "thread/t1", "origin.git", "other"]);
        let other = root.join("other");
        std::fs::write(other.join("c.txt"), "c\n").unwrap();
        sh(&other, &["add", "-A"]);
        sh(&other, &["commit", "-qm", "c"]);
        sh(&other, &["push", "-q", "origin", "HEAD:refs/heads/thread/t1"]);
        let st = sync_git(&dir, &env, GitAction::Fetch, false, None).await;
        assert_eq!((st.ahead, st.behind), (0, 1));
        let st = sync_git(&dir, &env, GitAction::Pull, false, None).await;
        assert_eq!(st.error, None);
        assert!(dir.join("c.txt").exists());
        assert_eq!((st.ahead, st.behind), (0, 0));

        // Both sides change the same file: the merge is undone and the file is reported.
        std::fs::write(dir.join("c.txt"), "ours\n").unwrap();
        sh(&dir, &["add", "-A"]);
        sh(&dir, &["commit", "-qm", "ours"]);
        std::fs::write(other.join("c.txt"), "theirs\n").unwrap();
        sh(&other, &["add", "-A"]);
        sh(&other, &["commit", "-qm", "theirs"]);
        sh(&other, &["push", "-q", "origin", "HEAD:refs/heads/thread/t1"]);
        let st = sync_git(&dir, &env, GitAction::Pull, false, None).await;
        assert_eq!(st.conflicts, ["c.txt"]);
        assert!(st.error.as_deref().is_some_and(|e| e.contains("undone")), "{:?}", st.error);
        assert_eq!(std::fs::read_to_string(dir.join("c.txt")).unwrap(), "ours\n");
        assert!(!dir.join(".git/MERGE_HEAD").exists(), "no merge left half done");

        // Diverged: a plain push is refused and says how to proceed; a force push replaces the remote branch.
        let st = sync_git(&dir, &env, GitAction::Push { force: false }, false, None).await;
        assert!(st.error.as_deref().is_some_and(|e| e.contains("force push")), "{:?}", st.error);
        let st = sync_git(&dir, &env, GitAction::Push { force: true }, false, None).await;
        assert_eq!(st.error, None);
        let pushed = sh(&root, &["--git-dir", origin.to_str().unwrap(), "rev-parse", "thread/t1"]);
        assert_eq!(pushed, sh(&dir, &["rev-parse", "HEAD"]));

        // A GitHub project without the login says what to connect instead of failing at the prompt.
        let st = sync_git(&dir, &env, GitAction::Push { force: false }, false, Some("https://github.com/a/b")).await;
        assert!(st.error.as_deref().is_some_and(|e| e.contains("GitHub login")), "{:?}", st.error);

        // No repository: nothing to sync, and it says so.
        let plain = root.join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        let st = sync_git(&plain, &env, GitAction::Fetch, false, None).await;
        assert!(st.error.as_deref().is_some_and(|e| e.contains("no repository")), "{:?}", st.error);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn the_handoff_is_logged_before_the_turn_ends() {
        let work = scratch("order");
        let sb = Sandbox::new(work.clone()).unwrap();
        let t = Id::new("r1-0").unwrap();
        *sb.handoff.lock().unwrap() = Some(HandoffTo {
            dir: work.join("repo"),
            env: vec![],
            branch: "factory/r1/a".into(),
            run: Id::new("r1").unwrap(),
            stage: "a".into(),
            no_push: None,
        });
        // The harness and the sandbox number events independently; the log never repeats a seq.
        for (seq, kind) in
            [(1, Kind::User("go".into())), (1, Kind::Log("x".into())), (2, Kind::TurnEnd("end_turn".into()))]
        {
            sb.events.send(Event { thread: t.clone(), seq, at_ms: 0, kind }).unwrap();
        }
        let mut log = vec![];
        for _ in 0..100 {
            log = read_log(&work);
            if log.len() == 4 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let seqs: Vec<u64> = log.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, [1, 2, 3, 4]);
        assert!(matches!(log[2].kind, Kind::HandoffReady { .. }) && matches!(log[3].kind, Kind::TurnEnd(_)));
        let _ = std::fs::remove_dir_all(work);
    }

    #[test]
    fn enabled_toolchains_put_their_binaries_first_on_path() {
        let work = std::env::temp_dir().join(format!("sandboxd-toolchains-{}", now_ms()));
        std::fs::create_dir_all(work.join(".toolchains")).unwrap();
        assert!(toolchain_env(&work).is_empty(), "nothing enabled yet");
        std::fs::write(
            work.join(".toolchains/env"),
            "THREADRUN_RUST_BIN=/opt/toolchains/rust/bin\nCARGO_HOME=/work/.cargo\n\
             THREADRUN_GO_BIN=/opt/toolchains/go/go/bin\nGOROOT=/opt/toolchains/go/go\nnot a variable\n",
        )
        .unwrap();
        let env = toolchain_env(&work);
        let get = |k: &str| env.iter().find(|(x, _)| x == k).map(|(_, v)| v.as_str());
        assert_eq!(get("CARGO_HOME"), Some("/work/.cargo"));
        assert_eq!(get("GOROOT"), Some("/opt/toolchains/go/go"));
        let path = get("PATH").expect("the toolchains' directories are on PATH");
        assert!(path.starts_with("/opt/toolchains/rust/bin:/opt/toolchains/go/go/bin:"), "{path}");
        assert_eq!(env.iter().filter(|(k, _)| k == "PATH").count(), 1, "one PATH");
        let _ = std::fs::remove_dir_all(work);
    }

    #[test]
    fn subagents_get_the_allowed_tools_but_never_ask() {
        let c = opencode_permissions("edit=allow,bash=ask,webfetch=deny");
        assert_eq!(c["agent"]["general"]["permission"]["edit"], "allow");
        assert_eq!(c["agent"]["general"]["permission"]["bash"], "deny", "a subagent can't show the ask");
        assert_eq!(c["agent"]["explore"]["permission"]["webfetch"], "deny");
        assert_eq!(c["permission"]["bash"], "ask", "the agent itself still asks Threadrun");
    }
}
