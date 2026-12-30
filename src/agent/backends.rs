use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use serde_yaml_ng::{Mapping, Value};
use sha2::{Digest, Sha256};

use crate::agent::prompt::{build_agent_prompt, build_resume_prompt};
use crate::core::config::{
    AgentRole, BoardConfig, BotSettings, Config, OPENCODE_DEFAULT_AGENT, OrchestrationSettings,
    PromptmaxSettings, SAME_MODEL,
};
use crate::core::error::{KanbanError, Result};
use crate::core::global::AutoQuestions;
use crate::core::models::{Role, RunPhase, SessionStatus, Task};
use crate::core::project::Roots;
use crate::core::provenance;
use crate::core::session::SessionManager;
use crate::core::storage::atomic_write_text;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoLaunchConfig {
    pub enabled: bool,
    pub use_tmux: bool,
    pub terminal_fallback: bool,
    pub auto_complete_on_exit: bool,
    pub default_agent: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentBackendConfig {
    pub name: String,
    pub command: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub agent: Option<String>,
    pub extra_args: Vec<String>,
}

/// Resolved before any process starts; None preserves legacy argv exactly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedPermission {
    pub preset: Option<String>,
    pub extra_args: Vec<String>,
    pub warning: Option<String>,
}

/// Every permission warning starts with this, so the thread can tell a
/// restated warning from a changed one.
pub const PERMISSION_WARNING_TOPIC: &str = "Permission ";

pub fn resolve_permission(
    config: &BoardConfig,
    backend: &AgentBackendConfig,
    permission: Option<&str>,
    kanban_dir: &Path,
    work_dir: &Path,
) -> Result<ResolvedPermission> {
    let preset = permission
        .map(str::to_owned)
        .or_else(|| config.default_permission());
    let Some(name) = preset.as_deref() else {
        return Ok(ResolvedPermission {
            preset,
            extra_args: backend.extra_args.clone(),
            warning: None,
        });
    };
    let mut warning = None;
    let args = if let Some(args) = config.configured_permission_args(&backend.name, name)? {
        args
    } else {
        let full: Vec<&str> = match backend.name.as_str() {
            "claude" => vec!["--dangerously-skip-permissions"],
            "codex" => vec!["--dangerously-bypass-approvals-and-sandbox"],
            "grok" => vec!["--permission-mode", "bypassPermissions"],
            "opencode" | "kimi" | "pi" | "omp" | "omo" => vec![],
            _ => return Err(unsupported_permission(&backend.name, name)),
        };
        match (backend.name.as_str(), name) {
            (_, "full") => full.into_iter().map(str::to_owned).collect(),
            ("codex", "edits") => vec![
                "-c".into(),
                "sandbox_mode=\"workspace-write\"".into(),
                "-c".into(),
                "approval_policy=\"never\"".into(),
                "-c".into(),
                format!(
                    "sandbox_workspace_write.writable_roots={}",
                    serde_json::to_string(&[kanban_dir.to_string_lossy()])
                        .expect("strings serialize")
                ),
            ],
            (_, "readonly") => {
                let mut args: Vec<String> = full.into_iter().map(str::to_owned).collect();
                let enforcement = match backend.name.as_str() {
                    "claude" => {
                        args.push("--disallowedTools=Edit,Write,MultiEdit,NotebookEdit".into());
                        "file-edit tools disabled; shell and extension tools can still write"
                    }
                    "pi" | "omo" => {
                        args.extend(["--exclude-tools".into(), "edit,write".into()]);
                        "file-edit tools disabled; shell and extension tools can still write"
                    }
                    "grok" => {
                        args.extend([
                            "--disallowed-tools".into(),
                            "search_replace,write_file,apply_patch,edit_notebook".into(),
                        ]);
                        "file-edit tools disabled; shell and extension tools can still write"
                    }
                    _ => "prompt-only restriction; backend tools can still write",
                };
                warning = Some(format!(
                    "{PERMISSION_WARNING_TOPIC}readonly on {}: {enforcement}. Shell access is retained for kanban callbacks.",
                    backend.name
                ));
                args
            }
            _ => return Err(unsupported_permission(&backend.name, name)),
        }
    };
    // Presets own permission flags. Old default bypass flags must not override
    // a selected restriction. Unrelated extra_args remain in their original order.
    let mut extra_args = strip_permission_flags(&backend.name, &backend.extra_args);
    extra_args.extend(args.into_iter().map(|arg| {
        arg.replace("{kanban_dir}", &kanban_dir.to_string_lossy())
            .replace("{work_dir}", &work_dir.to_string_lossy())
    }));
    Ok(ResolvedPermission {
        preset,
        extra_args,
        warning,
    })
}

fn unsupported_permission(backend: &str, preset: &str) -> KanbanError {
    KanbanError::Invalid(format!(
        "permission preset '{preset}' is not supported by backend '{backend}'; define backends.{backend}.permissions.{preset} in config.yaml"
    ))
}

fn strip_permission_flags(backend: &str, args: &[String]) -> Vec<String> {
    let (switches, values): (&[&str], &[&str]) = match backend {
        "claude" => (
            &[
                "--dangerously-skip-permissions",
                "--allow-dangerously-skip-permissions",
            ],
            &[
                "--permission-mode",
                "--allowedTools",
                "--allowed-tools",
                "--disallowedTools",
                "--disallowed-tools",
            ],
        ),
        "codex" => (
            &[
                "--dangerously-bypass-approvals-and-sandbox",
                "--full-auto",
                "--approve-for-me",
            ],
            &["--sandbox", "-s", "--ask-for-approval", "-a", "--add-dir"],
        ),
        "grok" => (
            &["--always-approve"],
            &[
                "--permission-mode",
                "--disallowed-tools",
                "--disallowedTools",
                "--allowed-tools",
                "--allowedTools",
                "--tools",
            ],
        ),
        "kimi" => (&["--yolo", "--yes", "-y"], &[]),
        "omp" => (&["--auto-approve"], &["--approval-mode"]),
        "pi" | "omo" => (&[], &["--exclude-tools", "-xt"]),
        _ => (&[], &[]),
    };
    let mut result = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let flag = arg.split('=').next().unwrap_or(arg);
        if switches.contains(&flag) {
            i += 1;
        } else if values.contains(&flag) {
            i += if arg.contains('=') { 1 } else { 2 };
        } else if backend == "codex" && matches!(flag, "-c" | "--config") {
            let value = arg
                .split_once('=')
                .map(|(_, v)| v)
                .or_else(|| args.get(i + 1).map(String::as_str));
            let owns = value.is_some_and(|v| {
                v.starts_with("sandbox_")
                    || v.starts_with("approval_policy=")
                    || v.starts_with("permissions.")
            });
            let count = if arg.contains('=') { 1 } else { 2 };
            if !owns {
                result.extend(args[i..(i + count).min(args.len())].iter().cloned());
            }
            i += count;
        } else {
            result.push(arg.clone());
            i += 1;
        }
    }
    result
}

/// The backend, model, effort, and agent persona a launch actually uses:
/// the task's own fields where set, the backend's configured defaults
/// otherwise. [`Operations`](crate::core::operations::Operations) writes these
/// back onto the task so its fields keep describing the last session that ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchSettings {
    pub backend: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub agent: Option<String>,
}

/// Resolve the backend/model/effort/agent this launch will actually use.
///
/// A Design-phase task uses `orchestration.designer` (not the task's own
/// assignment) so the planning bot can differ from the executor. Everything
/// else — including a queued task that has not been claimed yet — uses the
/// task fields, falling back to the backend's configured defaults.
pub fn resolve_launch_settings(config: &BoardConfig, task: &Task) -> Result<LaunchSettings> {
    let orch = OrchestrationSettings::from_mapping(&config.orchestration);
    // The orchestrator runs on the task's own assignment on purpose: planning
    // a graph is the expensive judgment call, so the model is chosen per task
    // rather than board-wide (there is no `orchestration.orchestrator` bot).
    if task.run_phase == Some(RunPhase::Promptmax) && orch.promptmax_enabled_for(task) {
        return resolve_promptmax_launch_settings(config, task, &orch.promptmax);
    }
    if task.run_phase == Some(RunPhase::Design) && orch.designer_enabled_for(task) {
        return resolve_bot_launch_settings(config, &orch.designer);
    }
    if task.run_phase == Some(RunPhase::Review) && orch.reviewer_enabled_for(task) {
        return resolve_bot_launch_settings(config, &orch.reviewer.bot());
    }
    resolve_task_launch_settings(config, task)
}

/// Settings and phase a new run from the queue (or a first auto-launch) will
/// use. When the designer is enabled the task leaves `queued` as `design`
/// and occupies a designer slot; otherwise it starts executing immediately.
pub fn upcoming_run_plan(config: &BoardConfig, task: &Task) -> Result<(LaunchSettings, RunPhase)> {
    let orch = OrchestrationSettings::from_mapping(&config.orchestration);
    // Planning comes before everything: an orchestrated task decomposes into a
    // graph first and only runs itself (as the join node) once that graph is
    // finished. `orchestrated` gates it exactly like `designed` gates the
    // design phase, so a crash restart mid-graph never re-plans.
    if orchestrator_pending(task) {
        return Ok((
            resolve_task_launch_settings(config, task)?,
            RunPhase::Orchestrate,
        ));
    }
    // Two ways a run must go straight to the executor. `designed`: the plan is
    // already on the thread, so a crash restart (or any other re-queue) of an
    // execute-phase task resumes the work instead of re-planning it — the
    // counter-free flag is what makes that decidable, since `review_rounds` is
    // still 0 all through the first execute phase. `review_rounds > 0`: after a
    // bot-review bounce the dispatcher must restart the task's own bot even if
    // no designer pass ever ran (the designer may have been switched on
    // mid-flight), because the requested edits are already folded into the
    // thread for the executor.
    // The promptmaxer writes the executor's brief before anything else runs
    // (the designer then plans with that brief in hand); `promptmaxed` gates
    // it the same way `designed` gates design.
    if promptmax_pending(&orch, task) {
        return Ok((
            resolve_promptmax_launch_settings(config, task, &orch.promptmax)?,
            RunPhase::Promptmax,
        ));
    }
    if orch.designer_enabled_for(task) && !task.designed && task.review_rounds == 0 {
        Ok((
            resolve_bot_launch_settings(config, &orch.designer)?,
            RunPhase::Design,
        ))
    } else {
        Ok((
            resolve_task_launch_settings(config, task)?,
            RunPhase::Execute,
        ))
    }
}

