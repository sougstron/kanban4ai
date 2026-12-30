use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::str::FromStr;

use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};

use crate::core::error::KanbanError;
use crate::core::timefmt;

macro_rules! string_enum {
    ($name:ident { $($variant:ident => $value:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub enum $name {
            $(#[serde(rename = $value)] $variant),+
        }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            pub fn as_str(&self) -> &'static str {
                match self {
                    $($name::$variant => $value),+
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl FromStr for $name {
            type Err = KanbanError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                match s {
                    $($value => Ok($name::$variant),)+
                    other => Err(KanbanError::Invalid(format!(
                        concat!("invalid ", stringify!($name), ": {}"),
                        other
                    ))),
                }
            }
        }
    };
}

string_enum!(TaskStatus {
    Todo => "todo",
    InProgress => "in_progress",
    Review => "review",
    Done => "done",
    Archive => "archive",
});

// Sub-state of an In Progress task. The board columns (`TaskStatus`) do not
// change; this records where a delegated run stands inside In Progress.
// Absent (`None`) means "In Progress the old way" and is treated as
// `RunPhase::Execute` wherever a phase is required.
string_enum!(RunPhase {
    Queued => "queued",
    Orchestrate => "orchestrate",
    Promptmax => "promptmax",
    Design => "design",
    Execute => "execute",
    Review => "review",
});

// What a task file describes. Absent (`None`, omitted) is an ordinary board
// task. `Subagent` is a child run of a parent executor: stored as a task so
// storage, sessions, provenance and stats are shared, but never shown in a
// board column (TASK-594).
string_enum!(TaskKind {
    Subagent => "subagent",
});

// Lifecycle of a subagent (`kind: subagent`), independent of the board
// columns. `done`, `failed` and `cancelled` are terminal and wake a parent
// waiting with `kanban sub wait`.
string_enum!(SubState {
    Queued => "queued",
    Running => "running",
    Done => "done",
    Failed => "failed",
    Cancelled => "cancelled",
});

impl SubState {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            SubState::Done | SubState::Failed | SubState::Cancelled
        )
    }
}

// What the parent did with a finished subagent's branch. Unset while the
// result is still waiting to be collected.
string_enum!(SubCollected {
    Merged => "merged",
    Discarded => "discarded",
});

// What ends a declared wait without a deadline. `Subagents`: every
// `wait_for` subagent reached a terminal sub-state.
string_enum!(WaitTrigger {
    Subagents => "subagents",
    AnySubagent => "any_subagent",
});

// How a worktree-isolated task's branch stands relative to the project's
// integration ref. `None` (the default, omitted from frontmatter) means the
// task never ran isolated. There is deliberately no Blocked state — the
// human's live edits participate in the merge as a side, so that case is an
// ordinary `Conflict`. (A doc comment cannot sit on a `string_enum!`
// invocation: rustdoc does not document macro invocations.)
string_enum!(IntegrationState {
    None => "none",
    Pending => "pending",
    Landed => "landed",
    Conflict => "conflict",
});

// `#[derive(Default)]` would need a `#[default]` variant attribute inside
// the shared `string_enum!` macro (a change to every string enum), so the
// impl is written out — clippy's derivable_impls is expected here.
#[allow(clippy::derivable_impls)]
impl Default for IntegrationState {
    fn default() -> Self {
        IntegrationState::None
    }
}

/// How a re-run starts its agent: through the orchestration queue (the
/// default everywhere) or immediately, bypassing it (debug).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunMode {
    Queued,
    Immediate,
}

// Which bot a session is running as. Derived from `RunPhase` (`orchestrate` →
// orchestrator, `promptmax` → promptmaxer, `design` → designer, `review` →
// reviewer, everything else
// including a missing phase → executor) and handed to the prompt builder and
// the move gate.
string_enum!(Role {
    Executor => "executor",
    Orchestrator => "orchestrator",
    Promptmaxer => "promptmaxer",
    Designer => "designer",
    Reviewer => "reviewer",
});

impl Role {
    pub fn from_phase(phase: Option<RunPhase>) -> Self {
        match phase {
            Some(RunPhase::Orchestrate) => Role::Orchestrator,
            Some(RunPhase::Promptmax) => Role::Promptmaxer,
            Some(RunPhase::Design) => Role::Designer,
            Some(RunPhase::Review) => Role::Reviewer,
            _ => Role::Executor,
        }
    }
}

