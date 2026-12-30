use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use chrono::TimeZone as _;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui_textarea::{CursorMove, TextArea, WrapMode};
use serde_yaml_ng::{Mapping, Value};
use unicode_width::UnicodeWidthStr;

use crate::agent::{
    backend_has_catalog, cached_backend_catalog, recent_models, sort_opencode_models,
    warm_backend_catalog,
};
use crate::core::config::RoleCandidate;
use crate::core::config::{
    BoardConfig, Config, InheritFlags, InheritGroup, OnChangesRequested, OrchestrationSettings,
    PromptmaxStyle, SAME_MODEL, copy_group, resolve_inherited,
};
use crate::core::context::ContextManager;
use crate::core::daemon;
use crate::core::error::{KanbanError, Result};
use crate::core::executors::{self, Pool};
use crate::core::global::AutoQuestions;
use crate::core::limit_share;
use crate::core::limits::LimitsSnapshot;
use crate::core::models::{
    Message, MessageKind, MessageStatus, RunMode, RunPhase, Session, SessionStatus, Task,
    TaskStatus,
};
use crate::core::operations::{
    Operations, QuestionRef, SuggestionCount, TaskPatch, WaitWake, format_file_review_edit,
    sort_tasks,
};
use crate::core::project::{Project, ProjectStore};
use crate::core::provenance::{self, InputManifest};
use crate::core::session::{SessionManager, SessionState};
use crate::core::stats::{self, TaskAnalytics};
use crate::core::storage::{BoardStamps, Fingerprint, NewTask, Storage, TaskCache};
use crate::core::task_diff::{FileDiff, TaskDiff};
use crate::core::telemetry::{self, SessionProgress, TokenBreakdown};
use crate::core::thread::ThreadManager;
use crate::core::timefmt;
use crate::core::trash::TrashedProject;
use crate::core::update;

use super::card::{
    case_insensitive_match, sanitize_paste_text, sanitize_terminal_text, truncate_display,
};
use super::dialogs::{
    AgentSlot, BulkAction, DialogField, Modal, ModalButton, ModalState, QuestionChoice,
    SelectOption, SettingsTab, SubagentAction, executor_slot_index, is_flag_field,
};
use super::event::{AppEvent, LoopOutcome};
use super::image;
use super::projects::{self, ProjectListItem, ProjectRow};
use super::search::SearchState;
use super::theme::{BUILTIN_THEMES, Theme};
use super::thread_view::is_kanban_authored;
use super::tick_worker::{self, FileViewed, ProgressCache, TickRequest, TickResult, TickWorker};

#[cfg(test)]
#[path = "tick_tests.rs"]
mod tick_tests;

const CTRL_C_EXIT_PROMPT: &str = "Press ctrl + C again to close";
const CTRL_C_EXIT_WINDOW: Duration = Duration::from_secs(3);
const COPY_NOTICE: &str = "Copied selected text to clipboard";
const COPY_NOTICE_WINDOW: Duration = Duration::from_secs(3);
const DEFAULT_STATUS: &str = "TUI ready";
const LIMITS_STATUS_WINDOW: Duration = Duration::from_secs(3);
const STATUS_NOTICE_WINDOW: Duration = Duration::from_secs(3);

const TASK_SORT_NUMBER: &str = "task_number";
const TASK_SORT_NUMBER_DESC: &str = "task_number_desc";
const TASK_SORT_UPDATED_ASC: &str = "updated_at_asc";
const TASK_SORT_UPDATED_DESC: &str = "updated_at_desc";
const TASK_SORT_UPDATED_CHAINS: &str = "updated_at_desc_chains";
const TASK_SORT_LEGACY_COMPLETION: &str = "completion_date";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Board,
    Detail,
    Sessions,
    Archive,
    LogView,
    /// Read-only pager over a static block of text (the assembled prompt or the
    /// gathered context of a task), opened from the detail view.
    TextView,
    Help,
    Projects,
    /// Projects removed with their board data, opened with `t` from Projects.
    Trash,
}

#[derive(Debug, Clone)]
pub struct TuiSettings {
    pub project_name: String,
    pub card_height_lines: u16,
    pub max_tasks_per_column: usize,
    pub refresh_interval: Duration,
    pub theme_name: String,
    /// Take colors from the active Hyprland theme instead of `theme_name`.
    pub follow_hyprland_theme: bool,
    pub task_sort: String,
    pub escape_to_projects: bool,
    /// Projects-list ordering (name/newest/smart), a machine-wide setting.
    pub project_sort: String,
    /// Registry ids the projects list leaves out (Global Settings → Projects).
    pub hidden_projects: Vec<String>,
    /// Machine-wide backend picker order (Global Settings → Backends).
    pub backend_order: Vec<String>,
    /// Backends the pickers leave out unless already selected (Global
    /// Settings → Backends).
    pub hidden_backends: Vec<String>,
    /// Draw the provider subscription-limits row above the status bar.
    pub show_limits: bool,
    /// Providers the limits row leaves out (Global Settings → Limits).
    pub hidden_limits: Vec<String>,
    /// Hide thread messages authored by kanban (audit notes). Display filter only.
    pub hide_kanban_messages: bool,
    /// A task's detail opens on the Diff tab when the task has changes
    /// (`tui.detail_tab: diff`); otherwise on the Thread tab.
    pub detail_tab_diff: bool,
    /// Task detail shows the full Task block and the Analytics panel instead
    /// of the two-row summary header (`z` / click toggles, saved per board).
    pub detail_header_expanded: bool,
    /// Seconds a limits snapshot stays fresh before a background refresh.
    pub limits_refresh_interval: i64,
}

#[derive(Debug, Clone)]
pub struct BoardColumn {
    pub id: String,
    pub name: String,
    pub tasks: Vec<Task>,
}

/// Per-card decorations that need data beyond the task file: the first open
/// question for the preview line, and whether an interactive agent is blocked
/// waiting for an answer. Computed once per snapshot, not per frame.
#[derive(Debug, Clone, Default)]
pub struct CardExtra {
    pub question_preview: Option<String>,
    pub waiting: bool,
}

#[derive(Debug, Clone)]
pub struct BoardSnapshot {
    pub columns: Vec<BoardColumn>,
    pub extras: HashMap<String, CardExtra>,
    pub session_states: HashMap<String, SessionState>,
    pub session_deadlines: HashMap<String, chrono::NaiveDateTime>,
    pub session_wait_deadlines: HashMap<String, chrono::NaiveDateTime>,
    pub session_wait_notes: HashMap<String, String>,
    /// Subagents a parent's waiting session awaits (`sub wait`), by parent.
    pub session_wait_subagents: HashMap<String, Vec<String>>,
    /// Subagents (`kind: subagent`) by parent task, oldest first. They never
    /// enter a column; their parent's card and detail view show them.
    pub subagents: HashMap<String, Vec<Task>>,
    /// Each subagent's last (or live) session, by subagent id: the parent
    /// detail's subagent rows count run time and tokens from it, not from
    /// the subagent's creation (TASK-674).
    pub sub_runs: HashMap<String, SubRun>,
    pub remote_runs: HashMap<String, Vec<crate::core::sync::RunDescriptor>>,
    /// Suggestion count per task thread (any status), shown in the card's
    /// top-right corner. Carries the thread stamp so the next rebuild only
    /// re-parses changed threads.
    pub suggestions: HashMap<String, SuggestionCount>,
    /// Project-wide designer bot on; drives the pending `✎ design` card mark
    /// (a task's own `use_designer` ORs in).
    pub designer_bot: bool,
    /// Project-wide promptmaxer on; drives the pending `✍ brief` card mark
    /// (a task's own `use_promptmax` ORs in).
    pub promptmax_bot: bool,
    /// Project-wide reviewer bot on; drives the pending `⚖ review` card mark
    /// (a task's own `use_reviewer` ORs in).
    pub reviewer_bot: bool,
    pub stamps: BoardStamps,
    /// Archived tasks, newest update first, read with the board.
    pub archived: Vec<Task>,
    /// Parsed task files, so a rebuild only parses what changed.
    pub task_cache: TaskCache,
}

/// A subagent's last (or live) session: the parent detail's subagent rows
/// show its state and count run time from `started_at`, so queue/quota waits
/// before the launch never read as run time (TASK-674, MSG-131).
#[derive(Debug, Clone, Copy)]
pub struct SubRun {
    /// Live/waiting/crashed while the session is open; `None` once it is
    /// closed (a terminal subagent) or its file is gone.
    pub state: Option<SessionState>,
    pub started_at: chrono::NaiveDateTime,
    /// Close/crash time; `None` while the session is open.
    pub ended_at: Option<chrono::NaiveDateTime>,
}

impl SubRun {
    /// Seconds the last session ran: to its end, or still counting.
    pub fn elapsed(&self, now: chrono::NaiveDateTime) -> i64 {
        (self.ended_at.unwrap_or(now) - self.started_at)
            .num_seconds()
            .max(0)
    }
}

/// The task's last agent session and its own numbers (MSG-131): the detail
/// header and the Analytics panel show this run's time and tokens instead of
/// the all-runs totals, so a task that sat out a provider quota between
/// sessions does not show that wait as run time.
#[derive(Debug, Clone, PartialEq)]
pub struct LastSessionStats {
    pub session_id: String,
    pub started_at: chrono::NaiveDateTime,
    /// Close/crash time; `None` while the session is still active.
    pub ended_at: Option<chrono::NaiveDateTime>,
    /// Transcript token split of this session alone (`None` when the
    /// transcript has no tokens yet).
    pub tokens: Option<TokenBreakdown>,
}

impl LastSessionStats {
    /// The task's most recently started session plus its transcript tokens.
    fn load(root: &Path, task_id: &str, backend: Option<&str>) -> Option<Self> {
        let session = SessionManager::new(root)
            .list_sessions()
            .into_iter()
            .filter(|session| session.task_id == task_id)
            .max_by_key(|session| session.started_at)?;
        let progress =
            telemetry::read_session_progress(root, &session.id, backend.unwrap_or("claude"));
        Some(Self {
            session_id: session.id,
            started_at: session.started_at,
            ended_at: session.ended_at,
            tokens: progress.breakdown,
        })
    }

    /// Seconds the session ran: to its end, or still counting.
    pub fn elapsed(&self, now: chrono::NaiveDateTime) -> i64 {
        (self.ended_at.unwrap_or(now) - self.started_at)
            .num_seconds()
            .max(0)
    }
}

/// A clickable region registered by the renderers on every frame. Searched
/// front-to-back, so more specific regions (cards, later buttons) must be
/// pushed before the enclosing areas (columns) that contain them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hitbox {
    pub area: Rect,
    pub action: HitAction,
}

/// What a mouse press (or wheel, for column targeting) on a region maps to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitAction {
    SyncConflict(usize),
    SyncConflictSelect(isize),
    FocusCard {
        column: usize,
        card: usize,
    },
    /// The question-preview line on a card: opens detail on its answer panel.
    OpenAnswer {
        column: usize,
        card: usize,
    },
    ColumnFocus(usize),
    Action(UiAction),
    ModalField(DialogField),
    ModalOption {
        field: DialogField,
        index: usize,
    },
    ModalButton(ModalButton),
    DetailAnswerOption {
        index: usize,
    },
    /// The custom-answer row of the detail's answer panel: an option that is
    /// also a text field, so a plain click steers that field's caret.
    DetailAnswerInput,
    DetailPrevQuestion,
    DetailNextQuestion,
    DetailThread,
    /// A tab label inside the project settings dialog.
    ModalTab(SettingsTab),
    DetailEdits,
    FocusProject {
        index: usize,
    },
    FocusTrash {
        index: usize,
    },
}

/// A user-level action, triggered equally by a hotkey, a button click, or a
/// status-bar hint. Key handlers and hitboxes both route through
/// [`App::dispatch`] so every trigger stays in sync.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiAction {
    Help,
    Search,
    OpenDetail,
    NewTask,
    CopyTask,
    EditTask,
    MoveTask,
    DeleteTask,
    /// Queue the focused task for the dispatcher (`r`, `Enter` on a To Do
    /// detail): no agent launches now; the dispatcher starts the run when a
    /// slot frees. The queue is pumped once immediately, so on an idle board
    /// the task still starts right away.
    Run,
    /// Launch immediately, bypassing the queue (`F`) — the debug/direct path.
    RunNow,
    Revoke,
    /// Queue the current task for the dispatcher (`Q`). No agent launches;
    /// the task waits In Progress with run phase Queued.
    Enqueue,
    /// Take a queued task back out (`Q` again): plain manual `r` territory.
    Dequeue,
    Stop,
    AnswerQuestion,
    Recover,
    Approve,
    AddContext,
    Rerun,
    Revert,
    OpenArchive,
    OpenSessions,
    CycleTheme,
    OpenSettings,
    SaveReviewEdits,
    ArchiveAllDone,
    MarkReviewDone,
    ViewLog,
    KillSession,
    OpenSessionTask,
    Restore,
    ToggleReject,
    ViewPrompt,
    ViewContext,
    OpenProjects,
    OpenProject,
    /// Hand the selected (or open) project's work folder to the desktop file
    /// manager.
    OpenProjectFolder,
    /// Hand the open task's pinned result path to the desktop file manager.
    OpenResultFolder,
    /// Hand the folder of the Diff tab's selected file to the desktop file
    /// manager.
    OpenDiffFileFolder,
    NewProject,
    OpenGlobalSettings,
    RenameProject,
    SetProjectPath,
    DeleteProject,
    OpenTrash,
    RestoreTrashed,
    PurgeTrashed,
    EmptyTrash,
    CreateCwdProject,
    RefreshLimits(&'static str),
    /// Global Settings "Check now": one deliberate blocking check, refreshing
    /// the dialog's Updates row in place.
    CheckUpdates,
    /// Global Settings "Update now": run the same apply path the CLI uses.
    ApplyUpdate,
    /// Collapse or expand the detail's Task header (`z`, click on it).
    ToggleDetailHeader,
    /// Switch the detail's lower panel between Thread and Diff (`g`).
    ToggleDiffTab,
    /// Select one file in the Diff tab's file list (click on its row).
    SelectDiffFile(usize),
    /// Focus the Diff tab's file list (`false`) or the selected file's lines
    /// (`true`): ←/→, Enter, a click on either pane.
    FocusDiffPane(bool),
}

/// Which detail panel receives keyboard input. `Thread` is the neutral state;
/// the other two are text-entry panels. While a text panel exists, plain
/// letters type into it from any focus and actions live on Alt+letter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetailFocus {
    Thread,
    Answer,
    Edits,
    /// The parent's subagent rows: arrows select, Enter opens one's thread,
    /// `x`/`m`/`d` cancel/merge/discard it (each confirmed).
    Subagents,
}

#[derive(Clone)]
pub struct DetailState {
    pub task_id: String,
    pub task: Option<Task>,
    pub messages: Vec<Message>,
    /// Index into `messages` of the message `x` will toggle-reject.
    /// `None` until the user picks one with `[`/`]` — opening a task no
    /// longer pre-highlights the last message.
    pub thread_selected: Option<usize>,
    pub scroll: u16,
    /// Upper scroll bound, set by the renderer from the thread content height.
    pub max_scroll: u16,
    /// On the next thread paint, pin the first row of the last visible message.
    pub pin_last_message: bool,
    /// Bumped whenever `messages` is replaced; the thread renderer keys its
    /// line cache on this (see [`super::detail::ThreadRenderCache`]).
    pub thread_rev: u64,
    /// The last rendered thread, reused while the cache key holds.
    pub thread_cache: Option<super::detail::ThreadRenderCache>,
    pub review_edits: TextArea<'static>,
    pub focus: DetailFocus,
    pub answer_input: TextArea<'static>,
    pub question_index: usize,
    /// 0 = custom answer input, 1.. = the question's variants.
    pub variant_selected: usize,
    /// A prompt dump exists for this task (drives the "Prompt" view button).
    pub has_prompt: bool,
    /// Harvested input-provenance exists for this task (drives the "Inputs"
    /// view button and the `v` popup).
    pub has_provenance: bool,
    /// Input-provenance manifests harvested from each of this task's agent
    /// runs (what was actually consumed: files/URLs/commands/MCP). Rendered as
    /// a section above the thread, sourced from the manifests — never mixed
    /// into the conversation messages.
    pub provenance: Vec<InputManifest>,
    /// Cumulative run time and token usage of the task's closed agent
    /// sessions, from `.kanban/stats/events.jsonl`; the renderer adds the
    /// live session on top.
    pub analytics: TaskAnalytics,
    /// The task's last session on its own (MSG-131): the header and the
    /// Analytics panel prefer its time and tokens over `analytics` totals.
    pub last_session: Option<LastSessionStats>,
    /// Stamp of the thread file `messages` were read from; a board reload
    /// that leaves it unchanged does not re-read the detail.
    pub thread_stamp: Option<(u128, u64)>,
    /// Selected row of the subagent section.
    pub subagent_selected: usize,
    /// Rows the subagent section showed on the last frame.
    pub subagent_count: usize,
    /// Parent task whose detail Esc returns to: set while this detail shows
    /// one of its subagents.
    pub back_to: Option<String>,
    /// The Diff tab sharing the thread's panel.
    pub diff: DiffView,
}

/// The task's changes and how the Diff tab shows them. `diff` arrives from
/// the tick worker; nothing here shells out.
#[derive(Clone, Default)]
pub struct DiffView {
    generation: u64,
    /// The Diff tab replaces the thread in the lower panel.
    pub open: bool,
    /// The current task revision has been computed.
    pub loaded: bool,
    pub diff: Option<TaskDiff>,
    /// Selected file (index into `diff.files`), shown in the right pane.
    pub selected: usize,
    /// Keys go to the right pane (the selected file's lines) instead of
    /// the file list on the left.
    pub lines_focused: bool,
    /// First visible row of the file list.
    pub files_scroll: u16,
    /// First visible row of the selected file's lines.
    pub scroll: u16,
    pub max_scroll: u16,
    /// On the next paint, scroll the file list so the selected row is visible.
    pub follow_selected: bool,
    /// Switch to the Diff tab once the first diff arrives with changes — the
    /// `tui.detail_tab: diff` default. Cleared by that first diff or by the
    /// user picking a tab first.
    pub open_when_loaded: bool,
}

impl DiffView {
    pub fn file_count(&self) -> usize {
        self.diff.as_ref().map_or(0, |diff| diff.files.len())
    }

    fn selected_file(&self) -> Option<&FileDiff> {
        self.diff.as_ref()?.files.get(self.selected)
    }
}

impl DetailState {
    pub fn open_questions(&self) -> Vec<&Message> {
        self.messages
            .iter()
            .filter(|message| {
                message.kind == MessageKind::Question && message.status == MessageStatus::Open
            })
            .collect()
    }

    pub fn edits_editable(&self) -> bool {
        self.task
            .as_ref()
            .is_some_and(|task| task.status == TaskStatus::Review)
    }

    pub fn file_review_enabled(&self) -> bool {
        self.edits_editable() && self.task.as_ref().is_some_and(|task| !task.is_subagent())
    }

    pub fn show_edits_panel(&self) -> bool {
        self.edits_editable() || !self.review_edits.lines().join("").trim().is_empty()
    }

    /// The text panel a plain letter typed on the thread lands in: the review
    /// editor in Review, else the answer box of an open question. `None`
    /// means the detail has nothing to type into, so plain letters stay
    /// action hotkeys.
    pub fn type_target(&self) -> Option<DetailFocus> {
        [DetailFocus::Edits, DetailFocus::Answer]
            .into_iter()
            .find(|focus| self.focus_available(*focus))
    }

    fn focus_available(&self, focus: DetailFocus) -> bool {
        match focus {
            DetailFocus::Thread => true,
            DetailFocus::Answer => !self.open_questions().is_empty(),
            DetailFocus::Edits => self.edits_editable(),
            DetailFocus::Subagents => self.subagent_count > 0,
        }
    }
}

#[derive(Clone)]
pub struct ActiveSession {
    pub session: Session,
    pub state: SessionState,
    pub task_label: String,
    pub token_display: String,
    /// Live telemetry for the Sessions list (todo progress + last activity),
    /// derived from the transcript like the card telemetry.
    pub progress: SessionProgress,
    /// Parent task of a subagent's session; the list nests it there.
    pub parent: Option<String>,
}

/// Pager over the tail of `.kanban/logs/<session>.log`. While `follow` is on
/// the view stays pinned to the freshest output as the tick reloads it.
#[derive(Clone)]
pub struct LogViewState {
    pub session_id: String,
    pub lines: Vec<String>,
    pub scroll: u16,
    /// Upper scroll bound, set by the renderer from the viewport height.
    pub max_scroll: u16,
    pub follow: bool,
    pub return_screen: Screen,
    remote: Option<RemoteLog>,
}

#[derive(Clone)]
struct RemoteLog {
    task: String,
    node: String,
    name: String,
    last_poll: Option<Instant>,
    pending:
        Option<Arc<Mutex<std::sync::mpsc::Receiver<Result<crate::core::runner_log::Snapshot>>>>>,
}

/// Read-only pager over a static text block (a task's assembled prompt or its
/// gathered context). Unlike [`LogViewState`] the content is captured once when
/// the view opens and never follows.
#[derive(Clone)]
pub struct TextViewState {
    pub title: String,
    pub lines: Vec<String>,
    pub scroll: u16,
    /// Upper scroll bound, set by the renderer from the viewport height.
    pub max_scroll: u16,
}

pub struct App {
    pub ops: Operations,
    pub screen: Screen,
    pub board: BoardSnapshot,
    pub settings: TuiSettings,
    pub theme: Theme,
    pub focused_column: usize,
    pub focused_card: usize,
    pub column_offsets: Vec<usize>,
    pub visible_card_capacities: Vec<usize>,
    pub search: SearchState,
    pub modal: Option<ModalState>,
    pub detail: Option<DetailState>,
    pub active_sessions: Vec<ActiveSession>,
    pub session_selected: usize,
    /// Live per-task agent telemetry (todo progress, tokens, last activity),
    /// keyed by task id and refreshed each tick for tasks with a running
    /// agent. Derived from the transcript; never persisted.
    pub session_progress: HashMap<String, SessionProgress>,
    /// Cumulative token split per running task (closed runs plus the live
    /// one), the same figure the detail Analytics panel shows. Refreshed with
    /// [`Self::session_progress`].
    pub task_tokens: HashMap<String, TokenBreakdown>,
    /// Store-wide cost weights for the Analytics line and the Stats window.
    /// Loaded with the global config, never re-read per frame.
    pub token_costs: crate::core::token_costs::TokenCosts,
    /// Inline fallback cache; the real event loop keeps its cache on the worker.
    progress_cache: ProgressCache,
    tick_worker: Option<TickWorker>,
    /// Diff cache for the synchronous fallback when no tick worker runs.
    diff_cache: tick_worker::DiffCache,
    tick_in_flight: bool,
    /// A refresh was asked for while one was in flight.
    tick_pending: bool,
    tick_global_pending: bool,
    board_generation: u64,
    detail_diff_generation: u64,
    /// Monotonic version for [`DetailState::thread_rev`] thread-cache keys.
    detail_thread_rev: u64,
    file_viewed_pending: usize,
    /// Provider subscription limits drawn above the status bar. Pulled from the
    /// background-refreshed cache by the event loop, so rendering never reaches
    /// for a global and non-TUI callers (tests) start with no row.
    pub limits: Option<Arc<LimitsSnapshot>>,
    pub archived_tasks: Vec<Task>,
    pub archive_selected: usize,
    pub should_quit: bool,
    pub status: String,
    pub hitboxes: Vec<Hitbox>,
    hovered: Option<HitAction>,
    pub(crate) thread_links: Vec<(Rect, String)>,
    pub(crate) mouse_position: Option<(u16, u16)>,
    pub dragging: Option<DragState>,
    rendered_screen: RenderedScreen,
    /// Wrapped paragraphs drawn this frame; handed to the captured screen so a
    /// multi-line copy rejoins soft-wrapped rows.
    pub(crate) text_regions: Vec<TextRegion>,
    text_selection: Option<TextSelection>,
    /// A press-and-drag that started inside an editable text field: it moves
    /// that field's caret and selection instead of selecting screen text.
    text_input_drag: Option<TextInputDrag>,
    pending_copy: Option<String>,
    copy_notice_deadline: Option<Instant>,
    status_before_copy: Option<String>,
    limits_refresh_provider: Option<&'static str>,
    limits_status_deadline: Option<Instant>,
    /// The refresh outcome shown until `limits_status_deadline`.
    limits_notice: Option<String>,
    status_before_limits: Option<String>,
    transient_status: Option<(String, Instant)>,

    pub log_view: Option<LogViewState>,
    pub text_view: Option<TextViewState>,
    /// Screen the text pager (`q`) returns to; set by `open_text_view` from its
    /// caller (Detail for prompt/inputs, Sessions for the session-info panel).
    text_view_return: Screen,
    /// Where closing the detail screen returns to (Sessions `o`, Archive
    /// Enter); reset to Board once consumed.
    pub return_screen: Screen,
    pub help_scroll: u16,
    /// Upper help scroll bound, set by the renderer from the overlay height.
    pub help_max_scroll: u16,
    /// Set after a TUI-initiated launch so the event loop can `terminal.clear()`
    /// and fully redraw. Launch used to `eprintln` (and tmux used to inherit
    /// the raw TTY); ratatui then diffed against a buffer that no longer
    /// matched the screen.
    pending_full_redraw: bool,
    pending_fs_reload: bool,
    fs_change_generation: u64,
    recent_models: Vec<String>,
    ctrl_c_exit_deadline: Option<Instant>,
    /// Last time the tick scanned for expired declared waits to relaunch.
    last_wait_resume: Option<Instant>,
    /// Last time the tick pumped the orchestration queue.
    last_queue_dispatch: Option<Instant>,
    /// Global config mtime the open board last resolved its inherited
    /// settings against; `None` until the first check.
    global_config_stamp: Option<Option<std::time::SystemTime>>,
    /// Last time the TUI advanced every registered board's orchestration.
    last_store_pump: Option<Instant>,
    /// Store-wide warnings already shown during this TUI run.
    store_pump_state: Arc<Mutex<daemon::PumpState>>,
    /// Backends whose warmed model catalog has already been reflected into an
    /// open modal, so `tick` refreshes options at most once per backend.
    catalog_ready: HashSet<String>,
    pub(crate) sync_board: super::sync_board::SyncBoard,
    pub project: Option<Project>,
    pub projects: Vec<ProjectRow>,
    project_cache: Option<projects::ProjectCache>,
    project_scan: Option<JoinHandle<ProjectScanReport>>,
    project_generation: u64,
    /// Detail analytics read off the UI thread: the event log plus every
    /// project's limit samples for the share line.
    detail_analytics: Option<AnalyticsJob>,
    /// The last finished analytics, reused while the task's event log is unchanged.
    analytics_cache: Option<(AnalyticsKey, TaskAnalytics, Option<LastSessionStats>)>,
    pub project_selected: usize,
    /// First project row drawn on the projects screen. Owned by the renderer,
    /// which is the only place that knows how many rows a frame holds.
    pub project_scroll: usize,
    /// Trash screen rows, reloaded whenever the screen opens or changes.
    pub trash_items: Vec<TrashedProject>,
    pub trash_selected: usize,
    pub trash_scroll: usize,
    pub create_cwd: Option<PathBuf>,
    store: Option<ProjectStore>,
    return_project: Option<Project>,
    pending_switch: Option<LoopOutcome>,
    has_board: bool,
    pub help_return: Screen,
    /// Launches and orchestration pumps running on worker threads, so a
    /// worktree snapshot or tmux spawn never freezes the event loop.
    launches: Vec<LaunchJob>,
    launch_tx: Sender<LaunchReport>,
    launch_rx: Receiver<LaunchReport>,
    /// Wakes the event loop when a worker finishes. `None` until the event
    /// loop opts in (and always in tests), which runs every job inline.
    launch_wake: Option<Sender<AppEvent>>,
    /// Cards shown in their target status while a worker writes the move,
    /// as `(task id, status)`. Re-applied over every board reload until the
    /// worker's report settles them.
    pending_moves: Vec<(String, String)>,
    /// Hyprland theme files' mtime when the board last read them.
    hyprland_stamp: Option<std::time::SystemTime>,
}

struct ProjectScanReport {
    cache: projects::ProjectCache,
    rows: Result<Vec<ProjectRow>>,
    generation: u64,
}

#[derive(Debug, Clone, PartialEq)]
struct AnalyticsKey {
    task_id: String,
    created_at: chrono::NaiveDateTime,
    stamp: stats::EventsStamp,
}

struct AnalyticsJob {
    key: AnalyticsKey,
    handle: JoinHandle<(TaskAnalytics, Option<LastSessionStats>)>,
}

/// A background launch; `task_id` is `None` for a board/store pump.
struct LaunchJob {
    task_id: Option<String>,
    handle: JoinHandle<()>,
}

/// What a finished launch job asks the UI thread to do.
#[derive(Default)]
pub(super) struct LaunchReport {
    pub(super) status: Option<String>,
    modal: Option<Modal>,
    pub(super) focus: Option<String>,
    refresh: bool,
    redraw: bool,
    background_refresh: bool,
    /// Switch to this project once the report is applied.
    open_project: Option<Project>,
    /// Pending card moves this job wrote (or failed to): dropped from the
    /// overlay before the board reloads.
    settle: Vec<String>,
    /// The bulk move found a changed source set: confirm again.
    reconfirm: Option<BulkAction>,
}

/// One queue pump's outcome: the tasks it started and any failure line.
struct QueuePump {
    started: Vec<String>,
    error: Option<String>,
}

impl QueuePump {
    fn status(&self) -> Option<String> {
        if self.started.is_empty() {
            return self.error.clone();
        }
        Some(format!("Queue dispatched: {}", self.started.join(", ")))
    }
}

/// The graph's pull step first, so a node whose dependencies just finished
/// is queued in time for this same dispatch pass; then start queued tasks.
fn pump_queue(ops: &Operations) -> QueuePump {
    let mut error = ops
        .dispatch_ready_dependents()
        .err()
        .map(|err| format!("Dependency sweep failed: {err}"));
    let started = match ops.dispatch_queue() {
        Ok(started) => started.into_iter().map(|item| item.task_id).collect(),
        Err(err) => {
            error = Some(format!("Queue dispatch failed: {err}"));
            Vec::new()
        }
    };
    QueuePump { started, error }
}

/// Status line after a queued run + immediate pump: report what actually
/// happened to the pressed task — an older queued task may have taken the
/// freed slot first, so "Started" is never unconditional.
fn post_queue_run_status(ops: &Operations, task_id: &str) -> String {
    match ops.get_task(task_id) {
        Ok(Some(task)) if task.run_phase == Some(RunPhase::Queued) => {
            format!("Queued {task_id} — starts when a slot frees")
        }
        Ok(Some(task)) => match task.session {
            Some(session) => format!("Started {task_id} → {session}"),
            None => format!("Queued {task_id} — starts when a slot frees"),
        },
        _ => format!("Queued {task_id} — starts when a slot frees"),
    }
}

fn task_started_after_queue_run(ops: &Operations, task_id: &str) -> bool {
    ops.get_task(task_id)
        .ok()
        .flatten()
        .is_some_and(|task| task.run_phase != Some(RunPhase::Queued) && task.session.is_some())
}

/// Report for a finished re-run. The Review detail was already closed when the
/// re-run was requested; a started re-run out of Review refocuses the board on
/// the task where it now lives, on both the local and the runner route.
pub(super) fn rerun_launch_report(
    ops: &Operations,
    task_id: &str,
    reran: bool,
    from_review: bool,
    remote: bool,
    mode: RunMode,
) -> LaunchReport {
    if remote && reran {
        return LaunchReport {
            status: Some(format!("Re-run requested for {task_id} on its runner")),
            focus: from_review.then(|| task_id.to_string()),
            refresh: true,
            redraw: true,
            ..LaunchReport::default()
        };
    }
    // Same pump as `r`: with free caps the re-run starts on the spot;
    // otherwise the task waits in the queue with the edits folded in.
    if reran && mode == RunMode::Queued {
        pump_queue(ops);
    }
    let status = if !reran {
        format!("Re-run of {task_id} was not started")
    } else if mode == RunMode::Immediate {
        format!("Re-ran {task_id}")
    } else if task_started_after_queue_run(ops, task_id) {
        post_queue_run_status(ops, task_id)
    } else {
        format!("Queued {task_id} for re-run")
    };
    // Show the task where it now lives — In Progress — so the rework send is
    // visible immediately.
    LaunchReport {
        status: Some(status),
        focus: (reran && from_review).then(|| task_id.to_string()),
        refresh: true,
        redraw: true,
        ..Default::default()
    }
}

impl App {
    /// Pass this screen's in-flight background work to `next` before this
    /// app is dropped on a project switch. Joining here instead would freeze
    /// the switch until a store pump finishes, which can take seconds; `next`
    /// reaps the workers as they finish and still joins them on quit. The
    /// pump state moves too, so `next` keeps skipping quiet boards instead of
    /// pumping the whole store again from scratch.
    pub fn hand_off_background(&mut self, next: &mut App) {
        next.launches.append(&mut self.launches);
        next.store_pump_state = Arc::clone(&self.store_pump_state);
        next.last_store_pump = self.last_store_pump;
        self.sync_board.hand_off(&mut next.sync_board);
        // Warm per-project counts make the next projects list a few `stat`s.
        if let Some(cache) = self.project_cache.take() {
            next.project_cache = Some(cache);
        }
        // A project-list scan only reads; nothing is left half-done if it is
        // abandoned, so it is detached rather than joined.
        drop(self.project_scan.take());
        self.tick_worker = None;
    }
}

impl Drop for App {
    /// Let in-flight launches finish so quitting never abandons a
    /// half-created worktree or an unrecorded tmux session.
    fn drop(&mut self) {
        for job in self.launches.drain(..) {
            let _ = job.handle.join();
        }
        if let Some(scan) = self.project_scan.take() {
            let _ = scan.join();
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DragState {
    pub task_id: String,
    pub from_column: usize,
    pub card: usize,
    pub target_column: Option<usize>,
    /// Card the pointer currently rests on, when it is not the dragged card
    /// itself. Releasing there chains the two tasks instead of moving one.
    pub target_card: Option<(usize, usize)>,
    pub moved: bool,
    /// Latest pointer position, so the lifted card can ride the cursor.
    pub pointer: (u16, u16),
    /// The source card's rect at lift time: the placeholder keeps that slot
    /// (nothing else on the board shifts) and the flying copy keeps its size.
    pub origin: Rect,
    /// Where inside the card the pointer grabbed it, so the card does not
    /// jump under the cursor when the drag starts.
    pub grab: (u16, u16),
}

#[derive(Debug, Clone, Default)]
struct RenderedScreen {
    area: Rect,
    /// The whole frame's buffer, kept as-is: one clone per frame replaces the
    /// per-cell `String`s the capture used to allocate (~15k on a 250×60
    /// screen), and cells keep ratatui's compact strings.
    buffer: Buffer,
    text_regions: Vec<TextRegion>,
}

/// A wrapped paragraph as it was drawn: `rows[i]` names the logical line that
/// screen row `area.y + i` belongs to, so a copy can undo the soft wrap.
#[derive(Debug, Clone, Default)]
pub(crate) struct TextRegion {
    pub area: Rect,
    pub rows: Vec<usize>,
    pub lines: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TextSelection {
    anchor: (u16, u16),
    head: (u16, u16),
    /// Inside of the bordered pane the selection started in; rows never reach
    /// past it, so frames, scrollbars and neighbouring panes stay out of a copy.
    bounds: Rect,
    dragged: bool,
}

/// An editable textarea the mouse can steer: a caret-bearing dialog field,
/// the detail view's review editor, or the detail's custom-answer row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextInput {
    Modal(DialogField),
    ReviewEdits,
    DetailAnswer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TextInputDrag {
    input: TextInput,
    /// Bordered rectangle the field was drawn in last frame.
    area: Rect,
    dragged: bool,
}

const VERTICAL_BORDERS: &str = "│┃║╎╏┆┇┊┋├┤┣┫╟╢╠╣";
const CORNER_BORDERS: &str = "┌┐└┘╭╮╰╯┏┓┗┛╔╗╚╝╒╓╕╖╘╙╛╜├┤┬┴┼┣┫┳┻╋╟╢╠╣╤╥╦╧╨╩╪╫╬";
/// Glyphs a right-hand scrollbar paints over its pane's border column.
const SCROLLBAR_SYMBOLS: &str = "║█↑↓▲▼";

fn is_glyph(symbol: Option<&str>, set: &str) -> bool {
    symbol.is_some_and(|symbol| {
        let mut chars = symbol.chars();
        matches!((chars.next(), chars.next()), (Some(ch), None) if set.contains(ch))
    })
}

impl RenderedScreen {
    fn capture(&mut self, buffer: &Buffer, text_regions: Vec<TextRegion>) {
        self.area = buffer.area;
        self.text_regions = text_regions;
        self.buffer = buffer.clone();
    }

    fn contains(&self, x: u16, y: u16) -> bool {
        contains(self.area, x, y)
    }

    fn clamp(&self, x: u16, y: u16) -> (u16, u16) {
        clamp_to(self.area, x, y)
    }

    /// The inside of the innermost box drawn around `(x, y)`, or the whole
    /// screen when the point is not framed. A box is a left border column that
    /// runs between two corners plus a right column whose ends are corners too
    /// (or a scrollbar painted over them), so `│` inside text is not a frame.
    fn pane_at(&self, x: u16, y: u16) -> Rect {
        let vertical = |x, y| is_glyph(self.cell(x, y), VERTICAL_BORDERS);
        let corner = |x, y| is_glyph(self.cell(x, y), CORNER_BORDERS);
        let right_end = |x, y| corner(x, y) || is_glyph(self.cell(x, y), SCROLLBAR_SYMBOLS);
        let screen_right = self.area.right();
        for left in (self.area.x..x).rev() {
            if !vertical(left, y) {
                continue;
            }
            let Some(top) = (self.area.y..y)
                .rev()
                .find(|&row| !vertical(left, row) || corner(left, row))
                .filter(|&row| corner(left, row))
            else {
                continue;
            };
            let Some(bottom) = (y + 1..self.area.bottom())
                .find(|&row| !vertical(left, row) || corner(left, row))
                .filter(|&row| corner(left, row))
            else {
                continue;
            };
            let right = (x + 1..screen_right).find(|&column| {
                (vertical(column, y) || is_glyph(self.cell(column, y), SCROLLBAR_SYMBOLS))
                    && right_end(column, top)
                    && right_end(column, bottom)
            });
            if let Some(right) = right {
                return Rect::new(left + 1, top + 1, right - left - 1, bottom - top - 1);
            }
        }
        self.area
    }

    fn positions(&self, selection: TextSelection) -> Vec<(u16, u16)> {
        let bounds = selection.bounds.intersection(self.area);
        if bounds.is_empty() {
            return Vec::new();
        }
        let (start, end) = ordered_points(
            clamp_to(bounds, selection.anchor.0, selection.anchor.1),
            clamp_to(bounds, selection.head.0, selection.head.1),
        );
        let left = bounds.x;
        let right = bounds.right() - 1;
        let mut positions = Vec::new();
        for y in start.1..=end.1 {
            let row_start = if y == start.1 { start.0 } else { left };
            let row_end = if y == end.1 { end.0 } else { right };
            positions.extend((row_start..=row_end).map(|x| (x, y)));
        }
        positions
    }

    fn selected_text(&self, selection: TextSelection) -> String {
        let mut rows: Vec<(u16, String)> = Vec::new();
        let mut skip_cells = 0usize;
        for (x, y) in self.positions(selection) {
            if rows.last().is_none_or(|(row, _)| *row != y) {
                rows.push((y, String::new()));
                skip_cells = 0;
            }
            if skip_cells > 0 {
                skip_cells -= 1;
                continue;
            }
            let Some(symbol) = self.cell(x, y) else {
                continue;
            };
            rows.last_mut()
                .expect("row pushed above")
                .1
                .push_str(symbol);
            skip_cells = UnicodeWidthStr::width(symbol).saturating_sub(1);
        }
        let mut text = String::new();
        let mut previous: Option<(u16, String)> = None;
        for (y, row) in rows {
            let row = row.trim_end().to_string();
            if let Some((previous_y, previous_row)) = &previous {
                match self.wrapped_source(*previous_y, y) {
                    // A soft wrap ate either nothing (a word split mid-way) or
                    // the whitespace between two words.
                    Some(line) if line.contains(&format!("{previous_row}{}", row.trim_start())) => {
                        text.push_str(row.trim_start())
                    }
                    Some(_) => {
                        text.push(' ');
                        text.push_str(row.trim_start());
                    }
                    None => {
                        text.push('\n');
                        text.push_str(&row);
                    }
                }
            } else {
                text.push_str(&row);
            }
            previous = Some((y, row));
        }
        text.trim_matches('\n').to_string()
    }

    /// The logical line two adjacent screen rows were wrapped from, if both
    /// rows are pieces of the same one.
    fn wrapped_source(&self, upper: u16, lower: u16) -> Option<&str> {
        self.text_regions.iter().find_map(|region| {
            let row = |y: u16| {
                y.checked_sub(region.area.y)
                    .and_then(|offset| region.rows.get(usize::from(offset)))
            };
            match (row(upper), row(lower)) {
                (Some(a), Some(b)) if a == b && lower == upper + 1 => {
                    region.lines.get(*a).map(String::as_str)
                }
                _ => None,
            }
        })
    }

    fn cell(&self, x: u16, y: u16) -> Option<&str> {
        if !self.contains(x, y) {
            return None;
        }
        let row = usize::from(y.saturating_sub(self.area.y));
        let column = usize::from(x.saturating_sub(self.area.x));
        self.buffer
            .cell((self.area.x + column as u16, self.area.y + row as u16))
            .map(|cell| cell.symbol())
    }
}

fn clamp_to(area: Rect, x: u16, y: u16) -> (u16, u16) {
    let right = area.x.saturating_add(area.width.saturating_sub(1));
    let bottom = area.y.saturating_add(area.height.saturating_sub(1));
    (x.clamp(area.x, right), y.clamp(area.y, bottom))
}

fn ordered_points(a: (u16, u16), b: (u16, u16)) -> ((u16, u16), (u16, u16)) {
    if (a.1, a.0) <= (b.1, b.0) {
        (a, b)
    } else {
        (b, a)
    }
}

impl App {
    pub fn new(project_path: &Path) -> Result<Self> {
        let ops = Operations::new(project_path);
        let settings = load_settings(&ops)?;
        let theme = Theme::resolve(&settings.theme_name, settings.follow_hyprland_theme);
        let hyprland_stamp = settings
            .follow_hyprland_theme
            .then(super::theme::hyprland_stamp)
            .flatten();
        let mut board = BoardSnapshot::load(&ops)?;
        let archived_tasks = std::mem::take(&mut board.archived);
        let recent_models = recent_models(project_path);
        let catalog_backends = ops
            .config
            .load()
            .ok()
            .map(|config| catalog_backend_commands(&config))
            .unwrap_or_default();
        let mut catalog_ready = HashSet::new();
        for (backend, command) in &catalog_backends {
            if cached_backend_catalog(backend, command).is_some() {
                catalog_ready.insert(backend.clone());
            } else {
                warm_backend_catalog(backend.clone(), command.clone());
            }
        }
        // On-open update check, the same shape as the catalog warm-up: a
        // background thread that must never block startup or spawn a modal.
        // `warm_check` no-ops inside the check TTL, when
        // `updates.check_on_open` is off, and under cfg(test).
        update::warm_check();
        let column_offsets = vec![0; board.columns.len()];
        let visible_card_capacities = vec![1; board.columns.len()];
        // Ineffective config settings have nowhere else to go here: stderr
        // would be written straight onto the alternate screen.
        let status = match ops.config.warnings().first() {
            Some(warning) => warning.clone(),
            None => DEFAULT_STATUS.to_string(),
        };
        let (launch_tx, launch_rx) = mpsc::channel();
        Ok(Self {
            sync_board: Default::default(),
            ops,
            screen: Screen::Board,
            board,
            settings,
            theme,
            focused_column: 0,
            focused_card: 0,
            column_offsets,
            visible_card_capacities,
            search: SearchState::default(),
            modal: None,
            detail: None,
            active_sessions: Vec::new(),
            session_selected: 0,
            session_progress: HashMap::new(),
            task_tokens: HashMap::new(),
            token_costs: crate::core::token_costs::TokenCosts::builtin(),
            progress_cache: ProgressCache::default(),
            tick_worker: None,
            diff_cache: Default::default(),
            tick_in_flight: false,
            tick_pending: false,
            tick_global_pending: false,
            board_generation: 0,
            detail_diff_generation: 0,
            detail_thread_rev: 0,
            file_viewed_pending: 0,
            limits: None,
            archived_tasks,
            archive_selected: 0,
            should_quit: false,
            status,
            hitboxes: Vec::new(),
            hovered: None,
            thread_links: Vec::new(),
            mouse_position: None,
            dragging: None,
            rendered_screen: RenderedScreen::default(),
            text_regions: Vec::new(),
            text_selection: None,
            text_input_drag: None,
            pending_copy: None,
            copy_notice_deadline: None,
            status_before_copy: None,
            limits_refresh_provider: None,
            limits_status_deadline: None,
            limits_notice: None,
            status_before_limits: None,
            transient_status: None,
            log_view: None,
            text_view: None,
            text_view_return: Screen::Detail,
            return_screen: Screen::Board,
            help_scroll: 0,
            help_max_scroll: 0,
            pending_full_redraw: false,
            pending_fs_reload: false,
            fs_change_generation: 0,
            recent_models,
            ctrl_c_exit_deadline: None,
            last_wait_resume: None,
            last_queue_dispatch: None,
            global_config_stamp: None,
            last_store_pump: None,
            store_pump_state: Arc::new(Mutex::new(daemon::PumpState::default())),
            catalog_ready,
            project: None,
            projects: Vec::new(),
            project_cache: Some(projects::ProjectCache::default()),
            project_scan: None,
            project_generation: 0,
            detail_analytics: None,
            analytics_cache: None,
            project_selected: 0,
            project_scroll: 0,
            trash_items: Vec::new(),
            trash_selected: 0,
            trash_scroll: 0,
            create_cwd: None,
            store: None,
            return_project: None,
            pending_switch: None,
            has_board: true,
            help_return: Screen::Board,
            launches: Vec::new(),
            launch_tx,
            launch_rx,
            launch_wake: None,
            pending_moves: Vec::new(),
            hyprland_stamp,
        })
    }

    pub fn for_project(project: Project) -> Result<Self> {
        let mut app = Self::from_ops(Operations::for_project(&project))?;
        app.settings.project_name = project.name.clone();
        let store = ProjectStore::open()?;
        // The open stamp only feeds the projects list's recency sort, but
        // writing it takes the store lock and a synced write: off the UI
        // thread, joined on quit like any other background job.
        let touch = store.clone();
        let id = project.id.clone();
        app.launches.push(LaunchJob {
            task_id: None,
            handle: thread::spawn(move || {
                let _ = touch.touch_opened(&id);
            }),
        });
        app.project = Some(project);
        app.store = Some(store);
        Ok(app)
    }

    fn from_ops(ops: Operations) -> Result<Self> {
        Self::new(ops.data_root()).map(|mut app| {
            app.ops = ops;
            app
        })
    }

    pub fn projects_only(return_project: Option<Project>) -> Result<Self> {
        let store = ProjectStore::open()?;
        let create_cwd = std::env::current_dir()
            .ok()
            .and_then(|cwd| projects::cwd_create_path(&store, &cwd));
        Self::projects_at(store, return_project, create_cwd)
    }

    pub fn projects_at(
        store: ProjectStore,
        return_project: Option<Project>,
        create_cwd: Option<PathBuf>,
    ) -> Result<Self> {
        let projects = projects::initial_rows(&store)?;
        let dummy = store.root().join(".no-board");
        let (launch_tx, launch_rx) = mpsc::channel();
        let mut app = Self {
            ops: Operations::new(&dummy),
            screen: Screen::Projects,
            board: BoardSnapshot::empty(),
            settings: default_project_settings(),
            theme: Theme::named("dark"),
            focused_column: 0,
            focused_card: 0,
            column_offsets: Vec::new(),
            visible_card_capacities: Vec::new(),
            search: SearchState::default(),
            modal: None,
            detail: None,
            active_sessions: Vec::new(),
            session_selected: 0,
            session_progress: HashMap::new(),
            task_tokens: HashMap::new(),
            token_costs: crate::core::token_costs::TokenCosts::builtin(),
            progress_cache: ProgressCache::default(),
            tick_worker: None,
            diff_cache: Default::default(),
            tick_in_flight: false,
            tick_pending: false,
            tick_global_pending: false,
            board_generation: 0,
            detail_diff_generation: 0,
            detail_thread_rev: 0,
            file_viewed_pending: 0,
            limits: None,
            archived_tasks: Vec::new(),
            archive_selected: 0,
            should_quit: false,
            status: "Loading project counts…".to_string(),
            hitboxes: Vec::new(),
            hovered: None,
            thread_links: Vec::new(),
            mouse_position: None,
            dragging: None,
            rendered_screen: RenderedScreen::default(),
            text_regions: Vec::new(),
            text_selection: None,
            text_input_drag: None,
            pending_copy: None,
            copy_notice_deadline: None,
            status_before_copy: None,
            limits_refresh_provider: None,
            limits_status_deadline: None,
            limits_notice: None,
            status_before_limits: None,
            transient_status: None,
            log_view: None,
            text_view: None,
            text_view_return: Screen::Projects,
            return_screen: Screen::Projects,
            help_scroll: 0,
            help_max_scroll: 0,
            pending_full_redraw: false,
            pending_fs_reload: false,
            fs_change_generation: 0,
            recent_models: Vec::new(),
            ctrl_c_exit_deadline: None,
            last_wait_resume: None,
            last_queue_dispatch: None,
            global_config_stamp: None,
            last_store_pump: None,
            store_pump_state: Arc::new(Mutex::new(daemon::PumpState::default())),
            catalog_ready: HashSet::new(),
            sync_board: Default::default(),
            project: None,
            projects,
            project_cache: Some(projects::ProjectCache::default()),
            project_scan: None,
            project_generation: 0,
            detail_analytics: None,
            analytics_cache: None,
            project_selected: 0,
            project_scroll: 0,
            trash_items: Vec::new(),
            trash_selected: 0,
            trash_scroll: 0,
            create_cwd,
            store: Some(store),
            return_project,
            pending_switch: None,
            has_board: false,
            help_return: Screen::Projects,
            launches: Vec::new(),
            launch_tx,
            launch_rx,
            launch_wake: None,
            pending_moves: Vec::new(),
            hyprland_stamp: None,
        };
        if let Some(store) = app.store.as_ref()
            && let Ok(config) = store.load_global_config()
        {
            app.settings.escape_to_projects = config.escape_to_projects();
            app.settings.project_sort = config.project_sort().to_string();
            app.settings.hidden_projects = config.hidden_projects();
            app.settings.hidden_limits = config.hidden_limits();
            app.settings.backend_order = config.backend_order();
            app.settings.hidden_backends = config.hidden_backends();
            app.token_costs = config.token_costs();
            // The projects list has no board, so its colors come from the
            // global settings rather than any project's `tui.theme`.
            app.settings.theme_name = Theme::normalize_name(config.projects_theme()).to_string();
            app.settings.follow_hyprland_theme = config.projects_follow_hyprland_theme();
        }
        // The projects list is an entry screen too (bare `kanban4ai` with no
        // resolvable project), so its open runs the same on-open check.
        update::warm_check();
        app.apply_theme();
        // Opened by leaving a board (Esc, ← from To Do, P): start the cursor
        // on that project, so Enter reopens the board just exited. A project
        // hidden from the list keeps the default top-of-list selection; the
        // background scan keeps the cursor pinned by id afterwards.
        if let Some(project) = app.return_project.clone()
            && let Some(index) = app.visible_project_items().iter().position(|item| {
                matches!(item, ProjectListItem::Project(row) if row.project.id == project.id)
            })
        {
            app.project_selected = index;
        }
        Ok(app)
    }

    pub fn watch_root(&self) -> Option<&Path> {
        self.has_board.then_some(self.ops.data_root())
    }

    /// Whether this app is showing a real board. The projects-list app carries
    /// a placeholder `project_name`, so anything that labels the open project
    /// has to check this first.
    pub fn has_board(&self) -> bool {
        self.has_board
    }

    /// Text for the terminal window title. The project comes first because tab
    /// bars and multiplexer status lines truncate from the right, and a board
    /// sitting in a background tab is exactly the case the label is for.
    pub fn window_title(&self) -> String {
        match self
            .has_board
            .then(|| window_title_name(&self.settings.project_name))
            .flatten()
        {
            Some(name) => format!("{name} — kanban4ai"),
            None => "kanban4ai".to_string(),
        }
    }

    pub fn take_loop_outcome(&mut self) -> Option<LoopOutcome> {
        if self.file_viewed_pending != 0 && (self.should_quit || self.pending_switch.is_some()) {
            self.status = "Saving Viewed marks…".into();
            return None;
        }
        if let Some(outcome) = self.pending_switch.take() {
            return Some(outcome);
        }
        self.should_quit.then_some(LoopOutcome::Quit)
    }

    pub fn visible_project_items(&self) -> Vec<ProjectListItem> {
        let filter = self.search.text();
        let mut rows: Vec<ProjectRow> = self
            .projects
            .iter()
            .filter(|row| !self.settings.hidden_projects.contains(&row.project.id))
            .filter(|row| {
                filter.is_empty()
                    || case_insensitive_match(&row.display_name, &filter)
                    || case_insensitive_match(&row.project.name, &filter)
                    || case_insensitive_match(&row.project.work_path.to_string_lossy(), &filter)
                    || case_insensitive_match(&row.project.id, &filter)
            })
            .cloned()
            .collect();
        projects::sort_rows(&mut rows, &self.settings.project_sort);
        let mut items = Vec::new();
        if let Some(path) = &self.create_cwd {
            items.push(ProjectListItem::CreateCwd { path: path.clone() });
        }
        items.extend(rows.into_iter().map(ProjectListItem::Project));
        items
    }

    fn selected_project_row(&self) -> Option<&ProjectRow> {
        match self.visible_project_items().get(self.project_selected) {
            Some(ProjectListItem::Project(row)) => self
                .projects
                .iter()
                .find(|candidate| candidate.project.id == row.project.id),
            _ => None,
        }
    }

    fn selected_is_create_cwd(&self) -> bool {
        matches!(
            self.visible_project_items().get(self.project_selected),
            Some(ProjectListItem::CreateCwd { .. })
        )
    }

    /// Insert bracketed-paste text into whatever text field has focus.
    ///
    /// Without this the terminal replays the clipboard as key events: tabs hop
    /// between dialog fields, newlines press the focused button, and on the
    /// board every character fires its shortcut. Pastes that arrive with no
    /// text field focused are dropped instead of being executed.
    pub fn handle_paste(&mut self, text: &str) -> Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        if let Some(mut modal) = self.modal.take() {
            let pasteable = !modal.discard_confirm
                && !modal.decision_delete_confirm
                && !is_confirmation_modal(&modal.modal);
            // Pasting into a block picked from the outside steps inside it.
            if pasteable && modal.block_navigation() && modal.accepts_paste() {
                modal.enter_block();
            }
            let inserted = pasteable && modal.paste(text);
            self.modal = Some(modal);
            if !inserted {
                self.status = "Nothing pasted: focus a text field first".to_string();
            }
            return Ok(());
        }
        if self.search.active {
            self.search.query.insert_str(one_line_paste(text));
            return Ok(());
        }
        if self.screen == Screen::Detail
            && let Some(detail) = self.detail.as_mut()
        {
            match detail.focus {
                DetailFocus::Answer => {
                    detail.answer_input.insert_str(one_line_paste(text));
                    detail.variant_selected = 0;
                    return Ok(());
                }
                DetailFocus::Edits if detail.edits_editable() => {
                    detail.review_edits.insert_str(sanitize_paste_text(text));
                    return Ok(());
                }
                DetailFocus::Edits => {
                    self.status =
                        "Review edits can be changed only while the task is in Review".to_string();
                    return Ok(());
                }
                DetailFocus::Thread | DetailFocus::Subagents => {}
            }
        }
        self.status = "Nothing pasted: focus a text field first".to_string();
        Ok(())
    }

    /// `Ctrl+V`, `Ctrl+Shift+V`, or `Shift+Insert` with `clipboard` already
    /// read by the input thread.
    ///
    /// Dictation tools (Handy and friends) put the transcript on the
    /// clipboard, send one of these keys, and restore the old clipboard a few
    /// dozen milliseconds later, so the text is captured the moment the key
    /// arrives rather than after the event queue drains. Fields that take
    /// images still attach a clipboard image when there is no text. With no
    /// text field focused the key keeps its ordinary meaning.
    pub fn handle_paste_shortcut(
        &mut self,
        key: KeyEvent,
        clipboard: Option<String>,
    ) -> Result<()> {
        let Some(accepts_image) = self.paste_target() else {
            return self.handle_key_inner(key);
        };
        let text = clipboard.filter(|text| !text.is_empty());
        if accepts_image && text.as_deref().is_none_or(image::is_image_path) {
            self.paste_clipboard_image();
            return Ok(());
        }
        match text {
            Some(text) => self.handle_paste(&text),
            None => {
                self.status = "Nothing pasted: the clipboard has no text".to_string();
                Ok(())
            }
        }
    }

    /// Whether a text field that `handle_paste` fills has focus, and whether
    /// that field also takes clipboard images.
    fn paste_target(&self) -> Option<bool> {
        if let Some(modal) = self.modal.as_ref() {
            if modal.discard_confirm
                || modal.decision_delete_confirm
                || is_confirmation_modal(&modal.modal)
                || !modal.accepts_paste()
            {
                return None;
            }
            // Project instructions reuse `Description` but are plain text.
            return Some(
                !matches!(modal.modal, Modal::Settings)
                    && matches!(
                        modal.active_field(),
                        DialogField::Description | DialogField::Answer
                    ),
            );
        }
        if self.search.active {
            return Some(false);
        }
        if self.screen != Screen::Detail {
            return None;
        }
        match self.detail.as_ref()?.focus {
            DetailFocus::Answer | DetailFocus::Edits => Some(true),
            DetailFocus::Thread | DetailFocus::Subagents => None,
        }
    }

    /// Attach a clipboard image to whatever text target accepts one: the
    /// Description or Answer field of a dialog, the detail's answer input, or
    /// the review editor.
    fn paste_clipboard_image(&mut self) {
        if self.modal.is_none() {
            self.paste_detail_image();
            return;
        }
        match image::paste_image_markdown(self.ops.data_root()) {
            Ok(markdown) => {
                if let Some(modal) = self.modal.as_mut() {
                    modal.active_textarea_mut().insert_str(&markdown);
                }
            }
            Err(err) => self.status = format!("Image paste failed: {err}"),
        }
    }

    /// Ctrl+V with an image on the clipboard while an answer panel or the
    /// review editor has focus: attach it the same way the Description field
    /// does, so screenshots reach the agent as part of the reply or feedback.
    fn paste_detail_image(&mut self) {
        let Some(detail) = self.detail.as_ref() else {
            return;
        };
        if detail.focus == DetailFocus::Answer {
            match image::paste_image_markdown(self.ops.data_root()) {
                Ok(markdown) => {
                    if let Some(detail) = self.detail.as_mut() {
                        detail.answer_input.insert_str(&markdown);
                        // An attached image is custom-input content.
                        detail.variant_selected = 0;
                    }
                    self.status = "Image attached to the answer".to_string();
                }
                Err(err) => self.status = format!("Image paste failed: {err}"),
            }
            return;
        }
        self.paste_review_image();
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Result<()> {
        if is_paste_shortcut(key) && self.paste_target().is_some() {
            return self.handle_paste_shortcut(key, image::clipboard_text());
        }
        self.handle_key_inner(key)
    }

    fn handle_key_inner(&mut self, key: KeyEvent) -> Result<()> {
        if is_ctrl_c(key) {
            if self.modal.is_none()
                && !self.search.active
                && self.screen == Screen::Detail
                && self
                    .detail
                    .as_ref()
                    .is_some_and(|detail| detail.focus == DetailFocus::Thread)
            {
                return self.dispatch(UiAction::CopyTask);
            }
            self.handle_ctrl_c_exit();
            return Ok(());
        }
        if self.handle_modal_key(key)? {
            return Ok(());
        }
        if self.search.active {
            return self.handle_search_key(key);
        }
        if self.diff_tab_open()
            && self
                .detail
                .as_ref()
                .is_some_and(DetailState::file_review_enabled)
            && key.modifiers == KeyModifiers::ALT
        {
            match normalize_command_key(key).code {
                KeyCode::Char('g') => {
                    self.toggle_diff_file_viewed();
                    return Ok(());
                }
                KeyCode::Char('i') => {
                    self.open_diff_file_comment();
                    return Ok(());
                }
                _ => {}
            }
        }
        if matches!(
            normalize_command_key(key),
            KeyEvent {
                code: KeyCode::Char('t'),
                modifiers: KeyModifiers::CONTROL,
                ..
            }
        ) {
            if self.has_board || self.store.is_some() {
                return self.dispatch(UiAction::CycleTheme);
            }
            return Ok(());
        }
        let mut key = key;
        if self.screen == Screen::Detail {
            if let Some(hotkey) = detail_alt_hotkey(key) {
                key = hotkey;
            } else if self.handle_detail_key(key)? {
                return Ok(());
            }
        }
        let key = normalize_command_key(key);
        if self.screen == Screen::LogView {
            return self.handle_log_key(key);
        }
        if self.screen == Screen::TextView {
            return self.handle_text_view_key(key);
        }
        if self.screen == Screen::Sessions {
            return self.handle_sessions_key(key);
        }
        if self.screen == Screen::Projects {
            return self.handle_projects_key(key);
        }
        if self.screen == Screen::Trash {
            return self.handle_trash_key(key);
        }
        let action_screen = matches!(self.screen, Screen::Board | Screen::Detail);
        match (key.code, key.modifiers) {
            (KeyCode::Char('v'), KeyModifiers::CONTROL) if self.screen == Screen::Detail => {
                if let Some(hit) = self
                    .hitboxes
                    .iter()
                    .find(|hit| matches!(hit.action, HitAction::SyncConflict(_)))
                    .copied()
                {
                    self.click_at(hit.area.x, hit.area.y)?;
                }
            }
            (KeyCode::Left, KeyModifiers::CONTROL) if self.screen == Screen::Detail => {
                self.sync_board.selected = self.sync_board.selected.saturating_sub(1);
            }
            (KeyCode::Right, KeyModifiers::CONTROL) if self.screen == Screen::Detail => {
                self.sync_board.selected = self.sync_board.selected.saturating_add(1);
            }
            (KeyCode::Esc, _) if self.screen == Screen::Board && !self.search.text().is_empty() => {
                self.clear_search();
            }
            (KeyCode::Esc, _)
                if self.screen == Screen::Board && self.settings.escape_to_projects =>
            {
                self.dispatch(UiAction::OpenProjects)?
            }
            (KeyCode::Esc, _) if self.screen == Screen::Detail => self.close_detail()?,
            (KeyCode::Char('q'), _) => {
                if self.screen == Screen::Detail {
                    self.close_detail()?;
                } else if self.screen == Screen::Help && self.help_return == Screen::Projects {
                    self.screen = Screen::Projects;
                } else if self.screen != Screen::Board {
                    self.screen = Screen::Board;
                    self.detail = None;
                } else {
                    self.status = "Press ctrl + C twice to close".to_string();
                }
            }
            (KeyCode::Esc, _) if matches!(self.screen, Screen::Archive | Screen::Help) => {
                self.screen = if self.help_return == Screen::Projects {
                    Screen::Projects
                } else {
                    Screen::Board
                };
                self.detail = None;
            }
            (KeyCode::Char('P'), _) if !matches!(self.screen, Screen::Help) => {
                self.dispatch(UiAction::OpenProjects)?
            }
            (KeyCode::Char('?'), _) => self.dispatch(UiAction::Help)?,
            (KeyCode::Char('s'), KeyModifiers::CONTROL) if self.screen == Screen::Detail => {
                self.dispatch(UiAction::SaveReviewEdits)?
            }
            (KeyCode::Char('s'), _) if action_screen => self.dispatch(UiAction::OpenSettings)?,
            (KeyCode::Char('r'), KeyModifiers::CONTROL) if action_screen => {
                self.dispatch(UiAction::Rerun)?
            }
            (KeyCode::Char('w'), KeyModifiers::CONTROL) if action_screen => {
                self.open_continue_dialog()?
            }
            (KeyCode::Char('/'), _) => self.dispatch(UiAction::Search)?,
            (KeyCode::Char('z'), _) if self.screen == Screen::Detail => {
                self.dispatch(UiAction::ToggleDetailHeader)?
            }
            // The Diff tab's two panes: ←/→ (and Enter from the list) move
            // between the file list and the selected file's lines; ↑/↓
            // select a file or scroll lines, Shift x3, Ctrl x10.
            (KeyCode::Left | KeyCode::Right, KeyModifiers::NONE) if self.diff_tab_open() => {
                self.dispatch(UiAction::FocusDiffPane(key.code == KeyCode::Right))?
            }
            (KeyCode::Enter, _) if self.diff_tab_open() => {
                let lines = self.detail.as_ref().is_some_and(|d| d.diff.lines_focused);
                self.dispatch(UiAction::FocusDiffPane(!lines))?
            }
            (KeyCode::Up | KeyCode::Down, m)
                if self.diff_tab_open() && !m.contains(KeyModifiers::ALT) =>
            {
                let step = self.arrow_scroll_step(&key) as isize;
                self.scroll_detail(if key.code == KeyCode::Up { -step } else { step })
            }
            (KeyCode::Enter, _)
                if self.screen == Screen::Detail
                    && self
                        .current_task()
                        .is_some_and(|task| task.status == TaskStatus::Todo) =>
            {
                self.dispatch(UiAction::Run)?
            }
            (KeyCode::Enter, _) if self.screen != Screen::Detail => {
                self.dispatch(UiAction::OpenDetail)?
            }

            (KeyCode::Char('n'), _) if action_screen => self.dispatch(UiAction::NewTask)?,
            (KeyCode::Char('e'), _) if action_screen => self.dispatch(UiAction::EditTask)?,
            (KeyCode::Char('m'), _) if action_screen => self.dispatch(UiAction::MoveTask)?,
            (KeyCode::Char('r'), _) if action_screen => {
                let action = self
                    .current_task()
                    .map(|task| self.primary_run_action_for(&task))
                    .unwrap_or(UiAction::Run);
                self.dispatch(action)?
            }
            (KeyCode::Char('F'), _) if action_screen => self.dispatch(UiAction::RunNow)?,
            (KeyCode::Char('w'), _) if action_screen => self.dispatch(UiAction::AnswerQuestion)?,
            (KeyCode::Char('y'), _) if action_screen => self.dispatch(UiAction::Approve)?,
            (KeyCode::Char('c'), _) if action_screen => self.dispatch(UiAction::AddContext)?,
            (KeyCode::Char('u'), _) if action_screen => self.dispatch(UiAction::Recover)?,
            (KeyCode::Char('k'), _) if action_screen => self.dispatch(UiAction::Stop)?,
            (KeyCode::Char('['), _) if self.screen == Screen::Detail => {
                self.move_thread_selection(-1)
            }
            (KeyCode::Char(']'), _) if self.screen == Screen::Detail => {
                self.move_thread_selection(1)
            }
            (KeyCode::Char('x'), _) if self.screen == Screen::Detail => {
                self.dispatch(UiAction::ToggleReject)?
            }
            (KeyCode::Char('Q'), _) if action_screen => {
                if let Some(action) = self
                    .current_task()
                    .and_then(|task| self.queue_action_for(&task))
                {
                    self.dispatch(action)?
                }
            }
            (KeyCode::Char('p'), _) if self.screen == Screen::Detail => {
                self.dispatch(UiAction::ViewPrompt)?
            }
            (KeyCode::Char('o'), KeyModifiers::CONTROL) if self.diff_tab_open() => {
                self.dispatch(UiAction::OpenDiffFileFolder)?
            }
            (KeyCode::Char('o'), _) if self.screen == Screen::Detail => {
                self.dispatch(UiAction::OpenResultFolder)?
            }
            (KeyCode::Char('v'), _) if self.screen == Screen::Detail => {
                self.dispatch(UiAction::ViewContext)?
            }
            (KeyCode::Char('L'), _) if action_screen => self.dispatch(UiAction::ViewLog)?,
            (KeyCode::Char('u'), _) if self.screen == Screen::Archive => {
                self.dispatch(UiAction::Restore)?
            }
            (KeyCode::Char('d'), _) | (KeyCode::Delete, _) if action_screen => {
                self.dispatch(UiAction::DeleteTask)?;
            }
            (KeyCode::Char('A'), _) if self.screen == Screen::Board => {
                self.dispatch(UiAction::ArchiveAllDone)?
            }
            (KeyCode::Char('b'), _) | (KeyCode::Char('R'), _) if self.screen == Screen::Board => {
                self.dispatch(UiAction::MarkReviewDone)?
            }
            (KeyCode::Char('o'), _) if self.screen == Screen::Board => {
                self.dispatch(UiAction::OpenProjectFolder)?
            }
            (KeyCode::Char('a'), _) => self.dispatch(UiAction::OpenArchive)?,
            (KeyCode::Char('l'), _) => self.dispatch(UiAction::OpenSessions)?,
            // Left from the To Do column leaves the board for the projects
            // list; every other column keeps moving focus, and BackTab/
            // Alt+Left never leave the board.
            (KeyCode::Left, m)
                if self.screen == Screen::Board
                    && !m.contains(KeyModifiers::ALT)
                    && self.focused_column_is_todo() =>
            {
                self.dispatch(UiAction::OpenProjects)?
            }
            // Board columns are not tabs: with Alt held (the reserved
            // block/tab navigation) left/right does nothing here.
            (KeyCode::Left, m) | (KeyCode::BackTab, m)
                if self.screen == Screen::Board && !m.contains(KeyModifiers::ALT) =>
            {
                self.focus_prev_column()
            }
            (KeyCode::Right, m) | (KeyCode::Tab, m)
                if self.screen == Screen::Board && !m.contains(KeyModifiers::ALT) =>
            {
                self.focus_next_column()
            }
            (KeyCode::Up | KeyCode::Down, _)
                if matches!(self.screen, Screen::Board | Screen::Detail) =>
            {
                let step = self.arrow_scroll_step(&key);
                let delta = if key.code == KeyCode::Up { -step } else { step };
                if self.screen == Screen::Board {
                    let len = self.visible_tasks_for_column(self.focused_column).len();
                    self.focused_card = self
                        .focused_card
                        .saturating_add_signed(delta as isize)
                        .min(len.saturating_sub(1));
                    self.ensure_focused_visible();
                } else {
                    self.scroll_detail(delta as isize);
                }
            }
            (KeyCode::Up, _) => self.focus_up(),
            (KeyCode::Down, _) => self.focus_down(),
            (KeyCode::PageUp, _) => self.page_up(),
            (KeyCode::PageDown, _) => self.page_down(),
            (KeyCode::Home, _) => self.home(),
            (KeyCode::End, _) => self.end(),
            _ => {}
        }
        Ok(())
    }

    fn handle_ctrl_c_exit(&mut self) {
        let now = Instant::now();
        if self
            .ctrl_c_exit_deadline
            .is_some_and(|deadline| now <= deadline)
        {
            self.ctrl_c_exit_deadline = None;
            let _ = self.persist_detail_drafts();
            self.request_quit();
        } else {
            self.ctrl_c_exit_deadline = Some(now + CTRL_C_EXIT_WINDOW);
            self.status = CTRL_C_EXIT_PROMPT.to_string();
        }
    }

    /// Detail-screen key routing for the text-entry panels. Returns `true`
    /// when the key was consumed; `Thread` focus falls through to the main
    /// hotkey match unless a printable key has a text panel to land in — then
    /// it focuses that panel and types there, so a stray letter can never
    /// approve, run or stop anything. Receives the raw (non-normalized) key so
    /// Cyrillic input reaches the textareas untouched. The one exception is
    /// `o` on a task with a pinned result: opening a folder changes nothing,
    /// and Review opens on the thread, so `o` there opens the result.
    fn handle_detail_key(&mut self, key: KeyEvent) -> Result<bool> {
        let Some(detail) = self.detail.as_ref() else {
            return Ok(false);
        };
        // Alt+arrows are global block navigation: up/down jump straight to
        // the panel above/below (thread → answer → review editor) from any
        // caret or variant position, without first walking to a panel edge.
        // Left/right switch the lower panel's Thread │ Diff tabs, from any
        // panel, so they never reach a text panel's word deletion here.
        if key.modifiers.contains(KeyModifiers::ALT)
            && !key.modifiers.contains(KeyModifiers::CONTROL)
        {
            match key.code {
                KeyCode::Up => {
                    self.move_detail_block(-1);
                    return Ok(true);
                }
                KeyCode::Down => {
                    self.move_detail_block(1);
                    return Ok(true);
                }
                KeyCode::Left | KeyCode::Right => {
                    self.set_diff_tab(key.code == KeyCode::Right);
                    return Ok(true);
                }
                _ => {}
            }
        }
        if key.code == KeyCode::Tab {
            self.cycle_detail_focus();
            return Ok(true);
        }
        let viewing_subagent = detail.task.as_ref().is_some_and(Task::is_subagent);
        if detail.focus == DetailFocus::Subagents && self.handle_subagents_key(key)? {
            return Ok(true);
        }
        // A subagent is controlled only through its parent: its own detail
        // reads, but board actions (run, move, delete, approve…) stay off.
        if viewing_subagent
            && let KeyCode::Char(ch) = normalize_command_key(key).code
            && !key.modifiers.contains(KeyModifiers::CONTROL)
            && !matches!(
                ch,
                'p' | 'v' | 'L' | '[' | ']' | 'q' | '?' | 'l' | '/' | 'z'
            )
        {
            self.status = "Subagent: control it from its parent (Esc)".to_string();
            return Ok(true);
        }
        let detail = self.detail.as_ref().unwrap();
        match detail.focus {
            DetailFocus::Thread
                if normalize_command_key(key)
                    == KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE)
                    && self
                        .current_task()
                        .is_some_and(|task| task.result_path.is_some()) =>
            {
                Ok(false)
            }
            DetailFocus::Thread | DetailFocus::Subagents => {
                let Some(target) = detail.type_target().filter(|_| is_type_to_edit_key(key)) else {
                    return Ok(false);
                };
                self.set_detail_focus(target);
                if target == DetailFocus::Answer {
                    self.handle_answer_key(key)?;
                } else {
                    self.input_review_edits(key);
                }
                Ok(true)
            }
            DetailFocus::Answer => {
                self.handle_answer_key(key)?;
                Ok(true)
            }
            DetailFocus::Edits => {
                let norm = normalize_command_key(key);
                if norm.modifiers == KeyModifiers::CONTROL {
                    match norm.code {
                        KeyCode::Char('s') => {
                            self.dispatch(UiAction::SaveReviewEdits)?;
                            return Ok(true);
                        }
                        KeyCode::Char('r') => {
                            self.dispatch(UiAction::Rerun)?;
                            return Ok(true);
                        }
                        _ => {}
                    }
                }
                if key.code == KeyCode::Esc {
                    self.set_detail_focus(DetailFocus::Thread);
                    return Ok(true);
                }
                // Up from the very start of the editor climbs to the panel
                // above it: the answer panel when a question is open.
                if key.code == KeyCode::Up
                    && key.modifiers == KeyModifiers::NONE
                    && textarea_at_vertical_edge(&detail.review_edits, true)
                {
                    self.set_detail_focus(if detail.focus_available(DetailFocus::Answer) {
                        DetailFocus::Answer
                    } else {
                        DetailFocus::Thread
                    });
                    return Ok(true);
                }
                // Alt+Enter matches the dialogs' newline key here too:
                // `is_text_input_key` rejects ALT, so route it explicitly
                // (Shift+Enter already passes through unmodified).
                if key.code == KeyCode::Enter && key.modifiers.contains(KeyModifiers::ALT) {
                    self.input_review_edits(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
                    return Ok(true);
                }
                // Same as the task Description field: leftover keys reach the
                // textarea. Word-delete chords (Ctrl/Alt+Delete) are handled
                // inside `input_review_edits` because tui-textarea only maps
                // Alt+Delete, and a filter here used to swallow the rest.
                self.input_review_edits(key);
                Ok(true)
            }
        }
    }

    /// Keys of the focused subagent section. `false` leaves the key to the
    /// thread handling.
    fn handle_subagents_key(&mut self, key: KeyEvent) -> Result<bool> {
        let Some(detail) = self.detail.as_ref() else {
            return Ok(false);
        };
        let subs = self
            .board
            .subagents
            .get(&detail.task_id)
            .cloned()
            .unwrap_or_default();
        let selected = detail.subagent_selected.min(subs.len().saturating_sub(1));
        let norm = normalize_command_key(key);
        if norm
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return Ok(false);
        }
        match norm.code {
            KeyCode::Esc => self.set_detail_focus(DetailFocus::Thread),
            KeyCode::Up | KeyCode::Down => {
                if let Some(detail) = self.detail.as_mut() {
                    detail.subagent_selected = if norm.code == KeyCode::Up {
                        selected.saturating_sub(1)
                    } else {
                        (selected + 1).min(subs.len().saturating_sub(1))
                    };
                }
            }
            KeyCode::Enter => {
                if let Some(sub) = subs.get(selected) {
                    self.open_subagent_detail(&sub.id)?;
                }
            }
            KeyCode::Char(ch @ ('x' | 'm' | 'd')) => {
                let Some(sub) = subs.get(selected) else {
                    return Ok(true);
                };
                let action = match ch {
                    'x' => SubagentAction::Cancel,
                    'm' => SubagentAction::Merge,
                    _ => SubagentAction::Discard,
                };
                self.modal = Some(ModalState::new(Modal::SubagentConfirm {
                    task_id: sub.id.clone(),
                    action,
                }));
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// Run a confirmed subagent hotkey through operations. Kept out of the
    /// modal-submit match: a `Task` local there would grow that already
    /// large frame past the test threads' stack.
    #[inline(never)]
    fn apply_subagent_action(&mut self, task_id: &str, action: SubagentAction) -> Result<()> {
        self.status = match action {
            SubagentAction::Cancel => {
                let task = self.ops.sub_cancel(task_id, "cancelled from the TUI")?;
                format!(
                    "{task_id} {}",
                    task.sub_state.map_or("cancelled", |s| s.as_str())
                )
            }
            SubagentAction::Merge => self.ops.sub_merge(task_id)?,
            SubagentAction::Discard => {
                self.ops.sub_discard(task_id)?;
                format!("Discarded {task_id}")
            }
        };
        self.refresh_after_action()
    }

    /// Show a subagent's thread in the detail view; Esc returns to the
    /// parent's detail.
    fn open_subagent_detail(&mut self, sub_id: &str) -> Result<()> {
        let parent = self.detail.as_ref().map(|detail| detail.task_id.clone());
        self.persist_detail_drafts()?;
        self.load_detail(sub_id)?;
        if let Some(detail) = self.detail.as_mut() {
            detail.back_to = parent;
        }
        self.status = format!("Subagent {sub_id} · Esc back to the parent");
        Ok(())
    }

    fn cycle_detail_focus(&mut self) {
        let Some(detail) = self.detail.as_ref() else {
            return;
        };
        let order = [
            DetailFocus::Thread,
            DetailFocus::Answer,
            DetailFocus::Edits,
            DetailFocus::Subagents,
        ];
        let current = order
            .iter()
            .position(|focus| *focus == detail.focus)
            .unwrap_or(0);
        for step in 1..=order.len() {
            let candidate = order[(current + step) % order.len()];
            if detail.focus_available(candidate) {
                self.set_detail_focus(candidate);
                return;
            }
        }
    }

    /// `Alt+Up`/`Alt+Down`: walk the detail's block ladder (thread → answer
    /// → review editor) one block up or down, skipping unavailable panels
    /// and stopping at the ends instead of wrapping — `Tab` remains the
    /// wrapping cycle. Works from any caret or variant position.
    fn move_detail_block(&mut self, delta: isize) {
        // Top to bottom as drawn: the subagent section sits above the thread.
        let order = [
            DetailFocus::Subagents,
            DetailFocus::Thread,
            DetailFocus::Answer,
            DetailFocus::Edits,
        ];
        let Some(detail) = self.detail.as_ref() else {
            return;
        };
        let current = order
            .iter()
            .position(|focus| *focus == detail.focus)
            .unwrap_or(0);
        let mut index = current as isize + delta;
        let target = loop {
            if !(0..order.len() as isize).contains(&index) {
                return;
            }
            let candidate = order[index as usize];
            if detail.focus_available(candidate) {
                break candidate;
            }
            index += delta;
        };
        self.set_detail_focus(target);
    }

    fn set_detail_focus(&mut self, focus: DetailFocus) {
        if let Some(detail) = self.detail.as_mut() {
            detail.focus = if detail.focus_available(focus) {
                focus
            } else {
                DetailFocus::Thread
            };
            self.status = match self.detail.as_ref().map(|detail| detail.focus) {
                Some(DetailFocus::Answer) => "Answer panel focused".to_string(),
                Some(DetailFocus::Edits) => "Review editor focused".to_string(),
                Some(DetailFocus::Subagents) => {
                    "Subagents: Enter thread · x cancel · m merge · d discard".to_string()
                }
                _ => "Thread focused".to_string(),
            };
        }
    }

    fn handle_answer_key(&mut self, key: KeyEvent) -> Result<()> {
        match key.code {
            KeyCode::Esc => self.set_detail_focus(DetailFocus::Thread),
            // Shift+Enter (Alt+Enter where the terminal cannot report Shift)
            // breaks a line in the custom answer; plain Enter submits it.
            KeyCode::Enter
                if key
                    .modifiers
                    .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT) =>
            {
                if let Some(detail) = self.detail.as_mut() {
                    detail
                        .answer_input
                        .input(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
                    detail.variant_selected = 0;
                }
            }
            KeyCode::Enter => self.submit_detail_answer()?,
            // Past either end of the variant list the arrows leave the
            // panel: up to the thread, down to the review editor.
            KeyCode::Up if self.detail_variant_at_edge(true) => {
                self.set_detail_focus(DetailFocus::Thread)
            }
            KeyCode::Down if self.detail_variant_at_edge(false) => {
                if self
                    .detail
                    .as_ref()
                    .is_some_and(|detail| detail.focus_available(DetailFocus::Edits))
                {
                    self.set_detail_focus(DetailFocus::Edits);
                }
            }
            KeyCode::Up => self.move_detail_variant(-1),
            KeyCode::Down => self.move_detail_variant(1),
            _ => {
                if let Some(detail) = self.detail.as_mut() {
                    // Word chords first (Ctrl+←/→ jump by word, Alt+←/→ and
                    // Ctrl/Alt+Backspace/Delete delete one); other text keys
                    // fall through to the plain textarea handling.
                    let mut handled = apply_word_edit(&mut detail.answer_input, key);
                    if !handled && is_text_input_key(key) {
                        detail.answer_input.input(key);
                        handled = true;
                    }
                    if handled {
                        // Editing the draft switches the submission source
                        // back to the custom input.
                        detail.variant_selected = 0;
                    }
                }
            }
        }
        Ok(())
    }

    fn switch_detail_question(&mut self, delta: isize) {
        let Some(detail) = self.detail.as_ref() else {
            return;
        };
        let count = detail.open_questions().len();
        if count == 0 {
            return;
        }
        // Stash the outgoing question's typed draft before the input is
        // wiped; best-effort, close_detail persists again later.
        if let Some(question) = detail.open_questions().get(detail.question_index) {
            let draft = detail.answer_input.lines().join("\n");
            if draft != question.draft {
                let task_id = detail.task_id.clone();
                let msg_id = question.id.clone();
                let _ = self.ops.save_question_draft(&task_id, &msg_id, &draft);
            }
        }
        let detail = self.detail.as_mut().expect("detail checked above");
        detail.question_index = if delta.is_negative() {
            detail.question_index.saturating_sub(delta.unsigned_abs())
        } else {
            detail
                .question_index
                .saturating_add(delta.unsigned_abs())
                .min(count - 1)
        };
        detail.variant_selected = 0;
        detail.answer_input = TextArea::default();
    }

    /// Whether the answer panel's selection sits on its first row (the
    /// custom answer, `up`) or its last variant.
    fn detail_variant_at_edge(&self, up: bool) -> bool {
        let Some(detail) = self.detail.as_ref() else {
            return false;
        };
        if up {
            return detail.variant_selected == 0;
        }
        let variant_count = detail
            .open_questions()
            .get(detail.question_index)
            .map(|question| question.variants.len())
            .unwrap_or(0);
        detail.variant_selected >= variant_count
    }

    fn move_detail_variant(&mut self, delta: isize) {
        let Some(detail) = self.detail.as_mut() else {
            return;
        };
        let variant_count = detail
            .open_questions()
            .get(detail.question_index)
            .map(|question| question.variants.len())
            .unwrap_or(0);
        detail.variant_selected = if delta.is_negative() {
            detail.variant_selected.saturating_sub(delta.unsigned_abs())
        } else {
            detail
                .variant_selected
                .saturating_add(delta.unsigned_abs())
                .min(variant_count)
        };
    }

    fn submit_detail_answer(&mut self) -> Result<()> {
        let Some(detail) = self.detail.as_ref() else {
            return Ok(());
        };
        let task_id = detail.task_id.clone();
        let questions = detail.open_questions();
        let Some(question) = questions.get(detail.question_index).copied() else {
            self.status = "No open question selected".to_string();
            return Ok(());
        };
        let answer = if detail.variant_selected > 0 {
            question
                .variants
                .get(detail.variant_selected - 1)
                .cloned()
                .unwrap_or_default()
        } else {
            sanitize_terminal_text(&detail.answer_input.lines().join("\n"))
                .trim()
                .to_string()
        };
        if answer.is_empty() {
            self.status = "Answer cannot be empty".to_string();
            return Ok(());
        }
        let msg_id = question.id.clone();
        let Some(outcome) =
            self.ops
                .answer_question(&task_id, QuestionRef::MsgId(msg_id), &answer)?
        else {
            self.status = "Question no longer exists".to_string();
            return Ok(());
        };
        self.refresh_after_action()?;
        if outcome.remaining > 0 {
            self.set_detail_focus(DetailFocus::Answer);
            self.status = format!(
                "Answered; {} question(s) left on {task_id}",
                outcome.remaining
            );
        } else if outcome.queued {
            self.set_detail_focus(DetailFocus::Thread);
            self.status = "Answered; agent queued for a free agent slot".to_string();
        } else if let Some(session) = outcome.resumed_session {
            self.set_detail_focus(DetailFocus::Thread);
            self.status = format!("Answered; agent resumed on {session}");
        } else {
            self.set_detail_focus(DetailFocus::Thread);
            self.status = format!("Answered question on {task_id}");
        }
        Ok(())
    }

    fn handle_sessions_key(&mut self, key: KeyEvent) -> Result<()> {
        match key.code {
            KeyCode::Char('P') => self.dispatch(UiAction::OpenProjects)?,
            KeyCode::Char('q') | KeyCode::Esc => {
                self.screen = Screen::Board;
            }
            KeyCode::Char('/') => self.dispatch(UiAction::Search)?,
            KeyCode::Char('x') => self.dispatch(UiAction::KillSession)?,
            KeyCode::Char('v') => self.dispatch(UiAction::ViewLog)?,
            KeyCode::Char('o') => self.dispatch(UiAction::OpenSessionTask)?,
            KeyCode::Char('i') => self.open_session_info()?,
            KeyCode::Enter => self.open_focused_detail()?,
            KeyCode::Up => self.focus_up(),
            KeyCode::Down => self.focus_down(),
            KeyCode::PageUp => self.page_up(),
            KeyCode::PageDown => self.page_down(),
            KeyCode::Home => self.home(),
            KeyCode::End => self.end(),
            _ => {}
        }
        Ok(())
    }

    fn handle_projects_key(&mut self, key: KeyEvent) -> Result<()> {
        match key.code {
            // The title bar advertises `q quit`: `q` leaves the whole TUI
            // instead of bouncing back into the board this list was opened
            // from. `Esc` stays the back key.
            KeyCode::Char('q') => self.request_quit(),
            KeyCode::Esc => self.leave_projects(),
            KeyCode::Char('/') => self.dispatch(UiAction::Search)?,
            KeyCode::Char('?') => self.dispatch(UiAction::Help)?,
            KeyCode::Char('n') if self.selected_is_create_cwd() => {
                self.dispatch(UiAction::CreateCwdProject)?
            }
            KeyCode::Char('n') => self.dispatch(UiAction::NewProject)?,
            KeyCode::Char('r') => self.dispatch(UiAction::RenameProject)?,
            KeyCode::Char('p') => self.dispatch(UiAction::SetProjectPath)?,
            KeyCode::Char('o') => self.dispatch(UiAction::OpenProjectFolder)?,
            KeyCode::Char('d') => self.dispatch(UiAction::DeleteProject)?,
            KeyCode::Char('t') => self.dispatch(UiAction::OpenTrash)?,
            KeyCode::Char('s') => self.dispatch(UiAction::OpenGlobalSettings)?,
            KeyCode::Char('S') => self.open_stats_view()?,
            KeyCode::Enter if self.selected_is_create_cwd() => {
                self.dispatch(UiAction::CreateCwdProject)?
            }
            KeyCode::Enter => self.dispatch(UiAction::OpenProject)?,
            // Right mirrors Enter on project rows; on the pinned create row
            // it falls through and does nothing (only Enter/n create).
            KeyCode::Right if !self.selected_is_create_cwd() => {
                self.dispatch(UiAction::OpenProject)?
            }
            KeyCode::Up => self.focus_up(),
            KeyCode::Down => self.focus_down(),
            KeyCode::PageUp => self.page_up(),
            KeyCode::PageDown => self.page_down(),
            KeyCode::Home => self.home(),
            KeyCode::End => self.end(),
            _ => {}
        }
        Ok(())
    }

    fn handle_trash_key(&mut self, key: KeyEvent) -> Result<()> {
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => {
                self.screen = Screen::Projects;
                self.status = self.idle_status().to_string();
            }
            KeyCode::Enter | KeyCode::Char('u') => self.dispatch(UiAction::RestoreTrashed)?,
            KeyCode::Char('d') | KeyCode::Delete => self.dispatch(UiAction::PurgeTrashed)?,
            KeyCode::Char('D') => self.dispatch(UiAction::EmptyTrash)?,
            KeyCode::Up => self.focus_up(),
            KeyCode::Down => self.focus_down(),
            KeyCode::PageUp => self.page_up(),
            KeyCode::PageDown => self.page_down(),
            KeyCode::Home => self.home(),
            KeyCode::End => self.end(),
            _ => {}
        }
        Ok(())
    }

    /// Prune expired entries, then show what is left.
    fn open_trash(&mut self) -> Result<()> {
        self.screen = Screen::Trash;
        self.status = self.idle_status().to_string();
        self.trash_selected = 0;
        self.trash_scroll = 0;
        self.reload_trash()
    }

    fn reload_trash(&mut self) -> Result<()> {
        let Some(store) = self.store.as_ref() else {
            self.trash_items.clear();
            self.status = "Project store is not available".to_string();
            return Ok(());
        };
        store.prune_trash(timefmt::now())?;
        self.trash_items = store.trash_list()?;
        self.trash_selected = self
            .trash_selected
            .min(self.trash_items.len().saturating_sub(1));
        Ok(())
    }

    /// Days a trashed project stays restorable, for the screen's hints.
    pub fn trash_retention_days(&self) -> i64 {
        self.store
            .as_ref()
            .map_or(crate::core::config::TRASH_RETENTION_DAYS, |store| {
                store.trash_retention_days()
            })
    }

    fn restore_trashed(&mut self) -> Result<()> {
        let Some(item) = self.trash_items.get(self.trash_selected).cloned() else {
            self.status = "Trash is empty".to_string();
            return Ok(());
        };
        let Some(store) = self.store.clone() else {
            self.status = "Project store is not available".to_string();
            return Ok(());
        };
        self.status = match store.restore_from_trash(&item.entry) {
            Ok(project) => {
                self.refresh_projects()?;
                format!("Restored project {} ({})", project.name, project.id)
            }
            Err(err) => format!("Restore failed: {err}"),
        };
        self.reload_trash()
    }

    fn open_purge_trashed_dialog(&mut self) {
        let Some(item) = self.trash_items.get(self.trash_selected) else {
            self.status = "Trash is empty".to_string();
            return;
        };
        self.modal = Some(ModalState::new(Modal::PurgeTrashedConfirm {
            entry: item.entry.clone(),
            name: item.name.clone(),
        }));
    }

    fn open_empty_trash_dialog(&mut self) {
        if self.trash_items.is_empty() {
            self.status = "Trash is empty".to_string();
            return;
        }
        self.modal = Some(ModalState::new(Modal::EmptyTrashConfirm {
            count: self.trash_items.len(),
        }));
    }

    /// Log-view pager keys: scroll around the cached tail, `q`/`Esc` back to
    /// the sessions list. `End` re-enables follow mode.
    fn handle_log_key(&mut self, key: KeyEvent) -> Result<()> {
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => {
                self.screen = self
                    .log_view
                    .as_ref()
                    .map_or(Screen::Sessions, |log| log.return_screen);
                self.log_view = None;
                if self.screen == Screen::Sessions {
                    self.refresh_active_sessions()?;
                }
            }
            KeyCode::Up => self.scroll_log(-1),
            KeyCode::Down => self.scroll_log(1),
            KeyCode::PageUp => self.scroll_log(-10),
            KeyCode::PageDown => self.scroll_log(10),
            KeyCode::Home => {
                if let Some(log) = self.log_view.as_mut() {
                    log.scroll = 0;
                    log.follow = false;
                }
            }
            KeyCode::End => {
                if let Some(log) = self.log_view.as_mut() {
                    log.scroll = log.max_scroll;
                    log.follow = true;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn scroll_log(&mut self, delta: i32) {
        if let Some(log) = self.log_view.as_mut() {
            if delta < 0 {
                log.scroll = log.scroll.saturating_sub(delta.unsigned_abs() as u16);
                log.follow = false;
            } else {
                log.scroll = log.scroll.saturating_add(delta as u16).min(log.max_scroll);
                log.follow = log.scroll >= log.max_scroll;
            }
        }
    }

    /// Single entry point for user-level actions; see [`UiAction`].
    pub fn dispatch(&mut self, action: UiAction) -> Result<()> {
        match action {
            UiAction::Help => {
                if self.screen == Screen::Help {
                    self.screen = self.help_return;
                } else {
                    self.help_return = self.screen;
                    self.help_scroll = 0;
                    self.screen = Screen::Help;
                }
            }
            UiAction::Search => self.search.active = true,
            UiAction::OpenDetail => self.open_focused_detail()?,
            UiAction::NewTask => self.open_new_dialog(),
            UiAction::CopyTask => self.copy_current_task()?,
            UiAction::EditTask => self.open_edit_dialog(),
            UiAction::MoveTask => self.open_move_dialog(),
            UiAction::DeleteTask => self.open_delete_dialog(),
            // The board is human-managed and agent-executed: running a task
            // is the primary action and never asks for confirmation. `Run`
            // queues; `RunNow` (`F`) is the direct-launch debug path.
            UiAction::Run => self.run_current_task()?,
            UiAction::RunNow => self.run_current_task_now()?,
            UiAction::Revoke => self.revoke_current_task()?,
            UiAction::Stop => self.open_stop_confirm(),
            UiAction::AnswerQuestion => self.open_answer_dialog()?,
            UiAction::Recover => self.recover_current_task()?,
            UiAction::Approve => self.approve_current_task()?,
            UiAction::Enqueue => self.queue_current_task(true)?,
            UiAction::Dequeue => self.queue_current_task(false)?,
            UiAction::AddContext => self.open_add_message_dialog(),
            UiAction::Rerun => self.rerun_current_task()?,
            UiAction::Revert => self.open_revert_dialog(),
            UiAction::OpenArchive => self.open_archive()?,
            UiAction::OpenSessions => self.open_sessions()?,
            UiAction::CycleTheme => self.cycle_theme()?,
            UiAction::OpenSettings => self.open_settings_dialog(),
            UiAction::SaveReviewEdits => self.save_review_edits()?,
            UiAction::ArchiveAllDone => self.open_bulk_confirm(BulkAction::ArchiveAllDone),
            UiAction::MarkReviewDone => self.open_bulk_confirm(BulkAction::MarkReviewDone),
            UiAction::ViewLog => self.open_log_view(),
            UiAction::KillSession => self.open_kill_confirm(),
            UiAction::OpenSessionTask => self.open_session_task_detail()?,
            UiAction::Restore => self.open_restore_confirm(),
            UiAction::ToggleReject => self.toggle_reject_selected_message()?,
            UiAction::ViewPrompt => self.open_prompt_view()?,
            UiAction::ViewContext => self.open_context_view()?,
            UiAction::OpenProjects => self.open_projects_list(),
            UiAction::OpenProject => self.open_selected_project(),
            UiAction::OpenProjectFolder => self.open_selected_project_folder(),
            UiAction::OpenResultFolder => self.open_result_folder(),
            UiAction::OpenDiffFileFolder => self.open_diff_file_folder(),
            UiAction::NewProject => self.open_new_project_dialog(),
            UiAction::OpenGlobalSettings => self.open_global_settings_dialog(),
            UiAction::RenameProject => self.open_rename_project_dialog(),
            UiAction::SetProjectPath => self.open_set_path_dialog(),
            UiAction::DeleteProject => self.open_delete_project_dialog(),
            UiAction::OpenTrash => self.open_trash()?,
            UiAction::RestoreTrashed => self.restore_trashed()?,
            UiAction::PurgeTrashed => self.open_purge_trashed_dialog(),
            UiAction::EmptyTrash => self.open_empty_trash_dialog(),
            UiAction::CreateCwdProject => self.create_cwd_project()?,
            UiAction::RefreshLimits(provider) => self.refresh_provider_limits(provider),
            UiAction::CheckUpdates => self.check_updates_now(),
            UiAction::ApplyUpdate => self.apply_update_now()?,
            UiAction::ToggleDetailHeader => self.toggle_detail_header(),
            UiAction::ToggleDiffTab => self.toggle_diff_tab(),
            UiAction::SelectDiffFile(index) => self.select_diff_file(index),
            UiAction::FocusDiffPane(lines) => self.focus_diff_pane(lines),
        }
        Ok(())
    }

    /// Global Settings "Check now": a deliberate user action, so one blocking
    /// check is acceptable here (unlike the startup path). The dialog's
    /// Updates row reads `update::cached()` on the next frame.
    fn check_updates_now(&mut self) {
        match update::check_latest(true) {
            Ok(status) => {
                if let Some(modal) = self.modal.as_mut() {
                    modal.update_check_error = None;
                }
                self.status = if update::is_update_available(&status) {
                    format!("Checked: kanban4ai {} available", status.latest_version)
                } else {
                    format!(
                        "Checked: kanban4ai {} is up to date",
                        update::installed_version()
                    )
                };
            }
            Err(err) => {
                let reason = match err {
                    update::UpdateError::Network(reason) | update::UpdateError::Parse(reason) => {
                        reason
                    }
                };
                if let Some(modal) = self.modal.as_mut() {
                    modal.update_check_error = Some(reason.clone());
                }
                self.status = format!("Update check failed: {reason}");
            }
        }
    }

    /// Global Settings "Update now": the same apply path the CLI's
    /// `kanban update` uses. The button only renders on unmanaged installs,
    /// so a package-managed refusal here is a stale-dialog race, not a
    /// routing bug — its guidance text is still the right answer.
    fn apply_update_now(&mut self) -> Result<()> {
        let Some(status) = update::cached().filter(|status| update::is_update_available(status))
        else {
            self.status = "No update to install - use Check now first".to_string();
            return Ok(());
        };
        match update::apply_update(&status) {
            Ok(applied) => {
                self.status = format!(
                    "kanban4ai {} installed - restart kanban4ai to load it",
                    applied.version
                );
            }
            Err(err) => self.status = err.to_string(),
        }
        Ok(())
    }

    /// Limits-row click: refresh one provider through its own CLI on a
    /// background thread; the row picks the merged snapshot up on the next
    /// tick (see `core::limits::refresh_provider_async`).
    fn refresh_provider_limits(&mut self, provider: &'static str) {
        if crate::core::limits::refresh_provider_async(provider) {
            if self.status_before_limits.is_none() {
                self.status_before_limits = Some(self.status.clone());
            }
            self.limits_refresh_provider = Some(provider);
            self.limits_status_deadline = None;
            self.status = refreshing_limits_status(provider);
        } else {
            self.status = already_refreshing_limits_status(provider);
        }
    }

    pub fn handle_mouse(&mut self, mouse: MouseEvent) -> Result<()> {
        self.mouse_position = Some((mouse.column, mouse.row));
        if self.screen == Screen::Detail
            && self.modal.is_none()
            && mouse.kind == MouseEventKind::Down(MouseButton::Left)
            && !mouse.modifiers.contains(KeyModifiers::SHIFT)
            && let Some((_, url)) = self
                .thread_links
                .iter()
                .find(|(area, _)| contains(*area, mouse.column, mouse.row))
        {
            self.status = match super::markdown::open_url(url) {
                Ok(()) => format!("Opened {url}"),
                Err(error) => format!("Could not open link: {error}"),
            };
            return Ok(());
        }
        if self.handle_text_input_mouse(mouse)? {
            return Ok(());
        }
        if self.handle_text_selection(mouse) {
            return Ok(());
        }
        if self.modal.is_some() {
            match mouse.kind {
                MouseEventKind::Moved => self.update_hover(mouse.column, mouse.row),
                MouseEventKind::Down(MouseButton::Left) => {
                    self.update_hover(mouse.column, mouse.row);
                    self.handle_modal_click(mouse.column, mouse.row)?;
                }
                _ => {}
            }
            // A modal owns all mouse input; board cards and drag targets must
            // never receive a click-through event.
            return Ok(());
        }
        if self.screen == Screen::Help {
            self.hovered = None;
            return Ok(());
        }
        match mouse.kind {
            MouseEventKind::Moved => self.update_hover(mouse.column, mouse.row),
            MouseEventKind::Down(MouseButton::Left) => {
                self.update_hover(mouse.column, mouse.row);
                self.mouse_down(mouse.column, mouse.row)?;
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                self.update_hover(mouse.column, mouse.row);
                self.update_drag_target(mouse.column, mouse.row)
            }
            MouseEventKind::Up(MouseButton::Left) => {
                self.update_hover(mouse.column, mouse.row);
                self.finish_drag(mouse.column, mouse.row)?;
            }
            MouseEventKind::ScrollUp => self.scroll_at(mouse.column, mouse.row, -1),
            MouseEventKind::ScrollDown => self.scroll_at(mouse.column, mouse.row, 1),
            _ => {}
        }
        Ok(())
    }

    /// Mouse editing inside a text field: a press places the caret where it
    /// lands, a drag selects (copied on release, like any screen selection),
    /// and the wheel scrolls the field's own viewport. Shift keeps the plain
    /// screen-text selection. Returns `true` when the event was consumed.
    fn handle_text_input_mouse(&mut self, mouse: MouseEvent) -> Result<bool> {
        let (x, y) = (mouse.column, mouse.row);
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left)
                if !mouse.modifiers.contains(KeyModifiers::SHIFT) =>
            {
                let Some((input, area)) = self.text_input_at(x, y) else {
                    return Ok(false);
                };
                self.update_hover(x, y);
                match input {
                    TextInput::Modal(_) => self.handle_modal_click(x, y)?,
                    TextInput::ReviewEdits => self.set_detail_focus(DetailFocus::Edits),
                    // The answer row is an option too: selecting the custom
                    // answer and focusing the panel is the click's meaning,
                    // the caret placement below only adds to it.
                    TextInput::DetailAnswer => self.click_at(x, y)?,
                }
                let Some(textarea) = self.text_input_mut(input) else {
                    return Ok(true);
                };
                textarea.cancel_selection();
                place_input_caret(input, textarea, area, x, y);
                self.text_input_drag = Some(TextInputDrag {
                    input,
                    area,
                    dragged: false,
                });
                Ok(true)
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let Some(drag) = self.text_input_drag.as_mut() else {
                    return Ok(false);
                };
                let first_move = !drag.dragged;
                drag.dragged = true;
                let TextInputDrag { input, area, .. } = *drag;
                if let Some(textarea) = self.text_input_mut(input) {
                    if first_move {
                        textarea.start_selection();
                    }
                    place_input_caret(input, textarea, area, x, y);
                }
                Ok(true)
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let Some(drag) = self.text_input_drag.take() else {
                    return Ok(false);
                };
                let selected = self
                    .text_input_mut(drag.input)
                    .and_then(|textarea| textarea_selected_text(textarea));
                if let Some(text) = selected {
                    self.pending_copy = Some(text);
                }
                Ok(true)
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let Some((input, area)) = self.text_input_at(x, y) else {
                    return Ok(false);
                };
                // The answer preview is one row with nothing to scroll; the
                // wheel over it scrolls the variant list instead (see
                // `scroll_at`).
                if input == TextInput::DetailAnswer {
                    return Ok(false);
                }
                let rows = if mouse.kind == MouseEventKind::ScrollUp {
                    -1
                } else {
                    1
                };
                if let Some(textarea) = self.text_input_mut(input) {
                    sync_textarea_viewport(textarea, area);
                    textarea.scroll((rows, 0));
                }
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// The editable text field under a point and the area it was drawn in.
    fn text_input_at(&mut self, x: u16, y: u16) -> Option<(TextInput, Rect)> {
        let hitbox = self
            .hitboxes
            .iter()
            .find(|hitbox| contains(hitbox.area, x, y))
            .copied()?;
        let input = match hitbox.action {
            HitAction::ModalField(field) => TextInput::Modal(field),
            HitAction::DetailEdits if self.modal.is_none() && self.screen == Screen::Detail => {
                TextInput::ReviewEdits
            }
            HitAction::DetailAnswerInput
                if self.modal.is_none() && self.screen == Screen::Detail =>
            {
                TextInput::DetailAnswer
            }
            _ => return None,
        };
        self.text_input_mut(input)?;
        Some((input, hitbox.area))
    }

    fn text_input_mut(&mut self, input: TextInput) -> Option<&mut TextArea<'static>> {
        match input {
            TextInput::Modal(field) => self.modal.as_mut()?.text_field_mut(field),
            TextInput::ReviewEdits => self
                .detail
                .as_mut()
                .filter(|detail| detail.edits_editable())
                .map(|detail| &mut detail.review_edits),
            TextInput::DetailAnswer => self
                .detail
                .as_mut()
                .filter(|detail| !detail.open_questions().is_empty())
                .map(|detail| &mut detail.answer_input),
        }
    }

    fn handle_text_selection(&mut self, mouse: MouseEvent) -> bool {
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left)
                if self.can_start_text_selection(
                    mouse.column,
                    mouse.row,
                    mouse.modifiers.contains(KeyModifiers::SHIFT),
                ) =>
            {
                self.text_selection = Some(TextSelection {
                    anchor: (mouse.column, mouse.row),
                    head: (mouse.column, mouse.row),
                    bounds: self.rendered_screen.pane_at(mouse.column, mouse.row),
                    dragged: false,
                });
                // Shift explicitly chooses text selection over an otherwise
                // interactive region such as a card or button.
                mouse.modifiers.contains(KeyModifiers::SHIFT)
            }
            MouseEventKind::Drag(MouseButton::Left) if self.text_selection.is_some() => {
                // Text selection owns a sweep that stays inside the card it
                // started on; the moment the pointer reaches another card or
                // column the gesture is a card drag instead.
                let left_source_card = !mouse.modifiers.contains(KeyModifiers::SHIFT)
                    && self.dragging.as_ref().is_some_and(|dragging| {
                        match self.card_at(mouse.column, mouse.row) {
                            Some((column, card)) => {
                                column != dragging.from_column || card != dragging.card
                            }
                            None => self
                                .column_at(mouse.column, mouse.row)
                                .is_some_and(|column| column != dragging.from_column),
                        }
                    });
                if left_source_card {
                    self.text_selection = None;
                    return false;
                }
                if let Some(selection) = self.text_selection.as_mut() {
                    selection.head = self.rendered_screen.clamp(mouse.column, mouse.row);
                    selection.dragged = selection.head != selection.anchor;
                }
                true
            }
            MouseEventKind::Up(MouseButton::Left) if self.text_selection.is_some() => {
                let selection = self.text_selection.take().expect("selection checked above");
                if selection.dragged {
                    self.dragging = None;
                    let text = self.rendered_screen.selected_text(selection);
                    if !text.is_empty() {
                        self.pending_copy = Some(text);
                    }
                    true
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    fn can_start_text_selection(&self, x: u16, y: u16, shift: bool) -> bool {
        if !self.rendered_screen.contains(x, y) {
            return false;
        }
        match self.hit_at(x, y) {
            Some(HitAction::FocusCard { .. }) => true,
            Some(
                HitAction::OpenAnswer { .. }
                | HitAction::Action(_)
                | HitAction::SyncConflict(_)
                | HitAction::SyncConflictSelect(_)
                | HitAction::ModalField(_)
                | HitAction::ModalTab(_)
                | HitAction::ModalOption { .. }
                | HitAction::ModalButton(_)
                | HitAction::DetailAnswerOption { .. }
                | HitAction::DetailAnswerInput
                | HitAction::DetailPrevQuestion
                | HitAction::DetailNextQuestion
                | HitAction::DetailEdits,
            ) => shift,
            Some(
                HitAction::ColumnFocus(_)
                | HitAction::DetailThread
                | HitAction::FocusProject { .. }
                | HitAction::FocusTrash { .. },
            )
            | None => true,
        }
    }

    pub(crate) fn capture_and_highlight(&mut self, buffer: &mut Buffer) {
        let text_regions = std::mem::take(&mut self.text_regions);
        self.rendered_screen.capture(buffer, text_regions);
        let Some(selection) = self.text_selection.filter(|selection| selection.dragged) else {
            return;
        };
        for (x, y) in self.rendered_screen.positions(selection) {
            if let Some(cell) = buffer.cell_mut((x, y)) {
                cell.set_style(cell.style().add_modifier(Modifier::REVERSED));
            }
        }
    }

    pub(crate) fn take_pending_copy(&mut self) -> Option<String> {
        self.pending_copy.take()
    }

    pub(crate) fn finish_copy(&mut self, result: Result<()>) {
        match result {
            Ok(()) => {
                if self.copy_notice_deadline.is_none() || self.status != COPY_NOTICE {
                    self.status_before_copy = Some(std::mem::take(&mut self.status));
                }
                self.status = COPY_NOTICE.to_string();
                self.copy_notice_deadline = Some(Instant::now() + COPY_NOTICE_WINDOW);
            }
            Err(err) => {
                self.status = format!("Could not copy selected text: {err}");
                self.copy_notice_deadline = None;
                self.status_before_copy = None;
            }
        }
    }

    pub fn is_hovered(&self, action: HitAction) -> bool {
        self.hovered == Some(action)
    }

    fn update_hover(&mut self, x: u16, y: u16) {
        let hit = self.hit_at(x, y);
        self.hover_select_card(hit);
        self.hovered = hit;
    }

    /// Hovering a card *is* selecting it: the mouse and the keyboard drive one
    /// selection, so `Enter` and every card hotkey act on the card the pointer
    /// rests on, and the next keyboard navigation moves that selection away
    /// for good — the card under a stationary pointer is not painted as
    /// selected again until the pointer moves (see `render_cards`). Skipped
    /// mid-drag, so a card in flight keeps the selection it was lifted with,
    /// and while a modal owns the screen, where the pointer crossing the
    /// dimmed board must not steer the dialog's target.
    fn hover_select_card(&mut self, hit: Option<HitAction>) {
        if self.dragging.is_some() || self.modal.is_some() || self.screen != Screen::Board {
            return;
        }
        let (column, card) = match hit {
            Some(HitAction::FocusCard { column, card })
            | Some(HitAction::OpenAnswer { column, card }) => (column, card),
            _ => return,
        };
        // Hitboxes describe the last rendered frame; a reload may have
        // removed the card the pointer still covers.
        if (self.focused_column == column && self.focused_card == card)
            || self.visible_tasks_for_column(column).get(card).is_none()
        {
            return;
        }
        self.focused_column = column;
        self.focused_card = card;
        self.ensure_focused_visible();
    }

    fn mouse_down(&mut self, x: u16, y: u16) -> Result<()> {
        if let Some(HitAction::FocusCard { column, card }) = self.hit_at(x, y)
            && let Some(task_id) = self
                .visible_tasks_for_column(column)
                .get(card)
                .map(|task| task.id.clone())
        {
            self.screen = Screen::Board;
            self.focused_column = column;
            self.focused_card = card;
            self.ensure_focused_visible();
            let origin = self
                .hitbox_area(HitAction::FocusCard { column, card })
                .unwrap_or(Rect {
                    x,
                    y,
                    width: 1,
                    height: 1,
                });
            self.dragging = Some(DragState {
                task_id,
                from_column: column,
                card,
                target_column: Some(column),
                target_card: None,
                moved: false,
                pointer: (x, y),
                origin,
                grab: (x.saturating_sub(origin.x), y.saturating_sub(origin.y)),
            });
            return Ok(());
        }
        self.click_at(x, y)
    }

    fn update_drag_target(&mut self, x: u16, y: u16) {
        let target = self.column_at(x, y);
        let card = self.card_at(x, y);
        if let Some(dragging) = self.dragging.as_mut() {
            dragging.pointer = (x, y);
            dragging.target_column = target;
            dragging.target_card = card
                .filter(|(column, card)| *column != dragging.from_column || *card != dragging.card);
            if target.is_some_and(|target| target != dragging.from_column)
                || dragging.target_card.is_some()
            {
                dragging.moved = true;
            }
        }
    }

    fn finish_drag(&mut self, x: u16, y: u16) -> Result<()> {
        let Some(dragging) = self.dragging.take() else {
            return Ok(());
        };
        // Released over another card: the drop links the two tasks rather than
        // moving one, so a chain can be built without opening a dialog.
        if let Some((column, card)) = self
            .card_at(x, y)
            .filter(|(column, card)| *column != dragging.from_column || *card != dragging.card)
        {
            let target_id = self
                .visible_tasks_for_column(column)
                .get(card)
                .map(|task| task.id.clone());
            if let Some(target_id) = target_id {
                self.chain_dropped_task(&dragging.task_id, &target_id)?;
            }
            return Ok(());
        }
        let target = self.column_at(x, y);
        if dragging.moved
            && let Some(target) = target.filter(|target| *target != dragging.from_column)
        {
            self.drop_task_into_column(&dragging.task_id, target)?;
        } else if !dragging.moved {
            self.open_focused_detail()?;
        }
        Ok(())
    }

    /// Dropping a card onto another card chains the dragged task to the one
    /// under the pointer: it waits for the drop target and auto-starts once
    /// that target reaches Review.
    fn chain_dropped_task(&mut self, source_id: &str, target_id: &str) -> Result<()> {
        if source_id == target_id {
            return Ok(());
        }
        let updated = self.ops.update_task(
            source_id,
            TaskPatch {
                chained_to: Some(Some(target_id.to_string())),
                ..Default::default()
            },
        )?;
        self.refresh_after_action()?;
        self.status = if updated.is_some() {
            format!("Chained {source_id} to run after {target_id}")
        } else {
            format!("Task {source_id} not found")
        };
        Ok(())
    }

    /// A card dropped on empty column space. Beyond the move, the drop carries
    /// the run action the column stands for: In Progress queues the task for
    /// the dispatcher, every other column parks it — the agent working it is
    /// stopped — and Review additionally starts everything chained to it.
    fn drop_task_into_column(&mut self, task_id: &str, target: usize) -> Result<()> {
        let Some(target_status) = self
            .board
            .columns
            .get(target)
            .map(|column| column.id.clone())
        else {
            return Ok(());
        };
        let queues = target_status == TaskStatus::InProgress.as_str();
        let starts_chain = target_status == TaskStatus::Review.as_str();
        if self.launch_busy(task_id) {
            return Ok(());
        }
        let task_id = task_id.to_string();
        self.status = drop_status(&task_id, &target_status, queues, false, 0);
        self.show_moved(std::slice::from_ref(&task_id), &target_status);
        self.focused_column = target;
        self.focused_card = 0;
        self.clamp_focus();
        self.spawn_board_write(vec![task_id.clone()], move |ops| {
            let stopped = if queues {
                false
            } else {
                stop_task_if_running(ops, &task_id)?
            };
            ops.move_task(&task_id, &target_status, false)?;
            // The move itself succeeded; a queue or chain-start that fails
            // after it is reported in the status bar, not as an error.
            let mut warning = None;
            let mut queued = queues;
            if queues && let Err(err) = ops.queue_run(&task_id) {
                warning = Some(err.to_string());
                queued = false;
            }
            let mut chained = 0;
            if starts_chain {
                match ops.start_chained_tasks(&task_id) {
                    Ok(started) => chained = started.len(),
                    Err(err) => warning = Some(err.to_string()),
                }
            }
            let status = drop_status(&task_id, &target_status, queued, stopped, chained);
            Ok(Some(match warning {
                Some(warning) => format!("{status} · {warning}"),
                None => status,
            }))
        });
        Ok(())
    }

    /// Contextual status-bar text shown while a card is being dragged, naming
    /// the task and (once the cursor is over a different column) where a
    /// release would drop it. `None` when no drag is in flight.
    pub fn drag_hint(&self) -> Option<String> {
        let dragging = self.dragging.as_ref()?;
        if let Some(target) = dragging
            .target_card
            .and_then(|(column, card)| self.visible_tasks_for_column(column).get(card).copied())
        {
            return Some(format!(
                "Moving {} → {} · release to chain {} after {}",
                dragging.task_id, target.id, dragging.task_id, target.id
            ));
        }
        match self
            .drop_target_column()
            .and_then(|target| self.board.columns.get(target))
        {
            Some(column) => Some(format!(
                "Moving {} → {} · release to {}",
                dragging.task_id,
                column.name,
                drop_verb(&column.id)
            )),
            None => Some(format!(
                "Moving {} · drop on a column to move it, on a card to chain it",
                dragging.task_id
            )),
        }
    }

    /// Column under the pointer during a drag — including the card's own
    /// column, so the board always shows where a release would land.
    pub fn drag_hover_column(&self) -> Option<usize> {
        self.dragging.as_ref()?.target_column
    }

    /// The task riding the cursor, looked up across the whole board so the
    /// flying copy survives a column the drag has already left.
    pub fn dragged_task(&self) -> Option<&Task> {
        let dragging = self.dragging.as_ref()?;
        self.board
            .columns
            .iter()
            .flat_map(|column| column.tasks.iter())
            .find(|task| task.id == dragging.task_id)
    }

    /// Column a release would drop the dragged card into — only when it differs
    /// from the source column, so the drop-target highlight never fires while
    /// hovering the card's own column.
    pub fn drop_target_column(&self) -> Option<usize> {
        let dragging = self.dragging.as_ref()?;
        dragging
            .target_column
            .filter(|target| *target != dragging.from_column)
    }

    /// True for the specific card currently held in a drag, so the renderer can
    /// mark the source as lifted.
    pub fn is_dragging_card(&self, column: usize, card: usize) -> bool {
        self.dragging
            .as_ref()
            .is_some_and(|dragging| dragging.from_column == column && dragging.card == card)
    }

    fn column_at(&self, x: u16, y: u16) -> Option<usize> {
        match self.hit_at(x, y) {
            Some(HitAction::FocusCard { column, .. })
            | Some(HitAction::OpenAnswer { column, .. })
            | Some(HitAction::ColumnFocus(column)) => Some(column),
            Some(
                HitAction::Action(_)
                | HitAction::SyncConflict(_)
                | HitAction::SyncConflictSelect(_)
                | HitAction::ModalField(_)
                | HitAction::ModalOption { .. }
                | HitAction::ModalButton(_)
                | HitAction::ModalTab(_)
                | HitAction::DetailAnswerOption { .. }
                | HitAction::DetailAnswerInput
                | HitAction::DetailPrevQuestion
                | HitAction::DetailNextQuestion
                | HitAction::DetailEdits
                | HitAction::DetailThread
                | HitAction::FocusProject { .. }
                | HitAction::FocusTrash { .. },
            )
            | None => None,
        }
    }

    /// The card under a point, whether the pointer is on the card body or on
    /// its question-preview line.
    fn card_at(&self, x: u16, y: u16) -> Option<(usize, usize)> {
        match self.hit_at(x, y) {
            Some(HitAction::FocusCard { column, card })
            | Some(HitAction::OpenAnswer { column, card }) => Some((column, card)),
            _ => None,
        }
    }

    /// Where the last frame drew a given region, used to lift a card at the
    /// exact size and position it had on screen.
    fn hitbox_area(&self, action: HitAction) -> Option<Rect> {
        self.hitboxes
            .iter()
            .find(|hitbox| hitbox.action == action)
            .map(|hitbox| hitbox.area)
    }

    fn hit_at(&self, x: u16, y: u16) -> Option<HitAction> {
        self.hitboxes
            .iter()
            .find(|hitbox| contains(hitbox.area, x, y))
            .map(|hitbox| hitbox.action)
    }

    fn click_at(&mut self, x: u16, y: u16) -> Result<()> {
        match self.hit_at(x, y) {
            Some(HitAction::FocusCard { column, card }) => self.click_card(column, card),
            Some(HitAction::OpenAnswer { column, card }) => {
                self.screen = Screen::Board;
                self.focused_column = column;
                self.focused_card = card;
                self.ensure_focused_visible();
                self.open_focused_detail()?;
                self.set_detail_focus(DetailFocus::Answer);
                Ok(())
            }
            Some(HitAction::Action(action)) => self.dispatch(action),
            Some(HitAction::SyncConflictSelect(delta)) => {
                self.sync_board.selected = self.sync_board.selected.saturating_add_signed(delta);
                Ok(())
            }
            Some(HitAction::SyncConflict(index)) => {
                let conflict = self.sync_board.conflicts.get(index).cloned();
                if let (Some(conflict), Some(store)) = (conflict, &self.store) {
                    if !crate::core::sync::enabled(store.root()) {
                        self.status = "Sync выключен".into();
                        return Ok(());
                    }
                    match crate::core::sync::Journal::open(store.root())
                        .and_then(|journal| journal.take_other_version(&conflict))
                    {
                        Ok(()) => {
                            self.sync_board.conflicts.remove(index);
                            self.sync_board.tasks.remove(index);
                            self.refresh_after_action()?;
                            self.status =
                                "Взята другая версия; изменение будет синхронизировано".into();
                        }
                        Err(error) => self.status = error.to_string(),
                    }
                }
                Ok(())
            }
            Some(HitAction::DetailAnswerOption { index }) => {
                if let Some(detail) = self.detail.as_mut() {
                    detail.variant_selected = index;
                }
                self.set_detail_focus(DetailFocus::Answer);
                Ok(())
            }
            // The custom-answer row: picking it is the click, caret steering
            // happens in `handle_text_input_mouse` on top of this.
            Some(HitAction::DetailAnswerInput) => {
                if let Some(detail) = self.detail.as_mut() {
                    detail.variant_selected = 0;
                }
                self.set_detail_focus(DetailFocus::Answer);
                Ok(())
            }
            Some(HitAction::DetailPrevQuestion) => {
                self.switch_detail_question(-1);
                Ok(())
            }
            Some(HitAction::DetailNextQuestion) => {
                self.switch_detail_question(1);
                Ok(())
            }
            // Column areas only steer wheel targeting for now; clicking the
            // empty part of a column focuses it without opening any action.
            Some(HitAction::ColumnFocus(column)) => {
                self.focused_column = column;
                self.focused_card = 0;
                self.clamp_focus();
                Ok(())
            }
            Some(HitAction::DetailThread) => {
                self.set_detail_focus(DetailFocus::Thread);
                Ok(())
            }
            Some(HitAction::DetailEdits) => {
                self.set_detail_focus(DetailFocus::Edits);
                Ok(())
            }
            Some(
                HitAction::ModalField(_)
                | HitAction::ModalOption { .. }
                | HitAction::ModalButton(_)
                | HitAction::ModalTab(_),
            ) => Ok(()),
            Some(HitAction::FocusProject { index }) => {
                self.project_selected = index;
                self.dispatch(UiAction::OpenProject)
            }
            Some(HitAction::FocusTrash { index }) => {
                self.trash_selected = index;
                Ok(())
            }
            None => Ok(()),
        }
    }

    fn handle_modal_click(&mut self, x: u16, y: u16) -> Result<()> {
        match self.hit_at(x, y) {
            Some(HitAction::ModalField(field)) => {
                if let Some(modal) = self.modal.as_mut() {
                    modal.focus_field(field);
                    // A click picks the block and steps inside it at once.
                    modal.enter_block();
                    if let Some(slot) = ModalState::launcher_slot(field) {
                        modal.open_agent_settings(slot);
                    } else if field == DialogField::TaskOptions {
                        modal.open_options();
                    } else if field == DialogField::Links {
                        modal.clear_links();
                    }
                }
            }
            Some(HitAction::ModalTab(tab)) => {
                if let Some(mut modal) = self.modal.take() {
                    modal.set_settings_tab(tab);
                    self.service_sync_tab(&mut modal);
                    self.modal = Some(modal);
                }
            }
            Some(HitAction::ModalOption {
                field: DialogField::SyncPanel,
                index,
            }) => {
                if let Some(mut modal) = self.modal.take() {
                    modal.focus_field(DialogField::SyncPanel);
                    modal.enter_block();
                    modal.sync.selected = index;
                    modal
                        .sync
                        .input(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
                    self.service_sync_tab(&mut modal);
                    self.modal = Some(modal);
                }
            }
            Some(HitAction::ModalOption { field, index }) => {
                let mut changed = false;
                if let Some(modal) = self.modal.as_mut() {
                    let previous = selector_index(modal, field);
                    modal.focus_field(field);
                    modal.enter_block();
                    modal.select_option(field, index);
                    // The leading Decisions row has no record to inspect;
                    // clicking it is how a mouse creates one.
                    if field == DialogField::DecisionList && index == 0 {
                        modal.open_decision_new();
                    }
                    changed = selector_index(modal, field) != previous;
                }
                if changed
                    && let Some(slot) = ModalState::agent_slot(field)
                    && let Some(mut modal) = self.modal.take()
                {
                    if matches!(
                        field,
                        DialogField::Backend
                            | DialogField::DesignerBackend
                            | DialogField::PromptmaxBackend
                            | DialogField::ReviewerBackend
                            | DialogField::ArbiterBackend
                    ) {
                        self.refresh_backend_options_for(&mut modal, slot);
                    } else if matches!(
                        field,
                        DialogField::Model
                            | DialogField::DesignerModel
                            | DialogField::PromptmaxModel
                            | DialogField::ReviewerModel
                            | DialogField::ArbiterModel
                    ) && let Some(config) = self.modal_config(&modal)
                    {
                        self.refresh_effort_options_for_slot(&mut modal, &config, slot);
                    }
                    self.modal = Some(modal);
                }
            }
            Some(HitAction::ModalButton(button)) => self.activate_modal_button(button)?,
            // Only the dialog's own buttons dispatch inside a modal; other
            // Action regions (status-bar hints under the dimmed backdrop)
            // stay inert, exactly as before.
            Some(HitAction::Action(action))
                if matches!(action, UiAction::CheckUpdates | UiAction::ApplyUpdate) =>
            {
                self.dispatch(action)?
            }
            _ => {}
        }
        Ok(())
    }

    fn click_card(&mut self, column: usize, card: usize) -> Result<()> {
        self.screen = Screen::Board;
        self.focused_column = column;
        self.focused_card = card;
        self.ensure_focused_visible();
        self.open_focused_detail()
    }

    fn scroll_at(&mut self, x: u16, y: u16, delta: isize) {
        if self.screen != Screen::Board {
            if self.screen == Screen::Detail {
                match self.hit_at(x, y) {
                    Some(HitAction::DetailThread) => {
                        self.scroll_detail(delta);
                        return;
                    }
                    // Each Diff pane wheels on its own: the list steps the
                    // selected file, the right pane scrolls its lines.
                    Some(HitAction::Action(
                        UiAction::SelectDiffFile(_) | UiAction::FocusDiffPane(false),
                    )) => {
                        self.move_diff_selection(delta);
                        return;
                    }
                    Some(HitAction::Action(UiAction::FocusDiffPane(true))) => {
                        self.scroll_diff_lines(delta);
                        return;
                    }
                    // The answer panel's scrollable window is its variant
                    // list: the wheel steps the selection, exactly like the
                    // panel's ↑/↓ keys, and the visible options follow.
                    Some(HitAction::DetailAnswerInput)
                    | Some(HitAction::DetailAnswerOption { .. }) => {
                        self.move_detail_variant(delta);
                        return;
                    }
                    _ => {}
                }
            }
            if delta < 0 {
                self.page_up();
            } else {
                self.page_down();
            }
            return;
        }
        let column = match self.hit_at(x, y) {
            Some(
                HitAction::FocusCard { column, .. }
                | HitAction::OpenAnswer { column, .. }
                | HitAction::ColumnFocus(column),
            ) => column,
            Some(
                HitAction::Action(_)
                | HitAction::SyncConflict(_)
                | HitAction::SyncConflictSelect(_)
                | HitAction::ModalField(_)
                | HitAction::ModalOption { .. }
                | HitAction::ModalButton(_)
                | HitAction::ModalTab(_)
                | HitAction::DetailAnswerOption { .. }
                | HitAction::DetailAnswerInput
                | HitAction::DetailPrevQuestion
                | HitAction::DetailNextQuestion
                | HitAction::DetailEdits
                | HitAction::DetailThread
                | HitAction::FocusProject { .. }
                | HitAction::FocusTrash { .. },
            )
            | None => self.focused_column,
        };
        self.scroll_column(column, delta);
    }

    fn toggle_detail_header(&mut self) {
        let expanded = !self.settings.detail_header_expanded;
        self.settings.detail_header_expanded = expanded;
        self.status = if expanded {
            "Task header expanded (z collapses)"
        } else {
            "Task header collapsed (z expands)"
        }
        .to_string();
        if let Err(err) = self.save_board_tui_bool("detail_header_expanded", expanded) {
            self.status = format!("Could not save the header state: {err}");
        }
    }

    fn diff_tab_open(&self) -> bool {
        self.screen == Screen::Detail
            && self
                .detail
                .as_ref()
                .is_some_and(|detail| detail.diff.open && detail.focus == DetailFocus::Thread)
    }

    fn selected_review_file(&self) -> Option<(&str, &FileDiff)> {
        let detail = self.detail.as_ref().filter(|detail| detail.diff.loaded)?;
        Some((&detail.task_id, detail.diff.selected_file()?))
    }

    fn toggle_diff_file_viewed(&mut self) {
        let Some((task_id, file)) = self.selected_review_file() else {
            self.status = "No diff file selected".into();
            return;
        };
        let Some(fingerprint) = file.viewable_fingerprint() else {
            self.status = if file.truncated {
                "Viewed mark unavailable for a truncated patch".into()
            } else {
                "Viewed mark unavailable for this file".into()
            };
            return;
        };
        let mark = FileViewed {
            generation: self.detail.as_ref().unwrap().diff.generation,
            task_id: task_id.into(),
            path: file.path.clone(),
            fingerprint: fingerprint.to_owned(),
        };
        if self.launch_wake.is_none() {
            let status = mark.save(&self.ops);
            self.diff_cache = Default::default();
            self.status = self
                .refresh_after_action()
                .err()
                .map_or(status, |err| err.to_string());
        } else if self
            .tick_worker
            .as_ref()
            .is_some_and(|worker| worker.set_file_viewed(mark))
        {
            self.file_viewed_pending += 1;
            self.status = "Updating the viewed mark…".into();
        } else {
            self.status = "Cannot update the viewed mark: tick worker unavailable".into();
        }
    }

    pub(super) fn apply_file_viewed_result(
        &mut self,
        worker_id: u64,
        generation: u64,
        status: String,
    ) {
        if self
            .tick_worker
            .as_ref()
            .is_none_or(|worker| worker.id != worker_id)
        {
            return;
        }
        self.file_viewed_pending = self.file_viewed_pending.saturating_sub(1);
        if self.screen == Screen::Detail
            && let Some(detail) = self
                .detail
                .as_mut()
                .filter(|detail| detail.diff.generation == generation)
        {
            self.detail_diff_generation = self.detail_diff_generation.wrapping_add(1);
            detail.diff.generation = self.detail_diff_generation;
            detail.diff.loaded = false;
            self.status = status;
        }
        self.request_tick_refresh(false);
    }

    fn open_diff_file_comment(&mut self) {
        let Some((task_id, file)) = self.selected_review_file() else {
            self.status = "No diff file selected".into();
            return;
        };
        let mut modal = ModalState::new(Modal::ReviewFileComment {
            task_id: task_id.to_string(),
            path: file.path.clone(),
        });
        modal.capture_initial_values();
        self.modal = Some(modal);
    }

    fn toggle_diff_tab(&mut self) {
        let open = self.detail.as_ref().is_some_and(|detail| !detail.diff.open);
        self.set_diff_tab(open);
    }

    /// Alt+← shows the Thread tab, Alt+→ the Diff tab; either focuses it.
    fn set_diff_tab(&mut self, open: bool) {
        let Some(detail) = self.detail.as_mut() else {
            return;
        };
        if detail.diff.open == open && detail.focus == DetailFocus::Thread {
            return;
        }
        detail.diff.open = open;
        detail.diff.open_when_loaded = false;
        detail.diff.follow_selected = detail.diff.open;
        detail.focus = DetailFocus::Thread;
        self.status = if detail.diff.open {
            "Diff: ←/→ files│lines · ↑/↓ select/scroll · Ctrl+O folder · Alt+← thread"
        } else {
            "Thread"
        }
        .to_string();
    }

    fn select_diff_file(&mut self, index: usize) {
        let Some(detail) = self.detail.as_mut() else {
            return;
        };
        detail.focus = DetailFocus::Thread;
        let view = &mut detail.diff;
        view.lines_focused = false;
        if index < view.file_count() && index != view.selected {
            view.selected = index;
            view.scroll = 0;
        }
        view.follow_selected = true;
    }

    fn focus_diff_pane(&mut self, lines: bool) {
        let Some(detail) = self.detail.as_mut() else {
            return;
        };
        detail.focus = DetailFocus::Thread;
        detail.diff.lines_focused = lines;
        detail.diff.follow_selected = true;
    }

    fn move_diff_selection(&mut self, delta: isize) {
        let Some(detail) = self.detail.as_mut() else {
            return;
        };
        let view = &mut detail.diff;
        let count = view.file_count();
        if count == 0 {
            return;
        }
        let selected = view.selected.saturating_add_signed(delta).min(count - 1);
        if selected != view.selected {
            view.selected = selected;
            view.scroll = 0;
        }
        view.follow_selected = true;
    }

    fn scroll_diff_lines(&mut self, delta: isize) {
        if let Some(detail) = self.detail.as_mut() {
            let view = &mut detail.diff;
            view.scroll = view
                .scroll
                .saturating_add_signed(delta.clamp(-1000, 1000) as i16)
                .min(view.max_scroll);
        }
    }

    /// The open detail's task, for the tick worker to diff.
    fn diff_task(&self) -> Option<(u64, Task)> {
        (self.screen == Screen::Detail)
            .then(|| {
                let detail = self.detail.as_ref()?;
                Some((detail.diff.generation, detail.task.clone()?))
            })
            .flatten()
    }

    fn apply_detail_diff(&mut self, generation: u64, diff: Option<TaskDiff>) -> bool {
        let Some(detail) = self
            .detail
            .as_mut()
            .filter(|detail| self.screen == Screen::Detail && detail.diff.generation == generation)
        else {
            return false;
        };
        let on_thread = detail.focus == DetailFocus::Thread;
        let view = &mut detail.diff;
        view.loaded = true;
        if std::mem::take(&mut view.open_when_loaded)
            && on_thread
            && diff.as_ref().is_some_and(|diff| !diff.files.is_empty())
        {
            view.open = true;
            view.follow_selected = true;
        }
        if view.diff != diff {
            let old_path = view.selected_file().map(|file| file.path.as_str());
            let files = diff.as_ref().map_or(&[][..], |diff| diff.files.as_slice());
            let selected = old_path
                .and_then(|path| files.iter().position(|file| file.path == path))
                .unwrap_or_else(|| view.selected.min(files.len().saturating_sub(1)));
            if old_path != files.get(selected).map(|file| file.path.as_str()) {
                view.scroll = 0;
                view.follow_selected = true;
            }
            view.follow_selected |= selected != view.selected;
            view.selected = selected;
            view.diff = diff;
        }
        true
    }

    fn scroll_detail(&mut self, delta: isize) {
        let Some(detail) = self.detail.as_mut() else {
            return;
        };
        if detail.diff.open {
            if detail.diff.lines_focused {
                self.scroll_diff_lines(delta);
            } else {
                self.move_diff_selection(delta);
            }
            return;
        }
        detail.scroll = if delta < 0 {
            detail.scroll.saturating_sub(delta.unsigned_abs() as u16)
        } else {
            detail
                .scroll
                .saturating_add(delta as u16)
                .min(detail.max_scroll)
        };
    }

    /// Scroll a column's viewport by `delta` cards. When the focused column
    /// scrolls, focus is dragged along so the render-time clamp
    /// (`ensure_focused_visible`) doesn't immediately undo the scroll.
    fn scroll_column(&mut self, column: usize, delta: isize) {
        let len = self.visible_tasks_for_column(column).len();
        let capacity = self
            .visible_card_capacities
            .get(column)
            .copied()
            .unwrap_or(1)
            .max(1);
        let Some(offset) = self.column_offsets.get_mut(column) else {
            return;
        };
        *offset = if delta < 0 {
            offset.saturating_sub(delta.unsigned_abs())
        } else {
            offset
                .saturating_add(delta.unsigned_abs())
                .min(len.saturating_sub(capacity))
        };
        if column == self.focused_column && len > 0 {
            let top = *offset;
            let bottom = offset.saturating_add(capacity - 1);
            self.focused_card = self.focused_card.clamp(top, bottom).min(len - 1);
        }
    }

    pub fn note_fs_changed(&mut self) -> u64 {
        self.pending_fs_reload = true;
        self.fs_change_generation = self.fs_change_generation.wrapping_add(1);
        self.fs_change_generation
    }

    /// The latest change generation while a reload is still pending.
    pub fn pending_fs_change(&self) -> Option<u64> {
        self.pending_fs_reload.then_some(self.fs_change_generation)
    }

    pub fn reload_debounced_change(&mut self, generation: u64) -> Result<()> {
        if !self.pending_fs_reload || generation != self.fs_change_generation {
            return Ok(());
        }
        self.pending_fs_reload = false;
        if !self.request_tick_refresh(false) {
            self.reload_if_changed()?;
        }
        Ok(())
    }

    /// Coalesce refreshes while the single worker is busy. No board I/O here.
    /// The worker compares stamps, so only a global config change forces a reload.
    fn request_tick_refresh(&mut self, global_changed: bool) -> bool {
        let Some(worker) = self.tick_worker.as_ref() else {
            return false;
        };
        if !worker.finished() {
            self.tick_global_pending |= global_changed;
            if self.tick_in_flight {
                self.tick_pending = true;
                return true;
            }
            let request = TickRequest {
                generation: self.board_generation,
                main_stamps: self.board.stamps,
                global_changed: self.tick_global_pending,
                live: tick_worker::live_tasks(&self.board),
                diff_task: self.diff_task(),
                #[cfg(test)]
                before_read: None,
            };
            if worker.request(request) {
                self.tick_in_flight = true;
                self.tick_pending = false;
                self.tick_global_pending = false;
                return true;
            }
        }
        self.tick_worker = None;
        self.file_viewed_pending = 0;
        self.tick_in_flight = false;
        self.tick_pending = false;
        self.tick_global_pending = false;
        self.status = "Tick worker stopped; using synchronous refresh".into();
        false
    }

    pub fn apply_tick_result(&mut self, mut result: TickResult) -> Result<()> {
        // Identity also distinguishes leaving and reopening the same board.
        if result.path != self.ops.data_root()
            || self
                .tick_worker
                .as_ref()
                .is_none_or(|worker| worker.id != result.worker_id)
        {
            return Ok(());
        }
        self.tick_in_flight = false;
        self.session_progress = result.progress;
        self.task_tokens = result.tokens;
        if result.generation == self.board_generation {
            if let Some(board) = result.board.take() {
                let sessions_changed = board.stamps.sessions != self.board.stamps.sessions;
                let session_before = self.detail_session_state();
                self.board = board;
                self.archived_tasks = std::mem::take(&mut self.board.archived);
                self.overlay_pending_moves();
                self.clamp_archive_selection();
                self.finish_board_refresh(result.tasks_changed, sessions_changed, session_before)?;
                self.expire_session_states_at(timefmt::now());
            }
            if let Some((generation, diff)) = result.diff.take()
                && !self.apply_detail_diff(generation, diff)
                && self.screen == Screen::Detail
            {
                self.tick_pending = true;
            }
        } else {
            // A user action won the race; compare against its board next.
            self.tick_pending = true;
        }
        if let Some(error) = result.error {
            self.status = error;
        }
        if self.tick_pending {
            self.request_tick_refresh(false);
        }
        Ok(())
    }

    pub fn stop_after_input_error(&mut self, message: String) {
        self.status = message;
        self.should_quit = true;
    }

    /// Returns whether a reload actually replaced anything the screen shows.
    pub fn reload_if_changed(&mut self) -> Result<bool> {
        let mut timer = super::diag::PhaseTimer::new("board refresh");
        if !self.has_board {
            return self.refresh_projects_if_changed();
        }
        // Inherited settings follow the global config, so an edit there
        // (another board, the Projects screen) reloads this board too.
        let stamp = self.ops.config.global_stamp();
        let global_changed = self
            .global_config_stamp
            .replace(stamp)
            .is_some_and(|previous| previous != stamp);
        if global_changed && let Ok(effective) = load_settings(&self.ops) {
            self.settings.task_sort = effective.task_sort;
            self.settings.hide_kanban_messages = effective.hide_kanban_messages;
            self.settings.detail_tab_diff = effective.detail_tab_diff;
            let global = self.ops.config.load_global().0;
            self.settings.backend_order = global.backend_order();
            self.settings.hidden_backends = global.hidden_backends();
            self.token_costs = global.token_costs();
        }
        if self.request_tick_refresh(global_changed) {
            return Ok(false);
        }
        let stamps = self.ops.storage.board_stamps();
        timer.mark("stamps_config");
        if stamps == self.board.stamps && !global_changed {
            return Ok(false);
        }
        let tasks_changed = global_changed || stamps.tasks != self.board.stamps.tasks;
        let sessions_changed = stamps.sessions != self.board.stamps.sessions;
        let session_before = self.detail_session_state();
        if tasks_changed {
            self.reload_board()?;
        } else {
            // A heartbeat or a thread post: tasks are unchanged, so only the
            // session and thread derived parts of the board are refreshed.
            self.board.refresh_sidecars(&self.ops, stamps)?;
            self.board_generation = self.board_generation.wrapping_add(1);
        }
        timer.mark("snapshot");
        self.finish_board_refresh(tasks_changed, sessions_changed, session_before)
    }

    fn detail_session_state(&self) -> Option<SessionState> {
        self.detail
            .as_ref()
            .and_then(|detail| self.board.session_states.get(&detail.task_id).copied())
    }

    fn finish_board_refresh(
        &mut self,
        tasks_changed: bool,
        sessions_changed: bool,
        session_before: Option<SessionState>,
    ) -> Result<bool> {
        let mut timer = super::diag::PhaseTimer::new("apply board");
        if self.screen == Screen::Sessions && (tasks_changed || sessions_changed) {
            self.refresh_active_sessions()?;
        }
        // The open detail is re-read only when something it shows
        // changed: its task, its thread, or its session's state.
        let session_changed = self.detail_session_state() != session_before;
        let detail_stale = self.detail.as_mut().is_some_and(|detail| {
            if session_changed
                || ThreadManager::new(self.ops.data_root())
                    .map(|tm| tm.stamp(&detail.task_id))
                    .ok()
                    != Some(detail.thread_stamp)
            {
                return true;
            }
            if !tasks_changed {
                return false;
            }
            if let Some(previous) = detail.task.as_mut()
                && let Some(current) = self
                    .board
                    .columns
                    .iter()
                    .flat_map(|column| &column.tasks)
                    .find(|task| task.id == detail.task_id)
                && previous.viewed_files != current.viewed_files
                && detail.subagent_count
                    == self
                        .board
                        .subagents
                        .get(&detail.task_id)
                        .map_or(0, Vec::len)
            {
                let old_marks =
                    std::mem::replace(&mut previous.viewed_files, current.viewed_files.clone());
                if previous == current {
                    self.detail_diff_generation = self.detail_diff_generation.wrapping_add(1);
                    detail.diff.generation = self.detail_diff_generation;
                    detail.diff.loaded = false;
                    return false;
                }
                previous.viewed_files = old_marks;
            }
            true
        });
        if detail_stale && let Some(detail) = self.detail.as_ref() {
            let task_id = detail.task_id.clone();
            let focus = detail.focus;
            let scroll = detail.scroll;
            self.load_detail(&task_id)?;
            if let Some(detail) = self.detail.as_mut() {
                detail.scroll = scroll.min(detail.max_scroll);
                if detail.focus_available(focus) {
                    detail.focus = focus;
                }
            }
        }
        timer.mark("sessions_detail");
        self.clamp_focus();
        self.status = "Board updated from disk".to_string();
        Ok(true)
    }

    /// Advance timers, reloads and background work. Returns whether anything
    /// visible may have changed — the event loop draws a frame only then,
    /// so an idle board no longer renders once per tick.
    pub fn tick(&mut self) -> Result<bool> {
        let mut timer = super::diag::PhaseTimer::new("tick");
        super::diag::busy("tick: board reload");
        let mut changed = self.poll_launches();
        timer.mark("poll_launches");
        changed |= self.reload_if_changed()?;
        if self.launch_wake.is_none()
            && let Some((generation, task)) = self.diff_task()
        {
            // Embedded callers and tests run without an event loop.
            let diff = self.diff_cache.get(&self.ops, &task);
            self.apply_detail_diff(generation, diff);
            changed = true;
        }
        timer.mark("reload_if_changed");
        super::diag::busy("tick: sync board");
        if let Some(store) = &self.store {
            // The sync panel refreshes with board reloads and finished sync
            // workers, so a poll that only re-probes peers needs no frame.
            self.sync_board.poll(
                store.root(),
                self.ops.data_root(),
                self.settings.refresh_interval,
            );
        }
        timer.mark("sync_board");
        changed |= self.refresh_modal_after_catalog_warm();
        timer.mark("catalog");
        let now = Instant::now();
        changed |= self.expire_ctrl_c_prompt_at(now);
        changed |= self.expire_copy_notice_at(now);
        changed |= self.settle_limits_refresh();
        changed |= self.expire_limits_status_at(now);
        changed |= self.expire_transient_status_at(now);
        changed |= self.expire_session_states_at(timefmt::now());
        changed |= self.follow_hyprland_theme();
        if let Some(mut modal) = self.modal.take() {
            self.service_sync_tab(&mut modal);
            self.modal = Some(modal);
            changed = true;
        }
        super::diag::busy("tick: queue pump");
        if self.store.is_some() {
            changed |= self.pump_store_throttled();
        } else {
            changed |= self.resume_expired_waits_throttled();
            changed |= self.dispatch_queue_throttled();
        }
        timer.mark("pump");
        // Log writes bypass the fs watcher (it only covers board dirs), so
        // the pager tail refreshes on the tick.
        if self.screen == Screen::LogView {
            changed |= self.refresh_log_view();
        }
        timer.mark("log_view");
        super::diag::busy("tick: session progress");
        if self.tick_worker.is_none() {
            changed |= self.refresh_session_progress();
        }
        timer.mark("session_progress");
        Ok(changed)
    }

    /// Surface a newly available update as a one-time status-line banner. The
    /// render loop only reads `update::cached()`, so the background check's
    /// result shows up here within a frame. Showing persists the dismissal,
    /// so the banner fires once per newly seen version and never nags again
    /// for it — a newer tag reopens it.
    ///
    /// Called from the event loop, not from [`App::tick`], for the same
    /// reason the limits pull lives there: nothing outside a real terminal
    /// session should ever touch the process-wide update state.
    /// Returns whether the banner appeared — the event loop draws only then.
    pub(crate) fn poll_update_banner(&mut self) -> bool {
        if self.is_transient_status() {
            return false;
        }
        let Some(status) = update::cached() else {
            return false;
        };
        if !update::banner_due(&status) {
            return false;
        }
        let version = status.latest_version.clone();
        self.status = format!("↑ kanban4ai {version} available - open Settings to update");
        update::dismiss(&version);
        true
    }

    /// Refresh live agent telemetry for tasks with a running agent. Transcripts
    /// live under `.kanban/logs/` (unwatched, like the pager), so this reads on
    /// the tick. Only Live/Waiting tasks are read — a handful at most — and the
    /// map is rebuilt each pass so a finished agent's line disappears with it.
    /// Returns whether progress rows or token counts changed.
    fn refresh_session_progress(&mut self) -> bool {
        let (progress, tokens) = self
            .progress_cache
            .refresh(self.ops.data_root(), &tick_worker::live_tasks(&self.board));
        let changed = progress != self.session_progress || tokens != self.task_tokens;
        self.session_progress = progress;
        self.task_tokens = tokens;
        changed
    }

    /// Returns whether refreshed backend options landed in an open dialog.
    fn refresh_modal_after_catalog_warm(&mut self) -> bool {
        if !self.modal.as_ref().is_some_and(|modal| {
            matches!(
                modal.modal,
                Modal::NewTask { .. }
                    | Modal::EditTask { .. }
                    | Modal::Settings
                    | Modal::GlobalSettings
            )
        }) {
            return false;
        }
        let Ok(config) = self.ops.config.load() else {
            return false;
        };
        let mut newly_ready = false;
        for (backend, command) in catalog_backend_commands(&config) {
            if self.catalog_ready.contains(&backend) {
                continue;
            }
            if cached_backend_catalog(&backend, &command).is_some() {
                self.catalog_ready.insert(backend);
                newly_ready = true;
            }
        }
        if !newly_ready {
            return false;
        }
        let should_refresh = self.modal.as_ref().is_some_and(|modal| {
            matches!(
                modal.modal,
                Modal::NewTask { .. }
                    | Modal::EditTask { .. }
                    | Modal::Settings
                    | Modal::GlobalSettings
            )
        });
        if should_refresh && let Some(mut modal) = self.modal.take() {
            let config = self.modal_config(&modal).unwrap_or(config);
            self.refresh_backend_options_with_config(&mut modal, &config);
            self.modal = Some(modal);
            return true;
        }
        false
    }

    /// Returns whether the expired notice actually cleared.
    pub(crate) fn expire_ctrl_c_prompt_at(&mut self, now: Instant) -> bool {
        let Some(deadline) = self.ctrl_c_exit_deadline else {
            return false;
        };
        if now <= deadline {
            return false;
        }
        self.ctrl_c_exit_deadline = None;
        if self.status == CTRL_C_EXIT_PROMPT {
            self.status.clear();
            return true;
        }
        false
    }

    /// Returns whether the expired notice actually cleared.
    pub(crate) fn expire_copy_notice_at(&mut self, now: Instant) -> bool {
        let Some(deadline) = self.copy_notice_deadline else {
            return false;
        };
        if now <= deadline {
            return false;
        }
        self.copy_notice_deadline = None;
        let previous = self.status_before_copy.take().unwrap_or_default();
        if self.status == COPY_NOTICE {
            self.status = previous;
            return true;
        }
        false
    }

    /// Returns whether the finished refresh wrote a status line.
    pub(crate) fn settle_limits_refresh(&mut self) -> bool {
        let Some(provider) = self.limits_refresh_provider else {
            return false;
        };
        if crate::core::limits::provider_refresh_in_flight() {
            return false;
        }
        self.limits_refresh_provider = None;
        if is_limits_progress_status(&self.status) {
            // The refresh merged into the shared cache; tests keep their
            // fixture snapshot.
            if !cfg!(test)
                && let Some(fresh) = crate::core::limits::cached()
            {
                self.limits = Some(fresh);
            }
            let entry = self
                .limits
                .as_deref()
                .and_then(|limits| limits.get(provider));
            self.status = limits_refresh_outcome(provider, entry, chrono::Utc::now().timestamp());
            self.limits_notice = Some(self.status.clone());
            self.limits_status_deadline = Some(Instant::now() + LIMITS_STATUS_WINDOW);
            return true;
        }
        false
    }

    /// Returns whether the expired notice actually cleared.
    pub(crate) fn expire_limits_status_at(&mut self, now: Instant) -> bool {
        let Some(deadline) = self.limits_status_deadline else {
            return false;
        };
        if now <= deadline {
            return false;
        }
        self.limits_status_deadline = None;
        let previous = self
            .status_before_limits
            .take()
            .unwrap_or_else(|| DEFAULT_STATUS.to_string());
        if self.limits_notice.take().as_deref() == Some(self.status.as_str()) {
            self.status = previous;
            return true;
        }
        false
    }

    /// Returns whether the status fell back to its idle text.
    pub(crate) fn expire_transient_status_at(&mut self, now: Instant) -> bool {
        if !self.is_transient_status() {
            self.transient_status = None;
            return false;
        }
        match self.transient_status.as_ref() {
            Some((text, deadline)) if text == &self.status => {
                if now <= *deadline {
                    return false;
                }
            }
            _ => {
                self.transient_status = Some((self.status.clone(), now + STATUS_NOTICE_WINDOW));
                return false;
            }
        }
        self.transient_status = None;
        self.status = self.idle_status().to_string();
        true
    }

    fn idle_status(&self) -> &'static str {
        match self.screen {
            Screen::Projects => "Projects",
            Screen::Trash => "Trash",
            _ => DEFAULT_STATUS,
        }
    }

    fn is_transient_status(&self) -> bool {
        let status = self.status.as_str();
        if status.is_empty() || status == DEFAULT_STATUS || status == self.idle_status() {
            return false;
        }
        if status == CTRL_C_EXIT_PROMPT
            || status == COPY_NOTICE
            || is_limits_progress_status(status)
        {
            return false;
        }
        match self.screen {
            Screen::Archive if status.starts_with("Archive:") => false,
            Screen::LogView
                if status.starts_with("Log of ") || status.starts_with("Following ") =>
            {
                false
            }
            Screen::TextView
                if self
                    .text_view
                    .as_ref()
                    .is_some_and(|view| status == view.title) =>
            {
                false
            }
            _ => true,
        }
    }

    /// Returns whether any session state was expired.
    pub(crate) fn expire_session_states_at(&mut self, now: chrono::NaiveDateTime) -> bool {
        let expired = self
            .board
            .session_deadlines
            .iter()
            .filter(|(_, deadline)| now > **deadline)
            .map(|(task_id, _)| task_id.clone())
            .collect::<Vec<_>>();
        let changed = !expired.is_empty();
        for task_id in expired {
            if matches!(
                self.board.session_states.get(&task_id),
                Some(SessionState::Live)
            ) {
                self.board
                    .session_states
                    .insert(task_id.clone(), SessionState::Crashed);
                if let Some(extra) = self.board.extras.get_mut(&task_id) {
                    extra.waiting = false;
                }
            }
            self.board.session_deadlines.remove(&task_id);
        }
        changed
    }

    /// Advance orchestration for every registered board while any TUI screen
    /// is open. This uses the daemon's store-wide, lock-safe tick so the
    /// projects screen and an unrelated board keep retries and queues moving;
    /// the tick is shared, so a second TUI or a daemon does not repeat it.
    /// Returns whether a pump was started (or ran inline); its results arrive
    /// via launch reports, which mark the frame dirty themselves.
    fn pump_store_throttled(&mut self) -> bool {
        const STORE_PUMP_INTERVAL: Duration = Duration::from_secs(5);
        if self
            .last_store_pump
            .is_some_and(|last| last.elapsed() < STORE_PUMP_INTERVAL)
        {
            return false;
        }
        if self.pump_in_flight() {
            return false;
        }
        self.last_store_pump = Some(Instant::now());
        let Some(store) = self.store.clone() else {
            return false;
        };
        let state = Arc::clone(&self.store_pump_state);
        self.spawn_launch(None, move |_| {
            let mut state = state.lock().unwrap_or_else(|poison| poison.into_inner());
            match daemon::shared_tick(&store, STORE_PUMP_INTERVAL, &mut state) {
                Ok(Some(lines)) if !lines.is_empty() => LaunchReport {
                    status: Some(match lines.as_slice() {
                        [line] => format!("Background: {line}"),
                        _ => format!(
                            "Background: {} events; {}",
                            lines.len(),
                            lines.last().expect("non-empty")
                        ),
                    }),
                    refresh: true,
                    redraw: true,
                    ..LaunchReport::default()
                },
                Ok(_) => LaunchReport::default(),
                Err(err) => LaunchReport {
                    status: Some(format!("Background orchestration failed: {err}")),
                    ..LaunchReport::default()
                },
            }
        });
        true
    }

    /// End agents' declared waits whose deadline expired: the task parks in
    /// the queue (or, with the queue off, relaunches directly). Throttled:
    /// the scan reads every session file, so it runs at most once per
    /// interval, not on every tick. Errors land in the status line instead
    /// of killing the TUI.
    /// Returns whether a resume scan was started (or ran inline).
    fn resume_expired_waits_throttled(&mut self) -> bool {
        const WAIT_RESUME_INTERVAL: Duration = Duration::from_secs(10);
        if self
            .last_wait_resume
            .is_some_and(|last| last.elapsed() < WAIT_RESUME_INTERVAL)
        {
            return false;
        }
        if self.pump_in_flight() {
            return false;
        }
        self.last_wait_resume = Some(Instant::now());
        // A direct relaunch (queue off) prepares a worktree and spawns tmux.
        self.spawn_launch(None, |ops| match ops.wake_expired_waits() {
            Ok(woken) if !woken.is_empty() => {
                let tasks = woken
                    .iter()
                    .map(|wake| match wake {
                        WaitWake::Queued { task_id } => format!("{task_id} (queued)"),
                        WaitWake::Resumed { task_id, .. } => task_id.clone(),
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                LaunchReport {
                    status: Some(format!("Wait deadline passed — woken: {tasks}")),
                    refresh: true,
                    redraw: true,
                    ..LaunchReport::default()
                }
            }
            Ok(_) => LaunchReport::default(),
            Err(err) => LaunchReport {
                status: Some(format!("Wait resume failed: {err}")),
                ..LaunchReport::default()
            },
        });
        true
    }

    /// Start queued tasks while slots are free. Throttled like wait-resume:
    /// the census walks every In Progress task, so it runs at most once per
    /// interval, not on every tick. Errors land in the status line instead of
    /// killing the TUI. Headless pumps live on `kanban check-sessions` and
    /// `reconcile_agent_exit`; this is only the interactive one.
    /// Returns whether a dispatch pass was started (or ran inline).
    fn dispatch_queue_throttled(&mut self) -> bool {
        const QUEUE_DISPATCH_INTERVAL: Duration = Duration::from_secs(5);
        if !self.has_board {
            return false;
        }
        if self
            .last_queue_dispatch
            .is_some_and(|last| last.elapsed() < QUEUE_DISPATCH_INTERVAL)
        {
            return false;
        }
        if self.pump_in_flight() {
            return false;
        }
        self.last_queue_dispatch = Some(Instant::now());
        self.spawn_launch(None, |ops| {
            let pump = pump_queue(ops);
            let started = !pump.started.is_empty();
            LaunchReport {
                status: pump.status(),
                refresh: started,
                redraw: started,
                ..LaunchReport::default()
            }
        });
        true
    }

    /// Let launches run on worker threads; `wake` tells the event loop a
    /// finished job's report is waiting (see [`Self::poll_launches`]).
    pub fn enable_background_launches(&mut self, wake: Sender<AppEvent>) {
        self.launch_wake = Some(wake);
        if self.has_board
            && self.tick_worker.is_none()
            && let Some(seed) = self.ops.detach()
        {
            self.tick_worker = Some(TickWorker::spawn(
                seed,
                self.launch_wake.as_ref().unwrap().clone(),
            ));
        }
        if !self.has_board
            && let Err(err) = self.refresh_projects_if_changed()
        {
            self.status = err.to_string();
        }
    }

    /// Run `job` on a worker thread with its own [`Operations`] for this
    /// board, or inline when background launches are off or the launcher
    /// cannot leave this thread. Its report lands via [`Self::poll_launches`].
    fn spawn_launch<F>(&mut self, task_id: Option<String>, job: F)
    where
        F: FnOnce(&Operations) -> LaunchReport + Send + 'static,
    {
        let background = self
            .launch_wake
            .clone()
            .and_then(|wake| Some((wake, self.ops.detach()?)));
        let Some((wake, seed)) = background else {
            let report = job(&self.ops);
            self.apply_launch_report(report);
            return;
        };
        let tx = self.launch_tx.clone();
        let background_refresh = task_id.is_none();
        let handle = thread::spawn(move || {
            let mut report = job(&seed.build());
            report.background_refresh = background_refresh;
            let _ = tx.send(report);
            let _ = wake.send(AppEvent::LaunchDone);
        });
        self.launches.push(LaunchJob { task_id, handle });
    }

    /// Reap finished workers, then apply every report they sent. Reaping
    /// first is what makes this complete: a joined worker has already sent.
    /// Reaps finished workers and applies their reports. Returns whether any
    /// of that touched the screen.
    pub fn poll_launches(&mut self) -> bool {
        let mut changed = self.poll_detail_analytics();
        let (done, running): (Vec<_>, Vec<_>) = std::mem::take(&mut self.launches)
            .into_iter()
            .partition(|job| job.handle.is_finished());
        self.launches = running;
        for job in done {
            changed = true;
            if job.handle.join().is_err() {
                let target = job.task_id.as_deref().unwrap_or("queue pump");
                self.status = format!("Launch worker for {target} crashed");
            }
        }
        while let Ok(report) = self.launch_rx.try_recv() {
            changed = true;
            self.apply_launch_report(report);
        }
        changed |= self.poll_project_scan();
        changed
    }

    fn apply_launch_report(&mut self, report: LaunchReport) {
        if report.redraw {
            self.request_full_redraw();
        }
        if !report.settle.is_empty() {
            self.pending_moves
                .retain(|(task_id, _)| !report.settle.contains(task_id));
        }
        if report.refresh
            && !(report.background_refresh && self.request_tick_refresh(false))
            && let Err(err) = self.refresh_after_action()
        {
            self.status = err.to_string();
            return;
        }
        if let Some(task_id) = report.focus {
            let _ = self.focus_task(&task_id);
        }
        if let Some(modal) = report.modal {
            self.modal = Some(ModalState::new(modal));
        }
        if let Some(status) = report.status {
            self.status = status;
        }
        if let Some(project) = report.open_project {
            self.pending_switch = Some(LoopOutcome::OpenProject(project));
        }
        if let Some(action) = report.reconfirm {
            self.open_bulk_confirm(action);
            if self.modal.is_some() {
                self.status = "Tasks changed while confirmation was open; confirm the updated set"
                    .to_string();
            }
        }
    }

    /// Show `task_ids` in `status` at once, before a worker writes the move:
    /// a card never waits on the board lock, the sync journal or git cleanup
    /// to change columns. The worker's report settles them and reloads.
    fn show_moved(&mut self, task_ids: &[String], status: &str) {
        for task_id in task_ids {
            self.pending_moves.retain(|(pending, _)| pending != task_id);
            self.pending_moves
                .push((task_id.clone(), status.to_string()));
        }
        self.overlay_pending_moves();
        // A tick read before the move must not replace the moved board.
        self.board_generation = self.board_generation.wrapping_add(1);
        self.clamp_focus();
    }

    /// Re-apply the in-flight moves over a freshly read board.
    fn overlay_pending_moves(&mut self) {
        if self.pending_moves.is_empty() {
            return;
        }
        let (sort_by, order) = task_sort_order(&self.settings.task_sort);
        let now = timefmt::now();
        for (task_id, status) in &self.pending_moves {
            let Ok(target) = status.parse::<TaskStatus>() else {
                continue;
            };
            let has_column = self.board.columns.iter().any(|column| column.id == *status);
            if !has_column && target != TaskStatus::Archive {
                continue;
            }
            let found = self
                .board
                .columns
                .iter_mut()
                .find_map(|column| {
                    let index = column.tasks.iter().position(|task| task.id == *task_id)?;
                    Some(column.tasks.remove(index))
                })
                .or_else(|| {
                    let index = self
                        .archived_tasks
                        .iter()
                        .position(|task| task.id == *task_id)?;
                    Some(self.archived_tasks.remove(index))
                });
            let Some(mut task) = found else {
                continue;
            };
            if task.status != target {
                task.status = target;
                task.updated_at = now;
                // Starting shows as queued until the launch reports.
                if target == TaskStatus::InProgress && task.session.is_none() {
                    task.run_phase = Some(RunPhase::Queued);
                }
            }
            match self
                .board
                .columns
                .iter_mut()
                .find(|column| column.id == *status)
            {
                Some(column) => {
                    column.tasks.push(task);
                    sort_tasks(&mut column.tasks, sort_by, order);
                }
                None => self.archived_tasks.insert(0, task),
            }
        }
    }

    /// Run a board write on a launch worker, with `task_ids` already shown
    /// moved by [`Self::show_moved`]. The write returns the status line; an
    /// error goes to the status bar and the reload puts the cards back.
    fn spawn_board_write<F>(&mut self, task_ids: Vec<String>, write: F)
    where
        F: FnOnce(&Operations) -> Result<Option<String>> + Send + 'static,
    {
        let key = task_ids.first().cloned().unwrap_or_default();
        self.spawn_launch(Some(key), move |ops| {
            let status = write(ops).unwrap_or_else(|err| Some(err.to_string()));
            LaunchReport {
                status,
                refresh: true,
                settle: task_ids,
                ..LaunchReport::default()
            }
        });
    }

    fn pump_in_flight(&self) -> bool {
        self.launches.iter().any(|job| job.task_id.is_none())
    }

    /// Refuse a second launch of a task whose first is still on a worker.
    fn launch_busy(&mut self, task_id: &str) -> bool {
        let busy = self
            .launches
            .iter()
            .any(|job| job.task_id.as_deref() == Some(task_id));
        if busy {
            self.status = format!("{task_id} is still starting…");
        }
        busy
    }

    /// Columns are configurable, so the To Do column is matched by id,
    /// never by position.
    fn focused_column_is_todo(&self) -> bool {
        self.board
            .columns
            .get(self.focused_column)
            .is_some_and(|column| column.id == TaskStatus::Todo.as_str())
    }

    fn focus_prev_column(&mut self) {
        self.focused_column = self.focused_column.saturating_sub(1);
        self.clamp_focus();
    }

    fn focus_next_column(&mut self) {
        if self.focused_column + 1 < self.board.columns.len() {
            self.focused_column += 1;
        }
        self.clamp_focus();
    }

    fn focus_prev_card(&mut self) {
        self.focused_card = self.focused_card.saturating_sub(1);
        self.ensure_focused_visible();
    }

    fn focus_next_card(&mut self) {
        let len = self.visible_tasks_for_column(self.focused_column).len();
        if self.focused_card + 1 < len {
            self.focused_card += 1;
        }
        self.ensure_focused_visible();
    }

    fn focus_up(&mut self) {
        match self.screen {
            Screen::Board => self.focus_prev_card(),
            Screen::Detail => {
                self.scroll_detail(-1);
            }
            Screen::Sessions => self.session_selected = self.session_selected.saturating_sub(1),
            Screen::Archive => self.archive_selected = self.archive_selected.saturating_sub(1),
            Screen::LogView => self.scroll_log(-1),
            Screen::TextView => self.scroll_text_view(-1),
            Screen::Help => self.help_scroll = self.help_scroll.saturating_sub(1),
            Screen::Projects => {
                self.project_selected = self.project_selected.saturating_sub(1);
            }
            Screen::Trash => self.trash_selected = self.trash_selected.saturating_sub(1),
        }
    }

    fn focus_down(&mut self) {
        match self.screen {
            Screen::Board => self.focus_next_card(),
            Screen::Detail => {
                self.scroll_detail(1);
            }
            Screen::Sessions => {
                self.session_selected =
                    next_index(self.session_selected, self.filtered_active_sessions().len());
            }
            Screen::Archive => {
                self.archive_selected =
                    next_index(self.archive_selected, self.filtered_archived_tasks().len());
            }
            Screen::LogView => self.scroll_log(1),
            Screen::TextView => self.scroll_text_view(1),
            Screen::Help => {
                self.help_scroll = self.help_scroll.saturating_add(1).min(self.help_max_scroll);
            }
            Screen::Projects => {
                self.project_selected =
                    next_index(self.project_selected, self.visible_project_items().len());
            }
            Screen::Trash => {
                self.trash_selected = next_index(self.trash_selected, self.trash_items.len());
            }
        }
    }

    fn page_up(&mut self) {
        match self.screen {
            Screen::Board => {
                self.focused_card = self.focused_card.saturating_sub(5);
                self.ensure_focused_visible();
            }
            Screen::Detail => {
                self.scroll_detail(-5);
            }
            _ => self.focus_up(),
        }
    }

    fn page_down(&mut self) {
        match self.screen {
            Screen::Board => {
                let len = self.visible_tasks_for_column(self.focused_column).len();
                self.focused_card = self
                    .focused_card
                    .saturating_add(5)
                    .min(len.saturating_sub(1));
                self.ensure_focused_visible();
            }
            Screen::Detail => {
                self.scroll_detail(5);
            }
            _ => self.focus_down(),
        }
    }

    fn home(&mut self) {
        match self.screen {
            Screen::Board => {
                self.focused_card = 0;
                self.ensure_focused_visible();
            }
            Screen::Detail => {
                if let Some(detail) = self.detail.as_mut() {
                    if detail.diff.open && detail.diff.lines_focused {
                        detail.diff.scroll = 0;
                    } else if detail.diff.open {
                        detail.diff.selected = 0;
                        detail.diff.scroll = 0;
                        detail.diff.follow_selected = true;
                    } else {
                        detail.scroll = 0;
                    }
                }
            }
            Screen::Sessions => self.session_selected = 0,
            Screen::Archive => self.archive_selected = 0,
            Screen::LogView => {
                if let Some(log) = self.log_view.as_mut() {
                    log.scroll = 0;
                    log.follow = false;
                }
            }
            Screen::TextView => {
                if let Some(view) = self.text_view.as_mut() {
                    view.scroll = 0;
                }
            }
            Screen::Help => self.help_scroll = 0,
            Screen::Projects => self.project_selected = 0,
            Screen::Trash => self.trash_selected = 0,
        }
    }

    fn end(&mut self) {
        match self.screen {
            Screen::Board => self.focus_last_card(),
            Screen::Detail => {
                if let Some(detail) = self.detail.as_mut() {
                    if detail.diff.open && detail.diff.lines_focused {
                        detail.diff.scroll = detail.diff.max_scroll;
                    } else if detail.diff.open {
                        detail.diff.selected = detail.diff.file_count().saturating_sub(1);
                        detail.diff.scroll = 0;
                        detail.diff.follow_selected = true;
                    } else {
                        detail.scroll = detail.max_scroll;
                    }
                }
            }
            Screen::Sessions => {
                self.session_selected = self.filtered_active_sessions().len().saturating_sub(1);
            }
            Screen::Archive => {
                self.archive_selected = self.filtered_archived_tasks().len().saturating_sub(1);
            }
            Screen::LogView => {
                if let Some(log) = self.log_view.as_mut() {
                    log.scroll = log.max_scroll;
                    log.follow = true;
                }
            }
            Screen::TextView => {
                if let Some(view) = self.text_view.as_mut() {
                    view.scroll = view.max_scroll;
                }
            }
            Screen::Help => self.help_scroll = self.help_max_scroll,
            Screen::Projects => {
                self.project_selected = self.visible_project_items().len().saturating_sub(1);
            }
            Screen::Trash => self.trash_selected = self.trash_items.len().saturating_sub(1),
        }
    }

    fn focus_last_card(&mut self) {
        self.focused_card = self
            .board
            .columns
            .get(self.focused_column)
            .map(|_| self.visible_tasks_for_column(self.focused_column).len())
            .and_then(|len| len.checked_sub(1))
            .unwrap_or(0);
        self.ensure_focused_visible();
    }

    pub fn clamp_focus(&mut self) {
        if self.board.columns.is_empty() {
            self.focused_column = 0;
            self.focused_card = 0;
            return;
        }
        self.focused_column = self.focused_column.min(self.board.columns.len() - 1);
        let len = self.visible_tasks_for_column(self.focused_column).len();
        self.focused_card = self.focused_card.min(len.saturating_sub(1));
        self.column_offsets.resize(self.board.columns.len(), 0);
        self.visible_card_capacities
            .resize(self.board.columns.len(), 1);
        self.clamp_all_column_offsets();
        self.ensure_focused_visible();
    }

    fn clamp_all_column_offsets(&mut self) {
        let limits = (0..self.board.columns.len())
            .map(|column| {
                let count = self.visible_tasks_for_column(column).len();
                let capacity = self
                    .visible_card_capacities
                    .get(column)
                    .copied()
                    .unwrap_or(1)
                    .max(1);
                count.saturating_sub(capacity)
            })
            .collect::<Vec<_>>();
        for (offset, limit) in self.column_offsets.iter_mut().zip(limits) {
            *offset = (*offset).min(limit);
        }
    }

    pub fn visible_tasks_for_column(&self, column_index: usize) -> Vec<&Task> {
        let Some(column) = self.board.columns.get(column_index) else {
            return Vec::new();
        };
        let query = self.search.text();
        column
            .tasks
            .iter()
            .filter(|task| {
                query.is_empty()
                    || case_insensitive_match(&task.id, &query)
                    || case_insensitive_match(&task.title, &query)
                    || case_insensitive_match(&task.description, &query)
            })
            .take(self.settings.max_tasks_per_column)
            .collect()
    }

    pub fn filtered_active_sessions(&self) -> Vec<&ActiveSession> {
        let query = self.search.text();
        self.active_sessions
            .iter()
            .filter(|active_session| {
                query.is_empty()
                    || case_insensitive_match(&active_session.session.id, &query)
                    || case_insensitive_match(&active_session.session.task_id, &query)
                    || case_insensitive_match(&active_session.task_label, &query)
            })
            .collect()
    }

    pub fn filtered_archived_tasks(&self) -> Vec<&Task> {
        let query = self.search.text();
        self.archived_tasks
            .iter()
            .filter(|task| {
                query.is_empty()
                    || case_insensitive_match(&task.id, &query)
                    || case_insensitive_match(&task.title, &query)
                    || case_insensitive_match(&task.description, &query)
            })
            .collect()
    }

    pub fn matching_task_count(&self, column_index: usize) -> usize {
        let Some(column) = self.board.columns.get(column_index) else {
            return 0;
        };
        let query = self.search.text();
        column
            .tasks
            .iter()
            .filter(|task| {
                query.is_empty()
                    || case_insensitive_match(&task.id, &query)
                    || case_insensitive_match(&task.title, &query)
                    || case_insensitive_match(&task.description, &query)
            })
            .count()
    }

    pub fn focused_task(&self) -> Option<&Task> {
        self.visible_tasks_for_column(self.focused_column)
            .get(self.focused_card)
            .copied()
    }

    fn focused_task_id(&self) -> Option<String> {
        self.focused_task().map(|task| task.id.clone())
    }

    /// The task an action applies to: the open detail's task, else the
    /// focused board card. Keeps every hotkey/button meaningful from both
    /// screens.
    pub(super) fn current_task(&self) -> Option<Task> {
        if self.screen == Screen::Detail {
            return self.detail.as_ref().and_then(|detail| detail.task.clone());
        }
        self.focused_task().cloned()
    }

    /// `r` revokes only while a session is still Live, Waiting, or Crashed
    /// (something to replace). A cleanly closed session is idle: `r` runs.
    pub(super) fn primary_run_action_for(&self, task: &Task) -> UiAction {
        if task.status == TaskStatus::InProgress && self.board.session_states.contains_key(&task.id)
        {
            UiAction::Revoke
        } else {
            UiAction::Run
        }
    }

    /// What `Q` does for this task, or `None` where the queue has no meaning:
    /// a queued card is taken back out, an idle To Do / In Progress card is
    /// enqueued, and everything else (Review, Done, Archive, a card whose
    /// agent is already running) offers nothing. The hint bar and the key
    /// handler both read this, so the key can never fire an action the hint
    /// bar does not advertise — pressing `Q` on a Done card used to reach
    /// `enqueue_task` just to be rejected by it.
    pub(super) fn queue_action_for(&self, task: &Task) -> Option<UiAction> {
        if self.board.remote_runs.contains_key(&task.id) {
            return None;
        }
        if task.run_phase == Some(RunPhase::Queued) {
            return Some(UiAction::Dequeue);
        }
        let queueable = matches!(task.status, TaskStatus::Todo | TaskStatus::InProgress)
            && !self.task_can_stop(task);
        queueable.then_some(UiAction::Enqueue)
    }

    /// Live or waiting In Progress sessions can be stopped without replacing them.
    /// Crashed sessions use recover; a cleanly closed session is already idle.
    pub(super) fn task_can_stop(&self, task: &Task) -> bool {
        task.status == TaskStatus::InProgress
            && (self.board.remote_runs.contains_key(&task.id)
                || matches!(
                    self.board.session_states.get(&task.id),
                    Some(SessionState::Live | SessionState::Waiting)
                ))
    }

    fn current_task_id(&self) -> Option<String> {
        if self.screen == Screen::Detail {
            return self.detail.as_ref().map(|detail| detail.task_id.clone());
        }
        self.focused_task_id()
    }

    /// Reload the board and, when the detail screen is open, its task —
    /// preserving scroll position and panel focus where still valid.
    fn refresh_after_action(&mut self) -> Result<()> {
        self.reload_board()?;
        self.clamp_focus();
        if let Some(detail) = self.detail.as_ref() {
            let task_id = detail.task_id.clone();
            let focus = detail.focus;
            let scroll = detail.scroll;
            self.load_detail(&task_id)?;
            if let Some(detail) = self.detail.as_mut() {
                detail.scroll = scroll.min(detail.max_scroll);
                if detail.focus_available(focus) {
                    detail.focus = focus;
                }
            }
        }
        Ok(())
    }

    fn ensure_focused_visible(&mut self) {
        let capacity = self
            .visible_card_capacities
            .get(self.focused_column)
            .copied()
            .unwrap_or(1)
            .max(1);
        let task_count = self.visible_tasks_for_column(self.focused_column).len();
        let Some(offset) = self.column_offsets.get_mut(self.focused_column) else {
            return;
        };
        *offset = (*offset).min(task_count.saturating_sub(capacity));
        if self.focused_card < *offset {
            *offset = self.focused_card;
        }
        if self.focused_card >= offset.saturating_add(capacity) {
            *offset = self.focused_card + 1 - capacity;
        }
    }

    pub fn set_visible_card_capacity(&mut self, column_index: usize, capacity: usize) {
        if self.visible_card_capacities.len() <= column_index {
            self.visible_card_capacities.resize(column_index + 1, 1);
        }
        self.visible_card_capacities[column_index] = capacity.max(1);
        let task_count = self.visible_tasks_for_column(column_index).len();
        if let Some(offset) = self.column_offsets.get_mut(column_index) {
            *offset = (*offset).min(task_count.saturating_sub(capacity.max(1)));
        }
        if column_index == self.focused_column {
            self.ensure_focused_visible();
        }
    }

    fn open_focused_detail(&mut self) -> Result<()> {
        if self.screen == Screen::Sessions {
            self.open_log_view();
            return Ok(());
        }
        if self.screen == Screen::Archive {
            if let Some(task_id) = self
                .filtered_archived_tasks()
                .get(self.archive_selected)
                .map(|task| task.id.clone())
            {
                self.load_detail(&task_id)?;
                self.return_screen = Screen::Archive;
                self.screen = Screen::Detail;
            }
            return Ok(());
        }
        if let Some(task_id) = self.focused_task_id() {
            self.load_detail(&task_id)?;
            self.mark_review_seen(&task_id);
            self.return_screen = Screen::Board;
            self.screen = Screen::Detail;
        }
        Ok(())
    }

    /// Opening a task, or reaching the bottom of a completed task's thread,
    /// is the "I've seen it" signal. The card drops its notifier at once; the
    /// write runs on a launch worker because on a synced store it waits for
    /// the journal lock and fsyncs, which stalled the open by a noticeable beat.
    fn mark_review_seen(&mut self, task_id: &str) {
        let mut unseen = false;
        for task in self
            .board
            .columns
            .iter_mut()
            .flat_map(|column| column.tasks.iter_mut())
            .filter(|task| task.id == task_id)
        {
            unseen |= task.review_unseen;
            task.review_unseen = false;
        }
        if let Some(task) = self
            .detail
            .as_mut()
            .filter(|detail| detail.task_id == task_id)
            .and_then(|detail| detail.task.as_mut())
        {
            unseen |= task.review_unseen;
            task.review_unseen = false;
        }
        if !unseen {
            return;
        }
        let id = task_id.to_string();
        self.spawn_launch(None, move |ops| LaunchReport {
            status: ops
                .mark_review_seen(&id)
                .err()
                .map(|err| format!("Could not mark {id} as read: {err}")),
            refresh: true,
            ..LaunchReport::default()
        });
    }

    /// The bottom of a completed task's thread is in view, so the unseen
    /// review circle and the yellow card are no longer needed. Opening still
    /// clears the notifier; this covers a completion that lands while the
    /// thread is already open, and opens that do not mark on entry.
    pub(super) fn mark_completed_thread_read_if_at_bottom(&mut self) {
        let task_id = {
            if self.screen != Screen::Detail {
                return;
            }
            let Some(detail) = self.detail.as_ref() else {
                return;
            };
            if detail.diff.open || detail.scroll < detail.max_scroll {
                return;
            }
            let Some(task) = detail.task.as_ref() else {
                return;
            };
            if !task.review_unseen || !completed_for_read(task) {
                return;
            }
            detail.task_id.clone()
        };
        self.mark_review_seen(&task_id);
    }

    /// Leave the detail screen for wherever it was opened from, refreshing
    /// that list so the closed detail's changes are visible immediately.
    fn close_detail(&mut self) -> Result<()> {
        let back_to = self.detail.as_ref().and_then(|detail| {
            let sub = detail.task_id.clone();
            detail.back_to.clone().map(|parent| (parent, sub))
        });
        if let Some((parent, sub)) = back_to {
            self.detail = None;
            self.load_detail(&parent)?;
            if let Some(detail) = self.detail.as_mut() {
                detail.subagent_count = self.board.subagents.get(&parent).map_or(0, Vec::len);
                detail.subagent_selected = self
                    .board
                    .subagents
                    .get(&parent)
                    .and_then(|subs| subs.iter().position(|t| t.id == sub))
                    .unwrap_or(0);
                detail.focus = DetailFocus::Subagents;
            }
            return Ok(());
        }
        self.persist_detail_drafts()?;
        self.detail = None;
        let target = self.return_screen;
        self.return_screen = Screen::Board;
        self.screen = match target {
            Screen::Sessions => {
                self.refresh_active_sessions()?;
                Screen::Sessions
            }
            Screen::Archive => {
                self.refresh_archived_tasks()?;
                Screen::Archive
            }
            _ => Screen::Board,
        };
        Ok(())
    }

    /// Flush the detail screen's in-progress text to disk so closing and
    /// reopening the task restores it: unsaved review edits (same Review-only
    /// gate as Ctrl+S) and the typed answer draft of the selected open
    /// question. Cheap when nothing changed — callers compare first and skip
    /// the write.
    fn persist_detail_drafts(&mut self) -> Result<()> {
        let Some(detail) = self.detail.as_ref() else {
            return Ok(());
        };
        let task_id = detail.task_id.clone();
        let mut saved = false;
        if detail.edits_editable() {
            let text = detail.review_edits.lines().join("\n");
            let persisted = detail
                .task
                .as_ref()
                .map(|task| task.review_edits.as_str())
                .unwrap_or_default();
            if text != persisted {
                self.ops.set_review_edits(&task_id, &text)?;
                saved = true;
            }
        }
        if let Some(question) = detail.open_questions().get(detail.question_index) {
            let draft = detail.answer_input.lines().join("\n");
            if draft != question.draft {
                let msg_id = question.id.clone();
                self.ops.save_question_draft(&task_id, &msg_id, &draft)?;
                saved = true;
            }
        }
        if saved {
            self.status = format!("Saved draft for {task_id}");
        }
        Ok(())
    }

    fn load_detail(&mut self, task_id: &str) -> Result<()> {
        let preserved_review_edits = self.detail.as_ref().and_then(|detail| {
            if detail.task_id != task_id {
                return None;
            }
            let persisted = detail
                .task
                .as_ref()
                .map(|task| task.review_edits.as_str())
                .unwrap_or_default();
            (textarea_text(&detail.review_edits) != persisted).then(|| detail.review_edits.clone())
        });
        let preserved_answer = self.detail.as_ref().and_then(|detail| {
            if detail.task_id != task_id {
                return None;
            }
            let question_id = detail
                .open_questions()
                .get(detail.question_index)?
                .id
                .clone();
            Some((
                question_id,
                detail.answer_input.clone(),
                detail.variant_selected,
            ))
        });
        let preserved_selected_msg_id = self.detail.as_ref().and_then(|detail| {
            (detail.task_id == task_id)
                .then_some(detail.thread_selected)
                .flatten()
                .and_then(|index| detail.messages.get(index))
                .map(|message| message.id.clone())
        });
        let preserved_focus = self
            .detail
            .as_ref()
            .and_then(|detail| (detail.task_id == task_id).then_some(detail.focus));
        let preserved_subagents = self.detail.as_ref().and_then(|detail| {
            (detail.task_id == task_id).then(|| (detail.subagent_selected, detail.back_to.clone()))
        });
        let subagent_count = self.board.subagents.get(task_id).map_or(0, Vec::len);
        let preserved_scroll = self.detail.as_ref().and_then(|detail| {
            (detail.task_id == task_id).then_some((detail.scroll, detail.pin_last_message))
        });
        let previous_detail = self
            .detail
            .as_ref()
            .filter(|detail| detail.task_id == task_id);
        let hide_kanban = self.settings.hide_kanban_messages;
        let task = self.ops.get_task(task_id)?;
        // A fresh open waits for changes before honoring the Diff default.
        let mut diff = previous_detail.map_or_else(
            || DiffView {
                open_when_loaded: self.settings.detail_tab_diff,
                ..DiffView::default()
            },
            |detail| detail.diff.clone(),
        );
        if previous_detail.is_none_or(|detail| detail.task != task) {
            self.detail_diff_generation = self.detail_diff_generation.wrapping_add(1);
            diff.generation = self.detail_diff_generation;
            diff.loaded = false;
        }
        let threads = ThreadManager::new(self.ops.data_root())?;
        let thread_stamp = threads.stamp(task_id);
        let messages = threads.load(task_id)?.messages;
        let thread_selected = preserved_selected_msg_id
            .and_then(|msg_id| messages.iter().position(|message| message.id == msg_id))
            .filter(|&index| !hide_kanban || !is_kanban_authored(&messages[index]));
        let mut review_edits = TextArea::from(
            task.as_ref()
                .map(|task| lines_or_empty(&task.review_edits))
                .unwrap_or_else(|| vec![String::new()]),
        );
        if let Some(editor) = preserved_review_edits {
            review_edits = editor;
        }
        review_edits.set_wrap_mode(WrapMode::WordOrGlyph);
        let has_prompt = task
            .as_ref()
            .is_some_and(|task| self.ops.task_has_prompt(task));
        let provenance =
            provenance::collect_for_thread(&self.ops.storage.provenance_dir, &messages);
        let has_provenance = !provenance.is_empty();
        let (analytics, last_session) = task
            .as_ref()
            .map(|task| self.detail_analytics_for(task))
            .unwrap_or_default();
        let mut detail = DetailState {
            task_id: task_id.to_string(),
            task,
            messages,
            thread_selected,
            scroll: preserved_scroll.map(|(scroll, _)| scroll).unwrap_or(0),
            // The real bound is known only at render time; start unbounded so
            // a preserved scroll position survives until the next frame.
            max_scroll: u16::MAX,
            pin_last_message: preserved_scroll.map(|(_, pin)| pin).unwrap_or(true),
            thread_rev: {
                self.detail_thread_rev = self.detail_thread_rev.wrapping_add(1);
                self.detail_thread_rev
            },
            thread_cache: None,
            review_edits,
            focus: DetailFocus::Thread,
            answer_input: {
                let mut input = TextArea::default();
                input.set_cursor_line_style(ratatui::style::Style::default());
                input
            },
            question_index: 0,
            variant_selected: 0,
            has_prompt,
            has_provenance,
            provenance,
            analytics,
            last_session,
            thread_stamp,
            // A fresh open starts on the newest subagent (the list is oldest-first).
            subagent_selected: preserved_subagents
                .as_ref()
                .map_or(subagent_count.saturating_sub(1), |(selected, _)| *selected),
            subagent_count,
            back_to: preserved_subagents.and_then(|(_, back_to)| back_to),
            diff,
        };
        // A fresh open stays on the thread so Esc closes the detail at once.
        // Plain letters still jump into the review editor (or the answer box)
        // and are typed there; Tab or a click focuses the editor explicitly.
        detail.focus = preserved_focus
            .filter(|focus| detail.focus_available(*focus))
            .unwrap_or(DetailFocus::Thread);
        if let Some((question_id, answer_input, variant_selected)) = preserved_answer
            && let Some(question_index) = detail
                .open_questions()
                .iter()
                .position(|question| question.id == question_id)
        {
            let variant_count = detail.open_questions()[question_index].variants.len();
            detail.answer_input = answer_input;
            detail.question_index = question_index;
            detail.variant_selected = variant_selected.min(variant_count);
        } else if let Some(draft) = detail
            .open_questions()
            .first()
            .map(|question| question.draft.clone())
            .filter(|draft| !draft.is_empty())
        {
            // No in-session input to preserve: restore the draft persisted
            // when the detail was last closed.
            detail.answer_input.insert_str(&draft);
        }
        self.detail = Some(detail);
        Ok(())
    }

    fn move_thread_selection(&mut self, delta: i32) {
        let hide_kanban = self.settings.hide_kanban_messages;
        let Some(detail) = self.detail.as_mut() else {
            return;
        };
        let visible: Vec<usize> = detail
            .messages
            .iter()
            .enumerate()
            .filter(|(_, message)| !hide_kanban || !is_kanban_authored(message))
            .map(|(index, _)| index)
            .collect();
        if visible.is_empty() {
            return;
        }
        let next = match detail.thread_selected {
            Some(selected) => {
                let current = visible
                    .iter()
                    .position(|index| *index == selected)
                    .unwrap_or(0);
                visible[(current as i32 + delta).rem_euclid(visible.len() as i32) as usize]
            }
            // No highlight yet: `]` starts at the first message, `[` at the last.
            None if delta > 0 => visible[0],
            None => *visible.last().expect("visible checked non-empty"),
        };
        detail.thread_selected = Some(next);
    }

    /// Toggle `rejected` on the message selected in the thread panel (`[`/`]`
    /// to move the selection), quarantining or restoring it from the supply
    /// chain fed into future agent prompts.
    fn toggle_reject_selected_message(&mut self) -> Result<()> {
        let Some(detail) = self.detail.as_ref() else {
            return Ok(());
        };
        let Some(message) = detail
            .thread_selected
            .and_then(|index| detail.messages.get(index))
        else {
            return Ok(());
        };
        let task_id = detail.task_id.clone();
        let msg_id = message.id.clone();
        let already_rejected = message.status == MessageStatus::Rejected;
        let result = if already_rejected {
            self.ops.unreject_message(&task_id, &msg_id)?
        } else {
            self.ops.reject_message(&task_id, &msg_id)?
        };
        self.status = match result {
            Some(_) if already_rejected => format!("{msg_id} restored"),
            Some(_) => format!("{msg_id} rejected"),
            None => format!("Message {msg_id} not found"),
        };
        self.load_detail(&task_id)?;
        Ok(())
    }

    fn open_new_dialog(&mut self) {
        // New tasks always start in To Do, regardless of which column or
        // task currently has focus, so they're visible to other board users
        // before an agent or human picks them up.
        self.open_new_dialog_with_target(Some(TaskStatus::Todo.as_str().to_string()));
    }

    fn open_new_dialog_with_target(&mut self, target_status: Option<String>) {
        let mut modal = ModalState::new(Modal::NewTask { target_status });
        self.populate_task_form_options(&mut modal, None);
        modal.capture_initial_values();
        self.modal = Some(modal);
    }

    fn open_bulk_confirm(&mut self, action: BulkAction) {
        let status = match action {
            BulkAction::ArchiveAllDone => TaskStatus::Done,
            BulkAction::MarkReviewDone => TaskStatus::Review,
        };
        let task_ids = self
            .board
            .columns
            .iter()
            .find(|column| column.id == status.as_str())
            .map(|column| {
                column
                    .tasks
                    .iter()
                    .map(|task| task.id.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if task_ids.is_empty() {
            self.status = match action {
                BulkAction::ArchiveAllDone => "No Done tasks to archive".to_string(),
                BulkAction::MarkReviewDone => "No Review tasks to mark done".to_string(),
            };
            return;
        }
        self.modal = Some(ModalState::new(Modal::BulkConfirm { action, task_ids }));
    }

    /// Point board focus at `task_id` wherever it currently sits.
    fn focus_task(&mut self, task_id: &str) -> bool {
        let located = (0..self.board.columns.len()).find_map(|column_index| {
            self.visible_tasks_for_column(column_index)
                .iter()
                .position(|task| task.id == task_id)
                .map(|card| (column_index, card))
        });
        let Some((column_index, card)) = located else {
            return false;
        };
        self.focused_column = column_index;
        self.focused_card = card;
        self.ensure_focused_visible();
        true
    }

    fn copy_current_task(&mut self) -> Result<()> {
        let Some(source_id) = self.current_task_id() else {
            return Ok(());
        };
        let Some(copied) = self.ops.copy_task(&source_id)? else {
            self.status = format!("Task {source_id} no longer exists");
            return Ok(());
        };
        self.detail = None;
        self.screen = Screen::Board;
        self.refresh_after_action()?;
        let _ = self.focus_task(&copied.id);
        self.status = format!("Copied {source_id} → {}", copied.id);
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn set_project_store(&mut self, store: ProjectStore) {
        self.store = Some(store);
    }

    #[cfg(test)]
    pub(crate) fn focus_first_question(&mut self) {
        let first = (0..self.board.columns.len()).find_map(|column_index| {
            self.visible_tasks_for_column(column_index)
                .iter()
                .position(|task| task.has_questions)
                .map(|card| (column_index, card))
        });
        if let Some((column_index, card)) = first {
            let task_id = self.visible_tasks_for_column(column_index)[card].id.clone();
            self.screen = Screen::Board;
            self.focused_column = column_index;
            self.focused_card = card;
            self.ensure_focused_visible();
            self.status = format!("Focused {task_id}");
            return;
        }
        self.status = "No tasks have open questions".to_string();
    }

    fn open_edit_dialog(&mut self) {
        let Some(task) = self.current_task() else {
            self.status = "No task selected".to_string();
            return;
        };
        let mut modal = ModalState::for_task(
            Modal::EditTask {
                task_id: task.id.clone(),
            },
            &task,
        );
        self.populate_task_form_options(&mut modal, Some(&task.id));
        modal.capture_initial_values();
        self.modal = Some(modal);
    }

    fn open_settings_dialog(&mut self) {
        let loaded = (|| -> Result<_> {
            let config = self.ops.config.load_fresh()?;
            let raw = self.ops.config.load_raw()?;
            let inherit = self.ops.config.inherit_flags()?;
            Ok((config, raw, inherit))
        })();
        let (config, raw, inherit) = match loaded {
            Ok(loaded) => loaded,
            Err(err) => {
                self.status = format!("Could not load project settings: {err}");
                return;
            }
        };
        // What every group looks like when inherited: shown in place of the
        // project values while its checkbox is ticked.
        let (global, _) = self.ops.config.load_global();
        let global_view =
            resolve_inherited(&raw, &InheritFlags::all(true), &global, &mut Vec::new());
        let mut modal = ModalState::new(Modal::Settings);
        modal.isolation_status = Some(crate::core::vcs::availability(self.ops.work_path()));
        // Decisions tab: the project's rules, their tags, and the stale
        // threshold (global config, loaded below). A load failure leaves
        // the tab empty but must not block the dialog.
        self.reload_decision_rows(&mut modal);
        *modal.title = TextArea::new(vec![sanitize_terminal_text(&tui_string(
            &config.tui,
            "name",
            "Kanban",
        ))]);
        *modal.theme = TextArea::new(vec![
            Theme::normalize_name(&tui_string(&config.tui, "theme", "dark")).to_string(),
        ]);
        modal.follow_hyprland_theme = tui_bool(&config.tui, "follow_hyprland_theme", false);
        *modal.description = super::dialogs::wrapped_description(super::dialogs::lines_or_empty(
            &config.instructions,
        ));
        modal.subagent_instructions = Box::new(super::dialogs::wrapped_description(
            super::dialogs::lines_or_empty(self.ops.subagent_instructions().trim_end()),
        ));
        modal.inherit = inherit;
        modal.global_view = Some(Box::new(global_view));
        modal.settings_base = Some(Box::new(config.clone()));
        modal.decision_stale_threshold = global.decision_stale_days();
        self.fill_settings_form(&mut modal, &config);
        modal.capture_initial_values();
        self.modal = Some(modal);
    }

    /// Load every inheritable group of `config` into the settings form, then
    /// the option lists (which pick their selection from the loaded text).
    fn fill_settings_form(&self, modal: &mut ModalState, config: &BoardConfig) {
        for group in InheritGroup::ALL {
            fill_settings_group(modal, config, group);
        }
        self.populate_settings_form_options(modal);
        // Slot selections need the option list, so they are set after the
        // population above.
        fill_executor_slots(modal, config);
    }

    /// Ticking a group's "Inherit from global" box shows the global values in
    /// its (now read-only) fields. Unticking keeps whatever is shown, so the
    /// global values become the project's starting point.
    fn sync_inherit_checkboxes(&self, modal: &mut ModalState, before: InheritFlags) {
        if !matches!(modal.modal, Modal::Settings) || modal.inherit == before {
            return;
        }
        let Some(view) = modal.global_view.as_deref().cloned() else {
            return;
        };
        let mut refill = false;
        for group in InheritGroup::ALL {
            if modal.inherit.get(group) && !before.get(group) {
                fill_settings_group(modal, &view, group);
                refill = true;
            }
        }
        if refill {
            self.populate_settings_form_options(modal);
            if modal.inherit.get(InheritGroup::Executor) && !before.get(InheritGroup::Executor) {
                fill_executor_slots(modal, &view);
            }
        }
    }

    /// The config a settings dialog's option lists and status lines read:
    /// the edited global sections for Global Settings; for project settings
    /// the config it opened with, with the agent catalog following the
    /// "Inherit default agent" box; the board's effective config otherwise.
    fn modal_config(&self, modal: &ModalState) -> Option<BoardConfig> {
        match modal.modal {
            Modal::GlobalSettings => modal.global_view.as_deref().cloned(),
            Modal::Settings => {
                let Some(base) = modal.settings_base.as_deref() else {
                    return self.ops.config.load().ok();
                };
                let mut config = base.clone();
                if modal.inherit.get(InheritGroup::Agent)
                    && let Some(view) = modal.global_view.as_deref()
                {
                    copy_group(&mut config, view, InheritGroup::Agent);
                }
                Some(config)
            }
            _ => self.ops.config.load().ok(),
        }
    }

    /// Global Settings → Sync: load the page the first time it shows, run
    /// whatever its keys asked for and collect finished background probes.
    fn service_sync_tab(&mut self, modal: &mut ModalState) {
        if !matches!(modal.modal, Modal::GlobalSettings) {
            return;
        }
        let Some(store) = &self.store else {
            return;
        };
        let root = store.root().to_path_buf();
        let sync = &mut modal.sync;
        if !crate::core::sync::enabled(&root) {
            sync.disabled = true;
            sync.view = None;
            sync.request = None;
            return;
        }
        sync.disabled = false;
        sync.poll(
            &root,
            self.settings.refresh_interval,
            modal.settings_tab == SettingsTab::Sync,
        );
        if modal.settings_tab == SettingsTab::Sync
            && sync.view.is_none()
            && sync.notice.is_none()
            && sync.request.is_none()
        {
            sync.request = Some(super::sync_tab::Request::Load);
        }
        if let Some(request) = sync.request.take() {
            sync.execute(&root, request);
        }
    }

    fn open_global_settings_dialog(&mut self) {
        let Some(store) = &self.store else {
            self.status = "Global settings are edited from the projects list".to_string();
            return;
        };
        let config = match store.load_global_config() {
            Ok(config) => config,
            Err(err) => {
                self.status = format!("Could not load global settings: {err}");
                return;
            }
        };
        let view = global_board_view(&config);
        let mut modal = ModalState::new(Modal::GlobalSettings);
        modal.global_view = Some(Box::new(view.clone()));
        modal.escape_to_projects = config.escape_to_projects();
        *modal.archive_retention_days =
            super::dialogs::one_line(&config.archive_retention_days().to_string());
        *modal.decision_stale_days =
            super::dialogs::one_line(&config.decision_stale_days().to_string());
        *modal.project_sort = super::dialogs::one_line(config.project_sort());
        modal.update_check_on_open = config.update_check_on_open();
        *modal.theme = TextArea::new(vec![
            Theme::normalize_name(config.projects_theme()).to_string(),
        ]);
        modal.follow_hyprland_theme = config.projects_follow_hyprland_theme();
        *modal.description = super::dialogs::wrapped_description(super::dialogs::lines_or_empty(
            config.instructions.trim_end(),
        ));
        modal.subagent_instructions = Box::new(super::dialogs::wrapped_description(
            super::dialogs::lines_or_empty(config.subagent_instructions.trim_end()),
        ));
        let hidden = config.hidden_projects();
        let mut rows: Vec<&ProjectRow> = self.projects.iter().collect();
        rows.sort_by_key(|row| row.display_name.to_lowercase());
        modal.project_visibility = rows
            .into_iter()
            .map(|row| super::dialogs::ProjectVisibility {
                id: row.project.id.clone(),
                label: format!("{}  {}", row.display_name, row.project.work_path.display()),
                visible: !hidden.contains(&row.project.id),
            })
            .collect();
        let hidden_limits = config.hidden_limits();
        modal.limits_visibility = crate::core::limits::PROVIDERS
            .into_iter()
            .map(|provider| super::dialogs::ProjectVisibility {
                id: provider.to_string(),
                label: format!("{} {provider}", super::limits::provider_icon(provider)),
                visible: !hidden_limits.iter().any(|name| name == provider),
            })
            .collect();
        // Saved order first (kept even for a backend only some project
        // defines), then every other backend the global view knows.
        let mut backends = config.backend_order();
        for name in view.agents.keys().filter_map(Value::as_str) {
            if !backends.iter().any(|known| known == name) {
                backends.push(name.to_string());
            }
        }
        modal.backend_order = backends;
        modal.hidden_backends = config.hidden_backends();
        // One probe per dialog open, never per frame: the probe shells out to
        // pacman. `Some` means the package manager owns the binary and the
        // dialog shows its upgrade command instead of an "Update now" button.
        modal.update_upgrade_command = update::package_upgrade_command();
        modal.update_check_error = None;
        // Fill the status row in the background if no fresh check exists;
        // the row only ever reads `update::cached()`.
        update::warm_check();
        modal.set_project_sort_options(vec![
            SelectOption {
                label: "By name".to_string(),
                value: Some(crate::core::global::PROJECT_SORT_NAME.to_string()),
            },
            SelectOption {
                label: "Newest first".to_string(),
                value: Some(crate::core::global::PROJECT_SORT_NEWEST.to_string()),
            },
            SelectOption {
                label: "Smart (unread → running → newest)".to_string(),
                value: Some(crate::core::global::PROJECT_SORT_SMART.to_string()),
            },
            SelectOption {
                label: "Smart (unread → running → name)".to_string(),
                value: Some(crate::core::global::PROJECT_SORT_SMART_NAME.to_string()),
            },
        ]);
        let auto = config.auto_mode();
        modal.auto_mode_enabled = auto.enabled;
        modal.auto_mode_arbiter = auto.questions == AutoQuestions::Arbiter;
        *modal.auto_mode_arbiter_timeout =
            super::dialogs::one_line(&auto.arbiter_timeout_secs.to_string());
        *modal.auto_mode_max_resolver_runs =
            super::dialogs::one_line(&auto.max_resolver_runs.to_string());
        modal.set_backend_text_for(
            AgentSlot::Arbiter,
            auto.arbiter_backend.as_deref().unwrap_or(""),
        );
        modal.set_model_text_for(
            AgentSlot::Arbiter,
            auto.arbiter_model.as_deref().unwrap_or(""),
        );
        modal.set_effort_text_for(
            AgentSlot::Arbiter,
            auto.arbiter_effort.as_deref().unwrap_or(""),
        );
        modal.set_agent_text_for(
            AgentSlot::Arbiter,
            auto.arbiter_agent.as_deref().unwrap_or(""),
        );
        self.fill_settings_form(&mut modal, &view);
        modal.capture_initial_values();
        self.modal = Some(modal);
    }

    /// Machine-wide settings from the environment store, applied on top of the
    /// loaded per-project settings. Best effort: an unresolvable or unreadable
    /// store keeps the defaults. Runtime entry points call this so unit tests
    /// that build an [`App`] directly never touch the developer's real store.
    pub fn apply_global_settings(&mut self) {
        if let Ok(store) = ProjectStore::open()
            && let Ok(config) = store.load_global_config()
        {
            self.settings.escape_to_projects = config.escape_to_projects();
            self.settings.project_sort = config.project_sort().to_string();
            self.settings.hidden_projects = config.hidden_projects();
            self.settings.hidden_limits = config.hidden_limits();
            self.settings.backend_order = config.backend_order();
            self.settings.hidden_backends = config.hidden_backends();
            self.token_costs = config.token_costs();
        }
    }

    fn open_move_dialog(&mut self) {
        if let Some(task) = self.current_task() {
            let mut modal = ModalState::new(Modal::MoveTask {
                task_id: task.id.clone(),
            });
            let options = self
                .board
                .columns
                .iter()
                .map(|column| SelectOption {
                    label: format!("{} ({})", column.name, column.id),
                    value: Some(column.id.clone()),
                })
                .collect();
            modal.set_status_options(options, Some(task.status.as_str()));
            modal.capture_initial_values();
            self.modal = Some(modal);
        }
    }

    fn open_continue_dialog(&mut self) -> Result<()> {
        let Some(task) = self.current_task() else {
            return Ok(());
        };
        let runs = crate::core::sync::remote_runs(self.ops.data_root(), &task.id)?;
        let nodes = crate::cli::serve::continuation_nodes(self.ops.data_root())?;
        let source = runs
            .iter()
            .find(|run| run.active())
            .map(|run| run.name.as_str())
            .or_else(|| nodes.first().map(String::as_str));
        let options = nodes
            .iter()
            .filter(|name| Some(name.as_str()) != source)
            .map(|name| SelectOption {
                label: format!("Продолжить на {name}"),
                value: Some(name.clone()),
            })
            .collect();
        let mut modal = ModalState::new(Modal::ContinueTask {
            task_id: task.id.clone(),
        });
        modal.set_status_options(options, None);
        modal.capture_initial_values();
        self.modal = Some(modal);
        Ok(())
    }

    fn continue_on_runner(&mut self, task_id: String, node: String, last_published: bool) {
        if self.launch_busy(&task_id) {
            return;
        }
        self.status = format!("Перенос {task_id} → {node}…");
        self.spawn_launch(Some(task_id.clone()), move |ops| {
            let mut report = LaunchReport {
                refresh: true,
                redraw: true,
                ..Default::default()
            };
            report.status = Some(
                match crate::cli::serve::continue_on_board(
                    ops.data_root(),
                    &task_id,
                    &node,
                    last_published,
                ) {
                    Ok(value)
                        if value["error"]["code"] == "WIP_SOURCE_UNAVAILABLE"
                            && !last_published =>
                    {
                        report.modal = Some(Modal::ContinuePublishedConfirm { task_id, node });
                        "Исходный runner недоступен".into()
                    }
                    Ok(value) if value.get("error").is_some() => format!(
                        "{}: {}",
                        value["error"]["code"].as_str().unwrap_or(""),
                        value["error"]["message"].as_str().unwrap_or("")
                    ),
                    Ok(_) => format!("Продолжено {task_id} на {node}; новая сессия"),
                    Err(e) => e.to_string(),
                },
            );
            report
        });
    }

    fn open_delete_dialog(&mut self) {
        if let Some(task_id) = self.current_task_id() {
            self.modal = Some(ModalState::new(Modal::DeleteConfirm { task_id }));
        }
    }

    fn open_projects_list(&mut self) {
        self.pending_switch = Some(LoopOutcome::ShowProjects {
            return_to: self.project.clone(),
        });
    }

    /// Esc: reopen the board this list was opened from, or quit when the
    /// list is the entry screen (`q` always quits outright).
    fn leave_projects(&mut self) {
        if let Some(project) = self.return_project.clone() {
            self.pending_switch = Some(LoopOutcome::OpenProject(project));
        } else {
            self.request_quit();
        }
    }

    /// Quit, unless a sync is still in flight: then ask first and say how
    /// much is left. The check reads local sync files only.
    fn request_quit(&mut self) {
        let root = self.store.as_ref().map(|store| store.root().to_path_buf());
        match self.sync_board.backlog_now(root.as_deref()) {
            Some((remaining, total)) => {
                self.status = format!("Sync in progress: {remaining} of {total} left");
                self.modal = Some(ModalState::new(Modal::QuitConfirm { remaining, total }));
            }
            None => self.should_quit = true,
        }
    }

    fn open_selected_project(&mut self) {
        let Some(row) = self.selected_project_row() else {
            self.status = "No project selected".to_string();
            return;
        };
        self.pending_switch = Some(LoopOutcome::OpenProject(row.project.clone()));
    }

    /// Show a project's work folder in the desktop file manager, outside the
    /// TUI: the selected row on the projects list, the open board's own work
    /// folder anywhere else. The pinned create-row has no project behind it
    /// yet, so it opens the folder it offers to register.
    fn open_selected_project_folder(&mut self) {
        let path = if self.screen != Screen::Projects {
            self.ops.work_path().to_path_buf()
        } else {
            match self.visible_project_items().get(self.project_selected) {
                Some(ProjectListItem::CreateCwd { path }) => path.clone(),
                Some(ProjectListItem::Project(row)) => row.project.work_path.clone(),
                None => {
                    self.status = "No project selected".to_string();
                    return;
                }
            }
        };
        // Read the override per press rather than caching it: the file is
        // machine-wide and may be edited while the list is open.
        let configured = self
            .store
            .as_ref()
            .and_then(|store| store.load_global_config().ok())
            .and_then(|config| config.file_manager());
        match crate::core::opener::open_folder(&path, configured.as_deref()) {
            Ok(()) => {
                self.status = format!(
                    "Opened {} in the file manager",
                    projects::shorten_path(&path)
                )
            }
            Err(err) => self.status = format!("Could not open the folder: {err}"),
        }
    }

    /// Show the open task's pinned result in the desktop file manager. A pinned
    /// file opens its folder: the file manager is the one opener configured.
    fn open_result_folder(&mut self) {
        let Some(task) = self.current_task() else {
            self.status = "No task selected".to_string();
            return;
        };
        let Some(path) = self.ops.result_path(&task) else {
            self.status = format!(
                "{} has no pinned result (agents pin one with kanban result)",
                task.id
            );
            return;
        };
        let folder = if path.is_file() {
            path.parent().map(Path::to_path_buf).unwrap_or(path)
        } else {
            path
        };
        let configured = self
            .store
            .as_ref()
            .and_then(|store| store.load_global_config().ok())
            .and_then(|config| config.file_manager());
        match crate::core::opener::open_folder(&folder, configured.as_deref()) {
            Ok(()) => {
                self.status = format!(
                    "Opened {} in the file manager",
                    projects::shorten_path(&folder)
                )
            }
            Err(err) => self.status = format!("Could not open the result: {err}"),
        }
    }

    /// Show the folder of the Diff tab's selected file in the desktop file
    /// manager (`Ctrl+O`).
    fn open_diff_file_folder(&mut self) {
        let Some(detail) = self.detail.as_ref() else {
            return;
        };
        let (Some(task), Some(diff)) = (detail.task.as_ref(), detail.diff.diff.as_ref()) else {
            self.status = "No diff to open".to_string();
            return;
        };
        let Some(file) = diff.files.get(detail.diff.selected) else {
            self.status = "No file selected".to_string();
            return;
        };
        let folder = self.ops.diff_file_folder(task, &diff.source, &file.path);
        let configured = self
            .store
            .as_ref()
            .and_then(|store| store.load_global_config().ok())
            .and_then(|config| config.file_manager());
        match crate::core::opener::open_folder(&folder, configured.as_deref()) {
            Ok(()) => {
                self.status = format!(
                    "Opened {} in the file manager",
                    projects::shorten_path(&folder)
                )
            }
            Err(err) => self.status = format!("Could not open the folder: {err}"),
        }
    }

    fn open_new_project_dialog(&mut self) {
        let mut modal = ModalState::new(Modal::NewProject);
        if let Some(path) = &self.create_cwd {
            *modal.description = super::dialogs::one_line(&path.display().to_string());
            *modal.title = super::dialogs::one_line(&projects::default_project_name(path));
        }
        modal.capture_initial_values();
        self.modal = Some(modal);
    }

    fn open_rename_project_dialog(&mut self) {
        let Some(row) = self.selected_project_row() else {
            self.status = "No project selected".to_string();
            return;
        };
        let mut modal = ModalState::new(Modal::RenameProject {
            id: row.project.id.clone(),
        });
        *modal.title = super::dialogs::one_line(&row.display_name);
        modal.capture_initial_values();
        self.modal = Some(modal);
    }

    fn open_set_path_dialog(&mut self) {
        let Some(row) = self.selected_project_row() else {
            self.status = "No project selected".to_string();
            return;
        };
        let mut modal = ModalState::new(Modal::SetProjectPath {
            id: row.project.id.clone(),
        });
        *modal.description = super::dialogs::one_line(&row.project.work_path.display().to_string());
        modal.capture_initial_values();
        self.modal = Some(modal);
    }

    fn open_delete_project_dialog(&mut self) {
        let Some(row) = self.selected_project_row() else {
            self.status = "No project selected".to_string();
            return;
        };
        self.modal = Some(ModalState::new(Modal::DeleteProject {
            id: row.project.id.clone(),
            name: row.display_name.clone(),
            task_count: row.counts.total_tasks(),
        }));
    }

    fn create_cwd_project(&mut self) -> Result<()> {
        let Some(path) = self.create_cwd.clone() else {
            self.status = "Current folder is already a project".to_string();
            return Ok(());
        };
        self.add_and_open_project(&path, None)
    }

    fn add_and_open_project(&mut self, path: &Path, name: Option<&str>) -> Result<()> {
        let Some(store) = self.store.clone() else {
            self.status = "Project store is not available".to_string();
            return Ok(());
        };
        // Registration waits for the store lock, which a backup or a code
        // sync can hold for seconds: a worker waits instead of the UI.
        let job = format!("project {}", path.display());
        if self.launch_busy(&job) {
            return Ok(());
        }
        self.status = format!("Creating project in {}…", path.display());
        let (path, name) = (path.to_path_buf(), name.map(str::to_string));
        self.spawn_launch(Some(job), move |_| {
            let status = match store.add(&path, name.as_deref()) {
                Ok(added) => match Storage::new(&added.project.data_root).init_board() {
                    Ok(()) => {
                        return LaunchReport {
                            open_project: Some(added.project),
                            ..LaunchReport::default()
                        };
                    }
                    Err(err) => format!("Could not initialize board: {err}"),
                },
                Err(err) => format!("Could not add project: {err}"),
            };
            LaunchReport {
                status: Some(status),
                ..LaunchReport::default()
            }
        });
        Ok(())
    }

    fn refresh_projects(&mut self) -> Result<bool> {
        // An action may have changed files while a worker was reading. Do not
        // let that older result overwrite the rename/delete/path change.
        self.project_generation = self.project_generation.wrapping_add(1);
        self.refresh_projects_if_changed()
    }

    /// Returns whether rows were applied in place; a spawned scan reports via
    /// `LaunchDone` instead, so that path needs no frame here.
    fn refresh_projects_if_changed(&mut self) -> Result<bool> {
        let mut applied = self.poll_project_scan();
        let Some(store) = self.store.clone() else {
            return Ok(applied);
        };
        let Some(mut cache) = self.project_cache.take() else {
            return Ok(applied); // Exactly one scan may be in flight.
        };
        let generation = self.project_generation;
        if let Some(wake) = self.launch_wake.clone() {
            self.project_scan = Some(thread::spawn(move || {
                let rows = cache.load(&store);
                let report = ProjectScanReport {
                    cache,
                    rows,
                    generation,
                };
                let _ = wake.send(AppEvent::LaunchDone);
                report
            }));
        } else {
            // Same inline mode as launch workers, for embedded callers/tests.
            let rows = cache.load(&store);
            self.project_cache = Some(cache);
            self.apply_project_rows(rows?);
            applied = true;
        }
        Ok(applied)
    }

    /// Analytics for the detail of `task`: cached while its event log is
    /// unchanged, otherwise computed by a worker while the detail shows the
    /// previous numbers. Inline without a wake channel (embedded callers, tests).
    /// Returns the all-runs totals plus the last session's own numbers (MSG-131).
    fn detail_analytics_for(&mut self, task: &Task) -> (TaskAnalytics, Option<LastSessionStats>) {
        let root = self.ops.data_root().to_path_buf();
        let key = AnalyticsKey {
            task_id: task.id.clone(),
            created_at: task.created_at,
            stamp: stats::events_stamp(&root),
        };
        if let Some((cached, analytics, last_session)) = &self.analytics_cache
            && *cached == key
        {
            return (analytics.clone(), last_session.clone());
        }
        let (id, created_at) = (task.id.clone(), task.created_at);
        let backend = task.agent_backend.clone();
        let compute = move || {
            let mut analytics = stats::task_analytics(&root, &id, created_at);
            let since = chrono::Local
                .from_local_datetime(&created_at)
                .earliest()
                .map_or(0, |at| at.timestamp());
            analytics.limit_shares = limit_share::task_limit_shares(&root, &id, since);
            let last_session = LastSessionStats::load(&root, &id, backend.as_deref());
            (analytics, last_session)
        };
        let Some(wake) = self.launch_wake.clone() else {
            let (analytics, last_session) = compute();
            self.analytics_cache = Some((key, analytics.clone(), last_session.clone()));
            return (analytics, last_session);
        };
        let shown = self
            .detail
            .as_ref()
            .filter(|detail| detail.task_id == task.id)
            .map(|detail| (detail.analytics.clone(), detail.last_session.clone()))
            .unwrap_or_default();
        if !self
            .detail_analytics
            .as_ref()
            .is_some_and(|job| job.key == key)
        {
            // A superseded worker finishes on its own; its result is dropped.
            self.detail_analytics = Some(AnalyticsJob {
                key,
                handle: thread::spawn(move || {
                    let result = compute();
                    let _ = wake.send(AppEvent::LaunchDone);
                    result
                }),
            });
        }
        shown
    }

    /// Applies a finished analytics worker. Returns whether numbers changed.
    fn poll_detail_analytics(&mut self) -> bool {
        if !self
            .detail_analytics
            .as_ref()
            .is_some_and(|job| job.handle.is_finished())
        {
            return false;
        }
        let job = self.detail_analytics.take().expect("finished analytics");
        let Ok((analytics, last_session)) = job.handle.join() else {
            return false;
        };
        if let Some(detail) = self.detail.as_mut()
            && detail.task_id == job.key.task_id
        {
            detail.analytics = analytics.clone();
            detail.last_session = last_session.clone();
        }
        self.analytics_cache = Some((job.key, analytics, last_session));
        true
    }

    /// Applies a finished projects scan. Returns whether rows were applied.
    fn poll_project_scan(&mut self) -> bool {
        if !self
            .project_scan
            .as_ref()
            .is_some_and(|scan| scan.is_finished())
        {
            return false;
        }
        let mut changed = false;
        match self.project_scan.take().expect("finished scan").join() {
            Ok(report) => {
                self.project_cache = Some(report.cache);
                if report.generation == self.project_generation {
                    match report.rows {
                        Ok(rows) => {
                            self.apply_project_rows(rows);
                            changed = true;
                        }
                        Err(err) => self.status = format!("Projects refresh failed: {err}"),
                    }
                }
            }
            Err(_) => {
                self.project_cache = Some(projects::ProjectCache::default());
                self.status = "Projects scan worker crashed".to_string();
                changed = true;
            }
        }
        changed
    }

    fn apply_project_rows(&mut self, rows: Vec<ProjectRow>) {
        let selected = self
            .selected_project_row()
            .map(|row| row.project.id.clone());
        self.projects = rows;
        if let Some(store) = self.store.as_ref()
            && let Ok(cwd) = std::env::current_dir()
        {
            self.create_cwd = projects::cwd_create_path(store, &cwd);
        }
        if let Some(id) = selected
            && let Some(index) = self.visible_project_items().iter().position(
                |item| matches!(item, ProjectListItem::Project(row) if row.project.id == id),
            )
        {
            self.project_selected = index;
        }
        self.clamp_project_selection();
        if self.status == "Loading project counts…" {
            self.status = "Projects".to_string();
        }
    }

    fn clamp_project_selection(&mut self) {
        let len = self.visible_project_items().len();
        if len == 0 {
            self.project_selected = 0;
        } else {
            self.project_selected = self.project_selected.min(len - 1);
        }
    }

    /// Registered projects the list currently leaves out.
    pub fn hidden_project_count(&self) -> usize {
        self.projects
            .iter()
            .filter(|row| self.settings.hidden_projects.contains(&row.project.id))
            .count()
    }

    fn open_answer_dialog(&mut self) -> Result<()> {
        let Some(task_id) = self.current_task_id() else {
            return Ok(());
        };
        let questions = self.ops.list_open_messages(&task_id)?;
        if questions.is_empty() {
            self.status = format!("{task_id} has no open questions");
            return Ok(());
        }
        let choices = questions
            .into_iter()
            .map(|question| QuestionChoice {
                message_id: question.id,
                body: question.body,
                variants: question.variants,
            })
            .collect();
        let mut modal = ModalState::new(Modal::AnswerQuestion {
            task_id,
            questions: choices,
        });
        modal.capture_initial_values();
        self.modal = Some(modal);
        Ok(())
    }

    fn populate_task_form_options(&self, modal: &mut ModalState, edited_task_id: Option<&str>) {
        let Ok(config) = self.ops.config.load() else {
            return;
        };
        modal.permission_choices = std::iter::once(None)
            .chain(config.permission_names().into_iter().map(Some))
            .collect();
        if !modal.permission_choices.contains(&modal.permission) {
            modal.permission_choices.push(modal.permission.clone());
        }
        modal.permission_default = config.default_permission();
        if edited_task_id.is_none() || textarea_text(&modal.role).is_empty() {
            *modal.role = TextArea::new(vec![config.agent_role().as_str().to_string()]);
        }
        if edited_task_id.is_none() || textarea_text(&modal.subagent_model).is_empty() {
            *modal.subagent_model =
                TextArea::new(vec![config.subagent_model().as_str().to_string()]);
        }
        // Task forms lead with a "Default backend" entry (value None) so a
        // task can follow the project's `auto_launch.default_agent` instead
        // of pinning a concrete backend at creation time.
        let default_agent = mapping_str(Some(&config.auto_launch), "default_agent")
            .unwrap_or_else(|| "opencode".to_string());
        let backend_options = std::iter::once(SelectOption {
            label: format!("Default backend ({default_agent})"),
            value: None,
        })
        .chain(
            self.picker_backends(&config, &[modal.backend_text()])
                .into_iter()
                .map(|backend| SelectOption {
                    label: backend.clone(),
                    value: Some(backend),
                }),
        )
        .collect::<Vec<_>>();
        modal.set_backend_options(backend_options);
        self.refresh_backend_options_with_config(modal, &config);
        let mut chain_options = vec![SelectOption {
            label: "No chain".to_string(),
            value: None,
        }];
        // A chain target must still be able to reach Review, so only To Do
        // and In Progress cards are offered: Review/Done/Archive targets have
        // already fired (or never will) and would only invite dead chains.
        let mut tasks = self
            .board
            .columns
            .iter()
            .flat_map(|column| column.tasks.iter())
            .filter(|task| Some(task.id.as_str()) != edited_task_id)
            .filter(|task| matches!(task.status, TaskStatus::Todo | TaskStatus::InProgress))
            .collect::<Vec<_>>();
        tasks.sort_by_key(|task| Reverse(task.created_at));
        chain_options.extend(tasks.into_iter().map(|task| SelectOption {
            label: format!(
                "{} ({})",
                task.id,
                truncate_display(&sanitize_terminal_text(&task.title), 25)
            ),
            value: Some(task.id.clone()),
        }));
        modal.set_chain_options(chain_options);
    }

    /// Configured backend names in the machine-wide picker order
    /// (`tui.backend_order`); backends it does not list keep config order.
    fn ordered_backends(&self, config: &BoardConfig) -> Vec<String> {
        let mut names = config
            .agents
            .keys()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect::<Vec<_>>();
        crate::core::global::order_backends(&mut names, &self.settings.backend_order);
        names
    }

    /// [`Self::ordered_backends`] minus the backends Global Settings hides
    /// (`tui.hidden_backends`). A hidden backend named in `keep` (the
    /// picker's current value) stays listed so hiding it never rewrites an
    /// existing selection.
    fn picker_backends(&self, config: &BoardConfig, keep: &[Option<String>]) -> Vec<String> {
        let mut names = self.ordered_backends(config);
        names.retain(|name| {
            !self.settings.hidden_backends.contains(name)
                || keep.iter().flatten().any(|kept| kept == name)
        });
        names
    }

    /// The `— none —` + `backend/model` option list shared by the six
    /// executor-pool slot selectors. Every configured backend × its models,
    /// annotated with the live provider numbers from the cached limits
    /// snapshot; candidates the gate currently rejects are marked
    /// `(out of quota)`.
    fn executor_pool_options(&self, config: &BoardConfig) -> Vec<SelectOption> {
        let orch = OrchestrationSettings::from_mapping(&config.orchestration);
        let thresholds = &orch.executors.thresholds;
        let snapshot = crate::core::limits::cached();
        let now = chrono::Utc::now().timestamp();
        let mut options = vec![SelectOption {
            label: "— none —".to_string(),
            value: None,
        }];
        // Backends a pool already uses stay listed even when hidden.
        let pooled = orch
            .executors
            .middle
            .iter()
            .chain(&orch.executors.cheap)
            .map(|candidate| candidate.backend.clone())
            .collect::<Vec<_>>();
        for backend in self.picker_backends(config, &pooled) {
            let backend = backend.as_str();
            let backend_settings = config
                .agents
                .get(Value::String(backend.to_string()))
                .and_then(Value::as_mapping);
            for model_option in
                self.backend_model_options(backend, backend_settings, &config.auto_launch)
            {
                let Some(model) = model_option.value.clone() else {
                    continue;
                };
                let key = format!("{backend}/{model}");
                if options
                    .iter()
                    .any(|option| option.value.as_deref() == Some(&key))
                {
                    continue;
                }
                options.push(SelectOption {
                    label: self.annotated_pool_label(&snapshot, backend, &model, thresholds, now),
                    value: Some(key),
                });
            }
        }
        for phase in crate::core::config::CHILD_PHASES {
            if let Some(candidate) = config.child_candidate(phase) {
                let key = candidate_key(&candidate);
                if !options.iter().any(|o| o.value.as_ref() == Some(&key)) {
                    options.push(SelectOption {
                        label: key.clone(),
                        value: Some(key),
                    });
                }
            }
        }
        options
    }

    /// `claude/haiku  5h 66% · 7d 95%` with a muted `(out of quota)` suffix
    /// when the gate rejects the pair right now. Unknown providers show no
    /// annotation.
    fn annotated_pool_label(
        &self,
        snapshot: &Option<std::sync::Arc<LimitsSnapshot>>,
        backend: &str,
        model: &str,
        thresholds: &crate::core::config::PoolThresholds,
        now: i64,
    ) -> String {
        let mut label = format!("{backend}/{model}");
        let Some(provider) = crate::core::limits::provider_for(backend, Some(model)) else {
            return label;
        };
        let Some(limits) = snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.get(provider))
        else {
            return label;
        };
        if !limits.is_ready() {
            return label;
        }
        let windows = limits.live_windows(now);
        if windows.is_empty() {
            return label;
        }
        let mut out_of_quota = false;
        for window in &windows {
            let floor = match window.label.as_str() {
                "5h" => thresholds.five_hour_percent,
                _ => thresholds.week_percent,
            };
            if window.remaining_percent < floor {
                out_of_quota = true;
            }
            label.push_str(&format!(
                "  {} {:.0}%",
                window.label, window.remaining_percent
            ));
        }
        if out_of_quota {
            label.push_str("  (out of quota)");
        }
        label
    }

    /// The resolved cheap-pool order the board would run right now, shown on
    /// the Executor tab: `next: claude/haiku` or the park horizon.
    pub(crate) fn executor_pool_status_line(&self, modal: &ModalState) -> String {
        let Some(config) = self.modal_config(modal) else {
            return String::new();
        };
        let orch = OrchestrationSettings::from_mapping(&config.orchestration);
        let snapshot = crate::core::limits::cached();
        let now = chrono::Utc::now().timestamp();
        match executors::select(&orch.executors, Pool::Cheap, snapshot.as_deref(), now) {
            executors::PoolChoice::Candidate { candidate, index } => format!(
                "next: {} ({} position {})",
                candidate.label(),
                Pool::Cheap.name(),
                index + 1
            ),
            executors::PoolChoice::AllBlocked { wake_at, blocked } => {
                let wake = chrono::DateTime::from_timestamp(wake_at, 0)
                    .map(|dt| timefmt::format(&dt.naive_utc()))
                    .unwrap_or_else(|| "?".to_string());
                format!(
                    "all candidates out of quota — would wait until {wake} ({})",
                    blocked.join(", ")
                )
            }
            executors::PoolChoice::NoPool => "no cheap executor candidates configured".to_string(),
        }
    }

    fn populate_settings_form_options(&self, modal: &mut ModalState) {
        let Some(config) = self.modal_config(modal) else {
            return;
        };
        // Cap-map validation accepts every configured backend, hidden or not.
        modal.configured_backends = self.ordered_backends(&config);
        let backend_options = self
            .picker_backends(&config, &[modal.backend_text()])
            .into_iter()
            .map(|backend| SelectOption {
                label: backend.clone(),
                value: Some(backend),
            })
            .collect::<Vec<_>>();
        modal.set_backend_options(backend_options);
        let default_agent = mapping_str(Some(&config.auto_launch), "default_agent")
            .unwrap_or_else(|| "opencode".to_string());
        for slot in [
            AgentSlot::Designer,
            AgentSlot::Promptmax,
            AgentSlot::Reviewer,
            AgentSlot::Arbiter,
        ] {
            let role_backends = std::iter::once(SelectOption {
                label: format!("Default backend ({default_agent})"),
                value: None,
            })
            .chain(
                self.picker_backends(&config, &[modal.backend_text_for(slot)])
                    .into_iter()
                    .map(|backend| SelectOption {
                        label: backend.clone(),
                        value: Some(backend),
                    }),
            )
            .collect::<Vec<_>>();
            modal.set_backend_options_for(slot, role_backends);
        }
        modal.set_reviewer_on_changes_options(vec![
            SelectOption {
                label: "Stay in Progress (re-queue)".to_string(),
                value: Some("in_progress".to_string()),
            },
            SelectOption {
                label: "Move to To Do".to_string(),
                value: Some("todo".to_string()),
            },
        ]);
        modal.set_theme_options(
            BUILTIN_THEMES
                .iter()
                .map(|(label, value)| SelectOption {
                    label: (*label).to_string(),
                    value: Some((*value).to_string()),
                })
                .collect(),
        );
        modal.set_executor_slot_options(self.executor_pool_options(&config));
        modal.set_task_sort_options(vec![
            SelectOption {
                label: "Task number up".to_string(),
                value: Some(TASK_SORT_NUMBER.to_string()),
            },
            SelectOption {
                label: "Task number down".to_string(),
                value: Some(TASK_SORT_NUMBER_DESC.to_string()),
            },
            SelectOption {
                label: "Updated (oldest first)".to_string(),
                value: Some(TASK_SORT_UPDATED_ASC.to_string()),
            },
            SelectOption {
                label: "Updated (newest first)".to_string(),
                value: Some(TASK_SORT_UPDATED_DESC.to_string()),
            },
            SelectOption {
                label: "Updated (newest chains first)".to_string(),
                value: Some(TASK_SORT_UPDATED_CHAINS.to_string()),
            },
        ]);
        self.refresh_backend_options_with_config(modal, &config);
    }

    fn recover_current_task(&mut self) -> Result<()> {
        // On an archived task `u` means restore (same key as in the Archive
        // list), which goes through its own confirmation.
        if self
            .current_task()
            .is_some_and(|task| task.status == TaskStatus::Archive)
        {
            self.open_restore_confirm();
            return Ok(());
        }
        let Some(task_id) = self.current_task_id() else {
            return Ok(());
        };
        let Some(_) = self.ops.recover_task(&task_id)? else {
            self.status = format!("Task {task_id} not found");
            return Ok(());
        };
        self.refresh_after_action()?;
        self.status = format!("Task {task_id} recovered to To Do");
        Ok(())
    }

    /// The human "Run" action: queue the task for the dispatcher and pump the
    /// queue once immediately, so an idle board still starts the task on the
    /// spot while a full board parks it with the `⏸ queued` badge. When the
    /// queue could never drain (queue or auto-launch disabled) fall back to
    /// the direct launch instead of stranding the task forever.
    fn run_current_task(&mut self) -> Result<()> {
        let Some(task_id) = self.current_task_id() else {
            self.status = "No task selected".to_string();
            return Ok(());
        };
        if !self.ops.queue_can_dispatch()? {
            return self.run_current_task_now_with_suffix(" (queue is off — started directly)");
        }
        if self.launch_busy(&task_id) {
            return Ok(());
        }
        let from_detail = self.leave_detail_for_launch(&task_id)?;
        self.request_full_redraw();
        self.status = format!("Queued {task_id} — dispatching…");
        // The pump below replaces the tick's next one.
        self.last_queue_dispatch = Some(Instant::now());
        self.show_starting(&task_id);
        // The runner check opens the sync journal and queueing takes the
        // board lock, which sync and WIP publication can hold for seconds;
        // on the worker that wait never freezes the UI.
        self.spawn_launch(Some(task_id.clone()), move |ops| {
            let mut report =
                match crate::cli::serve::remote_runner_on_board(ops.data_root(), &task_id) {
                    Ok(Some(_)) => runner_launch(ops, &task_id, None, false, from_detail),
                    Ok(None) => queued_launch(ops, &task_id, from_detail),
                    Err(err) => LaunchReport {
                        status: Some(err.to_string()),
                        refresh: true,
                        redraw: true,
                        ..LaunchReport::default()
                    },
                };
            report.settle = vec![task_id];
            report
        });
        Ok(())
    }

    /// The direct-launch path behind `F` (and the queue-disabled fallback):
    /// the old `r` behavior of starting an agent right away.
    fn run_current_task_now(&mut self) -> Result<()> {
        self.run_current_task_now_with_suffix("")
    }

    fn run_current_task_now_with_suffix(&mut self, suffix: &str) -> Result<()> {
        let Some(task_id) = self.current_task_id() else {
            self.status = "No task selected".to_string();
            return Ok(());
        };
        if self.launch_busy(&task_id) {
            return Ok(());
        }
        let from_detail = self.leave_detail_for_launch(&task_id)?;
        self.request_full_redraw();
        self.status = format!("Starting {task_id}…");
        self.show_starting(&task_id);
        let suffix = suffix.to_string();
        self.spawn_launch(Some(task_id.clone()), move |ops| {
            let mut report =
                match crate::cli::serve::remote_runner_on_board(ops.data_root(), &task_id) {
                    Ok(Some(_)) => runner_launch(ops, &task_id, None, false, from_detail),
                    Ok(None) => direct_launch(ops, &task_id, &suffix, from_detail),
                    Err(err) => LaunchReport {
                        status: Some(err.to_string()),
                        refresh: true,
                        redraw: true,
                        ..LaunchReport::default()
                    },
                };
            report.settle = vec![task_id];
            report
        });
        Ok(())
    }

    /// A launch moves the card to In Progress at once, shown queued until
    /// the worker's report brings the real run state.
    fn show_starting(&mut self, task_id: &str) {
        let elsewhere = self
            .board
            .columns
            .iter()
            .flat_map(|column| &column.tasks)
            .any(|task| task.id == task_id && task.status != TaskStatus::InProgress);
        if elsewhere {
            self.show_moved(&[task_id.to_string()], TaskStatus::InProgress.as_str());
            let _ = self.focus_task(task_id);
        }
    }

    /// Close the detail screen showing `task_id` before its launch goes to a
    /// worker, landing on the board with the card focused: the launch can
    /// take seconds, and its queued/running progress belongs on the board,
    /// not on a detail window that looks frozen meanwhile. Returns whether
    /// the detail was open, so the report can refocus the moved card.
    fn leave_detail_for_launch(&mut self, task_id: &str) -> Result<bool> {
        let open = self.screen == Screen::Detail
            && self
                .detail
                .as_ref()
                .is_some_and(|detail| detail.task_id == task_id);
        if !open {
            return Ok(false);
        }
        self.return_screen = Screen::Board;
        self.close_detail()?;
        let _ = self.focus_task(task_id);
        Ok(true)
    }

    fn run_on_runner(
        &mut self,
        task_id: &str,
        runner: Option<crate::core::sync::NodeRole>,
        queue: bool,
    ) -> Result<()> {
        if self.launch_busy(task_id) {
            return Ok(());
        }
        let task_id = task_id.to_owned();
        let from_detail = self.leave_detail_for_launch(&task_id)?;
        self.status = format!("Starting {task_id}…");
        self.spawn_launch(Some(task_id.clone()), move |ops| {
            runner_launch(ops, &task_id, runner, queue, from_detail)
        });
        Ok(())
    }

    /// Enqueue (`true`) or dequeue (`false`) the current task. The detail
    /// view stays open; nothing launches either way.
    fn queue_current_task(&mut self, enqueue: bool) -> Result<()> {
        let Some(task_id) = self.current_task_id() else {
            self.status = "No task selected".to_string();
            return Ok(());
        };
        let result = if enqueue {
            self.ops.enqueue_task(&task_id)
        } else {
            self.ops.dequeue_task(&task_id)
        };
        match result {
            Ok(Some(_)) => {
                self.status = if enqueue {
                    format!("Queued {task_id} — the dispatcher starts it when a slot frees")
                } else {
                    format!("{task_id} taken out of the queue — r runs it immediately")
                };
            }
            Ok(None) => self.status = format!("Task {task_id} not found"),
            Err(err) => self.status = err.to_string(),
        }
        self.refresh_after_action()
    }

    fn revoke_current_task(&mut self) -> Result<()> {
        let Some(task) = self.current_task() else {
            self.status = "No task selected".to_string();
            return Ok(());
        };
        if task.status != TaskStatus::InProgress {
            self.status = format!("{} is not In Progress", task.id);
            return Ok(());
        }
        let task_id = task.id.clone();
        let expected_session = task.session.clone();
        self.request_full_redraw();
        let revoked = match self
            .ops
            .revoke_in_progress_task(&task_id, expected_session.as_deref())
        {
            Ok(Some(task)) => Some(task),
            Ok(None) => None,
            Err(err) => {
                self.refresh_after_action()?;
                self.status = err.to_string();
                return Ok(());
            }
        };
        self.refresh_after_action()?;
        self.status = match revoked {
            Some(task) if task.run_phase == Some(RunPhase::Queued) && task.session.is_none() => {
                format!("Revoked and queued {task_id}")
            }
            Some(_) => format!("Revoked and woke {task_id}"),
            None => format!("Revoke of {task_id} was not started"),
        };
        Ok(())
    }

    fn approve_current_task(&mut self) -> Result<()> {
        let Some(task) = self.current_task() else {
            self.status = "No task selected".to_string();
            return Ok(());
        };
        if task.status != TaskStatus::Review {
            self.status = format!("{} is not in Review", task.id);
            return Ok(());
        }
        let task_id = task.id.clone();
        if self.launch_busy(&task_id) {
            return Ok(());
        }
        // Done cleanup removes the worktree and branch: seconds of git on a
        // big repository, so the card moves now and the worker catches up.
        self.status = format!("Approved {task_id} → Done");
        self.show_moved(std::slice::from_ref(&task_id), TaskStatus::Done.as_str());
        self.spawn_board_write(vec![task_id.clone()], move |ops| {
            ops.move_task(&task_id, TaskStatus::Done.as_str(), false)?;
            Ok(None)
        });
        Ok(())
    }

    fn rerun_current_task(&mut self) -> Result<()> {
        let Some(task) = self.current_task() else {
            self.status = "No task selected".to_string();
            return Ok(());
        };
        if self.launch_busy(&task.id) {
            return Ok(());
        }
        let from_review = task.status == TaskStatus::Review;
        let remote =
            self.board.remote_runs.contains_key(&task.id) || !self.ops.owns_queued_run(&task)?;
        // Same hard fallback as `r`: never park a re-run in a queue nothing
        // can drain (queue or auto-launch switched off) — start it directly.
        let mode = if self.ops.queue_can_dispatch()? {
            RunMode::Queued
        } else {
            RunMode::Immediate
        };
        match task.status {
            TaskStatus::Review => self.save_visible_review_edits_before_rerun(&task)?,
            TaskStatus::InProgress => {}
            _ => {
                self.status = format!("{} can be re-run only from Review or In Progress", task.id);
                return Ok(());
            }
        }
        // Leave the Review window before the slow re-run so its progress
        // (queued, running) shows on the board, not on a stale detail.
        // In-Progress re-runs keep the window open.
        if from_review {
            self.leave_detail_for_launch(&task.id)?;
        }
        self.request_full_redraw();
        if mode == RunMode::Queued {
            self.last_queue_dispatch = Some(Instant::now());
        }
        self.status = format!("Re-running {}…", task.id);
        let task_id = task.id;
        self.spawn_launch(Some(task_id.clone()), move |ops| {
            let rerun = if from_review {
                ops.rerun_review_task(&task_id, None, mode)
            } else {
                ops.rerun_in_progress_task(&task_id, None, mode)
            };
            let reran = match rerun {
                Ok(task) => task.is_some(),
                Err(err) => {
                    return LaunchReport {
                        status: Some(err.to_string()),
                        refresh: true,
                        redraw: true,
                        ..LaunchReport::default()
                    };
                }
            };
            rerun_launch_report(ops, &task_id, reran, from_review, remote, mode)
        });
        Ok(())
    }

    fn save_visible_review_edits_before_rerun(&self, task: &Task) -> Result<()> {
        if self.screen != Screen::Detail {
            return Ok(());
        }
        let Some(detail) = self.detail.as_ref() else {
            return Ok(());
        };
        if detail.task_id != task.id || !detail.edits_editable() {
            return Ok(());
        }
        let text = detail.review_edits.lines().join("\n");
        if text != task.review_edits {
            self.ops.set_review_edits(&task.id, &text)?;
        }
        Ok(())
    }

    fn open_add_message_dialog(&mut self) {
        if let Some(task_id) = self.current_task_id() {
            let mut modal = ModalState::new(Modal::AddMessage { task_id });
            modal.capture_initial_values();
            self.modal = Some(modal);
        } else {
            self.status = "No task selected".to_string();
        }
    }

    fn open_revert_dialog(&mut self) {
        let Some(task_id) = self.current_task_id() else {
            self.status = "No task selected".to_string();
            return;
        };
        if !self.ops.task_has_backups(&task_id) {
            self.status = format!("{task_id} has no backups to revert from");
            return;
        }
        self.modal = Some(ModalState::new(Modal::RevertConfirm { task_id }));
    }

    fn open_archive(&mut self) -> Result<()> {
        self.refresh_archived_tasks()?;
        self.archive_selected = 0;
        self.screen = Screen::Archive;
        self.status = format!("Archive: {} tasks", self.filtered_archived_tasks().len());
        Ok(())
    }

    fn open_sessions(&mut self) -> Result<()> {
        self.refresh_active_sessions()?;
        self.session_selected = 0;
        self.screen = Screen::Sessions;
        Ok(())
    }

    fn selected_session_id(&self) -> Option<String> {
        self.filtered_active_sessions()
            .get(self.session_selected)
            .map(|active_session| active_session.session.id.clone())
    }

    fn open_kill_confirm(&mut self) {
        match self.selected_session_id() {
            Some(session_id) => {
                self.modal = Some(ModalState::new(Modal::KillSessionConfirm { session_id }));
            }
            None => self.status = "No session selected".to_string(),
        }
    }

    fn open_stop_confirm(&mut self) {
        if let Some(task) = self.current_task()
            && self.board.remote_runs.contains_key(&task.id)
        {
            self.modal = Some(ModalState::new(Modal::StopTaskConfirm { task_id: task.id }));
            return;
        }
        let session_id = self.current_task().and_then(|task| {
            if self.task_can_stop(&task) {
                task.session.clone()
            } else {
                None
            }
        });
        match session_id {
            Some(session_id) => {
                self.modal = Some(ModalState::new(Modal::KillSessionConfirm { session_id }));
            }
            None => self.status = "No running session to stop".to_string(),
        }
    }

    fn open_log_view(&mut self) {
        if self.screen != Screen::Sessions
            && let Some(task) = self.current_task()
            && let Ok(run) = crate::core::runner_log::latest_run(self.ops.data_root(), &task.id)
            && crate::core::sync::store_for_board(self.ops.data_root())
                .and_then(|store| crate::core::sync::Journal::open(store).ok())
                .is_some_and(|journal| run.node_id != journal.node.node_id)
        {
            self.log_view = Some(LogViewState {
                session_id: format!("{} on {}", task.id, run.name),
                lines: vec!["Loading remote log…".into()],
                scroll: 0,
                max_scroll: u16::MAX,
                follow: true,
                return_screen: self.screen,
                remote: Some(RemoteLog {
                    task: task.id,
                    node: run.node_id.clone(),
                    name: run.name.clone(),
                    last_poll: None,
                    pending: None,
                }),
            });
            self.screen = Screen::LogView;
            self.refresh_log_view();
            return;
        }
        if self.screen != Screen::Sessions
            && let Some(task) = self.current_task()
        {
            if let Some(session) = task.session {
                let return_screen = self.screen;
                self.open_log_view_for(session);
                if let Some(log) = self.log_view.as_mut() {
                    log.return_screen = return_screen;
                }
            } else {
                self.status = format!("No run log recorded for {}", task.id);
            }
            return;
        }
        let Some(session_id) = self.selected_session_id() else {
            self.status = "No session selected".to_string();
            return;
        };
        self.open_log_view_for(session_id);
    }

    /// Open the follow-mode log pager for an explicit session id (used by the
    /// unified open action for background agents that have no tmux host).
    fn open_log_view_for(&mut self, session_id: String) {
        self.log_view = Some(LogViewState {
            lines: load_log_tail(self.ops.data_root(), &session_id),
            session_id: session_id.clone(),
            scroll: 0,
            // The real bound is known only at render time; follow mode pins
            // the first frame to the bottom regardless.
            max_scroll: u16::MAX,
            follow: true,
            return_screen: Screen::Sessions,
            remote: None,
        });
        self.screen = Screen::LogView;
        self.status = format!("Log of {session_id}");
    }

    /// Refreshes the pager tail (log writes bypass the fs watcher). Returns
    /// whether the shown lines or its caption changed.
    fn refresh_log_view(&mut self) -> bool {
        let mut changed = false;
        if let Some(log) = self.log_view.as_mut() {
            if let Some(remote) = log.remote.as_mut() {
                if let Some(pending) = remote.pending.as_ref() {
                    let result = pending.lock().unwrap_or_else(|e| e.into_inner()).try_recv();
                    match result {
                        Ok(Ok(snapshot)) => {
                            log.lines = snapshot.text.lines().map(sanitize_terminal_text).collect();
                            let age = chrono::Utc::now().timestamp_millis().max(0) as u64;
                            log.session_id = format!(
                                "{} on {} · {}s ago",
                                remote.task,
                                remote.name,
                                age.saturating_sub(snapshot.at_ms) / 1000
                            );
                            remote.pending = None;
                            changed = true;
                        }
                        Ok(Err(error)) => {
                            self.status = error.to_string();
                            remote.pending = None;
                            changed = true;
                        }
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => remote.pending = None,
                        Err(std::sync::mpsc::TryRecvError::Empty) => {}
                    }
                }
                if remote.pending.is_none()
                    && remote
                        .last_poll
                        .is_none_or(|last| last.elapsed() >= Duration::from_secs(1))
                {
                    let (tx, rx) = std::sync::mpsc::channel();
                    let (board, task, node) = (
                        self.ops.data_root().to_path_buf(),
                        remote.task.clone(),
                        remote.node.clone(),
                    );
                    remote.pending = Some(Arc::new(Mutex::new(rx)));
                    remote.last_poll = Some(Instant::now());
                    std::thread::spawn(move || {
                        let _ = tx.send(crate::cli::serve::remote_log(&board, &task, &node));
                    });
                }
            } else {
                let fresh = load_log_tail(self.ops.data_root(), &log.session_id);
                if fresh != log.lines {
                    log.lines = fresh;
                    changed = true;
                }
            }
        }
        changed
    }

    /// Open the read-only text pager over the task's most recent assembled
    /// prompt dump. No-op with a status hint when the task has never launched.
    fn open_prompt_view(&mut self) -> Result<()> {
        let Some(task) = self.current_task() else {
            self.status = "No task selected".to_string();
            return Ok(());
        };
        let Some(prompt) = self.ops.task_prompt(&task) else {
            self.status = format!("No prompt recorded for {}", task.id);
            return Ok(());
        };
        self.open_text_view(format!("Prompt · {}", task.id), &prompt, Screen::Detail);
        Ok(())
    }

    /// Open the read-only text pager over this task's input-provenance — the
    /// files each agent run actually read and wrote, plus URLs and MCP calls.
    /// This is telemetry kept out of the thread; the popup is its only home.
    fn open_context_view(&mut self) -> Result<()> {
        let Some(task) = self.current_task() else {
            self.status = "No task selected".to_string();
            return Ok(());
        };
        let body = self
            .detail
            .as_ref()
            .map(|detail| provenance::render_manifests(&detail.provenance))
            .unwrap_or_default();
        if body.trim().is_empty() {
            self.status = format!("No inputs recorded for {}", task.id);
            return Ok(());
        }
        self.open_text_view(
            format!("Inputs (provenance) · {}", task.id),
            &body,
            Screen::Detail,
        );
        Ok(())
    }

    /// One-screen summary for the selected session (Sessions view `i`): elapsed
    /// time, live tokens/cost, todo progress, last activity, and the input
    /// provenance harvested so far. Read-only; reuses the text pager.
    fn open_session_info(&mut self) -> Result<()> {
        let Some(active) = self
            .filtered_active_sessions()
            .get(self.session_selected)
            .cloned()
        else {
            self.status = "No session selected".to_string();
            return Ok(());
        };
        let session = &active.session;
        let progress = &active.progress;
        let mut lines: Vec<String> = Vec::new();
        lines.push(format!("Session: {}", session.id));
        lines.push(format!("Task:    {}", active.task_label));
        lines.push(format!("State:   {:?}", active.state));
        let elapsed = (timefmt::now() - session.started_at).num_seconds().max(0);
        lines.push(format!(
            "Started: {}  (elapsed {})",
            timefmt::format(&session.started_at),
            format_elapsed(elapsed),
        ));
        match progress.tokens {
            Some(tokens) => lines.push(format!("Tokens:  {tokens}")),
            None => lines.push("Tokens:  unknown".to_string()),
        }
        if let Some(cost) = progress.cost_usd {
            lines.push(format!("Cost:    ${cost:.4}"));
        }
        if let Some((done, total)) = progress.todos() {
            lines.push(format!("Todos:   {done}/{total} completed"));
        }
        if let Some(activity) = progress.last_activity.as_deref() {
            lines.push(format!("Last:    {activity}"));
        }
        let manifest = provenance::load_manifest(&self.ops.storage.provenance_dir, &session.id);
        if let Some(manifest) = manifest {
            lines.push(String::new());
            lines.push("Inputs (provenance so far):".to_string());
            lines.push(provenance::render_manifests(std::slice::from_ref(
                &manifest,
            )));
        }
        self.open_text_view(
            format!("Session · {}", session.id),
            &lines.join("\n"),
            Screen::Sessions,
        );
        Ok(())
    }

    /// Open the read-only usage-stats report (Projects screen `S`): tokens and
    /// time spent, broken down by backend/model/project, across every
    /// registered project — the app collects this itself from state
    /// transitions it already drives, never from agent-reported prose. Reuses
    /// the text pager; `Screen::Projects` is the only place with no single
    /// project in context, matching where the report aggregates from.
    fn open_stats_view(&mut self) -> Result<()> {
        // The Projects screen has no single board in context, so the sample
        // cap is the built-in default rather than one project's config.
        let samples =
            usize::try_from(Config::default_threshold("stats_issue_samples")?).map_err(|_| {
                KanbanError::Invalid("stats_issue_samples must be a non-negative integer".into())
            })?;
        let entries = match &self.store {
            Some(store) => stats::collect_store_entries_from(store)?,
            None => stats::collect_store_entries()?,
        };
        let incomplete = stats::incomplete_summary(&entries);
        let title = if incomplete.is_some() {
            "Stats · incomplete data".to_string()
        } else {
            "Stats".to_string()
        };
        let costs = match &self.store {
            Some(store) => store
                .load_global_config()
                .map(|config| config.token_costs())
                .unwrap_or_else(|_| self.token_costs.clone()),
            None => crate::core::project::ProjectStore::open()
                .and_then(|store| store.load_global_config())
                .map(|config| config.token_costs())
                .unwrap_or_else(|_| self.token_costs.clone()),
        };
        let report = stats::render_report(&entries, timefmt::now(), samples, &costs);
        self.open_text_view(title, &report, Screen::Projects);
        if let Some(summary) = incomplete {
            self.status = summary;
        }
        Ok(())
    }

    fn open_text_view(&mut self, title: String, body: &str, return_to: Screen) {
        self.status = title.clone();
        self.text_view_return = return_to;
        self.text_view = Some(TextViewState {
            title,
            lines: body.lines().map(str::to_string).collect(),
            scroll: 0,
            // The real bound is known only at render time.
            max_scroll: u16::MAX,
        });
        self.screen = Screen::TextView;
    }

    /// Text-pager keys: scroll around the captured block, `q`/`Esc` back to the
    /// detail view it was opened from.
    fn handle_text_view_key(&mut self, key: KeyEvent) -> Result<()> {
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => {
                self.text_view = None;
                self.screen = self.text_view_return;
                if self.screen == Screen::Sessions {
                    self.refresh_active_sessions()?;
                }
            }
            KeyCode::Up => self.scroll_text_view(-self.arrow_scroll_step(&key)),
            KeyCode::Down => self.scroll_text_view(self.arrow_scroll_step(&key)),
            KeyCode::PageUp => self.scroll_text_view(-10),
            KeyCode::PageDown => self.scroll_text_view(10),
            KeyCode::Home => {
                if let Some(view) = self.text_view.as_mut() {
                    view.scroll = 0;
                }
            }
            KeyCode::End => {
                if let Some(view) = self.text_view.as_mut() {
                    view.scroll = view.max_scroll;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn scroll_text_view(&mut self, delta: i32) {
        if let Some(view) = self.text_view.as_mut() {
            if delta < 0 {
                view.scroll = view.scroll.saturating_sub(delta.unsigned_abs() as u16);
            } else {
                view.scroll = view
                    .scroll
                    .saturating_add(delta as u16)
                    .min(view.max_scroll);
            }
        }
    }

    /// Shared arrow step for board cards, thread rows and text-pager rows:
    /// Ctrl moves x10, Shift x3, plain arrows x1; Ctrl takes precedence.
    fn arrow_scroll_step(&self, key: &KeyEvent) -> i32 {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            10
        } else if key.modifiers.contains(KeyModifiers::SHIFT) {
            3
        } else {
            1
        }
    }

    fn open_session_task_detail(&mut self) -> Result<()> {
        let Some(task_id) = self
            .filtered_active_sessions()
            .get(self.session_selected)
            .map(|active_session| active_session.session.task_id.clone())
        else {
            self.status = "No session selected".to_string();
            return Ok(());
        };
        if self.ops.get_task(&task_id)?.is_none() {
            self.status = format!("Task {task_id} not found");
            return Ok(());
        }
        self.load_detail(&task_id)?;
        self.return_screen = Screen::Sessions;
        self.screen = Screen::Detail;
        Ok(())
    }

    fn open_restore_confirm(&mut self) {
        let task_id = if self.screen == Screen::Archive {
            self.filtered_archived_tasks()
                .get(self.archive_selected)
                .map(|task| task.id.clone())
        } else {
            self.current_task()
                .filter(|task| task.status == TaskStatus::Archive)
                .map(|task| task.id)
        };
        match task_id {
            Some(task_id) => self.modal = Some(ModalState::new(Modal::RestoreConfirm { task_id })),
            None => self.status = "No archived task selected".to_string(),
        }
    }

    fn refresh_active_sessions(&mut self) -> Result<()> {
        let heartbeat_timeout = self.ops.config.get_threshold("session_heartbeat_timeout")?;
        self.active_sessions = SessionManager::new(self.ops.data_root())
            .list_sessions_with_state(heartbeat_timeout)
            .into_iter()
            .map(|(session, state)| {
                let task = self.ops.get_task(&session.task_id).ok().flatten();
                // A subagent's sessions are listed under its parent's.
                let parent = task
                    .as_ref()
                    .filter(|task| task.is_subagent())
                    .and_then(|task| task.parent_task.clone());
                let task_label = task
                    .as_ref()
                    .map(|task| match &parent {
                        Some(_) => format!("└ {} {}", task.id, task.title),
                        None => format!("{} {}", task.id, task.title),
                    })
                    .or_else(|| {
                        session
                            .name
                            .as_ref()
                            .map(|name| format!("{} {}", session.task_id, name))
                    })
                    .unwrap_or_else(|| session.task_id.clone());
                let backend = task
                    .as_ref()
                    .and_then(|task| task.agent_backend.as_deref())
                    .unwrap_or("claude");
                let progress =
                    telemetry::read_session_progress(self.ops.data_root(), &session.id, backend);
                let token_display = progress
                    .tokens
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| "unknown".to_string());
                ActiveSession {
                    session,
                    state,
                    task_label,
                    token_display,
                    progress,
                    parent,
                }
            })
            .collect();
        // Directory order is arbitrary; keep the list stable across refreshes
        // so the selection doesn't jump. A subagent's sessions follow its
        // parent's latest session — the run that spawned them — or sort by
        // the parent id when the parent has none listed.
        let mut first_of_task: HashMap<String, String> = HashMap::new();
        for active in &self.active_sessions {
            let entry = first_of_task
                .entry(active.session.task_id.clone())
                .or_insert_with(|| active.session.id.clone());
            if active.session.id > *entry {
                *entry = active.session.id.clone();
            }
        }
        let group = |active: &ActiveSession| match &active.parent {
            Some(parent) => (
                first_of_task
                    .get(parent)
                    .cloned()
                    .unwrap_or_else(|| parent.clone()),
                1,
            ),
            None => (active.session.id.clone(), 0),
        };
        self.active_sessions
            .sort_by(|a, b| (group(a), &a.session.id).cmp(&(group(b), &b.session.id)));
        self.session_selected = self
            .session_selected
            .min(self.active_sessions.len().saturating_sub(1));
        Ok(())
    }

    /// Rebuild the board snapshot (reusing unchanged task files) and take
    /// the archive from the same read.
    fn reload_board(&mut self) -> Result<()> {
        self.board = BoardSnapshot::load_reusing(&self.ops, Some(&self.board))?;
        self.board_generation = self.board_generation.wrapping_add(1);
        self.archived_tasks = std::mem::take(&mut self.board.archived);
        self.overlay_pending_moves();
        self.clamp_archive_selection();
        Ok(())
    }

    pub fn refresh_archived_tasks(&mut self) -> Result<()> {
        self.archived_tasks = self.ops.list_archived_tasks(None)?;
        self.clamp_archive_selection();
        Ok(())
    }

    fn clamp_archive_selection(&mut self) {
        self.archive_selected = self
            .archive_selected
            .min(self.filtered_archived_tasks().len().saturating_sub(1));
    }

    fn handle_search_key(&mut self, key: KeyEvent) -> Result<()> {
        match key.code {
            KeyCode::Esc => {
                self.clear_search();
                self.search.active = false;
            }
            KeyCode::Enter => {
                self.search.active = false;
                self.reset_search_selection();
            }
            _ => {
                input_single_line(&mut self.search.query, key);
                self.reset_search_selection();
            }
        }
        Ok(())
    }

    fn clear_search(&mut self) {
        self.search.query = TextArea::new(vec![String::new()]);
        self.reset_search_selection();
    }

    fn reset_search_selection(&mut self) {
        match self.screen {
            Screen::Board => {
                self.focused_card = 0;
                self.clamp_focus();
            }
            Screen::Sessions => self.session_selected = 0,
            Screen::Archive => self.archive_selected = 0,
            Screen::Detail | Screen::LogView | Screen::TextView | Screen::Help | Screen::Trash => {}
            Screen::Projects => self.project_selected = 0,
        }
    }

    fn input_review_edits(&mut self, key: KeyEvent) {
        let Some(detail) = self.detail.as_mut() else {
            return;
        };
        if apply_word_edit(&mut detail.review_edits, key) {
            return;
        }
        input_multiline(&mut detail.review_edits, key);
    }

    /// Ctrl+V in the review editor with an image on the clipboard: attach it
    /// the same way the Description field does, so screenshots reach the
    /// re-run as feedback.
    fn paste_review_image(&mut self) {
        let Some(detail) = self.detail.as_ref() else {
            return;
        };
        if !detail.edits_editable() {
            self.status =
                "Review edits can be changed only while the task is in Review".to_string();
            return;
        }
        match image::paste_image_markdown(self.ops.data_root()) {
            Ok(markdown) => {
                if let Some(detail) = self.detail.as_mut() {
                    detail.review_edits.insert_str(&markdown);
                }
                self.status = "Image attached to review edits".to_string();
            }
            Err(err) => self.status = format!("Image paste failed: {err}"),
        }
    }

    /// Persist the review-edits buffer. Saving no longer re-runs the agent —
    /// re-running is its own action (`UiAction::Rerun`, Ctrl+R or the
    /// action-bar button), which folds the saved edits into the thread.
    fn save_review_edits(&mut self) -> Result<()> {
        let Some(detail) = self.detail.as_ref() else {
            return Ok(());
        };
        if !detail.edits_editable() {
            self.status =
                "Review edits can be changed only while the task is in Review".to_string();
            return Ok(());
        }
        let text = detail.review_edits.lines().join("\n");
        let task_id = detail.task_id.clone();
        self.ops.set_review_edits(&task_id, &text)?;
        self.refresh_after_action()?;
        self.status = format!("Saved review edits for {task_id}");
        Ok(())
    }

    fn request_full_redraw(&mut self) {
        self.pending_full_redraw = true;
    }

    pub fn take_full_redraw(&mut self) -> bool {
        std::mem::take(&mut self.pending_full_redraw)
    }

    fn refresh_backend_options_for(&self, modal: &mut ModalState, slot: AgentSlot) {
        let Some(config) = self.modal_config(modal) else {
            return;
        };
        self.refresh_slot_options_with_config(modal, &config, slot);
    }

    fn refresh_backend_options_with_config(&self, modal: &mut ModalState, config: &BoardConfig) {
        self.refresh_slot_options_with_config(modal, config, AgentSlot::Primary);
        if modal.is_settings_form() {
            self.refresh_slot_options_with_config(modal, config, AgentSlot::Designer);
            self.refresh_slot_options_with_config(modal, config, AgentSlot::Promptmax);
            self.refresh_slot_options_with_config(modal, config, AgentSlot::Reviewer);
            self.refresh_slot_options_with_config(modal, config, AgentSlot::Arbiter);
        }
    }

    fn refresh_slot_options_with_config(
        &self,
        modal: &mut ModalState,
        config: &BoardConfig,
        slot: AgentSlot,
    ) {
        let backend = selected_backend_for(&config.auto_launch, modal, slot);
        let backend_settings = config
            .agents
            .get(Value::String(backend.clone()))
            .and_then(Value::as_mapping);
        let settings_primary = modal.is_settings_form() && slot == AgentSlot::Primary;
        if settings_primary {
            *modal.model = TextArea::new(vec![
                mapping_str(backend_settings, "model").unwrap_or_default(),
            ]);
            *modal.effort = TextArea::new(vec![
                mapping_str(backend_settings, "effort").unwrap_or_default(),
            ]);
            *modal.agent = TextArea::new(vec![
                mapping_str(backend_settings, "agent").unwrap_or_default(),
            ]);
        }
        let default_model = mapping_str(backend_settings, "model").or_else(|| {
            (backend == "opencode")
                .then(|| mapping_str(Some(&config.auto_launch), "model"))
                .flatten()
        });
        let empty_model = if settings_primary {
            "No default model".to_string()
        } else if let Some(model) = default_model {
            format!("Default model ({model})")
        } else {
            "Default model".to_string()
        };
        let models = optional_empty(&empty_model)
            .into_iter()
            .chain(self.backend_model_options(&backend, backend_settings, &config.auto_launch))
            .collect::<Vec<_>>();
        let mut models = models;
        if slot == AgentSlot::Promptmax {
            // `same`: run the promptmaxer on the task's own backend and model.
            models.insert(
                1,
                SelectOption {
                    label: "same (the task's own model)".to_string(),
                    value: Some(SAME_MODEL.to_string()),
                },
            );
        }
        if modal.is_settings_form() {
            add_missing_option(&mut models, modal.model_text_for(slot));
        }
        modal.set_model_options_for(slot, models);
        let empty_agent = if settings_primary {
            "No default agent"
        } else {
            "Default agent"
        };
        let agents = optional_empty(empty_agent)
            .into_iter()
            .chain(options_from_sequence(backend_settings, "agent_options").unwrap_or_default())
            .collect::<Vec<_>>();
        let mut agents = agents;
        if modal.is_settings_form() {
            add_missing_option(&mut agents, modal.agent_text_for(slot));
        }
        modal.set_agent_options_for(slot, agents);
        self.refresh_effort_options_for_slot(modal, config, slot);
    }

    /// Model choices for a backend. Catalog-backed backends (opencode, omp,
    /// pi, grok, codex, and kimi) come from their live catalogs ordered default-first, then
    /// recently used, then alphabetical; other backends (and an unavailable
    /// catalog CLI) use the configured `models` list as-is.
    fn backend_model_options(
        &self,
        backend: &str,
        backend_settings: Option<&Mapping>,
        auto_launch: &Mapping,
    ) -> Vec<SelectOption> {
        let configured = options_from_sequence(backend_settings, "models")
            .or_else(|| options_from_sequence(Some(auto_launch), "models"))
            .unwrap_or_default();
        if !backend_has_catalog(backend) {
            return configured;
        }
        let models = cached_backend_catalog(backend, &backend_command(backend, backend_settings))
            .map(|catalog| catalog.models.clone())
            .unwrap_or_else(|| {
                configured
                    .iter()
                    .filter_map(|option| option.value.clone())
                    .collect()
            });
        // Fall back to the global auto-launch model only for opencode, whose
        // global default names an opencode model; other catalog backends
        // (omp/pi) would otherwise surface opencode's default as a bogus entry.
        let default_model = mapping_str(backend_settings, "model").or_else(|| {
            (backend == "opencode")
                .then(|| mapping_str(Some(auto_launch), "model"))
                .flatten()
        });
        sort_opencode_models(&models, default_model.as_deref(), &self.recent_models)
            .into_iter()
            .map(|model| SelectOption {
                label: model.clone(),
                value: Some(model),
            })
            .collect()
    }

    /// Effort choices depend on the backend and, for catalog-backed backends,
    /// on the model: claude lists its config `efforts`; opencode/omp/pi/grok/codex/kimi
    /// offer the variants their catalogs report for the selected model.
    fn refresh_effort_options_for_slot(
        &self,
        modal: &mut ModalState,
        config: &BoardConfig,
        slot: AgentSlot,
    ) {
        let backend = selected_backend_for(&config.auto_launch, modal, slot);
        let backend_settings = config
            .agents
            .get(Value::String(backend.clone()))
            .and_then(Value::as_mapping);
        let mut efforts = options_from_sequence(backend_settings, "efforts").unwrap_or_default();
        if backend_has_catalog(&backend)
            && let Some(catalog) =
                cached_backend_catalog(&backend, &backend_command(&backend, backend_settings))
        {
            let model = modal
                .model_text_for(slot)
                .or_else(|| mapping_str(backend_settings, "model"))
                .or_else(|| {
                    (backend == "opencode")
                        .then(|| mapping_str(Some(&config.auto_launch), "model"))
                        .flatten()
                });
            efforts = model
                .map(|model| catalog.variants_for(&model))
                .unwrap_or_default()
                .iter()
                .map(|effort| SelectOption {
                    label: effort.clone(),
                    value: Some(effort.clone()),
                })
                .collect();
        }
        let settings_primary = modal.is_settings_form() && slot == AgentSlot::Primary;
        let default_effort = mapping_str(backend_settings, "effort");
        let empty_effort = if settings_primary {
            "No default effort".to_string()
        } else if let Some(effort) = default_effort {
            format!("Default effort ({effort})")
        } else {
            "Default effort".to_string()
        };
        let options = optional_empty(&empty_effort)
            .into_iter()
            .chain(efforts)
            .collect::<Vec<_>>();
        let mut options = options;
        if modal.is_settings_form() {
            add_missing_option(&mut options, modal.effort_text_for(slot));
        }
        modal.set_effort_options_for(slot, options);
    }

    fn handle_modal_key(&mut self, key: KeyEvent) -> Result<bool> {
        let Some(mut modal) = self.modal.take() else {
            return Ok(false);
        };
        if matches!(modal.modal, Modal::RunnerUnavailable { .. }) {
            match key.code {
                KeyCode::Esc => {
                    self.status = "Запуск отменён".into();
                    return Ok(true);
                }
                KeyCode::Tab | KeyCode::Right | KeyCode::Down => modal.next_field(),
                KeyCode::BackTab | KeyCode::Left | KeyCode::Up => modal.prev_field(),
                KeyCode::Enter => {
                    let field = modal.active_field();
                    if field == DialogField::Cancel {
                        return Ok(true);
                    }
                    return self.submit_modal(modal).map(|_| true);
                }
                _ => {}
            }
            self.modal = Some(modal);
            return Ok(true);
        }
        let field_before = modal.active_field();
        let slot_before = slot_selection_snapshot(&modal, field_before);
        let inherit_before = modal.inherit;
        let command = normalize_command_key(key);
        if modal.discard_confirm {
            match command.code {
                KeyCode::Char('y') => return self.discard_modal(modal),
                KeyCode::Char('n') | KeyCode::Esc => {
                    modal.discard_confirm = false;
                }
                // No tabs and no field ladder here: Alt+Left/Right must stay
                // a no-op (arrows without Alt still flip Yes/No).
                KeyCode::Left | KeyCode::Right if !key.modifiers.contains(KeyModifiers::ALT) => {
                    modal.confirm_yes_selected = !modal.confirm_yes_selected;
                }
                KeyCode::Tab | KeyCode::BackTab => {
                    modal.confirm_yes_selected = !modal.confirm_yes_selected;
                }
                KeyCode::Enter if modal.confirm_yes_selected => return self.discard_modal(modal),
                KeyCode::Enter => modal.discard_confirm = false,
                _ => {}
            }
            self.modal = Some(modal);
            return Ok(true);
        }
        if modal.decision_delete_confirm {
            match command.code {
                KeyCode::Char('y') => return self.delete_decision_popup(modal).map(|_| true),
                KeyCode::Char('n') | KeyCode::Esc => modal.decision_delete_confirm = false,
                KeyCode::Left | KeyCode::Right if !key.modifiers.contains(KeyModifiers::ALT) => {
                    modal.confirm_yes_selected = !modal.confirm_yes_selected;
                }
                KeyCode::Tab | KeyCode::BackTab => {
                    modal.confirm_yes_selected = !modal.confirm_yes_selected;
                }
                KeyCode::Enter if modal.confirm_yes_selected => {
                    return self.delete_decision_popup(modal).map(|_| true);
                }
                KeyCode::Enter => modal.decision_delete_confirm = false,
                _ => {}
            }
            self.modal = Some(modal);
            return Ok(true);
        }
        if matches!(modal.modal, Modal::DeleteProject { .. })
            && matches!(command.code, KeyCode::Char(' '))
        {
            modal.purge_data = !modal.purge_data;
            self.modal = Some(modal);
            return Ok(true);
        }
        if is_confirmation_modal(&modal.modal) {
            match command.code {
                KeyCode::Char('y') => return self.submit_modal(modal).map(|_| true),
                KeyCode::Char('n') | KeyCode::Esc => {
                    self.status = "Dialog cancelled".to_string();
                    return Ok(true);
                }
                // Same rule as the discard prompt: Alt+Left/Right is a
                // reserved no-op on tab-less screens.
                KeyCode::Left | KeyCode::Right if !key.modifiers.contains(KeyModifiers::ALT) => {
                    modal.confirm_yes_selected = !modal.confirm_yes_selected;
                }
                KeyCode::Tab | KeyCode::BackTab => {
                    modal.confirm_yes_selected = !modal.confirm_yes_selected;
                }
                KeyCode::Enter if modal.confirm_yes_selected => {
                    return self.submit_modal(modal).map(|_| true);
                }
                KeyCode::Enter => {
                    self.status = "Dialog cancelled".to_string();
                    return Ok(true);
                }
                _ => {}
            }
        } else if modal.block_navigation() {
            // Two levels: the arrows pick a block, Enter steps inside it and
            // Esc steps back out. Inside, every key belongs to the block —
            // only Tab/Shift+Tab (into the next block's inside) and Esc leave.
            let field = modal.active_field();
            let editing = modal.is_editing();
            let typing_target =
                modal.text_field_mut(field).is_some() || modal.field_filter(field).is_some();
            match key.code {
                KeyCode::Char('d')
                    if key.modifiers == KeyModifiers::CONTROL
                        && modal.decision_popup_id().is_some() =>
                {
                    modal.decision_delete_confirm = true;
                    modal.confirm_yes_selected = false;
                }
                KeyCode::Char('s')
                    if key.modifiers == KeyModifiers::CONTROL && modal.popup_open() =>
                {
                    if modal.decision_popup_open() {
                        return self.save_decision_popup(modal).map(|_| true);
                    }
                    modal.save_popup();
                }
                KeyCode::Char('s')
                    if key.modifiers == KeyModifiers::CONTROL && modal.submit_on_ctrl_s() =>
                {
                    return self.submit_modal(modal).map(|_| true);
                }
                // The Sync page's input forms and pairing code close first.
                KeyCode::Esc if editing && modal.sync_overlay_open() => modal.sync.close_overlay(),
                KeyCode::Esc if editing => modal.leave_block(),
                KeyCode::Esc if modal.popup_open() => modal.cancel_popup(),
                KeyCode::Esc => return self.request_modal_close(modal),
                KeyCode::Tab => modal.next_field(),
                KeyCode::BackTab => modal.prev_field(),
                KeyCode::Enter
                    if editing
                        && modal.active_field() == DialogField::DecisionList
                        && !modal.popup_open() =>
                {
                    if modal.decision_new_selected() {
                        modal.open_decision_new();
                    } else {
                        modal.open_decision_editor();
                    }
                }
                KeyCode::Enter if editing => modal.enter_inside_block(),
                // The Decisions tab's `n`: a blank record in the editor
                // popup. The list ignores plain letters, so this is safe
                // from inside the block too.
                KeyCode::Char('n')
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                        && modal.active_field() == DialogField::DecisionList
                        && !modal.popup_open() =>
                {
                    modal.open_decision_new();
                }
                _ if editing => modal.input(key),
                KeyCode::Up | KeyCode::Down => {
                    modal.editing = false;
                    modal.arrow_field(if key.code == KeyCode::Up { -1 } else { 1 });
                }
                KeyCode::Left | KeyCode::Right
                    if modal.is_settings_form() && !modal.popup_open() =>
                {
                    let current = modal.settings_tab;
                    let tabs = modal.settings_tabs();
                    modal.set_settings_tab(if key.code == KeyCode::Left {
                        current.prev(tabs)
                    } else {
                        current.next(tabs)
                    });
                }
                KeyCode::Left | KeyCode::Right
                    if matches!(
                        field,
                        DialogField::Confirm | DialogField::Cancel | DialogField::DecisionDelete
                    ) =>
                {
                    modal.cycle_form_button(key.code == KeyCode::Left);
                }
                KeyCode::Enter => match field {
                    DialogField::DecisionDelete if modal.decision_popup_open() => {
                        // Same confirmation as Ctrl+D; a new record has no
                        // Delete field, so the id is always present here.
                        if modal.decision_popup_id().is_some() {
                            modal.decision_delete_confirm = true;
                            modal.confirm_yes_selected = false;
                            modal.error = None;
                        }
                    }
                    DialogField::Confirm if modal.decision_popup_open() => {
                        return self.save_decision_popup(modal).map(|_| true);
                    }
                    DialogField::Confirm if modal.popup_open() => modal.save_popup(),
                    DialogField::Cancel if modal.popup_open() => modal.cancel_popup(),
                    DialogField::Confirm => return self.submit_modal(modal).map(|_| true),
                    DialogField::Cancel => return self.request_modal_close(modal),
                    DialogField::TaskOptions => modal.open_options(),
                    DialogField::Links => modal.clear_links(),
                    _ => {
                        if let Some(slot) = ModalState::launcher_slot(field) {
                            modal.open_agent_settings(slot);
                        } else {
                            modal.enter_block();
                        }
                    }
                },
                // Flags flip straight from block selection.
                KeyCode::Char(' ') if is_flag_field(field) => modal.input(key),
                // Typing into a text field or a filterable selector steps
                // inside it, so the first keystroke is never lost.
                KeyCode::Char(_)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                        && typing_target =>
                {
                    modal.enter_block();
                    modal.input(key);
                }
                _ => {}
            }
        } else {
            match key.code {
                KeyCode::Esc if modal.popup_open() => {
                    modal.cancel_popup();
                    self.modal = Some(modal);
                    return Ok(true);
                }
                // The Sync page's input forms and pairing code own Esc,
                // Enter and the arrows until they close.
                KeyCode::Esc if modal.sync_overlay_open() => modal.sync.close_overlay(),
                KeyCode::Enter | KeyCode::Up | KeyCode::Down | KeyCode::Left | KeyCode::Right
                    if modal.sync_overlay_open() =>
                {
                    modal.input(key);
                }
                KeyCode::Enter if modal.active_field() == DialogField::SyncPanel => {
                    modal.input(key);
                }
                KeyCode::Esc => return self.request_modal_close(modal),
                // Alt+Up/Down walk the form fields from anywhere — text
                // carets and selector lists included — where the plain
                // arrows keep their field-level meaning. Without wrapping:
                // Tab stays the wrapping cycle. Ctrl+Alt is left alone
                // (AltGr arrives that way on some layouts).
                KeyCode::Up | KeyCode::Down
                    if key.modifiers.contains(KeyModifiers::ALT)
                        && !key.modifiers.contains(KeyModifiers::CONTROL) =>
                {
                    modal.arrow_field(if key.code == KeyCode::Up { -1 } else { 1 });
                }
                KeyCode::Tab => modal.next_field(),
                KeyCode::BackTab => modal.prev_field(),
                KeyCode::Up | KeyCode::Down if modal.vertical_arrow(key) => {}
                KeyCode::Left | KeyCode::Right
                    if !key.modifiers.contains(KeyModifiers::ALT)
                        && matches!(
                            modal.active_field(),
                            DialogField::Confirm | DialogField::Cancel
                        ) =>
                {
                    if modal.active_field() == DialogField::Confirm {
                        modal.focus_field(DialogField::Cancel);
                    } else {
                        modal.focus_field(DialogField::Confirm);
                    }
                }
                KeyCode::Enter if modal.submit_on_enter() && modal.popup_open() => {
                    modal.save_popup();
                }
                KeyCode::Enter if modal.cancel_on_enter() && modal.popup_open() => {
                    modal.cancel_popup();
                }
                KeyCode::Enter if modal.submit_on_enter() => {
                    return self.submit_modal(modal).map(|_| true);
                }
                KeyCode::Enter if modal.cancel_on_enter() => {
                    return self.request_modal_close(modal);
                }
                // Multiline fields insert a newline on any Enter. Shift+Enter
                // arrives as a bare Enter when the terminal cannot report the
                // modifier, so this is what makes both Shift+Enter and
                // Alt+Enter work. Tab still leaves the field.
                KeyCode::Enter if modal.enter_inserts_newline() => {
                    modal.input(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
                }
                KeyCode::Enter if ModalState::launcher_slot(modal.active_field()).is_some() => {
                    let slot = ModalState::launcher_slot(modal.active_field())
                        .unwrap_or(AgentSlot::Primary);
                    modal.open_agent_settings(slot);
                }
                KeyCode::Enter if modal.active_field() == DialogField::TaskOptions => {
                    modal.open_options();
                }
                KeyCode::Enter if modal.active_field() == DialogField::Links => {
                    modal.clear_links();
                }
                // Plain Enter commits the focused field and walks to the next
                // one, exactly like Tab. A filtered selector with no match
                // keeps focus and turns red instead.
                KeyCode::Enter => {
                    if modal.enter_field() {
                        modal.next_field();
                    }
                }
                KeyCode::Char('s')
                    if key.modifiers == KeyModifiers::CONTROL && modal.popup_open() =>
                {
                    modal.save_popup();
                }
                KeyCode::Char('s')
                    if key.modifiers == KeyModifiers::CONTROL && modal.submit_on_ctrl_s() =>
                {
                    return self.submit_modal(modal).map(|_| true);
                }
                _ => modal.input(key),
            }
        }
        self.sync_inherit_checkboxes(&mut modal, inherit_before);
        self.service_sync_tab(&mut modal);
        if let Some(slot) = ModalState::agent_slot(field_before) {
            let after = slot_selection_snapshot(&modal, field_before);
            if after.backend != slot_before.backend
                && let Some(config) = self.modal_config(&modal)
            {
                self.refresh_slot_options_with_config(&mut modal, &config, slot);
            } else if after.model != slot_before.model
                && let Some(config) = self.modal_config(&modal)
            {
                self.refresh_effort_options_for_slot(&mut modal, &config, slot);
            }
        }
        self.modal = Some(modal);
        Ok(true)
    }

    fn activate_modal_button(&mut self, button: ModalButton) -> Result<()> {
        let Some(mut modal) = self.modal.take() else {
            return Ok(());
        };
        if matches!(modal.modal, Modal::RunnerUnavailable { .. }) {
            if matches!(button, ModalButton::Cancel | ModalButton::No) {
                return Ok(());
            }
            modal.focus_field(if button == ModalButton::Save {
                DialogField::Variant
            } else {
                DialogField::Confirm
            });
            return self.submit_modal(modal);
        }
        if modal.discard_confirm {
            return match button {
                ModalButton::Yes => self.discard_modal(modal).map(|_| ()),
                ModalButton::No | ModalButton::Cancel => {
                    modal.discard_confirm = false;
                    self.modal = Some(modal);
                    Ok(())
                }
                ModalButton::Save => {
                    self.modal = Some(modal);
                    Ok(())
                }
                // The editor draws no Delete button while a confirm is up.
                ModalButton::Delete => {
                    modal.discard_confirm = false;
                    self.modal = Some(modal);
                    Ok(())
                }
            };
        }
        if modal.decision_delete_confirm {
            return match button {
                ModalButton::Yes => self.delete_decision_popup(modal),
                _ => {
                    modal.decision_delete_confirm = false;
                    self.modal = Some(modal);
                    Ok(())
                }
            };
        }
        if modal.decision_popup_open() && button == ModalButton::Delete {
            // The editor's Delete button opens the same confirmation as
            // Ctrl+D; the confirm itself deletes.
            if modal.decision_popup_id().is_some() {
                modal.decision_delete_confirm = true;
                modal.confirm_yes_selected = false;
                modal.error = None;
            }
            self.modal = Some(modal);
            return Ok(());
        }
        if modal.popup_open() {
            match button {
                ModalButton::Save | ModalButton::Yes => {
                    if modal.decision_popup_open() {
                        return self.save_decision_popup(modal);
                    }
                    modal.save_popup();
                }
                ModalButton::Cancel | ModalButton::No => modal.cancel_popup(),
                // Handled above for the Decision editor; no other popup
                // draws a Delete button.
                ModalButton::Delete => {}
            }
            self.modal = Some(modal);
            return Ok(());
        }
        match button {
            ModalButton::Yes => self.submit_modal(modal),
            ModalButton::No => {
                self.status = "Dialog cancelled".to_string();
                Ok(())
            }
            ModalButton::Save => self.submit_modal(modal),
            ModalButton::Cancel => self.request_modal_close(modal).map(|_| ()),
            // Only the Decision editor draws a Delete button.
            ModalButton::Delete => Ok(()),
        }
    }

    /// Save the Decision editor popup through the store: `create` for a
    /// blank-record popup, `save` for an existing one. The popup stays open
    /// with the error shown when the store refuses the record; on success it
    /// closes and the Decisions tab's rows, tags and selection are refreshed.
    fn save_decision_popup(&mut self, mut modal: ModalState) -> Result<()> {
        let Some(edits) = modal.decision_edits() else {
            self.modal = Some(modal);
            return Ok(());
        };
        if edits.title.trim().is_empty() {
            modal.focus_field(DialogField::DecisionTitle);
            modal.error = Some("Decision title must be a single non-empty line".to_string());
            self.modal = Some(modal);
            return Ok(());
        }
        let store = crate::core::decision::DecisionStore::new(self.ops.data_root());
        let saved = match edits.snapshot {
            Some(snapshot) => {
                // The store re-checks the snapshot under the lock and refuses
                // a stale save, so this error path keeps the unsaved input.
                store
                    .update(&snapshot.id, Some(&snapshot), |latest| {
                        latest.title = edits.title;
                        latest.summary = edits.summary;
                        latest.body = edits.body;
                        latest.reason = edits.reason;
                        latest.status = edits.status;
                        latest.tags = edits.tags;
                        Ok(())
                    })
                    .map(|saved| saved.id)
            }
            None => store
                .create(crate::core::decision::NewDecision {
                    title: edits.title,
                    summary: edits.summary,
                    body: edits.body,
                    reason: edits.reason,
                    status: edits.status,
                    tags: edits.tags,
                })
                .map(|saved| saved.id),
        };
        match saved {
            Ok(id) => {
                modal.close_popup(false);
                self.reload_decision_rows(&mut modal);
                modal.select_visible_decision(&id);
                self.status = "Decision saved".to_string();
            }
            Err(err) => {
                modal.error = Some(decision_refusal("save", &err));
                // The rows under the popup are a load-time copy; refresh them
                // so "reopen to reload" really loads the current record.
                self.reload_decision_rows(&mut modal);
            }
        }
        self.modal = Some(modal);
        Ok(())
    }

    fn delete_decision_popup(&mut self, mut modal: ModalState) -> Result<()> {
        let Some(edits) = modal.decision_edits() else {
            self.modal = Some(modal);
            return Ok(());
        };
        let Some(snapshot) = edits.snapshot else {
            modal.decision_delete_confirm = false;
            self.modal = Some(modal);
            return Ok(());
        };
        // The store re-checks under the board lock that the record the
        // editor showed is still the one on disk, so a sync renumbering that
        // put another rule under this id never deletes a record the user
        // never saw.
        let result = crate::core::decision::DecisionStore::new(self.ops.data_root())
            .delete_if_unchanged(&snapshot.id, &snapshot);
        modal.decision_delete_confirm = false;
        match result {
            Ok(true) => {
                modal.close_popup(false);
                self.status = "Decision deleted".to_string();
                self.reload_decision_rows(&mut modal);
                modal.clamp_decision_selected();
            }
            Ok(false) => modal.error = Some("Could not delete decision: decision not found".into()),
            // A refusal keeps the editor and its unsaved input; the error
            // says how to load the current record, and the rows are
            // refreshed so that reopening the row does load it.
            Err(err) => {
                modal.error = Some(decision_refusal("delete", &err));
                self.reload_decision_rows(&mut modal);
            }
        }
        self.modal = Some(modal);
        Ok(())
    }

    /// Re-read the Decisions tab rows and tag checklist from the store. A
    /// read failure keeps the previous rows and reports on the status line.
    fn reload_decision_rows(&mut self, modal: &mut ModalState) {
        let decisions = crate::core::decision::DecisionStore::new(self.ops.data_root())
            .list(&crate::core::decision::DecisionFilter::all());
        match decisions {
            Ok(decisions) => {
                let mut tags: Vec<String> = decisions
                    .iter()
                    .flat_map(|decision| decision.tags.iter().cloned())
                    .collect();
                tags.sort();
                tags.dedup();
                modal.decisions = decisions;
                modal.decision_tags = tags
                    .into_iter()
                    .map(|tag| {
                        let selected = modal
                            .decision_tags
                            .iter()
                            .any(|row| row.tag == tag && row.selected);
                        super::dialogs::DecisionTag { tag, selected }
                    })
                    .collect();
                modal.decision_tags_selected = modal
                    .decision_tags_selected
                    .min(modal.decision_tags.len().saturating_sub(1));
            }
            Err(err) => self.status = format!("Could not load decisions: {err}"),
        }
    }

    fn request_modal_close(&mut self, mut modal: ModalState) -> Result<bool> {
        if modal.is_dirty() {
            modal.discard_confirm = true;
            modal.confirm_yes_selected = false;
            self.modal = Some(modal);
        } else {
            self.status = "Dialog cancelled".to_string();
        }
        Ok(true)
    }

    fn discard_modal(&mut self, _modal: ModalState) -> Result<bool> {
        self.status = "Dialog cancelled".to_string();
        Ok(true)
    }

    fn submit_modal(&mut self, mut modal: ModalState) -> Result<()> {
        match modal.modal.clone() {
            Modal::GlobalSettings => {
                let draft = match parse_settings_groups(&modal) {
                    Ok(draft) => draft,
                    Err((field, message)) => {
                        modal.focus_field(field);
                        modal.error = Some(message);
                        self.modal = Some(modal);
                        return Ok(());
                    }
                };
                let auto = match parse_auto_mode(&modal) {
                    Ok(auto) => auto,
                    Err((field, message)) => {
                        modal.focus_field(field);
                        modal.error = Some(message);
                        self.modal = Some(modal);
                        return Ok(());
                    }
                };
                let projects_theme =
                    Theme::normalize_name(&modal.theme_text().unwrap_or_default()).to_string();
                let save_result = (|| -> Result<()> {
                    let Some(store) = &self.store else {
                        return Err(KanbanError::Invalid(
                            "Global settings are edited from the projects list".into(),
                        ));
                    };
                    let _lock = store.lock()?;
                    let mut config = store.load_global_config()?;
                    let mut edited = global_board_view(&config);
                    apply_settings_groups(&mut edited, &modal, &draft)?;
                    config.store_board_sections(&edited);
                    config.set_escape_to_projects(modal.escape_to_projects);
                    config.set_update_check_on_open(modal.update_check_on_open);
                    config.set_projects_theme(&projects_theme);
                    config.set_projects_follow_hyprland_theme(modal.follow_hyprland_theme);
                    config.set_hidden_projects(&modal.hidden_project_ids());
                    config.set_hidden_limits(&modal.hidden_limit_providers());
                    config.set_backend_order(&modal.backend_order);
                    config.set_hidden_backends(&modal.hidden_backends);
                    config.instructions = modal.description_text();
                    config.subagent_instructions = textarea_text(&modal.subagent_instructions);
                    config.set_auto_mode(&auto);
                    config.archive_retention_days = Some(
                        modal
                            .archive_retention_days
                            .lines()
                            .join("")
                            .trim()
                            .parse()
                            .map_err(|_| {
                                KanbanError::Invalid(
                                    "Archive retention must be a non-negative number of days"
                                        .into(),
                                )
                            })?,
                    );
                    config.decision_stale_days = Some(
                        modal
                            .decision_stale_days
                            .lines()
                            .join("")
                            .trim()
                            .parse()
                            .map_err(|_| {
                                KanbanError::Invalid(
                                    "Decision stale days must be a non-negative number of days"
                                        .into(),
                                )
                            })?,
                    );
                    config.set_project_sort(
                        &modal
                            .project_sort_text()
                            .unwrap_or_else(|| crate::core::global::PROJECT_SORT_NAME.to_string()),
                    );
                    store.save_global_config(&config)
                })();
                if let Err(err) = save_result {
                    let message = format!("Could not save global settings: {err}");
                    modal.error = Some(message.clone());
                    self.status = message;
                    self.modal = Some(modal);
                    return Ok(());
                }
                self.settings.escape_to_projects = modal.escape_to_projects;
                self.settings.project_sort = crate::core::global::normalize_project_sort(
                    &modal
                        .project_sort_text()
                        .unwrap_or_else(|| crate::core::global::PROJECT_SORT_NAME.to_string()),
                )
                .to_string();
                self.settings.hidden_projects = modal.hidden_project_ids();
                let hidden_limits = modal.hidden_limit_providers();
                // A hidden yolo is not probed at all (each read spends a
                // request), so re-ticking it fetches now instead of leaving
                // the row empty until the cache ages out.
                let yolo_hidden = |names: &[String]| names.iter().any(|name| name == "yolo");
                if yolo_hidden(&self.settings.hidden_limits) && !yolo_hidden(&hidden_limits) {
                    crate::core::limits::refresh_provider_async("yolo");
                }
                self.settings.hidden_limits = hidden_limits;
                self.settings.backend_order = modal.backend_order.clone();
                self.settings.hidden_backends = modal.hidden_backends.clone();
                self.clamp_project_selection();
                self.settings.theme_name = projects_theme;
                self.settings.follow_hyprland_theme = modal.follow_hyprland_theme;
                self.apply_theme();
                self.status = "Global settings saved".to_string();
            }
            Modal::Settings => {
                let project_name = modal.title_text();
                if project_name.trim().is_empty() {
                    modal.focus_field(DialogField::Title);
                    modal.error = Some("Project name cannot be empty".to_string());
                    self.modal = Some(modal);
                    return Ok(());
                }
                let draft = match parse_settings_groups(&modal) {
                    Ok(draft) => draft,
                    Err((field, message)) => {
                        modal.focus_field(field);
                        modal.error = Some(message);
                        self.modal = Some(modal);
                        return Ok(());
                    }
                };
                let theme_name =
                    Theme::normalize_name(&modal.theme_text().unwrap_or_default()).to_string();
                let shown = self.modal_config(&modal);
                let save_result = (|| -> Result<()> {
                    ensure_config_write_target_is_safe(&self.ops.config)?;
                    let _lock = self.ops.storage.lock()?;
                    ensure_config_write_target_is_safe(&self.ops.config)?;
                    // The project file alone: inherited groups keep their
                    // dormant on-disk values untouched.
                    let mut config = self.ops.config.load_raw_fresh()?;
                    let on_disk = self.ops.config.inherit_flags()?;
                    let mut edited = config.clone();
                    // A group unticked in this dialog starts from the global
                    // values it was showing, not the dormant project keys.
                    if let Some(shown) = &shown {
                        for group in InheritGroup::ALL {
                            if on_disk.get(group) && !modal.inherit.get(group) {
                                copy_group(&mut edited, shown, group);
                            }
                        }
                    }
                    apply_settings_groups(&mut edited, &modal, &draft)?;
                    for group in InheritGroup::ALL {
                        if !modal.inherit.get(group) {
                            copy_group(&mut config, &edited, group);
                        }
                    }
                    config.tui.insert(
                        Value::String("name".to_string()),
                        Value::String(project_name.clone()),
                    );
                    config.tui.insert(
                        Value::String("theme".to_string()),
                        Value::String(theme_name.clone()),
                    );
                    config.tui.insert(
                        Value::String("follow_hyprland_theme".to_string()),
                        Value::Bool(modal.follow_hyprland_theme),
                    );
                    let legacy_subagent_inherit = !config.inherit.contains_key("subagents")
                        && on_disk.get(InheritGroup::Subagents)
                        && modal.inherit.get(InheritGroup::Subagents);
                    config.inherit = modal.inherit.to_mapping();
                    if legacy_subagent_inherit {
                        config.inherit.remove("subagents");
                        // Preserve the implicit inheritance decision after saving defaults.
                        if let Some(subagents) = config
                            .orchestration
                            .get_mut("subagents")
                            .and_then(Value::as_mapping_mut)
                        {
                            subagents.retain(|key, _| key.as_str() == Some("max_children"));
                        }
                    }
                    config.instructions = modal.description_text();
                    retain_source_legacy_auto_launch_keys(
                        &self.ops.config.config_file,
                        &mut config,
                    )?;
                    self.ops.config.save(&config)?;
                    self.ops
                        .set_subagent_instructions(&textarea_text(&modal.subagent_instructions))
                })();
                if let Err(err) = save_result {
                    let message = format!("Could not save project settings: {err}");
                    modal.error = Some(message.clone());
                    self.status = message;
                    self.modal = Some(modal);
                    return Ok(());
                }
                // The projects list shows this name, so keep the registry
                // entry — what `--project <name>` resolves against — in step
                // with it. Best effort: an unregistered board has no entry.
                if let Some(project) = self.project.as_ref()
                    && project.name != project_name
                    && let Ok(renamed) = ProjectStore::open()
                        .and_then(|store| store.rename(&project.id, &project_name))
                {
                    self.project = Some(renamed);
                }
                self.settings.project_name = project_name;
                self.settings.theme_name = theme_name;
                self.settings.follow_hyprland_theme = modal.follow_hyprland_theme;
                // Inherited groups resolve against the global config, so the
                // effective values are read back rather than taken from the form.
                if let Ok(effective) = load_settings(&self.ops) {
                    self.settings.task_sort = effective.task_sort;
                    self.settings.hide_kanban_messages = effective.hide_kanban_messages;
                    self.settings.detail_tab_diff = effective.detail_tab_diff;
                }
                self.apply_theme();
                self.refresh_after_action()?;
                self.status = "Project settings saved".to_string();
            }
            Modal::RunnerUnavailable {
                ref task_id,
                runner,
                other,
                ..
            } => {
                let queue = modal.active_field() == DialogField::Variant;
                self.run_on_runner(task_id, Some(if queue { runner } else { other }), queue)?;
            }
            Modal::NewTask { target_status } => {
                let title = modal.title_text();
                if title.trim().is_empty() {
                    modal.focus_field(DialogField::Title);
                    modal.error = Some("Task title cannot be empty".to_string());
                    self.modal = Some(modal);
                    return Ok(());
                }
                let launch_at = match planned_launch_from_modal(&modal) {
                    PlannedLaunchInput::None => None,
                    PlannedLaunchInput::Some(at) => Some(at),
                    PlannedLaunchInput::Invalid => {
                        modal.open_options();
                        modal.focus_field(DialogField::LaunchTime);
                        modal.error =
                            Some("Launch time must be HH:MM (local time), e.g. 09:30".to_string());
                        self.modal = Some(modal);
                        return Ok(());
                    }
                };
                let new_task = NewTask {
                    title,
                    description: modal.description_text(),
                    ai_model: modal.model_text(),
                    ai_effort: modal.effort_text(),
                    agent_backend: modal.backend_text(),
                    agent_name: modal.agent_text(),
                    interactive: false,
                    permission: modal.permission.clone(),
                    silence: modal.silence,
                    use_designer: modal.use_designer,
                    use_promptmax: modal.use_promptmax,
                    use_reviewer: modal.use_reviewer,
                    use_orchestrator: modal.use_orchestrator,
                    chained_to: modal.chain_text(),
                    explicit_assignment: false,
                    launch_at,
                    depends_on: Vec::new(),
                    needs: None,
                    parent_task: None,
                    role_profile: None,
                    agent_role: nonblank_text(&modal.role),
                    subagent_model: nonblank_text(&modal.subagent_model),
                    runner: modal.runner.clone(),
                };
                let target = target_status
                    .as_deref()
                    .unwrap_or(TaskStatus::Todo.as_str())
                    .parse::<TaskStatus>()?;
                let task = self.ops.create_task_in_status(new_task, target)?;
                if target == TaskStatus::Todo {
                    self.status = format!("Created {}", task.id);
                } else {
                    self.status = format!("Created {} in {}", task.id, target.as_str());
                }
                self.refresh_after_action()?;
            }
            Modal::EditTask { task_id } => {
                if modal.title_text().trim().is_empty() {
                    modal.focus_field(DialogField::Title);
                    modal.error = Some("Task title cannot be empty".to_string());
                    self.modal = Some(modal);
                    return Ok(());
                }
                let launch_at = match planned_launch_from_modal(&modal) {
                    PlannedLaunchInput::None => Some(None),
                    PlannedLaunchInput::Some(at) => Some(Some(at)),
                    PlannedLaunchInput::Invalid => {
                        modal.open_options();
                        modal.focus_field(DialogField::LaunchTime);
                        modal.error =
                            Some("Launch time must be HH:MM (local time), e.g. 09:30".to_string());
                        self.modal = Some(modal);
                        return Ok(());
                    }
                };
                let updated = self.ops.update_task(
                    &task_id,
                    TaskPatch {
                        title: Some(modal.title_text()),
                        description: Some(modal.description_text()),
                        ai_model: Some(modal.model_text()),
                        ai_effort: Some(modal.effort_text()),
                        agent_backend: Some(modal.backend_text()),
                        agent_name: Some(modal.agent_text()),
                        interactive: None,
                        permission: Some(modal.permission.clone()),
                        silence: Some(modal.silence),
                        use_designer: Some(modal.use_designer),
                        use_promptmax: Some(modal.use_promptmax),
                        use_reviewer: Some(modal.use_reviewer),
                        use_orchestrator: Some(modal.use_orchestrator),
                        agent_role: Some(nonblank_text(&modal.role)),
                        subagent_model: Some(nonblank_text(&modal.subagent_model)),
                        chained_to: Some(modal.chain_text()),
                        launch_at,
                        depends_on: modal.depends_on_cleared.then(Vec::new),
                        runner: Some(modal.runner.clone()),
                        ..Default::default()
                    },
                )?;
                self.refresh_after_action()?;
                self.status = if updated.is_some() {
                    format!("Updated {task_id}")
                } else {
                    format!("Task {task_id} not found")
                };
            }
            Modal::MoveTask { task_id } => {
                let target = modal.target_text();
                if target.trim().is_empty() {
                    modal.error = Some("Move target cannot be empty".to_string());
                    self.modal = Some(modal);
                    return Ok(());
                }
                if self.launch_busy(&task_id) {
                    return Ok(());
                }
                self.status = format!("Moved {task_id} to {target}");
                self.show_moved(std::slice::from_ref(&task_id), &target);
                self.spawn_board_write(vec![task_id.clone()], move |ops| {
                    ops.move_task(&task_id, &target, false)?;
                    Ok(None)
                });
            }
            Modal::ContinueTask { task_id } => {
                let node = modal.target_text();
                if node.is_empty() {
                    modal.error = Some("Нет целевого узла".into());
                    self.modal = Some(modal);
                    return Ok(());
                }
                self.continue_on_runner(task_id, node, false);
            }
            Modal::ContinuePublishedConfirm { task_id, node } => {
                self.continue_on_runner(task_id, node, true);
            }
            Modal::DeleteConfirm { task_id } => {
                self.ops.abandon_task(&task_id)?;
                if self
                    .detail
                    .as_ref()
                    .is_some_and(|detail| detail.task_id == task_id)
                {
                    self.close_detail()?;
                }
                self.reload_board()?;
                self.clamp_focus();
                self.status = format!("Deleted {task_id}");
            }
            Modal::KillSessionConfirm { session_id } => {
                let stopped = self.ops.stop_session(&session_id)?;
                self.refresh_active_sessions()?;
                self.refresh_after_action()?;
                self.status = match stopped {
                    Some(task) => format!("Stopped {session_id} (task {})", task.id),
                    None => format!("Session {session_id} not found"),
                };
            }
            Modal::SubagentConfirm { task_id, action } => {
                self.apply_subagent_action(&task_id, action)?;
            }
            Modal::StopTaskConfirm { task_id } => {
                self.ops.stop_task(&task_id)?;
                self.status = format!("Stop requested for {task_id} on its runner");
                self.refresh_after_action()?;
            }
            Modal::QuitConfirm { .. } => self.should_quit = true,
            Modal::PurgeTrashedConfirm { entry, name } => {
                if let Some(store) = self.store.as_ref() {
                    store.purge_from_trash(&entry)?;
                    self.status = format!("Deleted project {name} for good");
                }
                self.reload_trash()?;
            }
            Modal::EmptyTrashConfirm { .. } => {
                if let Some(store) = self.store.as_ref() {
                    let removed = store.empty_trash()?;
                    self.status = format!("Deleted {removed} trashed project(s) for good");
                }
                self.reload_trash()?;
            }
            Modal::RestoreConfirm { task_id } => {
                if self.launch_busy(&task_id) {
                    return Ok(());
                }
                self.status = format!("Restored {task_id} to To Do");
                self.show_moved(std::slice::from_ref(&task_id), TaskStatus::Todo.as_str());
                self.spawn_board_write(vec![task_id.clone()], move |ops| {
                    Ok(match ops.unarchive_task(&task_id)? {
                        Some(_) => None,
                        None => Some(format!("{task_id} is not archived")),
                    })
                });
            }
            Modal::RevertConfirm { task_id } => {
                let session_id = format!("ses-revert-{}", timefmt::now().format("%Y%m%d-%H%M%S"));
                self.request_full_redraw();
                self.status = if self.ops.launch_revert(&task_id, &session_id)? {
                    format!("Revert of {task_id} launched ({session_id})")
                } else {
                    format!("Failed to launch revert for {task_id}")
                };
                self.refresh_after_action()?;
            }
            Modal::BulkConfirm { action, task_ids } => {
                let (from, to) = match action {
                    BulkAction::ArchiveAllDone => (TaskStatus::Done, TaskStatus::Archive),
                    BulkAction::MarkReviewDone => (TaskStatus::Review, TaskStatus::Done),
                };
                if task_ids.iter().any(|task_id| self.launch_busy(task_id)) {
                    return Ok(());
                }
                let summary = move |count: usize| match action {
                    BulkAction::ArchiveAllDone => format!("Archived {count} task(s)"),
                    BulkAction::MarkReviewDone => format!("Marked {count} Review task(s) Done"),
                };
                self.status = summary(task_ids.len());
                self.show_moved(&task_ids, to.as_str());
                let ids = task_ids.clone();
                let key = task_ids.first().cloned().unwrap_or_default();
                self.spawn_launch(Some(key), move |ops| {
                    let mut report = LaunchReport {
                        refresh: true,
                        settle: task_ids,
                        ..LaunchReport::default()
                    };
                    match ops.bulk_move_exact(from, to, &ids) {
                        Ok(Some(moved)) => report.status = Some(summary(moved.len())),
                        Ok(None) => report.reconfirm = Some(action),
                        Err(err) => report.status = Some(err.to_string()),
                    }
                    report
                });
            }
            Modal::AddMessage { task_id } => {
                let body = modal.description_text();
                if body.trim().is_empty() {
                    modal.error = Some("Message text cannot be empty".to_string());
                    self.modal = Some(modal);
                    return Ok(());
                }
                if modal.kind_selected == 0 {
                    ContextManager::new(self.ops.data_root()).append_context(
                        &task_id,
                        &body,
                        "user",
                        &self.ops.storage,
                    )?;
                    self.status = format!("Added context to {task_id}");
                } else {
                    self.ops
                        .suggest_improvement(&task_id, &body, "user", vec![])?;
                    self.status = format!("Added suggestion to {task_id}");
                }
                self.refresh_after_action()?;
            }
            Modal::ReviewFileComment { task_id, path } => {
                let Some(detail) = self
                    .detail
                    .as_mut()
                    .filter(|detail| detail.task_id == task_id && detail.file_review_enabled())
                else {
                    modal.error = Some("This task is no longer open in Review".into());
                    self.modal = Some(modal);
                    return Ok(());
                };
                let line = modal.title_text();
                let line = match line.trim() {
                    "" => None,
                    line => match line.parse::<usize>() {
                        Ok(line) if line > 0 => Some(line),
                        _ => {
                            modal.error = Some("Line number must be a positive integer".into());
                            self.modal = Some(modal);
                            return Ok(());
                        }
                    },
                };
                let comment = match format_file_review_edit(&path, line, &modal.description_text())
                {
                    Ok(comment) => comment,
                    Err(err) => {
                        modal.error = Some(err.to_string());
                        self.modal = Some(modal);
                        return Ok(());
                    }
                };
                let editor = &mut detail.review_edits;
                editor.move_cursor(CursorMove::Bottom);
                editor.move_cursor(CursorMove::End);
                if editor.lines().last().is_some_and(|line| !line.is_empty()) {
                    editor.insert_newline();
                }
                editor.insert_str(comment);
                self.status = "Added file comment to the review draft".into();
            }
            Modal::AnswerQuestion { task_id, .. } => {
                let answer = modal.answer_text();
                if answer.trim().is_empty() {
                    modal.error = Some("Answer cannot be empty".to_string());
                    self.modal = Some(modal);
                    return Ok(());
                }
                let question_ref = modal.selected_question_ref().ok_or_else(|| {
                    crate::core::error::KanbanError::Invalid("No question selected".to_string())
                })?;
                let Some(outcome) = self.ops.answer_question(&task_id, question_ref, &answer)?
                else {
                    self.status = "Question no longer exists".to_string();
                    return Ok(());
                };
                self.refresh_after_action()?;
                if outcome.remaining > 0 {
                    self.status = format!(
                        "Answered; {} question(s) left on {task_id}",
                        outcome.remaining
                    );
                } else if outcome.queued {
                    self.status = "Answered; agent queued for a free agent slot".to_string();
                } else if let Some(session) = outcome.resumed_session {
                    self.status = format!("Answered; agent resumed on {session}");
                } else {
                    self.status = format!("Answered question on {task_id}");
                }
            }
            Modal::NewProject => {
                let path = modal.description_text();
                if path.trim().is_empty() {
                    modal.focus_field(DialogField::Description);
                    modal.error = Some("Folder path cannot be empty".to_string());
                    self.modal = Some(modal);
                    return Ok(());
                }
                let name = modal.title_text();
                let name = (!name.trim().is_empty()).then_some(name.as_str());
                self.add_and_open_project(Path::new(&path), name)?;
            }
            Modal::RenameProject { id } => {
                let name = modal.title_text();
                if name.trim().is_empty() {
                    modal.focus_field(DialogField::Title);
                    modal.error = Some("Project name cannot be empty".to_string());
                    self.modal = Some(modal);
                    return Ok(());
                }
                let Some(store) = self.store.as_ref() else {
                    self.status = "Project store is not available".to_string();
                    return Ok(());
                };
                match store.rename(&id, &name) {
                    Ok(project) => {
                        // The list reads the board's own settings name first,
                        // so a rename that stopped at the registry would look
                        // like it did nothing.
                        let settings =
                            crate::core::migrate::set_board_display_name(&project.data_root, &name);
                        self.refresh_projects()?;
                        self.status = match settings {
                            Ok(()) => format!("Renamed project to {name}"),
                            Err(err) => format!(
                                "Renamed project to {name}, but its settings kept the old name: {err}"
                            ),
                        };
                    }
                    Err(err) => {
                        modal.error = Some(err.to_string());
                        self.modal = Some(modal);
                        return Ok(());
                    }
                }
            }
            Modal::SetProjectPath { id } => {
                let path = modal.description_text();
                if path.trim().is_empty() {
                    modal.focus_field(DialogField::Description);
                    modal.error = Some("Folder path cannot be empty".to_string());
                    self.modal = Some(modal);
                    return Ok(());
                }
                let Some(store) = self.store.as_ref() else {
                    self.status = "Project store is not available".to_string();
                    return Ok(());
                };
                match store.set_path(&id, Path::new(&path)) {
                    Ok(_) => {
                        self.refresh_projects()?;
                        self.status = "Updated project path".to_string();
                    }
                    Err(err) => {
                        modal.error = Some(err.to_string());
                        self.modal = Some(modal);
                        return Ok(());
                    }
                }
            }
            Modal::DeleteProject { id, name, .. } => {
                let purge = modal.purge_data;
                let Some(store) = self.store.as_ref() else {
                    self.status = "Project store is not available".to_string();
                    return Ok(());
                };
                match store.remove(&id, purge) {
                    Ok(()) => {
                        if self
                            .return_project
                            .as_ref()
                            .is_some_and(|project| project.id == id)
                        {
                            self.return_project = None;
                        }
                        self.refresh_projects()?;
                        self.status = if purge {
                            format!("Moved project {name} to the trash · t restores it")
                        } else {
                            format!("Unregistered project {name}")
                        };
                    }
                    Err(err) => {
                        modal.error = Some(err.to_string());
                        self.modal = Some(modal);
                        return Ok(());
                    }
                }
            }
        }
        Ok(())
    }

    /// Resolve the board colors from the settings, remembering the
    /// Hyprland files' stamp so [`Self::follow_hyprland_theme`] can tell
    /// when the picker switched themes.
    fn apply_theme(&mut self) {
        let follow = self.settings.follow_hyprland_theme;
        self.hyprland_stamp = follow.then(super::theme::hyprland_stamp).flatten();
        self.theme = Theme::resolve(&self.settings.theme_name, follow);
    }

    /// Pick up a Hyprland theme switch while the board is open.
    /// Returns whether the theme was re-applied.
    fn follow_hyprland_theme(&mut self) -> bool {
        if self.settings.follow_hyprland_theme
            && super::theme::hyprland_stamp() != self.hyprland_stamp
        {
            self.apply_theme();
            return true;
        }
        false
    }

    fn cycle_theme(&mut self) -> Result<()> {
        if self.settings.follow_hyprland_theme {
            let place = if self.has_board {
                "project settings"
            } else {
                "global settings"
            };
            self.status = format!("Theme follows Hyprland; untick it in {place} to pick one");
            return Ok(());
        }
        let next = Theme::next_name(&self.settings.theme_name).to_string();
        let save_result = if let (false, Some(store)) = (self.has_board, &self.store) {
            // The projects list keeps its own theme in the global settings.
            (|| -> Result<()> {
                let _lock = store.lock()?;
                let mut config = store.load_global_config()?;
                config.set_projects_theme(&next);
                store.save_global_config(&config)
            })()
        } else {
            self.save_board_theme(&next)
        };
        if let Err(err) = save_result {
            self.status = format!("Could not save theme: {err}");
            return Ok(());
        }
        self.settings.theme_name = next.clone();
        self.apply_theme();
        self.status = format!("Theme switched to {next}");
        Ok(())
    }

    fn save_board_tui_bool(&self, key: &str, value: bool) -> Result<()> {
        ensure_config_write_target_is_safe(&self.ops.config)?;
        let _lock = self.ops.storage.lock()?;
        ensure_config_write_target_is_safe(&self.ops.config)?;
        let mut config = self.ops.config.load_raw_fresh()?;
        config
            .tui
            .insert(Value::String(key.to_string()), Value::Bool(value));
        retain_source_legacy_auto_launch_keys(&self.ops.config.config_file, &mut config)?;
        self.ops.config.save(&config)
    }

    fn save_board_theme(&self, next: &str) -> Result<()> {
        ensure_config_write_target_is_safe(&self.ops.config)?;
        let _lock = self.ops.storage.lock()?;
        ensure_config_write_target_is_safe(&self.ops.config)?;
        let mut config = self.ops.config.load_raw_fresh()?;
        config.tui.insert(
            Value::String("theme".to_string()),
            Value::String(next.to_string()),
        );
        retain_source_legacy_auto_launch_keys(&self.ops.config.config_file, &mut config)?;
        self.ops.config.save(&config)
    }
}

impl BoardSnapshot {
    pub fn empty() -> Self {
        let config = BoardConfig::default();
        let columns = config
            .column_ids()
            .into_iter()
            .zip(config.column_names())
            .map(|(id, name)| BoardColumn {
                id,
                name,
                tasks: Vec::new(),
            })
            .collect();
        Self {
            columns,
            extras: HashMap::new(),
            session_states: HashMap::new(),
            session_deadlines: HashMap::new(),
            session_wait_deadlines: HashMap::new(),
            session_wait_notes: HashMap::new(),
            session_wait_subagents: HashMap::new(),
            subagents: HashMap::new(),
            sub_runs: HashMap::new(),
            remote_runs: HashMap::new(),
            suggestions: HashMap::new(),
            designer_bot: false,
            promptmax_bot: false,
            reviewer_bot: false,
            stamps: BoardStamps::default(),
            archived: Vec::new(),
            task_cache: TaskCache::default(),
        }
    }

    pub fn load(ops: &Operations) -> Result<Self> {
        Self::load_reusing(ops, None)
    }

    /// [`Self::load`], reusing `previous` parsed tasks and suggestion counts
    /// for files that have not changed since.
    pub fn load_reusing(ops: &Operations, previous: Option<&Self>) -> Result<Self> {
        // Stamped before reading, so a write racing the read shows up as a
        // change on the next check instead of being absorbed.
        let stamps = ops.storage.board_stamps();
        let config = ops.config.load()?;
        let orch = OrchestrationSettings::from_mapping(&config.orchestration);
        let ids = config.column_ids();
        let names = config.column_names();
        let mut grouped = ids
            .iter()
            .map(|id| (id.clone(), Vec::new()))
            .collect::<BTreeMap<_, _>>();
        let (sort_by, order) =
            task_sort_order(&tui_string(&config.tui, "task_sort", TASK_SORT_NUMBER));
        let mut task_cache = previous
            .map(|board| board.task_cache.clone())
            .unwrap_or_default();
        let all_tasks = ops.storage.list_tasks_cached(&mut task_cache);
        // The archive has no column of its own; it feeds the Archive screen
        // from this same read instead of a second parse.
        let archive_column = ids.iter().any(|id| id == TaskStatus::Archive.as_str());
        // Subagents live inside their parent's run, never in a column.
        let (subagent_tasks, all_tasks): (Vec<Task>, Vec<Task>) =
            all_tasks.into_iter().partition(Task::is_subagent);
        let mut subagents: HashMap<String, Vec<Task>> = HashMap::new();
        for sub in subagent_tasks {
            if let Some(parent) = sub.parent_task.clone() {
                subagents.entry(parent).or_default().push(sub);
            }
        }
        for subs in subagents.values_mut() {
            subs.sort_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));
        }
        let (mut archived, mut tasks): (Vec<Task>, Vec<Task>) = all_tasks
            .into_iter()
            .partition(|task| task.status == TaskStatus::Archive && !archive_column);
        sort_tasks(&mut tasks, sort_by, order);
        sort_tasks(&mut archived, "updated", "desc");
        let task_refs: Vec<&Task> = tasks.iter().collect();
        // Every task's thread file is read for its suggestion badge; on a
        // cold open that dominates, so it runs on worker threads while this
        // one reads sessions and the sync journal.
        let threads = ops.thread_manager()?;
        let (sessions, suggestions) = thread::scope(|scope| {
            let suggestions = scope.spawn(|| suggestion_counts(&threads, &tasks, previous));
            let previous_runs = previous.map(|board| &board.remote_runs);
            let sessions = SessionView::load(ops, &task_refs, &subagents, previous_runs).and_then(
                |sessions| {
                    let extras = Self::load_extras(ops, &task_refs, &sessions.states)?;
                    Ok((sessions, extras))
                },
            );
            let suggestions = suggestions
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
            (sessions, suggestions)
        });
        let (sessions, extras) = sessions?;
        let mut stamps = stamps;
        if sessions.runs_stale {
            stamps.sessions = STALE_SESSIONS;
        }
        for task in tasks {
            grouped
                .entry(task.status.as_str().to_string())
                .or_default()
                .push(task);
        }
        let columns = ids
            .iter()
            .enumerate()
            .map(|(index, id)| BoardColumn {
                id: id.clone(),
                name: names.get(index).cloned().unwrap_or_else(|| id.clone()),
                tasks: grouped.remove(id).unwrap_or_default(),
            })
            .collect();
        Ok(Self {
            columns,
            extras,
            session_states: sessions.states,
            session_deadlines: sessions.deadlines,
            session_wait_deadlines: sessions.wait_deadlines,
            session_wait_notes: sessions.wait_notes,
            session_wait_subagents: sessions.wait_subagents,
            subagents,
            sub_runs: sessions.sub_runs,
            remote_runs: sessions.remote_runs,
            suggestions,
            designer_bot: orch.designer.enabled,
            promptmax_bot: orch.promptmax.bot.enabled,
            reviewer_bot: orch.reviewer.enabled,
            stamps,
            archived,
            task_cache,
        })
    }

    /// Bring the snapshot up to `stamps` when only sidecar files changed:
    /// sessions (heartbeats, waits, exits) and threads (posts, answers).
    /// Tasks did not change, so they are not read again.
    pub fn refresh_sidecars(&mut self, ops: &Operations, stamps: BoardStamps) -> Result<()> {
        let sessions_changed = stamps.sessions != self.stamps.sessions;
        let threads_changed = stamps.threads != self.stamps.threads;
        let tasks: Vec<&Task> = self
            .columns
            .iter()
            .flat_map(|column| column.tasks.iter())
            .collect();
        // The stranded-session check consults open questions, so a thread
        // change can flip a card's state as well.
        let mut runs_stale = false;
        if sessions_changed || threads_changed {
            let sessions =
                SessionView::load(ops, &tasks, &self.subagents, Some(&self.remote_runs))?;
            runs_stale = sessions.runs_stale;
            self.extras = Self::load_extras(ops, &tasks, &sessions.states)?;
            self.session_states = sessions.states;
            self.session_deadlines = sessions.deadlines;
            self.session_wait_deadlines = sessions.wait_deadlines;
            self.session_wait_notes = sessions.wait_notes;
            self.session_wait_subagents = sessions.wait_subagents;
            self.sub_runs = sessions.sub_runs;
            self.remote_runs = sessions.remote_runs;
        }
        if threads_changed {
            let mut suggestions = HashMap::new();
            for task in &tasks {
                let cached = self.suggestions.get(&task.id).copied();
                suggestions.insert(task.id.clone(), ops.suggestion_count(&task.id, cached)?);
            }
            self.suggestions = suggestions;
        }
        self.stamps = stamps;
        if runs_stale {
            self.stamps.sessions = STALE_SESSIONS;
        }
        Ok(())
    }

    /// Question previews and waiting-agent flags for questioned tasks only,
    /// so a snapshot rebuild stays cheap for ordinary boards.
    fn load_extras(
        ops: &Operations,
        tasks: &[&Task],
        session_states: &HashMap<String, SessionState>,
    ) -> Result<HashMap<String, CardExtra>> {
        let mut extras = HashMap::new();
        for task in tasks.iter().filter(|task| task.has_questions) {
            let question_preview = ops
                .first_open_question(&task.id)?
                .map(|message| message.body.lines().next().unwrap_or_default().to_string());
            let waiting = task.interactive
                && question_preview.is_some()
                && session_states.get(&task.id) == Some(&SessionState::Live);
            extras.insert(
                task.id.clone(),
                CardExtra {
                    question_preview,
                    waiting,
                },
            );
        }
        Ok(extras)
    }
}

/// A completion the human can finish reading: Review or Done, with the
/// completion stamp. A question parked in Review has neither, so scrolling
/// its thread must not drop the unseen marker.
fn completed_for_read(task: &Task) -> bool {
    task.completed_at.is_some() && matches!(task.status, TaskStatus::Review | TaskStatus::Done)
}

/// Suggestion badge counts for `tasks`, reusing `previous` for unchanged
/// thread files. A cold open parses every thread, so the tasks are split
/// across cores; a reload is mostly `stat`s.
fn suggestion_counts(
    threads: &ThreadManager,
    tasks: &[Task],
    previous: Option<&BoardSnapshot>,
) -> HashMap<String, SuggestionCount> {
    const MIN_CHUNK: usize = 16;
    let workers = thread::available_parallelism().map_or(1, |n| n.get());
    let chunk = tasks.len().div_ceil(workers).max(MIN_CHUNK);
    let count = |task: &Task| {
        let cached = previous.and_then(|board| board.suggestions.get(&task.id).copied());
        let count = Operations::suggestion_count_in(threads, &task.id, cached);
        (task.id.clone(), count)
    };
    thread::scope(|scope| {
        let workers: Vec<_> = tasks
            .chunks(chunk)
            .map(|chunk| scope.spawn(move || chunk.iter().map(count).collect::<Vec<_>>()))
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| {
                worker
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
            .collect()
    })
}

/// Per-task session state, liveness deadlines and wait notes of a board.
struct SessionView {
    states: HashMap<String, SessionState>,
    deadlines: HashMap<String, chrono::NaiveDateTime>,
    wait_deadlines: HashMap<String, chrono::NaiveDateTime>,
    wait_notes: HashMap<String, String>,
    wait_subagents: HashMap<String, Vec<String>>,
    /// Subagents' last sessions, by subagent id (see [`SubRun`]).
    sub_runs: HashMap<String, SubRun>,
    remote_runs: HashMap<String, Vec<crate::core::sync::RunDescriptor>>,
    /// The sync lock was busy and `remote_runs` are the previous ones.
    runs_stale: bool,
}

/// Sessions stamp of a snapshot whose remote runs could not be read: never
/// equal to a real fingerprint, so the next tick re-reads the sidecars.
const STALE_SESSIONS: Fingerprint = (u64::MAX, 0, 0);

impl SessionView {
    /// `previous_runs` stands in for the remote runs while the sync lock is
    /// busy: a refresh never waits on it.
    fn load(
        ops: &Operations,
        tasks: &[&Task],
        subagents: &HashMap<String, Vec<Task>>,
        previous_runs: Option<&HashMap<String, Vec<crate::core::sync::RunDescriptor>>>,
    ) -> Result<Self> {
        let heartbeat_timeout = ops.config.get_threshold("session_heartbeat_timeout")?;
        let session_mgr = SessionManager::new(&ops.storage.project_path);
        let sessions_by_id = session_mgr
            .list_sessions_with_state(heartbeat_timeout)
            .into_iter()
            .map(|(session, state)| {
                let deadline = match state {
                    SessionState::Live => (session.status == SessionStatus::Active)
                        .then(|| session.last_seen + chrono::Duration::seconds(heartbeat_timeout)),
                    // A waiting card flips to crashed when the declared
                    // deadline passes; the resume relaunch then reloads it.
                    SessionState::Waiting => session.wait_until,
                    SessionState::Crashed => None,
                };
                (session.id.clone(), (session, state, deadline))
            })
            .collect::<HashMap<_, _>>();
        let own_session = |task: &Task| {
            let session_id = task.session.as_ref()?;
            let entry = sessions_by_id.get(session_id)?;
            (entry.0.task_id == task.id).then_some(entry)
        };
        let mut view = SessionView {
            states: HashMap::new(),
            deadlines: HashMap::new(),
            wait_deadlines: HashMap::new(),
            wait_notes: HashMap::new(),
            wait_subagents: HashMap::new(),
            sub_runs: HashMap::new(),
            remote_runs: HashMap::new(),
            runs_stale: false,
        };
        match crate::core::sync::remote_runs_for_tasks_nowait(
            &ops.storage.project_path,
            tasks.iter().map(|task| task.id.as_str()),
        )? {
            Some(runs) => view.remote_runs = runs.into_iter().collect(),
            None => {
                view.remote_runs = previous_runs.cloned().unwrap_or_default();
                view.runs_stale = true;
            }
        }
        for task in tasks {
            let Some((session, state, deadline)) = own_session(task) else {
                continue;
            };
            view.states.insert(task.id.clone(), *state);
            if let Some(deadline) = deadline {
                view.deadlines.insert(task.id.clone(), *deadline);
            }
            if *state == SessionState::Waiting {
                if let Some(deadline) = deadline {
                    view.wait_deadlines.insert(task.id.clone(), *deadline);
                }
                if let Some(note) = &session.wait_note {
                    view.wait_notes.insert(task.id.clone(), note.clone());
                }
                if session.wait_trigger.is_some() {
                    view.wait_subagents
                        .insert(task.id.clone(), session.wait_for.clone());
                }
            }
        }
        // Subagent sessions: the parent's card badge and detail rows read
        // them. Closed sessions leave the active map, so those are read from
        // disk for their run span.
        for sub in subagents.values().flatten() {
            let Some(session_id) = sub.session.as_deref() else {
                continue;
            };
            let run = match sessions_by_id.get(session_id) {
                Some((session, state, _)) if session.task_id == sub.id => Some(SubRun {
                    state: Some(*state),
                    started_at: session.started_at,
                    ended_at: session
                        .ended_at
                        .or((*state == SessionState::Crashed).then_some(session.last_seen)),
                }),
                _ => session_mgr.load_session(session_id).map(|session| SubRun {
                    state: None,
                    started_at: session.started_at,
                    ended_at: Some(session.ended_at.unwrap_or(session.last_seen)),
                }),
            };
            if let Some(run) = run {
                view.sub_runs.insert(sub.id.clone(), run);
            }
        }
        // A missing session file on In Progress is stranded. A Closed record
        // is the last agent finishing cleanly — leave the card idle so `r`
        // is Run. Painting Closed as Crashed was the Idle Racer lie.
        for task in tasks {
            if task.status == TaskStatus::InProgress
                && task.run_phase != Some(RunPhase::Queued)
                && let Some(session_id) = task.session.as_deref()
                && !view.states.contains_key(&task.id)
                && !view.remote_runs.contains_key(&task.id)
                && !(task.has_questions && ops.first_open_question(&task.id)?.is_some())
                && session_mgr.load_session(session_id).is_none()
            {
                view.states.insert(task.id.clone(), SessionState::Crashed);
            }
        }
        Ok(view)
    }
}

/// `1h 04m`, `12m 30s`, or `45s` from a non-negative second count.
fn format_elapsed(seconds: i64) -> String {
    let (h, m, s) = (seconds / 3600, (seconds % 3600) / 60, seconds % 60);
    if h > 0 {
        format!("{h}h {m:02}m")
    } else if m > 0 {
        format!("{m}m {s:02}s")
    } else {
        format!("{s}s")
    }
}

fn refreshing_limits_status(provider: &str) -> String {
    format!("Refreshing {provider} limits…")
}

fn already_refreshing_limits_status(provider: &str) -> String {
    format!("{provider} limits are already refreshing")
}

/// What a click-driven refresh actually achieved. "updated" only when the
/// provider now holds live numbers; a fallback to older data or a failure
/// says so instead of claiming success.
fn limits_refresh_outcome(
    provider: &str,
    entry: Option<&crate::core::limits::ProviderLimits>,
    now: i64,
) -> String {
    use crate::core::limits::{ProviderState, format_span};
    let Some(entry) = entry else {
        return format!("{provider} limits not refreshed: no data");
    };
    let reason = match &entry.state {
        ProviderState::Ready if entry.windows.is_empty() => "no data".to_string(),
        ProviderState::Ready => match entry.data_age(now).filter(|age| *age >= 60) {
            Some(age) => format!("showing data from {} ago", format_span(age)),
            None => return format!("{provider} limits updated"),
        },
        ProviderState::SignedOut => "signed out".to_string(),
        ProviderState::NotConfigured => "not configured".to_string(),
        ProviderState::Unavailable(detail) => detail.clone(),
    };
    format!("{provider} limits not refreshed: {reason}")
}

fn is_limits_progress_status(status: &str) -> bool {
    status.contains(" limits…") || status.ends_with(" limits are already refreshing")
}

fn next_index(current: usize, len: usize) -> usize {
    if len == 0 {
        0
    } else {
        current.saturating_add(1).min(len - 1)
    }
}

pub(super) fn normalize_command_key(mut key: KeyEvent) -> KeyEvent {
    let KeyCode::Char(ch) = key.code else {
        return key;
    };
    let normalized = match ch {
        'й' | 'Й' => 'q',
        'ц' | 'Ц' => 'w',
        'у' | 'У' => 'e',
        'е' | 'Е' => 't',
        'к' => 'r',
        'К' => 'R',
        'н' | 'Н' => 'y',
        'и' | 'И' => 'b',
        'г' | 'Г' => 'u',
        'ф' => 'a',
        'Ф' => 'A',
        'ы' => 's',
        'Ы' => 'S',
        'в' | 'В' => 'd',
        'л' | 'Л' => 'k',
        'д' | 'Д' => 'l',
        'с' | 'С' => 'c',
        'м' | 'М' => 'v',
        'т' | 'Т' => 'n',
        'ь' | 'Ь' => 'm',
        'ч' | 'Ч' => 'x',
        'щ' | 'Щ' => 'o',
        'з' => 'p',
        'З' => 'P',
        '.' => '/',
        ',' => '?',
        _ => ch,
    };
    key.code = KeyCode::Char(normalized);
    key
}

/// The keys terminals and dictation tools use to paste: `Ctrl+V`,
/// `Ctrl+Shift+V`, and `Shift+Insert`.
pub(super) fn is_paste_shortcut(key: KeyEvent) -> bool {
    let key = normalize_command_key(key);
    match key.code {
        KeyCode::Char('v' | 'V') => {
            key.modifiers == KeyModifiers::CONTROL
                || key.modifiers == KeyModifiers::CONTROL | KeyModifiers::SHIFT
        }
        KeyCode::Insert => key.modifiers == KeyModifiers::SHIFT,
        _ => false,
    }
}

pub(super) fn is_ctrl_c(key: KeyEvent) -> bool {
    let key = normalize_command_key(key);
    matches!(
        (key.code, key.modifiers),
        (KeyCode::Char('c'), KeyModifiers::CONTROL)
    )
}

fn lines_or_empty(text: &str) -> Vec<String> {
    let lines = text.lines().map(sanitize_terminal_text).collect::<Vec<_>>();
    if lines.is_empty() {
        vec![String::new()]
    } else {
        lines
    }
}

fn textarea_text(textarea: &TextArea<'_>) -> String {
    textarea.lines().join("\n")
}

/// A one-line selector's value, `None` while blank (follow the board).
fn nonblank_text(textarea: &TextArea<'_>) -> Option<String> {
    Some(textarea_text(textarea).trim().to_string()).filter(|text| !text.is_empty())
}

/// Bytes of `.kanban/logs/<session>.log` kept by the log-view pager. Enough
/// for a useful tail without holding a multi-megabyte agent log in memory.
const LOG_TAIL_BYTES: usize = 64 * 1024;

pub(super) fn load_log_tail(project_path: &Path, session_id: &str) -> Vec<String> {
    if crate::core::session::SessionManager::validate_session_id(session_id).is_err() {
        return vec!["(invalid session id)".to_string()];
    }
    let log_file = project_path
        .join(".kanban")
        .join("logs")
        .join(format!("{session_id}.log"));
    // The pager re-reads every tick while following, and agent logs grow
    // without bound, so only the shown tail is read.
    let tail = (|| {
        use std::io::{Read, Seek, SeekFrom};
        let mut file = fs::File::open(&log_file)?;
        let len = file.metadata()?.len();
        let skipped = len.saturating_sub(LOG_TAIL_BYTES as u64);
        file.seek(SeekFrom::Start(skipped))?;
        let mut bytes = Vec::with_capacity((len - skipped) as usize);
        file.read_to_end(&mut bytes)?;
        std::io::Result::Ok((skipped, bytes))
    })();
    let Ok((skipped, bytes)) = tail else {
        return vec!["(no log file for this session)".to_string()];
    };
    let text = String::from_utf8_lossy(&bytes);
    let mut lines = text.lines().map(sanitize_terminal_text).collect::<Vec<_>>();
    if skipped > 0 {
        if !lines.is_empty() {
            // The byte cut almost certainly split the first line.
            lines.remove(0);
        }
        lines.insert(0, format!("… older output omitted ({skipped} bytes)"));
    }
    if lines.is_empty() {
        lines.push("(log is empty)".to_string());
    }
    lines
}

/// Re-run the last frame's layout of `textarea` in `area` (its bordered
/// rectangle) on a scratch buffer. Fields drawn from a clone never write their
/// scroll position back, so this makes the stored viewport match the screen
/// before the mouse reads or moves it.
fn sync_textarea_viewport(textarea: &TextArea<'static>, area: Rect) {
    let area = if textarea.block().is_some() {
        area
    } else {
        inner_rect(area)
    };
    let mut scratch = Buffer::empty(area);
    ratatui::widgets::Widget::render(textarea, area, &mut scratch);
}

fn inner_rect(area: Rect) -> Rect {
    area.inner(ratatui::layout::Margin {
        horizontal: 1,
        vertical: 1,
    })
}

/// First visible screen row and column of a just-rendered textarea, probed
/// through the public cursor API: `InViewport` clamps a caret parked at the
/// top-left corner of the text onto the viewport's top-left corner.
fn textarea_scroll_top(textarea: &TextArea<'static>) -> (usize, usize) {
    let mut probe = textarea.clone();
    probe.cancel_selection();
    let col = if textarea.wrap_mode() == WrapMode::None {
        // Without soft wrap a data line is one screen row, and the row that
        // holds the caret is on screen with its own line long enough to reach
        // the horizontal scroll offset.
        probe.move_cursor(CursorMove::Head);
        probe.move_cursor(CursorMove::InViewport);
        probe.screen_cursor().col
    } else {
        0
    };
    probe.move_cursor(CursorMove::Jump(0, 0));
    probe.move_cursor(CursorMove::InViewport);
    (probe.screen_cursor().row, col)
}

/// Move the caret of `textarea`, drawn in the bordered `area`, to the
/// terminal cell `(x, y)`. Points past an edge land on the nearest text, one
/// row/column beyond the viewport, so a drag past the border scrolls. An
/// ongoing selection keeps its anchor and extends to the new caret.
fn place_textarea_caret(textarea: &mut TextArea<'static>, area: Rect, x: u16, y: u16) {
    sync_textarea_viewport(textarea, area);
    let inner = inner_rect(area);
    let (top_row, top_col) = textarea_scroll_top(textarea);
    let offset =
        |pos: u16, start: u16, top: usize| (top + usize::from(pos)).saturating_sub(start.into());
    let row = offset(y, inner.y, top_row);
    let col = offset(x, inner.x, top_col);
    textarea.move_cursor(CursorMove::Jump(0, 0));
    for _ in 0..row {
        let before = textarea.cursor();
        textarea.move_cursor(CursorMove::Down);
        if textarea.cursor() == before {
            break;
        }
    }
    // Walk right along the screen row; a wide glyph straddling the click
    // keeps the caret before it.
    loop {
        let here = textarea.screen_cursor();
        if here.col >= col {
            break;
        }
        let before = textarea.cursor();
        textarea.move_cursor(CursorMove::Forward);
        let next = textarea.screen_cursor();
        if textarea.cursor() == before {
            break;
        }
        if next.row != here.row || next.col > col {
            let ratatui_textarea::DataCursor(line, offset) = before;
            textarea.move_cursor(CursorMove::Jump(
                u16::try_from(line).unwrap_or(u16::MAX),
                u16::try_from(offset).unwrap_or(u16::MAX),
            ));
            break;
        }
    }
}

/// Move the caret of the text field `input` — `textarea` drawn in `area` —
/// to the terminal cell `(x, y)`, dispatching on the field kind: the detail's
/// answer preview is a joined single row with its own window math.
fn place_input_caret(
    input: TextInput,
    textarea: &mut TextArea<'static>,
    area: Rect,
    x: u16,
    y: u16,
) {
    match input {
        TextInput::DetailAnswer => place_answer_caret(textarea, area, x),
        _ => place_textarea_caret(textarea, area, x, y),
    }
}

/// Move the caret of the detail's custom-answer preview to the terminal
/// column `x`. The panel draws `lines.join(" ")` into one row from
/// `hitbox.x + 2 + width(ANSWER_LABEL)` (marker + label) with a window that
/// keeps the caret visible (see `render_answer_panel`), so the clicked
/// display column is mapped back through that window to a data position.
/// `y` is ignored: the preview is one row.
fn place_answer_caret(textarea: &mut TextArea<'static>, area: Rect, x: u16) {
    use unicode_width::UnicodeWidthChar;
    let lines: Vec<&str> = textarea.lines().iter().map(String::as_str).collect();
    let ratatui_textarea::DataCursor(row, col) = textarea.cursor();
    // Display column of the caret inside the joined text: every preceding
    // line contributes its width plus the ` ` joiner.
    let cursor_col = lines
        .iter()
        .take(row)
        .map(|line| UnicodeWidthStr::width(*line) + 1)
        .sum::<usize>()
        + lines
            .get(row)
            .map(|line| {
                line.chars()
                    .take(col)
                    .map(|ch| ch.width().unwrap_or(0))
                    .sum::<usize>()
            })
            .unwrap_or(0);
    // `area` is the hitbox row (the panel inset by the border): the visible
    // window is `width - 2 - 19` columns wide, the text starts after the
    // `› ` marker and the label.
    let content_width = area.width.saturating_sub(17).max(1) as usize;
    let window_start = cursor_col.saturating_sub(content_width.saturating_sub(1));
    let clicked = usize::from(x)
        .saturating_sub(usize::from(area.x.saturating_add(2)))
        .saturating_sub(UnicodeWidthStr::width(super::detail::ANSWER_LABEL))
        + window_start;
    // Walk the joined lines to the (row, column) under `clicked` display
    // columns; a click inside a wide glyph parks the caret before it.
    let mut remaining = clicked;
    for (row, line) in lines.iter().enumerate() {
        let line_width = UnicodeWidthStr::width(*line);
        if remaining <= line_width {
            let mut col = 0usize;
            for ch in line.chars() {
                if remaining == 0 {
                    break;
                }
                let width = ch.width().unwrap_or(0);
                if remaining < width {
                    break;
                }
                remaining -= width;
                col += 1;
            }
            textarea.move_cursor(CursorMove::Jump(
                u16::try_from(row).unwrap_or(u16::MAX),
                u16::try_from(col).unwrap_or(u16::MAX),
            ));
            return;
        }
        remaining -= line_width + 1;
    }
    // Past the end: park the caret on the final character.
    let last = lines.len().saturating_sub(1);
    textarea.move_cursor(CursorMove::Jump(
        u16::try_from(last).unwrap_or(u16::MAX),
        u16::try_from(lines[last].chars().count()).unwrap_or(u16::MAX),
    ));
}

/// The text a textarea's selection covers, if it covers any.
fn textarea_selected_text(textarea: &TextArea<'static>) -> Option<String> {
    let ((start_row, start_col), (end_row, end_col)) = textarea.selection_range()?;
    if (start_row, start_col) == (end_row, end_col) {
        return None;
    }
    let lines = textarea.lines();
    let slice = |row: usize, from: usize, to: Option<usize>| {
        let chars = lines[row].chars().skip(from);
        match to {
            Some(to) => chars.take(to.saturating_sub(from)).collect::<String>(),
            None => chars.collect(),
        }
    };
    if start_row == end_row {
        return Some(slice(start_row, start_col, Some(end_col)));
    }
    let mut parts = vec![slice(start_row, start_col, None)];
    parts.extend(lines[start_row + 1..end_row].iter().cloned());
    parts.push(slice(end_row, 0, Some(end_col)));
    Some(parts.join("\n"))
}

fn input_single_line(textarea: &mut TextArea<'static>, key: KeyEvent) {
    if matches!(key.code, KeyCode::Enter) {
        return;
    }
    textarea.input(key);
}

/// Feed a multiline textarea, then rescue the cursor at the vertical ends:
/// with soft wrap enabled `Up` on the first visual row and `Down` on the
/// last are no-ops, so they jump to the line start/end instead. Mid-text
/// `Up`/`Down` always moves the cursor (wrap steps change the column), and
/// re-hitting the key after the jump is an idempotent no-op.
pub(super) fn input_multiline(textarea: &mut TextArea<'static>, key: KeyEvent) {
    let before = textarea.cursor();
    textarea.input(key);
    if textarea.cursor() == before {
        match key.code {
            KeyCode::Up => textarea.move_cursor(CursorMove::Head),
            KeyCode::Down => textarea.move_cursor(CursorMove::End),
            _ => {}
        }
    }
}

/// Whether the caret sits where Up (the very start) or Down (the very end)
/// should leave the textarea for the neighbouring block.
pub(super) fn textarea_at_vertical_edge(textarea: &TextArea<'static>, up: bool) -> bool {
    let ratatui_textarea::DataCursor(row, col) = textarea.cursor();
    if up {
        return row == 0 && col == 0;
    }
    let lines = textarea.lines();
    let last = lines.len().saturating_sub(1);
    row >= last && col >= lines.get(last).map_or(0, |line| line.chars().count())
}

/// Keys that belong to a focused textarea (typing and cursor movement),
/// excluding chorded shortcuts.
/// Flatten pasted text for fields that hold a single line (Enter submits them).
fn one_line_paste(text: &str) -> String {
    sanitize_paste_text(text).replace('\n', " ")
}

/// Detail actions are reachable as Alt+letter from every panel, so `Alt+y`
/// approves even from inside the review editor. Returns the bare key for the
/// hotkey match; Shift survives as an uppercase letter (`Alt+Shift+f` → `F`).
/// Ctrl+Alt is left alone: AltGr arrives that way on some layouts.
fn detail_alt_hotkey(key: KeyEvent) -> Option<KeyEvent> {
    let KeyCode::Char(ch) = key.code else {
        return None;
    };
    if !key.modifiers.contains(KeyModifiers::ALT)
        || !(key.modifiers - KeyModifiers::ALT - KeyModifiers::SHIFT).is_empty()
    {
        return None;
    }
    let ch = if key.modifiers.contains(KeyModifiers::SHIFT) {
        ch.to_uppercase().next().unwrap_or(ch)
    } else {
        ch
    };
    Some(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE))
}

/// A printable key that moves thread focus into the detail's text panel.
/// `[`/`]` stay thread-message selection.
fn is_type_to_edit_key(key: KeyEvent) -> bool {
    matches!(key.code, KeyCode::Char(ch) if ch != '[' && ch != ']')
        && (key.modifiers - KeyModifiers::SHIFT).is_empty()
}

fn is_text_input_key(key: KeyEvent) -> bool {
    matches!(
        key.code,
        KeyCode::Char(_)
            | KeyCode::Backspace
            | KeyCode::Delete
            | KeyCode::Enter
            | KeyCode::Left
            | KeyCode::Right
            | KeyCode::Up
            | KeyCode::Down
            | KeyCode::Home
            | KeyCode::End
            | KeyCode::PageUp
            | KeyCode::PageDown
    ) && !matches!(key.modifiers, KeyModifiers::CONTROL | KeyModifiers::ALT)
}

fn is_word_edit_key(key: KeyEvent) -> bool {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    match key.code {
        KeyCode::Backspace | KeyCode::Delete => ctrl || alt,
        // Ctrl+arrows jump by word; Alt+arrows (without Ctrl — that is AltGr
        // on some layouts) delete the word in the arrow's direction.
        KeyCode::Left | KeyCode::Right => (ctrl && !alt) || (alt && !ctrl),
        KeyCode::Up | KeyCode::Down => ctrl && !alt,
        _ => false,
    }
}

pub(super) fn apply_word_edit(textarea: &mut TextArea<'static>, key: KeyEvent) -> bool {
    if !is_word_edit_key(key) {
        return false;
    }
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    match key.code {
        KeyCode::Backspace => {
            textarea.delete_word();
        }
        KeyCode::Delete => {
            textarea.delete_next_word();
        }
        KeyCode::Left if alt => {
            textarea.delete_word();
        }
        KeyCode::Right if alt => {
            textarea.delete_next_word();
        }
        _ => {
            textarea.input(key);
        }
    }
    true
}

fn contains(area: Rect, x: u16, y: u16) -> bool {
    x >= area.x
        && x < area.x.saturating_add(area.width)
        && y >= area.y
        && y < area.y.saturating_add(area.height)
}

/// `backend/model` key of a pool candidate, the spelling the slot selectors
/// store as option values.
fn candidate_key(candidate: &RoleCandidate) -> String {
    match (candidate.backend.as_deref(), candidate.model.as_deref()) {
        (Some(backend), Some(model)) => format!("{backend}/{model}"),
        (Some(backend), None) => backend.to_string(),
        (None, Some(model)) => model.to_string(),
        (None, None) => String::new(),
    }
}

/// Index of the option with value `key`, or 0 (`— none —`).
fn executor_option_index(modal: &ModalState, key: &str) -> usize {
    modal
        .executor_slot_options
        .iter()
        .position(|option| option.value.as_deref() == Some(key))
        .unwrap_or(0)
}

/// The planned-launch fields of an open task form, validated.
enum PlannedLaunchInput {
    /// Checkbox off: no schedule (an edit clears any pending one).
    None,
    /// Checkbox on with a valid HH:MM: the next local occurrence.
    Some(chrono::NaiveDateTime),
    /// Checkbox on with an empty or unparseable time: keep the dialog open.
    Invalid,
}

fn planned_launch_from_modal(modal: &ModalState) -> PlannedLaunchInput {
    if !modal.planned_launch {
        return PlannedLaunchInput::None;
    }
    match timefmt::parse_hhmm(&modal.launch_time_text()) {
        Some(time) => PlannedLaunchInput::Some(timefmt::next_launch_at(time)),
        None => PlannedLaunchInput::Invalid,
    }
}

fn is_confirmation_modal(modal: &Modal) -> bool {
    matches!(
        modal,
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

fn optional_empty(label: &str) -> Vec<SelectOption> {
    vec![SelectOption {
        label: label.to_string(),
        value: None,
    }]
}

fn options_from_sequence(mapping: Option<&Mapping>, key: &str) -> Option<Vec<SelectOption>> {
    let values = mapping?
        .get(Value::String(key.to_string()))?
        .as_sequence()?;
    Some(
        values
            .iter()
            .filter_map(Value::as_str)
            .map(|value| SelectOption {
                label: value.to_string(),
                value: Some(value.to_string()),
            })
            .collect(),
    )
}

fn mapping_str(mapping: Option<&Mapping>, key: &str) -> Option<String> {
    mapping?
        .get(Value::String(key.to_string()))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn backend_command(backend: &str, backend_settings: Option<&Mapping>) -> String {
    mapping_str(backend_settings, "command").unwrap_or_else(|| backend.to_string())
}

/// (backend, command) pairs for every configured backend whose model/effort
/// catalog kanban can poll, so the TUI can warm and read each one.
fn catalog_backend_commands(config: &BoardConfig) -> Vec<(String, String)> {
    config
        .agents
        .iter()
        .filter_map(|(key, value)| {
            let backend = key.as_str()?;
            if !backend_has_catalog(backend) {
                return None;
            }
            let command = backend_command(backend, value.as_mapping());
            Some((backend.to_string(), command))
        })
        .collect()
}

fn selected_backend_for(auto_launch: &Mapping, modal: &ModalState, slot: AgentSlot) -> String {
    modal
        .backend_text_for(slot)
        .or_else(|| modal.backend_text())
        .or_else(|| {
            auto_launch
                .get("default_agent")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "opencode".to_string())
}

struct SlotSelection {
    backend: usize,
    model: usize,
}

fn slot_selection_snapshot(modal: &ModalState, field: DialogField) -> SlotSelection {
    match ModalState::agent_slot(field).unwrap_or(AgentSlot::Primary) {
        AgentSlot::Primary => SlotSelection {
            backend: modal.backend_selected,
            model: modal.model_selected,
        },
        AgentSlot::Designer => SlotSelection {
            backend: modal.designer_backend_selected(),
            model: modal.designer_model_selected(),
        },
        AgentSlot::Promptmax => SlotSelection {
            backend: modal.promptmax_backend_selected(),
            model: modal.promptmax_model_selected(),
        },
        AgentSlot::Reviewer => SlotSelection {
            backend: modal.reviewer_backend_selected(),
            model: modal.reviewer_model_selected(),
        },
        AgentSlot::Arbiter => SlotSelection {
            backend: modal.arbiter_backend_selected(),
            model: modal.arbiter_model_selected(),
        },
    }
}

fn selector_index(modal: &ModalState, field: DialogField) -> Option<usize> {
    match field {
        DialogField::Backend => Some(modal.backend_selected),
        DialogField::Model => Some(modal.model_selected),
        DialogField::Effort => Some(modal.effort_selected),
        DialogField::Agent => Some(modal.agent_selected),
        DialogField::Theme => Some(modal.theme_selected),
        DialogField::TaskSort => Some(modal.task_sort_selected),
        DialogField::FollowHyprlandTheme
        | DialogField::HideKanbanMessages
        | DialogField::DetailTabDiff
        | DialogField::InheritAgent
        | DialogField::InheritLimits
        | DialogField::InheritCommon
        | DialogField::InheritTaskSort
        | DialogField::InheritDetailTab
        | DialogField::InheritPlacement
        | DialogField::Runner
        | DialogField::InheritDesigner
        | DialogField::InheritReviewer
        | DialogField::ArchiveRetentionDays
        | DialogField::DecisionStaleDays
        | DialogField::SpawnMaxDepth
        | DialogField::SpawnMaxChildren
        | DialogField::InheritExecutor
        | DialogField::InheritSubagents
        | DialogField::SubagentMaxParallel
        | DialogField::ProjectVisibility
        | DialogField::LimitsVisibility
        | DialogField::DecisionList
        | DialogField::DecisionTags
        | DialogField::DecisionTitle
        | DialogField::DecisionSummary
        | DialogField::DecisionBody
        | DialogField::DecisionReason
        | DialogField::DecisionTagList
        | DialogField::DecisionStatus
        | DialogField::DecisionDelete
        | DialogField::BackendOrder
        | DialogField::SyncPanel => None,
        DialogField::ProjectSort => Some(modal.project_sort_selected),
        DialogField::ChainTo => Some(modal.chain_selected),
        DialogField::TargetStatus => Some(modal.status_selected),
        DialogField::MessageKind => Some(modal.kind_selected),
        DialogField::Question => Some(modal.question_selected),
        DialogField::Variant => modal.variant_selected,
        DialogField::DesignerBackend => Some(modal.designer_backend_selected()),
        DialogField::PromptmaxBackend => Some(modal.promptmax_backend_selected()),
        DialogField::DesignerModel => Some(modal.designer_model_selected()),
        DialogField::PromptmaxModel => Some(modal.promptmax_model_selected()),
        DialogField::DesignerEffort => Some(modal.designer.effort_selected),
        DialogField::PromptmaxEffort => Some(modal.promptmax.effort_selected),
        DialogField::DesignerAgent => Some(modal.designer.agent_selected),
        DialogField::PromptmaxAgent => Some(modal.promptmax.agent_selected),
        DialogField::ReviewerBackend => Some(modal.reviewer_backend_selected()),
        DialogField::ReviewerModel => Some(modal.reviewer_model_selected()),
        DialogField::ReviewerEffort => Some(modal.reviewer.effort_selected),
        DialogField::ReviewerAgent => Some(modal.reviewer.agent_selected),
        DialogField::ArbiterBackend => Some(modal.arbiter_backend_selected()),
        DialogField::ArbiterModel => Some(modal.arbiter_model_selected()),
        DialogField::ArbiterEffort => Some(modal.arbiter.effort_selected),
        DialogField::ArbiterAgent => Some(modal.arbiter.agent_selected),
        DialogField::ReviewerOnChanges => Some(modal.reviewer_on_changes_selected),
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
            Some(modal.executor_selected[super::dialogs::executor_slot_index(field)])
        }
        DialogField::Title
        | DialogField::Description
        | DialogField::SubagentInstructions
        | DialogField::AgentSettings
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
        | DialogField::UseOrchestrator
        | DialogField::UsePromptmax
        | DialogField::UseDesigner
        | DialogField::UseReviewer
        | DialogField::PlannedLaunch
        | DialogField::LaunchTime
        | DialogField::EscapeToProjects
        | DialogField::Answer
        | DialogField::Confirm
        | DialogField::Cancel
        | DialogField::PurgeData
        | DialogField::QueueEnabled
        | DialogField::MaxRunningTotal
        | DialogField::MaxRunningDesigner
        | DialogField::MaxRunningReviewer
        | DialogField::MaxRunningExecutor
        | DialogField::MaxRunningPerBackend
        | DialogField::MaxRunningPerBackendModel
        | DialogField::AutoRestartEnabled
        | DialogField::AutoRestartDelays
        | DialogField::DesignerEnabled
        | DialogField::PromptmaxEnabled
        | DialogField::PromptmaxMega
        | DialogField::ReviewerEnabled
        | DialogField::ReviewerMaxRounds
        | DialogField::AutoModeEnabled
        | DialogField::AutoModeArbiter
        | DialogField::AutoModeArbiterTimeout
        | DialogField::AutoModeMaxResolverRuns
        | DialogField::ExecutorWeekThreshold
        | DialogField::ExecutorFiveHourThreshold
        | DialogField::IsolationStatus
        | DialogField::UpdateCheckOnOpen => None,
    }
}

fn add_missing_option(options: &mut Vec<SelectOption>, value: Option<String>) {
    let Some(value) = value else {
        return;
    };
    if options
        .iter()
        .all(|option| option.value.as_deref() != Some(value.as_str()))
    {
        options.push(SelectOption {
            label: value.clone(),
            value: Some(value),
        });
    }
}

fn ensure_config_write_target_is_safe(config: &crate::core::config::Config) -> Result<()> {
    for path in [&config.kanban_dir, &config.config_file] {
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(KanbanError::Permission(format!(
                    "Refusing to save through symlinked {}",
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("config path")
                )));
            }
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}

/// `Config::load` fills compatibility defaults for readers. Before a Settings
/// write, remove legacy auto-launch defaults that were absent in the source so
/// the UI never starts serializing keys it does not own.
fn retain_source_legacy_auto_launch_keys(
    config_file: &Path,
    config: &mut crate::core::config::BoardConfig,
) -> Result<()> {
    let raw = fs::read_to_string(config_file)?;
    let source: Value = serde_yaml_ng::from_str(&raw)?;
    let source_auto_launch = source
        .as_mapping()
        .and_then(|mapping| mapping.get("auto_launch"))
        .and_then(Value::as_mapping);
    for key in ["model", "models", "agent"] {
        if !source_auto_launch.is_some_and(|mapping| mapping.contains_key(key)) {
            config.auto_launch.remove(key);
        }
    }
    Ok(())
}

/// Collapse a project name to one line of printable text short enough for a
/// tab bar. The result is written to the terminal inside an OSC escape, so a
/// control character in a project name must never survive this.
fn window_title_name(name: &str) -> Option<String> {
    let printable = name
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect::<String>();
    let collapsed = printable.split_whitespace().collect::<Vec<_>>().join(" ");
    (!collapsed.is_empty()).then(|| truncate_display(&collapsed, 64))
}

fn default_project_settings() -> TuiSettings {
    TuiSettings {
        project_name: "Projects".to_string(),
        card_height_lines: 4,
        max_tasks_per_column: 100,
        refresh_interval: Duration::from_secs(1),
        theme_name: "dark".to_string(),
        follow_hyprland_theme: false,
        task_sort: TASK_SORT_NUMBER.to_string(),
        escape_to_projects: false,
        project_sort: crate::core::global::PROJECT_SORT_NAME.to_string(),
        hidden_projects: Vec::new(),
        backend_order: Vec::new(),
        hidden_backends: Vec::new(),
        show_limits: true,
        hidden_limits: Vec::new(),
        hide_kanban_messages: false,
        detail_tab_diff: false,
        detail_header_expanded: false,
        limits_refresh_interval: crate::core::limits::DEFAULT_REFRESH_INTERVAL,
    }
}

/// Every inheritable group at its global value, built-in defaults filling
/// whatever the global file leaves out — what Global Settings edits.
pub(crate) fn global_board_view(global: &crate::core::global::GlobalConfig) -> BoardConfig {
    resolve_inherited(
        &BoardConfig::default(),
        &InheritFlags::all(true),
        global,
        &mut Vec::new(),
    )
}

/// Load one inheritable group's values from `config` into the settings form.
/// Selector selections follow from the text once the option lists are
/// (re)populated; the executor slots are set by [`fill_executor_slots`].
fn fill_settings_group(modal: &mut ModalState, config: &BoardConfig, group: InheritGroup) {
    let orch = OrchestrationSettings::from_mapping(&config.orchestration);
    match group {
        InheritGroup::Agent => {
            *modal.backend = TextArea::new(vec![
                mapping_str(Some(&config.auto_launch), "default_agent")
                    .unwrap_or_else(|| "opencode".to_string()),
            ]);
            *modal.role = TextArea::new(vec![config.agent_role().as_str().to_string()]);
            *modal.subagent_model =
                TextArea::new(vec![config.subagent_model().as_str().to_string()]);
        }
        InheritGroup::TaskSort => {
            *modal.task_sort = TextArea::new(vec![
                normalize_task_sort(&tui_string(&config.tui, "task_sort", TASK_SORT_NUMBER))
                    .to_string(),
            ]);
        }
        InheritGroup::DetailTab => modal.detail_tab_diff = detail_tab_is_diff(&config.tui),
        InheritGroup::Placement => {
            modal.runner = Some(config.runner_for(None));
        }
        InheritGroup::Common => {
            modal.hide_kanban_messages = tui_bool(&config.tui, "hide_kanban_messages", false);
            modal.auto_restart_enabled = orch.auto_restart_enabled;
            *modal.auto_restart_delays =
                TextArea::new(vec![format_delays(&orch.auto_restart_delays_minutes)]);
        }
        InheritGroup::Limits => {
            modal.queue_enabled = orch.queue_enabled;
            *modal.max_running_total = TextArea::new(vec![orch.max_running_total.to_string()]);
            *modal.max_running_designer =
                TextArea::new(vec![role_cap(&orch, "designer").to_string()]);
            *modal.max_running_reviewer =
                TextArea::new(vec![role_cap(&orch, "reviewer").to_string()]);
            *modal.max_running_executor =
                TextArea::new(vec![role_cap(&orch, "executor").to_string()]);
            *modal.max_running_per_backend = TextArea::new(lines_or_blank(
                &format_backend_cap_map(&orch.max_running_per_backend),
            ));
            *modal.max_running_per_backend_model = TextArea::new(lines_or_blank(
                &format_sorted_cap_map(&orch.max_running_per_backend_model),
            ));
        }
        InheritGroup::Designer => {
            let bot = &orch.designer;
            modal.designer_enabled = bot.enabled;
            modal.set_backend_text_for(AgentSlot::Designer, bot.backend.as_deref().unwrap_or(""));
            modal.set_model_text_for(AgentSlot::Designer, bot.model.as_deref().unwrap_or(""));
            modal.set_effort_text_for(AgentSlot::Designer, bot.effort.as_deref().unwrap_or(""));
            modal.set_agent_text_for(AgentSlot::Designer, bot.agent.as_deref().unwrap_or(""));
            let promptmax = &orch.promptmax;
            modal.promptmax_enabled = promptmax.bot.enabled;
            modal.promptmax_mega = promptmax.style == PromptmaxStyle::Mega;
            let bot = &promptmax.bot;
            modal.set_backend_text_for(AgentSlot::Promptmax, bot.backend.as_deref().unwrap_or(""));
            modal.set_model_text_for(AgentSlot::Promptmax, bot.model.as_deref().unwrap_or(""));
            modal.set_effort_text_for(AgentSlot::Promptmax, bot.effort.as_deref().unwrap_or(""));
            modal.set_agent_text_for(AgentSlot::Promptmax, bot.agent.as_deref().unwrap_or(""));
        }
        InheritGroup::Reviewer => {
            let bot = &orch.reviewer;
            modal.reviewer_enabled = bot.enabled;
            modal.set_backend_text_for(AgentSlot::Reviewer, bot.backend.as_deref().unwrap_or(""));
            modal.set_model_text_for(AgentSlot::Reviewer, bot.model.as_deref().unwrap_or(""));
            modal.set_effort_text_for(AgentSlot::Reviewer, bot.effort.as_deref().unwrap_or(""));
            modal.set_agent_text_for(AgentSlot::Reviewer, bot.agent.as_deref().unwrap_or(""));
            *modal.reviewer_on_changes = TextArea::new(vec![match bot.on_changes_requested {
                OnChangesRequested::InProgress => "in_progress".to_string(),
                OnChangesRequested::Todo => "todo".to_string(),
            }]);
            *modal.reviewer_max_rounds = TextArea::new(vec![bot.max_rounds.to_string()]);
        }
        InheritGroup::FanOut => {}
        InheritGroup::Subagents => {
            *modal.spawn_max_depth = TextArea::new(vec![orch.subagents.max_depth.to_string()]);
            *modal.spawn_max_children = TextArea::new(vec![
                orch.subagents
                    .max_children
                    .unwrap_or(orch.spawn.max_children)
                    .to_string(),
            ]);
            *modal.subagent_max_parallel =
                TextArea::new(vec![orch.subagents.max_parallel_per_parent.to_string()]);
        }
        InheritGroup::Executor => {
            let thresholds = orch.executors.thresholds;
            *modal.executor_week_threshold =
                TextArea::new(vec![format!("{}", thresholds.week_percent)]);
            *modal.executor_five_hour_threshold =
                TextArea::new(vec![format!("{}", thresholds.five_hour_percent)]);
        }
    }
}

/// Point the six executor-pool slot selectors at `config`'s pools. Needs the
/// slot option list populated first.
fn fill_executor_slots(modal: &mut ModalState, config: &BoardConfig) {
    let orch = OrchestrationSettings::from_mapping(&config.orchestration);
    for (index, phase) in crate::core::config::CHILD_PHASES.iter().enumerate() {
        modal.executor_selected[6 + index] = config
            .child_candidate(phase)
            .map(|c| executor_option_index(modal, &candidate_key(&c)))
            .unwrap_or(0);
    }
    for slot in 0..6usize {
        let candidate = if slot < 3 {
            orch.executors.middle.get(slot)
        } else {
            orch.executors.cheap.get(slot - 3)
        };
        modal.executor_selected[slot] = candidate
            .map(|candidate| executor_option_index(modal, &candidate_key(candidate)))
            .unwrap_or(0);
    }
}

fn load_settings(ops: &Operations) -> Result<TuiSettings> {
    let config = ops.config.load()?;
    let card_height_lines = tui_int(&config.tui, "card_height_lines", 4).max(1) as u16;
    Ok(TuiSettings {
        project_name: tui_string(&config.tui, "name", "Kanban"),
        card_height_lines,
        max_tasks_per_column: tui_int(&config.tui, "max_tasks_per_column", 100).max(1) as usize,
        refresh_interval: Duration::from_secs(
            ops.config.get_threshold("tui_refresh_interval")?.max(1) as u64,
        ),
        theme_name: Theme::normalize_name(&tui_string(&config.tui, "theme", "dark")).to_string(),
        follow_hyprland_theme: tui_bool(&config.tui, "follow_hyprland_theme", false),
        task_sort: normalize_task_sort(&tui_string(&config.tui, "task_sort", TASK_SORT_NUMBER))
            .to_string(),
        escape_to_projects: false,
        project_sort: crate::core::global::PROJECT_SORT_NAME.to_string(),
        hidden_projects: Vec::new(),
        backend_order: Vec::new(),
        hidden_backends: Vec::new(),
        show_limits: tui_bool(&config.tui, "show_limits", true),
        hidden_limits: Vec::new(),
        hide_kanban_messages: tui_bool(&config.tui, "hide_kanban_messages", false),
        detail_tab_diff: detail_tab_is_diff(&config.tui),
        detail_header_expanded: tui_bool(&config.tui, "detail_header_expanded", false),
        limits_refresh_interval: ops
            .config
            .get_threshold("limits_refresh_interval")
            .unwrap_or(crate::core::limits::DEFAULT_REFRESH_INTERVAL)
            .max(30),
    })
}

/// Whether `tui.detail_tab` asks for the Diff tab; anything else (absent,
/// `thread`, unknown) opens the Thread tab.
fn detail_tab_is_diff(tui: &Mapping) -> bool {
    tui.get("detail_tab")
        .and_then(Value::as_str)
        .is_some_and(|tab| tab.trim().eq_ignore_ascii_case("diff"))
}

/// `sort_tasks` arguments for a `tui.task_sort` setting.
fn task_sort_order(task_sort: &str) -> (&'static str, &'static str) {
    match normalize_task_sort(task_sort) {
        TASK_SORT_UPDATED_ASC => ("updated", "asc"),
        TASK_SORT_UPDATED_DESC => ("updated", "desc"),
        TASK_SORT_UPDATED_CHAINS => ("updated_chains", "desc"),
        TASK_SORT_NUMBER_DESC => ("id", "desc"),
        _ => ("id", "asc"),
    }
}

pub(super) fn normalize_task_sort(value: &str) -> &'static str {
    match value {
        TASK_SORT_NUMBER_DESC => TASK_SORT_NUMBER_DESC,
        TASK_SORT_UPDATED_ASC => TASK_SORT_UPDATED_ASC,
        TASK_SORT_UPDATED_CHAINS => TASK_SORT_UPDATED_CHAINS,
        TASK_SORT_UPDATED_DESC | TASK_SORT_LEGACY_COMPLETION => TASK_SORT_UPDATED_DESC,
        _ => TASK_SORT_NUMBER,
    }
}

fn tui_int(map: &Mapping, key: &str, default: i64) -> i64 {
    map.get(Value::String(key.to_string()))
        .and_then(|value| match value {
            Value::Number(number) => number.as_i64(),
            Value::String(text) => text.trim().parse().ok(),
            Value::Bool(value) => Some(i64::from(*value)),
            _ => None,
        })
        .unwrap_or(default)
}

fn tui_string(map: &Mapping, key: &str, default: &str) -> String {
    map.get(Value::String(key.to_string()))
        .and_then(Value::as_str)
        .unwrap_or(default)
        .to_string()
}

fn tui_bool(map: &Mapping, key: &str, default: bool) -> bool {
    map.get(Value::String(key.to_string()))
        .and_then(|value| match value {
            Value::Bool(flag) => Some(*flag),
            Value::String(text) => match text.to_lowercase().as_str() {
                "true" | "yes" | "1" => Some(true),
                "false" | "no" | "0" => Some(false),
                _ => None,
            },
            _ => None,
        })
        .unwrap_or(default)
}

fn role_cap(orch: &OrchestrationSettings, role: &str) -> i64 {
    orch.max_running_per_role.get(role).copied().unwrap_or(0)
}

const BACKEND_CAP_ORDER: [&str; 8] = [
    "claude", "codex", "opencode", "omp", "pi", "omo", "grok", "kimi",
];

fn format_backend_cap_map(map: &HashMap<String, i64>) -> String {
    let mut keys: Vec<&String> = map.keys().collect();
    keys.sort_by(|left, right| {
        match (
            BACKEND_CAP_ORDER.iter().position(|name| name == left),
            BACKEND_CAP_ORDER.iter().position(|name| name == right),
        ) {
            (Some(a), Some(b)) => a.cmp(&b),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => left.cmp(right),
        }
    });
    keys.into_iter()
        .map(|key| format!("{key}: {}", map[key]))
        .collect::<Vec<_>>()
        .join("\n")
}

fn format_sorted_cap_map(map: &HashMap<String, i64>) -> String {
    let mut keys: Vec<&String> = map.keys().collect();
    keys.sort();
    keys.into_iter()
        .map(|key| format!("{key}: {}", map[key]))
        .collect::<Vec<_>>()
        .join("\n")
}

fn format_delays(delays: &[i64]) -> String {
    delays
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

fn lines_or_blank(text: &str) -> Vec<String> {
    if text.is_empty() {
        vec![String::new()]
    } else {
        text.lines().map(str::to_string).collect()
    }
}

struct OrchestrationDraft {
    child_models: [Option<RoleCandidate>; 4],
    executor_middle: Vec<RoleCandidate>,
    executor_cheap: Vec<RoleCandidate>,
    executor_week_percent: f64,
    executor_five_hour_percent: f64,
    queue_enabled: bool,
    max_running_total: i64,
    max_running_per_role: Vec<(String, i64)>,
    max_running_per_backend: Vec<(String, i64)>,
    max_running_per_backend_model: Vec<(String, i64)>,
    auto_restart_enabled: bool,
    auto_restart_delays: Vec<i64>,
    designer_enabled: bool,
    promptmax_enabled: bool,
    promptmax_mega: bool,
    promptmax_backend: Option<String>,
    promptmax_model: Option<String>,
    promptmax_effort: Option<String>,
    promptmax_agent: Option<String>,
    designer_backend: Option<String>,
    designer_model: Option<String>,
    designer_effort: Option<String>,
    designer_agent: Option<String>,
    reviewer_enabled: bool,
    reviewer_backend: Option<String>,
    reviewer_model: Option<String>,
    reviewer_effort: Option<String>,
    reviewer_agent: Option<String>,
    reviewer_on_changes: String,
    reviewer_max_rounds: i64,
}

/// Parse a pool slot selector into a candidate: `backend/model` strings (the
/// option values), `— none —` is skipped.
fn parse_executor_slot(
    modal: &ModalState,
    field: DialogField,
) -> std::result::Result<Option<RoleCandidate>, (DialogField, String)> {
    let slot = executor_slot_index(field);
    Ok(modal.executor_slot_value(slot).map(|key| {
        let (backend, model) = key.split_once('/').unwrap_or((key.as_str(), ""));
        RoleCandidate {
            backend: Some(backend.to_string()),
            model: (!model.is_empty()).then(|| model.to_string()),
            effort: None,
            agent: None,
        }
    }))
}

fn parse_threshold_field(
    modal: &ModalState,
    field: DialogField,
    label: &str,
) -> std::result::Result<f64, (DialogField, String)> {
    let text = match field {
        DialogField::ExecutorWeekThreshold => modal.executor_week_threshold_text(),
        DialogField::ExecutorFiveHourThreshold => modal.executor_five_hour_threshold_text(),
        _ => None,
    };
    let Some(text) = text else {
        return Err((field, format!("{label} cannot be empty")));
    };
    let parsed = text
        .trim()
        .parse::<f64>()
        .map_err(|_| (field, format!("{label} must be a number between 0 and 100")))?;
    if !(0.0..=100.0).contains(&parsed) {
        return Err((field, format!("{label} must be between 0 and 100")));
    }
    Ok(parsed)
}

fn parse_orchestration_modal(
    modal: &ModalState,
) -> std::result::Result<OrchestrationDraft, (DialogField, String)> {
    let executor_middle = [
        parse_executor_slot(modal, DialogField::ExecutorMiddle1)?,
        parse_executor_slot(modal, DialogField::ExecutorMiddle2)?,
        parse_executor_slot(modal, DialogField::ExecutorMiddle3)?,
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    let executor_cheap = [
        parse_executor_slot(modal, DialogField::ExecutorCheap1)?,
        parse_executor_slot(modal, DialogField::ExecutorCheap2)?,
        parse_executor_slot(modal, DialogField::ExecutorCheap3)?,
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    let executor_week_percent = parse_threshold_field(
        modal,
        DialogField::ExecutorWeekThreshold,
        "Executor week quota floor %",
    )?;
    let executor_five_hour_percent = parse_threshold_field(
        modal,
        DialogField::ExecutorFiveHourThreshold,
        "Executor 5h quota floor %",
    )?;
    let max_running_total = parse_cap_field(
        &modal.max_running_total,
        DialogField::MaxRunningTotal,
        "Max running total",
    )?;
    let designer_cap = parse_cap_field(
        &modal.max_running_designer,
        DialogField::MaxRunningDesigner,
        "Max designer tasks",
    )?;
    let reviewer_cap = parse_cap_field(
        &modal.max_running_reviewer,
        DialogField::MaxRunningReviewer,
        "Max reviewer tasks",
    )?;
    let executor_cap = parse_cap_field(
        &modal.max_running_executor,
        DialogField::MaxRunningExecutor,
        "Max executor tasks",
    )?;
    let max_running_per_backend = parse_cap_lines(
        modal,
        &modal.max_running_per_backend,
        DialogField::MaxRunningPerBackend,
        false,
        None,
    )?;
    let default_backend = modal.backend_text();
    let max_running_per_backend_model = parse_cap_lines(
        modal,
        &modal.max_running_per_backend_model,
        DialogField::MaxRunningPerBackendModel,
        true,
        default_backend.as_deref(),
    )?;
    let auto_restart_delays = parse_delays(&modal.auto_restart_delays)?;
    let reviewer_max_rounds = parse_cap_field(
        &modal.reviewer_max_rounds,
        DialogField::ReviewerMaxRounds,
        "Max bounce rounds",
    )?;
    let reviewer_on_changes = modal
        .reviewer_on_changes_text()
        .unwrap_or_else(|| "in_progress".to_string());
    if reviewer_on_changes != "in_progress" && reviewer_on_changes != "todo" {
        return Err((
            DialogField::ReviewerOnChanges,
            "On changes requested must be in_progress or todo".to_string(),
        ));
    }
    Ok(OrchestrationDraft {
        child_models: [
            parse_executor_slot(modal, DialogField::SubInvestigation)?,
            parse_executor_slot(modal, DialogField::SubImplementation)?,
            parse_executor_slot(modal, DialogField::SubFix)?,
            parse_executor_slot(modal, DialogField::SubReview)?,
        ],
        executor_middle,
        executor_cheap,
        executor_week_percent,
        executor_five_hour_percent,
        queue_enabled: modal.queue_enabled,
        max_running_total,
        max_running_per_role: vec![
            ("designer".to_string(), designer_cap),
            ("reviewer".to_string(), reviewer_cap),
            ("executor".to_string(), executor_cap),
        ],
        max_running_per_backend,
        max_running_per_backend_model,
        auto_restart_enabled: modal.auto_restart_enabled,
        auto_restart_delays,
        designer_enabled: modal.designer_enabled,
        promptmax_enabled: modal.promptmax_enabled,
        promptmax_mega: modal.promptmax_mega,
        designer_backend: modal.backend_text_for(AgentSlot::Designer),
        promptmax_backend: modal.backend_text_for(AgentSlot::Promptmax),
        designer_model: modal.model_text_for(AgentSlot::Designer),
        promptmax_model: modal.model_text_for(AgentSlot::Promptmax),
        designer_effort: modal.effort_text_for(AgentSlot::Designer),
        promptmax_effort: modal.effort_text_for(AgentSlot::Promptmax),
        designer_agent: modal.agent_text_for(AgentSlot::Designer),
        promptmax_agent: modal.agent_text_for(AgentSlot::Promptmax),
        reviewer_enabled: modal.reviewer_enabled,
        reviewer_backend: modal.backend_text_for(AgentSlot::Reviewer),
        reviewer_model: modal.model_text_for(AgentSlot::Reviewer),
        reviewer_effort: modal.effort_text_for(AgentSlot::Reviewer),
        reviewer_agent: modal.agent_text_for(AgentSlot::Reviewer),
        reviewer_on_changes,
        reviewer_max_rounds,
    })
}

/// The Auto tab as auto-mode settings; both numbers must be integers, and
/// the arbiter timeout positive.
fn parse_auto_mode(
    modal: &ModalState,
) -> std::result::Result<crate::core::global::AutoMode, (DialogField, String)> {
    let timeout = parse_cap_field(
        &modal.auto_mode_arbiter_timeout,
        DialogField::AutoModeArbiterTimeout,
        "Arbiter timeout",
    )?;
    if timeout == 0 {
        return Err((
            DialogField::AutoModeArbiterTimeout,
            "Arbiter timeout must be at least 1 second".to_string(),
        ));
    }
    let resolver_runs = parse_cap_field(
        &modal.auto_mode_max_resolver_runs,
        DialogField::AutoModeMaxResolverRuns,
        "Max resolver runs",
    )?;
    Ok(crate::core::global::AutoMode {
        enabled: modal.auto_mode_enabled,
        questions: if modal.auto_mode_arbiter {
            AutoQuestions::Arbiter
        } else {
            AutoQuestions::Decide
        },
        arbiter_backend: modal.backend_text_for(AgentSlot::Arbiter),
        arbiter_model: modal.model_text_for(AgentSlot::Arbiter),
        arbiter_effort: modal.effort_text_for(AgentSlot::Arbiter),
        arbiter_agent: modal.agent_text_for(AgentSlot::Arbiter),
        arbiter_timeout_secs: timeout as u64,
        max_resolver_runs: u32::try_from(resolver_runs).unwrap_or(u32::MAX),
    })
}

fn parse_cap_field(
    textarea: &TextArea<'static>,
    field: DialogField,
    label: &str,
) -> std::result::Result<i64, (DialogField, String)> {
    let text = textarea.lines().join("").trim().to_string();
    if text.is_empty() {
        return Err((
            field,
            format!("{label} cannot be empty (0 means unlimited)"),
        ));
    }
    let parsed = text.parse::<i64>().map_err(|_| {
        (
            field,
            format!("{label} must be a non-negative integer (0 means unlimited)"),
        )
    })?;
    if parsed < 0 {
        return Err((
            field,
            format!("{label} must not be negative (0 means unlimited)"),
        ));
    }
    Ok(parsed)
}

fn parse_cap_lines(
    modal: &ModalState,
    textarea: &TextArea<'static>,
    field: DialogField,
    model_keys: bool,
    default_backend: Option<&str>,
) -> std::result::Result<Vec<(String, i64)>, (DialogField, String)> {
    let mut entries = Vec::new();
    for raw in textarea.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if model_keys && line.ends_with('/') && !line.contains(':') {
            return Err((
                field,
                format!(
                    "Max tasks per backend/model needs a model id after the slash (e.g. {}opus: 1)",
                    default_backend.map(|b| format!("{b}/")).unwrap_or_default()
                ),
            ));
        }
        let (key, value) = line
            .rsplit_once(':')
            .ok_or_else(|| (field, format!("Each line must be `key: N`, got {line:?}")))?;
        let key = key.trim();
        let value = value.trim();
        if key.is_empty() {
            return Err((field, "Cap key cannot be empty".to_string()));
        }
        let parsed = value.parse::<i64>().map_err(|_| {
            (
                field,
                format!("Cap for {key} must be a non-negative integer, got {value:?}"),
            )
        })?;
        if parsed < 0 {
            return Err((
                field,
                format!("Cap for {key} must not be negative (0 means unlimited)"),
            ));
        }
        let key = if model_keys {
            canonicalize_backend_model_key(key, default_backend, field)?
        } else {
            key.to_string()
        };
        if model_keys {
            let (backend, _) = OrchestrationSettings::parse_backend_model_key(&key)
                .expect("canonical key has a slash");
            if !is_known_settings_backend(modal, backend) {
                return Err((
                    field,
                    format!(
                        "Unknown backend '{backend}' in `{key}` (use claude/opus, codex/gpt-5.5, or opencode/openai/gpt-5.5)"
                    ),
                ));
            }
        }
        entries.push((key, parsed));
    }
    Ok(entries)
}

fn is_known_settings_backend(modal: &ModalState, backend: &str) -> bool {
    matches!(
        backend,
        "opencode" | "claude" | "codex" | "omp" | "pi" | "omo" | "grok" | "kimi"
    ) || modal
        .backend_options
        .iter()
        .any(|option| option.value.as_deref() == Some(backend))
        || modal.configured_backends.iter().any(|name| name == backend)
}

fn canonicalize_backend_model_key(
    key: &str,
    default_backend: Option<&str>,
    field: DialogField,
) -> std::result::Result<String, (DialogField, String)> {
    if key.ends_with('/') {
        return Err((
            field,
            format!(
                "Max tasks per backend/model needs a model id after the slash (e.g. {}opus: 1)",
                default_backend.map(|b| format!("{b}/")).unwrap_or_default()
            ),
        ));
    }
    let key = if key.contains('/') {
        key.to_string()
    } else if let Some(backend) = default_backend {
        OrchestrationSettings::backend_model_key(backend, key)
    } else {
        return Err((
            field,
            format!("Use `<backend>/<model>` (e.g. claude/opus), not a bare model id: {key}"),
        ));
    };
    let Some((backend, model)) = OrchestrationSettings::parse_backend_model_key(&key) else {
        return Err((
            field,
            format!("Use `<backend>/<model>` (e.g. claude/opus), not a bare model id: {key}"),
        ));
    };
    if backend.is_empty() || model.is_empty() {
        return Err((
            field,
            format!("Use `<backend>/<model>` (e.g. claude/opus), not a bare model id: {key}"),
        ));
    }
    Ok(key)
}

fn parse_delays(
    textarea: &TextArea<'static>,
) -> std::result::Result<Vec<i64>, (DialogField, String)> {
    let text = textarea.lines().join(" ");
    let mut delays = Vec::new();
    for part in text.split(|c: char| c == ',' || c.is_whitespace()) {
        if part.is_empty() {
            continue;
        }
        let parsed = part.parse::<i64>().map_err(|_| {
            (
                DialogField::AutoRestartDelays,
                format!("Restart delays must be positive minutes, got {part:?}"),
            )
        })?;
        if parsed <= 0 {
            return Err((
                DialogField::AutoRestartDelays,
                format!("Restart delays must be positive minutes, got {parsed}"),
            ));
        }
        delays.push(parsed);
    }
    if delays.is_empty() {
        return Err((
            DialogField::AutoRestartDelays,
            "Enter at least one restart delay in minutes (e.g. 1, 30, 270)".to_string(),
        ));
    }
    Ok(delays)
}

/// Serialize one executor-pool entry. A candidate the dialog did not change
/// (same backend/model as the entry it replaces) keeps its hand-written
/// `effort:`/`agent:` — the dialog edits priority order, not personas.
fn pool_entry(previous: Option<&Value>, candidate: &RoleCandidate) -> Value {
    let previous_candidate: Option<RoleCandidate> = previous.and_then(|value| {
        let mapping = value.as_mapping()?;
        let field = |key: &str| -> Option<String> {
            mapping
                .get(Value::String(key.to_owned()))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        Some(RoleCandidate {
            backend: field("backend"),
            model: field("model"),
            effort: field("effort"),
            agent: field("agent"),
        })
    });
    let mut mapping = Mapping::new();
    mapping.insert(
        Value::String("backend".to_string()),
        candidate
            .backend
            .clone()
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    mapping.insert(
        Value::String("model".to_string()),
        candidate
            .model
            .clone()
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    let same_pair = previous_candidate.as_ref().is_some_and(|previous| {
        previous.backend == candidate.backend && previous.model == candidate.model
    });
    if same_pair {
        if let Some(previous) = previous_candidate {
            if let Some(effort) = previous.effort {
                mapping.insert(Value::String("effort".to_string()), Value::String(effort));
            }
            if let Some(agent) = previous.agent {
                mapping.insert(Value::String("agent".to_string()), Value::String(agent));
            }
        }
    }
    Value::Mapping(mapping)
}

/// The validated inheritable groups of a settings form (project or global).
struct SettingsDraft {
    backend: String,
    role: String,
    subagent_model: String,
    task_sort: String,
    orchestration: OrchestrationDraft,
    subagent_caps: Option<[i64; 3]>,
}

fn parse_settings_groups(
    modal: &ModalState,
) -> std::result::Result<SettingsDraft, (DialogField, String)> {
    let Some(backend) = modal.backend_text() else {
        return Err((
            DialogField::AgentSettings,
            "Default backend must be selected".to_string(),
        ));
    };
    let task_sort = normalize_task_sort(
        &modal
            .task_sort_text()
            .unwrap_or_else(|| TASK_SORT_NUMBER.to_string()),
    )
    .to_string();
    let role = textarea_text(&modal.role);
    let subagent_model = textarea_text(&modal.subagent_model);
    if crate::core::config::AgentRole::parse(&role).is_none() {
        return Err((
            DialogField::AgentRole,
            "Role must be executor, auto or orchestrator".into(),
        ));
    }
    if !matches!(
        subagent_model.as_str(),
        "same" | "executor_middle" | "executor_cheap"
    ) {
        return Err((DialogField::SubagentModel, "Invalid subagent model".into()));
    }
    let subagent_caps = if modal.inherit.get(InheritGroup::Subagents) {
        None
    } else {
        let caps = [
            (
                &modal.spawn_max_depth,
                DialogField::SpawnMaxDepth,
                "Maximum subagent depth",
            ),
            (
                &modal.spawn_max_children,
                DialogField::SpawnMaxChildren,
                "Maximum total subagents",
            ),
            (
                &modal.subagent_max_parallel,
                DialogField::SubagentMaxParallel,
                "Maximum parallel subagents",
            ),
        ];
        let mut values = [0; 3];
        for (value, (input, field, label)) in values.iter_mut().zip(caps) {
            let minimum = i64::from(field == DialogField::SubagentMaxParallel);
            *value = input.lines()[0]
                .trim()
                .parse::<i64>()
                .ok()
                .filter(|number| *number >= minimum)
                .ok_or_else(|| {
                    (
                        field,
                        format!("{label} must be an integer of at least {minimum}"),
                    )
                })?;
        }
        Some(values)
    };
    Ok(SettingsDraft {
        backend,
        role,
        subagent_model,
        task_sort,
        orchestration: parse_orchestration_modal(modal)?,
        subagent_caps,
    })
}

/// Write the form's value of every group the dialog edits into `config`.
/// Inherited groups are skipped: their fields only display global values.
fn apply_settings_groups(
    config: &mut BoardConfig,
    modal: &ModalState,
    draft: &SettingsDraft,
) -> Result<()> {
    let edits = |group: InheritGroup| !modal.inherit.get(group);
    if let Some([max_depth, max_children, max_parallel]) = draft.subagent_caps {
        let subagents = ensure_mapping(&mut config.orchestration, "subagents");
        insert_int(subagents, "max_depth", max_depth);
        insert_int(subagents, "max_children", max_children);
        insert_int(subagents, "max_parallel_per_parent", max_parallel);
    }

    if edits(InheritGroup::Placement) {
        config.runner.insert(
            Value::String("default".to_string()),
            serde_yaml_ng::to_value(
                modal
                    .runner
                    .clone()
                    .unwrap_or(crate::core::config::Runner::Auto),
            )?,
        );
    }
    if edits(InheritGroup::Agent) {
        let Some(Value::Mapping(backend_config)) =
            config.agents.get_mut(Value::String(draft.backend.clone()))
        else {
            return Err(KanbanError::Invalid(
                "Selected backend is not configured".to_string(),
            ));
        };
        for (key, value) in [
            ("model", modal.model_text()),
            ("effort", modal.effort_text()),
            ("agent", modal.agent_text()),
        ] {
            backend_config.insert(
                Value::String(key.to_string()),
                value.map(Value::String).unwrap_or(Value::Null),
            );
        }
        config.auto_launch.insert(
            Value::String("default_agent".to_string()),
            Value::String(draft.backend.clone()),
        );
        config.auto_launch.insert(
            Value::String("role".into()),
            Value::String(draft.role.clone()),
        );
        config.auto_launch.insert(
            Value::String("subagent_model".into()),
            Value::String(draft.subagent_model.clone()),
        );
    }
    if edits(InheritGroup::TaskSort) {
        config.tui.insert(
            Value::String("task_sort".to_string()),
            Value::String(draft.task_sort.clone()),
        );
    }
    if edits(InheritGroup::DetailTab) {
        config.tui.insert(
            Value::String("detail_tab".to_string()),
            Value::String(
                if modal.detail_tab_diff {
                    "diff"
                } else {
                    "thread"
                }
                .to_string(),
            ),
        );
    }
    if edits(InheritGroup::Common) {
        config.tui.insert(
            Value::String("hide_kanban_messages".to_string()),
            Value::Bool(modal.hide_kanban_messages),
        );
    }
    // The orchestration draft spans four groups; apply it to a copy and take
    // only the edited groups' keys from it.
    let mut orchestrated = config.clone();
    apply_orchestration_draft(&mut orchestrated.orchestration, &draft.orchestration);
    for group in [
        InheritGroup::Limits,
        InheritGroup::Designer,
        InheritGroup::Reviewer,
        InheritGroup::Executor,
    ] {
        if edits(group) {
            copy_group(config, &orchestrated, group);
        }
    }
    if edits(InheritGroup::Common) {
        let auto_restart = orchestrated.orchestration.get("auto_restart").cloned();
        if let Some(auto_restart) = auto_restart {
            config
                .orchestration
                .insert(Value::String("auto_restart".to_string()), auto_restart);
        }
    }
    Ok(())
}

fn apply_orchestration_draft(orch: &mut Mapping, draft: &OrchestrationDraft) {
    insert_bool(orch, "queue_enabled", draft.queue_enabled);
    // Snapshot the hand-written pools before rewriting them, so entries the
    // dialog left unchanged keep their `effort:`/`agent:` personas.
    let previous_executors = orch
        .get(Value::String("executors".to_owned()))
        .and_then(Value::as_mapping)
        .cloned();
    let previous_pool = |key: &str| -> Vec<Value> {
        previous_executors
            .as_ref()
            .and_then(|executors| executors.get(Value::String(key.to_owned())))
            .and_then(Value::as_sequence)
            .cloned()
            .unwrap_or_default()
    };
    {
        let executors = ensure_mapping(orch, "executors");
        for (phase, candidate) in crate::core::config::CHILD_PHASES
            .into_iter()
            .zip(&draft.child_models)
        {
            if let Some(candidate) = candidate {
                let entry = pool_entry(executors.get(phase), candidate);
                executors.insert(phase.into(), entry);
            } else {
                executors.remove(phase);
            }
        }
        for (key, candidates) in [
            ("middle", &draft.executor_middle),
            ("cheap", &draft.executor_cheap),
        ] {
            let previous = previous_pool(key);
            let entries: Vec<Value> = candidates
                .iter()
                .enumerate()
                .map(|(index, candidate)| pool_entry(previous.get(index), candidate))
                .collect();
            executors.insert(Value::String(key.to_string()), Value::Sequence(entries));
        }
        let thresholds = ensure_mapping(executors, "thresholds");
        thresholds.insert(
            Value::String("week_percent".to_string()),
            Value::Number(draft.executor_week_percent.into()),
        );
        thresholds.insert(
            Value::String("five_hour_percent".to_string()),
            Value::Number(draft.executor_five_hour_percent.into()),
        );
    }
    insert_int(orch, "max_running_total", draft.max_running_total);
    insert_cap_map(orch, "max_running_per_role", &draft.max_running_per_role);
    insert_cap_map(
        orch,
        "max_running_per_backend",
        &draft.max_running_per_backend,
    );
    insert_cap_map(
        orch,
        "max_running_per_backend_model",
        &draft.max_running_per_backend_model,
    );
    let auto_restart = ensure_mapping(orch, "auto_restart");
    insert_bool(auto_restart, "enabled", draft.auto_restart_enabled);
    auto_restart.insert(
        Value::String("delays_minutes".to_string()),
        Value::Sequence(
            draft
                .auto_restart_delays
                .iter()
                .copied()
                .map(|n| Value::Number(n.into()))
                .collect(),
        ),
    );
    let designer = ensure_mapping(orch, "designer");
    insert_bool(designer, "enabled", draft.designer_enabled);
    insert_str_opt(designer, "backend", draft.designer_backend.as_deref());
    insert_str_opt(designer, "model", draft.designer_model.as_deref());
    insert_str_opt(designer, "effort", draft.designer_effort.as_deref());
    insert_str_opt(designer, "agent", draft.designer_agent.as_deref());
    let promptmax = ensure_mapping(designer, "promptmax");
    insert_bool(promptmax, "enabled", draft.promptmax_enabled);
    let style = if draft.promptmax_mega {
        PromptmaxStyle::Mega
    } else {
        PromptmaxStyle::Expanded
    };
    promptmax.insert(
        Value::String("style".into()),
        Value::String(style.as_str().into()),
    );
    insert_str_opt(promptmax, "backend", draft.promptmax_backend.as_deref());
    insert_str_opt(promptmax, "model", draft.promptmax_model.as_deref());
    insert_str_opt(promptmax, "effort", draft.promptmax_effort.as_deref());
    insert_str_opt(promptmax, "agent", draft.promptmax_agent.as_deref());
    let reviewer = ensure_mapping(orch, "reviewer");
    insert_bool(reviewer, "enabled", draft.reviewer_enabled);
    insert_str_opt(reviewer, "backend", draft.reviewer_backend.as_deref());
    insert_str_opt(reviewer, "model", draft.reviewer_model.as_deref());
    insert_str_opt(reviewer, "effort", draft.reviewer_effort.as_deref());
    insert_str_opt(reviewer, "agent", draft.reviewer_agent.as_deref());
    insert_str_opt(
        reviewer,
        "on_changes_requested",
        Some(&draft.reviewer_on_changes),
    );
    insert_int(reviewer, "max_rounds", draft.reviewer_max_rounds);
}

fn ensure_mapping<'a>(parent: &'a mut Mapping, key: &str) -> &'a mut Mapping {
    let yaml_key = Value::String(key.to_string());
    if !matches!(parent.get(&yaml_key), Some(Value::Mapping(_))) {
        parent.insert(yaml_key.clone(), Value::Mapping(Mapping::new()));
    }
    parent
        .get_mut(&yaml_key)
        .and_then(Value::as_mapping_mut)
        .expect("mapping just inserted")
}

fn insert_bool(map: &mut Mapping, key: &str, value: bool) {
    map.insert(Value::String(key.to_string()), Value::Bool(value));
}

fn insert_int(map: &mut Mapping, key: &str, value: i64) {
    map.insert(Value::String(key.to_string()), Value::Number(value.into()));
}

fn insert_str_opt(map: &mut Mapping, key: &str, value: Option<&str>) {
    map.insert(
        Value::String(key.to_string()),
        value
            .map(|text| Value::String(text.to_string()))
            .unwrap_or(Value::Null),
    );
}

fn insert_cap_map(map: &mut Mapping, key: &str, entries: &[(String, i64)]) {
    let mut caps = Mapping::new();
    for (name, value) in entries {
        caps.insert(Value::String(name.clone()), Value::Number((*value).into()));
    }
    map.insert(Value::String(key.to_string()), Value::Mapping(caps));
}

/// What releasing a dragged card over a column will do, phrased for the drag
/// hint: the columns carry run semantics, not just a status change.
fn drop_verb(column_id: &str) -> &'static str {
    if column_id == TaskStatus::InProgress.as_str() {
        "queue it"
    } else if column_id == TaskStatus::Review.as_str() {
        "stop it and start its chain"
    } else {
        "move it and stop its agent"
    }
}

/// Status line for a completed drop, naming only what actually happened.
/// The queued `r` launch on a worker: queue, then pump once.
fn queued_launch(ops: &Operations, task_id: &str, from_detail: bool) -> LaunchReport {
    let task_id = task_id.to_string();
    if let Err(err) = ops.queue_run(&task_id) {
        return LaunchReport {
            status: Some(err.to_string()),
            refresh: true,
            redraw: true,
            ..LaunchReport::default()
        };
    }
    let pump = pump_queue(ops);
    let started = task_started_after_queue_run(ops, &task_id);
    let status = match pump.error {
        Some(error) if !started => error,
        _ => post_queue_run_status(ops, &task_id),
    };
    LaunchReport {
        status: Some(status),
        focus: from_detail.then_some(task_id),
        refresh: true,
        redraw: true,
        ..LaunchReport::default()
    }
}

/// The direct `F` launch on a worker.
fn direct_launch(ops: &Operations, task_id: &str, suffix: &str, from_detail: bool) -> LaunchReport {
    let task_id = task_id.to_string();
    let (status, started) = match ops.start_task(&task_id) {
        Ok(Some(session_id)) => (format!("Started {task_id} → {session_id}{suffix}"), true),
        Ok(None) => match ops.get_task(&task_id) {
            Ok(Some(_)) => (format!("Queued {task_id} on its runner"), true),
            _ => (format!("Task {task_id} not found"), false),
        },
        Err(err) => (err.to_string(), false),
    };
    LaunchReport {
        status: Some(status),
        focus: (started && from_detail).then_some(task_id),
        refresh: true,
        redraw: true,
        ..LaunchReport::default()
    }
}

/// A launch on another node's runner, on a worker.
fn runner_launch(
    ops: &Operations,
    task_id: &str,
    runner: Option<crate::core::sync::NodeRole>,
    queue: bool,
    from_detail: bool,
) -> LaunchReport {
    let task_id = task_id.to_string();
    let result = crate::cli::serve::launch_on_board(ops.data_root(), &task_id, runner, queue);
    let mut report = LaunchReport {
        focus: from_detail.then(|| task_id.clone()),
        refresh: true,
        redraw: true,
        ..Default::default()
    };
    match result {
        Ok(Some(value)) if value.get("alternatives").is_some() => {
            let roles = (
                serde_json::from_value(value["error"]["node"].clone()),
                serde_json::from_value(value["alternatives"][0]["node"].clone()),
            );
            if let (Ok(runner), Ok(other)) = roles {
                report.modal = Some(Modal::RunnerUnavailable {
                    task_id,
                    code: value["error"]["code"].as_str().unwrap_or("").into(),
                    message: value["error"]["message"].as_str().unwrap_or("").into(),
                    runner,
                    other,
                });
            }
        }
        Ok(Some(value)) => {
            report.status = Some(if let Some(error) = value.get("error") {
                format!(
                    "{}: {}",
                    error["code"].as_str().unwrap_or(""),
                    error["message"].as_str().unwrap_or("")
                )
            } else if value["queued"] == true {
                format!(
                    "Queued {task_id} — ждёт {}",
                    value["node"].as_str().unwrap_or("runner")
                )
            } else {
                format!(
                    "Started {task_id} → {}",
                    value["session"].as_str().unwrap_or("")
                )
            })
        }
        Ok(None) => {
            report.status = Some(match ops.start_task(&task_id) {
                Ok(Some(session)) => format!("Started {task_id} → {session}"),
                Ok(None) => format!("Task {task_id} not found"),
                Err(e) => e.to_string(),
            })
        }
        Err(e) => report.status = Some(e.to_string()),
    }
    report
}

/// Best effort stop for a hand-parked task: a task without a live agent is
/// the normal case here, not an error worth showing.
fn stop_task_if_running(ops: &Operations, task_id: &str) -> Result<bool> {
    match ops.stop_task(task_id) {
        Ok(stopped) => Ok(stopped.is_some()),
        Err(KanbanError::Invalid(_)) => Ok(false),
        Err(err) => Err(err),
    }
}

/// The editor's footer text for a store refusal. The snapshot refusal
/// (the record changed elsewhere) is the one the form cannot fix, so it
/// gets the way out; every other error is fixed in the form itself.
fn decision_refusal(verb: &str, err: &KanbanError) -> String {
    if err
        .to_string()
        .starts_with(crate::core::decision::CHANGED_ELSEWHERE)
    {
        format!(
            "{verb} refused: changed elsewhere since it was loaded. Esc closes; reopen to reload."
        )
    } else {
        format!("Could not {verb} decision: {err}")
    }
}

fn drop_status(
    task_id: &str,
    target_status: &str,
    queued: bool,
    stopped: bool,
    chained: usize,
) -> String {
    let mut status = if queued {
        format!("Queued {task_id} in {target_status}")
    } else {
        format!("Moved {task_id} to {target_status}")
    };
    if stopped {
        status.push_str(" · stopped its agent");
    }
    if chained > 0 {
        let plural = if chained == 1 { "task" } else { "tasks" };
        status.push_str(&format!(" · started {chained} chained {plural}"));
    }
    status
}
