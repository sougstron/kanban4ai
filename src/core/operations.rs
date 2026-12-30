//! The single business-logic hub. Both the CLI and the TUI go through this
//! module; it owns CRUD, move/rule enforcement, questions, review edits,
//! chaining, and delegates agent process launching to an [`AgentLauncher`].

/// `author` of the board question the executor-pool gate posts when every
/// candidate is out of quota.
pub const EXECUTOR_POOL_QUESTION_SOURCE: &str = "kanban:executor-pool";

/// The final variant of that question: keep the parked deadline instead of
/// switching providers.
pub const WAIT_FOR_QUOTA_VARIANT: &str = "Wait for the quota window";

/// The launch fields a human can pick on a task (backend, model, effort,
/// agent), compared to tell a real reassignment from a no-op save.
fn launch_assignment(task: &Task) -> [Option<String>; 4] {
    [
        task.agent_backend.clone(),
        task.ai_model.clone(),
        task.ai_effort.clone(),
        task.agent_name.clone(),
    ]
}

fn launch_field_set(value: &Option<String>) -> bool {
    value.as_deref().is_some_and(|text| !text.trim().is_empty())
}

/// Whether the human named at least one launch field before defaults were
/// filled in. A pick that equals the board default is still a pick.
fn launch_fields_pinned(task: &Task) -> bool {
    launch_field_set(&task.agent_backend)
        || launch_field_set(&task.ai_model)
        || launch_field_set(&task.ai_effort)
        || launch_field_set(&task.agent_name)
}

/// What [`Operations::apply_executor_pool`] decided for one task.
#[derive(Debug, Clone, PartialEq)]
pub enum PoolOutcome {
    /// A pool candidate was materialized onto the task.
    Assigned {
        pool: String,
        index: u32,
        label: String,
    },
    /// Every candidate is out of quota: the task parks until `wake_at`.
    Parked {
        wake_at: chrono::NaiveDateTime,
        blocked: Vec<String>,
    },
    /// No pool applies: empty pools or an explicit per-task assignment.
    Unchanged,
}

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::{DateTime, Local, NaiveDateTime};
use regex::Regex;
use serde_json::Value;

use crate::agent::{
    KanbanLauncher, build_agent_prompt, materialize_task_launch_settings, orchestrator_pending,
    promptmax_pending, resolve_bot_launch_settings, resolve_launch_settings,
    resolve_task_launch_settings, upcoming_run_plan,
};
use crate::core::ask_form::AskForm;
use crate::core::config::{
    AgentRole, BoardConfig, Config, ExecutorPools, IsolationCleanup, IsolationLand, IsolationMode,
    IsolationOnConflict, IsolationSeed, IsolationSettings, OnChangesRequested, RoleCandidate,
};
use crate::core::context::{ContextManager, role_for_source};
use crate::core::error::{KanbanError, Result};
use crate::core::executors::{self, Pool, PoolChoice};
use crate::core::graph;
use crate::core::limits;
use crate::core::models::{
    IntegrationState, Message, MessageKind, MessageRole, MessageStatus, Role, RunMode, RunPhase,
    Session, SessionStatus, SubCollected, SubState, Task, TaskStatus,
};
use crate::core::notifier::{DesktopNotifier, NotificationConfig};
use crate::core::project::{Project, ProjectStore, Roots};
use crate::core::provenance::{
    self, ClaudeHarvester, CodexHarvester, InputManifest, KimiHarvester, OpencodeHarvester,
    PiFamilyHarvester, TranscriptHarvester,
};
use crate::core::reply;
use crate::core::scheduler::{Slots, role_for_phase};
use crate::core::session::{SessionManager, SessionState};
use crate::core::stats;
use crate::core::storage::{NewTask, Storage, atomic_write_text, is_subagent_id};
use crate::core::task_diff;
use crate::core::thread::ThreadManager;
use crate::core::timefmt;
use crate::core::vcs;

/// Seam for spawning the actual agent process. Tests inject a recording stub;
/// production uses the configured launcher in [`Operations::new`].
///
/// The launcher receives both roots: board files come from `data_root`, the
/// spawned process runs in `work_path`.
pub trait AgentLauncher {
    fn launch(&self, roots: Roots<'_>, task: &Task, session_id: &str, revert: bool)
    -> Result<bool>;

    /// A copy of this launcher that may move to a worker thread, so a slow
    /// launch (worktree snapshot, tmux spawn) runs off the TUI event thread.
    /// `None` keeps callers on the inline path — the default, which test
    /// stubs rely on for deterministic, synchronous assertions.
    fn detach(&self) -> Option<Box<dyn AgentLauncher + Send>> {
        None
    }

    /// Start a detached auto-mode arbiter that answers the task's open
    /// questions (`kanban arbiter <TASK-ID>`). `Ok(false)` — the default, and
    /// what test stubs keep — means no arbiter started, so the caller falls
    /// back to the `decide` answer.
    fn spawn_arbiter(&self, _roots: Roots<'_>, _task_id: &str) -> Result<bool> {
        Ok(false)
    }
}

/// Test and fallback launcher that deliberately does not spawn processes.
pub struct NoopLauncher;

impl AgentLauncher for NoopLauncher {
    fn launch(
        &self,
        _roots: Roots<'_>,
        _task: &Task,
        _session_id: &str,
        _revert: bool,
    ) -> Result<bool> {
        Ok(false)
    }
}

/// Reject a per-task role or subagent model the board cannot resolve.
fn validate_role_fields(role: Option<&str>, subagent_model: Option<&str>) -> Result<()> {
    if let Some(role) = role
        && AgentRole::parse(role).is_none()
    {
        return Err(KanbanError::Invalid(format!(
            "unknown role {role:?}; use executor, auto or orchestrator"
        )));
    }
    if let Some(model) = subagent_model
        && crate::core::config::SpawnHelperModel::parse(model).is_none()
    {
        return Err(KanbanError::Invalid(format!(
            "unknown subagent model {model:?}; use same, executor_middle or executor_cheap"
        )));
    }
    Ok(())
}

/// Field-wise task update; `Some(new_value)` applies, `None` leaves untouched.
/// Option-valued task fields use `Some(None)` to clear.
#[derive(Debug, Default, Clone)]
pub struct TaskPatch {
    pub title: Option<String>,
    pub description: Option<String>,
    pub status: Option<String>,
    pub ai_model: Option<Option<String>>,
    pub ai_effort: Option<Option<String>>,
    pub agent_backend: Option<Option<String>>,
    pub agent_name: Option<Option<String>>,
    pub interactive: Option<bool>,
    pub permission: Option<Option<String>>,
    /// Compatibility API: readonly=false clears readonly only, never another preset.
    pub clear_legacy_readonly: bool,
    pub silence: Option<bool>,
    pub use_designer: Option<bool>,
    pub use_promptmax: Option<bool>,
    pub use_reviewer: Option<bool>,
    pub use_orchestrator: Option<bool>,
    pub chained_to: Option<Option<String>>,
    /// One-shot scheduled launch; `Some(None)` clears a pending schedule.
    pub launch_at: Option<Option<NaiveDateTime>>,
    /// Replaces the whole dependency set; validated for cycles by
    /// [`Operations::set_dependencies`], which is the only way in from the CLI.
    pub depends_on: Option<Vec<String>>,
    pub needs: Option<Option<String>>,
    pub role_profile: Option<Option<String>>,
    pub agent_role: Option<Option<String>>,
    pub subagent_model: Option<Option<String>>,
    pub session: Option<Option<String>>,
    pub runner: Option<Option<crate::core::config::Runner>>,
}

#[derive(Debug, Default)]
pub struct SpawnRequest {
    pub parent_id: String,
    pub title: String,
    pub description: String,
    pub backend: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub readonly: bool,
    pub depends_on: Vec<String>,
}
#[derive(Debug, serde::Serialize)]
pub struct ChildState {
    pub id: String,
    pub title: String,
    pub state: String,
    pub terminal: bool,
    pub success: bool,
}
#[derive(Debug, serde::Serialize)]
pub struct TaskOutput {
    pub task: Task,
    pub state: ChildState,
    pub digest: String,
    pub diff_stat: Option<String>,
    /// Files the branch changed against its base (subagents only).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub changed_files: Vec<String>,
}

#[derive(Debug, Clone)]
pub enum QuestionRef {
    Index(usize),
    MsgId(String),
}

/// Result of a recorded answer: the answered task plus how many questions are
/// still open and whether the last answer relaunched the agent.
#[derive(Debug, Clone)]
pub struct AnswerOutcome {
    pub task: Task,
    /// Open questions still awaiting a human answer after this one.
    pub remaining: usize,
    /// Session the agent was relaunched on, when the last answer resumed it.
    pub resumed_session: Option<String>,
    /// The paused agent was woken by the answer and parked in the dispatcher
    /// queue instead of launching (`resumed_session` is then `None`).
    pub queued: bool,
}

/// The reviewer bot's only legal exit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Approve,
    Changes(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VerdictRoute {
    HumanReview { exhausted: bool },
    Todo,
    Requeue,
}

/// Drop an orchestrated task's join: a human sending it back to To Do is
/// asking for a fresh plan, and `apply_plan` refuses to plan a task that
/// already carries one. Only the planning task itself is affected — a
/// subtask's `depends_on` is graph structure, not run state, so moving one
/// back to To Do keeps its edges (the readiness sweep will re-queue it).
fn clear_orchestration_join(task: &mut Task) {
    if task.use_orchestrator && task.orchestrated {
        task.orchestrated = false;
        task.depends_on.clear();
    }
}

fn apply_human_review(task: &mut Task, now: NaiveDateTime) {
    task.status = TaskStatus::Review;
    task.run_phase = None;
    task.review_unseen = true;
    task.updated_at = now;
    task.completed_at = Some(now);
}

/// Result of landing an isolated task branch into the work folder (TASK-248).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LandOutcome {
    /// The task never ran in an isolated worktree (or it was already cleaned
    /// up after an earlier landing).
    NotIsolated,
    /// Clean merge: the changed paths were written to the work folder as
    /// ordinary unstaged modifications and the integration ref advanced.
    Landed { changed: Vec<PathBuf> },
    /// Conflicting paths; nothing was written anywhere and the worktree is
    /// kept for resolution.
    Conflict { paths: Vec<String> },
    /// The landing did not run; the reason is on the thread.
    Deferred(String),
}

/// Result of ingesting an orchestrator plan ([`Operations::apply_plan`]).
#[derive(Debug, Clone)]
pub struct PlanOutcome {
    /// The orchestrated task, now the join node of the graph it planned.
    pub parent: Task,
    /// The subtasks, in plan order.
    pub created: Vec<Task>,
}

/// What [`Operations::reconcile_agent_exit`] decided about an exited agent
/// process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentExitOutcome {
    /// Non-zero exit: the session was marked crashed.
    Crashed,
    /// Clean exit with nothing left to do (task completed, moved on, or
    /// waiting for a human answer): the session was closed.
    Closed,
    /// Clean exit inside a declared, unexpired wait: the session stays alive
    /// until its wait deadline relaunches the agent.
    Waiting,
    /// Clean exit that stranded an In Progress task: the agent was relaunched
    /// on the returned session id.
    Resumed(String),
    /// Stranded task, but the auto-resume budget is spent: the session was
    /// marked crashed and the user notified.
    ResumeExhausted,
    /// The task was claimed for a resume session, but launching the agent
    /// failed; the new session was marked crashed.
    LaunchFailed(String),
}

impl AgentExitOutcome {
    /// Short human-readable word for the `AgentStep` exit audit line.
    fn label(&self) -> String {
        match self {
            AgentExitOutcome::Crashed => "Crashed".to_string(),
            AgentExitOutcome::Closed => "Closed".to_string(),
            AgentExitOutcome::Waiting => "Waiting".to_string(),
            AgentExitOutcome::Resumed(session) => format!("Resumed({session})"),
            AgentExitOutcome::ResumeExhausted => "ResumeExhausted".to_string(),
            AgentExitOutcome::LaunchFailed(session) => format!("LaunchFailed({session})"),
        }
    }
}

/// How a crashed run should be retried, read off the transcript's last error
/// event by [`Operations::crash_restart_plan`].
#[derive(Debug, Clone, PartialEq, Eq)]
enum CrashRestart {
    /// The normal `auto_restart.delays_minutes` ladder.
    Backoff,
    /// Stay crashed: the backend called the failure non-retryable.
    Skip,
    /// The provider's plan quota or rate limit is spent: restart when it
    /// resets (or after the fallback delay when the reset is unknown). This
    /// is not the agent's fault, so it costs no crash-restart attempt.
    Quota(Option<NaiveDateTime>),
}

pub(crate) enum RespawnOutcome {
    Spawned(String),
    Noop,
    LaunchFailed(String),
}

/// What [`Operations::wake_expired_waits`] did about one expired declared
/// wait: a pause releases its slot, so ending one either re-enters the
/// dispatcher queue (the normal path) or relaunches directly when the queue
/// could never drain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaitWake {
    /// The pause ended and the task was parked in the dispatcher queue.
    Queued { task_id: String },
    /// The queue cannot dispatch (disabled or auto-launch off); the agent
    /// was relaunched directly on `session_id`.
    Resumed { task_id: String, session_id: String },
}

/// A long-running command started by [`Operations::detach_command`]: fully
/// detached from the agent session, with output and exit status recorded on
/// disk so the relaunched agent can check the result.
#[derive(Debug, Clone)]
pub struct DetachedJob {
    pub pid: u32,
    pub log_file: PathBuf,
    pub status_file: PathBuf,
    pub deadline: chrono::NaiveDateTime,
}

/// Everything needed to rebuild an [`Operations`] on another thread.
/// `Operations` itself is not `Send` (config cache, boxed launcher), so a
/// worker receives this and calls [`OperationsSeed::build`] on its side.
pub struct OperationsSeed {
    data_root: PathBuf,
    work_path: PathBuf,
    project_id: Option<String>,
    launcher: Box<dyn AgentLauncher + Send>,
}

impl OperationsSeed {
    pub fn build(self) -> Operations {
        Operations {
            storage: Storage::new(&self.data_root),
            config: Config::new(&self.data_root),
            work_path: self.work_path,
            project_id: self.project_id,
            launcher: self.launcher,
        }
    }
}

/// See [`Operations::suggestion_count`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SuggestionCount {
    pub stamp: Option<(u128, u64)>,
    pub count: usize,
}

pub struct Operations {
    pub storage: Storage,
    pub config: Config,
    /// Where agents run. Equal to the data root for a board used in place;
    /// the registered project's code folder once the board lives in the store.
    work_path: PathBuf,
    /// Registered project id, when this board came from the store.
    project_id: Option<String>,
    launcher: Box<dyn AgentLauncher>,
}

impl Operations {
    pub(crate) fn launcher(&self) -> &dyn AgentLauncher {
        self.launcher.as_ref()
    }

    pub fn new(project_path: impl AsRef<Path>) -> Self {
        Self::with_launcher(project_path, Box::new(KanbanLauncher))
    }

    pub fn with_launcher(project_path: impl AsRef<Path>, launcher: Box<dyn AgentLauncher>) -> Self {
        let project_path = project_path.as_ref();
        Operations {
            storage: Storage::new(project_path),
            config: Config::new(project_path),
            work_path: project_path.to_path_buf(),
            project_id: None,
            launcher,
        }
    }

    /// Operations on a registered project: board data in the store, agents
    /// launched in the project's code folder.
    pub fn for_project(project: &Project) -> Self {
        Self::for_project_with_launcher(project, Box::new(KanbanLauncher))
    }

    pub fn for_project_with_launcher(project: &Project, launcher: Box<dyn AgentLauncher>) -> Self {
        Operations {
            storage: Storage::new(&project.data_root),
            config: Config::new(&project.data_root),
            work_path: project.work_path.clone(),
            project_id: Some(project.id.clone()),
            launcher,
        }
    }

    /// The board data root: everything under `.kanban` hangs off this.
    pub fn data_root(&self) -> &Path {
        &self.storage.project_path
    }

    /// The folder agents are launched in, and the only path a user's code is
    /// ever read from or written to.
    pub fn work_path(&self) -> &Path {
        &self.work_path
    }

    /// A seed for a worker-thread copy of these operations, or `None` when
    /// the launcher cannot leave this thread.
    pub fn detach(&self) -> Option<OperationsSeed> {
        Some(OperationsSeed {
            data_root: self.data_root().to_path_buf(),
            work_path: self.work_path.clone(),
            project_id: self.project_id.clone(),
            launcher: self.launcher.detach()?,
        })
    }