string_enum!(SessionStatus {
    Active => "active",
    Closed => "closed",
    Crashed => "crashed",
});

string_enum!(MessageRole {
    Agent => "agent",
    Human => "human",
    System => "system",
});

string_enum!(MessageKind {
    System => "system",
    Task => "task",
    Question => "question",
    Suggestion => "suggestion",
    Context => "context",
    ReviewEdit => "review_edit",
    AgentStep => "agent_step",
});

string_enum!(MessageStatus {
    Open => "open",
    Answered => "answered",
    Resolved => "resolved",
    Rejected => "rejected",
});

fn default_message_role() -> MessageRole {
    MessageRole::System
}

fn default_message_kind() -> MessageKind {
    MessageKind::Question
}

fn default_message_status() -> MessageStatus {
    MessageStatus::Open
}

/// One thread entry. Field order mirrors the Python `Message.to_dict` so the
/// emitted YAML keeps the familiar key order; `answered_by_role` and
/// `resolved_at` are only written when set, exactly like the original.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    #[serde(default = "default_message_role")]
    pub role: MessageRole,
    #[serde(default = "default_message_kind")]
    pub kind: MessageKind,
    #[serde(default)]
    pub body: String,
    #[serde(default = "default_message_status")]
    pub status: MessageStatus,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub draft: String,
    #[serde(default)]
    pub variants: Vec<String>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub answer: Option<String>,
    #[serde(default = "timefmt::now", with = "timefmt::serde_naive")]
    pub created_at: NaiveDateTime,
    #[serde(default = "timefmt::now", with = "timefmt::serde_naive")]
    pub updated_at: NaiveDateTime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_by_role: Option<MessageRole>,
    #[serde(
        default,
        with = "timefmt::serde_naive_opt",
        skip_serializing_if = "Option::is_none"
    )]
    pub resolved_at: Option<NaiveDateTime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
}

impl Message {
    pub fn new(
        id: impl Into<String>,
        role: MessageRole,
        kind: MessageKind,
        body: impl Into<String>,
    ) -> Self {
        let now = timefmt::now();
        Message {
            id: id.into(),
            role,
            kind,
            body: body.into(),
            status: MessageStatus::Open,
            parent_id: None,
            draft: String::new(),
            variants: Vec::new(),
            author: None,
            answer: None,
            created_at: now,
            updated_at: now,
            answered_by_role: None,
            resolved_at: None,
            origin: None,
        }
    }
}

/// Sidecar per-task conversation state (`.kanban/threads/TASK-NNN.yaml`).
/// `base_rev`/`base_messages` snapshot what this instance last loaded from disk
/// so a save can three-way-merge with concurrent writers.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Thread {
    #[serde(default)]
    pub task_id: String,
    #[serde(default)]
    pub rev: u64,
    #[serde(default)]
    pub messages: Vec<Message>,
    #[serde(skip)]
    pub base_rev: u64,
    #[serde(skip)]
    pub base_messages: HashMap<String, Message>,
}

impl Thread {
    pub fn new(task_id: impl Into<String>) -> Self {
        Thread {
            task_id: task_id.into(),
            ..Default::default()
        }
    }

    /// Record the current state as the load-time baseline used by merge-on-save.
    pub fn snapshot_base(&mut self) {
        self.base_rev = self.rev;
        self.base_messages = self
            .messages
            .iter()
            .map(|m| (m.id.clone(), m.clone()))
            .collect();
    }
}

