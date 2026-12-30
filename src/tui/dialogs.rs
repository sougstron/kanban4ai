use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Widget, Wrap};
use ratatui_textarea::{CursorMove, TextArea, WrapMode};

use crate::core::config::{BoardConfig, InheritFlags, InheritGroup, Runner};
use crate::core::decision::{Decision, DecisionFilter, DecisionStatus};
use crate::core::models::Task;
use crate::core::operations::QuestionRef;
use crate::core::update;
use crate::core::vcs::Availability;

use super::app::{App, HitAction, Hitbox, UiAction};
use super::card::{sanitize_paste_text, sanitize_terminal_text, truncate_display};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Modal {
    RunnerUnavailable {
        task_id: String,
        code: String,
        message: String,
        runner: crate::core::sync::NodeRole,
        other: crate::core::sync::NodeRole,
    },
    NewTask {
        target_status: Option<String>,
    },
    EditTask {
        task_id: String,
    },
    MoveTask {
        task_id: String,
    },
    DeleteConfirm {
        task_id: String,
    },
    RevertConfirm {
        task_id: String,
    },
    BulkConfirm {
        action: BulkAction,
        task_ids: Vec<String>,
    },
    KillSessionConfirm {
        session_id: String,
    },
    StopTaskConfirm {
        task_id: String,
    },
    /// Cancel, merge or discard one subagent from its parent's detail.
    SubagentConfirm {
        task_id: String,
        action: SubagentAction,
    },
    ContinueTask {
        task_id: String,
    },
    ContinuePublishedConfirm {
        task_id: String,
        node: String,
    },
    RestoreConfirm {
        task_id: String,
    },
    QuitConfirm {
        remaining: u64,
        total: u64,
    },
    AddMessage {
        task_id: String,
    },
    ReviewFileComment {
        task_id: String,
        path: String,
    },
    AnswerQuestion {
        task_id: String,
        questions: Vec<QuestionChoice>,
    },
    Settings,
    /// Machine-wide settings (`<store>/config.yaml`), edited from the
    /// projects list where no board context exists.
    GlobalSettings,
    NewProject,
    RenameProject {
        id: String,
    },
    SetProjectPath {
        id: String,
    },
    DeleteProject {
        id: String,
        name: String,
        task_count: u32,
    },
    PurgeTrashedConfirm {
        entry: String,
        name: String,
    },
    EmptyTrashConfirm {
        count: usize,
    },
}

/// What the parent detail's subagent hotkeys do (`x`/`m`/`d`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubagentAction {
    Cancel,
    Merge,
    Discard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BulkAction {
    ArchiveAllDone,
    MarkReviewDone,
}

/// Kinds offered by the Add-message dialog, indexed by `kind_selected`.
pub const MESSAGE_KIND_OPTIONS: [&str; 2] = ["context", "suggestion"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectOption {
    pub label: String,
    pub value: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestionChoice {
    pub message_id: String,
    pub body: String,
    pub variants: Vec<String>,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogField {
    Title,
    Description,
    /// Project Settings → Prompt: `.kanban/instructions/subagent.md`.
    SubagentInstructions,
    AgentSettings,
    DesignerAgentSettings,
    ReviewerAgentSettings,
    ArbiterAgentSettings,
    TaskOptions,
    Backend,
    Model,
    Effort,
    Agent,
    AgentRole,
    SubagentModel,
    ChainTo,
    /// Task form: read-only view of what the task runs after (`chained_to`
    /// plus the orchestrator's `depends_on`) with a button clearing both.
    Links,
    PlannedLaunch,
    LaunchTime,
    Permission,
    Silence,
    UseOrchestrator,
    UsePromptmax,
    UseDesigner,
    UseReviewer,
    TargetStatus,
    MessageKind,
    Question,
    Variant,
    Answer,
    Theme,
    FollowHyprlandTheme,
    TaskSort,
    /// Open a task's detail on its Diff tab when it has changes.
    DetailTabDiff,
    Runner,
    HideKanbanMessages,
    EscapeToProjects,
    ArchiveRetentionDays,
    /// Global Settings Common: `decision_stale_days`. `0` disables the warning.
    DecisionStaleDays,
    ProjectSort,
    UpdateCheckOnOpen,
    ProjectVisibility,
    /// Project Settings → Decisions: the browsable rule list.
    DecisionList,
    /// Project Settings → Decisions: multi-select tag filter (match any).
    DecisionTags,
    /// Project Settings → Decisions: the record editor popup fields. They
    /// are only active while a `SubPopup::Decision` is open; the staged
    /// textareas live in the popup, not in the parent form.
    DecisionTitle,
    /// Short description (one line).
    DecisionSummary,
    /// Long description (multiline markdown body).
    DecisionBody,
    /// Why the rule exists (multiline).
    DecisionReason,
    /// Comma-separated tag list.
    DecisionTagList,
    /// Draft / Active / Superseded, cycled with Space or the arrows.
    DecisionStatus,
    /// Decision editor popup: the Delete button between Save and Cancel.
    /// Only present for an existing record; Enter opens the same
    /// confirmation as Ctrl+D.
    DecisionDelete,
    /// Global Settings Limits page: which providers the limits row shows.
    LimitsVisibility,
    BackendOrder,
    /// Global Settings Sync page: one panel of live buttons and switches.
    SyncPanel,
    QueueEnabled,
    MaxRunningTotal,
    MaxRunningDesigner,
    MaxRunningReviewer,
    MaxRunningExecutor,
    MaxRunningPerBackend,
    MaxRunningPerBackendModel,
    AutoRestartEnabled,
    AutoRestartDelays,
    DesignerEnabled,
    DesignerBackend,
    DesignerModel,
    DesignerEffort,
    DesignerAgent,
    PromptmaxEnabled,
    PromptmaxMega,
    PromptmaxAgentSettings,
    PromptmaxBackend,
    PromptmaxModel,
    PromptmaxEffort,
    PromptmaxAgent,
    ReviewerEnabled,
    ReviewerBackend,
    ReviewerModel,
    ReviewerEffort,
    ReviewerAgent,
    ReviewerOnChanges,
    ReviewerMaxRounds,
    ArbiterBackend,
    ArbiterModel,
    ArbiterEffort,
    ArbiterAgent,
    /// Global Settings Auto page: the machine-wide auto-mode switch.
    AutoModeEnabled,
    /// Auto mode: an arbiter agent answers questions (off: agents decide).
    AutoModeArbiter,
    AutoModeArbiterTimeout,
    AutoModeMaxResolverRuns,
    SubInvestigation,
    SubImplementation,
    SubFix,
    SubReview,
    ExecutorMiddle1,
    ExecutorMiddle2,
    ExecutorMiddle3,
    ExecutorCheap1,
    ExecutorCheap2,
    ExecutorCheap3,
    ExecutorWeekThreshold,
    ExecutorFiveHourThreshold,
    IsolationStatus,
    InheritAgent,
    InheritLimits,
    InheritCommon,
    InheritTaskSort,
    InheritDetailTab,
    InheritPlacement,
    InheritDesigner,
    InheritReviewer,
    InheritExecutor,
    InheritSubagents,
    SpawnMaxDepth,
    SpawnMaxChildren,
    SubagentMaxParallel,
    Confirm,
    Cancel,
    PurgeData,
}

const TASK_FORM_FIELDS: [DialogField; 8] = [
    DialogField::Title,
    DialogField::Description,
    DialogField::AgentSettings,
    DialogField::Permission,
    DialogField::ChainTo,
    DialogField::TaskOptions,
    DialogField::Runner,
    DialogField::Links,
];

/// The `Options` subpopup of the task form: per-task orchestration opt-ins
/// and the planned launch, grouped off the parent form like the agent
/// settings popup.
const TASK_OPTIONS_FIELDS: [DialogField; 9] = [
    DialogField::Silence,
    DialogField::UseOrchestrator,
    DialogField::UsePromptmax,
    DialogField::UseDesigner,
    DialogField::UseReviewer,
    DialogField::PlannedLaunch,
    DialogField::LaunchTime,
    DialogField::Confirm,
    DialogField::Cancel,
];

/// Which page of the project settings dialog is showing. One [`ModalState`]
/// holds every tab's field state, so switching tabs never loses an edit —
/// Save writes the whole dialog, not just the visible tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsTab {
    Common,
    Agents,
    /// Project Settings only: the project's decision rules, browsable and
    /// filtered by tag.
    Decisions,
    /// Common and subagent prompt instructions.
    Instructions,
    /// Global Settings only: backend order and visibility filters.
    Global,
    /// Global Settings only: this node, its peers and replication state.
    Sync,
    /// Global Settings only: machine-wide auto mode.
    Auto,
}

impl SettingsTab {
    pub const ALL: [SettingsTab; 4] = [
        SettingsTab::Common,
        SettingsTab::Agents,
        SettingsTab::Decisions,
        SettingsTab::Instructions,
    ];

    /// The Global Settings strip: project controls plus global filters,
    /// prompts and sync.
    pub const GLOBAL: [SettingsTab; 6] = [
        SettingsTab::Common,
        SettingsTab::Agents,
        SettingsTab::Auto,
        SettingsTab::Instructions,
        SettingsTab::Global,
        SettingsTab::Sync,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SettingsTab::Common => "Common",
            SettingsTab::Agents => "Agents",
            SettingsTab::Decisions => "Decisions",
            SettingsTab::Instructions => "Prompt",
            SettingsTab::Global => "Display",
            SettingsTab::Sync => "Sync",
            SettingsTab::Auto => "Auto",
        }
    }

    /// Degrades with dialog width (see `render_settings_form`).
    fn short_label(self) -> &'static str {
        match self {
            SettingsTab::Common => "Com",
            SettingsTab::Agents => "Agt",
            SettingsTab::Decisions => "Dec",
            SettingsTab::Instructions => "Prm",
            SettingsTab::Global => "Dsp",
            SettingsTab::Sync => "Syn",
            SettingsTab::Auto => "Aut",
        }
    }

    /// Arrow keys walk the dialog's own tabs and wrap around.
    pub fn next(self, tabs: &[SettingsTab]) -> Self {
        let index = tabs.iter().position(|tab| *tab == self).unwrap_or(0);
        tabs[(index + 1) % tabs.len()]
    }

    pub fn prev(self, tabs: &[SettingsTab]) -> Self {
        let index = tabs.iter().position(|tab| *tab == self).unwrap_or(0);
        let len = tabs.len();
        tabs[(index + len - 1) % len]
    }
}

/// One settings tab's field page, Save/Cancel inclusive: the buttons render
/// under every tab and save the whole dialog, not just the visible one. Each
/// inheritable group leads with its "Inherit from global" checkbox.
const SETTINGS_PAGE_COMMON_FIELDS: [DialogField; 24] = [
    DialogField::Title,
    DialogField::Theme,
    DialogField::FollowHyprlandTheme,
    DialogField::InheritTaskSort,
    DialogField::TaskSort,
    DialogField::InheritDetailTab,
    DialogField::DetailTabDiff,
    DialogField::InheritPlacement,
    DialogField::Runner,
    DialogField::InheritCommon,
    DialogField::HideKanbanMessages,
    DialogField::AutoRestartEnabled,
    DialogField::AutoRestartDelays,
    DialogField::InheritLimits,
    DialogField::QueueEnabled,
    DialogField::MaxRunningTotal,
    DialogField::MaxRunningDesigner,
    DialogField::MaxRunningReviewer,
    DialogField::MaxRunningExecutor,
    DialogField::MaxRunningPerBackend,
    DialogField::MaxRunningPerBackendModel,
    DialogField::IsolationStatus,
    DialogField::Confirm,
    DialogField::Cancel,
];

const SETTINGS_PAGE_AGENTS_FIELDS: &[DialogField] = &[
    DialogField::InheritAgent,
    DialogField::AgentSettings,
    DialogField::InheritDesigner,
    DialogField::DesignerEnabled,
    DialogField::DesignerAgentSettings,
    DialogField::PromptmaxEnabled,
    DialogField::PromptmaxMega,
    DialogField::PromptmaxAgentSettings,
    DialogField::InheritReviewer,
    DialogField::ReviewerEnabled,
    DialogField::ReviewerAgentSettings,
    DialogField::ReviewerOnChanges,
    DialogField::ReviewerMaxRounds,
    DialogField::InheritExecutor,
    DialogField::SubInvestigation,
    DialogField::SubImplementation,
    DialogField::SubFix,
    DialogField::SubReview,
    DialogField::ExecutorMiddle1,
    DialogField::ExecutorMiddle2,
    DialogField::ExecutorMiddle3,
    DialogField::ExecutorCheap1,
    DialogField::ExecutorCheap2,
    DialogField::ExecutorCheap3,
    DialogField::ExecutorWeekThreshold,
    DialogField::ExecutorFiveHourThreshold,
    DialogField::InheritSubagents,
    DialogField::SpawnMaxDepth,
    DialogField::SpawnMaxChildren,
    DialogField::SubagentMaxParallel,
    DialogField::Confirm,
    DialogField::Cancel,
];
const GLOBAL_SETTINGS_PAGE_AGENTS_FIELDS: &[DialogField] = &[
    DialogField::AgentSettings,
    DialogField::DesignerEnabled,
    DialogField::DesignerAgentSettings,
    DialogField::PromptmaxEnabled,
    DialogField::PromptmaxMega,
    DialogField::PromptmaxAgentSettings,
    DialogField::ReviewerEnabled,
    DialogField::ReviewerAgentSettings,
    DialogField::ReviewerOnChanges,
    DialogField::ReviewerMaxRounds,
    DialogField::SubInvestigation,
    DialogField::SubImplementation,
    DialogField::SubFix,
    DialogField::SubReview,
    DialogField::ExecutorMiddle1,
    DialogField::ExecutorMiddle2,
    DialogField::ExecutorMiddle3,
    DialogField::ExecutorCheap1,
    DialogField::ExecutorCheap2,
    DialogField::ExecutorCheap3,
    DialogField::ExecutorWeekThreshold,
    DialogField::ExecutorFiveHourThreshold,
    DialogField::SpawnMaxDepth,
    DialogField::SpawnMaxChildren,
    DialogField::SubagentMaxParallel,
    DialogField::Confirm,
    DialogField::Cancel,
];

/// The project's decision rules: the browsable list, then the tag filter.
/// Enter on the list opens the record editor popup over the page.
const SETTINGS_PAGE_DECISIONS_FIELDS: [DialogField; 4] = [
    DialogField::DecisionList,
    DialogField::DecisionTags,
    DialogField::Confirm,
    DialogField::Cancel,
];

/// The Decision record editor popup for an existing record: the record's
/// fields, then the Save / Delete / Cancel row. Save writes through
/// [`crate::core::decision`] from `App::save_decision_popup`; Cancel drops
/// the staged edits; Delete opens the Ctrl+D confirmation.
const DECISION_POPUP_FIELDS: [DialogField; 9] = [
    DialogField::DecisionTitle,
    DialogField::DecisionSummary,
    DialogField::DecisionBody,
    DialogField::DecisionReason,
    DialogField::DecisionTagList,
    DialogField::DecisionStatus,
    DialogField::Confirm,
    DialogField::DecisionDelete,
    DialogField::Cancel,
];

/// The same popup for a new record: nothing to delete yet, so no Delete.
const DECISION_POPUP_FIELDS_NEW: [DialogField; 8] = [
    DialogField::DecisionTitle,
    DialogField::DecisionSummary,
    DialogField::DecisionBody,
    DialogField::DecisionReason,
    DialogField::DecisionTagList,
    DialogField::DecisionStatus,
    DialogField::Confirm,
    DialogField::Cancel,
];

/// What the Decision editor popup currently holds, handed to the store on
/// save. `snapshot` is `None` for a new record; otherwise it is the record
/// as it was loaded into the form, so the store can refuse a save over a
/// version that changed since the popup opened.
pub(crate) struct DecisionEdits {
    pub snapshot: Option<Decision>,
    pub title: String,
    pub summary: String,
    pub body: String,
    pub reason: String,
    pub tags: Vec<String>,
    pub status: DecisionStatus,
}

/// The project's free-form agent instructions. The form reuses the
/// `Description` textarea, which project settings has no other use for.
const SETTINGS_PAGE_INSTRUCTIONS_FIELDS: [DialogField; 4] = [
    DialogField::Description,
    DialogField::SubagentInstructions,
    DialogField::Confirm,
    DialogField::Cancel,
];

/// The Global Settings Common page: the machine-only settings first, then
/// the global half of every inheritable group on that tab. The other tabs
/// are the project pages minus their inherit checkbox.
const GLOBAL_SETTINGS_PAGE_COMMON_FIELDS: [DialogField; 21] = [
    DialogField::Theme,
    DialogField::FollowHyprlandTheme,
    DialogField::EscapeToProjects,
    DialogField::ArchiveRetentionDays,
    DialogField::DecisionStaleDays,
    DialogField::UpdateCheckOnOpen,
    DialogField::TaskSort,
    DialogField::DetailTabDiff,
    DialogField::Runner,
    DialogField::HideKanbanMessages,
    DialogField::AutoRestartEnabled,
    DialogField::AutoRestartDelays,
    DialogField::QueueEnabled,
    DialogField::MaxRunningTotal,
    DialogField::MaxRunningDesigner,
    DialogField::MaxRunningReviewer,
    DialogField::MaxRunningExecutor,
    DialogField::MaxRunningPerBackend,
    DialogField::MaxRunningPerBackendModel,
    DialogField::Confirm,
    DialogField::Cancel,
];

const GLOBAL_SETTINGS_PAGE_GLOBAL_FIELDS: [DialogField; 6] = [
    DialogField::BackendOrder,
    DialogField::ProjectSort,
    DialogField::ProjectVisibility,
    DialogField::LimitsVisibility,
    DialogField::Confirm,
    DialogField::Cancel,
];

const GLOBAL_SETTINGS_PAGE_PROMPT_FIELDS: [DialogField; 4] = [
    DialogField::Description,
    DialogField::SubagentInstructions,
    DialogField::Confirm,
    DialogField::Cancel,
];

/// The Global Settings Auto page: machine-wide auto mode.
const GLOBAL_SETTINGS_PAGE_AUTO_FIELDS: [DialogField; 7] = [
    DialogField::AutoModeEnabled,
    DialogField::AutoModeArbiter,
    DialogField::ArbiterAgentSettings,
    DialogField::AutoModeArbiterTimeout,
    DialogField::AutoModeMaxResolverRuns,
    DialogField::Confirm,
    DialogField::Cancel,
];

/// The Global Settings Sync page. Its changes apply at once; Save and
/// Cancel still close the dialog as on every other tab.
const GLOBAL_SETTINGS_PAGE_SYNC_FIELDS: [DialogField; 3] = [
    DialogField::SyncPanel,
    DialogField::Confirm,
    DialogField::Cancel,
];

/// The whole field page of one settings tab, buttons included. Project
/// settings never show the Backends or Projects tab; they fall back to Common.
/// Global Settings never shows Instructions; it falls back to Common too.
pub(crate) fn settings_page_fields(tab: SettingsTab) -> &'static [DialogField] {
    match tab {
        SettingsTab::Common | SettingsTab::Global | SettingsTab::Sync | SettingsTab::Auto => {
            &SETTINGS_PAGE_COMMON_FIELDS
        }
        SettingsTab::Agents => SETTINGS_PAGE_AGENTS_FIELDS,
        SettingsTab::Decisions => &SETTINGS_PAGE_DECISIONS_FIELDS,
        SettingsTab::Instructions => &SETTINGS_PAGE_INSTRUCTIONS_FIELDS,
    }
}

/// The Global Settings page of one tab, buttons included.
pub(crate) fn global_settings_page_fields(tab: SettingsTab) -> &'static [DialogField] {
    match tab {
        SettingsTab::Instructions => &GLOBAL_SETTINGS_PAGE_PROMPT_FIELDS,
        SettingsTab::Global => &GLOBAL_SETTINGS_PAGE_GLOBAL_FIELDS,
        SettingsTab::Common => &GLOBAL_SETTINGS_PAGE_COMMON_FIELDS,
        // Global Settings never shows the project's decision rules; the
        // tab is unreachable there and falls back to Common.
        SettingsTab::Decisions => &GLOBAL_SETTINGS_PAGE_COMMON_FIELDS,
        SettingsTab::Agents => GLOBAL_SETTINGS_PAGE_AGENTS_FIELDS,
        SettingsTab::Sync => &GLOBAL_SETTINGS_PAGE_SYNC_FIELDS,
        SettingsTab::Auto => &GLOBAL_SETTINGS_PAGE_AUTO_FIELDS,
    }
}

/// The tab a settings field lives on — the inverse of
/// [`settings_page_fields`] / [`global_settings_page_fields`].
/// A validation error focuses its own tab through this map.
pub(crate) fn tab_for_field(field: DialogField) -> Option<SettingsTab> {
    match field {
        DialogField::Title
        | DialogField::Theme
        | DialogField::FollowHyprlandTheme
        | DialogField::TaskSort
        | DialogField::Runner
        | DialogField::InheritPlacement
        | DialogField::HideKanbanMessages
        | DialogField::DetailTabDiff
        | DialogField::QueueEnabled
        | DialogField::MaxRunningTotal
        | DialogField::MaxRunningDesigner
        | DialogField::MaxRunningReviewer
        | DialogField::MaxRunningExecutor
        | DialogField::MaxRunningPerBackend
        | DialogField::MaxRunningPerBackendModel
        | DialogField::AutoRestartEnabled
        | DialogField::AutoRestartDelays
        | DialogField::IsolationStatus
        | DialogField::InheritLimits
        | DialogField::InheritCommon
        | DialogField::InheritTaskSort
        | DialogField::InheritDetailTab
        | DialogField::EscapeToProjects
        | DialogField::ArchiveRetentionDays
        | DialogField::DecisionStaleDays
        | DialogField::UpdateCheckOnOpen => Some(SettingsTab::Common),
        DialogField::InheritAgent
        | DialogField::AgentSettings
        | DialogField::AgentRole
        | DialogField::SubagentModel
        | DialogField::InheritDesigner
        | DialogField::DesignerEnabled
        | DialogField::PromptmaxEnabled
        | DialogField::PromptmaxMega
        | DialogField::DesignerAgentSettings
        | DialogField::PromptmaxAgentSettings => Some(SettingsTab::Agents),
        DialogField::InheritReviewer
        | DialogField::ReviewerEnabled
        | DialogField::ReviewerAgentSettings
        | DialogField::ReviewerOnChanges
        | DialogField::ReviewerMaxRounds => Some(SettingsTab::Agents),
        DialogField::InheritSubagents
        | DialogField::SpawnMaxDepth
        | DialogField::SpawnMaxChildren
        | DialogField::SubagentMaxParallel
        | DialogField::InheritExecutor
        | DialogField::SubInvestigation
        | DialogField::SubImplementation
        | DialogField::SubFix
        | DialogField::SubReview
        | DialogField::ExecutorMiddle1
        | DialogField::ExecutorMiddle2
        | DialogField::ExecutorMiddle3
        | DialogField::ExecutorCheap1
        | DialogField::ExecutorCheap2
        | DialogField::ExecutorCheap3
        | DialogField::ExecutorWeekThreshold
        | DialogField::ExecutorFiveHourThreshold => Some(SettingsTab::Agents),
        DialogField::DecisionList | DialogField::DecisionTags => Some(SettingsTab::Decisions),
        DialogField::Description | DialogField::SubagentInstructions => {
            Some(SettingsTab::Instructions)
        }
        DialogField::BackendOrder
        | DialogField::ProjectSort
        | DialogField::ProjectVisibility
        | DialogField::LimitsVisibility => Some(SettingsTab::Global),
        DialogField::SyncPanel => Some(SettingsTab::Sync),
        DialogField::AutoModeEnabled
        | DialogField::AutoModeArbiter
        | DialogField::ArbiterAgentSettings
        | DialogField::AutoModeArbiterTimeout
        | DialogField::AutoModeMaxResolverRuns => Some(SettingsTab::Auto),
        _ => None,
    }
}

/// The group an "Inherit from global" checkbox switches.
pub(crate) fn inherit_checkbox_group(field: DialogField) -> Option<InheritGroup> {
    match field {
        DialogField::InheritAgent => Some(InheritGroup::Agent),
        DialogField::InheritLimits => Some(InheritGroup::Limits),
        DialogField::InheritCommon => Some(InheritGroup::Common),
        DialogField::InheritTaskSort => Some(InheritGroup::TaskSort),
        DialogField::InheritDetailTab => Some(InheritGroup::DetailTab),
        DialogField::InheritPlacement => Some(InheritGroup::Placement),
        DialogField::InheritDesigner => Some(InheritGroup::Designer),
        DialogField::InheritReviewer => Some(InheritGroup::Reviewer),
        DialogField::InheritExecutor => Some(InheritGroup::Executor),
        DialogField::InheritSubagents => Some(InheritGroup::Subagents),
        _ => None,
    }
}

/// The inheritable group a settings field edits, `None` for project-only
/// fields (name, theme, isolation) and the checkboxes themselves.
pub(crate) fn field_group(field: DialogField) -> Option<InheritGroup> {
    match field {
        DialogField::SpawnMaxDepth
        | DialogField::SpawnMaxChildren
        | DialogField::SubagentMaxParallel => Some(InheritGroup::Subagents),
        DialogField::AgentSettings
        | DialogField::AgentRole
        | DialogField::SubagentModel
        | DialogField::Backend
        | DialogField::Model
        | DialogField::Effort
        | DialogField::Agent => Some(InheritGroup::Agent),
        DialogField::QueueEnabled
        | DialogField::MaxRunningTotal
        | DialogField::MaxRunningDesigner
        | DialogField::MaxRunningReviewer
        | DialogField::MaxRunningExecutor
        | DialogField::MaxRunningPerBackend
        | DialogField::MaxRunningPerBackendModel => Some(InheritGroup::Limits),
        DialogField::HideKanbanMessages
        | DialogField::AutoRestartEnabled
        | DialogField::AutoRestartDelays => Some(InheritGroup::Common),
        DialogField::TaskSort => Some(InheritGroup::TaskSort),
        DialogField::DetailTabDiff => Some(InheritGroup::DetailTab),
        DialogField::Runner => Some(InheritGroup::Placement),
        DialogField::DesignerEnabled
        | DialogField::PromptmaxEnabled
        | DialogField::PromptmaxMega
        | DialogField::DesignerAgentSettings
        | DialogField::PromptmaxAgentSettings
        | DialogField::DesignerBackend
        | DialogField::PromptmaxBackend
        | DialogField::DesignerModel
        | DialogField::PromptmaxModel
        | DialogField::DesignerEffort
        | DialogField::PromptmaxEffort
        | DialogField::DesignerAgent
        | DialogField::PromptmaxAgent => Some(InheritGroup::Designer),
        DialogField::ReviewerEnabled
        | DialogField::ReviewerAgentSettings
        | DialogField::ReviewerBackend
        | DialogField::ReviewerModel
        | DialogField::ReviewerEffort
        | DialogField::ReviewerAgent
        | DialogField::ReviewerOnChanges
        | DialogField::ReviewerMaxRounds => Some(InheritGroup::Reviewer),
        DialogField::SubInvestigation
        | DialogField::SubImplementation
        | DialogField::SubFix
        | DialogField::SubReview
        | DialogField::ExecutorMiddle1
        | DialogField::ExecutorMiddle2
        | DialogField::ExecutorMiddle3
        | DialogField::ExecutorCheap1
        | DialogField::ExecutorCheap2
        | DialogField::ExecutorCheap3
        | DialogField::ExecutorWeekThreshold
        | DialogField::ExecutorFiveHourThreshold => Some(InheritGroup::Executor),
        _ => None,
    }
}

const PRIMARY_AGENT_FIELDS: [DialogField; 7] = [
    DialogField::Backend,
    DialogField::Model,
    DialogField::Effort,
    DialogField::AgentRole,
    DialogField::SubagentModel,
    DialogField::Confirm,
    DialogField::Cancel,
];

const DESIGNER_AGENT_FIELDS: [DialogField; 5] = [
    DialogField::DesignerBackend,
    DialogField::DesignerModel,
    DialogField::DesignerEffort,
    DialogField::Confirm,
    DialogField::Cancel,
];

const PROMPTMAX_AGENT_FIELDS: [DialogField; 5] = [
    DialogField::PromptmaxBackend,
    DialogField::PromptmaxModel,
    DialogField::PromptmaxEffort,
    DialogField::Confirm,
    DialogField::Cancel,
];

const REVIEWER_AGENT_FIELDS: [DialogField; 5] = [
    DialogField::ReviewerBackend,
    DialogField::ReviewerModel,
    DialogField::ReviewerEffort,
    DialogField::Confirm,
    DialogField::Cancel,
];

const ARBITER_AGENT_FIELDS: [DialogField; 5] = [
    DialogField::ArbiterBackend,
    DialogField::ArbiterModel,
    DialogField::ArbiterEffort,
    DialogField::Confirm,
    DialogField::Cancel,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModalButton {
    Save,
    Cancel,
    Yes,
    No,
    /// Decision editor only: opens the delete confirmation.
    Delete,
}

/// Which backend/model/effort/agent selector group a settings or task field
/// belongs to. The task form and the settings default-agent fields share
/// [`AgentSlot::Primary`]; designer and reviewer bots have their own catalogs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentSlot {
    Primary,
    Designer,
    /// The promptmaxer; its model list also offers `same` (the task's own).
    Promptmax,
    Reviewer,
    /// Global Settings only: the auto-mode arbiter.
    Arbiter,
}

/// Compact one-line-per-entry map editors live in these textareas:
/// `backend: N` for per-backend caps and `backend/model: N` for the model
/// cap (`claude/opus: 1`, `opencode/openai/gpt-5.5: 2`). A bare model id is
/// never stored — save prefixes the selected default backend when the user
/// omits it, so the census key always matches.
#[derive(Clone)]
pub(crate) struct AgentPicker {
    backend: TextArea<'static>,
    model: TextArea<'static>,
    effort: TextArea<'static>,
    agent: TextArea<'static>,
    role: TextArea<'static>,
    subagent_model: TextArea<'static>,
    backend_options: Vec<SelectOption>,
    model_options: Vec<SelectOption>,
    effort_options: Vec<SelectOption>,
    agent_options: Vec<SelectOption>,
    pub(crate) backend_selected: usize,
    pub(crate) model_selected: usize,
    pub(crate) effort_selected: usize,
    pub(crate) agent_selected: usize,
    backend_filter: String,
    model_filter: String,
}

struct AgentPopupState {
    slot: AgentSlot,
    settings_fields: bool,
    parent_field_index: usize,
    parent_form_scroll: usize,
    parent_editing: bool,
    field_index: usize,
    form_scroll: usize,
    original: AgentPicker,
}

/// Opening snapshot of the `Options` subpopup; Cancel restores exactly this.
struct OptionsSnapshot {
    silence: bool,
    use_orchestrator: bool,
    use_promptmax: bool,
    use_designer: bool,
    use_reviewer: bool,
    planned_launch: bool,
    launch_time: TextArea<'static>,
}

struct OptionsPopupState {
    parent_field_index: usize,
    parent_form_scroll: usize,
    parent_editing: bool,
    field_index: usize,
    form_scroll: usize,
    original: OptionsSnapshot,
}

/// Staged edits of one decision record. While the popup is open it owns
/// focus, scrolling and hitboxes; the Decisions tab stays staged underneath.
/// `decision` is `Some` while editing an existing record (its `created_at`
/// survives the save) and `None` for a blank one.
struct DecisionPopupState {
    parent_field_index: usize,
    parent_form_scroll: usize,
    parent_editing: bool,
    field_index: usize,
    form_scroll: usize,
    decision: Option<Decision>,
    title: TextArea<'static>,
    summary: TextArea<'static>,
    body: TextArea<'static>,
    reason: TextArea<'static>,
    tags: TextArea<'static>,
    status: DecisionStatus,
}

impl DecisionPopupState {
    /// The field ladder: an existing record also offers Delete.
    fn fields(&self) -> &'static [DialogField] {
        if self.decision.is_some() {
            &DECISION_POPUP_FIELDS
        } else {
            &DECISION_POPUP_FIELDS_NEW
        }
    }

    /// The caret-bearing textarea behind a popup field, if it is one.
    fn textarea_mut(&mut self, field: DialogField) -> Option<&mut TextArea<'static>> {
        Some(match field {
            DialogField::DecisionTitle => &mut self.title,
            DialogField::DecisionSummary => &mut self.summary,
            DialogField::DecisionBody => &mut self.body,
            DialogField::DecisionReason => &mut self.reason,
            DialogField::DecisionTagList => &mut self.tags,
            _ => return None,
        })
    }

    /// Keys into one popup field. Nothing here touches the parent form;
    /// `App::save_decision_popup` writes the staged record to the store.
    fn input(&mut self, field: DialogField, key: ratatui::crossterm::event::KeyEvent) {
        use ratatui::crossterm::event::KeyCode;
        match field {
            DialogField::DecisionTitle
            | DialogField::DecisionSummary
            | DialogField::DecisionTagList => {
                if let Some(textarea) = self.textarea_mut(field) {
                    input_single_line(textarea, key);
                }
            }
            DialogField::DecisionBody => {
                if !super::app::apply_word_edit(&mut self.body, key) {
                    super::app::input_multiline(&mut self.body, key);
                }
            }
            DialogField::DecisionReason => {
                if !super::app::apply_word_edit(&mut self.reason, key) {
                    super::app::input_multiline(&mut self.reason, key);
                }
            }
            DialogField::DecisionStatus => {
                if matches!(
                    key.code,
                    KeyCode::Char(' ') | KeyCode::Left | KeyCode::Right
                ) {
                    self.status = if key.code == KeyCode::Left {
                        self.status.cycle().cycle()
                    } else {
                        self.status.cycle()
                    };
                }
            }
            _ => {}
        }
    }
}

/// The task form's nested popups. While one is open it owns focus, scrolling
/// and hitboxes; the parent form stays staged underneath.
enum SubPopup {
    Agent(Box<AgentPopupState>),
    Options(Box<OptionsPopupState>),
    Decision(Box<DecisionPopupState>),
}

impl SubPopup {
    fn field_index(&self) -> usize {
        match self {
            SubPopup::Agent(popup) => popup.field_index,
            SubPopup::Options(popup) => popup.field_index,
            SubPopup::Decision(popup) => popup.field_index,
        }
    }

    fn set_field_index(&mut self, index: usize) {
        match self {
            SubPopup::Agent(popup) => popup.field_index = index,
            SubPopup::Options(popup) => popup.field_index = index,
            SubPopup::Decision(popup) => popup.field_index = index,
        }
    }

    fn set_form_scroll(&mut self, scroll: usize) {
        match self {
            SubPopup::Agent(popup) => popup.form_scroll = scroll,
            SubPopup::Options(popup) => popup.form_scroll = scroll,
            SubPopup::Decision(popup) => popup.form_scroll = scroll,
        }
    }

