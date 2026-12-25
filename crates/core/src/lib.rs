//! Wire protocol shared by desktop ⇄ server ⇄ sandboxd (same frames on every hop).
//! Frames are `postcard(version) ++ postcard(payload)`.
pub mod blueprint;
pub mod capacity;
pub mod changes;
pub mod license;
pub mod local_models;
pub mod security;
pub mod teammates;
pub mod workspace;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

pub const VERSION: u16 = 1;

/// Largest message one frame may carry (desktop ⇄ server, and server ⇄ sandboxd). A factory run sends every
/// stage's skills once per stage, so a run with a few large skills is tens of megabytes: the default 16 MiB
/// silently killed the connection mid-command. Both ends refuse more, and the desktop says why instead of
/// dropping the command.
pub const MAX_WIRE: usize = 128 << 20;

/// The key an MCP client uses for a runner: derived from its token, so it is the same after restarts and never
/// grants the token's admin rights. Only the runner's MCP tools accept it.
pub fn mcp_key(secret: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(format!("threadrun-mcp:{secret}").as_bytes());
    let mut key = String::from("trmcp_");
    for byte in &digest[..16] {
        key.push(char::from_digit((byte >> 4) as u32, 16).expect("hex"));
        key.push(char::from_digit((byte & 0xf) as u32, 16).expect("hex"));
    }
    key
}

/// 1-64 chars of `[A-Za-z0-9_-]`; used for thread and request ids.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Id(String);

