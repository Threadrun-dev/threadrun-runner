//! `install_toolchain`: the MCP server that enables one of the runner's cached
//! toolchains for this thread. It asks the control plane first, so the policy
//! decides and the thread's log records it. The toolchain itself is already in
//! the runner's read-only cache, so nothing is downloaded and nothing is copied.
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::path::Path;

/// The runner's read-only cache, mounted in every sandbox.
const CACHE: &str = "/opt/toolchains";
const WORK: &str = "/work";

pub fn mcp() -> Result<()> {
    let langs: Vec<String> = std::env::var("THREADRUN_TOOLCHAINS")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect();
    let url = std::env::var("THREADRUN_TOOLCHAIN_URL").unwrap_or_default();
    let token = std::env::var("THREADRUN_TOOLCHAIN_TOKEN").unwrap_or_default();
    let mut out = std::io::stdout();
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
        let Some(id) = msg.get("id").cloned() else { continue };
        let reply = match msg["method"].as_str().unwrap_or_default() {
            "initialize" => Ok(json!({
                "protocolVersion": msg["params"]["protocolVersion"].as_str().unwrap_or("2024-11-05"),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "threadrun-toolchain", "version": env!("CARGO_PKG_VERSION")},
            })),
            "tools/list" => Ok(json!({"tools": [tool(&langs)]})),
            "tools/call" => Ok(call(&msg["params"], &langs, &url, &token)),
            "ping" => Ok(json!({})),
            _ => Err(json!({"code": -32601, "message": "method not found"})),
        };
        let frame = match reply {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err(error) => json!({"jsonrpc": "2.0", "id": id, "error": error}),
        };
        writeln!(out, "{frame}")?;
        out.flush()?;
    }
    Ok(())
}

fn tool(langs: &[String]) -> Value {
    json!({
        "name": "install_toolchain",
        "description": "Enable a language toolchain in this workspace. Use it when a build tool (cargo, go, java, \
                        mvn, dotnet) is missing; do not use apt-get or curl installers.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "language": {"type": "string", "enum": langs, "description": "The language whose toolchain to enable."}
            },
            "required": ["language"]
        }
    })
}

fn call(params: &Value, langs: &[String], url: &str, token: &str) -> Value {
    let lang = params["arguments"]["language"].as_str().unwrap_or_default();
    match enable(lang, langs, url, token) {
        Ok(text) => json!({"content": [{"type": "text", "text": text}], "isError": false}),
        Err(e) => json!({"content": [{"type": "text", "text": format!("{e:#}")}], "isError": true}),
    }
}

fn enable(lang: &str, langs: &[String], url: &str, token: &str) -> Result<String> {
    if !langs.iter().any(|l| l == lang) {
        bail!("{lang} is not available on this runner. Ask an admin to add it to the runner's toolchains.");
    }
    let dir = Path::new(CACHE).join(lang);
    if !dir.is_dir() {
        bail!("{lang} is not in the runner's cache yet.");
    }
    permit(url, token, lang)?;
    let root = Path::new(WORK).join(".toolchains");
    std::fs::create_dir_all(&root)?;
    std::fs::write(root.join(format!("{lang}.on")), b"")?;
    write_env(&root)?;
    let version = std::fs::read_to_string(dir.join(".version")).unwrap_or_default();
    let version = version.trim();
    let env = std::fs::read_to_string(dir.join("env")).unwrap_or_default();
    let mut text = format!("{lang} is ready");
    if !version.is_empty() {
        text.push_str(&format!(" ({version})"));
    }
    text.push_str(".\nRun the tool normally; the shims use it. Its variables:\n");
    for line in env.lines().filter(|l| l.contains('=')) {
        text.push_str(line);
        text.push('\n');
    }
    Ok(text)
}

/// The variables of every toolchain enabled in this workspace, for the shims and the next agent start.
fn write_env(root: &Path) -> Result<()> {
    let mut text = String::new();
    for entry in std::fs::read_dir(root)? {
        let path = entry?.path();
        if path.extension().and_then(|e| e.to_str()) != Some("on") {
            continue;
        }
        let Some(lang) = path.file_stem().and_then(|s| s.to_str()) else { continue };
        if let Ok(env) = std::fs::read_to_string(Path::new(CACHE).join(lang).join("env")) {
            text.push_str(&env);
            if !env.ends_with('\n') {
                text.push('\n');
            }
        }
    }
    std::fs::write(root.join("env"), text)?;
    Ok(())
}

/// Asks the control plane whether the policy lets this thread use the toolchain.
fn permit(url: &str, token: &str, lang: &str) -> Result<()> {
    let auth = format!("Authorization: Bearer {token}");
    let target = format!("{url}/{lang}");
    let out = std::process::Command::new("curl")
        .arg("-fsS")
        .arg("-X")
        .arg("POST")
        .arg("-H")
        .arg(&auth)
        .arg(&target)
        .output()
        .context("curl is missing from the sandbox image")?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
        bail!("the runner did not allow {lang}: {why}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tool_lists_only_the_runner_s_languages() {
        let t = tool(&["rust".into(), "go".into()]);
        assert_eq!(t["inputSchema"]["properties"]["language"]["enum"], json!(["rust", "go"]));
        assert_eq!(t["name"], "install_toolchain");
    }

    #[test]
    fn an_unknown_language_is_refused_before_any_request() {
        let err = enable("java", &["rust".into()], "http://127.0.0.1:1", "t.sig").unwrap_err();
        assert!(format!("{err:#}").contains("not available on this runner"));
    }
}
