//! Self-service harness login: runs the vendor's own login command under a PTY (`script`), streams its
//! output so the user can finish the browser step in the desktop app, and hands back the credential. The login's
//! own files are removed once handed back: the app keeps the credential, not this sandbox.
use anyhow::{Result, bail};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use threadrun_core::{Kind, State};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin};
use tokio::sync::Mutex;

/// `(kind, transient)`: transient events (credentials) are sent with seq 0 and never logged.
pub type Emit = Arc<dyn Fn(Kind, bool) + Send + Sync>;

pub struct Login {
    stdin: Arc<Mutex<ChildStdin>>,
    child: Arc<Mutex<Child>>,
}

impl Login {
    /// `harness` is `codex` or `opencode:<provider>` (github-copilot, openai, anthropic…). Gemini CLI, Pi,
    /// Oh My Pi and Mistral Vibe use API keys only: they have no login here.
    pub fn start(harness: &str, home: PathBuf, emit: Emit) -> Result<Login> {
        let command = match harness.split_once(':') {
            _ if harness == "codex" => "codex login --device-auth".to_string(),
            Some(("opencode", "openai")) => r#"opencode auth login -p openai -m "ChatGPT Pro/Plus (headless)""#.into(),
            Some(("opencode", p)) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') => {
                format!("opencode auth login -p {p}")
            }
            _ => bail!("{harness} has no interactive login"),
        };
        let opencode_auth = home.join(threadrun_core::security::OPENCODE_AUTH);
        let codex_auth = home.join(threadrun_core::security::CODEX_AUTH);
        let codex_home = codex_auth.parent().expect("a folder").to_path_buf();
        std::fs::create_dir_all(&codex_home)?;
        // A very wide PTY keeps long OAuth URLs on one line.
        let mut child = tokio::process::Command::new("script")
            .args(["-qfec", &format!("stty cols 2000 rows 50; {command}"), "/dev/null"])
            .env("CODEX_HOME", &codex_home)
            .env("HOME", &home)
            .env_remove("THREADRUN_TOKEN")
            .env_remove("THREADRUN_CONTROL")
            .env("TERM", "xterm-256color")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let (stdin, mut stdout) = (child.stdin.take().expect("piped"), child.stdout.take().expect("piped"));
        let (child, stdin) = (Arc::new(Mutex::new(child)), Arc::new(Mutex::new(stdin)));
        let (waiter, answer) = (child.clone(), stdin.clone());
        tokio::spawn(async move {
            let (mut buf, mut pending, mut seen, mut got) = ([0u8; 4096], String::new(), HashSet::new(), false);
            let mut answered = false;
            while let Ok(n @ 1..) = stdout.read(&mut buf).await {
                pending.push_str(&String::from_utf8_lossy(&buf[..n]));
                while let Some(end) = pending.find(['\n', '\r']) {
                    let line = strip_ansi(&pending[..end]).trim().to_string();
                    pending.drain(..=end);
                    if !line.is_empty() && seen.insert(line.clone()) {
                        // GitHub Copilot first asks for the deployment; GitHub.com is the default choice.
                        if !answered && line.contains("GitHub.com") {
                            answered = true;
                            let _ = answer.lock().await.write_all(b"\r").await;
                        }
                        emit(Kind::Text(format!("{line}\n")), false);
                    }
                }
            }
            let _ = waiter.lock().await.wait().await;
            // OpenCode 2.x keeps its logins in a database, not `auth.json`: read the database when the file is gone.
            if !opencode_auth.exists()
                && let Some(auth) = Login::opencode_database(&opencode_auth).await
            {
                let _ = std::fs::write(&opencode_auth, &auth);
            }
            for (key, path) in [("CODEX_AUTH_JSON", codex_auth), ("OPENCODE_AUTH_JSON", opencode_auth)] {
                if let Ok(auth) = std::fs::read_to_string(&path) {
                    let _ = std::fs::remove_file(&path);
                    got = true;
                    emit(Kind::Credential { key: key.into(), value: auth }, true);
                    emit(Kind::Text("✓ Signed in\n".into()), false);
                }
            }
            if !got {
                emit(Kind::Error("Login did not complete".into()), false);
            }
            emit(Kind::State(if got { State::Closed } else { State::Failed }), false);
        });
        Ok(Login { stdin, child })
    }

    /// The logins OpenCode 2.x keeps in `opencode.db` next to `auth.json`, as the `auth.json` shape the app stores.
    async fn opencode_database(auth_json: &std::path::Path) -> Option<String> {
        let db = auth_json.with_file_name("opencode.db");
        let out = tokio::process::Command::new("sqlite3")
            .args(["-separator", "\t"])
            .arg(&db)
            .arg("select integration_id, value from credential")
            .output()
            .await
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let mut map = serde_json::Map::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let Some((provider, value)) = line.split_once('\t') else { continue };
            let Ok(mut value) = serde_json::from_str::<serde_json::Value>(value) else { continue };
            if value["type"] == "key" {
                value["type"] = "api".into();
            }
            map.insert(provider.to_string(), value);
        }
        (!map.is_empty()).then(|| serde_json::Value::Object(map).to_string())
    }

    /// Answers the login prompt, e.g. the code shown in the browser after authorizing.
    pub async fn input(&self, text: &str) -> Result<()> {
        let mut w = self.stdin.lock().await;
        w.write_all(format!("{}\r", text.trim()).as_bytes()).await?;
        Ok(w.flush().await?)
    }

    pub async fn close(&self) {
        let _ = self.child.lock().await.kill().await;
    }
}

/// Strips terminal escapes. TUIs (e.g. Ink) move the cursor instead of printing spaces and
/// wrap URLs in OSC 8 hyperlinks, so cursor-forward becomes spaces and link targets are kept.
fn strip_ansi(s: &str) -> String {
    let (mut out, mut chars) = (String::new(), s.chars().peekable());
    while let Some(c) = chars.next() {
        match (c, chars.peek()) {
            ('\x1b', Some('[')) => {
                chars.next();
                let mut params = String::new();
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        if c == 'C' {
                            out.push_str(&" ".repeat(params.parse().unwrap_or(1).min(200)));
                        }
                        break;
                    }
                    params.push(c);
                }
            }
            ('\x1b', Some(']')) => {
                chars.next();
                let mut body = String::new();
                while let Some(c) = chars.next() {
                    if c == '\x07' || (c == '\x1b' && chars.next_if_eq(&'\\').is_some()) {
                        break;
                    }
                    body.push(c);
                }
                if let Some((_, uri)) = body.strip_prefix("8;").and_then(|b| b.split_once(';'))
                    && !uri.is_empty()
                {
                    out.push_str(&format!(" {uri} "));
                }
            }
            ('\x1b', _) => {
                chars.next();
            }
            (c, _) if !c.is_control() => out.push(c),
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_escapes() {
        let s = "\x1b[1mBrowser\x1b[1Cdidn't\x1b[2Copen\x1b[0m \x1b]8;id=1;https://example.com/x?a=1\x1b\\(c to copy)\x1b]8;;\x07";
        assert_eq!(strip_ansi(s), "Browser didn't  open  https://example.com/x?a=1 (c to copy)");
    }

    #[tokio::test]
    async fn claude_and_api_key_harnesses_have_no_login() {
        let home = std::env::temp_dir();
        for h in ["claude-code", "gemini", "pi", "omp", "vibe"] {
            let err = Login::start(h, home.clone(), Arc::new(|_, _| {})).err().expect("no login");
            assert!(err.to_string().contains("has no interactive login"), "{h}: {err}");
        }
    }
}