/// Whether this task still owes an orchestrator pass. A per-task opt-in with
/// no board-wide switch: an orchestrated run spends a whole graph of sessions.
/// A bot-review bounce (`review_rounds > 0`) is the executor's work coming
/// back, never a reason to re-plan.
pub fn orchestrator_pending(task: &Task) -> bool {
    task.use_orchestrator && !task.orchestrated && task.review_rounds == 0
}

/// Whether this task still owes a promptmaxer pass. A design that already ran
/// or a bot-review bounce means the brief's moment has passed.
pub fn promptmax_pending(orch: &OrchestrationSettings, task: &Task) -> bool {
    orch.promptmax_enabled_for(task)
        && !task.promptmaxed
        && !task.designed
        && task.review_rounds == 0
}

/// Launch settings of the promptmaxer. Model `same` runs it on the task's own
/// backend and model (its effort and agent still apply when set); anything
/// else is an ordinary role bot.
pub fn resolve_promptmax_launch_settings(
    config: &BoardConfig,
    task: &Task,
    settings: &PromptmaxSettings,
) -> Result<LaunchSettings> {
    let bot = &settings.bot;
    if bot.model.as_deref().map(str::trim) != Some(SAME_MODEL) {
        return resolve_bot_launch_settings(config, bot);
    }
    let mut launch = resolve_task_launch_settings(config, task)?;
    let set = |value: &Option<String>| value.clone().filter(|v| !v.trim().is_empty());
    if let Some(effort) = set(&bot.effort) {
        launch.effort = Some(effort);
    }
    if let Some(agent) = set(&bot.agent) {
        launch.agent = Some(agent);
    }
    Ok(launch)
}

/// Launch settings from the task's own assignment (the executor bot).
pub fn resolve_task_launch_settings(config: &BoardConfig, task: &Task) -> Result<LaunchSettings> {
    let backend = resolve_backend_name(config, task);
    let backend_config = backend_config(config, &backend)?;
    Ok(LaunchSettings {
        model: pick_setting(&task.ai_model, backend_config.model),
        effort: pick_setting(&task.ai_effort, backend_config.effort),
        agent: default_opencode_agent(
            &backend,
            pick_setting(&task.agent_name, backend_config.agent),
        ),
        backend,
    })
}

/// Launch settings from a role bot (`orchestration.designer` / reviewer).
/// A missing backend falls back to `auto_launch.default_agent`; missing
/// model/effort/agent inherit that backend's configured defaults.
pub fn resolve_bot_launch_settings(
    config: &BoardConfig,
    bot: &BotSettings,
) -> Result<LaunchSettings> {
    let requested = bot
        .backend
        .clone()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| auto_launch_config(config).default_agent);
    let backend = if config.agents.contains_key(requested.as_str()) {
        requested
    } else {
        "opencode".to_string()
    };
    let backend_config = backend_config(config, &backend)?;
    Ok(LaunchSettings {
        model: pick_setting(&bot.model, backend_config.model),
        effort: pick_setting(&bot.effort, backend_config.effort),
        agent: default_opencode_agent(&backend, pick_setting(&bot.agent, backend_config.agent)),
        backend,
    })
}

/// Opencode's persona flag is `--agent`. An empty config and an empty task
/// both mean [`OPENCODE_DEFAULT_AGENT`]; other backends have no persona flag.
fn default_opencode_agent(backend: &str, agent: Option<String>) -> Option<String> {
    if backend == "opencode" {
        agent.or_else(|| Some(OPENCODE_DEFAULT_AGENT.to_string()))
    } else {
        agent
    }
}

fn pick_setting(value: &Option<String>, default: Option<String>) -> Option<String> {
    value
        .clone()
        .or(default)
        .filter(|value| !value.trim().is_empty())
}

fn blank(value: &Option<String>) -> bool {
    value.as_deref().is_none_or(|s| s.trim().is_empty())
}

