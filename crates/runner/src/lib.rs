//! Hosts one harness via ACP (newline-delimited JSON-RPC over stdio) and turns its session
//! updates into `threadrun_core::Event`s. We are the ACP client; the harness is the agent.
use anyhow::{Context, Result, anyhow};
use base64::Engine as _;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use threadrun_core::{Attachment, ConfigOption, Event, Id, Kind, State, Status, Usage};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::{Mutex, mpsc, oneshot};

/// ACP agent command for a harness slug; `THREADRUN_AGENT_<SLUG>` overrides it.
pub fn agent_command(harness: &str) -> Option<Vec<String>> {
    let key = format!("THREADRUN_AGENT_{}", harness.to_uppercase().replace('-', "_"));
    if let Ok(cmd) = std::env::var(key) {
        return Some(cmd.split_whitespace().map(String::from).collect());
    }
    let cmd: &[&str] = match harness {
        "claude-code" => &["claude-agent-acp"],
        "codex" => &["codex-acp"],
        "opencode" => &["opencode", "acp"],
        "threadrun" => &["threadrun-harness"],
        "gemini" => &["gemini", "--acp"],
        "vibe" => &["vibe-acp"],
        "pi" => &["pi-acp"],
        // The image's root-owned overlay disables subscription (OAuth) providers; project config can't override it.
        "omp" => &["omp", "acp", "--config", "/etc/threadrun/omp.yml"],
        "fake" => &["fake-agent"],
        _ => return None,
    };
    Some(cmd.iter().map(|s| s.to_string()).collect())
}

type Reply = oneshot::Sender<Result<Value>>;

/// JSON-RPC "Internal error".
const INTERNAL_ERROR: i64 = -32603;

/// An error reply from the agent.
#[derive(Debug)]
struct RpcError {
    code: i64,
    message: String,
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "agent error: {}", self.message)
    }
}

impl std::error::Error for RpcError {}

struct Inner {
    thread: Id,
    tx: mpsc::UnboundedSender<Event>,
    seq: AtomicU64,
    stdin: Mutex<ChildStdin>,
    child: Mutex<Child>,
    next_id: AtomicU64,
    pending: StdMutex<HashMap<u64, Reply>>,
    session: StdMutex<String>,
    closed: AtomicBool,
    /// The harness exited or failed a turn with an internal error: it won't recover, so it must be restarted.
    broken: AtomicBool,
    /// The agent accepts images in prompts (ACP `promptCapabilities.image`).
    images: AtomicBool,
    /// Latest `usage_update`: (context used, context size) and (cumulative cost, currency).
    context: StdMutex<(u64, u64)>,
    /// Context (used, size) last reported mid-turn, so the meter moves during long turns without flooding the log.
    shown: StdMutex<(u64, u64)>,
    cost: StdMutex<(f64, String)>,
    /// Cumulative cost already attributed to previous turns.
    billed: StdMutex<f64>,
    /// ACP option kinds (`allow_once`, `reject_always`…) per open permission request: `id → [(optionId, kind)]`.
    permissions: StdMutex<HashMap<String, Vec<(String, String)>>>,
    /// Agents without `configOptions` (e.g. Gemini CLI) offer `models` and `modes`: kept here as config options.
    legacy: StdMutex<Option<Value>>,
    /// `session/load` replays the conversation as updates: already logged, so they are dropped.
    replaying: AtomicBool,
    /// The session was reloaded (`session/load`) rather than started fresh.
    reloaded: AtomicBool,
    /// OpenCode child sessions: the session id → the subagent tool call that started it.
    children: StdMutex<HashMap<String, String>>,
    /// Subagent tool calls still running: `(call, description)`, newest last, so a child can be linked to the call
    /// that started it even before its metadata arrives.
    launchers: StdMutex<Vec<(String, String)>>,
}

pub struct Runner(Arc<Inner>);

/// A handle that doesn't keep the session alive (for watchers of a harness's own logs).
#[derive(Clone)]
pub struct WeakRunner(std::sync::Weak<Inner>);

impl WeakRunner {
    pub fn upgrade(&self) -> Option<Runner> {
        self.0.upgrade().filter(|i| !i.closed.load(SeqCst)).map(Runner)
    }
}

/// How to start a harness session.
#[derive(Default)]
pub struct Launch {
    pub cmd: Vec<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
    /// Initial ACP config options, e.g. `("model", "sonnet")`.
    pub options: Vec<(String, String)>,
    /// ACP `mcpServers` JSON array; empty = none.
    pub mcp: String,
    /// Inherited environment variables the agent must not see.
    pub unset: Vec<String>,
    /// Reload this session (`session/load`) when the agent supports it, with the cost already counted for it
    /// (agents report cost per session, cumulatively); otherwise a new session starts.
    pub resume: Option<(String, f64)>,
}

