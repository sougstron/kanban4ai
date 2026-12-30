//! Subagents (TASK-594): child runs of a parent executor. A subagent is
//! stored as a task file (`kind: subagent`) so storage, sessions, provenance
//! and stats are shared, but it never enters a board column, the board
//! queue, Review, the bot reviewer, or landing. It is visible and controlled
//! only through its parent (`kanban sub …`):
//!
//! - it starts at once, outside the board queue, under its own caps
//!   (`orchestration.subagents`); spawn is refused at the parent's parallel
//!   limit, while the board-wide subagent limit queues eligible children;
//! - `sub done` makes it terminal and keeps its branch for the parent, which
//!   merges it into the parent's worktree (`sub merge`) or drops it
//!   (`sub discard`); the project only changes when the parent lands;
//! - a parent waiting with `sub wait` has no deadline: the last subagent to
//!   reach a terminal state wakes it directly, without the board queue and
//!   without spending `auto_resumes`. A stall watchdog replaces the ETA.

use std::fs;

use crate::agent::{backend_config, resolve_backend_name, stored_backend_models};
use crate::core::config::{AgentRole, OrchestrationSettings, SpawnHelperModel};
use crate::core::error::{KanbanError, Result};
use crate::core::models::{
    MessageKind, MessageRole, RunPhase, SessionStatus, SubCollected, SubState, Task, TaskKind,
    TaskStatus, WaitTrigger,
};
use crate::core::operations::{
    ChildState, Operations, PoolOutcome, RespawnOutcome, WaitWake, safe_session_component,
};
use crate::core::storage::NewTask;
use crate::core::timefmt;
use crate::core::vcs;

fn ready(trigger: WaitTrigger, states: &[ChildState]) -> bool {
    match trigger {
        WaitTrigger::Subagents => states.iter().all(|s| s.terminal),
        WaitTrigger::AnySubagent => states.iter().any(|s| s.terminal),
    }
}

/// `kanban sub spawn`. `from_parent: None` resolves to "not readonly": a
/// writing subagent starts from a snapshot of the parent's worktree,
/// uncommitted edits included.
#[derive(Debug, Default, Clone)]
pub struct SubSpawnRequest {
    pub parent_id: String,
    pub title: String,
    pub description: String,
    pub backend: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub readonly: bool,
    pub from_parent: Option<bool>,
    /// `sub spawn --context`: excerpts the parent hands over, already read
    /// from their files. Capped by `subagents.context_budget_chars`.
    pub context: Option<String>,
}

/// Result of `kanban sub wait`.
#[derive(Debug)]
pub enum SubWait {
    /// Every target is already terminal; nothing was declared.
    Finished(Vec<ChildState>),
    /// A trigger wait is declared; the agent must end its reply.
    Waiting(Vec<ChildState>),
}

/// Grace before a running subagent whose session ended without `sub done`
/// and without a scheduled restart is treated as crashed: covers the moment
/// between a crash and its restart being scheduled.
const ORPHAN_GRACE_SECS: i64 = 60;

/// Missed wrapper heartbeat intervals after which a running subagent counts
/// as crashed. The wrapper beats every interval plus the heartbeat command's
/// own run time, so fewer than three intervals reads slow beats as a crash.
const STALE_HEARTBEAT_INTERVALS: i64 = 3;

/// Extra seconds on top of [`STALE_HEARTBEAT_INTERVALS`] that absorb a slow
/// heartbeat command or a busy host.
const STALE_HEARTBEAT_MARGIN_SECS: i64 = 60;

/// Longest provider-limit reset a crashed subagent waits for; a later reset
/// fails it so the parent is not blocked for hours.
const MAX_SUBAGENT_RESTART_WAIT_SECS: i64 = 30 * 60;

/// Maximum time after a restart is due to confirm the old process stopped.
const UNCONFIRMED_STOP_TIMEOUT_SECS: i64 = 60;

/// `text` cut to `budget` characters, saying so when it was cut.
fn cap_chars(text: &str, budget: usize) -> String {
    if text.chars().count() <= budget {
        return text.to_owned();
    }
    let kept: String = text.chars().take(budget).collect();
    format!("{kept}\n…(cut at subagents.context_budget_chars = {budget})")
}

fn require_orchestrator_role(role: AgentRole) -> Result<()> {
    if role == AgentRole::Executor {
        return Err(KanbanError::Permission(
            "executor role is solo. Select auto or the orchestrator role to run subagents".into(),
        ));
    }
    Ok(())
}

/// Seconds a subagent has run: from creation to its finish (or `now`).
pub fn subagent_elapsed(task: &Task, now: chrono::NaiveDateTime) -> i64 {
    let end = if task.sub_state.is_some_and(SubState::is_terminal) {
        task.completed_at.unwrap_or(now)
    } else {
        now
    };
    (end - task.created_at).num_seconds().max(0)
}

/// `45s`, `12m`, `1h04m`: a duration short enough for one table cell.
pub fn short_elapsed(seconds: i64) -> String {
    let (h, m) = (seconds / 3600, (seconds % 3600) / 60);
    if h > 0 {
        format!("{h}h{m:02}m")
    } else if m > 0 {
        format!("{m}m")
    } else {
        format!("{seconds}s")
    }
}

/// The `Files:` line of a subagent's summary, if the summary follows the
/// structured shape the subagent prompt asks for.
pub fn files_line(task: &Task) -> Option<String> {
    let text = task.sub_summary.as_deref().unwrap_or("").trim();
    text.lines()
        .skip(1)
        .map(str::trim)
        .find(|line| line.starts_with("Files:"))
        .map(str::to_owned)
}

/// The first line of a subagent's summary (or its failure reason), at most
/// `max` characters.
pub fn summary_line(task: &Task, max: usize) -> String {
    let text = task
        .sub_summary
        .as_deref()
        .or(task.sub_reason.as_deref())
        .unwrap_or("")
        .trim();
    let line = text.lines().next().unwrap_or("").trim();
    if line.chars().count() > max {
        let cut: String = line.chars().take(max.saturating_sub(1)).collect();
        format!("{cut}…")
    } else {
        line.to_owned()
    }
}

/// A subagent's state label: its sub-state, with what the parent did with
/// the result once collected.
pub fn state_label(task: &Task) -> String {
    let state = sub_state_name(task);
    match task.sub_collected {
        Some(collected) => format!("{state}/{collected}"),
        None => state.to_owned(),
    }
}

/// A subagent's live state name: a running one whose crash restart is
/// pending reads `restarting`, never `running`.
pub fn sub_state_name(task: &Task) -> &'static str {
    match task.sub_state {
        Some(SubState::Running) if task.restart_at.is_some() => "restarting",
        Some(state) => state.as_str(),
        None => "queued",
    }
}

impl Operations {
    /// Subagents of `parent_id`, oldest first (the parent's FIFO order).
    pub fn subagents_of(&self, parent_id: &str) -> Result<Vec<Task>> {
        self.list_subagents(Some(parent_id))
    }