    fn fields(&self) -> &'static [DialogField] {
        match self {
            SubPopup::Agent(popup) => agent_popup_fields(popup.slot, popup.settings_fields),
            SubPopup::Options(_) => &TASK_OPTIONS_FIELDS,
            SubPopup::Decision(popup) => popup.fields(),
        }
    }

    /// The staged textarea behind a popup text field, if it has one.
    fn textarea_mut(&mut self, field: DialogField) -> Option<&mut TextArea<'static>> {
        match self {
            SubPopup::Decision(popup) => popup.textarea_mut(field),
            SubPopup::Agent(_) | SubPopup::Options(_) => None,
        }
    }

    fn parent_view(&self) -> (usize, usize, bool) {
        match self {
            SubPopup::Agent(popup) => (
                popup.parent_field_index,
                popup.parent_form_scroll,
                popup.parent_editing,
            ),
            SubPopup::Options(popup) => (
                popup.parent_field_index,
                popup.parent_form_scroll,
                popup.parent_editing,
            ),
            SubPopup::Decision(popup) => (
                popup.parent_field_index,
                popup.parent_form_scroll,
                popup.parent_editing,
            ),
        }
    }
}

impl AgentPicker {
    fn new() -> Self {
        Self {
            backend: one_line(""),
            model: one_line(""),
            effort: one_line(""),
            agent: one_line(""),
            role: one_line("executor"),
            subagent_model: one_line("same"),
            backend_options: Vec::new(),
            model_options: Vec::new(),
            effort_options: Vec::new(),
            agent_options: Vec::new(),
            backend_selected: 0,
            model_selected: 0,
            effort_selected: 0,
            agent_selected: 0,
            backend_filter: String::new(),
            model_filter: String::new(),
        }
    }
}

/// One row of a Global Settings checklist: a project on the Projects tab,
/// a provider on the Limits tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectVisibility {
    pub id: String,
    pub label: String,
    pub visible: bool,
}

/// One row of the Decisions tab tag checklist: a ticked tag is in the
/// filter, and a decision matching any ticked tag stays visible.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionTag {
    pub tag: String,
    pub selected: bool,
}

pub struct ModalState {
    pub settings_tab: SettingsTab,
    pub modal: Modal,
    pub field_index: usize,
    /// Block navigation (task and settings forms): `false` while the arrows
    /// pick a block, `true` once Enter stepped inside the focused one. Tab
    /// keeps it, so Tab/Shift+Tab hop straight into the next block's inside.
    /// Blocks with nothing inside (buttons, launchers) ignore it.
    pub editing: bool,
    pub title: Box<TextArea<'static>>,
    pub description: Box<TextArea<'static>>,
    /// Project Settings only: `.kanban/instructions/subagent.md`. Boxed:
    /// every dialog carries the form, and its frames are already large.
    pub subagent_instructions: Box<TextArea<'static>>,
    pub backend: Box<TextArea<'static>>,
    pub model: Box<TextArea<'static>>,
    pub effort: Box<TextArea<'static>>,
    pub agent: Box<TextArea<'static>>,
    pub role: Box<TextArea<'static>>,
    pub subagent_model: Box<TextArea<'static>>,
    pub chain_to: Box<TextArea<'static>>,
    /// The orchestrator's `depends_on` edges as loaded; only the Links
    /// button changes them, and `depends_on_cleared` tells Save to write.
    pub depends_on: Vec<String>,
    pub depends_on_cleared: bool,
    pub planned_launch: bool,
    pub launch_time: Box<TextArea<'static>>,
    pub target_status: Box<TextArea<'static>>,
    pub answer: Box<TextArea<'static>>,
    pub theme: Box<TextArea<'static>>,
    pub task_sort: Box<TextArea<'static>>,
    pub runner: Option<Runner>,
    pub interactive: bool,
    pub permission: Option<String>,
    pub permission_choices: Vec<Option<String>>,
    pub permission_default: Option<String>,
    pub silence: bool,
    pub spawn_max_depth: Box<TextArea<'static>>,
    pub spawn_max_children: Box<TextArea<'static>>,
    pub subagent_max_parallel: Box<TextArea<'static>>,
    pub use_orchestrator: bool,
    pub use_promptmax: bool,
    pub use_designer: bool,
    pub use_reviewer: bool,
    pub escape_to_projects: bool,
    pub update_check_on_open: bool,
    /// Why the last deliberate "Check now" failed, shown on the Updates row.
    pub update_check_error: Option<String>,
    /// Package-manager upgrade command for a package-managed install. `Some`
    /// replaces the "Update now" button with the guidance text, `None` means
    /// self-update may replace the binary.
    pub update_upgrade_command: Option<String>,
    pub archive_retention_days: Box<TextArea<'static>>,
    pub decision_stale_days: Box<TextArea<'static>>,
    pub project_sort: Box<TextArea<'static>>,
    pub form_scroll: usize,
    pub error: Option<String>,
    /// Typed filters for the selectors that can hold long lists. Keyed by the
    /// field so the same plumbing covers any selector we later opt in.
    pub backend_filter: String,
    pub model_filter: String,
    pub chain_filter: String,
    /// Selector whose filter matched nothing when Enter was pressed. The
    /// section renders in the error colour until anything is picked or the
    /// filter changes.
    pub filter_error: Option<DialogField>,
    pub discard_confirm: bool,
    pub decision_delete_confirm: bool,
    pub confirm_yes_selected: bool,
    initial_values: Option<String>,
    pub backend_options: Vec<SelectOption>,
    pub backend_selected: usize,
    pub model_options: Vec<SelectOption>,
    pub model_selected: usize,
    pub effort_options: Vec<SelectOption>,
    pub effort_selected: usize,
    pub agent_options: Vec<SelectOption>,
    pub agent_selected: usize,
    pub chain_options: Vec<SelectOption>,
    pub chain_selected: usize,
    pub status_options: Vec<SelectOption>,
    pub status_selected: usize,
    pub kind_selected: usize,
    pub question_selected: usize,
    pub variant_selected: Option<usize>,
    pub theme_options: Vec<SelectOption>,
    pub theme_selected: usize,
    pub task_sort_options: Vec<SelectOption>,
    pub task_sort_selected: usize,
    pub follow_hyprland_theme: bool,
    pub hide_kanban_messages: bool,
    pub detail_tab_diff: bool,
    pub project_sort_options: Vec<SelectOption>,
    pub project_sort_selected: usize,
    /// Global Settings Projects tab: every registered project with whether
    /// the projects list shows it, and the row the cursor sits on.
    pub project_visibility: Vec<ProjectVisibility>,
    pub project_visibility_selected: usize,
    /// Project Settings → Decisions: every decision loaded at open in
    /// numeric-id order; the visible rules are [`ModalState::filtered_decision_rows`].
    /// The list always draws a leading "New decision" row in front of them.
    pub decisions: Vec<Decision>,
    /// Cursor into the visual Decisions list: `0` is "New decision", and
    /// `1..` indexes [`ModalState::filtered_decision_rows`].
    pub decision_selected: usize,
    /// The tag checklist of the Decisions tab, one row per known tag.
    pub decision_tags: Vec<DecisionTag>,
    pub decision_tags_selected: usize,
    /// Global `decision_stale_days` captured at open; `0` disables red
    /// dates. (The identically-named textarea field is the Global Settings
    /// input for the same threshold.)
    pub decision_stale_threshold: u32,
    /// Global Settings Limits tab: every provider with whether the limits
    /// row shows it, and the row the cursor sits on.
    pub limits_visibility: Vec<ProjectVisibility>,
    pub limits_visibility_selected: usize,
    /// Global Settings Backends tab: every backend in picker order.
    pub backend_order: Vec<String>,
    pub backend_order_selected: usize,
    /// Global Settings Backends tab: backends the pickers leave out.
    pub hidden_backends: Vec<String>,
    /// Settings form: every configured backend, hidden ones included, so
    /// cap-map validation still accepts a backend its picker leaves out.
    pub configured_backends: Vec<String>,
    /// Global Settings Sync tab; loaded the first time the tab shows.
    pub sync: Box<super::sync_tab::SyncTab>,
    pub purge_data: bool,
    pub queue_enabled: bool,
    pub max_running_total: Box<TextArea<'static>>,
    pub max_running_designer: Box<TextArea<'static>>,
    pub max_running_reviewer: Box<TextArea<'static>>,
    pub max_running_executor: Box<TextArea<'static>>,
    pub max_running_per_backend: Box<TextArea<'static>>,
    pub max_running_per_backend_model: Box<TextArea<'static>>,
    pub auto_restart_enabled: bool,
    pub auto_restart_delays: Box<TextArea<'static>>,
    pub designer_enabled: bool,
    pub promptmax_enabled: bool,
    pub(crate) designer: Box<AgentPicker>,
    pub promptmax_mega: bool,
    /// Boxed: `ModalState` is moved through deep TUI call chains, and an
    /// inline fourth picker pushes debug-build stack frames past the 2 MiB
    /// test-thread stack.
    pub(crate) promptmax: Box<AgentPicker>,
    pub reviewer_enabled: bool,
    pub(crate) reviewer: Box<AgentPicker>,
    pub reviewer_on_changes: Box<TextArea<'static>>,
    pub reviewer_on_changes_options: Vec<SelectOption>,
    /// Executor-pool slot selectors share one backend/model option list;
    /// each slot keeps its own selection and filter text. Index order is
    /// priority: 0-2 middle ("smart"), 3-5 cheap.
    pub executor_slot_options: Vec<SelectOption>,
    pub executor_selected: [usize; 10],
    pub executor_filters: [String; 10],
    /// Remaining-percent floors a provider must clear before a pool
    /// candidate is considered usable.
    pub executor_week_threshold: Box<TextArea<'static>>,
    pub executor_five_hour_threshold: Box<TextArea<'static>>,
    pub reviewer_on_changes_selected: usize,
    pub reviewer_max_rounds: Box<TextArea<'static>>,
    pub(crate) arbiter: Box<AgentPicker>,
    pub auto_mode_enabled: bool,
    pub auto_mode_arbiter: bool,
    pub auto_mode_arbiter_timeout: Box<TextArea<'static>>,
    pub auto_mode_max_resolver_runs: Box<TextArea<'static>>,
    /// Availability probe for the current project, taken once when the
    /// settings dialog opens (the probe runs git subprocesses).
    pub isolation_status: Option<Availability>,
    /// Project settings only: which groups follow the global config. An
    /// inherited group's fields show the global values and are disabled.
    pub inherit: InheritFlags,
    /// Every inheritable group at its global value — what a group shows
    /// when its checkbox is ticked (project settings), or the edited global
    /// sections themselves (global settings).
    pub(crate) global_view: Option<Box<BoardConfig>>,
    /// Project settings only: the effective config the dialog opened with.
    pub(crate) settings_base: Option<Box<BoardConfig>>,
    sub_popup: Option<SubPopup>,
}

impl ModalState {
    pub fn new(modal: Modal) -> Self {
        let wraps_description = matches!(
            &modal,
            Modal::NewTask { .. } | Modal::EditTask { .. } | Modal::ReviewFileComment { .. }
        );
        Self {
            modal,
            settings_tab: SettingsTab::Common,
            field_index: 0,
            editing: false,
            title: Box::new(one_line("")),
            description: Box::new(if wraps_description {
                wrapped_description(Vec::new())
            } else {
                TextArea::default()
            }),
            subagent_instructions: Box::default(),
            backend: Box::new(one_line("")),
            model: Box::new(one_line("")),
            effort: Box::new(one_line("")),
            agent: Box::new(one_line("")),
            role: Box::new(one_line("executor")),
            subagent_model: Box::new(one_line("same")),
            chain_to: Box::new(one_line("")),
            depends_on: Vec::new(),
            depends_on_cleared: false,
            planned_launch: false,
            launch_time: Box::new(one_line("")),
            target_status: Box::new(one_line("todo")),
            answer: Box::default(),
            theme: Box::new(one_line("dark")),
            task_sort: Box::new(one_line("task_number")),
            runner: None,
            interactive: false,
            permission: None,
            permission_choices: std::iter::once(None)
                .chain(
                    ["readonly", "edits", "full"]
                        .into_iter()
                        .map(|p| Some(p.into())),
                )
                .collect(),
            permission_default: None,
            silence: false,
            spawn_max_depth: Box::new(one_line("2")),
            spawn_max_children: Box::new(one_line("4")),
            subagent_max_parallel: Box::new(one_line("3")),
            use_orchestrator: false,
            use_promptmax: false,
            use_designer: false,
            use_reviewer: false,
            escape_to_projects: false,
            update_check_on_open: true,
            update_check_error: None,
            update_upgrade_command: None,
            archive_retention_days: Box::new(one_line("30")),
            decision_stale_days: Box::new(one_line("60")),
            project_sort: Box::new(one_line("name")),
            form_scroll: 0,
            error: None,
            backend_filter: String::new(),
            model_filter: String::new(),
            chain_filter: String::new(),
            filter_error: None,
            discard_confirm: false,
            decision_delete_confirm: false,
            confirm_yes_selected: false,
            initial_values: None,
            backend_options: Vec::new(),
            backend_selected: 0,
            model_options: Vec::new(),
            model_selected: 0,
            effort_options: Vec::new(),
            effort_selected: 0,
            agent_options: Vec::new(),
            agent_selected: 0,
            chain_options: Vec::new(),
            chain_selected: 0,
            status_options: Vec::new(),
            status_selected: 0,
            kind_selected: 0,
            question_selected: 0,
            variant_selected: None,
            theme_options: Vec::new(),
            theme_selected: 0,
            task_sort_options: Vec::new(),
            task_sort_selected: 0,
            follow_hyprland_theme: false,
            hide_kanban_messages: false,
            detail_tab_diff: false,
            project_sort_options: Vec::new(),
            project_sort_selected: 0,
            project_visibility: Vec::new(),
            project_visibility_selected: 0,
            decisions: Vec::new(),
            decision_selected: 0,
            decision_tags: Vec::new(),
            decision_tags_selected: 0,
            decision_stale_threshold: 0,
            limits_visibility: Vec::new(),
            limits_visibility_selected: 0,
            backend_order: Vec::new(),
            backend_order_selected: 0,
            hidden_backends: Vec::new(),
            configured_backends: Vec::new(),
            sync: Default::default(),
            purge_data: false,
            queue_enabled: true,
            max_running_total: Box::new(one_line("3")),
            max_running_designer: Box::new(one_line("1")),
            max_running_reviewer: Box::new(one_line("1")),
            max_running_executor: Box::new(one_line("3")),
            executor_slot_options: Vec::new(),
            executor_selected: [0; 10],
            executor_filters: Default::default(),
            executor_week_threshold: Box::new(one_line("5")),
            executor_five_hour_threshold: Box::new(one_line("15")),
            max_running_per_backend: Box::default(),
            max_running_per_backend_model: Box::default(),
            auto_restart_enabled: true,
            auto_restart_delays: Box::new(one_line("1, 30, 270")),
            designer_enabled: false,
            promptmax_enabled: false,
            designer: Box::new(AgentPicker::new()),
            promptmax_mega: false,
            promptmax: Box::new(AgentPicker::new()),
            reviewer_enabled: false,
            reviewer: Box::new(AgentPicker::new()),
            reviewer_on_changes: Box::new(one_line("in_progress")),
            reviewer_on_changes_options: Vec::new(),
            reviewer_on_changes_selected: 0,
            reviewer_max_rounds: Box::new(one_line("3")),
            arbiter: Box::new(AgentPicker::new()),
            auto_mode_enabled: false,
            auto_mode_arbiter: false,
            auto_mode_arbiter_timeout: Box::new(one_line("900")),
            auto_mode_max_resolver_runs: Box::new(one_line("3")),
            isolation_status: None,
            inherit: InheritFlags::all(false),
            global_view: None,
            settings_base: None,
            sub_popup: None,
        }
    }

    pub fn for_task(modal: Modal, task: &Task) -> Self {
        let mut state = Self::new(modal);
        *state.title = one_line(&task.title);
        *state.description = wrapped_description(lines_or_empty(&task.description));
        *state.backend = one_line(task.agent_backend.as_deref().unwrap_or(""));
        *state.model = one_line(task.ai_model.as_deref().unwrap_or(""));
        *state.effort = one_line(task.ai_effort.as_deref().unwrap_or(""));
        *state.agent = one_line(task.agent_name.as_deref().unwrap_or(""));
        *state.chain_to = one_line(task.chained_to.as_deref().unwrap_or(""));
        state.depends_on = task.depends_on.clone();
        state.planned_launch = task.launch_at.is_some();
        *state.launch_time = one_line(
            task.launch_at
                .map(|at| at.format("%H:%M").to_string())
                .as_deref()
                .unwrap_or(""),
        );
        state.interactive = task.interactive;
        state.permission = task.permission().map(str::to_owned);
        state.silence = task.silence;
        state.runner = task.runner.clone();
        state.use_orchestrator = task.use_orchestrator;
        state.use_designer = task.use_designer;
        state.use_promptmax = task.use_promptmax;
        state.use_reviewer = task.use_reviewer;
        // Blank means "board default"; the form fills it in from the config.
        *state.role = one_line(task.agent_role.as_deref().unwrap_or(""));
        *state.subagent_model = one_line(task.subagent_model.as_deref().unwrap_or(""));
        state
    }