impl Id {
    pub fn new(s: impl Into<String>) -> Result<Self, String> {
        let s = s.into();
        let ok = (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if ok { Ok(Self(s)) } else { Err(format!("invalid id {s:?}")) }
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
impl TryFrom<String> for Id {
    type Error = String;
    fn try_from(s: String) -> Result<Self, String> {
        Self::new(s)
    }
}
impl From<Id> for String {
    fn from(id: Id) -> Self {
        id.0
    }
}
impl std::fmt::Display for Id {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Client → control plane. Idempotent on `id`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Command {
    pub id: Id,
    pub body: Cmd,
}

/// A file the user attached to a prompt or a factory goal (an image, a spec, a log…).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Attachment {
    pub name: String,
    pub mime: String,
    pub data: Vec<u8>,
}

/// Attachments per prompt or goal, in total.
pub const MAX_ATTACHMENTS: usize = 20 << 20;

/// Long pasted text travels as an attachment named `pasted-text-<n>.txt` instead of inline in the message.
pub const PASTED: &str = "pasted-text";

/// Pastes that become attachments: several lines, or a long single line.
pub fn long_paste(text: &str) -> bool {
    text.trim().lines().count() >= 3 || text.trim().len() >= 500
}

/// Whether an attachment (by name or workspace path) is pasted text.
pub fn is_pasted(name: &str) -> bool {
    name.rsplit('/').next().is_some_and(|n| n.starts_with(PASTED) && n.ends_with(".txt"))
}

/// Where attachments land in the agent's workspace (relative to the repo; excluded from git).
pub const ATTACHMENTS_DIR: &str = ".threadrun/attachments";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Cmd {
    /// Start a thread; `harness` is an ACP agent slug (e.g. "claude-code", "codex").
    Create {
        thread: Id,
        harness: String,
        repo: Option<String>,
        prompt: String,
        /// Per-thread credentials (e.g. `GH_TOKEN`); held in server memory only, never persisted.
        env: Vec<(String, String)>,
        /// Initial session config, e.g. `("model", "opus")`, `("effort", "high")`; ids come from `Kind::Config`.
        options: Vec<(String, String)>,
        /// The user's local harness setup (skills, agents, instructions, MCP servers).
        profile: Profile,
        /// Files for the first prompt.
        attachments: Vec<Attachment>,
    },
    /// Change one session config option (model, effort, mode…) for the following turns.
    Configure {
        thread: Id,
        option: String,
        value: String,
    },
    Prompt {
        thread: Id,
        text: String,
        attachments: Vec<Attachment>,
    },
    Cancel {
        thread: Id,
    },
    Permit {
        thread: Id,
        permission: String,
        option: Option<String>,
        /// Who decided; set by the control plane, never trusted from a client.
        by: String,
    },
    /// Replay events with `seq > after`, then stream live.
    Subscribe {
        thread: Id,
        after: u64,
    },
    /// Speculative warm-sandbox claim (composer focused / repo picked).
    Prewarm {
        harness: String,
        repo: Option<String>,
    },
    Close {
        thread: Id,
    },
    /// Admin: replace the governance policy (enforced by the server for every thread).
    SetPolicy {
        policy: Policy,
    },
    /// Decide a pending approval (factory gate, agent request, or escalated tool call).
    Decide {
        thread: Id,
        approval: String,
        approve: bool,
        comment: String,
    },
    /// Start a factory run; its event log is the thread `run`, each stage gets thread `<run>-<n>`.
    RunFactory {
        run: Id,
        factory: Factory,
        goal: String,
        repo: Option<String>,
        env: Vec<(String, String)>,
        profile: Profile,
        /// Per-stage skills and MCP servers (by stage name); stages not listed get `profile`.
        profiles: Vec<(String, Profile)>,
        /// Files for the goal; every agent of the run gets them.
        attachments: Vec<Attachment>,
    },
    /// Re-check a thread's hash-chained audit log.
    Verify {
        thread: Id,
    },
    /// Server → sandboxd only: bind a warm sandbox to a thread. `env` carries credentials.
    Claim {
        thread: Id,
        harness: String,
        repo: Option<String>,
        env: Vec<(String, String)>,
        options: Vec<(String, String)>,
        profile: Profile,
    },
    /// Create or update a loop (a recurring or triggered factory run).
    SaveLoop {
        spec: Loop,
    },
    DeleteLoop {
        id: Id,
    },
    /// Start a loop's run now. Its check still runs (the agents get its output) but can't skip the run; the spend
    /// caps still apply.
    RunLoop {
        id: Id,
    },
    /// Approve some of a run's review proposals: they apply to the loop's next run, or start `rerun` with them.
    ApplyReview {
        run: Id,
        accept: Vec<String>,
        rerun: Option<Id>,
    },
    /// Deletes a thread for good: its sandbox, archived workspace and history. For a factory run, also all
    /// its stages.
    DeleteThread {
        thread: Id,
    },
    /// Review any thread's trajectory now (sent back as a transient `Kind::Review`).
    ReviewThread {
        thread: Id,
    },
    /// The thread's workspace files; answered with `Msg::Files`. Never wakes the sandbox.
    ListFiles {
        thread: Id,
    },
    /// One workspace file (repo-relative path); answered with `Msg::File`.
    ReadFile {
        thread: Id,
        path: String,
    },
    /// The user's current logins for agents (e.g. `GH_TOKEN` and their git identity). They replace the ones
    /// threads started with, also in running sandboxes, so a new or rotated login reaches every thread.
    SetCredentials {
        env: Vec<(String, String)>,
    },
    /// Restart the thread's agent in a fresh session, without the conversation so far (files are kept).
    ClearContext {
        thread: Id,
    },
    /// What the thread changed in its repo, as a unified diff; answered with `Msg::Changes`.
    Changes {
        thread: Id,
    },
    /// A link that opens the thread (or factory run) in a phone browser; answered with `Msg::Phone`.
    Phone {
        thread: Id,
    },
    /// Control plane → sandbox: add a line to the thread's stored log (e.g. a blocked connection), so it is kept
    /// and hash-chained like the agent's own events. Not accepted from clients.
    Record {
        thread: Id,
        line: String,
    },
    /// Files every run of a loop gets, like files attached to a message (e.g. made from a thread that had them).
    /// Replaces the loop's files; an empty list removes them.
    LoopAttachments {
        id: Id,
        attachments: Vec<Attachment>,
    },
    /// Every thread and factory run on this runner (the team's too); answered with `Msg::Threads`.
    Threads,
    /// The runner's team; answered with `Msg::Members`. Admins only.
    Members,
    /// Admin: invite a person; answered with `Msg::Invite` (their sign-in link and PIN, shown once).
    AddMember {
        name: String,
        role: Role,
    },
    /// Admin: change a person's role, give them a new PIN (answered with `Msg::Invite`), or remove them (their
    /// sessions end at once).
    UpdateMember {
        member: Id,
        role: Option<Role>,
        new_pin: bool,
        remove: bool,
    },
    /// A note for the team in a thread's conversation; the agent never sees it. `@name` mentions notify people.
    Comment {
        thread: Id,
        text: String,
    },
    /// Make a person responsible for a thread (`None`: nobody).
    Assign {
        thread: Id,
        to: Option<Id>,
    },
    /// Where this client is: the open thread and whether its person is typing there. Shown to the team.
    Presence {
        thread: Option<Id>,
        typing: bool,
    },
    /// This person's mentions and assignments; answered with `Msg::Inbox`.
    Inbox,
    /// Marks this person's inbox read up to `at_ms`.
    ReadInbox {
        at_ms: u64,
    },
    /// The options (models, efforts, modes) each harness offers on this runner; answered with `Msg::Catalog`.
    Catalog,
    /// Admin: the environment's name (e.g. "DigitalOceanTR"), which people type to sign in on the web.
    SetName {
        name: String,
    },
    /// Admin: the skills & MCP kits the team can pick by name (replaces them all). Usually shared from the owner's
    /// app. A thread or stage uses one by having the option `("kit", name)`.
    SaveKits {
        kits: Vec<(String, Profile)>,
    },
    /// The team's kits (names and contents, never secrets); answered with `Msg::Kits`.
    Kits,
    /// A team member's own logins (e.g. `GH_TOKEN`, `GIT_AUTHOR_NAME`, `ANTHROPIC_API_KEY`); an empty value removes
    /// one. Their threads use them instead of the owner's. Answered with `Msg::Account`.
    SetMyLogins {
        env: Vec<(String, String)>,
    },
    /// Which logins this person has set (names only); answered with `Msg::Account`.
    Account,
    /// Admin: what team members' threads may use of the owner's logins when they have none of their own.
    SetTeamSettings {
        settings: TeamSettings,
    },
    /// Up to `limit` of a thread's events with `seq < before` (`before = 0`: the latest ones), answered with
    /// `Msg::Page`. Clients that keep little in memory open a thread with the latest page, `Subscribe` after its
    /// last `seq` for live events, and fetch older pages as the user scrolls up.
    Page {
        thread: Id,
        before: u64,
        limit: u32,
    },
    /// The thread's conversation, answered with `Msg::Conversation`: e.g. to repeat it as a loop without loading
    /// its whole history.
    Conversation {
        thread: Id,
    },
    /// Follow a thread (or factory run), or stop: its followers get a notice in their inbox when it finishes,
    /// fails, waits for a permission answer, or someone else writes in it. Answered with `Msg::Following`.
    Follow {
        thread: Id,
        on: bool,
    },
    /// The threads the sender follows; answered with `Msg::Following`.
    Following,
    /// A link anyone can open, without Threadrun, to a workspace file and the rest of its folder (so a page keeps
    /// its styles, scripts and images), valid for 7 days; `revoke` turns off every share link of the thread.
    /// Answered with `Msg::Shared`.
    Share {
        thread: Id,
        path: String,
        revoke: bool,
    },
    /// Sync the thread's branch with its remote branch: fetch (and report where it stands), push it, or merge the
    /// remote's commits in. The result arrives as a `Kind::Git` event on the thread, which also records the sync.
    GitSync {
        thread: Id,
        action: GitAction,
    },
    /// Merge a factory run's stages onto a branch on origin, as one commit per stage. Only the `include`d stages'
    /// own changes are applied, in run order, onto the remote branch; the others are left out. An empty `target`
    /// means the remote's default branch. The result arrives as a `Kind::Merged` event in the run's log.
    MergeRun {
        run: Id,
        include: Vec<String>,
        target: String,
    },
    /// The control plane's version of [`Cmd::MergeRun`] for the stage sandbox that carries it out: every stage of
    /// the run with its commit, and whether it is included. Never sent by clients.
    MergeStages {
        /// The stage sandbox that carries out the merge and reports it.
        thread: Id,
        run: Id,
        target: String,
        stages: Vec<MergeStage>,
    },
    /// Forget the review suggestions remembered for future runs.
    ForgetLearnings,
    /// Every long-term memory fact, newest first; answered with `Msg::Memories`.
    Memories,
    /// Forget a long-term memory fact; answered with a fresh `Msg::Memories`.
    ForgetMemory {
        id: Id,
    },
    /// Spend and activity since `since_ms` (0 = all time), for everyone or for one person. Only admins may ask
    /// about other people; everyone else gets their own. Answered with `Msg::Analytics`.
    Analytics {
        since_ms: u64,
        member: Option<String>,
    },
    /// What was worked with since `since_ms` (0 = all time): tool calls, skills, models, harnesses and projects, by
    /// person and overall. Only admins may ask about other people; everyone else gets their own. Answered with
    /// `Msg::Breakdown`.
    Breakdown {
        since_ms: u64,
        member: Option<String>,
    },
    /// The Analytics dashboard's work, filtered and capped. Answered with `Msg::Work`.
    Work(WorkFilter),
    /// Set how many bytes the analytics database may use. Answered with `Msg::WorkLimit`.
    SetWorkLimit {
        bytes: u64,
    },
    /// Admin: the runner's company sign-in settings, without the client secret. Answered with `Msg::Sso`.
    Sso,
    /// Admin: saves the runner's company sign-in settings and applies them at once. `client_secret` absent keeps the
    /// saved one; an empty issuer turns company sign-in off. Answered with `Msg::Sso`.
    SetSso {
        settings: SsoSettings,
    },
    /// The runner's enterprise license state: its site code, the license in effect, and the SIEM and SCIM
    /// configuration. Admin. Answered with `Msg::License`.
    License,
    /// Admin: saves an enterprise license key (issued by the vendor) and applies it at once. Answered with
    /// `Msg::License`.
    SetLicense {
        key: String,
    },
    /// Admin: where the team's audit log is streamed to (Enterprise); an empty address turns streaming off.
    /// Answered with `Msg::License`.
    SetSiem {
        url: String,
    },
    /// Admin: turns SCIM provisioning on, generating the bearer token an admin copies into the identity
    /// provider, or off. Answered with `Msg::License`.
    SetScim {
        on: bool,
    },
    /// Admin: the compliance export — the team's audit log, members, policy and license as JSON Lines, for
    /// auditors. Answered with `Msg::Compliance`.
    Compliance,
    /// Admin: send the browser's traffic through the desktop app that turned this on instead of this server, so
    /// sites see the person's own connection (Enterprise). Answered with `Msg::DesktopEgress`.
    SetDesktopEgress {
        on: bool,
    },
    /// The Enterprise browser-egress setting; answered with `Msg::DesktopEgress`.
    DesktopEgress,
    /// Desktop → control plane: the browser stream `stream` was dialed (`ok`) or failed (`error`).
    ProxyOpened {
        stream: u64,
        ok: bool,
        error: Option<String>,
    },
    /// Desktop → control plane: bytes read from the browser stream `stream`.
    ProxyData {
        stream: u64,
        data: Vec<u8>,
    },
    /// Desktop → control plane: the browser stream `stream` ended.
    ProxyClose {
        stream: u64,
    },
    /// Rename a thread or factory run; an empty title restores the automatic one.
    RenameThread {
        thread: Id,
        title: String,
    },
    /// Create or update a group (its id is new for a create).
    SaveGroup {
        group: GroupInfo,
    },
    DeleteGroup {
        id: Id,
    },
    /// Put a thread or factory run in a group and set its colored labels.
    SetThreadMeta {
        meta: ThreadMeta,
    },
    /// The team's groups and every thread's group/labels; answered with `Msg::Organize`.
    Organize,
    /// The signed live view of this thread's browser; answered with `Msg::BrowserView`.
    BrowserView {
        thread: Id,
    },
    /// Admin only: end every member session on this runner (sign out everywhere).
    SignOutAll,
    /// Admin only: stop every running sandbox on this runner.
    StopAll,
    /// Admin: the runner's SAML 2.0 sign-in setup, without the metadata XML. Answered with `Msg::Saml`.
    Saml,
    /// Admin: saves the SAML 2.0 identity provider metadata and entity ID and applies them at once. Empty metadata
    /// removes the saved setup. Answered with `Msg::Saml`.
    SetSaml {
        metadata: String,
        entity_id: String,
    },
    /// The saved teammate metadata; answered with `Msg::Teammates`.
    Teammates,
    /// Save or update a teammate and the loop that runs it. The loop's id is the teammate's id.
    SaveTeammate {
        spec: Loop,
        teammate: Teammate,
    },
    /// Delete a teammate and its loop, runs, sandboxes and history.
    DeleteTeammate {
        id: Id,
    },
    /// The long-term facts a teammate's runs share; answered with `Msg::TeammateMemories`.
    TeammateMemories {
        teammate: Id,
    },
    /// The runner's automatic context compaction setting; answered with `Msg::AutoCompact`.
    AutoCompact,
    /// Admin only: set automatic context compaction. `percent` is the context fill that triggers it (5–95).
    SetAutoCompact {
        enabled: bool,
        percent: u8,
    },
    /// The runner's local open-weight models, what fits this machine now, and what is installed; answered with
    /// `Msg::LocalModels`.
    LocalModels,
    /// Admin: download a local model so threads can use it. Refused when it would leave the machine without room.
    ProvisionModel {
        id: String,
    },
    /// Admin: delete a downloaded local model and free its disk.
    RemoveModel {
        id: String,
    },
    /// Whether this runner is connected to an OpenConnector account; answered with `Msg::OpenConnector`.
    OpenConnector,
    /// Admin: connect this runner to an OpenConnector account, or disconnect it with `None`. The key is sealed at
    /// rest and only ever used to start the account's tools in a thread.
    SetOpenConnector {
        key: Option<String>,
    },
    /// The persistent state of a teammate: goals, buffer notes, schedules and recent activity. Answered with
    /// `Msg::TeammateBrain`.
    TeammateBrain {
        teammate: Id,
    },
    /// Save or update a teammate goal. The slug identifies it.
    SaveTeammateGoal {
        teammate: Id,
        goal: TeammateGoal,
    },
    /// Delete a teammate goal by slug.
    DeleteTeammateGoal {
        teammate: Id,
        slug: String,
    },
    /// Save or update a teammate schedule (heartbeat, dreaming, check-in or recurring task). Answered with
    /// `Msg::TeammateBrain`.
    SaveTeammateSchedule {
        teammate: Id,
        schedule: TeammateSchedule,
    },
    /// Cancel and remove a teammate schedule.
    DeleteTeammateSchedule {
        teammate: Id,
        id: Id,
    },
    /// Send a message to a teammate: delivered to the run in progress, or started as a run when idle.
    SteerTeammate {
        teammate: Id,
        text: String,
    },
    /// Consolidate a teammate's memory now, as a dreaming run.
    ConsolidateTeammate {
        teammate: Id,
    },
    /// Reporting lines for the org chart; answered with `Msg::TeammateOrg`.
    TeammateOrg,
    /// Set who a teammate reports to in the org chart. `None` makes it a root. Answered with `Msg::TeammateOrg`.
    SetTeammateManager {
        teammate: Id,
        manager: Option<Id>,
    },
    /// Pause or resume a teammate's schedules without deleting its memory, goals or history. Answered with
    /// `Msg::Teammates`.
    SetTeammateActive {
        teammate: Id,
        active: bool,
    },
    /// Human-started chats only for the sidebar, capped and newest human activity first. Answered with
    /// `Msg::Sidebar`; automated runs, heartbeats and skipped checks never appear here.
    Sidebar,
    /// One keyset-paginated page of the execution ledger. Answered with `Msg::RunLedger`.
    RunLedger {
        node: Option<Id>,
        /// `all`, `exceptions`, `deliverables`, `skipped` or `unreported`.
        filter: String,
        cursor: Option<String>,
        limit: u32,
    },
    /// Action-needed exceptions grouped by teammate or loop, plus unread mentions. Answered with
    /// `Msg::ActionInbox`.
    ActionInbox,
    /// Org chart topology and rollups (never a scan over raw runs or threads). Answered with `Msg::OrgChart`.
    OrgChart {
        scope: Option<Id>,
    },
    /// The validated Org Chart Blueprints on this runner. Answered with `Msg::Blueprints`.
    Blueprints,
    /// Atomically deploy a blueprint with every human gate assigned to a real person. All new teammates are
    /// created paused and no schedule is armed. Answered with `Msg::Deployed`.
    DeployBlueprint {
        blueprint: Id,
        scope: String,
        budget_usd: f64,
        /// `(blueprint human_gate node id, team member id)` for every human gate.
        gates: Vec<(Id, Id)>,
        /// `(blueprint node id, integration binding)`; an empty binding persists as `blocked_unconfigured`.
        integrations: Vec<(Id, String)>,
    },
    /// Lightweight configuration revision history for a teammate. Answered with `Msg::TeammateConfig`.
    TeammateConfig {
        teammate: Id,
    },
    /// Mark a ledger exception as reviewed (or reopen it). Answered with `Msg::Ack`; the client refetches the ledger.
    ReviewRun {
        id: Id,
        reviewed: bool,
    },
    /// Save a durable fact directly into a teammate's long-term memory (e.g. promoting a buffer note or
    /// resolving a contradiction from the brain editor). Answered with `Msg::TeammateMemories`.
    SaveTeammateFact {
        teammate: Id,
        text: String,
    },
    /// Set a buffer note's status (`consolidated` when promoted, `dismissed` when discarded). Answered with
    /// `Msg::TeammateBrain`.
    ResolveTeammateNote {
        teammate: Id,
        id: Id,
        /// `consolidated` or `dismissed`.
        status: String,
    },
    /// A teammate's quiet hours, background route, per-teammate egress and approval rules.
    /// Answered with `Msg::TeammateSettings`.
    TeammateSettings {
        teammate: Id,
    },
    /// Save a teammate's behavior settings. Answered with `Msg::TeammateSettings` and a new revision.
    SaveTeammateSettings {
        teammate: Id,
        settings: crate::workspace::TeammateSettings,
    },
    /// Restore a teammate's loop and settings from a saved configuration revision. Answered with
    /// `Msg::ConfigRolledBack`.
    RollbackTeammate {
        teammate: Id,
        rev: u32,
    },
    /// Run and store a dry-run consolidation diff without modifying memory. Answered with
    /// `Msg::ConsolidationDiff`.
    ConsolidationDiff {
        teammate: Id,
    },
    /// Deploy a blueprint with an optional shared Git repository for every created teammate.
    DeployBlueprintWithRepo {
        blueprint: Id,
        scope: String,
        budget_usd: f64,
        gates: Vec<(Id, Id)>,
        integrations: Vec<(Id, String)>,
        repo: Option<String>,
    },
    /// Rename or configure an org node; human gates also take a real accountable owner.
    SaveOrgNode {
        node: Id,
        name: String,
        role: Option<String>,
        gate_owner: Option<Id>,
    },
    /// Delete an org node and its incident edges; a teammate/swarm node deletes its loop too.
    DeleteOrgNode {
        node: Id,
    },
    /// Import a YAML Org Chart Blueprint.
    ImportBlueprint {
        yaml: String,
    },
    /// Export a built-in or imported blueprint as YAML. Answered with `Msg::BlueprintYaml`.
    ExportBlueprint {
        blueprint: Id,
    },
    /// Delete an imported (non-built-in) blueprint.
    DeleteBlueprint {
        blueprint: Id,
    },
}

/// One stage of a [`Cmd::MergeStages`]: its own commit and whether its changes go into the merge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MergeStage {
    pub name: String,
    /// The stage's last handed-off commit; empty when it has no repository or never pushed.
    pub sha: String,
    /// The commits of the stages it started from: only its own changes are replayed, so leaving one of them out
    /// leaves its changes out too.
    pub base: Vec<String>,
    pub include: bool,
}

/// What a client asks of a thread's checkout, like a Git client's Fetch, Push and Pull.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GitAction {
    /// Fetch `origin` and report the branch, its upstream and how far the two are apart. Changes nothing.
    Fetch,
    /// Push the thread's branch to `origin/<branch>`; `force` replaces a remote branch that has other commits
    /// (`--force-with-lease`, so a commit pushed in between is never lost).
    Push { force: bool },
    /// Merge `origin/<branch>` into the thread's branch. If that conflicts the merge is undone (the workspace is
    /// left as it was) and the conflicting files are reported; the agent can do the merge instead.
    Pull,
}

/// A thread's branch against its remote branch, as of `at_ms`: what a Git client shows next to Push and Pull.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GitState {
    /// The checked-out branch, e.g. "thread/t-1a1d…"; empty when HEAD is detached.
    pub branch: String,
    /// The remote branch it tracks, e.g. "origin/thread/t-1a1d…"; empty when the remote doesn't have it yet.
    pub upstream: String,
    /// Commits only here / only on the remote (ahead / behind).
    pub ahead: u32,
    pub behind: u32,
    /// Files changed but not committed.
    pub changed: u32,
    /// What went wrong with the last action, if anything.
    pub error: Option<String>,
    /// Files that conflicted in a pull; the merge was undone.
    pub conflicts: Vec<String>,
    pub at_ms: u64,
}

