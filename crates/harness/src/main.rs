//! Threadrun's built-in harness: a compact ACP agent in Rust.
//!
//! It speaks newline-delimited JSON-RPC over stdio, the same ACP contract the runner uses for every other agent,
//! and calls an OpenAI-compatible chat-completions endpoint. The default endpoint is OpenCode Zen's free models, so
//! a fresh install can run a coding agent without installing anything else. Point it elsewhere with
//! `THREADRUN_HARNESS_BASE_URL` / `THREADRUN_HARNESS_MODEL`, or use `OPENCODE_API_KEY` for an OpenCode plan.
use anyhow::{Context, Result, anyhow};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, BufWriter};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, mpsc, oneshot};

const DEFAULT_BASE: &str = "https://opencode.ai/inference/openai/v1";
const DEFAULT_MODEL: &str = "big-pickle";
const MAX_ROUNDS: usize = 40;
const MAX_TOOL_BYTES: usize = 30_000;
const HISTORY_LIMIT: usize = 240;

/// The free models the built-in harness offers out of the box, with their context windows.
const FREE_MODELS: &[(&str, &str, u64)] = &[
    ("big-pickle", "Big Pickle", 200_000),
    ("deepseek-v4.1-flash-free", "DeepSeek V4.1 Flash Free", 200_000),
    ("mimo-v2.6-flash-free", "MiMo V2.6 Flash Free", 200_000),
    ("nemotron-3.5-super-vl-free", "Nemotron 3.5 Super VL Free", 1_048_576),
    ("flint-40b-free", "Flint 40B Free", 262_144),
    ("iceman-free", "Iceman Free", 262_144),
];

const EFFORTS: &[&str] = &["low", "medium", "high"];

type Writer = Arc<Mutex<BufWriter<tokio::io::Stdout>>>;
type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>;
/// An exposed tool: the server, its own name for the tool, and the OpenAI tool schema.
type McpTool = (Arc<McpServer>, String, Value);
type McpTools = Arc<Mutex<HashMap<String, McpTool>>>;

#[derive(Clone)]
struct App {
    cwd: PathBuf,
    out: Writer,
    pending: Pending,
    next_id: Arc<AtomicU64>,
    cancel: Arc<AtomicBool>,
    session_id: Arc<Mutex<String>>,
    model: Arc<Mutex<String>>,
    effort: Arc<Mutex<String>>,
    history: Arc<Mutex<Vec<Value>>>,
    tokens: Arc<AtomicU64>,
    http: reqwest::Client,
    /// The MCP servers the thread carries (browser, memory, toolchains), started when the session is.
    mcp: Arc<Mutex<Vec<Arc<McpServer>>>>,
    /// Exposed tool name -> the server and the server's own tool name.
    mcp_tools: McpTools,
    /// Models discovered from the providers this thread has credentials for (`models.dev`), as
    /// `(provider/model, name, context)`.
    dynamic: Arc<Mutex<Vec<(String, String, u64)>>>,
}

impl App {
    async fn send(&self, value: Value) {
        let mut out = self.out.lock().await;
        if out.write_all(format!("{value}\n").as_bytes()).await.is_ok() {
            let _ = out.flush().await;
        }
    }

    async fn reply(&self, id: &Value, result: Value) {
        self.send(json!({"jsonrpc": "2.0", "id": id, "result": result})).await;
    }

    async fn error(&self, id: &Value, code: i64, message: impl Into<String>) {
        let message = message.into();
        self.send(json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})).await;
    }

    async fn update(&self, update: Value) {
        let session = self.session_id.lock().await.clone();
        self.send(json!({"jsonrpc": "2.0", "method": "session/update",
            "params": {"sessionId": session, "update": update}}))
            .await;
    }

    async fn text(&self, text: impl Into<String>) {
        self.update(json!({"sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": text.into()}}))
            .await;
    }

    async fn thought(&self, text: impl Into<String>) {
        self.update(json!({"sessionUpdate": "agent_thought_chunk",
            "content": {"type": "text", "text": text.into()}}))
            .await;
    }

    async fn config(&self) -> Value {
        let model = self.model.lock().await.clone();
        let effort = self.effort.lock().await.clone();
        let models: Vec<Value> =
            self.all_models().await.iter().map(|(id, name, _)| json!({"value": id, "name": name})).collect();
        let efforts: Vec<Value> = EFFORTS.iter().map(|e| json!({"value": e, "name": capitalize(e)})).collect();
        json!([
            {"id": "model", "name": "Model", "category": "model", "type": "select",
                "currentValue": model, "options": models},
            {"id": "effort", "name": "Effort", "category": "thought_level", "type": "select",
                "currentValue": effort, "options": efforts},
        ])
    }

    /// The free list plus the models discovered for this thread's providers.
    async fn all_models(&self) -> Vec<(String, String, u64)> {
        let mut out = models();
        for (id, name, context) in self.dynamic.lock().await.iter().cloned() {
            if !out.iter().any(|(have, _, _)| *have == id) {
                out.push((id, name, context));
            }
        }
        out
    }

    /// The model's context window, from the free list, the discovered models or a `NAME:CONTEXT` override.
    async fn context(&self, model: &str) -> u64 {
        self.all_models().await.iter().find(|(id, _, _)| id.as_str() == model).map(|(_, _, c)| *c).unwrap_or(128_000)
    }

    async fn state_path(&self, session: &str) -> PathBuf {
        self.cwd.join(".threadrun").join("harness").join("sessions").join(format!("{session}.json"))
    }

    async fn save(&self, session: &str) {
        let history = {
            let mut h = self.history.lock().await;
            if h.len() > HISTORY_LIMIT {
                let keep = h.len() - HISTORY_LIMIT;
                h.drain(0..keep);
            }
            h.clone()
        };
        let model = self.model.lock().await.clone();
        let effort = self.effort.lock().await.clone();
        let tokens = self.tokens.load(SeqCst);
        let body = json!({"model": model, "effort": effort, "tokens": tokens, "messages": history});
        let path = self.state_path(session).await;
        if let Some(dir) = path.parent() {
            let _ = tokio::fs::create_dir_all(dir).await;
        }
        let _ = tokio::fs::write(path, serde_json::to_vec(&body).unwrap_or_default()).await;
    }

    async fn restore(&self, session: &str) {
        let path = self.state_path(session).await;
        let Ok(bytes) = tokio::fs::read(path).await else { return };
        let Ok(v) = serde_json::from_slice::<Value>(&bytes) else { return };
        if let Some(m) = v["model"].as_str() {
            *self.model.lock().await = m.to_string();
        }
        if let Some(e) = v["effort"].as_str() {
            *self.effort.lock().await = e.to_string();
        }
        if let Some(t) = v["tokens"].as_u64() {
            self.tokens.store(t, SeqCst);
        }
        if let Some(messages) = v["messages"].as_array() {
            *self.history.lock().await = messages.clone();
        }
    }
}

/// One MCP server the thread carries. Tools are discovered once at session start and exposed to the model.
struct McpServer {
    name: String,
    child: StdMutex<Child>,
    stdin: Mutex<ChildStdin>,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>,
    next: AtomicU64,
}

