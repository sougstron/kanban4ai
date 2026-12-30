//! The `kanban` command-line interface (clap). Output text mirrors the Python
//! CLI so existing agent prompts and scripts keep working unchanged.

mod backup;
mod bridge;
mod daemon;
mod decision;
mod guide;
mod init;
mod net;
mod project;
mod resolve;
pub(crate) mod serve;
mod skill;

use std::fs;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, ExitCode, Stdio};

use clap::{ArgGroup, Parser, Subcommand, ValueEnum};

use project::ProjectCommand;

use crate::agent::resolve_opencode_agent;
use crate::core::ask_form::AskForm;
use crate::core::compaction::{CompactionManager, CompactionStatus};
use crate::core::config::Config;
use crate::core::context::ContextManager;
use crate::core::error::{KanbanError, Result};
use crate::core::global::{AutoMode, AutoQuestions};
use crate::core::limits;
use crate::core::models::{RunMode, RunPhase, Task, TaskStatus};
use crate::core::operations::{
    AgentExitOutcome, LandOutcome, Operations, QuestionRef, TaskPatch, Verdict, WaitWake,
};
use crate::core::project::ProjectStore;
use crate::core::session::{SessionManager, estimate_session_tokens};
use crate::core::stats;
use crate::core::storage::{NewTask, atomic_write_text};
use crate::core::thread::ThreadManager;
use crate::core::timefmt;
use crate::core::update;

#[derive(Parser)]
#[command(
    name = "kanban",
    version,
    about = "Kanban board for local task management within projects."
)]
pub struct Cli {
    /// Project id, name, or work path (overrides cwd / $KANBAN_PROJECT)
    #[arg(long, global = true)]
    project: Option<String>,
    #[command(subcommand)]
    command: Option<Command>,
}

/// `on` / `off` for a per-task bot opt-in; `off` leaves the board setting in charge.
#[derive(Clone, Copy, ValueEnum)]
enum Toggle {
    On,
    Off,
}

impl Toggle {
    fn is_on(self) -> bool {
        matches!(self, Toggle::On)
    }
}