    pub fn roots(&self) -> Roots<'_> {
        Roots::new(
            self.data_root(),
            self.work_path(),
            self.project_id.as_deref(),
        )
        .with_global_file(self.config.global_file())
    }

    pub(crate) fn thread_manager(&self) -> Result<ThreadManager> {
        ThreadManager::new(self.data_root())
    }

    pub(crate) fn session_manager(&self) -> SessionManager {
        SessionManager::new(self.data_root())
    }

    pub(crate) fn context_manager(&self) -> ContextManager {
        ContextManager::new(self.data_root())
    }

    pub(crate) fn notifier(&self) -> Result<DesktopNotifier> {
        let mapping = self.config.get_notifications()?;
        Ok(DesktopNotifier::new(
            NotificationConfig::from_mapping(&mapping),
            self.notifier_project_name(),
        ))
    }

    /// Display name of this board's registered project, for failure alerts;
    /// `None` when unregistered or the registry cannot be read.
    fn notifier_project_name(&self) -> Option<String> {
        let id = self.project_id.as_deref()?;
        ProjectStore::open()
            .ok()?
            .get(id)
            .ok()?
            .map(|project| project.name)
    }

    fn notify_question(&self, task: &Task, question: &str) {
        if let Ok(notifier) = self.notifier() {
            notifier.question(&task.id, &task.title, question);
        }
    }

    fn notify_completion(&self, task: &Task) {
        if let Ok(notifier) = self.notifier() {
            let status = if task.status == TaskStatus::Review {
                "ready for review".to_string()
            } else {
                task.status.to_string()
            };
            notifier.completion(&task.id, &task.title, &status);
        }
    }

    fn notify_chained_start(&self, task: &Task, target_task_id: &str) {
        if let Ok(notifier) = self.notifier() {
            notifier.chained_start(&task.id, &task.title, target_task_id);
        }
    }

    // ------------------------------------------------------------------ CRUD

    pub fn create_task(&self, new_task: NewTask) -> Result<Task> {
        self.storage
            .create_task(Self::materialize_new_task(&self.config.load()?, new_task)?)
    }

    /// Create directly in the requested board column, without exposing an
    /// intermediate To Do task to other board users.
    pub fn create_task_in_status(&self, new_task: NewTask, status: TaskStatus) -> Result<Task> {
        let new_task = Self::materialize_new_task(&self.config.load()?, new_task)?;
        let task = self.storage.create_task_in_status(new_task, status)?;
        if status == TaskStatus::Review {
            self.trigger_chained_tasks(&task.id)?;
        }
        Ok(task)
    }

    /// Copy a task's user-facing state and thread into a fresh To Do task.
    ///
    /// Run/session and worktree state belongs to the original task lifecycle,
    /// so a copy never inherits a live agent, restart bookkeeping, or isolation.
    pub fn copy_task(&self, task_id: &str) -> Result<Option<Task>> {
        let _guard = self.storage.lock()?;
        let Some(source) = self.storage.load_task(task_id)? else {
            return Ok(None);
        };
        let source_thread = self.thread_manager()?.load(task_id)?;
        let created = self
            .storage
            .create_task_in_status(NewTask::titled(source.title.clone()), TaskStatus::Todo)?;
        let now = timefmt::now();
        let mut copied = source;
        copied.id = created.id;
        copied.set_status(TaskStatus::Todo, now);
        copied.session = None;
        copied.created_at = now;
        copied.updated_at = now;
        copied.completed_at = created.completed_at;
        copied.context_file = None;
        copied.context_size = 0;
        copied.auto_resumes = 0;
        copied.review_unseen = false;
        copied.viewed_files.clear();
        copied.run_phase = None;
        copied.run_failure = None;
        copied.quota_restarts = 0;
        copied.quota_restart = false;
        copied.crash_restarts = 0;
        copied.restart_at = None;
        copied.spawned = false;
        copied.review_rounds = 0;
        copied.designed = false;
        copied.promptmaxed = false;
        // A copy is a fresh root, not a second node of the same graph: it
        // keeps the settings (including `use_orchestrator`) but never the
        // edges, or the duplicate would silently re-join someone else's plan.
        copied.orchestrated = false;
        copied.depends_on = Vec::new();
        copied.parent_task = None;
        copied.roster_index = 0;
        copied.worktree = None;
        copied.branch = None;
        copied.base_commit = None;
        copied.review_tree = None;
        copied.continue_from = None;
        copied.integration = IntegrationState::None;
        self.storage.save_task(&copied)?;

        if !source_thread.messages.is_empty() {
            let threads = self.thread_manager()?;
            threads.discard_thread(&copied.id)?;
            let mut copied_thread = source_thread;
            copied_thread.task_id = copied.id.clone();
            copied_thread.rev = 0;
            copied_thread.base_rev = 0;
            copied_thread.base_messages.clear();
            threads.save(&copied.id, &mut copied_thread)?;
        }

        Ok(Some(copied))
    }

    pub fn update_task(&self, task_id: &str, patch: TaskPatch) -> Result<Option<Task>> {
        let _guard = self.storage.lock()?;
        let Some(mut task) = self.storage.load_task(task_id)? else {
            return Ok(None);
        };
        let assignment_before = launch_assignment(&task);
        validate_role_fields(
            patch.agent_role.as_ref().and_then(Option::as_deref),
            patch.subagent_model.as_ref().and_then(Option::as_deref),
        )?;
        if let Some(runner) = patch.runner {
            task.runner = runner;
        }
        let profile_patched = patch.role_profile.is_some();
        let launch_patched = patch.ai_model.is_some()
            || patch.ai_effort.is_some()
            || patch.agent_backend.is_some()
            || patch.agent_name.is_some();
        if let Some(title) = patch.title {
            task.title = title;
        }
        if let Some(description) = patch.description {
            task.description = description;
        }
        if let Some(status) = patch.status {
            let previous_status = task.status;
            let next_status = status.parse()?;
            task.set_status(next_status, timefmt::now());
            if previous_status != next_status
                && matches!(next_status, TaskStatus::Review | TaskStatus::Done)
            {
                task.completed_at = Some(timefmt::now());
            }
        }
        if let Some(ai_model) = patch.ai_model {
            task.ai_model = ai_model;
        }
        if let Some(ai_effort) = patch.ai_effort {
            task.ai_effort = ai_effort;
        }
        if let Some(agent_backend) = patch.agent_backend {
            task.agent_backend = agent_backend;
        }
        if let Some(agent_name) = patch.agent_name {
            task.agent_name = agent_name;
        }
        if let Some(interactive) = patch.interactive {
            task.interactive = interactive;
        }
        if patch.clear_legacy_readonly && task.permission() == Some("readonly") {
            task.set_permission(None);
        }
        if let Some(permission) = patch.permission {
            if permission.as_deref() != task.permission() {
                self.config
                    .load()?
                    .validate_permission(permission.as_deref())?;
            }
            task.set_permission(permission);
        }
        if let Some(silence) = patch.silence {
            task.silence = silence;
        }
        if let Some(use_designer) = patch.use_designer {
            task.use_designer = use_designer;
        }
        if let Some(use_promptmax) = patch.use_promptmax {
            task.use_promptmax = use_promptmax;
        }
        if let Some(use_reviewer) = patch.use_reviewer {
            task.use_reviewer = use_reviewer;
        }
        if let Some(use_orchestrator) = patch.use_orchestrator {
            task.use_orchestrator = use_orchestrator;
        }
        if let Some(agent_role) = patch.agent_role {
            task.agent_role = agent_role;
        }
        if let Some(subagent_model) = patch.subagent_model {
            task.subagent_model = subagent_model;
        }
        if let Some(chained_to) = patch.chained_to {
            task.chained_to = chained_to;
        }
        if let Some(launch_at) = patch.launch_at {
            task.launch_at = launch_at;
        }
        if let Some(depends_on) = patch.depends_on {
            task.depends_on = depends_on;
        }
        if let Some(needs) = patch.needs {
            task.needs = needs;
        }
        if let Some(role_profile) = patch.role_profile {
            // A new profile restarts the roster: the failover position of the
            // previous profile means nothing in the new one.
            if task.role_profile != role_profile {
                task.roster_index = 0;
            }
            task.role_profile = role_profile;
        }
        if let Some(session) = patch.session {
            task.session = session;
        }
        // Pin from the fields the human sent, before defaults fill the blanks.
        // Saving "Default" clears the pin; saving grok/grok-4.7/medium keeps
        // it even when that is also the board default.
        if launch_patched {
            task.explicit_assignment = launch_fields_pinned(&task);
        }
        self.materialize_task_defaults(&mut task)?;
        // A human pick of backend/model/effort/agent replaces whatever a
        // role roster or executor pool materialized. Keeping the stale
        // profile would let the next dispatch re-walk the pool and silently
        // swap the chosen model for a pool candidate.
        if !profile_patched && launch_assignment(&task) != assignment_before {
            task.role_profile = None;
            task.roster_index = 0;
        }
        task.updated_at = timefmt::now();
        self.storage.save_task(&task)?;
        Ok(Some(task))
    }

    /// Snapshot board defaults onto blank launch fields so a task saved as
    /// "Default" stores the concrete backend/model/effort/agent.
    fn materialize_task_defaults(&self, task: &mut Task) -> Result<()> {
        materialize_task_launch_settings(&self.config.load()?, task)
    }

    pub(super) fn materialize_new_task(board: &BoardConfig, new_task: NewTask) -> Result<NewTask> {
        board.validate_permission(new_task.permission.as_deref())?;
        validate_role_fields(
            new_task.agent_role.as_deref(),
            new_task.subagent_model.as_deref(),
        )?;
        let mut task = Task::new(String::new(), String::new());
        task.ai_model = new_task.ai_model;
        task.ai_effort = new_task.ai_effort;
        task.agent_backend = new_task.agent_backend;
        task.agent_name = new_task.agent_name;
        // A caller can force the pin (a roster candidate whose fields are
        // blank still names an assignment). Otherwise any field the human
        // filled in is a pin, judged before defaults are written over it.
        let explicit_assignment = new_task.explicit_assignment || launch_fields_pinned(&task);
        materialize_task_launch_settings(board, &mut task)?;
        Ok(NewTask {
            title: new_task.title,
            description: new_task.description,
            ai_model: task.ai_model,
            ai_effort: task.ai_effort,
            explicit_assignment,
            agent_backend: task.agent_backend,
            agent_name: task.agent_name,
            interactive: new_task.interactive,
            permission: new_task.permission,
            silence: new_task.silence,
            use_designer: new_task.use_designer,
            use_promptmax: new_task.use_promptmax,
            use_reviewer: new_task.use_reviewer,
            use_orchestrator: new_task.use_orchestrator,
            chained_to: new_task.chained_to,
            launch_at: new_task.launch_at,
            depends_on: new_task.depends_on,
            needs: new_task.needs,
            parent_task: new_task.parent_task,
            role_profile: new_task.role_profile,
            agent_role: new_task.agent_role,
            subagent_model: new_task.subagent_model,
            runner: new_task.runner,
        })
    }

    pub fn delete_task(&self, task_id: &str) -> Result<bool> {
        self.cascade_subagents(task_id, None)?;
        let deleted = self.storage.delete_task(task_id)?;
        if deleted && let Some(repo) = vcs::detect(self.work_path()) {
            let _ = repo.delete_local_refs(&[vcs::review_tree_ref(task_id)]);
        }
        Ok(deleted)
    }

    /// Delete a task together with its worktree, branch, thread, assets,
    /// context, backups, and sessions.
    pub fn abandon_task(&self, task_id: &str) -> Result<bool> {
        let Some(mut task) = self.storage.load_task(task_id)? else {
            return Ok(false);
        };
        // A parent's subagents are deleted with it.
        self.cascade_subagents(task_id, None)?;
        self.clear_task_worktree(&mut task, true);
        self.clear_task_assets(&task);
        self.remove_task_records(&task)
    }

    pub fn prune_archived_tasks(&self, days: u32, now: chrono::NaiveDateTime) -> Result<usize> {
        if days == 0 {
            return Ok(0);
        }
        let expired = |task: &Task| {
            (task_number(&task.id).is_some() || (task.is_subagent() && is_subagent_id(&task.id)))
                && task.status == TaskStatus::Archive
                && (now - task.archived_at.unwrap_or(task.updated_at)).num_days() >= i64::from(days)
        };
        let mut removed = 0;
        for candidate in self
            .storage
            .list_tasks(Some(TaskStatus::Archive.as_str()))?
        {
            if expired(&candidate) {
                let _guard = self.storage.lock()?;
                if let Some(task) = self.storage.load_task(&candidate.id)?
                    && expired(&task)
                    && task.id == candidate.id
                    && self.remove_task_records(&task)?
                {
                    removed += 1;
                }
            }
        }
        Ok(removed)
    }

    fn remove_task_records(&self, task: &Task) -> Result<bool> {
        self.context_manager()
            .clear_context(&task.id, &self.storage)?;
        self.clear_task_backups(&task.id);
        self.clear_task_logs_and_sessions(task);
        let deleted = self.storage.delete_task(&task.id)?;
        // After the task file is gone, so that nothing rewrites the sidecar:
        // ids are recycled, and a surviving thread would resurface under the
        // next task that gets this id.
        self.thread_manager()?.discard_thread(&task.id)?;
        Ok(deleted)
    }

    /// Abandon in-progress tasks whose session died without leaving
    /// questions, then run the worktree GC pass: the same sweep that
    /// reclaims stalled tasks reclaims isolation artifacts whose task is
    /// already gone.
    pub fn abandon_stalled_tasks(&self) -> Result<Vec<Task>> {
        let session_mgr = self.session_manager();
        let tm = self.thread_manager()?;
        let mut abandoned = Vec::new();
        for task in self
            .storage
            .list_tasks(Some(TaskStatus::InProgress.as_str()))?
        {
            let session_alive = task
                .session
                .as_deref()
                .is_some_and(|s| session_mgr.is_session_active(s));
            // A subagent's dead session is the subagent pump's to fail.
            if task.session.is_none() || session_alive || task.is_subagent() {
                continue;
            }
            // A task with open questions is waiting for an answer, not stalled.
            if tm.has_open_questions(&task.id)? {
                continue;
            }
            if self.abandon_task(&task.id)? {
                abandoned.push(task);
            }
        }
        self.worktree_gc_pass()?;
        Ok(abandoned)
    }

    /// The worktree GC pass (TASK-250): reconcile worktree registrations for
    /// directories deleted by hand, then remove every
    /// `.kanban/worktrees/<id>` directory and every
    /// `<branch_prefix><id>` branch whose task no longer exists — the
    /// leftovers of crashes, kills, and manual deletions. A branch only ever
    /// existed for a task that once held a worktree, so with the task gone
    /// the branch is the tail of an interrupted cleanup and would block the
    /// recycled id's next worktree. Finally, when no task holds a worktree,
    /// re-baseline the integration ref to a fresh snapshot parented on HEAD:
    /// the ref is a GC root, and without this every snapshot it ever pointed
    /// at stays alive forever.
    fn worktree_gc_pass(&self) -> Result<()> {
        if self.project_id.is_none() {
            return Ok(());
        }
        let Some(repo) = vcs::detect(self.work_path()) else {
            return Ok(());
        };
        let _guard = self.storage.lock()?;
        repo.prune_worktrees()?;

        let tasks = self.storage.list_tasks(None)?;
        let iso = self.config.get_orchestration()?.isolation;
        let task_ids: std::collections::HashSet<&str> =
            tasks.iter().map(|task| task.id.as_str()).collect();
        for reference in repo.refs_with_prefixes(&["refs/kanban/review-tree/".into()])? {
            if reference
                .strip_prefix("refs/kanban/review-tree/")
                .is_some_and(|task_id| !task_ids.contains(task_id))
            {
                let _ = repo.delete_local_refs(std::slice::from_ref(&reference));
            }
        }
        // A task renumbered by sync keeps the worktree and branch it recorded.
        let live: std::collections::HashSet<&str> = tasks
            .iter()
            .flat_map(|task| {
                [
                    Some(task.id.as_str()),
                    task.worktree.as_deref(),
                    task.branch
                        .as_deref()
                        .and_then(|branch| branch.strip_prefix(iso.branch_prefix.as_str())),
                ]
            })
            .flatten()
            .collect();

        if self.storage.worktrees_dir.is_dir() {
            for entry in fs::read_dir(&self.storage.worktrees_dir)?.flatten() {
                let id = entry.file_name().to_string_lossy().into_owned();
                if live.contains(id.as_str()) || !entry.path().is_dir() {
                    continue;
                }
                if repo.remove_worktree(&entry.path(), true).is_err() {
                    // Not (or no longer) a registered worktree: the
                    // directory itself is the leftover.
                    let _ = fs::remove_dir_all(entry.path());
                }
            }
        }

        for (branch, id) in repo.branches_with_prefix(&iso.branch_prefix)? {
            if live.contains(id.as_str()) {
                continue;
            }
            let _ = repo.delete_branch(&branch, true);
        }

        if repo.read_ref(&iso.integration_ref)?.is_some()
            && !tasks.iter().any(|task| task.worktree.is_some())
            && !crate::core::code::managed_clone(self.data_root(), self.work_path())?
        {
            let snap = repo.snapshot(
                "HEAD",
                "kanban: re-baseline integration ref — no task holds a worktree",
            )?;
            repo.set_ref(&iso.integration_ref, &snap)?;
        }
        Ok(())
    }

    pub fn get_task(&self, task_id: &str) -> Result<Option<Task>> {
        if let Some(task) = self.storage.load_task(task_id)? {
            return Ok(Some(task));
        }
        match crate::core::sync::renamed_task(self.data_root(), task_id)? {
            Some(current) => self.storage.load_task(&current),
            None => Ok(None),
        }
    }

    /// A task id retired by sync collision renumbering resolves to the
    /// task's new id for the agent session bound to it, or once the old id
    /// no longer names a live task. Otherwise the id is returned unchanged.
    pub fn resolve_task_alias(&self, task_id: &str) -> Result<String> {
        let Some(current) = crate::core::sync::renamed_task(self.data_root(), task_id)? else {
            return Ok(task_id.to_owned());
        };
        let own = std::env::var("KANBAN_SESSION")
            .ok()
            .and_then(|id| self.session_manager().load_session(&id))
            .is_some_and(|session| session.task_id == current);
        if own || !self.storage.task_exists(task_id) {
            Ok(current)
        } else {
            Ok(task_id.to_owned())
        }
    }

    pub fn list_tasks(
        &self,
        status: Option<&str>,
        search: Option<&str>,
        sort_by: &str,
        order: &str,
    ) -> Result<Vec<Task>> {
        let mut tasks = self.storage.list_tasks(status)?;
        // Subagents live inside their parent, never in a board column.
        tasks.retain(|task| !task.is_subagent());

        if let Some(search) = search {
            let query = search.to_lowercase();
            tasks.retain(|t| {
                t.title.to_lowercase().contains(&query)
                    || t.description.to_lowercase().contains(&query)
            });
        }

        sort_tasks(&mut tasks, sort_by, order);
        Ok(tasks)
    }

    pub fn list_archived_tasks(&self, search: Option<&str>) -> Result<Vec<Task>> {
        self.list_tasks(
            Some(TaskStatus::Archive.as_str()),
            search,
            "updated",
            "desc",
        )
    }

    /// Recover a task to To Do as one locked read-modify-write cycle. Used by
    /// both CLI and TUI. The stale session id stays on the task as the record
    /// of its last session; liveness is decided by the session record, not by
    /// this field being set.
    pub fn recover_task(&self, task_id: &str) -> Result<Option<Task>> {
        self.cancel_live_subagents(task_id, &format!("parent {task_id} recovered"))?;
        let _guard = self.storage.lock()?;
        let Some(mut task) = self.storage.load_task(task_id)? else {
            return Ok(None);
        };
        task.set_status(TaskStatus::Todo, timefmt::now());
        task.reset_human_restart();
        // The run phase is a sub-state of In Progress: a recovered task left
        // that lifecycle, so a stale design/review marker must not decide the
        // role of whatever runs next.
        task.run_phase = None;
        // Back at the top of the pipeline: the next run plans again.
        task.designed = false;
        task.promptmaxed = false;
        clear_orchestration_join(&mut task);
        task.updated_at = timefmt::now();
        self.storage.save_task(&task)?;
        Ok(Some(task))
    }

    /// Restore an archived task to To Do. Returns `None` when the task is
    /// missing or not archived.
    pub fn unarchive_task(&self, task_id: &str) -> Result<Option<Task>> {
        let _guard = self.storage.lock()?;
        let Some(mut task) = self.storage.load_task(task_id)? else {
            return Ok(None);
        };
        if task.status != TaskStatus::Archive {
            return Ok(None);
        }
        task.updated_at = timefmt::now();
        task.set_status(TaskStatus::Todo, task.updated_at);
        self.storage.save_task(&task)?;
        Ok(Some(task))
    }

    // ------------------------------------------------------------------ moves

    pub fn move_task(
        &self,
        task_id: &str,
        target_status: &str,
        is_agent: bool,
    ) -> Result<Option<Task>> {
        let (moved, entered_review) = {
            let _guard = self.storage.lock()?;
            let Some(task) = self.storage.load_task(task_id)? else {
                return Ok(None);
            };
            if task.is_subagent() {
                return Err(KanbanError::Invalid(format!(
                    "{task_id} is a subagent; manage it with kanban sub"
                )));
            }

            let config = self.config.load()?;
            let mut valid: Vec<String> = config.column_ids();
            let archive = TaskStatus::Archive.as_str().to_string();
            if !valid.contains(&archive) {
                valid.push(archive);
            }
            if !valid.iter().any(|s| s == target_status) {
                return Err(KanbanError::Invalid(format!(
                    "Invalid status '{}'. Valid: {}",
                    target_status,
                    valid.join(", ")
                )));
            }

            if is_agent {
                match Role::from_phase(task.run_phase) {
                    Role::Orchestrator => {
                        return Err(KanbanError::Permission(
                            "orchestrator cannot move a task; submit the plan with kanban plan \
                             and finish with kanban done"
                                .to_string(),
                        ));
                    }
                    Role::Designer => {
                        return Err(KanbanError::Permission(
                            "designer cannot move a task; finish the design phase with kanban done"
                                .to_string(),
                        ));
                    }
                    Role::Promptmaxer => {
                        return Err(KanbanError::Permission(
                            "promptmaxer cannot move a task; write the brief and finish with kanban done"
                                .to_string(),
                        ));
                    }
                    Role::Reviewer => {
                        return Err(KanbanError::Permission(
                            "reviewer cannot move a task; finish with kanban verdict".to_string(),
                        ));
                    }
                    Role::Executor => {}
                }
                if target_status == TaskStatus::Review.as_str()
                    && config.task_role(&task) != AgentRole::Executor
                {
                    return Err(KanbanError::Permission(
                        "orchestrator cannot move a task to Review; finish with kanban done"
                            .to_string(),
                    ));
                }
                if self.config.get_rule("user_only_review_to_done")? {
                    if target_status == TaskStatus::Done.as_str() {
                        return Err(KanbanError::Permission(
                            "Agent cannot move tasks to Done".to_string(),
                        ));
                    }
                    if task.status == TaskStatus::Review {
                        return Err(KanbanError::Permission(
                            "Agent cannot move tasks from Review".to_string(),
                        ));
                    }
                }
            }

            if target_status == TaskStatus::Done.as_str() {
                let done = self.move_task_to_done(&task)?;
                (self.reset_moved_if_human(done, is_agent)?, false)
            } else {
                if target_status == TaskStatus::Archive.as_str() {
                    self.archive_cleanup(&task)?;
                    if let Err(error) = crate::core::wip::cleanup_board(self.data_root(), &task.id)
                    {
                        self.post_queue_note(
                            &task.id,
                            &format!("Service ref cleanup pending: {error}"),
                        );
                    }
                }
                let moved = self.storage.move_task(task_id, target_status, is_agent)?;
                let entered_review = moved.as_ref().is_some_and(|m| {
                    task.status != TaskStatus::Review && m.status == TaskStatus::Review
                });
                (self.reset_moved_if_human(moved, is_agent)?, entered_review)
            }
        };

        if let Some(moved) = &moved
            && moved.status != TaskStatus::InProgress
        {
            // The parent's run is over: its live subagents go with it, and
            // an archived parent takes all of them into the archive.
            if moved.status == TaskStatus::Archive {
                self.cascade_subagents(&moved.id, Some(TaskStatus::Archive))?;
            } else {
                self.cancel_live_subagents(
                    &moved.id,
                    &format!("parent {} moved to {}", moved.id, moved.status),
                )?;
            }
        }
        if entered_review && let Some(moved) = &moved {
            self.trigger_chained_tasks(&moved.id)?;
        }
        Ok(moved)
    }

    fn reset_moved_if_human(&self, moved: Option<Task>, is_agent: bool) -> Result<Option<Task>> {
        if is_agent {
            return Ok(moved);
        }
        let Some(mut task) = moved else {
            return Ok(None);
        };
        task.reset_human_restart();
        // A human move ends whatever run was in flight. Leaving `design` or
        // `review` on the task would make the next agent launch the wrong bot
        // and would refuse every later agent move as if a phase bot owned it.
        task.run_phase = None;
        // Dragging a task back to To Do restarts the work from the top, so the
        // next run plans again. Any other human move keeps the existing plan.
        if task.status == TaskStatus::Todo {
            task.designed = false;
            task.promptmaxed = false;
            clear_orchestration_join(&mut task);
        }
        self.storage.save_task(&task)?;
        Ok(Some(task))
    }

    /// Move every task in `from` to `to` as one locked batch, with human-mode
    /// rules (bulk moves are a board-owner action). Moving into Done runs the
    /// per-task cleanup path; tasks that entered Review fire their chained
    /// tasks after the batch commits.
    pub fn bulk_move(&self, from: TaskStatus, to: TaskStatus) -> Result<Vec<Task>> {
        if from == to {
            return Ok(Vec::new());
        }
        let moved = {
            let _guard = self.storage.lock()?;
            let mut tasks = self.storage.list_tasks(Some(from.as_str()))?;
            tasks.retain(|task| !task.is_subagent());
            self.move_tasks_locked(tasks, to)?
        };
        self.trigger_bulk_review_chains(to, &moved)?;
        Ok(moved)
    }

    /// Move exactly the set the user confirmed. `None` means the source
    /// column changed while its confirmation dialog was open.
    pub fn bulk_move_exact(
        &self,
        from: TaskStatus,
        to: TaskStatus,
        expected_ids: &[String],
    ) -> Result<Option<Vec<Task>>> {
        if from == to {
            return Ok(Some(Vec::new()));
        }
        let moved = {
            let _guard = self.storage.lock()?;
            let mut tasks = self.storage.list_tasks(Some(from.as_str()))?;
            tasks.retain(|task| !task.is_subagent());
            let mut current_ids = tasks.iter().map(|task| task.id.clone()).collect::<Vec<_>>();
            let mut confirmed_ids = expected_ids.to_vec();
            current_ids.sort();
            confirmed_ids.sort();
            if current_ids != confirmed_ids {
                return Ok(None);
            }
            self.move_tasks_locked(tasks, to)?
        };
        self.trigger_bulk_review_chains(to, &moved)?;
        Ok(Some(moved))
    }

    fn move_tasks_locked(&self, tasks: Vec<Task>, to: TaskStatus) -> Result<Vec<Task>> {
        let mut moved = Vec::new();
        for task in tasks {
            let result = if to == TaskStatus::Done {
                self.move_task_to_done(&task)?
            } else {
                if to == TaskStatus::Archive {
                    self.archive_cleanup(&task)?;
                    if let Err(error) = crate::core::wip::cleanup_board(self.data_root(), &task.id)
                    {
                        self.post_queue_note(
                            &task.id,
                            &format!("Service ref cleanup pending: {error}"),
                        );
                    }
                }
                self.storage.move_task(&task.id, to.as_str(), false)?
            };
            if to == TaskStatus::Archive && result.is_some() {
                self.cascade_subagents(&task.id, Some(TaskStatus::Archive))?;
            }
            moved.extend(result);
        }
        Ok(moved)
    }

    fn trigger_bulk_review_chains(&self, to: TaskStatus, moved: &[Task]) -> Result<()> {
        if to == TaskStatus::Review {
            for task in moved {
                self.trigger_chained_tasks(&task.id)?;
            }
        }
        Ok(())
    }

    pub fn archive_done_tasks(&self) -> Result<Vec<Task>> {
        self.bulk_move(TaskStatus::Done, TaskStatus::Archive)
    }

    pub fn mark_review_tasks_done(&self) -> Result<Vec<Task>> {
        self.bulk_move(TaskStatus::Review, TaskStatus::Done)
    }

    /// Delete the task's thread data: inserted thread assets, context
    /// messages, backups, run logs and session files, subagent worktrees,
    /// and the task's own isolated worktree and branch. Order matters: the
    /// assets go first so they can collect references from the context
    /// messages before the context is cleared. Called before the status
    /// move, so the task file it rewrites below is the pre-move record.
    fn archive_cleanup(&self, task: &Task) -> Result<()> {
        let _guard = self.storage.lock()?;
        self.clear_task_assets(task);
        self.context_manager()
            .clear_context(&task.id, &self.storage)?;
        self.clear_task_backups(&task.id);
        self.clear_task_logs_and_sessions(task);
        self.clear_task_session_logs(task);
        self.clear_subagent_worktrees(&task.id)?;

        let mut current = self
            .storage
            .load_task(&task.id)?
            .unwrap_or_else(|| task.clone());
        let had_isolation = current.worktree.is_some() || current.branch.is_some();
        let problems = self.clear_task_worktree(&mut current, true);
        if !problems.is_empty() {
            self.post_queue_note(
                &current.id,
                &format!("⚠ archive cleanup failed: {}", problems.join("; ")),
            );
        } else if had_isolation && current.worktree.is_none() {
            self.post_queue_note(
                &current.id,
                "🧹 archive — isolated worktree and branch removed",
            );
        }
        self.storage.save_task(&current)?;
        Ok(())
    }

    /// Clear per-task artifacts and move the task to Done. Callers may
    /// already hold the board lock — the lock is reentrant per thread. Done
    /// keeps the thread, assets and worktree readable so the task can be
    /// reopened; the per-run data goes at Archive (see
    /// [`Self::archive_cleanup`]). The session id stays on the task: it is
    /// the record of which session last worked the task.
    fn move_task_to_done(&self, task: &Task) -> Result<Option<Task>> {
        let _guard = self.storage.lock()?;
        if let Err(error) = crate::core::wip::cleanup_board(self.data_root(), &task.id) {
            self.post_queue_note(&task.id, &format!("Service ref cleanup pending: {error}"));
        }

        let Some(mut current) = self.storage.load_task(&task.id)? else {
            return Ok(None);
        };

        let entered_done = current.status != TaskStatus::Done;
        current.status = TaskStatus::Done;
        current.review_unseen = false;
        let now = timefmt::now();
        current.updated_at = now;
        if entered_done {
            current.completed_at = Some(now);
        }
        self.storage.save_task(&current)?;
        Ok(Some(current))
    }

    // ------------------------------------------------------- take / complete

    pub fn take_task(
        &self,
        task_id: &str,
        session_id: &str,
        is_agent: bool,
    ) -> Result<Option<Task>> {
        self.take_task_inner(task_id, session_id, is_agent, false)
    }

    /// Queue-aware delegation. With `immediate` (the human `r` Run action)
    /// the launch always happens and any queued marker is cleared; otherwise
    /// a task whose concurrency caps are exhausted lands In Progress with run
    /// phase Queued instead of launching — the dispatcher starts it later.
    fn take_task_inner(
        &self,
        task_id: &str,
        session_id: &str,
        is_agent: bool,
        immediate: bool,
    ) -> Result<Option<Task>> {
        if is_agent
            && self.auto_launch_enabled()?
            && self.config.get_rule("auto_launch_on_delegate")?
            && crate::cli::serve::runner_action(self.data_root(), task_id, !immediate)?.is_some()
        {
            return self.get_task(task_id);
        }
        let session_mgr = self.session_manager();
        SessionManager::validate_session_id(session_id)?;
        let (task, previous_status, queued) = {
            let _guard = self.storage.lock()?;
            let Some(mut task) = self.storage.load_task(task_id)? else {
                return Ok(None);
            };
            let previous_status = task.status;

            if is_agent
                && self.config.get_rule("one_task_per_instance")?
                && session_mgr
                    .list_active_sessions()
                    .iter()
                    .any(|s| s.id == session_id && s.task_id != task_id)
            {
                return Ok(None);
            }

            task.reset_human_restart();
            task.runner_request = None;
            if self.config.get_rule("auto_move_on_assign")? {
                task.status = TaskStatus::InProgress;
            }

            // Decide launch vs queue before anything is persisted.
            let mut queued = false;
            // A task whose plan is already on the thread skips straight to the
            // executor, however this run was started (see `upcoming_run_plan`).
            let orch = self.config.get_orchestration()?;
            let designer_enabled = orch.designer_enabled_for(&task) && !task.designed;
            // The promptmaxer writes the brief before the designer plans.
            let promptmax_enabled = promptmax_pending(&orch, &task);
            // Orchestration outranks design: the graph is planned first, and
            // each node runs its own design pass when it starts.
            let orchestrator_enabled = orchestrator_pending(&task);
            let will_auto_launch = is_agent
                && self.config.get_rule("auto_launch_on_delegate")?
                && self.auto_launch_enabled()?
                && task.status == TaskStatus::InProgress;
            if immediate {
                // A manual start bypasses the queue, but not an enabled
                // orchestrator or designer: the planning pass still runs first.
                task.run_phase = if orchestrator_enabled {
                    Some(RunPhase::Orchestrate)
                } else if promptmax_enabled {
                    Some(RunPhase::Promptmax)
                } else if designer_enabled {
                    Some(RunPhase::Design)
                } else {
                    None
                };
            } else if will_auto_launch && self.queue_is_full(&task)? {
                queued = true;
                stats::record_enter(
                    &self.storage.project_path,
                    &task.id,
                    stats::Phase::Queued,
                    &stats::Tags::default(),
                );
                task.run_phase = Some(RunPhase::Queued);
                task.queued_at = Some(timefmt::now());
                task.conflict_held = false;
            } else if will_auto_launch && orchestrator_enabled {
                task.run_phase = Some(RunPhase::Orchestrate);
            } else if will_auto_launch && promptmax_enabled {
                task.run_phase = Some(RunPhase::Promptmax);
            } else if will_auto_launch && designer_enabled {
                task.run_phase = Some(RunPhase::Design);
            } else {
                // A fresh take starts a fresh run: never inherit the phase a
                // previous run left behind, or the executor would be launched
                // (and prompted) as the designer or the reviewer.
                task.run_phase = None;
            }

            // A queued task owns no launch, so only record the session when
            // it already exists (the delegated flow's live caller); a freshly
            // minted id would otherwise strand an Active record that paints
            // the card as running for a heartbeat timeout.
            let known_session = !queued || session_mgr.load_session(session_id).is_some();
            if known_session {
                task.session = Some(session_id.to_string());
            }
            // Direct launches (Run-now, delegated takes, chained starts) run
            // the pre-flight pool gate here; the dispatcher path runs it in
            // the claim. Only a board whose queue actually drains may park:
            // otherwise a quota block would strand the task forever.
            if !queued
                && self.queue_can_dispatch()?
                && matches!(task.run_phase, None | Some(RunPhase::Execute))
            {
                if let PoolOutcome::Parked { .. } = self.apply_executor_pool(&mut task)? {
                    queued = true;
                    // The parked task owns no live session: the
                    // dispatcher minted id would paint it as running.
                    task.session = None;
                }
            }
            task.updated_at = timefmt::now();
            self.storage.save_task(&task)?;
            if known_session {
                session_mgr.link_named_session(task_id, session_id, &task.title)?;
            }
            (task, previous_status, queued)
        };

        if !queued
            && is_agent
            && self.config.get_rule("auto_launch_on_delegate")?
            && self.auto_launch_enabled()?
        {
            match self.finish_launch(session_id, self.launch_agent(task_id, session_id, false)) {
                Ok(true) => {}
                failed => {
                    // The status rolls back, but the crashed session stays on the task:
                    // it is the last session that was assigned to it.
                    let _guard = self.storage.lock()?;
                    if let Some(mut current) = self.storage.load_task(task_id)? {
                        current.status = previous_status;
                        current.updated_at = timefmt::now();
                        self.storage.save_task(&current)?;
                    }
                    failed?;
                    return Ok(None);
                }
            }
        }

        Ok(Some(task))
    }

    /// The human "Run" action: start locally or hand off to the pinned runner.
    /// Returns its new session id; `Ok(None)` means a missing task or an
    /// accepted remote queue entry (callers distinguish by re-reading the task).
    /// Existing runs and launch failures return an error.
    pub fn start_task(&self, task_id: &str) -> Result<Option<String>> {
        if let Some(session) = crate::cli::serve::runner_action(self.data_root(), task_id, false)? {
            return Ok(session);
        }
        if self
            .storage
            .load_task(task_id)?
            .is_some_and(|task| task.is_subagent())
        {
            return Err(KanbanError::Invalid(format!(
                "{task_id} is a subagent; run it again with kanban sub send"
            )));
        }
        let session_mgr = self.session_manager();
        let session_id = {
            let _guard = self.storage.lock()?;
            let Some(task) = self.storage.load_task(task_id)? else {
                return Ok(None);
            };
            if let Some(session) = task.session.as_deref()
                && session_mgr.is_session_active(session)
            {
                return Err(KanbanError::Invalid(format!(
                    "Task {task_id} is already running (session {session})"
                )));
            }
            // Two starts within one second must not share a session id: the
            // second would be refused as the first task's live session.
            self.fresh_session_id(&upcoming_run_plan(&self.config.load()?, &task)?.0.backend)
        };
        if self
            .take_task_inner(task_id, &session_id, true, true)?
            .is_none()
        {
            return Err(KanbanError::Invalid(format!(
                "Agent launch failed for {task_id}"
            )));
        }
        Ok(Some(session_id))
    }

    /// Explicitly queue a task for the dispatcher (the TUI `Q` action). To Do
    /// moves to In Progress; an idle In Progress task stays put. Either way
    /// the run phase becomes Queued and no agent launches — the dispatcher
    /// starts queued tasks once a slot frees up.
    pub fn enqueue_task(&self, task_id: &str) -> Result<Option<Task>> {
        self.queue_run(task_id)
    }

    /// Put a task into the orchestration queue: the queued counterpart of
    /// [`Self::start_task`]. To Do moves to In Progress, Review folds its
    /// pending review edits into the thread first, and an idle In Progress
    /// task stays put. The run phase becomes Queued and no agent launches —
    /// the dispatcher starts queued tasks once a slot frees up. A queued task
    /// owns no session (`task.session` is left alone); the dispatcher pins
    /// one when it actually starts the run.
    pub fn queue_run(&self, task_id: &str) -> Result<Option<Task>> {
        if crate::cli::serve::runner_action(self.data_root(), task_id, true)?.is_some() {
            return self.get_task(task_id);
        }
        self.queue_local_run(task_id)
    }

    /// Human waiting queues are retried by the frontend, without publishing a
    /// journal launch intent or claiming a run on behalf of the remote runner.
    pub(crate) fn queue_local_run(&self, task_id: &str) -> Result<Option<Task>> {
        self.queue_local_run_as(task_id, true)
    }

    /// [`Self::queue_local_run`]; `fresh: false` marks a resume of work that
    /// already started, which a merge-conflict hold never parks.
    pub(crate) fn queue_local_run_as(&self, task_id: &str, fresh: bool) -> Result<Option<Task>> {
        let _guard = self.storage.lock()?;
        let Some(mut task) = self.storage.load_task(task_id)? else {
            return Ok(None);
        };
        match task.status {
            TaskStatus::Todo => task.status = TaskStatus::InProgress,
            TaskStatus::InProgress => {}
            TaskStatus::Review => {
                self.fold_review_edits(&mut task)?;
                task.review_edits = String::new();
                task.review_unseen = false;
                task.status = TaskStatus::InProgress;
            }
            _ => {
                return Err(KanbanError::Invalid(format!(
                    "Task {task_id} must be To Do, In Progress, or Review to queue"
                )));
            }
        }
        if task
            .session
            .as_deref()
            .is_some_and(|s| self.session_manager().is_session_active(s))
        {
            return Err(KanbanError::Invalid(format!(
                "Task {task_id} already has a running agent"
            )));
        }
        task.reset_human_restart();
        // An explicit run supersedes any pending planned launch.
        task.launch_at = None;
        stats::record_enter(
            &self.storage.project_path,
            &task.id,
            stats::Phase::Queued,
            &stats::Tags::default(),
        );
        task.run_phase = Some(RunPhase::Queued);
        task.runner_request = None;
        task.updated_at = timefmt::now();
        // New work: held while the board has a merge conflict. A resume of
        // a run that already started (auto mode's answered question) is not.
        task.queued_at = fresh.then_some(task.updated_at);
        task.conflict_held = false;
        self.storage.save_task(&task)?;
        self.post_queue_note(&task.id, "⏸ queued — waiting for a free agent slot");
        Ok(Some(task))
    }

    /// Take a queued task back out (the TUI `Q` action on a queued card):
    /// the phase marker clears, the task stays In Progress with no live
    /// session, and `r` runs it immediately again.
    pub fn dequeue_task(&self, task_id: &str) -> Result<Option<Task>> {
        let _guard = self.storage.lock()?;
        let Some(mut task) = self.storage.load_task(task_id)? else {
            return Ok(None);
        };
        if task.run_phase != Some(RunPhase::Queued) {
            return Err(KanbanError::Invalid(format!(
                "Task {task_id} is not queued"
            )));
        }
        task.reset_human_restart();
        task.run_phase = None;
        task.queued_at = None;
        task.conflict_held = false;
        task.updated_at = timefmt::now();
        self.storage.save_task(&task)?;
        self.post_queue_note(&task.id, "⏸ taken out of the queue — run it manually");
        Ok(Some(task))
    }

    /// Best-effort audit line on the thread for a queue phase change. A note
    /// identical to the thread's last message is not posted again.
    pub(crate) fn post_queue_note(&self, task_id: &str, body: &str) {
        let _ = self
            .thread_manager()
            .and_then(|tm| tm.post_board_note(task_id, body));
    }

    /// Whether the orchestration queue would hold this task back: queueing
    /// is enabled and every cap applicable to the task's resolved
    /// backend/model is already consumed by live sessions.
    fn queue_is_full(&self, task: &Task) -> Result<bool> {
        let orch = self.config.get_orchestration()?;
        if !orch.queue_enabled {
            return Ok(false);
        }
        let config = self.config.load()?;
        let (settings, phase) = upcoming_run_plan(&config, task)?;
        // New work waits behind a merge conflict like any queued entry.
        if task.integration != IntegrationState::Conflict && self.conflict_hold()?.is_some() {
            return Ok(true);
        }
        Ok(!Slots::measure(self)?.has_room(
            &orch,
            &settings.backend,
            settings.model.as_deref(),
            role_for_phase(Some(phase)).as_str(),
        ))
    }

    /// Stop a running agent session: mark it closed first so a racing
    /// `agent-exit` cannot auto-resume, then kill its tmux host when present.
    /// Background (non-tmux) agent processes cannot be signalled — their
    /// session record is still closed so the board stops treating the task as
    /// running. The task keeps its current status and its session id (now the
    /// last session that worked it); recover or rerun decide what happens next.
    pub fn stop_session(&self, session_id: &str) -> Result<Option<Task>> {
        let session_mgr = self.session_manager();
        let Some(session) = session_mgr.load_session(session_id) else {
            return Ok(None);
        };
        let was_active = session.status == SessionStatus::Active;
        if was_active {
            session_mgr.close_session(session_id)?;
        }
        let _ = crate::agent::kill_session(session_id);
        let Some(task) = ({
            let _guard = self.storage.lock()?;
            self.storage.load_task(&session.task_id)?
        }) else {
            return Ok(None);
        };
        // Stopping a subagent cancels it; stopping a parent stops its family.
        if task.is_subagent() {
            self.sub_cancel(&task.id, &format!("session {session_id} stopped"))?;
        } else {
            self.cancel_live_subagents(&task.id, &format!("parent {} stopped", task.id))?;
        }
        if was_active {
            self.thread_manager()?.post(
                &task.id,
                MessageRole::System,
                MessageKind::System,
                &format!("Session {session_id} was stopped by the user."),
                None,
                vec![],
                Some("kanban".to_string()),
            )?;
        }
        Ok(Some(task))
    }

    /// Stop the active agent session attached to a task. Missing tasks return
    /// `Ok(None)`; a task with no active session is an error.
    pub fn stop_task(&self, task_id: &str) -> Result<Option<Task>> {
        if crate::cli::serve::runner_control(self.data_root(), task_id, "stop")? {
            return self.get_task(task_id);
        }
        let task = {
            let _guard = self.storage.lock()?;
            self.storage.load_task(task_id)?
        };
        let Some(task) = task else {
            return Ok(None);
        };
        let Some(session_id) = task.session.clone() else {
            return Err(KanbanError::Invalid(format!(
                "Task {task_id} has no active session"
            )));
        };
        if !self.session_manager().is_session_active(&session_id) {
            return Err(KanbanError::Invalid(format!(
                "Task {task_id} has no active session"
            )));
        }
        self.stop_session(&session_id)
    }

    /// Agent-declared failure: the agent hit an error it must not work around
    /// (missing access, a broken tool, an unreachable service) and cannot ask
    /// the human. Records `AGENT_FAILED` with the reason on the thread; when the
    /// session exits, the task is parked as crashed instead of auto-resumed.
    pub fn fail_task(&self, task_id: &str, session_id: &str, reason: &str) -> Result<Task> {
        let reason = reason.trim();
        if reason.is_empty() {
            return Err(KanbanError::Invalid(
                "a failure reason is required: say what failed and what the human must fix".into(),
            ));
        }
        let Some(task) = self.get_task(task_id)? else {
            return Err(KanbanError::Invalid(format!("Task {task_id} not found")));
        };
        self.require_current_agent_session(&task, session_id)?;
        crate::core::runner_failure::record(
            self.data_root(),
            task_id,
            crate::core::runner_failure::AGENT_FAILED,
            reason,
        )?;
        self.get_task(task_id)?
            .ok_or_else(|| KanbanError::Invalid(format!("Task {task_id} not found")))
    }

    pub fn complete_task(
        &self,
        task_id: &str,
        session_id: &str,
        is_agent: bool,
    ) -> Result<Option<Task>> {
        let resolver;
        let task = {
            let _guard = self.storage.lock()?;
            let Some(mut task) = self.storage.load_task(task_id)? else {
                return Ok(None);
            };

            // A repeated `done` from the session that already finished the
            // task (the agent saw a non-zero exit from its own shell and
            // retried) is a no-op success, not a failure.
            if is_agent && self.already_completed_by(&task, session_id) {
                return Ok(Some(task));
            }

            // A subagent's `done` ends it inside its parent: no Review, no
            // bot reviewer, no landing.
            if task.is_subagent() {
                drop(_guard);
                return self
                    .sub_done(task_id, is_agent.then_some(session_id), None)
                    .map(Some);
            }
            let children = if is_agent {
                let children = self.subagents_of(task_id)?;
                Self::require_children_settled(task_id, &children)?;
                children
            } else {
                Vec::new()
            };

            if is_agent && task.run_phase == Some(RunPhase::Orchestrate) {
                drop(_guard);
                return self.complete_orchestrate_phase(task_id, session_id);
            }
            if is_agent && task.run_phase == Some(RunPhase::Promptmax) {
                drop(_guard);
                return self.complete_promptmax_phase(task_id, session_id);
            }
            if is_agent && task.run_phase == Some(RunPhase::Design) {
                drop(_guard);
                return self.complete_design_phase(task_id, session_id);
            }
            if is_agent && task.run_phase == Some(RunPhase::Review) {
                return Err(KanbanError::Invalid(
                    "bot reviewer must finish with kanban verdict, not done".to_string(),
                ));
            }

            if is_agent {
                let board = self.config.load()?;
                if board.task_role(&task) == AgentRole::Orchestrator
                    && !self.is_current_revert_session(&task, session_id)
                {
                    // A human Review rerun keeps the last submission timestamp.
                    let mut successful = children.iter().filter(|child| {
                        child.sub_state == Some(SubState::Done)
                            && task.completed_at.is_none_or(|submitted| {
                                child
                                    .completed_at
                                    .is_some_and(|finished| finished > submitted)
                            })
                    });
                    if successful.clone().next().is_none() {
                        return Err(KanbanError::Permission(format!(
                            "orchestrator role requires a successful subagent for {task_id} in this attempt. \
                             Create one with kanban sub spawn --parent {task_id}"
                        )));
                    }
                    let default_permission = board.default_permission();
                    let has_merged_writable = successful.any(|child| {
                        child.sub_collected == Some(SubCollected::Merged)
                            && child.sub_merged_changes
                            && child.permission().or(default_permission.as_deref())
                                != Some("readonly")
                    });
                    if !has_merged_writable && self.has_git_project_changes(&task) {
                        return Err(KanbanError::Permission(format!(
                            "orchestrator role requires a successful merged writable subagent \
                             for {task_id} when there are Git project changes. \
                             Collect the implementation with kanban sub merge <id>"
                        )));
                    }
                }
            }

            if is_agent && self.config.get_rule("user_only_review_to_done")? {
                // A peer can enter Review while this node's concurrent
                // executor is still running; its result must still be sealed.
                let duplicate = crate::core::code::duplicate_run(self.data_root(), task_id)?;
                if task.status == TaskStatus::Review && !duplicate {
                    return Ok(None);
                }
                let status = if duplicate && task.status == TaskStatus::Review {
                    TaskStatus::Review
                } else {
                    TaskStatus::InProgress
                };
                self.require_agent_session_in_status(&task, session_id, status)?;
                let context = self.context_manager().get_context(task_id, &self.storage)?;
                if context.trim().is_empty() {
                    return Err(KanbanError::Permission(
                        "Agent cannot complete task without recording context".to_string(),
                    ));
                }

                if let Some(command) = self.config.get_verification_command()? {
                    let (exit_code, output_tail) =
                        self.run_verification_command(&command, task_id, session_id)?;
                    if exit_code != 0 && self.config.get_verification_block_on_failure()? {
                        task.updated_at = timefmt::now();
                        self.storage.save_task(&task)?;
                        let body =
                            format!("✗ gate failed code={exit_code} cmd={command}\n{output_tail}");
                        let _ = self.thread_manager().and_then(|tm| {
                            tm.post_with_origin(
                                task_id,
                                MessageRole::System,
                                MessageKind::AgentStep,
                                &body,
                                None,
                                vec![],
                                Some("kanban".to_string()),
                                Some("kanban".to_string()),
                            )
                        });
                        drop(_guard);
                        self.session_manager().close_session(session_id)?;
                        if let Ok(notifier) = self.notifier() {
                            notifier.stranded(
                                &task.id,
                                &task.title,
                                &format!(
                                    "Verification gate failed (code {exit_code}); \
                                     task stays In Progress."
                                ),
                            );
                        }
                        return Ok(Some(task));
                    }
                    let body = format!("✓ gate passed cmd={command}");
                    let _ = self.thread_manager().and_then(|tm| {
                        tm.post_with_origin(
                            task_id,
                            MessageRole::System,
                            MessageKind::AgentStep,
                            &body,
                            None,
                            vec![],
                            Some("kanban".to_string()),
                            Some("kanban".to_string()),
                        )
                    });
                }

                let bot_review = !duplicate && self.should_start_bot_review(&task)?;
                let submitted = timefmt::now();
                let marks_changed =
                    self.save_diff_snapshot(&mut task, (!bot_review).then_some(submitted))?;
                if bot_review {
                    if marks_changed {
                        self.storage.save_task(&task)?;
                    }
                    drop(_guard);
                    return self.start_bot_review(task_id, session_id);
                }

                self.save_review_tree(&mut task)?;
                resolver = self.land_on_review(&mut task);

                apply_human_review(&mut task, submitted);
            } else {
                if is_agent {
                    self.require_current_agent_session(&task, session_id)?;
                    self.save_diff_snapshot(&mut task, None)?;
                }
                let Some(done) = self.move_task_to_done(&task)? else {
                    return Ok(None);
                };
                drop(_guard);
                self.session_manager().close_session(session_id)?;
                self.notify_completion(&done);
                return Ok(Some(done));
            }

            self.storage.save_task(&task)?;
            task
        };

        self.session_manager().close_session(session_id)?;

        // The task just entered Review: launch any task chained to its
        // completion. Before replication, which waits for the store lock and
        // pushes every finished run, so a chain never sits behind the network.
        let chained = self.trigger_chained_tasks(&task.id);
        self.notify_completion(&task);
        self.replicate_completed_code(&task.id);
        chained?;

        // `on_conflict: resolver`: a conflicted landing re-dispatches the
        // agent immediately; the conflict report is already in the thread.
        if resolver {
            self.dispatch_resolver(&task.id);
        }

        Ok(Some(task))
    }

    /// Orchestrator `kanban done`: the plan is the deliverable, so the task
    /// stops being a running job and becomes the join node of the graph it
    /// planned. It goes back to To Do carrying `depends_on` for every subtask;
    /// the readiness sweep re-queues it — as an ordinary executor — once they
    /// have all reached Review or Done, which is where the integration and
    /// verification pass happens. Finishing without a submitted plan is an
    /// error: it would leave the task looking planned but with no graph.
    fn complete_orchestrate_phase(&self, task_id: &str, session_id: &str) -> Result<Option<Task>> {
        let task = {
            let _guard = self.storage.lock()?;
            let Some(mut task) = self.storage.load_task(task_id)? else {
                return Ok(None);
            };
            if task.run_phase != Some(RunPhase::Orchestrate)
                || task.status != TaskStatus::InProgress
            {
                return Ok(None);
            }
            self.require_current_agent_session(&task, session_id)?;
            if !task.orchestrated || task.depends_on.is_empty() {
                return Err(KanbanError::Permission(
                    "Orchestrator cannot finish without submitting a plan: write the graph and \
                     run kanban plan <task> --file <plan.yaml>"
                        .to_string(),
                ));
            }
            task.status = TaskStatus::Todo;
            task.run_phase = None;
            task.updated_at = timefmt::now();
            self.storage.save_task(&task)?;
            task
        };
        self.session_manager().close_session(session_id)?;
        self.post_queue_note(
            task_id,
            &format!(
                "◧ orchestration done — waiting on {} subtask(s): {}",
                task.depends_on.len(),
                task.depends_on.join(", ")
            ),
        );
        self.dispatch_plan_roots(task_id)?;
        self.storage.load_task(task_id)
    }

    /// Designer `kanban done`: stay In Progress, close the design session,
    /// flip `run_phase` to Execute, and start the task's assigned bot on the
    /// same slot. Re-queueing would stall a task whose slot is already paid
    /// for. A missing plan (no context) is an error so we never hand an
    /// empty thread to the executor.
    fn complete_design_phase(&self, task_id: &str, session_id: &str) -> Result<Option<Task>> {
        {
            let _guard = self.storage.lock()?;
            let Some(task) = self.storage.load_task(task_id)? else {
                return Ok(None);
            };
            if task.run_phase != Some(RunPhase::Design) || task.status != TaskStatus::InProgress {
                return Ok(None);
            }
            self.require_current_agent_session(&task, session_id)?;
            let context = self.context_manager().get_context(task_id, &self.storage)?;
            if context.trim().is_empty() {
                return Err(KanbanError::Permission(
                    "Designer cannot finish without recording a plan via context".to_string(),
                ));
            }
        }
        self.session_manager().close_session(session_id)?;
        self.advance_from_design(task_id, session_id)?;
        self.storage.load_task(task_id)
    }

    /// Promptmaxer `kanban done`: the brief must be written, then the slot
    /// passes to the designer (when it still owes a pass) or the executor.
    fn complete_promptmax_phase(&self, task_id: &str, session_id: &str) -> Result<Option<Task>> {
        {
            let _guard = self.storage.lock()?;
            let Some(task) = self.storage.load_task(task_id)? else {
                return Ok(None);
            };
            if task.run_phase != Some(RunPhase::Promptmax) || task.status != TaskStatus::InProgress
            {
                return Ok(None);
            }
            self.require_current_agent_session(&task, session_id)?;
            let brief = Roots::same(self.data_root()).promptmax_brief(task_id);
            let written = std::fs::read_to_string(&brief).unwrap_or_default();
            if written.trim().is_empty() {
                return Err(KanbanError::Permission(format!(
                    "Promptmaxer cannot finish before writing the brief to {}",
                    brief.display()
                )));
            }
        }
        self.session_manager().close_session(session_id)?;
        self.advance_from_promptmax(task_id, session_id)?;
        self.storage.load_task(task_id)
    }

    /// Hand the promptmaxer's slot to the next phase, like
    /// [`Self::advance_from_design`]: design when the designer still owes a
    /// pass, otherwise execute.
    fn advance_from_promptmax(&self, task_id: &str, promptmax_session: &str) -> Result<()> {
        let session_mgr = self.session_manager();
        let (new_session_id, next) = {
            let _guard = self.storage.lock()?;
            let Some(mut task) = self.storage.load_task(task_id)? else {
                return Ok(());
            };
            if task.status != TaskStatus::InProgress
                || task.run_phase != Some(RunPhase::Promptmax)
                || task.session.as_deref() != Some(promptmax_session)
            {
                return Ok(());
            }
            task.promptmaxed = true;
            let designing = self.config.get_orchestration()?.designer_enabled_for(&task)
                && !task.designed
                && task.review_rounds == 0;
            let next = if designing {
                RunPhase::Design
            } else {
                RunPhase::Execute
            };
            task.run_phase = Some(next);
            let settings = resolve_launch_settings(&self.config.load()?, &task)?;
            let new_session_id = self.fresh_session_id(&safe_session_component(&settings.backend));
            task.auto_resumes = 0;
            task.session = Some(new_session_id.clone());
            task.updated_at = timefmt::now();
            session_mgr.link_named_session(&task.id, &new_session_id, &task.title)?;
            if let Err(err) = self.storage.save_task(&task) {
                session_mgr.unlink_session(&new_session_id);
                return Err(err);
            }
            let role = if designing { "designer" } else { "executor" };
            self.post_queue_note(
                &task.id,
                &format!(
                    "▶ brief written; starting {role} session {new_session_id} ({})",
                    settings.backend
                ),
            );
            (new_session_id, next)
        };
        match self.finish_launch(
            &new_session_id,
            self.launch_agent(task_id, &new_session_id, false),
        ) {
            Ok(true) => Ok(()),
            failed => {
                let reason = if next == RunPhase::Design {
                    "designer launch failed"
                } else {
                    "executor launch failed"
                };
                let _ = self.schedule_crash_restart(task_id, reason);
                failed?;
                Ok(())
            }
        }
    }

    /// Hand the designer's slot to the executor: claim Execute under the
    /// lock and launch outside it. Caps are not re-checked — the slot is
    /// already accounted for.
    fn advance_from_design(&self, task_id: &str, designer_session: &str) -> Result<Option<String>> {
        let session_mgr = self.session_manager();
        let new_session_id = {
            let _guard = self.storage.lock()?;
            let Some(mut task) = self.storage.load_task(task_id)? else {
                return Ok(None);
            };
            if task.status != TaskStatus::InProgress || task.run_phase != Some(RunPhase::Design) {
                return Ok(None);
            }
            if task.session.as_deref() != Some(designer_session) {
                return Ok(None);
            }
            let settings = resolve_task_launch_settings(&self.config.load()?, &task)?;
            let new_session_id = self.fresh_session_id(&safe_session_component(&settings.backend));
            task.run_phase = Some(RunPhase::Execute);
            // The plan is on the thread now. Record it so a later re-queue of
            // this task (crash restart, reviewer bounce) starts the executor
            // instead of paying for a second designer pass.
            task.designed = true;
            task.auto_resumes = 0;
            task.session = Some(new_session_id.clone());
            task.updated_at = timefmt::now();
            session_mgr.link_named_session(&task.id, &new_session_id, &task.title)?;
            if let Err(err) = self.storage.save_task(&task) {
                session_mgr.unlink_session(&new_session_id);
                return Err(err);
            }
            self.post_queue_note(
                &task.id,
                &format!(
                    "▶ design finished; starting executor session {new_session_id} ({})",
                    settings.backend
                ),
            );
            new_session_id
        };
        match self.finish_launch(
            &new_session_id,
            self.launch_agent(task_id, &new_session_id, false),
        ) {
            Ok(true) => Ok(Some(new_session_id)),
            failed => {
                let _ = self.schedule_crash_restart(task_id, "executor launch failed");
                failed?;
                Ok(Some(new_session_id))
            }
        }
    }

    /// Whether the executor's `done` should launch the reviewer bot instead
    /// of moving the task to human Review. Exhausted bounce budget falls
    /// through so a human can take over.
    fn should_start_bot_review(&self, task: &Task) -> Result<bool> {
        let orch = self.config.get_orchestration()?;
        if !orch.reviewer_enabled_for(task) {
            return Ok(false);
        }
        if matches!(
            task.run_phase,
            Some(RunPhase::Promptmax) | Some(RunPhase::Design) | Some(RunPhase::Review)
        ) {
            return Ok(false);
        }
        Ok(!self.review_rounds_exhausted(task, &orch.reviewer))
    }

    fn review_rounds_exhausted(
        &self,
        task: &Task,
        reviewer: &crate::core::config::ReviewerSettings,
    ) -> bool {
        reviewer.max_rounds > 0 && i64::from(task.review_rounds) >= reviewer.max_rounds
    }

    /// Keep the task In Progress, flip `run_phase` to Review, and launch the
    /// reviewer bot with `orchestration.reviewer` (not the task assignment).
    fn start_bot_review(&self, task_id: &str, executor_session: &str) -> Result<Option<Task>> {
        self.session_manager().close_session(executor_session)?;
        let orch = self.config.get_orchestration()?;
        let settings = resolve_bot_launch_settings(&self.config.load()?, &orch.reviewer.bot())?;
        let session_mgr = self.session_manager();
        let (task, session_id) = {
            let _guard = self.storage.lock()?;
            let Some(mut task) = self.storage.load_task(task_id)? else {
                return Ok(None);
            };
            if task.status != TaskStatus::InProgress {
                return Ok(None);
            }
            let session_id = self.fresh_session_id(&safe_session_component(&settings.backend));
            task.run_phase = Some(RunPhase::Review);
            task.review_rounds = task.review_rounds.saturating_add(1);
            task.session = Some(session_id.clone());
            task.updated_at = timefmt::now();
            session_mgr.link_named_session(&task.id, &session_id, &task.title)?;
            if let Err(err) = self.storage.save_task(&task) {
                session_mgr.unlink_session(&session_id);
                return Err(err);
            }
            self.post_queue_note(
                &task.id,
                &format!(
                    "⚖ bot review started session {session_id} ({}) — round {}",
                    settings.backend, task.review_rounds
                ),
            );
            (task, session_id)
        };
        if self.auto_launch_enabled()? {
            match self.finish_launch(&session_id, self.launch_agent(task_id, &session_id, false)) {
                Ok(true) => {}
                failed => {
                    let _ = self.schedule_crash_restart(task_id, "reviewer launch failed");
                    failed?;
                }
            }
        }
        Ok(self.storage.load_task(task_id)?.or(Some(task)))
    }

    /// Reviewer-only exit: approve (human Review) or request changes.
    pub fn submit_verdict(
        &self,
        task_id: &str,
        session_id: &str,
        is_agent: bool,
        decision: Verdict,
    ) -> Result<Option<Task>> {
        if !is_agent {
            return Err(KanbanError::Permission(
                "kanban verdict is the reviewer bot's exit; pass --agent".to_string(),
            ));
        }
        SessionManager::validate_session_id(session_id)?;
        let orch = self.config.get_orchestration()?;
        let (task, route, resolver) = {
            let _guard = self.storage.lock()?;
            let Some(mut task) = self.storage.load_task(task_id)? else {
                return Ok(None);
            };
            if task.run_phase != Some(RunPhase::Review) || task.status != TaskStatus::InProgress {
                return Err(KanbanError::Invalid(format!(
                    "Task {task_id} is not in a bot-review phase"
                )));
            }
            self.require_current_agent_session(&task, session_id)?;

            let route = match decision {
                Verdict::Approve => VerdictRoute::HumanReview { exhausted: false },
                Verdict::Changes(text) => {
                    let text = text.trim().to_string();
                    if text.is_empty() {
                        return Err(KanbanError::Invalid(
                            "kanban verdict --changes requires non-empty text".to_string(),
                        ));
                    }
                    task.review_edits = text;
                    self.fold_review_edits(&mut task)?;
                    if self.review_rounds_exhausted(&task, &orch.reviewer) {
                        VerdictRoute::HumanReview { exhausted: true }
                    } else {
                        match orch.reviewer.on_changes_requested {
                            OnChangesRequested::Todo => VerdictRoute::Todo,
                            OnChangesRequested::InProgress => VerdictRoute::Requeue,
                        }
                    }
                }
            };

            let mut resolver = false;
            match route {
                VerdictRoute::HumanReview { exhausted } => {
                    let submitted = timefmt::now();
                    if let Some(patch) = self.read_diff_snapshot(&task) {
                        self.write_diff_snapshot(&task, Some(submitted), &patch)?;
                    }
                    self.save_review_tree(&mut task)?;
                    resolver = self.land_on_review(&mut task);
                    apply_human_review(&mut task, submitted);
                    if exhausted {
                        self.post_queue_note(
                            &task.id,
                            "⚖ bot review budget spent — handing to human Review",
                        );
                    } else {
                        self.post_queue_note(
                            &task.id,
                            "⚖ reviewer approved — handing to human Review",
                        );
                    }
                }
                VerdictRoute::Todo => {
                    task.status = TaskStatus::Todo;
                    task.run_phase = None;
                    task.review_unseen = false;
                    task.updated_at = timefmt::now();
                    self.post_queue_note(
                        &task.id,
                        "⚖ reviewer requested changes — returned to To Do",
                    );
                }
                VerdictRoute::Requeue => {
                    task.status = TaskStatus::InProgress;
                    stats::record_enter(
                        &self.storage.project_path,
                        &task.id,
                        stats::Phase::Queued,
                        &stats::Tags::default(),
                    );
                    task.run_phase = Some(RunPhase::Queued);
                    task.review_unseen = false;
                    task.updated_at = timefmt::now();
                    self.post_queue_note(
                        &task.id,
                        "⚖ reviewer requested changes — queued for the task bot",
                    );
                }
            }
            self.storage.save_task(&task)?;
            (task, route, resolver)
        };

        self.session_manager().close_session(session_id)?;

        // Chain and requeue first, replication last, like `complete_task`:
        // replication waits for the store lock and pushes every finished run.
        let routed = match route {
            VerdictRoute::HumanReview { exhausted } => {
                let chained = self.trigger_chained_tasks(&task.id).map(drop);
                self.notify_completion(&task);
                if exhausted && let Ok(notifier) = self.notifier() {
                    notifier.stranded(
                        &task.id,
                        &task.title,
                        "Bot review budget spent; task is in human Review.",
                    );
                }
                chained
            }
            VerdictRoute::Todo => Ok(()),
            VerdictRoute::Requeue => self.dispatch_queue().map(drop),
        };
        self.replicate_completed_code(task_id);
        routed?;
        if resolver {
            self.dispatch_resolver(task_id);
        }
        Ok(self.storage.load_task(task_id)?.or(Some(task)))
    }

    /// Fold the pending `review_edits` buffer into the thread as a permanent
    /// `review_edit` message and clear it. Shared by human re-run and the
    /// reviewer `--changes` path.
    fn fold_review_edits(&self, task: &mut Task) -> Result<()> {
        let edits = task.review_edits.trim().to_string();
        if edits.is_empty() {
            task.review_edits.clear();
            return Ok(());
        }
        self.thread_manager()?.post_with_origin(
            &task.id,
            MessageRole::Human,
            MessageKind::ReviewEdit,
            &edits,
            None,
            vec![],
            Some("user".to_string()),
            Some("human".to_string()),
        )?;
        task.review_edits.clear();
        Ok(())
    }

    /// Maximum number of characters from the verification command's combined
    /// stdout/stderr that is stored in the gate-failed `AgentStep` message.
    const VERIFICATION_OUTPUT_TAIL: usize = 2000;

    /// Run the configured verification command where the task's agent worked
    /// (its worktree when isolated, else the work folder — it builds and
    /// tests the code, not the board) and return its exit code plus
    /// a tail of the combined output.
    fn run_verification_command(
        &self,
        command: &str,
        task_id: &str,
        _session_id: &str,
    ) -> Result<(i32, String)> {
        let output = std::process::Command::new("sh")
            .arg("-c")
            .arg(command)
            .current_dir(self.task_cwd(task_id))
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .output()
            .map_err(|err| {
                KanbanError::Invalid(format!(
                    "Failed to run verification command for {task_id}: {err}"
                ))
            })?;

        let exit_code = output.status.code().unwrap_or(-1);
        let combined = String::from_utf8_lossy(&output.stdout).into_owned()
            + &String::from_utf8_lossy(&output.stderr);
        let tail = combined
            .chars()
            .rev()
            .take(Self::VERIFICATION_OUTPUT_TAIL)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<String>();
        let tail = tail.trim().to_string();
        Ok((exit_code, tail))
    }

    // ------------------------------------------------------------- chaining

    /// Tasks waiting on `target_task_id` to reach Review before they auto-run.
    pub fn chained_tasks(&self, target_task_id: &str) -> Result<Vec<Task>> {
        Ok(self
            .storage
            .get_all_tasks()?
            .into_iter()
            .filter(|t| t.chained_to.as_deref() == Some(target_task_id))
            .collect())
    }

    /// Auto-launch every To Do task chained to `target_task_id` now that it has
    /// entered Review. Gated by the `auto_launch_chained` rule and the master
    /// `auto_launch.enabled` switch. Only To Do tasks are launched so a chained
    /// task already in progress, review, or done is never re-triggered.
    fn trigger_chained_tasks(&self, target_task_id: &str) -> Result<Vec<Task>> {
        if !self.config.get_rule("auto_launch_chained")? || !self.auto_launch_enabled()? {
            return Ok(Vec::new());
        }
        self.launch_chained_tasks(target_task_id)
    }

    /// Launch the chain on explicit demand (dropping a card into Review with
    /// the mouse), bypassing the `auto_launch_chained` rule and the master
    /// auto-launch switch: the human asked for these runs by hand. Safe to call
    /// after a move that already auto-triggered the chain — tasks that left To
    /// Do are skipped.
    pub fn start_chained_tasks(&self, target_task_id: &str) -> Result<Vec<Task>> {
        self.launch_chained_tasks(target_task_id)
    }

    fn launch_chained_tasks(&self, target_task_id: &str) -> Result<Vec<Task>> {
        let session_mgr = self.session_manager();
        let mut launched = Vec::new();
        for task in self.chained_tasks(target_task_id)? {
            if task.id == target_task_id || task.status != TaskStatus::Todo {
                continue;
            }
            if task
                .session
                .as_deref()
                .is_some_and(|s| session_mgr.is_session_active(s))
            {
                continue;
            }
            let backend = upcoming_run_plan(&self.config.load()?, &task)?.0.backend;
            let session_id = format!(
                "ses-{}-{}",
                backend,
                timefmt::now().format("%Y%m%d-%H%M%S-%6f")
            );
            if let Some(result) = self.take_task(&task.id, &session_id, true)? {
                self.notify_chained_start(&result, target_task_id);
                launched.push(result);
            }
        }
        Ok(launched)
    }

    // ------------------------------------------------------ dependency graph

    /// Tasks that wait for `task_id` through a `depends_on` edge.
    pub fn dependents_of(&self, task_id: &str) -> Result<Vec<Task>> {
        Ok(self
            .storage
            .get_all_tasks()?
            .into_iter()
            .filter(|task| task.depends_on.iter().any(|d| d == task_id))
            .collect())
    }

    /// Where one task's dependencies stand against the current board.
    pub fn dependency_readiness(&self, task: &Task) -> Result<graph::Readiness> {
        let tasks = self.storage.get_all_tasks()?;
        Ok(graph::readiness(task, &graph::index_by_id(&tasks)))
    }

    /// Replace a task's dependency set. Every id must exist and the result
    /// must stay acyclic — this is the only write path for `depends_on`
    /// outside plan ingestion, and both go through the same check.
    pub fn set_dependencies(
        &self,
        task_id: &str,
        dependencies: Vec<String>,
    ) -> Result<Option<Task>> {
        let tasks = self.storage.get_all_tasks()?;
        if !tasks.iter().any(|task| task.id == task_id) {
            return Ok(None);
        }
        let mut cleaned: Vec<String> = Vec::new();
        for dependency in dependencies {
            let dependency = dependency.trim().to_string();
            if dependency.is_empty() || cleaned.contains(&dependency) {
                continue;
            }
            if !tasks.iter().any(|task| task.id == dependency) {
                return Err(KanbanError::Invalid(format!(
                    "dependency {dependency} not found"
                )));
            }
            cleaned.push(dependency);
        }
        graph::check_acyclic(&tasks, task_id, &cleaned)?;
        self.update_task(
            task_id,
            TaskPatch {
                depends_on: Some(cleaned),
                ..Default::default()
            },
        )
    }

    /// The pull half of the graph: hand every To Do task whose dependencies
    /// are all finished to the dispatcher queue.
    ///
    /// Deliberately a sweep rather than a push from the finished task. A push
    /// fires on whichever predecessor finished first (wrong for an AND-join),
    /// misses dependencies satisfied by a *human* moving a task, and cannot be
    /// re-run safely. This is idempotent, so it runs on every daemon tick.
    /// Ready nodes enter the queue in phase `queued` and start through
    /// [`Self::dispatch_queue`] — never directly, or one wide fan-out would
    /// bypass every concurrency cap at once.
    pub fn dispatch_ready_dependents(&self) -> Result<Vec<String>> {
        if !self.queue_can_dispatch()? {
            return Ok(Vec::new());
        }
        let tasks = self.storage.get_all_tasks()?;
        let index = graph::index_by_id(&tasks);
        let session_mgr = self.session_manager();
        let mut started = Vec::new();
        for task in &tasks {
            if task.status != TaskStatus::Todo || task.depends_on.is_empty() {
                continue;
            }
            if task
                .session
                .as_deref()
                .is_some_and(|session| session_mgr.is_session_active(session))
            {
                continue;
            }
            let state = graph::readiness(task, &index);
            if !state.is_ready() {
                continue;
            }
            // One task that cannot be queued (it just acquired a session, say)
            // must not abort the sweep for the rest of the graph.
            if matches!(self.queue_run(&task.id), Ok(Some(_))) {
                self.post_queue_note(
                    &task.id,
                    &format!(
                        "▶ dependencies satisfied ({}) — handed to the queue",
                        state.summary()
                    ),
                );
                started.push(task.id.clone());
            }
        }
        Ok(started)
    }

    /// The legacy `kanban spawn`: now an alias of `kanban sub spawn`
    /// (TASK-594). Dependency edges belong to `kanban plan`.
    pub fn spawn_task(&self, request: SpawnRequest, session_id: &str) -> Result<Task> {
        if !request.depends_on.is_empty() {
            return Err(KanbanError::Invalid(
                "subagents start at once and cannot depend on tasks; plan a dependency graph \
                 with kanban plan"
                    .into(),
            ));
        }
        self.sub_spawn(
            crate::core::subagents::SubSpawnRequest {
                parent_id: request.parent_id,
                title: request.title,
                description: request.description,
                backend: request.backend,
                model: request.model,
                effort: request.effort,
                readonly: request.readonly,
                from_parent: None,
                context: None,
            },
            session_id,
        )
    }

    pub fn wait_poll(&self, ids: &[String]) -> Result<Vec<ChildState>> {
        let _guard = self.storage.lock()?;
        let heartbeat_timeout = self.config.get_threshold("session_heartbeat_timeout")?;
        ids.iter()
            .map(|id| {
                let Some(task) = self.storage.load_task(id)? else {
                    return Ok(ChildState {
                        id: id.clone(),
                        title: String::new(),
                        state: "missing".into(),
                        terminal: true,
                        success: false,
                    });
                };
                if task.is_subagent() {
                    let state = task.sub_state.unwrap_or(SubState::Queued);
                    return Ok(ChildState {
                        state: crate::core::subagents::sub_state_name(&task).to_string(),
                        id: task.id,
                        title: task.title,
                        terminal: state.is_terminal(),
                        success: state == SubState::Done,
                    });
                }
                let session = task
                    .session
                    .as_deref()
                    .and_then(|s| self.session_manager().load_session(s));
                let session_state = task
                    .session
                    .as_deref()
                    .and_then(|id| self.session_manager().session_state(id, heartbeat_timeout));
                let state = if matches!(task.status, TaskStatus::Review | TaskStatus::Done) {
                    task.status.as_str().to_string()
                } else if task.has_questions {
                    "blocked".into()
                } else if task.run_phase == Some(RunPhase::Queued) {
                    "queued".into()
                } else if session
                    .as_ref()
                    .is_some_and(|s| s.status == SessionStatus::Active && s.is_waiting())
                {
                    "waiting".into()
                } else if session_state == Some(crate::core::session::SessionState::Live) {
                    "running".into()
                } else if task.status == TaskStatus::InProgress && task.restart_at.is_none() {
                    "failed".into()
                } else {
                    "todo".into()
                };
                let success = matches!(task.status, TaskStatus::Review | TaskStatus::Done);
                let terminal = success || matches!(state.as_str(), "failed" | "blocked");
                Ok(ChildState {
                    id: task.id,
                    title: task.title,
                    state,
                    terminal,
                    success,
                })
            })
            .collect()
    }

    pub fn spawn_wait_needs_slot(&self, ids: &[String]) -> Result<bool> {
        for id in ids {
            if let Some(task) = self.storage.load_task(id)?
                && task.run_phase == Some(RunPhase::Queued)
                && self.queue_is_full(&task)?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub fn declare_waiting_for(
        &self,
        task_id: &str,
        session: &str,
        ids: &[String],
    ) -> Result<chrono::NaiveDateTime> {
        let _guard = self.storage.lock()?;
        let deadline = self.declare_waiting(
            task_id,
            session,
            Some(self.config.get_orchestration()?.spawn.wait_eta_secs),
            Some(&format!(
                "helpers {}; read results with kanban output",
                ids.join(", ")
            )),
        )?;
        let mgr = self.session_manager();
        let mut stored = mgr
            .load_session(session)
            .ok_or_else(|| KanbanError::Invalid("session disappeared".into()))?;
        stored.wait_for = ids.to_vec();
        mgr.save_session(&stored)?;
        Ok(deadline)
    }

    pub fn task_output(&self, id: &str) -> Result<TaskOutput> {
        let task = self
            .storage
            .load_task(id)?
            .ok_or_else(|| KanbanError::Invalid(format!("task {id} not found")))?;
        let budget = self
            .config
            .get_orchestration()?
            .orchestrator
            .upstream_budget_chars
            .max(0) as usize;
        // A subagent's result is the summary it reported, not the tail of
        // its thread.
        let digest = if task.is_subagent() {
            match (&task.sub_summary, &task.sub_reason) {
                (Some(summary), _) => summary.trim().to_owned(),
                (None, Some(reason)) => format!("(no summary: {reason})"),
                (None, None) => "(no summary yet)".to_owned(),
            }
        } else {
            crate::core::context::result_digest(&self.thread_manager()?, id, budget)?
        };
        let git_diff = |args: &[&str]| -> Result<Option<String>> {
            let (Some(base), Some(branch)) = (&task.base_commit, &task.branch) else {
                return Ok(None);
            };
            let output = std::process::Command::new("git")
                .current_dir(self.work_path())
                .arg("diff")
                .args(args)
                .args([base.as_str(), branch.as_str(), "--"])
                .output()?;
            Ok(output
                .status
                .success()
                .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string()))
        };
        let diff_stat = git_diff(&["--shortstat"])?;
        let changed_files = if task.is_subagent() {
            git_diff(&["--name-only"])?
                .map(|names| names.lines().map(str::to_owned).collect())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let state = self.wait_poll(&[id.to_owned()])?.remove(0);
        Ok(TaskOutput {
            task,
            state,
            digest,
            diff_stat,
            changed_files,
        })
    }

    fn diff_snapshot_path(&self, task: &Task) -> PathBuf {
        self.data_root().join(".kanban/diffs").join(format!(
            "{}-{}.patch",
            task.id,
            task.created_at.and_utc().timestamp_micros()
        ))
    }

    fn write_diff_snapshot(
        &self,
        task: &Task,
        submitted: Option<NaiveDateTime>,
        patch: &str,
    ) -> Result<()> {
        let path = self.diff_snapshot_path(task);
        std::fs::create_dir_all(path.parent().expect("snapshot directory"))?;
        let submitted = submitted.as_ref().map(timefmt::format).unwrap_or_default();
        atomic_write_text(&path, &format!("kanban-review {submitted}\n{patch}"))
    }

    fn read_diff_snapshot(&self, task: &Task) -> Option<String> {
        let mut patch = std::fs::read_to_string(self.diff_snapshot_path(task)).ok()?;
        if let Some((header, _)) = patch.split_once('\n')
            && let Some(submitted) = header.strip_prefix("kanban-review ")
        {
            if task.status == TaskStatus::Review
                && task.completed_at.as_ref().map(timefmt::format).as_deref() != Some(submitted)
            {
                return None;
            }
            patch.drain(..=header.len());
        }
        Some(patch)
    }

    fn save_review_tree(&self, task: &mut Task) -> Result<()> {
        task.review_tree = self
            .task_worktree_path(task)
            .filter(|dir| dir.join(".git").is_file())
            .and_then(|dir| vcs::detect(&dir))
            .map(|repo| repo.capture_review_tree(&task.id))
            .transpose()?
            .map(|tree| tree.to_string());
        Ok(())
    }

    fn save_diff_snapshot(
        &self,
        task: &mut Task,
        submitted: Option<NaiveDateTime>,
    ) -> Result<bool> {
        let patch = if let (Some(base), Some(dir)) =
            (task.base_commit.as_deref(), self.task_worktree_path(task))
            && dir.is_dir()
        {
            // The private index includes untracked additions without staging them.
            let repo = crate::core::vcs::detect(&dir)
                .ok_or_else(|| KanbanError::Invalid("missing task repository".into()))?;
            let tree = repo.snapshot_tree(base)?;
            let mut patch = vcs::review_diff(&dir, &[base, tree.as_str(), "--"])
                .ok_or_else(|| KanbanError::Invalid("could not capture task diff".into()))?;
            patch.push_str(&task_diff::external_patch(&self.external_dir(&task.id)));
            patch
        } else {
            self.live_task_patch(task)
                .map(|(_, patch)| patch)
                .unwrap_or_default()
        };
        self.write_diff_snapshot(task, submitted, &patch)?;
        let marks = task.viewed_files.len();
        if marks != 0 {
            task.viewed_files = task_diff::parse(task_diff::DiffSource::Snapshot, &patch)
                .files
                .into_iter()
                .filter_map(|file| {
                    let fingerprint = file.viewable_fingerprint()?.to_owned();
                    (task.viewed_files.get(&file.path) == Some(&fingerprint))
                        .then_some((file.path, fingerprint))
                })
                .collect();
        }
        Ok(task.viewed_files.len() != marks)
    }

    /// Submitted work uses its saved patch. Older tasks and active executors
    /// use the available worktree, branch, landing commit or file backups.
    pub fn task_diff(&self, task: &Task) -> Option<task_diff::TaskDiff> {
        let (source, patch) = if (matches!(
            task.status,
            TaskStatus::Review | TaskStatus::Done | TaskStatus::Archive
        ) || task.run_phase == Some(RunPhase::Review))
            && let Some(patch) = self.read_diff_snapshot(task)
        {
            (task_diff::DiffSource::Snapshot, patch)
        } else {
            self.live_task_patch(task)?
        };
        let mut diff = task_diff::parse(source, &patch);
        for file in &mut diff.files {
            file.viewed = file.viewable_fingerprint().is_some_and(|fingerprint| {
                task.viewed_files.get(&file.path).map(String::as_str) == Some(fingerprint)
            });
        }
        Some(diff)
    }

    /// Save a local mark for the file revision the reviewer actually opened.
    pub fn set_file_viewed(
        &self,
        task_id: &str,
        path: &str,
        fingerprint: &str,
        viewed: bool,
    ) -> Result<Option<Task>> {
        self.change_file_viewed(task_id, path, fingerprint, Some(viewed))
    }

    pub fn toggle_file_viewed(
        &self,
        task_id: &str,
        path: &str,
        fingerprint: &str,
    ) -> Result<Option<Task>> {
        self.change_file_viewed(task_id, path, fingerprint, None)
    }

    fn change_file_viewed(
        &self,
        task_id: &str,
        path: &str,
        fingerprint: &str,
        viewed: Option<bool>,
    ) -> Result<Option<Task>> {
        if path.is_empty() || path.contains('\0') || fingerprint.is_empty() {
            return Err(KanbanError::Invalid(
                "Missing file path or diff fingerprint".into(),
            ));
        }
        let review_only =
            || KanbanError::Permission("Files can be marked Viewed only in Review".into());
        let stale = || {
            KanbanError::Invalid("The file diff changed. Refresh it before marking Viewed.".into())
        };
        let before = if viewed != Some(false) {
            let Some(task) = self.storage.load_task(task_id)? else {
                return Ok(None);
            };
            if task.status != TaskStatus::Review {
                return Err(review_only());
            }
            if !self.task_diff(&task).is_some_and(|diff| {
                diff.files.iter().any(|file| {
                    file.path == path && file.viewable_fingerprint() == Some(fingerprint)
                })
            }) {
                return Err(stale());
            }
            Some(task)
        } else {
            None
        };
        let _guard = self.storage.lock()?;
        let Some(mut task) = self.storage.load_task(task_id)? else {
            return Ok(None);
        };
        if task.status != TaskStatus::Review {
            return Err(review_only());
        }
        let current = task.viewed_files.get(path).map(String::as_str);
        if let Some(before) = before
            && (task.created_at != before.created_at
                || task.completed_at != before.completed_at
                || task.updated_at != before.updated_at
                || (current != Some(fingerprint)
                    && task.viewed_files.get(path) != before.viewed_files.get(path)))
        {
            return Err(stale());
        }
        if viewed.unwrap_or(current != Some(fingerprint)) {
            if current == Some(fingerprint) {
                return Ok(Some(task));
            }
            task.viewed_files
                .insert(path.to_owned(), fingerprint.to_owned());
        } else if current == Some(fingerprint) {
            task.viewed_files.remove(path);
        } else {
            return Ok(Some(task));
        }
        // A machine-local mark does not change the replicated task timestamp.
        self.storage.save_task(&task)?;
        Ok(Some(task))
    }

    /// The project's diff (see [`Self::project_task_patch`]) followed by the
    /// files and checkouts outside the project recorded with `kanban track`.
    fn live_task_patch(&self, task: &Task) -> Option<(task_diff::DiffSource, String)> {
        let external = task_diff::external_patch(&self.external_dir(&task.id));
        match self.project_task_patch(task) {
            Some((source, mut patch)) => {
                patch.push_str(&external);
                Some((source, patch))
            }
            None => (!external.is_empty()).then_some((task_diff::DiffSource::External, external)),
        }
    }

    /// Where `kanban track` keeps a task's records of outside files.
    pub fn external_dir(&self, task_id: &str) -> PathBuf {
        self.data_root()
            .join(".kanban")
            .join("external")
            .join(task_id)
    }

    /// Record files or git checkouts outside the project so the task's diff
    /// covers them. Returns one description per path, in order.
    pub fn track_external(&self, task_id: &str, paths: &[PathBuf]) -> Result<Vec<String>> {
        if self.storage.load_task(task_id)?.is_none() {
            return Err(KanbanError::Invalid(format!("task {task_id} not found")));
        }
        let _guard = self.storage.lock()?;
        let store = self.external_dir(task_id);
        paths
            .iter()
            .map(|path| task_diff::track_external(&store, path).map_err(KanbanError::Invalid))
            .collect()
    }

    fn project_task_patch(&self, task: &Task) -> Option<(task_diff::DiffSource, String)> {
        use task_diff::DiffSource;
        if let Some(base) = task.base_commit.as_deref() {
            if let Some(rel) = task.worktree.as_deref() {
                let dir = self.storage.worktrees_dir.join(rel);
                if dir.is_dir()
                    && let Some(patch) = vcs::review_diff(&dir, &[base, "--"])
                {
                    return Some((DiffSource::Worktree, patch));
                }
            }
            if let Some(branch) = task.branch.as_deref()
                && let Some(patch) = vcs::review_diff(self.work_path(), &[base, branch, "--"])
            {
                return Some((DiffSource::Branch, patch));
            }
            let grep = format!("--grep=^kanban: land {}$", task.id);
            let land = std::process::Command::new("git")
                .current_dir(self.work_path())
                .args(["log", "--all", "-1", "--format=%H", &grep])
                .output()
                .ok()
                .filter(|output| output.status.success())
                .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
                .filter(|sha| !sha.is_empty());
            if let Some(sha) = land
                && let Some(patch) =
                    vcs::review_diff(self.work_path(), &[&format!("{sha}^1"), &sha, "--"])
            {
                return Some((DiffSource::Landed, patch));
            }
            return None;
        }
        let backups = self.backup_dir(&task.id);
        backups.is_dir().then(|| {
            (
                DiffSource::Backups,
                task_diff::backups_patch(&backups, self.work_path()),
            )
        })
    }

    /// The folder holding a file of the task's diff, for the file manager: in
    /// the worktree when the diff came from it, else in the work folder. A
    /// deleted file (or a branch file not landed yet) falls back to its
    /// nearest folder that still exists.
    pub fn diff_file_folder(
        &self,
        task: &Task,
        source: &task_diff::DiffSource,
        rel: &str,
    ) -> PathBuf {
        let root = match source {
            task_diff::DiffSource::Worktree => self
                .task_worktree_path(task)
                .unwrap_or_else(|| self.work_path().to_path_buf()),
            _ => self.work_path().to_path_buf(),
        };
        let mut folder = root.join(rel);
        folder.pop();
        // A tracked file outside the project names itself absolutely.
        let root = if Path::new(rel).is_absolute() {
            PathBuf::from("/")
        } else {
            root
        };
        while !folder.is_dir() && folder.starts_with(&root) && folder != root {
            folder.pop();
        }
        if folder.is_dir() { folder } else { root }
    }

    /// Ingest an orchestrator plan: validate the whole graph, then create the
    /// subtasks and wire the edges. The orchestrated task itself becomes the
    /// join node — it depends on every node it planned, so it runs again (as
    /// an ordinary executor) once the graph has finished, to integrate and
    /// verify.
    ///
    /// Nothing is created until validation passes, and the edges are written
    /// in a second pass because a node's dependencies may name siblings whose
    /// ids do not exist yet. Root nodes are *not* started here — that happens
    /// when the orchestrator finishes its phase, so a half-submitted plan
    /// never launches anything.
    pub fn apply_plan(
        &self,
        parent_id: &str,
        plan: &graph::Plan,
        session_id: Option<&str>,
    ) -> Result<PlanOutcome> {
        let orch = self.config.get_orchestration()?;
        let tasks = self.storage.get_all_tasks()?;
        let Some(parent) = tasks.iter().find(|task| task.id == parent_id).cloned() else {
            return Err(KanbanError::Invalid(format!("task {parent_id} not found")));
        };
        // An agent may only plan the task its own live orchestrate session owns.
        if let Some(session_id) = session_id {
            self.require_current_agent_session(&parent, session_id)?;
            if parent.run_phase != Some(RunPhase::Orchestrate) {
                return Err(KanbanError::Permission(format!(
                    "{parent_id} is not in the orchestrate phase; only the orchestrator submits \
                     a plan"
                )));
            }
        }
        if parent.orchestrated {
            return Err(KanbanError::Invalid(format!(
                "{parent_id} already has a plan ({} subtask(s)); a second plan would fork the \
                 graph. Re-run the task from To Do to plan it again.",
                parent.depends_on.len()
            )));
        }
        let known_roles = orch.known_role_names();
        let max_subtasks = orch.orchestrator.max_subtasks.max(1) as usize;
        plan.validate(parent_id, &tasks, max_subtasks, &known_roles)?;

        // Pass one: create every node, inheriting the parent's isolation-
        // relevant settings but not its edges.
        let mut created: Vec<Task> = Vec::new();
        let mut by_key: HashMap<String, String> = HashMap::new();
        for node in &plan.nodes {
            let key = node.key.trim().to_string();
            // A node that names no role falls back to
            // `orchestrator.default_role` (the cheap pool by default) rather
            // than to the planner's own assignment: inheriting made every
            // node look explicitly assigned, which also kept the executor
            // pools from ever touching it.
            let profile = node
                .role
                .as_deref()
                .map(str::trim)
                .filter(|role| !role.is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    orch.orchestrator
                        .default_role
                        .profile()
                        .filter(|profile| orch.roster(profile).is_some())
                        .map(str::to_owned)
                });
            let candidate = profile
                .as_deref()
                .and_then(|profile| orch.role_candidate(profile, 0));
            // An unpinned parent stored materialized defaults. Copying those
            // fields would look like the node named them. Leave them blank so
            // the cheap pool can still decide; an explicit parent assignment
            // is copied and stays pinned.
            let inherit_explicit = candidate.is_none() && parent.explicit_assignment;
            let new_task = NewTask {
                runner: parent.runner.clone(),
                title: node.title.trim().to_string(),
                description: node.description.trim().to_string(),
                // A candidate is the node's whole assignment — a field it
                // leaves unset means "that backend's default", never the
                // planner's value, or a `claude/haiku` node would inherit an
                // `opus`-sized effort. Only a node with no profile at all
                // falls back to the orchestrated task's own settings, and
                // only when that assignment was itself explicit.
                ai_model: match candidate {
                    Some(candidate) => candidate.model.clone(),
                    None if inherit_explicit => parent.ai_model.clone(),
                    None => None,
                },
                ai_effort: match candidate {
                    Some(candidate) => candidate.effort.clone(),
                    None if inherit_explicit => parent.ai_effort.clone(),
                    None => None,
                },
                agent_backend: match candidate {
                    Some(candidate) => candidate.backend.clone(),
                    None if inherit_explicit => parent.agent_backend.clone(),
                    None => None,
                },
                agent_name: match candidate {
                    Some(candidate) => candidate.agent.clone(),
                    None if inherit_explicit => parent.agent_name.clone(),
                    None => None,
                },
                explicit_assignment: candidate.is_some() || inherit_explicit,
                interactive: false,
                permission: parent
                    .permission()
                    .filter(|p| *p != "readonly")
                    .map(str::to_owned),
                // A silent planner must not spawn children that stop to ask.
                silence: parent.silence,
                use_designer: node.designer,
                use_promptmax: node.promptmax,
                use_reviewer: node.reviewer,
                // A node that planned more nodes would let one orchestrated
                // task spend the board without limit.
                use_orchestrator: false,
                chained_to: None,
                launch_at: None,
                depends_on: Vec::new(),
                needs: node
                    .needs
                    .as_deref()
                    .map(str::trim)
                    .filter(|needs| !needs.is_empty())
                    .map(str::to_owned),
                parent_task: Some(parent_id.to_string()),
                role_profile: profile,
                // The graph is the planning result: its nodes run solo.
                agent_role: Some(AgentRole::Executor.as_str().into()),
                subagent_model: None,
            };
            let task = self.create_task(new_task)?;
            by_key.insert(key, task.id.clone());
            created.push(task);
        }

        // Pass two: resolve plan keys to the ids just minted and write the
        // edges, including the parent's join.
        for (node, task) in plan.nodes.iter().zip(created.iter_mut()) {
            let dependencies: Vec<String> = node
                .depends_on
                .iter()
                .map(|reference| {
                    let reference = reference.trim();
                    by_key
                        .get(reference)
                        .cloned()
                        .unwrap_or_else(|| reference.to_string())
                })
                .collect();
            if dependencies.is_empty() {
                continue;
            }
            let _guard = self.storage.lock()?;
            if let Some(mut stored) = self.storage.load_task(&task.id)? {
                stored.depends_on = dependencies.clone();
                stored.updated_at = timefmt::now();
                self.storage.save_task(&stored)?;
                *task = stored;
            }
        }

        let parent = {
            let _guard = self.storage.lock()?;
            let Some(mut stored) = self.storage.load_task(parent_id)? else {
                return Err(KanbanError::Invalid(format!("task {parent_id} not found")));
            };
            stored.depends_on = created.iter().map(|task| task.id.clone()).collect();
            stored.orchestrated = true;
            stored.updated_at = timefmt::now();
            self.storage.save_task(&stored)?;
            stored
        };

        let mut note = format!(
            "◧ plan accepted: {} subtask(s) — {}",
            created.len(),
            created
                .iter()
                .map(|task| format!("{} {}", task.id, task.title))
                .collect::<Vec<_>>()
                .join("; ")
        );
        if let Some(summary) = plan
            .summary
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            note.push('\n');
            note.push_str(summary);
        }
        self.post_queue_note(parent_id, &note);
        Ok(PlanOutcome { parent, created })
    }

    /// Start the roots of a freshly planned graph: the nodes with no
    /// dependencies of their own, which the readiness sweep never picks up
    /// (it only considers tasks that *have* edges).
    fn dispatch_plan_roots(&self, parent_id: &str) -> Result<Vec<String>> {
        if !self.queue_can_dispatch()? {
            return Ok(Vec::new());
        }
        let mut started = Vec::new();
        for task in self.storage.get_all_tasks()? {
            if task.parent_task.as_deref() != Some(parent_id)
                || task.status != TaskStatus::Todo
                || !task.depends_on.is_empty()
            {
                continue;
            }
            if matches!(self.queue_run(&task.id), Ok(Some(_))) {
                self.post_queue_note(
                    &task.id,
                    "▶ graph root — handed to the queue by the orchestrator",
                );
                started.push(task.id);
            }
        }
        Ok(started)
    }

    /// Move a node onto the next model in its `orchestration.roles` roster
    /// — or, when the profile names an executor pool (`middle` / `cheap`),
    /// the next candidate of that pool. The two mechanisms share one roster
    /// concept: the pool is a pre-launch gate, this is the post-mortem
    /// failover for a run that died on a limit the gate could not predict.
    ///
    /// Called when a run died on a provider limit: the point of a roster is
    /// that the work continues on the next backend instead of parking until
    /// the quota window rolls over. The new assignment is written onto the
    /// task's own fields, so the census, the caps and the detail view all
    /// describe what will actually run. It deliberately does not spend a
    /// crash-restart step — the roster length already bounds how often this
    /// can happen, and `roster_index` is never reset automatically.
    pub fn advance_role_roster(&self, task_id: &str, cause: &str) -> Result<bool> {
        let orch = self.config.get_orchestration()?;
        let _guard = self.storage.lock()?;
        let Some(mut task) = self.storage.load_task(task_id)? else {
            return Ok(false);
        };
        if task.status != TaskStatus::InProgress || task.restart_at.is_some() {
            return Ok(false);
        }
        // Rosters are the orchestrator's: a hand-made task keeps its model
        // and goes through the crash restarts instead.
        if task.parent_task.is_none() {
            return Ok(false);
        }
        let Some(profile) = task.role_profile.clone() else {
            return Ok(false);
        };
        // Pool profiles read the executor pools, not `orchestration.roles`.
        let pool_roster: Option<&Vec<RoleCandidate>> = match profile.as_str() {
            "middle" => Some(&orch.executors.middle),
            "cheap" => Some(&orch.executors.cheap),
            _ => None,
        };
        let next_candidate: Option<RoleCandidate> = match pool_roster {
            Some(roster) => {
                let next_index = task.roster_index + 1;
                roster.get(next_index as usize).cloned()
            }
            None => {
                if !orch.has_next_role_candidate(&profile, task.roster_index) {
                    return Ok(false);
                }
                let next_index = task.roster_index + 1;
                orch.role_candidate(&profile, next_index).cloned()
            }
        };
        let Some(candidate) = next_candidate else {
            return Ok(false);
        };
        let next_index = task.roster_index + 1;
        task.roster_index = next_index;
        task.agent_backend = candidate.backend.clone().or(task.agent_backend);
        task.ai_model = candidate.model.clone();
        task.ai_effort = candidate.effort.clone();
        task.agent_name = candidate.agent.clone();
        materialize_task_launch_settings(&self.config.load()?, &mut task)?;
        task.run_phase = Some(RunPhase::Queued);
        task.restart_at = None;
        task.updated_at = timefmt::now();
        self.storage.save_task(&task)?;
        let label = candidate.label();
        let roster_len = match profile.as_str() {
            "middle" => orch.executors.middle.len(),
            "cheap" => orch.executors.cheap.len(),
            _ => orch.roles.get(&profile).map_or(0, Vec::len),
        };
        self.post_queue_note(
            task_id,
            &format!(
                "↻ role '{profile}' failed over to {label} (candidate {}/{}) — {cause}",
                next_index + 1,
                roster_len
            ),
        );
        Ok(true)
    }

    // -------------------------------------------------- executor pools

    /// The first executor-pool candidate with provider headroom is
    /// materialized onto `task` (backend/model/effort/agent plus
    /// `role_profile`/`roster_index`), exactly like `advance_role_roster`:
    /// the census, the caps, the stats and the detail view all describe what
    /// will really run. When every candidate is out of quota the task parks
    /// (`restart_at`, phase `queued`, no session — not a crash: the
    /// crash-restart budget is untouched) and one board question asks the
    /// human for another provider. Whoever comes first wins: an answer
    /// materializes the chosen candidate before the wake, the deadline
    /// re-runs the walk and withdraws the question.
    ///
    /// Mutates `task` only — never saves and never takes the board lock, so
    /// callers inside a locked read-modify-write can persist it atomically.
    pub fn apply_executor_pool(&self, task: &mut Task) -> Result<PoolOutcome> {
        let orch = self.config.get_orchestration()?;
        let pools = &orch.executors;
        if pools.middle.is_empty() && pools.cheap.is_empty() {
            return Ok(PoolOutcome::Unchanged);
        }
        // Pools decide executor launches only: a queued task (dispatcher
        // claim) and a direct executor launch participate; design and review
        // phases keep their bot settings, and the orchestrator plans on the
        // task's own assignment.
        if !matches!(
            task.run_phase,
            None | Some(RunPhase::Execute) | Some(RunPhase::Queued)
        ) {
            return Ok(PoolOutcome::Unchanged);
        }
        let config = self.config.load()?;
        // The pools belong to the orchestrator: only a node it planned with a
        // pool role walks them. A hand-made task runs the model it names —
        // or the board default — and a failure goes through the crash
        // restarts on that same model, never through a pool swap.
        if task.parent_task.is_none() {
            self.drop_stray_pool_assignment(&config, task)?;
            return Ok(PoolOutcome::Unchanged);
        }
        let pool = match task.role_profile.as_deref() {
            Some("middle") => Pool::Middle,
            Some("cheap") => Pool::Cheap,
            _ => return Ok(PoolOutcome::Unchanged),
        };
        if pool.roster(pools).is_empty() {
            return Ok(PoolOutcome::Unchanged);
        }

        // Dispatch runs on the TUI tick and in the daemon: the gate reads the
        // cached snapshot only, never a blocking fetch.
        let snapshot = limits::cached();
        let now_ts = chrono::Utc::now().timestamp();
        match executors::select(pools, pool, snapshot.as_deref(), now_ts) {
            PoolChoice::Candidate { candidate, index } => {
                task.role_profile = Some(pool.name().to_string());
                task.roster_index = index;
                task.agent_backend = candidate.backend.clone();
                task.ai_model = candidate.model.clone();
                task.ai_effort = candidate.effort.clone();
                task.agent_name = candidate.agent.clone();
                materialize_task_launch_settings(&config, task)?;
                self.withdraw_executor_pool_question(task)?;
                Ok(PoolOutcome::Assigned {
                    pool: pool.name().to_string(),
                    index,
                    label: candidate.label(),
                })
            }
            PoolChoice::AllBlocked { wake_at, blocked } => {
                let Some(wake) = DateTime::from_timestamp(wake_at, 0).map(|dt| dt.naive_utc())
                else {
                    return Ok(PoolOutcome::Unchanged);
                };
                let now = timefmt::now();
                let Some(wake) = crate::core::scheduler::usable_deadline(wake, now) else {
                    return Ok(PoolOutcome::Unchanged);
                };
                task.restart_at = Some(wake);
                task.run_phase = Some(RunPhase::Queued);
                task.session = None;
                task.has_questions = true;
                task.updated_at = now;
                self.post_queue_note(
                    &task.id,
                    &format!(
                        "⏸ every {} executor candidate is out of quota — retrying at {} ({})",
                        pool.name(),
                        timefmt::format(&wake),
                        blocked.join(", ")
                    ),
                );
                self.post_executor_pool_question(task, pool, pools, snapshot.as_deref(), now_ts)?;
                Ok(PoolOutcome::Parked {
                    wake_at: wake,
                    blocked,
                })
            }
            PoolChoice::NoPool => Ok(PoolOutcome::Unchanged),
        }
    }

    /// Undo a pool assignment an earlier build materialized onto a
    /// hand-made task left on "Default": the stored backend/model is the
    /// pool's pick, not the human's, so it goes back to the board default.
    fn drop_stray_pool_assignment(
        &self,
        config: &crate::core::config::BoardConfig,
        task: &mut Task,
    ) -> Result<()> {
        if !matches!(task.role_profile.as_deref(), Some("middle" | "cheap")) {
            return Ok(());
        }
        task.role_profile = None;
        task.roster_index = 0;
        if !task.explicit_assignment {
            task.agent_backend = None;
            task.ai_model = None;
            task.ai_effort = None;
            task.agent_name = None;
            materialize_task_launch_settings(config, task)?;
        }
        Ok(())
    }

    /// The one open `kanban:executor-pool` question on the task, if any.
    pub(crate) fn open_executor_pool_question(&self, task_id: &str) -> Result<Option<Message>> {
        let tm = self.thread_manager()?;
        Ok(tm
            .open_messages(task_id, Some(MessageKind::Question))?
            .into_iter()
            .find(|message| message.author.as_deref() == Some(EXECUTOR_POOL_QUESTION_SOURCE)))
    }

    /// Post the "another provider?" board question for a parked task — once.
    /// A no-op while an unanswered executor-pool question is already open, or
    /// every daemon tick would fan out questions. Board infrastructure asks,
    /// not the agent: the `questions_go_to_review` status move does not
    /// apply, and the task keeps its parked run state.
    fn post_executor_pool_question(
        &self,
        task: &mut Task,
        pool: Pool,
        pools: &ExecutorPools,
        snapshot: Option<&limits::LimitsSnapshot>,
        now_ts: i64,
    ) -> Result<()> {
        if self.open_executor_pool_question(&task.id)?.is_some() {
            return Ok(());
        }
        let tm = self.thread_manager()?;
        let variants = self.executor_pool_variants(pools, pool, snapshot, now_ts)?;
        let question = format!(
            "every {} executor candidate is out of quota — run on another provider now, or wait for the reset?",
            pool.name()
        );
        tm.post(
            &task.id,
            MessageRole::System,
            MessageKind::Question,
            &question,
            None,
            variants.clone(),
            Some(EXECUTOR_POOL_QUESTION_SOURCE.to_string()),
        )?;
        self.notify_question(task, &question);
        Ok(())
    }

    /// Answer choices for the park question: every configured
    /// `backend/model` pair with headroom right now that the pool does not
    /// already name, then the final "wait" option.
    fn executor_pool_variants(
        &self,
        pools: &ExecutorPools,
        pool: Pool,
        snapshot: Option<&limits::LimitsSnapshot>,
        now_ts: i64,
    ) -> Result<Vec<String>> {
        let config = self.config.load()?;
        let thresholds = &pools.thresholds;
        let pool_backend_models: Vec<String> = pool
            .roster(pools)
            .iter()
            .map(|candidate| {
                (
                    candidate.backend.as_deref().unwrap_or_default(),
                    candidate.model.as_deref().unwrap_or_default(),
                )
            })
            .map(|(backend, model)| format!("{backend}/{model}"))
            .collect();
        let mut variants: Vec<String> = Vec::new();
        for (backend, value) in config.agents.iter() {
            let Some(backend) = backend.as_str() else {
                continue;
            };
            let Some(settings) = value.as_mapping() else {
                continue;
            };
            let models: Vec<String> = settings
                .get(serde_yaml_ng::Value::String("models".to_string()))
                .and_then(serde_yaml_ng::Value::as_sequence)
                .map(|models| {
                    models
                        .iter()
                        .filter_map(|model| model.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            if models.is_empty() {
                if limits::pool_candidate_has_headroom(snapshot, backend, None, thresholds, now_ts)
                    && !pool_backend_models.contains(&format!("{backend}/"))
                {
                    variants.push(backend.to_string());
                }
                continue;
            }
            for model in models {
                let key = format!("{backend}/{model}");
                if pool_backend_models.contains(&key) {
                    continue;
                }
                if limits::pool_candidate_has_headroom(
                    snapshot,
                    backend,
                    Some(&model),
                    thresholds,
                    now_ts,
                ) && !variants.contains(&key)
                {
                    variants.push(key);
                }
            }
        }
        variants.truncate(6);
        variants.push(WAIT_FOR_QUOTA_VARIANT.to_string());
        Ok(variants)
    }

    /// The deadline won: withdraw the open park question so no dangling
    /// "another provider?" is left on the board.
    fn withdraw_executor_pool_question(&self, task: &mut Task) -> Result<()> {
        let Some(message) = self.open_executor_pool_question(&task.id)? else {
            return Ok(());
        };
        let tm = self.thread_manager()?;
        tm.answer(
            &task.id,
            &message.id,
            "↻ quota window rolled over — question withdrawn",
            MessageRole::System,
        )?;
        task.has_questions = tm.has_open_questions(&task.id)?;
        Ok(())
    }

    /// A `kanban:executor-pool` answer was just recorded: when it names one
    /// of the offered providers, materialize that candidate and clear the
    /// park deadline before the re-queue — the dispatcher then starts the run
    /// immediately on the chosen provider. "Wait…" leaves the deadline alone.
    fn apply_executor_pool_answer(&self, task: &mut Task, answer: &str) -> Result<bool> {
        let answer = answer.trim();
        if answer.is_empty() || answer == WAIT_FOR_QUOTA_VARIANT {
            return Ok(false);
        }
        let (backend, model) = match answer.split_once('/') {
            Some((backend, model)) => (backend.to_string(), Some(model.to_string())),
            None => (answer.to_string(), None),
        };
        let config = self.config.load()?;
        if !config
            .agents
            .contains_key(serde_yaml_ng::Value::String(backend.clone()))
        {
            self.post_queue_note(
                &task.id,
                &format!("⚠ executor-pool answer {answer:?} is not a configured backend — still waiting for the quota window"),
            );
            return Ok(false);
        }
        task.agent_backend = Some(backend);
        task.ai_model = model;
        task.ai_effort = None;
        task.agent_name = None;
        task.explicit_assignment = true;
        task.role_profile = None;
        task.roster_index = 0;
        task.restart_at = None;
        materialize_task_launch_settings(&config, task)?;
        self.post_queue_note(
            &task.id,
            &format!("↻ executor reassigned to {answer} — handing to the queue"),
        );
        Ok(true)
    }

    // ---------------------------------------------------- questions / thread

    /// Silence mode refuses every question posted through ask / ask-form /
    /// ask --wait. The executor-pool quota question does not come through
    /// here, so a parked silent task can still be reassigned by the human.
    fn refuse_silence_questions(task: &Task) -> Result<()> {
        if !task.silence {
            return Ok(());
        }
        Err(KanbanError::Permission(format!(
            "{} is in silence mode: questions are refused. Decide yourself and record the dispute with kanban suggest",
            task.id
        )))
    }

    /// Silence mode, plus auto mode with `questions: decide`: nobody will
    /// answer an agent question, so it is refused outright. Human-authored
    /// questions are not affected by auto mode.
    fn refuse_questions(&self, task: &Task, role: MessageRole) -> Result<()> {
        Self::refuse_silence_questions(task)?;
        if role == MessageRole::Agent && self.auto_decides_questions() {
            return Err(KanbanError::Permission(format!(
                "auto mode is on: questions on {} are refused. Decide yourself, keep working, and record the decision with kanban suggest",
                task.id
            )));
        }
        Ok(())
    }

    /// Whether an agent question moves its task to Review. Auto mode keeps
    /// the task In Progress: the arbiter answers it and the run resumes
    /// without a human ever opening the Review column.
    fn questions_go_to_review(&self) -> Result<bool> {
        Ok(self.config.get_rule("questions_go_to_review")? && !self.auto_mode().enabled)
    }

    pub fn ask_question(
        &self,
        task_id: &str,
        question: &str,
        source: &str,
        variants: Vec<String>,
    ) -> Result<Option<Task>> {
        self.ask_question_for_session(task_id, question, source, None, variants)
    }

    pub fn ask_question_for_session(
        &self,
        task_id: &str,
        question: &str,
        source: &str,
        session_id: Option<&str>,
        variants: Vec<String>,
    ) -> Result<Option<Task>> {
        let _guard = self.storage.lock()?;
        let Some((mut task, tm)) = self.load_task_and_prepare_thread(task_id)? else {
            return Ok(None);
        };
        self.refuse_questions(&task, role_for_source(source))?;

        if let Some(session_id) = session_id {
            self.require_current_agent_session(&task, session_id)?;
        }

        tm.post(
            &task.id,
            role_for_source(source),
            MessageKind::Question,
            question,
            None,
            variants,
            Some(source.to_string()),
        )?;

        task.has_questions = tm.has_open_questions(&task.id)?;
        task.updated_at = timefmt::now();
        if self.questions_go_to_review()? {
            task.status = TaskStatus::Review;
            task.review_unseen = role_for_source(source) == MessageRole::Agent;
        }
        self.storage.save_task(&task)?;
        drop(_guard);
        self.notify_question(&task, question);
        if role_for_source(source) == MessageRole::Agent {
            self.auto_route_questions(&task.id);
        }
        Ok(Some(task))
    }

    /// Post every question in a validated [`AskForm`] as its own `question`
    /// message, mapping each entry's `options` onto the message `variants`.
    /// Locks the board once, saves the task once, and notifies once (with the
    /// question count) so a large form does not fan out into N notifications.
    /// Returns the updated task plus the number of questions posted.
    pub fn ask_form(
        &self,
        task_id: &str,
        form: &AskForm,
        source: &str,
        session_id: Option<&str>,
    ) -> Result<Option<(Task, usize)>> {
        let _guard = self.storage.lock()?;
        let Some((mut task, tm)) = self.load_task_and_prepare_thread(task_id)? else {
            return Ok(None);
        };
        let role = role_for_source(source);
        self.refuse_questions(&task, role)?;

        if let Some(session_id) = session_id {
            self.require_current_agent_session(&task, session_id)?;
        }

        for question in &form.questions {
            tm.post(
                &task.id,
                role,
                MessageKind::Question,
                &question.body(),
                None,
                question.options.clone(),
                Some(source.to_string()),
            )?;
        }

        let count = form.questions.len();
        task.has_questions = tm.has_open_questions(&task.id)?;
        task.updated_at = timefmt::now();
        if self.questions_go_to_review()? {
            task.status = TaskStatus::Review;
            task.review_unseen = role == MessageRole::Agent;
        }
        self.storage.save_task(&task)?;
        drop(_guard);
        self.notify_question(&task, &format!("{count} question(s) via form"));
        if role == MessageRole::Agent {
            self.auto_route_questions(&task.id);
        }
        Ok(Some((task, count)))
    }

    pub fn answer_question(
        &self,
        task_id: &str,
        question_ref: QuestionRef,
        answer: &str,
    ) -> Result<Option<AnswerOutcome>> {
        self.answer_question_as(task_id, question_ref, answer, MessageRole::Human)
    }

    /// [`Self::answer_question`] recorded as `role`'s answer: auto mode's
    /// own answers are `System`, so the thread never passes them off as the
    /// human's.
    pub(crate) fn answer_question_as(
        &self,
        task_id: &str,
        question_ref: QuestionRef,
        answer: &str,
        answered_by: MessageRole,
    ) -> Result<Option<AnswerOutcome>> {
        let (mut task, tm, expected_session, pool_wait_answer) = {
            let _guard = self.storage.lock()?;
            let Some((mut task, tm)) = self.load_task_and_prepare_thread(task_id)? else {
                return Ok(None);
            };

            let msg_id = match question_ref {
                QuestionRef::MsgId(id) => id,
                QuestionRef::Index(index) => {
                    let open = tm.open_messages(&task.id, Some(MessageKind::Question))?;
                    match open.get(index) {
                        Some(message) => message.id.clone(),
                        None => return Ok(None),
                    }
                }
            };

            // An explicit MSG-id is only answerable when it really is a
            // question: `answer` stamps `answered` plus the answer body onto
            // whatever it is handed, so without this a typo'd id silently
            // marks a task or context message answered while the actual
            // question stays open — and, with `resume_after_last_answer`,
            // is weighed for a wake that the human never unblocked.
            let is_question = tm
                .get_message(&task.id, &msg_id)?
                .is_some_and(|message| message.kind == MessageKind::Question);
            if !is_question {
                return Ok(None);
            }

            let source = tm
                .get_message(&task.id, &msg_id)?
                .and_then(|message| message.author)
                .unwrap_or_default();
            let is_pool_question = source == EXECUTOR_POOL_QUESTION_SOURCE;
            tm.answer(&task.id, &msg_id, answer, answered_by)?;
            task.has_questions = tm.has_open_questions(&task.id)?;
            // Answer-first: a provider answer is materialized before the
            // wake, so the fresh run starts on the chosen backend. A "wait"
            // answer keeps the parked deadline — the quota window is the
            // wake, and resuming now would relaunch into the same 429.
            let mut pool_answer_wakes = false;
            if is_pool_question {
                pool_answer_wakes = self.apply_executor_pool_answer(&mut task, answer)?;
            }
            task.review_unseen = false;
            task.updated_at = timefmt::now();
            self.storage.save_task(&task)?;
            let expected_session = task.session.clone();
            (
                task,
                tm,
                expected_session,
                !pool_answer_wakes && is_pool_question,
            )
        };

        // Once every open question is answered, the human has unblocked the
        // run: relaunch the agent unless it is still alive and polling for
        // the answer itself. A failed resume must never fail the answer —
        // it is already durably recorded — so it becomes a thread note.
        let remaining = tm
            .open_messages(&task.id, Some(MessageKind::Question))?
            .len();
        let mut resumed_session = None;
        let mut queued = false;
        if task.status == TaskStatus::InProgress && remaining == 0 && !pool_wait_answer {
            match self.resume_answered_agent(&task.id, expected_session.as_deref()) {
                Ok(Some(resumed)) => {
                    resumed_session = resumed.session.clone();
                    queued =
                        resumed.run_phase == Some(RunPhase::Queued) && resumed.session.is_none();
                    task = resumed;
                }
                Ok(None) => {}
                Err(err) => {
                    let _ = tm.post(
                        &task.id,
                        MessageRole::System,
                        MessageKind::System,
                        &format!("Answer recorded, but the agent could not be relaunched: {err}"),
                        None,
                        vec![],
                        Some("kanban".to_string()),
                    );
                }
            }
        }
        Ok(Some(AnswerOutcome {
            task,
            remaining,
            resumed_session,
            queued,
        }))
    }

    pub(crate) fn resume_answered_agent(
        &self,
        task_id: &str,
        expected_session: Option<&str>,
    ) -> Result<Option<Task>> {
        if !self.auto_launch_enabled()? || !self.config.get_rule("resume_after_last_answer")? {
            return Ok(None);
        }
        if let Some(store) = crate::core::sync::store_for_board(self.data_root())
            && crate::core::sync::enabled(store)
        {
            let journal = crate::core::sync::Journal::open(store)?;
            let project = self
                .data_root()
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(|| KanbanError::Invalid("invalid board".into()))?;
            let runs = journal.runs(project, task_id)?;
            if runs
                .values()
                .any(|run| run.active() && run.node_id != journal.node.node_id)
                || runs
                    .values()
                    .max_by_key(|run| (run.generation, &run.node_id))
                    .is_some_and(|run| run.node_id != journal.node.node_id)
            {
                // Finished foreign runs still own answer wakes. Only their
                // runner may replace them when the synced answer arrives.
                return Ok(None);
            }
        }

        let session_mgr = self.session_manager();
        {
            let _guard = self.storage.lock()?;
            let Some(current) = self.storage.load_task(task_id)? else {
                return Ok(None);
            };
            let tm = self.thread_manager()?;
            if current.status != TaskStatus::InProgress
                || tm.has_open_questions(task_id)?
                || current.session.as_deref() != expected_session
            {
                return Ok(None);
            }
            if let Some(session) = expected_session
                && let Some(record) = session_mgr.load_session(session)
                && record.task_id == current.id
            {
                let state = session_mgr.session_state(
                    session,
                    self.config.get_threshold("session_heartbeat_timeout")?,
                );
                match state {
                    // A live session with no declared wait is the `ask --wait`
                    // poller: it heartbeats every poll iteration and wakes
                    // itself on the answer.
                    Some(SessionState::Live) if !record.is_waiting() => {
                        return Ok(None);
                    }
                    // A stale heartbeat leaves the record Active long after
                    // the process died; mark it crashed so the revoke below
                    // sees "process already gone" and can replace it.
                    Some(SessionState::Crashed) if record.status == SessionStatus::Active => {
                        session_mgr.crash_session(session)?;
                    }
                    _ => {}
                }
            }
        }

        self.revoke_in_progress_task(task_id, expected_session)
    }

    /// `queued` means waiting for a slot. Any path that claims a session
    /// outside the dispatcher must replace it with the phase that run will
    /// occupy, or the card keeps saying queued while an agent is already live.
    fn claim_run_phase(&self, task: &mut Task) -> Result<()> {
        if task.run_phase != Some(RunPhase::Queued) {
            return Ok(());
        }
        stats::record_exit(&self.storage.project_path, &task.id, stats::Phase::Queued);
        task.run_phase = Some(upcoming_run_plan(&self.config.load()?, task)?.1);
        Ok(())
    }

    /// Replace the exact session currently assigned to an In Progress task.
    /// The expected-session comparison fences concurrent answer, timer, exit,
    /// and manual revoke paths so only one of them can install a successor.
    pub fn revoke_in_progress_task(
        &self,
        task_id: &str,
        expected_session: Option<&str>,
    ) -> Result<Option<Task>> {
        if let Some(session_id) = expected_session {
            SessionManager::validate_session_id(session_id)?;
        }

        let session_mgr = self.session_manager();
        let _guard = self.storage.lock()?;
        let Some(mut task) = self.storage.load_task(task_id)? else {
            return Ok(None);
        };
        if task.status != TaskStatus::InProgress || task.session.as_deref() != expected_session {
            return Ok(None);
        }

        // A paused session has already released its slot, so waking it must
        // re-acquire one through the queue (below) instead of launching past
        // the caps.
        let was_paused = expected_session
            .and_then(|session| session_mgr.load_session(session))
            .is_some_and(|record| record.status == SessionStatus::Active && record.is_waiting());

        if let Some(old_session) = expected_session {
            let mut record = session_mgr.load_session(old_session);
            if record
                .as_ref()
                .is_some_and(|session| session.task_id != task.id)
            {
                return Ok(None);
            }
            let process_already_gone = record.as_ref().is_none_or(|session| {
                session.status != SessionStatus::Active || session.wait_exited
            });
            match crate::agent::kill_session(old_session) {
                Ok(true) => {}
                Ok(false) if process_already_gone => {}
                Err(_) if process_already_gone => {}
                Ok(false) | Err(_)
                    if record.as_ref().is_some_and(|session| {
                        session.status == SessionStatus::Active && session.is_waiting()
                    }) =>
                {
                    // A background fallback cannot be signalled safely. Make
                    // its original timer irrelevant: as soon as the wrapper
                    // exits, `agent-exit` observes an expired wait and performs
                    // the normal expected-session respawn.
                    let Some(session) = record.as_mut() else {
                        return Err(KanbanError::Invalid(format!(
                            "Session {old_session} disappeared during revoke"
                        )));
                    };
                    session.wait_until = Some(timefmt::now() - chrono::Duration::seconds(1));
                    session.wait_trigger = None;
                    session_mgr.save_session(session)?;
                    self.thread_manager()?.post_with_origin(
                        &task.id,
                        MessageRole::System,
                        MessageKind::Context,
                        "Wake requested while the background agent was still exiting; resume through the queue as soon as its process ends.",
                        None,
                        vec![],
                        Some("kanban".to_string()),
                        Some("kanban".to_string()),
                    )?;
                    return Ok(Some(task));
                }
                Ok(false) => {
                    return Err(KanbanError::Invalid(format!(
                        "Cannot revoke active session {old_session}: its process is not hosted in tmux and has not exited"
                    )));
                }
                Err(err) => return Err(err),
            }
        }

        if was_paused && self.queue_can_dispatch()? {
            // The pause had already released its slot, so the wake re-enters
            // the queue instead of launching past the caps; the dispatcher
            // starts it in board order. `F` run now remains the direct
            // override, and a live or crashed session still wakes instantly
            // on the path below.
            self.thread_manager()?.post_with_origin(
                &task.id,
                MessageRole::System,
                MessageKind::Context,
                &format!(
                    "Session {} was revoked while paused. Queued for a free agent slot — wake \
                     immediately on the fresh session the dispatcher starts and continue from \
                     the current thread context.",
                    expected_session.unwrap_or("none")
                ),
                None,
                vec![],
                Some("kanban".to_string()),
                Some("kanban".to_string()),
            )?;
            // Same run-replacement bookkeeping as the direct wake below.
            task.reset_auto_restart();
            stats::record_enter(
                &self.storage.project_path,
                &task.id,
                stats::Phase::Queued,
                &stats::Tags::default(),
            );
            task.run_phase = Some(RunPhase::Queued);
            task.session = None;
            task.updated_at = timefmt::now();
            self.storage.save_task(&task)?;
            if let Some(old_session) = expected_session {
                // Ownership has already moved and the old process is gone. A
                // failed archival write must not strand the published successor.
                let _ = session_mgr.close_session(old_session);
            }
            self.post_queue_note(
                &task.id,
                "⏸ revoked while paused — queued for a free agent slot",
            );
            let _ = self.dispatch_queue();
            return Ok(Some(task));
        }

        let backend = safe_session_component(&self.resolve_backend(&task)?);
        let new_session_id = self.fresh_session_id(&backend);
        session_mgr.link_named_session(&task.id, &new_session_id, &task.title)?;
        if let Err(err) = self.thread_manager()?.post_with_origin(
            &task.id,
            MessageRole::System,
            MessageKind::Context,
            &format!(
                "Session {} was revoked. Wake immediately on a fresh session and continue from the current thread context.",
                expected_session.unwrap_or("none")
            ),
            None,
            vec![],
            Some("kanban".to_string()),
            Some("kanban".to_string()),
        ) {
            session_mgr.unlink_session(&new_session_id);
            return Err(err);
        }
        task.session = Some(new_session_id.clone());
        // A wake replaces the session of a run that is still the same run, so
        // the reviewer bounce count survives it — see `reset_auto_restart`.
        task.reset_auto_restart();
        self.claim_run_phase(&mut task)?;
        task.updated_at = timefmt::now();
        if let Err(err) = self.storage.save_task(&task) {
            session_mgr.unlink_session(&new_session_id);
            return Err(err);
        }
        if let Some(old_session) = expected_session {
            // Ownership has already moved and the old process is gone. A
            // failed archival write must not strand the published successor.
            let _ = session_mgr.close_session(old_session);
        }

        if self.auto_launch_enabled()?
            && !self.finish_launch(
                &new_session_id,
                self.launch_agent(&task.id, &new_session_id, false),
            )?
        {
            return Ok(None);
        }
        Ok(Some(task))
    }

    /// Allocate under the board lock; suffixing makes wall-clock repetition
    /// harmless and prevents an authority token from being overwritten.
    pub(crate) fn fresh_session_id(&self, backend: &str) -> String {
        let base = format!(
            "ses-{}-{}",
            backend,
            timefmt::now().format("%Y%m%d-%H%M%S-%6f")
        );
        let mut candidate = base.clone();
        let mut suffix = 2_u32;
        while self
            .session_manager()
            .sessions_dir
            .join(format!("{candidate}.yaml"))
            .exists()
        {
            candidate = format!("{base}-{suffix}");
            suffix += 1;
        }
        candidate
    }

    /// True when `session_id` is a closed session of this task and the task
    /// has already moved past it: landed in Review/Done, or handed to the
    /// bot reviewer (which runs on its own session). A revoked session whose
    /// successor still holds the task In Progress does not qualify.
    pub fn already_completed_by(&self, task: &Task, session_id: &str) -> bool {
        let finished = match task.status {
            TaskStatus::Review | TaskStatus::Done => true,
            TaskStatus::InProgress => {
                task.run_phase == Some(RunPhase::Review)
                    && task.session.as_deref() != Some(session_id)
            }
            _ => false,
        };
        finished
            && self
                .session_manager()
                .load_session(session_id)
                .is_some_and(|session| {
                    session.task_id == task.id && session.status != SessionStatus::Active
                })
    }

    pub(crate) fn require_current_agent_session(
        &self,
        task: &Task,
        session_id: &str,
    ) -> Result<()> {
        self.require_agent_session_in_status(task, session_id, TaskStatus::InProgress)
    }

    fn is_current_revert_session(&self, task: &Task, session_id: &str) -> bool {
        task.session.as_deref() == Some(session_id)
            && self
                .session_manager()
                .load_session(session_id)
                .is_some_and(|session| {
                    session.revert
                        && session.task_id == task.id
                        && session.status == SessionStatus::Active
                })
    }

    fn require_agent_session_in_status(
        &self,
        task: &Task,
        session_id: &str,
        status: TaskStatus,
    ) -> Result<()> {
        let valid = task.status == status
            && task.session.as_deref() == Some(session_id)
            && self
                .session_manager()
                .load_session(session_id)
                .is_some_and(|session| {
                    session.task_id == task.id && session.status == SessionStatus::Active
                });
        if valid {
            Ok(())
        } else {
            Err(KanbanError::Permission(format!(
                "Session {session_id} is no longer the active session of task {}",
                task.id
            )))
        }
    }

    pub fn suggest_improvement(
        &self,
        task_id: &str,
        suggestion: &str,
        source: &str,
        variants: Vec<String>,
    ) -> Result<Option<Task>> {
        let _guard = self.storage.lock()?;
        let Some((mut task, tm)) = self.load_task_and_prepare_thread(task_id)? else {
            return Ok(None);
        };

        tm.post(
            &task.id,
            role_for_source(source),
            MessageKind::Suggestion,
            suggestion,
            None,
            variants,
            Some(source.to_string()),
        )?;
        task.has_questions = tm.has_open_questions(&task.id)?;
        task.updated_at = timefmt::now();
        self.storage.save_task(&task)?;
        Ok(Some(task))
    }

    /// Quarantine a thread message: `status = rejected` so it is excluded
    /// from every future agent prompt and gathered context, while staying
    /// visible in the thread for audit. `Ok(None)` when the task or message
    /// doesn't exist.
    pub fn reject_message(&self, task_id: &str, msg_id: &str) -> Result<Option<Message>> {
        self.set_message_rejected(task_id, msg_id, true)
    }

    /// Undo [`Operations::reject_message`], restoring the message to `open`
    /// so it is fed back into the supply chain.
    pub fn unreject_message(&self, task_id: &str, msg_id: &str) -> Result<Option<Message>> {
        self.set_message_rejected(task_id, msg_id, false)
    }

    fn set_message_rejected(
        &self,
        task_id: &str,
        msg_id: &str,
        rejected: bool,
    ) -> Result<Option<Message>> {
        let _guard = self.storage.lock()?;
        let Some((_task, tm)) = self.load_task_and_prepare_thread(task_id)? else {
            return Ok(None);
        };
        if tm.get_message(task_id, msg_id)?.is_none() {
            return Ok(None);
        }
        let status = if rejected {
            MessageStatus::Rejected
        } else {
            MessageStatus::Open
        };
        Ok(Some(tm.resolve(task_id, msg_id, status)?))
    }

    /// Stash the human's in-progress typed answer on an open question (TUI
    /// draft persistence so a closed task reopen keeps the text). An empty
    /// `draft` clears the stored one.
    pub fn save_question_draft(
        &self,
        task_id: &str,
        msg_id: &str,
        draft: &str,
    ) -> Result<Option<Message>> {
        let _guard = self.storage.lock()?;
        let Some((_task, tm)) = self.load_task_and_prepare_thread(task_id)? else {
            return Ok(None);
        };
        if tm.get_message(task_id, msg_id)?.is_none() {
            return Ok(None);
        }
        Ok(Some(tm.set_draft(task_id, msg_id, draft)?))
    }

    pub fn list_open_messages(&self, task_id: &str) -> Result<Vec<Message>> {
        let _guard = self.storage.lock()?;
        let Some((task, tm)) = self.load_task_and_prepare_thread(task_id)? else {
            return Ok(Vec::new());
        };
        tm.open_messages(&task.id, None)
    }

    /// Suggestion messages of any status in a task's thread, for the board
    /// card counter, paired with the thread file stamp it was counted at.
    /// A `cached` result whose stamp still matches is returned as is, so a
    /// snapshot rebuild only re-parses threads that changed. Read-only and
    /// lock-free; an unreadable thread counts as zero rather than failing
    /// the whole board.
    pub fn suggestion_count(
        &self,
        task_id: &str,
        cached: Option<SuggestionCount>,
    ) -> Result<SuggestionCount> {
        Ok(Self::suggestion_count_in(
            &self.thread_manager()?,
            task_id,
            cached,
        ))
    }

    /// [`Self::suggestion_count`] against a given thread manager, so board
    /// loads can count from several threads at once.
    pub fn suggestion_count_in(
        tm: &ThreadManager,
        task_id: &str,
        cached: Option<SuggestionCount>,
    ) -> SuggestionCount {
        let stamp = tm.stamp(task_id);
        if let Some(cached) = cached.filter(|cached| cached.stamp == stamp) {
            return cached;
        }
        let count = match stamp {
            Some(_) => tm
                .messages_of_kind(task_id, MessageKind::Suggestion)
                .map(|messages| messages.len())
                .unwrap_or(0),
            None => 0,
        };
        SuggestionCount { stamp, count }
    }

    /// Earliest open question on a task, for board-card previews. Read-only:
    /// no lock and no legacy-thread migration, so it is cheap enough for
    /// snapshot building.
    pub fn first_open_question(&self, task_id: &str) -> Result<Option<Message>> {
        Ok(self
            .thread_manager()?
            .open_messages(task_id, Some(MessageKind::Question))?
            .into_iter()
            .next())
    }

    /// Post the question, then block until it is answered or the timeout
    /// expires (a timeout records a system answer so the agent never hangs).
    pub fn ask_and_wait(
        &self,
        task_id: &str,
        question: &str,
        session_id: Option<&str>,
        variants: Vec<String>,
        timeout: Option<i64>,
        poll_interval: Option<i64>,
    ) -> Result<Option<Message>> {
        let timeout = match timeout {
            Some(t) => t,
            None => self.config.get_threshold("question_wait_timeout")?,
        };
        let poll_interval = match poll_interval {
            Some(p) => p,
            None => self.config.get_threshold("question_poll_interval")?,
        };

        let (task, tm, message) = {
            let _guard = self.storage.lock()?;
            let Some((mut task, tm)) = self.load_task_and_prepare_thread(task_id)? else {
                return Ok(None);
            };
            self.refuse_questions(&task, MessageRole::Agent)?;
            if let Some(session_id) = session_id {
                self.require_current_agent_session(&task, session_id)?;
            }
            let message = tm.post(
                &task.id,
                MessageRole::Agent,
                MessageKind::Question,
                question,
                None,
                variants,
                Some("agent".to_string()),
            )?;
            task.has_questions = tm.has_open_questions(&task.id)?;
            task.updated_at = timefmt::now();
            if self.questions_go_to_review()? {
                task.status = TaskStatus::Review;
                task.review_unseen = true;
            }
            self.storage.save_task(&task)?;
            (task, tm, message)
        };
        self.notify_question(&task, question);
        self.auto_route_questions(&task.id);

        let session_mgr = self.session_manager();
        let started = Instant::now();
        loop {
            if let Some(session_id) = session_id {
                let _guard = self.storage.lock()?;
                let Some(task) = self.storage.load_task(task_id)? else {
                    return Ok(None);
                };
                self.require_current_agent_session(&task, session_id)?;
                session_mgr.heartbeat(session_id)?;
            }

            if let Some(current) = tm.get_message(&task.id, &message.id)?
                && current.status == MessageStatus::Answered
            {
                return Ok(Some(current));
            }

            if started.elapsed().as_secs() as i64 >= timeout {
                if let Some(current) = tm.get_message(&task.id, &message.id)?
                    && current.status == MessageStatus::Answered
                {
                    return Ok(Some(current));
                }
                let answered = tm.answer(
                    &task.id,
                    &message.id,
                    "(timeout - no answer received)",
                    MessageRole::System,
                )?;
                let _guard = self.storage.lock()?;
                if let Some(mut task) = self.storage.load_task(&task.id)? {
                    task.has_questions = tm.has_open_questions(&task.id)?;
                    task.updated_at = timefmt::now();
                    self.storage.save_task(&task)?;
                }
                return Ok(Some(answered));
            }

            std::thread::sleep(Duration::from_secs(poll_interval.max(0) as u64));
        }
    }

    // ------------------------------------------------------- review / rerun

    /// Clear the `review_unseen` notifier flag. Called when the user opens a
    /// task's detail, or when the TUI reaches the bottom of a completed task's
    /// thread: either act is the "I've seen it" signal. Returns true when the
    /// flag was set and is now cleared (a write happened).
    pub fn mark_review_seen(&self, task_id: &str) -> Result<bool> {
        // Every TUI open calls this; only a flagged task waits for the lock.
        if !self
            .storage
            .load_task(task_id)?
            .is_some_and(|task| task.review_unseen)
        {
            return Ok(false);
        }
        let _guard = self.storage.lock()?;
        let Some(mut task) = self.storage.load_task(task_id)? else {
            return Ok(false);
        };
        if !task.review_unseen {
            return Ok(false);
        }
        task.review_unseen = false;
        self.storage.save_task(&task)?;
        Ok(true)
    }

    /// Stash the human's review-edit notes in the per-task buffer. Folded into
    /// the thread and cleared on the next re-run — see [`Self::rerun_review_task`].
    pub fn set_review_edits(&self, task_id: &str, text: &str) -> Result<Option<Task>> {
        let _guard = self.storage.lock()?;
        let Some(mut task) = self.storage.load_task(task_id)? else {
            return Ok(None);
        };
        task.review_edits = text.to_string();
        task.updated_at = timefmt::now();
        self.storage.save_task(&task)?;
        Ok(Some(task))
    }

    /// Pin the folder (or file) holding the task's result so the human can
    /// open it from Review, or clear the pin with `None`. One path per task:
    /// a later pin, say from a rerun after review, replaces the earlier one.
    /// The path must exist. One inside the task's worktree or the work folder
    /// is stored relative to that checkout, so it keeps resolving in the work
    /// folder after landing removes the worktree.
    pub fn set_result_path(&self, task_id: &str, path: Option<&Path>) -> Result<Option<Task>> {
        let _guard = self.storage.lock()?;
        let Some(mut task) = self.storage.load_task(task_id)? else {
            return Ok(None);
        };
        task.result_path = match path {
            Some(path) => Some(self.pinnable_result_path(&task, path)?),
            None => None,
        };
        task.updated_at = timefmt::now();
        self.storage.save_task(&task)?;
        Ok(Some(task))
    }

    fn pinnable_result_path(&self, task: &Task, path: &Path) -> Result<String> {
        let resolved = fs::canonicalize(path).map_err(|err| {
            KanbanError::Invalid(format!("Result path {}: {err}", path.display()))
        })?;
        let checkouts = [
            self.task_worktree_path(task),
            Some(self.work_path().to_path_buf()),
        ];
        for root in checkouts.into_iter().flatten() {
            let Ok(root) = fs::canonicalize(&root) else {
                continue;
            };
            if let Ok(relative) = resolved.strip_prefix(&root) {
                let relative = relative.to_string_lossy();
                return Ok(if relative.is_empty() {
                    ".".to_string()
                } else {
                    relative.into_owned()
                });
            }
        }
        Ok(resolved.to_string_lossy().into_owned())
    }

    /// Where the task's pinned result is on disk now. A checkout-relative pin
    /// resolves in the task's worktree while it still holds the result (the
    /// agent's latest state before landing), else in the work folder.
    pub fn result_path(&self, task: &Task) -> Option<PathBuf> {
        let pinned = Path::new(task.result_path.as_deref()?);
        if pinned.is_absolute() {
            return Some(pinned.to_path_buf());
        }
        if let Some(candidate) = self
            .task_worktree_path(task)
            .map(|worktree| worktree.join(pinned))
            .filter(|candidate| candidate.exists())
        {
            return Some(candidate);
        }
        Some(self.work_path().join(pinned))
    }

    /// Fold the pending review-edits buffer into the thread as a permanent
    /// `review_edit` message, clear it, and relaunch the agent. With
    /// [`RunMode::Queued`] (the default everywhere) no agent launches: the
    /// task lands In Progress with run phase Queued for the dispatcher.
    pub fn rerun_review_task(
        &self,
        task_id: &str,
        session_id: Option<&str>,
        mode: RunMode,
    ) -> Result<Option<Task>> {
        if crate::core::sync::control::request(self.data_root(), task_id, "rerun")? {
            return self.get_task(task_id);
        }
        self.cancel_live_subagents(task_id, &format!("parent {task_id} re-run"))?;
        if mode == RunMode::Queued {
            return self.queue_run(task_id);
        }
        if crate::cli::serve::runner_action(self.data_root(), task_id, false)?.is_some() {
            return self.get_task(task_id);
        }
        if let Some(session_id) = session_id {
            SessionManager::validate_session_id(session_id)?;
        }
        let (task, session_id) = {
            let _guard = self.storage.lock()?;
            let Some(mut task) = self.storage.load_task(task_id)? else {
                return Ok(None);
            };
            self.fold_review_edits(&mut task)?;

            let backend = self.resolve_backend(&task)?;
            let session_id = match session_id {
                Some(s) => s.to_string(),
                None => format!("ses-{}-{}", backend, timefmt::now().format("%Y%m%d-%H%M%S")),
            };
            task.review_edits = String::new();
            task.session = Some(session_id.clone());
            task.reset_human_restart();
            task.review_unseen = false;
            task.status = TaskStatus::InProgress;
            task.updated_at = timefmt::now();
            self.storage.save_task(&task)?;
            self.session_manager()
                .link_named_session(&task.id, &session_id, &task.title)?;
            (task, session_id)
        };

        if self.auto_launch_enabled()? {
            match self.finish_launch(&session_id, self.launch_agent(&task.id, &session_id, false)) {
                Ok(true) => {}
                failed => {
                    let _guard = self.storage.lock()?;
                    if let Some(mut current) = self.storage.load_task(&task.id)? {
                        current.status = TaskStatus::Review;
                        current.updated_at = timefmt::now();
                        self.storage.save_task(&current)?;
                    }
                    failed?;
                    return Ok(None);
                }
            }
        }
        Ok(Some(task))
    }

    /// Move a stalled or questioned in-progress task to a fresh agent
    /// session. With [`RunMode::Queued`] the old session is still closed but
    /// no new one launches: the task waits in the queue and the dispatcher
    /// starts the run.
    pub fn rerun_in_progress_task(
        &self,
        task_id: &str,
        session_id: Option<&str>,
        mode: RunMode,
    ) -> Result<Option<Task>> {
        if crate::core::sync::control::request(self.data_root(), task_id, "rerun")? {
            return self.get_task(task_id);
        }
        if let Some(session_id) = session_id {
            SessionManager::validate_session_id(session_id)?;
        }
        self.cancel_live_subagents(task_id, &format!("parent {task_id} re-run"))?;
        let session_mgr = self.session_manager();
        let queued = mode == RunMode::Queued;
        let (task, session_id) = {
            let _guard = self.storage.lock()?;
            let Some(mut task) = self.storage.load_task(task_id)? else {
                return Ok(None);
            };
            if task.status != TaskStatus::InProgress {
                return Ok(None);
            }

            let tm = self.thread_manager()?;
            let old_session_id = task.session.clone();
            let has_open_questions = task.has_questions || tm.has_open_questions(&task.id)?;
            let session_running = old_session_id
                .as_deref()
                .is_some_and(|s| session_mgr.is_session_active(s));
            if session_running && !has_open_questions {
                return Ok(None);
            }
            if old_session_id.is_none() && !has_open_questions {
                return Ok(None);
            }

            let new_session_note = if queued {
                "queued — the dispatcher starts it".to_string()
            } else {
                let backend = self.resolve_backend(&task)?;
                match session_id {
                    Some(s) => s.to_string(),
                    None => {
                        format!("ses-{}-{}", backend, timefmt::now().format("%Y%m%d-%H%M%S"))
                    }
                }
            };
            if let Some(old) = old_session_id.as_deref() {
                session_mgr.crash_session(old)?;
            }
            let reason = if has_open_questions {
                "open questions"
            } else {
                "stalled session"
            };
            tm.post(
                &task.id,
                MessageRole::System,
                MessageKind::System,
                &format!(
                    "Task was re-run from In Progress.\nReason: {}\nPrevious session: {}\nNew session: {}",
                    reason,
                    old_session_id.as_deref().unwrap_or("none"),
                    new_session_note
                ),
                None,
                vec![],
                Some("kanban".to_string()),
            )?;

            // Re-running a stranded In Progress session continues the same
            // attempt on a fresh session; the reviewer bounce count is not
            // part of what went wrong, so it is not cleared here.
            task.reset_auto_restart();
            if queued {
                // A queued run owns no session; the dispatcher mints one
                // when it starts the task.
                task.session = None;
                stats::record_enter(
                    &self.storage.project_path,
                    &task.id,
                    stats::Phase::Queued,
                    &stats::Tags::default(),
                );
                task.run_phase = Some(RunPhase::Queued);
            } else {
                task.session = Some(new_session_note.clone());
                self.claim_run_phase(&mut task)?;
            }
            task.has_questions = tm.has_open_questions(&task.id)?;
            task.updated_at = timefmt::now();
            self.storage.save_task(&task)?;
            if !queued {
                session_mgr.link_named_session(&task.id, &new_session_note, &task.title)?;
            }
            (task, new_session_note)
        };

        if queued {
            self.post_queue_note(&task.id, "⏸ queued — waiting for a free agent slot");
            return Ok(Some(task));
        }

        if self.auto_launch_enabled()?
            && !self.finish_launch(&session_id, self.launch_agent(&task.id, &session_id, false))?
        {
            return Ok(None);
        }
        Ok(Some(task))
    }

    // --------------------------------------------------------------- launch

    pub(crate) fn auto_launch_enabled(&self) -> Result<bool> {
        Ok(self
            .config
            .load()?
            .auto_launch
            .get("enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(true))
    }

    /// Backend key for a task: its `agent_backend`, else the configured
    /// default, falling back to `opencode` for unknown backends.
    pub fn resolve_backend(&self, task: &Task) -> Result<String> {
        Ok(resolve_launch_settings(&self.config.load()?, task)?.backend)
    }

    /// Configured opencode agent personas selectable per task (opencode-only).
    pub fn opencode_agent_options(&self) -> Result<Vec<String>> {
        let config = self.config.load()?;
        Ok(config
            .agents
            .get("opencode")
            .and_then(|v| v.get("agent_options"))
            .and_then(|v| v.as_sequence())
            .map(|seq| {
                seq.iter()
                    .filter_map(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default())
    }

    pub(crate) fn launch_agent(
        &self,
        task_id: &str,
        session_id: &str,
        revert: bool,
    ) -> Result<bool> {
        let Some(task) = self.storage.load_task(task_id)? else {
            return Err(KanbanError::Invalid(format!(
                "Task {task_id} not found. Agent not started."
            )));
        };
        crate::core::runner_failure::clear(self.data_root(), task_id)?;
        let mut task = task;
        task.run_failure = None;
        if !self.work_path().is_dir() {
            let code = crate::core::runner_failure::REPO_MISSING;
            let message = "нет клона или снапшота; можно перезапустить на другом узле";
            crate::core::runner_failure::record(self.data_root(), task_id, code, message)?;
            return Err(KanbanError::Invalid(format!("{code}: {message}")));
        }
        let task = self.record_launch_settings(task)?;
        let task = self.prepare_worktree(task)?;
        // Owned so `roots` can borrow the worktree path for its lifetime.
        let worktree = self.task_worktree_path(&task);
        let roots = match &worktree {
            Some(path) => Roots::new(self.data_root(), path, self.project_id.as_deref())
                .with_global_file(self.config.global_file()),
            None => self.roots(),
        };
        self.log_launch_step(&roots, &task, session_id, revert);
        match self.launcher.launch(roots, &task, session_id, revert) {
            Ok(started) => Ok(started),
            Err(err) => {
                self.log_launch_failure(&task, session_id, &err.to_string());
                if err
                    .to_string()
                    .contains(crate::core::runner_failure::BACKEND_MISSING)
                {
                    crate::core::runner_failure::record(
                        self.data_root(),
                        task_id,
                        crate::core::runner_failure::BACKEND_MISSING,
                        &format!("{err}; можно перезапустить на другом узле"),
                    )?;
                }
                Err(err)
            }
        }
    }

    /// The task's isolated checkout, when it exists on disk.
    pub(crate) fn task_worktree_path(&self, task: &Task) -> Option<PathBuf> {
        let rel = task.worktree.as_deref()?;
        let path = self.storage.worktrees_dir.join(rel);
        path.is_dir().then_some(path)
    }

    fn has_git_project_changes(&self, task: &Task) -> bool {
        let Some(base) = task.base_commit.as_deref() else {
            return false;
        };
        if let Some(worktree) = self
            .task_worktree_path(task)
            .filter(|path| path.join(".git").is_file())
        {
            return vcs::has_project_changes(&worktree, base, task.review_tree.as_deref());
        }
        task.branch
            .as_deref()
            .is_some_and(|branch| vcs::project_commits_differ(self.work_path(), base, branch))
    }

    /// Where a task's agent-side processes run: its worktree when isolated,
    /// else the shared work folder.
    pub(crate) fn task_cwd(&self, task_id: &str) -> PathBuf {
        self.storage
            .load_task(task_id)
            .ok()
            .flatten()
            .and_then(|task| self.task_worktree_path(&task))
            .unwrap_or_else(|| self.work_path().to_path_buf())
    }

    /// Create the task's isolated checkout before its agent launches (TASK-236).
    /// Nothing happens unless `orchestration.isolation` is on, the board is a
    /// registered project (agent callbacks resolve via `KANBAN_PROJECT`, which
    /// a worktree outside the repo cannot provide by path), and the work
    /// folder is a git repo new enough for isolation. When the task already
    /// carries a worktree it is reused as-is, so re-runs continue the same
    /// branch. `mode: auto` falls back to the shared folder with an audit
    /// note when isolation is unavailable; `mode: required` refuses the
    /// launch.
    ///
    /// The integration snapshot chains under the board lock: parent = the
    /// configured integration ref's current tip, or HEAD on the first task —
    /// so two tasks starting at once get strictly-descendant bases and their
    /// merge-base is the shared snapshot, not committed HEAD.
    fn prepare_worktree(&self, task: Task) -> Result<Task> {
        let mut iso = self.config.get_orchestration()?.isolation;
        // A received code clone is a shared seed, never an agent's checkout.
        if crate::core::code::managed_clone(self.data_root(), self.work_path())? {
            iso.mode = IsolationMode::Required;
        }
        if task.continue_from.is_some() {
            iso.mode = IsolationMode::Required;
        }
        if iso.mode == IsolationMode::Off {
            return Ok(task);
        }
        if task
            .worktree
            .as_deref()
            .is_some_and(|rel| self.storage.worktrees_dir.join(rel).is_dir())
            && (task.continue_from.is_none() || task.continue_from == task.base_commit)
        {
            return Ok(task);
        }
        match self.create_worktree(&task, &iso) {
            Ok(updated) => Ok(updated),
            Err(reason) => {
                if iso.mode == IsolationMode::Required {
                    return Err(KanbanError::Invalid(format!(
                        "worktree isolation is required but unavailable: {reason}"
                    )));
                }
                self.post_queue_note(
                    &task.id,
                    &format!(
                        "⚠ worktree isolation unavailable ({reason}) — running in the shared folder"
                    ),
                );
                Ok(task)
            }
        }
    }

    /// The availability gate plus the actual snapshot + `worktree add`. The
    /// `Err` payload is a human-readable unavailability reason. Everything
    /// from reading the integration ref to saving the task fields holds the
    /// board lock, so two tasks starting at once chain their snapshots
    /// instead of racing sibling ones.
    fn create_worktree(
        &self,
        task: &Task,
        iso: &IsolationSettings,
    ) -> std::result::Result<Task, String> {
        if self.project_id.is_none() {
            return Err("project not registered".to_string());
        }
        let repo =
            vcs::detect(self.work_path()).ok_or_else(|| "not a git repository".to_string())?;
        if !repo.has_commits().map_err(|e| e.to_string())? {
            return Err("unborn HEAD (no commits yet)".to_string());
        }

        let _guard = self.storage.lock().map_err(|e| e.to_string())?;
        let base = self
            .isolation_base_commit(&repo, task, iso)
            .map_err(|e| e.to_string())?;
        // A task renumbered by sync may still hold this id's worktree/branch.
        let held = || -> Result<bool> {
            Ok(self.storage.list_tasks(None)?.iter().any(|other| {
                other.id != task.id
                    && (other.worktree.as_deref() == Some(task.id.as_str())
                        || other.branch.as_deref()
                            == Some(format!("{}{}", iso.branch_prefix, task.id).as_str()))
            }))
        };
        let rel = if task.continue_from.is_some() {
            format!(
                "{}-continue-{}",
                task.id,
                chrono::Utc::now().format("%Y%m%d%H%M%S%9f")
            )
        } else if held().map_err(|e| e.to_string())? {
            format!(
                "{}-{}",
                task.id,
                chrono::Utc::now().format("%Y%m%d%H%M%S%9f")
            )
        } else {
            task.id.clone()
        };
        let branch = format!("{}{}", iso.branch_prefix, rel);
        let path = self.storage.worktrees_dir.join(&rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        repo.add_worktree(&path, &branch, &base)
            .map_err(|e| format!("git worktree add failed: {e}"))?;

        let Some(mut current) = self
            .storage
            .load_task(&task.id)
            .map_err(|e| e.to_string())?
        else {
            return Err(format!("task {} vanished during launch", task.id));
        };
        if let Some(repo) = vcs::detect(self.work_path()) {
            repo.delete_local_refs(&[vcs::review_tree_ref(&task.id)])
                .map_err(|e| e.to_string())?;
        }
        current.worktree = Some(rel);
        current.branch = Some(branch);
        current.base_commit = Some(base.as_str().to_string());
        current.review_tree = None;
        current.updated_at = timefmt::now();
        self.storage
            .save_task(&current)
            .map_err(|e| e.to_string())?;
        if crate::core::code::managed_clone(self.data_root(), self.work_path())
            .map_err(|e| e.to_string())?
        {
            let published = (|| {
                let Some(root) = crate::core::sync::store_for_board(self.data_root()) else {
                    return Ok(());
                };
                // Serve's sync timer pushes; only a store without one pushes here.
                if crate::core::sync::enabled(root) {
                    return crate::core::code::queue_publish(self.data_root());
                }
                let Some(project) = self
                    .project_id
                    .as_deref()
                    .map(|id| crate::core::project::ProjectStore::at(root).get(id))
                    .transpose()?
                    .flatten()
                else {
                    return Ok(());
                };
                if let Some(remote) = crate::core::code::publication_remote(root, &project)? {
                    repo.publish_code(&remote)?;
                }
                Ok::<(), KanbanError>(())
            })();
            if let Err(error) = published {
                self.post_queue_note(&task.id, &format!("Code publication pending: {error}"));
            }
        }
        self.post_queue_note(
            &task.id,
            &format!(
                "⑂ isolated checkout {} on {} (base {})",
                path.display(),
                current.branch.as_deref().unwrap_or("-"),
                base.as_str()
            ),
        );
        Ok(current)
    }

    /// The commit a task branch starts from. `seed: live` snapshots the dirty
    /// work folder onto the integration chain (parent = the ref's tip, or
    /// HEAD the first time) and advances the ref; `seed: head` branches from
    /// committed HEAD and touches no ref.
    fn isolation_base_commit(
        &self,
        repo: &vcs::GitRepo,
        task: &Task,
        iso: &IsolationSettings,
    ) -> Result<vcs::Oid> {
        if let Some(seed) = task.continue_from.as_deref() {
            if !matches!(seed.len(), 40 | 64) || !seed.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(KanbanError::Invalid("Invalid WIP object id".into()));
            }
            let commit = format!("{seed}^{{commit}}");
            if repo.read_ref(&commit)?.is_none() {
                let root = crate::core::sync::store_for_board(self.data_root())
                    .ok_or_else(|| KanbanError::Invalid("not a synchronized board".into()))?;
                let project = crate::core::project::ProjectStore::at(root)
                    .get(self.project_id.as_deref().unwrap_or(""))?
                    .ok_or_else(|| KanbanError::Invalid("project missing".into()))?;
                let remote = crate::core::code::publication_remote(root, &project)?
                    .ok_or_else(|| KanbanError::Invalid("SYNC_NO_REMOTE".into()))?;
                repo.fetch_run(&remote, &crate::core::wip::reference(&task.id))?;
            }
            return repo
                .read_ref(&commit)?
                .ok_or_else(|| KanbanError::Invalid("Published WIP object missing".into()));
        }
        // A subagent started `--from-parent` branches from the snapshot of
        // its parent's worktree taken at spawn time.
        if let Some(seed) = task.seed_commit.as_deref() {
            return repo
                .read_ref(&format!("{seed}^{{commit}}"))?
                .ok_or_else(|| KanbanError::Invalid(format!("seed commit {seed} is missing")));
        }
        match iso.seed {
            IsolationSeed::Head => repo.head_oid(),
            IsolationSeed::Live => {
                if crate::core::code::managed_clone(self.data_root(), self.work_path())? {
                    if let Some(tip) = repo.read_ref(&iso.integration_ref)? {
                        return Ok(tip);
                    }
                }
                let parent = repo
                    .read_ref(&iso.integration_ref)?
                    .map(|oid| oid.as_str().to_string())
                    .unwrap_or_else(|| "HEAD".to_string());
                let message = format!("kanban: live snapshot before {}", task.id);
                let snap = repo.snapshot(&parent, &message)?;
                repo.set_ref(&iso.integration_ref, &snap)?;
                Ok(snap)
            }
        }
    }

    fn replicate_completed_code(&self, task_id: &str) {
        if let Some(root) = crate::core::sync::store_for_board(self.data_root())
            && let Err(error) = crate::core::code::reconcile(root)
        {
            self.post_queue_note(task_id, &format!("Code publication pending: {error}"));
        }
    }

    /// Landing entry for the move to human Review (TASK-248): merge the
    /// task's branch into the work folder without ever committing on the
    /// user's branch or staging anything. Runs under the board lock held by
    /// the caller, so two tasks landing at once serialize against the same
    /// integration tip. Every failure is reported on the thread and defers
    /// the landing; it never blocks the move to Review. Returns true when a
    /// conflicted landing must auto-dispatch a resolver run (`on_conflict:
    /// resolver`) — the caller does that after releasing the board lock.
    fn land_on_review(&self, task: &mut Task) -> bool {
        if let Err(error) = crate::core::code::seal_run(self.data_root(), self.work_path(), task) {
            task.integration = IntegrationState::Pending;
            self.post_queue_note(&task.id, &format!("Code publication pending: {error}"));
            return false;
        }
        if crate::core::code::duplicate_run(self.data_root(), &task.id).unwrap_or(false) {
            task.run_duplicate = true;
            task.integration = IntegrationState::Pending;
            return false;
        }
        if task.branch.is_none() || task.worktree.is_none() {
            return false;
        }
        let iso = match self.config.get_orchestration() {
            Ok(orch) => orch.isolation.clone(),
            Err(err) => {
                self.post_queue_note(
                    &task.id,
                    &format!("⚠ landing deferred: config unavailable ({err})"),
                );
                return false;
            }
        };
        if iso.land == IsolationLand::Manual {
            task.integration = IntegrationState::Pending;
            self.post_queue_note(
                &task.id,
                &format!(
                    "⑂ branch {} ready — land it with \"kanban integrate {}\"",
                    task.branch.as_deref().unwrap_or("-"),
                    task.id
                ),
            );
            return false;
        }
        match self.land_task_branch(task) {
            Ok(LandOutcome::Conflict { .. }) => {
                self.resolver_wanted(task, iso.on_conflict == IsolationOnConflict::Resolver)
            }
            Ok(_) => false,
            Err(err) => {
                self.post_queue_note(
                    &task.id,
                    &format!(
                        "⚠ landing deferred: {err} — run \"kanban integrate {}\"",
                        task.id
                    ),
                );
                false
            }
        }
    }

    /// Auto-dispatch the resolver run for a conflicted landing
    /// (`on_conflict: resolver`): [`Self::rerun_review_task`] folds the
    /// conflict report into the thread and relaunches the agent on a fresh
    /// session. Must be called with no board lock held.
    pub(crate) fn dispatch_resolver(&self, task_id: &str) {
        // The re-run resets the human-restart counters, the resolver budget
        // with them; this run is automatic, so it is counted afterwards.
        let spent = self
            .storage
            .load_task(task_id)
            .ok()
            .flatten()
            .map_or(0, |task| task.resolver_runs);
        let result = self.rerun_review_task(task_id, None, RunMode::Immediate);
        if let Ok(_guard) = self.storage.lock()
            && let Ok(Some(mut task)) = self.storage.load_task(task_id)
        {
            task.resolver_runs = spent.saturating_add(1);
            let _ = self.storage.save_task(&task);
        }
        if let Err(err) = result {
            self.post_queue_note(
                task_id,
                &format!(
                    "⚠ resolver dispatch failed: {err} — the conflict report is \
                     in the review edits"
                ),
            );
        }
    }

    /// The landing sequence (steps 1–5 of TASK-248). The caller holds the
    /// board lock. Git-level problems come back as [`LandOutcome::Deferred`]
    /// with the reason already on the thread; board-level errors (config)
    /// propagate.
    fn land_task_branch(&self, task: &mut Task) -> Result<LandOutcome> {
        let Some(branch) = &task.branch else {
            return Ok(LandOutcome::NotIsolated);
        };
        let wt_path = task
            .worktree
            .as_ref()
            .map(|rel| self.storage.worktrees_dir.join(rel));
        if wt_path.as_ref().is_some_and(|path| !path.is_dir()) {
            return Ok(self.defer_landing(task, "the isolated worktree directory is gone"));
        }
        let Some(repo) = vcs::detect(self.work_path()) else {
            return Ok(self.defer_landing(task, "the work folder is no longer a git repository"));
        };
        let iso = self.config.get_orchestration()?.isolation.clone();
        let committed = match &wt_path {
            Some(path) => repo.commit_all(
                path,
                &format!("kanban: {} uncommitted work at landing", task.id),
            ),
            None => Ok(None),
        };
        let tip = match committed {
            Ok(Some(oid)) => oid,
            Ok(None) => match repo.read_ref(branch)? {
                Some(oid) => oid,
                None => {
                    return Ok(self.defer_landing(task, &format!("branch {branch} does not exist")));
                }
            },
            Err(err) => return Ok(self.defer_landing(task, &format!("commit failed: {err}"))),
        };

        // 2. W = the human's work folder right now (dirty files included),
        //    parented on the integration tip so concurrent lands chain.
        let parent = repo
            .read_ref(&iso.integration_ref)?
            .map(|oid| oid.as_str().to_string())
            .unwrap_or_else(|| "HEAD".to_string());
        let w = match repo.snapshot(
            &parent,
            &format!("kanban: work folder snapshot before landing {}", task.id),
        ) {
            Ok(oid) => oid,
            Err(err) => return Ok(self.defer_landing(task, &format!("snapshot failed: {err}"))),
        };

        // 3. Preflight the merge in the object database; nothing is written.
        let pre = match repo.preflight(&w, branch) {
            Ok(pre) => pre,
            Err(err) => {
                return Ok(self.defer_landing(task, &format!("merge preflight failed: {err}")));
            }
        };

        match pre {
            vcs::Preflight::Clean { tree } => {
                // 4. Write only the differing paths as unstaged changes
                //    (race-guarded), then advance the integration ref to a
                //    commit of the merged tree with parents [integration,
                //    task branch]. Never on the user's branch.
                let changed = match repo.materialize(&w, &tree) {
                    Ok(changed) => changed,
                    Err(err) => return Ok(self.defer_landing(task, &err.to_string())),
                };
                let old = repo.read_ref(&iso.integration_ref)?;
                let mut parents: Vec<String> = Vec::new();
                if let Some(old) = old {
                    parents.push(old.as_str().to_string());
                }
                parents.push(tip.as_str().to_string());
                let parent_refs: Vec<&str> = parents.iter().map(String::as_str).collect();
                let land = match repo.commit_tree(
                    &tree,
                    &parent_refs,
                    &format!("kanban: land {}", task.id),
                ) {
                    Ok(oid) => oid,
                    Err(err) => {
                        return Ok(self.defer_landing(
                            task,
                            &format!("creating the integration commit failed: {err}"),
                        ));
                    }
                };
                if let Err(err) = repo.set_ref(&iso.integration_ref, &land) {
                    return Ok(self.defer_landing(
                        task,
                        &format!("advancing the integration ref failed: {err}"),
                    ));
                }
                task.integration = IntegrationState::Landed;
                task.resolver_runs = 0;
                task.landing_pending = None;
                let files = changed
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                self.post_queue_note(
                    &task.id,
                    &format!(
                        "⇩ landed {branch} into the work folder ({} path(s): {files}) — \
                         unstaged changes only, integration at {land}",
                        changed.len()
                    ),
                );
                if wt_path.is_some() && !task.run_duplicate {
                    self.cleanup_after_land(task, &iso, true);
                }
                Ok(LandOutcome::Landed { changed })
            }
            vcs::Preflight::Conflict { paths, stages } => {
                self.enter_conflict_mode();
                let Some(wt_path) = &wt_path else {
                    task.integration = IntegrationState::Conflict;
                    return Ok(LandOutcome::Conflict { paths });
                };
                // 5. Nothing was written anywhere. The human side is merged
                //    INTO the task's own worktree, so the conflict markers
                //    appear only in that isolated checkout (work_path stays
                //    untouched), and the resolution is routed through the
                //    review-edits buffer (TASK-249): the human edits the text
                //    and re-dispatches, or — with `on_conflict: resolver` —
                //    a resolver run is dispatched immediately.
                task.integration = IntegrationState::Conflict;
                let merged = repo.merge_into_worktree(wt_path, w.as_str());
                // Advance the integration ref to W, so the next landing
                // snapshots on top of it. Without this the next snapshot is
                // parented on the pre-conflict integration tip again, the
                // merge base never reaches W, and the human's work-folder
                // edit keeps conflicting with the resolution — the
                // resolve-in-the-worktree-then-`done` loop the conflict
                // report describes could never converge. W is a
                // fast-forward of the ref (it was snapshotted on it) and
                // carries only the work folder's own state, so no task's
                // landed work is touched and no unlanded branch becomes an
                // ancestor of the ref.
                if let Err(err) = repo.set_ref(&iso.integration_ref, &w) {
                    self.post_queue_note(
                        &task.id,
                        &format!(
                            "⚠ could not record the conflict snapshot on {} ({err}) — \
                             resolve in the worktree and re-run \"kanban integrate {}\"",
                            iso.integration_ref, task.id
                        ),
                    );
                }
                task.review_edits = self.conflict_report(task, wt_path, &stages, &merged);
                let list = paths.join(", ");
                let tail = match iso.on_conflict {
                    IsolationOnConflict::Resolver => "; resolver run dispatched",
                    IsolationOnConflict::Review => "; conflict report is in the review edits",
                };
                self.post_queue_note(
                    &task.id,
                    &format!(
                        "⇩ merge conflict landing {branch}: {list} — work folder untouched{tail}"
                    ),
                );
                Ok(LandOutcome::Conflict { paths })
            }
        }
    }

    /// The structured conflict report routed through the review-edits buffer
    /// (TASK-249): the conflicting paths with all three versions as blob ids,
    /// the base commit the task started from, where the isolated checkout
    /// lives, and the instruction to resolve there and finish with
    /// `kanban done` — which re-runs the landing.
    fn conflict_report(
        &self,
        task: &Task,
        wt_path: &Path,
        stages: &[vcs::Stage],
        merged: &Result<()>,
    ) -> String {
        let mut text = format!(
            "Merge conflict: landing {} into the work folder conflicts with the \
             current work-folder state; nothing was written to the work folder.\n\n\
             Conflicting paths (`git cat-file blob <id>` prints a version):\n",
            task.branch.as_deref().unwrap_or("-"),
        );
        let mut current = String::new();
        for stage in stages {
            if stage.path != current {
                current = stage.path.clone();
                text.push_str(&format!("- {}\n", stage.path));
            }
            let label = match stage.stage {
                1 => "base   (stage 1)".to_string(),
                2 => "ours   (stage 2, work folder)".to_string(),
                _ => "theirs (stage 3, task branch)".to_string(),
            };
            text.push_str(&format!("  {label}: {}\n", stage.oid));
        }
        text.push_str(&format!(
            "\nTask base commit: {}\nWorktree: {}\n\n",
            task.base_commit.as_deref().unwrap_or("unknown"),
            wt_path.display(),
        ));
        match merged {
            Ok(()) => text.push_str(
                "The work-folder side is already merged into the worktree, so the \
                 conflict markers are in that isolated checkout: run `git status` \
                 there, resolve every conflicted file, and commit.\n",
            ),
            Err(err) => text.push_str(&format!(
                "The automatic merge into the worktree failed ({err}); resolve the \
                 conflicting paths above in the worktree by hand.\n",
            )),
        }
        text.push_str(&format!(
            "Then finish with\n\n    kanban done {} --session <session> --agent\n\n\
             done re-runs the landing; a clean merge writes the resolution into \
             the work folder and cleans up the worktree.\n",
            task.id
        ));
        text
    }

    /// Record a landing failure on the thread and return [`LandOutcome::Deferred`].
    fn defer_landing(&self, task: &Task, reason: &str) -> LandOutcome {
        self.post_queue_note(
            &task.id,
            &format!(
                "⚠ landing deferred: {reason} — nothing was written; \
                 run \"kanban integrate {}\" once resolved",
                task.id
            ),
        );
        LandOutcome::Deferred(reason.to_string())
    }

    /// Default post-landing cleanup (`cleanup: on_land`): remove the
    /// isolated checkout and the task branch through the shared
    /// [`Self::clear_task_worktree`], keeping the landed gate — the branch
    /// was just merged into the integration ref, so the gate passing is the
    /// sanity check.
    fn cleanup_after_land(&self, task: &mut Task, iso: &IsolationSettings, defer_in_cwd: bool) {
        if iso.cleanup != IsolationCleanup::OnLand {
            return;
        }
        // `kanban done` run by the agent's own shell from inside the
        // worktree: deleting it now would pull the cwd out from under that
        // shell (`getcwd: No such file or directory`, a spurious non-zero
        // exit after a successful landing). The task stays Landed with its
        // worktree set; `agent-exit` finishes the cleanup.
        if defer_in_cwd
            && let Some(rel) = &task.worktree
            && cwd_within(&self.storage.worktrees_dir.join(rel))
        {
            self.post_queue_note(
                &task.id,
                "🧹 landed — worktree removal deferred until the agent session exits",
            );
            return;
        }
        let had_isolation = task.worktree.is_some() || task.branch.is_some();
        let problems = self.clear_task_worktree(task, false);
        if !problems.is_empty() {
            // Kept on the task, not in this process: every TUI and the
            // daemon sweep the board, and each new process would otherwise
            // retry at once. The note itself is deduped by the thread, so a
            // failure that needs a human (an unmerged branch) is posted once
            // instead of on every retry.
            let retry_secs = self
                .config
                .get_threshold("deferred_cleanup_retry_interval")
                .unwrap_or(super::config::DEFAULT_DEFERRED_CLEANUP_RETRY_SECS);
            let retry = chrono::Duration::try_seconds(retry_secs.max(1)).unwrap_or_else(|| {
                chrono::Duration::seconds(super::config::DEFAULT_DEFERRED_CLEANUP_RETRY_SECS)
            });
            task.cleanup_retry_at = Some(timefmt::now() + retry);
            let note = format!("⚠ landing cleanup failed: {}", problems.join("; "));
            self.post_queue_note(&task.id, &note);
        } else {
            task.cleanup_retry_at = None;
            if had_isolation && task.worktree.is_none() {
                self.post_queue_note(&task.id, "🧹 landed — isolated worktree and branch removed");
            }
        }
    }

    /// Finish a post-landing cleanup that `kanban done` deferred because it
    /// ran from inside the worktree. Called once the agent process exited, so
    /// nothing is left standing in the checkout. Best effort.
    fn finish_deferred_cleanup(&self, task_id: &str) {
        let Ok(orch) = self.config.get_orchestration() else {
            return;
        };
        let Ok(_guard) = self.storage.lock() else {
            return;
        };
        let Ok(Some(mut task)) = self.storage.load_task(task_id) else {
            return;
        };
        if !self.awaits_deferred_cleanup(&task) {
            return;
        }
        let retry_at = task.cleanup_retry_at;
        self.cleanup_after_land(&mut task, &orch.isolation, false);
        if task.worktree.is_none() || task.cleanup_retry_at != retry_at {
            let _ = self.storage.save_task(&task);
        }
    }

    /// A Landed task that still holds its worktree and has no active
    /// session: the shape a deferred post-landing cleanup leaves behind.
    fn awaits_deferred_cleanup(&self, task: &Task) -> bool {
        task.integration == IntegrationState::Landed
            && task.worktree.is_some()
            && !task
                .session
                .as_deref()
                .is_some_and(|s| self.session_manager().is_session_active(s))
    }

    /// Whether the persisted cleanup retry deadline is still in the future.
    /// A pause prevents every pump process from retrying the same stuck
    /// cleanup and rewriting its failure note on every tick.
    fn deferred_cleanup_backing_off(task: &Task) -> bool {
        task.cleanup_retry_at
            .is_some_and(|retry_at| timefmt::now() < retry_at)
    }

    /// Daemon-tick sweep for deferred post-landing cleanups that no
    /// `agent-exit` will finish (a session not started through the launch
    /// wrapper). `kanban done` closes the session before its shell exits, so
    /// a closed session alone does not prove the checkout is free: a
    /// worktree is only removed once no process has its cwd inside it.
    /// Where that cannot be checked (no `/proc`), the sweep does nothing and
    /// the Done move still clears the worktree. Returns the swept task ids.
    pub fn sweep_deferred_cleanups(&self) -> Result<Vec<String>> {
        let orch = self.config.get_orchestration()?;
        if orch.isolation.cleanup != IsolationCleanup::OnLand {
            return Ok(Vec::new());
        }
        let _guard = self.storage.lock()?;
        let mut swept = Vec::new();
        // Read `/proc` once per sweep, and only when some task needs it.
        let mut cwds: Option<Option<Vec<PathBuf>>> = None;
        for mut task in self.storage.list_unarchived_tasks()? {
            if Self::deferred_cleanup_backing_off(&task) || !self.awaits_deferred_cleanup(&task) {
                continue;
            }
            let Some(rel) = task.worktree.clone() else {
                continue;
            };
            let cwds = cwds.get_or_insert_with(process_cwds);
            if any_cwd_within(cwds.as_deref(), &self.storage.worktrees_dir.join(rel)) != Some(false)
            {
                continue;
            }
            self.cleanup_after_land(&mut task, &orch.isolation, false);
            self.storage.save_task(&task)?;
            if task.worktree.is_none() {
                swept.push(task.id);
            }
        }
        Ok(swept)
    }

    /// Land a received Review branch without creating or checking out a worktree.
    pub fn integrate_received(
        &self,
        task_id: &str,
        branch: &str,
    ) -> Result<Option<(Task, LandOutcome)>> {
        let _guard = self.storage.lock()?;
        let Some(mut task) = self.storage.load_task(task_id)? else {
            return Ok(None);
        };
        if task.status != TaskStatus::Review {
            return Err(KanbanError::Invalid(
                "received branches can only land in Review".into(),
            ));
        }
        let expected =
            crate::core::code::validate_review_branch(self.data_root(), task_id, branch)?;
        let repo = vcs::detect(self.work_path())
            .ok_or_else(|| KanbanError::Invalid("repository missing".into()))?;
        let tip = repo
            .read_ref(branch)?
            .ok_or_else(|| KanbanError::Invalid("branch missing".into()))?;
        if tip.as_str() != expected {
            return Err(KanbanError::Invalid(
                "Review branch does not match the received result".into(),
            ));
        }
        let retained_branch = task.branch.take();
        let retained_worktree = task.worktree.take();
        task.branch = Some(branch.into());
        let outcome = self.land_task_branch(&mut task)?;
        if matches!(outcome, LandOutcome::Landed { .. }) {
            // Keep both Review branches: selecting one is not abandonment.
            crate::core::code::record_selection(self.data_root(), task_id, tip.as_str())?;
            task.landing_pending = crate::core::code::pending_landings(self.data_root(), task_id)?;
        }
        if retained_worktree.is_some() {
            task.branch = retained_branch;
            task.worktree = retained_worktree;
        }
        self.storage.save_task(&task)?;
        Ok(Some((task, outcome)))
    }

    /// `kanban integrate <TASK-ID>`: re-run the landing after a conflict was
    /// resolved (or for `land: manual` boards). Same sequence, same board
    /// lock, as the done-time landing. A conflicted re-land on a
    /// `on_conflict: resolver` board dispatches the resolver run like the
    /// done-time landing does.
    pub fn integrate_task(&self, task_id: &str) -> Result<Option<(Task, LandOutcome)>> {
        let (task, outcome, resolver) = {
            let _guard = self.storage.lock()?;
            let Some(mut task) = self.storage.load_task(task_id)? else {
                return Ok(None);
            };
            if task.run_duplicate {
                return Err(KanbanError::Invalid(
                    "RUN_DUPLICATE: select a result with integrate --branch".into(),
                ));
            }
            if task.integration == IntegrationState::Landed {
                return Err(KanbanError::Invalid(format!(
                    "Task {task_id} is already landed; run it again to land new work"
                )));
            }
            if task.worktree.is_none() {
                let branch = format!("kanban/{task_id}");
                if crate::core::code::validate_review_branch(self.data_root(), task_id, &branch)
                    .is_ok()
                {
                    drop(_guard);
                    return self.integrate_received(task_id, &branch);
                }
            }
            if task.branch.is_none() || task.worktree.is_none() {
                return Err(KanbanError::Invalid(format!(
                    "Task {task_id} has no isolated branch to integrate"
                )));
            }
            let outcome = self.land_task_branch(&mut task)?;
            let resolver = matches!(outcome, LandOutcome::Conflict { .. })
                && self.resolver_wanted(
                    &task,
                    self.config.get_orchestration()?.isolation.on_conflict
                        == IsolationOnConflict::Resolver,
                );
            task.updated_at = timefmt::now();
            self.storage.save_task(&task)?;
            (task, outcome, resolver)
        };
        if resolver {
            self.dispatch_resolver(task_id);
        }
        Ok(Some((task, outcome)))
    }

    fn log_launch_failure(&self, task: &Task, session_id: &str, detail: &str) {
        let body = format!("✖ launch session={session_id} failed: {detail}");
        let _ = self.thread_manager().and_then(|tm| {
            tm.post_with_origin(
                &task.id,
                MessageRole::System,
                MessageKind::AgentStep,
                &body,
                None,
                vec![],
                Some("kanban".to_string()),
                Some("kanban".to_string()),
            )
        });
    }

    /// Crash the session when the agent did not start. `Ok(false)` stays a
    /// soft failure; `Err` is the exact spawn error for the TUI status bar.
    pub(crate) fn finish_launch(&self, session_id: &str, launched: Result<bool>) -> Result<bool> {
        match launched {
            Ok(true) => Ok(true),
            Ok(false) => {
                self.session_manager().crash_session(session_id)?;
                Ok(false)
            }
            Err(err) => {
                let _ = self.session_manager().crash_session(session_id);
                Err(err)
            }
        }
    }

    /// Dump the assembled prompt to `.kanban/logs/<session>.prompt.txt` and
    /// post an `AgentStep` audit entry recording this launch. Best-effort:
    /// a failure here must never block the actual launch.
    fn log_launch_step(&self, roots: &Roots<'_>, task: &Task, session_id: &str, revert: bool) {
        let prompt_path = self
            .storage
            .logs_dir
            .join(format!("{session_id}.prompt.txt"));
        if let Ok(prompt) = build_agent_prompt(
            *roots,
            task,
            session_id,
            revert,
            Role::from_phase(task.run_phase),
        ) {
            let _ = atomic_write_text(&prompt_path, &prompt);
        }

        let rel_prompt_path = prompt_path
            .strip_prefix(self.data_root())
            .unwrap_or(&prompt_path)
            .display();
        let settings = resolve_launch_settings(&self.config.load().unwrap_or_default(), task).ok();
        let body = format!(
            "▶ launch session={session_id} backend={} model={} effort={} agent={} revert={revert} → prompt: {rel_prompt_path}",
            settings
                .as_ref()
                .map(|s| s.backend.as_str())
                .unwrap_or(task.agent_backend.as_deref().unwrap_or("-")),
            settings
                .as_ref()
                .and_then(|s| s.model.as_deref())
                .unwrap_or(task.ai_model.as_deref().unwrap_or("-")),
            settings
                .as_ref()
                .and_then(|s| s.effort.as_deref())
                .unwrap_or(task.ai_effort.as_deref().unwrap_or("-")),
            settings
                .as_ref()
                .and_then(|s| s.agent.as_deref())
                .unwrap_or(task.agent_name.as_deref().unwrap_or("-")),
        );
        let _ = self.thread_manager().and_then(|tm| {
            tm.post_with_origin(
                &task.id,
                MessageRole::System,
                MessageKind::AgentStep,
                &body,
                None,
                vec![],
                Some("kanban".to_string()),
                Some("kanban".to_string()),
            )
        });
    }

    /// Pin the backend, model, effort, and agent persona this launch resolved
    /// onto the task, so its fields describe the session that actually ran
    /// instead of showing nothing when the values came from board config.
    /// Fields the task already sets are left untouched.
    fn record_launch_settings(&self, task: Task) -> Result<Task> {
        // Designer/reviewer bots must not overwrite the task's assigned
        // executor backend/model/effort/agent — those fields are what the
        // next phase launches with.
        if matches!(
            task.run_phase,
            Some(RunPhase::Promptmax | RunPhase::Design | RunPhase::Review)
        ) {
            return Ok(task);
        }
        let settings = resolve_launch_settings(&self.config.load()?, &task)?;
        let _guard = self.storage.lock()?;
        let Some(mut current) = self.storage.load_task(&task.id)? else {
            return Ok(task);
        };
        let recorded = Task {
            agent_backend: Some(settings.backend),
            ai_model: settings.model.or(current.ai_model.clone()),
            ai_effort: settings.effort.or(current.ai_effort.clone()),
            agent_name: settings.agent.or(current.agent_name.clone()),
            ..current.clone()
        };
        if recorded == current {
            return Ok(current);
        }
        current = recorded;
        self.storage.save_task(&current)?;
        Ok(current)
    }

    /// Spawn a revert job restoring every file under the task's backup dir.
    pub fn launch_revert(&self, task_id: &str, session_id: &str) -> Result<bool> {
        SessionManager::validate_session_id(session_id)?;
        {
            let _guard = self.storage.lock()?;
            let Some(mut task) = self.storage.load_task(task_id)? else {
                return Ok(false);
            };
            if !self.task_has_backups(task_id) {
                return Ok(false);
            }

            task.session = Some(session_id.to_string());
            task.status = TaskStatus::InProgress;
            task.run_phase = Some(RunPhase::Execute);
            task.updated_at = timefmt::now();
            self.storage.save_task(&task)?;
            self.session_manager()
                .link_revert_session(task_id, session_id, &task.title)?;
        }
        self.finish_launch(session_id, self.launch_agent(task_id, session_id, true))
    }

    // ----------------------------------------- waiting / exit reconciliation

    /// Latch an event even if the declaring agent has not exited yet.
    /// Keep the deadline intact so exit reconciliation still sees a wait.
    pub fn signal_wait(&self, task_id: &str, session_id: &str, reason: &str) -> Result<()> {
        let reason = reason.trim();
        let limit = self.config.get_threshold("waiting_note_max_chars")?.max(1) as usize;
        if reason.is_empty() || reason.chars().count() > limit {
            return Err(KanbanError::Invalid(format!(
                "Wake reason must contain 1 to {limit} characters"
            )));
        }
        let _guard = self.storage.lock()?;
        let manager = self.session_manager();
        let mut session = manager
            .load_session(session_id)
            .filter(|s| {
                s.task_id == task_id
                    && s.status == SessionStatus::Active
                    && s.wait_until.is_some_and(|until| until >= timefmt::now())
                    && s.wait_for.is_empty()
                    && s.wait_trigger.is_none()
            })
            .ok_or_else(|| KanbanError::Invalid("No pending timed wait".into()))?;
        if !self.storage.load_task(task_id)?.is_some_and(|task| {
            task.status == TaskStatus::InProgress && task.session.as_deref() == Some(session_id)
        }) {
            return Err(KanbanError::Invalid("Stale wait session".into()));
        }
        if session.wake_reason.is_some() {
            return Err(KanbanError::Invalid("Wake already requested".into()));
        }
        session.wake_reason = Some(reason.to_owned());
        manager.save_session(&session)
    }

    /// Record a wait the agent declared with `kanban waiting`: the session is
    /// kept alive until `eta × waiting_eta_multiplier` seconds from now, and
    /// if the agent process exits meanwhile it is relaunched at that deadline
    /// to check the awaited result. Returns the relaunch deadline.
    pub fn declare_waiting(
        &self,
        task_id: &str,
        session_id: &str,
        eta: Option<i64>,
        note: Option<&str>,
    ) -> Result<chrono::NaiveDateTime> {
        let min_eta = self.config.get_threshold("waiting_min_eta")?.max(1);
        let max_eta = self.config.get_threshold("waiting_max_eta")?.max(min_eta);
        let eta = match eta {
            Some(value) => value,
            None => self.config.get_threshold("waiting_default_eta")?,
        }
        .clamp(min_eta, max_eta);
        let multiplier = self.config.get_threshold("waiting_eta_multiplier")?.max(1);
        let note_max_chars = self.config.get_threshold("waiting_note_max_chars")?.max(1) as usize;
        let wait_seconds = eta.checked_mul(multiplier).ok_or_else(|| {
            KanbanError::Invalid("waiting ETA is too large after applying multiplier".to_string())
        })?;
        let duration = chrono::Duration::try_seconds(wait_seconds)
            .ok_or_else(|| KanbanError::Invalid("waiting duration is out of range".to_string()))?;
        let deadline = timefmt::now()
            .checked_add_signed(duration)
            .ok_or_else(|| KanbanError::Invalid("waiting deadline is out of range".to_string()))?;

        let session_mgr = self.session_manager();
        let task = {
            let _guard = self.storage.lock()?;
            let Some(task) = self.storage.load_task(task_id)? else {
                return Err(KanbanError::Invalid(format!("Task {task_id} not found")));
            };
            let valid_session = session_mgr.load_session(session_id).is_some_and(|s| {
                s.task_id == task_id
                    && s.status == SessionStatus::Active
                    && task.status == TaskStatus::InProgress
                    && task.session.as_deref() == Some(session_id)
            });
            if !valid_session {
                return Err(KanbanError::Invalid(format!(
                    "Session {session_id} is not the active In Progress session of task {task_id}"
                )));
            }
            let note_text = note
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .unwrap_or("a long-running result")
                .chars()
                .take(note_max_chars)
                .collect::<String>();
            if !session_mgr.set_wait(session_id, deadline, Some(note_text.clone()))? {
                return Err(KanbanError::Invalid(format!(
                    "Session {session_id} is not an active session of task {task_id}"
                )));
            }
            (task, note_text)
        };
        let (task, note_text) = task;

        // `context` kind (not `system`) so the note reaches the relaunch prompt.
        self.thread_manager()?.post_with_origin(
            task_id,
            MessageRole::Agent,
            MessageKind::Context,
            &format!(
                "⏳ Entering wait mode: {note_text}\nExpected ~{eta}s; relaunch deadline {} (×{multiplier} safety buffer).",
                timefmt::format(&deadline)
            ),
            None,
            vec![],
            Some("agent".to_string()),
            Some(format!("agent:{session_id}")),
        )?;
        if let Ok(notifier) = self.notifier() {
            notifier.waiting(
                task_id,
                &task.title,
                &note_text,
                &timefmt::format(&deadline),
            );
        }
        Ok(deadline)
    }

    /// Start `command` fully detached from the agent session, then declare a
    /// wait for its result (see [`Operations::declare_waiting`]).
    ///
    /// Agent sessions run inside a disposable tmux session whose whole
    /// process group is signalled when the agent's reply ends, so a plain
    /// shell background job never survives the session. This helper runs the
    /// command as its own session leader (`setsid`) with stdin from
    /// /dev/null, appends stdout/stderr to a log file under
    /// `.kanban/detached/`, and writes the exit code to a `.status` file next
    /// to it, so the relaunched agent can check the outcome. The wait note
    /// carries both paths into the relaunch prompt.
    pub fn detach_command(
        &self,
        task_id: &str,
        session_id: &str,
        eta: Option<i64>,
        note: Option<&str>,
        command: &[String],
    ) -> Result<DetachedJob> {
        if command.is_empty() {
            return Err(KanbanError::Invalid(
                "detach requires a command to run (after --)".to_string(),
            ));
        }
        // Cheap pre-check so an invalid session does not spawn a process;
        // declare_waiting re-validates under the board lock afterwards.
        let session_ok = self
            .session_manager()
            .load_session(session_id)
            .is_some_and(|session| {
                session.task_id == task_id && session.status == SessionStatus::Active
            });
        if !session_ok {
            return Err(KanbanError::Invalid(format!(
                "Session {session_id} is not the active In Progress session of task {task_id}"
            )));
        }

        let detached_dir = self.data_root().join(".kanban").join("detached");
        fs::create_dir_all(&detached_dir)?;
        let stamp = timefmt::now().format("%Y%m%d-%H%M%S%3f");
        let log_file = detached_dir.join(format!("{task_id}-{stamp}.log"));
        let status_file = detached_dir.join(format!("{task_id}-{stamp}.status"));

        let quote_err =
            |_| KanbanError::Invalid("detach command contains an unquotable argument".to_string());
        let command_line =
            shlex::try_join(command.iter().map(String::as_str)).map_err(quote_err)?;
        let log_quoted = shlex::try_quote(&log_file.display().to_string())
            .map_err(quote_err)?
            .into_owned();
        let status_quoted = shlex::try_quote(&status_file.display().to_string())
            .map_err(quote_err)?
            .into_owned();
        // The wrapper records the exit code atomically (tmp + rename) so a
        // present .status file always holds the final result.
        let script = format!(
            "read -r || exit 1; {command_line} </dev/null >>{log_quoted} 2>&1; status=$?; \
             printf '%s\\n' \"$status\" >{status_quoted}.tmp && \
             mv {status_quoted}.tmp {status_quoted}; exit $status"
        );

        let mut child_cmd = std::process::Command::new("bash");
        child_cmd
            .args(["-c", &script])
            // The detached job is the agent's own command line: it runs where
            // the agent runs, not where the board lives.
            .current_dir(self.task_cwd(task_id))
            .env("KANBAN_SESSION", session_id)
            .env("KANBAN_TASK_ID", task_id)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        #[cfg(unix)]
        unsafe {
            use std::os::unix::process::CommandExt;
            // New session: no controlling terminal, own process group, so
            // the job outlives the tmux session hosting the agent.
            child_cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = child_cmd.spawn()?;
        let pid = child.id();

        let base_note = note
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .unwrap_or("a detached command result");
        // The note is read back by the relaunched agent, whose cwd is the work
        // folder: paths outside it (a board in the store) stay absolute.
        let rel = |path: &Path| {
            path.strip_prefix(self.work_path())
                .unwrap_or(path)
                .display()
                .to_string()
        };
        let full_note = format!(
            "{base_note} [detached pid {pid}; output: {}; exit code: {}]",
            rel(&log_file),
            rel(&status_file)
        );
        let deadline = match self.declare_waiting(task_id, session_id, eta, Some(&full_note)) {
            Ok(deadline) => deadline,
            Err(err) => {
                // The wait was never recorded, so nothing will ever check on
                // this job; stop its whole process group rather than leak it.
                #[cfg(unix)]
                unsafe {
                    libc::kill(-(pid as i32), libc::SIGTERM);
                }
                return Err(err);
            }
        };

        // Release the wrapper only after even an immediate callback can find its wait.
        use std::io::Write;
        child.stdin.take().unwrap().write_all(b"\n")?;

        Ok(DetachedJob {
            pid,
            log_file,
            status_file,
            deadline,
        })
    }

    /// Reconcile an exited agent process (called by the launch wrapper).
    ///
    /// A clean exit that leaves a board task In Progress with no `done`, no
    /// open question, and no declared wait is auto-resumed. Subagents take a
    /// terminal failure path instead: their parent must be told promptly that
    /// the child ended without `sub done`.
    ///
    /// Wraps [`Self::reconcile_agent_exit_inner`] with a single `AgentStep`
    /// audit post, skipped only when `session_id` never belonged to
    /// `task_id` (a spurious/stale callback, nothing to log).
    pub fn reconcile_agent_exit(
        &self,
        task_id: &str,
        session_id: &str,
        exit_status: i32,
    ) -> Result<AgentExitOutcome> {
        let session_matched_task = self
            .session_manager()
            .load_session(session_id)
            .is_some_and(|session| session.task_id == task_id && session.id == session_id);
        // Harvest before reconciliation: a clean stranded exit may launch its
        // successor inside `reconcile_agent_exit_inner`, and Codex/pi/omp need the
        // just-finished backend conversation id to reopen it. Capture the
        // reply first as well, so a fresh-launch fallback sees all prior work.
        let manifest = session_matched_task
            .then(|| self.harvest_provenance(task_id, session_id))
            .flatten();
        if session_matched_task {
            if manifest.is_some() {
                self.warn_write_overlaps(task_id, session_id);
            }
            self.record_agent_reply(task_id, session_id);
        }
        let outcome = self.reconcile_agent_exit_inner(task_id, session_id, exit_status)?;
        if matches!(outcome, AgentExitOutcome::Waiting) {
            // Every subagent may have finished while this parent was still
            // exiting after `sub wait`; nothing else would wake it then.
            let _ = self.wake_subagent_waits();
        }
        if session_matched_task {
            // A run that closed itself (`kanban done`) before its transcript
            // carried usage — Codex reports tokens only at turn end — is
            // tallied now that the process is gone.
            let _ = self.session_manager().settle_pending_usage(session_id);
            self.finish_deferred_cleanup(task_id);
        }
        if session_matched_task {
            self.log_exit_step(
                task_id,
                session_id,
                exit_status,
                &outcome,
                manifest.as_ref(),
            );
        }
        // An exit freed a slot (or re-filled one via the auto-resume); pump
        // the queue so the launch wrapper starts queued work even with no
        // TUI open. Best effort — never disturbs the reconciled exit.
        let _ = self.dispatch_queue();
        Ok(outcome)
    }

    /// Harvest the backend's machine transcript into an input-provenance
    /// manifest (`.kanban/provenance/<session>.yaml`) recording what the run
    /// actually consumed — files read into context (including via Bash), files
    /// written, URLs, MCP calls. Best-effort and backend-gated: claude,
    /// codex, opencode, the pi family, grok, and kimi emit parseable transcripts, and
    /// any failure is a soft warning
    /// that never disturbs the reconciled exit.
    fn harvest_provenance(&self, task_id: &str, session_id: &str) -> Option<InputManifest> {
        let task = self.storage.load_task(task_id).ok().flatten()?;
        let backend = resolve_launch_settings(&self.config.load().ok()?, &task)
            .ok()?
            .backend;
        let transcript = self
            .storage
            .logs_dir
            .join(format!("{session_id}.transcript.jsonl"));
        if !transcript.exists() {
            return None;
        }
        let prompt_path = self
            .storage
            .logs_dir
            .join(format!("{session_id}.prompt.txt"));
        let prompt_dump = prompt_path.exists().then(|| {
            prompt_path
                .strip_prefix(self.data_root())
                .unwrap_or(&prompt_path)
                .display()
                .to_string()
        });
        let session = session_id.to_string();
        // The harvester's root relativizes the files a run read and wrote:
        // those live where the agent worked — its worktree when isolated, so
        // paths stay repo-relative and comparable across tasks.
        let repo_root = self
            .task_worktree_path(&task)
            .unwrap_or_else(|| self.work_path().to_path_buf());
        let harvester: Box<dyn TranscriptHarvester> = match backend.as_str() {
            // Grok Build's `streaming-messages-json` is the same Messages API
            // shape as claude's `stream-json`.
            "claude" | "grok" => Box::new(ClaudeHarvester {
                session_id: session,
                backend: backend.clone(),
                prompt_dump,
                root: repo_root,
            }),
            "codex" => Box::new(CodexHarvester {
                session_id: session,
                prompt_dump,
                root: repo_root,
            }),
            "opencode" => Box::new(OpencodeHarvester {
                session_id: session,
                prompt_dump,
                root: repo_root,
            }),
            "pi" | "omp" | "omo" => Box::new(PiFamilyHarvester {
                session_id: session,
                backend: backend.clone(),
                prompt_dump,
                root: repo_root,
            }),
            "kimi" => Box::new(KimiHarvester {
                session_id: session,
                prompt_dump,
                root: repo_root,
            }),
            _ => return None,
        };
        match harvester.harvest(&transcript) {
            Ok(manifest) => {
                let _ = provenance::write_manifest(&self.storage.provenance_dir, &manifest);
                Some(manifest)
            }
            Err(_) => None,
        }
    }

    /// Backend a task's launches resolve to (its own field, or the board
    /// default), which decides how its session transcript is parsed at exit.
    fn task_backend(&self, task_id: &str) -> Option<String> {
        let task = self.storage.load_task(task_id).ok().flatten()?;
        Some(
            resolve_launch_settings(&self.config.load().ok()?, &task)
                .ok()?
                .backend,
        )
    }

    /// Every (pair, path) where two sessions from **different** tasks, whose
    /// lifetimes overlapped, both wrote the same file. Joins the harvested
    /// manifests with their session records: a manifest whose session record
    /// is gone (task completion clears session files) cannot be attributed
    /// and is skipped. Detection only — callers decide how to report it.
    pub fn detect_write_overlaps(&self) -> Vec<provenance::WriteOverlap> {
        let sessions = self.session_manager().list_sessions();
        let now = timefmt::now();
        let Ok(entries) = fs::read_dir(&self.storage.provenance_dir) else {
            return Vec::new();
        };
        let mut joined = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(session_id) = name.to_str().and_then(|n| n.strip_suffix(".yaml")) else {
                continue;
            };
            let Some(record) = sessions.iter().find(|s| s.id == session_id) else {
                continue;
            };
            let Some(manifest) =
                provenance::load_manifest(&self.storage.provenance_dir, session_id)
            else {
                continue;
            };
            // A still-active session owns its files through the present.
            let end = if record.status == SessionStatus::Active {
                now
            } else {
                record.ended_at.unwrap_or(record.last_seen)
            };
            joined.push((manifest, record.task_id.clone(), (record.started_at, end)));
        }
        let views: Vec<provenance::SessionWrites<'_>> = joined
            .iter()
            .map(|(manifest, task_id, window)| provenance::SessionWrites {
                manifest,
                task_id,
                window: *window,
            })
            .collect();
        provenance::overlapping_writes(&views)
    }

    /// Visible warning for a provenance overlap: when the session that just
    /// exited and a session of another task ran concurrently and both wrote
    /// the same path, post a `context` message on **both** tasks' threads so
    /// the human (and the next prompt) sees that the file may have been
    /// clobbered. Deduped per task: a thread that already carries a message
    /// naming both session ids is left alone. Best-effort — any failure is
    /// silently ignored, the exit has already been reconciled.
    fn warn_write_overlaps(&self, task_id: &str, session_id: &str) {
        let mut groups: Vec<(String, String, Vec<String>)> = Vec::new();
        for overlap in self
            .detect_write_overlaps()
            .into_iter()
            .filter(|o| o.session_a == session_id || o.session_b == session_id)
        {
            let (peer_session, peer_task) = if overlap.session_a == session_id {
                (overlap.session_b, overlap.task_b)
            } else {
                (overlap.session_a, overlap.task_a)
            };
            if let Some(group) = groups.iter_mut().find(|(peer, _, _)| peer == &peer_session) {
                group.2.push(overlap.path);
            } else {
                groups.push((peer_session, peer_task, vec![overlap.path]));
            }
        }
        for (peer_session, peer_task, mut paths) in groups {
            paths.sort();
            let body = format!(
                "⚠ provenance overlap: {task_id} (session {session_id}) and {peer_task} \
                 (session {peer_session}) ran concurrently and both wrote: {}. The last \
                 writer's content wins; verify nothing was silently clobbered.",
                paths.join(", ")
            );
            for target in [task_id, peer_task.as_str()] {
                let already_warned = self
                    .thread_manager()
                    .and_then(|tm| tm.messages_of_kind(target, MessageKind::Context))
                    .map(|messages| {
                        messages.iter().any(|message| {
                            message.body.contains(session_id)
                                && message.body.contains(&peer_session)
                        })
                    })
                    .unwrap_or(false);
                if !already_warned {
                    let _ = self.context_manager().append_context_with_session(
                        target,
                        &body,
                        "system",
                        None,
                        &self.storage,
                    );
                }
            }
        }
    }

    /// Post the agent's whole session answer — every assistant text it printed
    /// during the run, in order — to the task thread as a `context` message
    /// authored by `agent-reply`. Without this the thread holds only the audit
    /// trail (launch, agent-written context, exit) while the answer itself
    /// stays buried in `.kanban/logs/<session>.log`. It is taken from the
    /// backend's own machine transcript, so it is what the agent actually said
    /// rather than prose it chose to re-type through `kanban context`.
    ///
    /// Best-effort: any failure is a soft warning — the exit has already been
    /// reconciled by the time this runs. Setting the `agent_reply_max_chars`
    /// threshold to 0 turns the whole behavior off; otherwise it caps how much
    /// of a long reply is kept, since every thread entry is replayed into the
    /// next prompt. The budget is spent from the run's last message backwards
    /// (see [`reply::compose_reply`]) so the answer the agent finished on is
    /// never the part that gets cut, and `agent_reply_message_max_chars` keeps
    /// one long mid-run message from crowding out the rest.
    fn record_agent_reply(&self, task_id: &str, session_id: &str) {
        let Ok(max_chars) = self.config.get_threshold("agent_reply_max_chars") else {
            return;
        };
        if max_chars <= 0 {
            return;
        }
        let message_max_chars = self
            .config
            .get_threshold("agent_reply_message_max_chars")
            .unwrap_or(0)
            .max(0) as usize;
        let Some(backend) = self.task_backend(task_id) else {
            return;
        };
        let transcript = self
            .storage
            .logs_dir
            .join(format!("{session_id}.transcript.jsonl"));
        let Some(messages) = reply::session_messages(&backend, &transcript) else {
            return;
        };
        let log_path = self.storage.logs_dir.join(format!("{session_id}.log"));
        let body = reply::compose_reply(
            &messages,
            max_chars as usize,
            message_max_chars,
            &log_path.display().to_string(),
        );
        // Agents commonly repeat their summary through `kanban context` before
        // finishing; posting identical text twice would only duplicate it in
        // the next prompt.
        let already_recorded = self
            .thread_manager()
            .and_then(|tm| tm.messages_of_kind(task_id, MessageKind::Context))
            .map(|messages| {
                messages
                    .iter()
                    .any(|message| message.body.trim() == body.trim())
            })
            .unwrap_or(false);
        if already_recorded {
            return;
        }
        let _ = self.context_manager().append_context_with_session(
            task_id,
            &body,
            "agent-reply",
            Some(session_id),
            &self.storage,
        );
    }

    /// Post a transcript `type: error` on the thread and decide how
    /// crash-restart should run. No error (or a plain retryable one) keeps the
    /// backoff ladder; `isRetryable: false` stays crashed so a credits/auth
    /// failure is not painted as `↻ retry`; a spent subscription quota waits
    /// for the window it named, since every earlier attempt can only 429 again.
    fn crash_restart_plan(&self, task_id: &str, session_id: &str) -> CrashRestart {
        let transcript = self
            .storage
            .logs_dir
            .join(format!("{session_id}.transcript.jsonl"));
        let Some(event) = reply::fatal_error_event(&transcript) else {
            if let Some(message) = crate::core::runner_failure::login_diagnostic(&transcript)
                .or_else(|| {
                    crate::core::runner_failure::login_diagnostic(
                        &self.storage.logs_dir.join(format!("{session_id}.log")),
                    )
                })
            {
                let _ = crate::core::runner_failure::record(
                    self.data_root(),
                    task_id,
                    crate::core::runner_failure::BACKEND_MISSING,
                    &format!(
                        "{message}; требуется вход в backend на runner; можно перезапустить на другом узле"
                    ),
                );
                return CrashRestart::Skip;
            }
            return CrashRestart::Backoff;
        };
        let Some(err) = provenance::stream_error(&event) else {
            return CrashRestart::Backoff;
        };
        self.post_queue_note(task_id, &format!("✖ agent error: {}", err.message));
        if crate::core::runner_failure::authentication_error(&event, &err.message) {
            let _ = crate::core::runner_failure::record(
                self.data_root(),
                task_id,
                crate::core::runner_failure::BACKEND_MISSING,
                &format!(
                    "{}; требуется вход в backend на runner; можно перезапустить на другом узле",
                    err.message
                ),
            );
            return CrashRestart::Skip;
        }
        if !err.retryable {
            self.post_queue_note(
                task_id,
                "↻ crash-restart skipped — backend error is not retryable",
            );
            return CrashRestart::Skip;
        }
        let quota = provenance::is_quota_exhaustion(&err.message);
        if !quota && err.retry_at.is_none() {
            return CrashRestart::Backoff;
        }
        // The 429 carries the provider's own usage numbers; record them so the
        // board's limits row shows the spent quota now rather than at its next
        // poll. Only OpenAI (codex) sends them, and only through opencode.
        self.record_provider_usage(&event);
        let reset = err
            .retry_at
            .and_then(|at| DateTime::from_timestamp(at, 0))
            .map(|at| at.with_timezone(&Local).naive_local())
            .or_else(|| {
                provenance::quota_reset_from_text(&err.message, crate::core::timefmt::now())
            });
        CrashRestart::Quota(reset)
    }

    /// Feed the usage headers on a rate-limit error into the limits cache.
    /// Best effort: a provider that sends none simply leaves the row alone.
    fn record_provider_usage(&self, event: &Value) {
        let Some(headers) = provenance::stream_error_data(event).and_then(|data| {
            data.get("responseHeaders")
                .filter(|headers| headers.is_object())
        }) else {
            return;
        };
        limits::record_codex_usage(
            limits::parse_codex_usage_headers(headers),
            chrono::Utc::now().timestamp(),
        );
    }

    fn reconcile_agent_exit_inner(
        &self,
        task_id: &str,
        session_id: &str,
        exit_status: i32,
    ) -> Result<AgentExitOutcome> {
        let session_mgr = self.session_manager();
        let Some(session) = session_mgr.load_session(session_id) else {
            return Ok(AgentExitOutcome::Closed);
        };
        if session.task_id != task_id || session.id != session_id {
            return Ok(AgentExitOutcome::Closed);
        }
        if session.status != SessionStatus::Active {
            return Ok(AgentExitOutcome::Closed);
        }
        if exit_status != 0 {
            session_mgr.crash_session(session_id)?;
            let cause = format!("agent exited with code {exit_status}");
            match self.crash_restart_plan(task_id, session_id) {
                CrashRestart::Skip => {
                    if self
                        .storage
                        .load_task(task_id)?
                        .is_some_and(|t| t.is_subagent())
                    {
                        let _ = self.fail_subagent_for_session(
                            task_id,
                            session_id,
                            &format!("{cause}; not retryable"),
                        );
                    }
                }
                CrashRestart::Backoff => {
                    let _ = if self
                        .storage
                        .load_task(task_id)?
                        .is_some_and(|t| t.is_subagent())
                    {
                        self.schedule_subagent_restart_for_session(
                            task_id,
                            Some(session_id),
                            None,
                            &cause,
                        )
                    } else {
                        self.schedule_crash_restart(task_id, &cause)
                    };
                }
                CrashRestart::Quota(at) => {
                    let _ = if self
                        .storage
                        .load_task(task_id)?
                        .is_some_and(|t| t.is_subagent())
                    {
                        self.schedule_subagent_restart_for_session(
                            task_id,
                            Some(session_id),
                            at,
                            &cause,
                        )
                    } else {
                        self.schedule_quota_restart(task_id, at, &cause)
                    };
                }
            }
            return Ok(AgentExitOutcome::Crashed);
        }

        let now = timefmt::now();
        let in_declared_wait =
            session.status == SessionStatus::Active && session.wait_pending(&now);
        if in_declared_wait {
            session_mgr.mark_wait_exited(session_id)?;
            return Ok(AgentExitOutcome::Waiting);
        }

        let stranded = {
            let _guard = self.storage.lock()?;
            self.storage.load_task(task_id)?.filter(|task| {
                task.status == TaskStatus::InProgress && task.session.as_deref() == Some(session_id)
            })
        };
        let Some(task) = stranded else {
            session_mgr.close_session(session_id)?;
            return Ok(AgentExitOutcome::Closed);
        };
        if task.run_failure.as_deref() == Some(crate::core::runner_failure::AGENT_FAILED) {
            // The agent declared `kanban fail`: resuming would only repeat it.
            session_mgr.crash_session(session_id)?;
            if task.is_subagent() {
                self.fail_subagent_for_session(
                    &task.id,
                    session_id,
                    "agent declared failure (see its thread)",
                )?;
            } else if let Ok(notifier) = self.notifier() {
                notifier.stranded(
                    &task.id,
                    &task.title,
                    "Agent declared failure (kanban fail); see the thread for the reason. \
                     Fix the cause, then re-run or recover the task.",
                );
            }
            return Ok(AgentExitOutcome::ResumeExhausted);
        }
        if self.thread_manager()?.has_open_questions(&task.id)? {
            // Waiting for a human answer, not stranded.
            session_mgr.close_session(session_id)?;
            return Ok(AgentExitOutcome::Closed);
        }
        if task.is_subagent() {
            // A clean exit without `sub done` is a crash: relaunch while the
            // crash-restart budget lasts, else fail and wake the parent.
            session_mgr.crash_session(session_id)?;
            let restarting = self.schedule_subagent_restart_for_session(
                &task.id,
                Some(session_id),
                None,
                "agent exited without sub done",
            )?;
            if restarting {
                return Ok(AgentExitOutcome::Crashed);
            }
            // Not scheduled here: another path may already own the restart
            // (still pending) or have settled the subagent; only a failure
            // is an exhausted budget.
            let current = self.storage.load_task(&task.id)?;
            return Ok(match current {
                Some(current) if current.sub_state == Some(SubState::Failed) => {
                    AgentExitOutcome::ResumeExhausted
                }
                Some(current)
                    if current.sub_state == Some(SubState::Running)
                        && current.restart_at.is_some() =>
                {
                    AgentExitOutcome::Crashed
                }
                _ => AgentExitOutcome::Closed,
            });
        }
        if !self.auto_launch_enabled()? {
            session_mgr.close_session(session_id)?;
            return Ok(AgentExitOutcome::Closed);
        }

        let max_resumes = self.config.get_threshold("max_auto_resumes")?;
        if i64::from(task.auto_resumes) >= max_resumes {
            session_mgr.crash_session(session_id)?;
            if task.is_subagent() {
                self.fail_subagent_for_session(
                    &task.id,
                    session_id,
                    &format!("exited without sub done {max_resumes} times in a row"),
                )?;
                return Ok(AgentExitOutcome::ResumeExhausted);
            }
            if let Ok(notifier) = self.notifier() {
                notifier.stranded(
                    &task.id,
                    &task.title,
                    &format!(
                        "Agent exited without done/ask/waiting {max_resumes} times in a row; \
                         auto-resume budget is spent. Re-run or recover the task manually."
                    ),
                );
            }
            return Ok(AgentExitOutcome::ResumeExhausted);
        }

        session_mgr.close_session(session_id)?;
        let attempt = task.auto_resumes + 1;
        let note = format!(
            "Session {session_id} ended without completing the task, asking a question, or \
             declaring a wait; auto-resuming (attempt {attempt}/{max_resumes}).\n\
             If you were waiting on a background process or notification: background work does \
             not survive the end of a reply, so check its current state now and continue. Block \
             on long commands in the foreground, or declare long waits with the waiting command."
        );
        match self.respawn_session(task_id, session_id, &note, Some(attempt))? {
            RespawnOutcome::Spawned(new_session) => Ok(AgentExitOutcome::Resumed(new_session)),
            RespawnOutcome::Noop => Ok(AgentExitOutcome::Closed),
            RespawnOutcome::LaunchFailed(new_session) => {
                Ok(AgentExitOutcome::LaunchFailed(new_session))
            }
        }
    }

    /// Post an `AgentStep` audit entry summarizing an agent exit. Best-effort:
    /// a failure here must never propagate — the exit has already been
    /// reconciled by the time this runs.
    fn log_exit_step(
        &self,
        task_id: &str,
        session_id: &str,
        exit_status: i32,
        outcome: &AgentExitOutcome,
        manifest: Option<&InputManifest>,
    ) {
        let auto_resumes = self
            .storage
            .load_task(task_id)
            .ok()
            .flatten()
            .map(|task| task.auto_resumes.to_string())
            .unwrap_or_else(|| "-".to_string());
        let mut body = format!(
            "■ exit session={session_id} code={exit_status} outcome={} auto_resumes={auto_resumes}",
            outcome.label()
        );
        // Reference the input-provenance manifest (never inline it — it is
        // telemetry, kept out of the thread the next prompt is built from).
        if let Some(manifest) = manifest {
            body.push_str(&format!(
                " {} → provenance: .kanban/provenance/{session_id}.yaml",
                manifest.summary()
            ));
        }
        let _ = self.thread_manager().and_then(|tm| {
            tm.post_with_origin(
                task_id,
                MessageRole::System,
                MessageKind::AgentStep,
                &body,
                None,
                vec![],
                Some("kanban".to_string()),
                Some("kanban".to_string()),
            )
        });
    }

    /// End every declared wait whose deadline has passed while the agent
    /// process is gone. A pause releases its slot, so the normal path parks
    /// the task back into the dispatcher queue ([`Self::dispatch_queue`] is
    /// pumped right after); only a board where the queue could never drain
    /// keeps the old direct relaunch — the fresh session is told to check
    /// the awaited result, report, and either finish or declare a new wait.
    /// Called from the TUI tick, the daemon, `kanban check-sessions`, and
    /// the wait-resume monitor.
    pub fn wake_expired_waits(&self) -> Result<Vec<WaitWake>> {
        let session_mgr = self.session_manager();
        // Trigger waits (`kanban sub wait`) have no deadline; they end here
        // too, so every caller of this method also wakes subagent parents.
        let subagent_wakes = self.wake_subagent_waits().unwrap_or_default();
        let heartbeat_timeout = self.config.get_threshold("session_heartbeat_timeout")?;
        let now = timefmt::now();
        let mut resumed = Vec::new();
        for session in session_mgr.list_active_sessions() {
            let Some(wait_until) = session.wait_until else {
                continue;
            };
            let helpers_finished = !session.wait_for.is_empty()
                && self
                    .wait_poll(&session.wait_for)?
                    .iter()
                    .all(|state| state.terminal);
            if now <= wait_until && !helpers_finished && session.wake_reason.is_none() {
                continue;
            }
            // A live process past its deadline is still working (its wrapper
            // keeps heartbeating); only relaunch when the process is gone.
            let process_gone =
                session.wait_exited || (now - session.last_seen).num_seconds() > heartbeat_timeout;
            if !process_gone {
                continue;
            }
            let Some(task) = self.storage.load_task(&session.task_id)? else {
                session_mgr.close_session(&session.id)?;
                continue;
            };
            let max_resumes = self.config.get_threshold("max_auto_resumes")?;
            if i64::from(task.auto_resumes) >= max_resumes {
                session_mgr.crash_session(&session.id)?;
                if let Ok(notifier) = self.notifier() {
                    notifier.stranded(
                        &task.id,
                        &task.title,
                        &format!(
                            "Waiting deadline passed, but the auto-resume budget ({max_resumes}) is spent. Re-run or recover the task manually."
                        ),
                    );
                }
                continue;
            }
            let attempt = task.auto_resumes + 1;
            let note = format!(
                "⏰ Waiting deadline passed at {}.\nYou were waiting for: {}.\nCheck the awaited \
                 result now, record what you find with the context command, and continue. If it \
                 is still not ready, declare waiting again with a new --eta.",
                timefmt::format(&wait_until),
                session.wait_note.as_deref().unwrap_or("(no note)")
            );
            let note = if let Some(reason) = &session.wake_reason {
                format!(
                    "External wake event: {reason}\nYou were waiting for: {}.\nVerify the result and continue.",
                    session.wait_note.as_deref().unwrap_or("(no note)")
                )
            } else if helpers_finished {
                format!(
                    "Awaited helpers finished: {}. Read each with kanban output <id>, record the results with context, and continue.",
                    session.wait_for.join(", ")
                )
            } else {
                note
            };
            if self.queue_can_dispatch()? && !task.is_subagent() {
                // The pause held no slot, so waking re-acquires one through
                // the dispatcher instead of launching past the caps.
                // Subagents never enter the board queue.
                if self.queue_expired_wait(&session, &note, attempt)? {
                    resumed.push(WaitWake::Queued {
                        task_id: session.task_id.clone(),
                    });
                } else {
                    // Fenced out: the task moved on without this session.
                    session_mgr.close_session(&session.id)?;
                }
                continue;
            }
            match self.respawn_session(&session.task_id, &session.id, &note, Some(attempt))? {
                RespawnOutcome::Spawned(new_session) => {
                    session_mgr.close_session(&session.id)?;
                    resumed.push(WaitWake::Resumed {
                        task_id: session.task_id.clone(),
                        session_id: new_session,
                    });
                }
                RespawnOutcome::LaunchFailed(new_session) => {
                    session_mgr.close_session(&session.id)?;
                    if let Ok(notifier) = self.notifier() {
                        notifier.stranded(
                            &task.id,
                            &task.title,
                            &format!(
                                "Waiting deadline passed, but relaunch failed; {new_session} was marked crashed. Re-run or recover the task manually."
                            ),
                        );
                    }
                }
                RespawnOutcome::Noop => {
                    let still_stranded =
                        self.storage
                            .load_task(&session.task_id)?
                            .is_some_and(|task| {
                                task.status == TaskStatus::InProgress
                                    && task.session.as_deref() == Some(session.id.as_str())
                            });
                    if still_stranded {
                        session_mgr.crash_session(&session.id)?;
                        if let Ok(notifier) = self.notifier() {
                            notifier.stranded(
                                &task.id,
                                &task.title,
                                "Waiting deadline passed, but the task could not be relaunched automatically. Re-run or recover it manually.",
                            );
                        }
                    } else {
                        session_mgr.close_session(&session.id)?;
                    }
                }
            }
        }
        if resumed
            .iter()
            .any(|wake| matches!(wake, WaitWake::Queued { .. }))
        {
            // A parked task needs a pump to actually start, and this call
            // is often the only thing awake at the deadline. Best-effort,
            // like the pump in `reconcile_agent_exit`; `dispatch_queue`
            // never calls back into this method, so there is no recursion.
            let _ = self.dispatch_queue();
        }
        resumed.extend(subagent_wakes);
        Ok(resumed)
    }

    /// End one pause by parking the task in the dispatcher queue instead of
    /// launching past the caps. Fenced exactly like [`Self::respawn_session`]:
    /// `Ok(false)` when the task is gone or was handed to a different session
    /// in the meantime — the caller then closes the stale session.
    fn queue_expired_wait(&self, session: &Session, note: &str, attempt: u32) -> Result<bool> {
        let session_mgr = self.session_manager();
        let _guard = self.storage.lock()?;
        let Some(mut task) = self.storage.load_task(&session.task_id)? else {
            return Ok(false);
        };
        if task.status != TaskStatus::InProgress
            || task.session.as_deref() != Some(session.id.as_str())
        {
            return Ok(false);
        }
        // `context` kind so the queued run's prompt still carries the wait
        // reason, exactly like the direct respawn did.
        self.thread_manager()?.post_with_origin(
            &task.id,
            MessageRole::System,
            MessageKind::Context,
            note,
            None,
            vec![],
            Some("kanban".to_string()),
            Some("kanban".to_string()),
        )?;
        task.auto_resumes = attempt;
        stats::record_enter(
            &self.storage.project_path,
            &task.id,
            stats::Phase::Queued,
            &stats::Tags::default(),
        );
        task.run_phase = Some(RunPhase::Queued);
        task.session = None;
        task.updated_at = timefmt::now();
        self.storage.save_task(&task)?;
        session_mgr.close_session(&session.id)?;
        self.post_queue_note(&task.id, "⏸ wait ended — queued for a free agent slot");
        Ok(true)
    }

    /// Relaunch a task's agent on a fresh session after `expected_session`
    /// ended. No-op (returns `None`) when the task is gone, no longer In
    /// Progress, or already handed to a different session — the guard that
    /// makes concurrent resume paths (TUI tick vs `check-sessions`) safe.
    pub(crate) fn respawn_session(
        &self,
        task_id: &str,
        expected_session: &str,
        note: &str,
        resume_attempt: Option<u32>,
    ) -> Result<RespawnOutcome> {
        if !self.auto_launch_enabled()? {
            return Ok(RespawnOutcome::Noop);
        }
        let session_mgr = self.session_manager();
        // A wake (`resume_attempt` is None) must close the waited session
        // before launch. Native resume ignores an Active session, and closing
        // after the task already points at the new id would strand the task
        // if the close failed. The fence below still matches `task.session`.
        if resume_attempt.is_none() {
            session_mgr.close_session(expected_session)?;
        }
        let new_session_id = {
            let _guard = self.storage.lock()?;
            let Some(mut task) = self.storage.load_task(task_id)? else {
                return Ok(RespawnOutcome::Noop);
            };
            if task.status != TaskStatus::InProgress
                || task.session.as_deref() != Some(expected_session)
            {
                return Ok(RespawnOutcome::Noop);
            }
            let backend = self.resolve_backend(&task)?;
            let backend = safe_session_component(&backend);
            let new_session_id = self.fresh_session_id(&backend);
            // `context` kind so the relaunch prompt carries the reason.
            self.thread_manager()?.post_with_origin(
                &task.id,
                MessageRole::System,
                MessageKind::Context,
                note,
                None,
                vec![],
                Some("kanban".to_string()),
                Some("kanban".to_string()),
            )?;
            if let Some(attempt) = resume_attempt {
                task.auto_resumes = attempt;
            }
            task.session = Some(new_session_id.clone());
            self.claim_run_phase(&mut task)?;
            task.updated_at = timefmt::now();
            session_mgr.link_named_session(&task.id, &new_session_id, &task.title)?;
            if resume_attempt.is_none() {
                // Wake, not an auto-resume: point native resume at the session
                // that just waited, without incrementing `auto_resumes`.
                if let Some(mut linked) = session_mgr.load_session(&new_session_id) {
                    linked.resume_of = Some(expected_session.to_string());
                    if let Err(err) = session_mgr.save_session(&linked) {
                        session_mgr.unlink_session(&new_session_id);
                        return Err(err);
                    }
                }
            }
            if let Err(err) = self.storage.save_task(&task) {
                session_mgr.unlink_session(&new_session_id);
                return Err(err);
            }
            new_session_id
        };

        if !self.finish_launch(
            &new_session_id,
            self.launch_agent(task_id, &new_session_id, false),
        )? {
            return Ok(RespawnOutcome::LaunchFailed(new_session_id));
        }
        Ok(RespawnOutcome::Spawned(new_session_id))
    }

    // ------------------------------------------------- per-task housekeeping

    pub fn backup_dir(&self, task_id: &str) -> PathBuf {
        self.data_root()
            .join(".kanban")
            .join("backups")
            .join(task_id)
    }

    pub fn task_has_backups(&self, task_id: &str) -> bool {
        let backup_dir = self.backup_dir(task_id);
        backup_dir.is_dir() && dir_has_files(&backup_dir)
    }

    /// The gathered work-context for a task, exactly as fed into agent prompts.
    /// Empty when the task carries no context.
    pub fn task_context(&self, task_id: &str) -> Result<String> {
        self.context_manager().get_context(task_id, &self.storage)
    }

    fn prompt_dump_path(&self, session_id: &str) -> PathBuf {
        self.storage
            .logs_dir
            .join(format!("{session_id}.prompt.txt"))
    }

    /// Whether an assembled-prompt dump exists for any of this task's sessions.
    /// A cheap existence check for the detail-view button (no file read).
    pub fn task_has_prompt(&self, task: &Task) -> bool {
        self.task_session_ids(task)
            .iter()
            .any(|session_id| self.prompt_dump_path(session_id).exists())
    }

    /// The most recent assembled-prompt dump recorded for this task across its
    /// sessions, or `None` if the task has never been launched.
    pub fn task_prompt(&self, task: &Task) -> Option<String> {
        let mut newest: Option<(std::time::SystemTime, String)> = None;
        for session_id in self.task_session_ids(task) {
            let path = self.prompt_dump_path(&session_id);
            let Ok(meta) = fs::metadata(&path) else {
                continue;
            };
            let modified = meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            if newest.as_ref().is_some_and(|(seen, _)| *seen >= modified) {
                continue;
            }
            if let Ok(text) = fs::read_to_string(&path) {
                newest = Some((modified, text));
            }
        }
        newest.map(|(_, text)| text)
    }

    fn clear_task_backups(&self, task_id: &str) {
        let backup_dir = self.backup_dir(task_id);
        if backup_dir.is_dir() {
            let _ = fs::remove_dir_all(&backup_dir);
        }
    }

    /// Remove the task's isolated worktree and its branch — the worktree
    /// counterpart of [`Self::clear_task_backups`], called when the task's
    /// lifecycle ends: after a successful landing, on Done, and on abandon.
    /// `allow_unmerged: false` keeps the landed gate (the landing path,
    /// where the branch was just merged into the integration ref); the
    /// terminal human paths pass `true`, because dropping or finishing a
    /// task discards its branch with it. A `Conflict` task is never touched
    /// here: its worktree is the one place unmerged agent work lives.
    /// Returns the git problems hit along the way; the task fields are
    /// cleared only when everything actually went away.
    pub(crate) fn clear_task_worktree(&self, task: &mut Task, allow_unmerged: bool) -> Vec<String> {
        if task.integration == IntegrationState::Conflict {
            return Vec::new();
        }
        let (Some(branch), Some(rel)) = (task.branch.clone(), task.worktree.clone()) else {
            return Vec::new();
        };
        let Some(repo) = vcs::detect(self.work_path()) else {
            return Vec::new();
        };
        let mut problems: Vec<String> = Vec::new();
        let wt_path = self.storage.worktrees_dir.join(&rel);
        if wt_path.is_dir() && !wt_path.join(".git").exists() {
            // Not a checkout at all: git already removed the worktree and a
            // late tool write (a `.vite` cache) recreated the bare directory.
            // `git worktree remove` refuses it as "not a working tree", which
            // used to wedge the cleanup forever, so sweep the residue here.
            let _ = fs::remove_dir_all(&wt_path);
            let _ = repo.prune_worktrees();
        } else if wt_path.is_dir() {
            // The checkout dies with the task; --force keeps modified or
            // untracked leftovers from wedging the removal.
            if let Err(err) = repo.remove_worktree(&wt_path, true) {
                problems.push(format!("worktree: {err}"));
            } else {
                // git removes what it knew about; an agent process still
                // exiting can recreate a stray file (a tool's cache dir)
                // under the path afterwards. A leftover directory would make
                // `git worktree add` refuse this task id forever, silently
                // dropping it back to the shared folder on every later run,
                // so sweep the residue. The path is always
                // `.kanban/worktrees/<TASK-ID>` — board data, never the
                // user's work folder.
                let _ = fs::remove_dir_all(&wt_path);
            }
        } else {
            // The directory is already gone (deleted by hand): drop the
            // stale registration so the branch can still be reclaimed.
            let _ = repo.prune_worktrees();
        }
        if let Err(err) = repo.delete_branch(&branch, allow_unmerged) {
            problems.push(format!("branch: {err}"));
        }
        if problems.is_empty() {
            if let Err(err) = repo.delete_local_refs(&[vcs::review_tree_ref(&task.id)]) {
                problems.push(format!("review tree: {err}"));
            }
        }
        if problems.is_empty() {
            task.worktree = None;
            task.branch = None;
            task.base_commit = None;
            task.review_tree = None;
        }
        problems
    }

    fn task_session_ids(&self, task: &Task) -> Vec<String> {
        let mut ids: Vec<String> = task.session.iter().cloned().collect();
        for session in self.session_manager().list_sessions() {
            if session.task_id == task.id && !ids.contains(&session.id) {
                ids.push(session.id);
            }
        }
        ids
    }

    fn clear_task_logs_and_sessions(&self, task: &Task) {
        let kanban_dir = self.data_root().join(".kanban");
        for session_id in self.task_session_ids(task) {
            if SessionManager::validate_session_id(&session_id).is_err() {
                continue;
            }
            self.session_manager().unlink_session(&session_id);
            let _ = fs::remove_file(kanban_dir.join("logs").join(format!("{session_id}.log")));
        }
        self.clear_task_detached(&task.id);
    }

    /// Delete every `.kanban/logs/` file of every session that worked the
    /// task — `.log`, `.prompt.txt`, `.transcript.jsonl`, and the rest — plus
    /// its arbiter runs. Archiving is the point where a task's run history is
    /// no longer needed; Done keeps prompts and transcripts for review.
    /// Sessions are found on the task, in the live session list, and in the
    /// thread (`session=` launch/exit steps and `agent:<id>` origins), after
    /// [`Self::clear_task_logs_and_sessions`] unlinked their session files.
    fn clear_task_session_logs(&self, task: &Task) {
        let mut ids = self.task_session_ids(task);
        if let Ok(thread) = self.thread_manager().and_then(|m| m.load(&task.id)) {
            for message in &thread.messages {
                let from_body = message
                    .body
                    .split_whitespace()
                    .filter_map(|token| token.strip_prefix("session="));
                let from_origin = message
                    .origin
                    .as_deref()
                    .and_then(|origin| origin.strip_prefix("agent:"));
                for id in from_body.chain(from_origin) {
                    if !ids.iter().any(|known| known == id) {
                        ids.push(id.to_string());
                    }
                }
            }
        }
        let mut prefixes: Vec<String> = ids
            .into_iter()
            .filter(|id| SessionManager::validate_session_id(id).is_ok())
            .map(|id| format!("{id}."))
            .collect();
        prefixes.push(format!("arbiter-{}-", task.id));
        let Ok(entries) = fs::read_dir(&self.storage.logs_dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if prefixes
                .iter()
                .any(|prefix| name.starts_with(prefix.as_str()))
                && entry.file_type().is_ok_and(|kind| kind.is_file())
            {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    /// Remove `.kanban/detached/` log/status files recorded for this task's
    /// detached jobs (named `<task_id>-<stamp>.*`).
    fn clear_task_detached(&self, task_id: &str) {
        let detached_dir = self.data_root().join(".kanban").join("detached");
        let Ok(entries) = fs::read_dir(&detached_dir) else {
            return;
        };
        let prefix = format!("{task_id}-");
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if name.starts_with(&prefix) && entry.path().is_file() {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    /// Delete pasted images referenced by the task description, its review
    /// edits, or its thread (only ever touches files inside `.kanban/assets/`).
    fn clear_task_assets(&self, task: &Task) {
        let assets_dir = self.data_root().join(".kanban").join("assets");
        let Ok(assets_dir) = assets_dir.canonicalize() else {
            return;
        };

        let mut texts = vec![task.description.clone(), task.review_edits.clone()];
        if let Ok(thread) = self.thread_manager().and_then(|tm| tm.load(&task.id)) {
            texts.extend(thread.messages.into_iter().map(|message| message.body));
        }
        let mut raw_paths = Vec::new();
        for text in &texts {
            for path in asset_paths_from_description(text) {
                if !raw_paths.contains(&path) {
                    raw_paths.push(path);
                }
            }
        }
        for raw_path in raw_paths {
            let Ok(asset_path) = self.data_root().join(&raw_path).canonicalize() else {
                continue;
            };
            if !asset_path.starts_with(&assets_dir) {
                continue;
            }
            if asset_path.is_file() {
                let _ = fs::remove_file(&asset_path);
                if let Some(parent) = asset_path.parent() {
                    remove_empty_asset_dirs(parent, &assets_dir);
                }
            }
        }
    }

    // ------------------------------------------------------ legacy migration

    fn load_task_and_prepare_thread(&self, task_id: &str) -> Result<Option<(Task, ThreadManager)>> {
        let tm = self.thread_manager()?;
        let Some(task) = self.storage.load_task(task_id)? else {
            return Ok(None);
        };
        let task = self.migrate_legacy_questions_if_needed(task, &tm)?;
        Ok(Some((task, tm)))
    }

    /// One-shot migration of a legacy `## Questions` description block into
    /// thread messages (with answers), stripping the block from the description.
    fn migrate_legacy_questions_if_needed(
        &self,
        mut task: Task,
        tm: &ThreadManager,
    ) -> Result<Task> {
        let Some(block) = legacy_questions_block(&task.description) else {
            return Ok(task);
        };

        let thread = tm.load(&task.id)?;
        let has_migrated = thread
            .messages
            .iter()
            .any(|m| matches!(m.kind, MessageKind::Question | MessageKind::Suggestion));
        if has_migrated {
            task.description = strip_legacy_questions_block(&task.description);
            task.has_questions = tm.has_open_questions(&task.id)?;
            task.updated_at = timefmt::now();
            self.storage.save_task(&task)?;
            return Ok(task);
        }

        let question_re =
            Regex::new(r"^- \[[^\]]*\] \*\*([^*]+)\*\* \(([^)]+)\): (.*)$").expect("static regex");
        let answer_re = Regex::new(r"^\s+- Answer:\s*(.*)$").expect("static regex");

        let lines: Vec<&str> = block.body.lines().collect();
        let mut index = 0;
        while index < lines.len() {
            let line = lines[index].trim_end();
            let Some(caps) = question_re.captures(line) else {
                index += 1;
                continue;
            };
            let source = caps.get(2).map_or("", |m| m.as_str()).trim().to_string();
            let kind = if source.eq_ignore_ascii_case("suggestion") {
                MessageKind::Suggestion
            } else {
                MessageKind::Question
            };
            let message = tm.post(
                &task.id,
                role_for_source(&source),
                kind,
                caps.get(3).map_or("", |m| m.as_str()).trim(),
                None,
                vec![],
                Some(source),
            )?;

            if index + 1 < lines.len()
                && let Some(answer_caps) = answer_re.captures(lines[index + 1].trim_end())
            {
                let answer = answer_caps.get(1).map_or("", |m| m.as_str()).trim();
                if !answer.is_empty() && answer != "_(pending)_" {
                    tm.answer(&task.id, &message.id, answer, MessageRole::Human)?;
                }
                index += 1;
            }
            index += 1;
        }

        task.description = strip_legacy_questions_block(&task.description);
        let mut thread = tm.load(&task.id)?;
        if let Some(message) = thread
            .messages
            .iter_mut()
            .find(|m| m.kind == MessageKind::Task)
        {
            let body = task.description.trim();
            message.body = if body.is_empty() {
                "(no description provided)".to_string()
            } else {
                body.to_string()
            };
            message.updated_at = timefmt::now();
        }
        tm.save(&task.id, &mut thread)?;
        task.has_questions = tm.has_open_questions(&task.id)?;
        task.updated_at = timefmt::now();
        self.storage.save_task(&task)?;
        Ok(task)
    }
}

pub(crate) fn safe_session_component(value: &str) -> String {
    let safe = value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '_'
            }
        })
        .collect::<String>();
    if safe.is_empty() {
        "agent".to_string()
    } else {
        safe
    }
}

/// Add a file or line reference to the existing review feedback buffer.
pub fn format_file_review_edit(path: &str, line: Option<usize>, text: &str) -> Result<String> {
    let text = text.trim();
    if path.is_empty() || path.contains('\0') || line == Some(0) || text.is_empty() {
        return Err(KanbanError::Invalid(
            "A file review edit needs a path, comment and valid line number (if supplied)".into(),
        ));
    }
    let path = if path.chars().any(char::is_control) {
        path.escape_debug().to_string()
    } else {
        path.to_owned()
    };
    Ok(match line {
        Some(line) => format!("{path}:{line}: {text}"),
        None => format!("{path}: {text}"),
    })
}

pub fn sort_tasks(tasks: &mut [Task], by: &str, order: &str) {
    if by == "updated_chains" {
        sort_tasks(tasks, "updated", "desc");
        sort_todo_chains(tasks);
        return;
    }
    if by == "completed" {
        let descending = order == "desc";
        tasks.sort_by(|a, b| {
            match (a.completed_at, b.completed_at) {
                (Some(a_completed), Some(b_completed)) => {
                    if descending {
                        b_completed.cmp(&a_completed)
                    } else {
                        a_completed.cmp(&b_completed)
                    }
                }
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            }
            .then_with(|| compare_task_ids(&a.id, &b.id))
        });
        return;
    }
    if by == "updated" {
        let descending = order == "desc";
        tasks.sort_by(|a, b| {
            let by_updated = if descending {
                b.updated_at.cmp(&a.updated_at)
            } else {
                a.updated_at.cmp(&b.updated_at)
            };
            by_updated.then_with(|| compare_task_ids(&a.id, &b.id))
        });
        return;
    }
    match by {
        "id" => tasks.sort_by(|a, b| compare_task_ids(&a.id, &b.id)),
        "title" => tasks.sort_by_key(|t| t.title.to_lowercase()),
        _ => tasks.sort_by_key(|t| t.created_at),
    }
    if order == "desc" {
        tasks.reverse();
    }
}

/// Group To Do chains using the whole board, including ancestors in other
/// columns. Parent links group orchestrated siblings but are not run-order
/// edges: the parent join can itself depend on its children.
fn sort_todo_chains(tasks: &mut [Task]) {
    let count = tasks.len();
    let ids = tasks
        .iter()
        .enumerate()
        .map(|(i, task)| (task.id.as_str(), i))
        .collect::<std::collections::HashMap<_, _>>();
    let mut neighbors = vec![Vec::new(); count];
    let mut downstream = vec![Vec::new(); count];
    let mut pending = vec![0usize; count];
    for (i, task) in tasks.iter().enumerate() {
        for id in task
            .depends_on
            .iter()
            .map(String::as_str)
            .chain(task.chained_to.as_deref())
            .chain(task.parent_task.as_deref())
        {
            if let Some(&other) = ids.get(id) {
                neighbors[i].push(other);
                neighbors[other].push(i);
            }
        }
        for id in task
            .depends_on
            .iter()
            .map(String::as_str)
            .chain(task.chained_to.as_deref())
        {
            if let Some(&other) = ids.get(id)
                && !matches!(tasks[other].status, TaskStatus::Review | TaskStatus::Done)
                && !matches!(task.status, TaskStatus::Review | TaskStatus::Done)
            {
                downstream[other].push(i);
                pending[i] += 1;
            }
        }
    }
    let mut groups = vec![usize::MAX; count];
    let mut newest = Vec::new();
    let mut sizes = Vec::new();
    let mut stack = Vec::new();
    for i in 0..count {
        if groups[i] != usize::MAX {
            continue;
        }
        let group = newest.len();
        newest.push(tasks[i].updated_at);
        sizes.push(0usize);
        groups[i] = group;
        stack.push(i);
        while let Some(node) = stack.pop() {
            sizes[group] += 1;
            newest[group] = newest[group].max(tasks[node].updated_at);
            for &other in &neighbors[node] {
                if groups[other] == usize::MAX {
                    groups[other] = group;
                    stack.push(other);
                }
            }
        }
    }
    let mut depth = vec![0usize; count];
    let mut ready = std::collections::VecDeque::new();
    for (i, &remaining) in pending.iter().enumerate() {
        if remaining == 0 {
            ready.push_back(i);
        }
    }
    while let Some(node) = ready.pop_front() {
        for &next in &downstream[node] {
            depth[next] = depth[next].max(depth[node] + 1);
            pending[next] -= 1;
            if pending[next] == 0 {
                ready.push_back(next);
            }
        }
    }
    // Malformed legacy cycles remain visible, after runnable graph nodes.
    for (i, &remaining) in pending.iter().enumerate() {
        if remaining != 0 {
            depth[i] = usize::MAX;
        }
    }
    let slots = tasks
        .iter()
        .enumerate()
        .filter_map(|(i, task)| (task.status == TaskStatus::Todo).then_some(i))
        .collect::<Vec<_>>();
    let mut ordered = slots.clone();
    ordered.sort_by(|&a, &b| {
        let ga = groups[a];
        let gb = groups[b];
        (sizes[ga] == 1)
            .cmp(&(sizes[gb] == 1))
            .then_with(|| newest[gb].cmp(&newest[ga]))
            .then_with(|| ga.cmp(&gb))
            .then_with(|| depth[a].cmp(&depth[b]))
            // Input is already newest-first with a numeric-id tie breaker.
            .then_with(|| a.cmp(&b))
    });
    let mut destinations = (0..count).collect::<Vec<_>>();
    for (&slot, original) in slots.iter().zip(ordered) {
        destinations[original] = slot;
    }
    for i in 0..count {
        while destinations[i] != i {
            let target = destinations[i];
            tasks.swap(i, target);
            destinations.swap(i, target);
        }
    }
}

fn compare_task_ids(a: &str, b: &str) -> std::cmp::Ordering {
    match (task_number(a), task_number(b)) {
        (Some(a_number), Some(b_number)) => a_number.cmp(&b_number).then_with(|| a.cmp(b)),
        _ => a.cmp(b),
    }
}

fn task_number(task_id: &str) -> Option<u64> {
    task_id.strip_prefix("TASK-")?.parse().ok()
}

struct LegacyBlock<'a> {
    start: usize,
    end: usize,
    body: &'a str,
}

/// Locate a `## Questions` section: heading at line start, body running until
/// the next `## <something>` heading or end of text.
fn legacy_questions_block(description: &str) -> Option<LegacyBlock<'_>> {
    const HEADING: &str = "## Questions";
    let bytes = description.as_bytes();
    let mut search_from = 0;

    while let Some(found) = description[search_from..].find(HEADING) {
        let idx = search_from + found;
        let at_line_start = idx == 0 || bytes[idx - 1] == b'\n';
        if !at_line_start {
            search_from = idx + 1;
            continue;
        }
        let head_end = idx + HEADING.len();
        let Some(nl_rel) = description[head_end..].find('\n') else {
            return None; // heading with no following newline — no block body
        };
        let nl = head_end + nl_rel;
        if !description[head_end..nl].trim().is_empty() {
            search_from = nl + 1;
            continue;
        }
        let body_start = nl + 1;

        // Body ends at the next "\n## <content>" heading, else end of text.
        let mut end = description.len();
        let mut pos = body_start;
        while let Some(rel) = description[pos..].find("\n## ") {
            let abs = pos + rel;
            let line_start = abs + 1;
            let line_end = description[line_start..]
                .find('\n')
                .map(|p| line_start + p)
                .unwrap_or(description.len());
            if !description[line_start + 3..line_end].trim().is_empty() {
                end = abs;
                break;
            }
            pos = abs + 1;
        }

        return Some(LegacyBlock {
            start: idx,
            end,
            body: &description[body_start..end],
        });
    }
    None
}

fn strip_legacy_questions_block(description: &str) -> String {
    let Some(block) = legacy_questions_block(description) else {
        return description.to_string();
    };
    let before = description[..block.start].trim_end();
    let after = description[block.end..].trim_start_matches('\n');
    if !before.is_empty() && !after.is_empty() {
        format!("{before}\n\n{after}")
    } else if !before.is_empty() {
        before.to_string()
    } else {
        after.to_string()
    }
}

/// `![alt](.kanban/assets/...)` image references in a description.
fn asset_paths_from_description(description: &str) -> Vec<PathBuf> {
    let re = Regex::new(r"!\[[^\]]*\]\(([^)]+)\)").expect("static regex");
    let mut paths = Vec::new();
    for caps in re.captures_iter(description) {
        let raw = caps.get(1).map_or("", |m| m.as_str());
        let raw = raw.split_whitespace().next().unwrap_or("");
        let raw = raw.trim_matches(|c| c == '\'' || c == '"');
        let path = PathBuf::from(raw);
        let mut components = path.components();
        let first_two: Vec<_> = components.by_ref().take(2).collect();
        if first_two.len() == 2
            && first_two[0].as_os_str() == ".kanban"
            && first_two[1].as_os_str() == "assets"
            && !paths.contains(&path)
        {
            paths.push(path);
        }
    }
    paths
}

fn remove_empty_asset_dirs(mut directory: &Path, assets_dir: &Path) {
    while directory != assets_dir && directory.starts_with(assets_dir) {
        if fs::remove_dir(directory).is_err() {
            return;
        }
        match directory.parent() {
            Some(parent) => directory = parent,
            None => return,
        }
    }
}

/// True when this process's working directory is `dir` or below it. Checks
/// both the resolved cwd and `$PWD`, since the worktree path may be reached
/// through a symlink.
fn cwd_within(dir: &Path) -> bool {
    let canonical = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    let inside = |cwd: PathBuf| cwd.starts_with(dir) || cwd.starts_with(&canonical);
    std::env::current_dir().is_ok_and(inside)
        || std::env::var_os("PWD").is_some_and(|pwd| inside(PathBuf::from(pwd)))
}

/// The cwd of every visible process, read from `/proc/<pid>/cwd`. `None`
/// when `/proc` is unavailable (non-Linux), so callers can stay
/// conservative. Unreadable entries (other users' processes, races with
/// exits) are skipped.
fn process_cwds() -> Option<Vec<PathBuf>> {
    let entries = fs::read_dir("/proc").ok()?;
    let own = std::process::id().to_string();
    let mut saw_self = false;
    let mut cwds = Vec::new();
    for entry in entries.filter_map(|e| e.ok()) {
        let name = entry.file_name();
        if !name
            .to_str()
            .is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))
        {
            continue;
        }
        let Ok(cwd) = fs::read_link(entry.path().join("cwd")) else {
            continue;
        };
        saw_self |= name.to_str() == Some(own.as_str());
        cwds.push(cwd);
    }
    // Not even our own cwd was readable: `/proc` is not usable here.
    saw_self.then_some(cwds)
}

/// Whether any of `cwds` (see [`process_cwds`]) lies inside `dir`.
fn any_cwd_within(cwds: Option<&[PathBuf]>, dir: &Path) -> Option<bool> {
    let canonical = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    Some(
        cwds?
            .iter()
            .any(|cwd| cwd.starts_with(dir) || cwd.starts_with(&canonical)),
    )
}

fn dir_has_files(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.filter_map(|e| e.ok()) {
        let path = entry.path();
        if path.is_file() {
            return true;
        }
        if path.is_dir() && dir_has_files(&path) {
            return true;
        }
    }
    false
}