impl Runner {
    /// Starts the agent, then `initialize` + `session/new`. Emits `Starting` then `Idle`.
    pub async fn spawn(thread: Id, launch: Launch, start_seq: u64, tx: mpsc::UnboundedSender<Event>) -> Result<Runner> {
        let Launch { cmd, cwd, env, options, mcp, unset, resume } = launch;
        let (bin, args) = cmd.split_first().context("empty agent command")?;
        let mut child = tokio::process::Command::new(bin);
        for key in ["THREADRUN_TOKEN", "THREADRUN_CONTROL"].iter().copied().chain(unset.iter().map(String::as_str)) {
            child.env_remove(key);
        }
        let mut child = child
            .args(args)
            .current_dir(&cwd)
            .envs(env)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("starting {bin}"))?;
        let (stdin, stdout) = (child.stdin.take().context("stdin")?, child.stdout.take().context("stdout")?);
        let stderr = child.stderr.take().context("stderr")?;
        let inner = Arc::new(Inner {
            thread,
            tx,
            seq: AtomicU64::new(start_seq),
            stdin: Mutex::new(stdin),
            child: Mutex::new(child),
            next_id: AtomicU64::new(0),
            pending: StdMutex::default(),
            session: StdMutex::default(),
            closed: AtomicBool::new(false),
            broken: AtomicBool::new(false),
            images: AtomicBool::new(false),
            context: StdMutex::default(),
            cost: StdMutex::default(),
            billed: StdMutex::default(),
            shown: StdMutex::default(),
            permissions: StdMutex::default(),
            legacy: StdMutex::default(),
            replaying: AtomicBool::new(false),
            reloaded: AtomicBool::new(false),
            children: StdMutex::default(),
            launchers: StdMutex::default(),
        });
        inner.emit(Kind::State(State::Starting));
        tokio::spawn(inner.clone().read(stdout));
        let logs = inner.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if !line.trim().is_empty() {
                    logs.emit(Kind::Log(line.chars().take(2000).collect()));
                }
            }
        });
        // `session.compaction`: the agent reports when it compacts the conversation (ACP compaction RFD).
        let caps = json!({"fs": {"readTextFile": false, "writeTextFile": false}, "terminal": false,
            "session": {"compaction": {}}});
        let setup = async {
            let init = inner.request("initialize", json!({"protocolVersion": 1, "clientCapabilities": caps})).await?;
            let images = init["agentCapabilities"]["promptCapabilities"]["image"].as_bool().unwrap_or(false);
            inner.images.store(images, SeqCst);
            let can_load = init["agentCapabilities"]["loadSession"].as_bool().unwrap_or(false);
            let cwd = std::path::absolute(&cwd)?;
            let mcp: Value = serde_json::from_str(&mcp).unwrap_or_else(|_| json!([]));
            let mut loaded = None;
            if let Some((id, spent)) = resume.filter(|_| can_load) {
                inner.replaying.store(true, SeqCst);
                let r = inner.request("session/load", json!({"sessionId": id, "cwd": cwd, "mcpServers": mcp})).await;
                inner.replaying.store(false, SeqCst);
                match r {
                    Ok(mut s) => {
                        s["sessionId"] = id.into();
                        *lock(&inner.cost) = (spent, String::new());
                        *lock(&inner.billed) = spent;
                        inner.reloaded.store(true, SeqCst);
                        inner
                            .emit(Kind::Log("Reloaded the agent's own session: it keeps its full conversation".into()));
                        loaded = Some(s);
                    }
                    Err(e) => inner
                        .emit(Kind::Log(format!("Couldn't reload the agent's session ({e:#}): starting a new one"))),
                }
            }
            let s = match loaded {
                Some(s) => s,
                None => inner.request("session/new", json!({"cwd": cwd, "mcpServers": mcp})).await?,
            };
            *lock(&inner.session) = s["sessionId"].as_str().context("no sessionId")?.into();
            let mut config = s.get("configOptions").cloned();
            if config.is_none() {
                config = legacy_config(&s);
                *lock(&inner.legacy) = config.clone();
            }
            // The model first: which efforts and modes exist depends on it.
            let mut options = options;
            options.sort_by_key(|(id, _)| id != "model");
            for (id, value) in options {
                let now = config.as_ref().and_then(parse_config).and_then(|c| c.into_iter().find(|o| o.id == id));
                if id != "model" {
                    match &now {
                        Some(o) if o.value == value => continue,
                        Some(o) if !o.choices.iter().any(|(v, _)| *v == value) => {
                            inner.emit(Kind::Log(format!(
                                "{id} {value:?} isn't offered with this model: using {:?}",
                                o.value
                            )));
                            continue;
                        }
                        None if config.is_some() => {
                            inner.emit(Kind::Log(format!("{id} isn't offered with this model: skipped")));
                            continue;
                        }
                        _ => {}
                    }
                }
                let set =
                    if id == "model" { inner.set_model(&value).await } else { inner.set_config(&id, &value).await };
                match set {
                    Ok(c) => config = Some(c),
                    // A wrong model must fail the turn: continuing on the session default can silently run on
                    // another model (for example Big Pickle) and spend the wrong quota.
                    Err(e) if id == "model" => {
                        let message = format!("{id} = {value}: {e:#}");
                        inner.emit(Kind::Error(message.clone()));
                        return Err(anyhow!(message));
                    }
                    Err(e) => inner.emit(Kind::Log(format!("Couldn't set {id} = {value} ({e:#}): using the default"))),
                }
            }
            if let Some(c) = config.as_ref().and_then(parse_config) {
                inner.emit(Kind::Config(c));
            }
            anyhow::Ok(())
        };
        match tokio::time::timeout(Duration::from_secs(120), setup).await {
            Ok(Ok(())) => {
                inner.emit(Kind::State(State::Idle));
                Ok(Runner(inner))
            }
            r => {
                inner.closed.store(true, SeqCst);
                let _ = inner.child.lock().await.kill().await;
                Err(r.map_or_else(|_| anyhow!("agent startup timed out"), |e| e.unwrap_err()))
            }
        }
    }

    /// Returns once the prompt is sent; the turn ends with `TurnEnd` + `Idle` events.
    pub async fn prompt(&self, text: String) -> Result<()> {
        self.prompt_with(text, None, vec![]).await
    }

    /// Like `prompt`; `context` is sent to the agent before the text but not shown as part of the message
    /// (e.g. a recap of the conversation after the harness restarted).
    /// `files` are attachments already saved in the workspace (`name` = path relative to the working directory):
    /// the prompt lists them, and images also go to agents that accept them, so vision models see them.
    pub async fn prompt_with(&self, text: String, context: Option<String>, files: Vec<Attachment>) -> Result<()> {
        let inner = self.0.clone();
        inner.emit(Kind::User(text.clone()));
        if !files.is_empty() {
            inner.emit(Kind::Attached(files.iter().map(|f| (f.name.clone(), f.data.len() as u64)).collect()));
        }
        inner.emit(Kind::State(State::Running));
        let mut sent = context.map_or(text.clone(), |c| format!("{c}\n\n{text}"));
        // Pasted text is part of the message: the agent gets it inline, with no file to read.
        let (pasted, files): (Vec<_>, Vec<_>) =
            files.iter().partition(|f| threadrun_core::is_pasted(&f.name) && f.data.len() <= 32 << 10);
        for f in &pasted {
            sent.push_str(&format!(
                "\n\n<pasted-text file=\"{}\">\n{}\n</pasted-text>",
                f.name,
                String::from_utf8_lossy(&f.data).trim_end()
            ));
        }
        if !files.is_empty() {
            sent.push_str("\n\nThe user attached these files (paths relative to your working directory):");
            for f in &files {
                sent.push_str(&format!("\n- {} ({}, {} KB)", f.name, f.mime, f.data.len().div_ceil(1024)));
            }
        }
        let mut prompt = vec![json!({"type": "text", "text": sent})];
        if inner.images.load(SeqCst) {
            let viewable = ["image/png", "image/jpeg", "image/gif", "image/webp"];
            for f in files.iter().filter(|f| viewable.contains(&f.mime.as_str()) && f.data.len() <= 5 << 20) {
                let data = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &f.data);
                prompt.push(json!({"type": "image", "mimeType": f.mime, "data": data}));
            }
        }
        let params = json!({"sessionId": inner.session(), "prompt": prompt});
        let rx = inner.send_request("session/prompt", params).await?;
        tokio::spawn(async move {
            match rx.await.unwrap_or_else(|_| Err(anyhow!("agent exited"))) {
                Ok(r) => {
                    inner.emit(inner.usage(&r));
                    inner.emit(Kind::TurnEnd(r["stopReason"].as_str().unwrap_or("end_turn").into()));
                }
                Err(e) => {
                    inner.emit(Kind::Error(format!("{e:#}")));
                    // An internal error (e.g. OpenCode's "service failure") leaves the harness failing every
                    // later prompt the same way.
                    if e.downcast_ref::<RpcError>().is_none_or(|r| r.code == INTERNAL_ERROR) {
                        inner.mark_broken();
                    }
                }
            }
            if !inner.closed.load(SeqCst) {
                inner.emit(Kind::State(State::Idle));
            }
        });
        Ok(())
    }

    /// Changes a session option (model, effort, mode…) and emits the updated `Kind::Config`.
    pub async fn configure(&self, id: String, value: String) -> Result<()> {
        self.0.emit(Kind::Note(format!("Set {id} to {value}")));
        let config = self.0.set_config(&id, &value).await?;
        if let Some(c) = parse_config(&config) {
            self.0.emit(Kind::Config(c));
        }
        Ok(())
    }

    /// Adds a line to the thread's activity log.
    pub fn log(&self, line: String) {
        self.0.emit(Kind::Log(line));
    }

    pub fn downgrade(&self) -> WeakRunner {
        WeakRunner(Arc::downgrade(&self.0))
    }

    /// The harness hit an error it only logs (e.g. the model refused): show it and end the turn.
    pub async fn fail_turn(&self, error: String) -> Result<()> {
        self.0.emit(Kind::Error(error));
        self.0
            .write(json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": self.0.session()}}))
            .await
    }

    pub async fn cancel(&self) -> Result<()> {
        self.0.emit(Kind::Note("Turn cancelled by user".into()));
        self.0
            .write(json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": self.0.session()}}))
            .await
    }

    /// `permission` is the agent's JSON-RPC request id, as emitted in `Kind::Permission`.
    /// `by` is recorded in the thread's audit trail as the decider (a person's role or "policy: …").
    pub async fn permit(&self, permission: String, option: Option<String>, by: String) -> Result<()> {
        let id: Value = serde_json::from_str(&permission).context("bad permission id")?;
        let comment = option.clone().unwrap_or_else(|| "cancelled".into());
        let kinds = lock(&self.0.permissions).remove(&permission).unwrap_or_default();
        let approve = option.as_deref().is_some_and(|o| approves(&kinds, o));
        self.0.emit(Kind::Decision { id: permission, approve, by, comment });
        let outcome = match option {
            Some(o) => json!({"outcome": "selected", "optionId": o}),
            None => json!({"outcome": "cancelled"}),
        };
        self.0.write(json!({"jsonrpc": "2.0", "id": id, "result": {"outcome": outcome}})).await
    }

    pub async fn close(&self) -> Result<()> {
        self.stop().await;
        self.0.emit(Kind::State(State::Closed));
        Ok(())
    }

    /// The agent's session id, to reload it after a restart.
    pub fn session_id(&self) -> String {
        self.0.session()
    }

    /// The agent reloaded its earlier session (it remembers the conversation).
    pub fn reloaded(&self) -> bool {
        self.0.reloaded.load(SeqCst)
    }

    /// The harness can't take more prompts (it exited or failed internally): start a fresh one instead.
    pub fn broken(&self) -> bool {
        self.0.broken.load(SeqCst)
    }

    /// Ends the harness process quietly (a fresh session replaces it).
    pub async fn stop(&self) {
        self.0.closed.store(true, SeqCst);
        let _ = self.0.child.lock().await.kill().await;
    }
}

/// Whether choosing `option` grants the permission. ACP options carry a `kind` (`allow_once`, `allow_always`,
/// `reject_once`, `reject_always`); option ids are harness-specific (OpenCode uses `once` / `always` / `reject`).
fn approves(kinds: &[(String, String)], option: &str) -> bool {
    match kinds.iter().find(|(id, _)| id == option) {
        Some((_, kind)) => kind.starts_with("allow"),
        None => {
            ["allow", "approve", "yes", "once", "always"].iter().any(|w| option.contains(w))
                && !option.contains("reject")
        }
    }
}

/// Whether an ACP error is the provider catalog not being loaded yet, not a bad model choice.
fn model_not_ready(e: &anyhow::Error) -> bool {
    let text = format!("{e:#}").to_ascii_lowercase();
    text.contains("model not found") || text.contains("invalidmodel") || text.contains("invalid model")
}

fn lock<T>(m: &StdMutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Select-type ACP config options; grouped choices are flattened.
fn parse_config(v: &Value) -> Option<Vec<ConfigOption>> {
    let opts = v.as_array()?.iter().filter(|o| o["type"] == "select");
    let choice = |c: &Value| Some((c["value"].as_str()?.to_string(), c["name"].as_str()?.to_string()));
    Some(
        opts.filter_map(|o| {
            let raw = o["options"].as_array()?;
            let choices = raw
                .iter()
                .flat_map(|c| c["options"].as_array().map_or_else(|| vec![c.clone()], |g| g.clone()))
                .filter_map(|c| choice(&c))
                .collect();
            Some(ConfigOption {
                id: o["id"].as_str()?.into(),
                name: o["name"].as_str()?.into(),
                // Mistral Vibe names its effort option `thinking`; the composer shows ACP's `thought_level`.
                category: match o["category"].as_str().unwrap_or_default() {
                    "thinking" => "thought_level",
                    category => category,
                }
                .into(),
                value: o["currentValue"].as_str().unwrap_or_default().into(),
                choices,
            })
        })
        .collect(),
    )
}

/// The `models` and `modes` of a `session/new` response as `configOptions`.
fn legacy_config(session: &Value) -> Option<Value> {
    let select = |id: &str, name: &str, current: &Value, all: &Value, key: &str| {
        let options: Vec<Value> = all
            .as_array()?
            .iter()
            .filter_map(|o| Some(json!({"value": o[key].as_str()?, "name": o["name"].as_str().or(o[key].as_str())?})))
            .collect();
        Some(json!({"type": "select", "id": id, "name": name, "category": id, "currentValue": current,
            "options": options}))
    };
    let (models, modes) = (&session["models"], &session["modes"]);
    let opts: Vec<Value> = [
        select("model", "Model", &models["currentModelId"], &models["availableModels"], "modelId"),
        select("mode", "Mode", &modes["currentModeId"], &modes["availableModes"], "id"),
    ]
    .into_iter()
    .flatten()
    .collect();
    (!opts.is_empty()).then(|| opts.into())
}

fn set_current(config: &mut Value, id: &str, value: &str) {
    for o in config.as_array_mut().into_iter().flatten().filter(|o| o["id"] == id) {
        o["currentValue"] = value.into();
    }
}

const CLIP: usize = 64 * 1024;

fn clip(mut s: String) -> String {
    if s.len() > CLIP {
        let end = (0..=CLIP).rev().find(|i| s.is_char_boundary(*i)).unwrap_or(0);
        s.truncate(end);
        s.push_str("\n… (truncated)");
    }
    s
}

fn pretty(v: &Value) -> String {
    clip(serde_json::to_string_pretty(v).unwrap_or_default())
}

/// Text content, diffs as unified diffs, else the raw output. A diff is built only when the call is over: while it
/// runs, the same file may be rewritten on every update, and each diff costs a Myers walk on the read task.
fn tool_output(u: &Value, final_status: bool) -> Option<String> {
    let parts: Vec<String> = u["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| match c["type"].as_str()? {
            "diff" if final_status => {
                let path = c["path"].as_str().unwrap_or("file");
                let (old, new) = (c["oldText"].as_str().unwrap_or_default(), c["newText"].as_str()?);
                Some(similar::TextDiff::from_lines(old, new).unified_diff().header(path, path).to_string())
            }
            "diff" => None,
            _ => c["content"]["text"].as_str().map(String::from),
        })
        .collect();
    let raw = || u["rawOutput"]["output"].as_str().map(String::from);
    if parts.is_empty() { raw() } else { Some(parts.join("\n")) }.map(clip)
}

/// Images a tool returned in this update (ACP content blocks, base64), so the apps can show them with the call.
/// Screenshots are small; anything over 4 MB is left out rather than bloating the event log.
fn tool_images(u: &Value) -> Vec<Kind> {
    let Some(call) = u["toolCallId"].as_str() else { return vec![] };
    u["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let block = c.get("content").unwrap_or(c);
            if block["type"].as_str()? != "image" {
                return None;
            }
            let data = base64::engine::general_purpose::STANDARD.decode(block["data"].as_str()?).ok()?;
            (!data.is_empty() && data.len() <= 4 << 20).then(|| Kind::ToolImage {
                call: call.to_string(),
                mime: block["mimeType"].as_str().unwrap_or("image/png").to_string(),
                data,
            })
        })
        .collect()
}

