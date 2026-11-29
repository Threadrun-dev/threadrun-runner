//! API keys only: before Gemini CLI, Pi, Oh My Pi or Mistral Vibe starts, any subscription or account sign-in (OAuth)
//! is removed from its home and its environment. Vendors don't allow third-party tools to use those sign-ins
//! (Google's Gemini CLI terms, Anthropic's Claude.ai terms), and on a shared runner they would be shared logins.
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::path::Path;

/// Environment variables a harness must not see: they would sign it in with a subscription, or move its home away
/// from the one cleaned here.
pub fn blocked(harness: &str, key: &str) -> bool {
    let oauth = key.ends_with("_OAUTH_TOKEN") || matches!(key, "ANTHROPIC_AUTH_TOKEN" | "COPILOT_GITHUB_TOKEN");
    match harness {
        "gemini" => matches!(key, "GOOGLE_GENAI_USE_GCA" | "GEMINI_CLI_HOME"),
        "vibe" => key == "VIBE_HOME",
        "pi" => oauth || key == "PI_CODING_AGENT_DIR",
        "omp" => {
            oauth
                || matches!(
                    key,
                    "CURSOR_ACCESS_TOKEN"
                        | "PI_CODING_AGENT_DIR"
                        | "PI_CONFIG_DIR"
                        | "OMP_PROFILE"
                        | "PI_PROFILE"
                        | "OMP_AUTH_BROKER_URL"
                        | "OMP_AUTH_BROKER_TOKEN"
                )
        }
        _ => false,
    }
}

/// Removes blocked variables from `env` and prepares the harness's files under `home`. Returns what to add to the
/// harness's environment.
pub fn prepare(harness: &str, home: &Path, env: &mut Vec<(String, String)>) -> Result<Vec<(String, String)>> {
    env.retain(|(k, _)| !blocked(harness, k));
    let inherited: Vec<(String, String)> = std::env::vars().collect();
    let has_key =
        |key: &dyn Fn(&str) -> bool| env.iter().chain(&inherited).any(|(k, v)| key(k) && !v.trim().is_empty());
    match harness {
        "gemini" => {
            if !has_key(&|k| k == "GEMINI_API_KEY") {
                bail!("Gemini CLI needs a Gemini API key: add your Gemini API key in Settings → Accounts.");
            }
            gemini(home)?;
            Ok(vec![("GEMINI_CLI_TRUST_WORKSPACE".into(), "true".into())])
        }
        "pi" | "omp" => {
            if harness == "pi" {
                pi(&home.join(".pi/agent/auth.json"))?;
            } else {
                omp(home)?;
            }
            if !has_key(&|k| k.ends_with("_API_KEY")) {
                let name = if harness == "pi" { "Pi" } else { "Oh My Pi" };
                bail!(
                    "{name} needs an API key: add your Anthropic, OpenAI, Google Gemini or OpenRouter API key in \
                     Settings → Accounts."
                );
            }
            Ok(vec![])
        }
        "vibe" => {
            if !has_key(&|k| k == "MISTRAL_API_KEY") {
                bail!(
                    "Mistral Vibe needs a Mistral API key: create a Vibe key in Mistral's admin panel and add it in \
                     Settings → Accounts."
                );
            }
            vibe(home)?;
            // Ask before edits and commands, like the other harnesses: the policy answers what it asks. Telemetry
            // and update checks stay off (the sandbox reaches only what its egress policy allows).
            Ok(vec![
                ("VIBE_DEFAULT_AGENT".into(), "ask".into()),
                ("VIBE_ENABLE_AUTO_APPROVE".into(), "false".into()),
                ("VIBE_ENABLE_TELEMETRY".into(), "false".into()),
                ("VIBE_ENABLE_UPDATE_CHECKS".into(), "false".into()),
                ("VIBE_ENABLE_AUTO_UPDATE".into(), "false".into()),
            ])
        }
        _ => Ok(vec![]),
    }
}

/// OpenCode's logins without an Anthropic subscription sign-in (Claude Pro/Max): OpenCode no longer offers it, but
/// an older login file may still hold one. Anthropic API keys (`type: "api"`) stay.
pub fn opencode_auth(json: &str) -> String {
    match serde_json::from_str::<Value>(json) {
        Ok(Value::Object(mut logins)) if logins.get("anthropic").is_some_and(|a| a["type"] == "oauth") => {
            logins.remove("anthropic");
            Value::Object(logins).to_string()
        }
        _ => json.to_string(),
    }
}

