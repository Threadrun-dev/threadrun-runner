//! Persistent task state, repository memory and auditable episode traces for the built-in harness.
//!
//! The harness treats completion as evidence: requirements are recorded in task state, checks attach exit status
//! and output summaries to those requirements, and every turn writes an episode that separates verified work from
//! unverified claims. Context compaction only drops raw history after archiving it; task state and memory survive.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub const MAX_ITEMS: usize = 20;
pub const MAX_ITEM_CHARS: usize = 400;
pub const MAX_CHECKS: usize = 40;
pub const MAX_FILES: usize = 80;
pub const MAX_MEMORY: usize = 80;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Check {
    pub requirement: String,
    pub command: String,
    pub passed: bool,
    #[serde(default)]
    pub exit_code: Option<i32>,
    pub summary: String,
    pub at: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct TaskState {
    #[serde(default)]
    pub goal: String,
    #[serde(default)]
    pub requirements: Vec<String>,
    #[serde(default)]
    pub plan: Vec<String>,
    #[serde(default)]
    pub open_questions: Vec<String>,
    #[serde(default)]
    pub next_steps: Vec<String>,
    #[serde(default)]
    pub checks: Vec<Check>,
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub updated_at: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct MemoryFact {
    pub kind: String,
    pub text: String,
    pub source: String,
    pub at: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct MemoryFile {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub facts: Vec<MemoryFact>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Entropy {
    #[serde(default)]
    pub files_touched: Vec<String>,
    #[serde(default)]
    pub test_files_touched: Vec<String>,
    #[serde(default)]
    pub manifests_touched: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct TurnTrace {
    pub index: u32,
    pub model: String,
    pub status: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub tool_calls: u32,
    pub evidence: String,
    pub at: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Episode {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub session: String,
    #[serde(default)]
    pub started_at: u64,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub turns: Vec<TurnTrace>,
    #[serde(default)]
    pub tools: BTreeMap<String, u64>,
    #[serde(default)]
    pub tool_failures: u64,
    #[serde(default)]
    pub reviews: u64,
    #[serde(default)]
    pub compactions: u64,
    #[serde(default)]
    pub compacted_messages: u64,
    #[serde(default)]
    pub entropy: Entropy,
    #[serde(default)]
    pub updated_at: u64,
}

impl Episode {
    pub fn new(session: &str, model: &str, now: u64) -> Self {
        Self {
            version: 1,
            session: session.to_string(),
            started_at: now,
            model: model.to_string(),
            updated_at: now,
            ..Default::default()
        }
    }

    pub fn note_tool(&mut self, name: &str, ok: bool, now: u64) {
        *self.tools.entry(name.to_string()).or_default() += 1;
        if !ok {
            self.tool_failures += 1;
        }
        self.updated_at = now;
    }

    pub fn note_review(&mut self, now: u64) {
        self.reviews += 1;
        self.updated_at = now;
    }

    pub fn note_compaction(&mut self, dropped: usize, now: u64) {
        if dropped > 0 {
            self.compactions += 1;
            self.compacted_messages += dropped as u64;
            self.updated_at = now;
        }
    }

    pub fn note_file(&mut self, path: &str, now: u64) {
        let path = clip(path, 300);
        if path.is_empty() {
            return;
        }
        push_unique(&mut self.entropy.files_touched, &path, 200);
        let lower = path.to_ascii_lowercase();
        let name = lower.rsplit('/').next().unwrap_or(&lower);
        if lower.contains("/test") || lower.starts_with("test") || name.contains("_test.") || name.contains(".test.")
            || name.contains(".spec.") || name.starts_with("spec_")
        {
            push_unique(&mut self.entropy.test_files_touched, &path, 200);
        }
        if is_manifest(name) {
            push_unique(&mut self.entropy.manifests_touched, &path, 200);
        }
        self.updated_at = now;
    }

    pub fn record_turn(
        &mut self,
        model: &str,
        status: &str,
        usage: (u64, u64),
        tools: u32,
        evidence: &str,
        now: u64,
    ) {
        if self.turns.len() >= 200 {
            let keep = self.turns.len() - 199;
            self.turns.drain(..keep);
        }
        let index = self.turns.len() as u32 + 1;
        self.turns.push(TurnTrace {
            index,
            model: model.to_string(),
            status: status.to_string(),
            input_tokens: usage.0,
            output_tokens: usage.1,
            tool_calls: tools,
            evidence: evidence.to_string(),
            at: now,
        });
        self.updated_at = now;
    }
}

fn is_manifest(name: &str) -> bool {
    matches!(
        name,
        "cargo.toml"
            | "cargo.lock"
            | "package.json"
            | "package-lock.json"
            | "pnpm-lock.yaml"
            | "yarn.lock"
            | "bun.lockb"
            | "pyproject.toml"
            | "requirements.txt"
            | "poetry.lock"
            | "go.mod"
            | "go.sum"
            | "pom.xml"
            | "build.gradle"
            | "build.gradle.kts"
            | "gemfile"
            | "gemfile.lock"
    )
}

fn push_unique(items: &mut Vec<String>, value: &str, cap: usize) {
    if items.iter().any(|have| have == value) {
        return;
    }
    items.push(value.to_string());
    if items.len() > cap {
        let excess = items.len() - cap;
        items.drain(..excess);
    }
}

pub fn clip(value: &str, max: usize) -> String {
    let value = value.trim();
    if value.chars().count() <= max {
        return value.to_string();
    }
    let truncated: String = value.chars().take(max).collect();
    format!("{truncated}…")
}

fn string_list(value: Option<&Value>, max_items: usize, max_chars: usize) -> Option<Vec<String>> {
    let items = value?.as_array()?;
    let mut out = Vec::new();
    for item in items {
        let Some(text) = item.as_str() else { continue };
        let text = clip(text, max_chars);
        if !text.is_empty() && !out.iter().any(|have| have == &text) {
            out.push(text);
            if out.len() >= max_items {
                break;
            }
        }
    }
    Some(out)
}

impl TaskState {
    /// Applies a `task_state` tool call. Missing fields stay as they are; arrays replace their field. With no
    /// fields the call is a read and leaves the state untouched.
    pub fn apply_update(&mut self, args: &Value, now: u64) -> bool {
        let mut changed = false;
        if let Some(goal) = args["goal"].as_str() {
            let goal = clip(goal, 800);
            if goal != self.goal {
                self.goal = goal;
                changed = true;
            }
        }
        let fields: [(&str, fn(&mut Self) -> &mut Vec<String>); 4] = [
            ("requirements", |s| &mut s.requirements),
            ("plan", |s| &mut s.plan),
            ("open_questions", |s| &mut s.open_questions),
            ("next_steps", |s| &mut s.next_steps),
        ];
        for (name, field) in fields {
            if let Some(list) = string_list(args.get(name), MAX_ITEMS, MAX_ITEM_CHARS) {
                let slot = field(self);
                if *slot != list {
                    *slot = list;
                    changed = true;
                }
            }
        }
        if changed {
            self.updated_at = now;
        }
        changed
    }

    pub fn record_check(
        &mut self,
        requirement: &str,
        command: &str,
        passed: bool,
        exit_code: Option<i32>,
        output: &str,
        now: u64,
    ) -> Check {
        let requirement = clip(requirement, MAX_ITEM_CHARS);
        let requirement = if requirement.is_empty() { "check".to_string() } else { requirement };
        let command = clip(command, 800);
        let check = Check {
            requirement: requirement.clone(),
            command: command.clone(),
            passed,
            exit_code,
            summary: check_summary(output, passed),
            at: now,
        };
        if let Some(index) = self
            .checks
            .iter()
            .position(|have| same_requirement(&have.requirement, &requirement) && have.command == command)
        {
            self.checks.remove(index);
        }
        self.checks.push(check.clone());
        if self.checks.len() > MAX_CHECKS {
            let excess = self.checks.len() - MAX_CHECKS;
            self.checks.drain(..excess);
        }
        self.updated_at = now;
        check
    }

    pub fn record_file(&mut self, path: &str, now: u64) {
        let path = clip(path, 300);
        if path.is_empty() || self.files.iter().any(|have| have == &path) {
            return;
        }
        self.files.push(path);
        if self.files.len() > MAX_FILES {
            let excess = self.files.len() - MAX_FILES;
            self.files.drain(..excess);
        }
        self.updated_at = now;
    }

    pub fn is_empty(&self) -> bool {
        self.goal.is_empty()
            && self.requirements.is_empty()
            && self.plan.is_empty()
            && self.open_questions.is_empty()
            && self.next_steps.is_empty()
            && self.checks.is_empty()
            && self.files.is_empty()
    }

    pub fn missing_requirements(&self) -> Vec<String> {
        self.requirements
            .iter()
            .filter(|req| !self.checks.iter().any(|check| check.passed && same_requirement(&check.requirement, req)))
            .cloned()
            .collect()
    }

    /// Evidence verdict: `verified` only when passing checks cover every requirement (or there are checks and no
    /// stated requirements), `partial` when checks pass but a stated requirement has none, `failed` when any latest
    /// check failed, and `unverified` when no check ran.
    pub fn evidence_status(&self) -> &'static str {
        if self.checks.is_empty() {
            return "unverified";
        }
        if self.checks.iter().any(|check| !check.passed) {
            return "failed";
        }
        if self.requirements.is_empty() || self.missing_requirements().is_empty() {
            "verified"
        } else {
            "partial"
        }
    }

    /// A short, harness-written footer shown once per turn so the person can see what was actually verified.
    pub fn evidence_footer(&self) -> String {
        let passed = self.checks.iter().filter(|check| check.passed).count();
        match self.evidence_status() {
            "verified" => format!(
                "Evidence: verified — {} passing check{}.",
                passed,
                if passed == 1 { "" } else { "s" }
            ),
            "partial" => {
                let missing = self.missing_requirements();
                format!(
                    "Evidence: partial — {} passing check{}; no passing check for: {}.",
                    passed,
                    if passed == 1 { "" } else { "s" },
                    clip(&missing.join("; "), 200)
                )
            }
            "failed" => {
                let check = self.checks.iter().rev().find(|check| !check.passed);
                match check {
                    Some(check) => format!("Evidence: failed — `{}` ({}).", check.requirement, check.summary),
                    None => "Evidence: failed — a check failed.".to_string(),
                }
            }
            _ => {
                if self.requirements.is_empty() {
                    "Evidence: unverified — no checks recorded.".to_string()
                } else {
                    format!(
                        "Evidence: unverified — no checks recorded for {} requirement{}.",
                        self.requirements.len(),
                        if self.requirements.len() == 1 { "" } else { "s" }
                    )
                }
            }
        }
    }

    pub fn summary(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!("Goal: {}\n", if self.goal.is_empty() { "(not set)" } else { &self.goal }));
        push_section(&mut out, "Requirements", &self.requirements);
        push_section(&mut out, "Plan", &self.plan);
        push_section(&mut out, "Open questions", &self.open_questions);
        push_section(&mut out, "Next steps", &self.next_steps);
        if !self.files.is_empty() {
            push_section(&mut out, "Files changed", &self.files);
        }
        if self.checks.is_empty() {
            out.push_str("Checks: none\n");
        } else {
            out.push_str("Checks:\n");
            for check in &self.checks {
                out.push_str(&format!(
                    "- {} [{}] `{}` — {}\n",
                    if check.passed { "PASS" } else { "FAIL" },
                    check.requirement,
                    check.command,
                    check.summary
                ));
            }
        }
        let missing = self.missing_requirements();
        out.push_str(&format!("Evidence: {}\n", self.evidence_status()));
        if !missing.is_empty() && !self.checks.is_empty() {
            out.push_str(&format!("Missing verified checks for: {}\n", missing.join("; ")));
        }
        clip(&out, 6000)
    }
}

fn push_section(out: &mut String, title: &str, items: &[String]) {
    if items.is_empty() {
        return;
    }
    out.push_str(&format!("{title}:\n"));
    for item in items {
        out.push_str(&format!("- {item}\n"));
    }
}

fn same_requirement(left: &str, right: &str) -> bool {
    left.trim().eq_ignore_ascii_case(right.trim())
}

fn check_summary(output: &str, passed: bool) -> String {
    if passed {
        let lines: Vec<&str> = output.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
        return clip(lines.last().copied().unwrap_or("passed"), 240);
    }
    let interesting: Vec<&str> = output
        .lines()
        .map(str::trim)
        .filter(|line| {
            let lower = line.to_ascii_lowercase();
            lower.contains("error") || lower.contains("fail") || lower.contains("panic") || lower.contains("assert")
        })
        .take(4)
        .collect();
    if !interesting.is_empty() {
        return clip(&interesting.join(" | "), 300);
    }
    let tail: Vec<&str> = output.lines().map(str::trim).filter(|line| !line.is_empty()).rev().take(3).collect();
    let joined = tail.into_iter().rev().collect::<Vec<_>>().join(" | ");
    clip(if joined.is_empty() { "failed" } else { &joined }, 300)
}

/// Rejects obvious credentials from durable memory and the episode-facing tool paths. This is a safety net, not a
/// substitute for the prompt rule: the model should never put secrets in a fact, check or task state.
pub fn looks_like_secret(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if [
        "-----begin ",
        "password=",
        "passwd=",
        "secret=",
        "api_key=",
        "apikey=",
        "client_secret=",
        "authorization: bearer",
        "aws_secret_access_key",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        return true;
    }
    let prefixes = ["ghp_", "github_pat_", "gho_", "sk-", "xoxb-", "xoxp-", "akia", "aiza"];
    text.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';' | '(' | ')' | '`'))
        .any(|part| {
            let part = part.trim().trim_start_matches("token=").trim_start_matches("key=");
            prefixes.iter().any(|prefix| part.to_ascii_lowercase().starts_with(prefix))
        })
}

/// Adds a durable fact unless the same text is already remembered. Returns true when it was added.
pub fn add_memory(facts: &mut Vec<MemoryFact>, kind: &str, text: &str, source: &str, now: u64) -> bool {
    let text = clip(text, 800);
    if text.is_empty() {
        return false;
    }
    if facts.iter().any(|fact| fact.text.eq_ignore_ascii_case(&text)) {
        return false;
    }
    let kind = clip(kind, 40);
    facts.push(MemoryFact {
        kind: if kind.is_empty() { "fact".into() } else { kind },
        text,
        source: source.to_string(),
        at: now,
    });
    if facts.len() > MAX_MEMORY {
        let excess = facts.len() - MAX_MEMORY;
        facts.drain(..excess);
    }
    true
}

pub fn memory_prompt(facts: &[MemoryFact], max_chars: usize) -> String {
    let mut out = String::new();
    for fact in facts.iter().rev() {
        let line = format!("- [{}] {}\n", fact.kind, fact.text);
        if out.len() + line.len() > max_chars {
            break;
        }
        out.push_str(&line);
    }
    out
}

/// Where a compaction cuts history: keep at least `keep` recent messages, but start the kept suffix at a user
/// message when possible so a tool result is never orphaned from the assistant call that produced it.
pub fn compaction_cut(history: &[Value], keep: usize) -> usize {
    if history.len() <= keep {
        return 0;
    }
    let target = history.len().saturating_sub(keep);
    if let Some(offset) =
        history[target..].iter().position(|message| message["role"].as_str() == Some("user"))
    {
        return target + offset;
    }
    let mut cut = target;
    while cut < history.len() && history[cut]["role"].as_str() == Some("tool") {
        cut += 1;
    }
    cut
}

/// Produces a compact, deterministic map of repository files without embeddings or a network call.
pub fn summarize_repo_map(mut files: Vec<String>) -> String {
    files.sort();
    files.dedup();
    let total = files.len();
    let mut dirs: BTreeMap<String, usize> = BTreeMap::new();
    let mut manifests = Vec::new();
    let mut tests = Vec::new();
    for path in &files {
        let first = path.split('/').next().unwrap_or(path);
        let group = if path.contains('/') { format!("{first}/") } else { "(root)".to_string() };
        *dirs.entry(group).or_default() += 1;
        let lower = path.to_ascii_lowercase();
        let name = lower.rsplit('/').next().unwrap_or(&lower);
        if is_manifest(name) {
            push_unique(&mut manifests, path, 30);
        }
        if lower.contains("/test") || lower.starts_with("test") || name.contains("_test.") || name.contains(".test.")
            || name.contains(".spec.") || lower.contains("/specs/")
        {
            push_unique(&mut tests, path, 30);
        }
    }
    let mut out = format!("Repository files: {total}\n");
    if !dirs.is_empty() {
        out.push_str("Top-level groups:\n");
        for (dir, count) in dirs.iter().take(30) {
            out.push_str(&format!("- {dir} ({count})\n"));
        }
    }
    if !manifests.is_empty() {
        out.push_str("Manifests:\n");
        for path in &manifests {
            out.push_str(&format!("- {path}\n"));
        }
    }
    if !tests.is_empty() {
        out.push_str("Test files:\n");
        for path in &tests {
            out.push_str(&format!("- {path}\n"));
        }
    }
    let shown: Vec<&String> = files.iter().take(160).collect();
    if !shown.is_empty() {
        out.push_str("Files:\n");
        for path in &shown {
            out.push_str(&format!("- {path}\n"));
        }
        if total > shown.len() {
            out.push_str(&format!("… {} more files\n", total - shown.len()));
        }
    }
    clip(&out, 12_000)
}


#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn task_state_tracks_requirements_and_verification() {
        let mut task = TaskState::default();
        assert!(task.apply_update(
            &json!({
                "goal": "fix the parser",
                "requirements": ["reject empty input", "keep CRLF"],
                "plan": ["add test", "fix"],
                "next_steps": ["run tests"]
            }),
            10
        ));
        assert_eq!(task.evidence_status(), "unverified");
        task.record_check("reject empty input", "cargo test", false, Some(101), "test failed: assertion", 11);
        assert_eq!(task.evidence_status(), "failed");
        assert!(task.summary().contains("FAIL [reject empty input]"));
        task.record_check("reject empty input", "cargo test", true, Some(0), "ok. 4 passed", 12);
        assert_eq!(task.checks.len(), 1, "the latest result for the same check replaces the stale failure");
        assert_eq!(task.evidence_status(), "partial");
        task.record_check("keep CRLF", "cargo test crlf", true, Some(0), "ok. 1 passed", 13);
        assert_eq!(task.evidence_status(), "verified");
        assert!(task.missing_requirements().is_empty());
        assert_eq!(task.evidence_footer(), "Evidence: verified — 2 passing checks.");
    }

    #[test]
    fn evidence_footer_names_unverified_and_missing_work() {
        let mut task = TaskState { requirements: vec!["tests pass".into(), "docs build".into()], ..Default::default() };
        assert_eq!(TaskState::default().evidence_footer(), "Evidence: unverified — no checks recorded.");
        assert!(task.evidence_footer().contains("no checks recorded for 2 requirements"));
        task.record_check("tests pass", "cargo test", true, Some(0), "ok", 1);
        assert!(task.evidence_footer().contains("partial"));
        assert!(task.evidence_footer().contains("docs build"));
        task.record_check("docs build", "docs", false, Some(1), "error: build failed", 2);
        assert!(task.evidence_footer().contains("failed"));
        assert!(task.evidence_footer().contains("docs build"));
    }

    #[test]
    fn task_state_replaces_lists_and_ignores_bad_values() {
        let mut task = TaskState::default();
        task.apply_update(&json!({"plan": ["one", "two"], "goal": "g"}), 1);
        task.apply_update(&json!({"plan": ["three"], "requirements": "not-an-array", "goal": 7}), 2);
        assert_eq!(task.goal, "g");
        assert_eq!(task.plan, ["three"]);
        assert!(task.requirements.is_empty());
        assert!(!task.apply_update(&json!({}), 3));
    }

    #[test]
    fn checks_without_requirements_can_verify_and_failures_are_summarized() {
        let mut task = TaskState::default();
        task.record_check("unit tests", "cargo test", true, Some(0), "test result: ok. 2 passed", 1);
        assert_eq!(task.evidence_status(), "verified");
        task.record_check("lint", "cargo clippy", false, Some(1), "warning: unused\nclippy failed", 2);
        assert_eq!(task.evidence_status(), "failed");
        assert!(task.checks.last().unwrap().summary.contains("clippy failed"));
    }

    #[test]
    fn obvious_secrets_are_not_remembered() {
        assert!(looks_like_secret("Use ghp_abcdefghijklmnopqrstuvwxyz123456 for GitHub"));
        assert!(looks_like_secret("OpenAI key is sk-proj-1234567890"));
        assert!(looks_like_secret("DATABASE_PASSWORD=supersecret"));
        assert!(looks_like_secret("-----BEGIN PRIVATE KEY-----"));
        assert!(!looks_like_secret("The build uses cargo test --locked"));
        assert!(!looks_like_secret("Task keys are sorted before rendering"));
    }

    #[test]
    fn memory_deduplicates_is_bounded_and_renders_newest_first() {
        let mut facts = Vec::new();
        assert!(add_memory(&mut facts, "build", "Run cargo test with --locked", "s1", 1));
        assert!(!add_memory(&mut facts, "build", "run cargo test with --locked", "s2", 2));
        assert!(add_memory(&mut facts, "", "The parser lives in parser.rs", "s2", 3));
        let prompt = memory_prompt(&facts, 1000);
        assert!(prompt.starts_with("- [fact] The parser lives in parser.rs"));
        assert!(prompt.contains("- [build] Run cargo test with --locked"));
        assert_eq!(memory_prompt(&facts, 10), "");
    }

    #[test]
    fn compaction_keeps_a_user_boundary_and_never_orphans_tool_results() {
        let history = vec![
            json!({"role": "user", "content": "old"}),
            json!({"role": "assistant", "content": "old answer"}),
            json!({"role": "user", "content": "current"}),
            json!({"role": "assistant", "content": null, "tool_calls": [{"id": "1"}]}),
            json!({"role": "tool", "tool_call_id": "1", "content": "done"}),
            json!({"role": "assistant", "content": "answer"}),
        ];
        assert_eq!(compaction_cut(&history, 4), 2);
        assert_eq!(compaction_cut(&history, 10), 0);
        // Without a user message in the tail, leading tool results are dropped too.
        let tool_only = vec![
            json!({"role": "user", "content": "old"}),
            json!({"role": "assistant", "content": null, "tool_calls": []}),
            json!({"role": "tool", "tool_call_id": "1", "content": "result"}),
            json!({"role": "assistant", "content": "answer"}),
        ];
        let cut = compaction_cut(&tool_only, 3);
        assert_eq!(tool_only[cut]["role"], "assistant");
    }

    #[test]
    fn episode_tracks_entropy_and_outcomes() {
        let mut episode = Episode::new("thr-1", "big-pickle", 1);
        episode.note_tool("check", false, 2);
        episode.note_tool("check", true, 3);
        episode.note_file("crates/core/src/lib.rs", 4);
        episode.note_file("crates/core/tests/acp.rs", 5);
        episode.note_file("Cargo.toml", 6);
        episode.note_compaction(3, 7);
        episode.note_review(8);
        episode.record_turn("big-pickle", "end_turn", (10, 4), 2, "failed", 9);
        assert_eq!(episode.tools.get("check"), Some(&2));
        assert_eq!(episode.tool_failures, 1);
        assert_eq!(episode.reviews, 1);
        assert_eq!(episode.compactions, 1);
        assert_eq!(episode.compacted_messages, 3);
        assert_eq!(episode.entropy.test_files_touched, ["crates/core/tests/acp.rs"]);
        assert_eq!(episode.entropy.manifests_touched, ["Cargo.toml"]);
        assert_eq!(episode.turns[0].evidence, "failed");
    }

    #[test]
    fn repo_map_finds_manifests_and_tests() {
        let text = summarize_repo_map(vec![
            "src/lib.rs".into(),
            "Cargo.toml".into(),
            "crates/runner/tests/runner.rs".into(),
            "docs/agents.md".into(),
            "src/lib.rs".into(),
        ]);
        assert!(text.starts_with("Repository files: 4"));
        assert!(text.contains("Cargo.toml"));
        assert!(text.contains("crates/runner/tests/runner.rs"));
        assert!(text.contains("Test files:"));
    }
}