/// Local harness setup carried into the sandbox.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    /// Files relative to `$HOME` (e.g. `.claude/skills/x/SKILL.md`).
    pub files: Vec<(String, Vec<u8>)>,
    /// ACP `mcpServers` as JSON (an array); empty = none.
    pub mcp: String,
}

/// An agency teammate saved on a runner: the client-facing metadata around a loop. The loop holds the brief,
/// factory, trigger, project and budget; the metadata says who it is for and which template it came from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Teammate {
    /// The loop's id; the loop is the runnable part.
    pub id: Id,
    pub client: String,
    pub industry: String,
    pub template: String,
    pub created_ms: u64,
}

/// A teammate's place in the org chart: who it reports to. `None` means it is a root and reports to the owner.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TeammateLink {
    pub teammate: Id,
    pub manager: Option<Id>,
}

/// A goal a teammate works toward across runs: an outcome, its completion criteria, where it stands and the
/// next step. The heartbeat advances active goals; recurring work keeps its own schedule instead.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TeammateGoal {
    pub slug: String,
    /// `active`, `paused`, `completed` or `abandoned`.
    pub status: String,
    pub outcome: String,
    pub criteria: String,
    pub current: String,
    pub next_step: String,
    pub created_ms: u64,
    pub updated_ms: u64,
    pub source_run: Option<Id>,
}

/// One dated, sourced note in a teammate's memory buffer, waiting to be consolidated into durable facts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TeammateNote {
    pub id: Id,
    pub at_ms: u64,
    /// `feedback`, `discovery`, `outcome`, `decision`, `correction`, `seed`…
    pub kind: String,
    pub text: String,
    pub source_run: Option<Id>,
    pub source_thread: Option<Id>,
    pub who: Option<String>,
    /// `pending` in the buffer, `consolidated` after dreaming saved it into durable facts.
    pub status: String,
}

/// A teammate-owned wake schedule: heartbeat, dreaming, one-time check-in or recurring task/playbook.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TeammateSchedule {
    pub id: Id,
    /// `heartbeat`, `dreaming`, `checkin`, `task` or `playbook`.
    pub kind: String,
    pub prompt: String,
    /// `agent` or the name of the person who asked.
    pub owner: String,
    /// `active`, `paused`, `done` or `cancelled`.
    pub status: String,
    pub due_ms: u64,
    pub every_minutes: Option<u32>,
    pub cron: Option<String>,
    pub tz: Option<String>,
    pub playbook: Option<String>,
    pub created_ms: u64,
    pub last_ms: Option<u64>,
}

/// One line in a teammate's activity and proactivity log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TeammateActivity {
    pub id: Id,
    pub at_ms: u64,
    /// `goal`, `schedule`, `user`, `offer`, `quiet`, `suppressed`, `outcome`…
    pub kind: String,
    pub text: String,
}