/// Write the backend/model/effort/agent a launch would resolve onto any
/// blank task fields. Create/save use this so "Default" in the form becomes
/// the concrete board defaults instead of leaving the task empty (which the
/// detail view shows as `-` and stats bucket as `unknown`).
pub fn materialize_task_launch_settings(config: &BoardConfig, task: &mut Task) -> Result<()> {
    let settings = resolve_task_launch_settings(config, task)?;
    if blank(&task.agent_backend) {
        task.agent_backend = Some(settings.backend);
    }
    if blank(&task.ai_model) {
        task.ai_model = settings.model;
    }
    if blank(&task.ai_effort) {
        task.ai_effort = settings.effort;
    }
    if blank(&task.agent_name) {
        task.agent_name = settings.agent;
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchPlan {
    pub permission_warning: Option<String>,
    pub backend: String,
    pub task_id: String,
    pub command: String,
    pub model: Option<String>,
    pub args: Vec<String>,
    pub prompt: String,
    /// Assembled prompt on disk. The wrapper appends its contents or an
    /// omp file reference without putting the body on the tmux/`bash -c` argv.
    pub prompt_file: Option<PathBuf>,
    pub log_file: PathBuf,
    /// Machine transcript of the run (claude `--output-format stream-json`
    /// JSONL), harvested at exit into an input-provenance manifest. `None` for
    /// backends without a parseable transcript, whose stdout is teed straight
    /// to `log_file` unchanged.
    pub transcript_file: Option<PathBuf>,
    pub session_id: String,
    pub auto_complete_on_exit: bool,
    /// Interval for the wrapper's background heartbeat, derived from the
    /// board's `session_heartbeat_timeout` so a live agent process is never
    /// marked crashed while it works without calling heartbeat itself.
    pub heartbeat_interval_secs: i64,
    /// Requested opencode agent name whose registered form must be resolved
    /// via `opencode agent list` inside the wrapper script at run time.
    /// Resolving here would block the caller (the TUI event loop) on a
    /// multi-second opencode CLI startup; deferring it moves that wait into
    /// the spawned session. `args` carries the requested name as the
    /// `--agent` value; the wrapper substitutes the resolved one.
    pub resolve_agent: Option<String>,
    /// Native Codex/pi/omp conversation reopened for this board relaunch. `None`
    /// means a fresh backend session and the full prompt.
    pub resumed_backend_session: Option<String>,
    /// The run happens in the task's isolated worktree, which the launcher
    /// creates without files (a large checkout would block the caller — the
    /// TUI event loop). The wrapper populates it via `kanban
    /// checkout-worktree` before the agent starts.
    pub checkout_worktree: bool,
}

/// Linux counts the terminating NUL toward its 128 KiB per-argument limit
/// on 4 KiB pages. Keep short omp messages as plain text, not attachments.
pub(super) fn omp_prompt_reference(backend: &str, prompt: &str, file: &Path) -> Option<String> {
    (backend == "omp" && prompt.len() >= 128 * 1024).then(|| format!("@{}", file.display()))
}

/// Build the plan for one agent run. Board files (config, prompt, log,
/// transcript) come from `data_root`; the process itself is started in
/// `work_path` by [`crate::agent::tmux::spawn_plan`].
pub fn build_launch_plan<'a>(
    roots: impl Into<Roots<'a>>,
    task: &Task,
    session_id: &str,
    revert: bool,
) -> Result<LaunchPlan> {
    let roots = roots.into();
    let loader = Config::new(roots.data_root);
    let config = loader.load()?;
    let coordinating_orchestrator = !revert
        && !task.is_subagent()
        && matches!(task.run_phase, None | Some(RunPhase::Execute))
        && config.task_role(task) == AgentRole::Orchestrator;
    if coordinating_orchestrator {
        let orch = OrchestrationSettings::from_mapping(&config.orchestration);
        if orch.subagents.max_depth == 0 {
            return Err(KanbanError::Invalid(
                "Orchestrator needs to delegate. Set orchestration.subagents.max_depth to at least 1"
                    .into(),
            ));
        }
        let max_children = orch
            .subagents
            .max_children
            .unwrap_or(orch.spawn.max_children);
        if max_children < 2 {
            return Err(KanbanError::Invalid(format!(
                "Orchestrator has {max_children} child slots. Set orchestration.subagents.max_children to at least 2 for investigation and independent review, or at least 3 if implementation is needed"
            )));
        }
    }
    let heartbeat_interval_secs = crate::core::session::heartbeat_interval_secs(
        loader.get_threshold("session_heartbeat_timeout")?,
    );
    let auto_launch = auto_launch_config(&config);
    let LaunchSettings {
        backend,
        model,
        effort,
        agent,
    } = resolve_launch_settings(&config, task)?;
    let mut backend_config = backend_config(&config, &backend)?;
    let permission = resolve_permission(
        &config,
        &backend_config,
        task.permission(),
        &roots.kanban_dir(),
        roots.work_path,
    )?;
    backend_config.extra_args = permission.extra_args;
    let mut effective_task = task.clone();
    effective_task.set_permission(permission.preset);
    let task = &effective_task;
    let resolve_agent = if backend == "opencode" {
        agent.clone()
    } else {
        None
    };
    // Auto mode: with `questions: decide` nobody answers, so the agent is
    // briefed exactly like a silence-mode task; with an arbiter it may still
    // ask, but is told no human reads the question.
    let auto = loader.load_global().0.auto_mode();
    let auto_task;
    let task = if auto.enabled && auto.questions == AutoQuestions::Decide && !task.silence {
        auto_task = Task {
            silence: true,
            ..task.clone()
        };
        &auto_task
    } else {
        task
    };
    let role = Role::from_phase(task.run_phase);
    let resume = (!revert
        && matches!(
            backend.as_str(),
            "codex" | "pi" | "omp" | "omo" | "grok" | "kimi"
        ))
    .then(|| native_resume_candidate(roots.data_root, task, session_id, &backend))
    .flatten();
    let mut prompt = if let Some((previous_session, _)) = &resume {
        build_resume_prompt(roots, task, session_id, previous_session, role)?
    } else {
        build_agent_prompt(roots, task, session_id, revert, role)?
    };
    if auto.enabled {
        prompt.push_str(auto_mode_note(auto.questions));
    }
    let mut args = backend_args(
        &backend,
        &backend_config,
        model.as_deref(),
        effort.as_deref(),
        agent.as_deref(),
        resume.as_ref().map(|(_, backend_id)| backend_id.as_str()),
        &prompt,
    );

    let logs_dir = roots.kanban_dir().join("logs");
    std::fs::create_dir_all(&logs_dir)?;
    let prompt_file = logs_dir.join(format!("{session_id}.prompt.txt"));
    atomic_write_text(&prompt_file, &prompt)?;
    if backend == "omp" && task.is_subagent() {
        let overlay = logs_dir.join(format!("{session_id}.omp.yml"));
        atomic_write_text(&overlay, include_str!("omp-child.yml"))?;
        args.push(format!("--config={}", overlay.display()));

        let budget = OrchestrationSettings::from_mapping(&config.orchestration)
            .subagents
            .fresh_token_budget;
        if budget > 0 {
            let previous =
                crate::core::stats::task_analytics(roots.data_root, &task.id, task.created_at)
                    .breakdown
                    .input;
            let hook = logs_dir.join(format!("{session_id}.budget.js"));
            atomic_write_text(
                &hook,
                &format!(
                    "const budget = {budget}, previous = {previous};\n{}",
                    include_str!("omp-budget.js")
                ),
            )?;
            args.push(format!("--extension={}", hook.display()));
        }
    }

    // claude, codex, opencode, the pi family (pi/omp, via `--mode json`),
    // grok (`--output-format streaming-messages-json`), and kimi
    // (`--output-format stream-json`) all emit a parseable JSONL transcript
    // on stdout.
    let transcript_file = matches!(
        backend.as_str(),
        "claude" | "codex" | "opencode" | "pi" | "omp" | "omo" | "grok" | "kimi"
    )
    .then(|| logs_dir.join(format!("{session_id}.transcript.jsonl")));
    // Grok's headless mode is `--prompt-file`, not a trailing positional.
    // Leaving `prompt_file` set would make the wrapper also `cat` the body
    // onto argv, which grok treats as an interactive prompt.
    let prompt_on_argv = if backend == "grok" {
        args.push("--prompt-file".to_string());
        args.push(prompt_file.display().to_string());
        false
    } else {
        true
    };

    Ok(LaunchPlan {
        permission_warning: permission.warning,
        backend,
        task_id: task.id.clone(),
        command: backend_config.command,
        model,
        args,
        prompt,
        prompt_file: prompt_on_argv.then_some(prompt_file),
        log_file: logs_dir.join(format!("{session_id}.log")),
        transcript_file,
        session_id: session_id.to_string(),
        // A child can finish after the orchestrator declares a wait but before the wrapper exits.
        auto_complete_on_exit: auto_launch.auto_complete_on_exit && !coordinating_orchestrator,
        heartbeat_interval_secs,
        resolve_agent,
        resumed_backend_session: resume.map(|(_, backend_id)| backend_id),
        checkout_worktree: task
            .worktree
            .as_deref()
            .is_some_and(|rel| roots.work_path.ends_with(rel)),
    })
}

/// Find the most recent completed kanban session for this task whose Codex,
/// pi-family, or Grok transcript exposed a native conversation id. Human starts
/// reset both counters, so only automatic relaunches are eligible — except a
/// `sub wait` wake, which names the closed session on `resume_of` and must
/// reopen that conversation without spending `auto_resumes`.
fn native_resume_candidate(
    data_root: &Path,
    task: &Task,
    current_session_id: &str,
    backend: &str,
) -> Option<(String, String)> {
    let forced = SessionManager::new(data_root)
        .load_session(current_session_id)
        .and_then(|session| session.resume_of);
    if forced.is_none() && task.auto_resumes == 0 && task.crash_restarts == 0 {
        return None;
    }
    let provenance_dir = data_root.join(".kanban").join("provenance");
    let mut sessions = SessionManager::new(data_root).list_sessions();
    sessions.sort_by_key(|session| session.started_at);
    sessions.into_iter().rev().find_map(|session| {
        // A wake names one session. Do not fall back to an older conversation.
        if let Some(id) = forced.as_deref() {
            if session.id != id {
                return None;
            }
        } else if session.id == current_session_id || session.task_id != task.id {
            return None;
        }
        if session.task_id != task.id || session.status == SessionStatus::Active {
            return None;
        }
        let manifest = provenance::load_manifest(&provenance_dir, &session.id)?;
        if manifest.backend != backend {
            return None;
        }
        Some((session.id, manifest.backend_session_id?))
    })
}

/// The auto-mode paragraph closing every prompt while auto mode is on.
pub(crate) fn auto_mode_note(questions: AutoQuestions) -> &'static str {
    match questions {
        AutoQuestions::Decide => {
            "\nAuto mode: no human is watching this board. Work autonomously to the end of the \
task; never wait for a person.\n"
        }
        AutoQuestions::Arbiter => {
            "\nAuto mode: no human is watching this board. Questions are answered by an arbiter \
agent from the task context, not by the human. Ask only when genuinely blocked; otherwise decide \
yourself, record the decision with suggest, and work autonomously to the end of the task.\n"
        }
    }
}

pub fn auto_launch_config(config: &BoardConfig) -> AutoLaunchConfig {
    AutoLaunchConfig {
        enabled: mapping_bool(&config.auto_launch, "enabled", true),
        use_tmux: mapping_bool(&config.auto_launch, "use_tmux", true),
        terminal_fallback: mapping_bool(&config.auto_launch, "terminal_fallback", true),
        auto_complete_on_exit: mapping_bool(&config.auto_launch, "auto_complete_on_exit", false),
        default_agent: mapping_string(&config.auto_launch, "default_agent")
            .unwrap_or_else(|| "opencode".to_string()),
    }
}

pub fn resolve_backend_name(config: &BoardConfig, task: &Task) -> String {
    let requested = task
        .agent_backend
        .clone()
        .unwrap_or_else(|| auto_launch_config(config).default_agent);
    if config.agents.contains_key(requested.as_str()) {
        requested
    } else {
        "opencode".to_string()
    }
}

pub fn backend_config(config: &BoardConfig, name: &str) -> Result<AgentBackendConfig> {
    let value = config
        .agents
        .get(name)
        .or_else(|| config.agents.get("opencode"))
        .ok_or_else(|| KanbanError::Invalid("missing opencode agent backend config".to_string()))?;
    let mapping = value
        .as_mapping()
        .ok_or_else(|| KanbanError::Invalid(format!("agent backend '{name}' must be a mapping")))?;
    Ok(AgentBackendConfig {
        name: name.to_string(),
        command: mapping_string(mapping, "command").unwrap_or_else(|| name.to_string()),
        model: mapping_string(mapping, "model"),
        effort: mapping_string(mapping, "effort"),
        agent: mapping_string(mapping, "agent"),
        extra_args: mapping_sequence(mapping, "extra_args"),
    })
}