/// A task's YAML frontmatter plus its Markdown body (`description`). The body
/// is not part of the frontmatter, hence `skip_serializing`; key order mirrors
/// the Python `Task.to_dict`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing)]
    pub description: String,
    #[serde(default = "default_task_status")]
    pub status: TaskStatus,
    #[serde(default)]
    pub session: Option<String>,
    #[serde(default = "timefmt::now", with = "timefmt::serde_naive")]
    pub created_at: NaiveDateTime,
    #[serde(default = "timefmt::now", with = "timefmt::serde_naive")]
    pub updated_at: NaiveDateTime,
    #[serde(
        default,
        with = "timefmt::serde_naive_opt",
        skip_serializing_if = "Option::is_none"
    )]
    pub archived_at: Option<NaiveDateTime>,
    /// Most recent time work reached Review or Done. Re-running a reviewed
    /// task preserves this value until the next completion replaces it.
    #[serde(
        default,
        with = "timefmt::serde_naive_opt",
        skip_serializing_if = "Option::is_none"
    )]
    pub completed_at: Option<NaiveDateTime>,
    #[serde(default)]
    pub has_questions: bool,
    #[serde(default)]
    pub context_file: Option<String>,
    #[serde(default)]
    pub context_size: u64,
    #[serde(default)]
    pub ai_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_effort: Option<String>,
    /// The human named a backend, model, effort, or agent, as opposed to the
    /// form's "Default" — even when the pick equals the board's current
    /// defaults. Create/save still materialize those defaults onto the launch
    /// fields, so equality with the default is not itself a signal. Omitted
    /// while false so legacy boards round-trip byte-identically.
    #[serde(default, skip_serializing_if = "is_false")]
    pub explicit_assignment: bool,
    #[serde(default)]
    pub agent_backend: Option<String>,
    #[serde(default)]
    pub agent_name: Option<String>,
    #[serde(default)]
    pub interactive: bool,
    /// Restrict delegated agents to investigation and board-side output.
    /// Omitted while false so legacy task files round-trip unchanged.
    #[serde(default, skip_serializing_if = "is_false")]
    #[serde(rename = "readonly")]
    pub legacy_readonly: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission: Option<String>,
    /// Questions are refused. The agent decides ambiguous points itself and
    /// records each dispute with `kanban suggest`. Omitted while false so
    /// legacy boards round-trip byte-identically. Wins over `interactive`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub silence: bool,
    /// Opt this task into the designer bot even when
    /// `orchestration.designer.enabled` is off. Models and agents still
    /// come from the project designer settings. Omitted while false so
    /// legacy boards round-trip byte-identically.
    #[serde(default, skip_serializing_if = "is_false")]
    pub use_designer: bool,
    /// Opt this task into the promptmaxer bot even when
    /// `orchestration.designer.promptmax.enabled` is off: a pre-launch pass
    /// that writes a detailed English brief for the executor. Omitted while
    /// false so legacy boards round-trip byte-identically.
    #[serde(default, skip_serializing_if = "is_false")]
    pub use_promptmax: bool,
    /// Opt this task into the reviewer bot even when
    /// `orchestration.reviewer.enabled` is off. Models and agents still
    /// come from the project reviewer settings. Omitted while false.
    #[serde(default, skip_serializing_if = "is_false")]
    pub use_reviewer: bool,
    /// Opt this task into the orchestrator bot: a plan-only role that
    /// decomposes the task into a DAG of subtasks (`kanban plan`) instead of
    /// implementing it. There is no board-wide switch on purpose — an
    /// orchestrated run spends a whole graph of sessions, so it is always a
    /// per-task decision, and the orchestrator runs on the *task's own*
    /// backend/model. Omitted while false.
    #[serde(default, skip_serializing_if = "is_false")]
    pub use_orchestrator: bool,
    #[serde(default)]
    pub chained_to: Option<String>,
    /// DAG edges: every task id that must reach Review or Done before this
    /// one becomes ready. Deliberately separate from [`Task::chained_to`] —
    /// chaining is the human's fire-and-forget push (one parent, no shared
    /// context), `depends_on` is the orchestrator's AND-join and carries the
    /// upstream results into this task's prompt. Omitted while empty so
    /// legacy boards round-trip byte-identically.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
    /// What this node needs from its dependencies, written by the
    /// orchestrator when it planned the graph. The edge's context contract:
    /// it is shown to the agent above the upstream results so a node reads
    /// only the part of the upstream that concerns it. Omitted while unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs: Option<String>,
    /// The orchestrated task this one was planned from. Set on every subtask
    /// `kanban plan` creates; omitted for hand-written tasks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_task: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub spawned: bool,

    /// Name of the `orchestration.roles` profile the orchestrator assigned to
    /// this node. The profile is an ordered roster of backend/model
    /// candidates; [`Task::roster_index`] says which one is in use. Omitted
    /// while unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role_profile: Option<String>,
    /// Primary agent role for this task (`executor` or `orchestrator`).
    /// `None` inherits the board's `auto_launch.role`. Omitted while unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_role: Option<String>,
    /// Model roster for this task's subagents (`same`, `executor_middle`,
    /// `executor_cheap`). `None` inherits `auto_launch.subagent_model`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_model: Option<String>,
    /// Candidate currently taken from the [`Task::role_profile`] roster.
    /// Advanced (never reset automatically) when a run fails on a provider
    /// limit, so the next model in the row takes over instead of waiting for
    /// the quota window. Omitted while zero.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub roster_index: u32,
    /// An orchestrator pass already produced a plan for this task. Mirrors
    /// [`Task::designed`]: it gates the orchestrate phase directly, so a
    /// re-queue of the join node runs the executor instead of re-planning the
    /// graph from scratch. Omitted while false.
    #[serde(default, skip_serializing_if = "is_false")]
    pub orchestrated: bool,
    #[serde(default)]
    pub review_edits: String,
    /// Local review marks keyed by path, each for a specific diff fingerprint.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub viewed_files: BTreeMap<String, String>,
    /// Automatic relaunches consumed after clean agent exits that left the
    /// task In Progress without `done`/`ask`/`waiting`. Reset whenever a
    /// human (re)starts the task. Omitted from frontmatter while zero so
    /// legacy boards round-trip byte-identically.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub auto_resumes: u32,
    /// Set when an agent moved this task into Review and the user has not yet
    /// read it. Drives the yellow "unseen review" notifier on the board card
    /// and the projects list. Cleared by opening the detail, by reaching the
    /// bottom of a completed task's thread, or by any other human action on
    /// the task (move, done, rerun, answer). Omitted while false so legacy
    /// boards round-trip byte-identically.
    #[serde(default, skip_serializing_if = "is_false")]
    pub review_unseen: bool,
    /// Where the current In Progress run stands (queued / design / execute /
    /// review). `None` is not serialized — legacy boards keep round-tripping
    /// byte-identically — and reads as `Execute` wherever a phase is needed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_phase: Option<RunPhase>,
    /// Replicated runner failure code; omitted on boards with no runner failures.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_failure: Option<String>,
    /// Crash auto-restarts consumed for this task. Separate from
    /// `auto_resumes`: a clean-exit resume and a crash restart are different
    /// failure modes and must not share a counter. Reset whenever a human
    /// (re)starts the task. Omitted while zero so legacy boards round-trip
    /// byte-identically.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub crash_restarts: u32,
    /// When the crash-restart pump should re-queue an In Progress task after
    /// a crash (`now + delay[crash_restarts]`). Omitted while unset.
    #[serde(
        default,
        with = "timefmt::serde_naive_opt",
        skip_serializing_if = "Option::is_none"
    )]
    pub restart_at: Option<NaiveDateTime>,
    /// The pending `restart_at` answers a spent provider quota, not a crash:
    /// when it comes due the crash-restart budget is not charged. Omitted while
    /// false.
    #[serde(default, skip_serializing_if = "is_false")]
    pub quota_restart: bool,
    /// Consecutive quota restarts with a known reset.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub quota_restarts: u32,
    /// One-shot scheduled launch time (naive local, hour/minute resolution).
    /// While the task sits in To Do past this moment the timer pump hands it
    /// to the queue and clears the field; re-scheduling means editing it
    /// again. Omitted while unset so legacy boards round-trip
    /// byte-identically.
    #[serde(
        default,
        with = "timefmt::serde_naive_opt",
        skip_serializing_if = "Option::is_none"
    )]
    pub launch_at: Option<NaiveDateTime>,
    /// Consecutive bot-review rounds consumed for this task. Capped by
    /// `orchestration.reviewer.max_rounds`; exhausting it falls through to
    /// human Review. Reset on a human restart. Omitted while zero.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub review_rounds: u32,
    /// A designer pass has already finished for this task and its plan is on
    /// the thread. Gates the design phase directly instead of inferring it
    /// from `review_rounds`, so a crash restart mid-execute resumes the
    /// executor rather than re-planning from scratch. Cleared only when a
    /// human sends the task back to To Do. Omitted while false so legacy
    /// boards round-trip byte-identically.
    #[serde(default, skip_serializing_if = "is_false")]
    pub designed: bool,
    /// A promptmaxer pass has already written this task's brief. Gates the
    /// promptmax phase exactly like [`Task::designed`] gates design. Omitted
    /// while false.
    #[serde(default, skip_serializing_if = "is_false")]
    pub promptmaxed: bool,
    /// Worktree isolation (TASK-236): relative path of the task's checkout
    /// under `.kanban/worktrees`. Omitted while unset so legacy boards
    /// round-trip byte-identically.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    /// Git branch the isolated checkout runs on (e.g. `kanban/TASK-236`).
    /// Omitted while unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Object id of the snapshot the task branched from — the exact
    /// working-tree state the agent started from, so a later conflict is
    /// explainable after the fact. Omitted while unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_commit: Option<String>,
    /// Local tree submitted to human Review from this checkout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_tree: Option<String>,
    /// Where the task's branch stands relative to the integration ref.
    /// Omitted while [`IntegrationState::None`] so legacy boards round-trip
    /// byte-identically.
    #[serde(default, skip_serializing_if = "is_integration_default")]
    pub integration: IntegrationState,
    /// Machine-local code reconciliation state; never copied from another node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landing_pending: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub run_duplicate: bool,
    /// A failed post-landing cleanup is not retried by the store sweep
    /// before this moment. Kept on the task so the backoff holds across
    /// every process that pumps the board. Omitted while unset.
    #[serde(
        default,
        with = "timefmt::serde_naive_opt",
        skip_serializing_if = "Option::is_none"
    )]
    pub cleanup_retry_at: Option<NaiveDateTime>,
    /// Placement override; absent inherits the project's effective runner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner: Option<crate::core::config::Runner>,
    /// Durable remote queue intent. Only the pinned runner consumes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner_request: Option<String>,
    /// Published WIP seed for a fresh session after a node handoff.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continue_from: Option<String>,
    /// When this task entered the queue as new work (a human run, a queue
    /// action, a chain or dependency hand-off — not a resume of a run that
    /// already started). Only such entries are held while the board has a
    /// merge conflict, and held ones are released first-in first-out.
    /// Cleared when the dispatcher claims the task. Omitted while unset.
    #[serde(
        default,
        with = "timefmt::serde_naive_opt",
        skip_serializing_if = "Option::is_none"
    )]
    pub queued_at: Option<NaiveDateTime>,
    /// The dispatcher is holding this queued task until every merge conflict
    /// on the board is resolved. Omitted while false.
    #[serde(default, skip_serializing_if = "is_false")]
    pub conflict_held: bool,
    /// Automatic conflict-resolver runs dispatched since the task last
    /// landed cleanly or a human restarted it; auto mode stops re-dispatching
    /// at `auto_mode.max_resolver_runs`. Omitted while zero.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub resolver_runs: u32,
    /// Where the agent left the result a human should look at (a report
    /// folder, generated images), pinned with `kanban result`. One path per
    /// task: pinning again replaces it. Relative to the checkout when it was
    /// pinned inside the task's worktree, so it still resolves in the work
    /// folder after landing removes the worktree. Omitted while unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_path: Option<String>,
    /// `subagent` for a child run of a parent executor (TASK-594). Omitted
    /// while unset so ordinary tasks round-trip byte-identically.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<TaskKind>,
    /// Lifecycle of a subagent; the board column stays `in_progress`/`done`
    /// only for older readers. Omitted while unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_state: Option<SubState>,
    /// Why a subagent failed or was cancelled. Omitted while unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_reason: Option<String>,
    /// Commit the isolated checkout is cut from instead of a live snapshot
    /// of the project: a subagent started `--from-parent` gets a snapshot of
    /// the parent's worktree, uncommitted edits included. Omitted while unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed_commit: Option<String>,
    /// The result a subagent reported with `sub done --summary` (TASK-595):
    /// what the parent reads first. Omitted while unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_summary: Option<String>,
    /// Excerpts the parent handed over with `sub spawn --context`, already
    /// capped by `orchestration.subagents.context_budget_chars`; the
    /// subagent's only view of the parent's work. Omitted while unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_context: Option<String>,
    /// Set once the parent merged or discarded the subagent's result.
    /// Omitted while unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_collected: Option<SubCollected>,
    /// The child's branch applied a project delta to its parent's worktree.
    #[serde(default, skip_serializing_if = "is_false")]
    pub sub_merged_changes: bool,
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