/// Gemini CLI: Gemini API key sign-in, enforced in its settings; a cached Google sign-in is deleted.
fn gemini(home: &Path) -> Result<()> {
    let dir = home.join(".gemini");
    for f in ["oauth_creds.json", "google_accounts.json"] {
        remove(&dir.join(f))?;
    }
    let path = dir.join("settings.json");
    let mut settings: Value = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    let auth = json!({"selectedType": "gemini-api-key", "enforcedType": "gemini-api-key", "useExternal": false});
    // No update checks or usage statistics: the sandbox reaches only what its egress policy allows.
    for (section, key, value) in [
        ("security", "auth", auth),
        ("general", "enableAutoUpdate", false.into()),
        ("general", "enableAutoUpdateNotification", false.into()),
        ("privacy", "usageStatisticsEnabled", false.into()),
    ] {
        if !settings[section].is_object() {
            settings[section] = json!({});
        }
        settings[section][key] = value;
    }
    std::fs::create_dir_all(&dir)?;
    std::fs::write(&path, serde_json::to_string_pretty(&settings)?)?;
    Ok(())
}

/// Pi: only API-key entries stay in `auth.json` (each entry is `{"type": "api_key" | "oauth", …}`).
fn pi(path: &Path) -> Result<()> {
    let Ok(text) = std::fs::read_to_string(path) else { return Ok(()) };
    let Ok(Value::Object(mut logins)) = serde_json::from_str(&text) else {
        return remove(path);
    };
    let before = logins.len();
    logins.retain(|_, v| v["type"] == "api_key");
    if logins.len() != before {
        std::fs::write(path, serde_json::to_string_pretty(&Value::Object(logins))?)?;
    }
    Ok(())
}

/// Oh My Pi: its stored logins (`agent.db`) and `.env` files go; the image's settings overlay disables the
/// subscription providers (see `docker/omp.yml`).
fn omp(home: &Path) -> Result<()> {
    let agent = home.join(".omp/agent");
    for f in ["agent.db", "agent.db-wal", "agent.db-shm", ".env"] {
        remove(&agent.join(f))?;
    }
    remove(&home.join(".omp/.env"))?;
    remove(&home.join(".omp/auth-broker.token"))
}

/// Mistral Vibe reads a project's `AGENTS.md`, `.vibe` setup and skills only from a trusted folder. The sandbox is
/// the thread's own, so its home is trusted before the agent starts (which also covers the checkout under it).
fn vibe(home: &Path) -> Result<()> {
    let dir = home.join(".vibe");
    let path = dir.join("trusted_folders.toml");
    if !path.exists() {
        std::fs::create_dir_all(&dir)?;
        let trusted = serde_json::to_string(&home.display().to_string())?;
        std::fs::write(&path, format!("trusted = [{trusted}]\nuntrusted = []\n"))?;
    }
    Ok(())
}

