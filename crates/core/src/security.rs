//! What Threadrun enforces itself, what depends on the harness asking for permission, and the login files that
//! never go into workspace archives. Shared by the server, sandboxd, the CLI and the app's Governance page.

use serde_json::Value;

/// How a governance control is enforced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Enforcement {
    /// The container runtime or the control plane applies it, whatever the agent or harness does.
    Infrastructure,
    /// The control plane decides, but only for the actions the harness asks permission for.
    Harness,
    /// Records, flags or limits after the fact: it detects rather than prevents.
    Advisory,
}

impl Enforcement {
    pub fn label(self) -> &'static str {
        match self {
            Enforcement::Infrastructure => "Enforced by Threadrun",
            Enforcement::Harness => "Depends on the harness asking",
            Enforcement::Advisory => "Detection and records",
        }
    }
}

/// Every governance control and how it is enforced.
pub const CONTROLS: [(&str, Enforcement); 11] = [
    (
        "Own container: no Docker socket, no Linux capabilities, read-only system files, non-root user",
        Enforcement::Infrastructure,
    ),
    ("Memory, CPU and process limits per sandbox", Enforcement::Infrastructure),
    ("Own internal network: the internet only through the egress proxy and its allowlist", Enforcement::Infrastructure),
    ("Roles: who may run threads, change the policy or answer approvals", Enforcement::Infrastructure),
    ("Tool rules (Allow, Ask, Deny) and approvals", Enforcement::Harness),
    ("Always-denied commands", Enforcement::Harness),
    ("Forbidden permission modes", Enforcement::Harness),
    ("Audit log hash chain", Enforcement::Advisory),
    ("Redaction of keys and tokens in logs", Enforcement::Advisory),
    ("Activity and egress logs", Enforcement::Advisory),
    ("Budgets, counted from the usage the harness reports", Enforcement::Advisory),
];

/// Why a harness that older threads used can't run anymore; their history, files and exports stay readable.
pub fn retired(_harness: &str) -> Option<&'static str> {
    None
}

/// Whether tool rules and always-denied commands reach a harness in a permission mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolRules {
    /// The harness asks before some actions (see the note); the policy answers those requests.
    WhenAsked,
    /// The harness doesn't ask in this mode: only the controls enforced by Threadrun apply.
    Off,
}

/// How tool rules apply to `harness` in permission `mode` (`""` = its default), with a plain explanation.
pub fn tool_rules(harness: &str, mode: &str) -> (ToolRules, &'static str) {
    const OFF: &str = "In this mode the harness doesn't ask for permission, so tool rules and always-denied commands \
                       don't apply. The sandbox's own limits (container, network, resources) still do.";
    match (harness, mode) {
        ("opencode", _) => (
            ToolRules::WhenAsked,
            "Threadrun starts OpenCode so that it asks before every edit, shell command and web fetch; your rules \
             answer. Reads, searches and MCP tools don't ask.",
        ),
        ("threadrun", _) => (
            ToolRules::WhenAsked,
            "The built-in Threadrun harness asks before every tool it runs; your rules answer. Reads and searches are \
             allowed by default.",
        ),
        ("gemini", "yolo") => (ToolRules::Off, OFF),
        ("gemini", "autoEdit") => (
            ToolRules::WhenAsked,
            "In this mode Gemini CLI edits files without asking and asks before shell commands; your rules answer \
             what it asks.",
        ),
        ("gemini", _) => (
            ToolRules::WhenAsked,
            "Gemini CLI asks before edits and shell commands (not before reads and searches); your rules answer what \
             it asks.",
        ),
        ("pi", _) => (
            ToolRules::Off,
            "Pi never asks for permission: it edits files and runs commands on its own, so tool rules and \
             always-denied commands don't apply. The sandbox's own limits (container, network, resources) still do.",
        ),
        ("omp", _) => (
            ToolRules::WhenAsked,
            "Threadrun starts Oh My Pi so that it asks before every edit and command; your rules answer. Reads and \
             searches don't ask.",
        ),
        // Threadrun starts Vibe in its Ask mode and turns its Auto Approve mode off.
        ("vibe", "accept-edits") => (
            ToolRules::WhenAsked,
            "In this mode Mistral Vibe applies file edits without asking and asks before commands and other risky \
             actions; your rules answer what it asks.",
        ),
        ("vibe", "auto-approve") => (ToolRules::Off, OFF),
        ("vibe", _) => (
            ToolRules::WhenAsked,
            "Threadrun starts Mistral Vibe so that it asks before edits, commands and other risky actions; your \
             rules answer what it asks. Reads and searches don't ask.",
        ),
        ("codex", "agent-full-access" | "full-access" | "danger-full-access") => (ToolRules::Off, OFF),
        ("codex", _) => (
            ToolRules::WhenAsked,
            "Codex edits files and runs commands inside its workspace without asking. It asks only to go further \
             (other folders, the network); your rules answer what it asks.",
        ),
        _ => (ToolRules::WhenAsked, "The harness chooses what it asks permission for; your rules answer what it asks."),
    }
}

