//! Workspace wire types for the scalable navigation, teammate workspace, run ledger, action inbox and org chart.
//!
//! These live in their own variants/messages so existing persisted and wire shapes stay untouched. A client that
//! does not know them never receives them unless it asks for the matching command.
use crate::blueprint::{EdgeKind, NodeKind};
use crate::{Id, ThreadInfo};
use serde::{Deserialize, Serialize};

/// How many human-started chats the sidebar shows before `View all`.
pub const SIDEBAR_CHAT_LIMIT: u32 = 15;
/// Default page size of the cursor-paginated run ledger.
pub const DEFAULT_LEDGER_LIMIT: u32 = 50;
/// Upper bound on one ledger page, so no client can ask for an unbounded scan.
pub const MAX_LEDGER_LIMIT: u32 = 200;
/// Sibling cap before a batch collapses into a swarm pool node.
pub const SWARM_CLUSTER_THRESHOLD: u32 = 25;
/// Worker counts above this are rendered only as virtualized lists, never as DOM nodes.
pub const SWARM_VIRTUALIZE_THRESHOLD: u32 = 200;

/// The kind of thing a thread/runs row is. Only `human_thread` rows appear in the sidebar chat list.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadKind {
    #[default]
    HumanThread,
    TeammateChat,
    AgentRun,
    Heartbeat,
    SwarmWorker,
}

impl ThreadKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ThreadKind::HumanThread => "human_thread",
            ThreadKind::TeammateChat => "teammate_chat",
            ThreadKind::AgentRun => "agent_run",
            ThreadKind::Heartbeat => "heartbeat",
            ThreadKind::SwarmWorker => "swarm_worker",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "teammate_chat" => ThreadKind::TeammateChat,
            "agent_run" => ThreadKind::AgentRun,
            "heartbeat" => ThreadKind::Heartbeat,
            "swarm_worker" => ThreadKind::SwarmWorker,
            _ => ThreadKind::HumanThread,
        }
    }

    /// Whether this row is high-frequency execution that must never appear in the sidebar.
    pub fn is_run(self) -> bool {
        !matches!(self, ThreadKind::HumanThread)
    }
}

/// Sidebar human chats: only human-started threads, newest human activity first, hard-capped.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Sidebar {
    pub chats: Vec<ThreadInfo>,
    pub total_human_threads: usize,
    pub limit: u32,
}

/// One row of the high-scale execution ledger.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LedgerRun {
    pub id: Id,
    pub node: Id,
    pub kind: ThreadKind,
    /// `Running`, `Ok`, `Attention`, `Failed` or `Skipped`.
    pub outcome: String,
    pub created_ms: u64,
    pub cost_usd: f64,
    /// False when the harness reported no cost for a turn that used tokens.
    pub reported: bool,
    pub deliverable: Option<String>,
    pub note: String,
    pub run: Option<Id>,
    pub thread: Option<Id>,
    /// Whether the run's audit hash chain has been verified.
    pub verified: bool,
    /// Whether a person reviewed the exception (if any).
    pub reviewed: bool,
}

/// One keyset-paginated ledger page. `next_cursor` is opaque; pass it back as `cursor` for the next page.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RunLedgerPage {
    pub items: Vec<LedgerRun>,
    pub next_cursor: Option<String>,
}

/// One action-needed group (approvals, repeated failures, budget hits, contradictions, unreviewed deliverables).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActionGroup {
    pub id: String,
    pub node: Option<Id>,
    pub name: String,
    /// `Needs approval`, `Failed`, `Needs review`, `Budget hit`, `Memory contradiction`, `Unreported`.
    pub kind: String,
    pub count: u32,
    pub latest_ms: u64,
    pub run: Option<Id>,
    pub text: String,
}

/// The grouped action inbox and the unread mention count (kept separate: mentions are not run exceptions).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ActionInbox {
    pub groups: Vec<ActionGroup>,
    pub unread_mentions: usize,
    /// Total action-needed groups (the badge count).
    pub total: usize,
}

/// Pre-aggregated rollups of a node's execution ledger (Tier 2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeRollup {
    pub active_runs: u64,
    pub quiet_skipped_count: u64,
    pub open_exceptions: u64,
    pub reported_cost_cents: u64,
    pub unreported_turn_count: u64,
    /// `quiet`, `working`, `review` or `failed`.
    pub worst_status: String,
    pub last_run_at: u64,
    /// Spend this calendar month, reported usage only.
    pub month_cost_cents: u64,
    /// Total ledger rows rolled up into this node (all outcomes).
    pub run_count: u64,
}