impl Drop for McpServer {
    fn drop(&mut self) {
        if let Ok(mut child) = self.child.lock() {
            let _ = child.start_kill();
        }
    }
}

impl McpServer {
    async fn start(name: &str, command: &str, args: &[String], env: &[(String, String)]) -> Result<Arc<McpServer>> {
        let mut child = Command::new(command)
            .args(args)
            .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("starting MCP server {name}"))?;
        let stdin = child.stdin.take().context("MCP stdin")?;
        let stdout = child.stdout.take().context("MCP stdout")?;
        if let Some(stderr) = child.stderr.take() {
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(_)) = lines.next_line().await {}
            });
        }
        let server = Arc::new(McpServer {
            name: name.to_string(),
            child: StdMutex::new(child),
            stdin: Mutex::new(stdin),
            pending: Arc::new(Mutex::new(HashMap::new())),
            next: AtomicU64::new(1),
        });
        let reader = server.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
                if let Some(id) = v.get("id").and_then(Value::as_u64)
                    && let Some(tx) = reader.pending.lock().await.remove(&id)
                {
                    let _ = tx.send(v);
                }
            }
        });
        Ok(server)
    }

    async fn write(&self, value: &Value) -> Result<()> {
        let mut stdin = self.stdin.lock().await;
        stdin.write_all(format!("{value}\n").as_bytes()).await?;
        stdin.flush().await?;
        Ok(())
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value> {
        let id = self.next.fetch_add(1, SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);
        self.write(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).await?;
        let reply = tokio::time::timeout(Duration::from_secs(180), rx)
            .await
            .map_err(|_| anyhow!("{method} timed out on MCP server {}", self.name))?
            .map_err(|_| anyhow!("MCP server {} closed during {method}", self.name))?;
        if let Some(error) = reply.get("error") {
            return Err(anyhow!("MCP server {}: {}", self.name, error["message"].as_str().unwrap_or("error")));
        }
        Ok(reply.get("result").cloned().unwrap_or(Value::Null))
    }

    /// Calls a tool and returns text for the model plus ACP content blocks for the person's conversation.
    async fn call(&self, tool: &str, args: &Value) -> Result<(String, Vec<Value>)> {
        let result = self.request("tools/call", json!({"name": tool, "arguments": args})).await?;
        let mut text = String::new();
        let mut blocks = Vec::new();
        for item in result["content"].as_array().into_iter().flatten() {
            match item["type"].as_str() {
                Some("text") => {
                    let value = item["text"].as_str().unwrap_or_default();
                    if !value.is_empty() {
                        if !text.is_empty() {
                            text.push('\n');
                        }
                        text.push_str(value);
                    }
                    blocks.push(json!({"type": "content", "content": {"type": "text", "text": value}}));
                }
                Some("image") => {
                    blocks.push(json!({"type": "content", "content": {
                        "type": "image",
                        "mimeType": item["mimeType"].as_str().unwrap_or("image/png"),
                        "data": item["data"].as_str().unwrap_or_default(),
                    }}));
                }
                Some("resource") => {
                    if let Some(value) = item["resource"]["text"].as_str() {
                        if !text.is_empty() {
                            text.push('\n');
                        }
                        text.push_str(value);
                    }
                }
                _ => {}
            }
        }
        if text.is_empty() {
            text = "(no output)".into();
        }
        if result["isError"].as_bool() == Some(true) {
            return Err(anyhow!("{}", clip(text, MAX_TOOL_BYTES)));
        }
        Ok((clip(text, MAX_TOOL_BYTES), blocks))
    }
}

fn sanitize(name: &str) -> String {
    let out: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' }).collect();
    if out.is_empty() { "tool".into() } else { out }
}

impl App {
    /// Starts the thread's MCP servers and exposes their tools; a failed server is skipped, not fatal.
    async fn spawn_mcp(&self, servers: &Value) {
        self.mcp.lock().await.clear();
        self.mcp_tools.lock().await.clear();
        let Some(list) = servers.as_array() else { return };
        for entry in list {
            let name = entry["name"].as_str().unwrap_or_default();
            let command = entry["command"].as_str().unwrap_or_default();
            if name.is_empty() || command.is_empty() {
                continue;
            }
            let args: Vec<String> = entry["args"]
                .as_array()
                .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                .unwrap_or_default();
            let env: Vec<(String, String)> = entry["env"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|e| Some((e["name"].as_str()?.to_string(), e["value"].as_str()?.to_string())))
                        .collect()
                })
                .unwrap_or_default();
            let started =
                tokio::time::timeout(Duration::from_secs(30), McpServer::start(name, command, &args, &env)).await;
            let server = match started {
                Ok(Ok(server)) => server,
                Ok(Err(e)) => {
                    eprintln!("threadrun-harness: MCP {name}: {e:#}");
                    continue;
                }
                Err(_) => {
                    eprintln!("threadrun-harness: MCP {name}: start timed out");
                    continue;
                }
            };
            let init = server
                .request(
                    "initialize",
                    json!({"protocolVersion": "2024-11-05", "capabilities": {},
                        "clientInfo": {"name": "threadrun-harness", "version": env!("CARGO_PKG_VERSION")}}),
                )
                .await;
            if let Err(e) = init {
                eprintln!("threadrun-harness: MCP {name}: {e:#}");
                continue;
            }
            let _ = server.write(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await;
            let Ok(listed) = server.request("tools/list", json!({})).await else {
                eprintln!("threadrun-harness: MCP {name}: no tool list");
                continue;
            };
            {
                let mut map = self.mcp_tools.lock().await;
                for item in listed["tools"].as_array().into_iter().flatten() {
                    let tool = item["name"].as_str().unwrap_or_default();
                    if tool.is_empty() {
                        continue;
                    }
                    let exposed = format!("{}_{}", sanitize(name), sanitize(tool));
                    let spec = json!({"type": "function", "function": {
                        "name": exposed,
                        "description": item["description"].as_str().unwrap_or("An MCP tool"),
                        "parameters": item["inputSchema"].clone(),
                    }});
                    map.insert(exposed, (server.clone(), tool.to_string(), spec));
                }
            }
            self.mcp.lock().await.push(server);
        }
    }

    async fn mcp_specs(&self) -> Vec<Value> {
        self.mcp_tools.lock().await.values().map(|(_, _, spec)| spec.clone()).collect()
    }

    async fn mcp_target(&self, exposed: &str) -> Option<(Arc<McpServer>, String)> {
        self.mcp_tools.lock().await.get(exposed).map(|(server, tool, _)| (server.clone(), tool.clone()))
    }
}

