//! Org Chart Blueprints: strict, versioned, real-world operating models an agency can deploy as a whole org.
//!
//! A blueprint names an end-to-end business process, its ordered stages with entry/completion criteria and
//! escalation SLAs, and a typed org of human gates, scopes, factories, teammates and swarm pools. Validation
//! is strict: placeholder copy, missing operational fields, dangling edges, reporting cycles, orphan workers
//! and budget shares that do not sum to 100% are rejected. The six built-in blueprints are validated by the
//! test suite, and the same validator gates deployments on the control plane.
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;
use yaml_rust::{Yaml, YamlEmitter, YamlLoader};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Industry {
    B2bSaas,
    Accounting,
    Ecommerce,
    FreightBrokerage,
    InsuranceClaims,
    Cybersecurity,
}

impl Industry {
    pub fn label(self) -> &'static str {
        match self {
            Industry::B2bSaas => "B2B SaaS",
            Industry::Accounting => "Accounting & Controller Practice",
            Industry::Ecommerce => "E-commerce & Omnichannel Retail",
            Industry::FreightBrokerage => "Freight Brokerage & 3PL Logistics",
            Industry::InsuranceClaims => "P&C Insurance Claims",
            Industry::Cybersecurity => "Cybersecurity / MSSP SecOps & GRC",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Complexity {
    /// One department pod led by a single human gate.
    #[default]
    DepartmentPod,
    /// Several factories under one accountable human gate.
    MultiFactoryOrg,
}

impl Complexity {
    pub fn label(self) -> &'static str {
        match self {
            Complexity::DepartmentPod => "Department Pod",
            Complexity::MultiFactoryOrg => "Multi-Factory Org",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    HumanGate,
    GroupScope,
    Factory,
    Teammate,
    SwarmPool,
}

impl NodeKind {
    pub fn label(self) -> &'static str {
        match self {
            NodeKind::HumanGate => "human gate",
            NodeKind::GroupScope => "group scope",
            NodeKind::Factory => "factory",
            NodeKind::Teammate => "teammate",
            NodeKind::SwarmPool => "swarm pool",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            NodeKind::HumanGate => "human_gate",
            NodeKind::GroupScope => "group_scope",
            NodeKind::Factory => "factory",
            NodeKind::Teammate => "teammate",
            NodeKind::SwarmPool => "swarm_pool",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "human_gate" => NodeKind::HumanGate,
            "group_scope" => NodeKind::GroupScope,
            "factory" => NodeKind::Factory,
            "teammate" => NodeKind::Teammate,
            "swarm_pool" => NodeKind::SwarmPool,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeKind {
    ReportsTo,
    HandsOffTo,
}

impl EdgeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EdgeKind::ReportsTo => "reports_to",
            EdgeKind::HandsOffTo => "hands_off_to",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "reports_to" => EdgeKind::ReportsTo,
            "hands_off_to" => EdgeKind::HandsOffTo,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProcessStage {
    pub name: String,
    pub entry_criteria: String,
    pub completion_criteria: String,
    pub escalation_sla: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Integration {
    pub name: String,
    /// `read` or `write`.
    pub scope: String,
    /// True when the work runs in a portal or behind a CAPTCHA, so the person can take over the live browser.
    #[serde(default)]
    pub live_browser: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryPolicy {
    pub remember_rules: Vec<String>,
    pub buffer_rules: Vec<String>,
    pub never_store: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HonestyProfile {
    pub default_harness: String,
    pub model: String,
    /// How the harness handles tool permission prompts, stated plainly.
    pub tool_permission_note: String,
    /// Always states that MCP calls run outside the agent tool-permission prompt rules.
    pub mcp_note: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KpiTarget {
    pub name: String,
    pub target: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlueprintNode {
    pub id: String,
    pub kind: NodeKind,
    pub name: String,
    /// The client or department boundary a group_scope frames.
    #[serde(default)]
    pub client: Option<String>,
    /// A human gate's role tag (for example Admin, Operator or Viewer).
    #[serde(default)]
    pub role: Option<String>,
    /// Containment parent for a factory (its group_scope) or a worker (its factory).
    #[serde(default)]
    pub parent: Option<String>,
    /// Worker count of a swarm_pool.
    #[serde(default)]
    pub workers: Option<u32>,
    /// Ordered stage names of a factory.
    #[serde(default)]
    pub stages: Vec<String>,
    /// Actions no agent behind a human_gate may take.
    #[serde(default)]
    pub forbidden_agent_actions: Vec<String>,
    #[serde(default)]
    pub role_title: Option<String>,
    #[serde(default)]
    pub job_brief: Option<String>,
    #[serde(default)]
    pub input_artifacts: Vec<String>,
    #[serde(default)]
    pub output_artifacts: Vec<String>,
    /// Zero-cost pre-check condition: the run is skipped without waking an agent when this holds.
    #[serde(default)]
    pub precheck_script_spec: Option<String>,
    #[serde(default)]
    pub required_integrations: Vec<Integration>,
    #[serde(default)]
    pub egress_template: Vec<String>,
    #[serde(default)]
    pub memory_policy: Option<MemoryPolicy>,
    #[serde(default)]
    pub honesty: Option<HonestyProfile>,
    /// Share of the scope's department budget; all budgeted nodes sum to 100%.
    #[serde(default)]
    pub budget_share_pct: f64,
    #[serde(default)]
    pub kpi_targets: Vec<KpiTarget>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlueprintEdge {
    pub from: String,
    pub to: String,
    pub kind: EdgeKind,
    /// Required on `hands_off_to` edges: the artifact passed from one stage to the next.
    #[serde(default)]
    pub artifact_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrgChartBlueprintV1 {
    pub id: String,
    pub version: u32,
    pub industry: Industry,
    pub process_name: String,
    pub process_stages: Vec<ProcessStage>,
    pub nodes: Vec<BlueprintNode>,
    pub edges: Vec<BlueprintEdge>,
    #[serde(default)]
    pub complexity: Complexity,
}

impl Default for BlueprintNode {
    fn default() -> Self {
        Self {
            id: String::new(),
            kind: NodeKind::Teammate,
            name: String::new(),
            client: None,
            role: None,
            parent: None,
            workers: None,
            stages: Vec::new(),
            forbidden_agent_actions: Vec::new(),
            role_title: None,
            job_brief: None,
            input_artifacts: Vec::new(),
            output_artifacts: Vec::new(),
            precheck_script_spec: None,
            required_integrations: Vec::new(),
            egress_template: Vec::new(),
            memory_policy: None,
            honesty: None,
            budget_share_pct: 0.0,
            kpi_targets: Vec::new(),
        }
    }
}

const PLACEHOLDERS: [&str; 3] = ["tbd", "lorem", "helper"];
const HARNESSES: [&str; 8] = ["threadrun", "opencode", "claude-code", "codex", "gemini", "pi", "omp", "vibe"];

fn placeholder_in(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    PLACEHOLDERS.iter().find(|w| lower.contains(**w)).map(|w| (*w).to_string())
}

fn blank(s: &str) -> bool {
    s.trim().is_empty()
}

/// A problem with a blueprint, with the node or field it belongs to.
fn fail(errors: &mut Vec<String>, message: impl Into<String>) {
    errors.push(message.into());
}

/// Validates a blueprint strictly, returning every problem found. Deployment refuses any error.
pub fn validate(bp: &OrgChartBlueprintV1) -> Result<(), Vec<String>> {
    let mut errors = Vec::new();
    if bp.version != 1 {
        fail(&mut errors, format!("version {} is not supported (expected 1)", bp.version));
    }
    if blank(&bp.id) {
        fail(&mut errors, "id is required");
    }
    if blank(&bp.process_name) {
        fail(&mut errors, "process_name is required");
    }
    if let Some(word) = placeholder_in(&bp.process_name) {
        fail(&mut errors, format!("placeholder copy \"{word}\" in process_name"));
    }
    if let Some(word) = placeholder_in(&bp.id) {
        fail(&mut errors, format!("placeholder copy \"{word}\" in id"));
    }
    if bp.process_stages.is_empty() {
        fail(&mut errors, "process_stages must name at least one stage");
    }
    for (i, stage) in bp.process_stages.iter().enumerate() {
        let at = format!("process_stages[{i}]");
        for (field, value) in [
            ("name", stage.name.as_str()),
            ("entry_criteria", stage.entry_criteria.as_str()),
            ("completion_criteria", stage.completion_criteria.as_str()),
            ("escalation_sla", stage.escalation_sla.as_str()),
        ] {
            if blank(value) {
                fail(&mut errors, format!("{at}.{field} is required"));
            } else if let Some(word) = placeholder_in(value) {
                fail(&mut errors, format!("{at}: placeholder copy \"{word}\" in {field}"));
            }
        }
    }
    if bp.nodes.is_empty() {
        fail(&mut errors, "nodes must contain at least one human_gate");
    }

    let mut ids = std::collections::BTreeSet::new();
    for node in &bp.nodes {
        let at = format!("node {}", if blank(&node.id) { "<missing id>" } else { node.id.as_str() });
        if blank(&node.id) {
            fail(&mut errors, "node id is required");
        } else if !ids.insert(node.id.clone()) {
            fail(&mut errors, format!("duplicate node id {at}"));
        }
        if blank(&node.name) {
            fail(&mut errors, format!("{at}: name is required"));
        }
        let mut check = |field: &str, value: &str| {
            if let Some(word) = placeholder_in(value) {
                fail(&mut errors, format!("{at}: placeholder copy \"{word}\" in {field}"));
            }
        };
        check("name", &node.name);
        for (i, s) in node.input_artifacts.iter().enumerate() {
            check(&format!("input_artifacts[{i}]"), s);
        }
        for (i, s) in node.output_artifacts.iter().enumerate() {
            check(&format!("output_artifacts[{i}]"), s);
        }
        if let Some(s) = &node.role_title {
            check("role_title", s);
        }
        if let Some(s) = &node.job_brief {
            check("job_brief", s);
        }
        if let Some(s) = &node.precheck_script_spec {
            check("precheck_script_spec", s);
        }
        if let Some(s) = &node.role {
            check("role", s);
        }
        if let Some(s) = &node.client {
            check("client", s);
        }
        if let Some(s) = &node.parent {
            check("parent", s);
        }
        for (i, s) in node.stages.iter().enumerate() {
            check(&format!("stages[{i}]"), s);
        }
        if let Some(h) = &node.honesty {
            check("honesty.model", &h.model);
            check("honesty.tool_permission_note", &h.tool_permission_note);
            check("honesty.mcp_note", &h.mcp_note);
        }
        if let Some(m) = &node.memory_policy {
            for (label, list) in [
                ("remember_rules", &m.remember_rules),
                ("buffer_rules", &m.buffer_rules),
                ("never_store", &m.never_store),
            ] {
                for (i, s) in list.iter().enumerate() {
                    check(&format!("memory_policy.{label}[{i}]"), s);
                }
            }
        }

        match node.kind {
            NodeKind::HumanGate => {
                if node.forbidden_agent_actions.is_empty() {
                    fail(&mut errors, format!("{at}: human_gate must declare forbidden_agent_actions"));
                }
                for (i, a) in node.forbidden_agent_actions.iter().enumerate() {
                    if placeholder_in(a).is_some() {
                        fail(&mut errors, format!("{at}: placeholder copy in forbidden_agent_actions[{i}]"));
                    }
                }
            }
            NodeKind::GroupScope => {}
            NodeKind::Factory => {
                if node.stages.is_empty() {
                    fail(&mut errors, format!("{at}: factory must list its ordered stages"));
                }
            }
            NodeKind::Teammate | NodeKind::SwarmPool => {
                let require = |errors: &mut Vec<String>, field: &str, value: &str| {
                    if blank(value) {
                        fail(errors, format!("{at}: missing {field}"));
                    }
                };
                require(&mut errors, "role_title", node.role_title.as_deref().unwrap_or(""));
                require(&mut errors, "job_brief", node.job_brief.as_deref().unwrap_or(""));
                require(&mut errors, "precheck_script_spec", node.precheck_script_spec.as_deref().unwrap_or(""));
                if node.input_artifacts.is_empty() {
                    fail(&mut errors, format!("{at}: missing input_artifacts"));
                }
                if node.output_artifacts.is_empty() {
                    fail(&mut errors, format!("{at}: missing output_artifacts"));
                }
                if node.required_integrations.is_empty() {
                    fail(&mut errors, format!("{at}: missing required_integrations"));
                }
                for (i, integ) in node.required_integrations.iter().enumerate() {
                    if blank(&integ.name) {
                        fail(&mut errors, format!("{at}: required_integrations[{i}].name is required"));
                    }
                    if !matches!(integ.scope.as_str(), "read" | "write") {
                        fail(&mut errors, format!("{at}: required_integrations[{i}].scope must be read or write"));
                    }
                    if let Some(word) = placeholder_in(&integ.name) {
                        fail(
                            &mut errors,
                            format!("{at}: placeholder copy \"{word}\" in required_integrations[{i}].name"),
                        );
                    }
                }
                if node.egress_template.is_empty() {
                    fail(&mut errors, format!("{at}: missing egress_template"));
                }
                for (i, host) in node.egress_template.iter().enumerate() {
                    if blank(host) || placeholder_in(host).is_some() {
                        fail(&mut errors, format!("{at}: egress_template[{i}] must name a concrete host"));
                    }
                }
                match &node.memory_policy {
                    None => fail(&mut errors, format!("{at}: missing memory_policy")),
                    Some(m) => {
                        if m.remember_rules.is_empty() {
                            fail(&mut errors, format!("{at}: memory_policy.remember_rules is required"));
                        }
                        if m.buffer_rules.is_empty() {
                            fail(&mut errors, format!("{at}: memory_policy.buffer_rules is required"));
                        }
                        if m.never_store.is_empty() {
                            fail(&mut errors, format!("{at}: memory_policy.never_store is required"));
                        }
                    }
                }
                match &node.honesty {
                    None => fail(&mut errors, format!("{at}: missing honesty profile")),
                    Some(h) => {
                        if blank(&h.default_harness) || !HARNESSES.contains(&h.default_harness.as_str()) {
                            fail(&mut errors, format!("{at}: honesty.default_harness is not a known harness"));
                        }
                        if blank(&h.model) {
                            fail(&mut errors, format!("{at}: honesty.model is required"));
                        }
                        if blank(&h.tool_permission_note) || blank(&h.mcp_note) {
                            fail(&mut errors, format!("{at}: honesty notes are required"));
                        }
                    }
                }
                if node.kpi_targets.is_empty() {
                    fail(&mut errors, format!("{at}: missing kpi_targets"));
                }
                for (i, kpi) in node.kpi_targets.iter().enumerate() {
                    if blank(&kpi.name) || blank(&kpi.target) {
                        fail(&mut errors, format!("{at}: kpi_targets[{i}] needs name and target"));
                    }
                    if placeholder_in(&kpi.name).is_some() || placeholder_in(&kpi.target).is_some() {
                        fail(&mut errors, format!("{at}: placeholder copy in kpi_targets[{i}]"));
                    }
                }
                if node.kind == NodeKind::SwarmPool && node.workers.is_none_or(|n| n == 0) {
                    fail(&mut errors, format!("{at}: swarm_pool must declare workers > 0"));
                }
                if node.budget_share_pct <= 0.0 {
                    fail(&mut errors, format!("{at}: budget_share_pct must be greater than 0"));
                }
            }
        }
        if let Some(parent) = &node.parent
            && blank(parent)
        {
            fail(&mut errors, format!("{at}: parent must name a node or be omitted"));
        }
    }

    if !bp.nodes.iter().any(|n| n.kind == NodeKind::HumanGate) {
        fail(&mut errors, "missing human_gate: at least one human_gate is required");
    }
    for node in &bp.nodes {
        if let Some(parent) = &node.parent
            && !ids.contains(parent)
        {
            fail(&mut errors, format!("node {}: parent {} is not a node in this blueprint", node.id, parent));
        }
        if placeholder_in(&node.id).is_some() {
            fail(&mut errors, format!("node {}: placeholder copy in id", node.id));
        }
    }

    let total: f64 = bp.nodes.iter().map(|n| n.budget_share_pct).sum();
    if (total - 100.0).abs() > 0.01 {
        fail(&mut errors, format!("budget shares sum to {total}%, expected 100%"));
    }

    let mut reports: std::collections::BTreeMap<&str, Vec<&str>> = std::collections::BTreeMap::new();
    for (i, edge) in bp.edges.iter().enumerate() {
        let at = format!("edge[{i}] {}->{}", edge.from, edge.to);
        if !ids.contains(&edge.from) || !ids.contains(&edge.to) {
            fail(&mut errors, format!("{at}: dangling node id"));
            continue;
        }
        if edge.from == edge.to {
            fail(&mut errors, format!("{at}: an edge cannot connect a node to itself"));
        }
        match edge.kind {
            EdgeKind::ReportsTo => reports.entry(edge.from.as_str()).or_default().push(edge.to.as_str()),
            EdgeKind::HandsOffTo => {
                if edge.artifact_name.as_deref().is_none_or(blank) {
                    fail(&mut errors, format!("{at}: hands_off_to requires artifactName"));
                } else if placeholder_in(edge.artifact_name.as_deref().unwrap_or("")).is_some() {
                    fail(&mut errors, format!("{at}: placeholder copy in artifactName"));
                }
            }
        }
    }

    // Reject cycles in reports_to, including one node reporting to two managers where the chain loops back.
    for node in &bp.nodes {
        let mut path = vec![node.id.as_str()];
        let mut cursor = node.id.as_str();
        let mut seen = std::collections::BTreeSet::new();
        while let Some(next) = reports.get(cursor).and_then(|v| v.first()) {
            if !seen.insert(cursor) || path.contains(next) {
                fail(&mut errors, format!("reports_to cycle: {} -> {}", path.join(" -> "), next));
                break;
            }
            path.push(next);
            cursor = next;
        }
    }

    // Every worker (teammate or swarm pool) needs a reports_to path to a human_gate.
    let gates: std::collections::BTreeSet<&str> =
        bp.nodes.iter().filter(|n| n.kind == NodeKind::HumanGate).map(|n| n.id.as_str()).collect();
    for node in &bp.nodes {
        if !matches!(node.kind, NodeKind::Teammate | NodeKind::SwarmPool) {
            continue;
        }
        let mut cursor = Some(node.id.as_str());
        let mut seen = std::collections::BTreeSet::new();
        let mut reaches_gate = false;
        while let Some(id) = cursor {
            if gates.contains(id) {
                reaches_gate = true;
                break;
            }
            if !seen.insert(id) {
                break;
            }
            cursor = reports.get(id).and_then(|v| v.first()).copied();
        }
        if !reaches_gate {
            fail(&mut errors, format!("orphan node {}: no reporting path to a human_gate", node.id));
        }
    }

    if errors.is_empty() { Ok(()) } else { Err(errors) }
}

fn json_to_yaml(value: &serde_json::Value) -> Yaml {
    match value {
        serde_json::Value::Null => Yaml::Null,
        serde_json::Value::Bool(b) => Yaml::Boolean(*b),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Yaml::Integer(i)
            } else if let Some(u) = n.as_u64() {
                Yaml::Integer(u as i64)
            } else {
                Yaml::Real(n.to_string())
            }
        }
        serde_json::Value::String(s) => Yaml::String(s.clone()),
        serde_json::Value::Array(items) => Yaml::Array(items.iter().map(json_to_yaml).collect()),
        serde_json::Value::Object(map) => {
            let mut out = yaml_rust::yaml::Hash::new();
            for (key, value) in map {
                out.insert(Yaml::String(key.clone()), json_to_yaml(value));
            }
            Yaml::Hash(out)
        }
    }
}

fn yaml_to_json(value: &Yaml) -> Result<serde_json::Value, String> {
    Ok(match value {
        Yaml::Null => serde_json::Value::Null,
        Yaml::Boolean(b) => serde_json::Value::Bool(*b),
        Yaml::Integer(i) => serde_json::Value::Number((*i).into()),
        Yaml::Real(s) => {
            let n: f64 = s.parse().map_err(|_| format!("invalid number {s:?}"))?;
            serde_json::Number::from_f64(n)
                .map(serde_json::Value::Number)
                .ok_or_else(|| format!("number {s:?} is not finite"))?
        }
        Yaml::String(s) => serde_json::Value::String(s.clone()),
        Yaml::Array(items) => serde_json::Value::Array(items.iter().map(yaml_to_json).collect::<Result<Vec<_>, _>>()?),
        Yaml::Hash(map) => {
            let mut out = serde_json::Map::new();
            for (key, value) in map {
                let Yaml::String(key) = key else {
                    return Err("blueprint YAML keys must be strings".into());
                };
                out.insert(key.clone(), yaml_to_json(value)?);
            }
            serde_json::Value::Object(out)
        }
        Yaml::Alias(_) => return Err("YAML aliases are not supported in a blueprint".into()),
        Yaml::BadValue => return Err("the YAML could not be read".into()),
    })
}

/// Serializes a blueprint as portable YAML for saving, sharing and re-importing.
pub fn to_yaml(bp: &OrgChartBlueprintV1) -> String {
    let value = serde_json::to_value(bp).unwrap_or(serde_json::Value::Null);
    let mut out = String::new();
    let mut emitter = YamlEmitter::new(&mut out);
    let _ = emitter.dump(&json_to_yaml(&value));
    out
}

/// Parses and strictly validates a blueprint from YAML.
pub fn from_yaml(text: &str) -> Result<OrgChartBlueprintV1, String> {
    let docs = YamlLoader::load_from_str(text).map_err(|e| format!("YAML syntax: {e}"))?;
    let doc = docs.first().ok_or_else(|| "the YAML document is empty".to_string())?;
    let value = yaml_to_json(doc)?;
    let bp: OrgChartBlueprintV1 = serde_json::from_value(value).map_err(|e| format!("blueprint shape: {e}"))?;
    match validate(&bp) {
        Ok(()) => Ok(bp),
        Err(errors) => Err(errors.join("; ")),
    }
}

/// The six validated built-in blueprints, parsed once from embedded JSON.
pub fn blueprints() -> &'static [OrgChartBlueprintV1] {
    static LIST: OnceLock<Vec<OrgChartBlueprintV1>> = OnceLock::new();
    LIST.get_or_init(|| {
        let list: Vec<OrgChartBlueprintV1> =
            serde_json::from_str(include_str!("../data/blueprints.json")).expect("valid blueprint catalog");
        for bp in &list {
            if let Err(errors) = validate(bp) {
                panic!("built-in blueprint {} is invalid: {errors:?}", bp.id);
            }
        }
        list
    })
}

/// The blueprints as JSON for clients that fetch them (the web app and the desktop).
pub fn json() -> String {
    serde_json::to_string(blueprints()).expect("serializable blueprints")
}

pub fn get(id: &str) -> Option<&'static OrgChartBlueprintV1> {
    blueprints().iter().find(|bp| bp.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_six_built_in_blueprints_validate_and_are_real() {
        let list = blueprints();
        assert_eq!(list.len(), 6, "six real-world industry blueprints");
        let industries: std::collections::BTreeSet<&str> = list.iter().map(|b| b.industry.label()).collect();
        assert_eq!(industries.len(), 6);
        for bp in list {
            assert_eq!(bp.version, 1);
            assert!(bp.nodes.iter().any(|n| n.kind == NodeKind::HumanGate), "{} has a gate", bp.id);
            let total: f64 = bp.nodes.iter().map(|n| n.budget_share_pct).sum();
            assert!((total - 100.0).abs() < 0.01, "{} budget sums to {total}", bp.id);
            assert!(bp.nodes.iter().any(|n| n.kind == NodeKind::SwarmPool), "{} demonstrates swarms", bp.id);
            assert!(bp.edges.iter().any(|e| e.kind == EdgeKind::HandsOffTo), "{} has handoffs", bp.id);
            assert!(bp.edges.iter().any(|e| e.kind == EdgeKind::ReportsTo), "{} has reporting lines", bp.id);
            assert!(bp.process_stages.len() >= 2, "{} has an end-to-end process", bp.id);
        }
        let json = json();
        let parsed: Vec<OrgChartBlueprintV1> = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, list);
    }

    #[test]
    fn validator_rejects_broken_blueprints_with_exact_reasons() {
        let base = blueprints()[0].clone();
        assert!(validate(&base).is_ok());

        let mut missing_gate = base.clone();
        missing_gate.nodes.retain(|n| n.kind != NodeKind::HumanGate);
        let errors = validate(&missing_gate).unwrap_err();
        assert!(errors.iter().any(|e| e == "missing human_gate: at least one human_gate is required"), "{errors:?}");
        assert!(errors.iter().any(|e| e.starts_with("orphan node ")), "{errors:?}");

        let mut no_outputs = base.clone();
        let worker = no_outputs.nodes.iter_mut().find(|n| n.kind == NodeKind::Teammate).unwrap();
        worker.output_artifacts.clear();
        let worker_id = worker.id.clone();
        let errors = validate(&no_outputs).unwrap_err();
        assert!(errors.iter().any(|e| e == &format!("node {worker_id}: missing output_artifacts")), "{errors:?}");

        let mut no_precheck = base.clone();
        let worker = no_precheck.nodes.iter_mut().find(|n| n.kind == NodeKind::Teammate).unwrap();
        worker.precheck_script_spec = None;
        let worker_id = worker.id.clone();
        let errors = validate(&no_precheck).unwrap_err();
        assert!(errors.iter().any(|e| e == &format!("node {worker_id}: missing precheck_script_spec")), "{errors:?}");

        let mut no_artifact = base.clone();
        no_artifact.edges.iter_mut().find(|e| e.kind == EdgeKind::HandsOffTo).unwrap().artifact_name = None;
        let errors = validate(&no_artifact).unwrap_err();
        assert!(errors.iter().any(|e| e.contains("hands_off_to requires artifactName")), "{errors:?}");

        let mut cycle = base.clone();
        let gate = cycle.nodes.iter().find(|n| n.kind == NodeKind::HumanGate).unwrap().id.clone();
        let scope = cycle.nodes.iter().find(|n| n.kind == NodeKind::GroupScope).unwrap().id.clone();
        cycle.edges.push(BlueprintEdge {
            from: gate.clone(),
            to: scope.clone(),
            kind: EdgeKind::ReportsTo,
            artifact_name: None,
        });
        cycle.edges.push(BlueprintEdge { from: scope, to: gate, kind: EdgeKind::ReportsTo, artifact_name: None });
        let errors = validate(&cycle).unwrap_err();
        assert!(errors.iter().any(|e| e.starts_with("reports_to cycle: ")), "{errors:?}");

        let mut bad_budget = base.clone();
        bad_budget.nodes[0].budget_share_pct += 5.0;
        let errors = validate(&bad_budget).unwrap_err();
        assert!(errors.iter().any(|e| e.starts_with("budget shares sum to ")), "{errors:?}");

        let mut dangling = base.clone();
        dangling.edges.push(BlueprintEdge {
            from: "nope".into(),
            to: "also-nope".into(),
            kind: EdgeKind::ReportsTo,
            artifact_name: None,
        });
        let errors = validate(&dangling).unwrap_err();
        assert!(errors.iter().any(|e| e.contains("dangling node id")), "{errors:?}");

        let mut placeholder = base.clone();
        placeholder.process_stages[0].entry_criteria = "TBD".into();
        let errors = validate(&placeholder).unwrap_err();
        assert!(
            errors.iter().any(|e| e.contains("process_stages[0]: placeholder copy \"tbd\" in entry_criteria")),
            "{errors:?}"
        );

        let mut orphan = base.clone();
        orphan.nodes.push(BlueprintNode {
            id: "orphan-worker".into(),
            kind: NodeKind::Teammate,
            name: "Orphan Worker".into(),
            role_title: Some("Orphan Worker".into()),
            job_brief: Some("Process unmatched exception queues without an escalation path.".into()),
            input_artifacts: vec!["Open Exception Queue".into()],
            output_artifacts: vec!["Exception Disposition Memo".into()],
            precheck_script_spec: Some("Skip when the open exception queue count has not changed.".into()),
            required_integrations: vec![Integration {
                name: "GitHub Issues".into(),
                scope: "read".into(),
                live_browser: false,
            }],
            egress_template: vec!["api.github.com".into()],
            memory_policy: Some(MemoryPolicy {
                remember_rules: vec!["Remember exception decisions with their issue links.".into()],
                buffer_rules: vec!["Buffer raw issue comments for consolidation.".into()],
                never_store: vec!["Never store access tokens or private customer data.".into()],
            }),
            honesty: Some(HonestyProfile {
                default_harness: "codex".into(),
                model: "gpt-5".into(),
                tool_permission_note: "Codex asks before shell commands and file edits.".into(),
                mcp_note: "MCP calls run outside agent tool-permission prompt rules.".into(),
            }),
            budget_share_pct: 0.0,
            kpi_targets: vec![KpiTarget { name: "Exception age".into(), target: "Under 24 hours".into() }],
            ..Default::default()
        });
        let errors = validate(&orphan).unwrap_err();
        assert!(
            errors.iter().any(|e| e == "orphan node orphan-worker: no reporting path to a human_gate"),
            "{errors:?}"
        );
    }

    #[test]
    fn built_in_blueprints_round_trip_as_portable_yaml() {
        for bp in blueprints() {
            let yaml = to_yaml(bp);
            assert!(yaml.contains("process_name:"), "{} exports YAML", bp.id);
            let back = from_yaml(&yaml).expect("valid exported YAML");
            assert_eq!(&back, bp);
        }
        assert!(from_yaml("id: broken\nversion: 1").is_err());
    }
}