fn is_integration_default(value: &IntegrationState) -> bool {
    *value == IntegrationState::None
}

fn default_task_status() -> TaskStatus {
    TaskStatus::Todo
}

impl Task {
    pub(crate) fn set_status(&mut self, status: TaskStatus, now: NaiveDateTime) {
        if self.status != status {
            self.archived_at = (status == TaskStatus::Archive).then_some(now);
        }
        self.status = status;
    }

    /// Effective task override, including the spelling used by older boards.
    pub fn permission(&self) -> Option<&str> {
        self.permission
            .as_deref()
            .or(self.legacy_readonly.then_some("readonly"))
    }

    /// Keep readonly compatible with older clients and byte-stable fixtures.
    pub fn set_permission(&mut self, permission: Option<String>) {
        let permission = permission.filter(|p| !p.trim().is_empty());
        self.legacy_readonly = permission.as_deref() == Some("readonly");
        self.permission = if self.legacy_readonly {
            None
        } else {
            permission
        };
    }

    pub fn new(id: impl Into<String>, title: impl Into<String>) -> Self {
        let now = timefmt::now();
        Task {
            id: id.into(),
            title: title.into(),
            description: String::new(),
            status: TaskStatus::Todo,
            session: None,
            created_at: now,
            updated_at: now,
            archived_at: None,
            completed_at: None,
            has_questions: false,
            context_file: None,
            context_size: 0,
            ai_model: None,
            ai_effort: None,
            explicit_assignment: false,
            agent_backend: None,
            agent_name: None,
            interactive: false,
            legacy_readonly: false,
            permission: None,
            silence: false,
            use_designer: false,
            use_promptmax: false,
            use_reviewer: false,
            use_orchestrator: false,
            chained_to: None,
            depends_on: Vec::new(),
            needs: None,
            parent_task: None,
            spawned: false,
            role_profile: None,
            agent_role: None,
            subagent_model: None,
            roster_index: 0,
            orchestrated: false,
            review_edits: String::new(),
            viewed_files: BTreeMap::new(),
            auto_resumes: 0,
            review_unseen: false,
            run_phase: None,
            run_failure: None,
            crash_restarts: 0,
            restart_at: None,
            quota_restart: false,
            quota_restarts: 0,
            launch_at: None,
            review_rounds: 0,
            designed: false,
            promptmaxed: false,
            worktree: None,
            branch: None,
            cleanup_retry_at: None,
            base_commit: None,
            review_tree: None,
            integration: IntegrationState::None,
            landing_pending: None,
            run_duplicate: false,
            runner: None,
            runner_request: None,
            continue_from: None,
            queued_at: None,
            conflict_held: false,
            resolver_runs: 0,
            result_path: None,
            kind: None,
            sub_state: None,
            sub_reason: None,
            seed_commit: None,
            sub_summary: None,
            sub_context: None,
            sub_collected: None,
            sub_merged_changes: false,
        }
    }