/// The models the harness offers: the free list, plus `THREADRUN_HARNESS_MODELS` (`id|Name|context,id|...`).
fn models() -> Vec<(String, String, u64)> {
    let mut out: Vec<(String, String, u64)> =
        FREE_MODELS.iter().map(|(id, name, context)| (id.to_string(), name.to_string(), *context)).collect();
    if let Ok(extra) = std::env::var("THREADRUN_HARNESS_MODELS") {
        for row in extra.split(',').map(str::trim).filter(|r| !r.is_empty()) {
            let parts: Vec<&str> = row.split('|').map(str::trim).collect();
            let id = parts.first().copied().unwrap_or_default();
            if id.is_empty() || out.iter().any(|(m, _, _)| m.as_str() == id) {
                continue;
            }
            let name = parts.get(1).copied().filter(|s| !s.is_empty()).unwrap_or(id).to_string();
            let context = parts.get(2).and_then(|c| c.parse::<u64>().ok()).unwrap_or(128_000);
            out.push((id.to_string(), name, context));
        }
    }
    out
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(first) => first.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

/// An OpenAI-compatible model provider the built-in harness can call, and where it lives.
struct Provider {
    id: &'static str,
    key: &'static str,
    base: &'static str,
}

const PROVIDERS: &[Provider] = &[
    Provider { id: "opencode", key: "OPENCODE_API_KEY", base: DEFAULT_BASE },
    Provider { id: "opencode-go", key: "OPENCODE_API_KEY", base: "https://opencode.ai/inference/go/openai/v1" },
    Provider { id: "openai", key: "OPENAI_API_KEY", base: "https://api.openai.com/v1" },
    Provider { id: "google", key: "GEMINI_API_KEY", base: "https://generativelanguage.googleapis.com/v1beta/openai" },
    Provider { id: "mistral", key: "MISTRAL_API_KEY", base: "https://api.mistral.ai/v1" },
    Provider { id: "openrouter", key: "OPENROUTER_API_KEY", base: "https://openrouter.ai/api/v1" },
    Provider { id: "deepseek", key: "DEEPSEEK_API_KEY", base: "https://api.deepseek.com/v1" },
    Provider { id: "groq", key: "GROQ_API_KEY", base: "https://api.groq.com/openai/v1" },
    Provider { id: "xai", key: "XAI_API_KEY", base: "https://api.x.ai/v1" },
];

fn provider_of(id: &str) -> Option<&'static Provider> {
    PROVIDERS.iter().find(|p| p.id == id)
}

fn env_key(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// OpenCode's stored logins: from the env when the caller passes them (the terminal), else from the `auth.json`
/// file the sandbox writes before the agent starts (`$OPENCODE_AUTH_JSON` is removed from the env there).
fn opencode_logins() -> serde_json::Map<String, Value> {
    let parse = |raw: &str| match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(logins)) => Some(logins),
        _ => None,
    };
    if let Ok(raw) = std::env::var("OPENCODE_AUTH_JSON")
        && let Some(logins) = parse(&raw)
    {
        return logins;
    }
    if let Some(path) = opencode_auth_path()
        && let Ok(raw) = std::fs::read_to_string(path)
        && let Some(logins) = parse(&raw)
    {
        return logins;
    }
    serde_json::Map::new()
}

fn opencode_auth_path() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir).join("opencode/auth.json"));
    }
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(|home| PathBuf::from(home).join(".local/share/opencode/auth.json"))
}

/// An OpenCode plan key: the env, or the provider's `key` entry in OpenCode's stored logins. Free models need none.
fn opencode_key(provider: &str) -> Option<String> {
    if let Some(key) = env_key("OPENCODE_API_KEY") {
        return Some(key);
    }
    let logins = opencode_logins();
    let names: &[&str] = if provider == "opencode-go" { &["opencode-go"] } else { &["opencode", "opencode-zen"] };
    names.iter().find_map(|name| {
        logins.get(*name).and_then(|v| v["key"].as_str()).map(str::trim).filter(|k| !k.is_empty()).map(String::from)
    })
}

/// The API key for a model provider, or none when this thread has no login for it.
fn key_for(provider: &str) -> Option<String> {
    match provider {
        "opencode" | "opencode-go" => opencode_key(provider),
        _ => provider_key(provider),
    }
}

fn provider_key(provider: &str) -> Option<String> {
    provider_of(provider).and_then(|p| env_key(p.key))
}

/// The key for a custom `THREADRUN_HARNESS_BASE_URL`, picked by host like before.
fn key_for_host(base: &str) -> Option<String> {
    if let Some(key) = env_key("THREADRUN_HARNESS_API_KEY") {
        return Some(key);
    }
    if base.contains("opencode.ai")
        && let Some(key) = opencode_key("opencode")
    {
        return Some(key);
    }
    for p in PROVIDERS {
        if p.id != "opencode"
            && p.id != "opencode-go"
            && base.contains(host_of(p.base))
            && let Some(key) = env_key(p.key)
        {
            return Some(key);
        }
    }
    env_key("OPENCODE_API_KEY")
}

fn host_of(base: &str) -> &str {
    base.split_once("://").map_or(base, |(_, rest)| rest).split('/').next().unwrap_or_default()
}

/// Where a model's request goes and the key it uses: `provider/model` goes to that provider, a bare id to
/// OpenCode (which serves the free models).
fn route(model: &str) -> (String, Option<String>) {
    if let Ok(base) = std::env::var("THREADRUN_HARNESS_BASE_URL") {
        let base = base.trim().trim_end_matches('/').to_string();
        if !base.is_empty() {
            let key = key_for_host(&base);
            return (base, key);
        }
    }
    if let Some((id, _)) = model.split_once('/')
        && let Some(p) = provider_of(id)
    {
        return (p.base.to_string(), key_for(id));
    }
    (DEFAULT_BASE.to_string(), key_for("opencode"))
}

/// The id a provider expects: our `provider/model` names are ours, so strip the provider (OpenRouter ids keep
/// their own slash). A custom base URL and a bare id are sent unchanged.
fn api_model(model: &str) -> String {
    let overridden = std::env::var("THREADRUN_HARNESS_BASE_URL").ok().is_some_and(|v| !v.trim().is_empty());
    api_model_for(model, overridden)
}

/// A local model's picker value is `local/<tag>`; the hosted endpoint at the custom base URL expects the tag.
fn api_model_for(model: &str, overridden: bool) -> String {
    if overridden {
        return model.strip_prefix("local/").unwrap_or(model).to_string();
    }
    if let Some((id, rest)) = model.split_once('/')
        && provider_of(id).is_some()
    {
        return rest.to_string();
    }
    model.to_string()
}

fn cache_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir).join("threadrun");
    }
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(home).join(".cache/threadrun");
    }
    std::env::temp_dir().join("threadrun")
}

/// The model catalog (models.dev, MIT): providers, their models, limits and capabilities. Cached for a day.
async fn models_dev() -> Result<Value> {
    let path = cache_dir().join("models.dev.json");
    let fresh = tokio::fs::metadata(&path)
        .await
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age < Duration::from_secs(24 * 3600));
    if fresh
        && let Ok(bytes) = tokio::fs::read(&path).await
        && let Ok(value) = serde_json::from_slice::<Value>(&bytes)
    {
        return Ok(value);
    }
    match fetch_models_dev().await {
        Ok(bytes) => {
            if let Some(dir) = path.parent() {
                let _ = tokio::fs::create_dir_all(dir).await;
            }
            let _ = tokio::fs::write(&path, &bytes).await;
            let value = serde_json::from_slice(&bytes)?;
            Ok(value)
        }
        Err(e) => {
            let bytes = tokio::fs::read(&path).await.context("reading the models cache")?;
            serde_json::from_slice(&bytes).map_err(|_| e)
        }
    }
}