    pub fn fields(&self) -> &'static [DialogField] {
        if let Some(popup) = &self.sub_popup {
            return popup.fields();
        }
        self.parent_fields()
    }

    pub(crate) fn parent_fields(&self) -> &'static [DialogField] {
        match self.modal {
            Modal::NewTask { .. } | Modal::EditTask { .. } => &[
                DialogField::Title,
                DialogField::Description,
                DialogField::AgentSettings,
                DialogField::Permission,
                DialogField::ChainTo,
                DialogField::TaskOptions,
                DialogField::Runner,
                DialogField::Links,
                DialogField::Confirm,
                DialogField::Cancel,
            ],
            Modal::MoveTask { .. } | Modal::ContinueTask { .. } => &[
                DialogField::TargetStatus,
                DialogField::Confirm,
                DialogField::Cancel,
            ],
            Modal::AddMessage { .. } => &[
                DialogField::MessageKind,
                DialogField::Description,
                DialogField::Confirm,
                DialogField::Cancel,
            ],
            Modal::ReviewFileComment { .. } => &[
                DialogField::Description,
                DialogField::Title,
                DialogField::Confirm,
                DialogField::Cancel,
            ],
            Modal::RunnerUnavailable { .. } => &[
                DialogField::Confirm,
                DialogField::Variant,
                DialogField::Cancel,
            ],
            Modal::DeleteConfirm { .. }
            | Modal::RevertConfirm { .. }
            | Modal::BulkConfirm { .. }
            | Modal::KillSessionConfirm { .. }
            | Modal::StopTaskConfirm { .. }
            | Modal::SubagentConfirm { .. }
            | Modal::ContinuePublishedConfirm { .. }
            | Modal::RestoreConfirm { .. }
            | Modal::QuitConfirm { .. }
            | Modal::PurgeTrashedConfirm { .. }
            | Modal::EmptyTrashConfirm { .. } => &[DialogField::Confirm, DialogField::Cancel],
            Modal::AnswerQuestion { .. } => &[
                DialogField::Question,
                DialogField::Variant,
                DialogField::Answer,
                DialogField::Confirm,
                DialogField::Cancel,
            ],
            Modal::Settings => settings_page_fields(self.settings_tab),
            Modal::GlobalSettings => global_settings_page_fields(self.settings_tab),
            Modal::NewProject => &[
                DialogField::Description,
                DialogField::Title,
                DialogField::Confirm,
                DialogField::Cancel,
            ],
            Modal::RenameProject { .. } => &[
                DialogField::Title,
                DialogField::Confirm,
                DialogField::Cancel,
            ],
            Modal::SetProjectPath { .. } => &[
                DialogField::Description,
                DialogField::Confirm,
                DialogField::Cancel,
            ],
            Modal::DeleteProject { .. } => &[
                DialogField::PurgeData,
                DialogField::Confirm,
                DialogField::Cancel,
            ],
        }
    }

    pub fn active_field(&self) -> DialogField {
        let fields = self.fields();
        let index = self
            .sub_popup
            .as_ref()
            .map(SubPopup::field_index)
            .unwrap_or(self.field_index);
        fields[index.min(fields.len().saturating_sub(1))]
    }

    /// Single entry point for every focus change, so a filter can never
    /// outlive the visit that typed it. Leaving a selector drops its filter
    /// text and any error it was showing; coming back always starts from the
    /// full list instead of a narrowing the user has since forgotten about.
    fn set_field_index(&mut self, index: usize) {
        let current = self
            .sub_popup
            .as_ref()
            .map(SubPopup::field_index)
            .unwrap_or(self.field_index);
        if index != current {
            let leaving = self.active_field();
            if let Some(filter) = self.field_filter_mut(leaving) {
                filter.clear();
            }
            if self.filter_error == Some(leaving) {
                self.filter_error = None;
            }
        }
        if let Some(popup) = self.sub_popup.as_mut() {
            popup.set_field_index(index);
        } else {
            self.field_index = index;
        }
    }

    pub fn next_field(&mut self) {
        self.step_field(1);
    }

    pub fn prev_field(&mut self) {
        self.step_field(-1);
    }

    /// Walk focus by one, skipping fields disabled by inheritance.
    fn step_field(&mut self, delta: isize) {
        let fields = self.fields();
        let len = fields.len();
        if len == 0 {
            return;
        }
        let mut index = self
            .sub_popup
            .as_ref()
            .map(SubPopup::field_index)
            .unwrap_or(self.field_index);
        for _ in 0..len {
            index = (index as isize + delta).rem_euclid(len as isize) as usize;
            if self.field_enabled(fields[index]) {
                break;
            }
        }
        self.set_field_index(index);
    }

    /// Plain Up/Down as field navigation. Text fields first walk the caret
    /// to their top (Up) or very end (Down) and only leave from there; an
    /// empty field is already at both edges. Selectors behave the same way:
    /// the arrows move the selection and only leave from the first (Up) or
    /// last (Down) visible option. Reorderable lists keep the arrows for
    /// themselves. Returns `true` when the key was used.
    pub fn vertical_arrow(&mut self, key: ratatui::crossterm::event::KeyEvent) -> bool {
        use ratatui::crossterm::event::{KeyCode, KeyModifiers};
        let up = match key.code {
            KeyCode::Up => true,
            KeyCode::Down => false,
            _ => return false,
        };
        if key.modifiers != KeyModifiers::NONE {
            return false;
        }
        let field = self.active_field();
        if let Some(kind) = selector_kind(field) {
            if !self.selector_at_vertical_edge(field, kind, up) {
                return false;
            }
        } else if field_owns_vertical_arrows(field) {
            return false;
        }
        if let Some(textarea) = self.text_field_mut(field) {
            if !super::app::textarea_at_vertical_edge(textarea, up) {
                super::app::input_multiline(textarea, key);
                return true;
            }
        }
        self.arrow_field(if up { -1 } else { 1 });
        true
    }

    /// Whether the selection sits on the first (`up`) or last visible
    /// option, so a further arrow press should leave the selector. An empty
    /// list is at both edges; a selection hidden by the filter is at neither,
    /// so the arrow first steps back onto a visible option.
    fn selector_at_vertical_edge(&self, field: DialogField, kind: SelectorKind, up: bool) -> bool {
        let visible = self.visible_options(field);
        let edge = if up { visible.first() } else { visible.last() };
        match edge {
            Some(&edge) => self.selection_value_for(field, kind) == edge,
            None => true,
        }
    }

    /// Walk focus one field up or down without wrapping, skipping fields
    /// disabled by inheritance. Confirm and Cancel share a row, so the
    /// arrows never step between them. `Alt+Up/Down` lands here from
    /// `App::handle_modal_key` — the chord bypasses the caret/selection
    /// ownership the plain arrows respect.
    pub(crate) fn arrow_field(&mut self, delta: isize) {
        let fields = self.fields();
        let current = self
            .sub_popup
            .as_ref()
            .map(SubPopup::field_index)
            .unwrap_or(self.field_index)
            .min(fields.len().saturating_sub(1));
        let is_button = |field: DialogField| {
            matches!(
                field,
                DialogField::Confirm | DialogField::Cancel | DialogField::DecisionDelete
            )
        };
        let mut index = current as isize;
        loop {
            index += delta;
            let Some(&field) = usize::try_from(index).ok().and_then(|i| fields.get(i)) else {
                return;
            };
            if self.field_enabled(field) && !(is_button(field) && is_button(fields[current])) {
                self.set_field_index(index as usize);
                return;
            }
        }
    }

    /// The caret-bearing textarea behind a text field, if `field` is one.
    /// While a popup is open its own fields answer first.
    pub(crate) fn text_field_mut(&mut self, field: DialogField) -> Option<&mut TextArea<'static>> {
        if let Some(popup) = self.sub_popup.as_mut() {
            return popup.textarea_mut(field);
        }
        Some(match field {
            DialogField::Title => &mut self.title,
            DialogField::Description => &mut self.description,
            DialogField::SubagentInstructions => &mut self.subagent_instructions,
            DialogField::Answer => &mut self.answer,
            DialogField::ArchiveRetentionDays => &mut self.archive_retention_days,
            DialogField::DecisionStaleDays => &mut self.decision_stale_days,
            DialogField::SpawnMaxDepth => &mut self.spawn_max_depth,
            DialogField::SpawnMaxChildren => &mut self.spawn_max_children,
            DialogField::SubagentMaxParallel => &mut self.subagent_max_parallel,
            DialogField::LaunchTime => &mut self.launch_time,
            DialogField::MaxRunningTotal => &mut self.max_running_total,
            DialogField::MaxRunningDesigner => &mut self.max_running_designer,
            DialogField::MaxRunningReviewer => &mut self.max_running_reviewer,
            DialogField::MaxRunningExecutor => &mut self.max_running_executor,
            DialogField::MaxRunningPerBackend => &mut self.max_running_per_backend,
            DialogField::MaxRunningPerBackendModel => &mut self.max_running_per_backend_model,
            DialogField::AutoRestartDelays => &mut self.auto_restart_delays,
            DialogField::ReviewerMaxRounds => &mut self.reviewer_max_rounds,
            DialogField::AutoModeArbiterTimeout => &mut self.auto_mode_arbiter_timeout,
            DialogField::AutoModeMaxResolverRuns => &mut self.auto_mode_max_resolver_runs,
            DialogField::ExecutorWeekThreshold => &mut self.executor_week_threshold,
            DialogField::ExecutorFiveHourThreshold => &mut self.executor_five_hour_threshold,
            _ => return None,
        })
    }

    /// Whether this dialog splits its keys between picking a block and
    /// working inside it (see [`ModalState::editing`]). The task and settings
    /// forms do, nested popups included; small dialogs keep flat focus.
    pub fn block_navigation(&self) -> bool {
        matches!(
            self.modal,
            Modal::NewTask { .. }
                | Modal::EditTask { .. }
                | Modal::Settings
                | Modal::GlobalSettings
        )
    }

    /// Whether keys go inside the focused block: always in flat dialogs, and
    /// in block-navigated ones only after Enter stepped into a block that has
    /// an inside. Carets and selection highlights follow this.
    pub fn is_editing(&self) -> bool {
        !self.block_navigation() || (self.editing && block_has_inside(self.active_field()))
    }

    /// Enter (or a click) on the focused block: step inside it. Returns
    /// `false` for blocks with no inside — buttons and popup launchers.
    pub fn enter_block(&mut self) -> bool {
        let enterable = block_has_inside(self.active_field());
        if enterable {
            self.editing = true;
        }
        enterable
    }

    /// Enter inside a block: a newline in multiline text, commit a filtered
    /// selector's match, flip a flag or the focused checklist row, press the
    /// Sync page's focused control. Focus never leaves the block.
    pub fn enter_inside_block(&mut self) {
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let field = self.active_field();
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        if self.enter_inserts_newline()
            || matches!(
                field,
                DialogField::MaxRunningPerBackend | DialogField::MaxRunningPerBackendModel
            )
            || field == DialogField::SyncPanel
        {
            self.input(key(KeyCode::Enter));
        } else if selector_kind(field).is_some() {
            self.enter_field();
        } else if is_flag_field(field)
            || matches!(
                field,
                DialogField::ProjectVisibility | DialogField::LimitsVisibility
            )
            || field == DialogField::DecisionTags
        {
            self.input(key(KeyCode::Char(' ')));
        }
    }

    /// Esc inside a block: back to picking blocks. The selector filter goes
    /// with the visit that typed it.
    pub fn leave_block(&mut self) {
        let field = self.active_field();
        if let Some(filter) = self.field_filter_mut(field) {
            filter.clear();
        }
        if self.filter_error == Some(field) {
            self.filter_error = None;
        }
        self.editing = false;
    }

    /// Project or global settings — the two dialogs sharing the tabbed form.
    pub fn is_settings_form(&self) -> bool {
        matches!(self.modal, Modal::Settings | Modal::GlobalSettings)
    }

    /// Whether a field can be focused and edited. In project settings a
    /// field of an inherited group is read-only: it shows the global value.
    pub fn field_enabled(&self, field: DialogField) -> bool {
        if !matches!(self.modal, Modal::Settings) {
            return true;
        }
        field_group(field).is_none_or(|group| !self.inherit.get(group))
    }

    pub fn submit_on_enter(&self) -> bool {
        self.active_field() == DialogField::Confirm
    }

    /// Left/Right on a form button moves to the previous/next button: Save and
    /// Cancel, with the Decision editor's Delete between them for an
    /// existing record. A field that is not a button is left alone.
    pub(crate) fn cycle_form_button(&mut self, backwards: bool) {
        let with_delete = self.active_field() == DialogField::DecisionDelete
            || (self.decision_popup_open() && self.decision_popup_id().is_some());
        let buttons: &[DialogField] = if with_delete {
            &[
                DialogField::Confirm,
                DialogField::DecisionDelete,
                DialogField::Cancel,
            ]
        } else {
            &[DialogField::Confirm, DialogField::Cancel]
        };
        let Some(position) = buttons
            .iter()
            .position(|field| *field == self.active_field())
        else {
            return;
        };
        let next = if backwards {
            (position + buttons.len() - 1) % buttons.len()
        } else {
            (position + 1) % buttons.len()
        };
        self.focus_field(buttons[next]);
    }

    pub fn cancel_on_enter(&self) -> bool {
        self.active_field() == DialogField::Cancel
    }

    /// Multiline text fields consume Enter as a newline. Many terminals —
    /// and tmux without `extended-keys` — deliver Shift+Enter as a bare
    /// Enter, so the only way both Shift+Enter and Alt+Enter can break a
    /// line is for Enter itself to do so. Tab still walks to the next field.
    /// Project path/name reuse `Description` as a single line and are excluded.
    pub fn enter_inserts_newline(&self) -> bool {
        matches!(
            (&self.modal, self.active_field()),
            (
                Modal::NewTask { .. }
                    | Modal::EditTask { .. }
                    | Modal::AddMessage { .. }
                    | Modal::ReviewFileComment { .. },
                DialogField::Description,
            ) | (Modal::AnswerQuestion { .. }, DialogField::Answer)
                | (
                    Modal::Settings | Modal::GlobalSettings,
                    DialogField::Description
                        | DialogField::SubagentInstructions
                        | DialogField::MaxRunningPerBackend
                        | DialogField::MaxRunningPerBackendModel
                        | DialogField::DecisionBody
                        | DialogField::DecisionReason
                )
        )
    }

    pub fn agent_slot(field: DialogField) -> Option<AgentSlot> {
        match field {
            DialogField::Backend
            | DialogField::Model
            | DialogField::Effort
            | DialogField::Agent => Some(AgentSlot::Primary),
            DialogField::DesignerBackend
            | DialogField::DesignerModel
            | DialogField::DesignerEffort
            | DialogField::DesignerAgent => Some(AgentSlot::Designer),
            DialogField::PromptmaxBackend
            | DialogField::PromptmaxModel
            | DialogField::PromptmaxEffort
            | DialogField::PromptmaxAgent => Some(AgentSlot::Promptmax),
            DialogField::ReviewerBackend
            | DialogField::ReviewerModel
            | DialogField::ReviewerEffort
            | DialogField::ReviewerAgent => Some(AgentSlot::Reviewer),
            DialogField::ArbiterBackend
            | DialogField::ArbiterModel
            | DialogField::ArbiterEffort
            | DialogField::ArbiterAgent => Some(AgentSlot::Arbiter),
            _ => None,
        }
    }

    pub fn launcher_slot(field: DialogField) -> Option<AgentSlot> {
        match field {
            DialogField::AgentSettings => Some(AgentSlot::Primary),
            DialogField::DesignerAgentSettings => Some(AgentSlot::Designer),
            DialogField::PromptmaxAgentSettings => Some(AgentSlot::Promptmax),
            DialogField::ReviewerAgentSettings => Some(AgentSlot::Reviewer),
            DialogField::ArbiterAgentSettings => Some(AgentSlot::Arbiter),
            _ => None,
        }
    }

    #[cfg(test)]
    pub fn agent_popup_slot(&self) -> Option<AgentSlot> {
        match &self.sub_popup {
            Some(SubPopup::Agent(popup)) => Some(popup.slot),
            _ => None,
        }
    }

    /// Whether a Sync page form or pairing code owns the keys.
    pub fn sync_overlay_open(&self) -> bool {
        self.active_field() == DialogField::SyncPanel && self.sync.overlay_open()
    }

    /// Whether any nested popup (agent settings or task options) owns focus.
    pub fn popup_open(&self) -> bool {
        self.sub_popup.is_some()
    }

    pub fn open_agent_settings(&mut self, slot: AgentSlot) {
        if self.sub_popup.is_some() {
            return;
        }
        let original = self.picker_snapshot(slot);
        self.sub_popup = Some(SubPopup::Agent(Box::new(AgentPopupState {
            slot,
            settings_fields: self.is_settings_form(),
            parent_field_index: self.field_index,
            parent_form_scroll: self.form_scroll,
            parent_editing: self.editing,
            field_index: 0,
            form_scroll: 0,
            original,
        })));
        self.editing = false;
        self.filter_error = None;
    }

    pub fn open_options(&mut self) {
        if self.sub_popup.is_some() {
            return;
        }
        self.sub_popup = Some(SubPopup::Options(Box::new(OptionsPopupState {
            parent_field_index: self.field_index,
            parent_form_scroll: self.form_scroll,
            parent_editing: self.editing,
            field_index: 0,
            form_scroll: 0,
            original: OptionsSnapshot {
                silence: self.silence,
                use_orchestrator: self.use_orchestrator,
                use_designer: self.use_designer,
                use_promptmax: self.use_promptmax,
                use_reviewer: self.use_reviewer,
                planned_launch: self.planned_launch,
                launch_time: (*self.launch_time).clone(),
            },
        })));
        self.editing = false;
        self.filter_error = None;
    }

    /// Open the selected decision record in the editor popup. The leading
    /// "New decision" row is not a record; callers open a blank editor for
    /// it. No-op while any popup is open.
    pub(crate) fn open_decision_editor(&mut self) {
        if self.sub_popup.is_some() {
            return;
        }
        let decision = self.selected_decision().cloned();
        self.open_decision_popup(decision);
    }

    /// The Decisions tab's `n` action: a blank record in the editor popup.
    pub(crate) fn open_decision_new(&mut self) {
        if self.sub_popup.is_some() {
            return;
        }
        self.open_decision_popup(None);
    }

    fn open_decision_popup(&mut self, decision: Option<Decision>) {
        let (title, summary, body, reason, tags, status) = match &decision {
            Some(decision) => (
                one_line(&decision.title),
                one_line(&decision.summary),
                wrapped_description(lines_or_empty(&decision.body)),
                wrapped_description(lines_or_empty(&decision.reason)),
                one_line(&decision_tags_editor_text(&decision.tags)),
                decision.status,
            ),
            None => (
                one_line(""),
                one_line(""),
                wrapped_description(Vec::new()),
                wrapped_description(Vec::new()),
                one_line(""),
                DecisionStatus::default(),
            ),
        };
        self.sub_popup = Some(SubPopup::Decision(Box::new(DecisionPopupState {
            parent_field_index: self.field_index,
            parent_form_scroll: self.form_scroll,
            parent_editing: self.editing,
            field_index: 0,
            form_scroll: 0,
            decision,
            title,
            summary,
            body,
            reason,
            tags,
            status,
        })));
        self.editing = false;
        self.filter_error = None;
    }

    /// Whether the Decision record editor popup owns focus.
    pub(crate) fn decision_popup_open(&self) -> bool {
        matches!(self.sub_popup, Some(SubPopup::Decision(_)))
    }

    pub(crate) fn decision_popup_id(&self) -> Option<&str> {
        match &self.sub_popup {
            Some(SubPopup::Decision(popup)) => popup.decision.as_ref().map(|d| d.id.as_str()),
            _ => None,
        }
    }

    /// What the Decision editor popup currently holds, for the save path.
    pub(crate) fn decision_edits(&self) -> Option<DecisionEdits> {
        let popup = match &self.sub_popup {
            Some(SubPopup::Decision(popup)) => popup,
            _ => return None,
        };
        Some(DecisionEdits {
            snapshot: popup.decision.clone(),
            title: textarea_text(&popup.title),
            summary: textarea_text(&popup.summary),
            body: textarea_text(&popup.body),
            reason: textarea_text(&popup.reason),
            tags: parse_decision_tags_editor_text(&textarea_text(&popup.tags)),
            status: popup.status,
        })
    }

    pub fn save_popup(&mut self) {
        // The Decision editor writes through the store from
        // App::save_decision_popup; staging here would drop its edits.
        if self.decision_popup_open() {
            return;
        }
        let field = self.active_field();
        if let Some(filter) = self.field_filter_mut(field) {
            filter.clear();
        }
        self.filter_error = None;
        self.close_popup(false);
    }

    pub fn cancel_popup(&mut self) {
        self.close_popup(true);
    }

    pub(crate) fn close_popup(&mut self, restore: bool) {
        let Some(popup) = self.sub_popup.take() else {
            return;
        };
        if restore {
            match &popup {
                SubPopup::Agent(agent) => self.restore_picker(agent.slot, agent.original.clone()),
                // The Decision popup owns its edits outright; cancelling just
                // drops them.
                SubPopup::Decision(_) => {}
                SubPopup::Options(options) => {
                    self.silence = options.original.silence;
                    self.use_orchestrator = options.original.use_orchestrator;
                    self.use_designer = options.original.use_designer;
                    self.use_promptmax = options.original.use_promptmax;
                    self.use_reviewer = options.original.use_reviewer;
                    self.planned_launch = options.original.planned_launch;
                    *self.launch_time = options.original.launch_time.clone();
                }
            }
        }
        let (parent_field_index, parent_form_scroll, parent_editing) = popup.parent_view();
        self.field_index = parent_field_index;
        self.form_scroll = parent_form_scroll;
        self.editing = parent_editing;
        self.filter_error = None;
    }

    fn picker_snapshot(&self, slot: AgentSlot) -> AgentPicker {
        match slot {
            AgentSlot::Primary => AgentPicker {
                backend: (*self.backend).clone(),
                model: (*self.model).clone(),
                effort: (*self.effort).clone(),
                agent: (*self.agent).clone(),
                role: (*self.role).clone(),
                subagent_model: (*self.subagent_model).clone(),
                backend_options: self.backend_options.clone(),
                model_options: self.model_options.clone(),
                effort_options: self.effort_options.clone(),
                agent_options: self.agent_options.clone(),
                backend_selected: self.backend_selected,
                model_selected: self.model_selected,
                effort_selected: self.effort_selected,
                agent_selected: self.agent_selected,
                backend_filter: self.backend_filter.clone(),
                model_filter: self.model_filter.clone(),
            },
            AgentSlot::Designer => (*self.designer).clone(),
            AgentSlot::Promptmax => (*self.promptmax).clone(),
            AgentSlot::Reviewer => (*self.reviewer).clone(),
            AgentSlot::Arbiter => (*self.arbiter).clone(),
        }
    }

    fn restore_picker(&mut self, slot: AgentSlot, picker: AgentPicker) {
        match slot {
            AgentSlot::Primary => {
                *self.backend = picker.backend;
                *self.model = picker.model;
                *self.effort = picker.effort;
                *self.agent = picker.agent;
                *self.role = picker.role;
                *self.subagent_model = picker.subagent_model;
                self.backend_options = picker.backend_options;
                self.model_options = picker.model_options;
                self.effort_options = picker.effort_options;
                self.agent_options = picker.agent_options;
                self.backend_selected = picker.backend_selected;
                self.model_selected = picker.model_selected;
                self.effort_selected = picker.effort_selected;
                self.agent_selected = picker.agent_selected;
                self.backend_filter = picker.backend_filter;
                self.model_filter = picker.model_filter;
            }
            AgentSlot::Designer => *self.designer = picker,
            AgentSlot::Promptmax => *self.promptmax = picker,
            AgentSlot::Reviewer => *self.reviewer = picker,
            AgentSlot::Arbiter => *self.arbiter = picker,
        }
    }

    fn picker(&self, slot: AgentSlot) -> Option<&AgentPicker> {
        match slot {
            AgentSlot::Primary => None,
            AgentSlot::Designer => Some(&*self.designer),
            AgentSlot::Promptmax => Some(&*self.promptmax),
            AgentSlot::Reviewer => Some(&*self.reviewer),
            AgentSlot::Arbiter => Some(&*self.arbiter),
        }
    }

    fn picker_mut(&mut self, slot: AgentSlot) -> Option<&mut AgentPicker> {
        match slot {
            AgentSlot::Primary => None,
            AgentSlot::Designer => Some(&mut *self.designer),
            AgentSlot::Promptmax => Some(&mut *self.promptmax),
            AgentSlot::Reviewer => Some(&mut *self.reviewer),
            AgentSlot::Arbiter => Some(&mut *self.arbiter),
        }
    }

    pub fn designer_backend_selected(&self) -> usize {
        self.designer.backend_selected
    }

    pub fn designer_model_selected(&self) -> usize {
        self.designer.model_selected
    }

    pub fn promptmax_backend_selected(&self) -> usize {
        self.promptmax.backend_selected
    }

    pub fn promptmax_model_selected(&self) -> usize {
        self.promptmax.model_selected
    }

    pub fn reviewer_backend_selected(&self) -> usize {
        self.reviewer.backend_selected
    }

    pub fn reviewer_model_selected(&self) -> usize {
        self.reviewer.model_selected
    }

    pub fn arbiter_backend_selected(&self) -> usize {
        self.arbiter.backend_selected
    }

    pub fn arbiter_model_selected(&self) -> usize {
        self.arbiter.model_selected
    }

    pub fn backend_text_for(&self, slot: AgentSlot) -> Option<String> {
        match slot {
            AgentSlot::Primary => self.backend_text(),
            AgentSlot::Designer => non_empty(textarea_text(&self.designer.backend)),
            AgentSlot::Promptmax => non_empty(textarea_text(&self.promptmax.backend)),
            AgentSlot::Reviewer => non_empty(textarea_text(&self.reviewer.backend)),
            AgentSlot::Arbiter => non_empty(textarea_text(&self.arbiter.backend)),
        }
    }

    pub fn model_text_for(&self, slot: AgentSlot) -> Option<String> {
        match slot {
            AgentSlot::Primary => self.model_text(),
            AgentSlot::Designer => non_empty(textarea_text(&self.designer.model)),
            AgentSlot::Promptmax => non_empty(textarea_text(&self.promptmax.model)),
            AgentSlot::Reviewer => non_empty(textarea_text(&self.reviewer.model)),
            AgentSlot::Arbiter => non_empty(textarea_text(&self.arbiter.model)),
        }
    }

    pub fn effort_text_for(&self, slot: AgentSlot) -> Option<String> {
        match slot {
            AgentSlot::Primary => self.effort_text(),
            AgentSlot::Designer => non_empty(textarea_text(&self.designer.effort)),
            AgentSlot::Promptmax => non_empty(textarea_text(&self.promptmax.effort)),
            AgentSlot::Reviewer => non_empty(textarea_text(&self.reviewer.effort)),
            AgentSlot::Arbiter => non_empty(textarea_text(&self.arbiter.effort)),
        }
    }

    pub fn agent_text_for(&self, slot: AgentSlot) -> Option<String> {
        match slot {
            AgentSlot::Primary => self.agent_text(),
            AgentSlot::Designer => non_empty(textarea_text(&self.designer.agent)),
            AgentSlot::Promptmax => non_empty(textarea_text(&self.promptmax.agent)),
            AgentSlot::Reviewer => non_empty(textarea_text(&self.reviewer.agent)),
            AgentSlot::Arbiter => non_empty(textarea_text(&self.arbiter.agent)),
        }
    }

    pub fn set_backend_text_for(&mut self, slot: AgentSlot, value: &str) {
        match slot {
            AgentSlot::Primary => *self.backend = one_line(value),
            AgentSlot::Designer => self.designer.backend = one_line(value),
            AgentSlot::Promptmax => self.promptmax.backend = one_line(value),
            AgentSlot::Reviewer => self.reviewer.backend = one_line(value),
            AgentSlot::Arbiter => self.arbiter.backend = one_line(value),
        }
    }

    pub fn set_model_text_for(&mut self, slot: AgentSlot, value: &str) {
        match slot {
            AgentSlot::Primary => *self.model = one_line(value),
            AgentSlot::Designer => self.designer.model = one_line(value),
            AgentSlot::Promptmax => self.promptmax.model = one_line(value),
            AgentSlot::Reviewer => self.reviewer.model = one_line(value),
            AgentSlot::Arbiter => self.arbiter.model = one_line(value),
        }
    }

    pub fn set_effort_text_for(&mut self, slot: AgentSlot, value: &str) {
        match slot {
            AgentSlot::Primary => *self.effort = one_line(value),
            AgentSlot::Designer => self.designer.effort = one_line(value),
            AgentSlot::Promptmax => self.promptmax.effort = one_line(value),
            AgentSlot::Reviewer => self.reviewer.effort = one_line(value),
            AgentSlot::Arbiter => self.arbiter.effort = one_line(value),
        }
    }

    pub fn set_agent_text_for(&mut self, slot: AgentSlot, value: &str) {
        match slot {
            AgentSlot::Primary => *self.agent = one_line(value),
            AgentSlot::Designer => self.designer.agent = one_line(value),
            AgentSlot::Promptmax => self.promptmax.agent = one_line(value),
            AgentSlot::Reviewer => self.reviewer.agent = one_line(value),
            AgentSlot::Arbiter => self.arbiter.agent = one_line(value),
        }
    }

    /// Ctrl+S submits form-style dialogs from any field; pure confirmation
    /// dialogs are excluded so a save reflex cannot trigger a destructive
    /// action.
    pub fn submit_on_ctrl_s(&self) -> bool {
        !matches!(
            self.modal,
            Modal::DeleteConfirm { .. }
                | Modal::RevertConfirm { .. }
                | Modal::BulkConfirm { .. }
                | Modal::KillSessionConfirm { .. }
                | Modal::StopTaskConfirm { .. }
                | Modal::SubagentConfirm { .. }
                | Modal::RestoreConfirm { .. }
                | Modal::QuitConfirm { .. }
                | Modal::DeleteProject { .. }
                | Modal::PurgeTrashedConfirm { .. }
                | Modal::EmptyTrashConfirm { .. }
        )
    }

    pub fn focus_field(&mut self, field: DialogField) {
        // A validation error may name a field on a hidden tab; surface its
        // tab first so the focus below can actually land on it.
        if !self.field_enabled(field) {
            return;
        }
        if self.is_settings_form()
            && let Some(tab) = tab_for_field(field)
        {
            self.set_settings_tab(tab);
        }
        if let Some(index) = self
            .fields()
            .iter()
            .position(|candidate| *candidate == field)
        {
            self.set_field_index(index);
            // Focus jumps pick the block; a click steps inside on its own.
            self.editing = false;
        }
    }

    /// Show another settings tab. Field values are never touched — one
    /// [`ModalState`] holds every tab's state and Save writes them all.
    pub fn set_settings_tab(&mut self, tab: SettingsTab) {
        if !self.is_settings_form() || tab == self.settings_tab {
            return;
        }
        // Leaving a selector drops its filter, exactly as leaving the field
        // would; the filter must never outlive its visit.
        let leaving = self.active_field();
        if let Some(filter) = self.field_filter_mut(leaving) {
            filter.clear();
        }
        if self.filter_error == Some(leaving) {
            self.filter_error = None;
        }
        self.settings_tab = tab;
        self.field_index = 0;
        self.form_scroll = 0;
        self.editing = false;
    }

    /// The tab strip for project or global settings.
    pub fn settings_tabs(&self) -> &'static [SettingsTab] {
        match self.modal {
            Modal::GlobalSettings => &SettingsTab::GLOBAL,
            _ => &SettingsTab::ALL,
        }
    }

    /// Decisions tab rules passing the tag filter, as indices into
    /// `decisions`: a decision matching any selected tag stays visible,
    /// and with no tag selected every decision does. The leading
    /// "New decision" row is not included; it is always visual index 0.
    pub fn filtered_decision_rows(&self) -> Vec<usize> {
        let filter = DecisionFilter::all().with_tags(
            self.decision_tags
                .iter()
                .filter(|row| row.selected)
                .map(|row| row.tag.clone()),
        );
        self.decisions
            .iter()
            .enumerate()
            .filter_map(|(index, decision)| filter.matches(decision).then_some(index))
            .collect()
    }

    /// Visual rows: the leading "New decision" action, then every rule that
    /// passes the tag filter. The action row is always present.
    pub fn decision_list_len(&self) -> usize {
        self.filtered_decision_rows().len() + 1
    }

    /// The cursor sits on the leading "New decision" row.
    pub fn decision_new_selected(&self) -> bool {
        self.decision_selected == 0
    }

    /// Point the cursor at a visible rule. The visual index is the filtered
    /// position plus the leading action row. A rule hidden by the tag filter
    /// keeps the clamped slot instead.
    pub fn select_visible_decision(&mut self, id: &str) {
        let rows = self.filtered_decision_rows();
        self.decision_selected = rows
            .iter()
            .position(|&index| self.decisions[index].id == id)
            .map(|position| position + 1)
            .unwrap_or_else(|| self.decision_selected.min(rows.len()));
    }

    /// Keep the cursor on a visual row after a delete or a reload.
    pub fn clamp_decision_selected(&mut self) {
        let last = self.decision_list_len().saturating_sub(1);
        self.decision_selected = self.decision_selected.min(last);
    }

    /// The rule under the list cursor, or `None` on the leading
    /// "New decision" row (and when the filter matches nothing).
    pub fn selected_decision(&self) -> Option<&Decision> {
        let rows = self.filtered_decision_rows();
        let visual = self.decision_selected.min(rows.len());
        if visual == 0 {
            return None;
        }
        rows.get(visual - 1).map(|&index| &self.decisions[index])
    }

    /// `true` when the decision's last change is at least the global
    /// `decision_stale_days` threshold in the past (`0` never marks stale).
    /// The human list paints the date red whatever the status: a draft or a
    /// superseded rule that sat untouched that long is worth a look too. The
    /// agent-facing `stale` mark (`kanban decision list`) is for active rules
    /// only.
    pub fn decision_is_stale(&self, decision: &Decision, now: chrono::NaiveDateTime) -> bool {
        crate::core::global::decision_age_is_stale(
            decision.updated_at,
            now,
            self.decision_stale_threshold,
        )
    }

    /// Flip one tag of the Decisions filter and keep the visible list
    /// selection: the same decision while it survives the filter, else the
    /// clamped visual slot. The leading "New decision" row always stays.
    fn toggle_decision_tag(&mut self, tag_index: usize) {
        let keep = self.selected_decision().map(|decision| decision.id.clone());
        let slot = self.decision_selected;
        if let Some(row) = self.decision_tags.get_mut(tag_index) {
            row.selected = !row.selected;
        }
        let rows = self.filtered_decision_rows();
        self.decision_selected = keep
            .and_then(|id| {
                rows.iter()
                    .position(|&index| self.decisions[index].id == id)
                    .map(|position| position + 1)
            })
            .unwrap_or(slot.min(rows.len()));
    }

    /// Up/Down walk the visual list (the leading "New decision" row, then
    /// the filtered rules), Home/End jump. The field owns the vertical
    /// arrows (see `field_owns_vertical_arrows`).
    fn input_decision_list(&mut self, key: ratatui::crossterm::event::KeyEvent) {
        use ratatui::crossterm::event::KeyCode;
        let len = self.decision_list_len();
        if len == 0 {
            return;
        }
        let selected = self.decision_selected.min(len - 1);
        match key.code {
            KeyCode::Up => self.decision_selected = selected.saturating_sub(1),
            KeyCode::Down => self.decision_selected = (selected + 1).min(len - 1),
            KeyCode::Home => self.decision_selected = 0,
            KeyCode::End => self.decision_selected = len - 1,
            _ => {}
        }
    }

    /// Up/Down walk the tag checklist, Space toggles and re-filters.
    fn input_decision_tags(&mut self, key: ratatui::crossterm::event::KeyEvent) {
        use ratatui::crossterm::event::KeyCode;
        let len = self.decision_tags.len();
        if len == 0 {
            return;
        }
        let selected = self.decision_tags_selected.min(len - 1);
        match key.code {
            KeyCode::Up => self.decision_tags_selected = selected.saturating_sub(1),
            KeyCode::Down => self.decision_tags_selected = (selected + 1).min(len - 1),
            KeyCode::Home => self.decision_tags_selected = 0,
            KeyCode::End => self.decision_tags_selected = len - 1,
            KeyCode::Char(' ') => self.toggle_decision_tag(selected),
            _ => {}
        }
    }

    /// Up/Down walk a visibility checklist, Space flips the focused row.
    fn input_visibility(
        rows: &mut [ProjectVisibility],
        cursor: &mut usize,
        key: ratatui::crossterm::event::KeyEvent,
    ) {
        use ratatui::crossterm::event::KeyCode;
        let len = rows.len();
        if len == 0 {
            return;
        }
        let selected = (*cursor).min(len - 1);
        match key.code {
            KeyCode::Up => *cursor = selected.saturating_sub(1),
            KeyCode::Down => *cursor = (selected + 1).min(len - 1),
            KeyCode::Home => *cursor = 0,
            KeyCode::End => *cursor = len - 1,
            KeyCode::Char(' ') => {
                let row = &mut rows[selected];
                row.visible = !row.visible;
            }
            _ => {}
        }
    }

    /// Up/Down walk the backend list; Shift/Ctrl+Up/Down (or K/J) carry the
    /// focused backend one place up or down; Space hides or shows it.
    fn input_backend_order(&mut self, key: ratatui::crossterm::event::KeyEvent) {
        use ratatui::crossterm::event::{KeyCode, KeyModifiers};
        let len = self.backend_order.len();
        if len == 0 {
            return;
        }
        let selected = self.backend_order_selected.min(len - 1);
        let carry = key
            .modifiers
            .intersects(KeyModifiers::SHIFT | KeyModifiers::CONTROL);
        let target = match key.code {
            KeyCode::Up if carry => selected.checked_sub(1),
            KeyCode::Char('K') => selected.checked_sub(1),
            KeyCode::Down if carry => Some(selected + 1).filter(|next| *next < len),
            KeyCode::Char('J') => Some(selected + 1).filter(|next| *next < len),
            KeyCode::Up => {
                self.backend_order_selected = selected.saturating_sub(1);
                return;
            }
            KeyCode::Down => {
                self.backend_order_selected = (selected + 1).min(len - 1);
                return;
            }
            KeyCode::Home => {
                self.backend_order_selected = 0;
                return;
            }
            KeyCode::End => {
                self.backend_order_selected = len - 1;
                return;
            }
            KeyCode::Char(' ') => {
                let name = &self.backend_order[selected];
                if let Some(index) = self.hidden_backends.iter().position(|n| n == name) {
                    self.hidden_backends.remove(index);
                } else {
                    self.hidden_backends.push(name.clone());
                }
                return;
            }
            _ => None,
        };
        if let Some(target) = target {
            self.backend_order.swap(selected, target);
            self.backend_order_selected = target;
        }
    }

    /// Providers the Limits checklist leaves unticked.
    pub fn hidden_limit_providers(&self) -> Vec<String> {
        self.limits_visibility
            .iter()
            .filter(|row| !row.visible)
            .map(|row| row.id.clone())
            .collect()
    }

    /// Ids of the projects the checklist leaves unticked.
    pub fn hidden_project_ids(&self) -> Vec<String> {
        self.project_visibility
            .iter()
            .filter(|row| !row.visible)
            .map(|row| row.id.clone())
            .collect()
    }

    pub fn capture_initial_values(&mut self) {
        self.initial_values = Some(self.editable_signature());
    }

    pub fn is_dirty(&self) -> bool {
        self.initial_values
            .as_ref()
            .is_some_and(|initial| initial != &self.editable_signature())
    }

    pub fn select_option(&mut self, field: DialogField, index: usize) {
        if field == DialogField::ProjectVisibility {
            if let Some(row) = self.project_visibility.get_mut(index) {
                row.visible = !row.visible;
                self.project_visibility_selected = index;
            }
            return;
        }
        if field == DialogField::LimitsVisibility {
            if let Some(row) = self.limits_visibility.get_mut(index) {
                row.visible = !row.visible;
                self.limits_visibility_selected = index;
            }
            return;
        }
        if field == DialogField::DecisionList {
            // The click position is a visual row: 0 is "New decision", and
            // the rest are filtered rules.
            if index < self.decision_list_len() {
                self.decision_selected = index;
            }
            return;
        }
        if field == DialogField::DecisionTags {
            self.toggle_decision_tag(index);
            self.decision_tags_selected = index;
            return;
        }
        if field == DialogField::BackendOrder {
            if index < self.backend_order.len() {
                self.backend_order_selected = index;
            }
            return;
        }
        if let Some(kind) = selector_kind(field) {
            let len = self.selection_len_for(field, kind);
            if len > 0 {
                // Picking anything clears the "filter matched nothing" state,
                // even when the pick lands on the already-selected option.
                self.filter_error = None;
                let selected = index.min(len - 1);
                if self.selection_value_for(field, kind) == selected {
                    return;
                }
                *self.selection_mut_for(field, kind) = selected;
                self.apply_selection_for(field, kind);
                self.error = None;
            }
        }
    }

    /// Filter text typed into a selector, or `None` when the selector has no
    /// filter row. Effort, agent, theme and the sort selectors are deliberately
    /// left out: their lists are short and fixed, so a filter row would cost a
    /// line of the dialog without ever saving a keystroke.
    pub fn field_filter(&self, field: DialogField) -> Option<&str> {
        match field {
            DialogField::Backend => Some(self.backend_filter.as_str()),
            DialogField::Model => Some(self.model_filter.as_str()),
            DialogField::ChainTo => Some(self.chain_filter.as_str()),
            DialogField::DesignerBackend => Some(self.designer.backend_filter.as_str()),
            DialogField::PromptmaxBackend => Some(self.promptmax.backend_filter.as_str()),
            DialogField::DesignerModel => Some(self.designer.model_filter.as_str()),
            DialogField::PromptmaxModel => Some(self.promptmax.model_filter.as_str()),
            DialogField::ReviewerBackend => Some(self.reviewer.backend_filter.as_str()),
            DialogField::ArbiterBackend => Some(self.arbiter.backend_filter.as_str()),
            DialogField::ReviewerModel => Some(self.reviewer.model_filter.as_str()),
            DialogField::ArbiterModel => Some(self.arbiter.model_filter.as_str()),
            DialogField::SubInvestigation
            | DialogField::SubImplementation
            | DialogField::SubFix
            | DialogField::SubReview
            | DialogField::ExecutorMiddle1
            | DialogField::ExecutorMiddle2
            | DialogField::ExecutorMiddle3
            | DialogField::ExecutorCheap1
            | DialogField::ExecutorCheap2
            | DialogField::ExecutorCheap3 => {
                Some(self.executor_filters[executor_slot_index(field)].as_str())
            }
            _ => None,
        }
    }

    fn field_filter_mut(&mut self, field: DialogField) -> Option<&mut String> {
        match field {
            DialogField::Backend => Some(&mut self.backend_filter),
            DialogField::Model => Some(&mut self.model_filter),
            DialogField::ChainTo => Some(&mut self.chain_filter),
            DialogField::DesignerBackend => Some(&mut self.designer.backend_filter),
            DialogField::PromptmaxBackend => Some(&mut self.promptmax.backend_filter),
            DialogField::DesignerModel => Some(&mut self.designer.model_filter),
            DialogField::PromptmaxModel => Some(&mut self.promptmax.model_filter),
            DialogField::ReviewerBackend => Some(&mut self.reviewer.backend_filter),
            DialogField::ArbiterBackend => Some(&mut self.arbiter.backend_filter),
            DialogField::ReviewerModel => Some(&mut self.reviewer.model_filter),
            DialogField::ArbiterModel => Some(&mut self.arbiter.model_filter),
            DialogField::SubInvestigation
            | DialogField::SubImplementation
            | DialogField::SubFix
            | DialogField::SubReview
            | DialogField::ExecutorMiddle1
            | DialogField::ExecutorMiddle2
            | DialogField::ExecutorMiddle3
            | DialogField::ExecutorCheap1
            | DialogField::ExecutorCheap2
            | DialogField::ExecutorCheap3 => {
                Some(&mut self.executor_filters[executor_slot_index(field)])
            }
            _ => None,
        }
    }

    pub fn options_for(&self, field: DialogField) -> &[SelectOption] {
        match field {
            DialogField::Backend => &self.backend_options,
            DialogField::Model => &self.model_options,
            DialogField::Effort => &self.effort_options,
            DialogField::Agent => &self.agent_options,
            DialogField::ChainTo => &self.chain_options,
            DialogField::TargetStatus => &self.status_options,
            DialogField::Theme => &self.theme_options,
            DialogField::TaskSort => &self.task_sort_options,
            DialogField::ProjectSort => &self.project_sort_options,
            DialogField::DesignerBackend => &self.designer.backend_options,
            DialogField::PromptmaxBackend => &self.promptmax.backend_options,
            DialogField::DesignerModel => &self.designer.model_options,
            DialogField::PromptmaxModel => &self.promptmax.model_options,
            DialogField::DesignerEffort => &self.designer.effort_options,
            DialogField::PromptmaxEffort => &self.promptmax.effort_options,
            DialogField::DesignerAgent => &self.designer.agent_options,
            DialogField::PromptmaxAgent => &self.promptmax.agent_options,
            DialogField::ReviewerBackend => &self.reviewer.backend_options,
            DialogField::ArbiterBackend => &self.arbiter.backend_options,
            DialogField::ReviewerModel => &self.reviewer.model_options,
            DialogField::ArbiterModel => &self.arbiter.model_options,
            DialogField::ReviewerEffort => &self.reviewer.effort_options,
            DialogField::ArbiterEffort => &self.arbiter.effort_options,
            DialogField::ReviewerAgent => &self.reviewer.agent_options,
            DialogField::ArbiterAgent => &self.arbiter.agent_options,
            DialogField::ReviewerOnChanges => &self.reviewer_on_changes_options,
            DialogField::SubInvestigation
            | DialogField::SubImplementation
            | DialogField::SubFix
            | DialogField::SubReview
            | DialogField::ExecutorMiddle1
            | DialogField::ExecutorMiddle2
            | DialogField::ExecutorMiddle3
            | DialogField::ExecutorCheap1
            | DialogField::ExecutorCheap2
            | DialogField::ExecutorCheap3 => &self.executor_slot_options,
            _ => &[],
        }
    }

    /// Option indices the selector currently shows. Identical to `0..len` for
    /// selectors without a filter row.
    pub fn visible_options(&self, field: DialogField) -> Vec<usize> {
        match self.field_filter(field) {
            Some(filter) => filtered_indices(self.options_for(field), filter),
            None => match selector_kind(field) {
                Some(kind) => (0..self.selection_len_for(field, kind)).collect(),
                None => Vec::new(),
            },
        }
    }

    /// Plain Enter inside a form field: commit whatever is focused and report
    /// whether focus should advance. A filtered selector with no matches keeps
    /// focus and paints the section red instead.
    pub fn enter_field(&mut self) -> bool {
        let field = self.active_field();
        let Some(kind) = selector_kind(field) else {
            return true;
        };
        if self.field_filter(field).is_some() {
            let visible = self.visible_options(field);
            let Some(first) = visible.first().copied() else {
                // An empty list is only an error when the filter is what
                // emptied it; a selector with nothing to offer at all just
                // hands focus on rather than trapping it.
                if self.options_for(field).is_empty() {
                    self.filter_error = None;
                    return true;
                }
                self.filter_error = Some(field);
                return false;
            };
            if !visible.contains(&self.selection_value_for(field, kind)) {
                *self.selection_mut_for(field, kind) = first;
                self.apply_selection_for(field, kind);
            }
        }
        self.filter_error = None;
        true
    }

    /// Re-point the selection after the filter text changed. The selection is
    /// only moved when it scrolled out of the filtered list, so narrowing down
    /// to a single match leaves that match selected and ready for Enter.
    fn sync_filtered_selection(&mut self, kind: SelectorKind, field: DialogField) {
        self.filter_error = None;
        let visible = self.visible_options(field);
        let Some(first) = visible.first().copied() else {
            return;
        };
        if visible.contains(&self.selection_value_for(field, kind)) {
            return;
        }
        *self.selection_mut_for(field, kind) = first;
        self.apply_selection_for(field, kind);
    }

    pub fn input(&mut self, key: ratatui::crossterm::event::KeyEvent) {
        let field = self.active_field();
        if let Some(SubPopup::Decision(popup)) = self.sub_popup.as_mut() {
            popup.input(field, key);
            self.error = None;
            return;
        }
        let before = self.editable_signature();
        if !self.field_enabled(field) {
            return;
        }
        match field {
            DialogField::Title => input_single_line(&mut self.title, key),
            DialogField::Description => {
                if !super::app::apply_word_edit(&mut self.description, key) {
                    super::app::input_multiline(&mut self.description, key);
                }
            }
            DialogField::SubagentInstructions => {
                if !super::app::apply_word_edit(&mut self.subagent_instructions, key) {
                    super::app::input_multiline(&mut self.subagent_instructions, key);
                }
            }
            DialogField::Backend => self.input_select(key, SelectorKind::Backend),
            DialogField::Model => self.input_select(key, SelectorKind::Model),
            DialogField::Effort => self.input_select(key, SelectorKind::Effort),
            DialogField::Agent => self.input_select(key, SelectorKind::Agent),
            DialogField::AgentRole => {
                cycle_text(&mut self.role, &["executor", "orchestrator", "auto"], key)
            }
            DialogField::SubagentModel => cycle_text(
                &mut self.subagent_model,
                &["same", "executor_middle", "executor_cheap"],
                key,
            ),
            DialogField::ChainTo => self.input_select(key, SelectorKind::ChainTo),
            DialogField::PlannedLaunch => toggle_on_space(&mut self.planned_launch, key),
            DialogField::LaunchTime => input_single_line(&mut self.launch_time, key),
            DialogField::Permission => {
                use ratatui::crossterm::event::KeyCode;
                if matches!(
                    key.code,
                    KeyCode::Char(' ') | KeyCode::Left | KeyCode::Right
                ) {
                    let n = self.permission_choices.len();
                    let i = self
                        .permission_choices
                        .iter()
                        .position(|p| p == &self.permission)
                        .unwrap_or(0);
                    let delta = if key.code == KeyCode::Left { n - 1 } else { 1 };
                    self.permission = self.permission_choices[(i + delta) % n].clone();
                }
            }
            DialogField::Silence => toggle_on_space(&mut self.silence, key),
            DialogField::AgentSettings
            | DialogField::DesignerAgentSettings
            | DialogField::PromptmaxAgentSettings
            | DialogField::ReviewerAgentSettings
            | DialogField::ArbiterAgentSettings
            | DialogField::TaskOptions => {}
            DialogField::Links => {
                if key.code == ratatui::crossterm::event::KeyCode::Char(' ') {
                    self.clear_links();
                }
            }
            DialogField::Runner => {
                use ratatui::crossterm::event::KeyCode;
                if matches!(
                    key.code,
                    KeyCode::Char(' ') | KeyCode::Left | KeyCode::Right
                ) {
                    let settings = matches!(self.modal, Modal::Settings | Modal::GlobalSettings);
                    let choices = [
                        None,
                        Some(Runner::Auto),
                        Some(Runner::Server),
                        Some(Runner::Here),
                        Some(Runner::Laptop),
                        Some(Runner::Mobile),
                    ];
                    let choices = if matches!(self.modal, Modal::GlobalSettings) {
                        &choices[1..4]
                    } else if settings {
                        &choices[1..]
                    } else {
                        &choices[..]
                    };
                    let current = choices.iter().position(|v| *v == self.runner).unwrap_or(0);
                    let delta = if key.code == KeyCode::Left {
                        choices.len() - 1
                    } else {
                        1
                    };
                    self.runner = choices[(current + delta) % choices.len()].clone();
                }
            }
            DialogField::ArchiveRetentionDays => {
                input_single_line(&mut self.archive_retention_days, key)
            }
            DialogField::DecisionStaleDays => input_single_line(&mut self.decision_stale_days, key),
            DialogField::SpawnMaxDepth => input_single_line(&mut self.spawn_max_depth, key),
            DialogField::SpawnMaxChildren => input_single_line(&mut self.spawn_max_children, key),
            DialogField::SubagentMaxParallel => {
                input_single_line(&mut self.subagent_max_parallel, key)
            }
            DialogField::UseOrchestrator => toggle_on_space(&mut self.use_orchestrator, key),
            DialogField::UsePromptmax => toggle_on_space(&mut self.use_promptmax, key),
            DialogField::UseDesigner => toggle_on_space(&mut self.use_designer, key),
            DialogField::UseReviewer => toggle_on_space(&mut self.use_reviewer, key),
            DialogField::EscapeToProjects => {
                if key.code == ratatui::crossterm::event::KeyCode::Char(' ') {
                    self.escape_to_projects = !self.escape_to_projects;
                }
            }
            DialogField::UpdateCheckOnOpen => {
                if key.code == ratatui::crossterm::event::KeyCode::Char(' ') {
                    self.update_check_on_open = !self.update_check_on_open;
                }
            }
            DialogField::ProjectSort => self.input_select(key, SelectorKind::ProjectSort),
            DialogField::ProjectVisibility => Self::input_visibility(
                &mut self.project_visibility,
                &mut self.project_visibility_selected,
                key,
            ),
            DialogField::LimitsVisibility => Self::input_visibility(
                &mut self.limits_visibility,
                &mut self.limits_visibility_selected,
                key,
            ),
            DialogField::DecisionList => self.input_decision_list(key),
            DialogField::DecisionTags => self.input_decision_tags(key),
            DialogField::BackendOrder => self.input_backend_order(key),
            DialogField::SyncPanel => self.sync.input(key),
            DialogField::PurgeData => {
                if key.code == ratatui::crossterm::event::KeyCode::Char(' ') {
                    self.purge_data = !self.purge_data;
                }
            }
            DialogField::TargetStatus => self.input_select(key, SelectorKind::TargetStatus),
            DialogField::MessageKind => self.input_select(key, SelectorKind::MessageKind),
            DialogField::Question => self.input_select(key, SelectorKind::Question),
            DialogField::Variant => self.input_select(key, SelectorKind::Variant),
            DialogField::Answer => {
                if !super::app::apply_word_edit(&mut self.answer, key) {
                    super::app::input_multiline(&mut self.answer, key);
                }
            }
            DialogField::Theme => self.input_select(key, SelectorKind::Theme),
            DialogField::TaskSort => self.input_select(key, SelectorKind::TaskSort),
            DialogField::FollowHyprlandTheme => {
                toggle_on_space(&mut self.follow_hyprland_theme, key)
            }
            DialogField::HideKanbanMessages => toggle_on_space(&mut self.hide_kanban_messages, key),
            DialogField::DetailTabDiff => toggle_on_space(&mut self.detail_tab_diff, key),
            DialogField::QueueEnabled => toggle_on_space(&mut self.queue_enabled, key),
            DialogField::MaxRunningTotal => input_single_line(&mut self.max_running_total, key),
            DialogField::MaxRunningDesigner => {
                input_single_line(&mut self.max_running_designer, key)
            }
            DialogField::MaxRunningReviewer => {
                input_single_line(&mut self.max_running_reviewer, key)
            }
            DialogField::MaxRunningExecutor => {
                input_single_line(&mut self.max_running_executor, key)
            }
            DialogField::MaxRunningPerBackend => {
                super::app::input_multiline(&mut self.max_running_per_backend, key);
            }
            DialogField::MaxRunningPerBackendModel => {
                self.maybe_prefix_backend_model_cap(&key);
                super::app::input_multiline(&mut self.max_running_per_backend_model, key);
            }
            DialogField::AutoRestartEnabled => toggle_on_space(&mut self.auto_restart_enabled, key),
            DialogField::AutoRestartDelays => input_single_line(&mut self.auto_restart_delays, key),
            DialogField::DesignerEnabled => toggle_on_space(&mut self.designer_enabled, key),
            DialogField::PromptmaxEnabled => toggle_on_space(&mut self.promptmax_enabled, key),
            DialogField::PromptmaxMega => toggle_on_space(&mut self.promptmax_mega, key),
            DialogField::DesignerBackend => self.input_select(key, SelectorKind::Backend),
            DialogField::PromptmaxBackend => self.input_select(key, SelectorKind::Backend),
            DialogField::DesignerModel => self.input_select(key, SelectorKind::Model),
            DialogField::PromptmaxModel => self.input_select(key, SelectorKind::Model),
            DialogField::DesignerEffort => self.input_select(key, SelectorKind::Effort),
            DialogField::PromptmaxEffort => self.input_select(key, SelectorKind::Effort),
            DialogField::DesignerAgent => self.input_select(key, SelectorKind::Agent),
            DialogField::PromptmaxAgent => self.input_select(key, SelectorKind::Agent),
            DialogField::ReviewerEnabled => toggle_on_space(&mut self.reviewer_enabled, key),
            DialogField::ReviewerBackend => self.input_select(key, SelectorKind::Backend),
            DialogField::ArbiterBackend => self.input_select(key, SelectorKind::Backend),
            DialogField::ReviewerModel => self.input_select(key, SelectorKind::Model),
            DialogField::ArbiterModel => self.input_select(key, SelectorKind::Model),
            DialogField::ReviewerEffort => self.input_select(key, SelectorKind::Effort),
            DialogField::ArbiterEffort => self.input_select(key, SelectorKind::Effort),
            DialogField::ReviewerAgent => self.input_select(key, SelectorKind::Agent),
            DialogField::ArbiterAgent => self.input_select(key, SelectorKind::Agent),
            DialogField::ReviewerOnChanges => {
                self.input_select(key, SelectorKind::ReviewerOnChanges)
            }
            DialogField::ReviewerMaxRounds => input_single_line(&mut self.reviewer_max_rounds, key),
            DialogField::AutoModeEnabled => toggle_on_space(&mut self.auto_mode_enabled, key),
            DialogField::AutoModeArbiter => toggle_on_space(&mut self.auto_mode_arbiter, key),
            DialogField::AutoModeArbiterTimeout => {
                input_single_line(&mut self.auto_mode_arbiter_timeout, key)
            }
            DialogField::AutoModeMaxResolverRuns => {
                input_single_line(&mut self.auto_mode_max_resolver_runs, key)
            }
            DialogField::SubInvestigation
            | DialogField::SubImplementation
            | DialogField::SubFix
            | DialogField::SubReview
            | DialogField::ExecutorMiddle1
            | DialogField::ExecutorMiddle2
            | DialogField::ExecutorMiddle3
            | DialogField::ExecutorCheap1
            | DialogField::ExecutorCheap2
            | DialogField::ExecutorCheap3 => {
                self.input_select(key, SelectorKind::ExecutorSlot(executor_slot_index(field)));
            }
            DialogField::ExecutorWeekThreshold => {
                input_single_line(&mut self.executor_week_threshold, key)
            }
            DialogField::ExecutorFiveHourThreshold => {
                input_single_line(&mut self.executor_five_hour_threshold, key)
            }
            DialogField::IsolationStatus => {}
            DialogField::InheritAgent
            | DialogField::InheritLimits
            | DialogField::InheritCommon
            | DialogField::InheritTaskSort
            | DialogField::InheritDetailTab
            | DialogField::InheritPlacement
            | DialogField::InheritDesigner
            | DialogField::InheritReviewer
            | DialogField::InheritSubagents
            | DialogField::InheritExecutor => {
                if key.code == ratatui::crossterm::event::KeyCode::Char(' ')
                    && let Some(group) = inherit_checkbox_group(field)
                {
                    self.inherit.set(group, !self.inherit.get(group));
                }
            }
            DialogField::Confirm | DialogField::Cancel | DialogField::DecisionDelete => {
                // Buttons: Enter is handled by the app.
            }
            // Decision editor popup fields never reach the parent dispatch:
            // the popup branch above owns them while a popup is open.
            DialogField::DecisionTitle
            | DialogField::DecisionSummary
            | DialogField::DecisionBody
            | DialogField::DecisionReason
            | DialogField::DecisionTagList
            | DialogField::DecisionStatus => {}
        }
        if self.editable_signature() != before {
            self.error = None;
        }
    }

    /// Insert clipboard text into the focused field as one edit.
    ///
    /// Bracketed paste keeps the terminal from replaying the clipboard as
    /// keystrokes, where embedded tabs would hop between fields and newlines
    /// could trigger the focused button.
    /// Whether `paste` would insert into the focused field.
    pub fn accepts_paste(&self) -> bool {
        if self.active_field() == DialogField::SyncPanel {
            return self.sync.form.is_some();
        }
        matches!(
            self.active_field(),
            DialogField::Title
                | DialogField::Description
                | DialogField::SubagentInstructions
                | DialogField::Answer
                | DialogField::MaxRunningTotal
                | DialogField::MaxRunningDesigner
                | DialogField::MaxRunningReviewer
                | DialogField::MaxRunningExecutor
                | DialogField::MaxRunningPerBackend
                | DialogField::MaxRunningPerBackendModel
                | DialogField::AutoRestartDelays
                | DialogField::ReviewerMaxRounds
                | DialogField::AutoModeArbiterTimeout
                | DialogField::AutoModeMaxResolverRuns
                | DialogField::ArchiveRetentionDays
                | DialogField::DecisionStaleDays
                | DialogField::ExecutorWeekThreshold
                | DialogField::ExecutorFiveHourThreshold
                | DialogField::DecisionTitle
                | DialogField::DecisionSummary
                | DialogField::DecisionBody
                | DialogField::DecisionReason
                | DialogField::DecisionTagList
        )
    }

    pub fn paste(&mut self, text: &str) -> bool {
        if self.active_field() == DialogField::SyncPanel {
            if let Some(form) = &mut self.sync.form {
                form.fields[form.focus]
                    .1
                    .push_str(&sanitize_paste_text(text).replace(['\n', '\r'], " "));
                return true;
            }
            return false;
        }
        let field = self.active_field();
        if let Some(SubPopup::Decision(popup)) = self.sub_popup.as_mut() {
            let text = sanitize_paste_text(text);
            match field {
                DialogField::DecisionTitle => {
                    popup.title.insert_str(text.replace('\n', " "));
                }
                DialogField::DecisionSummary => {
                    popup.summary.insert_str(text.replace('\n', " "));
                }
                DialogField::DecisionTagList => {
                    popup.tags.insert_str(text.replace('\n', " "));
                }
                DialogField::DecisionBody => {
                    popup.body.insert_str(&text);
                }
                DialogField::DecisionReason => {
                    popup.reason.insert_str(&text);
                }
                _ => return false,
            }
            self.error = None;
            return true;
        }
        let before = self.editable_signature();
        let text = sanitize_paste_text(text);
        match field {
            DialogField::Title => {
                self.title.insert_str(text.replace('\n', " "));
            }
            DialogField::Description => {
                self.description.insert_str(&text);
            }
            DialogField::SubagentInstructions => {
                self.subagent_instructions.insert_str(&text);
            }
            DialogField::Answer => {
                self.answer.insert_str(&text);
            }
            DialogField::ArchiveRetentionDays => {
                self.archive_retention_days
                    .insert_str(text.replace('\n', " "));
            }
            DialogField::DecisionStaleDays => {
                self.decision_stale_days.insert_str(text.replace('\n', " "));
            }
            DialogField::MaxRunningTotal => {
                self.max_running_total.insert_str(text.replace('\n', " "));
            }
            DialogField::MaxRunningDesigner => {
                self.max_running_designer
                    .insert_str(text.replace('\n', " "));
            }
            DialogField::MaxRunningReviewer => {
                self.max_running_reviewer
                    .insert_str(text.replace('\n', " "));
            }
            DialogField::MaxRunningExecutor => {
                self.max_running_executor
                    .insert_str(text.replace('\n', " "));
            }
            DialogField::MaxRunningPerBackend => {
                self.max_running_per_backend.insert_str(&text);
            }
            DialogField::MaxRunningPerBackendModel => {
                self.prefix_backend_model_cap_if_empty();
                self.max_running_per_backend_model.insert_str(&text);
            }
            DialogField::AutoRestartDelays => {
                self.auto_restart_delays.insert_str(text.replace('\n', " "));
            }
            DialogField::ReviewerMaxRounds => {
                self.reviewer_max_rounds.insert_str(text.replace('\n', " "));
            }
            DialogField::AutoModeArbiterTimeout => {
                self.auto_mode_arbiter_timeout
                    .insert_str(text.replace('\n', " "));
            }
            DialogField::AutoModeMaxResolverRuns => {
                self.auto_mode_max_resolver_runs
                    .insert_str(text.replace('\n', " "));
            }
            DialogField::ExecutorWeekThreshold => {
                self.executor_week_threshold
                    .insert_str(text.replace('\n', " "));
            }
            DialogField::ExecutorFiveHourThreshold => {
                self.executor_five_hour_threshold
                    .insert_str(text.replace('\n', " "));
            }
            _ => return false,
        }
        if self.editable_signature() != before {
            self.error = None;
        }
        true
    }

    pub fn active_textarea_mut(&mut self) -> &mut TextArea<'static> {
        let field = self.active_field();
        if let Some(SubPopup::Decision(popup)) = self.sub_popup.as_mut() {
            return match field {
                DialogField::DecisionSummary => &mut popup.summary,
                DialogField::DecisionBody => &mut popup.body,
                DialogField::DecisionReason => &mut popup.reason,
                DialogField::DecisionTagList => &mut popup.tags,
                // The status line is not a textarea; the title is the same
                // stand-in every non-text field here already returns.
                _ => &mut popup.title,
            };
        }
        match field {
            DialogField::Title => &mut self.title,
            DialogField::Description => &mut self.description,
            DialogField::SubagentInstructions => &mut self.subagent_instructions,
            DialogField::Backend => &mut self.backend,
            DialogField::Model => &mut self.model,
            DialogField::Effort => &mut self.effort,
            DialogField::Agent => &mut self.agent,
            DialogField::ChainTo => &mut self.chain_to,
            DialogField::ArchiveRetentionDays => &mut self.archive_retention_days,
            DialogField::DecisionStaleDays => &mut self.decision_stale_days,
            DialogField::SpawnMaxDepth => &mut self.spawn_max_depth,
            DialogField::SpawnMaxChildren => &mut self.spawn_max_children,
            DialogField::SubagentMaxParallel => &mut self.subagent_max_parallel,
            DialogField::LaunchTime => &mut self.launch_time,
            DialogField::AgentSettings
            | DialogField::AgentRole
            | DialogField::SubagentModel
            | DialogField::DesignerAgentSettings
            | DialogField::PromptmaxAgentSettings
            | DialogField::ReviewerAgentSettings
            | DialogField::ArbiterAgentSettings
            | DialogField::TaskOptions
            | DialogField::Links
            | DialogField::Permission
            | DialogField::Silence
            | DialogField::Runner
            | DialogField::UseOrchestrator
            | DialogField::UsePromptmax
            | DialogField::UseDesigner
            | DialogField::UseReviewer
            | DialogField::PlannedLaunch
            | DialogField::EscapeToProjects
            | DialogField::UpdateCheckOnOpen
            | DialogField::ProjectVisibility
            | DialogField::LimitsVisibility
            | DialogField::DecisionList
            | DialogField::DecisionTags
            | DialogField::BackendOrder
            | DialogField::SyncPanel => &mut self.answer,
            DialogField::ProjectSort => &mut self.project_sort,
            DialogField::TargetStatus => &mut self.target_status,
            DialogField::MessageKind => &mut self.description,
            DialogField::Question | DialogField::Variant => &mut self.answer,
            DialogField::Answer => &mut self.answer,
            DialogField::Theme => &mut self.theme,
            DialogField::TaskSort => &mut self.task_sort,
            DialogField::FollowHyprlandTheme
            | DialogField::HideKanbanMessages
            | DialogField::DetailTabDiff => &mut self.answer,
            DialogField::MaxRunningTotal => &mut self.max_running_total,
            DialogField::MaxRunningDesigner => &mut self.max_running_designer,
            DialogField::MaxRunningReviewer => &mut self.max_running_reviewer,
            DialogField::MaxRunningExecutor => &mut self.max_running_executor,
            DialogField::MaxRunningPerBackend => &mut self.max_running_per_backend,
            DialogField::MaxRunningPerBackendModel => &mut self.max_running_per_backend_model,
            DialogField::AutoRestartDelays => &mut self.auto_restart_delays,
            DialogField::DesignerBackend => &mut self.designer.backend,
            DialogField::PromptmaxBackend => &mut self.promptmax.backend,
            DialogField::DesignerModel => &mut self.designer.model,
            DialogField::PromptmaxModel => &mut self.promptmax.model,
            DialogField::DesignerEffort => &mut self.designer.effort,
            DialogField::PromptmaxEffort => &mut self.promptmax.effort,
            DialogField::DesignerAgent => &mut self.designer.agent,
            DialogField::PromptmaxAgent => &mut self.promptmax.agent,
            DialogField::ReviewerBackend => &mut self.reviewer.backend,
            DialogField::ArbiterBackend => &mut self.arbiter.backend,
            DialogField::ReviewerModel => &mut self.reviewer.model,
            DialogField::ArbiterModel => &mut self.arbiter.model,
            DialogField::ReviewerEffort => &mut self.reviewer.effort,
            DialogField::ArbiterEffort => &mut self.arbiter.effort,
            DialogField::ReviewerAgent => &mut self.reviewer.agent,
            DialogField::ArbiterAgent => &mut self.arbiter.agent,
            DialogField::ReviewerOnChanges => &mut self.reviewer_on_changes,
            DialogField::ReviewerMaxRounds => &mut self.reviewer_max_rounds,
            DialogField::AutoModeArbiterTimeout => &mut self.auto_mode_arbiter_timeout,
            DialogField::AutoModeMaxResolverRuns => &mut self.auto_mode_max_resolver_runs,
            DialogField::ExecutorWeekThreshold => &mut self.executor_week_threshold,
            DialogField::ExecutorFiveHourThreshold => &mut self.executor_five_hour_threshold,
            DialogField::SubInvestigation
            | DialogField::SubImplementation
            | DialogField::SubFix
            | DialogField::SubReview
            | DialogField::ExecutorMiddle1
            | DialogField::ExecutorMiddle2
            | DialogField::ExecutorMiddle3
            | DialogField::ExecutorCheap1
            | DialogField::ExecutorCheap2
            | DialogField::ExecutorCheap3
            | DialogField::Confirm
            | DialogField::Cancel
            | DialogField::PurgeData
            | DialogField::QueueEnabled
            | DialogField::AutoRestartEnabled
            | DialogField::DesignerEnabled
            | DialogField::PromptmaxEnabled
            | DialogField::PromptmaxMega
            | DialogField::ReviewerEnabled
            | DialogField::AutoModeEnabled
            | DialogField::AutoModeArbiter
            | DialogField::IsolationStatus
            | DialogField::InheritAgent
            | DialogField::InheritLimits
            | DialogField::InheritCommon
            | DialogField::InheritTaskSort
            | DialogField::InheritDetailTab
            | DialogField::InheritPlacement
            | DialogField::InheritDesigner
            | DialogField::InheritReviewer
            | DialogField::InheritExecutor
            | DialogField::InheritSubagents
            | DialogField::DecisionTitle
            | DialogField::DecisionSummary
            | DialogField::DecisionBody
            | DialogField::DecisionReason
            | DialogField::DecisionTagList
            | DialogField::DecisionStatus
            | DialogField::DecisionDelete => &mut self.answer,
        }
    }

    pub fn set_backend_options(&mut self, options: Vec<SelectOption>) {
        self.backend_options = options;
        self.backend_selected =
            select_matching(&self.backend_options, self.backend_text().as_deref());
        self.apply_selection(SelectorKind::Backend);
    }

    pub fn set_model_options(&mut self, options: Vec<SelectOption>) {
        self.model_options = options;
        self.model_selected = select_matching(&self.model_options, self.model_text().as_deref());
        self.apply_selection(SelectorKind::Model);
        // The catalog can warm up while a filter is typed; keep the selection
        // inside whatever the filter now shows.
        self.sync_filtered_selection(SelectorKind::Model, DialogField::Model);
    }

    pub fn set_effort_options(&mut self, options: Vec<SelectOption>) {
        self.effort_options = options;
        self.effort_selected = select_matching(&self.effort_options, self.effort_text().as_deref());
        self.apply_selection(SelectorKind::Effort);
    }

    pub fn set_agent_options(&mut self, options: Vec<SelectOption>) {
        self.agent_options = options;
        self.agent_selected = select_matching(&self.agent_options, self.agent_text().as_deref());
        self.apply_selection(SelectorKind::Agent);
    }

    pub fn set_chain_options(&mut self, options: Vec<SelectOption>) {
        self.chain_options = options;
        self.chain_selected = select_matching(&self.chain_options, self.chain_text().as_deref());
        self.apply_selection(SelectorKind::ChainTo);
        self.sync_filtered_selection(SelectorKind::ChainTo, DialogField::ChainTo);
    }

    pub fn set_status_options(&mut self, options: Vec<SelectOption>, current: Option<&str>) {
        self.status_options = options;
        self.status_selected = select_matching(&self.status_options, current);
        self.apply_selection(SelectorKind::TargetStatus);
    }

    pub fn set_theme_options(&mut self, options: Vec<SelectOption>) {
        self.theme_options = options;
        self.theme_selected = select_matching(&self.theme_options, self.theme_text().as_deref());
        self.apply_selection(SelectorKind::Theme);
    }

    pub fn set_task_sort_options(&mut self, options: Vec<SelectOption>) {
        self.task_sort_options = options;
        self.task_sort_selected =
            select_matching(&self.task_sort_options, self.task_sort_text().as_deref());
        self.apply_selection(SelectorKind::TaskSort);
    }

    pub fn set_project_sort_options(&mut self, options: Vec<SelectOption>) {
        self.project_sort_options = options;
        self.project_sort_selected = select_matching(
            &self.project_sort_options,
            self.project_sort_text().as_deref(),
        );
        self.apply_selection(SelectorKind::ProjectSort);
    }

    pub fn set_backend_options_for(&mut self, slot: AgentSlot, options: Vec<SelectOption>) {
        match slot {
            AgentSlot::Primary => self.set_backend_options(options),
            AgentSlot::Designer
            | AgentSlot::Promptmax
            | AgentSlot::Reviewer
            | AgentSlot::Arbiter => {
                let current = self.backend_text_for(slot);
                let picker = self.picker_mut(slot).expect("role picker");
                picker.backend_options = options;
                picker.backend_selected =
                    select_matching(&picker.backend_options, current.as_deref());
                let field = match slot {
                    AgentSlot::Designer => DialogField::DesignerBackend,
                    AgentSlot::Promptmax => DialogField::PromptmaxBackend,
                    AgentSlot::Reviewer => DialogField::ReviewerBackend,
                    AgentSlot::Arbiter => DialogField::ArbiterBackend,
                    AgentSlot::Primary => unreachable!(),
                };
                self.apply_selection_for(field, SelectorKind::Backend);
                self.sync_filtered_selection(SelectorKind::Backend, field);
            }
        }
    }

    pub fn set_model_options_for(&mut self, slot: AgentSlot, options: Vec<SelectOption>) {
        match slot {
            AgentSlot::Primary => self.set_model_options(options),
            AgentSlot::Designer
            | AgentSlot::Promptmax
            | AgentSlot::Reviewer
            | AgentSlot::Arbiter => {
                let current = self.model_text_for(slot);
                let picker = self.picker_mut(slot).expect("role picker");
                picker.model_options = options;
                picker.model_selected = select_matching(&picker.model_options, current.as_deref());
                let field = match slot {
                    AgentSlot::Designer => DialogField::DesignerModel,
                    AgentSlot::Promptmax => DialogField::PromptmaxModel,
                    AgentSlot::Reviewer => DialogField::ReviewerModel,
                    AgentSlot::Arbiter => DialogField::ArbiterModel,
                    AgentSlot::Primary => unreachable!(),
                };
                self.apply_selection_for(field, SelectorKind::Model);
                self.sync_filtered_selection(SelectorKind::Model, field);
            }
        }
    }

    pub fn set_effort_options_for(&mut self, slot: AgentSlot, options: Vec<SelectOption>) {
        match slot {
            AgentSlot::Primary => self.set_effort_options(options),
            AgentSlot::Designer
            | AgentSlot::Promptmax
            | AgentSlot::Reviewer
            | AgentSlot::Arbiter => {
                let current = self.effort_text_for(slot);
                let picker = self.picker_mut(slot).expect("role picker");
                picker.effort_options = options;
                picker.effort_selected =
                    select_matching(&picker.effort_options, current.as_deref());
                let field = match slot {
                    AgentSlot::Designer => DialogField::DesignerEffort,
                    AgentSlot::Promptmax => DialogField::PromptmaxEffort,
                    AgentSlot::Reviewer => DialogField::ReviewerEffort,
                    AgentSlot::Arbiter => DialogField::ArbiterEffort,
                    AgentSlot::Primary => unreachable!(),
                };
                self.apply_selection_for(field, SelectorKind::Effort);
            }
        }
    }

    pub fn set_agent_options_for(&mut self, slot: AgentSlot, options: Vec<SelectOption>) {
        match slot {
            AgentSlot::Primary => self.set_agent_options(options),
            AgentSlot::Designer
            | AgentSlot::Promptmax
            | AgentSlot::Reviewer
            | AgentSlot::Arbiter => {
                let current = self.agent_text_for(slot);
                let picker = self.picker_mut(slot).expect("role picker");
                picker.agent_options = options;
                picker.agent_selected = select_matching(&picker.agent_options, current.as_deref());
                let field = match slot {
                    AgentSlot::Designer => DialogField::DesignerAgent,
                    AgentSlot::Promptmax => DialogField::PromptmaxAgent,
                    AgentSlot::Reviewer => DialogField::ReviewerAgent,
                    AgentSlot::Arbiter => DialogField::ArbiterAgent,
                    AgentSlot::Primary => unreachable!(),
                };
                self.apply_selection_for(field, SelectorKind::Agent);
            }
        }
    }

    pub fn set_reviewer_on_changes_options(&mut self, options: Vec<SelectOption>) {
        self.reviewer_on_changes_options = options;
        self.reviewer_on_changes_selected = select_matching(
            &self.reviewer_on_changes_options,
            non_empty(textarea_text(&self.reviewer_on_changes)).as_deref(),
        );
        self.apply_selection_for(
            DialogField::ReviewerOnChanges,
            SelectorKind::ReviewerOnChanges,
        );
    }

    pub fn reviewer_on_changes_text(&self) -> Option<String> {
        non_empty(textarea_text(&self.reviewer_on_changes))
    }

    /// The `<backend>/<model>` a pool slot currently points at, or `None`
    /// for the leading `— none —` option.
    pub fn executor_slot_value(&self, index: usize) -> Option<String> {
        let selected = self.executor_selected.get(index).copied().unwrap_or(0);
        self.executor_slot_options
            .get(selected)
            .and_then(|option| option.value.clone())
    }

    pub fn set_executor_slot_options(&mut self, options: Vec<SelectOption>) {
        let len = options.len();
        self.executor_slot_options = options;
        for selected in &mut self.executor_selected {
            *selected = (*selected).min(len.saturating_sub(1));
        }
    }

    pub fn executor_week_threshold_text(&self) -> Option<String> {
        non_empty(textarea_text(&self.executor_week_threshold))
    }

    pub fn executor_five_hour_threshold_text(&self) -> Option<String> {
        non_empty(textarea_text(&self.executor_five_hour_threshold))
    }

    fn maybe_prefix_backend_model_cap(&mut self, key: &ratatui::crossterm::event::KeyEvent) {
        use ratatui::crossterm::event::{KeyCode, KeyModifiers};
        let KeyCode::Char(_) = key.code else {
            return;
        };
        if key.modifiers.contains(KeyModifiers::CONTROL)
            || key.modifiers.contains(KeyModifiers::ALT)
        {
            return;
        }
        self.prefix_backend_model_cap_if_empty();
    }

    fn prefix_backend_model_cap_if_empty(&mut self) {
        if !textarea_text(&self.max_running_per_backend_model).is_empty() {
            return;
        }
        let Some(backend) = self.backend_text() else {
            return;
        };
        *self.max_running_per_backend_model = TextArea::new(vec![format!("{backend}/")]);
        // Place the cursor after the prefix so the next keystroke appends the model id.
        self.max_running_per_backend_model
            .move_cursor(ratatui_textarea::CursorMove::End);
    }

    pub fn title_text(&self) -> String {
        textarea_text(&self.title)
    }

    pub fn description_text(&self) -> String {
        textarea_text(&self.description)
    }

    pub fn backend_text(&self) -> Option<String> {
        non_empty(textarea_text(&self.backend))
    }

    pub fn model_text(&self) -> Option<String> {
        non_empty(textarea_text(&self.model))
    }

    pub fn effort_text(&self) -> Option<String> {
        non_empty(textarea_text(&self.effort))
    }

    pub fn agent_text(&self) -> Option<String> {
        non_empty(textarea_text(&self.agent))
    }

    pub fn chain_text(&self) -> Option<String> {
        non_empty(textarea_text(&self.chain_to))
    }

    /// The Links button: drop the chain and the orchestrator's dependency
    /// edges together. Nothing is written until Save.
    pub fn clear_links(&mut self) {
        self.chain_selected = select_matching(&self.chain_options, None);
        *self.chain_to = one_line("");
        self.chain_filter.clear();
        if !self.depends_on.is_empty() {
            self.depends_on.clear();
            self.depends_on_cleared = true;
        }
    }

    pub fn launch_time_text(&self) -> String {
        textarea_text(&self.launch_time)
    }

    pub fn target_text(&self) -> String {
        textarea_text(&self.target_status)
    }

    pub fn theme_text(&self) -> Option<String> {
        non_empty(textarea_text(&self.theme))
    }

    pub fn task_sort_text(&self) -> Option<String> {
        non_empty(textarea_text(&self.task_sort))
    }

    pub fn project_sort_text(&self) -> Option<String> {
        non_empty(textarea_text(&self.project_sort))
    }

    pub fn answer_text(&self) -> String {
        let custom = textarea_text(&self.answer);
        if !custom.trim().is_empty() {
            return custom;
        }
        self.selected_variant().unwrap_or_default()
    }

    pub fn selected_question_ref(&self) -> Option<QuestionRef> {
        match &self.modal {
            Modal::AnswerQuestion { questions, .. } => questions
                .get(
                    self.question_selected
                        .min(questions.len().saturating_sub(1)),
                )
                .map(|question| QuestionRef::MsgId(question.message_id.clone())),
            _ => None,
        }
    }

    fn input_select(&mut self, key: ratatui::crossterm::event::KeyEvent, kind: SelectorKind) {
        use ratatui::crossterm::event::{KeyCode, KeyModifiers};
        let field = self.active_field();
        match key.code {
            KeyCode::Up | KeyCode::Left => self.move_selection(kind, -1),
            KeyCode::Down | KeyCode::Right => self.move_selection(kind, 1),
            KeyCode::Char(character)
                if self.field_filter(field).is_some()
                    && !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                if let Some(filter) = self.field_filter_mut(field) {
                    filter.push(character);
                }
                self.sync_filtered_selection(kind, field);
            }
            KeyCode::Backspace if self.field_filter(field).is_some() => {
                if let Some(filter) = self.field_filter_mut(field) {
                    filter.pop();
                }
                self.sync_filtered_selection(kind, field);
            }
            KeyCode::Delete if self.field_filter(field).is_some() => {
                if let Some(filter) = self.field_filter_mut(field) {
                    filter.clear();
                }
                self.sync_filtered_selection(kind, field);
            }
            _ => {}
        }
    }

    /// Move within the options the selector currently shows, so a filtered
    /// list never steps onto a hidden entry.
    fn move_selection(&mut self, kind: SelectorKind, delta: isize) {
        let field = self.active_field();
        let visible = self.visible_options(field);
        if visible.is_empty() {
            return;
        }
        let selected = self.selection_value(kind);
        let position = visible.iter().position(|index| *index == selected);
        let next = match position {
            Some(position) => {
                let moved = if delta.is_negative() {
                    position.saturating_sub(delta.unsigned_abs())
                } else {
                    position
                        .saturating_add(delta as usize)
                        .min(visible.len() - 1)
                };
                visible[moved]
            }
            // The selection scrolled out of the filtered list; step back onto it.
            None => visible[0],
        };
        if next == selected {
            return;
        }
        *self.selection_mut(kind) = next;
        self.apply_selection(kind);
        self.filter_error = None;
    }

    fn selection_len_for(&self, field: DialogField, kind: SelectorKind) -> usize {
        if let Some(slot) = Self::agent_slot(field)
            && let Some(picker) = self.picker(slot)
        {
            return match kind {
                SelectorKind::Backend => picker.backend_options.len(),
                SelectorKind::Model => picker.model_options.len(),
                SelectorKind::Effort => picker.effort_options.len(),
                SelectorKind::Agent => picker.agent_options.len(),
                _ => 0,
            };
        }
        match kind {
            SelectorKind::Backend => self.backend_options.len(),
            SelectorKind::Model => self.model_options.len(),
            SelectorKind::Effort => self.effort_options.len(),
            SelectorKind::Agent => self.agent_options.len(),
            SelectorKind::ChainTo => self.chain_options.len(),
            SelectorKind::TargetStatus => self.status_options.len(),
            SelectorKind::MessageKind => MESSAGE_KIND_OPTIONS.len(),
            SelectorKind::Question => match &self.modal {
                Modal::AnswerQuestion { questions, .. } => questions.len(),
                _ => 0,
            },
            SelectorKind::Variant => self.current_variants().len() + 1,
            SelectorKind::Theme => self.theme_options.len(),
            SelectorKind::TaskSort => self.task_sort_options.len(),
            SelectorKind::ProjectSort => self.project_sort_options.len(),
            SelectorKind::ReviewerOnChanges => self.reviewer_on_changes_options.len(),
            SelectorKind::ExecutorSlot(_) => self.executor_slot_options.len(),
        }
    }

    fn selection_mut(&mut self, kind: SelectorKind) -> &mut usize {
        self.selection_mut_for(self.active_field(), kind)
    }

    fn selection_mut_for(&mut self, field: DialogField, kind: SelectorKind) -> &mut usize {
        if let Some(slot) = Self::agent_slot(field)
            && slot != AgentSlot::Primary
        {
            let picker = self.picker_mut(slot).expect("role picker");
            return match kind {
                SelectorKind::Backend => &mut picker.backend_selected,
                SelectorKind::Model => &mut picker.model_selected,
                SelectorKind::Effort => &mut picker.effort_selected,
                SelectorKind::Agent => &mut picker.agent_selected,
                _ => &mut picker.backend_selected,
            };
        }
        match kind {
            SelectorKind::Backend => &mut self.backend_selected,
            SelectorKind::Model => &mut self.model_selected,
            SelectorKind::Effort => &mut self.effort_selected,
            SelectorKind::Agent => &mut self.agent_selected,
            SelectorKind::ChainTo => &mut self.chain_selected,
            SelectorKind::TargetStatus => &mut self.status_selected,
            SelectorKind::MessageKind => &mut self.kind_selected,
            SelectorKind::Question => &mut self.question_selected,
            SelectorKind::Variant => self.variant_selected.get_or_insert(0),
            SelectorKind::Theme => &mut self.theme_selected,
            SelectorKind::TaskSort => &mut self.task_sort_selected,
            SelectorKind::ProjectSort => &mut self.project_sort_selected,
            SelectorKind::ReviewerOnChanges => &mut self.reviewer_on_changes_selected,
            SelectorKind::ExecutorSlot(index) => &mut self.executor_selected[index],
        }
    }

    fn selection_value(&self, kind: SelectorKind) -> usize {
        self.selection_value_for(self.active_field(), kind)
    }

    fn selection_value_for(&self, field: DialogField, kind: SelectorKind) -> usize {
        if let Some(slot) = Self::agent_slot(field)
            && let Some(picker) = self.picker(slot)
        {
            return match kind {
                SelectorKind::Backend => picker.backend_selected,
                SelectorKind::Model => picker.model_selected,
                SelectorKind::Effort => picker.effort_selected,
                SelectorKind::Agent => picker.agent_selected,
                _ => 0,
            };
        }
        match kind {
            SelectorKind::Backend => self.backend_selected,
            SelectorKind::Model => self.model_selected,
            SelectorKind::Effort => self.effort_selected,
            SelectorKind::Agent => self.agent_selected,
            SelectorKind::ChainTo => self.chain_selected,
            SelectorKind::TargetStatus => self.status_selected,
            SelectorKind::MessageKind => self.kind_selected,
            SelectorKind::Question => self.question_selected,
            SelectorKind::Variant => self.variant_selected.unwrap_or(0),
            SelectorKind::Theme => self.theme_selected,
            SelectorKind::TaskSort => self.task_sort_selected,
            SelectorKind::ProjectSort => self.project_sort_selected,
            SelectorKind::ReviewerOnChanges => self.reviewer_on_changes_selected,
            SelectorKind::ExecutorSlot(index) => self.executor_selected[index],
        }
    }

    fn apply_selection(&mut self, kind: SelectorKind) {
        self.apply_selection_for(self.active_field(), kind);
    }

    fn apply_selection_for(&mut self, field: DialogField, kind: SelectorKind) {
        if let Some(slot) = Self::agent_slot(field)
            && slot != AgentSlot::Primary
        {
            let picker = self.picker_mut(slot).expect("role picker");
            match kind {
                SelectorKind::Backend => {
                    let text = selected_value(&picker.backend_options, picker.backend_selected);
                    picker.backend = one_line(text.as_deref().unwrap_or(""));
                }
                SelectorKind::Model => {
                    let text = selected_value(&picker.model_options, picker.model_selected);
                    picker.model = one_line(text.as_deref().unwrap_or(""));
                }
                SelectorKind::Effort => {
                    let text = selected_value(&picker.effort_options, picker.effort_selected);
                    picker.effort = one_line(text.as_deref().unwrap_or(""));
                }
                SelectorKind::Agent => {
                    let text = selected_value(&picker.agent_options, picker.agent_selected);
                    picker.agent = one_line(text.as_deref().unwrap_or(""));
                }
                _ => {}
            }
            return;
        }
        match kind {
            SelectorKind::Backend => {
                let text = selected_value(&self.backend_options, self.backend_selected);
                *self.backend = one_line(text.as_deref().unwrap_or(""));
            }
            SelectorKind::Model => {
                let text = selected_value(&self.model_options, self.model_selected);
                *self.model = one_line(text.as_deref().unwrap_or(""));
            }
            SelectorKind::Effort => {
                let text = selected_value(&self.effort_options, self.effort_selected);
                *self.effort = one_line(text.as_deref().unwrap_or(""));
            }
            SelectorKind::Agent => {
                let text = selected_value(&self.agent_options, self.agent_selected);
                *self.agent = one_line(text.as_deref().unwrap_or(""));
            }
            SelectorKind::ChainTo => {
                let text = selected_value(&self.chain_options, self.chain_selected);
                *self.chain_to = one_line(text.as_deref().unwrap_or(""));
            }
            SelectorKind::TargetStatus => {
                let text = selected_value(&self.status_options, self.status_selected);
                *self.target_status = one_line(text.as_deref().unwrap_or(""));
            }
            // The kind lives in `kind_selected` itself; nothing to sync.
            SelectorKind::MessageKind => {}
            SelectorKind::Question => {
                self.variant_selected = None;
                *self.answer = TextArea::default();
            }
            SelectorKind::Variant => {
                if let Some(answer) = self.selected_variant() {
                    *self.answer = TextArea::new(vec![answer]);
                } else {
                    *self.answer = TextArea::default();
                }
            }
            SelectorKind::Theme => {
                let text = selected_value(&self.theme_options, self.theme_selected);
                *self.theme = one_line(text.as_deref().unwrap_or("dark"));
            }
            SelectorKind::TaskSort => {
                let text = selected_value(&self.task_sort_options, self.task_sort_selected);
                *self.task_sort = one_line(text.as_deref().unwrap_or("task_number"));
            }
            SelectorKind::ProjectSort => {
                let text = selected_value(&self.project_sort_options, self.project_sort_selected);
                *self.project_sort = one_line(text.as_deref().unwrap_or("name"));
            }
            SelectorKind::ReviewerOnChanges => {
                let text = selected_value(
                    &self.reviewer_on_changes_options,
                    self.reviewer_on_changes_selected,
                );
                *self.reviewer_on_changes = one_line(text.as_deref().unwrap_or("in_progress"));
            }
            // The slot selection is the value; nothing to sync.
            SelectorKind::ExecutorSlot(_) => {}
        }
    }

    fn current_variants(&self) -> &[String] {
        match &self.modal {
            Modal::AnswerQuestion { questions, .. } => questions
                .get(
                    self.question_selected
                        .min(questions.len().saturating_sub(1)),
                )
                .map(|question| question.variants.as_slice())
                .unwrap_or(&[]),
            _ => &[],
        }
    }

    fn selected_variant(&self) -> Option<String> {
        let selected = self.variant_selected?;
        if selected == 0 {
            return None;
        }
        self.current_variants().get(selected - 1).cloned()
    }

    fn editable_signature(&self) -> String {
        [
            raw_textarea_text(&self.title),
            raw_textarea_text(&self.description),
            raw_textarea_text(&self.subagent_instructions),
            raw_textarea_text(&self.backend),
            raw_textarea_text(&self.model),
            raw_textarea_text(&self.effort),
            raw_textarea_text(&self.agent),
            raw_textarea_text(&self.role),
            raw_textarea_text(&self.subagent_model),
            raw_textarea_text(&self.chain_to),
            self.depends_on.join(","),
            self.planned_launch.to_string(),
            raw_textarea_text(&self.launch_time),
            raw_textarea_text(&self.target_status),
            self.interactive.to_string(),
            self.permission.clone().unwrap_or_default(),
            self.silence.to_string(),
            format!("{:?}", self.runner),
            raw_textarea_text(&self.spawn_max_depth),
            raw_textarea_text(&self.spawn_max_children),
            raw_textarea_text(&self.subagent_max_parallel),
            self.use_orchestrator.to_string(),
            self.use_promptmax.to_string(),
            self.use_designer.to_string(),
            self.use_reviewer.to_string(),
            self.backend_selected.to_string(),
            self.model_selected.to_string(),
            self.effort_selected.to_string(),
            self.agent_selected.to_string(),
            self.chain_selected.to_string(),
            self.status_selected.to_string(),
            self.kind_selected.to_string(),
            self.question_selected.to_string(),
            self.variant_selected.unwrap_or_default().to_string(),
            raw_textarea_text(&self.answer),
            raw_textarea_text(&self.theme),
            self.theme_selected.to_string(),
            self.follow_hyprland_theme.to_string(),
            raw_textarea_text(&self.task_sort),
            self.task_sort_selected.to_string(),
            self.hide_kanban_messages.to_string(),
            self.detail_tab_diff.to_string(),
            self.escape_to_projects.to_string(),
            self.update_check_on_open.to_string(),
            raw_textarea_text(&self.archive_retention_days),
            raw_textarea_text(&self.decision_stale_days),
            raw_textarea_text(&self.project_sort),
            self.project_sort_selected.to_string(),
            self.project_visibility
                .iter()
                .map(|row| if row.visible { '1' } else { '0' })
                .collect(),
            self.limits_visibility
                .iter()
                .map(|row| if row.visible { '1' } else { '0' })
                .collect(),
            self.backend_order.join(","),
            self.hidden_backends.join(","),
            self.purge_data.to_string(),
            self.queue_enabled.to_string(),
            raw_textarea_text(&self.max_running_total),
            raw_textarea_text(&self.max_running_designer),
            raw_textarea_text(&self.max_running_reviewer),
            raw_textarea_text(&self.max_running_executor),
            raw_textarea_text(&self.max_running_per_backend),
            raw_textarea_text(&self.max_running_per_backend_model),
            self.auto_restart_enabled.to_string(),
            raw_textarea_text(&self.auto_restart_delays),
            self.designer_enabled.to_string(),
            self.promptmax_enabled.to_string(),
            self.promptmax_mega.to_string(),
            raw_textarea_text(&self.designer.backend),
            raw_textarea_text(&self.promptmax.backend),
            raw_textarea_text(&self.designer.model),
            raw_textarea_text(&self.promptmax.model),
            raw_textarea_text(&self.designer.effort),
            raw_textarea_text(&self.promptmax.effort),
            raw_textarea_text(&self.designer.agent),
            raw_textarea_text(&self.promptmax.agent),
            self.designer.backend_selected.to_string(),
            self.promptmax.backend_selected.to_string(),
            self.designer.model_selected.to_string(),
            self.promptmax.model_selected.to_string(),
            self.designer.effort_selected.to_string(),
            self.promptmax.effort_selected.to_string(),
            self.designer.agent_selected.to_string(),
            self.promptmax.agent_selected.to_string(),
            self.reviewer_enabled.to_string(),
            raw_textarea_text(&self.reviewer.backend),
            raw_textarea_text(&self.arbiter.backend),
            raw_textarea_text(&self.reviewer.model),
            raw_textarea_text(&self.arbiter.model),
            raw_textarea_text(&self.reviewer.effort),
            raw_textarea_text(&self.arbiter.effort),
            raw_textarea_text(&self.reviewer.agent),
            raw_textarea_text(&self.arbiter.agent),
            self.reviewer.backend_selected.to_string(),
            self.arbiter.backend_selected.to_string(),
            self.reviewer.model_selected.to_string(),
            self.arbiter.model_selected.to_string(),
            self.reviewer.effort_selected.to_string(),
            self.arbiter.effort_selected.to_string(),
            self.reviewer.agent_selected.to_string(),
            self.arbiter.agent_selected.to_string(),
            raw_textarea_text(&self.reviewer_on_changes),
            self.reviewer_on_changes_selected.to_string(),
            raw_textarea_text(&self.reviewer_max_rounds),
            self.auto_mode_enabled.to_string(),
            self.auto_mode_arbiter.to_string(),
            raw_textarea_text(&self.auto_mode_arbiter_timeout),
            raw_textarea_text(&self.auto_mode_max_resolver_runs),
            self.executor_selected
                .iter()
                .map(|index| index.to_string())
                .collect::<Vec<_>>()
                .join("\u{1f}"),
            self.executor_filters.join("\u{1f}"),
            raw_textarea_text(&self.executor_week_threshold),
            raw_textarea_text(&self.executor_five_hour_threshold),
            format!("{:?}", self.inherit),
        ]
        .join("\u{1f}")
    }
}