    /// A child run of a parent executor (`kind: subagent`). Legacy
    /// `spawned: true` helpers are ordinary board tasks and stay false here.
    pub fn is_subagent(&self) -> bool {
        self.kind == Some(TaskKind::Subagent)
    }

    /// A subagent that has not reached a terminal sub-state yet.
    pub fn is_live_subagent(&self) -> bool {
        self.is_subagent() && !self.sub_state.is_some_and(SubState::is_terminal)
    }

    /// A subagent its parent still has to deal with: its result was neither
    /// merged nor discarded yet, or it failed.
    pub fn is_open_subagent(&self) -> bool {
        self.is_subagent()
            && (self.sub_collected.is_none() || self.sub_state == Some(SubState::Failed))
    }

    /// Clear the automatic-relaunch bookkeeping: the clean-exit resume budget,
    /// the crash-restart counter and its pending deadline. Used on its own
    /// where a human nudges a run that is still the *same* run (wake/revoke,
    /// re-run of a stranded session) — those must not also clear the reviewer
    /// bounce count, or a task woken mid-review would re-arm `max_rounds`
    /// from zero and the bounce loop the cap exists to stop could run forever.
    pub fn reset_auto_restart(&mut self) {
        self.auto_resumes = 0;
        self.crash_restarts = 0;
        self.restart_at = None;
        self.quota_restart = false;
        self.quota_restarts = 0;
    }