/// A teammate's persistent state, as Configure brain shows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TeammateBrain {
    pub teammate: Id,
    pub goals: Vec<TeammateGoal>,
    pub notes: Vec<TeammateNote>,
    pub schedules: Vec<TeammateSchedule>,
    pub activity: Vec<TeammateActivity>,
}

/// Control plane → client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Msg {
    /// Sent on connect and whenever the policy changes.
    Hello {
        role: Role,
        policy: Policy,
    },
    Ack {
        id: Id,
        ok: bool,
        error: Option<String>,
    },
    Event(Event),
    /// Every loop with its schedule and recent runs; sent on connect and whenever they change.
    Loops(Vec<LoopStatus>),
    /// `files` are `(repo-relative path, size)`; `preview` is the HTTP path prefix that serves them to a browser.
    Files {
        thread: Id,
        files: Vec<(String, u64)>,
        /// Files created or changed by the thread (newest first): its results.
        outputs: Vec<String>,
        preview: String,
        note: Option<String>,
    },
    File {
        thread: Id,
        path: String,
        data: Vec<u8>,
        /// Only the first part of a large file was sent.
        truncated: bool,
    },
    /// The thread's changes since it started (its commits too) as a unified diff, new files included.
    Changes {
        thread: Id,
        diff: String,
        truncated: bool,
    },
    /// Where this control plane runs its sandboxes and how loaded it is; sent on connect and when it changes.
    Runtime(Runtime),
    /// The thread's phone link and the PIN that unlocks it; `None` when phone access is off on this location.
    Phone {
        thread: Id,
        url: Option<String>,
        pin: Option<String>,
    },
    /// Every thread on the runner, newest activity first.
    Threads(Vec<ThreadInfo>),
    Members(Vec<Member>),
    /// A person's sign-in link (the web app on this runner, when it has phone/web access on) and PIN.
    Invite {
        member: Member,
        pin: String,
        url: Option<String>,
    },
    /// Who is online, where, and who is typing; sent whenever it changes.
    Presence(Vec<Presence>),
    Inbox(Vec<Notice>),
    /// `(harness, options)` the runner learned from its agents.
    Catalog(Vec<(String, Vec<ConfigOption>)>),
    /// Who this connection is: a team member, or `None` for the runner's owner (the admin token).
    Me(Option<Member>),
    Kits(Vec<KitInfo>),
    /// The logins this person set (names only, never values) and their GitHub account, when known.
    Account {
        keys: Vec<String>,
        github: Option<String>,
    },
    /// Sent on connect and when an admin changes them.
    TeamSettings(TeamSettings),
    /// A page of a thread's events, oldest first; `more`: there are older ones. The latest page (`before = 0`)
    /// carries the `summary` of the whole thread.
    Page {
        thread: Id,
        events: Vec<Event>,
        more: bool,
        summary: Option<Summary>,
    },
    /// Every user message (with who sent it and its attached files) and each turn's final reply (the agent's text
    /// after its last tool call), oldest first.
    Conversation {
        thread: Id,
        events: Vec<Event>,
    },
    /// The threads the person follows (sent only to clients that asked with `Cmd::Follow` or `Cmd::Following`).
    Following(Vec<Id>),
    /// A share link (`Cmd::Share`); `None` when the runner has no public HTTPS address, or after `revoke`.
    Shared {
        thread: Id,
        path: String,
        url: Option<String>,
    },
    /// Every long-term memory fact, newest first; sent to an admin when asked.
    Memories(Vec<MemoryFact>),
    /// Spend and activity since the requested time; the reply to `Cmd::Analytics`.
    Analytics(Analytics),
    /// The runner's free memory and how many threads it runs at once; sent on connect and when it changes.
    Capacity(Capacity),
    /// Tools, skills, models, harnesses and projects worked with since the requested time; the reply to
    /// `Cmd::Breakdown`.
    Breakdown(Breakdown),
    /// The Analytics dashboard's filtered work; the reply to `Cmd::Work`.
    Work(Work),
    /// The analytics database's size limit and use; the reply to `Cmd::SetWorkLimit`.
    WorkLimit(WorkStorage),
    /// The runner's company sign-in settings; the reply to `Cmd::Sso` and `Cmd::SetSso`. The client secret is
    /// never sent.
    Sso(SsoSettings),
    /// The runner's enterprise license state; the reply to the license commands, and to clients that asked once,
    /// whenever it changes.
    License(LicenseInfo),
    /// The compliance export as JSON Lines; the reply to `Cmd::Compliance`.
    Compliance(String),
    /// Whether the Enterprise browser-egress setting is on, and whether a desktop app is connected to carry it.
    /// The reply to `Cmd::DesktopEgress`, and sent when it changes.
    DesktopEgress {
        on: bool,
        ready: bool,
    },
    /// Control plane → desktop: dial `host:port` and carry the browser's bytes for stream `stream`.
    ProxyOpen {
        stream: u64,
        host: String,
        port: u16,
    },
    /// Control plane → desktop: write these bytes into stream `stream`.
    ProxyData {
        stream: u64,
        data: Vec<u8>,
    },
    /// Control plane → desktop: stream `stream` ended; stop writing.
    ProxyClose {
        stream: u64,
    },
    /// The team's groups and every thread's group and labels.
    Organize(Organize),
    /// A signed link that opens the thread's browser live view (full pointer, keyboard and drag/drop).
    BrowserView {
        thread: Id,
        url: Option<String>,
    },
    /// The runner's SAML 2.0 sign-in setup; the reply to `Cmd::Saml` and `Cmd::SetSaml`. The metadata XML is never
    /// sent back to the app.
    Saml(SamlSettings),
    /// Every teammate saved on this runner, newest first; the reply to `Cmd::Teammates` and after a save or delete.
    Teammates(Vec<Teammate>),
    /// The facts a teammate's runs remember, shared across its runs.
    TeammateMemories {
        teammate: Id,
        facts: Vec<MemoryFact>,
    },
    /// The runner's automatic context compaction setting.
    AutoCompact(AutoCompact),
    /// The runner's local open-weight models; the reply to `Cmd::LocalModels`, and repeated after a provision or
    /// remove. `endpoint` is the OpenAI-compatible address the sandboxes use, when the model host is up.
    LocalModels {
        total_mb: u64,
        free_mb: u64,
        installed: Vec<String>,
        endpoint: Option<String>,
        offers: Vec<crate::local_models::Fit>,
    },
    /// Whether an OpenConnector account is connected to this runner.
    OpenConnector {
        connected: bool,
    },
    /// A teammate's persistent state: goals, buffer notes, schedules and activity; the reply to `Cmd::TeammateBrain`
    /// and after schedule or goal changes.
    TeammateBrain {
        teammate: Id,
        brain: TeammateBrain,
    },
    /// Reporting lines for the org chart; reply to `Cmd::TeammateOrg` and sent after manager or deletion changes.
    TeammateOrg(Vec<TeammateLink>),
    /// Recent human chats for the sidebar; the reply to `Cmd::Sidebar`.
    Sidebar(crate::workspace::Sidebar),
    /// One page of the execution ledger; the reply to `Cmd::RunLedger`.
    RunLedger(crate::workspace::RunLedgerPage),
    /// Grouped action-needed exceptions; the reply to `Cmd::ActionInbox`.
    ActionInbox(crate::workspace::ActionInbox),
    /// Topology and rollups for the org chart; the reply to `Cmd::OrgChart`.
    OrgChart(crate::workspace::OrgChart),
    /// The validated blueprints; the reply to `Cmd::Blueprints`.
    Blueprints(Vec<crate::blueprint::OrgChartBlueprintV1>),
    /// A deployed blueprint's scope and counts; the reply to `Cmd::DeployBlueprint`.
    Deployed(crate::workspace::Deployed),
    /// A teammate's configuration revision history; the reply to `Cmd::TeammateConfig`.
    TeammateConfig(crate::workspace::TeammateConfig),
    /// A teammate's behavior settings; the reply to `Cmd::TeammateSettings` and `Cmd::SaveTeammateSettings`.
    TeammateSettings(crate::workspace::TeammateSettings),
    /// A stored dry-run consolidation diff; the reply to `Cmd::ConsolidationDiff`.
    ConsolidationDiff(crate::workspace::ConsolidationDiff),
    /// Confirmation that a saved revision was restored.
    ConfigRolledBack {
        teammate: Id,
        rev: u32,
    },
    /// A blueprint exported as YAML; the reply to `Cmd::ExportBlueprint`.
    BlueprintYaml {
        blueprint: Id,
        yaml: String,
    },
}

/// Automatic context compaction: after a turn fills the context to `percent`, the runner asks the harness to
/// summarize the conversation. On by default at 40%: long-context models keep their quality below that fill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoCompact {
    pub enabled: bool,
    /// Context fill (percent of the window) that triggers compaction.
    pub percent: u8,
}

impl Default for AutoCompact {
    fn default() -> Self {
        Self { enabled: true, percent: 40 }
    }
}

/// A durable fact an agent remembered, as the Memory page shows it: plaintext, with where it came from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryFact {
    pub id: Id,
    /// The conversation the fact was learned in, if any.
    pub thread: Option<Id>,
    pub at_ms: u64,
    pub text: String,
}

/// What a client needs about a whole thread without loading all its events.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Summary {
    /// Tokens and reported cost of every turn; the context fields are the latest reported.
    pub usage: Usage,
    /// Turns that used tokens but reported no cost.
    pub unreported_turns: u32,
    pub tool_calls: u32,
    pub turns: u32,
    pub state: Option<State>,
    /// The latest session options (`Kind::Config`).
    pub config: Vec<ConfigOption>,
    pub last_seq: u64,
}