/// Subagent tool calls point at their parent call in `_meta` (e.g. Claude Code's `parentToolUseId`).
fn find_parent(meta: &Value) -> Option<String> {
    match meta {
        Value::Object(m) => m.iter().find_map(|(k, v)| match v {
            Value::String(id)
                if matches!(k.as_str(), "parentToolUseId" | "parentToolCallId" | "parent_tool_use_id") =>
            {
                Some(id.clone())
            }
            _ => find_parent(v),
        }),
        _ => None,
    }
}

/// OpenCode marks a subagent's updates with `_meta["opencode/child-session"]`: its session id and title.
fn child_meta(meta: &Value) -> Option<(String, String)> {
    let child = meta.get("opencode/child-session")?;
    Some((child["id"].as_str()?.to_string(), child["title"].as_str().unwrap_or_default().to_string()))
}

/// A tool call that starts a subagent: Claude Code's Task (`subagent_type`), OpenCode's subagent (`description` and
/// `prompt`, reported as kind `think`).
/// A harness's compaction progress, 0–100: `progress`/`percent` (0–1 or 0–100), or `completed`/`total`.
fn compaction_progress(u: &Value) -> Option<u8> {
    let number = |v: &Value| v.as_f64().or_else(|| v.as_u64().map(|n| n as f64));
    if let Some(p) = number(&u["progress"]).or_else(|| number(&u["percent"])).or_else(|| number(&u["percentage"])) {
        let p = if p <= 1.0 { p * 100.0 } else { p };
        return Some(p.round().clamp(0.0, 100.0) as u8);
    }
    let done = number(&u["completed"])?;
    let total = number(&u["total"]).filter(|t| *t > 0.0)?;
    Some(((done / total) * 100.0).round().clamp(0.0, 100.0) as u8)
}