/// Which model slot (6-9 are child phases) a settings field edits. 0-2 are the
/// middle "smart" pool, 3-5 the cheap working pool; index order is priority.
pub(crate) fn executor_slot_index(field: DialogField) -> usize {
    match field {
        DialogField::ExecutorMiddle1 => 0,
        DialogField::ExecutorMiddle2 => 1,
        DialogField::ExecutorMiddle3 => 2,
        DialogField::ExecutorCheap1 => 3,
        DialogField::ExecutorCheap2 => 4,
        DialogField::ExecutorCheap3 => 5,
        DialogField::SubInvestigation => 6,
        DialogField::SubImplementation => 7,
        DialogField::SubFix => 8,
        DialogField::SubReview => 9,
        _ => 0,
    }
}

/// The editable rows of an agent popup. The persona row is not offered: opencode
/// launches `sisyphus` unless config or the task names another agent. The
/// primary agent always shows its role and subagent model.
fn agent_popup_fields(slot: AgentSlot, settings_fields: bool) -> &'static [DialogField] {
    let fields = agent_fields(slot);
    if settings_fields || slot == AgentSlot::Primary {
        // Primary drops the trailing Save/Cancel entries; the popup draws
        // those as buttons. Other settings popups keep the full slice.
        let end = if slot == AgentSlot::Primary {
            fields.len() - 2
        } else {
            fields.len()
        };
        &fields[..end]
    } else {
        &fields[..3]
    }
}