    /// Every subagent on the board (or of one parent), oldest first.
    pub fn list_subagents(&self, parent_id: Option<&str>) -> Result<Vec<Task>> {
        let mut subs: Vec<Task> = self
            .storage
            .list_tasks(None)?
            .into_iter()
            .filter(|task| {
                task.is_subagent()
                    && parent_id.is_none_or(|parent| task.parent_task.as_deref() == Some(parent))
            })
            .collect();
        subs.sort_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));
        Ok(subs)
    }

    pub fn live_subagents(&self, parent_id: &str) -> Result<Vec<Task>> {
        Ok(self
            .subagents_of(parent_id)?
            .into_iter()
            .filter(Task::is_live_subagent)
            .collect())
    }

    /// Create a subagent of the parent whose executor session is
    /// `session_id` and start it (or queue it behind its siblings).
    pub fn sub_spawn(&self, request: SubSpawnRequest, session_id: &str) -> Result<Task> {
        let id = {
            let _guard = self.storage.lock()?;
            let parent = self
                .storage
                .load_task(&request.parent_id)?
                .ok_or_else(|| KanbanError::Invalid("parent task not found".into()))?;
            self.require_current_agent_session(&parent, session_id)?;
            let board = self.config.load()?;
            require_orchestrator_role(board.task_role(&parent))?;
            // An orchestrator-role planner investigates through readonly
            // children before it submits the graph.
            let planning = parent.run_phase == Some(RunPhase::Orchestrate);
            if planning && !request.readonly {
                return Err(KanbanError::Permission(
                    "the planner may only spawn readonly investigation subagents".into(),
                ));
            }
            if !planning && !matches!(parent.run_phase, None | Some(RunPhase::Execute)) {
                return Err(KanbanError::Permission(
                    "only the parent's executor or planner session may spawn subagents".into(),
                ));
            }
            let orch = OrchestrationSettings::from_mapping(&board.orchestration);
            let guidance = format!(
                "omit --backend/--model/--effort to use the board's subagent model ({}); to override use e.g. --backend claude --model haiku",
                board.task_subagent_model(&parent).as_str()
            );
            if let Some(backend) = request.backend.as_deref()
                && !board.agents.contains_key(backend)
            {
                return Err(KanbanError::Invalid(format!(
                    "unknown backend '{backend}'; {guidance}"
                )));
            }
            let backend = request
                .backend
                .clone()
                .unwrap_or_else(|| resolve_backend_name(&board, &parent));
            if let Some(model) = request.model.as_deref() {
                let profile = matches!(
                    model,
                    "same" | "executor_middle" | "executor_cheap" | "middle" | "cheap"
                ) || orch.roles.contains_key(model);
                let backend_prefix = model
                    .split_once('/')
                    .is_some_and(|(prefix, _)| board.agents.contains_key(prefix));
                if profile
                    || (backend_prefix
                        && !matches!(backend.as_str(), "opencode" | "pi" | "omp" | "omo"))
                {
                    return Err(KanbanError::Invalid(format!(
                        "invalid subagent model '{model}'; {guidance}"
                    )));
                }
                let command = backend_config(&board, &backend)?.command;
                if let Some(models) = stored_backend_models(&backend, &command)
                    && !models.iter().any(|known| known == model)
                {
                    eprintln!(
                        "warning: model '{model}' is absent from the cached {backend} catalog"
                    );
                }
            }
            let max_depth = orch.subagents.max_depth;
            if self.subagent_depth(&parent)? >= max_depth {
                return Err(KanbanError::Permission(format!(
                    "{} reached orchestration.subagents.max_depth ({max_depth})",
                    parent.id
                )));
            }
            let children = self.subagents_of(&parent.id)?;
            let live_children = children.iter().filter(|task| task.is_live_subagent());
            if let Some(existing) = live_children.clone().find(|task| {
                task.title == request.title && task.description.trim() == request.description.trim()
            }) {
                return Err(KanbanError::Permission(format!(
                    "live subagent {} already has the same title and description",
                    existing.id
                )));
            }
            let live = live_children.count();
            let max_parallel = orch.subagents.max_parallel_per_parent;
            if live >= max_parallel {
                return Err(KanbanError::Permission(format!(
                    "{} already has {live} live subagents (max_parallel_per_parent={max_parallel}); wait for previous subagents with `kanban sub wait` and retry",
                    parent.id
                )));
            }
            let max_children = orch
                .subagents
                .max_children
                .unwrap_or(orch.spawn.max_children);
            let created_this_attempt = children
                .iter()
                .filter(|child| {
                    parent
                        .completed_at
                        .is_none_or(|submitted| child.created_at > submitted)
                })
                .count();
            if created_this_attempt >= max_children {
                return Err(KanbanError::Permission(format!(
                    "{} reached orchestration.subagents.max_children ({max_children})",
                    parent.id
                )));
            }
            let explicit =
                request.backend.is_some() || request.model.is_some() || request.effort.is_some();
            let purpose = super::coordination::child_phase(&request.title, request.readonly);
            let mut request = request;
            let candidate = (!explicit)
                .then(|| board.child_candidate(purpose))
                .flatten();
            let profile = if let Some(candidate) = candidate.as_ref() {
                request.backend = candidate.backend.clone();
                request.model = candidate.model.clone();
                request.effort = candidate.effort.clone();
                None
            } else if explicit {
                None
            } else {
                match board.task_subagent_model(&parent) {
                    SpawnHelperModel::Same => None,
                    SpawnHelperModel::ExecutorMiddle => Some("middle"),
                    SpawnHelperModel::ExecutorCheap => Some("cheap"),
                }
            }
            .filter(|profile| {
                if *profile == "middle" {
                    !orch.executors.middle.is_empty()
                } else {
                    !orch.executors.cheap.is_empty()
                }
            });
            let from_parent = request.from_parent.unwrap_or(!request.readonly);
            let seed = if from_parent {
                self.parent_snapshot(&parent)?
            } else {
                None
            };
            let same_backend = candidate.is_none()
                && (request.backend.is_none() || request.backend == parent.agent_backend);
            let context = request
                .context
                .as_deref()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(|text| cap_chars(text, orch.subagents.context_budget_chars));
            let task_id = self.storage.get_next_subagent_id(&parent.id)?;
            let new_task = NewTask {
                title: request.title,
                description: request.description,
                agent_backend: if profile.is_some() {
                    None
                } else {
                    request.backend.or(parent.agent_backend.clone())
                },
                ai_model: if profile.is_some() {
                    None
                } else {
                    request
                        .model
                        .or_else(|| same_backend.then(|| parent.ai_model.clone()).flatten())
                },
                ai_effort: if profile.is_some() {
                    None
                } else {
                    request
                        .effort
                        .or_else(|| same_backend.then(|| parent.ai_effort.clone()).flatten())
                },
                agent_name: if let Some(candidate) = candidate {
                    candidate.agent
                } else if profile.is_none() && same_backend {
                    parent.agent_name.clone()
                } else {
                    None
                },
                explicit_assignment: profile.is_none(),
                permission: if request.readonly {
                    Some("readonly".into())
                } else {
                    parent.permission().map(str::to_owned)
                },
                // Questions are always refused: unclear points go into the
                // summary the parent reads.
                silence: true,
                parent_task: Some(parent.id.clone()),
                role_profile: profile.map(str::to_owned),
                ..NewTask::default()
            };
            let new_task = Self::materialize_new_task(&board, new_task)?;
            let task = self.storage.create_task_with_id(
                new_task,
                TaskStatus::InProgress,
                task_id,
                |task| {
                    task.kind = Some(TaskKind::Subagent);
                    task.sub_state = Some(SubState::Queued);
                    // Legacy readers use spawned.
                    task.spawned = true;
                    task.explicit_assignment = profile.is_none();
                    task.seed_commit = seed.clone();
                    task.sub_context = context;
                },
            )?;
            let threads = self.thread_manager()?;
            threads.post_board_note(
                &parent.id,
                &format!(
                    "Subagent {}: {}. Read its result with kanban sub output {}.",
                    task.id, task.title, task.id
                ),
            )?;
            threads.post_board_note(
                &task.id,
                &match &seed {
                    Some(seed) => format!(
                        "Subagent of {} (worktree seeded from the parent's worktree at {seed}).",
                        parent.id
                    ),
                    None => format!("Subagent of {}.", parent.id),
                },
            )?;
            task.id
        };
        self.start_queued_subagents()?;
        self.storage
            .load_task(&id)?
            .ok_or_else(|| KanbanError::Invalid(format!("subagent {id} vanished")))
    }

    fn subagent_depth(&self, task: &Task) -> Result<u32> {
        let mut depth = 0;
        let mut current = task.clone();
        let mut visited = std::collections::HashSet::new();
        while current.is_subagent() {
            if !visited.insert(current.id) {
                return Err(KanbanError::Invalid("cycle in subagent ancestry".into()));
            }
            depth += 1;
            let Some(parent) = current.parent_task.as_deref() else {
                break;
            };
            let Some(parent) = self.storage.load_task(parent)? else {
                break;
            };
            current = parent;
        }
        Ok(depth)
    }

    /// Snapshot the parent's isolated worktree (dirty files included)
    /// without touching its index or HEAD. `None` when the parent runs in
    /// the shared folder: a subagent's ordinary live snapshot of the project
    /// already sees the same files.
    fn parent_snapshot(&self, parent: &Task) -> Result<Option<String>> {
        let Some(path) = self.task_worktree_path(parent) else {
            return Ok(None);
        };
        let repo = vcs::detect(&path).ok_or_else(|| {
            KanbanError::Invalid(format!(
                "parent worktree {} is not a git checkout",
                path.display()
            ))
        })?;
        vcs::populate_worktree(&path)?;
        let snap = repo.snapshot(
            "HEAD",
            &format!("kanban: {} worktree snapshot for a subagent", parent.id),
        )?;
        Ok(Some(snap.as_str().to_string()))
    }

    /// Start queued subagents while their caps allow, oldest first. Returns
    /// the ids that started.
    pub fn start_queued_subagents(&self) -> Result<Vec<String>> {
        let mut started = Vec::new();
        for task in self.list_subagents(None)? {
            if task.sub_state == Some(SubState::Queued) && self.launch_subagent(&task.id)? {
                started.push(task.id);
            }
        }
        Ok(started)
    }

    /// Launch one queued subagent on a fresh session, bypassing the board
    /// queue. `false` when it is not queued, has no room under the
    /// `orchestration.subagents` caps, or its launch failed (it is then
    /// failed, which wakes the parent).
    fn launch_subagent(&self, task_id: &str) -> Result<bool> {
        let settings = self.config.get_orchestration()?.subagents;
        let session_id = {
            let _guard = self.storage.lock()?;
            let Some(mut task) = self.storage.load_task(task_id)? else {
                return Ok(false);
            };
            if !task.is_subagent() || task.sub_state != Some(SubState::Queued) {
                return Ok(false);
            }
            let running: Vec<Task> = self
                .list_subagents(None)?
                .into_iter()
                .filter(|t| t.sub_state == Some(SubState::Running))
                .collect();
            let siblings = running
                .iter()
                .filter(|t| t.parent_task == task.parent_task)
                .count();
            if running.len() >= settings.max_running_total
                || siblings >= settings.max_parallel_per_parent
            {
                return Ok(false);
            }
            if task.role_profile.is_some()
                && let PoolOutcome::Parked { blocked, .. } = self.apply_executor_pool(&mut task)?
            {
                drop(_guard);
                self.fail_subagent(
                    task_id,
                    &format!(
                        "every executor pool candidate is out of quota ({})",
                        blocked.join(", ")
                    ),
                )?;
                return Ok(false);
            }
            let backend = safe_session_component(&self.resolve_backend(&task)?);
            let session_id = self.fresh_session_id(&backend);
            task.status = TaskStatus::InProgress;
            task.run_phase = None;
            task.sub_state = Some(SubState::Running);
            task.sub_reason = None;
            task.restart_at = None;
            task.session = Some(session_id.clone());
            task.updated_at = timefmt::now();
            self.storage.save_task(&task)?;
            self.session_manager()
                .link_named_session(&task.id, &session_id, &task.title)?;
            session_id
        };
        match self.finish_launch(&session_id, self.launch_agent(task_id, &session_id, false)) {
            Ok(true) => Ok(true),
            Ok(false) => {
                let reason = if self.auto_launch_enabled()? {
                    "agent launch failed"
                } else {
                    "agent launch failed: auto_launch is disabled on this board"
                };
                self.fail_subagent(task_id, reason)?;
                Ok(false)
            }
            Err(err) => {
                self.fail_subagent(task_id, &format!("agent launch failed: {err}"))?;
                Ok(false)
            }
        }
    }

    /// `kanban sub done` (also what `kanban done` does from a subagent's
    /// session): record the summary as the subagent's result, commit its
    /// worktree onto its branch, and make it terminal — no Review, no bot
    /// reviewer, no landing. `session_id: None` is the human override.
    pub fn sub_done(
        &self,
        task_id: &str,
        session_id: Option<&str>,
        summary: Option<&str>,
    ) -> Result<Task> {
        let task = {
            let _guard = self.storage.lock()?;
            let mut task = self.load_subagent(task_id)?;
            if task.sub_state == Some(SubState::Done)
                && session_id.is_none_or(|s| task.session.as_deref() == Some(s))
            {
                return Ok(task);
            }
            if task.sub_state.is_some_and(SubState::is_terminal) {
                return Err(KanbanError::Invalid(format!(
                    "subagent {task_id} is already {}",
                    task.sub_state.map(|s| s.as_str()).unwrap_or("-")
                )));
            }
            if let Some(session_id) = session_id {
                self.require_current_agent_session(&task, session_id)?;
            }
            let summary = summary.map(str::trim).filter(|s| !s.is_empty());
            // The summary is the subagent's whole result: an agent may not
            // finish without one. A human override (no session) may.
            if session_id.is_some() && summary.is_none() {
                return Err(KanbanError::Invalid(format!(
                    "a subagent finishes with: kanban sub done {task_id} --session <session> \
                     --summary \"<result>\" (the summary is required and must not be empty)"
                )));
            }
            if let Some(summary) = summary {
                self.context_manager().append_context_with_session(
                    task_id,
                    summary,
                    "agent",
                    session_id,
                    &self.storage,
                )?;
                if let Some(current) = self.storage.load_task(task_id)? {
                    task = current;
                }
            }
            task.sub_summary = summary.map(str::to_owned);
            self.commit_subagent_work(&task, "result");
            self.finish_subagent(&mut task, SubState::Done, None)?;
            task
        };
        if let Some(session_id) = session_id {
            self.session_manager().close_session(session_id)?;
        }
        self.subagent_settled(&task);
        Ok(task)
    }

    /// `kanban sub cancel`: kill a live subagent and make it terminal.
    /// Cancelling a terminal subagent is a no-op.
    pub fn sub_cancel(&self, task_id: &str, reason: &str) -> Result<Task> {
        self.stop_subagent(task_id, SubState::Cancelled, reason, None)
            .map(|task| task.expect("unconditional subagent stop cannot be skipped"))
    }

    /// Mark a live subagent failed (launch failure, spent crash budget,
    /// stall watchdog) and wake its parent.
    pub fn fail_subagent(&self, task_id: &str, reason: &str) -> Result<Task> {
        self.stop_subagent(task_id, SubState::Failed, reason, None)
            .map(|task| task.expect("unconditional subagent stop cannot be skipped"))
    }

    /// Fail only the run still owned by `session_id`. Exit callbacks and
    /// watchdogs can arrive after a replacement session has claimed the task.
    pub(crate) fn fail_subagent_for_session(
        &self,
        task_id: &str,
        session_id: &str,
        reason: &str,
    ) -> Result<Option<Task>> {
        self.stop_subagent(task_id, SubState::Failed, reason, Some(session_id))
    }

    fn stop_subagent(
        &self,
        task_id: &str,
        state: SubState,
        reason: &str,
        expected_session: Option<&str>,
    ) -> Result<Option<Task>> {
        let (task, session) = {
            let _guard = self.storage.lock()?;
            let mut task = self.load_subagent(task_id)?;
            if task.sub_state.is_some_and(SubState::is_terminal) {
                return Ok(Some(task));
            }
            if expected_session.is_some_and(|expected| task.session.as_deref() != Some(expected)) {
                return Ok(None);
            }
            let session = task.session.clone();
            self.finish_subagent(&mut task, state, Some(reason))?;
            (task, session)
        };
        // Its own children go with it.
        let _ = self.cancel_live_subagents(task_id, &format!("parent {task_id} {state}"));
        if let Some(session) = session {
            let sessions = self.session_manager();
            if sessions.is_session_active(&session) {
                if state == SubState::Failed {
                    sessions.crash_session(&session)?;
                } else {
                    sessions.close_session(&session)?;
                }
            }
            // Stop both tmux hosts and tracked background process groups. The
            // latter is needed when a backend keeps compacting after reply.
            if let Err(err) =
                crate::agent::stop_for_handoff(&self.storage.project_path, &session, || Ok(()))
            {
                let _ = self.thread_manager().and_then(|threads| {
                    threads.post_board_note(
                        task_id,
                        &format!("Subagent process stop failed for {session}: {err}"),
                    )
                });
            }
        }
        self.commit_subagent_work(&task, state.as_str());
        if let Some(parent) = task.parent_task.as_deref() {
            let _ = self.thread_manager().and_then(|threads| {
                threads.post_board_note(parent, &format!("Subagent {} {state}: {reason}", task.id))
            });
        }
        self.subagent_settled(&task);
        Ok(Some(task))
    }

    /// Stop the process of a crashed subagent session that is about to be
    /// replaced. Returns `true` only when the process is confirmed gone: a
    /// process that already exited counts, while a kill or stop that failed
    /// or was refused is noted on the subagent's thread and returns `false`.
    fn stop_crashed_session(&self, task_id: &str, session_id: &str) -> bool {
        let sessions = self.session_manager();
        if sessions.is_session_active(session_id) {
            let _ = sessions.crash_session(session_id);
        }
        if crate::agent::session_exists(session_id) {
            return match crate::agent::kill_session(session_id) {
                Ok(true) => true,
                Ok(false) => {
                    self.post_queue_note(
                        task_id,
                        &format!(
                            "⚠ stop of crashed session {session_id} not confirmed: tmux kill-session failed"
                        ),
                    );
                    false
                }
                Err(err) => {
                    self.post_queue_note(
                        task_id,
                        &format!("⚠ stop of crashed session {session_id} failed: {err}"),
                    );
                    false
                }
            };
        }
        if !self.background_process_alive(session_id) {
            return true;
        }
        match crate::agent::stop_for_handoff(&self.storage.project_path, session_id, || Ok(())) {
            Ok(()) => true,
            Err(err) => {
                self.post_queue_note(
                    task_id,
                    &format!("⚠ stop of crashed session {session_id} failed: {err}"),
                );
                false
            }
        }
    }

    /// Whether the background process group recorded for `session_id` still
    /// runs. No (or an unreadable) PID record reads as gone.
    fn background_process_alive(&self, session_id: &str) -> bool {
        let pid = fs::read_to_string(self.storage.logs_dir.join(format!("{session_id}.pid")))
            .ok()
            .and_then(|record| record.split_whitespace().next()?.parse::<i32>().ok())
            .filter(|pid| *pid > 1);
        #[cfg(unix)]
        if let Some(pid) = pid {
            return unsafe { libc::kill(-pid, 0) } == 0
                || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
        }
        let _ = pid;
        false
    }

    /// Make `task` terminal under the board lock held by the caller. The
    /// board column becomes `done` only for older readers.
    fn finish_subagent(
        &self,
        task: &mut Task,
        state: SubState,
        reason: Option<&str>,
    ) -> Result<()> {
        let now = timefmt::now();
        task.sub_state = Some(state);
        task.sub_reason = reason.map(str::to_owned);
        task.status = TaskStatus::Done;
        task.run_phase = None;
        task.restart_at = None;
        task.completed_at = Some(now);
        task.updated_at = now;
        self.storage.save_task(task)?;
        self.post_queue_note(
            &task.id,
            &match reason {
                Some(reason) => format!("■ subagent {state}: {reason}"),
                None => format!("■ subagent {state} — branch kept for the parent"),
            },
        );
        Ok(())
    }

    /// Best-effort commit of whatever the subagent left uncommitted in its
    /// worktree, so `sub output` and `sub merge` see it on the branch.
    fn commit_subagent_work(&self, task: &Task, what: &str) {
        let Some(path) = self.task_worktree_path(task) else {
            return;
        };
        let Some(repo) = vcs::detect(self.work_path()) else {
            return;
        };
        if let Err(err) = repo.commit_all(&path, &format!("kanban: subagent {} {what}", task.id)) {
            self.post_queue_note(
                &task.id,
                &format!("⚠ commit of subagent work failed: {err}"),
            );
        }
    }

    /// Cancel (and kill) every live subagent of `parent_id`. Used when the
    /// parent's run ends: back to To Do, stop, recover, a new run, a move,
    /// or `done --cancel-subagents`.
    pub fn cancel_live_subagents(&self, parent_id: &str, reason: &str) -> Result<Vec<String>> {
        let mut cancelled = Vec::new();
        for sub in self.live_subagents(parent_id)? {
            self.sub_cancel(&sub.id, reason)?;
            cancelled.push(sub.id);
        }
        Ok(cancelled)
    }

    /// Refuse when `parent_id` still has live subagents (the parent's
    /// `kanban done`).
    pub fn require_no_live_subagents(&self, parent_id: &str) -> Result<()> {
        Self::require_children_settled(parent_id, &self.subagents_of(parent_id)?)
    }

    pub(crate) fn require_children_settled(parent_id: &str, children: &[Task]) -> Result<()> {
        let live: Vec<_> = children
            .iter()
            .filter(|child| child.is_live_subagent())
            .map(|child| child.id.as_str())
            .collect();
        if live.is_empty() {
            return Ok(());
        }
        Err(KanbanError::Permission(format!(
            "{parent_id} has live subagents ({}). Wait with kanban sub wait, cancel them with \
             kanban sub cancel <id>, or use done --cancel-subagents to stop them before completion",
            live.join(", ")
        )))
    }

    /// Archive or delete a parent's subagents together with it.
    pub(crate) fn cascade_subagents(&self, parent_id: &str, to: Option<TaskStatus>) -> Result<()> {
        let _ = self.cancel_live_subagents(parent_id, &format!("parent {parent_id} closed"));
        for sub in self.subagents_of(parent_id)? {
            match to {
                Some(status) => {
                    let _guard = self.storage.lock()?;
                    if let Some(mut current) = self.storage.load_task(&sub.id)? {
                        let _ = self.clear_task_worktree(&mut current, true);
                        current.updated_at = timefmt::now();
                        current.set_status(status, current.updated_at);
                        self.storage.save_task(&current)?;
                    }
                }
                None => {
                    self.abandon_task(&sub.id)?;
                }
            }
        }
        Ok(())
    }

    /// Drop the worktrees and branches of a parent's subagents: the parent
    /// is Done, so nothing can merge them any more.
    pub(crate) fn clear_subagent_worktrees(&self, parent_id: &str) -> Result<()> {
        let _ = self.cancel_live_subagents(parent_id, &format!("parent {parent_id} done"));
        for sub in self.subagents_of(parent_id)? {
            let _guard = self.storage.lock()?;
            if let Some(mut current) = self.storage.load_task(&sub.id)?
                && (current.worktree.is_some() || current.branch.is_some())
            {
                let _ = self.clear_task_worktree(&mut current, true);
                self.storage.save_task(&current)?;
            }
        }
        Ok(())
    }

    /// `kanban sub merge`: merge a finished subagent's branch into the
    /// parent's worktree (its uncommitted edits are committed first so the
    /// merge cannot be refused over them). The project folder is untouched;
    /// it changes only when the parent lands. On conflict the markers are
    /// left in the parent's worktree and the subagent's branch is kept.
    pub fn sub_merge(&self, task_id: &str) -> Result<String> {
        let _guard = self.storage.lock()?;
        let mut sub = self.load_subagent(task_id)?;
        if !sub.sub_state.is_some_and(SubState::is_terminal) {
            return Err(KanbanError::Invalid(format!(
                "subagent {task_id} is still {}; wait for it first",
                sub.sub_state.map(|s| s.as_str()).unwrap_or("-")
            )));
        }
        if sub.sub_collected == Some(SubCollected::Discarded) {
            return Err(KanbanError::Invalid(format!(
                "subagent {task_id} was discarded"
            )));
        }
        let Some(branch) = sub.branch.clone() else {
            sub.sub_collected = Some(SubCollected::Merged);
            sub.updated_at = timefmt::now();
            self.storage.save_task(&sub)?;
            return Ok(format!(
                "{task_id} ran in the shared folder; its edits are already there"
            ));
        };
        let parent_id = sub.parent_task.clone().unwrap_or_default();
        let parent = self
            .storage
            .load_task(&parent_id)?
            .ok_or_else(|| KanbanError::Invalid(format!("parent {parent_id} not found")))?;
        let parent_wt = self.task_worktree_path(&parent).ok_or_else(|| {
            KanbanError::Invalid(format!(
                "parent {parent_id} has no isolated worktree; merge {branch} by hand"
            ))
        })?;
        let repo = vcs::detect(self.work_path()).ok_or_else(|| {
            KanbanError::Invalid("the work folder is not a git repository".into())
        })?;
        let parent_repo = vcs::detect(&parent_wt).ok_or_else(|| {
            KanbanError::Invalid("the parent's worktree is not a git repository".into())
        })?;
        self.commit_subagent_work(&sub, "work at merge");
        repo.commit_all(
            &parent_wt,
            &format!("kanban: {parent_id} work before merging subagent {task_id}"),
        )?;
        let before = parent_repo.head_oid()?;
        let child_tip = repo
            .read_ref(&format!("refs/heads/{branch}"))?
            .ok_or_else(|| KanbanError::Invalid(format!("subagent branch {branch} not found")))?;
        let conflicts = repo.merge_branch_into_worktree(
            &parent_wt,
            &branch,
            &format!("kanban: merge subagent {task_id} into {parent_id}"),
        )?;
        if !conflicts.is_empty() {
            let message = format!(
                "merge conflict merging {branch} into {}: {} — resolve the markers there and commit",
                parent_wt.display(),
                conflicts.join(", ")
            );
            self.post_queue_note(task_id, &format!("⇩ {message}"));
            return Err(KanbanError::Invalid(message));
        }
        let after = parent_repo.head_oid()?;
        // A conflict resolved and committed in the worktree can leave this merge up to date.
        let resolved_base = (before == after
            && parent_repo.read_ref(&format!("{before}^2"))?.as_ref() == Some(&child_tip))
        .then(|| format!("{before}^1"));
        let before = resolved_base.as_deref().unwrap_or(before.as_str());
        sub.sub_merged_changes |= sub.base_commit.as_deref().is_some_and(|base| {
            vcs::project_commits_differ(&parent_wt, base, child_tip.as_str())
                && vcs::project_commits_differ(&parent_wt, before, after.as_str())
        });
        sub.integration = crate::core::models::IntegrationState::Landed;
        sub.sub_collected = Some(SubCollected::Merged);
        sub.updated_at = timefmt::now();
        self.storage.save_task(&sub)?;
        let problems = self.clear_task_worktree(&mut sub, true);
        self.storage.save_task(&sub)?;
        let message = format!("merged {branch} into {parent_id}'s worktree");
        self.post_queue_note(task_id, &format!("⇩ {message}"));
        if !problems.is_empty() {
            self.post_queue_note(
                task_id,
                &format!("⚠ cleanup after merge failed: {}", problems.join("; ")),
            );
        }
        Ok(message)
    }

    /// `kanban sub discard`: drop a finished subagent's worktree and branch.
    pub fn sub_discard(&self, task_id: &str) -> Result<()> {
        let _guard = self.storage.lock()?;
        let mut sub = self.load_subagent(task_id)?;
        if !sub.sub_state.is_some_and(SubState::is_terminal) {
            return Err(KanbanError::Invalid(format!(
                "subagent {task_id} is still running; cancel it first"
            )));
        }
        let problems = self.clear_task_worktree(&mut sub, true);
        if !problems.is_empty() {
            return Err(KanbanError::Invalid(problems.join("; ")));
        }
        sub.sub_collected = Some(SubCollected::Discarded);
        sub.sub_merged_changes = false;
        sub.updated_at = timefmt::now();
        self.storage.save_task(&sub)?;
        self.post_queue_note(task_id, "🧹 discarded — worktree and branch removed");
        Ok(())
    }

    /// `kanban sub send`: run a finished subagent again with a follow-up
    /// from the parent. It re-enters the parent's queue and continues its
    /// own branch and conversation.
    pub fn sub_send(&self, task_id: &str, message: &str) -> Result<Task> {
        {
            let _guard = self.storage.lock()?;
            let mut sub = self.load_subagent(task_id)?;
            let board = self.config.load()?;
            let parent_task = match sub.parent_task.as_deref() {
                Some(parent) => self.storage.load_task(parent)?,
                None => None,
            };
            require_orchestrator_role(
                parent_task.map_or_else(|| board.agent_role(), |parent| board.task_role(&parent)),
            )?;
            if !sub.sub_state.is_some_and(SubState::is_terminal) {
                return Err(KanbanError::Invalid(format!(
                    "subagent {task_id} is still running; wait for it first"
                )));
            }
            let parent = sub.parent_task.clone().unwrap_or_default();
            self.thread_manager()?.post_with_origin(
                task_id,
                MessageRole::System,
                MessageKind::Context,
                &format!("Follow-up from parent {parent}: {}", message.trim()),
                None,
                vec![],
                Some("kanban".to_string()),
                Some("kanban".to_string()),
            )?;
            sub.sub_state = Some(SubState::Queued);
            sub.sub_reason = None;
            sub.sub_summary = None;
            sub.sub_collected = None;
            sub.sub_merged_changes = false;
            sub.completed_at = None;
            sub.status = TaskStatus::InProgress;
            sub.integration = crate::core::models::IntegrationState::None;
            sub.reset_auto_restart();
            sub.updated_at = timefmt::now();
            self.storage.save_task(&sub)?;
        }
        self.start_queued_subagents()?;
        self.load_subagent(task_id)
    }

    /// Board-wide states of `ids` for `sub wait` / `sub list`.
    pub fn sub_states(&self, ids: &[String]) -> Result<Vec<ChildState>> {
        self.wait_poll(ids)
    }

    /// `kanban sub wait`: with no ids, every live subagent of the parent.
    /// Declares a wait with no deadline (`wait_trigger: subagents`) unless
    /// every target is already terminal.
    pub fn sub_wait(&self, parent_id: &str, session_id: &str, ids: &[String]) -> Result<SubWait> {
        self.wait_for_subagents(parent_id, session_id, ids, WaitTrigger::Subagents)
    }

    pub fn wait_for_subagents(
        &self,
        parent_id: &str,
        session_id: &str,
        ids: &[String],
        trigger: WaitTrigger,
    ) -> Result<SubWait> {
        let parent = self
            .storage
            .load_task(parent_id)?
            .ok_or_else(|| KanbanError::Invalid(format!("task {parent_id} not found")))?;
        self.require_current_agent_session(&parent, session_id)?;
        // Reap crashed subagents before deciding to wait: no daemon may be
        // pumping, and a dead child must not read as live.
        let _ = self.pump_subagents();
        let subs = self.subagents_of(parent_id)?;
        let targets: Vec<String> = if ids.is_empty() {
            subs.iter()
                .filter(|t| t.is_live_subagent())
                .map(|t| t.id.clone())
                .collect()
        } else {
            for id in ids {
                if !subs.iter().any(|t| &t.id == id) {
                    return Err(KanbanError::Invalid(format!(
                        "{id} is not a subagent of {parent_id}"
                    )));
                }
            }
            ids.to_vec()
        };
        if targets.is_empty() {
            let all: Vec<String> = subs.iter().map(|t| t.id.clone()).collect();
            return Ok(SubWait::Finished(self.sub_states(&all)?));
        }
        let states = self.sub_states(&targets)?;
        if ready(trigger, &states) {
            return Ok(SubWait::Finished(states));
        }
        let declared = self.session_manager().set_trigger_wait(
            session_id,
            trigger,
            targets.clone(),
            Some(format!(
                "{}subagents {}",
                if trigger == WaitTrigger::AnySubagent {
                    "any "
                } else {
                    ""
                },
                targets.join(", ")
            )),
        )?;
        if !declared {
            return Err(KanbanError::Permission(format!(
                "Session {session_id} is no longer active"
            )));
        }
        Ok(SubWait::Waiting(states))
    }

    /// One subagent became terminal (or its slot freed): start the next
    /// queued ones and wake a parent whose targets are now all terminal —
    /// right away, not on the next tick. Best effort.
    fn subagent_settled(&self, _task: &Task) {
        let _ = self.start_queued_subagents();
        let _ = self.wake_subagent_waits();
    }

    /// Wake every parent session in a `sub wait` whose targets are all
    /// terminal and whose process is gone. The parent relaunches directly —
    /// its family already held the slot — and the wake is not an
    /// auto-resume, so `auto_resumes` does not grow. The closed session is
    /// named on the new one (`resume_of`) so native resume can reopen it.
    /// The note is only the waited ids and states; the live table is inserted
    /// separately and is not copied into the thread. Fenced on the task's
    /// current session, so concurrent callers wake it exactly once.
    pub fn wake_subagent_waits(&self) -> Result<Vec<WaitWake>> {
        let session_mgr = self.session_manager();
        let heartbeat_timeout = self.config.get_threshold("session_heartbeat_timeout")?;
        let now = timefmt::now();
        let mut woken = Vec::new();
        for session in session_mgr.list_active_sessions() {
            let Some(trigger) = session.wait_trigger else {
                continue;
            };
            let states = self.sub_states(&session.wait_for)?;
            if !ready(trigger, &states) {
                continue;
            }
            let process_gone =
                session.wait_exited || (now - session.last_seen).num_seconds() > heartbeat_timeout;
            if !process_gone {
                continue;
            }
            let Some(task) = self.storage.load_task(&session.task_id)? else {
                session_mgr.close_session(&session.id)?;
                continue;
            };
            let note = format!(
                "Subagents finished: {}",
                states
                    .iter()
                    .filter(|s| s.terminal)
                    .map(|s| format!("{} {}", s.id, s.state))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            match self.respawn_session(&session.task_id, &session.id, &note, None)? {
                RespawnOutcome::Spawned(new_session) => {
                    session_mgr.close_session(&session.id)?;
                    woken.push(WaitWake::Resumed {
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
                                "Subagents finished, but relaunch failed; {new_session} was marked crashed. Re-run or recover the task manually."
                            ),
                        );
                    }
                }
                RespawnOutcome::Noop => {
                    let still_owned = self.storage.load_task(&session.task_id)?.is_some_and(|t| {
                        t.status == TaskStatus::InProgress
                            && t.session.as_deref() == Some(session.id.as_str())
                    });
                    if still_owned && self.auto_launch_enabled()? {
                        continue;
                    }
                    if still_owned {
                        session_mgr.crash_session(&session.id)?;
                        if let Ok(notifier) = self.notifier() {
                            notifier.stranded(
                                &task.id,
                                &task.title,
                                "Subagents finished, but auto-launch is off. Re-run the task.",
                            );
                        }
                    } else {
                        session_mgr.close_session(&session.id)?;
                    }
                }
            }
        }
        Ok(woken)
    }

    /// The subagent pump, run from every dispatcher tick: restart crashed
    /// subagents whose backoff has passed, fail stalled or orphaned ones
    /// (the watchdog that replaces a wait ETA), start queued ones, and wake
    /// parents whose subagents all finished.
    pub fn pump_subagents(&self) -> Result<Vec<String>> {
        let settings = self.config.get_orchestration()?.subagents;
        let session_mgr = self.session_manager();
        let stale_after = crate::core::session::heartbeat_interval_secs(
            self.config.get_threshold("session_heartbeat_timeout")?,
        ) * STALE_HEARTBEAT_INTERVALS
            + STALE_HEARTBEAT_MARGIN_SECS;
        let now = timefmt::now();
        for task in self.list_subagents(None)? {
            if task.sub_state != Some(SubState::Running) {
                continue;
            }
            if let Some(at) = task.restart_at {
                if at <= now {
                    let _guard = self.storage.lock()?;
                    if let Some(mut current) = self.storage.load_task(&task.id)?
                        && current.sub_state == Some(SubState::Running)
                        && current.restart_at.is_some()
                    {
                        // A crash verdict (lost heartbeat, orphan) does not
                        // prove the process is gone: stop it before the
                        // relaunch so two agents never share the worktree.
                        if let Some(old) = current.session.as_deref() {
                            if !self.stop_crashed_session(&current.id, old) {
                                // Keep `restart_at`: the next pump retries the
                                // stop. Past the cap, fail rather than relaunch
                                // beside a process that may still be alive.
                                if current.restart_at.is_some_and(|due| {
                                    now - due
                                        < chrono::Duration::seconds(UNCONFIRMED_STOP_TIMEOUT_SECS)
                                }) {
                                    continue;
                                }
                                drop(_guard);
                                self.fail_subagent_for_session(
                                    &task.id,
                                    old,
                                    "could not confirm crashed process stopped",
                                )?;
                                continue;
                            }
                        }
                        current.crash_restarts = current.crash_restarts.saturating_add(1);
                        current.restart_at = None;
                        current.sub_state = Some(SubState::Queued);
                        current.updated_at = now;
                        self.storage.save_task(&current)?;
                        self.post_queue_note(
                            &current.id,
                            &format!("↻ crash-restart {}", current.crash_restarts),
                        );
                    }
                }
                continue;
            }
            let session = task
                .session
                .as_deref()
                .and_then(|id| session_mgr.load_session(id));
            match session {
                Some(session) if session.status == SessionStatus::Active => {
                    if session.is_waiting() {
                        continue;
                    }
                    let silent = (now - session.last_seen).num_seconds();
                    if silent > stale_after {
                        // The wrapper heartbeats while the process lives, so
                        // missed beats mean the process (or its host) died.
                        session_mgr.crash_session(&session.id)?;
                        self.schedule_subagent_restart_for_session(
                            &task.id,
                            Some(&session.id),
                            None,
                            &format!("no heartbeat for {silent}s"),
                        )?;
                        continue;
                    }
                    let transcript = self
                        .storage
                        .logs_dir
                        .join(format!("{}.transcript.jsonl", session.id));
                    let backend = task.agent_backend.as_deref().unwrap_or("");
                    let (transcript_state, transcript_progress) =
                        crate::core::telemetry::transcript_watchdog(&transcript, backend);
                    match transcript_state {
                        crate::core::telemetry::TranscriptState::Complete => {
                            // Same as a clean exit without `sub done`: relaunch
                            // while the crash-restart budget lasts, else fail.
                            self.schedule_subagent_restart_for_session(
                                &task.id,
                                Some(&session.id),
                                None,
                                "backend run completed without sub done",
                            )?;
                            continue;
                        }
                        crate::core::telemetry::TranscriptState::Noise => {
                            // Do not let heartbeat/compaction churn extend a
                            // run with no actual assistant progress.
                            let idle = (now - session.started_at).num_seconds();
                            if idle > settings.stall_timeout {
                                self.fail_subagent_for_session(
                                    &task.id,
                                    &session.id,
                                    &format!(
                                        "stalled: no progress for {idle}s (stall_timeout {}s)",
                                        settings.stall_timeout
                                    ),
                                )?;
                            }
                            continue;
                        }
                        _ => {}
                    }
                    let progress = transcript_progress
                        .unwrap_or_else(|| self.session_progress(&session.id))
                        .max(session.started_at);
                    let idle = (now - progress).num_seconds();
                    if idle > settings.stall_timeout {
                        self.fail_subagent_for_session(
                            &task.id,
                            &session.id,
                            &format!(
                                "stalled: no progress for {idle}s (stall_timeout {}s)",
                                settings.stall_timeout
                            ),
                        )?;
                    }
                }
                Some(session) => {
                    let ended = session.ended_at.unwrap_or(session.last_seen);
                    if (now - ended).num_seconds() > ORPHAN_GRACE_SECS {
                        self.schedule_subagent_restart_for_session(
                            &task.id,
                            Some(&session.id),
                            None,
                            &format!("session {} ended without sub done", session.id),
                        )?;
                    }
                }
                None => {
                    // Legacy rows may be Running without a session id. They
                    // cannot be replaced in-place, so fail the still-running
                    // row and wake its parent instead of leaving it wedged.
                    self.fail_subagent(&task.id, "no agent session")?;
                }
            }
        }
        let started = self.start_queued_subagents()?;
        self.wake_subagent_waits()?;
        Ok(started)
    }

    /// Latest progress of a session: the newest write to its transcript or
    /// log. Heartbeats do not count — the launch wrapper heartbeats for as
    /// long as the process lives, hung or not.
    fn session_progress(&self, session_id: &str) -> chrono::NaiveDateTime {
        ["transcript.jsonl", "log"]
            .iter()
            .filter_map(|ext| {
                fs::metadata(self.storage.logs_dir.join(format!("{session_id}.{ext}")))
                    .and_then(|meta| meta.modified())
                    .ok()
            })
            .map(|modified| chrono::DateTime::<chrono::Local>::from(modified).naive_local())
            .max()
            .unwrap_or(chrono::NaiveDateTime::MIN)
    }

    /// Crash restart of a subagent: after `subagents.restart_delay_secs`
    /// (or a provider-limit reset at most [`MAX_SUBAGENT_RESTART_WAIT_SECS`]
    /// away) it re-enters the parent's queue, never the board queue. Once
    /// `subagents.crash_restarts` is spent the subagent fails, which wakes
    /// the parent.
    pub(crate) fn schedule_subagent_restart(
        &self,
        task_id: &str,
        deadline: Option<chrono::NaiveDateTime>,
        cause: &str,
    ) -> Result<bool> {
        self.schedule_subagent_restart_for_session(task_id, None, deadline, cause)
    }

    /// Schedule a restart only while the crashed session still owns the
    /// subagent. A late exit callback must not schedule a later run.
    pub(crate) fn schedule_subagent_restart_for_session(
        &self,
        task_id: &str,
        session_id: Option<&str>,
        deadline: Option<chrono::NaiveDateTime>,
        cause: &str,
    ) -> Result<bool> {
        let settings = self.config.get_orchestration()?.subagents;
        let spent = {
            let _guard = self.storage.lock()?;
            let Some(mut task) = self.storage.load_task(task_id)? else {
                return Ok(false);
            };
            if task.sub_state != Some(SubState::Running)
                || task.restart_at.is_some()
                || session_id.is_some_and(|session| task.session.as_deref() != Some(session))
            {
                return Ok(false);
            }
            let now = timefmt::now();
            let deadline = deadline.filter(|at| *at > now);
            if task.crash_restarts >= settings.crash_restarts {
                Some(format!("{cause}; crash-restart budget spent"))
            } else if let Some(at) =
                deadline.filter(|at| (*at - now).num_seconds() > MAX_SUBAGENT_RESTART_WAIT_SECS)
            {
                Some(format!(
                    "{cause}; provider limit resets at {}, too late to wait",
                    timefmt::format(&at)
                ))
            } else {
                let at = deadline.unwrap_or_else(|| {
                    now + chrono::Duration::seconds(
                        settings
                            .restart_delay_secs
                            .clamp(0, crate::core::config::MAX_SUBAGENT_RESTART_DELAY_SECS),
                    )
                });
                task.restart_at = Some(at);
                task.updated_at = now;
                self.storage.save_task(&task)?;
                self.post_queue_note(
                    task_id,
                    &format!(
                        "↻ subagent crash ({cause}); restart at {} (attempt {}/{})",
                        timefmt::format(&at),
                        task.crash_restarts + 1,
                        settings.crash_restarts
                    ),
                );
                None
            }
        };
        if let Some(reason) = spent {
            if let Some(session_id) = session_id {
                self.fail_subagent_for_session(task_id, session_id, &reason)?;
            } else {
                self.fail_subagent(task_id, &reason)?;
            }
            return Ok(false);
        }
        Ok(true)
    }

    /// The compact subagent table a parent reads in its
    /// prompt: id, state, time, title and one line of summary. `open_only`
    /// keeps the subagents still waiting to be collected and failed ones.
    /// Empty when there is nothing to list.
    pub fn subagent_table(&self, parent_id: &str, open_only: bool) -> Result<String> {
        let now = timefmt::now();
        let mut children = self.subagents_of(parent_id)?;
        let reviews = children
            .iter()
            .filter(|t| crate::core::coordination::phase(t) == "review")
            .count();
        children.retain(|task| !open_only || task.is_open_subagent());
        let keys = children
            .iter()
            .map(|t| (t.id.clone(), t.created_at))
            .collect::<Vec<_>>();
        let usage = crate::core::stats::tasks_analytics(self.data_root(), &keys);
        let budget = self
            .config
            .get_orchestration()?
            .subagents
            .fresh_token_budget;
        let rows: Vec<String> = children
            .iter()
            .map(|task| {
                format!(
                    "| {} | {} | {} | {} | {} |",
                    task.id,
                    state_label(task),
                    {
                        let mut cell = short_elapsed(subagent_elapsed(task, now));
                        let row = &usage[&task.id];
                        let fresh = row.breakdown.input;
                        if !row.breakdown.is_empty() {
                            cell.push_str(&format!(" {fresh}f"));
                            if budget > 0 && fresh.cast_unsigned() >= budget {
                                cell.push_str(" OVER");
                            }
                        }
                        cell
                    },
                    task.title.trim().replace('|', "/"),
                    {
                        let mut summary = summary_line(task, 120).replace('|', "/");
                        if task.sub_state == Some(SubState::Failed) {
                            summary.insert_str(0, "FAILED ");
                        }
                        if let Some(files) = files_line(task) {
                            summary.push_str("; ");
                            summary.push_str(&files.replace('|', "/"));
                        }
                        summary
                    }
                )
            })
            .collect();
        if rows.is_empty() {
            return Ok(String::new());
        }
        Ok(format!(
            "| id | state | time | title | summary |\n|---|---|---|---|---|\n{}\n{}",
            rows.join("\n"),
            if reviews >= 3 {
                format!("{reviews} reviews in family; check sub review before another round.\n")
            } else {
                String::new()
            }
        ))
    }

    /// `.kanban/instructions/subagent.md`: instructions only subagents read.
    pub fn subagent_instructions_path(&self) -> std::path::PathBuf {
        self.data_root()
            .join(".kanban")
            .join("instructions")
            .join("subagent.md")
    }

    /// The subagent instructions, empty when the file is missing.
    pub fn subagent_instructions(&self) -> String {
        fs::read_to_string(self.subagent_instructions_path()).unwrap_or_default()
    }

    /// Replace the subagent instructions. Clearing them empties an existing
    /// file (an empty file is skipped like a missing one) and never creates
    /// one.
    pub fn set_subagent_instructions(&self, text: &str) -> Result<()> {
        let path = self.subagent_instructions_path();
        let text = text.trim();
        if text == self.subagent_instructions().trim() {
            return Ok(());
        }
        if text.is_empty() && !path.exists() {
            return Ok(());
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let content = if text.is_empty() {
            String::new()
        } else {
            format!("{text}\n")
        };
        crate::core::storage::atomic_write_text(&path, &content)
    }

    fn load_subagent(&self, task_id: &str) -> Result<Task> {
        let task = self
            .storage
            .load_task(task_id)?
            .ok_or_else(|| KanbanError::Invalid(format!("task {task_id} not found")))?;
        if !task.is_subagent() {
            return Err(KanbanError::Invalid(format!("{task_id} is not a subagent")));
        }
        Ok(task)
    }
}