async fn fetch_models_dev() -> Result<Vec<u8>> {
    let client = reqwest::Client::builder().timeout(Duration::from_secs(20)).build()?;
    let response = client
        .get("https://models.dev/api.json")
        .header("user-agent", "threadrun-harness")
        .send()
        .await?
        .error_for_status()?;
    let bytes = response.bytes().await?;
    Ok(bytes.to_vec())
}

/// The chat models `available` providers offer, as `provider/model` with their context windows. Non-chat and
/// non-text models are left out; the six free models already listed bare are not repeated.
fn models_from_catalog(catalog: &Value, available: &[&str]) -> Vec<(String, String, u64)> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for id in available {
        let Some(models) = catalog.get(*id).and_then(|p| p.get("models")).and_then(Value::as_object) else {
            continue;
        };
        for (model_id, info) in models {
            if *id == "opencode" && FREE_MODELS.iter().any(|(free, _, _)| *free == model_id.as_str()) {
                continue;
            }
            if info["tool_call"].as_bool() == Some(false) {
                continue;
            }
            if let Some(output) = info["modalities"]["output"].as_array()
                && !output.iter().any(|m| m.as_str() == Some("text"))
            {
                continue;
            }
            let full = format!("{id}/{model_id}");
            if !seen.insert(full.clone()) {
                continue;
            }
            let name = info["name"].as_str().filter(|n| !n.is_empty()).unwrap_or(model_id.as_str()).to_string();
            let context = info["limit"]["context"].as_u64().filter(|c| *c > 0).unwrap_or(128_000);
            out.push((full, name, context));
        }
    }
    out
}

/// Offers the models this thread's credentials unlock, then reports the new options. Runs after `session/new` so
/// a slow catalog never delays the session; a failure leaves the free models in place.
async fn discover(app: &App) {
    if std::env::var_os("THREADRUN_HARNESS_OFFLINE").is_some() {
        return;
    }
    if std::env::var("THREADRUN_HARNESS_BASE_URL").ok().is_some_and(|v| !v.trim().is_empty()) {
        return;
    }
    let available: Vec<&'static str> = PROVIDERS.iter().map(|p| p.id).filter(|id| key_for(id).is_some()).collect();
    if available.is_empty() {
        return;
    }
    let Ok(catalog) = models_dev().await else { return };
    let list = models_from_catalog(&catalog, &available);
    if list.is_empty() {
        return;
    }
    *app.dynamic.lock().await = list;
    app.update(json!({"sessionUpdate": "config_option_update", "configOptions": app.config().await})).await;
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn clip(mut s: String, max: usize) -> String {
    if s.len() > max {
        let mut end = max;
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
        s.push_str("\n… (truncated)");
    }
    s
}

fn system_prompt(cwd: &Path) -> String {
    format!(
        "You are Threadrun, a fast coding agent running in a terminal and in a Threadrun sandbox. \
You work in the current directory: {cwd}.\n\n\
Work in small, verifiable steps. Read the relevant files before editing. Prefer the smallest correct change \
and keep the existing style. Run tests or the build when the project has them. Never commit, push or rewrite \
history unless the person explicitly asks. Never print secrets or tokens. When a command or tool fails, read \
the error and fix the cause instead of guessing.\n\n\
Answer in plain, compact prose. Use short sentences. Do not add a summary of what you did unless it helps the \
person decide what to do next. Use fenced code blocks only for code. Cite files as path:line.\n\n\
Tools: bash runs a shell command; read_file reads a file; list_dir lists a directory; grep searches text; \
write_file creates or replaces a file; edit_file replaces an exact old string once. Use them instead of \
guessing about the workspace.",
        cwd = cwd.display()
    )
}

fn tool_specs() -> Value {
    let f = |name: &str, description: &str, properties: Value, required: Value| {
        json!({"type": "function", "function": {
            "name": name, "description": description,
            "parameters": {"type": "object", "properties": properties, "required": required},
        }})
    };
    json!([
        f(
            "bash",
            "Run a shell command in the working directory and return its output.",
            json!({
                "command": {"type": "string", "description": "The command to run"}
            }),
            json!(["command"])
        ),
        f(
            "read_file",
            "Read a text file. Returns numbered lines and stops at a sane limit.",
            json!({
                "path": {"type": "string", "description": "File path relative to the working directory"},
                "offset": {"type": "integer", "description": "First line (1-based)"},
                "limit": {"type": "integer", "description": "How many lines (default 2000)"}
            }),
            json!(["path"])
        ),
        f(
            "list_dir",
            "List a directory, one entry per line.",
            json!({
                "path": {"type": "string", "description": "Directory path (default: the working directory)"}
            }),
            json!([])
        ),
        f(
            "grep",
            "Search files for a regular expression.",
            json!({
                "pattern": {"type": "string", "description": "The regular expression"},
                "path": {"type": "string", "description": "File or directory to search (default: the working directory)"}
            }),
            json!(["pattern"])
        ),
        f(
            "write_file",
            "Create a file or replace its whole contents.",
            json!({
                "path": {"type": "string", "description": "File path"},
                "content": {"type": "string", "description": "The new contents"}
            }),
            json!(["path", "content"])
        ),
        f(
            "edit_file",
            "Replace one exact old string in a file with a new string.",
            json!({
                "path": {"type": "string", "description": "File path"},
                "old": {"type": "string", "description": "The exact text to replace; it must occur once"},
                "new": {"type": "string", "description": "The replacement text"}
            }),
            json!(["path", "old", "new"])
        ),
    ])
}

#[tokio::main]
async fn main() {
    if let Err(e) = run().await {
        eprintln!("threadrun-harness: {e:#}");
        std::process::exit(1);
    }
}

async fn run() -> Result<()> {
    if std::env::args().any(|a| a == "--version" || a == "-V") {
        println!("threadrun-harness {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if std::env::args().any(|a| a == "--help" || a == "-h") {
        println!(
            "threadrun-harness {}: Threadrun's built-in ACP agent.\n\
             It speaks JSON-RPC over stdio and is started by Threadrun; run `thr` to use it in a terminal.\n\
             THREADRUN_HARNESS_MODEL, THREADRUN_HARNESS_BASE_URL and OPENCODE_API_KEY configure it.",
            env!("CARGO_PKG_VERSION")
        );
        return Ok(());
    }
    let cwd = std::env::current_dir().context("working directory")?;
    let model = std::env::var("THREADRUN_HARNESS_MODEL")
        .ok()
        .filter(|m| !m.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_MODEL.to_string());
    let effort =
        std::env::var("THREADRUN_HARNESS_EFFORT").ok().filter(|e| !e.trim().is_empty()).unwrap_or("medium".into());
    let session = format!("thr-{}-{}", std::process::id(), now_ms());
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(600))
        .connect_timeout(Duration::from_secs(20))
        .build()
        .context("http client")?;
    let app = App {
        cwd,
        out: Arc::new(Mutex::new(BufWriter::new(tokio::io::stdout()))),
        pending: Arc::new(Mutex::new(HashMap::new())),
        next_id: Arc::new(AtomicU64::new(1)),
        cancel: Arc::new(AtomicBool::new(false)),
        session_id: Arc::new(Mutex::new(session)),
        model: Arc::new(Mutex::new(model)),
        effort: Arc::new(Mutex::new(effort)),
        history: Arc::new(Mutex::new(Vec::new())),
        tokens: Arc::new(AtomicU64::new(0)),
        http,
        mcp: Arc::new(Mutex::new(Vec::new())),
        mcp_tools: Arc::new(Mutex::new(HashMap::new())),
        dynamic: Arc::new(Mutex::new(Vec::new())),
    };
    let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
    tokio::spawn(read_stdin(tx, app.pending.clone()));
    while let Some(msg) = rx.recv().await {
        let app = app.clone();
        tokio::spawn(async move {
            handle(&app, msg).await;
        });
    }
    Ok(())
}

async fn read_stdin(tx: mpsc::UnboundedSender<Value>, pending: Pending) {
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
        if msg.get("method").is_none() {
            if let Some(id) = msg.get("id").and_then(Value::as_u64)
                && let Some(reply) = pending.lock().await.remove(&id)
            {
                let _ = reply.send(msg);
            }
            continue;
        }
        if tx.send(msg).is_err() {
            break;
        }
    }
}