/// A shared skills & MCP kit, without secrets.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KitInfo {
    pub name: String,
    /// Skill, agent and command names it brings.
    pub skills: Vec<String>,
    /// MCP server names.
    pub mcp: Vec<String>,
}

/// Reported spend behind one person's or one agent's turns.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SpendRow {
    /// A member's name, `Owner` for the runner's owner, or a harness name in [`Analytics::agents`].
    pub name: String,
    /// Cost the harnesses reported. Turns without a reported cost add nothing here.
    pub cost: f64,
    pub turns: u32,
    pub input: u64,
    pub output: u64,
    /// Turns that used tokens but reported no cost, so `cost` misses them.
    pub unreported: u32,
}

/// What a runner spent and did since a point in time, for the Analytics page.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Analytics {
    pub since_ms: u64,
    pub cost: f64,
    pub turns: u32,
    pub input: u64,
    pub output: u64,
    pub unreported: u32,
    /// Threads and factory runs with a turn in the period.
    pub threads: u32,
    /// Spend by who started the work.
    pub people: Vec<SpendRow>,
    /// Spend by harness.
    pub agents: Vec<SpendRow>,
}

/// How often something was used: a tool, a skill, a model, a harness or a project.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UseCount {
    /// A tool kind (read, execute…), a tool name (MCP calls), a skill, a model, a harness or a project.
    pub name: String,
    /// Tool calls, threads a skill reached, turns a model or harness ran, or tool calls in a project.
    pub count: u32,
    /// Calls that failed (tools only).
    pub failed: u32,
}

/// What one person worked with since a point in time.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PersonWork {
    /// A member's name, `Owner` for the runner's owner.
    pub name: String,
    /// Tool calls, not turns.
    pub calls: u32,
    pub tools: Vec<UseCount>,
    pub skills: Vec<UseCount>,
    pub models: Vec<UseCount>,
    pub harnesses: Vec<UseCount>,
    /// Projects (e.g. `acme/shop`) and how many tool calls went into each.
    pub projects: Vec<UseCount>,
}

/// Tools, skills, models, harnesses and projects worked with since a point in time, for the Analytics page.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Breakdown {
    pub since_ms: u64,
    pub calls: u32,
    pub tools: Vec<UseCount>,
    pub skills: Vec<UseCount>,
    pub models: Vec<UseCount>,
    pub harnesses: Vec<UseCount>,
    pub projects: Vec<UseCount>,
    /// Who did the work, most tool calls first.
    pub people: Vec<PersonWork>,
}

/// What the Analytics dashboard shows: a time window and optional filters. Empty filters mean any.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WorkFilter {
    /// Since when in milliseconds (0 = all time).
    pub since_ms: u64,
    /// One person's name; `None` for everyone the caller may see.
    pub member: Option<String>,
    pub harness: Option<String>,
    pub model: Option<String>,
    pub repo: Option<String>,
    /// Words to match in the tool, skill and project names each list shows.
    pub search: Option<String>,
}

/// One day's work in the Analytics dashboard's chart.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WorkDay {
    /// Midnight UTC of the day, in milliseconds.
    pub day_ms: u64,
    pub cost: f64,
    pub turns: u32,
    pub calls: u32,
    pub failed: u32,
    pub unreported: u32,
}

/// What one person worked with in the Analytics dashboard.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PersonUse {
    pub name: String,
    pub calls: u32,
    pub failed: u32,
    pub turns: u32,
    pub cost: f64,
    pub unreported: u32,
    pub tools: Vec<UseCount>,
    pub skills: Vec<UseCount>,
    pub models: Vec<UseCount>,
    pub harnesses: Vec<UseCount>,
    pub projects: Vec<UseCount>,
}

/// How much room the analytics database uses and what it may use.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WorkStorage {
    pub limit_bytes: u64,
    pub used_bytes: u64,
}

/// The Analytics dashboard's answer: spend and activity for a time window and filters, overall and by
/// person. Each list is capped; `*_total` says how many distinct values exist.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Work {
    pub filter: WorkFilter,
    pub cost: f64,
    pub turns: u32,
    pub calls: u32,
    pub failed: u32,
    pub input: u64,
    pub output: u64,
    pub unreported: u32,
    pub threads: u32,
    pub days: Vec<WorkDay>,
    pub tools: Vec<UseCount>,
    pub tools_total: u32,
    pub skills: Vec<UseCount>,
    pub skills_total: u32,
    pub models: Vec<UseCount>,
    pub models_total: u32,
    pub harnesses: Vec<UseCount>,
    pub harnesses_total: u32,
    pub projects: Vec<UseCount>,
    pub projects_total: u32,
    pub people: Vec<PersonUse>,
    pub people_total: u32,
    pub storage: WorkStorage,
}

impl Work {
    /// The dashboard as a tidy table, one number per row, so a spreadsheet can pivot it: `section` says what
    /// kind of thing the row is, `metric` what the number counts. Names are quoted when they need it.
    pub fn csv(&self) -> String {
        let mut out = String::from("section,name,metric,value\n");
        let mut row = |section: &str, name: &str, metric: &str, value: String| {
            out.push_str(&format!("{},{},{},{value}\n", quote(section), quote(name), quote(metric)));
        };
        for (metric, value) in [
            ("cost", format!("{:.4}", self.cost)),
            ("turns", self.turns.to_string()),
            ("calls", self.calls.to_string()),
            ("failed", self.failed.to_string()),
            ("tokens", (self.input + self.output).to_string()),
            ("threads", self.threads.to_string()),
            ("unreported", self.unreported.to_string()),
        ] {
            row("summary", "", metric, value);
        }
        for d in &self.days {
            let day = iso_day(d.day_ms);
            for (metric, value) in [
                ("cost", format!("{:.4}", d.cost)),
                ("turns", d.turns.to_string()),
                ("calls", d.calls.to_string()),
                ("failed", d.failed.to_string()),
                ("unreported", d.unreported.to_string()),
            ] {
                row("day", &day, metric, value);
            }
        }
        for p in &self.people {
            for (metric, value) in [
                ("cost", format!("{:.4}", p.cost)),
                ("turns", p.turns.to_string()),
                ("calls", p.calls.to_string()),
                ("failed", p.failed.to_string()),
                ("unreported", p.unreported.to_string()),
            ] {
                row("person", &p.name, metric, value);
            }
        }
        for (section, list, metric) in [
            ("tool", &self.tools, "calls"),
            ("skill", &self.skills, "threads"),
            ("model", &self.models, "turns"),
            ("harness", &self.harnesses, "turns"),
            ("project", &self.projects, "calls"),
        ] {
            for u in list {
                row(section, &u.name, metric, u.count.to_string());
                if u.failed > 0 {
                    row(section, &u.name, "failed", u.failed.to_string());
                }
            }
        }
        out
    }
}

/// A CSV field: quoted when it holds a comma, a quote or a line break.
fn quote(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s.to_string() }
}

/// `YYYY-MM-DD` for a day bucket (midnight UTC), Howard Hinnant's civil-from-days, so no calendar crate is needed.
fn iso_day(ms: u64) -> String {
    let z = (ms / 86_400_000) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

/// What team members' threads may borrow from the owner when they set no login of their own.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TeamSettings {
    /// The owner's model logins (Claude, ChatGPT, OpenCode providers). On by default.
    pub owner_models: bool,
    /// The owner's GitHub login: commits and pull requests are then made as the owner. Off by default.
    pub owner_github: bool,
    /// Each person's monthly spend cap in USD, from reported cost; `None` = no cap.
    #[serde(default)]
    pub member_month_usd: Option<f64>,
    /// The team's monthly spend cap in USD, from reported cost; `None` = no cap.
    #[serde(default)]
    pub team_month_usd: Option<f64>,
    /// Where approvals, budget stops and finished or failed runs are posted; empty = off.
    #[serde(default)]
    pub notify_url: String,
}

/// A runner's company sign-in settings (OpenID Connect), as an admin edits them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SsoSettings {
    /// The provider's issuer address, e.g. `https://accounts.google.com`.
    pub issuer: String,
    /// The application's client ID at the provider.
    pub client_id: String,
    /// A client secret to save (`Some("")` removes it); `None` keeps the saved one. Never sent by the runner.
    pub client_secret: Option<String>,
    /// Whether the runner has a client secret saved.
    pub secret_set: bool,
    /// Email domains allowed in; empty means only people who are already members.
    pub domains: Vec<String>,
    /// The role a person gets the first time they sign in.
    pub role: Role,
    /// Company account only: PIN sign-ins are off for members.
    pub only: bool,
    /// The runner's public HTTPS address, which builds the callback and sign-in links; `None` when it has none.
    pub public_url: Option<String>,
    /// Whether a SAML identity provider is configured (in the app, or from the runner's environment).
    pub saml: bool,
}

impl Default for SsoSettings {
    fn default() -> Self {
        SsoSettings {
            issuer: String::new(),
            client_id: String::new(),
            client_secret: None,
            secret_set: false,
            domains: vec![],
            role: Role::Viewer,
            only: false,
            public_url: None,
            saml: false,
        }
    }
}

impl SsoSettings {
    /// Whether a provider is set: people can sign in with a company account.
    pub fn enabled(&self) -> bool {
        (!self.issuer.trim().is_empty() && !self.client_id.trim().is_empty()) || self.saml
    }
}