    /// Clear every automatic-relaunch counter after a human restarts the work
    /// itself (run, re-run from Review, recover, take, queue). That is a fresh
    /// attempt, so the bot-review bounce count starts over too.
    pub fn reset_human_restart(&mut self) {
        self.reset_auto_restart();
        self.review_rounds = 0;
        self.resolver_runs = 0;
    }
}

/// Agent session metadata (`.kanban/sessions/<id>.yaml`). `ended_at` is only
/// written once the session has ended, matching the Python serializer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub task_id: String,
    /// This session was explicitly launched to restore task backups.
    #[serde(default, skip_serializing_if = "is_false")]
    pub revert: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default = "timefmt::now", with = "timefmt::serde_naive")]
    pub started_at: NaiveDateTime,
    #[serde(default = "default_session_status")]
    pub status: SessionStatus,
    #[serde(default = "timefmt::now", with = "timefmt::serde_naive")]
    pub last_seen: NaiveDateTime,
    #[serde(
        default,
        with = "timefmt::serde_naive_opt",
        skip_serializing_if = "Option::is_none"
    )]
    pub ended_at: Option<NaiveDateTime>,
    /// Deadline of a wait the agent declared via `kanban waiting`. While it
    /// is in the future the session counts as alive even without heartbeats;
    /// once it passes, the board relaunches the agent instead of crashing it.
    #[serde(
        default,
        with = "timefmt::serde_naive_opt",
        skip_serializing_if = "Option::is_none"
    )]
    pub wait_until: Option<NaiveDateTime>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wait_for: Vec<String>,
    /// What the agent said it is waiting for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_note: Option<String>,
    /// First external event received for the current timed wait.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_reason: Option<String>,
    /// Set when the agent process exited while its declared wait was still
    /// pending, so the deadline relaunch does not need heartbeat heuristics
    /// to know the process is gone.
    #[serde(default, skip_serializing_if = "is_false")]
    pub wait_exited: bool,
    /// A wait with no deadline (`wait_until` unset) that ends on an event
    /// instead: `subagents` wakes once every `wait_for` subagent is terminal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_trigger: Option<WaitTrigger>,
    /// Tags of a run that closed before its transcript carried any token
    /// usage. Codex writes its only usage event when the turn ends, after the
    /// agent's own `kanban done` closed the session; the agent-exit reconcile
    /// records the usage then, under these launch-time tags.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_usage: Option<crate::core::stats::Tags>,
    /// Closed session whose native conversation this launch should reopen.
    /// Set on a `sub wait` wake so the relaunch can resume without spending
    /// `auto_resumes` (a human restart leaves this unset and stays a fresh prompt).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_of: Option<String>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn default_session_status() -> SessionStatus {
    SessionStatus::Active
}