pub(crate) fn backend_args(
    backend: &str,
    config: &AgentBackendConfig,
    model: Option<&str>,
    effort: Option<&str>,
    agent: Option<&str>,
    resume_session: Option<&str>,
    prompt: &str,
) -> Vec<String> {
    let mut args = match backend {
        // stream-json + verbose makes claude emit one JSON event per line
        // (init metadata, assistant text, tool_use, result) so the run's real
        // inputs can be harvested; the wrapper reformats it back to human text
        // for the log via `kanban format-stream`.
        "claude" => vec![
            "--print".to_string(),
            "--output-format".to_string(),
            "stream-json".to_string(),
            "--verbose".to_string(),
        ],
        // opencode emits one JSON event per line on stdout with `--format json`
        // (tool_use/text/step_*), the same capture-and-reformat contract as
        // claude, so its real inputs can be harvested too.
        "opencode" => vec![
            "run".to_string(),
            "--format".to_string(),
            "json".to_string(),
        ],
        // Codex runs non-interactively with `exec --json`. The prompt body is
        // not an argv element here: the wrapper cats `prompt_file` as the
        // trailing positional. `--json` emits the JSONL event stream used for
        // logs, telemetry, replies, and provenance.
        "codex" => vec!["exec".to_string(), "--json".to_string()],
        // omp/pi (the "pi" agent family) run non-interactively with `-p`.
        // The prompt body is not an argv element: the wrapper cats
        // `prompt_file` as the trailing positional. `--mode json` makes them
        // emit the same NDJSON event stream on stdout as their session files
        // (`message_end`/`turn_end` carry `usage`, `cost`, and tool calls), so
        // the wrapper harvests it exactly like claude/opencode.
        "omp" | "pi" | "omo" => vec!["-p".to_string(), "--mode".to_string(), "json".to_string()],
        // Grok Build (`grok`) runs headlessly. `--prompt-file` (appended once
        // the prompt file exists) is what selects headless mode; this stream
        // is the Messages API `stream-json` shape claude already emits, so
        // the same harvester, reply capture, and log formatter apply.
        // `--verbatim` keeps kanban's instructions from being rewritten as
        // `@` file references.
        "grok" => vec![
            "--output-format".to_string(),
            "streaming-messages-json".to_string(),
            "--verbatim".to_string(),
        ],
        // Kimi Code CLI (`kimi`) runs headlessly under `--print`, which also
        // auto-approves tool calls. `stream-json` emits one OpenAI-style
        // message per line (`role`, `content`, `tool_calls`). The prompt is
        // taken by `--prompt`, appended last so the wrapper's trailing
        // `prompt_file` positional becomes its value.
        "kimi" => vec![
            "--print".to_string(),
            "--output-format".to_string(),
            "stream-json".to_string(),
        ],
        _ => vec!["run".to_string()],
    };
    if let Some(session) = resume_session {
        match backend {
            "codex" => {
                // Codex's native non-interactive resume is a subcommand:
                // `codex exec resume <thread-id> --json [prompt]`.
                args.insert(1, "resume".to_string());
                args.insert(2, session.to_string());
            }
            "pi" | "omo" => {
                // pi's (and omo's) `--resume` opens an interactive picker even
                // with a following value; exact non-interactive lookup is
                // `--session <id>`.
                args.push("--session".to_string());
                args.push(session.to_string());
            }
            "omp" => {
                // OMP exposes the id-taking form directly as `--resume <id>`.
                args.push("--resume".to_string());
                args.push(session.to_string());
            }
            "grok" => {
                // `grok --resume <uuid>` continues that headless session.
                // Non-UUID values are title lookups, so only an id harvested
                // from the transcript's `session_id` is passed.
                args.push("--resume".to_string());
                args.push(session.to_string());
            }
            "kimi" => {
                // `kimi --session <id>` resumes that session; without an id
                // it opens an interactive picker, so only a harvested id is
                // passed.
                args.push("--session".to_string());
                args.push(session.to_string());
            }
            _ => {}
        }
    }
    args.extend(config.extra_args.clone());
    if let Some(model) = model.filter(|value| !value.trim().is_empty()) {
        args.push("--model".to_string());
        args.push(if backend == "omo" {
            omo_launch_model(model)
        } else {
            model.to_string()
        });
    }
    if let Some(effort) = effort.filter(|value| !value.trim().is_empty()) {
        // claude exposes reasoning effort as --effort; opencode maps it onto
        // per-model variants selected with --variant; the pi family (omp/pi)
        // uses --thinking; Grok Build uses --reasoning-effort. Codex stores
        // this setting under its config key and accepts it through the
        // generic `-c key=value` override. Kimi only toggles thinking, so its
        // efforts are the flags themselves (`thinking` / `no-thinking`).
        match backend {
            "kimi" => {
                if matches!(effort, "thinking" | "no-thinking") {
                    args.push(format!("--{effort}"));
                }
            }
            "codex" => {
                args.push("-c".to_string());
                args.push(format!("model_reasoning_effort={effort}"));
            }
            _ => {
                let flag = match backend {
                    "claude" => "--effort",
                    "omp" | "pi" | "omo" => "--thinking",
                    "grok" => "--reasoning-effort",
                    _ => "--variant",
                };
                args.push(flag.to_string());
                args.push(effort.to_string());
            }
        }
    }
    if backend == "opencode"
        && let Some(agent) = agent.filter(|value| !value.trim().is_empty())
    {
        args.push("--agent".to_string());
        args.push(agent.to_string());
    }
    if backend == "opencode" {
        args.push("--title".to_string());
        args.push(prompt_title(prompt));
    }
    if backend == "kimi" {
        args.push("--prompt".to_string());
    }
    args
}

fn prompt_title(prompt: &str) -> String {
    prompt
        .lines()
        .find_map(|line| line.strip_prefix("Task: "))
        .unwrap_or("kanban task")
        .chars()
        .take(80)
        .collect()
}

fn mapping_bool(mapping: &Mapping, key: &str, default: bool) -> bool {
    mapping.get(key).and_then(Value::as_bool).unwrap_or(default)
}