/// A runner's SAML 2.0 sign-in setup, as an admin's app sees it. The identity provider's metadata XML is never sent
/// back to the app.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SamlSettings {
    /// Whether this runner's build has SAML compiled in.
    pub available: bool,
    /// Whether an identity provider is configured.
    pub configured: bool,
    /// The runner's SAML entity ID, as registered with the provider. For an unconfigured runner this is the public
    /// address, ready to use.
    pub entity_id: String,
    /// The assertion consumer service URL to register with the provider; `None` without a public HTTPS address.
    pub acs_url: Option<String>,
    /// How many bytes of metadata are saved.
    pub metadata_bytes: usize,
}

/// A runner's enterprise license state, as an admin's app sees it. The site code is what an admin sends the
/// vendor to get a key for; the SIEM address and SCIM token are what an admin configures, Enterprise-only.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LicenseInfo {
    /// This runner's site code, bound into every key issued for it.
    pub site: String,
    /// The license in effect, if any.
    pub license: Option<License>,
    /// Where the team's audit log is streamed to, when set up; empty = off.
    pub siem: String,
    /// The SCIM provisioning bearer token, when SCIM is on: an admin copies it into the identity provider.
    pub scim: String,
}

/// An enterprise license in effect, its claims verified by the runner.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct License {
    /// The license id, as on the vendor's receipt.
    pub lid: String,
    pub customer: String,
    pub email: String,
    /// The plan: `team`, `enterprise`, or a custom id agreed with the customer.
    pub plan_id: String,
    /// The plan as named on the pricing page, e.g. `Enterprise (annual)`.
    pub plan_name: String,
    /// Up to how many team members the plan covers; `None` = unlimited.
    pub seats: Option<u32>,
    /// The annual price the customer paid, as issued.
    pub price_usd: Option<f64>,
    pub features: Vec<String>,
    pub iat_ms: u64,
    pub exp_ms: u64,
    pub grace_days: u32,
    pub state: LicenseState,
}

/// Whether a license still switches its features on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LicenseState {
    /// Before the expiry: everything on.
    Valid,
    /// Past the expiry, within the grace period: on, but the app says the license is up for renewal.
    Grace,
    /// Past the grace period: the licensed features are off, the free ones unaffected.
    Expired,
}

impl License {
    /// Whether `feature` (a name from [`license::FEATURES`]) is on. An expired license switches nothing on.
    pub fn licensed(&self, feature: &str) -> bool {
        self.state != LicenseState::Expired && self.features.iter().any(|f| f == feature)
    }
}

/// One thread or factory run, for lists.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThreadInfo {
    pub id: Id,
    /// Its first request (or the run's goal), shortened.
    pub title: String,
    pub harness: String,
    pub repo: Option<String>,
    pub state: State,
    /// Who started it (a member's name; empty = the runner's owner).
    pub by: String,
    pub assignee: Option<String>,
    /// The factory run a stage belongs to.
    pub run: Option<Id>,
    pub created_ms: u64,
    pub updated_ms: u64,
}

/// A colored label on a thread or factory run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Label {
    pub name: String,
    /// RGB, as used by the app's color picker.
    pub color: u32,
}

/// A team-defined collection of threads and factory runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroupInfo {
    pub id: Id,
    pub name: String,
    /// RGB, the group's dot and heading color.
    pub color: u32,
}

/// A thread's or factory run's group and labels, separate from [`ThreadInfo`] so its wire shape never changes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThreadMeta {
    pub thread: Id,
    pub group: Option<Id>,
    pub labels: Vec<Label>,
    /// A title the user set; `None` keeps the automatic one (a run's factory name, a thread's first request).
    pub title: Option<String>,
}

/// The team's groups and thread metadata, sent to clients that ask for `Cmd::Organize`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Organize {
    pub groups: Vec<GroupInfo>,
    pub metas: Vec<ThreadMeta>,
}

/// A person with access to a runner.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Member {
    pub id: Id,
    pub name: String,
    pub role: Role,
    pub created_ms: u64,
    /// 0 = never signed in.
    pub last_seen_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Presence {
    pub name: String,
    pub thread: Option<Id>,
    pub typing: bool,
}

/// Something for one person: a mention or an assignment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Notice {
    pub thread: Id,
    pub by: String,
    pub text: String,
    pub at_ms: u64,
    pub read: bool,
}

/// Where threads run. Each location is its own control plane with its own sandboxes; the desktop connects to one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Location {
    /// Docker on the user's own computer: free.
    #[default]
    Local,
    /// The user's own Linux server (BYO VPS): free to connect, the user pays their provider.
    Server,
}

/// A control plane's execution backend: what it is, what it runs on and what's running.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Runtime {
    pub location: Location,
    /// e.g. the host name, or the name the user gave a server.
    pub name: String,
    /// Control-plane version.
    pub version: String,
    /// Sandbox backend and version, e.g. "Docker 28.3.2"; `None` when the backend can't be reached.
    pub backend: Option<String>,
    /// How sandboxes are isolated, stated plainly (e.g. containers share the host's kernel).
    pub isolation: String,
    pub cpus: u32,
    pub memory_mb: u64,
    /// Sandboxes by state.
    pub running: u32,
    pub paused: u32,
    pub stopped: u32,
    /// HTTPS address of the phone pages when phone access is on.
    pub phone_url: Option<String>,
}

/// How much memory a runner has free and how many threads it runs at once. Its own message, so `Runtime` keeps its
/// shape and clients that don't know it skip it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Capacity {
    /// Memory the machine can give new work (`MemAvailable`) and its total, in MB; 0 when unknown.
    pub free_mb: u64,
    pub total_mb: u64,
    /// Sandboxes that may run at once, how many hold a slot now (running or paused), and each one's memory limit.
    pub slots: u32,
    pub in_use: u32,
    pub sandbox_mb: u64,
    /// Threads waiting for a free slot.
    pub waiting: u32,
}

/// Append-only thread log entry; `seq` is per-thread, monotonic, starting at 1.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub thread: Id,
    pub seq: u64,
    pub at_ms: u64,
    pub kind: Kind,
}

/// Normalized ACP session updates plus lifecycle.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Kind {
    User(String),
    Text(String),
    Thought(String),
    Tool {
        call: String,
        title: String,
        /// ACP tool kind: read, edit, execute, search, fetch, think, other…
        kind: String,
        status: Status,
        /// Tool arguments as pretty JSON.
        input: Option<String>,
        /// Text output; diffs as unified diffs.
        output: Option<String>,
        /// Parent tool call when this runs inside a subagent.
        parent: Option<String>,
    },
    /// The agent's plan / todo list.
    Plan(Vec<(String, Status)>),
    /// Token usage and cost for one turn, plus the context window after it.
    Usage(Usage),
    /// Harness stderr and sandbox lifecycle (cloning, startup, pause/wake).
    Log(String),
    /// Governance trail: permission decisions, option changes, cancellations.
    Note(String),
    Permission {
        id: String,
        call: String,
        options: Vec<(String, String)>,
    },
    State(State),
    TurnEnd(String),
    Error(String),
    /// The harness's selectable session options (model, effort, mode…) and their current values.
    Config(Vec<ConfigOption>),
    /// Result of a login thread. Always sent with `seq` 0, so it is never stored or replayed.
    Credential {
        key: String,
        value: String,
    },
    // New variants go last: postcard stores the variant index and old logs must keep decoding.
    /// Agent-to-agent message in a factory run (via the factory MCP server).
    Message {
        from: String,
        to: String,
        text: String,
    },
    /// A human decision is needed before work continues.
    Approval {
        id: String,
        title: String,
        detail: String,
    },
    Decision {
        id: String,
        approve: bool,
        by: String,
        comment: String,
    },
    /// Factory stage progress, in the run's log.
    Stage {
        name: String,
        thread: Id,
        state: State,
    },
    /// A stage spawned another agent; it becomes stage `index` of the run (thread `<run>-<index>`).
    Spawned {
        index: u32,
        parent: String,
        stage: Stage,
    },
    /// First event of a run's log: what runs.
    Started {
        factory: Factory,
        loop_id: Option<Id>,
    },
    /// The run optimizer's analysis of a finished run.
    Review(Review),
    /// Review proposals someone approved, and how to undo them.
    Applied {
        by: String,
        accepted: Vec<Proposal>,
        reverts: Vec<Change>,
        rerun: Option<Id>,
    },
    /// Files attached to the user's message just before (`(path in the repo, size)`).
    Attached(Vec<(String, u64)>),
    /// The harness summarized the conversation to free context (on its own, or after `/compact`).
    Compacted(String),
    /// The user cleared the context: the agent continues in a fresh session (the workspace is kept).
    Cleared,
    /// A factory stage's work at the end of a turn: committed and pushed as `sha` on `branch`, or `error` says why
    /// not. An empty `sha` means the run has no repository. Its sandbox logs it before the turn's end; the run's log
    /// keeps a copy, the commit later stages start from.
    HandoffReady {
        run: Id,
        stage: String,
        sha: String,
        branch: String,
        error: Option<String>,
    },
    /// The run's budget was reached: its agents were stopped and no more start.
    BudgetReached {
        spent: f64,
        budget: f64,
    },
    /// A stage's `report_status` (`working`, `blocked`, `attention` or `done`).
    Reported {
        stage: String,
        state: String,
    },
    /// What a run's review could verify about its result and cost, recorded right after its `Review`.
    Evidence(Evidence),
    /// The team member who sent the next `User` message (none before it: the runner's owner).
    From(String),
    /// A note for the team; never sent to the agent.
    Comment {
        by: String,
        text: String,
    },
    /// People a message or comment mentioned (by name).
    Mention {
        by: String,
        to: Vec<String>,
    },
    Assigned {
        to: Option<String>,
        by: String,
    },
    /// The thread's branch against its remote branch, after the sandbox read it or synced it: recorded so the
    /// Push and Pull buttons show where things stand, and the sync is in the thread's history.
    Git(GitState),
    /// A factory run's selected stages were merged onto a branch on origin, or `error` says why not. Recorded in the
    /// run's log; the stage sandbox that did the merge logs it first, on its own thread.
    Merged {
        run: Id,
        /// The remote branch the work was pushed to, e.g. "main".
        branch: String,
        /// The commit now on that branch.
        sha: String,
        /// The stages whose changes were merged, in the order they were applied.
        merged: Vec<String>,
        /// The stages left out.
        skipped: Vec<String>,
        error: Option<String>,
        /// Files that conflicted; the merge was undone, so nobody has to clean up.
        conflicts: Vec<String>,
    },
    /// A subagent's streamed text or reasoning, shown under the tool call that started it.
    ChildText {
        parent: String,
        text: String,
        thought: bool,
    },
    /// An image a tool returned (e.g. a browser screenshot), shown with that call's result.
    ToolImage {
        call: String,
        mime: String,
        data: Vec<u8>,
    },
    /// The harness is summarizing the conversation to free context. `progress` is 0–100 when it reports one.
    Compacting {
        id: String,
        progress: Option<u8>,
    },
}