fn remove(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("removing {}", path.display()))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home(name: &str) -> std::path::PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("../../target/test-work/hygiene-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn gemini_uses_the_api_key_and_forgets_google_sign_ins() {
        let home = home("gemini");
        write(&home.join(".gemini/oauth_creds.json"), "{}");
        write(
            &home.join(".gemini/settings.json"),
            r#"{"mcpServers":{"x":{}},"security":{"auth":{"selectedType":"oauth-personal"},"folderTrust":{"enabled":true}}}"#,
        );
        let mut env = pairs(&[("GEMINI_API_KEY", "k"), ("GOOGLE_GENAI_USE_GCA", "true"), ("GEMINI_CLI_HOME", "/x")]);
        let add = prepare("gemini", &home, &mut env).unwrap();
        assert_eq!(env, pairs(&[("GEMINI_API_KEY", "k")]));
        assert_eq!(add, pairs(&[("GEMINI_CLI_TRUST_WORKSPACE", "true")]));
        assert!(!home.join(".gemini/oauth_creds.json").exists());
        let s: Value =
            serde_json::from_str(&std::fs::read_to_string(home.join(".gemini/settings.json")).unwrap()).unwrap();
        assert_eq!(s["security"]["auth"]["selectedType"], "gemini-api-key");
        assert_eq!(s["security"]["auth"]["enforcedType"], "gemini-api-key");
        assert_eq!(s["security"]["folderTrust"]["enabled"], true, "other settings stay");
        assert_eq!(s["privacy"]["usageStatisticsEnabled"], false);
        assert!(s["mcpServers"]["x"].is_object());

        let fresh = self::home("gemini-fresh");
        prepare("gemini", &fresh, &mut pairs(&[("GEMINI_API_KEY", "k")])).unwrap();
        let s: Value =
            serde_json::from_str(&std::fs::read_to_string(fresh.join(".gemini/settings.json")).unwrap()).unwrap();
        assert_eq!(s["security"]["auth"]["enforcedType"], "gemini-api-key");
    }

    #[test]
    fn without_a_key_they_say_where_to_add_one() {
        if std::env::vars().any(|(k, _)| k.ends_with("_API_KEY")) {
            return;
        }
        let err = prepare("gemini", &home("gemini-nokey"), &mut pairs(&[("GEMINI_API_KEY", " ")])).unwrap_err();
        assert!(err.to_string().contains("add your Gemini API key in Settings → Accounts"), "{err}");
        let err = prepare("omp", &home("omp-nokey"), &mut pairs(&[("ANTHROPIC_OAUTH_TOKEN", "a")])).unwrap_err();
        assert!(err.to_string().starts_with("Oh My Pi needs an API key"), "{err}");
    }

    #[test]
    fn pi_keeps_api_keys_only() {
        let home = home("pi");
        let auth = home.join(".pi/agent/auth.json");
        write(
            &auth,
            r#"{"anthropic":{"type":"oauth","access":"a","refresh":"r","expires":1},"openai":{"type":"api_key","key":"sk"},"github-copilot":{"type":"oauth"}}"#,
        );
        let mut env = pairs(&[
            ("ANTHROPIC_API_KEY", "sk-ant"),
            ("ANTHROPIC_OAUTH_TOKEN", "oat"),
            ("ANTHROPIC_AUTH_TOKEN", "t"),
            ("COPILOT_GITHUB_TOKEN", "gho"),
            ("PI_CODING_AGENT_DIR", "/elsewhere"),
            ("OPENROUTER_API_KEY", "or"),
        ]);
        assert!(prepare("pi", &home, &mut env).unwrap().is_empty());
        assert_eq!(env, pairs(&[("ANTHROPIC_API_KEY", "sk-ant"), ("OPENROUTER_API_KEY", "or")]));
        let left: Value = serde_json::from_str(&std::fs::read_to_string(&auth).unwrap()).unwrap();
        assert_eq!(left, json!({"openai": {"type": "api_key", "key": "sk"}}));

        write(&auth, "not json");
        prepare("pi", &home, &mut pairs(&[("OPENAI_API_KEY", "sk")])).unwrap();
        assert!(!auth.exists(), "an unreadable login file goes");
    }

    #[test]
    fn omp_starts_without_stored_logins() {
        let home = home("omp");
        for f in [".omp/agent/agent.db", ".omp/agent/agent.db-wal", ".omp/agent/.env", ".omp/.env"] {
            write(&home.join(f), "x");
        }
        write(&home.join(".omp/agent/sessions/s.jsonl"), "{}");
        let mut env = pairs(&[
            ("OPENAI_API_KEY", "sk"),
            ("OPENAI_CODEX_OAUTH_TOKEN", "c"),
            ("XAI_OAUTH_TOKEN", "x"),
            ("ANTHROPIC_OAUTH_TOKEN", "a"),
            ("OMP_PROFILE", "work"),
            ("OMP_AUTH_BROKER_URL", "http://broker"),
        ]);
        prepare("omp", &home, &mut env).unwrap();
        assert_eq!(env, pairs(&[("OPENAI_API_KEY", "sk")]));
        for f in [".omp/agent/agent.db", ".omp/agent/agent.db-wal", ".omp/agent/.env", ".omp/.env"] {
            assert!(!home.join(f).exists(), "{f}");
        }
        assert!(home.join(".omp/agent/sessions/s.jsonl").exists(), "sessions stay");
    }

    #[test]
    fn vibe_asks_first_and_trusts_the_sandbox() {
        let home = home("vibe");
        let mut env = pairs(&[("MISTRAL_API_KEY", "m"), ("VIBE_HOME", "/elsewhere")]);
        let add = prepare("vibe", &home, &mut env).unwrap();
        assert_eq!(env, pairs(&[("MISTRAL_API_KEY", "m")]));
        for (key, value) in [
            ("VIBE_DEFAULT_AGENT", "ask"),
            ("VIBE_ENABLE_AUTO_APPROVE", "false"),
            ("VIBE_ENABLE_TELEMETRY", "false"),
            ("VIBE_ENABLE_UPDATE_CHECKS", "false"),
            ("VIBE_ENABLE_AUTO_UPDATE", "false"),
        ] {
            assert!(add.contains(&(key.to_string(), value.to_string())), "{key}");
        }
        let trust = std::fs::read_to_string(home.join(".vibe/trusted_folders.toml")).unwrap();
        assert!(trust.contains(&format!("\"{}\"", home.display())), "{trust}");
        assert!(prepare("vibe", &self::home("vibe-no-key"), &mut pairs(&[])).is_err(), "a key is required");
    }

    #[test]
    fn opencode_drops_claude_subscription_logins_only() {
        let auth = r#"{"anthropic":{"type":"oauth","refresh":"r"},"github-copilot":{"type":"oauth","refresh":"g"}}"#;
        let left: Value = serde_json::from_str(&opencode_auth(auth)).unwrap();
        assert_eq!(left, json!({"github-copilot": {"type": "oauth", "refresh": "g"}}));
        let key = r#"{"anthropic":{"type":"api","key":"sk-ant"}}"#;
        assert_eq!(opencode_auth(key), key);
    }

    #[test]
    fn other_harnesses_are_left_alone() {
        let mut env = pairs(&[("ANTHROPIC_OAUTH_TOKEN", "a"), ("CODEX_HOME", "/c")]);
        assert!(prepare("opencode", &home("other"), &mut env).unwrap().is_empty());
        assert_eq!(env.len(), 2);
    }
}