/// The selected mode turns off every harness-mediated rule.
pub fn bypasses(harness: &str, mode: &str) -> bool {
    tool_rules(harness, mode).0 == ToolRules::Off
}

/// Codex's login, under the sandbox's home (`/work`).
pub const CODEX_AUTH: &str = ".codex/auth.json";
/// OpenCode's logins (one entry per provider), under the sandbox's home.
pub const OPENCODE_AUTH: &str = ".local/share/opencode/auth.json";

/// Login and token files of harnesses and tools, matched as path suffixes anywhere in a workspace. Archives leave
/// them out; sandboxd writes the harness logins again, from the thread's encrypted setup, whenever its agent starts.
pub const CREDENTIAL_FILES: [&str; 11] = [
    CODEX_AUTH,
    OPENCODE_AUTH,
    ".claude/.credentials.json",
    ".gemini/oauth_creds.json",
    ".pi/agent/auth.json",
    ".omp/agent/agent.db",
    // Mistral Vibe's API key, when it has no OS keyring to keep it in.
    ".vibe/.env",
    ".config/gh/hosts.yml",
    ".git-credentials",
    ".netrc",
    ".docker/config.json",
];

/// Whether `path` (relative, e.g. `work/.codex/auth.json`) is a credential file.
pub fn is_credential(path: &std::path::Path) -> bool {
    CREDENTIAL_FILES.iter().any(|f| path.ends_with(f))
}

/// How the control plane answers a harness's permission request for a tool call.
pub fn decide(policy: &crate::Policy, kind: &str, title: &str, input: &str) -> (crate::Rule, String) {
    if let Some(p) = policy.deny_patterns.iter().find(|p| denied(p, title, input)) {
        return (crate::Rule::Deny, format!("matches denied pattern \"{p}\""));
    }
    let kind = if kind.is_empty() { "other" } else { kind };
    let rule = policy.rule(kind);
    (
        rule,
        format!(
            "{kind} tools are {}",
            match rule {
                crate::Rule::Allow => "allowed",
                crate::Rule::Ask => "subject to approval",
                crate::Rule::Deny => "denied",
            }
        ),
    )
}

/// Whether a tool call matches a denied pattern: as text (ignoring case and spacing), or as shell commands. The
/// same command still matches behind `sudo`, `env` or `VAR=…` prefixes, a path (`/bin/rm`), quotes, `sh -c '…'`,
/// with its short flags reordered or split (`rm -fr /`, `rm -r -f /`), and anywhere in a `;`, `&&`, `||` or `|`
/// chain. It can't follow variables, scripts or aliases: it's a guard against common mistakes, not a sandbox.
fn denied(pattern: &str, title: &str, input: &str) -> bool {
    let pattern = squash(pattern);
    if pattern.is_empty() {
        return false;
    }
    let mut texts = vec![title.to_string(), input.to_string()];
    if let Ok(v) = serde_json::from_str::<Value>(input) {
        strings(&v, &mut texts);
    }
    let want = commands(&pattern);
    texts.iter().any(|t| {
        let t = squash(t);
        t.contains(&pattern) || (!want.is_empty() && chained(&commands(&t), &want))
    })
}

fn squash(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// String values of a tool's input; an array of strings (an argv, as Codex sends) also as one shell line.
fn strings(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) => out.push(s.clone()),
        Value::Array(a) if !a.is_empty() && a.iter().all(Value::is_string) => {
            let argv = a.iter().filter_map(Value::as_str).map(|w| format!("'{}'", w.replace('\'', r"'\''")));
            out.push(argv.collect::<Vec<_>>().join(" "));
        }
        Value::Array(a) => a.iter().for_each(|v| strings(v, out)),
        Value::Object(o) => o.values().for_each(|v| strings(v, out)),
        _ => {}
    }
}

/// How a command is joined to the one before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Start,
    Then,
    And,
    Or,
    Pipe,
}

type Commands = Vec<(Op, Vec<String>)>;

const WRAPPERS: [&str; 11] =
    ["sudo", "doas", "env", "command", "builtin", "exec", "nohup", "time", "nice", "timeout", "xargs"];
const SHELLS: [&str; 6] = ["sh", "bash", "zsh", "dash", "ksh", "ash"];

/// A shell line as simple commands (words after quote removal), each with the operator before it.
fn commands(line: &str) -> Commands {
    let mut out = vec![];
    parse(line, 0, &mut out);
    out
}