fn mapping_string(mapping: &Mapping, key: &str) -> Option<String> {
    mapping
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn mapping_sequence(mapping: &Mapping, key: &str) -> Vec<String> {
    mapping
        .get(key)
        .and_then(Value::as_sequence)
        .map(|seq| {
            seq.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

static OPENCODE_AGENT_CACHE: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();

/// Match a configured agent name against `opencode agent list` and return
/// the registered form `--agent` expects, falling back to the requested name
/// when the CLI is unavailable or lists no match. Starting the opencode CLI
/// takes seconds, so this runs from the wrapper script's hidden
/// `resolve-agent` callback inside the spawned session — never on the
/// launching (TUI) side.
pub fn resolve_opencode_agent(command: &str, requested: &str) -> String {
    let key = format!("{command}\n{requested}");
    let cache = OPENCODE_AGENT_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(cached) = cache
        .lock()
        .ok()
        .and_then(|values| values.get(&key).cloned())
    {
        return cached;
    }

    let resolved = Command::new(command)
        .args(["agent", "list"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .and_then(|text| parse_opencode_agent_list(&text, requested))
        .unwrap_or_else(|| requested.to_string());

    if let Ok(mut values) = cache.lock() {
        values.insert(key, resolved.clone());
    }
    resolved
}

/// Model catalog reported by an agent backend: every launchable model id plus
/// the reasoning-effort variants each model accepts. Sourced from the backend
/// CLI (`opencode models --verbose`, `omp models --json`, `grok models`) or,
/// for pi, the on-disk `models-store.json` builtin/remote cache merged with
/// custom providers from `models.json` and bundled catalogs for providers
/// listed in `auth.json` (e.g. OpenRouter from the installed `pi-ai` package).
/// Grok's text listing is enriched with per-model efforts from
/// `$GROK_HOME/models_cache.json` (default `~/.grok`), which `grok models`
/// refreshes. Codex comes from `codex debug models`, falling back to the
/// `$CODEX_HOME/models_cache.json` (default `~/.codex`) the CLI keeps fresh.
/// Kimi lists the `[models."<id>"]` tables of `$KIMI_SHARE_DIR/config.toml`
/// (default `~/.kimi`), which `kimi login` populates with every model the
/// subscription offers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackendCatalog {
    pub models: Vec<String>,
    variants: HashMap<String, Vec<String>>,
}

impl BackendCatalog {
    pub fn variants_for(&self, model: &str) -> &[String] {
        self.variants
            .get(model)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }
}

/// Backends whose model/effort catalog kanban polls (from the CLI, or from
/// pi's on-disk store + custom providers) instead of relying solely on the
/// configured `models` list.
pub fn backend_has_catalog(backend: &str) -> bool {
    matches!(
        backend,
        "opencode" | "omp" | "pi" | "omo" | "grok" | "codex" | "kimi"
    )
}

static CATALOG_CACHE: OnceLock<Mutex<HashMap<String, Option<Arc<BackendCatalog>>>>> =
    OnceLock::new();
static CATALOG_WARMING: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn catalog_cache_key(backend: &str, command: &str) -> String {
    format!("{backend}\u{0}{command}")
}

/// Model catalog for a backend, cached per backend+command for the process
/// lifetime. `None` when the backend has no catalog, its CLI/store is
/// unavailable, or no models were parsed — callers then fall back to the
/// configured `models` list.
pub fn backend_catalog(backend: &str, command: &str) -> Option<Arc<BackendCatalog>> {
    if !backend_has_catalog(backend) {
        return None;
    }
    let cache = CATALOG_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = catalog_cache_key(backend, command);
    if let Some(cached) = cache
        .lock()
        .ok()
        .and_then(|values| values.get(&key).cloned())
    {
        return cached;
    }

    let fetched = fetch_backend_catalog(backend, command)
        .filter(|catalog| !catalog.models.is_empty())
        .map(Arc::new);

    if let Some(catalog) = &fetched
        && let Some(path) = catalog_cache_path(backend, command)
        && let Some(parent) = path.parent()
        && fs::create_dir_all(parent).is_ok()
        && let Ok(text) = serde_json::to_string(&catalog.models)
    {
        let _ = atomic_write_text(&path, &text);
    }

    if let Ok(mut values) = cache.lock() {
        values.insert(key, fetched.clone());
    }
    fetched
}

fn catalog_cache_path(backend: &str, command: &str) -> Option<PathBuf> {
    let digest = Sha256::digest(catalog_cache_key(backend, command).as_bytes());
    Some(
        crate::core::project::store_root()
            .ok()?
            .join("backend-catalogs")
            .join(format!("{digest:x}.json")),
    )
}

/// Read a warmed catalog for CLI validation without running a backend.
pub fn stored_backend_models(backend: &str, command: &str) -> Option<Vec<String>> {
    cached_backend_catalog(backend, command)
        .map(|catalog| catalog.models.clone())
        .or_else(|| {
            let text = fs::read_to_string(catalog_cache_path(backend, command)?).ok()?;
            let models: Vec<String> = serde_json::from_str(&text).ok()?;
            (!models.is_empty()).then_some(models)
        })
}

fn fetch_backend_catalog(backend: &str, command: &str) -> Option<BackendCatalog> {
    match backend {
        "opencode" => run_capture(command, &["models", "--verbose"])
            .map(|t| parse_opencode_models_verbose(&t)),
        "omp" => run_capture(command, &["models", "--json"]).map(|t| parse_omp_models_json(&t)),
        // Custom providers live in models.json and are never written into the
        // builtin/remote models-store.json cache. Authenticated built-ins
        // such as OpenRouter live in the installed pi-ai package and often
        // never land in the store. Merge all three.
        "pi" => Some(load_pi_catalog(
            &pi_agent_dir(),
            pi_builtin_data_dir(command).as_deref(),
        )),
        // omo (oh-my-opencode on the senpi/pi engine) keeps the same
        // models-store.json / models.json / auth.json layout in its own agent
        // dir; its bundled catalogs are compiled into the binary.
        "omo" => Some(omo_catalog(command)),
        // `grok models` is the scan (it also refreshes models_cache.json).
        // The text listing is the set of launchable ids; the cache supplies
        // each model's reasoning-effort menu. A failed CLI still falls back
        // to the cache so the dialog is not empty offline.
        "grok" => {
            let mut catalog = run_capture(command, &["models"])
                .map(|text| parse_grok_models_text(&text))
                .unwrap_or_default();
            if let Some(cache_text) = read_grok_models_cache() {
                apply_grok_cache(&mut catalog, &parse_grok_models_cache(&cache_text));
            }
            (!catalog.models.is_empty()).then_some(catalog)
        }
        // `codex debug models` renders the catalog the CLI fetched from the
        // backend; its on-disk cache has the same shape and covers an older
        // or failing CLI.
        "codex" => run_capture(command, &["debug", "models"])
            .map(|text| parse_codex_models_json(&text))
            .filter(|catalog| !catalog.models.is_empty())
            .or_else(|| read_codex_models_cache().map(|text| parse_codex_models_json(&text))),
        // kimi-cli has no listing command; its config file is the catalog.
        "kimi" => read_kimi_config().map(|text| parse_kimi_config_models(&text)),
        _ => None,
    }
}

fn run_capture(command: &str, args: &[&str]) -> Option<String> {
    Command::new(command)
        .args(args)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
}

/// Deadline for CLI catalog listings; a CLI that hangs is killed and treated
/// as unavailable so the dialog falls back to on-disk data.
const CATALOG_CLI_TIMEOUT: Duration = Duration::from_secs(5);

/// [`run_capture`] with a deadline. Returns `None` on spawn failure, non-zero
/// exit, non-UTF-8 output, or timeout (the child is killed on timeout).
fn run_capture_timeout(command: &str, args: &[&str], timeout: Duration) -> Option<String> {
    let mut child = Command::new(command)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    // Drain stdout on a thread so a listing larger than the pipe buffer
    // cannot block the child while we poll for its exit.
    let mut stdout = child.stdout.take()?;
    let reader = thread::spawn(move || {
        let mut text = String::new();
        stdout.read_to_string(&mut text).ok().map(|_| text)
    });
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait().ok()? {
            Some(status) => {
                let text = reader.join().ok().flatten();
                return status.success().then_some(text).flatten();
            }
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            None => thread::sleep(Duration::from_millis(20)),
        }
    }
}

/// omo's catalog. `omo --list-models` is the live launchable set: omo renames
/// its providers between releases, so the on-disk store can name providers
/// that no longer exist. The store still supplies reasoning efforts. A missing
/// or failing CLI falls back to the store alone.
fn omo_catalog(command: &str) -> BackendCatalog {
    let stored = load_pi_catalog(&omo_agent_dir(), None);
    let live = run_capture_timeout(command, &["--list-models"], CATALOG_CLI_TIMEOUT);
    merge_omo_catalog(stored, live.as_deref())
}

/// Combine the store catalog with `omo --list-models` output. Live ids win
/// when present; efforts come from the store entry for the same id, or for
/// the legacy `openai-codex/` id it was renamed from.
fn merge_omo_catalog(stored: BackendCatalog, live: Option<&str>) -> BackendCatalog {
    let models = live.map(parse_omo_models_table).unwrap_or_default();
    if models.is_empty() {
        return stored;
    }
    let mut catalog = BackendCatalog::default();
    for model in models {
        let efforts = stored
            .variants
            .get(&model)
            .or_else(|| {
                model
                    .strip_prefix("chatgpt-subscription/")
                    .and_then(|rest| stored.variants.get(&format!("openai-codex/{rest}")))
            })
            .cloned()
            .unwrap_or_default();
        catalog.variants.insert(model.clone(), efforts);
        catalog.models.push(model);
    }
    catalog
}

/// Parse `omo --list-models`: a `provider  model  context ...` header, then one
/// row per model. The first two columns form the `provider/model` selector.
pub fn parse_omo_models_table(text: &str) -> Vec<String> {
    let mut models: Vec<String> = Vec::new();
    for line in text.lines() {
        let mut columns = line.split_whitespace();
        let (Some(provider), Some(model)) = (columns.next(), columns.next()) else {
            continue;
        };
        if provider == "provider" && model == "model" {
            continue;
        }
        let id = format!("{provider}/{model}");
        if !models.contains(&id) {
            models.push(id);
        }
    }
    models
}

/// omo renamed its ChatGPT provider from `openai-codex` to
/// `chatgpt-subscription`. Tasks and `config.yaml` values written before the
/// rename still carry the old prefix, so launch rewrites it. Other providers,
/// including omp and pi's `openai-codex`, are not touched here.
pub(crate) fn omo_launch_model(model: &str) -> String {
    match model.strip_prefix("openai-codex/") {
        Some(rest) => format!("chatgpt-subscription/{rest}"),
        None => model.to_string(),
    }
}

/// Parse `grok models`: a prose header plus a bullet list. The default model
/// is marked `*`; the rest use `-`. A trailing `(default)` annotation is not
/// part of the id.
pub fn parse_grok_models_text(text: &str) -> BackendCatalog {
    let mut catalog = BackendCatalog::default();
    for line in text.lines() {
        let line = line.trim();
        let Some(rest) = line
            .strip_prefix("* ")
            .or_else(|| line.strip_prefix("- "))
            .or_else(|| line.strip_prefix("+ "))
        else {
            continue;
        };
        let Some(id) = rest.split_whitespace().next() else {
            continue;
        };
        let id = id.strip_suffix("(default)").unwrap_or(id);
        if id.is_empty() || id.contains(':') || catalog.models.iter().any(|model| model == id) {
            continue;
        }
        catalog.models.push(id.to_string());
    }
    catalog
}

/// Parse `~/.grok/models_cache.json`. Hidden models are omitted. Each model's
/// `reasoning_efforts` values (falling back to ids) become its effort menu.
pub fn parse_grok_models_cache(text: &str) -> BackendCatalog {
    let mut catalog = BackendCatalog::default();
    let Ok(root) = serde_json::from_str::<serde_json::Value>(text) else {
        return catalog;
    };
    let Some(models) = root.get("models").and_then(serde_json::Value::as_object) else {
        return catalog;
    };
    for (key, entry) in models {
        let info = entry.get("info").unwrap_or(entry);
        if info.get("hidden").and_then(serde_json::Value::as_bool) == Some(true) {
            continue;
        }
        let model_id = info
            .get("id")
            .and_then(serde_json::Value::as_str)
            .filter(|id| !id.is_empty())
            .unwrap_or(key.as_str());
        if model_id.is_empty() || catalog.models.iter().any(|model| model == model_id) {
            continue;
        }
        let efforts = info
            .get("reasoning_efforts")
            .and_then(serde_json::Value::as_array)
            .map(|items| {
                let names = items
                    .iter()
                    .filter_map(|item| {
                        item.get("value")
                            .and_then(serde_json::Value::as_str)
                            .or_else(|| item.get("id").and_then(serde_json::Value::as_str))
                            .map(str::to_string)
                    })
                    .collect::<Vec<_>>();
                sort_efforts(names)
            })
            .unwrap_or_default();
        catalog.models.push(model_id.to_string());
        if !efforts.is_empty() {
            catalog.variants.insert(model_id.to_string(), efforts);
        }
    }
    catalog
}

fn apply_grok_cache(catalog: &mut BackendCatalog, cache: &BackendCatalog) {
    if catalog.models.is_empty() {
        *catalog = cache.clone();
        return;
    }
    for model in &catalog.models {
        let efforts = cache.variants_for(model);
        if !efforts.is_empty() {
            catalog.variants.insert(model.clone(), efforts.to_vec());
        }
    }
}

/// Grok's config directory (`GROK_HOME`, default `~/.grok`).
fn grok_home() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("GROK_HOME")
        && !home.is_empty()
    {
        return Some(PathBuf::from(home));
    }
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".grok"))
}

fn read_grok_models_cache() -> Option<String> {
    fs::read_to_string(grok_home()?.join("models_cache.json")).ok()
}

/// Parse `codex debug models` or `~/.codex/models_cache.json`:
/// `{ "models": [ { "slug", "visibility", "priority",
/// "supported_reasoning_levels": [{ "effort" }] } ] }`. Models Codex hides
/// from its own picker (`visibility: "hide"`) are omitted; the rest keep
/// Codex's priority order and their reasoning levels become the effort menu.
pub fn parse_codex_models_json(text: &str) -> BackendCatalog {
    let mut catalog = BackendCatalog::default();
    let Ok(root) = serde_json::from_str::<serde_json::Value>(text) else {
        return catalog;
    };
    let Some(models) = root.get("models").and_then(serde_json::Value::as_array) else {
        return catalog;
    };
    let mut listed = models
        .iter()
        .filter(|entry| entry.get("visibility").and_then(serde_json::Value::as_str) != Some("hide"))
        .filter_map(|entry| {
            let slug = entry
                .get("slug")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|slug| !slug.is_empty())?;
            let priority = entry
                .get("priority")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(i64::MAX);
            Some((priority, slug, entry))
        })
        .collect::<Vec<_>>();
    listed.sort_by_key(|(priority, _, _)| *priority);
    for (_, slug, entry) in listed {
        if catalog.models.iter().any(|model| model == slug) {
            continue;
        }
        let efforts = entry
            .get("supported_reasoning_levels")
            .and_then(serde_json::Value::as_array)
            .map(|levels| {
                sort_efforts(
                    levels
                        .iter()
                        .filter_map(|level| level.get("effort").and_then(serde_json::Value::as_str))
                        .map(str::to_string)
                        .collect(),
                )
            })
            .unwrap_or_default();
        catalog.models.push(slug.to_string());
        if !efforts.is_empty() {
            catalog.variants.insert(slug.to_string(), efforts);
        }
    }
    catalog
}