impl Default for NodeRollup {
    fn default() -> Self {
        Self {
            active_runs: 0,
            quiet_skipped_count: 0,
            open_exceptions: 0,
            reported_cost_cents: 0,
            unreported_turn_count: 0,
            worst_status: "quiet".into(),
            last_run_at: 0,
            month_cost_cents: 0,
            run_count: 0,
        }
    }
}

/// One node of the org chart: topology (Tier 1) joined only to its rollup (Tier 2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrgNode {
    pub id: Id,
    pub scope: Id,
    pub kind: NodeKind,
    pub name: String,
    pub role: Option<String>,
    pub client: Option<String>,
    pub industry: Option<String>,
    pub factory: Option<String>,
    pub harness: Option<String>,
    pub model: Option<String>,
    /// `active`, `paused`, `review`, `failed`, `blocked` or `budget_hit`.
    pub status: String,
    pub budget_pct: f64,
    /// The teammate/loop id this node runs, when it is persistent.
    pub teammate: Option<Id>,
    /// Containment parent (a factory's scope, or a worker's factory).
    pub parent: Option<Id>,
    /// Worker count for a swarm pool (0 otherwise).
    pub workers: u32,
    pub config: Option<String>,
    pub rollup: NodeRollup,
    /// Binding gaps such as `blocked_unconfigured` integrations.
    pub blockers: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrgEdge {
    pub id: Id,
    pub scope: Id,
    pub from: Id,
    pub to: Id,
    pub kind: EdgeKind,
    pub artifact: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrgScope {
    pub id: Id,
    pub name: String,
    pub budget_usd: f64,
    pub blueprint: Option<String>,
    pub created_ms: u64,
}

/// Topology plus rollups; never built from raw run lengths.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OrgChart {
    pub scopes: Vec<OrgScope>,
    pub nodes: Vec<OrgNode>,
    pub edges: Vec<OrgEdge>,
}

/// Result of atomically deploying a blueprint.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Deployed {
    pub scope: Id,
    pub nodes: usize,
    pub edges: usize,
    pub paused_teammates: usize,
}

/// One config revision summary for a teammate, newest first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfigRevision {
    pub rev: u32,
    pub at_ms: u64,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TeammateConfig {
    pub teammate: Id,
    pub revisions: Vec<ConfigRevision>,
}

/// Per-teammate behavior that sits beside its loop: quiet hours, a lighter background route, its own egress
/// allowlist and tool approval rules. `egress_domains: None` inherits the runner-wide allowlist.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TeammateSettings {
    pub teammate: Id,
    /// IANA zone used for the quiet-hours window; UTC when empty.
    pub timezone: String,
    /// Local `HH:MM`; empty or equal start/end turns quiet hours off.
    pub quiet_start: String,
    pub quiet_end: String,
    /// Lighter harness/model for heartbeat, dreaming and scheduled background wakes; `None` uses the loop's own.
    pub background_harness: Option<String>,
    pub background_model: Option<String>,
    /// Extra/override domains for this teammate's runs. `None` inherits; `Some(list)` restricts to `list`.
    pub egress_domains: Option<Vec<String>>,
    /// Per-teammate tool rules (Allow/Ask/Deny), overriding the runner-wide rules for this teammate's turns.
    pub approval_rules: Vec<(String, crate::Rule)>,
    pub updated_ms: u64,
}

impl Default for TeammateSettings {
    fn default() -> Self {
        Self {
            teammate: Id::new("teammate").expect("valid placeholder"),
            timezone: String::new(),
            quiet_start: String::new(),
            quiet_end: String::new(),
            background_harness: None,
            background_model: None,
            egress_domains: None,
            approval_rules: vec![],
            updated_ms: 0,
        }
    }
}

/// Stored dry-run consolidation plan for a teammate's pending buffer notes. It proposes, never writes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConsolidationDiff {
    pub id: Id,
    pub teammate: Id,
    pub at_ms: u64,
    pub pending_notes: usize,
    pub facts_before: usize,
    /// Note text that would become a new durable fact.
    pub additions: Vec<String>,
    /// `(note, existing fact)` pairs the note already agrees with.
    pub duplicates: Vec<(String, String)>,
    /// Conflicts the dry run refuses to resolve automatically.
    pub contradictions: Vec<FactPair>,
    /// Pending note ids that could be marked consolidated once their content is saved.
    pub consolidate_note_ids: Vec<Id>,
}

/// A contradiction between two durable facts, surfaced for a person to resolve.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FactPair {
    pub old: crate::MemoryFact,
    pub new: crate::MemoryFact,
}