async fn handle(app: &App, msg: Value) {
    let method = msg["method"].as_str().unwrap_or_default().to_string();
    let id = msg.get("id").cloned().unwrap_or(Value::Null);
    let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));
    match method.as_str() {
        "initialize" => {
            let result = json!({
                "protocolVersion": 1,
                "agentCapabilities": {
                    "promptCapabilities": {"image": false},
                    "loadSession": true,
                },
                "authMethods": [],
            });
            if !id.is_null() {
                app.reply(&id, result).await;
            }
        }
        "session/new" => {
            let session = format!("thr-{}-{}", std::process::id(), now_ms());
            *app.session_id.lock().await = session.clone();
            *app.history.lock().await = Vec::new();
            app.tokens.store(0, SeqCst);
            app.spawn_mcp(&params["mcpServers"]).await;
            app.reply(&id, json!({"sessionId": session, "configOptions": app.config().await})).await;
            let app = app.clone();
            tokio::spawn(async move { discover(&app).await });
        }
        "session/load" => {
            let session = params["sessionId"].as_str().unwrap_or_default().to_string();
            if !session.is_empty() {
                *app.session_id.lock().await = session.clone();
                app.restore(&session).await;
            }
            app.spawn_mcp(&params["mcpServers"]).await;
            app.reply(&id, json!({"sessionId": session, "configOptions": app.config().await})).await;
            let app = app.clone();
            tokio::spawn(async move { discover(&app).await });
        }
        "session/set_config_option" => {
            let config_id = params["configId"].as_str().unwrap_or_default();
            let value = params["value"].as_str().unwrap_or_default().to_string();
            match config_id {
                "model" => *app.model.lock().await = value,
                "effort" => *app.effort.lock().await = value,
                _ => {}
            }
            if id.is_null() {
                app.update(json!({"sessionUpdate": "config_option_update", "configOptions": app.config().await})).await;
            } else {
                app.reply(&id, json!({"configOptions": app.config().await})).await;
            }
        }
        "session/set_model" => {
            *app.model.lock().await = params["modelId"].as_str().unwrap_or(DEFAULT_MODEL).to_string();
            if !id.is_null() {
                app.reply(&id, json!({})).await;
            }
        }
        "session/set_mode" => {
            if !id.is_null() {
                app.reply(&id, json!({})).await;
            }
        }
        "session/cancel" => {
            app.cancel.store(true, SeqCst);
        }
        "session/prompt" => {
            let text = prompt_text(&params["prompt"]);
            if text.trim() == "/compact" {
                compact(app, true).await;
                app.reply(&id, json!({"stopReason": "end_turn"})).await;
                return;
            }
            // The user message goes in before the spawned turn reads it, so the two never race.
            app.history.lock().await.push(json!({"role": "user", "content": text}));
            let app = app.clone();
            tokio::spawn(async move {
                match turn(&app).await {
                    Ok(usage) => {
                        let stop = if app.cancel.load(SeqCst) { "cancelled" } else { "end_turn" };
                        app.reply(
                            &id,
                            json!({"stopReason": stop, "usage": {
                                "inputTokens": usage.input,
                                "outputTokens": usage.output,
                                "cachedReadTokens": 0,
                                "cachedWriteTokens": 0,
                            }}),
                        )
                        .await;
                    }
                    Err(e) => {
                        if !app.cancel.load(SeqCst) {
                            app.error(&id, -32000, format!("{e:#}")).await;
                        } else {
                            app.reply(&id, json!({"stopReason": "cancelled"})).await;
                        }
                    }
                }
                let session = app.session_id.lock().await.clone();
                app.save(&session).await;
            });
        }
        _ => {
            if !id.is_null() {
                app.error(&id, -32601, "method not found").await;
            }
        }
    }
}

fn prompt_text(prompt: &Value) -> String {
    let blocks = prompt.as_array().cloned().unwrap_or_default();
    let mut out = String::new();
    for block in blocks {
        if block["type"] == "text" {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(block["text"].as_str().unwrap_or_default());
        }
    }
    out
}

struct TurnUsage {
    input: u64,
    output: u64,
}

async fn turn(app: &App) -> Result<TurnUsage> {
    app.cancel.store(false, SeqCst);
    let mut rounds = 0;
    let model = app.model.lock().await.clone();
    let size = app.context(&model).await;
    let mut input = 0u64;
    let mut output = 0u64;
    loop {
        if app.cancel.load(SeqCst) {
            break;
        }
        rounds += 1;
        // The last round is answered without tools, so a turn that spent its rounds on tool calls ends with the
        // model's summary instead of an error that threw the work away.
        let wrap_up = rounds > MAX_ROUNDS;
        compact(app, false).await;
        input += estimate_tokens(&app.history.lock().await);
        let (content, tools, usage) = stream(app, !wrap_up).await?;
        output += estimate_tokens(&[json!({"role": "assistant", "content": content})]);
        // The provider's token count is more accurate than the estimate when it sends one.
        input = input.max(usage.0);
        if !content.trim().is_empty() {
            app.history.lock().await.push(json!({"role": "assistant", "content": content}));
        }
        if wrap_up {
            // The wrap-up round is the turn's last, whatever the model returned.
            let said = if content.trim().is_empty() {
                "This turn used its tool calls and the model gave no summary."
            } else {
                "This turn used its tool calls; the answer above is where it stopped."
            };
            app.text(format!("{said} Send another message to carry on.")).await;
            break;
        }
        if tools.is_empty() {
            if content.trim().is_empty() {
                app.text("The model returned an empty answer. Ask again or pick another model with /model.").await;
            }
            break;
        }
        let calls: Vec<Value> = tools
            .iter()
            .map(|t| {
                json!({"id": t.id, "type": "function",
                    "function": {"name": t.name, "arguments": t.arguments}})
            })
            .collect();
        app.history.lock().await.push(json!({
            "role": "assistant",
            "content": if content.trim().is_empty() { Value::Null } else { Value::String(content) },
            "tool_calls": calls,
        }));
        for call in &tools {
            let result = execute(app, call).await;
            app.history.lock().await.push(json!({
                "role": "tool", "tool_call_id": call.id, "content": result,
            }));
        }
    }
    let used = estimate_tokens(&app.history.lock().await);
    app.tokens.store(used, SeqCst);
    app.update(json!({"sessionUpdate": "usage_update", "used": used, "size": size,
        "cost": {"amount": 0.0, "currency": "USD"}}))
        .await;
    Ok(TurnUsage { input, output })
}