fn agent_fields(slot: AgentSlot) -> &'static [DialogField] {
    match slot {
        AgentSlot::Primary => &PRIMARY_AGENT_FIELDS,
        AgentSlot::Designer => &DESIGNER_AGENT_FIELDS,
        AgentSlot::Promptmax => &PROMPTMAX_AGENT_FIELDS,
        AgentSlot::Reviewer => &REVIEWER_AGENT_FIELDS,
        AgentSlot::Arbiter => &ARBITER_AGENT_FIELDS,
    }
}

#[derive(Debug, Clone, Copy)]
enum SelectorKind {
    Backend,
    Model,
    Effort,
    Agent,
    ChainTo,
    TargetStatus,
    MessageKind,
    Question,
    Variant,
    Theme,
    TaskSort,
    ProjectSort,
    ReviewerOnChanges,
    ExecutorSlot(usize),
}

fn selector_kind(field: DialogField) -> Option<SelectorKind> {
    match field {
        DialogField::Backend
        | DialogField::DesignerBackend
        | DialogField::PromptmaxBackend
        | DialogField::ReviewerBackend
        | DialogField::ArbiterBackend => Some(SelectorKind::Backend),
        DialogField::Model
        | DialogField::DesignerModel
        | DialogField::PromptmaxModel
        | DialogField::ReviewerModel
        | DialogField::ArbiterModel => Some(SelectorKind::Model),
        DialogField::Effort
        | DialogField::DesignerEffort
        | DialogField::PromptmaxEffort
        | DialogField::ReviewerEffort
        | DialogField::ArbiterEffort => Some(SelectorKind::Effort),
        DialogField::Agent
        | DialogField::DesignerAgent
        | DialogField::PromptmaxAgent
        | DialogField::ReviewerAgent
        | DialogField::ArbiterAgent => Some(SelectorKind::Agent),
        DialogField::ChainTo => Some(SelectorKind::ChainTo),
        DialogField::ReviewerOnChanges => Some(SelectorKind::ReviewerOnChanges),
        DialogField::SubInvestigation
        | DialogField::SubImplementation
        | DialogField::SubFix
        | DialogField::SubReview
        | DialogField::ExecutorMiddle1
        | DialogField::ExecutorMiddle2
        | DialogField::ExecutorMiddle3
        | DialogField::ExecutorCheap1
        | DialogField::ExecutorCheap2
        | DialogField::ExecutorCheap3 => {
            Some(SelectorKind::ExecutorSlot(executor_slot_index(field)))
        }
        DialogField::TargetStatus => Some(SelectorKind::TargetStatus),
        DialogField::MessageKind => Some(SelectorKind::MessageKind),
        DialogField::Question => Some(SelectorKind::Question),
        DialogField::Variant => Some(SelectorKind::Variant),
        DialogField::Theme => Some(SelectorKind::Theme),
        DialogField::TaskSort => Some(SelectorKind::TaskSort),
        DialogField::ProjectSort => Some(SelectorKind::ProjectSort),
        _ => None,
    }
}

/// Option indices whose label contains `filter`, case-insensitively. An empty
/// filter keeps every option, including the leading "Default …" entry.
pub(super) fn filtered_indices(options: &[SelectOption], filter: &str) -> Vec<usize> {
    let needle = filter.trim().to_lowercase();
    options
        .iter()
        .enumerate()
        .filter(|(_, option)| {
            needle.is_empty() || option.label.to_lowercase().contains(needle.as_str())
        })
        .map(|(index, _)| index)
        .collect()
}

thread_local! {
    /// Block-navigation state of the dialog being drawn, so the shared field
    /// widgets can tell a block picked from the outside from one being worked
    /// inside without threading it through every call.
    static RENDER_FOCUS: std::cell::Cell<(bool, bool)> = const { std::cell::Cell::new((false, true)) };
}

/// Whether a focused field shows its caret and coloured selection: always in
/// flat dialogs, only from inside the block in block-navigated ones.
fn shows_inside(focused: bool) -> bool {
    let (block_nav, editing) = RENDER_FOCUS.with(std::cell::Cell::get);
    if block_nav {
        focused && editing
    } else {
        focused
    }
}

/// Selection highlights stay coloured in flat dialogs; block-navigated ones
/// colour them only inside the focused block.
fn highlight_coloured(focused: bool) -> bool {
    let (block_nav, _) = RENDER_FOCUS.with(std::cell::Cell::get);
    !block_nav || shows_inside(focused)
}

/// A block being worked inside gets a thick border; one merely picked keeps
/// the plain focus border.
fn inside_border(block: Block<'static>, focused: bool) -> Block<'static> {
    let (block_nav, _) = RENDER_FOCUS.with(std::cell::Cell::get);
    if block_nav && shows_inside(focused) {
        block.border_type(ratatui::widgets::BorderType::Thick)
    } else {
        block
    }
}

pub fn render(frame: &mut Frame<'_>, app: &App, modal: &mut ModalState, area: Rect) -> Vec<Hitbox> {
    RENDER_FOCUS.with(|focus| focus.set((modal.block_navigation(), modal.is_editing())));
    let area = if frame.area().width < super::board::PORTRAIT_WIDTH {
        Rect {
            height: frame.area().height.saturating_sub(1),
            ..frame.area()
        }
    } else {
        area
    };
    frame.render_widget(Clear, area);
    let block = Block::default()
        .title(modal_title(&modal.modal))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(app.theme.focus))
        .style(Style::default().bg(app.theme.bg).fg(app.theme.fg));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut hitboxes = Vec::new();
    if modal.discard_confirm {
        render_discard_confirm(frame, app, modal, inner, &mut hitboxes);
        return hitboxes;
    }
    if modal.decision_delete_confirm {
        render_decision_delete_confirm(frame, app, modal, inner, &mut hitboxes);
        return hitboxes;
    }
    match &modal.modal {
        Modal::RunnerUnavailable {
            code,
            message,
            runner,
            other,
            ..
        } => {
            let label = |role| match role {
                crate::core::sync::NodeRole::Server => "сервер",
                crate::core::sync::NodeRole::Laptop => "ноут",
                crate::core::sync::NodeRole::Mobile => "телефон",
            };
            frame.render_widget(
                Paragraph::new(format!(
                    "{}\n{}",
                    sanitize_terminal_text(code),
                    sanitize_terminal_text(message)
                ))
                .wrap(Wrap { trim: false }),
                inner,
            );
            for (index, (text, field, button)) in [
                (
                    format!("Запустить на {}", label(*other)),
                    DialogField::Confirm,
                    ModalButton::Yes,
                ),
                (
                    format!("Ждать {} в очереди", label(*runner)),
                    DialogField::Variant,
                    ModalButton::Save,
                ),
                ("Отмена".into(), DialogField::Cancel, ModalButton::Cancel),
            ]
            .into_iter()
            .enumerate()
            {
                let row = Rect::new(
                    inner.x,
                    inner.y.saturating_add(4 + index as u16 * 2),
                    inner.width,
                    1,
                );
                frame.render_widget(
                    Paragraph::new(format!("[{text}]"))
                        .style(button_style(app, modal.active_field() == field)),
                    row,
                );
                hitboxes.push(Hitbox {
                    area: row,
                    action: HitAction::ModalButton(button),
                });
            }
        }
        Modal::NewTask { .. } | Modal::EditTask { .. } => {
            render_task_form(frame, app, modal, inner, &mut hitboxes)
        }
        Modal::MoveTask { task_id } => {
            render_move(frame, app, modal, inner, task_id, &mut hitboxes)
        }
        Modal::ContinueTask { task_id } => {
            render_move(frame, app, modal, inner, task_id, &mut hitboxes)
        }
        Modal::DeleteConfirm { task_id } => render_confirm(
            frame,
            app,
            modal,
            inner,
            "Delete permanently",
            task_id,
            &mut hitboxes,
        ),
        Modal::RevertConfirm { task_id } => {
            render_confirm(frame, app, modal, inner, "Revert", task_id, &mut hitboxes)
        }
        Modal::BulkConfirm { action, task_ids } => render_bulk_confirm(
            frame,
            app,
            modal,
            inner,
            *action,
            task_ids.len(),
            &mut hitboxes,
        ),
        Modal::KillSessionConfirm { session_id } => render_simple_confirm(
            frame,
            app,
            modal,
            inner,
            app.theme.err,
            vec![
                Line::from(format!(
                    "Kill session {}?",
                    sanitize_terminal_text(session_id)
                )),
                Line::from(
                    "Stops the agent process and closes the session. The task keeps its status.",
                ),
            ],
            &mut hitboxes,
        ),
        Modal::SubagentConfirm { task_id, action } => render_simple_confirm(
            frame,
            app,
            modal,
            inner,
            match action {
                SubagentAction::Merge => app.theme.ok,
                _ => app.theme.err,
            },
            vec![
                Line::from(format!(
                    "{} subagent {}?",
                    match action {
                        SubagentAction::Cancel => "Cancel",
                        SubagentAction::Merge => "Merge",
                        SubagentAction::Discard => "Discard",
                    },
                    sanitize_terminal_text(task_id)
                )),
                Line::from(match action {
                    SubagentAction::Cancel => "Kills its run; the parent is woken if it waits.",
                    SubagentAction::Merge => {
                        "Merges its branch into the parent's worktree, not the project."
                    }
                    SubagentAction::Discard => "Removes its worktree and branch.",
                }),
            ],
            &mut hitboxes,
        ),
        Modal::StopTaskConfirm { task_id } => render_simple_confirm(
            frame,
            app,
            modal,
            inner,
            app.theme.err,
            vec![
                Line::from(format!(
                    "Stop {} on its runner?",
                    sanitize_terminal_text(task_id)
                )),
                Line::from(
                    "The request is delivered through sync, including when the runner is offline.",
                ),
            ],
            &mut hitboxes,
        ),
        Modal::ContinuePublishedConfirm { task_id, node } => render_simple_confirm(
            frame,
            app,
            modal,
            inner,
            app.theme.warn,
            vec![
                Line::from(format!("Продолжить {task_id} на {node} с последнего WIP?")),
                Line::from(
                    "Исходный runner недоступен; неопубликованные изменения не перенесутся.",
                ),
                Line::from("Старая сессия не будет остановлена. Живая сессия не переносится."),
                Line::from("При двойном продолжении обе ветки сохранятся для выбора в Review."),
            ],
            &mut hitboxes,
        ),
        Modal::PurgeTrashedConfirm { name, .. } => render_simple_confirm(
            frame,
            app,
            modal,
            inner,
            app.theme.err,
            vec![
                Line::from(format!(
                    "Delete project {} from the trash for good?",
                    sanitize_terminal_text(name)
                )),
                Line::from("Its board, tasks and threads cannot be restored afterwards."),
            ],
            &mut hitboxes,
        ),
        Modal::EmptyTrashConfirm { count } => render_simple_confirm(
            frame,
            app,
            modal,
            inner,
            app.theme.err,
            vec![
                Line::from(format!("Delete all {count} trashed project(s) for good?")),
                Line::from("Nothing in the trash can be restored afterwards."),
            ],
            &mut hitboxes,
        ),
        Modal::RestoreConfirm { task_id } => render_simple_confirm(
            frame,
            app,
            modal,
            inner,
            app.theme.warn,
            vec![
                Line::from(format!(
                    "Restore task {} from Archive?",
                    sanitize_terminal_text(task_id)
                )),
                Line::from("The task returns to To Do and keeps its last session record."),
            ],
            &mut hitboxes,
        ),
        Modal::QuitConfirm { remaining, total } => render_simple_confirm(
            frame,
            app,
            modal,
            inner,
            app.theme.warn,
            vec![
                Line::from("Sync is not finished yet."),
                Line::from(format!("{remaining} of {total} change(s) still to sync.")),
                Line::from("Quit anyway? Unsent changes go out on the next sync."),
            ],
            &mut hitboxes,
        ),
        Modal::AddMessage { task_id } => {
            render_add_message(frame, app, modal, inner, task_id, &mut hitboxes)
        }
        Modal::ReviewFileComment { path, .. } => {
            let rows = Layout::vertical([
                Constraint::Length(1),
                Constraint::Min(3),
                Constraint::Length(3),
                Constraint::Length(4),
            ])
            .split(inner);
            frame.render_widget(
                Paragraph::new(truncate_display(
                    &sanitize_terminal_text(path),
                    rows[0].width.into(),
                )),
                rows[0],
            );
            render_textarea(
                frame,
                app,
                &modal.description,
                rows[1],
                "Comment",
                modal.active_field() == DialogField::Description,
                app.is_hovered(HitAction::ModalField(DialogField::Description)),
            );
            register_field(&mut hitboxes, rows[1], DialogField::Description);
            render_textarea(
                frame,
                app,
                &modal.title,
                rows[2],
                "Line number (optional)",
                modal.active_field() == DialogField::Title,
                app.is_hovered(HitAction::ModalField(DialogField::Title)),
            );
            register_field(&mut hitboxes, rows[2], DialogField::Title);
            render_form_buttons(frame, app, modal, rows[3], &mut hitboxes);
        }
        Modal::AnswerQuestion { task_id, questions } => {
            render_answer(frame, app, modal, inner, task_id, questions, &mut hitboxes)
        }
        Modal::Settings | Modal::GlobalSettings => {
            render_settings_form(frame, app, modal, inner, &mut hitboxes)
        }
        Modal::NewProject => render_project_form(
            frame,
            app,
            modal,
            inner,
            "Folder path",
            Some("Display name"),
            &mut hitboxes,
        ),
        Modal::RenameProject { .. } => render_project_form(
            frame,
            app,
            modal,
            inner,
            "Display name",
            None,
            &mut hitboxes,
        ),
        Modal::SetProjectPath { .. } => {
            render_project_form(frame, app, modal, inner, "Folder path", None, &mut hitboxes)
        }
        Modal::DeleteProject {
            name, task_count, ..
        } => render_delete_project(frame, app, modal, inner, name, *task_count, &mut hitboxes),
    }
    match &modal.sub_popup {
        Some(SubPopup::Agent(_)) => {
            hitboxes.clear();
            render_agent_popup(frame, app, modal, area, &mut hitboxes);
        }
        Some(SubPopup::Options(_)) => {
            hitboxes.clear();
            render_options_popup(frame, app, modal, area, &mut hitboxes);
        }
        Some(SubPopup::Decision(_)) => {
            hitboxes.clear();
            render_decision_popup(frame, app, modal, area, &mut hitboxes);
        }
        None => {}
    }
    hitboxes
}

/// Everything a nested popup render needs beyond the shared chrome.
struct SubPopupView<'a> {
    title: String,
    fields: &'a [DialogField],
    scroll: usize,
}

/// Shared layout for the task form's nested popups: a centered panel whose
/// content rows end above a Save/Cancel button row.
fn render_sub_popup(
    frame: &mut Frame<'_>,
    app: &App,
    modal: &mut ModalState,
    parent_area: Rect,
    view: SubPopupView<'_>,
    hitboxes: &mut Vec<Hitbox>,
) {
    let area = if frame.area().width < super::board::PORTRAIT_WIDTH {
        Rect {
            x: frame.area().x,
            width: frame.area().width,
            ..parent_area
        }
    } else {
        centered_percent(88, 90, parent_area)
    };
    frame.render_widget(Clear, area);
    let block = Block::default()
        .title(view.title)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(app.theme.focus))
        .style(Style::default().bg(app.theme.bg).fg(app.theme.fg));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    // With an error the footer needs two lines for the message (see
    // `form_footer_areas`), so it takes one more from the scrolling content.
    let button_height = if modal.error.is_some() { 5 } else { 4 };
    let content_height = inner.height.saturating_sub(button_height);
    let content = Rect {
        height: content_height,
        ..inner
    };
    let button_area = Rect {
        y: inner.y.saturating_add(content_height),
        height: button_height.min(inner.height.saturating_sub(content_height)),
        ..inner
    };
    let focused = modal.active_field();
    let description = form_description_height(modal, view.fields, content.width);
    let scroll = fit_form_scroll(description, content, view.fields, view.scroll, focused);
    if let Some(popup) = modal.sub_popup.as_mut() {
        popup.set_form_scroll(scroll);
    }
    let rows = selector_form_rows_from_scroll(modal, content, view.fields, scroll, description);
    let mut y = content.y;
    for (field, height) in rows {
        let row = Rect {
            x: content.x,
            y,
            width: content.width,
            height,
        };
        render_selector_field(frame, app, modal, field, row);
        if modal.field_enabled(field) {
            register_field(hitboxes, row, field);
            register_task_options(hitboxes, modal, field, row);
        } else {
            // Inherited: the global value stays readable but reads as inert.
            frame.buffer_mut().set_style(
                row,
                Style::default()
                    .fg(app.theme.muted)
                    .add_modifier(Modifier::DIM),
            );
        }
        y = y.saturating_add(height);
    }
    if modal.decision_popup_open() {
        render_decision_form_buttons(frame, app, modal, button_area, hitboxes);
    } else {
        render_form_buttons(frame, app, modal, button_area, hitboxes);
    }
}

fn render_agent_popup(
    frame: &mut Frame<'_>,
    app: &App,
    modal: &mut ModalState,
    parent_area: Rect,
    hitboxes: &mut Vec<Hitbox>,
) {
    let Some(SubPopup::Agent(popup)) = modal.sub_popup.as_ref() else {
        return;
    };
    let slot = popup.slot;
    let settings_fields = modal
        .sub_popup
        .as_ref()
        .and_then(|popup| match popup {
            SubPopup::Agent(popup) => Some(popup.settings_fields),
            SubPopup::Options(_) | SubPopup::Decision(_) => None,
        })
        .unwrap_or(false);
    let fields = agent_popup_fields(slot, settings_fields);
    let view = SubPopupView {
        title: format!(" {} agent settings ", agent_slot_name(slot)),
        fields,
        scroll: popup.form_scroll,
    };
    render_sub_popup(frame, app, modal, parent_area, view, hitboxes);
}

fn render_options_popup(
    frame: &mut Frame<'_>,
    app: &App,
    modal: &mut ModalState,
    parent_area: Rect,
    hitboxes: &mut Vec<Hitbox>,
) {
    let Some(SubPopup::Options(popup)) = modal.sub_popup.as_ref() else {
        return;
    };
    let view = SubPopupView {
        title: " Task options ".to_string(),
        fields: &TASK_OPTIONS_FIELDS[..TASK_OPTIONS_FIELDS.len() - 2],
        scroll: popup.form_scroll,
    };
    render_sub_popup(frame, app, modal, parent_area, view, hitboxes);
}

fn agent_slot_name(slot: AgentSlot) -> &'static str {
    match slot {
        AgentSlot::Primary => "Primary",
        AgentSlot::Designer => "Designer",
        AgentSlot::Promptmax => "Promptmax",
        AgentSlot::Reviewer => "Reviewer",
        AgentSlot::Arbiter => "Arbiter",
    }
}

fn render_decision_popup(
    frame: &mut Frame<'_>,
    app: &App,
    modal: &mut ModalState,
    parent_area: Rect,
    hitboxes: &mut Vec<Hitbox>,
) {
    // Read through the popup before `render_sub_popup` re-borrows it.
    let (title, scroll) = match modal.sub_popup.as_ref() {
        Some(SubPopup::Decision(popup)) => match &popup.decision {
            Some(decision) => (
                format!(
                    " {} · last change {} · Ctrl+D delete ",
                    decision.id,
                    decision.updated_at.format("%d.%m.%Y")
                ),
                popup.form_scroll,
            ),
            None => (" New decision ".to_string(), popup.form_scroll),
        },
        _ => return,
    };
    let view = SubPopupView {
        title,
        fields: &DECISION_POPUP_FIELDS,
        scroll,
    };
    render_sub_popup(frame, app, modal, parent_area, view, hitboxes);
}

/// One Decision editor popup field: the staged textareas (or the status
/// line) live in the open popup, not in the parent form.
fn render_decision_popup_field(
    frame: &mut Frame<'_>,
    app: &App,
    modal: &ModalState,
    field: DialogField,
    area: Rect,
) {
    let Some(SubPopup::Decision(popup)) = modal.sub_popup.as_ref() else {
        return;
    };
    let focused = modal.active_field() == field;
    let hovered = app.is_hovered(HitAction::ModalField(field));
    match field {
        DialogField::DecisionTitle => {
            render_textarea(frame, app, &popup.title, area, "Title", focused, hovered)
        }
        DialogField::DecisionSummary => render_textarea(
            frame,
            app,
            &popup.summary,
            area,
            "Short description",
            focused,
            hovered,
        ),
        DialogField::DecisionBody => render_textarea(
            frame,
            app,
            &popup.body,
            area,
            "Long description (Enter newline)",
            focused,
            hovered,
        ),
        DialogField::DecisionReason => {
            render_textarea(frame, app, &popup.reason, area, "Reason", focused, hovered)
        }
        DialogField::DecisionTagList => render_textarea(
            frame,
            app,
            &popup.tags,
            area,
            "Tags (comma separated)",
            focused,
            hovered,
        ),
        DialogField::DecisionStatus => render_textarea(
            frame,
            app,
            &one_line(popup.status.as_str()),
            area,
            "<Status> · Space cycles",
            focused,
            hovered,
        ),
        _ => {}
    }
}

fn centered_percent(width: u16, height: u16, area: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - height) / 2),
            Constraint::Percentage(height),
            Constraint::Percentage((100 - height) / 2),
        ])
        .split(area);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - width) / 2),
            Constraint::Percentage(width),
            Constraint::Percentage((100 - width) / 2),
        ])
        .split(vertical[1])[1]
}

fn render_settings_form(
    frame: &mut Frame<'_>,
    app: &App,
    modal: &mut ModalState,
    area: Rect,
    hitboxes: &mut Vec<Hitbox>,
) {
    let tab = modal.settings_tab;
    let tab_strip_height = 2u16;
    let status_line = match tab {
        SettingsTab::Agents
            if matches!(
                modal.active_field(),
                DialogField::InheritExecutor
                    | DialogField::ExecutorMiddle1
                    | DialogField::ExecutorMiddle2
                    | DialogField::ExecutorMiddle3
                    | DialogField::ExecutorCheap1
                    | DialogField::ExecutorCheap2
                    | DialogField::ExecutorCheap3
                    | DialogField::ExecutorWeekThreshold
                    | DialogField::ExecutorFiveHourThreshold
            ) =>
        {
            app.executor_pool_status_line(modal)
        }
        _ => String::new(),
    };
    let strip_height = if status_line.is_empty() {
        tab_strip_height
    } else {
        tab_strip_height + 1
    };
    let form_area = if area.height > strip_height {
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(strip_height), Constraint::Min(0)])
            .split(area);
        render_settings_tab_strip(frame, app, modal, rows[0], hitboxes);
        if !status_line.is_empty() {
            frame.render_widget(
                Paragraph::new(sanitize_terminal_text(&status_line))
                    .style(Style::default().fg(app.theme.muted)),
                Rect {
                    y: rows[0].y.saturating_add(tab_strip_height),
                    height: 1,
                    ..rows[0]
                },
            );
        }
        rows[1]
    } else {
        area
    };
    let page = modal.parent_fields();
    let fields = &page[..page.len() - 2];
    if matches!(modal.modal, Modal::GlobalSettings) && tab == SettingsTab::Common {
        render_global_settings_common(frame, app, modal, form_area, hitboxes, fields);
    } else if matches!(modal.modal, Modal::GlobalSettings) && tab == SettingsTab::Sync {
        let field = DialogField::SyncPanel;
        let active = modal.active_field() == field;
        let inside = active && modal.is_editing();
        super::sync_tab::render(frame, app, &modal.sync, active, inside, form_area, hitboxes);
        hitboxes.push(Hitbox {
            area: form_area,
            action: HitAction::ModalField(field),
        });
    } else {
        render_selector_form(frame, app, modal, form_area, hitboxes, fields);
    }
}