fn parse(line: &str, depth: usize, out: &mut Commands) {
    let (mut words, mut word, mut quoted, mut op) = (vec![], String::new(), false, Op::Start);
    let mut chars = line.chars().peekable();
    let end = |word: &mut String, quoted: &mut bool, words: &mut Vec<String>| {
        if !word.is_empty() || *quoted {
            words.push(std::mem::take(word));
        }
        *quoted = false;
    };
    while let Some(c) = chars.next() {
        let next = match c {
            '\'' => {
                quoted = true;
                word.extend(chars.by_ref().take_while(|c| *c != '\''));
                continue;
            }
            '"' => {
                quoted = true;
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => word.extend(chars.next()),
                        c => word.push(c),
                    }
                }
                continue;
            }
            '\\' => {
                word.extend(chars.next().filter(|c| *c != '\n'));
                continue;
            }
            '&' if chars.next_if_eq(&'&').is_some() => Op::And,
            '|' if chars.next_if_eq(&'|').is_some() => Op::Or,
            '|' => {
                chars.next_if_eq(&'&');
                Op::Pipe
            }
            '$' if chars.next_if_eq(&'(').is_some() => Op::Then,
            ';' | '\n' | '&' | '(' | ')' | '`' => Op::Then,
            c if c.is_whitespace() => {
                end(&mut word, &mut quoted, &mut words);
                continue;
            }
            c => {
                word.push(c);
                continue;
            }
        };
        end(&mut word, &mut quoted, &mut words);
        simple(op, std::mem::take(&mut words), depth, out);
        op = next;
    }
    end(&mut word, &mut quoted, &mut words);
    simple(op, words, depth, out);
}

/// Adds one simple command without what doesn't change it: variable assignments, wrappers like `sudo` and
/// `env`, and the command's path. A shell's `-c` script and `eval`'s words are parsed as commands too.
fn simple(op: Op, mut words: Vec<String>, depth: usize, out: &mut Commands) {
    let assignment = |w: &str| {
        w.split_once('=').is_some_and(|(k, _)| {
            !k.is_empty()
                && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && !k.starts_with(|c: char| c.is_ascii_digit())
        })
    };
    let name = |w: &str| w.rsplit('/').next().filter(|n| !n.is_empty()).unwrap_or(w).to_string();
    loop {
        let Some(first) = words.first() else { return };
        if assignment(first) {
            words.remove(0);
        } else if WRAPPERS.contains(&name(first).as_str()) {
            words.remove(0);
            // The wrapper's own options and values (`sudo -u root`, `timeout 10s`, `nice -n 5`).
            while let Some(w) = words.first() {
                let numeric = w.trim_end_matches(['s', 'm', 'h']).parse::<f64>().is_ok();
                if matches!(w.as_str(), "-u" | "-g" | "-n" | "-s" | "-k") {
                    words.drain(..2.min(words.len()));
                } else if w.starts_with('-') || numeric || assignment(w) {
                    words.remove(0);
                } else {
                    break;
                }
            }
        } else {
            break;
        }
    }
    words[0] = name(&words[0]);
    let script = match words[0].as_str() {
        s if SHELLS.contains(&s) => words
            .iter()
            .position(|w| w.len() > 1 && w.starts_with('-') && !w.starts_with("--") && w.contains('c'))
            .and_then(|i| words.get(i + 1).cloned()),
        "eval" => Some(words[1..].join(" ")),
        _ => None,
    };
    out.push((op, words));
    if let Some(script) = script.filter(|_| depth < 4) {
        parse(&script, depth + 1, out);
    }
}

/// Whether `want` appears in `have` as consecutive commands joined the same way.
fn chained(have: &[(Op, Vec<String>)], want: &[(Op, Vec<String>)]) -> bool {
    have.windows(want.len()).any(|w| {
        w.iter().zip(want).enumerate().all(|(i, ((hop, h), (wop, wn)))| {
            let joined = if i == 0 { *wop == Op::Start || hop == wop } else { hop == wop };
            joined && same(h, wn)
        })
    })
}

/// Same command, with every word of `want` among its arguments; short flags count letter by letter.
fn same(have: &[String], want: &[String]) -> bool {
    let flags = |w: &str| {
        w.strip_prefix('-').filter(|f| !f.is_empty() && f.chars().all(|c| c.is_ascii_alphabetic())).map(String::from)
    };
    let have_flags: String = have[1..].iter().filter_map(|h| flags(h)).collect();
    have[0] == want[0]
        && want[1..].iter().all(|w| match flags(w) {
            Some(letters) => letters.chars().all(|l| have_flags.contains(l)),
            None => have[1..].contains(w),
        })
}