/// Codex's config directory (`CODEX_HOME`, default `~/.codex`).
fn codex_home() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("CODEX_HOME")
        && !home.is_empty()
    {
        return Some(PathBuf::from(home));
    }
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".codex"))
}

fn read_codex_models_cache() -> Option<String> {
    fs::read_to_string(codex_home()?.join("models_cache.json")).ok()
}

/// kimi-cli's share directory (`KIMI_SHARE_DIR`, default `~/.kimi`).
fn kimi_share_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("KIMI_SHARE_DIR")
        && !dir.is_empty()
    {
        return Some(PathBuf::from(dir));
    }
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".kimi"))
}

fn read_kimi_config() -> Option<String> {
    fs::read_to_string(kimi_share_dir()?.join("config.toml")).ok()
}

/// Parse the model catalog out of kimi-cli's `config.toml`: every
/// `[models."<id>"]` table is a launchable `--model` id, `default_model`
/// leads the list, and a model whose `capabilities` include `thinking` (but
/// not `always_thinking`) can be switched with `thinking` / `no-thinking`.
/// Only the few keys needed are read, line by line, so no TOML parser is
/// pulled in.
pub fn parse_kimi_config_models(text: &str) -> BackendCatalog {
    let unquote = |value: &str| value.trim().trim_matches('"').to_string();
    let mut catalog = BackendCatalog::default();
    let mut default_model = None;
    let mut current: Option<String> = None;
    let mut in_root = true;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_root = false;
            current = line
                .strip_prefix("[models.")
                .and_then(|rest| rest.strip_suffix(']'))
                .map(unquote)
                .filter(|id| !id.is_empty());
            if let Some(id) = &current
                && !catalog.models.contains(id)
            {
                catalog.models.push(id.clone());
            }
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match (key.trim(), &current) {
            ("default_model", None) if in_root => default_model = Some(unquote(value)),
            ("capabilities", Some(id)) => {
                let capabilities: Vec<String> = value
                    .trim()
                    .trim_start_matches('[')
                    .trim_end_matches(']')
                    .split(',')
                    .map(unquote)
                    .collect();
                if capabilities.iter().any(|cap| cap == "thinking")
                    && !capabilities.iter().any(|cap| cap == "always_thinking")
                {
                    catalog.variants.insert(
                        id.clone(),
                        vec!["thinking".to_string(), "no-thinking".to_string()],
                    );
                }
            }
            _ => {}
        }
    }
    if let Some(default) = default_model
        && let Some(index) = catalog.models.iter().position(|model| *model == default)
    {
        let model = catalog.models.remove(index);
        catalog.models.insert(0, model);
    }
    catalog
}

/// pi's agent config directory (`PI_CODING_AGENT_DIR`, default `~/.pi/agent`).
pub(crate) fn pi_agent_dir() -> PathBuf {
    std::env::var_os("PI_CODING_AGENT_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".pi").join("agent"))
        })
        .unwrap_or_else(|| PathBuf::from(".pi").join("agent"))
}

/// omo's agent config directory (`OMO_CODING_AGENT_DIR`, default `~/.omo/agent`).
pub(crate) fn omo_agent_dir() -> PathBuf {
    std::env::var_os("OMO_CODING_AGENT_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".omo").join("agent"))
        })
        .unwrap_or_else(|| PathBuf::from(".omo").join("agent"))
}

/// Load pi's catalog from an agent config directory: builtin/remote
/// `models-store.json` plus custom providers from `models.json`. Store entries
/// win on a duplicate selector so their `thinkingLevelMap` is kept.
///
/// Pass `builtin_data_dir` to also merge bundled `pi-ai` catalogs
/// (`<dir>/<provider>.json`) for every provider listed in `auth.json`.
pub fn load_pi_catalog(dir: &Path, builtin_data_dir: Option<&Path>) -> BackendCatalog {
    let mut catalog = BackendCatalog::default();
    if let Ok(text) = fs::read_to_string(dir.join("models-store.json")) {
        extend_catalog(&mut catalog, parse_pi_models_store(&text));
    }
    if let Ok(text) = fs::read_to_string(dir.join("models.json")) {
        extend_catalog(&mut catalog, parse_pi_models_json(&text));
    }
    if let Some(data_dir) = builtin_data_dir {
        for provider in authenticated_pi_providers(dir) {
            let path = data_dir.join(format!("{provider}.json"));
            if let Ok(text) = fs::read_to_string(path) {
                extend_catalog(
                    &mut catalog,
                    parse_pi_builtin_catalog_with_provider(&text, Some(&provider)),
                );
            }
        }
    }
    catalog
}

/// Load pi's catalog from an agent config directory without the installed
/// `pi-ai` bundled catalogs. Tests that only exercise store/`models.json`
/// merging use this; production goes through [`load_pi_catalog`].
pub fn load_pi_catalog_from_dir(dir: &Path) -> BackendCatalog {
    load_pi_catalog(dir, None)
}