/// The ` Common │ Designer │ Reviewer │ Executor ` header. Labels degrade to
/// short forms and then to the active label alone so a narrow terminal never
/// overflows. Each label registers a [`HitAction::ModalTab`] hitbox over
/// exactly its own cells.
fn render_settings_tab_strip(
    frame: &mut Frame<'_>,
    app: &App,
    modal: &ModalState,
    area: Rect,
    hitboxes: &mut Vec<Hitbox>,
) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let active = modal.settings_tab;
    let tabs = modal.settings_tabs();
    let fit = |short: bool| -> Option<u16> {
        let width: usize = tabs
            .iter()
            .map(|tab| {
                let label = if short {
                    tab.short_label()
                } else {
                    tab.label()
                };
                label.chars().count() + 2 // one leading and trailing space
            })
            .sum::<usize>()
            + tabs.len()
            - 1; // dividers between labels
        u16::try_from(width)
            .ok()
            .filter(|width| *width <= area.width)
    };
    let (short, show_all) = match (fit(false), fit(true)) {
        (Some(_), _) => (false, true),
        (None, Some(_)) => (true, true),
        (None, None) => (true, false),
    };

    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut x = area.x;
    let mut widths: Vec<(SettingsTab, u16)> = Vec::new();
    for (index, tab) in tabs.iter().copied().enumerate() {
        let label = if short {
            tab.short_label()
        } else {
            tab.label()
        };
        if show_all && index > 0 {
            spans.push(Span::raw("│".to_string()));
            x = x.saturating_add(1);
        }
        if !show_all && tab != active {
            continue;
        }
        let highlighted = tab == active || app.is_hovered(HitAction::ModalTab(tab));
        let style = if highlighted {
            Style::default()
                .fg(app.theme.focus)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(app.theme.muted)
        };
        let cell = format!(" {label} ");
        let cell_width = cell.chars().count() as u16;
        widths.push((tab, cell_width));
        spans.push(Span::styled(cell, style));
        x = x.saturating_add(cell_width);
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans)),
        Rect { height: 1, ..area },
    );
    let mut cell_x = area.x;
    for (tab, width) in widths {
        hitboxes.push(Hitbox {
            area: Rect {
                x: cell_x,
                y: area.y,
                width,
                height: 1,
            },
            action: HitAction::ModalTab(tab),
        });
        cell_x = cell_x.saturating_add(width + 1); // + divider
    }
    // The rule under the labels is what makes the strip read as tabs.
    frame.render_widget(
        Block::default()
            .borders(Borders::TOP)
            .border_style(Style::default().fg(app.theme.border)),
        Rect {
            y: area.y.saturating_add(1),
            height: 1,
            ..area
        },
    );
}

fn render_global_settings_common(
    frame: &mut Frame<'_>,
    app: &App,
    modal: &mut ModalState,
    area: Rect,
    hitboxes: &mut Vec<Hitbox>,
    fields: &[DialogField],
) {
    // The Updates section (status + action buttons) sits above the standard
    // form; update state is machine-wide, so it lives only in this dialog.
    let updates_height = 4u16;
    let (updates_area, form_area) = if area.height > updates_height {
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(updates_height), Constraint::Min(0)])
            .split(area);
        (rows[0], rows[1])
    } else {
        (Rect::default(), area)
    };
    render_updates_section(frame, app, modal, updates_area, hitboxes);
    render_selector_form(frame, app, modal, form_area, hitboxes, fields);
}

fn render_updates_section(
    frame: &mut Frame<'_>,
    app: &App,
    modal: &ModalState,
    area: Rect,
    hitboxes: &mut Vec<Hitbox>,
) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let block = Block::default()
        .title(" Updates ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(app.theme.border));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 {
        return;
    }
    frame.render_widget(
        Paragraph::new(update_status_line(modal)),
        Rect { height: 1, ..inner },
    );
    let action_area = Rect {
        y: inner.y.saturating_add(1),
        height: inner.height.saturating_sub(1),
        ..inner
    };
    let update_available = modal.update_check_error.is_none()
        && update::cached()
            .as_deref()
            .map(update::is_update_available)
            .unwrap_or(false);
    if let (Some(command), true) = (&modal.update_upgrade_command, update_available) {
        frame.render_widget(
            Paragraph::new(format!("update with: {command}"))
                .style(Style::default().fg(app.theme.muted)),
            action_area,
        );
        return;
    }
    let check_w = "[ Check now ]".len() as u16;
    let update_w = "[ Update now ]".len() as u16;
    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(check_w),
            Constraint::Length(if update_available {
                update_w.saturating_add(2)
            } else {
                0
            }),
            Constraint::Min(0),
        ])
        .split(action_area);
    let check_active = app.is_hovered(HitAction::Action(UiAction::CheckUpdates));
    frame.render_widget(
        Paragraph::new("[ Check now ]").style(button_style(app, check_active)),
        columns[0],
    );
    hitboxes.push(Hitbox {
        area: columns[0],
        action: HitAction::Action(UiAction::CheckUpdates),
    });
    if update_available {
        let update_active = app.is_hovered(HitAction::Action(UiAction::ApplyUpdate));
        frame.render_widget(
            Paragraph::new("[ Update now ]").style(button_style(app, update_active)),
            columns[1],
        );
        hitboxes.push(Hitbox {
            area: columns[1],
            action: HitAction::Action(UiAction::ApplyUpdate),
        });
    }
}

/// The read-only status line on the Updates row, backed by
/// `update::cached()`: up to date, available (with release age), the failure
/// reason of a failed "Check now", or "never checked".
fn update_status_line(modal: &ModalState) -> String {
    if let Some(reason) = &modal.update_check_error {
        return format!("Check failed: {reason}");
    }
    match update::cached() {
        None => format!(
            "kanban4ai {} - no update checked yet",
            update::installed_version()
        ),
        Some(status) => {
            if update::is_update_available(&status) {
                format!(
                    "kanban4ai {} available{}",
                    status.latest_version,
                    released_suffix(&status)
                )
            } else {
                format!("kanban4ai {} - up to date", update::installed_version())
            }
        }
    }
}

fn released_suffix(status: &update::UpdateStatus) -> String {
    match status.published_at {
        Some(published_at) => {
            let age = chrono::Utc::now()
                .timestamp()
                .saturating_sub(published_at)
                .max(0);
            format!(" (released {} ago)", crate::core::limits::format_span(age))
        }
        None => String::new(),
    }
}

fn render_simple_confirm(
    frame: &mut Frame<'_>,
    app: &App,
    modal: &ModalState,
    area: Rect,
    border: ratatui::style::Color,
    text: Vec<Line<'static>>,
    hitboxes: &mut Vec<Hitbox>,
) {
    frame.render_widget(
        Paragraph::new(text)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(border)),
            )
            .wrap(Wrap { trim: false }),
        area,
    );
    render_confirm_buttons(frame, app, modal, area, hitboxes);
}

fn render_bulk_confirm(
    frame: &mut Frame<'_>,
    app: &App,
    modal: &ModalState,
    area: Rect,
    action: BulkAction,
    count: usize,
    hitboxes: &mut Vec<Hitbox>,
) {
    let prompt = match action {
        BulkAction::ArchiveAllDone => format!("Archive {count} Done task(s)?"),
        BulkAction::MarkReviewDone => format!("Mark {count} Review task(s) Done?"),
    };
    let text = vec![
        Line::from(prompt),
        Line::from("This changes every currently matching task."),
    ];
    frame.render_widget(
        Paragraph::new(text)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(app.theme.warn)),
            )
            .wrap(Wrap { trim: false }),
        area,
    );
    render_confirm_buttons(frame, app, modal, area, hitboxes);
}

fn render_add_message(
    frame: &mut Frame<'_>,
    app: &App,
    modal: &ModalState,
    area: Rect,
    task_id: &str,
    hitboxes: &mut Vec<Hitbox>,
) {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Length(4),
            Constraint::Min(5),
            Constraint::Length(4),
        ])
        .split(area);
    frame.render_widget(
        Paragraph::new(format!(
            "Add a thread message to {}",
            sanitize_terminal_text(task_id)
        )),
        rows[0],
    );
    let kind_options = MESSAGE_KIND_OPTIONS
        .iter()
        .map(|kind| SelectOption {
            label: (*kind).to_string(),
            value: Some((*kind).to_string()),
        })
        .collect::<Vec<_>>();
    render_select(
        frame,
        app,
        "Kind",
        &kind_options,
        modal.kind_selected,
        rows[1],
        modal.active_field() == DialogField::MessageKind
            || app.is_hovered(HitAction::ModalField(DialogField::MessageKind)),
    );
    register_field(hitboxes, rows[1], DialogField::MessageKind);
    register_options(
        hitboxes,
        rows[1],
        DialogField::MessageKind,
        MESSAGE_KIND_OPTIONS.len(),
        modal.kind_selected,
    );
    render_textarea(
        frame,
        app,
        &modal.description,
        rows[2],
        "Text",
        modal.active_field() == DialogField::Description,
        app.is_hovered(HitAction::ModalField(DialogField::Description)),
    );
    register_field(hitboxes, rows[2], DialogField::Description);
    render_form_buttons(frame, app, modal, rows[3], hitboxes);
}

fn render_task_form(
    frame: &mut Frame<'_>,
    app: &App,
    modal: &mut ModalState,
    area: Rect,
    hitboxes: &mut Vec<Hitbox>,
) {
    render_selector_form(frame, app, modal, area, hitboxes, &TASK_FORM_FIELDS);
}

fn render_selector_form(
    frame: &mut Frame<'_>,
    app: &App,
    modal: &mut ModalState,
    area: Rect,
    hitboxes: &mut Vec<Hitbox>,
    fields: &[DialogField],
) {
    let button_height = 4;
    let content_height = area.height.saturating_sub(button_height);
    let content = Rect {
        height: content_height,
        ..area
    };
    let button_area = Rect {
        y: area.y.saturating_add(content_height),
        height: button_height.min(area.height.saturating_sub(content_height)),
        ..area
    };
    let description = form_description_height(modal, fields, content.width);
    // The parent's own focus, even while a nested popup draws over it.
    if let Some(&focused) = modal.parent_fields().get(modal.field_index) {
        modal.form_scroll =
            fit_form_scroll(description, content, fields, modal.form_scroll, focused);
    }
    let rows =
        selector_form_rows_from_scroll(modal, content, fields, modal.form_scroll, description);
    let mut y = content.y;
    for (field, height) in rows {
        let row = Rect {
            x: content.x,
            y,
            width: content.width,
            height,
        };
        render_selector_field(frame, app, modal, field, row);
        if modal.field_enabled(field) {
            register_field(hitboxes, row, field);
            register_task_options(hitboxes, modal, field, row);
        } else {
            // Inherited: the global value stays readable but reads as inert.
            frame.buffer_mut().set_style(
                row,
                Style::default()
                    .fg(app.theme.muted)
                    .add_modifier(Modifier::DIM),
            );
        }
        y = y.saturating_add(height);
    }
    render_form_buttons(frame, app, modal, button_area, hitboxes);
}

/// Measure once for both focus scrolling and layout. Each form has at most
/// one growing description, independent of any popup over the parent form.
fn form_description_height(modal: &ModalState, fields: &[DialogField], row_width: u16) -> u16 {
    let (text, min_rows) = if fields.contains(&DialogField::DecisionBody) {
        let Some(SubPopup::Decision(popup)) = &modal.sub_popup else {
            unreachable!("decision body outside its editor")
        };
        (&popup.body, DESCRIPTION_MIN_ROWS)
    } else if fields.contains(&DialogField::Description) {
        // Leave room for the subagent prompt on the shared settings tab.
        let min_rows = if modal.is_settings_form() {
            DESCRIPTION_MAX_ROWS - SUBAGENT_INSTRUCTIONS_HEIGHT
        } else {
            DESCRIPTION_MIN_ROWS
        };
        (modal.description.as_ref(), min_rows)
    } else {
        return 0;
    };
    // Measure on a throwaway copy: parking the caret on the last visual row
    // mutates the widget's cursor and remembered scroll, and the live field
    // must keep both.
    let mut probe = text.clone();
    probe.remove_block();
    probe.cancel_selection();
    probe.move_cursor(CursorMove::Bottom);
    probe.move_cursor(CursorMove::End);
    let area = Rect::new(0, 0, row_width.saturating_sub(2).max(1), 1);
    let mut scratch = Buffer::empty(area);
    // A scratch render loads the wrap map at this width; nothing reaches the
    // screen.
    (&probe).render(area, &mut scratch);
    let rows =
        u16::try_from(probe.screen_cursor().row.saturating_add(1)).unwrap_or(DESCRIPTION_MAX_ROWS);
    rows.clamp(min_rows, DESCRIPTION_MAX_ROWS) + 2
}

/// The first visible field to draw so the focused one sits fully inside
/// `content`, moving `scroll` as little as possible: focus above the view
/// scrolls up to it, a focused block crossing the bottom edge scrolls down
/// only until its last row fits, and a view taller than the rest of the form
/// scrolls back so no rows stay empty below the last field. Renders call it
/// every frame, so a resized terminal re-fits without a key press. Focus
/// outside `fields` (the buttons) leaves the view where it is.
fn fit_form_scroll(
    description_height: u16,
    content: Rect,
    fields: &[DialogField],
    scroll: usize,
    focused: DialogField,
) -> usize {
    if fields.is_empty() {
        return 0;
    }
    let heights: Vec<u32> = fields
        .iter()
        .map(|field| match field {
            DialogField::Description | DialogField::DecisionBody => u32::from(description_height),
            _ => u32::from(task_field_min_height(*field)),
        })
        .collect();
    let fits = |range: &[u32]| range.iter().sum::<u32>() <= u32::from(content.height);

    let mut scroll = scroll.min(fields.len() - 1);
    while scroll > 0 && fits(&heights[scroll - 1..]) {
        scroll -= 1;
    }
    if let Some(focus) = fields.iter().position(|field| *field == focused) {
        scroll = scroll.min(focus);
        while scroll < focus && !fits(&heights[scroll..=focus]) {
            scroll += 1;
        }
    }
    scroll
}

fn selector_form_rows_from_scroll(
    modal: &ModalState,
    content: Rect,
    fields: &[DialogField],
    scroll: usize,
    description_height: u16,
) -> Vec<(DialogField, u16)> {
    let mut rows = Vec::new();
    let mut used: u16 = 0;
    for field in fields.iter().copied().skip(scroll.min(fields.len() - 1)) {
        let remaining = content.height.saturating_sub(used);
        let height = match field {
            // The description follows its text, not the spare space: it grows
            // and shrinks with edits, and on a short terminal it takes what
            // is left instead of vanishing below the fold.
            DialogField::Description | DialogField::DecisionBody => {
                description_height.min(remaining)
            }
            _ => task_field_min_height(field),
        };
        if height == 0 || used.saturating_add(height) > content.height {
            break;
        }
        rows.push((field, height));
        used = used.saturating_add(height);
    }

    let mut surplus = content.height.saturating_sub(used);
    while surplus > 0 {
        let mut grew = false;
        for (field, height) in &mut rows {
            // The description keeps its content-driven height; spare rows go
            // to the selectors and toggles below it.
            if matches!(field, DialogField::Description | DialogField::DecisionBody) {
                continue;
            }
            let max_height = task_selector_max_height(modal, *field);
            if *height < max_height {
                *height += 1;
                surplus -= 1;
                grew = true;
                if surplus == 0 {
                    break;
                }
            }
        }
        if !grew {
            break;
        }
    }
    rows
}

/// Minimum visible text rows, excluding the textarea's borders.
const DESCRIPTION_MIN_ROWS: u16 = 5;
/// Maximum visible text rows; additional content scrolls within the field.
const DESCRIPTION_MAX_ROWS: u16 = 15;
/// Rows (with borders) of the Prompt tab's subagent-instructions box.
const SUBAGENT_INSTRUCTIONS_HEIGHT: u16 = 7;

fn task_field_min_height(field: DialogField) -> u16 {
    match field {
        DialogField::Title
        | DialogField::AgentSettings
        | DialogField::DesignerAgentSettings
        | DialogField::PromptmaxAgentSettings
        | DialogField::ReviewerAgentSettings
        | DialogField::ArbiterAgentSettings
        | DialogField::TaskOptions
        | DialogField::Links
        | DialogField::Silence
        | DialogField::Runner
        | DialogField::UseOrchestrator
        | DialogField::UsePromptmax
        | DialogField::UseDesigner
        | DialogField::UseReviewer
        | DialogField::PlannedLaunch
        | DialogField::LaunchTime
        | DialogField::EscapeToProjects
        | DialogField::UpdateCheckOnOpen
        | DialogField::QueueEnabled
        | DialogField::FollowHyprlandTheme
        | DialogField::HideKanbanMessages
        | DialogField::DetailTabDiff
        | DialogField::AutoRestartEnabled
        | DialogField::DesignerEnabled
        | DialogField::PromptmaxEnabled
        | DialogField::PromptmaxMega
        | DialogField::ReviewerEnabled
        | DialogField::AutoModeEnabled
        | DialogField::AutoModeArbiter
        | DialogField::AutoModeArbiterTimeout
        | DialogField::AutoModeMaxResolverRuns
        | DialogField::ArchiveRetentionDays
        | DialogField::DecisionStaleDays
        | DialogField::MaxRunningTotal
        | DialogField::MaxRunningDesigner
        | DialogField::MaxRunningReviewer
        | DialogField::MaxRunningExecutor
        | DialogField::AutoRestartDelays
        | DialogField::ReviewerMaxRounds
        | DialogField::ExecutorWeekThreshold
        | DialogField::ExecutorFiveHourThreshold
        | DialogField::SpawnMaxDepth
        | DialogField::SpawnMaxChildren
        | DialogField::SubagentMaxParallel
        | DialogField::IsolationStatus
        | DialogField::DecisionTitle
        | DialogField::DecisionSummary
        | DialogField::DecisionTagList
        | DialogField::DecisionStatus => 3,
        DialogField::InheritAgent
        | DialogField::InheritLimits
        | DialogField::InheritCommon
        | DialogField::InheritTaskSort
        | DialogField::InheritDetailTab
        | DialogField::InheritPlacement
        | DialogField::InheritDesigner
        | DialogField::InheritReviewer
        | DialogField::InheritSubagents
        | DialogField::InheritExecutor => 1,
        DialogField::Description | DialogField::DecisionBody => DESCRIPTION_MIN_ROWS + 2,
        DialogField::SubagentInstructions => SUBAGENT_INSTRUCTIONS_HEIGHT,
        DialogField::ProjectVisibility
        | DialogField::LimitsVisibility
        | DialogField::BackendOrder => 4,
        DialogField::MaxRunningPerBackend | DialogField::MaxRunningPerBackendModel => 5,
        DialogField::DecisionReason => 3,
        // The chain selector always shows its filter and the "No chain"
        // entry, so two content rows already cover an empty board.
        DialogField::ChainTo => 4,
        // Filterable selectors spend a row on the filter input, so they need
        // one more line to still show two options.
        DialogField::Backend
        | DialogField::Model
        | DialogField::DesignerBackend
        | DialogField::PromptmaxBackend
        | DialogField::DesignerModel
        | DialogField::PromptmaxModel
        | DialogField::ReviewerBackend
        | DialogField::ArbiterBackend
        | DialogField::ReviewerModel
        | DialogField::ArbiterModel
        | DialogField::SubInvestigation
        | DialogField::SubImplementation
        | DialogField::SubFix
        | DialogField::SubReview
        | DialogField::ExecutorMiddle1
        | DialogField::ExecutorMiddle2
        | DialogField::ExecutorMiddle3
        | DialogField::ExecutorCheap1
        | DialogField::ExecutorCheap2
        | DialogField::ExecutorCheap3 => 5,
        _ => 4,
    }
}

fn task_selector_max_height(modal: &ModalState, field: DialogField) -> u16 {
    // The description is sized from its own text (see
    // `form_description_height`), never from spare space, so it takes no
    // part in the surplus growth below.
    if matches!(
        field,
        DialogField::MaxRunningPerBackend | DialogField::MaxRunningPerBackendModel
    ) {
        return 10;
    }
    if field == DialogField::ChainTo {
        // Filter + borders + one row per candidate, capped so a long chain
        // list never crowds out the description; the filter finds tasks by
        // number instead.
        return modal.chain_options.len().saturating_add(3).clamp(4, 8) as u16;
    }
    if field == DialogField::DecisionList {
        // Borders + the one-line "New decision" row + two lines per rule,
        // capped so a long list never crowds the page; the viewport
        // scrolls within the field.
        let lines = 1 + modal.filtered_decision_rows().len().saturating_mul(2);
        return lines.saturating_add(2).clamp(4, 12) as u16;
    }
    if field == DialogField::DecisionTags {
        return modal.decision_tags.len().saturating_add(2).clamp(4, 8) as u16;
    }
    let chrome = if modal.field_filter(field).is_some() {
        3
    } else {
        2
    };
    let count = match field {
        DialogField::Backend => modal.backend_options.len(),
        DialogField::Model => modal.model_options.len(),
        DialogField::Effort => modal.effort_options.len(),
        DialogField::Agent => modal.agent_options.len(),
        DialogField::Theme => modal.theme_options.len(),
        DialogField::TaskSort => modal.task_sort_options.len(),
        DialogField::ProjectSort => modal.project_sort_options.len(),
        DialogField::ProjectVisibility => modal.project_visibility.len(),
        DialogField::LimitsVisibility => modal.limits_visibility.len(),
        DialogField::BackendOrder => modal.backend_order.len(),
        DialogField::ChainTo => modal.chain_options.len(),
        DialogField::DesignerBackend => modal.designer.backend_options.len(),
        DialogField::PromptmaxBackend => modal.promptmax.backend_options.len(),
        DialogField::DesignerModel => modal.designer.model_options.len(),
        DialogField::PromptmaxModel => modal.promptmax.model_options.len(),
        DialogField::DesignerEffort => modal.designer.effort_options.len(),
        DialogField::PromptmaxEffort => modal.promptmax.effort_options.len(),
        DialogField::DesignerAgent => modal.designer.agent_options.len(),
        DialogField::PromptmaxAgent => modal.promptmax.agent_options.len(),
        DialogField::SubInvestigation
        | DialogField::SubImplementation
        | DialogField::SubFix
        | DialogField::SubReview
        | DialogField::ExecutorMiddle1
        | DialogField::ExecutorMiddle2
        | DialogField::ExecutorMiddle3
        | DialogField::ExecutorCheap1
        | DialogField::ExecutorCheap2
        | DialogField::ExecutorCheap3 => modal.executor_slot_options.len(),
        DialogField::ReviewerBackend => modal.reviewer.backend_options.len(),
        DialogField::ArbiterBackend => modal.arbiter.backend_options.len(),
        DialogField::ReviewerModel => modal.reviewer.model_options.len(),
        DialogField::ArbiterModel => modal.arbiter.model_options.len(),
        DialogField::ReviewerEffort => modal.reviewer.effort_options.len(),
        DialogField::ArbiterEffort => modal.arbiter.effort_options.len(),
        DialogField::ReviewerAgent => modal.reviewer.agent_options.len(),
        DialogField::ArbiterAgent => modal.arbiter.agent_options.len(),
        DialogField::ReviewerOnChanges => modal.reviewer_on_changes_options.len(),
        DialogField::TargetStatus => modal.status_options.len(),
        _ => return task_field_min_height(field),
    };
    task_field_min_height(field)
        .max((count.saturating_add(chrome as usize)).min(u16::MAX as usize) as u16)
}

fn render_move(
    frame: &mut Frame<'_>,
    app: &App,
    modal: &ModalState,
    area: Rect,
    task_id: &str,
    hitboxes: &mut Vec<Hitbox>,
) {
    // The status list shows every option at once — boards adding a custom
    // column must not bury it behind a scroll.
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(if matches!(modal.modal, Modal::ContinueTask { .. }) {
                5
            } else {
                2
            }),
            Constraint::Length(task_selector_max_height(modal, DialogField::TargetStatus)),
            Constraint::Length(4),
            Constraint::Length(4),
        ])
        .split(area);
    frame.render_widget(
        Paragraph::new(if matches!(modal.modal, Modal::ContinueTask { .. }) {
            format!("Продолжить {task_id} на узле:\nWIP будет опубликован; исходный runner отпустит задачу.\nЖивая сессия не переносится — новая сессия получит контекст треда.")
        } else {
            format!("Move {task_id} to status id:")
        }).wrap(Wrap { trim: false }),
        rows[0],
    );
    render_select(
        frame,
        app,
        if matches!(modal.modal, Modal::ContinueTask { .. }) {
            "Узел"
        } else {
            "Status"
        },
        &modal.status_options,
        modal.status_selected,
        rows[1],
        modal.active_field() == DialogField::TargetStatus
            || app.is_hovered(HitAction::ModalField(DialogField::TargetStatus)),
    );
    register_field(hitboxes, rows[1], DialogField::TargetStatus);
    register_options(
        hitboxes,
        rows[1],
        DialogField::TargetStatus,
        modal.status_options.len(),
        modal.status_selected,
    );
    render_form_buttons(frame, app, modal, rows[2], hitboxes);
}

fn render_confirm(
    frame: &mut Frame<'_>,
    app: &App,
    modal: &ModalState,
    area: Rect,
    action: &str,
    task_id: &str,
    hitboxes: &mut Vec<Hitbox>,
) {
    let border = if action == "Delete permanently" {
        app.theme.err
    } else {
        app.theme.warn
    };
    let text = vec![
        Line::from(format!(
            "{action} task {}?",
            sanitize_terminal_text(task_id)
        )),
        Line::from(if action == "Delete permanently" {
            "Removes the task, its thread, backups, session logs, pasted assets, and context."
        } else {
            "Restores files from this task's saved backups."
        }),
    ];
    frame.render_widget(
        Paragraph::new(text)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(border)),
            )
            .wrap(Wrap { trim: false }),
        area,
    );
    render_confirm_buttons(frame, app, modal, area, hitboxes);
}

fn render_answer(
    frame: &mut Frame<'_>,
    app: &App,
    modal: &ModalState,
    area: Rect,
    task_id: &str,
    questions: &[QuestionChoice],
    hitboxes: &mut Vec<Hitbox>,
) {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Length(5),
            Constraint::Length(5),
            Constraint::Min(4),
            Constraint::Length(4),
        ])
        .split(area);
    let question = questions.get(
        modal
            .question_selected
            .min(questions.len().saturating_sub(1)),
    );
    frame.render_widget(
        Paragraph::new(format!(
            "Answer question on {}",
            sanitize_terminal_text(task_id)
        )),
        rows[0],
    );
    let question_items = questions
        .iter()
        .enumerate()
        .map(|(index, question)| {
            let style = option_hover_style(
                app,
                HitAction::ModalOption {
                    field: DialogField::Question,
                    index,
                },
            );
            ListItem::new(format!(
                "{}  {}",
                sanitize_terminal_text(&question.message_id),
                super::card::truncate_display(&sanitize_terminal_text(&question.body), 64)
            ))
            .style(style)
        })
        .collect::<Vec<_>>();
    render_list(
        frame,
        app,
        " Questions ",
        question_items,
        modal.question_selected,
        rows[1],
        modal.active_field() == DialogField::Question
            || select_field_hovered(app, DialogField::Question, questions.len()),
    );
    let mut variant_items =
        vec![
            ListItem::new("Custom answer textarea").style(option_hover_style(
                app,
                HitAction::ModalOption {
                    field: DialogField::Variant,
                    index: 0,
                },
            )),
        ];
    if let Some(question) = question {
        variant_items.extend(question.variants.iter().enumerate().map(
            |(variant_index, variant)| {
                let index = variant_index + 1;
                ListItem::new(sanitize_terminal_text(variant)).style(option_hover_style(
                    app,
                    HitAction::ModalOption {
                        field: DialogField::Variant,
                        index,
                    },
                ))
            },
        ));
    }
    let variant_count = variant_items.len();
    render_list(
        frame,
        app,
        " Variants ",
        variant_items,
        modal.variant_selected.unwrap_or(0),
        rows[2],
        modal.active_field() == DialogField::Variant
            || select_field_hovered(app, DialogField::Variant, variant_count),
    );
    render_textarea(
        frame,
        app,
        &modal.answer,
        rows[3],
        "Custom answer / selected variant",
        modal.active_field() == DialogField::Answer,
        app.is_hovered(HitAction::ModalField(DialogField::Answer)),
    );
    register_field(hitboxes, rows[1], DialogField::Question);
    register_options(
        hitboxes,
        rows[1],
        DialogField::Question,
        questions.len(),
        modal.question_selected,
    );
    register_field(hitboxes, rows[2], DialogField::Variant);
    register_options(
        hitboxes,
        rows[2],
        DialogField::Variant,
        variant_count,
        modal.variant_selected.unwrap_or(0),
    );
    register_field(hitboxes, rows[3], DialogField::Answer);
    render_form_buttons(frame, app, modal, rows[4], hitboxes);
}