/// A loop runs a factory (a single agent is a one-stage factory) whenever its trigger fires.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Loop {
    pub id: Id,
    pub name: String,
    pub enabled: bool,
    pub trigger: Trigger,
    pub factory: Factory,
    /// The task, given to every run; trigger payloads and check output are appended.
    pub goal: String,
    pub repo: Option<String>,
    pub gate: Gate,
    /// Spend cap per day across the loop's runs (the per-run cap is `factory.limits.budget_usd`).
    pub budget_day_usd: Option<f64>,
    pub max_runs_day: u32,
    /// Credentials for unattended runs, encrypted at rest. Clients only ever see the keys.
    pub env: Vec<(String, String)>,
    pub profile: Profile,
    /// Per-stage skills and MCP servers (by stage name); stages not listed get `profile`.
    pub profiles: Vec<(String, Profile)>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Trigger {
    Manual,
    /// Cron expression (5 fields) in an IANA time zone.
    Cron {
        expr: String,
        tz: String,
    },
    Every {
        minutes: u32,
    },
    /// POST to `/hooks/<loop>/<key>`. Clients send the key; the server keeps only its hash.
    Webhook {
        key: String,
    },
    /// Runs again `cooldown_minutes` after each run ends; agents may also call `schedule_next`.
    Continuous {
        cooldown_minutes: u32,
    },
}

/// Runs before the agents, in the same isolated sandbox, with zero LLM tokens.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Gate {
    None,
    /// Shell script in the repo checkout. Empty output (or a last line `{"wakeAgent": false}`) skips the run;
    /// with `unchanged`, so does output identical to the last run's. Otherwise the output goes to the agents.
    Script {
        script: String,
        unchanged: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoopStatus {
    pub spec: Loop,
    pub next_ms: Option<u64>,
    pub runs: Vec<LoopRun>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoopRun {
    pub run: Id,
    pub at_ms: u64,
    pub outcome: Outcome,
    pub cost: f64,
    pub note: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    Running,
    /// Done, nothing needs a human.
    #[default]
    Ok,
    /// Done, and an agent flagged something for a human.
    Attention,
    Failed,
    /// The check found nothing to do, or a cap was reached.
    Skipped,
}

/// The run optimizer's verdict on one run.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Review {
    pub outcome: Outcome,
    pub cost: f64,
    pub tokens: u64,
    /// Share of input tokens served from the prompt cache.
    pub cache_pct: u32,
    pub tools: u32,
    pub failed_tools: u32,
    pub secs: u64,
    /// `(stage, cost, tokens, model)`.
    pub stages: Vec<(String, f64, u64, String)>,
    /// Plain-language findings.
    pub findings: Vec<String>,
    /// Comparison with the previous comparable run, e.g. after applying proposals.
    pub baseline: Option<String>,
    pub proposals: Vec<Proposal>,
}

/// How a cost total is known. Budgets can only count reported cost.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CostSource {
    /// No tokens were used.
    #[default]
    Nothing,
    /// The harness reported the cost of every turn that used tokens.
    Reported,
    /// Some turns used tokens without a reported cost: the total is a lower bound.
    Partial,
    /// Tokens were used, but no cost was reported.
    Unknown,
}

impl CostSource {
    /// Where the cost of these usage events comes from (context-only events don't count).
    pub fn of<'a>(usage: impl IntoIterator<Item = &'a Usage>) -> CostSource {
        let (mut priced, mut unpriced) = (false, false);
        for u in usage {
            match u.cost {
                Some(_) => priced = true,
                None if u.input + u.output > 0 => unpriced = true,
                None => {}
            }
        }
        match (priced, unpriced) {
            (false, false) => CostSource::Nothing,
            (true, false) => CostSource::Reported,
            (true, true) => CostSource::Partial,
            (false, true) => CostSource::Unknown,
        }
    }
}

/// Outcome evidence for a reviewed run, from deterministic checks of its log (no model calls).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Evidence {
    pub cost: CostSource,
    /// Test commands detected among the agents' commands, by result.
    pub tests_passed: u32,
    pub tests_failed: u32,
    /// What the loop's check found before the run; `None` when it has no check.
    pub check: Option<String>,
    /// Files the agents edited, from their edit tool calls.
    pub files: Vec<String>,
    /// Human decisions on the run (approvals, approved proposals); empty when none were recorded.
    pub human: Vec<String>,
    /// The effect of the changes since the baseline run; `None` without a baseline.
    pub effect: Option<Effect>,
    /// Why, in plain words.
    pub effect_why: String,
}

/// What changed between a baseline run and the run after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Effect {
    /// Reported cost fell and passing tests or a person confirmed the result.
    Improved,
    /// Reported cost fell and the outcome is no worse, but nothing verified the result.
    Unverified,
    /// No measurable difference.
    NoEffect,
    /// The outcome or the tests got worse, or the reported cost rose.
    Regressed,
    /// Cost was not reported for both runs, so the saving can't be measured.
    NotComparable,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Proposal {
    pub id: String,
    pub title: String,
    pub why: String,
    /// Estimated saving on the next run, in USD (0 when the harness reports no cost).
    pub saving_usd: f64,
    /// Could this lower the quality of the result?
    pub risky: bool,
    pub change: Change,
}

/// A concrete edit to the next run's setup.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Change {
    Option {
        stage: String,
        option: String,
        value: String,
    },
    /// Appends a line to the stage's instructions.
    Instructions {
        stage: String,
        text: String,
    },
    /// Replaces the stage's instructions (used to undo `Instructions`).
    SetInstructions {
        stage: String,
        text: String,
    },
    DisableMcp {
        name: String,
    },
    EnableMcp {
        server: String,
    },
    Limits {
        max_agents: Option<u32>,
        max_parallel: Option<u32>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Role {
    /// Everything, including policy changes and approvals.
    Admin,
    /// Run threads and factories; cannot change policy or approve.
    Operator,
    /// Read-only.
    Viewer,
}

/// A software factory: stages run as isolated threads once the stages they depend on are done.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Factory {
    pub name: String,
    pub stages: Vec<Stage>,
    #[serde(default)]
    pub limits: Limits,
}

/// Guardrails for a run, enforced by the control plane (on top of the governance policy, which applies to
/// every stage like any other thread).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Limits {
    /// Total agents in the run, including spawned ones.
    pub max_agents: u32,
    /// Agents working at the same time; others wait their turn. 0 = no limit.
    pub max_parallel: u32,
    /// Spend across all agents of the run; reaching it stops the run.
    pub budget_usd: Option<f64>,
    /// Harnesses spawned agents may use; empty = the spawner's.
    pub harnesses: Vec<String>,
    /// Model ids spawned agents may use; empty = any.
    pub models: Vec<String>,
    /// Every spawned agent waits for a human approval before it starts.
    pub approve_spawns: bool,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_agents: 8,
            max_parallel: 4,
            budget_usd: Some(5.0),
            harnesses: vec![],
            models: vec![],
            approve_spawns: false,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Stage {
    pub name: String,
    pub harness: String,
    /// The stage's role, prepended to the run goal and its inputs.
    pub instructions: String,
    /// Names of stages that must finish first; their summaries are handed to this stage.
    pub after: Vec<String>,
    /// A human must approve before the stage starts.
    pub approval: bool,
    /// Session options, e.g. `("model", "opus[1m]")`, `("effort", "high")`.
    #[serde(default)]
    pub options: Vec<(String, String)>,
    /// The stage may spawn more agents (`spawn_agent`), within the run's limits.
    #[serde(default)]
    pub spawn: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Rule {
    Allow,
    Ask,
    Deny,
}

/// Governance policy, enforced by the control plane on every tool call, option change and connection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Policy {
    /// Per ACP tool kind (read, edit, delete, move, search, execute, fetch, think, other).
    pub tools: Vec<(String, Rule)>,
    /// A tool call whose title or input contains one of these is denied.
    pub deny_patterns: Vec<String>,
    /// Harness modes that may not be selected (e.g. Gemini CLI's `yolo`).
    pub forbidden_modes: Vec<String>,
    /// Sandbox internet access only to these domains (and subdomains); `false` = open but logged.
    pub egress_allowlist: bool,
    pub egress_domains: Vec<String>,
    /// Per-thread limits; the turn is stopped when exceeded.
    pub budget_usd: Option<f64>,
    pub budget_tokens: Option<u64>,
    /// Delete thread history older than this.
    pub retention_days: Option<u32>,
    /// Redact secrets (API keys, tokens, private keys) from events before storing them.
    pub redact: bool,
}