/// Providers that have credentials in pi's `auth.json`. Keys are provider
/// ids; secret values are ignored.
fn authenticated_pi_providers(dir: &Path) -> Vec<String> {
    let Ok(text) = fs::read_to_string(dir.join("auth.json")) else {
        return Vec::new();
    };
    let Ok(root) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Vec::new();
    };
    root.as_object()
        .map(|obj| {
            obj.keys()
                .map(String::as_str)
                .map(str::trim)
                .filter(|key| !key.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Locate the installed `pi-ai` bundled provider catalogs next to the `pi`
/// command (`…/pi-ai/dist/providers/data`).
pub fn pi_builtin_data_dir(command: &str) -> Option<PathBuf> {
    let exe = resolve_command_path(command)?;
    let resolved = fs::canonicalize(exe).ok()?;
    let mut dir = resolved.parent()?.to_path_buf();
    loop {
        let nested = dir
            .join("node_modules")
            .join("@earendil-works")
            .join("pi-ai")
            .join("dist")
            .join("providers")
            .join("data");
        if nested.is_dir() {
            return Some(nested);
        }
        let sibling = dir
            .join("pi-ai")
            .join("dist")
            .join("providers")
            .join("data");
        if sibling.is_dir() {
            return Some(sibling);
        }
        match dir.parent() {
            Some(parent) => dir = parent.to_path_buf(),
            None => return None,
        }
    }
}

fn resolve_command_path(command: &str) -> Option<PathBuf> {
    let path = Path::new(command);
    if path.components().count() > 1 || path.is_absolute() {
        return path.is_file().then(|| path.to_path_buf());
    }
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .map(|dir| dir.join(command))
        .find(|candidate| candidate.is_file())
}

fn extend_catalog(into: &mut BackendCatalog, from: BackendCatalog) {
    for model in from.models {
        if into.variants.contains_key(&model) {
            continue;
        }
        let efforts = from.variants.get(&model).cloned().unwrap_or_default();
        into.variants.insert(model.clone(), efforts);
        into.models.push(model);
    }
}

/// Start a best-effort background fetch of a backend's model catalog.
///
/// This keeps latency-sensitive UI paths on `cached_backend_catalog()` while
/// making the live catalog available shortly after startup.
pub fn warm_backend_catalog(backend: String, command: String) {
    if command.trim().is_empty()
        || !backend_has_catalog(&backend)
        || cached_backend_catalog(&backend, &command).is_some()
    {
        return;
    }
    let warming = CATALOG_WARMING.get_or_init(|| Mutex::new(HashSet::new()));
    let key = catalog_cache_key(&backend, &command);
    if let Ok(mut keys) = warming.lock() {
        if !keys.insert(key.clone()) {
            return;
        }
    } else {
        return;
    }

    thread::spawn(move || {
        let _ = backend_catalog(&backend, &command);
        if let Some(warming) = CATALOG_WARMING.get()
            && let Ok(mut keys) = warming.lock()
        {
            keys.remove(&catalog_cache_key(&backend, &command));
        }
    });
}

/// Return a previously fetched catalog without invoking the CLI or touching
/// disk. The TUI uses this on latency-sensitive paths (opening dialogs) so a
/// cold catalog fetch cannot block the event loop.
pub fn cached_backend_catalog(backend: &str, command: &str) -> Option<Arc<BackendCatalog>> {
    CATALOG_CACHE
        .get()
        .and_then(|cache| cache.lock().ok())
        .and_then(|values| {
            values
                .get(&catalog_cache_key(backend, command))
                .cloned()
                .flatten()
        })
}

/// Opencode-specific catalog accessors retained for the CLI's opencode paths
/// and existing tests; each delegates to the generic backend catalog.
pub fn opencode_catalog(command: &str) -> Option<Arc<BackendCatalog>> {
    backend_catalog("opencode", command)
}

pub fn warm_opencode_catalog(command: String) {
    warm_backend_catalog("opencode".to_string(), command);
}

pub fn cached_opencode_catalog(command: &str) -> Option<Arc<BackendCatalog>> {
    cached_backend_catalog("opencode", command)
}

/// Parse `opencode models --verbose`: each entry is a `provider/model` header
/// line followed by a pretty-printed JSON blob whose closing brace sits at
/// column zero. The `variants` object keys are the model's valid efforts.
pub fn parse_opencode_models_verbose(text: &str) -> BackendCatalog {
    let mut catalog = BackendCatalog::default();
    let mut current: Option<String> = None;
    let mut json = String::new();
    let mut in_json = false;
    for line in text.lines() {
        if in_json {
            json.push_str(line);
            json.push('\n');
            if line == "}" {
                in_json = false;
                if let (Some(model), Ok(value)) = (
                    current.take(),
                    serde_json::from_str::<serde_json::Value>(&json),
                ) {
                    let efforts = value
                        .get("variants")
                        .and_then(serde_json::Value::as_object)
                        .map(|variants| variants.keys().cloned().collect())
                        .unwrap_or_default();
                    catalog.variants.insert(model, sort_efforts(efforts));
                }
            }
        } else if line == "{" && current.is_some() {
            in_json = true;
            json.clear();
            json.push_str("{\n");
        } else if is_model_header(line) {
            current = Some(line.to_string());
            catalog.models.push(line.to_string());
        }
    }
    catalog
}

fn is_model_header(line: &str) -> bool {
    !line.is_empty() && line.contains('/') && !line.chars().any(char::is_whitespace)
}

/// Parse `omp models --json`: `{ "models": [ { "selector": "provider/id",
/// "thinking": ["low", ...] | null }, ... ] }`. The `thinking` array lists the
/// model's valid reasoning efforts.
pub fn parse_omp_models_json(text: &str) -> BackendCatalog {
    let mut catalog = BackendCatalog::default();
    let Ok(root) = serde_json::from_str::<serde_json::Value>(text) else {
        return catalog;
    };
    let Some(models) = root.get("models").and_then(serde_json::Value::as_array) else {
        return catalog;
    };
    for model in models {
        let Some(selector) = model
            .get("selector")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        else {
            continue;
        };
        let efforts = model
            .get("thinking")
            .and_then(serde_json::Value::as_array)
            .map(|arr| json_string_array(arr))
            .unwrap_or_default();
        catalog.models.push(selector.to_string());
        catalog
            .variants
            .insert(selector.to_string(), sort_efforts(efforts));
    }
    catalog
}

/// Parse pi's `models-store.json`: an object keyed by provider, each holding a
/// `models` array of `{ id, provider, thinkingLevelMap?: {..}, thinking?: [..] }`.
/// The launchable selector is `provider/id`; a model's efforts are the
/// `thinkingLevelMap` keys (or `thinking` array) it accepts.
pub fn parse_pi_models_store(text: &str) -> BackendCatalog {
    let Ok(root) = serde_json::from_str::<serde_json::Value>(text) else {
        return BackendCatalog::default();
    };
    parse_pi_provider_map(&root)
}

/// Parse pi's `models.json`: `{ "providers": { "<name>": { "models": [{ id, ... }] } } }`.
/// Custom providers are composed at runtime from this file and never written
/// into `models-store.json`.
pub fn parse_pi_models_json(text: &str) -> BackendCatalog {
    let Ok(root) = serde_json::from_str::<serde_json::Value>(text) else {
        return BackendCatalog::default();
    };
    let Some(providers) = root.get("providers") else {
        return BackendCatalog::default();
    };
    parse_pi_provider_map(providers)
}

fn parse_pi_provider_map(root: &serde_json::Value) -> BackendCatalog {
    let mut catalog = BackendCatalog::default();
    let Some(providers) = root.as_object() else {
        return catalog;
    };
    for (provider_key, entry) in providers {
        let Some(models) = entry.get("models").and_then(serde_json::Value::as_array) else {
            continue;
        };
        for model in models {
            push_pi_model(&mut catalog, provider_key, model, None);
        }
    }
    catalog
}

/// Parse a pi-ai bundled provider catalog (`providers/data/<id>.json`):
/// `{ "<api>": { "<model-id>": { id, provider, thinkingLevelMap?, thinking? } } }`.
pub fn parse_pi_builtin_catalog(text: &str) -> BackendCatalog {
    parse_pi_builtin_catalog_with_provider(text, None)
}

fn parse_pi_builtin_catalog_with_provider(
    text: &str,
    provider_fallback: Option<&str>,
) -> BackendCatalog {
    let mut catalog = BackendCatalog::default();
    let Ok(root) = serde_json::from_str::<serde_json::Value>(text) else {
        return catalog;
    };
    let Some(groups) = root.as_object() else {
        return catalog;
    };
    let fallback = provider_fallback.unwrap_or("");
    for group in groups.values() {
        let Some(models) = group.as_object() else {
            continue;
        };
        for (model_key, model) in models {
            push_pi_model(&mut catalog, fallback, model, Some(model_key));
        }
    }
    catalog
}

fn push_pi_model(
    catalog: &mut BackendCatalog,
    provider_fallback: &str,
    model: &serde_json::Value,
    id_fallback: Option<&str>,
) {
    let Some(id) = model
        .get("id")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| id_fallback.map(str::trim).filter(|value| !value.is_empty()))
    else {
        return;
    };
    let provider = model
        .get("provider")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(provider_fallback);
    if provider.is_empty() {
        return;
    }
    let selector = format!("{provider}/{id}");
    let efforts = model
        .get("thinkingLevelMap")
        .and_then(serde_json::Value::as_object)
        .map(|map| map.keys().cloned().collect::<Vec<_>>())
        .or_else(|| {
            model
                .get("thinking")
                .and_then(serde_json::Value::as_array)
                .map(|arr| json_string_array(arr))
        })
        .unwrap_or_default();
    if catalog
        .variants
        .insert(selector.clone(), sort_efforts(efforts))
        .is_none()
    {
        catalog.models.push(selector);
    }
}

fn json_string_array(values: &[serde_json::Value]) -> Vec<String> {
    values
        .iter()
        .filter_map(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .collect()
}

/// Reasoning efforts ordered weakest to strongest; unknown names go last,
/// alphabetically.
const EFFORT_ORDER: [&str; 9] = [
    "off", "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
];

pub fn sort_efforts(mut efforts: Vec<String>) -> Vec<String> {
    let rank = |effort: &String| {
        let lower = effort.to_lowercase();
        (
            EFFORT_ORDER
                .iter()
                .position(|known| *known == lower)
                .unwrap_or(EFFORT_ORDER.len()),
            lower,
        )
    };
    efforts.sort_by_key(rank);
    efforts.dedup();
    efforts
}

/// Selector order for opencode models: the project default first, then up to
/// three most recently used models, then the rest alphabetically.
pub fn sort_opencode_models(
    models: &[String],
    default_model: Option<&str>,
    recent: &[String],
) -> Vec<String> {
    let default_model = default_model.map(str::trim).filter(|d| !d.is_empty());
    let mut ordered: Vec<String> = Vec::new();
    if let Some(default) = default_model {
        ordered.push(default.to_string());
    }
    let known: HashSet<&str> = models.iter().map(String::as_str).collect();
    let mut recent_used = 0;
    for model in recent {
        if recent_used == 3 {
            break;
        }
        if !known.contains(model.as_str()) || ordered.iter().any(|existing| existing == model) {
            continue;
        }
        ordered.push(model.clone());
        recent_used += 1;
    }
    let mut rest: Vec<String> = models
        .iter()
        .filter(|model| !ordered.iter().any(|existing| existing == *model))
        .cloned()
        .collect();
    rest.sort();
    rest.dedup();
    ordered.extend(rest);
    ordered
}

const RECENT_MODELS_LIMIT: usize = 10;

fn recent_models_file(project_path: &Path) -> PathBuf {
    project_path.join(".kanban").join("recent_models")
}

/// Most-recently-used opencode models, newest first (`.kanban/recent_models`).
pub fn recent_models(project_path: &Path) -> Vec<String> {
    fs::read_to_string(recent_models_file(project_path))
        .map(|text| {
            text.lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Move `model` to the top of the recent-models history. Failures are ignored:
/// the history only affects selector ordering.
pub fn record_recent_model(project_path: &Path, model: &str) {
    let model = model.trim();
    if model.is_empty() {
        return;
    }
    let mut models = recent_models(project_path);
    models.retain(|existing| existing != model);
    models.insert(0, model.to_string());
    models.truncate(RECENT_MODELS_LIMIT);
    let _ = atomic_write_text(
        &recent_models_file(project_path),
        &(models.join("\n") + "\n"),
    );
}

pub fn parse_opencode_agent_list(text: &str, requested: &str) -> Option<String> {
    let requested_lower = requested.to_lowercase();
    text.lines().find_map(|line| {
        let cleaned = line
            .trim()
            .trim_start_matches(['-', '*', '•'])
            .trim()
            .trim_matches('`')
            .trim();
        if cleaned.is_empty() || !cleaned.to_lowercase().contains(&requested_lower) {
            return None;
        }
        // `opencode agent list` prints the registered name verbatim followed
        // by a mode marker, e.g. "Hephaestus - Deep Agent (primary)". The
        // full name — which may contain spaces and invisible ordering
        // characters — is what `--agent` expects, so only the marker is
        // dropped; picking a single whitespace token here produces a name
        // opencode rejects, silently falling back to its default agent.
        if let Some(name) = strip_agent_mode_suffix(cleaned) {
            return Some(name.to_string());
        }
        cleaned
            .split_whitespace()
            .find(|token| token.to_lowercase().contains(&requested_lower))
            .map(|token| token.trim_matches('`').to_string())
            .or_else(|| Some(cleaned.to_string()))
    })
}

fn strip_agent_mode_suffix(line: &str) -> Option<&str> {
    let rest = line.strip_suffix(')')?;
    let (name, mode) = rest.rsplit_once('(')?;
    matches!(mode.trim(), "primary" | "subagent" | "all").then(|| name.trim_end())
}

#[cfg(test)]
mod permission_tests {
    use super::*;

    fn resolve(
        config: &BoardConfig,
        backend: &str,
        preset: Option<&str>,
    ) -> Result<ResolvedPermission> {
        resolve_permission(
            config,
            &backend_config(config, backend)?,
            preset,
            Path::new("/board/.kanban"),
            Path::new("/work"),
        )
    }

    #[test]
    fn all_backends_preserve_legacy_and_report_readonly_enforcement() {
        let config = BoardConfig::default();
        for name in [
            "claude", "codex", "grok", "omp", "pi", "omo", "kimi", "opencode",
        ] {
            let original = backend_config(&config, name).unwrap();
            let legacy = resolve(&config, name, None).unwrap();
            assert_eq!(legacy.extra_args, original.extra_args, "{name}");
            assert!(legacy.warning.is_none());
            let full = resolve(&config, name, Some("full")).unwrap();
            // Flag order is irrelevant; all original arguments must remain.
            assert_eq!(full.extra_args.len(), original.extra_args.len(), "{name}");
            for arg in &original.extra_args {
                assert!(full.extra_args.contains(arg), "{name}: {arg}");
            }
            let readonly = resolve(&config, name, Some("readonly")).unwrap();
            assert!(readonly.warning.as_deref().unwrap().contains(name));
            assert!(
                resolve(&config, name, Some("missing"))
                    .unwrap_err()
                    .to_string()
                    .contains(name)
            );
            if matches!(name, "claude" | "grok" | "pi" | "omo") {
                assert!(
                    readonly.warning.as_deref().unwrap().contains("file-edit"),
                    "{name}"
                );
            }
            if name == "grok" {
                let at = readonly
                    .extra_args
                    .iter()
                    .position(|a| a == "--disallowed-tools")
                    .unwrap();
                assert!(readonly.extra_args[at + 1].contains("search_replace"));
                assert!(readonly.extra_args[at + 1].contains("write_file"));
            }
            let edits = resolve(&config, name, Some("edits"));
            assert_eq!(edits.is_ok(), name == "codex", "{name}");
        }
    }

    #[test]
    fn custom_presets_defaults_and_placeholders() {
        let mut config = BoardConfig {
            extras: serde_yaml_ng::from_str(
                r#"
default_permission: audit
backends:
  claude:
    permissions:
      audit: ["--permission-mode", "plan", "--add-dir", "{kanban_dir}", "{work_dir}"]
      broken: [1]
      readonly: ["--permission-mode=plan"]
"#,
            )
            .unwrap(),
            ..Default::default()
        };
        assert_eq!(
            config.permission_names(),
            ["readonly", "edits", "full", "audit", "broken"]
        );
        let resolved = resolve(&config, "claude", None).unwrap();
        assert_eq!(resolved.preset.as_deref(), Some("audit"));
        assert_eq!(
            resolved.extra_args,
            [
                "--permission-mode",
                "plan",
                "--add-dir",
                "/board/.kanban",
                "/work"
            ]
        );
        assert!(resolved.warning.is_none());
        let overridden = resolve(&config, "claude", Some("readonly")).unwrap();
        assert_eq!(overridden.extra_args, ["--permission-mode=plan"]);
        assert!(overridden.warning.is_none());
        assert!(resolve(&config, "claude", Some("broken")).is_err());
        config
            .auto_launch
            .insert("default_permission".into(), "readonly".into());
        config.extras.remove("default_permission");
        assert_eq!(
            resolve(&config, "pi", None).unwrap().preset.as_deref(),
            Some("readonly")
        );
    }

    #[test]
    fn permission_flags_cannot_override_codex_edits_or_custom_presets() {
        let config = BoardConfig::default();
        let mut backend = backend_config(&config, "codex").unwrap();
        backend.extra_args.extend(
            [
                "--sandbox=danger-full-access",
                "-c",
                "sandbox_mode=\"danger-full-access\"",
                "--config=approval_policy=\"on-request\"",
                "--skip-git-repo-check",
            ]
            .map(str::to_owned),
        );
        let resolved = resolve_permission(
            &config,
            &backend,
            Some("edits"),
            Path::new("/board with spaces/.kanban"),
            Path::new("/work"),
        )
        .unwrap();
        assert!(
            !resolved
                .extra_args
                .iter()
                .any(|a| a.contains("danger") || a.contains("on-request"))
        );
        assert!(
            resolved
                .extra_args
                .iter()
                .any(|a| a == "--skip-git-repo-check")
        );
        assert!(resolved.extra_args.iter().any(
            |a| a == "sandbox_workspace_write.writable_roots=[\"/board with spaces/.kanban\"]"
        ));
        assert_eq!(
            strip_permission_flags(
                "grok",
                &[
                    "--permission-mode".into(),
                    "bypassPermissions".into(),
                    "--verbatim".into()
                ]
            ),
            ["--verbatim"]
        );
    }
}

#[cfg(test)]
mod omo_catalog_tests {
    use super::*;

    const LIST: &str = "provider                    model                      context  max-out  thinking  images\n\
        chatgpt-subscription        gpt-5.6-sol                650K     128K     yes       yes\n\
        chatgpt-subscription        gpt-6-astra                600K     128K     yes       yes\n\
        \n\
        anthropic                   claude-sonnet-5            1M       128K     yes       yes\n";

    #[test]
    fn parses_list_models_table_into_selectors() {
        assert_eq!(
            parse_omo_models_table(LIST),
            [
                "chatgpt-subscription/gpt-5.6-sol",
                "chatgpt-subscription/gpt-6-astra",
                "anthropic/claude-sonnet-5",
            ]
        );
        assert!(parse_omo_models_table("").is_empty());
        assert!(parse_omo_models_table("provider model\n").is_empty());
    }

    #[test]
    fn launch_maps_only_legacy_codex_prefix() {
        assert_eq!(
            omo_launch_model("openai-codex/gpt-5.6-sol"),
            "chatgpt-subscription/gpt-5.6-sol"
        );
        assert_eq!(
            omo_launch_model("chatgpt-subscription/gpt-5.6-sol"),
            "chatgpt-subscription/gpt-5.6-sol"
        );
        assert_eq!(
            omo_launch_model("anthropic/claude-sonnet-5"),
            "anthropic/claude-sonnet-5"
        );
    }

    #[test]
    fn live_list_replaces_stale_store_and_keeps_efforts() {
        let mut stored = BackendCatalog::default();
        stored
            .variants
            .insert("openai-codex/gpt-5.6-sol".into(), vec!["high".into()]);
        stored
            .variants
            .insert("openai-codex/gone-model".into(), vec!["low".into()]);
        stored.models = vec![
            "openai-codex/gpt-5.6-sol".into(),
            "openai-codex/gone-model".into(),
        ];

        let catalog = merge_omo_catalog(stored, Some(LIST));
        assert_eq!(catalog.models.len(), 3);
        assert!(!catalog.models.iter().any(|m| m.contains("gone-model")));
        assert_eq!(
            catalog.variants_for("chatgpt-subscription/gpt-5.6-sol"),
            ["high"]
        );
        assert!(
            catalog
                .variants_for("chatgpt-subscription/gpt-6-astra")
                .is_empty()
        );
    }

    #[test]
    fn missing_or_empty_cli_falls_back_to_store() {
        let stored = BackendCatalog {
            models: vec!["openai-codex/gpt-5.6-sol".into()],
            ..Default::default()
        };
        assert_eq!(
            merge_omo_catalog(stored, None).models,
            ["openai-codex/gpt-5.6-sol"]
        );

        let stored = BackendCatalog {
            models: vec!["openai-codex/gpt-5.6-sol".into()],
            ..Default::default()
        };
        assert_eq!(
            merge_omo_catalog(stored, Some("")).models,
            ["openai-codex/gpt-5.6-sol"]
        );
    }

    #[test]
    fn capture_with_deadline_returns_output_and_kills_hung_cli() {
        assert_eq!(
            run_capture_timeout("sh", &["-c", "printf hi"], Duration::from_secs(5)).as_deref(),
            Some("hi")
        );
        assert_eq!(
            run_capture_timeout("sh", &["-c", "exit 3"], Duration::from_secs(5)),
            None
        );
        let started = Instant::now();
        assert_eq!(
            run_capture_timeout("sh", &["-c", "sleep 30"], Duration::from_millis(200)),
            None
        );
        assert!(started.elapsed() < Duration::from_secs(10));
        assert_eq!(
            run_capture_timeout("/nonexistent/omo-binary", &[], Duration::from_secs(1)),
            None
        );
    }
}