impl Session {
    pub fn new(id: impl Into<String>, task_id: impl Into<String>) -> Self {
        let now = timefmt::now();
        Session {
            id: id.into(),
            task_id: task_id.into(),
            revert: false,
            name: None,
            started_at: now,
            status: SessionStatus::Active,
            last_seen: now,
            ended_at: None,
            wait_until: None,
            wait_for: Vec::new(),
            wait_note: None,
            wake_reason: None,
            wait_exited: false,
            wait_trigger: None,
            pending_usage: None,
            resume_of: None,
        }
    }

    /// The agent declared a wait: a deadline (`kanban waiting`) or an event
    /// trigger (`kanban sub wait`).
    pub fn is_waiting(&self) -> bool {
        self.wait_until.is_some() || self.wait_trigger.is_some()
    }

    /// A declared wait that has not ended yet: a trigger wait never expires,
    /// a deadline wait until its deadline passes.
    pub fn wait_pending(&self, now: &NaiveDateTime) -> bool {
        self.wait_trigger.is_some() || self.wait_until.is_some_and(|deadline| *now <= deadline)
    }

    pub fn named(
        id: impl Into<String>,
        task_id: impl Into<String>,
        name: impl Into<String>,
    ) -> Self {
        let mut session = Self::new(id, task_id);
        session.name = Some(name.into());
        session
    }
}