impl Policy {
    pub fn rule(&self, kind: &str) -> Rule {
        self.tools.iter().find(|(k, _)| k == kind).map_or(Rule::Ask, |(_, r)| *r)
    }
}

impl Default for Policy {
    fn default() -> Self {
        let tool = |k: &str, r| (k.to_string(), r);
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect();
        Policy {
            tools: vec![
                tool("read", Rule::Allow),
                tool("search", Rule::Allow),
                tool("think", Rule::Allow),
                tool("edit", Rule::Allow),
                tool("move", Rule::Allow),
                tool("execute", Rule::Allow),
                tool("fetch", Rule::Allow),
                // The runner's own `install_toolchain` tool, not a harness permission request.
                tool("toolchain", Rule::Allow),
                tool("delete", Rule::Ask),
                tool("other", Rule::Allow),
            ],
            deny_patterns: s(&["rm -rf /", "git push --force", "git push -f", "| sh", "| bash", "mkfs", "shutdown"]),
            forbidden_modes: s(&["yolo"]),
            egress_allowlist: true,
            egress_domains: s(&[
                "anthropic.com",
                "claude.ai",
                "claude.com",
                "openai.com",
                "chatgpt.com",
                "opencode.ai",
                "models.dev",
                "openrouter.ai",
                "githubcopilot.com",
                "github.com",
                "githubusercontent.com",
                "npmjs.org",
                "npmjs.com",
                "pypi.org",
                "pythonhosted.org",
                "crates.io",
                // The package mirrors of the toolchains a runner can carry: Go modules, Maven Central, NuGet.
                "proxy.golang.org",
                "sum.golang.org",
                "maven.org",
                "maven.apache.org",
                "nuget.org",
                "deepwiki.com",
                // OpenCode's websearch tool.
                "exa.ai",
                // Gemini (generativelanguage.googleapis.com) and other providers' API keys.
                "googleapis.com",
                "mistral.ai",
                "x.ai",
                "deepseek.com",
                "groq.com",
            ]),
            budget_usd: None,
            budget_tokens: None,
            retention_days: Some(30),
            redact: true,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub thought: u64,
    /// Cost of this turn as reported by the harness, if it reports cost.
    pub cost: Option<f64>,
    pub currency: String,
    pub context_used: u64,
    pub context_size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigOption {
    pub id: String,
    pub name: String,
    /// ACP category, e.g. `model`, `thought_level`, `mode`, `model_config`.
    pub category: String,
    pub value: String,
    /// `(value, label)` pairs.
    pub choices: Vec<(String, String)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Status {
    Pending,
    Running,
    Done,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum State {
    Starting,
    Running,
    Idle,
    Paused,
    Sleeping,
    Closed,
    Failed,
    /// A factory stage that can't start: a stage it waits for failed, or its approval was denied.
    Blocked,
}

pub fn encode<T: Serialize>(v: &T) -> postcard::Result<Vec<u8>> {
    let mut out = postcard::to_stdvec(&VERSION)?;
    out.extend(postcard::to_stdvec(v)?);
    Ok(out)
}

pub fn decode<T: DeserializeOwned>(frame: &[u8]) -> Result<T, String> {
    let (v, rest): (u16, _) = postcard::take_from_bytes(frame).map_err(|e| e.to_string())?;
    if v != VERSION {
        return Err(format!("unsupported protocol version {v}"));
    }
    match postcard::take_from_bytes(rest) {
        Ok((t, [])) => Ok(t),
        Ok(_) => Err("trailing bytes".into()),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd() -> Command {
        Command {
            id: Id::new("r1").unwrap(),
            body: Cmd::Create {
                thread: Id::new("t1").unwrap(),
                harness: "codex".into(),
                repo: None,
                prompt: "hi".into(),
                env: vec![],
                options: vec![],
                profile: Profile::default(),
                attachments: vec![],
            },
        }
    }

    #[test]
    fn round_trip() {
        assert_eq!(decode::<Command>(&encode(&cmd()).unwrap()).unwrap(), cmd());
    }

    #[test]
    fn the_dashboard_exports_as_csv() {
        let work = Work {
            cost: 0.49,
            turns: 3,
            calls: 4,
            failed: 1,
            input: 100,
            output: 50,
            threads: 2,
            days: vec![WorkDay { day_ms: 1_795_046_400_000, cost: 0.49, turns: 3, calls: 4, failed: 1, unreported: 0 }],
            people: vec![PersonUse {
                name: "Ana, the first".into(),
                cost: 0.49,
                turns: 3,
                calls: 4,
                failed: 1,
                ..Default::default()
            }],
            tools: vec![UseCount { name: "read".into(), count: 4, failed: 1 }],
            skills: vec![UseCount { name: "humanizer".into(), count: 2, failed: 0 }],
            ..Default::default()
        };
        let csv = work.csv();
        assert!(csv.starts_with("section,name,metric,value\n"), "{csv}");
        assert!(csv.contains("summary,,cost,0.4900\n"), "{csv}");
        assert!(csv.contains("day,2026-11-19,turns,3\n"), "{csv}");
        assert!(csv.contains("\"Ana, the first\",turns,3\n"), "a comma is quoted: {csv}");
        assert!(csv.contains("skill,humanizer,threads,2\n"), "{csv}");
        assert!(csv.contains("tool,read,failed,1\n"), "{csv}");
        assert!(!csv.contains("skill,humanizer,failed"), "zero failures are left out: {csv}");
    }

    #[test]
    fn rejects_bad_frames() {
        let f = encode(&cmd()).unwrap();
        assert!(decode::<Command>(&f[..f.len() - 1]).is_err());
        assert!(decode::<Command>(&[f.clone(), vec![0]].concat()).is_err());
        let mut wrong = postcard::to_stdvec(&(VERSION + 1)).unwrap();
        wrong.extend(&f[1..]);
        assert!(decode::<Command>(&wrong).unwrap_err().contains("version"));
    }

    #[test]
    fn appended_variants_keep_old_events_decodable() {
        // Postcard stores the variant index: existing variants must keep theirs.
        assert_eq!(encode(&Kind::Cleared).unwrap()[1], 24);
        let review = Event { thread: Id::new("r").unwrap(), seq: 1, at_ms: 0, kind: Kind::Review(Review::default()) };
        assert_eq!(decode::<Event>(&encode(&review).unwrap()).unwrap(), review);
        let ev = Kind::Evidence(Evidence {
            cost: CostSource::Partial,
            effect: Some(Effect::Regressed),
            ..Default::default()
        });
        assert_eq!(decode::<Kind>(&encode(&ev).unwrap()).unwrap(), ev);
    }

    #[test]
    fn cost_source_ignores_context_only_usage() {
        let u = |input, cost| Usage { input, cost, ..Default::default() };
        assert_eq!(CostSource::of(&[u(0, None)]), CostSource::Nothing);
        assert_eq!(CostSource::of(&[u(5, Some(0.1)), u(0, None)]), CostSource::Reported);
        assert_eq!(CostSource::of(&[u(5, Some(0.1)), u(7, None)]), CostSource::Partial);
        assert_eq!(CostSource::of(&[u(7, None)]), CostSource::Unknown);
    }

    /// The web app speaks JSON (serde_json of these types): ids are strings, enums externally tagged, bytes arrays.
    #[test]
    fn json_round_trip() {
        let id = Id::new("t1").unwrap();
        let prompt = Command {
            id: Id::new("r2").unwrap(),
            body: Cmd::Prompt {
                thread: id.clone(),
                text: "hi @ana".into(),
                attachments: vec![Attachment { name: "a.png".into(), mime: "image/png".into(), data: vec![0, 255] }],
            },
        };
        let json = serde_json::to_string(&prompt).unwrap();
        assert!(
            json.starts_with(r#"{"id":"r2","body":{"Prompt":{"thread":"t1""#) && json.contains("[0,255]"),
            "{json}"
        );
        assert_eq!(serde_json::from_str::<Command>(&json).unwrap(), prompt);
        assert_eq!(serde_json::from_str::<Command>(r#"{"id":"q","body":"Threads"}"#).unwrap().body, Cmd::Threads);
        let ev = Msg::Event(Event {
            thread: id,
            seq: 3,
            at_ms: 9,
            kind: Kind::Comment { by: "ana".into(), text: "ok".into() },
        });
        assert_eq!(serde_json::from_str::<Msg>(&serde_json::to_string(&ev).unwrap()).unwrap(), ev);
    }

    #[test]
    fn validates_ids() {
        assert!(Id::new("../x").is_err() && Id::new("").is_err() && Id::new("a".repeat(65)).is_err());
        assert!(serde_json::from_str::<Id>("\"bad id\"").is_err());
    }

    /// Clients keep this key in their config: changing the derivation breaks them.
    #[test]
    fn mcp_keys_are_stable_and_secret_specific() {
        assert_eq!(mcp_key("secret"), "trmcp_6b5b590c58daf73be837ee0fb1fdb486");
        assert_ne!(mcp_key("secret"), mcp_key("other"));
        assert!(!mcp_key("secret").contains("secret"));
    }
}