/// Encodes a ledger cursor. Kept here so the server and tests share one format.
pub fn ledger_cursor(created_ms: u64, id: &Id) -> String {
    format!("{created_ms}:{id}")
}

pub fn parse_ledger_cursor(cursor: &str) -> Option<(u64, Id)> {
    let (ms, id) = cursor.split_once(':')?;
    Some((ms.parse().ok()?, Id::new(id).ok()?))
}

/// Normalizes the ledger's filter name. Unknown filters behave as `all`.
pub fn ledger_filter(filter: &str) -> &'static str {
    match filter {
        "exceptions" => "exceptions",
        "deliverables" => "deliverables",
        "skipped" => "skipped",
        "unreported" => "unreported",
        _ => "all",
    }
}

/// A conservative contradiction detector over durable facts: same subject, opposite polarity or an explicit
/// correction word, and a high token overlap. It never decides which fact wins; a person resolves the pair.
pub fn contradiction(a: &str, b: &str) -> bool {
    let stop =
        ["the", "a", "an", "to", "of", "for", "and", "is", "are", "be", "with", "on", "in", "by", "this", "that"];
    let tokens = |s: &str| -> std::collections::BTreeSet<String> {
        s.to_ascii_lowercase()
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
            .filter(|w| w.len() > 1 && !stop.contains(w))
            .map(|w| w.trim_end_matches("'s").to_string())
            .collect()
    };
    let (ta, tb) = (tokens(a), tokens(b));
    if ta.is_empty() || tb.is_empty() {
        return false;
    }
    let shared = ta.intersection(&tb).count();
    let overlap = shared as f64 / ta.len().min(tb.len()) as f64;
    if overlap < 0.6 {
        return false;
    }
    let la = a.to_ascii_lowercase();
    let lb = b.to_ascii_lowercase();
    let opposite = [
        ("never", "always"),
        ("always", "never"),
        ("don't", "do"),
        ("do not", "do"),
        ("no longer", "still"),
        ("prefer", "avoid"),
        ("avoid", "prefer"),
        ("use", "stop using"),
        ("enabled", "disabled"),
        ("disabled", "enabled"),
    ];
    opposite.iter().any(|(x, y)| la.contains(x) && lb.contains(y))
        || la.contains("actually")
        || lb.contains("actually")
        || la.contains("correction")
        || lb.contains("correction")
        || la.contains("instead")
        || lb.contains("instead")
}

/// Finds contradicting fact pairs, newest first, without mutating anything.
pub fn contradictions(facts: &[crate::MemoryFact]) -> Vec<FactPair> {
    let mut out = Vec::new();
    for i in 0..facts.len() {
        for j in (i + 1)..facts.len() {
            if contradiction(&facts[i].text, &facts[j].text) {
                out.push(FactPair { old: facts[j].clone(), new: facts[i].clone() });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thread_kinds_and_cursors_roundtrip() {
        for k in [
            ThreadKind::HumanThread,
            ThreadKind::TeammateChat,
            ThreadKind::AgentRun,
            ThreadKind::Heartbeat,
            ThreadKind::SwarmWorker,
        ] {
            assert_eq!(ThreadKind::parse(k.as_str()), k);
        }
        assert!(!ThreadKind::HumanThread.is_run());
        assert!(ThreadKind::Heartbeat.is_run() && ThreadKind::AgentRun.is_run());
        let id = Id::new("run-1").unwrap();
        let cur = ledger_cursor(1234, &id);
        assert_eq!(parse_ledger_cursor(&cur), Some((1234, id)));
        assert_eq!(ledger_filter("bogus"), "all");
    }

    #[test]
    fn contradictions_flag_opposites_and_ignore_unrelated_facts() {
        let fact = |id: &str, text: &str, at_ms: u64| crate::MemoryFact {
            id: Id::new(id).unwrap(),
            thread: None,
            at_ms,
            text: text.into(),
        };
        let facts = vec![
            fact("a", "Always send the weekly report as PDF", 2),
            fact("b", "Never send the weekly report as PDF", 1),
            fact("c", "The client prefers invoices in EUR", 3),
            fact("d", "Office is in Lisbon", 4),
        ];
        let pairs = contradictions(&facts);
        assert_eq!(pairs.len(), 1, "{pairs:?}");
        assert_eq!(pairs[0].new.id.as_str(), "a");
        assert_eq!(pairs[0].old.id.as_str(), "b");
        let unrelated =
            vec![fact("x", "Client prefers invoices in EUR", 1), fact("y", "Client prefers invoices in USD", 2)];
        assert!(contradictions(&unrelated).is_empty(), "different details are not a contradiction");
    }
}