fn is_subagent(kind: &str, input: Option<&Value>) -> bool {
    input.is_some_and(|i| {
        i.get("subagent_type").is_some() || (i.get("description").is_some() && i.get("prompt").is_some())
    }) || (kind == "think" && input.is_some_and(|i| i.get("description").is_some()))
}

/// The description a subagent call gives its child session.
fn subagent_title(input: Option<&Value>, title: &str) -> String {
    input
        .and_then(|i| i.get("description").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .unwrap_or(title)
        .to_string()
}

fn status(s: &Value) -> Option<Status> {
    Some(match s.as_str()? {
        "pending" => Status::Pending,
        "in_progress" => Status::Running,
        "completed" => Status::Done,
        "failed" | "cancelled" => Status::Failed,
        _ => return None,
    })
}

impl Inner {
    fn emit(&self, kind: Kind) {
        let seq = self.seq.fetch_add(1, SeqCst) + 1;
        let at_ms = std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_millis() as u64);
        let _ = self.tx.send(Event { thread: self.thread.clone(), seq, at_ms, kind });
    }

    fn mark_broken(&self) {
        if !self.broken.swap(true, SeqCst) && !self.closed.load(SeqCst) {
            self.emit(Kind::Note("The agent stopped working: your next message restarts it".into()));
        }
    }

    fn session(&self) -> String {
        lock(&self.session).clone()
    }

    /// The subagent tool call that started `session`, if it is known or can be matched to a running launch by its
    /// description (OpenCode names a child session after the call's description).
    fn parent_of_child(&self, session: &str, title: &str) -> Option<String> {
        if let Some(call) = lock(&self.children).get(session).cloned() {
            return Some(call);
        }
        let found = {
            let launchers = lock(&self.launchers);
            launchers.iter().rev().find(|(_, label)| label == title).map(|(call, _)| call.clone())?
        };
        lock(&self.children).insert(session.to_string(), found.clone());
        Some(found)
    }

    /// Remembers subagent launches, and the child session a subagent call reports when it returns, so the child's
    /// tools and text can be shown under it.
    fn note_subagent(&self, call: &str, title: &str, kind: &str, u: &Value, status: Status) {
        if let Some(session) = u["rawOutput"]["metadata"]["sessionID"].as_str() {
            lock(&self.children).insert(session.to_string(), call.to_string());
        }
        let input = u.get("rawInput").filter(|v| v.is_object());
        if is_subagent(kind, input) {
            let mut launchers = lock(&self.launchers);
            launchers.retain(|(c, _)| c != call);
            if matches!(status, Status::Pending | Status::Running) {
                launchers.push((call.to_string(), subagent_title(input, title)));
            }
        }
    }

    async fn write(&self, msg: Value) -> Result<()> {
        let mut w = self.stdin.lock().await;
        w.write_all(format!("{msg}\n").as_bytes()).await?;
        Ok(w.flush().await?)
    }

    async fn send_request(&self, method: &str, params: Value) -> Result<oneshot::Receiver<Result<Value>>> {
        let id = self.next_id.fetch_add(1, SeqCst);
        let (tx, rx) = oneshot::channel();
        lock(&self.pending).insert(id, tx);
        self.write(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).await?;
        Ok(rx)
    }

    /// Sets the model, retrying while the harness's catalog is still loading. OpenCode's first `session/new` can
    /// omit providers (OpenCode Go among them) until its plugins activate; selecting a model then fails with
    /// "model not found" and the session keeps its default (Big Pickle). A short retry lets the catalog catch up.
    async fn set_model(&self, value: &str) -> Result<Value> {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let mut wait = Duration::from_millis(50);
        loop {
            match self.set_config("model", value).await {
                Ok(config) => return Ok(config),
                Err(e) if model_not_ready(&e) && std::time::Instant::now() < deadline => {}
                Err(e) => return Err(e),
            }
            tokio::time::sleep(wait).await;
            wait = (wait * 2).min(Duration::from_millis(500));
        }
    }

    async fn set_config(&self, id: &str, value: &str) -> Result<Value> {
        let legacy = lock(&self.legacy).clone();
        if let Some(mut config) = legacy {
            let (method, key) = match id {
                "model" => ("session/set_model", "modelId"),
                "mode" => ("session/set_mode", "modeId"),
                _ => return Err(anyhow!("the agent has no {id} option")),
            };
            let mut params = serde_json::Map::new();
            params.insert("sessionId".into(), self.session().into());
            params.insert(key.into(), value.into());
            self.request(method, params.into()).await?;
            set_current(&mut config, id, value);
            *lock(&self.legacy) = Some(config.clone());
            return Ok(config);
        }
        let params = json!({"sessionId": self.session(), "configId": id, "value": value});
        Ok(self.request("session/set_config_option", params).await?["configOptions"].clone())
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value> {
        self.send_request(method, params).await?.await.map_err(|_| anyhow!("agent exited during {method}"))?
    }

    async fn read(self: Arc<Self>, stdout: ChildStdout) {
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let Ok(msg) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            match (msg.get("method").and_then(Value::as_str), msg.get("id")) {
                (Some("session/update"), None) => self.update(&msg["params"]["update"]),
                (Some("session/request_permission"), Some(id)) => {
                    let p = &msg["params"];
                    let all = p["options"].as_array().into_iter().flatten();
                    let options =
                        all.clone().filter_map(|o| Some((o["optionId"].as_str()?.into(), o["name"].as_str()?.into())));
                    let options = options.collect();
                    let kinds = all.filter_map(|o| Some((o["optionId"].as_str()?.into(), o["kind"].as_str()?.into())));
                    lock(&self.permissions).insert(id.to_string(), kinds.collect());
                    let call = p["toolCall"]["toolCallId"].as_str().unwrap_or_default().into();
                    // The request carries the tool's kind and input: record them first so the decision is
                    // made (and audited) against what the tool will actually do.
                    let mut tool = p["toolCall"].clone();
                    if tool.is_object() {
                        tool["sessionUpdate"] = "tool_call_update".into();
                        if tool["status"].is_null() {
                            tool["status"] = "pending".into();
                        }
                        self.update(&tool);
                    }
                    self.emit(Kind::Permission { id: id.to_string(), call, options });
                }
                (Some(_), Some(id)) => {
                    let err = json!({"code": -32601, "message": "method not supported by client"});
                    let _ = self.write(json!({"jsonrpc": "2.0", "id": id, "error": err})).await;
                }
                (None, Some(id)) => {
                    let reply = id.as_u64().and_then(|id| lock(&self.pending).remove(&id));
                    let result = match msg.get("error") {
                        Some(e) => Err(RpcError {
                            code: e["code"].as_i64().unwrap_or_default(),
                            message: e["message"].as_str().unwrap_or("unknown").into(),
                        }
                        .into()),
                        None => Ok(msg["result"].clone()),
                    };
                    let _ = reply.map(|r| r.send(result));
                }
                _ => {}
            }
        }
        lock(&self.pending).clear();
        if !self.closed.load(SeqCst) {
            self.emit(Kind::Error("agent exited".into()));
            self.mark_broken();
            self.emit(Kind::State(State::Failed));
        }
    }

    fn update(&self, u: &Value) {
        if self.replaying.load(SeqCst) {
            return;
        }
        let text = || u["content"]["text"].as_str().map(String::from);
        let child = child_meta(&u["_meta"]);
        // A subagent's text and reasoning are shown under the call that started it, not in the thread's own reply.
        let child_text = |t: String, thought: bool| {
            let parent = match &child {
                Some((id, title)) => self.parent_of_child(id, title),
                None => find_parent(&u["_meta"]),
            };
            match parent {
                Some(parent) => Kind::ChildText { parent, text: t, thought },
                None if thought => Kind::Thought(t),
                None => Kind::Text(t),
            }
        };
        let kind = match u["sessionUpdate"].as_str() {
            Some("agent_message_chunk") => text().map(|t| child_text(t, false)),
            Some("agent_thought_chunk") => text().map(|t| child_text(t, true)),
            Some("config_option_update") => parse_config(&u["configOptions"]).map(Kind::Config),
            Some("current_mode_update") => {
                let mut legacy = lock(&self.legacy);
                let mode = u["currentModeId"].as_str().unwrap_or_default();
                legacy.as_mut().and_then(|c| {
                    set_current(c, "mode", mode);
                    parse_config(c).map(Kind::Config)
                })
            }
            Some("plan") => u["entries"].as_array().map(|e| {
                let entry = |e: &Value| Some((e["content"].as_str()?.to_string(), status(&e["status"])?));
                Kind::Plan(e.iter().filter_map(entry).collect())
            }),
            Some("compaction_update") => match u["status"].as_str() {
                Some("completed") => {
                    // The old fill no longer applies; the next `usage_update` reports the summarized context.
                    let size = lock(&self.context).1;
                    lock(&self.context).0 = 0;
                    *lock(&self.shown) = (0, 0);
                    if size > 0 {
                        self.emit(Kind::Usage(Usage { context_used: 0, context_size: size, ..Default::default() }));
                    }
                    Some(Kind::Compacted("Context compacted: the conversation so far was summarized".into()))
                }
                Some("failed") => Some(Kind::Compacted("Context compaction failed".into())),
                Some("started" | "in_progress" | "running") => Some(Kind::Compacting {
                    id: u["compactionId"].as_str().unwrap_or("compaction").into(),
                    progress: compaction_progress(u),
                }),
                _ => None,
            },
            Some("usage_update") => {
                let (used, size) = (u["used"].as_u64().unwrap_or(0), u["size"].as_u64().unwrap_or(0));
                let (used, size) = {
                    let mut context = lock(&self.context);
                    // A conversation is never empty (the system prompt alone is thousands of tokens), so 0 means
                    // the provider returned no token counts (OpenCode then reports `used: 0`): keep the last fill.
                    *context = (if used == 0 { context.0 } else { used }, if size == 0 { context.1 } else { size });
                    *context
                };
                if let Some(amount) = u["cost"]["amount"].as_f64() {
                    *lock(&self.cost) = (amount, u["cost"]["currency"].as_str().unwrap_or("USD").into());
                }
                // Tokens and cost are counted at the end of the turn; the context fill is shown as it changes
                // (Claude Code and Codex report it after every model call, OpenCode only once per turn).
                let mut shown = lock(&self.shown);
                let moved = shown.1 != size || shown.0.abs_diff(used) >= (size / 100).max(1);
                (used > 0 && size > 0 && moved).then(|| {
                    *shown = (used, size);
                    Kind::Usage(Usage { context_used: used, context_size: size, ..Default::default() })
                })
            }
            Some(k @ ("tool_call" | "tool_call_update")) => u["toolCallId"].as_str().map(|call| {
                let fallback = if k == "tool_call" { Status::Pending } else { Status::Running };
                let status = status(&u["status"]).unwrap_or(fallback);
                let title = u["title"].as_str().unwrap_or_default();
                let kind = u["kind"].as_str().unwrap_or_default();
                self.note_subagent(call, title, kind, u, status);
                let parent = find_parent(&u["_meta"])
                    .or_else(|| child.as_ref().and_then(|(id, title)| self.parent_of_child(id, title)));
                Kind::Tool {
                    call: call.into(),
                    title: title.into(),
                    kind: kind.into(),
                    status,
                    input: u.get("rawInput").filter(|v| v.as_object().is_some_and(|o| !o.is_empty())).map(pretty),
                    output: tool_output(u, matches!(status, Status::Done | Status::Failed)),
                    parent,
                }
            }),
            _ => None,
        };
        if let Some(kind) = kind {
            self.emit(kind);
        }
        for image in tool_images(u) {
            self.emit(image);
        }
    }

    /// Per-turn tokens from the prompt result; cost is the change in the harness's cumulative cost.
    fn usage(&self, r: &Value) -> Kind {
        let u = &r["usage"];
        let n = |k: &str| u[k].as_u64().unwrap_or(0);
        let (total, currency) = lock(&self.cost).clone();
        let previous = std::mem::replace(&mut *lock(&self.billed), total);
        let (mut context_used, context_size) = *lock(&self.context);
        // Some providers leave the agent's own report at 0; the last model call's prompt is the context in use.
        let prompt = n("inputTokens") + n("cachedReadTokens") + n("cachedWriteTokens");
        if context_used == 0 && context_size > 0 && prompt > 0 {
            context_used = prompt.min(context_size);
            lock(&self.context).0 = context_used;
        }
        Kind::Usage(Usage {
            input: n("inputTokens"),
            output: n("outputTokens"),
            cache_read: n("cachedReadTokens"),
            cache_write: n("cachedWriteTokens"),
            thought: n("thoughtTokens"),
            cost: (!currency.is_empty()).then_some(total - previous),
            currency,
            context_used,
            context_size,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{approves, parse_config};
    use serde_json::json;

    #[test]
    fn decisions_follow_the_option_kind() {
        let opencode = [("once", "allow_once"), ("always", "allow_always"), ("reject", "reject_once")]
            .map(|(a, b)| (a.to_string(), b.to_string()));
        assert!(approves(&opencode, "once") && approves(&opencode, "always"));
        assert!(!approves(&opencode, "reject"));
        assert!(approves(&[], "allow_once") && !approves(&[], "reject_once"), "without kinds, ids are read");
    }

    #[test]
    fn vibe_thinking_is_the_effort_option() {
        let options = parse_config(&json!([{
            "type": "select", "id": "thinking", "name": "Thinking", "category": "thinking",
            "currentValue": "high",
            "options": [{"value": "low", "name": "Low"}, {"value": "high", "name": "High"}],
        }]))
        .expect("one option");
        assert_eq!((options[0].id.as_str(), options[0].category.as_str()), ("thinking", "thought_level"));
        assert_eq!(options[0].value, "high");
        assert_eq!(options[0].choices.len(), 2);
    }
}