fn render_selector_field(
    frame: &mut Frame<'_>,
    app: &App,
    modal: &mut ModalState,
    field: DialogField,
    area: Rect,
) {
    match field {
        DialogField::Title => render_textarea(
            frame,
            app,
            &modal.title,
            area,
            if matches!(modal.modal, Modal::Settings) {
                "Project name"
            } else {
                "Title"
            },
            modal.active_field() == field,
            app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::Description => render_description_textarea(
            frame,
            app,
            modal,
            area,
            modal.active_field() == field,
            app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::SubagentInstructions => render_textarea(
            frame,
            app,
            &modal.subagent_instructions,
            area,
            if matches!(modal.modal, Modal::GlobalSettings) {
                "Global instructions for subagents only"
            } else {
                "Instructions for subagents only (instructions/subagent.md)"
            },
            modal.active_field() == field,
            app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::AgentSettings => render_agent_launcher(
            frame,
            app,
            modal,
            AgentSlot::Primary,
            area,
            "Agent settings",
        ),
        DialogField::DesignerAgentSettings => render_agent_launcher(
            frame,
            app,
            modal,
            AgentSlot::Designer,
            area,
            "Designer agent settings",
        ),
        DialogField::PromptmaxAgentSettings => render_agent_launcher(
            frame,
            app,
            modal,
            AgentSlot::Promptmax,
            area,
            "Promptmax agent settings",
        ),
        DialogField::ReviewerAgentSettings => render_agent_launcher(
            frame,
            app,
            modal,
            AgentSlot::Reviewer,
            area,
            "Reviewer agent settings",
        ),
        DialogField::ArbiterAgentSettings => render_agent_launcher(
            frame,
            app,
            modal,
            AgentSlot::Arbiter,
            area,
            "Arbiter agent settings",
        ),
        DialogField::TaskOptions => render_options_launcher(frame, app, modal, area),
        DialogField::Links => render_links_row(frame, app, modal, area),
        DialogField::Backend => render_select_filtered(
            frame,
            app,
            "Backend",
            &modal.backend_options,
            modal.backend_selected,
            area,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
            Some(&modal.backend_filter),
            modal.filter_error == Some(field),
        ),
        DialogField::Model => render_select_filtered(
            frame,
            app,
            "Model",
            &modal.model_options,
            modal.model_selected,
            area,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
            Some(&modal.model_filter),
            modal.filter_error == Some(field),
        ),
        DialogField::Effort => render_select(
            frame,
            app,
            "Effort",
            &modal.effort_options,
            modal.effort_selected,
            area,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::Agent => render_select(
            frame,
            app,
            "Agent",
            &modal.agent_options,
            modal.agent_selected,
            area,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::ChainTo => render_select_filtered(
            frame,
            app,
            "Chain to",
            &modal.chain_options,
            modal.chain_selected,
            area,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
            Some(&modal.chain_filter),
            modal.filter_error == Some(field),
        ),
        DialogField::DecisionTitle
        | DialogField::DecisionSummary
        | DialogField::DecisionBody
        | DialogField::DecisionReason
        | DialogField::DecisionTagList
        | DialogField::DecisionStatus
        | DialogField::DecisionDelete => {
            render_decision_popup_field(frame, app, modal, field, area);
        }
        DialogField::Permission => {
            let value = modal.permission.clone().unwrap_or_else(|| {
                modal
                    .permission_default
                    .as_ref()
                    .map(|p| format!("Project default ({p})"))
                    .unwrap_or_else(|| "Project default".into())
            });
            render_textarea(
                frame,
                app,
                &one_line(&value),
                area,
                "<> Permission · Space cycles",
                modal.active_field() == field,
                app.is_hovered(HitAction::ModalField(field)),
            );
        }
        DialogField::Silence => render_checkbox(
            frame,
            app,
            area,
            "Silence",
            "decide without asking; record disputes as suggestions",
            modal.silence,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::Runner => {
            let label = if matches!(modal.modal, Modal::GlobalSettings) {
                "Default runner"
            } else {
                "Runner"
            };
            let value = modal
                .runner
                .as_ref()
                .map(Runner::label)
                .unwrap_or("Inherit from project");
            render_textarea(
                frame,
                app,
                &one_line(value),
                area,
                &format!("<> {label} · Space cycles"),
                modal.active_field() == field,
                app.is_hovered(HitAction::ModalField(field)),
            );
        }
        DialogField::SpawnMaxDepth
        | DialogField::SpawnMaxChildren
        | DialogField::SubagentMaxParallel => {
            let (title, value) = match field {
                DialogField::SpawnMaxDepth => (
                    "Maximum subagent depth",
                    textarea_text(&modal.spawn_max_depth),
                ),
                DialogField::SpawnMaxChildren => (
                    "Maximum total subagents per parent",
                    textarea_text(&modal.spawn_max_children),
                ),
                _ => (
                    "Maximum parallel subagents per parent",
                    textarea_text(&modal.subagent_max_parallel),
                ),
            };
            render_textarea(
                frame,
                app,
                &one_line(&value),
                area,
                title,
                modal.active_field() == field,
                app.is_hovered(HitAction::ModalField(field)),
            );
        }
        DialogField::UseOrchestrator => render_checkbox(
            frame,
            app,
            area,
            "Planner",
            "plan a subtask graph first",
            modal.use_orchestrator,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::PlannedLaunch => render_checkbox(
            frame,
            app,
            area,
            "Planned launch",
            "start automatically at a set time",
            modal.planned_launch,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::LaunchTime => {
            if modal.planned_launch {
                render_textarea(
                    frame,
                    app,
                    &modal.launch_time,
                    area,
                    "Launch at (HH:MM, local time)",
                    modal.active_field() == field,
                    app.is_hovered(HitAction::ModalField(field)),
                );
            } else {
                // Disabled while the checkbox is off: a dimmed placeholder
                // keeps the row's shape so the form never jumps.
                frame.render_widget(
                    Paragraph::new(" Launch at — enable “Planned launch” ")
                        .block(
                            Block::default()
                                .borders(Borders::ALL)
                                .border_style(Style::default().fg(app.theme.border)),
                        )
                        .style(Style::default().fg(app.theme.muted)),
                    area,
                );
            }
        }
        DialogField::UsePromptmax => render_checkbox(
            frame,
            app,
            area,
            "Promptmax",
            "detailed brief before launch",
            modal.use_promptmax,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::UseDesigner => render_checkbox(
            frame,
            app,
            area,
            "Designer",
            "designer for this task",
            modal.use_designer,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::UseReviewer => render_checkbox(
            frame,
            app,
            area,
            "Reviewer",
            "reviewer for this task",
            modal.use_reviewer,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::EscapeToProjects => render_escape_to_projects(frame, app, modal, area),
        DialogField::ProjectVisibility => render_project_visibility(frame, app, modal, area),
        DialogField::LimitsVisibility => render_limits_visibility(frame, app, modal, area),
        DialogField::DecisionList => render_decision_list(frame, app, modal, area),
        DialogField::DecisionTags => render_decision_tags(frame, app, modal, area),
        DialogField::BackendOrder => render_backend_order(frame, app, modal, area),
        DialogField::UpdateCheckOnOpen => render_checkbox(
            frame,
            app,
            area,
            "Updates",
            "check for updates when kanban4ai opens",
            modal.update_check_on_open,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::Theme => render_select(
            frame,
            app,
            "Theme",
            &modal.theme_options,
            modal.theme_selected,
            area,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::TaskSort => render_select(
            frame,
            app,
            "Task sorting",
            &modal.task_sort_options,
            modal.task_sort_selected,
            area,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::FollowHyprlandTheme => render_checkbox(
            frame,
            app,
            area,
            "Hyprland",
            "follow the Hyprland theme",
            modal.follow_hyprland_theme,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::HideKanbanMessages => render_checkbox(
            frame,
            app,
            area,
            "Thread",
            "hide messages by kanban",
            modal.hide_kanban_messages,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::DetailTabDiff => render_checkbox(
            frame,
            app,
            area,
            "Task screen",
            "open on Diff when the task has changes",
            modal.detail_tab_diff,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::ProjectSort => render_select(
            frame,
            app,
            "Project sorting",
            &modal.project_sort_options,
            modal.project_sort_selected,
            area,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::QueueEnabled => render_checkbox(
            frame,
            app,
            area,
            "Limits",
            "queue enabled (dispatcher starts queued tasks)",
            modal.queue_enabled,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::MaxRunningTotal => render_textarea(
            frame,
            app,
            &modal.max_running_total,
            area,
            "Limits · Max running total (0 = unlimited)",
            modal.active_field() == field,
            app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::AgentRole => render_textarea(
            frame,
            app,
            &modal.role,
            area,
            "<> Role · Space cycles",
            modal.active_field() == field,
            app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::SubagentModel => render_textarea(
            frame,
            app,
            &modal.subagent_model,
            area,
            "<> Subagent model · Space cycles",
            modal.active_field() == field,
            app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::MaxRunningDesigner => render_textarea(
            frame,
            app,
            &modal.max_running_designer,
            area,
            "Limits · Max designer tasks",
            modal.active_field() == field,
            app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::MaxRunningReviewer => render_textarea(
            frame,
            app,
            &modal.max_running_reviewer,
            area,
            "Limits · Max reviewer tasks",
            modal.active_field() == field,
            app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::MaxRunningExecutor => render_textarea(
            frame,
            app,
            &modal.max_running_executor,
            area,
            "Limits · Max executor tasks",
            modal.active_field() == field,
            app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::MaxRunningPerBackend => render_textarea(
            frame,
            app,
            &modal.max_running_per_backend,
            area,
            "Limits · Max tasks per backend (one `backend: N` line)",
            modal.active_field() == field,
            app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::MaxRunningPerBackendModel => {
            let hint = modal
                .backend_text()
                .map(|backend| {
                    format!("Limits · Max tasks per backend/model (`{backend}/model: N`)")
                })
                .unwrap_or_else(|| {
                    "Limits · Max tasks per backend/model (`claude/opus: N`)".to_string()
                });
            render_textarea(
                frame,
                app,
                &modal.max_running_per_backend_model,
                area,
                &hint,
                modal.active_field() == field,
                app.is_hovered(HitAction::ModalField(field)),
            );
        }
        DialogField::AutoRestartEnabled => render_checkbox(
            frame,
            app,
            area,
            "Restarts",
            "auto-restart crashed sessions",
            modal.auto_restart_enabled,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::AutoRestartDelays => render_textarea(
            frame,
            app,
            &modal.auto_restart_delays,
            area,
            "Restarts · Delay minutes (e.g. 1, 30, 270)",
            modal.active_field() == field,
            app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::DesignerEnabled => render_checkbox(
            frame,
            app,
            area,
            "Designer",
            "run a designer bot before the executor",
            modal.designer_enabled,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::DesignerBackend => render_select_filtered(
            frame,
            app,
            "Designer · Backend",
            &modal.designer.backend_options,
            modal.designer.backend_selected,
            area,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
            Some(&modal.designer.backend_filter),
            modal.filter_error == Some(field),
        ),
        DialogField::DesignerModel => render_select_filtered(
            frame,
            app,
            "Designer · Model",
            &modal.designer.model_options,
            modal.designer.model_selected,
            area,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
            Some(&modal.designer.model_filter),
            modal.filter_error == Some(field),
        ),
        DialogField::DesignerEffort => render_select(
            frame,
            app,
            "Designer · Effort",
            &modal.designer.effort_options,
            modal.designer.effort_selected,
            area,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::DesignerAgent => render_select(
            frame,
            app,
            "Designer · Agent",
            &modal.designer.agent_options,
            modal.designer.agent_selected,
            area,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::PromptmaxEnabled => render_checkbox(
            frame,
            app,
            area,
            "Promptmax",
            "brief the executor before it runs",
            modal.promptmax_enabled,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::PromptmaxMega => render_checkbox(
            frame,
            app,
            area,
            "Promptmax · Mega",
            "mega prompt (off: expanded)",
            modal.promptmax_mega,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::PromptmaxBackend => render_select_filtered(
            frame,
            app,
            "Promptmax · Backend",
            &modal.promptmax.backend_options,
            modal.promptmax.backend_selected,
            area,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
            Some(&modal.promptmax.backend_filter),
            modal.filter_error == Some(field),
        ),
        DialogField::PromptmaxModel => render_select_filtered(
            frame,
            app,
            "Promptmax · Model",
            &modal.promptmax.model_options,
            modal.promptmax.model_selected,
            area,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
            Some(&modal.promptmax.model_filter),
            modal.filter_error == Some(field),
        ),
        DialogField::PromptmaxEffort => render_select(
            frame,
            app,
            "Promptmax · Effort",
            &modal.promptmax.effort_options,
            modal.promptmax.effort_selected,
            area,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::PromptmaxAgent => render_select(
            frame,
            app,
            "Promptmax · Agent",
            &modal.promptmax.agent_options,
            modal.promptmax.agent_selected,
            area,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::ReviewerEnabled => render_checkbox(
            frame,
            app,
            area,
            "Reviewer",
            "run a reviewer bot before human Review",
            modal.reviewer_enabled,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::ReviewerBackend => render_select_filtered(
            frame,
            app,
            "Reviewer · Backend",
            &modal.reviewer.backend_options,
            modal.reviewer.backend_selected,
            area,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
            Some(&modal.reviewer.backend_filter),
            modal.filter_error == Some(field),
        ),
        DialogField::ArbiterBackend => render_select_filtered(
            frame,
            app,
            "Arbiter · Backend",
            &modal.arbiter.backend_options,
            modal.arbiter.backend_selected,
            area,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
            Some(&modal.arbiter.backend_filter),
            modal.filter_error == Some(field),
        ),
        DialogField::ReviewerModel => render_select_filtered(
            frame,
            app,
            "Reviewer · Model",
            &modal.reviewer.model_options,
            modal.reviewer.model_selected,
            area,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
            Some(&modal.reviewer.model_filter),
            modal.filter_error == Some(field),
        ),
        DialogField::ArbiterModel => render_select_filtered(
            frame,
            app,
            "Arbiter · Model",
            &modal.arbiter.model_options,
            modal.arbiter.model_selected,
            area,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
            Some(&modal.arbiter.model_filter),
            modal.filter_error == Some(field),
        ),
        DialogField::ReviewerEffort => render_select(
            frame,
            app,
            "Reviewer · Effort",
            &modal.reviewer.effort_options,
            modal.reviewer.effort_selected,
            area,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::ArbiterEffort => render_select(
            frame,
            app,
            "Arbiter · Effort",
            &modal.arbiter.effort_options,
            modal.arbiter.effort_selected,
            area,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::ReviewerAgent => render_select(
            frame,
            app,
            "Reviewer · Agent",
            &modal.reviewer.agent_options,
            modal.reviewer.agent_selected,
            area,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::ArbiterAgent => render_select(
            frame,
            app,
            "Arbiter · Agent",
            &modal.arbiter.agent_options,
            modal.arbiter.agent_selected,
            area,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::ReviewerOnChanges => render_select(
            frame,
            app,
            "Reviewer · On changes requested",
            &modal.reviewer_on_changes_options,
            modal.reviewer_on_changes_selected,
            area,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::ReviewerMaxRounds => render_textarea(
            frame,
            app,
            &modal.reviewer_max_rounds,
            area,
            "Reviewer · Max bounce rounds (0 = unlimited)",
            modal.active_field() == field,
            app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::AutoModeEnabled => render_checkbox(
            frame,
            app,
            area,
            "Auto mode",
            "work unattended on every project",
            modal.auto_mode_enabled,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::AutoModeArbiter => render_checkbox(
            frame,
            app,
            area,
            "Questions",
            "arbiter agent answers (off: agent decides)",
            modal.auto_mode_arbiter,
            modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::AutoModeArbiterTimeout => render_textarea(
            frame,
            app,
            &modal.auto_mode_arbiter_timeout,
            area,
            "Arbiter · Timeout, seconds",
            modal.active_field() == field,
            app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::ArchiveRetentionDays => render_textarea(
            frame,
            app,
            &modal.archive_retention_days,
            area,
            "Archive retention, days (0 = off)",
            modal.active_field() == field,
            app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::DecisionStaleDays => render_textarea(
            frame,
            app,
            &modal.decision_stale_days,
            area,
            "Decision stale, days (0 = off)",
            modal.active_field() == field,
            app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::AutoModeMaxResolverRuns => render_textarea(
            frame,
            app,
            &modal.auto_mode_max_resolver_runs,
            area,
            "Conflicts · Max resolver runs per task",
            modal.active_field() == field,
            app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::IsolationStatus => render_isolation_status(frame, app, modal, area),
        DialogField::SubInvestigation
        | DialogField::SubImplementation
        | DialogField::SubFix
        | DialogField::SubReview
        | DialogField::ExecutorMiddle1
        | DialogField::ExecutorMiddle2
        | DialogField::ExecutorMiddle3
        | DialogField::ExecutorCheap1
        | DialogField::ExecutorCheap2
        | DialogField::ExecutorCheap3 => {
            let slot = executor_slot_index(field);
            let label = match slot {
                0..=2 => format!("Executor · Middle {}", slot + 1),
                3..=5 => format!("Executor · Cheap {}", slot - 2),
                _ => format!("Subagent · {}", crate::core::config::CHILD_PHASES[slot - 6]),
            };
            let filter = &modal.executor_filters[slot];
            let selected = modal.executor_selected[slot];
            render_select_filtered(
                frame,
                app,
                &label,
                &modal.executor_slot_options,
                selected,
                area,
                modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
                Some(filter),
                modal.filter_error == Some(field),
            );
        }
        DialogField::ExecutorWeekThreshold => render_textarea(
            frame,
            app,
            &modal.executor_week_threshold,
            area,
            "Executor · Week quota floor % (out of quota below)",
            modal.active_field() == field,
            app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::ExecutorFiveHourThreshold => render_textarea(
            frame,
            app,
            &modal.executor_five_hour_threshold,
            area,
            "Executor · 5h quota floor % (out of quota below)",
            modal.active_field() == field,
            app.is_hovered(HitAction::ModalField(field)),
        ),
        DialogField::InheritAgent
        | DialogField::InheritLimits
        | DialogField::InheritCommon
        | DialogField::InheritTaskSort
        | DialogField::InheritDetailTab
        | DialogField::InheritPlacement
        | DialogField::InheritDesigner
        | DialogField::InheritReviewer
        | DialogField::InheritSubagents
        | DialogField::InheritExecutor => {
            let Some(group) = inherit_checkbox_group(field) else {
                return;
            };
            render_inherit_checkbox(
                frame,
                app,
                area,
                group,
                modal.inherit.get(group),
                modal.active_field() == field || app.is_hovered(HitAction::ModalField(field)),
            );
        }
        _ => {}
    }
}

/// One borderless row: `☑ Inherit <group> from global` (Space toggles, like
/// every checkbox). Ticked, the group's fields below show the global values
/// and cannot be edited.
fn render_inherit_checkbox(
    frame: &mut Frame<'_>,
    app: &App,
    area: Rect,
    group: InheritGroup,
    checked: bool,
    active: bool,
) {
    let label = match group {
        InheritGroup::Agent => "agent",
        InheritGroup::Limits => "limits",
        InheritGroup::Common => "thread & restarts",
        InheritGroup::TaskSort => "task sorting",
        InheritGroup::DetailTab => "task screen",
        InheritGroup::Designer => "designer",
        InheritGroup::Reviewer => "reviewer",
        InheritGroup::Executor => "executors",
        InheritGroup::Placement => "runner",
        InheritGroup::FanOut => "fan-out",
        InheritGroup::Subagents => "subagents",
    };
    let mark = if checked { "☑" } else { "☐" };
    let style = if active {
        Style::default()
            .fg(app.theme.focus)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(app.theme.fg)
    };
    frame.render_widget(
        Paragraph::new(format!(" {mark} Inherit {label} from global")).style(style),
        area,
    );
}

/// A launcher row: bordered line summarizing a nested popup's staged values,
/// opened with Enter or a click.
fn render_launcher_row(
    frame: &mut Frame<'_>,
    app: &App,
    modal: &ModalState,
    field: DialogField,
    area: Rect,
    title: &str,
    summary: &str,
) {
    let active = modal.active_field() == field || app.is_hovered(HitAction::ModalField(field));
    let border = if active {
        app.theme.focus
    } else {
        app.theme.border
    };
    let suffix = "  › Enter to configure";
    let summary_width =
        usize::from(area.width.saturating_sub(2)).saturating_sub(suffix.chars().count());
    let label = format!("{}{}", truncate_display(summary, summary_width), suffix);
    frame.render_widget(
        Paragraph::new(label).block(
            Block::default()
                .title(format!(" {title} "))
                .borders(Borders::ALL)
                .border_style(Style::default().fg(border)),
        ),
        area,
    );
}

fn render_agent_launcher(
    frame: &mut Frame<'_>,
    app: &App,
    modal: &ModalState,
    slot: AgentSlot,
    area: Rect,
    title: &str,
) {
    let field = match slot {
        AgentSlot::Primary => DialogField::AgentSettings,
        AgentSlot::Designer => DialogField::DesignerAgentSettings,
        AgentSlot::Promptmax => DialogField::PromptmaxAgentSettings,
        AgentSlot::Reviewer => DialogField::ReviewerAgentSettings,
        AgentSlot::Arbiter => DialogField::ArbiterAgentSettings,
    };
    let role = (slot == AgentSlot::Primary)
        .then(|| raw_textarea_text(&modal.role))
        .filter(|role| matches!(role.trim(), "orchestrator" | "auto"));
    let values = [
        modal.backend_text_for(slot),
        modal.model_text_for(slot),
        modal.effort_text_for(slot),
        role,
    ];
    let summary = values
        .into_iter()
        .flatten()
        .map(|value| sanitize_terminal_text(&value))
        .collect::<Vec<_>>()
        .join(" · ");
    let summary = if summary.is_empty() {
        "defaults".to_string()
    } else {
        summary
    };
    render_launcher_row(frame, app, modal, field, area, title, &summary);
}

fn render_options_launcher(frame: &mut Frame<'_>, app: &App, modal: &ModalState, area: Rect) {
    let mut parts = Vec::new();
    if modal.silence {
        parts.push("silence".to_string());
    }
    if modal.use_orchestrator {
        parts.push("planner".to_string());
    }
    if modal.use_promptmax {
        parts.push("promptmax".to_string());
    }
    if modal.use_designer {
        parts.push("designer".to_string());
    }
    if modal.use_reviewer {
        parts.push("reviewer".to_string());
    }
    if modal.planned_launch {
        let time = sanitize_terminal_text(&textarea_text(&modal.launch_time));
        parts.push(if time.is_empty() {
            "planned launch".to_string()
        } else {
            format!("launch at {time}")
        });
    }
    let summary = if parts.is_empty() {
        "off".to_string()
    } else {
        parts.join(" · ")
    };
    render_launcher_row(
        frame,
        app,
        modal,
        DialogField::TaskOptions,
        area,
        "Options",
        &summary,
    );
}

/// Links row of the task form: the nearest tasks this one starts after — the
/// chain target (auto-runs when it reaches Review) and every orchestrator
/// dependency, ✓ marking the ones already finished — plus the Clear button.
fn render_links_row(frame: &mut Frame<'_>, app: &App, modal: &ModalState, area: Rect) {
    let field = DialogField::Links;
    let active = modal.active_field() == field || app.is_hovered(HitAction::ModalField(field));
    let border = if active {
        app.theme.focus
    } else {
        app.theme.border
    };
    let summary = links_summary(app, modal);
    let (summary, suffix) = if summary.is_empty() {
        ("none".to_string(), "")
    } else {
        (summary, "  › Enter clears")
    };
    let summary_width =
        usize::from(area.width.saturating_sub(2)).saturating_sub(suffix.chars().count());
    let label = format!("{}{}", truncate_display(&summary, summary_width), suffix);
    frame.render_widget(
        Paragraph::new(label).block(
            Block::default()
                .title(" Runs after ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(border)),
        ),
        area,
    );
}

fn links_summary(app: &App, modal: &ModalState) -> String {
    let mut parts = Vec::new();
    if let Some(chain) = modal.chain_text() {
        parts.push(format!("chain: {}", sanitize_terminal_text(&chain)));
    }
    if !modal.depends_on.is_empty() {
        let tasks: Vec<Task> = app
            .board
            .columns
            .iter()
            .flat_map(|column| column.tasks.iter().cloned())
            .collect();
        let index = crate::core::graph::index_by_id(&tasks);
        let deps = modal
            .depends_on
            .iter()
            .map(|id| {
                let id_text = sanitize_terminal_text(id);
                match index.get(id.as_str()) {
                    Some(task) if crate::core::graph::is_satisfied(task) => format!("{id_text} ✓"),
                    Some(_) => id_text,
                    None => format!("{id_text} (gone)"),
                }
            })
            .collect::<Vec<_>>();
        parts.push(format!("plan: {}", deps.join(", ")));
    }
    parts.join(" · ")
}

/// Read-only row: whether worktree isolation can run in this project. The
/// probe was taken once when the dialog opened (`modal.isolation_status`);
/// changes to git or the repository show after closing and reopening.
fn render_isolation_status(frame: &mut Frame<'_>, app: &App, modal: &ModalState, area: Rect) {
    let Some(availability) = &modal.isolation_status else {
        return;
    };
    let (value, color) = if availability.is_available() {
        (availability.to_string(), app.theme.ok)
    } else {
        (format!("unavailable — {availability}"), app.theme.err)
    };
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::raw("Worktree isolation: "),
            Span::styled(value, Style::default().fg(color)),
        ]))
        .block(
            Block::default()
                .title(" Isolation ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(app.theme.border)),
        ),
        area,
    );
}

fn register_task_options(
    hitboxes: &mut Vec<Hitbox>,
    modal: &ModalState,
    field: DialogField,
    area: Rect,
) {
    let (count, selected) = match field {
        DialogField::Backend => (modal.backend_options.len(), modal.backend_selected),
        DialogField::Model => (modal.model_options.len(), modal.model_selected),
        DialogField::Effort => (modal.effort_options.len(), modal.effort_selected),
        DialogField::Agent => (modal.agent_options.len(), modal.agent_selected),
        DialogField::Theme => (modal.theme_options.len(), modal.theme_selected),
        DialogField::TaskSort => (modal.task_sort_options.len(), modal.task_sort_selected),
        DialogField::ProjectSort => (
            modal.project_sort_options.len(),
            modal.project_sort_selected,
        ),
        DialogField::ProjectVisibility => (
            modal.project_visibility.len(),
            modal.project_visibility_selected,
        ),
        DialogField::DecisionList => (modal.decision_list_len(), modal.decision_selected),
        DialogField::DecisionTags => (modal.decision_tags.len(), modal.decision_tags_selected),
        DialogField::LimitsVisibility => (
            modal.limits_visibility.len(),
            modal.limits_visibility_selected,
        ),
        DialogField::BackendOrder => (modal.backend_order.len(), modal.backend_order_selected),
        DialogField::ChainTo => (modal.chain_options.len(), modal.chain_selected),
        DialogField::DesignerBackend => (
            modal.designer.backend_options.len(),
            modal.designer.backend_selected,
        ),
        DialogField::DesignerModel => (
            modal.designer.model_options.len(),
            modal.designer.model_selected,
        ),
        DialogField::DesignerEffort => (
            modal.designer.effort_options.len(),
            modal.designer.effort_selected,
        ),
        DialogField::DesignerAgent => (
            modal.designer.agent_options.len(),
            modal.designer.agent_selected,
        ),
        DialogField::PromptmaxBackend => (
            modal.promptmax.backend_options.len(),
            modal.promptmax.backend_selected,
        ),
        DialogField::PromptmaxModel => (
            modal.promptmax.model_options.len(),
            modal.promptmax.model_selected,
        ),
        DialogField::PromptmaxEffort => (
            modal.promptmax.effort_options.len(),
            modal.promptmax.effort_selected,
        ),
        DialogField::PromptmaxAgent => (
            modal.promptmax.agent_options.len(),
            modal.promptmax.agent_selected,
        ),
        DialogField::ReviewerBackend => (
            modal.reviewer.backend_options.len(),
            modal.reviewer.backend_selected,
        ),
        DialogField::ArbiterBackend => (
            modal.arbiter.backend_options.len(),
            modal.arbiter.backend_selected,
        ),
        DialogField::ReviewerModel => (
            modal.reviewer.model_options.len(),
            modal.reviewer.model_selected,
        ),
        DialogField::ArbiterModel => (
            modal.arbiter.model_options.len(),
            modal.arbiter.model_selected,
        ),
        DialogField::ReviewerEffort => (
            modal.reviewer.effort_options.len(),
            modal.reviewer.effort_selected,
        ),
        DialogField::ArbiterEffort => (
            modal.arbiter.effort_options.len(),
            modal.arbiter.effort_selected,
        ),
        DialogField::ReviewerAgent => (
            modal.reviewer.agent_options.len(),
            modal.reviewer.agent_selected,
        ),
        DialogField::ArbiterAgent => (
            modal.arbiter.agent_options.len(),
            modal.arbiter.agent_selected,
        ),
        DialogField::ReviewerOnChanges => (
            modal.reviewer_on_changes_options.len(),
            modal.reviewer_on_changes_selected,
        ),
        DialogField::SubInvestigation
        | DialogField::SubImplementation
        | DialogField::SubFix
        | DialogField::SubReview
        | DialogField::ExecutorMiddle1
        | DialogField::ExecutorMiddle2
        | DialogField::ExecutorMiddle3
        | DialogField::ExecutorCheap1
        | DialogField::ExecutorCheap2
        | DialogField::ExecutorCheap3 => (
            modal.executor_slot_options.len(),
            modal.executor_selected[executor_slot_index(field)],
        ),
        _ => (0, 0),
    };
    if field == DialogField::DecisionList {
        register_decision_rows(hitboxes, area, modal);
        return;
    }
    if modal.field_filter(field).is_some() {
        register_filtered_options(
            hitboxes,
            area,
            field,
            &modal.visible_options(field),
            selected,
        );
        return;
    }
    register_options(hitboxes, area, field, count, selected);
}

/// Hitboxes for a filtered selector. Rows are laid out below the filter line,
/// and each row carries the option's index in the unfiltered list so clicks
/// resolve to the same option `select_option` expects.
fn register_filtered_options(
    hitboxes: &mut Vec<Hitbox>,
    area: Rect,
    field: DialogField,
    visible: &[usize],
    selected: usize,
) {
    let rows = area.height.saturating_sub(3) as usize;
    let highlight = visible
        .iter()
        .position(|index| *index == selected)
        .unwrap_or(0);
    let start = list_viewport_start(highlight, visible.len(), rows);
    for (offset, option) in visible
        .iter()
        .enumerate()
        .skip(start)
        .take(rows)
        .map(|(position, option)| (position - start, *option))
    {
        hitboxes.insert(
            0,
            Hitbox {
                area: Rect {
                    x: area.x.saturating_add(1),
                    y: area.y.saturating_add(2 + offset as u16),
                    width: area.width.saturating_sub(2),
                    height: 1,
                },
                action: HitAction::ModalOption {
                    field,
                    index: option,
                },
            },
        );
    }
}

fn render_select(
    frame: &mut Frame<'_>,
    app: &App,
    title: &str,
    options: &[SelectOption],
    selected: usize,
    area: Rect,
    active: bool,
) {
    render_select_filtered(
        frame, app, title, options, selected, area, active, None, false,
    );
}

/// Draw a selector, optionally with a filter row above the options. `filter`
/// is `Some` only for selectors that opt into filtering; `error` paints the
/// section in the error colour after Enter found nothing to select.
#[allow(clippy::too_many_arguments)]
fn render_select_filtered(
    frame: &mut Frame<'_>,
    app: &App,
    title: &str,
    options: &[SelectOption],
    selected: usize,
    area: Rect,
    active: bool,
    filter: Option<&str>,
    error: bool,
) {
    let field = select_field_from_title(title);
    // Hover lights the border; only real focus counts as being inside.
    let focused = active;
    let active = field
        .map(|field| active || select_field_hovered(app, field, options.len()))
        .unwrap_or(active);
    let visible = match filter {
        Some(filter) => filtered_indices(options, filter),
        None => (0..options.len()).collect::<Vec<_>>(),
    };
    let mut items = visible
        .iter()
        .map(|index| {
            let mut item = ListItem::new(sanitize_terminal_text(&options[*index].label));
            if let Some(field) = field {
                item = item.style(option_hover_style(
                    app,
                    HitAction::ModalOption {
                        field,
                        index: *index,
                    },
                ));
            }
            item
        })
        .collect::<Vec<_>>();
    let matched = !items.is_empty();
    if !matched {
        let placeholder = if filter.is_some() && !options.is_empty() {
            "no matches"
        } else {
            "-"
        };
        items.push(ListItem::new(placeholder).style(Style::default().fg(app.theme.muted)));
    }
    // A selection outside the filtered list highlights the first match, which
    // is exactly the option Enter would commit.
    let highlight = visible
        .iter()
        .position(|index| *index == selected)
        .unwrap_or(0);
    let border = select_border(app, active, error);
    let coloured = highlight_coloured(focused);
    let block = inside_border(
        Block::default()
            .title(format!(" <> {title} "))
            .borders(Borders::ALL)
            .border_style(Style::default().fg(border)),
        focused,
    );
    let Some(filter) = filter else {
        render_list_in(
            frame,
            app,
            items,
            highlight,
            area,
            Some(block),
            true,
            coloured,
        );
        return;
    };
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 {
        return;
    }
    frame.render_widget(filter_line(app, filter, error), Rect { height: 1, ..inner });
    render_list_in(
        frame,
        app,
        items,
        highlight,
        Rect {
            y: inner.y.saturating_add(1),
            height: inner.height.saturating_sub(1),
            ..inner
        },
        None,
        matched,
        coloured,
    );
}

fn select_border(app: &App, active: bool, error: bool) -> ratatui::style::Color {
    if error {
        app.theme.err
    } else if active {
        app.theme.focus
    } else {
        app.theme.border
    }
}

fn filter_line(app: &App, filter: &str, error: bool) -> Paragraph<'static> {
    let prefix = ratatui::text::Span::styled(
        "/ ",
        Style::default().fg(if error {
            app.theme.err
        } else {
            app.theme.muted
        }),
    );
    let body = if filter.is_empty() {
        ratatui::text::Span::styled(
            "type to filter",
            Style::default()
                .fg(app.theme.muted)
                .add_modifier(Modifier::ITALIC),
        )
    } else {
        ratatui::text::Span::styled(
            sanitize_terminal_text(filter),
            Style::default()
                .fg(if error { app.theme.err } else { app.theme.fg })
                .add_modifier(Modifier::BOLD),
        )
    };
    Paragraph::new(Line::from(vec![prefix, body]))
}

fn select_field_hovered(app: &App, field: DialogField, option_count: usize) -> bool {
    app.is_hovered(HitAction::ModalField(field))
        || (0..option_count).any(|index| app.is_hovered(HitAction::ModalOption { field, index }))
}

fn select_field_from_title(title: &str) -> Option<DialogField> {
    match title {
        "Kind" => Some(DialogField::MessageKind),
        "Status" => Some(DialogField::TargetStatus),
        "Backend" => Some(DialogField::Backend),
        "Model" => Some(DialogField::Model),
        "Effort" => Some(DialogField::Effort),
        "Agent" => Some(DialogField::Agent),
        "Designer · Backend" => Some(DialogField::DesignerBackend),
        "Designer · Model" => Some(DialogField::DesignerModel),
        "Designer · Effort" => Some(DialogField::DesignerEffort),
        "Designer · Agent" => Some(DialogField::DesignerAgent),
        "Promptmax · Backend" => Some(DialogField::PromptmaxBackend),
        "Promptmax · Model" => Some(DialogField::PromptmaxModel),
        "Promptmax · Effort" => Some(DialogField::PromptmaxEffort),
        "Promptmax · Agent" => Some(DialogField::PromptmaxAgent),
        "Reviewer · Backend" => Some(DialogField::ReviewerBackend),
        "Arbiter · Backend" => Some(DialogField::ArbiterBackend),
        "Reviewer · Model" => Some(DialogField::ReviewerModel),
        "Arbiter · Model" => Some(DialogField::ArbiterModel),
        "Reviewer · Effort" => Some(DialogField::ReviewerEffort),
        "Arbiter · Effort" => Some(DialogField::ArbiterEffort),
        "Reviewer · Agent" => Some(DialogField::ReviewerAgent),
        "Arbiter · Agent" => Some(DialogField::ArbiterAgent),
        "Chain to" => Some(DialogField::ChainTo),
        "Theme" => Some(DialogField::Theme),
        "Task sorting" => Some(DialogField::TaskSort),
        "Project sorting" => Some(DialogField::ProjectSort),
        _ => None,
    }
}

fn option_hover_style(app: &App, action: HitAction) -> Style {
    if app.is_hovered(action) {
        Style::default()
            .fg(app.theme.focus)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default()
    }
}

fn render_list(
    frame: &mut Frame<'_>,
    app: &App,
    title: &str,
    items: Vec<ListItem<'static>>,
    selected: usize,
    area: Rect,
    active: bool,
) {
    let border = if active {
        app.theme.focus
    } else {
        app.theme.border
    };
    let block = Block::default()
        .title(title.to_string())
        .borders(Borders::ALL)
        .border_style(Style::default().fg(border));
    render_list_in(
        frame,
        app,
        items,
        selected,
        area,
        Some(block),
        true,
        highlight_coloured(active),
    );
}

/// Render list items into `area`. `block` is `None` when the caller already
/// drew the surrounding border (filterable selectors reserve a row inside it),
/// and `highlight` is false when there is nothing selectable to point at.
/// `coloured` paints the pointed-at row in the focus colour; otherwise only
/// the marker shows which row is current.
#[allow(clippy::too_many_arguments)]
fn render_list_in(
    frame: &mut Frame<'_>,
    app: &App,
    items: Vec<ListItem<'static>>,
    selected: usize,
    area: Rect,
    block: Option<Block<'static>>,
    highlight: bool,
    coloured: bool,
) {
    let mut state = ListState::default();
    let selected = selected.min(items.len().saturating_sub(1));
    state.select(highlight.then_some(selected));
    let chrome = if block.is_some() { 2 } else { 0 };
    // First drawn row. Mixed-height rows (the Decisions list) cannot reuse
    // the first row's height, so this is the same window the hitboxes use.
    let heights: Vec<usize> = items.iter().map(ListItem::height).collect();
    let (start, _) = list_window(
        &heights,
        selected,
        area.height.saturating_sub(chrome) as usize,
    );
    *state.offset_mut() = start;
    let highlight_style = if coloured {
        Style::default()
            .fg(app.theme.focus)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default()
    };
    let mut list = List::new(items)
        .highlight_symbol("› ")
        .highlight_style(highlight_style);
    if let Some(block) = block {
        list = list.block(block);
    }
    frame.render_stateful_widget(list, area, &mut state);
}

fn render_form_buttons(
    frame: &mut Frame<'_>,
    app: &App,
    modal: &ModalState,
    area: Rect,
    hitboxes: &mut Vec<Hitbox>,
) {
    let (buttons, error_area) = form_footer_areas(modal, area);
    render_form_error(frame, app, modal, error_area);
    let save_active = modal.active_field() == DialogField::Confirm
        || app.is_hovered(HitAction::ModalButton(ModalButton::Save));
    let cancel_active = modal.active_field() == DialogField::Cancel
        || app.is_hovered(HitAction::ModalButton(ModalButton::Cancel));
    render_buttons(
        frame,
        app,
        buttons,
        "Save",
        save_active,
        "Cancel",
        cancel_active,
    );
    register_buttons(hitboxes, buttons, ModalButton::Save, ModalButton::Cancel);
}

/// Split a form footer between its error text and the button block. With an
/// error the text takes the hint line too and wraps over two lines, so a
/// refusal that explains itself is read, not cut off. No error: the whole
/// area is the button block.
fn form_footer_areas(modal: &ModalState, area: Rect) -> (Rect, Option<Rect>) {
    match (&modal.error, area.height) {
        (Some(_), height) if height >= 5 => (
            Rect {
                y: area.y.saturating_add(2),
                height: height.saturating_sub(2),
                ..area
            },
            Some(Rect { height: 2, ..area }),
        ),
        (Some(_), height) if height >= 4 => (
            Rect {
                y: area.y.saturating_add(1),
                height: height.saturating_sub(1),
                ..area
            },
            Some(Rect { height: 1, ..area }),
        ),
        _ => (area, None),
    }
}

fn render_form_error(
    frame: &mut Frame<'_>,
    app: &App,
    modal: &ModalState,
    error_area: Option<Rect>,
) {
    if let (Some(error), Some(error_area)) = (&modal.error, error_area) {
        frame.render_widget(
            Paragraph::new(sanitize_terminal_text(error))
                .wrap(Wrap { trim: false })
                .style(Style::default().fg(app.theme.err)),
            error_area,
        );
    }
}

/// The Decision editor footer: the error line, then `[ Save ] [ Delete ]
/// [ Cancel ]`. Delete is drawn only for an existing record (a new one has
/// no Delete field either); its hitbox opens the Ctrl+D confirmation.
fn render_decision_form_buttons(
    frame: &mut Frame<'_>,
    app: &App,
    modal: &ModalState,
    area: Rect,
    hitboxes: &mut Vec<Hitbox>,
) {
    let (buttons, error_area) = form_footer_areas(modal, area);
    render_form_error(frame, app, modal, error_area);
    let hovered = |button| app.is_hovered(HitAction::ModalButton(button));
    let save_active = modal.active_field() == DialogField::Confirm || hovered(ModalButton::Save);
    let delete_active =
        modal.active_field() == DialogField::DecisionDelete || hovered(ModalButton::Delete);
    let cancel_active = modal.active_field() == DialogField::Cancel || hovered(ModalButton::Cancel);
    let with_delete = modal.decision_popup_id().is_some();
    let mut row = vec![
        Span::styled("[ Save ]", button_style(app, save_active)),
        Span::raw("  "),
    ];
    let mut actions = vec![ModalButton::Save];
    if with_delete {
        row.push(Span::styled("[ Delete ]", button_style(app, delete_active)));
        row.push(Span::raw("  "));
        actions.push(ModalButton::Delete);
    }
    row.push(Span::styled("[ Cancel ]", button_style(app, cancel_active)));
    actions.push(ModalButton::Cancel);
    let save_hint = "(Ctrl + S)";
    let (block_nav, editing) = RENDER_FOCUS.with(std::cell::Cell::get);
    let nav_hint = match (block_nav, editing) {
        (false, _) => "use Tab, Enter or Shift + Tab to navigate",
        (true, false) => "↑/↓ pick block · Enter edit · Tab next",
        (true, true) => "Esc back to blocks · Tab/Shift+Tab next",
    };
    let hint_width = area.width.saturating_sub(2) as usize;
    let hint_gap = hint_width
        .saturating_sub(save_hint.len() + nav_hint.chars().count())
        .max(1);
    frame.render_widget(
        Paragraph::new(vec![
            Line::from(row),
            Line::from(vec![
                Span::styled(save_hint, Style::default().fg(app.theme.muted)),
                Span::raw(" ".repeat(hint_gap)),
                Span::styled(nav_hint, Style::default().fg(app.theme.muted)),
            ]),
        ])
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(app.theme.border)),
        ),
        buttons,
    );
    register_button_row(hitboxes, buttons, &actions);
}

fn render_confirm_buttons(
    frame: &mut Frame<'_>,
    app: &App,
    modal: &ModalState,
    area: Rect,
    hitboxes: &mut Vec<Hitbox>,
) {
    let buttons = Rect {
        y: area.y.saturating_add(area.height.saturating_sub(3)),
        height: area.height.min(3),
        ..area
    };
    render_buttons(
        frame,
        app,
        buttons,
        "Yes",
        modal.confirm_yes_selected || app.is_hovered(HitAction::ModalButton(ModalButton::Yes)),
        "No",
        !modal.confirm_yes_selected || app.is_hovered(HitAction::ModalButton(ModalButton::No)),
    );
    register_buttons(hitboxes, buttons, ModalButton::Yes, ModalButton::No);
}

fn render_discard_confirm(
    frame: &mut Frame<'_>,
    app: &App,
    modal: &ModalState,
    area: Rect,
    hitboxes: &mut Vec<Hitbox>,
) {
    frame.render_widget(
        Paragraph::new("Discard changes?")
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(app.theme.warn)),
            )
            .style(Style::default().bg(app.theme.bg).fg(app.theme.fg)),
        area,
    );
    render_confirm_buttons(frame, app, modal, area, hitboxes);
}

fn render_decision_delete_confirm(
    frame: &mut Frame<'_>,
    app: &App,
    modal: &ModalState,
    area: Rect,
    hitboxes: &mut Vec<Hitbox>,
) {
    let message = format!(
        "Delete decision {}?",
        modal.decision_popup_id().unwrap_or("")
    );
    frame.render_widget(
        Paragraph::new(message)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(app.theme.warn)),
            )
            .style(Style::default().bg(app.theme.bg).fg(app.theme.fg)),
        area,
    );
    render_confirm_buttons(frame, app, modal, area, hitboxes);
}

fn render_buttons(
    frame: &mut Frame<'_>,
    app: &App,
    area: Rect,
    left: &str,
    left_active: bool,
    right: &str,
    right_active: bool,
) {
    let left_style = button_style(app, left_active);
    let right_style = button_style(app, right_active);
    let content = if left == "Save" && right == "Cancel" {
        let save_hint = "(Ctrl + S)";
        let (block_nav, editing) = RENDER_FOCUS.with(std::cell::Cell::get);
        let nav_hint = match (block_nav, editing) {
            (false, _) => "use Tab, Enter or Shift + Tab to navigate",
            (true, false) => "↑/↓ pick block · Enter edit · Tab next",
            (true, true) => "Esc back to blocks · Tab/Shift+Tab next",
        };
        let hint_width = area.width.saturating_sub(2) as usize;
        let hint_gap = hint_width
            .saturating_sub(save_hint.len() + nav_hint.chars().count())
            .max(1);
        vec![
            Line::from(vec![
                ratatui::text::Span::styled(format!("[ {left} ]"), left_style),
                ratatui::text::Span::raw("  "),
                ratatui::text::Span::styled(format!("[ {right} ]"), right_style),
            ]),
            Line::from(vec![
                ratatui::text::Span::styled(save_hint, Style::default().fg(app.theme.muted)),
                ratatui::text::Span::raw(" ".repeat(hint_gap)),
                ratatui::text::Span::styled(nav_hint, Style::default().fg(app.theme.muted)),
            ]),
        ]
    } else {
        vec![Line::from(vec![
            ratatui::text::Span::styled(format!("[ {left} ]"), left_style),
            ratatui::text::Span::raw("  "),
            ratatui::text::Span::styled(format!("[ {right} ]"), right_style),
        ])]
    };
    frame.render_widget(
        Paragraph::new(content).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(app.theme.border)),
        ),
        area,
    );
}

fn button_style(app: &App, active: bool) -> Style {
    if active {
        Style::default()
            .fg(app.theme.focus)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(app.theme.muted)
    }
}

fn register_field(hitboxes: &mut Vec<Hitbox>, area: Rect, field: DialogField) {
    hitboxes.push(Hitbox {
        area,
        action: HitAction::ModalField(field),
    });
}

/// Terminal lines one Decisions-list visual row occupies. Index 0 is the
/// leading "New decision" action; every rule is two lines.
fn decision_visual_row_height(index: usize) -> usize {
    if index == 0 { 1 } else { 2 }
}

/// First visible index and exclusive end for a top-to-bottom list, matching
/// ratatui `List` with scroll padding 0: start at the top and scroll just
/// far enough to show `selected`. An item that does not fully fit is omitted.
fn list_window(heights: &[usize], selected: usize, max_height: usize) -> (usize, usize) {
    if heights.is_empty() || max_height == 0 {
        return (0, 0);
    }
    let selected = selected.min(heights.len() - 1);
    let mut first = 0;
    let mut last = 0;
    let mut height = 0;
    for &item in heights {
        if height + item > max_height {
            break;
        }
        height += item;
        last += 1;
    }
    let mut guard = heights.len().saturating_add(1);
    while selected >= last && last < heights.len() && guard > 0 {
        guard -= 1;
        height += heights[last];
        last += 1;
        while height > max_height && first + 1 < last {
            height = height.saturating_sub(heights[first]);
            first += 1;
        }
        if heights[last - 1] > max_height {
            return (last - 1, last);
        }
    }
    while selected < first {
        first -= 1;
        height += heights[first];
        while height > max_height && last > first + 1 {
            last -= 1;
            height = height.saturating_sub(heights[last]);
        }
    }
    (first, last)
}

/// Hitboxes for the Decisions list. The leading row is one line and each
/// rule is two, so a uniform row step would land clicks on the wrong rule.
fn register_decision_rows(hitboxes: &mut Vec<Hitbox>, area: Rect, modal: &ModalState) {
    let count = modal.decision_list_len();
    let heights: Vec<usize> = (0..count).map(decision_visual_row_height).collect();
    let max_height = area.height.saturating_sub(2) as usize;
    let selected = modal.decision_selected.min(count.saturating_sub(1));
    let (start, end) = list_window(&heights, selected, max_height);
    let mut y = area.y.saturating_add(1);
    for (index, &row_height) in heights.iter().enumerate().take(end).skip(start) {
        let height = row_height as u16;
        hitboxes.insert(
            0,
            Hitbox {
                area: Rect {
                    x: area.x.saturating_add(1),
                    y,
                    width: area.width.saturating_sub(2),
                    height,
                },
                action: HitAction::ModalOption {
                    field: DialogField::DecisionList,
                    index,
                },
            },
        );
        y = y.saturating_add(height);
    }
}

fn register_options(
    hitboxes: &mut Vec<Hitbox>,
    area: Rect,
    field: DialogField,
    count: usize,
    selected: usize,
) {
    let row_height = option_row_height(field);
    let visible = area.height.saturating_sub(2) as usize / row_height;
    let start = list_viewport_start(selected, count, visible);
    for index in start..(start + visible).min(count) {
        hitboxes.insert(
            0,
            Hitbox {
                area: Rect {
                    x: area.x.saturating_add(1),
                    y: area
                        .y
                        .saturating_add(1 + ((index - start) * row_height) as u16),
                    width: area.width.saturating_sub(2),
                    height: row_height as u16,
                },
                action: HitAction::ModalOption { field, index },
            },
        );
    }
}

/// Terminal lines one option-list row occupies. The Decisions list is not
/// registered here (`register_decision_rows`): its leading row is one line
/// and each rule is two. Every selector this function serves is one line.
fn option_row_height(_field: DialogField) -> usize {
    1
}

fn list_viewport_start(selected: usize, count: usize, visible: usize) -> usize {
    if visible == 0 || count <= visible {
        return 0;
    }
    selected
        .min(count.saturating_sub(1))
        .saturating_add(1)
        .saturating_sub(visible)
        .min(count - visible)
}

fn register_buttons(hitboxes: &mut Vec<Hitbox>, area: Rect, left: ModalButton, right: ModalButton) {
    register_button_row(hitboxes, area, &[left, right]);
}

/// One hitbox per button, laid out like `render_buttons` and
/// `render_decision_form_buttons` draw them: `[ Label ]` runs of
/// [`button_width`] cells from the inner left edge, two spaces apart.
fn register_button_row(hitboxes: &mut Vec<Hitbox>, area: Rect, buttons: &[ModalButton]) {
    let y = area.y.saturating_add(1);
    let mut x = area.x.saturating_add(1);
    for button in buttons {
        hitboxes.push(Hitbox {
            area: Rect {
                x,
                y,
                width: button_width(*button),
                height: 1,
            },
            action: HitAction::ModalButton(*button),
        });
        x = x.saturating_add(button_width(*button) + 2);
    }
}

/// Cells `[ Label ]` takes; the labels are fixed in the renderers.
fn button_width(button: ModalButton) -> u16 {
    match button {
        ModalButton::Save => 8,
        ModalButton::Yes => 7,
        ModalButton::Cancel => 10,
        ModalButton::No => 6,
        ModalButton::Delete => 10,
    }
}
fn toggle_on_space(value: &mut bool, key: ratatui::crossterm::event::KeyEvent) {
    if key.code == ratatui::crossterm::event::KeyCode::Char(' ') {
        *value = !*value;
    }
}

fn cycle_text(
    textarea: &mut TextArea<'static>,
    values: &[&str],
    key: ratatui::crossterm::event::KeyEvent,
) {
    use ratatui::crossterm::event::KeyCode;
    if !matches!(
        key.code,
        KeyCode::Char(' ') | KeyCode::Left | KeyCode::Right
    ) {
        return;
    }
    let current = values
        .iter()
        .position(|value| *value == textarea.lines()[0])
        .unwrap_or(0);
    let delta = if key.code == KeyCode::Left {
        values.len() - 1
    } else {
        1
    };
    *textarea = one_line(values[(current + delta) % values.len()]);
}

fn render_checkbox(
    frame: &mut Frame<'_>,
    app: &App,
    area: Rect,
    title: &str,
    label: &str,
    checked: bool,
    active: bool,
) {
    let border = if active {
        app.theme.focus
    } else {
        app.theme.border
    };
    let mark = if checked { "☑" } else { "☐" };
    frame.render_widget(
        Paragraph::new(format!("{mark} {label} (Space toggles)")).block(inside_border(
            Block::default()
                .title(format!(" {title} "))
                .borders(Borders::ALL)
                .border_style(Style::default().fg(border)),
            active,
        )),
        area,
    );
}

/// The Projects tab checklist: a ticked row is shown in the projects list.
fn render_project_visibility(frame: &mut Frame<'_>, app: &App, modal: &ModalState, area: Rect) {
    let field = DialogField::ProjectVisibility;
    let active = modal.active_field() == field || app.is_hovered(HitAction::ModalField(field));
    let items = if modal.project_visibility.is_empty() {
        vec![ListItem::new("No registered projects").style(Style::default().fg(app.theme.muted))]
    } else {
        modal
            .project_visibility
            .iter()
            .enumerate()
            .map(|(index, row)| {
                let mark = if row.visible { "☑" } else { "☐" };
                ListItem::new(format!("{mark} {}", sanitize_terminal_text(&row.label))).style(
                    option_hover_style(app, HitAction::ModalOption { field, index }),
                )
            })
            .collect()
    };
    let focused = modal.active_field() == field;
    let block = inside_border(
        Block::default()
            .title(" Show in projects list (Space toggles) ")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(select_border(app, active, false))),
        focused,
    );
    render_list_in(
        frame,
        app,
        items,
        modal.project_visibility_selected,
        area,
        Some(block),
        true,
        highlight_coloured(focused),
    );
}

/// The Decisions tab list. The first row is always "New decision" (one
/// line, Enter or click opens a blank record). Each rule is two lines with
/// a fixed start so a long title or summary can only push its own end off:
/// the last-change date leads line one (red once it passes the global stale
/// threshold, whatever the status) and the status leads line two before the
/// summary. Hitbox positions are visual rows, matching `select_option`.
fn render_decision_list(frame: &mut Frame<'_>, app: &App, modal: &ModalState, area: Rect) {
    let field = DialogField::DecisionList;
    let active = modal.active_field() == field || app.is_hovered(HitAction::ModalField(field));
    let rows = modal.filtered_decision_rows();
    let now = crate::core::timefmt::now();
    let muted = Style::default().fg(app.theme.muted);
    let mut items = Vec::with_capacity(rows.len() + 1);
    items.push(ListItem::new("New decision").style(option_hover_style(
        app,
        HitAction::ModalOption { field, index: 0 },
    )));
    items.extend(rows.iter().enumerate().map(|(position, &index)| {
        let decision = &modal.decisions[index];
        let date = decision.updated_at.format("%d.%m.%Y").to_string();
        let date_style = if modal.decision_is_stale(decision, now) {
            Style::default().fg(app.theme.err)
        } else {
            muted
        };
        ListItem::new(vec![
            Line::from(vec![
                Span::styled(date, date_style),
                Span::raw("  "),
                Span::raw(sanitize_terminal_text(&decision.title)),
            ]),
            Line::from(vec![
                Span::styled(decision.status.to_string(), muted),
                Span::raw("  "),
                Span::styled(sanitize_terminal_text(&decision.summary), muted),
            ]),
        ])
        .style(option_hover_style(
            app,
            HitAction::ModalOption {
                field,
                index: position + 1,
            },
        ))
    }));
    let focused = modal.active_field() == field;
    let title = if !modal.decisions.is_empty() && rows.is_empty() {
        " Decisions · no tag match "
    } else {
        " Decisions "
    };
    let block = inside_border(
        Block::default()
            .title(title)
            .borders(Borders::ALL)
            .border_style(Style::default().fg(select_border(app, active, false))),
        focused,
    );
    render_list_in(
        frame,
        app,
        items,
        modal.decision_selected,
        area,
        Some(block),
        true,
        highlight_coloured(focused),
    );
}

/// The Decisions tab tag filter: a ticked tag is in the filter and a
/// decision matching any ticked tag stays visible; nothing ticked shows
/// every decision.
fn render_decision_tags(frame: &mut Frame<'_>, app: &App, modal: &ModalState, area: Rect) {
    let field = DialogField::DecisionTags;
    let active = modal.active_field() == field || app.is_hovered(HitAction::ModalField(field));
    let items = if modal.decision_tags.is_empty() {
        vec![ListItem::new("No tags").style(Style::default().fg(app.theme.muted))]
    } else {
        modal
            .decision_tags
            .iter()
            .enumerate()
            .map(|(index, row)| {
                let mark = if row.selected { "☑" } else { "☐" };
                ListItem::new(format!("{mark} {}", sanitize_terminal_text(&row.tag))).style(
                    option_hover_style(app, HitAction::ModalOption { field, index }),
                )
            })
            .collect()
    };
    let focused = modal.active_field() == field;
    let block = inside_border(
        Block::default()
            .title(" Filter by tag (Space toggles) ")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(select_border(app, active, false))),
        focused,
    );
    render_list_in(
        frame,
        app,
        items,
        modal.decision_tags_selected,
        area,
        Some(block),
        true,
        highlight_coloured(focused),
    );
}

/// The Limits tab checklist: a ticked provider is shown in the limits row.
fn render_limits_visibility(frame: &mut Frame<'_>, app: &App, modal: &ModalState, area: Rect) {
    let field = DialogField::LimitsVisibility;
    let active = modal.active_field() == field || app.is_hovered(HitAction::ModalField(field));
    let items = modal
        .limits_visibility
        .iter()
        .enumerate()
        .map(|(index, row)| {
            let mark = if row.visible { "☑" } else { "☐" };
            ListItem::new(format!("{mark} {}", sanitize_terminal_text(&row.label))).style(
                option_hover_style(app, HitAction::ModalOption { field, index }),
            )
        })
        .collect();
    let focused = modal.active_field() == field;
    let block = inside_border(
        Block::default()
            .title(" Show in limits row (Space toggles) ")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(select_border(app, active, false))),
        focused,
    );
    render_list_in(
        frame,
        app,
        items,
        modal.limits_visibility_selected,
        area,
        Some(block),
        true,
        highlight_coloured(focused),
    );
}

/// The Backends tab list: backend pickers in every project follow this order
/// and leave out unticked backends (unless a picker already selected one).
fn render_backend_order(frame: &mut Frame<'_>, app: &App, modal: &ModalState, area: Rect) {
    let field = DialogField::BackendOrder;
    let active = modal.active_field() == field || app.is_hovered(HitAction::ModalField(field));
    let items = if modal.backend_order.is_empty() {
        vec![ListItem::new("No configured backends").style(Style::default().fg(app.theme.muted))]
    } else {
        modal
            .backend_order
            .iter()
            .enumerate()
            .map(|(index, name)| {
                let mark = if modal.hidden_backends.contains(name) {
                    "☐"
                } else {
                    "☑"
                };
                ListItem::new(format!(
                    "{mark} {}. {}",
                    index + 1,
                    sanitize_terminal_text(name)
                ))
                .style(option_hover_style(
                    app,
                    HitAction::ModalOption { field, index },
                ))
            })
            .collect()
    };
    let focused = modal.active_field() == field;
    let block = inside_border(
        Block::default()
            .title(" Backends · Space toggles · Shift+↑/↓ or K/J moves ")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(select_border(app, active, false))),
        focused,
    );
    render_list_in(
        frame,
        app,
        items,
        modal.backend_order_selected,
        area,
        Some(block),
        true,
        highlight_coloured(focused),
    );
}

fn render_escape_to_projects(frame: &mut Frame<'_>, app: &App, modal: &ModalState, area: Rect) {
    let active = modal.active_field() == DialogField::EscapeToProjects
        || app.is_hovered(HitAction::ModalField(DialogField::EscapeToProjects));
    let border = if active {
        app.theme.focus
    } else {
        app.theme.border
    };
    let mark = if modal.escape_to_projects {
        "☑"
    } else {
        "☐"
    };
    frame.render_widget(
        Paragraph::new(format!(
            "{mark} Esc from board opens projects (Space toggles)"
        ))
        .block(inside_border(
            Block::default()
                .title(" Escape ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(border)),
            active,
        )),
        area,
    );
}

/// Only the focused text field draws its cursor and cursor-line underline;
/// every other field hides both.
pub(super) fn set_cursor_visible(textarea: &mut TextArea<'static>, visible: bool) {
    if visible {
        textarea.set_cursor_style(Style::default().add_modifier(Modifier::REVERSED));
        textarea.set_cursor_line_style(Style::default().add_modifier(Modifier::UNDERLINED));
    } else {
        textarea.set_cursor_style(Style::default());
        textarea.set_cursor_line_style(Style::default());
    }
}

fn render_textarea(
    frame: &mut Frame<'_>,
    app: &App,
    textarea: &TextArea<'static>,
    area: Rect,
    title: &str,
    focused: bool,
    hovered: bool,
) {
    let border = if focused || hovered {
        app.theme.focus
    } else {
        app.theme.border
    };
    let mut widget = textarea.clone();
    set_cursor_visible(&mut widget, shows_inside(focused));
    widget.set_block(inside_border(
        Block::default()
            .title(format!(" {title} "))
            .borders(Borders::ALL)
            .border_style(Style::default().fg(border)),
        focused,
    ));
    frame.render_widget(&widget, area);
}

fn render_description_textarea(
    frame: &mut Frame<'_>,
    app: &App,
    modal: &mut ModalState,
    area: Rect,
    focused: bool,
    hovered: bool,
) {
    let border = if focused || hovered {
        app.theme.focus
    } else {
        app.theme.border
    };
    // Project settings reuse the textarea for the board's agent instructions.
    let title = if matches!(modal.modal, Modal::Settings) {
        " Instructions for every task (Enter newline) "
    } else if matches!(modal.modal, Modal::GlobalSettings) {
        " Global instructions (not the solo executor) (Enter newline) "
    } else {
        " Description (Ctrl+V paste, Enter newline) "
    };
    set_cursor_visible(&mut modal.description, shows_inside(focused));
    modal.description.set_block(inside_border(
        Block::default()
            // Enter, Shift+Enter, and Alt+Enter all insert a newline. The
            // title names Enter because that is the key every terminal can
            // deliver; the modifiers are accepted too.
            .title(title)
            .borders(Borders::ALL)
            .border_style(Style::default().fg(border)),
        focused,
    ));
    frame.render_widget(&*modal.description, area);
}

fn render_project_form(
    frame: &mut Frame<'_>,
    app: &App,
    modal: &mut ModalState,
    area: Rect,
    path_label: &str,
    name_label: Option<&str>,
    hitboxes: &mut Vec<Hitbox>,
) {
    let show_path = matches!(
        modal.modal,
        Modal::NewProject | Modal::SetProjectPath { .. }
    );
    let show_name = matches!(modal.modal, Modal::NewProject | Modal::RenameProject { .. });
    let mut constraints = Vec::new();
    if show_path {
        constraints.push(Constraint::Length(3));
    }
    if show_name {
        constraints.push(Constraint::Length(3));
    }
    constraints.push(Constraint::Min(1));
    constraints.push(Constraint::Length(3));
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .split(area);
    let path_focused = modal.active_field() == DialogField::Description;
    let path_hovered = app.is_hovered(HitAction::ModalField(DialogField::Description));
    let name_focused = modal.active_field() == DialogField::Title;
    let name_hovered = app.is_hovered(HitAction::ModalField(DialogField::Title));
    let mut row = 0;
    if show_path {
        render_labeled_textarea(
            frame,
            app,
            &mut modal.description,
            rows[row],
            path_label,
            path_focused,
            path_hovered,
        );
        hitboxes.push(Hitbox {
            area: rows[row],
            action: HitAction::ModalField(DialogField::Description),
        });
        row += 1;
    }
    if show_name {
        let label = name_label.unwrap_or("Display name");
        render_labeled_textarea(
            frame,
            app,
            &mut modal.title,
            rows[row],
            label,
            name_focused,
            name_hovered,
        );
        hitboxes.push(Hitbox {
            area: rows[row],
            action: HitAction::ModalField(DialogField::Title),
        });
        row += 1;
    }
    let _ = row;
    render_form_buttons(
        frame,
        app,
        modal,
        *rows.last().expect("buttons row"),
        hitboxes,
    );
}

fn render_delete_project(
    frame: &mut Frame<'_>,
    app: &App,
    modal: &ModalState,
    area: Rect,
    name: &str,
    task_count: u32,
    hitboxes: &mut Vec<Hitbox>,
) {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(4),
            Constraint::Length(3),
            Constraint::Length(3),
        ])
        .split(area);
    let confirm = if modal.purge_data {
        format!(
            "Move project {} and its board data to the trash? It stays restorable for {} days (t on this screen).",
            sanitize_terminal_text(name),
            app.trash_retention_days()
        )
    } else {
        format!(
            "Unregister project {}? Board data stays in the store.",
            sanitize_terminal_text(name)
        )
    };
    frame.render_widget(
        Paragraph::new(vec![
            Line::from(confirm),
            Line::from("Space toggles whether board data goes to the trash."),
        ])
        .wrap(Wrap { trim: false }),
        rows[0],
    );
    let mark = if modal.purge_data { "☑" } else { "☐" };
    let active = modal.active_field() == DialogField::PurgeData
        || app.is_hovered(HitAction::ModalField(DialogField::PurgeData));
    let style = if active {
        Style::default().fg(app.theme.focus)
    } else {
        Style::default()
    };
    frame.render_widget(
        Paragraph::new(format!(
            "{mark} also move board data to the trash ({task_count} tasks)"
        ))
        .style(style),
        rows[1],
    );
    hitboxes.push(Hitbox {
        area: rows[1],
        action: HitAction::ModalField(DialogField::PurgeData),
    });
    let yes = if modal.purge_data {
        "Move to trash"
    } else {
        "Unregister"
    };
    render_buttons(
        frame,
        app,
        rows[2],
        yes,
        modal.confirm_yes_selected || app.is_hovered(HitAction::ModalButton(ModalButton::Yes)),
        "Cancel",
        !modal.confirm_yes_selected || app.is_hovered(HitAction::ModalButton(ModalButton::No)),
    );
    register_buttons(hitboxes, rows[2], ModalButton::Yes, ModalButton::No);
}

fn render_labeled_textarea(
    frame: &mut Frame<'_>,
    app: &App,
    textarea: &mut TextArea<'static>,
    area: Rect,
    title: &str,
    focused: bool,
    hovered: bool,
) {
    let border = if focused || hovered {
        app.theme.focus
    } else {
        app.theme.border
    };
    set_cursor_visible(textarea, shows_inside(focused));
    textarea.set_block(inside_border(
        Block::default()
            .title(format!(" {title} "))
            .borders(Borders::ALL)
            .border_style(Style::default().fg(border)),
        focused,
    ));
    frame.render_widget(&*textarea, area);
}

fn modal_title(modal: &Modal) -> &'static str {
    match modal {
        Modal::NewTask { .. } => " New task ",
        Modal::EditTask { .. } => " Edit task ",
        Modal::RunnerUnavailable { .. } => " Runner недоступен ",
        Modal::MoveTask { .. } => " Move task ",
        Modal::ContinueTask { .. } => " Продолжить на узле ",
        Modal::ContinuePublishedConfirm { .. } => " Последний опубликованный WIP ",
        Modal::DeleteConfirm { .. } => " Delete permanently ",
        Modal::RevertConfirm { .. } => " Revert task ",
        Modal::BulkConfirm { .. } => " Confirm bulk action ",
        Modal::KillSessionConfirm { .. } => " Kill session ",
        Modal::StopTaskConfirm { .. } => " Stop remote task ",
        Modal::SubagentConfirm { .. } => " Subagent ",
        Modal::RestoreConfirm { .. } => " Restore task ",
        Modal::QuitConfirm { .. } => " Sync in progress ",
        Modal::AddMessage { .. } => " Add to thread ",
        Modal::ReviewFileComment { .. } => " Add file comment to review draft ",
        Modal::AnswerQuestion { .. } => " Answer question ",
        Modal::Settings => " Project settings ",
        Modal::GlobalSettings => " Global settings ",
        Modal::NewProject => " New project ",
        Modal::RenameProject { .. } => " Rename project ",
        Modal::SetProjectPath { .. } => " Change project path ",
        Modal::DeleteProject { .. } => " Remove project ",
        Modal::PurgeTrashedConfirm { .. } => " Delete permanently ",
        Modal::EmptyTrashConfirm { .. } => " Empty trash ",
    }
}

pub(super) fn one_line(text: &str) -> TextArea<'static> {
    TextArea::new(vec![sanitize_terminal_text(
        &text.replace(['\n', '\r'], " "),
    )])
}

pub(crate) fn wrapped_description(lines: Vec<String>) -> TextArea<'static> {
    let mut textarea = TextArea::new(lines);
    textarea.set_wrap_mode(WrapMode::WordOrGlyph);
    textarea
}

/// Blocks with an inside to step into. Buttons and popup launchers act on
/// Enter directly; the isolation line is read-only.
pub(crate) fn block_has_inside(field: DialogField) -> bool {
    !matches!(
        field,
        DialogField::Confirm
            | DialogField::Cancel
            | DialogField::DecisionDelete
            | DialogField::AgentSettings
            | DialogField::DesignerAgentSettings
            | DialogField::PromptmaxAgentSettings
            | DialogField::ReviewerAgentSettings
            | DialogField::ArbiterAgentSettings
            | DialogField::TaskOptions
            | DialogField::Links
            | DialogField::IsolationStatus
    )
}

/// Switch-like blocks: Space flips them straight from block selection, and
/// Enter flips them once inside. The runner counts — it cycles its values.
pub(crate) fn is_flag_field(field: DialogField) -> bool {
    matches!(field, |DialogField::Permission| DialogField::Silence
        | DialogField::DecisionStatus
        | DialogField::PlannedLaunch
        | DialogField::UseOrchestrator
        | DialogField::UsePromptmax
        | DialogField::UseDesigner
        | DialogField::UseReviewer
        | DialogField::Runner
        | DialogField::Links
        | DialogField::EscapeToProjects
        | DialogField::UpdateCheckOnOpen
        | DialogField::FollowHyprlandTheme
        | DialogField::HideKanbanMessages
        | DialogField::DetailTabDiff
        | DialogField::QueueEnabled
        | DialogField::AutoRestartEnabled
        | DialogField::DesignerEnabled
        | DialogField::PromptmaxEnabled
        | DialogField::PromptmaxMega
        | DialogField::ReviewerEnabled
        | DialogField::AutoModeEnabled
        | DialogField::AutoModeArbiter
        | DialogField::PurgeData
        | DialogField::InheritAgent
        | DialogField::InheritLimits
        | DialogField::InheritCommon
        | DialogField::InheritTaskSort
        | DialogField::InheritDetailTab
        | DialogField::InheritPlacement
        | DialogField::InheritDesigner
        | DialogField::InheritReviewer
        | DialogField::InheritSubagents
        | DialogField::InheritExecutor)
}

/// Fields whose Up/Down already move a selection (selectors and lists), so
/// the arrows cannot double as field navigation there.
fn field_owns_vertical_arrows(field: DialogField) -> bool {
    matches!(
        field,
        DialogField::Backend
            | DialogField::Model
            | DialogField::Effort
            | DialogField::Agent
            | DialogField::ChainTo
            | DialogField::ProjectSort
            | DialogField::ProjectVisibility
            | DialogField::LimitsVisibility
            | DialogField::DecisionList
            | DialogField::DecisionTags
            | DialogField::BackendOrder
            | DialogField::SyncPanel
            | DialogField::TargetStatus
            | DialogField::MessageKind
            | DialogField::Question
            | DialogField::Variant
            | DialogField::Theme
            | DialogField::TaskSort
            | DialogField::DesignerBackend
            | DialogField::PromptmaxBackend
            | DialogField::DesignerModel
            | DialogField::PromptmaxModel
            | DialogField::DesignerEffort
            | DialogField::PromptmaxEffort
            | DialogField::DesignerAgent
            | DialogField::PromptmaxAgent
            | DialogField::ReviewerBackend
            | DialogField::ArbiterBackend
            | DialogField::ReviewerModel
            | DialogField::ArbiterModel
            | DialogField::ReviewerEffort
            | DialogField::ArbiterEffort
            | DialogField::ReviewerAgent
            | DialogField::ArbiterAgent
            | DialogField::ReviewerOnChanges
            | DialogField::SubInvestigation
            | DialogField::SubImplementation
            | DialogField::SubFix
            | DialogField::SubReview
            | DialogField::ExecutorMiddle1
            | DialogField::ExecutorMiddle2
            | DialogField::ExecutorMiddle3
            | DialogField::ExecutorCheap1
            | DialogField::ExecutorCheap2
            | DialogField::ExecutorCheap3
    )
}

fn input_single_line(textarea: &mut TextArea<'static>, key: ratatui::crossterm::event::KeyEvent) {
    if matches!(key.code, ratatui::crossterm::event::KeyCode::Enter) {
        return;
    }
    textarea.input(key);
}

/// The editable text form of a decision's tag list in the editor popup.
///
/// Commas separate tags, so a stored tag that itself contains a comma is
/// staged with an escaped comma (`\\` for a literal backslash too); the
/// parser ignores escaped commas when splitting. Ordinary entry stays plain
/// (`ci, windows` is two tags) and typing `a\,b` is the deliberate way to
/// enter the one tag `a,b`. A backslash that does not escape `,` or `\\`
/// stays literal, so paths like `C:\path` never change meaning.
pub(crate) fn decision_tags_editor_text(tags: &[String]) -> String {
    tags.iter()
        .map(|tag| tag.replace('\\', "\\\\").replace(',', "\\,"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The inverse of [`decision_tags_editor_text`]: split on unescaped commas,
/// trim each tag, and drop the empty ones.
pub(crate) fn parse_decision_tags_editor_text(text: &str) -> Vec<String> {
    let mut tokens: Vec<String> = Vec::new();
    let mut token = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => match chars.peek() {
                Some(',' | '\\') => token.push(chars.next().expect("peeked")),
                _ => token.push('\\'),
            },
            ',' => tokens.push(std::mem::take(&mut token)),
            _ => token.push(ch),
        }
    }
    tokens.push(token);
    tokens
        .into_iter()
        .map(|token| token.trim().to_owned())
        .filter(|tag| !tag.is_empty())
        .collect()
}

fn textarea_text(textarea: &TextArea<'static>) -> String {
    sanitize_terminal_text(&textarea.lines().join("\n"))
        .trim()
        .to_string()
}

fn raw_textarea_text(textarea: &TextArea<'static>) -> String {
    textarea.lines().join("\n")
}

fn non_empty(text: String) -> Option<String> {
    if text.trim().is_empty() {
        None
    } else {
        Some(text)
    }
}

fn selected_value(options: &[SelectOption], selected: usize) -> Option<String> {
    options
        .get(selected)
        .and_then(|option| option.value.clone())
}

fn select_matching(options: &[SelectOption], value: Option<&str>) -> usize {
    value
        .and_then(|value| {
            options
                .iter()
                .position(|option| option.value.as_deref() == Some(value))
        })
        .unwrap_or(0)
}

pub(crate) fn lines_or_empty(text: &str) -> Vec<String> {
    let lines = text.lines().map(sanitize_terminal_text).collect::<Vec<_>>();
    if lines.is_empty() {
        vec![String::new()]
    } else {
        lines
    }
}