/// Keep the conversation inside the model's window: keep the recent turns, drop the middle, and tell the runner.
/// `force` runs on `/compact` even below the harness's own safety threshold.
async fn compact(app: &App, force: bool) {
    let model = app.model.lock().await.clone();
    let size = app.context(&model).await;
    let (used, trimmed) = {
        let mut history = app.history.lock().await;
        let used = estimate_tokens(&history);
        if !force && (used < (size as f64 * 0.82) as u64 || history.len() <= 24) {
            return;
        }
        if history.len() <= 24 {
            (used, false)
        } else {
            let keep = 24;
            let excess = history.len() - keep;
            history.drain(..excess);
            (estimate_tokens(&history), true)
        }
    };
    app.update(json!({"sessionUpdate": "compaction_update", "compactionId": "c1", "status": "in_progress",
        "progress": 0, "compaction_total": 1, "compaction_done": 0}))
        .await;
    if trimmed {
        app.update(json!({"sessionUpdate": "usage_update", "used": used, "size": size})).await;
    }
    app.update(json!({"sessionUpdate": "compaction_update", "compactionId": "c1", "status": "completed",
        "progress": 100}))
        .await;
}

fn estimate_tokens(history: &[Value]) -> u64 {
    let chars: usize = history.iter().map(|m| serde_json::to_string(m).map(|s| s.len()).unwrap_or(0)).sum();
    (chars as u64 / 4).max(1)
}

#[derive(Debug, Clone)]
struct ToolCall {
    id: String,
    name: String,
    arguments: String,
}

#[derive(Default)]
struct Streamed {
    content: String,
    reasoning: String,
    tools: Vec<ToolCall>,
}

/// The tools to offer and the choice to send: none at all on a wrap-up round, so the model answers in words.
fn tool_payload(allow_tools: bool, specs: Value) -> (Value, &'static str) {
    if allow_tools { (specs, "auto") } else { (Value::Array(vec![]), "none") }
}

/// Streams one completion. `usage` is `(prompt + completion tokens, context size)`. Without `tools` the model can
/// only answer, which is how a turn that ran out of rounds still tells the person what it did.
async fn stream(app: &App, allow_tools: bool) -> Result<(String, Vec<ToolCall>, (u64, u64))> {
    let model = app.model.lock().await.clone();
    let mut messages = Vec::with_capacity(2);
    messages.push(json!({"role": "system", "content": system_prompt(&app.cwd)}));
    messages.extend(app.history.lock().await.iter().cloned());
    let mut specs = tool_specs();
    if let Some(list) = specs.as_array_mut() {
        list.extend(app.mcp_specs().await);
    }
    let (specs, choice) = tool_payload(allow_tools, specs);
    let body = json!({
        "model": api_model(&model),
        "messages": messages,
        "tools": specs,
        "tool_choice": choice,
        "stream": true,
        "stream_options": {"include_usage": true},
    });
    let (base, key) = route(&model);
    let url = format!("{base}/chat/completions");
    let mut request = app.http.post(&url).json(&body);
    if let Some(key) = key {
        request = request.bearer_auth(key);
    }
    // OpenCode Go routes by session; without this header its gateway rejects the request with 400.
    if base.contains("opencode.ai") {
        request = request.header("x-opencode-session", format!("ses_{}", app.session_id.lock().await));
    }
    let response = request.send().await.with_context(|| format!("calling {url}"))?;
    let status = response.status();
    if !status.is_success() {
        let detail = response.text().await.unwrap_or_default();
        return Err(anyhow!("the model endpoint returned {status}: {}", friendly(&detail)));
    }
    let mut streamed = Streamed::default();
    let mut pending: HashMap<u64, ToolCall> = HashMap::new();
    let mut buffer = String::new();
    let mut usage = (0u64, 0u64);
    let mut bytes = response.bytes_stream();
    let mut done = false;
    while let Some(chunk) = bytes.next().await {
        if app.cancel.load(SeqCst) {
            break;
        }
        let chunk = chunk.context("reading the model stream")?;
        buffer.push_str(&String::from_utf8_lossy(&chunk));
        while let Some(newline) = buffer.find('\n') {
            let line = buffer[..newline].trim_end_matches('\r').to_string();
            buffer.drain(..=newline);
            let Some(data) = line.strip_prefix("data:") else { continue };
            let data = data.trim();
            if data.is_empty() {
                continue;
            }
            if data == "[DONE]" {
                done = true;
                break;
            }
            let Ok(v) = serde_json::from_str::<Value>(data) else { continue };
            apply_chunk(app, &v, &mut streamed, &mut pending, &mut usage).await;
        }
        if done {
            break;
        }
    }
    streamed.tools = finish_tools(pending);
    Ok((streamed.content, streamed.tools, usage))
}

async fn apply_chunk(
    app: &App,
    v: &Value,
    streamed: &mut Streamed,
    pending: &mut HashMap<u64, ToolCall>,
    usage: &mut (u64, u64),
) {
    if let Some(u) = v.get("usage").filter(|u| u.is_object()) {
        let input = u["prompt_tokens"].as_u64().unwrap_or(0);
        let output = u["completion_tokens"].as_u64().unwrap_or(0);
        let total = u["total_tokens"].as_u64().unwrap_or(input + output);
        if total > 0 {
            usage.0 = total;
        }
    }
    let Some(choice) = v["choices"].as_array().and_then(|c| c.first()) else { return };
    let delta = &choice["delta"];
    if let Some(reasoning) = delta["reasoning_content"].as_str().or_else(|| delta["reasoning"].as_str())
        && !reasoning.is_empty()
    {
        streamed.reasoning.push_str(reasoning);
        app.thought(reasoning.to_string()).await;
    }
    if let Some(content) = delta["content"].as_str()
        && !content.is_empty()
    {
        streamed.content.push_str(content);
        app.text(content.to_string()).await;
    }
    if let Some(calls) = delta["tool_calls"].as_array() {
        for call in calls {
            let index = call["index"].as_u64().unwrap_or(0);
            let entry = pending.entry(index).or_insert_with(|| ToolCall {
                id: call["id"].as_str().unwrap_or_default().to_string(),
                name: String::new(),
                arguments: String::new(),
            });
            if let Some(id) = call["id"].as_str()
                && !id.is_empty()
            {
                entry.id = id.to_string();
            }
            if let Some(name) = call["function"]["name"].as_str() {
                entry.name.push_str(name);
            }
            if let Some(args) = call["function"]["arguments"].as_str() {
                entry.arguments.push_str(args);
            }
        }
    }
}

fn finish_tools(pending: HashMap<u64, ToolCall>) -> Vec<ToolCall> {
    let mut calls: Vec<(u64, ToolCall)> = pending.into_iter().collect();
    calls.sort_by_key(|(index, _)| *index);
    calls
        .into_iter()
        .enumerate()
        .filter_map(|(n, (_, mut call))| {
            if call.name.trim().is_empty() {
                return None;
            }
            if call.id.is_empty() {
                call.id = format!("call_{}", n + 1);
            }
            Some(call)
        })
        .collect()
}

