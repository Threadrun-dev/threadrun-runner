//! What Threadrun enforces itself, what depends on the harness asking for permission, and the login files that
//! never go into workspace archives. Shared by the server, sandboxd and the app's Governance page.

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