#[derive(Subcommand)]
enum Command {
    /// Print a version-matched role or TUI guide.
    Guide {
        #[arg(value_enum, default_value = "agent")]
        topic: guide::Topic,
    },
    /// Install agent skills.
    Skill {
        #[command(subcommand)]
        command: skill::SkillCommand,
    },
    /// Read and write project decisions.
    #[command(subcommand)]
    Decision(decision::DecisionCommand),
    /// Create a new task.
    Create {
        title: String,
        /// Task description
        #[arg(long, default_value = "")]
        description: String,
        /// Model to use when this task is delegated (interpreted by the chosen agent backend)
        #[arg(long = "model")]
        ai_model: Option<String>,
        /// Reasoning effort (claude/codex: backend reasoning level; opencode: a model variant)
        #[arg(long = "effort")]
        ai_effort: Option<String>,
        /// Agent backend to run this task (e.g. opencode, claude, codex)
        #[arg(long = "backend")]
        agent_backend: Option<String>,
        /// opencode agent persona for this task (e.g. sisyphus); opencode backend only
        #[arg(long = "agent-name")]
        agent_name: Option<String>,
        /// Enable interactive ask/wait guidance for delegated agents
        #[arg(long)]
        interactive: bool,
        /// Prevent delegated agents from modifying project files
        #[arg(long, conflicts_with = "permission")]
        readonly: bool,
        /// Named permission preset (empty means project default)
        #[arg(long)]
        permission: Option<String>,
        /// Forbid questions: the agent decides and records disputes as suggestions
        #[arg(long)]
        silence: bool,
        /// Run the project designer bot for this task even if it is off board-wide
        #[arg(long)]
        designer: bool,
        /// Run the promptmaxer for this task even if it is off board-wide
        #[arg(long)]
        promptmax: bool,
        /// Run the project reviewer bot for this task even if it is off board-wide
        #[arg(long)]
        reviewer: bool,
        /// Plan this task as a graph of subtasks first (planner mode)
        #[arg(long, visible_alias = "planner")]
        orchestrator: bool,
        /// Primary agent role: executor (solo), auto or orchestrator (works through subagents)
        #[arg(long)]
        role: Option<String>,
        /// Model roster for subagents: same, executor_middle or executor_cheap
        #[arg(long = "subagent-model")]
        subagent_model: Option<String>,
        /// Auto-run this task when target task (e.g. TASK-029) reaches Review
        #[arg(long = "chain-to")]
        chained_to: Option<String>,
        /// Planned launch time HH:MM (local): while the task sits in To Do,
        /// the timer queues it once that time passes
        #[arg(long = "launch-at")]
        launch_at: Option<String>,
        /// Wait for these tasks to reach Review/Done, and read their results (repeatable)
        #[arg(long = "depends-on")]
        depends_on: Vec<String>,
    },
    /// Change a task's permission preset or its per-task bot opt-ins.
    #[command(group(
        ArgGroup::new("change")
            .required(true)
            .multiple(true)
            .args(["permission", "designer", "promptmax", "reviewer", "role", "subagent_model"])
    ))]
    Edit {
        task_id: String,
        /// Permission preset (empty clears to project default)
        #[arg(long)]
        permission: Option<String>,
        /// Opt this task into the designer (off follows the board setting)
        #[arg(long, value_enum)]
        designer: Option<Toggle>,
        /// Opt this task into the promptmaxer (off follows the board setting)
        #[arg(long, value_enum)]
        promptmax: Option<Toggle>,
        /// Opt this task into the reviewer (off follows the board setting)
        #[arg(long, value_enum)]
        reviewer: Option<Toggle>,
        /// Primary agent role: executor, auto or orchestrator (empty follows the board setting)
        #[arg(long)]
        role: Option<String>,
        /// Subagent model roster: same, executor_middle or executor_cheap (empty follows the board)
        #[arg(long = "subagent-model")]
        subagent_model: Option<String>,
    },
    /// Register a project in the store (migrating a local .kanban if present).
    Init {
        /// Folder to register
        #[arg(long, default_value = ".")]
        path: String,
        /// Copy the local .kanban into the store instead of moving it
        #[arg(long)]
        copy: bool,
        /// Move even when the board has active agent sessions
        #[arg(long)]
        force: bool,
    },
    /// Manage registered projects.
    #[command(subcommand)]
    Project(ProjectCommand),
    /// Snapshot the store, check an archive, or restore it.
    #[command(args_conflicts_with_subcommands = true)]
    Backup {
        /// Include agent artifacts (`assets/` outside `images/`) in this snapshot.
        #[arg(long)]
        with_artifacts: bool,
        /// Backup directory (default: backup.dir or $XDG_STATE_HOME/kanban4ai/backups).
        #[arg(long)]
        dir: Option<std::path::PathBuf>,
        #[command(subcommand)]
        action: Option<backup::BackupAction>,
    },
    /// List all tasks.
    List {
        /// Filter by status
        #[arg(long)]
        status: Option<String>,
        /// Search in title/description
        #[arg(long)]
        search: Option<String>,
        /// Sort field
        #[arg(long, default_value = "created")]
        sort: String,
        /// Sort order
        #[arg(long, default_value = "desc")]
        order: String,
        /// Output format
        #[arg(long = "format", value_parser = ["table", "json"], default_value = "table")]
        output_format: String,
        /// Also list subagents, indented under their parent
        #[arg(long)]
        all: bool,
    },
    /// Take a task for work (links to an agent session).
    Take {
        task_id: String,
        /// Agent session ID
        #[arg(long)]
        session: Option<String>,
        /// Agent mode (enforces rules)
        #[arg(long)]
        agent: bool,
    },
    /// Mark a task as done (only from Review, user only).
    Done {
        task_id: String,
        /// Agent session ID
        #[arg(long)]
        session: Option<String>,
        /// Agent mode
        #[arg(long)]
        agent: bool,
        /// Cancel (and kill) live subagents instead of refusing
        #[arg(long)]
        cancel_subagents: bool,
    },
    /// Agent only: declare the run failed instead of working around an error
    /// (missing access, broken git, unreachable service). The reason goes on
    /// the thread and the task is parked as crashed, not auto-resumed. End the
    /// reply right after it.
    Fail {
        task_id: String,
        /// What failed and what the human must fix
        reason: String,
        /// Agent session ID
        #[arg(long)]
        session: Option<String>,
    },
    /// Append context to a task.
    Context {
        task_id: String,
        text: String,
        /// Append context from file
        #[arg(long)]
        file: Option<String>,
        /// Context source
        #[arg(long, default_value = "agent")]
        source: String,
    },
    /// Add a question to a task (triggers questions pipeline).
    Ask {
        task_id: String,
        question: String,
        /// Agent is asking
        #[arg(long)]
        agent: bool,
        /// Block until the question is answered or times out
        #[arg(long = "wait")]
        wait_for_answer: bool,
        /// Suggested answer variant (repeatable)
        #[arg(long = "variants")]
        variants: Vec<String>,
        /// Override wait timeout in seconds
        #[arg(long)]
        timeout: Option<i64>,
        /// Session ID for heartbeat while waiting
        #[arg(long)]
        session: Option<String>,
    },
    /// Post one or more questions from a strict YAML form file.
    ///
    /// Each entry becomes a question whose `options` are the selectable answer
    /// variants. `prompt` is required, `options` is optional, and the file may
    /// hold as many questions as needed:
    ///
    /// questions:
    ///   - prompt: <question text>
    ///     options: [<choice A>, <choice B>]
    ///   - prompt: <another question>
    #[command(verbatim_doc_comment)]
    AskForm {
        task_id: String,
        /// Path to the YAML form file
        #[arg(long)]
        file: String,
        /// Agent is asking
        #[arg(long)]
        agent: bool,
        /// Session ID for agent ownership check
        #[arg(long)]
        session: Option<String>,
    },
    /// Answer a question on a task (QUESTION_REF is a MSG-id like MSG-002, or a numeric index).
    Answer {
        task_id: String,
        question_ref: String,
        answer: String,
    },
    /// List open question/suggestion messages for a task.
    Questions { task_id: String },
    /// Add a suggestion to a task.
    Suggest { task_id: String, suggestion: String },
    /// Pin the folder (or file) holding this task's result — a report, generated
    /// images — so the human can open it from the task detail with `o`. One
    /// path per task: pinning again replaces the earlier pin.
    #[command(name = "result")]
    ResultPath {
        task_id: String,
        /// Existing folder or file; a relative path resolves against the
        /// current directory.
        #[arg(required_unless_present = "clear")]
        path: Option<String>,
        /// Remove the pinned path instead.
        #[arg(long, conflicts_with = "path")]
        clear: bool,
    },
    /// Record files or git checkouts outside the project before changing
    /// them, so the task's Diff tab shows those edits too. A file is copied
    /// (a missing one counts as new); a folder must be a git checkout and
    /// records its HEAD, so later commits, edits and untracked files show.
    Track {
        task_id: String,
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
    /// Reject (quarantine) a thread message so it is excluded from future
    /// prompts and gathered context, while staying visible for audit.
    Reject { task_id: String, msg_id: String },
    /// Restore a previously rejected thread message.
    Unreject { task_id: String, msg_id: String },
    /// Set the review-edits buffer on a task (folded into the thread on next re-run).
    Edits { task_id: String, text: String },
    /// Bot-reviewer verdict: approve (human Review) or request changes.
    Verdict {
        task_id: String,
        /// Accept the work and move the task to human Review.
        #[arg(long, group = "verdict")]
        approve: bool,
        /// Request changes (written into the review-edits buffer).
        #[arg(long, group = "verdict")]
        changes: Option<String>,
        /// Read the requested changes from a file instead of (or in addition to) --changes.
        #[arg(long)]
        file: Option<String>,
        /// Session ID of the reviewer bot.
        #[arg(long)]
        session: Option<String>,
        /// Agent mode (required).
        #[arg(long)]
        agent: bool,
    },
    /// Fold pending review edits into the thread and re-run the task's agent.
    Rerun {
        task_id: String,
        /// Session ID for the relaunched agent
        #[arg(long)]
        session: Option<String>,
        /// Bypass the queue and launch immediately (debug).
        #[arg(long)]
        now: bool,
    },
    /// Launch a revert agent using files saved under the board's backups/<task>.
    Revert {
        task_id: String,
        /// Session ID for the revert agent
        #[arg(long)]
        session: Option<String>,
    },
    /// Move a task to another column.
    Move {
        task_id: String,
        target_status: String,
        /// Agent mode
        #[arg(long)]
        agent: bool,
    },
    /// Chain TASK_ID to run when TARGET_ID reaches Review (or --clear to unset).
    Chain {
        task_id: String,
        target_id: Option<String>,
        /// Remove the chain from this task
        #[arg(long)]
        clear: bool,
    },
    /// Show or set the tasks TASK_ID waits for (DAG edges; also feeds it their results).
    Depends {
        task_id: String,
        /// Task this one waits for; repeat for several (replaces the current set)
        #[arg(long = "on")]
        on: Vec<String>,
        /// Remove every dependency from this task
        #[arg(long)]
        clear: bool,
    },
    /// Submit an orchestrator plan: create the subtask graph for TASK_ID.
    ///
    /// The plan file is YAML. Every node becomes a To Do task; `depends_on`
    /// entries name plan keys or existing task ids and become DAG edges, which
    /// order the work *and* carry each dependency's results into the node's
    /// prompt. The whole plan is validated (unknown references, duplicate
    /// keys, cycles, unknown roles, size) before anything is created.
    ///
    ///   summary: why the graph is shaped this way   # optional
    ///   nodes:
    ///     - key: schema            # plan-local handle, not a task id
    ///       title: Add the field
    ///       description: |
    ///         Everything this node's agent needs that upstream will not send.
    ///       depends_on: []         # plan keys and/or TASK-ids
    ///       needs: null            # what this node takes from upstream
    ///       role: null             # orchestration.roles profile to run on
    ///       designer: false
    ///       reviewer: false
    #[command(verbatim_doc_comment)]
    Plan {
        task_id: String,
        /// Plan file (YAML). See `kanban plan --help` for the schema.
        #[arg(long)]
        file: String,
        /// Agent session ID
        #[arg(long)]
        session: Option<String>,
        /// Agent mode (enforces rules)
        #[arg(long)]
        agent: bool,
    },
    /// Move all Done tasks to Archive.
    #[command(name = "archive-done")]
    ArchiveDone,
    /// List archived tasks.
    Archive {
        /// Search archived task title/description
        #[arg(long)]
        search: Option<String>,
        /// Output format
        #[arg(long = "format", value_parser = ["table", "json"], default_value = "table")]
        output_format: String,
    },
    /// Show task details.
    Show {
        task_id: String,
        /// Include full context
        #[arg(long = "with-context")]
        with_context: bool,
    },
    /// Collapse runs of identical board notes in task threads into one
    /// message with a (×N) counter. Fixes threads bloated by a repeating
    /// status note; without TASK_ID every thread of the board is compacted.
    CompactThreads {
        task_id: Option<String>,
        /// Compact every project of the store
        #[arg(long = "all-projects", conflicts_with = "task_id")]
        all_projects: bool,
    },
    /// Compact context for a task.
    Compact {
        task_id: String,
        /// Force compaction below threshold
        #[arg(long)]
        force: bool,
    },
    /// Subagents: child runs of the current executor, managed only from it.
    Sub {
        #[command(subcommand)]
        command: SubCommand,
    },
    /// Deprecated alias of `sub spawn`.
    Spawn {
        title: String,
        #[arg(long)]
        parent: Option<String>,
        #[arg(long, default_value = "")]
        description: String,
        #[arg(long)]
        backend: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        effort: Option<String>,
        #[arg(long)]
        readonly: bool,
        #[arg(long, value_delimiter = ',')]
        depends_on: Vec<String>,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Wait for results. Exit: 0 success, 2 timeout, 3 declared waiting (end
    /// the agent reply), 4 failed/blocked/missing child. Uses waiting to free slots.
    Wait {
        #[arg(required = true, num_args = 1..)]
        ids: Vec<String>,
        #[arg(long)]
        timeout: Option<u64>,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        no_waiting: bool,
    },
    /// Read a helper's result digest, branch and diff statistics.
    Output {
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// Update session heartbeat.
    Heartbeat {
        /// Session ID
        #[arg(long)]
        session: Option<String>,
    },
    /// Declare that the agent is waiting for a long-running result. The
    /// session stays alive until eta × waiting_eta_multiplier seconds from
    /// now; if the agent process exits meanwhile, it is relaunched at that
    /// deadline to check the result. Call again to extend the wait.
    Waiting {
        task_id: String,
        /// Expected wait in seconds (default: waiting_default_eta threshold)
        #[arg(long)]
        eta: Option<i64>,
        /// What is being waited for
        #[arg(long)]
        note: Option<String>,
        /// Session ID
        #[arg(long)]
        session: Option<String>,
    },
    /// End a waiting/detach timer early. The agent receives the reason after exit.
    Wake {
        task_id: String,
        #[arg(long)]
        session: String,
        #[arg(long)]
        reason: String,
    },
    /// Run a command detached from the agent session so it survives the
    /// session's exit, then declare a wait for its result. Output is appended
    /// to the board's detached/<task>-<stamp>.log, the exit code is written to
    /// the matching .status file, and the agent is relaunched after the wait
    /// deadline to check them.
    Detach {
        task_id: String,
        /// Expected wait in seconds (default: waiting_default_eta threshold)
        #[arg(long)]
        eta: Option<i64>,
        /// What is being waited for
        #[arg(long)]
        note: Option<String>,
        /// Session ID
        #[arg(long)]
        session: Option<String>,
        /// Command to run detached (specify after --)
        #[arg(last = true, required = true, num_args = 1..)]
        command: Vec<String>,
    },
    /// Check for crashed sessions.
    #[command(name = "check-sessions")]
    CheckSessions,
    /// Pump the queue and crash-restart schedule without a TUI.
    Daemon {
        /// Seconds between ticks (default: store `daemon.interval`, or 60)
        #[arg(long)]
        interval: Option<u64>,
        /// Run a single tick and exit (cron / systemd timer)
        #[arg(long)]
        once: bool,
    },
    /// Manage this machine's Tailscale connection.
    Net {
        #[command(subcommand)]
        command: net::NetCommand,
    },
    /// Set this device up as a phone from an invite printed by
    /// `serve --phone-qr`: mobile role, Tailscale if needed, pairing, first sync.
    Join {
        /// Invite `CODE@HOST:PORT`.
        invite: String,
        /// This node's name (default: keep a phone's name, else `phone`).
        #[arg(long)]
        name: Option<String>,
        /// Move a store that already holds projects aside first and adopt
        /// the server's board (fixes `SYNC_STORE_MISMATCH`).
        #[arg(long)]
        fresh: bool,
    },
    /// Serve the local store over HTTP on LAN and loopback interfaces.
    Serve {
        /// Override store `serve.port` (default: 7420)
        #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
        port: Option<u16>,
        /// Issue a 256-bit node token, print it once, and exit.
        #[arg(long, value_parser = ["node"], conflicts_with = "port")]
        issue_token: Option<String>,
        #[command(flatten)]
        pairing: serve::PairingOptions,
        #[command(flatten)]
        discovery: serve::DiscoveryOptions,
    },
    /// Recover a crashed task.
    Recover { task_id: String },
    /// Land an isolated task branch into the work folder (re-runs the merge
    /// after a conflict was resolved, or lands a `land: manual` board).
    Integrate {
        task_id: String,
        /// Select a replicated result when offline runs produced two branches.
        #[arg(long)]
        branch: Option<String>,
    },
    /// Stop the running agent session for a task (leaves the task In Progress).
    Stop { task_id: String },
    /// Continue WIP on a paired node in a new agent session.
    Continue {
        task_id: String,
        #[arg(long)]
        node: String,
        /// Accept loss of unpublished edits when the source runner is unreachable.
        #[arg(long)]
        last_published: bool,
    },

    /// List active sessions.
    Sessions,
    /// Show remaining subscription limits for the agent providers (claude, codex, grok, zai, synthetic, kimi).
    Limits {
        /// Output format
        #[arg(long = "format", value_parser = ["table", "json"], default_value = "table")]
        output_format: String,
        /// Poll the providers even when the cached snapshot is still fresh
        #[arg(long)]
        refresh: bool,
        #[command(subcommand)]
        bridge: Option<bridge::LimitsBridge>,
    },
    /// Show application-collected usage statistics (tokens and time spent,
    /// by backend/model/project) across every registered project. The board
    /// collects this itself, purely from state transitions it already
    /// drives — never from anything an agent writes.
    Stats {
        /// Limit breakdown rows and save the standard report to a file.
        #[arg(long)]
        compact: bool,
        /// Separate a project's parent task and its children (closed usage).
        #[arg(long, value_name = "TASK_ID", conflicts_with = "compact")]
        family: Option<String>,
    },
    /// Check GitHub Releases for a newer kanban4ai; without --check also
    /// install it: download, verify the published SHA-256, and atomically
    /// replace the running binary. A pacman-owned binary is never touched —
    /// its package-manager upgrade command is printed instead.
    Update {
        /// Report only: print what the newest release is, download nothing
        #[arg(long)]
        check: bool,
    },
    /// Launch the TUI kanban board.
    Tui,
    /// Internal command used by the agent runtime wrapper to reconcile process exit.
    #[command(name = "agent-exit", hide = true)]
    AgentExit {
        task_id: String,
        #[arg(long)]
        session: String,
        #[arg(long)]
        status: i32,
    },
    /// Show or change auto mode: unattended work on every project. Agent
    /// questions are decided by the agent itself or answered by an arbiter
    /// agent, and conflicted landings go straight back to the same model.
    #[command(name = "auto-mode")]
    AutoMode {
        /// `on` or `off`; omit to show the current settings.
        #[arg(value_parser = ["on", "off"])]
        state: Option<String>,
        /// How questions are handled: the agent decides, or an arbiter agent answers.
        #[arg(long, value_parser = ["decide", "arbiter"])]
        questions: Option<String>,
        /// Arbiter backend (blank: the default agent).
        #[arg(long)]
        arbiter_backend: Option<String>,
        /// Arbiter model (blank: the backend default).
        #[arg(long)]
        arbiter_model: Option<String>,
        /// Arbiter reasoning effort (blank: the backend default).
        #[arg(long)]
        arbiter_effort: Option<String>,
        /// Seconds an arbiter run may take before the agent decides itself.
        #[arg(long)]
        arbiter_timeout: Option<u64>,
        /// Automatic conflict-resolver runs per task before a human is needed.
        #[arg(long)]
        max_resolver_runs: Option<u32>,
    },
    /// Internal command started by auto mode: run the arbiter agent that
    /// answers a task's open questions.
    #[command(name = "arbiter", hide = true)]
    Arbiter { task_id: String },
    #[command(name = "wait-resume", hide = true)]
    WaitResume {
        task_id: String,
        #[arg(long)]
        session: String,
    },
    /// Internal command used by the agent runtime wrapper: match a configured
    /// opencode agent name against `<command> agent list` and print the
    /// registered form. Runs inside the spawned session so the slow opencode
    /// CLI startup never blocks the launching process.
    #[command(name = "resolve-agent", hide = true)]
    ResolveAgent {
        requested: String,
        /// Backend CLI to query (the configured opencode command)
        #[arg(long)]
        command: String,
    },
    /// Internal command used by the agent runtime wrapper: check out the
    /// files of the task worktree it runs in (the current directory). The
    /// launcher creates the worktree empty so a large checkout never blocks
    /// the launching process; a no-op once the worktree is populated.
    #[command(name = "checkout-worktree", hide = true)]
    CheckoutWorktree,
    /// Internal command used by the agent runtime wrapper: read a backend's
    /// stream-json transcript on stdin and print human-readable text on stdout,
    /// keeping the session log readable while the raw JSONL is captured to a
    /// transcript file for input-provenance harvesting.
    #[command(name = "format-stream", hide = true)]
    FormatStream,
    /// Internal command invoked by the claude statusline bridge shim: record
    /// the rate_limits Claude Code pipes to the statusline on stdin.
    #[command(name = "statusline-bridge", hide = true)]
    StatuslineBridge,
}

#[derive(Subcommand)]
enum SubCommand {
    /// Read numbered source lines (default 60), skipping previously seen lines.
    Read {
        file: String,
        #[arg(long, default_value_t = 1)]
        start: usize,
        #[arg(long)]
        end: Option<usize>,
        #[arg(long, conflicts_with = "start")]
        symbol: Option<String>,
        #[arg(long,conflicts_with_all=["symbol","start","end"])]
        outline: bool,
        #[arg(long)]
        repeat: bool,
    },
    /// List shared observations or publish a versioned note on a file.
    Map {
        file: Option<String>,
        #[arg(long, requires = "file")]
        note: Option<String>,
    },
    /// Show current fresh input across closed runs and this live session.
    Budget,
    /// Review revisions and finding history for this family.
    Review,
    /// Create and start a subagent of the parent executor session. It runs
    /// outside the board queue and never appears on the board.
    Spawn {
        title: String,
        #[arg(long)]
        parent: Option<String>,
        #[arg(long, default_value = "")]
        description: String,
        #[arg(long)]
        backend: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        effort: Option<String>,
        /// Investigate and report only
        #[arg(long)]
        readonly: bool,
        /// Seed the worktree from the parent's worktree, uncommitted edits
        /// included (default unless --readonly)
        #[arg(long, conflicts_with = "from_project")]
        from_parent: bool,
        /// Seed the worktree from the project instead of the parent
        #[arg(long)]
        from_project: bool,
        /// File of excerpts to hand over (repeatable): the subagent sees only
        /// these ("Context from parent", capped by
        /// subagents.context_budget_chars)
        #[arg(long)]
        context: Vec<String>,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Finish a subagent: no Review, no landing; its branch stays for the parent.
    Done {
        id: String,
        #[arg(long)]
        session: Option<String>,
        /// The result the parent reads (also note anything unclear here);
        /// required and non-empty
        #[arg(long)]
        summary: String,
    },
    /// Wait without a deadline until subagents finish (default: every live
    /// one). Exit: 0 all done, 3 waiting declared (end your reply now),
    /// 4 some failed or were cancelled.
    Wait {
        ids: Vec<String>,
        /// Resume after the first terminal target rather than all.
        #[arg(long)]
        any: bool,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Read a subagent's result digest, branch and diff statistics.
    Output {
        id: String,
        #[arg(long)]
        json: bool,
        /// Also drop the finished subagent's worktree and branch — one call
        /// instead of a follow-up `sub discard` when you only need to read.
        #[arg(long)]
        discard: bool,
    },
    /// Merge a finished subagent's branch into the parent's worktree.
    Merge { id: String },
    /// Drop a finished subagent's worktree and branch.
    Discard { id: String },
    /// Run a finished subagent again with a follow-up message.
    Send { id: String, message: String },
    /// Cancel and kill a subagent.
    Cancel {
        id: String,
        #[arg(long, default_value = "cancelled by the parent")]
        reason: String,
    },
    /// List subagents (default: of KANBAN_TASK_ID, else all).
    List {
        #[arg(long)]
        parent: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

impl Command {
    /// The task a board command addresses, so a renumbered id can be resolved.
    fn task_id_mut(&mut self) -> Option<&mut String> {
        match self {
            Command::AgentExit { task_id, .. }
            | Command::Answer { task_id, .. }
            | Command::Arbiter { task_id, .. }
            | Command::Ask { task_id, .. }
            | Command::AskForm { task_id, .. }
            | Command::Chain { task_id, .. }
            | Command::Compact { task_id, .. }
            | Command::Context { task_id, .. }
            | Command::Continue { task_id, .. }
            | Command::Depends { task_id, .. }
            | Command::Detach { task_id, .. }
            | Command::Done { task_id, .. }
            | Command::Edits { task_id, .. }
            | Command::Fail { task_id, .. }
            | Command::Edit { task_id, .. }
            | Command::Integrate { task_id, .. }
            | Command::Move { task_id, .. }
            | Command::Plan { task_id, .. }
            | Command::Questions { task_id, .. }
            | Command::Recover { task_id, .. }
            | Command::Reject { task_id, .. }
            | Command::Rerun { task_id, .. }
            | Command::Revert { task_id, .. }
            | Command::Show { task_id, .. }
            | Command::Stop { task_id, .. }
            | Command::Suggest { task_id, .. }
            | Command::ResultPath { task_id, .. }
            | Command::Take { task_id, .. }
            | Command::Track { task_id, .. }
            | Command::Unreject { task_id, .. }
            | Command::Verdict { task_id, .. }
            | Command::Waiting { task_id, .. }
            | Command::Wake { task_id, .. }
            | Command::WaitResume { task_id, .. } => Some(task_id),
            _ => None,
        }
    }
}

/// Read a file named by an agent on the command line (`context --file`,
/// `ask-form --file`).
///
/// An agent's working directory is the code folder while the board lives under
/// the data root, so a relative `.kanban/…` path — the shape agents used
/// before the split, and still write out of habit — is retried against the
/// board before giving up.
fn read_agent_file(ops: &Operations, path: &str) -> Result<String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let candidate = Path::new(path);
            if candidate.is_absolute() {
                return Err(err.into());
            }
            // `.kanban/forms/x.yaml` and `forms/x.yaml` both land in the board.
            let relative = candidate.strip_prefix(".kanban").unwrap_or(candidate);
            let in_board = ops.data_root().join(".kanban").join(relative);
            std::fs::read_to_string(&in_board).map_err(|_| err.into())
        }
        Err(err) => Err(err.into()),
    }
}

fn print_output(ops: &Operations, id: &str, json: bool) -> Result<()> {
    let output = ops.task_output(id)?;
    if json {
        println!("{}", serde_json::json!(output));
        return Ok(());
    }
    println!(
        "{}: {} [{}]",
        output.task.id, output.task.title, output.state.state
    );
    if let Some(reason) = &output.task.sub_reason {
        println!("Reason: {reason}");
    }
    println!(
        "Branch: {}\nIntegration: {:?}",
        output.task.branch.as_deref().unwrap_or("(none)"),
        output.task.integration
    );
    if let Some(stat) = output.diff_stat.filter(|stat| !stat.is_empty()) {
        println!("Diff: {stat}");
    }
    if !output.changed_files.is_empty() {
        println!("Changed files:");
        for file in &output.changed_files {
            println!("  {file}");
        }
    }
    if let Some(path) = &output.task.result_path {
        println!("Result: {path}");
    }
    if output.task.is_subagent() {
        println!("Summary:");
    }
    println!("{}", output.digest);
    Ok(())
}

/// Subagents are controlled only from their parent: inside an agent
/// session (`KANBAN_TASK_ID` set) the caller must be the parent, or the
/// subagent itself where `allow_self`.
fn require_sub_caller(ops: &Operations, id: &str, allow_self: bool) -> Result<Task> {
    let task = ops
        .get_task(id)?
        .filter(Task::is_subagent)
        .ok_or_else(|| KanbanError::Invalid(format!("{id} is not a subagent")))?;
    if let Ok(caller) = std::env::var("KANBAN_TASK_ID")
        && task.parent_task.as_deref() != Some(caller.as_str())
        && !(allow_self && caller == task.id)
    {
        return Err(KanbanError::Permission(format!(
            "{id} is a subagent of {}; only its parent controls it",
            task.parent_task.as_deref().unwrap_or("-")
        )));
    }
    Ok(task)
}

fn sub_wait(
    ops: &Operations,
    ids: Vec<String>,
    any: bool,
    session: Option<String>,
    json: bool,
) -> Result<ExitCode> {
    let parent = std::env::var("KANBAN_TASK_ID").ok().or_else(|| {
        ids.first()
            .and_then(|id| ops.storage.load_task(id).ok().flatten())
            .and_then(|task| task.parent_task)
    });
    let parent = parent.ok_or_else(|| {
        KanbanError::Permission("sub wait runs in the parent session (KANBAN_TASK_ID)".into())
    })?;
    let session_id = env_session(session);
    pump_subagents_with_monitors(ops);
    use crate::core::models::WaitTrigger;
    let trigger = if any {
        WaitTrigger::AnySubagent
    } else {
        WaitTrigger::Subagents
    };
    let (states, waiting) = match ops.wait_for_subagents(&parent, &session_id, &ids, trigger)? {
        crate::core::subagents::SubWait::Finished(states) => (states, false),
        crate::core::subagents::SubWait::Waiting(states) => (states, true),
    };
    if json {
        println!(
            "{}",
            serde_json::json!({"statuses": states, "waiting": waiting})
        );
    } else {
        for state in &states {
            println!("{}  {}  {}", state.id, state.state, state.title);
        }
        if waiting {
            println!(
                "Waiting declared (no deadline). End your reply now; the board relaunches you \
                 when {} awaited subagent is done, failed, or cancelled.",
                if any { "any" } else { "every" }
            );
        }
    }
    Ok(ExitCode::from(if waiting {
        3
    } else if states.iter().filter(|s| s.terminal).all(|s| s.success) {
        0
    } else {
        4
    }))
}

fn coordinate(ops: &Operations, query: crate::core::coordination::Query<'_>) -> Result<()> {
    let id = std::env::var("KANBAN_TASK_ID")
        .map_err(|_| KanbanError::Permission("Requires an active task session".into()))?;
    print!("{}", ops.coordinate(&id, &env_session(None), query)?);
    Ok(())
}

fn run_sub(ops: &Operations, command: SubCommand) -> Result<ExitCode> {
    match command {
        SubCommand::Read {
            file,
            start,
            end,
            symbol,
            outline,
            repeat,
        } => coordinate(
            ops,
            crate::core::coordination::Query::Read {
                file: &file,
                start,
                end,
                symbol: symbol.as_deref(),
                outline,
                repeat,
            },
        )?,
        SubCommand::Map { file, note } => coordinate(
            ops,
            crate::core::coordination::Query::Map {
                file: file.as_deref(),
                fact: note.as_deref(),
            },
        )?,
        SubCommand::Budget => coordinate(ops, crate::core::coordination::Query::Budget)?,
        SubCommand::Review => coordinate(ops, crate::core::coordination::Query::Review)?,
        SubCommand::Spawn {
            title,
            parent,
            description,
            backend,
            model,
            effort,
            readonly,
            from_parent,
            from_project,
            context,
            session,
            json,
        } => {
            let context = if context.is_empty() {
                None
            } else {
                let mut text = String::new();
                for path in &context {
                    let body = read_agent_file(ops, path)?;
                    text.push_str(&format!("### {path}\n{}\n\n", body.trim_end()));
                }
                Some(text)
            };
            let parent = parent
                .or_else(|| std::env::var("KANBAN_TASK_ID").ok())
                .ok_or_else(|| {
                    KanbanError::Permission(
                        "sub spawn requires the parent session and --parent or KANBAN_TASK_ID"
                            .into(),
                    )
                })?;
            let session_id = env_session(session);
            if std::env::var("KANBAN_TASK_ID").is_ok_and(|id| id != parent)
                || std::env::var("KANBAN_SESSION").is_ok_and(|id| id != session_id)
            {
                return Err(KanbanError::Permission(
                    "sub spawn must use the current parent session".into(),
                ));
            }
            let child = ops.sub_spawn(
                crate::core::subagents::SubSpawnRequest {
                    parent_id: parent,
                    title,
                    description,
                    backend,
                    model,
                    effort,
                    readonly,
                    from_parent: if from_parent {
                        Some(true)
                    } else if from_project {
                        Some(false)
                    } else {
                        None
                    },
                    context,
                },
                &session_id,
            )?;
            if json {
                println!("{}", serde_json::json!(child));
            } else {
                println!("{}", child.id);
            }
        }
        SubCommand::Done {
            id,
            session,
            summary,
        } => {
            require_sub_caller(ops, &id, true)?;
            let session_id = session.or_else(|| std::env::var("KANBAN_SESSION").ok());
            if summary.trim().is_empty() {
                return Err(KanbanError::Invalid(
                    "--summary must not be empty: it is everything the parent reads".into(),
                ));
            }
            let task = ops.sub_done(&id, session_id.as_deref(), Some(&summary))?;
            println!(
                "Subagent {id} {}",
                task.sub_state.map(|s| s.as_str()).unwrap_or("done")
            );
        }
        SubCommand::Wait {
            ids,
            any,
            session,
            json,
        } => return sub_wait(ops, ids, any, session, json),
        SubCommand::Output { id, json, discard } => {
            require_sub_caller(ops, &id, false)?;
            print_output(ops, &id, json)?;
            if discard {
                ops.sub_discard(&id)?;
                println!("Discarded {id}");
            }
        }
        SubCommand::Merge { id } => {
            require_sub_caller(ops, &id, false)?;
            println!("{}", ops.sub_merge(&id)?);
        }
        SubCommand::Discard { id } => {
            require_sub_caller(ops, &id, false)?;
            ops.sub_discard(&id)?;
            println!("Discarded {id}");
        }
        SubCommand::Send { id, message } => {
            require_sub_caller(ops, &id, false)?;
            let task = ops.sub_send(&id, &message)?;
            println!(
                "{id} {}",
                task.sub_state.map(|s| s.as_str()).unwrap_or("queued")
            );
        }
        SubCommand::Cancel { id, reason } => {
            require_sub_caller(ops, &id, false)?;
            let task = ops.sub_cancel(&id, &reason)?;
            println!(
                "{id} {}",
                task.sub_state.map(|s| s.as_str()).unwrap_or("cancelled")
            );
        }
        SubCommand::List { parent, json } => {
            // Reap crashed subagents first: no daemon may be pumping.
            pump_subagents_with_monitors(ops);
            let parent = parent.or_else(|| std::env::var("KANBAN_TASK_ID").ok());
            let subs = ops.list_subagents(parent.as_deref())?;
            if json {
                println!("{}", serde_json::json!(subs));
            } else if subs.is_empty() {
                println!("No subagents.");
            } else {
                for task in subs {
                    println!(
                        "{:<10} {:<10} {:<10} {}",
                        task.id,
                        task.parent_task.as_deref().unwrap_or("-"),
                        crate::core::subagents::sub_state_name(&task),
                        task.title
                    );
                }
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn env_session(explicit: Option<String>) -> String {
    explicit
        .or_else(|| std::env::var("KANBAN_SESSION").ok())
        .unwrap_or_else(|| "default".to_string())
}

pub fn run() -> ExitCode {
    let cli = Cli::parse();
    let startup = if matches!(
        &cli.command,
        Some(Command::Guide { .. } | Command::Skill { .. })
    ) {
        Ok(())
    } else {
        crate::core::project::store_root().and_then(|root| crate::core::sync::prepare(&root))
    };
    match startup.and_then(|()| dispatch(cli)) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("Error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn launch_tui(selector: Option<&str>) -> Result<ExitCode> {
    match resolve::resolve_tui(selector)? {
        Some(resolve::Resolved::Project(project)) => crate::tui::run_project(project)?,
        Some(resolve::Resolved::InPlace(path)) => crate::tui::run_in_place(path)?,
        None => crate::tui::run(crate::tui::TuiStart::Projects { return_to: None })?,
    }
    Ok(ExitCode::SUCCESS)
}

/// `kanban limits`: remaining subscription capacity per provider. Reuses the
/// snapshot the TUI caches unless it is stale (or `--refresh` is given), so
/// repeated calls do not re-poll the providers.
fn print_compacted_threads(project: Option<&str>, compacted: Vec<(String, usize, usize)>) {
    for (task_id, before, after) in compacted {
        let label = project.map_or(task_id.clone(), |name| format!("{name}/{task_id}"));
        println!("{label}: {before} -> {after} messages");
    }
}

fn print_limits(output_format: &str, refresh: bool) -> Result<()> {
    let snapshot = match limits::cached() {
        Some(snapshot)
            if !refresh
                && !snapshot.is_stale(
                    chrono::Utc::now().timestamp(),
                    limits::DEFAULT_REFRESH_INTERVAL,
                ) =>
        {
            snapshot
        }
        _ => limits::refresh_blocking(refresh),
    };
    if output_format == "json" {
        let json = serde_json::to_string_pretty(snapshot.as_ref())
            .map_err(|err| KanbanError::Invalid(format!("cannot serialize limits: {err}")))?;
        println!("{json}");
        return Ok(());
    }
    let now = chrono::Utc::now().timestamp();
    for provider in limits::PROVIDERS {
        let Some(entry) = snapshot.get(provider) else {
            continue;
        };
        let note = match &entry.state {
            limits::ProviderState::Ready => None,
            limits::ProviderState::NotConfigured => Some("not configured".to_string()),
            limits::ProviderState::SignedOut => Some("signed out".to_string()),
            limits::ProviderState::Unavailable(reason) => Some(reason.clone()),
        };
        if let Some(note) = note {
            println!("{provider:<9} {note}");
            continue;
        }
        let age = entry
            .data_age(now)
            .filter(|age| *age >= 60)
            .map(|age| format!("  ({} old)", limits::format_span(age)))
            .unwrap_or_default();
        // A window that has already rolled over reports a period that is gone;
        // say so rather than print the number it froze at.
        let windows = entry.live_windows(now);
        if windows.is_empty() {
            println!("{provider:<9} stale{age}");
            continue;
        }
        for (index, window) in windows.into_iter().enumerate() {
            let name = if index == 0 { provider } else { "" };
            let reset = window
                .resets_in(now)
                .map(|seconds| format!("resets in {}", limits::format_span(seconds)))
                .unwrap_or_else(|| "reset unknown".to_string());
            let age = if index == 0 { age.as_str() } else { "" };
            println!(
                "{name:<9} {:<5}{:>5.0}% left  {reset}{age}",
                window.label, window.remaining_percent
            );
        }
    }
    Ok(())
}

/// `kanban update [--check]`: report (or install) the newest GitHub release.
/// Deliberately project-independent — updating the binary has nothing to do
/// with any board, so it runs from any directory, with no project at all.
fn run_update(check_only: bool) -> Result<ExitCode> {
    // The cache-or-blocking split print_limits uses: a status inside the
    // check interval answers from the cache, anything else pays one
    // blocking check. A failed check is a missing answer, not a crash.
    let now = chrono::Utc::now().timestamp();
    let fresh = match update::cached() {
        Some(status)
            if !update::status_expired(&status, update::configured_interval_hours(), now) =>
        {
            Some(status)
        }
        _ => None,
    };
    let Some(status) = fresh.or_else(|| update::check_latest(false).ok()) else {
        if check_only {
            println!("No cached update status yet, and the check could not run just now.");
            return Ok(ExitCode::SUCCESS);
        }
        eprintln!("Error: the update check failed; kanban4ai was not changed");
        return Ok(ExitCode::FAILURE);
    };
    if check_only {
        print_update_report(&status);
        return Ok(ExitCode::SUCCESS);
    }
    if !update::is_update_available(&status) {
        print_update_report(&status);
        return Ok(ExitCode::SUCCESS);
    }
    match update::apply_update(&status) {
        Ok(applied) => {
            println!(
                "Updated kanban4ai to {} ({}).",
                applied.version,
                applied.binary.display()
            );
            println!(
                "Restart kanban4ai (or open a new terminal) — the running process \
                 still executes the old version."
            );
            Ok(ExitCode::SUCCESS)
        }
        // The package manager owns the binary, so its upgrade command *is*
        // the update: pointing at it did what was asked (SUCCESS, not FAILURE).
        Err(err @ update::ApplyError::PackageManaged { .. }) => {
            println!("{err}");
            Ok(ExitCode::SUCCESS)
        }
        Err(err) => {
            eprintln!("Error: {err}");
            Ok(ExitCode::FAILURE)
        }
    }
}

fn print_update_report(status: &update::UpdateStatus) {
    let installed = update::installed_version();
    if update::is_update_available(status) {
        println!(
            "Update available: kanban4ai {installed} → {}",
            status.latest_version
        );
        if status.asset_url.is_some() {
            println!("Run `kanban update` to install it.");
        }
    } else {
        println!(
            "kanban4ai {installed} is up to date (latest release {}).",
            status.latest_version
        );
    }
    if !status.notes_url.is_empty() {
        println!("Release notes: {}", status.notes_url);
    }
}

fn dispatch(cli: Cli) -> Result<ExitCode> {
    let command = cli.command.unwrap_or(Command::Tui);
    match command {
        Command::Guide { topic } => return guide::run(topic),
        Command::Skill { command } => return skill::run(command),
        Command::Decision(command) => return decision::run(cli.project.as_deref(), command),
        Command::Init { path, copy, force } => return init::init(&path, copy, force),
        Command::Project(command) => return project::run(command),
        Command::Backup {
            with_artifacts,
            dir,
            action,
        } => return backup::run(with_artifacts, dir, action),
        Command::ResolveAgent { requested, command } => {
            println!("{}", resolve_opencode_agent(&command, &requested));
            return Ok(ExitCode::SUCCESS);
        }
        Command::FormatStream => {
            format_stream(
                std::io::stdin().lock(),
                &mut std::io::stdout().lock(),
                |event| {
                    limits::record_claude_stream_event(event);
                },
            )?;
            return Ok(ExitCode::SUCCESS);
        }
        Command::CheckoutWorktree => {
            crate::core::vcs::populate_worktree(&std::env::current_dir()?)?;
            return Ok(ExitCode::SUCCESS);
        }
        Command::StatuslineBridge => {
            bridge::statusline_bridge(&mut std::io::stdin().lock());
            return Ok(ExitCode::SUCCESS);
        }
        Command::Limits {
            output_format,
            refresh,
            bridge: bridge_command,
        } => {
            match bridge_command {
                Some(bridge::LimitsBridge::Bridge { action }) => match action {
                    bridge::BridgeAction::Install => bridge::bridge_install()?,
                    bridge::BridgeAction::Remove => bridge::bridge_remove()?,
                },
                None => print_limits(&output_format, refresh)?,
            }
            return Ok(ExitCode::SUCCESS);
        }
        Command::Stats { compact, family } => {
            if let Some(id) = family {
                let resolved = resolve::resolve_settings(cli.project.as_deref())?
                    .ok_or_else(|| KanbanError::Invalid("Select a project for --family".into()))?;
                let ops = resolved.operations();
                let parent = ops
                    .storage
                    .load_task(&id)?
                    .ok_or_else(|| KanbanError::Invalid(format!("task {id} not found")))?;
                let children = ops.subagents_of(&parent.id)?;
                let budget = ops.config.get_orchestration()?.subagents.fresh_token_budget;
                print!(
                    "{}",
                    stats::family_report(ops.data_root(), &parent, &children, budget)?
                );
                return Ok(ExitCode::SUCCESS);
            }
            return stats_command(cli.project.as_deref(), compact);
        }
        Command::CompactThreads {
            all_projects: true, ..
        } => {
            for project in ProjectStore::open()?.list()? {
                print_compacted_threads(
                    Some(&project.name),
                    ThreadManager::new(&project.data_root)?.compact_all_repeats()?,
                );
            }
            return Ok(ExitCode::SUCCESS);
        }
        Command::Update { check } => return run_update(check),
        Command::AutoMode {
            state,
            questions,
            arbiter_backend,
            arbiter_model,
            arbiter_effort,
            arbiter_timeout,
            max_resolver_runs,
        } => {
            let store = ProjectStore::open()?;
            let changed = state.is_some()
                || questions.is_some()
                || arbiter_backend.is_some()
                || arbiter_model.is_some()
                || arbiter_effort.is_some()
                || arbiter_timeout.is_some()
                || max_resolver_runs.is_some();
            let mode = if changed {
                let _lock = store.lock()?;
                let mut config = store.load_global_config()?;
                let mut mode = config.auto_mode();
                if let Some(state) = state {
                    mode.enabled = state == "on";
                }
                if let Some(questions) = questions {
                    mode.questions = AutoQuestions::parse(&questions);
                }
                for (value, slot) in [
                    (arbiter_backend, &mut mode.arbiter_backend),
                    (arbiter_model, &mut mode.arbiter_model),
                    (arbiter_effort, &mut mode.arbiter_effort),
                ] {
                    if let Some(value) = value {
                        *slot = Some(value).filter(|v| !v.trim().is_empty());
                    }
                }
                if let Some(secs) = arbiter_timeout.filter(|secs| *secs > 0) {
                    mode.arbiter_timeout_secs = secs;
                }
                if let Some(runs) = max_resolver_runs {
                    mode.max_resolver_runs = runs;
                }
                config.set_auto_mode(&mode);
                store.save_global_config(&config)?;
                mode
            } else {
                store.load_global_config()?.auto_mode()
            };
            print_auto_mode(&mode);
            return Ok(ExitCode::SUCCESS);
        }
        Command::Net { command } => return net::run(command),
        Command::Tui => return launch_tui(cli.project.as_deref()),
        Command::Daemon { interval, once } => {
            return daemon::run(once, interval, cli.project.as_deref());
        }
        Command::Join {
            invite,
            name,
            fresh,
        } => {
            return serve::join(&invite, name.as_deref(), fresh);
        }
        Command::Serve {
            port,
            issue_token,
            pairing,
            discovery,
        } => {
            return serve::run(port, issue_token.as_deref(), pairing, discovery);
        }
        _ => {}
    }
    let ops = resolve::resolve_project(cli.project.as_deref())?.operations();
    let mut command = command;
    if let Some(task_id) = command.task_id_mut() {
        *task_id = ops.resolve_task_alias(task_id)?;
    }
    // Settings that loaded but will not do what they look like they do. On
    // stderr so it never contaminates a command's parseable stdout.
    if ops.config.load().is_ok() {
        for warning in ops.config.warnings() {
            eprintln!("Warning: {warning}");
        }
    }
    match command {
        Command::Create {
            title,
            description,
            ai_model,
            ai_effort,
            agent_backend,
            agent_name,
            interactive,
            readonly,
            permission,
            silence,
            designer,
            promptmax,
            reviewer,
            orchestrator,
            role,
            subagent_model,
            chained_to,
            launch_at,
            depends_on,
        } => {
            let launch_at = match launch_at.as_deref() {
                Some(value) => Some(
                    timefmt::parse_hhmm(value)
                        .map(timefmt::next_launch_at)
                        .ok_or_else(|| {
                            KanbanError::Invalid(format!(
                                "invalid --launch-at '{value}': expected HH:MM (local time)"
                            ))
                        })?,
                ),
                None => None,
            };
            let task = ops.create_task(NewTask {
                title,
                description,
                ai_model,
                ai_effort,
                agent_backend,
                agent_name,
                interactive,
                permission: if readonly {
                    Some("readonly".into())
                } else {
                    permission.filter(|p| !p.trim().is_empty())
                },
                silence,
                use_designer: designer,
                use_promptmax: promptmax,
                use_reviewer: reviewer,
                use_orchestrator: orchestrator,
                chained_to: chained_to.filter(|c| !c.is_empty()),
                explicit_assignment: false,
                launch_at,
                depends_on: depends_on
                    .into_iter()
                    .filter(|d| !d.trim().is_empty())
                    .collect(),
                needs: None,
                parent_task: None,
                role_profile: None,
                agent_role: role.filter(|r| !r.trim().is_empty()),
                subagent_model: subagent_model.filter(|m| !m.trim().is_empty()),
                runner: None,
            })?;
            println!("Created task {}: {}", task.id, task.title);
            if let Some(chained_to) = &task.chained_to {
                println!("Chained to {chained_to} (auto-runs when it reaches Review)");
            }
            if let Some(launch_at) = &task.launch_at {
                println!("Planned launch at {}", timefmt::format(launch_at));
            }
        }
        Command::Init { .. } | Command::Project(_) | Command::Decision(_) => {
            unreachable!("handled before resolve")
        }
        Command::List {
            status,
            search,
            sort,
            order,
            output_format,
            all,
        } => {
            let mut tasks = ops.list_tasks(status.as_deref(), search.as_deref(), &sort, &order)?;
            // Subagents live inside their parent: `--all` lists them right
            // after it.
            let mut subagents: std::collections::HashMap<String, Vec<Task>> =
                std::collections::HashMap::new();
            if all {
                for sub in ops.list_subagents(None)? {
                    if let Some(parent) = sub.parent_task.clone() {
                        subagents.entry(parent).or_default().push(sub);
                    }
                }
            }
            if output_format == "json" {
                if all {
                    tasks = tasks
                        .into_iter()
                        .flat_map(|task| {
                            let subs = subagents.remove(&task.id).unwrap_or_default();
                            std::iter::once(task).chain(subs)
                        })
                        .collect();
                }
                println!("{}", tasks_to_json(&tasks)?);
            } else if tasks.is_empty() {
                println!("No tasks found.");
            } else {
                println!("{:<12} {:<15} Title", "ID", "Status");
                println!("{}", "-".repeat(48));
                for task in tasks {
                    println!(
                        "{:<12} {:<15} {}",
                        task.id,
                        task.status.as_str(),
                        task.title
                    );
                    for sub in subagents.remove(&task.id).unwrap_or_default() {
                        println!(
                            "  └ {:<8} {:<15} {}",
                            sub.id,
                            crate::core::subagents::state_label(&sub),
                            sub.title
                        );
                    }
                }
            }
        }
        Command::Take {
            task_id,
            session,
            agent,
        } => {
            let session_id = env_session(session);
            match ops.take_task(&task_id, &session_id, agent)? {
                Some(task) => {
                    println!("Task {task_id} assigned to session {session_id}");
                    println!("Status: {}", task.status);
                    if !task.description.is_empty() {
                        println!("\nDescription:\n{}", task.description);
                    }
                }
                None => {
                    eprintln!("Failed to take task {task_id}");
                    if agent {
                        eprintln!("Check if you already have an active task.");
                    }
                }
            }
        }
        Command::Done {
            task_id,
            session,
            agent,
            cancel_subagents,
        } => {
            let session_id = env_session(session);
            if cancel_subagents
                && let Some(task) = ops.get_task(&task_id)?
                && !task.is_subagent()
            {
                if agent {
                    ops.require_current_agent_session(&task, &session_id)?;
                }
                for id in ops.cancel_live_subagents(&task_id, "parent finished with done")? {
                    println!("Cancelled subagent {id}");
                }
            }
            let repeat = agent
                && ops
                    .get_task(&task_id)?
                    .is_some_and(|task| ops.already_completed_by(&task, &session_id));
            match ops.complete_task(&task_id, &session_id, agent) {
                Ok(Some(task)) => {
                    if repeat {
                        println!(
                            "Task {task_id} was already completed by this session ({}); nothing to do",
                            task.status
                        );
                    } else {
                        println!("Task {task_id} marked as {}", task.status);
                    }
                    return Ok(ExitCode::SUCCESS);
                }
                Ok(None) => eprintln!("Failed to complete task {task_id}"),
                Err(err) => eprintln!("Error: {err}"),
            }
            if agent
                && let (Ok(config), Ok(Some(task))) = (ops.config.load(), ops.get_task(&task_id))
                && config.task_role(&task) != crate::core::config::AgentRole::Executor
            {
                return Ok(ExitCode::FAILURE);
            }
        }
        Command::Fail {
            task_id,
            reason,
            session,
        } => {
            let session_id = env_session(session);
            ops.fail_task(&task_id, &session_id, &reason)?;
            println!(
                "Task {task_id} failed: {reason}\nEnd your reply now; it will not be auto-resumed."
            );
        }
        Command::Context {
            task_id,
            text,
            file,
            source,
        } => {
            let text = match file {
                Some(path) => read_agent_file(&ops, &path)?,
                None => text,
            };
            let session_id = std::env::var("KANBAN_SESSION").ok();
            ContextManager::new(ops.data_root()).append_context_with_session(
                &task_id,
                &text,
                &source,
                session_id.as_deref(),
                &ops.storage,
            )?;
            println!("Context added to {task_id}");
        }
        Command::Ask {
            task_id,
            question,
            agent,
            wait_for_answer,
            variants,
            timeout,
            session,
        } => {
            if wait_for_answer {
                let session_id = env_session(session);
                let message = ops.ask_and_wait(
                    &task_id,
                    &question,
                    Some(&session_id),
                    variants,
                    timeout,
                    None,
                )?;
                match message.and_then(|m| m.answer) {
                    Some(answer) => println!("{answer}"),
                    None => eprintln!("Failed to add question to {task_id}"),
                }
                return Ok(ExitCode::SUCCESS);
            }

            let source = if agent { "agent" } else { "user" };
            let session_id = agent
                .then(|| session.or_else(|| std::env::var("KANBAN_SESSION").ok()))
                .flatten();
            match ops.ask_question_for_session(
                &task_id,
                &question,
                source,
                session_id.as_deref(),
                variants,
            )? {
                Some(task) => {
                    println!("Question added to {task_id}");
                    if task.has_questions {
                        println!("Task has pending questions.");
                    }
                }
                None => eprintln!("Failed to add question to {task_id}"),
            }
        }
        Command::AskForm {
            task_id,
            file,
            agent,
            session,
        } => {
            let text = read_agent_file(&ops, &file)?;
            let form = AskForm::parse(&text)?;
            let source = if agent { "agent" } else { "user" };
            let session_id = agent
                .then(|| session.or_else(|| std::env::var("KANBAN_SESSION").ok()))
                .flatten();
            match ops.ask_form(&task_id, &form, source, session_id.as_deref())? {
                Some((task, count)) => {
                    println!("Posted {count} question(s) from form to {task_id}");
                    if task.has_questions {
                        println!("Task has pending questions.");
                    }
                }
                None => eprintln!("Failed to add questions to {task_id}"),
            }
        }
        Command::Answer {
            task_id,
            question_ref,
            answer,
        } => {
            let question_ref =
                if question_ref.chars().all(|c| c.is_ascii_digit()) && !question_ref.is_empty() {
                    QuestionRef::Index(question_ref.parse().unwrap_or(usize::MAX))
                } else {
                    QuestionRef::MsgId(question_ref)
                };
            match ops.answer_question(&task_id, question_ref, &answer)? {
                Some(outcome) => {
                    println!("Answer added to {task_id}");
                    if outcome.remaining > 0 {
                        println!("{} question(s) still open", outcome.remaining);
                    } else if outcome.queued {
                        println!("All questions answered; agent queued for a free agent slot");
                    } else if let Some(session) = outcome.resumed_session {
                        println!("All questions answered; agent resumed on {session}");
                    } else if outcome.task.status == TaskStatus::InProgress {
                        println!(
                            "All questions answered; agent was not running and auto-resume is off"
                        );
                    }
                }
                None => eprintln!("Failed to answer question on {task_id}"),
            }
        }
        Command::Questions { task_id } => {
            let messages = ops.list_open_messages(&task_id)?;
            if messages.is_empty() {
                println!("No open messages.");
            } else {
                for message in messages {
                    let variants = if message.variants.is_empty() {
                        String::new()
                    } else {
                        format!(" | variants: {}", message.variants.join(", "))
                    };
                    println!(
                        "{} [{}] {}{}",
                        message.id, message.kind, message.body, variants
                    );
                }
            }
        }
        Command::Suggest {
            task_id,
            suggestion,
        } => match ops.suggest_improvement(&task_id, &suggestion, "agent", vec![])? {
            Some(_) => println!("Suggestion added to {task_id}"),
            None => eprintln!("Failed to add suggestion to {task_id}"),
        },
        Command::Track { task_id, paths } => {
            // Path by path, so the ones recorded before a failure are reported.
            for path in paths {
                for tracked in ops.track_external(&task_id, std::slice::from_ref(&path))? {
                    println!("Tracking for {task_id}: {tracked}");
                }
            }
        }
        Command::ResultPath {
            task_id,
            path,
            clear,
        } => {
            let path = if clear { None } else { path };
            match ops.set_result_path(&task_id, path.as_deref().map(Path::new))? {
                Some(task) => match task.result_path {
                    Some(pinned) => println!("Result path pinned on {task_id}: {pinned}"),
                    None => println!("Result path cleared on {task_id}"),
                },
                None => eprintln!("Task {task_id} not found"),
            }
        }
        Command::Reject { task_id, msg_id } => match ops.reject_message(&task_id, &msg_id)? {
            Some(_) => println!("Message {msg_id} rejected on {task_id}"),
            None => eprintln!("Message {msg_id} not found on {task_id}"),
        },
        Command::Unreject { task_id, msg_id } => match ops.unreject_message(&task_id, &msg_id)? {
            Some(_) => println!("Message {msg_id} restored on {task_id}"),
            None => eprintln!("Message {msg_id} not found on {task_id}"),
        },
        Command::Verdict {
            task_id,
            approve,
            changes,
            file,
            session,
            agent,
        } => {
            let session_id = env_session(session);
            let decision = if approve {
                Verdict::Approve
            } else {
                let mut text = changes.unwrap_or_default();
                if let Some(path) = file {
                    let from_file = read_agent_file(&ops, &path)?;
                    if text.trim().is_empty() {
                        text = from_file;
                    } else {
                        text.push('\n');
                        text.push_str(&from_file);
                    }
                }
                if text.trim().is_empty() {
                    return Err(KanbanError::Invalid(
                        "kanban verdict requires --approve or --changes <text> (or --file)"
                            .to_string(),
                    ));
                }
                Verdict::Changes(text)
            };
            match ops.submit_verdict(&task_id, &session_id, agent, decision)? {
                Some(task) => {
                    println!("Task {task_id} verdict recorded ({})", task.status.as_str())
                }
                None => eprintln!("Failed to record verdict on {task_id}"),
            }
        }
        Command::Edit {
            task_id,
            permission,
            designer,
            promptmax,
            reviewer,
            role,
            subagent_model,
        } => {
            let updated = ops.update_task(
                &task_id,
                TaskPatch {
                    permission: permission
                        .map(|permission| (!permission.trim().is_empty()).then_some(permission)),
                    use_designer: designer.map(Toggle::is_on),
                    use_promptmax: promptmax.map(Toggle::is_on),
                    use_reviewer: reviewer.map(Toggle::is_on),
                    agent_role: role.map(|role| (!role.trim().is_empty()).then_some(role)),
                    subagent_model: subagent_model
                        .map(|model| (!model.trim().is_empty()).then_some(model)),
                    ..Default::default()
                },
            )?;
            if updated.is_none() {
                return Err(KanbanError::Invalid(format!("Task {task_id} not found")));
            }
            println!("Updated task {task_id}");
        }
        Command::Edits { task_id, text } => match ops.set_review_edits(&task_id, &text)? {
            Some(_) => println!("Review edits saved on {task_id}"),
            None => eprintln!("Task {task_id} not found"),
        },
        Command::Rerun {
            task_id,
            session,
            now,
        } => {
            // Never park a re-run in a queue nothing can drain: with the
            // queue or auto-launch off, `rerun` starts the agent directly.
            let mode = if now || !ops.queue_can_dispatch()? {
                RunMode::Immediate
            } else {
                RunMode::Queued
            };
            match ops.rerun_review_task(&task_id, session.as_deref(), mode)? {
                Some(task)
                    if task.session.is_none() && task.run_phase != Some(RunPhase::Queued) =>
                {
                    println!("Re-run requested for {task_id} on its runner");
                }
                Some(task) if mode == RunMode::Immediate => println!(
                    "Task {task_id} re-running ({})",
                    task.session.as_deref().unwrap_or("none")
                ),
                Some(_) => println!("Task {task_id} queued for re-run"),
                None => eprintln!("Task {task_id} not found"),
            }
        }
        Command::Revert { task_id, session } => {
            let session_id = session.unwrap_or_else(|| {
                format!("ses-revert-{}", timefmt::now().format("%Y%m%d-%H%M%S"))
            });
            if ops.launch_revert(&task_id, &session_id)? {
                println!("Task {task_id} revert launched ({session_id})");
            } else {
                eprintln!("Failed to launch revert for {task_id}");
                return Ok(ExitCode::FAILURE);
            }
        }
        Command::Move {
            task_id,
            target_status,
            agent,
        } => match ops.move_task(&task_id, &target_status, agent) {
            Ok(Some(_)) => println!("Task {task_id} moved to {target_status}"),
            Ok(None) => eprintln!("Task {task_id} not found"),
            Err(KanbanError::Permission(msg)) => eprintln!("Permission denied: {msg}"),
            Err(err) => eprintln!("Error: {err}"),
        },
        Command::Chain {
            task_id,
            target_id,
            clear,
        } => return chain_command(&ops, &task_id, target_id.as_deref(), clear),
        Command::Depends { task_id, on, clear } => {
            return depends_command(&ops, &task_id, &on, clear);
        }
        Command::Plan {
            task_id,
            file,
            session,
            agent,
        } => {
            return plan_command(&ops, &task_id, &file, session.as_deref().filter(|_| agent));
        }
        Command::ArchiveDone => {
            let archived = ops.archive_done_tasks()?;
            println!("Archived {} done task(s).", archived.len());
        }
        Command::Archive {
            search,
            output_format,
        } => {
            let tasks = ops.list_archived_tasks(search.as_deref())?;
            if output_format == "json" {
                println!("{}", tasks_to_json(&tasks)?);
            } else if tasks.is_empty() {
                println!("No archived tasks found.");
            } else {
                println!("{:<12} {:<19} Title", "ID", "Updated");
                println!("{}", "-".repeat(60));
                for task in tasks {
                    let updated = task.updated_at.format("%Y-%m-%d %H:%M");
                    println!("{:<12} {:<19} {}", task.id, updated.to_string(), task.title);
                }
            }
        }
        Command::Show {
            task_id,
            with_context,
        } => {
            let Some(task) = ops.get_task(&task_id)? else {
                eprintln!("Task {task_id} not found");
                return Ok(ExitCode::SUCCESS);
            };
            println!("ID: {}", task.id);
            println!("Title: {}", task.title);
            println!("Status: {}", task.status);
            if let Some(agent_backend) = &task.agent_backend {
                println!("Agent: {agent_backend}");
            }
            if let Some(agent_name) = &task.agent_name {
                println!("Agent persona: {agent_name}");
            }
            if let Some(ai_model) = &task.ai_model {
                println!("AI Model: {ai_model}");
            }
            if let Some(ai_effort) = &task.ai_effort {
                println!("Effort: {ai_effort}");
            }
            if let Some(chained_to) = &task.chained_to {
                println!("Chained to: {chained_to}");
            }
            if let Some(result_path) = ops.result_path(&task) {
                println!("Result path: {}", result_path.display());
            }
            if let Some(launch_at) = &task.launch_at {
                println!("Planned launch: {}", timefmt::format(launch_at));
            }
            if !task.depends_on.is_empty() {
                let readiness = ops.dependency_readiness(&task)?;
                println!(
                    "Depends on: {} ({})",
                    task.depends_on.join(", "),
                    if readiness.is_ready() {
                        "ready".to_string()
                    } else {
                        readiness.summary()
                    }
                );
            }
            if let Some(needs) = &task.needs {
                println!("Needs from upstream: {needs}");
            }
            if let Some(role_profile) = &task.role_profile {
                println!(
                    "Role profile: {role_profile} (candidate {})",
                    task.roster_index + 1
                );
            }
            if task.is_subagent() {
                println!(
                    "Subagent of: {} ({})",
                    task.parent_task.as_deref().unwrap_or("-"),
                    crate::core::subagents::state_label(&task)
                );
                if let Some(summary) = &task.sub_summary {
                    println!("Summary: {summary}");
                }
            } else if let Some(parent_task) = &task.parent_task {
                println!(
                    "{}: {parent_task}",
                    if task.spawned {
                        "Spawned by"
                    } else {
                        "Planned by"
                    }
                );
            }
            if let Some(role) = &task.agent_role {
                println!("Role: {role}");
            }
            if let Some(model) = &task.subagent_model {
                println!("Subagent model: {model}");
            }
            if task.use_orchestrator {
                println!(
                    "Planner: on ({})",
                    if task.orchestrated {
                        "graph planned"
                    } else {
                        "plans a subtask graph on the next run"
                    }
                );
            }
            if let Some(permission) = task.permission() {
                println!("Permission: {permission}");
            }
            if task.silence {
                println!("Silence: on");
            }
            if let Some(session) = &task.session {
                println!("Session: {session}");
            }
            if let Some(code) = &task.run_failure {
                println!("Run failure: {code}");
            }
            for run in crate::core::sync::remote_runs(ops.data_root(), &task.id)? {
                println!(
                    "Run: {} · {} · {}",
                    run.label(),
                    run.phase,
                    run.branch.as_deref().unwrap_or("-")
                );
            }
            println!("Created: {}", timefmt::format(&task.created_at));
            println!("Updated: {}", timefmt::format(&task.updated_at));
            if !task.description.is_empty() {
                println!("\nDescription:\n{}", task.description);
            }
            let subagents = ops.subagent_table(&task.id, false)?;
            if !subagents.is_empty() {
                println!("\nSubagents:\n{}", subagents.trim_end());
            }
            if with_context {
                let context =
                    ContextManager::new(ops.data_root()).get_context(&task_id, &ops.storage)?;
                if !context.is_empty() {
                    println!("\nContext:\n{context}");
                }
            }
        }
        Command::CompactThreads { task_id, .. } => {
            let threads = ThreadManager::new(ops.data_root())?;
            let compacted = match task_id {
                Some(task_id) => threads
                    .compact_repeats(&task_id)?
                    .map(|(before, after)| (task_id, before, after))
                    .into_iter()
                    .collect(),
                None => threads.compact_all_repeats()?,
            };
            if compacted.is_empty() {
                println!("No repeated notes to collapse.");
            }
            print_compacted_threads(None, compacted);
        }
        Command::Compact { task_id, force } => {
            let config = Config::new(ops.data_root());
            let threshold = config.get_threshold("context_auto_compact")? as usize;
            let result = CompactionManager::new(ops.data_root())
                .compact_context(&task_id, threshold, force)?;
            match result.status {
                CompactionStatus::Compacted => {
                    println!(
                        "Context compacted: {} -> {} bytes",
                        result.before, result.after
                    );
                    println!("Reduction: {} bytes", result.reduction());
                }
                CompactionStatus::BelowThreshold => println!(
                    "Context size ({} bytes) below threshold. Use --force to compact anyway.",
                    result.before
                ),
                CompactionStatus::NoContext => println!("No context found for this task."),
            }
        }
        Command::Spawn {
            title,
            parent,
            description,
            backend,
            model,
            effort,
            readonly,
            depends_on,
            session,
            json,
        } => {
            let parent = parent
                .or_else(|| std::env::var("KANBAN_TASK_ID").ok())
                .ok_or_else(|| {
                    KanbanError::Permission(
                        "spawn requires the parent session and --parent or KANBAN_TASK_ID".into(),
                    )
                })?;
            let session_id = env_session(session);
            if std::env::var("KANBAN_TASK_ID").is_ok_and(|id| id != parent)
                || std::env::var("KANBAN_SESSION").is_ok_and(|id| id != session_id)
            {
                return Err(KanbanError::Permission(
                    "spawn must use the current parent session".into(),
                ));
            }
            let child = ops.spawn_task(
                crate::core::operations::SpawnRequest {
                    parent_id: parent,
                    title,
                    description,
                    backend,
                    model,
                    effort,
                    readonly,
                    depends_on,
                },
                &session_id,
            )?;
            if json {
                println!("{}", serde_json::json!(child));
            } else {
                println!("{}", child.id);
            }
        }
        Command::Output { id, json } => print_output(&ops, &id, json)?,
        Command::Sub { command } => return run_sub(&ops, command),
        Command::Wait {
            ids,
            timeout,
            session,
            json,
            no_waiting,
        } => {
            let settings = ops.config.get_orchestration()?.spawn;
            let timeout =
                std::time::Duration::from_secs(timeout.unwrap_or(settings.wait_timeout_secs));
            let started = std::time::Instant::now();
            let session_id = env_session(session);
            let parent = std::env::var("KANBAN_TASK_ID").ok();
            if parent.is_some()
                && ids.iter().any(|id| {
                    ops.storage
                        .load_task(id)
                        .ok()
                        .flatten()
                        .is_some_and(|t| t.is_subagent())
                })
            {
                return sub_wait(&ops, ids, false, Some(session_id), json);
            }
            loop {
                let states = ops.wait_poll(&ids)?;
                let terminal = states.iter().all(|s| s.terminal);
                let timed_out = started.elapsed() >= timeout;
                let release = !no_waiting && parent.is_some() && ops.spawn_wait_needs_slot(&ids)?;
                if terminal || timed_out || release {
                    let waiting = !terminal && !no_waiting && parent.is_some();
                    if waiting {
                        ops.declare_waiting_for(parent.as_deref().unwrap(), &session_id, &ids)?;
                    }
                    if json {
                        println!(
                            "{}",
                            serde_json::json!({"statuses": states, "waiting": waiting})
                        );
                    } else {
                        for state in &states {
                            println!("{}  {}  {}", state.id, state.state, state.title);
                        }
                        if waiting {
                            println!(
                                "Waiting declared. End your reply now; the board relaunches you when helpers finish or the deadline passes."
                            );
                        }
                    }
                    return Ok(ExitCode::from(if terminal {
                        if states.iter().all(|s| s.success) {
                            0
                        } else {
                            4
                        }
                    } else if waiting {
                        3
                    } else {
                        2
                    }));
                }
                std::thread::sleep(
                    std::time::Duration::from_secs(settings.wait_poll_secs)
                        .min(timeout.saturating_sub(started.elapsed())),
                );
            }
        }
        Command::Heartbeat { session } => {
            let session_id = env_session(session);
            let sessions = SessionManager::new(ops.data_root());
            if let Some(previous_seen) = sessions.heartbeat_seen(&session_id)? {
                sessions.sample_live_tokens(&session_id, previous_seen);
            }
            println!("Heartbeat updated for session {session_id}");
        }
        Command::Waiting {
            task_id,
            eta,
            note,
            session,
        } => {
            let session_id = env_session(session);
            let deadline = ops.declare_waiting(&task_id, &session_id, eta, note.as_deref())?;
            println!(
                "Wait recorded for {task_id} (session {session_id}). \
                 Relaunch deadline: {deadline}. End your reply now; you will be relaunched \
                 after the deadline to check the result."
            );
        }
        Command::Wake {
            task_id,
            session,
            reason,
        } => {
            ops.signal_wait(&task_id, &session, &reason)?;
            // The exit monitor may be asleep until the fallback deadline.
            ops.wake_expired_waits()?;
            println!("Wake requested for {task_id} (session {session})");
        }
        Command::Detach {
            task_id,
            eta,
            note,
            session,
            command,
        } => {
            let session_id = env_session(session);
            let job = ops.detach_command(&task_id, &session_id, eta, note.as_deref(), &command)?;
            println!(
                "Detached pid {} for {task_id} (session {session_id}).\n\
                 Output: {}\n\
                 Exit code file: {}\n\
                 Relaunch deadline: {}. End your reply now; you will be relaunched \
                 after the deadline to check the result.",
                job.pid,
                job.log_file.display(),
                job.status_file.display(),
                job.deadline
            );
        }
        Command::CheckSessions => {
            for wake in ops.wake_expired_waits()? {
                match wake {
                    WaitWake::Queued { task_id } => {
                        println!("Wait deadline passed: {task_id} queued for a free agent slot");
                    }
                    WaitWake::Resumed {
                        task_id,
                        session_id,
                    } => {
                        println!("Resumed {task_id} after wait deadline → {session_id}");
                    }
                }
            }
            let timeout =
                Config::new(ops.data_root()).get_threshold("session_heartbeat_timeout")?;
            let crashed = SessionManager::new(ops.data_root()).check_sessions(timeout)?;
            if crashed.is_empty() {
                println!("No crashed sessions found.");
            } else {
                println!("Found {} crashed sessions:", crashed.len());
                for session in crashed {
                    println!("  {} (task: {})", session.id, session.task_id);
                    if ops
                        .storage
                        .load_task(&session.task_id)?
                        .is_some_and(|task| task.is_subagent())
                    {
                        let _ = ops.schedule_subagent_restart_for_session(
                            &session.task_id,
                            Some(&session.id),
                            None,
                            "session heartbeat timed out",
                        );
                        spawn_subagent_restart_monitor(&ops, &session.task_id, &session.id)?;
                        continue;
                    }
                    // Same steps as the daemon tick: a heartbeat-timeout
                    // crash gets its backoff (and its desktop alert) even
                    // when no daemon is running.
                    let _ = ops.schedule_crash_restart(&session.task_id, "heartbeat timeout");
                }
            }
            let _ = ops.pump_subagents()?;
            let restarted = ops.due_restarts()?;
            for task_id in &restarted {
                println!("Crash-restart due: {task_id} handed to the queue");
            }
            let launched = ops.due_launches()?;
            for task_id in &launched {
                println!("Planned launch due: {task_id} handed to the queue");
            }
            for task_id in ops.dispatch_ready_dependents()? {
                println!("Dependencies satisfied: {task_id} handed to the queue");
            }
            let dispatched = ops.dispatch_queue()?;
            for item in &dispatched {
                println!(
                    "Dispatched {} → {} ({})",
                    item.task_id, item.session_id, item.backend
                );
            }
            for overlap in ops.detect_write_overlaps() {
                println!(
                    "Provenance overlap: {} ({}) and {} ({}) both wrote {} while running concurrently",
                    overlap.task_a,
                    overlap.session_a,
                    overlap.task_b,
                    overlap.session_b,
                    overlap.path
                );
            }
            let availability = crate::core::vcs::availability(ops.work_path());
            if availability.is_available() {
                println!("Isolation: available");
            } else {
                println!("Isolation: unavailable — {availability}");
            }
        }
        Command::Recover { task_id } => match ops.recover_task(&task_id)? {
            Some(_) => {
                println!("Task {task_id} recovered and moved to To Do");
            }
            None => eprintln!("Task {task_id} not found"),
        },
        Command::Integrate { task_id, branch } => match match branch.as_deref() {
            Some(branch) => ops.integrate_received(&task_id, branch)?,
            None => ops.integrate_task(&task_id)?,
        } {
            Some((task, LandOutcome::Landed { changed })) => {
                println!(
                    "Landed {} into {} ({} path(s), unstaged):",
                    branch
                        .as_deref()
                        .or(task.branch.as_deref())
                        .unwrap_or("branch"),
                    ops.work_path().display(),
                    changed.len()
                );
                for path in changed {
                    println!("  {}", path.display());
                }
                println!("Commit manually after review; the integration ref has advanced.");
            }
            Some((task, LandOutcome::Conflict { paths })) => {
                println!(
                    "Merge conflicts landing {} — nothing was written to the work folder:",
                    task.id
                );
                for path in paths {
                    println!("  {path}");
                }
                println!(
                    "Resolve in the work folder or the worktree, then run \
                     \"kanban integrate {}\" again.",
                    task.id
                );
            }
            Some((_, LandOutcome::Deferred(reason))) => {
                eprintln!("Landing deferred: {reason}");
            }
            Some((task, LandOutcome::NotIsolated)) => {
                eprintln!("Task {} has no isolated branch to integrate", task.id);
                return Ok(ExitCode::FAILURE);
            }
            None => eprintln!("Task {task_id} not found"),
        },
        Command::Stop { task_id } => match ops.stop_task(&task_id)? {
            Some(task) => {
                if let Some(session) = task.session.as_deref() {
                    println!("Stopped {task_id} session {session}");
                } else {
                    println!("Stop requested for {task_id} on its runner");
                }
            }
            None => {
                eprintln!("Task {task_id} not found");
                return Ok(ExitCode::FAILURE);
            }
        },
        Command::Continue {
            task_id,
            node,
            last_published,
        } => {
            let value = serve::continue_on_board(ops.data_root(), &task_id, &node, last_published)?;
            if let Some(error) = value.get("error") {
                eprintln!(
                    "{}: {}",
                    error["code"].as_str().unwrap_or(""),
                    error["message"].as_str().unwrap_or("")
                );
                return Ok(ExitCode::FAILURE);
            }
            println!("{value}");
        }
        Command::Sessions => {
            let session_mgr = SessionManager::new(ops.data_root());
            let active = session_mgr.list_active_sessions();
            if active.is_empty() {
                println!("No active sessions.");
                return Ok(ExitCode::SUCCESS);
            }
            println!(
                "{:<28} {:<36} {:<12} {:<16} Last Seen",
                "Session ID", "Task", "Tokens", "Started"
            );
            println!("{}", "-".repeat(108));
            for session in active {
                let started = session.started_at.format("%Y-%m-%d %H:%M").to_string();
                let last_seen = session.last_seen.format("%Y-%m-%d %H:%M").to_string();
                let task_label = match ops.get_task(&session.task_id)? {
                    Some(task) => truncate_chars(&format!("{} {}", task.id, task.title), 36),
                    None => match session.name.as_deref() {
                        Some(name) => truncate_chars(&format!("{} {}", session.task_id, name), 36),
                        None => session.task_id.clone(),
                    },
                };
                let tokens = estimate_session_tokens(ops.data_root(), &session.id);
                let tokens_label = tokens.map_or("unknown".to_string(), format_thousands);
                println!(
                    "▶ {:<26} {:<36} {:<12} {:<16} {}",
                    session.id, task_label, tokens_label, started, last_seen
                );
            }
        }
        Command::Tui
        | Command::Guide { .. }
        | Command::Skill { .. }
        | Command::Net { .. }
        | Command::Limits { .. }
        | Command::Stats { .. }
        | Command::Update { .. }
        | Command::StatuslineBridge
        | Command::Serve { .. }
        | Command::Join { .. }
        | Command::Daemon { .. }
        | Command::Backup { .. } => {
            unreachable!("handled before resolve")
        }
        Command::AgentExit {
            task_id,
            session,
            status,
        } => match ops.reconcile_agent_exit(&task_id, &session, status)? {
            AgentExitOutcome::Closed => println!("Session {session} for {task_id} closed"),
            AgentExitOutcome::Waiting => {
                spawn_wait_resume_monitor(&task_id, &session)?;
                println!(
                    "Session {session} for {task_id} is in a declared wait; \
                     the agent will be relaunched at the wait deadline"
                )
            }
            AgentExitOutcome::Resumed(new_session) => println!(
                "Session {session} for {task_id} ended without done/ask/waiting; \
                 auto-resumed as {new_session}"
            ),
            AgentExitOutcome::ResumeExhausted
                if ops
                    .storage
                    .load_task(&task_id)?
                    .is_some_and(|task| task.is_subagent()) =>
            {
                let reason = ops
                    .storage
                    .load_task(&task_id)?
                    .and_then(|task| task.sub_reason)
                    .unwrap_or_else(|| "no reason recorded".into());
                eprintln!(
                    "{}",
                    exhausted_subagent_message(&session, &task_id, &reason)
                );
                return Ok(ExitCode::FAILURE);
            }
            AgentExitOutcome::ResumeExhausted => {
                eprintln!(
                    "Session {session} for {task_id} ended without done/ask/waiting and the \
                     auto-resume budget is spent; session marked crashed"
                );
                return Ok(ExitCode::FAILURE);
            }
            AgentExitOutcome::LaunchFailed(new_session) => {
                eprintln!(
                    "Session {session} for {task_id} ended without done/ask/waiting, but auto-resume launch failed; {new_session} marked crashed"
                );
                return Ok(ExitCode::FAILURE);
            }
            AgentExitOutcome::Crashed => {
                spawn_subagent_restart_monitor(&ops, &task_id, &session)?;
                eprintln!("Session {session} for {task_id} crashed with status {status}");
                return Ok(ExitCode::FAILURE);
            }
        },
        Command::WaitResume { task_id, session } => {
            wait_resume_monitor(&ops, &task_id, &session)?;
        }
        Command::Arbiter { task_id } => {
            let fallback = crate::agent::arbiter::run_arbiter(&ops, &task_id)?;
            if fallback > 0 {
                println!("{fallback} question(s) on {task_id} fell back to the decide answer");
            }
        }
        Command::ResolveAgent { .. }
        | Command::FormatStream
        | Command::CheckoutWorktree
        | Command::AutoMode { .. } => {
            unreachable!("handled before resolve")
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn print_auto_mode(mode: &AutoMode) {
    let blank = |value: &Option<String>| value.clone().unwrap_or_else(|| "default".to_string());
    println!("Auto mode: {}", if mode.enabled { "on" } else { "off" });
    println!("Questions: {}", mode.questions.as_str());
    println!(
        "Arbiter: backend={} model={} effort={} timeout={}s",
        blank(&mode.arbiter_backend),
        blank(&mode.arbiter_model),
        blank(&mode.arbiter_effort),
        mode.arbiter_timeout_secs
    );
    println!("Max resolver runs per task: {}", mode.max_resolver_runs);
}

/// Reformat a claude stream-json transcript (read line by line) into
/// human-readable text. Recognized events are rendered (assistant text, tool
/// one-liners, final result); other JSON events are dropped; non-JSON lines
/// (backend stderr, banners) pass through untouched so nothing is lost.
/// `on_event` sees every JSON event first; the wrapper uses it to record the
/// run's live claude rate-limit windows.
fn format_stream(
    input: impl std::io::BufRead,
    output: &mut impl std::io::Write,
    mut on_event: impl FnMut(&serde_json::Value),
) -> Result<()> {
    for line in input.lines() {
        let line = line?;
        match serde_json::from_str::<serde_json::Value>(line.trim()) {
            Ok(value) => {
                on_event(&value);
                if let Some(rendered) = crate::core::provenance::render_stream_event(&value) {
                    writeln!(output, "{rendered}")?;
                }
            }
            Err(_) => writeln!(output, "{line}")?,
        }
    }
    Ok(())
}

/// Seconds between subagent pumps of the `wait-resume` monitor while a
/// parent waits on its subagents with no daemon to pump them.
const SUBAGENT_PUMP_SECS: u64 = 60;

/// The exit line for a subagent whose relaunch budget ran out: the failure
/// reason the subagent recorded, not a guess.
fn exhausted_subagent_message(session_id: &str, task_id: &str, reason: &str) -> String {
    format!(
        "Session {session_id} for subagent {task_id} failed: {reason} (see its thread); \
         session marked crashed"
    )
}

/// A crashed subagent's pending restart, if `session_id` still owns it.
fn pending_subagent_restart(
    ops: &Operations,
    task_id: &str,
    session_id: &str,
) -> Result<Option<chrono::NaiveDateTime>> {
    Ok(ops.storage.load_task(task_id)?.and_then(|task| {
        (task.is_live_subagent() && task.session.as_deref() == Some(session_id))
            .then_some(task.restart_at)
            .flatten()
    }))
}

/// Start the `wait-resume` monitor for a crashed subagent whose restart is
/// pending, so the relaunch happens even when no daemon or TUI pumps.
fn spawn_subagent_restart_monitor(ops: &Operations, task_id: &str, session_id: &str) -> Result<()> {
    if pending_subagent_restart(ops, task_id, session_id)?.is_some() {
        spawn_wait_resume_monitor(task_id, session_id)?;
    }
    Ok(())
}

/// One-off subagent pump for commands that may run with no daemon (`sub
/// list`, `sub wait`): a crash it detects gets a `wait-resume` monitor, so
/// the scheduled relaunch actually happens.
fn pump_subagents_with_monitors(ops: &Operations) {
    let pending = |ops: &Operations| -> Vec<(String, String)> {
        ops.list_subagents(None)
            .unwrap_or_default()
            .into_iter()
            .filter(|task| task.is_live_subagent() && task.restart_at.is_some())
            .filter_map(|task| Some((task.id, task.session?)))
            .collect()
    };
    let _ = ops.pump_subagents();
    // Every pending restart, not only the ones this pump scheduled: a restart
    // whose monitor is gone (or whose stop is retried) must still be pumped.
    // A duplicate monitor is harmless, since each pump re-checks under lock.
    for (task_id, session_id) in pending(ops) {
        let _ = spawn_subagent_restart_monitor(ops, &task_id, &session_id);
    }
}

fn wait_resume_monitor(ops: &Operations, task_id: &str, session_id: &str) -> Result<()> {
    let session_mgr = SessionManager::new(ops.data_root());
    loop {
        let now = timefmt::now();
        if let Some(at) = pending_subagent_restart(ops, task_id, session_id)? {
            match (at - now).to_std() {
                Ok(wait) if at > now => {
                    std::thread::sleep(wait.min(std::time::Duration::from_secs(60)));
                }
                _ => {
                    // A failed pump (a busy lock, a transient I/O error)
                    // must not end the monitor that owns the relaunch.
                    if let Err(err) = ops.pump_subagents() {
                        eprintln!("wait-resume {task_id}: subagent pump failed: {err}");
                    }
                    std::thread::sleep(std::time::Duration::from_secs(5));
                }
            }
            continue;
        }
        let Some(session) = session_mgr.load_session(session_id) else {
            return Ok(());
        };
        if session.task_id != task_id
            || session.status != crate::core::models::SessionStatus::Active
        {
            return Ok(());
        }
        if session.wait_trigger.is_some() && session.wait_until.is_none() {
            // A parent in `sub wait`: pump its subagents (crash detection,
            // restarts, the wake itself) until the wait ends.
            std::thread::sleep(std::time::Duration::from_secs(SUBAGENT_PUMP_SECS));
            let _ = ops.pump_subagents();
            continue;
        }
        let Some(deadline) = session.wait_until else {
            return Ok(());
        };
        if deadline > now
            && session.wake_reason.is_none()
            && let Ok(wait) = (deadline - now).to_std()
        {
            std::thread::sleep(wait.min(std::time::Duration::from_secs(60)));
            continue;
        }
        let woken = ops.wake_expired_waits()?;
        if !woken.is_empty() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_secs(5));
    }
}

fn spawn_wait_resume_monitor(task_id: &str, session_id: &str) -> Result<()> {
    let exe = std::env::current_exe()?;
    let mut command = ProcessCommand::new(exe);
    command
        .arg("wait-resume")
        .arg(task_id)
        .arg("--session")
        .arg(session_id)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command.spawn()?;
    Ok(())
}

fn chain_command(
    ops: &Operations,
    task_id: &str,
    target_id: Option<&str>,
    clear: bool,
) -> Result<ExitCode> {
    if !clear && target_id.is_none() {
        let Some(task) = ops.get_task(task_id)? else {
            eprintln!("Task {task_id} not found");
            return Ok(ExitCode::SUCCESS);
        };
        match &task.chained_to {
            Some(chained_to) => println!("{task_id} is chained to {chained_to}"),
            None => println!("{task_id} is not chained to any task"),
        }
        return Ok(ExitCode::SUCCESS);
    }

    let new_value = if clear {
        None
    } else {
        let target_id = target_id.expect("checked above");
        if ops.get_task(target_id)?.is_none() {
            eprintln!("Target task {target_id} not found");
            return Ok(ExitCode::SUCCESS);
        }
        if target_id == task_id {
            eprintln!("A task cannot be chained to itself");
            return Ok(ExitCode::SUCCESS);
        }
        Some(target_id.to_string())
    };

    let updated = ops.update_task(
        task_id,
        TaskPatch {
            chained_to: Some(new_value.clone()),
            ..Default::default()
        },
    )?;
    if updated.is_none() {
        eprintln!("Task {task_id} not found");
        return Ok(ExitCode::SUCCESS);
    }
    match new_value {
        Some(target) => {
            println!("{task_id} chained to {target} (auto-runs when it reaches Review)")
        }
        None => println!("Chain removed from {task_id}"),
    }
    Ok(ExitCode::SUCCESS)
}

/// `kanban depends`: show or replace a task's DAG edges.
fn depends_command(
    ops: &Operations,
    task_id: &str,
    on: &[String],
    clear: bool,
) -> Result<ExitCode> {
    let Some(task) = ops.get_task(task_id)? else {
        eprintln!("Task {task_id} not found");
        return Ok(ExitCode::SUCCESS);
    };
    if !clear && on.is_empty() {
        if task.depends_on.is_empty() {
            println!("{task_id} does not depend on any task");
        } else {
            let readiness = ops.dependency_readiness(&task)?;
            println!("{task_id} depends on: {}", task.depends_on.join(", "));
            println!(
                "Status: {} — {}",
                if readiness.is_ready() {
                    "ready"
                } else {
                    "waiting"
                },
                readiness.summary()
            );
        }
        let dependents = ops.dependents_of(task_id)?;
        if !dependents.is_empty() {
            println!(
                "Waiting on {task_id}: {}",
                dependents
                    .iter()
                    .map(|task| task.id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        return Ok(ExitCode::SUCCESS);
    }

    let dependencies = if clear { Vec::new() } else { on.to_vec() };
    let updated = ops.set_dependencies(task_id, dependencies)?;
    match updated {
        None => eprintln!("Task {task_id} not found"),
        Some(task) if task.depends_on.is_empty() => {
            println!("Dependencies removed from {task_id}")
        }
        Some(task) => println!(
            "{task_id} now waits for {} (and is prompted with their results)",
            task.depends_on.join(", ")
        ),
    }
    Ok(ExitCode::SUCCESS)
}

/// `kanban plan`: ingest an orchestrator's subtask graph.
fn plan_command(
    ops: &Operations,
    task_id: &str,
    file: &str,
    session_id: Option<&str>,
) -> Result<ExitCode> {
    let yaml = std::fs::read_to_string(file).map_err(|err| {
        crate::core::error::KanbanError::Invalid(format!("cannot read plan file {file}: {err}"))
    })?;
    let plan = crate::core::graph::Plan::parse(&yaml)?;
    let outcome = ops.apply_plan(task_id, &plan, session_id)?;
    println!(
        "Plan accepted for {task_id}: {} subtask(s) created",
        outcome.created.len()
    );
    for task in &outcome.created {
        let waits = if task.depends_on.is_empty() {
            "root".to_string()
        } else {
            format!("after {}", task.depends_on.join(", "))
        };
        println!("  {} {} ({waits})", task.id, task.title);
    }
    println!("{task_id} now waits for all of them; finish the planning phase with kanban done.");
    Ok(ExitCode::SUCCESS)
}

fn tasks_to_json(tasks: &[Task]) -> Result<String> {
    let values: Vec<serde_json::Value> = tasks.iter().map(task_to_json).collect();
    serde_json::to_string_pretty(&values)
        .map_err(|e| crate::core::error::KanbanError::Invalid(e.to_string()))
}

/// Full task dict (including `description`) in the Python `to_dict` key order.
fn task_to_json(task: &Task) -> serde_json::Value {
    let mut value = task_to_json_base(task);
    // Subagent fields only on subagents, so ordinary tasks keep the
    // original key set.
    if task.is_subagent() {
        value["kind"] = serde_json::json!(task.kind);
        value["sub_state"] = serde_json::json!(task.sub_state);
        value["sub_summary"] = serde_json::json!(task.sub_summary);
        value["sub_collected"] = serde_json::json!(task.sub_collected);
    }
    value
}

fn task_to_json_base(task: &Task) -> serde_json::Value {
    serde_json::json!({
        "id": task.id,
        "title": task.title,
        "description": task.description,
        "status": task.status.as_str(),
        "session": task.session,
        "created_at": timefmt::format(&task.created_at),
        "updated_at": timefmt::format(&task.updated_at),
        "has_questions": task.has_questions,
        "context_file": task.context_file,
        "context_size": task.context_size,
        "ai_model": task.ai_model,
        "ai_effort": task.ai_effort,
        "agent_backend": task.agent_backend,
        "agent_name": task.agent_name,
        "interactive": task.interactive,
        "readonly": task.permission() == Some("readonly"),
        "permission": task.permission(),
        "silence": task.silence,
        "use_designer": task.use_designer,
        "use_promptmax": task.use_promptmax,
        "use_reviewer": task.use_reviewer,
        "use_orchestrator": task.use_orchestrator,
        "chained_to": task.chained_to,
        "launch_at": task
            .launch_at
            .as_ref()
            .map(timefmt::format),
        "depends_on": task.depends_on,
        "needs": task.needs,
        "parent_task": task.parent_task,
        "spawned": task.spawned,
        "role_profile": task.role_profile,
        "agent_role": task.agent_role,
        "subagent_model": task.subagent_model,
        "review_edits": task.review_edits,
    })
}

fn format_thousands(value: i64) -> String {
    let digits = value.abs().to_string();
    let mut grouped = String::new();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    if value < 0 {
        format!("-{grouped}")
    } else {
        grouped
    }
}

fn truncate_chars(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

/// Store-wide stats. `--project` selects the board whose thresholds apply
/// (`compact_report_top_n` for `--compact`, `stats_issue_samples` for both).
/// Outside a board the built-in defaults apply. A missing project fails; an
/// unregistered `<cwd>/.kanban` is read in place, never adopted into the store.
/// Readable records are still printed when some lines or files are bad; the
/// exit code stays success and a stderr warning points at the report section.
fn stats_command(project: Option<&str>, compact: bool) -> Result<ExitCode> {
    let resolved = resolve::resolve_settings(project)?;
    let threshold = |key: &str| -> Result<i64> {
        match &resolved {
            Some(resolved) => Config::new(resolved.operations().data_root()).get_threshold(key),
            None => Config::default_threshold(key),
        }
    };
    let samples = usize::try_from(threshold("stats_issue_samples")?).map_err(|_| {
        KanbanError::Invalid("stats_issue_samples must be a non-negative integer".into())
    })?;
    let top_n = if compact {
        Some(
            usize::try_from(threshold("compact_report_top_n")?)
                .ok()
                .filter(|n| *n > 0)
                .ok_or_else(|| {
                    KanbanError::Invalid("compact_report_top_n must be a positive integer".into())
                })?,
        )
    } else {
        None
    };
    let now = timefmt::now();
    let entries = stats::collect_store_entries()?;
    let costs = ProjectStore::open()
        .and_then(|store| store.load_global_config())
        .map(|config| config.token_costs())
        .unwrap_or_default();
    let full = stats::render_report(&entries, now, samples, &costs);
    if let Some(top_n) = top_n {
        let reports_dir = ProjectStore::open()?.root().join("reports");
        fs::create_dir_all(&reports_dir)?;
        let path = reports_dir.join(format!(
            "stats-{}-{}.txt",
            now.format("%Y%m%d-%H%M%S-%f"),
            std::process::id()
        ));
        atomic_write_text(&path, &full)?;
        println!(
            "{}",
            stats::render_compact_report(&entries, now, top_n, samples, &costs)
        );
        println!("Full report: {}", path.display());
        if let Some(summary) = stats::incomplete_summary(&entries) {
            eprintln!(
                "warning: {summary}; see DATA QUALITY section; full report: {}",
                path.display()
            );
        }
    } else {
        println!("{full}");
        if let Some(summary) = stats::incomplete_summary(&entries) {
            eprintln!("warning: {summary}; see DATA QUALITY section");
        }
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::exhausted_subagent_message;

    #[test]
    fn exhausted_subagent_names_its_recorded_reason() {
        let message = exhausted_subagent_message(
            "ses-1",
            "TASK-9",
            "backend run completed without sub done; crash-restart budget spent",
        );
        assert!(message.contains("failed: backend run completed without sub done"));
        assert!(!message.contains("ended without sub done"));
    }
}