fn friendly(detail: &str) -> String {
    let Ok(v) = serde_json::from_str::<Value>(detail) else { return clip(detail.to_string(), 800) };
    let message = v["error"]["message"].as_str().or_else(|| v["message"].as_str()).unwrap_or(detail);
    message.to_string()
}

async fn execute(app: &App, call: &ToolCall) -> String {
    let args: Value = serde_json::from_str(&call.arguments).unwrap_or_else(|_| json!({}));
    let mcp = app.mcp_target(&call.name).await;
    let (title, kind) = match &mcp {
        Some((server, tool)) => (format!("{} {}", server.name, tool), "other"),
        None => describe(&call.name, &args),
    };
    let call_id = call.id.clone();
    app.update(json!({"sessionUpdate": "tool_call", "toolCallId": call_id, "title": title,
        "kind": kind, "status": "in_progress", "rawInput": args}))
        .await;
    if !permission(app, &call.id, &title, kind, &args).await {
        let output = "The person rejected this tool call.";
        app.update(json!({"sessionUpdate": "tool_call_update", "toolCallId": call_id, "status": "failed",
            "content": [{"type": "content", "content": {"type": "text", "text": output}}]}))
            .await;
        return output.into();
    }
    let result = match mcp {
        Some((server, tool)) => server.call(&tool, &args).await.map(|(text, content)| ToolResult { text, content }),
        None => run_tool(app, &call.name, &args).await,
    };
    match result {
        Ok(result) => {
            app.update(json!({"sessionUpdate": "tool_call_update", "toolCallId": call_id, "status": "completed",
                "content": result.content}))
                .await;
            result.text
        }
        Err(e) => {
            let output = clip(format!("{e:#}"), MAX_TOOL_BYTES);
            app.update(json!({"sessionUpdate": "tool_call_update", "toolCallId": call_id, "status": "failed",
                "content": [{"type": "content", "content": {"type": "text", "text": output}}]}))
                .await;
            output
        }
    }
}

struct ToolResult {
    text: String,
    content: Vec<Value>,
}

fn describe(name: &str, args: &Value) -> (String, &'static str) {
    let path = args["path"].as_str().unwrap_or(".");
    match name {
        "bash" => {
            let command = args["command"].as_str().unwrap_or_default();
            let first = command.lines().next().unwrap_or_default();
            (format!("bash {first}"), "execute")
        }
        "read_file" => (format!("read {path}"), "read"),
        "write_file" => (format!("write {path}"), "edit"),
        "edit_file" => (format!("edit {path}"), "edit"),
        "list_dir" => (format!("list {path}"), "search"),
        "grep" => (format!("search {}", args["pattern"].as_str().unwrap_or_default()), "search"),
        other => (other.to_string(), "other"),
    }
}

async fn permission(app: &App, call: &str, title: &str, kind: &str, args: &Value) -> bool {
    let id = app.next_id.fetch_add(1, SeqCst);
    let (tx, rx) = oneshot::channel();
    app.pending.lock().await.insert(id, tx);
    let session = app.session_id.lock().await.clone();
    app.send(json!({
        "jsonrpc": "2.0", "id": id, "method": "session/request_permission",
        "params": {
            "sessionId": session,
            "toolCall": {"toolCallId": call, "title": title, "kind": kind, "status": "pending", "rawInput": args},
            "options": [
                {"optionId": "allow", "name": "Allow once", "kind": "allow_once"},
                {"optionId": "reject", "name": "Reject", "kind": "reject_once"},
            ],
        },
    }))
    .await;
    let Ok(answer) = tokio::time::timeout(Duration::from_secs(3600), rx).await else {
        app.pending.lock().await.remove(&id);
        return false;
    };
    let answer = match answer {
        Ok(answer) => answer,
        Err(_) => return false,
    };
    let outcome = &answer["result"]["outcome"];
    outcome["outcome"] == "selected" && outcome["optionId"] == "allow"
}

fn resolve_path(cwd: &Path, raw: &str) -> PathBuf {
    let path = Path::new(raw);
    if path.is_absolute() { path.to_path_buf() } else { cwd.join(path) }
}

async fn run_tool(app: &App, name: &str, args: &Value) -> Result<ToolResult> {
    match name {
        "bash" => {
            let command = args["command"].as_str().unwrap_or_default();
            anyhow::ensure!(!command.trim().is_empty(), "bash needs a command");
            let output = command_output(&app.cwd, command, 120).await?;
            let text = clip(output, MAX_TOOL_BYTES);
            Ok(ToolResult { content: vec![content(&text)], text })
        }
        "read_file" => {
            let path = resolve_path(&app.cwd, args["path"].as_str().unwrap_or_default());
            let body = tokio::fs::read_to_string(&path).await.with_context(|| format!("reading {}", path.display()))?;
            let offset = args["offset"].as_u64().unwrap_or(1).max(1) as usize;
            let limit = args["limit"].as_u64().unwrap_or(2000).clamp(1, 5000) as usize;
            let mut out = String::new();
            for (i, line) in body.lines().enumerate().skip(offset - 1).take(limit) {
                out.push_str(&format!("{:>6}\t{}\n", i + 1, line));
            }
            if out.is_empty() {
                out.push_str("(empty)");
            }
            let text = clip(out, MAX_TOOL_BYTES);
            Ok(ToolResult { content: vec![content(&text)], text })
        }
        "list_dir" => {
            let raw = args["path"].as_str().unwrap_or(".");
            let path = resolve_path(&app.cwd, raw);
            let mut entries = Vec::new();
            let mut dir = tokio::fs::read_dir(&path).await.with_context(|| format!("listing {}", path.display()))?;
            while let Some(entry) = dir.next_entry().await? {
                let name = entry.file_name().to_string_lossy().to_string();
                let suffix = if entry.file_type().await.map(|t| t.is_dir()).unwrap_or(false) { "/" } else { "" };
                entries.push(format!("{name}{suffix}"));
                if entries.len() >= 500 {
                    break;
                }
            }
            entries.sort();
            let text = clip(entries.join("\n"), MAX_TOOL_BYTES);
            Ok(ToolResult { content: vec![content(&text)], text })
        }
        "grep" => {
            let pattern = args["pattern"].as_str().unwrap_or_default();
            anyhow::ensure!(!pattern.trim().is_empty(), "grep needs a pattern");
            let raw = args["path"].as_str().unwrap_or(".");
            let path = resolve_path(&app.cwd, raw);
            let mut cmd = tokio::process::Command::new("grep");
            cmd.arg("-rInE")
                .arg("--exclude-dir=.git")
                .arg("--exclude-dir=target")
                .arg("--exclude-dir=node_modules")
                .arg(pattern)
                .arg(&path)
                .current_dir(&app.cwd)
                .kill_on_drop(true);
            let output = tokio::time::timeout(Duration::from_secs(30), cmd.output()).await;
            let output = match output {
                Ok(Ok(output)) => output,
                Ok(Err(e)) => return Err(anyhow!("grep: {e}")),
                Err(_) => return Err(anyhow!("grep timed out")),
            };
            let mut text = String::from_utf8_lossy(&output.stdout).to_string();
            if text.trim().is_empty() {
                text = "No matches.".into();
            }
            let text = clip(text, MAX_TOOL_BYTES);
            Ok(ToolResult { content: vec![content(&text)], text })
        }
        "write_file" => {
            let path = resolve_path(&app.cwd, args["path"].as_str().unwrap_or_default());
            let body = args["content"].as_str().unwrap_or_default();
            if let Some(dir) = path.parent() {
                tokio::fs::create_dir_all(dir).await.ok();
            }
            let old = tokio::fs::read_to_string(&path).await.unwrap_or_default();
            tokio::fs::write(&path, body).await.with_context(|| format!("writing {}", path.display()))?;
            let diff = json!({"type": "diff", "path": display_path(&app.cwd, &path),
                "oldText": old, "newText": body});
            Ok(ToolResult {
                content: vec![diff, content(&format!("Wrote {}", display_path(&app.cwd, &path)))],
                text: format!("Wrote {}", display_path(&app.cwd, &path)),
            })
        }
        "edit_file" => {
            let path = resolve_path(&app.cwd, args["path"].as_str().unwrap_or_default());
            let old = args["old"].as_str().unwrap_or_default();
            let new = args["new"].as_str().unwrap_or_default();
            anyhow::ensure!(!old.is_empty(), "edit_file needs the old text");
            let body = tokio::fs::read_to_string(&path).await.with_context(|| format!("reading {}", path.display()))?;
            let count = body.matches(old).count();
            anyhow::ensure!(count == 1, "the old text occurs {count} times; make it unique");
            let next = body.replacen(old, new, 1);
            tokio::fs::write(&path, &next).await.with_context(|| format!("writing {}", path.display()))?;
            let diff = json!({"type": "diff", "path": display_path(&app.cwd, &path),
                "oldText": body, "newText": next});
            Ok(ToolResult {
                content: vec![diff, content(&format!("Edited {}", display_path(&app.cwd, &path)))],
                text: format!("Edited {}", display_path(&app.cwd, &path)),
            })
        }
        other => Err(anyhow!("unknown tool {other}")),
    }
}

fn content(text: &str) -> Value {
    json!({"type": "content", "content": {"type": "text", "text": text}})
}

fn display_path(cwd: &Path, path: &Path) -> String {
    path.strip_prefix(cwd).unwrap_or(path).display().to_string()
}

async fn command_output(cwd: &Path, command: &str, timeout_secs: u64) -> Result<String> {
    let mut child = tokio::process::Command::new("sh");
    child
        .arg("-c")
        .arg(command)
        .current_dir(cwd)
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let output = match tokio::time::timeout(Duration::from_secs(timeout_secs), child.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(e)) => return Err(anyhow!("running the command: {e}")),
        Err(_) => return Err(anyhow!("the command ran longer than {timeout_secs}s")),
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let mut text = String::new();
    if !stdout.trim().is_empty() {
        text.push_str(&stdout);
    }
    if !stderr.trim().is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&stderr);
    }
    if text.trim().is_empty() {
        text = "(no output)".into();
    }
    if !output.status.success() {
        text.push_str(&format!("\n(exit {})", output.status.code().unwrap_or(-1)));
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn models_include_the_free_default() {
        let list = models();
        assert!(list.iter().any(|(id, _, c)| id == DEFAULT_MODEL && *c > 0));
    }

    #[test]
    fn prompt_text_joins_text_blocks() {
        let prompt = json!([{"type": "text", "text": "a"}, {"type": "image", "data": "x"},
            {"type": "text", "text": "b"}]);
        assert_eq!(prompt_text(&prompt), "a\nb");
    }

    #[test]
    fn tool_calls_are_sorted_and_named() {
        let mut pending = HashMap::new();
        pending.insert(1, ToolCall { id: String::new(), name: "bash".into(), arguments: "{}".into() });
        pending.insert(0, ToolCall { id: "x".into(), name: "read_file".into(), arguments: "{}".into() });
        let calls = finish_tools(pending);
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].name, "read_file");
        assert_eq!(calls[1].id, "call_2");
    }

    #[test]
    fn a_wrap_up_round_offers_no_tools() {
        let specs = tool_specs();
        let (tools, choice) = tool_payload(true, specs.clone());
        assert_eq!(choice, "auto");
        assert!(!tools.as_array().unwrap().is_empty());
        // The turn's last round can only answer, so the model summarises instead of calling another tool.
        let (tools, choice) = tool_payload(false, specs);
        assert_eq!(choice, "none");
        assert!(tools.as_array().unwrap().is_empty());
    }

    #[test]
    fn estimate_counts_messages() {
        let h = vec![json!({"role": "user", "content": "x".repeat(400)})];
        assert!(estimate_tokens(&h) >= 100);
    }

    #[test]
    fn clip_stays_on_a_char_boundary() {
        let s = clip("é".repeat(10), 5);
        assert!(s.starts_with('é'));
    }

    #[test]
    fn a_local_model_is_sent_by_its_ollama_tag() {
        assert_eq!(api_model_for("local/qwen3:4b", true), "qwen3:4b");
        assert_eq!(api_model_for("qwen3:4b", true), "qwen3:4b", "a bare id is unchanged");
        assert_eq!(api_model_for("openai/gpt-5", false), "gpt-5");
    }

    #[test]
    fn routes_provider_models_to_their_endpoints() {
        assert_eq!(route("big-pickle").0, DEFAULT_BASE);
        assert_eq!(route("opencode-go/kimi").0, "https://opencode.ai/inference/go/openai/v1");
        assert_eq!(route("mistral/ministral-8b-2512").0, "https://api.mistral.ai/v1");
        assert_eq!(route("openai/gpt-4.1").0, "https://api.openai.com/v1");
    }

    #[test]
    fn strips_the_provider_prefix_for_the_api() {
        assert_eq!(api_model("mistral/ministral-8b-2512"), "ministral-8b-2512");
        assert_eq!(api_model("openrouter/anthropic/claude-opus-5"), "anthropic/claude-opus-5");
        assert_eq!(api_model("big-pickle"), "big-pickle");
    }

    #[test]
    fn catalog_lists_chat_models_for_available_providers() {
        let catalog = json!({
            "mistral": {"models": {
                "ministral-8b-2512": {"name": "Ministral 3 8B", "tool_call": true,
                    "modalities": {"output": ["text"]}, "limit": {"context": 262144}},
                "voxtral-tts": {"name": "Voxtral TTS", "tool_call": false,
                    "modalities": {"output": ["audio"]}}
            }},
            "openai": {"models": {
                "gpt-4.1": {"name": "GPT-4.1", "tool_call": true,
                    "modalities": {"output": ["text"]}, "limit": {"context": 1000000}}
            }}
        });
        let list = models_from_catalog(&catalog, &["mistral"]);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].0, "mistral/ministral-8b-2512");
        assert_eq!(list[0].1, "Ministral 3 8B");
        assert_eq!(list[0].2, 262144);
        assert!(models_from_catalog(&catalog, &[]).is_empty());
    }
}
