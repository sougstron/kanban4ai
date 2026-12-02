//! Per-project configuration (`.kanban/config.yaml`).
//!
//! Sections other than `columns` are kept as loose YAML mappings (like the
//! Python dicts) so user-added keys survive load/save; typed accessors coerce
//! values on read. All thresholds/rules used by business logic must come from
//! here — never hardcode them.

use serde::{Deserialize, Serialize};
use serde_yaml_ng::{Mapping, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::core::error::{KanbanError, Result};
use crate::core::global::{GLOBAL_CONFIG_FILE, GlobalConfig};
use crate::core::models::{Role, Task};
use crate::core::project::PROJECTS_DIR;
use crate::core::storage::atomic_write_text;

pub const DEFAULT_DEFERRED_CLEANUP_RETRY_SECS: i64 = 600;

/// Machine-local publication policy for kanban's private Git refs.
///
/// `code_remote` is deliberately absent by default: an ordinary project
/// `origin` must never receive WIP merely because sync was enabled.  A remote
/// may contain `{project}`, allowing one bare repository per project on the
/// sync server.  `wip_push` is the explicit legacy fallback to the project's
/// ordinary code remote when no dedicated remote is configured.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncCodeSettings {
    pub code_remote: Option<String>,
    pub wip_push: bool,
    pub cleanup_runs: bool,
}

impl SyncCodeSettings {
    pub fn from_global(global: &GlobalConfig) -> Result<Self> {
        let settings: Self = global
            .extras
            .get("sync")
            .cloned()
            .map(serde_yaml_ng::from_value)
            .transpose()?
            .unwrap_or_default();
        if settings
            .code_remote
            .as_deref()
            .is_some_and(|remote| remote.trim().is_empty())
        {
            return Err(KanbanError::Invalid(
                "sync.code_remote must not be blank".into(),
            ));
        }
        Ok(settings)
    }

    pub fn remote_for(&self, project: &str) -> Option<String> {
        self.code_remote
            .as_deref()
            .map(|remote| remote.replace("{project}", project))
    }
}

/// Written verbatim by `kanban init`; also the source of per-key fallbacks.
/// Mirrors the Python `DEFAULT_CONFIG` exactly.
pub const DEFAULT_CONFIG_YAML: &str = r#"runner:
  default: auto
  auto_order: [server, here]
columns:
- name: To Do
  id: todo
- name: In Progress
  id: in_progress
- name: Review
  id: review
- name: Done
  id: done
rules:
  one_task_per_instance: true
  user_only_review_to_done: true
  auto_move_on_assign: true
  auto_move_on_complete: true
  questions_go_to_review: false
  resume_after_last_answer: true
  auto_launch_on_delegate: true
  auto_launch_chained: true
thresholds:
  context_embed_max_size: 5120
  context_warning: 51200
  context_auto_compact: 102400
  session_heartbeat_timeout: 1800
  context_summary_max_length: 5000
  tui_refresh_interval: 1
  question_poll_interval: 3
  question_wait_timeout: 600
  max_auto_resumes: 3
  waiting_min_eta: 10
  waiting_max_eta: 604800
  waiting_default_eta: 900
  waiting_eta_multiplier: 2
  waiting_note_max_chars: 1000
  agent_reply_max_chars: 32768
  agent_reply_message_max_chars: 8192
  compact_report_top_n: 5
  stats_issue_samples: 3
  limits_refresh_interval: 120
  deferred_cleanup_retry_interval: 600
verification:
  command: null
  block_on_failure: true
tui:
  name: Kanban
  card_height_lines: 4
  card_line_max_symbols: 40
  max_tasks_per_column: 100
  theme: textual-dark
  task_sort: task_number
  detail_tab: thread
  show_limits: true
  hide_kanban_messages: false
auto_launch:
  enabled: true
  use_tmux: true
  terminal_fallback: true
  auto_complete_on_exit: false
  default_agent: opencode
  model: openai/gpt-5.5
  models:
  - openai/gpt-5.5
  - opencode/deepseek-v4-flash-free
  - opencode-go/kimi-k2.7-code
  - opencode-go/deepseek-v4-flash
  - opencode-go/mimo-v2.5
  - opencode-go/minimax-m3
  agent: null
  role: executor
  subagent_model: same
notifications:
  enabled: true
  questions: true
  completion: true
  chained_start: true
  waiting: true
  command: notify-send
  timeout: 3
  max_body_chars: 240
agents:
  opencode:
    command: opencode
    model: openai/gpt-5.5
    models:
    - openai/gpt-5.5
    - opencode/deepseek-v4-flash-free
    - opencode-go/kimi-k2.7-code
    - opencode-go/deepseek-v4-flash
    - opencode-go/mimo-v2.5
    - opencode-go/minimax-m3
    effort: null
    agent: null
    agent_options:
    - sisyphus
    - prometheus
    - atlas
    extra_args: []
  claude:
    command: claude
    model: sonnet
    models:
    - fable
    - opus
    - sonnet
    - haiku
    effort: null
    efforts:
    - low
    - medium
    - high
    - xhigh
    - max
    agent: null
    extra_args:
    - --dangerously-skip-permissions
  codex:
    command: codex
    model: gpt-5.5
    models:
    - gpt-6-astra
    - gpt-5.6-sol
    - gpt-5.6-terra
    - gpt-5.6-luna
    - gpt-5.5
    effort: null
    efforts:
    - low
    - medium
    - high
    - xhigh
    - max
    agent: null
    extra_args:
    - --dangerously-bypass-approvals-and-sandbox
    - --skip-git-repo-check
  omp:
    command: omp
    model: null
    models:
    - openai-codex/gpt-5.6-sol
    - xai-oauth/grok-4.5
    effort: null
    efforts:
    - off
    - minimal
    - low
    - medium
    - high
    - xhigh
    - max
    agent: null
    extra_args: []
  pi:
    command: pi
    model: null
    models:
    - anthropic/claude-sonnet-5
    - openai-codex/gpt-5.6-sol
    effort: null
    efforts:
    - off
    - minimal
    - low
    - medium
    - high
    - xhigh
    - max
    agent: null
    extra_args: []
  omo:
    command: omo
    model: null
    models:
    - anthropic/claude-sonnet-5
    - openai-codex/gpt-5.6-sol
    effort: null
    efforts:
    - off
    - minimal
    - low
    - medium
    - high
    - xhigh
    - max
    agent: null
    extra_args: []
  grok:
    command: grok
    model: grok-4.7
    models:
    - grok-4.7
    - grok-4.7-build-fast
    - grok-4.6
    - grok-4.5
    effort: null
    efforts:
    - low
    - medium
    - high
    - xhigh
    agent: null
    extra_args:
    - --permission-mode
    - bypassPermissions
  kimi:
    command: kimi
    model: kimi-code/kimi-for-coding
    models:
    - kimi-code/kimi-for-coding
    - kimi-code/kimi-for-coding-highspeed
    - kimi-code/k3
    - kimi-code/k3-256k
    - kimi-code/k3.1-pro
    - kimi-code/k3.1-pro-highspeed
    effort: null
    efforts:
    - thinking
    - no-thinking
    agent: null
    extra_args: []
orchestration:
  queue_enabled: true
  max_running_total: 3
  max_running_per_backend:
    claude: 2
    codex: 2
    opencode: 2
    omp: 2
    pi: 2
    omo: 2
    grok: 2
    kimi: 2
  max_running_per_backend_model: {}
  max_running_per_role:
    orchestrator: 1
    designer: 1
    reviewer: 1
    executor: 3
  auto_restart:
    enabled: true
    delays_minutes:
    - 1
    - 30
    - 270
  designer:
    enabled: false
    backend: claude
    model: sonnet
    effort: null
    agent: null
    promptmax:
      enabled: false
      style: expanded
      backend: null
      model: same
      effort: null
      agent: null
  reviewer:
    enabled: false
    backend: claude
    model: sonnet
    effort: null
    agent: null
    on_changes_requested: in_progress
    max_rounds: 3
  spawn:
    policy: allowed
    helper_model: same
    max_depth: 2
    max_children: 4
    wait_poll_secs: 5
    wait_timeout_secs: 600
    wait_eta_secs: 900
  subagents:
    max_parallel_per_parent: 3
    max_running_total: 6
    max_children: 4
    max_depth: 1
    stall_timeout: 7200
    context_budget_chars: 4000
  orchestrator:
    max_subtasks: 12
    upstream_budget_chars: 4000
    default_role: cheap
  roles: {}
  executors:
    middle: []
    cheap: []
    thresholds:
      week_percent: 5
      five_hour_percent: 15
    ask_grace_secs: 60
  isolation:
    mode: auto
    branch_prefix: kanban/
    integration_ref: refs/kanban/integration
    seed: live
    land: worktree
    on_conflict: review
    cleanup: on_land
    commit_message: "kanban: {task_id} {title}"
inherit:
  agent: true
  limits: true
  common: true
  task_sort: true
  detail_tab: true
  designer: true
  reviewer: true
  executor: true
  placement: true
  fan_out: true
  subagents: true
"#;

/// Placement preference only; availability and launch routing belong to the runner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub enum Runner {
    Auto,
    Server,
    Here,
    Laptop,
    Mobile,
    Node(String),
}

impl Runner {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "auto" => Some(Self::Auto),
            "server" => Some(Self::Server),
            "here" => Some(Self::Here),
            "laptop" => Some(Self::Laptop),
            "mobile" => Some(Self::Mobile),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Auto => "auto",
            Self::Server => "server",
            Self::Here => "here",
            Self::Laptop => "laptop",
            Self::Mobile => "mobile",
            Self::Node(name) => name,
        }
    }

    pub fn label(&self) -> &str {
        match self {
            Self::Auto => "Auto",
            Self::Server => "Сервер",
            Self::Here => "Это устройство",
            Self::Laptop => "Laptop",
            Self::Mobile => "Mobile",
            Self::Node(name) => name,
        }
    }

    pub fn node_role(&self) -> Option<crate::core::sync::NodeRole> {
        use crate::core::sync::NodeRole;
        match self {
            Self::Server => Some(NodeRole::Server),
            Self::Laptop => Some(NodeRole::Laptop),
            Self::Mobile => Some(NodeRole::Mobile),
            Self::Auto | Self::Here | Self::Node(_) => None,
        }
    }
}

impl From<Runner> for String {
    fn from(value: Runner) -> Self {
        match value {
            Runner::Auto => "auto".into(),
            Runner::Here => "here".into(),
            Runner::Server => "server".into(),
            Runner::Laptop => "laptop".into(),
            Runner::Mobile => "mobile".into(),
            Runner::Node(name) => name,
        }
    }
}

impl TryFrom<String> for Runner {
    type Error = String;

    fn try_from(value: String) -> std::result::Result<Self, Self::Error> {
        if let Some(preference) = Self::parse(&value) {
            return Ok(preference);
        }
        if !value.is_empty()
            && value
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            Ok(Self::Node(value))
        } else {
            Err("runner must be a placement preference or lowercase node slug".into())
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoardConfig {
    #[serde(default)]
    pub columns: Vec<Value>,
    #[serde(default)]
    pub rules: Mapping,
    #[serde(default)]
    pub thresholds: Mapping,
    #[serde(default)]
    pub tui: Mapping,
    #[serde(default)]
    pub auto_launch: Mapping,
    #[serde(default)]
    pub notifications: Mapping,
    #[serde(default)]
    pub agents: Mapping,
    #[serde(default)]
    pub verification: Mapping,
    #[serde(default)]
    pub orchestration: Mapping,
    #[serde(default, skip_serializing_if = "Mapping::is_empty")]
    pub runner: Mapping,
    /// Which setting groups follow the machine-wide config (see
    /// [`InheritFlags`]). Absent on boards written before global configs.
    #[serde(default, skip_serializing_if = "Mapping::is_empty")]
    pub inherit: Mapping,
    /// Project-wide agent instructions, injected into every task prompt of
    /// this board when non-blank. Project-only: never inherited.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub instructions: String,
    #[serde(flatten, default)]
    pub extras: Mapping,
}

/// The primary agent contract for a board. Executors work alone; orchestrators
/// are allowed to delegate implementation and investigation work.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentRole {
    #[default]
    Executor,
    Orchestrator,
}

impl AgentRole {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "executor" => Some(Self::Executor),
            "orchestrator" => Some(Self::Orchestrator),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Executor => "executor",
            Self::Orchestrator => "orchestrator",
        }
    }
}

impl Default for BoardConfig {
    fn default() -> Self {
        serde_yaml_ng::from_str(DEFAULT_CONFIG_YAML).expect("built-in default config is valid")
    }
}

impl BoardConfig {
    /// Resolve the primary agent role. New `auto_launch.role` wins; forced
    /// legacy fan-out is retained as a safe migration to orchestration.
    pub fn agent_role(&self) -> AgentRole {
        if let Some(role) = self
            .auto_launch
            .get("role")
            .and_then(Value::as_str)
            .and_then(AgentRole::parse)
        {
            return role;
        }
        let legacy_forced = self
            .orchestration
            .get("subagents")
            .and_then(Value::as_mapping)
            .and_then(|m| m.get("policy"))
            .or_else(|| {
                self.orchestration
                    .get("spawn")
                    .and_then(Value::as_mapping)
                    .and_then(|m| m.get("policy"))
            })
            .and_then(Value::as_str)
            .is_some_and(|policy| policy == "forced");
        if legacy_forced {
            AgentRole::Orchestrator
        } else {
            AgentRole::Executor
        }
    }

    /// Resolve the model roster used by delegated children. The new key is
    /// deliberately separate from the old policy settings but accepts their
    /// value as a read-only migration fallback.
    pub fn subagent_model(&self) -> SpawnHelperModel {
        self.auto_launch
            .get("subagent_model")
            .and_then(Value::as_str)
            .and_then(SpawnHelperModel::parse)
            .or_else(|| {
                self.orchestration
                    .get("subagents")
                    .and_then(Value::as_mapping)
                    .and_then(|m| m.get("helper_model"))
                    .or_else(|| {
                        self.orchestration
                            .get("spawn")
                            .and_then(Value::as_mapping)
                            .and_then(|m| m.get("helper_model"))
                    })
                    .and_then(Value::as_str)
                    .and_then(SpawnHelperModel::parse)
            })
            .unwrap_or_default()
    }

    /// Project override; the auto_launch spelling also participates in Agent inheritance.
    pub fn default_permission(&self) -> Option<String> {
        self.extras
            .get("default_permission")
            .or_else(|| self.auto_launch.get("default_permission"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(str::to_owned)
    }

    fn permission_map(&self, backend: &str) -> Option<&Mapping> {
        self.extras
            .get("backends")
            .and_then(Value::as_mapping)
            .and_then(|m| m.get(backend))
            .and_then(Value::as_mapping)
            .and_then(|m| m.get("permissions"))
            .and_then(Value::as_mapping)
    }

    pub fn configured_permission_args(
        &self,
        backend: &str,
        preset: &str,
    ) -> crate::core::error::Result<Option<Vec<String>>> {
        let value = self
            .permission_map(backend)
            .and_then(|m| m.get(preset))
            .or_else(|| {
                self.agents
                    .get(backend)
                    .and_then(Value::as_mapping)
                    .and_then(|m| m.get("permissions"))
                    .and_then(Value::as_mapping)
                    .and_then(|m| m.get(preset))
            });
        value
            .map(|v| {
                v.as_sequence()
                    .and_then(|args| args.iter().map(|a| a.as_str().map(str::to_owned)).collect())
                    .ok_or_else(|| {
                        crate::core::error::KanbanError::Invalid(format!(
                            "permissions.{preset} for {backend} must be a list of strings"
                        ))
                    })
            })
            .transpose()
    }

    pub fn permission_names(&self) -> Vec<String> {
        let mut custom = std::collections::BTreeSet::new();
        for backends in [
            Some(&self.agents),
            self.extras.get("backends").and_then(Value::as_mapping),
        ]
        .into_iter()
        .flatten()
        {
            for backend in backends.values() {
                if let Some(permissions) = backend.get("permissions").and_then(Value::as_mapping) {
                    custom.extend(
                        permissions
                            .keys()
                            .filter_map(Value::as_str)
                            .map(str::to_owned),
                    );
                }
            }
        }
        let mut names: Vec<String> = ["readonly", "edits", "full"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        custom.retain(|p| !names.contains(p));
        names.extend(custom);
        names
    }

    pub fn validate_permission(&self, permission: Option<&str>) -> crate::core::error::Result<()> {
        if let Some(preset) = permission.filter(|p| !p.trim().is_empty())
            && !self.permission_names().iter().any(|p| p == preset)
        {
            return Err(crate::core::error::KanbanError::Invalid(format!(
                "unknown permission preset '{preset}'; known: {}",
                self.permission_names().join(", ")
            )));
        }
        Ok(())
    }

    /// Task override > effective project placement (already inherited from global).
    pub fn runner_for(&self, task: Option<Runner>) -> Runner {
        task.unwrap_or_else(|| {
            self.runner
                .get("default")
                .and_then(Value::as_str)
                .and_then(Runner::parse)
                .unwrap_or(Runner::Auto)
        })
    }

    pub fn runner_auto_order(&self) -> Vec<Runner> {
        self.runner
            .get("auto_order")
            .and_then(Value::as_sequence)
            .map(|values| {
                values
                    .iter()
                    .filter_map(|v| v.as_str().and_then(Runner::parse))
                    .collect()
            })
            .unwrap_or_else(|| vec![Runner::Server, Runner::Here])
    }

    pub fn column_ids(&self) -> Vec<String> {
        self.columns
            .iter()
            .filter_map(|c| c.get("id").and_then(Value::as_str).map(str::to_owned))
            .collect()
    }

    pub fn column_names(&self) -> Vec<String> {
        self.columns
            .iter()
            .filter_map(|c| c.get("name").and_then(Value::as_str).map(str::to_owned))
            .collect()
    }
}

/// The orchestration keys owned by [`InheritGroup::Limits`].
const LIMIT_KEYS: [&str; 5] = [
    "queue_enabled",
    "max_running_total",
    "max_running_per_backend",
    "max_running_per_backend_model",
    "max_running_per_role",
];

/// A group of project settings that can follow the machine-wide config
/// (`<store>/config.yaml`). Project name, theme and everything not listed
/// here are always per project.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InheritGroup {
    /// `auto_launch:` and `agents:` — they move together because
    /// `default_agent` names a backend defined under `agents:`.
    Agent,
    /// Queue toggle and every `max_running_*` cap.
    Limits,
    /// `orchestration.auto_restart` and `tui.hide_kanban_messages`.
    Common,
    /// `tui.task_sort`.
    TaskSort,
    /// `tui.detail_tab`: the tab a task's detail opens on (`thread` | `diff`).
    DetailTab,
    Designer,
    Reviewer,
    Executor,
    Placement,
    FanOut,
    Subagents,
}

impl InheritGroup {
    pub const ALL: [InheritGroup; 11] = [
        InheritGroup::Agent,
        InheritGroup::Limits,
        InheritGroup::Common,
        InheritGroup::TaskSort,
        InheritGroup::DetailTab,
        InheritGroup::Designer,
        InheritGroup::Reviewer,
        InheritGroup::Executor,
        InheritGroup::Placement,
        InheritGroup::FanOut,
        InheritGroup::Subagents,
    ];

    /// The key under the project's `inherit:` section.
    pub fn key(self) -> &'static str {
        match self {
            InheritGroup::Agent => "agent",
            InheritGroup::Limits => "limits",
            InheritGroup::Common => "common",
            InheritGroup::TaskSort => "task_sort",
            InheritGroup::DetailTab => "detail_tab",
            InheritGroup::Designer => "designer",
            InheritGroup::Reviewer => "reviewer",
            InheritGroup::Executor => "executor",
            InheritGroup::Placement => "placement",
            InheritGroup::FanOut => "fan_out",
            InheritGroup::Subagents => "subagents",
        }
    }

    fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|group| *group == self)
            .unwrap_or(0)
    }

    /// The `orchestration` sub-mapping a bot/pool group owns outright.
    fn orchestration_section(self) -> Option<&'static str> {
        match self {
            InheritGroup::Designer => Some("designer"),
            InheritGroup::Reviewer => Some("reviewer"),
            InheritGroup::Executor => Some("executors"),
            InheritGroup::FanOut => Some("spawn"),
            InheritGroup::Subagents => Some("subagents"),
            _ => None,
        }
    }

    /// Whether an unmerged (as-read) project file sets any key of this group.
    fn defined_in(self, config: &BoardConfig) -> bool {
        let orch_has = |key: &str| config.orchestration.contains_key(key);
        match self {
            InheritGroup::Agent => !config.auto_launch.is_empty() || !config.agents.is_empty(),
            InheritGroup::Limits => {
                LIMIT_KEYS.iter().any(|key| orch_has(key))
                    || child_limit(&config.orchestration).is_some()
            }
            InheritGroup::Common => {
                orch_has("auto_restart") || config.tui.contains_key("hide_kanban_messages")
            }
            InheritGroup::TaskSort => config.tui.contains_key("task_sort"),
            InheritGroup::DetailTab => config.tui.contains_key("detail_tab"),
            InheritGroup::Placement => !config.runner.is_empty(),
            InheritGroup::Designer
            | InheritGroup::Reviewer
            | InheritGroup::Executor
            | InheritGroup::FanOut => self.orchestration_section().is_some_and(orch_has),
            InheritGroup::Subagents => config
                .orchestration
                .get("subagents")
                .and_then(Value::as_mapping)
                .is_some_and(|section| {
                    section
                        .keys()
                        .any(|key| key.as_str() != Some("max_children"))
                }),
        }
    }
}

/// Per-group "take this from the global config" switches (`inherit:`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InheritFlags([bool; 11]);

impl InheritFlags {
    pub fn all(inherit: bool) -> Self {
        Self([inherit; 11])
    }

    pub fn get(&self, group: InheritGroup) -> bool {
        self.0[group.index()]
    }

    pub fn set(&mut self, group: InheritGroup, inherit: bool) {
        self.0[group.index()] = inherit;
    }

    /// Flags for a project file as read from disk, before defaults are
    /// merged in. With an `inherit:` section a missing group key means
    /// "inherit". Without one (every board written before global configs)
    /// a group inherits only when the file leaves it out entirely, so an
    /// upgraded board keeps the values it already had.
    pub fn from_unmerged(config: &BoardConfig) -> Self {
        let mut flags = Self::all(true);
        for group in InheritGroup::ALL {
            let inherit = config
                .inherit
                .get(group.key())
                .and_then(as_bool)
                .unwrap_or_else(|| {
                    if group == InheritGroup::Subagents {
                        !group.defined_in(config)
                            && config
                                .inherit
                                .get("fan_out")
                                .and_then(as_bool)
                                .unwrap_or(true)
                    } else {
                        !config.inherit.is_empty() || !group.defined_in(config)
                    }
                });
            flags.set(group, inherit);
        }
        flags
    }

    pub fn to_mapping(&self) -> Mapping {
        InheritGroup::ALL
            .iter()
            .map(|group| {
                (
                    Value::String(group.key().to_owned()),
                    Value::Bool(self.get(*group)),
                )
            })
            .collect()
    }
}

/// Copy `key` from `src` into `dst`, or drop it from `dst` when `src` lacks
/// it so the defaults merge refills the built-in value.
fn copy_key(dst: &mut Mapping, src: &Mapping, key: &str) {
    match src.get(key) {
        Some(value) => {
            dst.insert(Value::String(key.to_owned()), value.clone());
        }
        None => {
            dst.remove(key);
        }
    }
}

fn child_limit(orch: &Mapping) -> Option<&Value> {
    ["subagents", "spawn"].into_iter().find_map(|section| {
        orch.get(section)?
            .get("max_children")
            .filter(|v| !v.is_null())
    })
}

fn set_child_limit(orch: &mut Mapping, limit: Value) {
    let section = orch.entry(Value::from("subagents")).or_insert(Value::Null);
    if section.is_null() || section.is_mapping() {
        section["max_children"] = limit;
    }
}

/// Replace every key `group` owns in `dst` with the one in `src`. Keys `src`
/// does not define are removed from `dst`; run the result through
/// validation (which merges defaults) before reading it.
pub fn copy_group(dst: &mut BoardConfig, src: &BoardConfig, group: InheritGroup) {
    match group {
        InheritGroup::Agent => {
            let project_role = dst.auto_launch.get("role").cloned();
            let project_subagent_model = dst.auto_launch.get("subagent_model").cloned();
            dst.auto_launch = src.auto_launch.clone();
            if let Some(value) = project_role {
                dst.auto_launch.insert("role".into(), value);
            }
            if let Some(value) = project_subagent_model {
                dst.auto_launch.insert("subagent_model".into(), value);
            }
            dst.agents = src.agents.clone();
        }
        InheritGroup::Limits => {
            let limit = child_limit(&src.orchestration)
                .cloned()
                .unwrap_or_else(|| Value::from(SpawnSettings::default().max_children));
            set_child_limit(&mut dst.orchestration, limit);
            for key in LIMIT_KEYS {
                copy_key(&mut dst.orchestration, &src.orchestration, key);
            }
        }
        InheritGroup::Common => {
            copy_key(&mut dst.orchestration, &src.orchestration, "auto_restart");
            copy_key(&mut dst.tui, &src.tui, "hide_kanban_messages");
        }
        InheritGroup::TaskSort => copy_key(&mut dst.tui, &src.tui, "task_sort"),
        InheritGroup::DetailTab => copy_key(&mut dst.tui, &src.tui, "detail_tab"),
        InheritGroup::Placement => dst.runner = src.runner.clone(),
        InheritGroup::Designer
        | InheritGroup::Reviewer
        | InheritGroup::Executor
        | InheritGroup::FanOut => {
            if let Some(section) = group.orchestration_section() {
                copy_key(&mut dst.orchestration, &src.orchestration, section);
            }
        }
        InheritGroup::Subagents => {
            let limit = child_limit(&src.orchestration)
                .cloned()
                .unwrap_or_else(|| Value::from(SpawnSettings::default().max_children));
            copy_key(&mut dst.orchestration, &src.orchestration, "subagents");
            set_child_limit(&mut dst.orchestration, limit);
        }
    }
}

/// The effective config: `raw` (a validated project config) with every
/// inherited group replaced by the global one. A global group that does not
/// validate degrades to the built-in defaults with a warning instead of an
/// error — the global file is shared by every board, so a hard error there
/// would make all of them unloadable at once.
pub fn resolve_inherited(
    raw: &BoardConfig,
    flags: &InheritFlags,
    global: &GlobalConfig,
    warnings: &mut Vec<String>,
) -> BoardConfig {
    let source = global.board_sections();
    let explicit_subagent_inherit = raw.inherit.contains_key("subagents");
    let mut effective = raw.clone();
    let mut problems = Vec::new();
    for group in InheritGroup::ALL {
        if !flags.get(group) {
            continue;
        }
        let copy_inherited = |target: &mut BoardConfig, source: &BoardConfig| {
            let preserve_child_limit = if explicit_subagent_inherit {
                group == InheritGroup::Limits
            } else {
                group == InheritGroup::Subagents
            };
            let limit = preserve_child_limit
                .then(|| child_limit(&target.orchestration).cloned())
                .flatten();
            copy_group(target, source, group);
            if let Some(limit) = limit {
                set_child_limit(&mut target.orchestration, limit);
            }
        };
        let mut candidate = effective.clone();
        copy_inherited(&mut candidate, &source);
        let err = match Config::validate(&mut candidate, &mut Vec::new()) {
            Ok(()) => {
                effective = candidate;
                continue;
            }
            Err(err) => err,
        };
        let mut fallback = effective.clone();
        copy_inherited(&mut fallback, &BoardConfig::default());
        if Config::validate(&mut fallback, &mut Vec::new()).is_ok() {
            problems.push(format!(
                "global {} settings are invalid ({err}); using built-in defaults",
                group.key()
            ));
            effective = fallback;
        } else {
            problems.push(format!(
                "global {} settings are invalid ({err}); keeping this project's values",
                group.key()
            ));
        }
    }
    // Inherited groups were validated above, so this only collects the
    // non-fatal warnings of the combined result.
    let _ = Config::validate(&mut effective, warnings);
    warnings.extend(problems);
    effective
}

/// Typed view of one role bot's launch settings (`orchestration.designer` /
/// `orchestration.reviewer`). `None` fields mean "inherit the backend's
/// configured default at launch time".
#[derive(Debug, Clone)]
pub struct BotSettings {
    pub enabled: bool,
    pub backend: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub agent: Option<String>,
}

/// Model value of a role bot that means "the model the task itself runs":
/// the bot then launches on the task's own backend and model.
pub const SAME_MODEL: &str = "same";

/// How much the promptmaxer spells out (`orchestration.designer.promptmax.style`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptmaxStyle {
    /// Every detail chewed over, so even the weakest model cannot go wrong.
    Mega,
    /// The key facts an ordinary model would go looking for first.
    Expanded,
}

impl PromptmaxStyle {
    pub const ALL: [PromptmaxStyle; 2] = [PromptmaxStyle::Expanded, PromptmaxStyle::Mega];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mega => "mega",
            Self::Expanded => "expanded",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "mega" => Some(Self::Mega),
            "expanded" => Some(Self::Expanded),
            _ => None,
        }
    }
}

/// Typed view of `orchestration.designer.promptmax`: the optional pre-launch
/// pass that turns the task into a detailed English brief for the executor.
/// `bot.model == "same"` ([`SAME_MODEL`]) runs it on the task's own model.
#[derive(Debug, Clone)]
pub struct PromptmaxSettings {
    pub bot: BotSettings,
    pub style: PromptmaxStyle,
}

/// What happens to a task after the reviewer bot requests changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnChangesRequested {
    InProgress,
    Todo,
}

/// Typed snapshot of the whole `orchestration:` section. Business logic reads
/// this — never the raw `Mapping`, and no threshold is hardcoded elsewhere.
#[derive(Debug, Clone)]
pub struct OrchestrationSettings {
    /// Deprecated (`orchestration.spawn`); still read for the helper policy
    /// and model, and as the fallback for `subagents.max_children`.
    pub spawn: SpawnSettings,
    pub subagents: SubagentSettings,
    pub queue_enabled: bool,
    /// Total concurrently running agents. `0` means unlimited.
    pub max_running_total: i64,
    /// Per-backend caps keyed by backend name. `0` means unlimited.
    pub max_running_per_backend: HashMap<String, i64>,
    /// Per `<backend>/<model>` pair caps (see [`Self::backend_model_key`]).
    /// `0` means unlimited.
    pub max_running_per_backend_model: HashMap<String, i64>,
    /// Per-role caps keyed by `designer` / `reviewer` / `executor`.
    /// `0` means unlimited.
    pub max_running_per_role: HashMap<String, i64>,
    pub auto_restart_enabled: bool,
    /// Crash-restart backoff schedule in minutes; entry `n` is the delay
    /// before attempt `n + 1`. Exhausting it leaves the task crashed.
    pub auto_restart_delays_minutes: Vec<i64>,
    pub designer: BotSettings,
    pub promptmax: PromptmaxSettings,
    pub reviewer: ReviewerSettings,
    pub orchestrator: OrchestratorSettings,
    /// Named model rosters the orchestrator assigns to the nodes it plans
    /// (`orchestration.roles`). Ordered map so the roster list handed to the
    /// orchestrator prompt is stable between runs.
    pub roles: BTreeMap<String, Vec<RoleCandidate>>,
    /// Board-level executor pools (`orchestration.executors`). Empty pools
    /// mean today's behaviour: the task's own assignment runs.
    pub executors: ExecutorPools,
    pub isolation: IsolationSettings,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpawnPolicy {
    #[default]
    Allowed,
    Forbidden,
    Forced,
}
impl SpawnPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allowed => "allowed",
            Self::Forbidden => "forbidden",
            Self::Forced => "forced",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "allowed" => Some(Self::Allowed),
            "forbidden" => Some(Self::Forbidden),
            "forced" => Some(Self::Forced),
            _ => None,
        }
    }
}
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpawnHelperModel {
    #[default]
    Same,
    ExecutorMiddle,
    ExecutorCheap,
}
impl SpawnHelperModel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Same => "same",
            Self::ExecutorMiddle => "executor_middle",
            Self::ExecutorCheap => "executor_cheap",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "same" => Some(Self::Same),
            "executor_middle" => Some(Self::ExecutorMiddle),
            "executor_cheap" => Some(Self::ExecutorCheap),
            _ => None,
        }
    }
}
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SpawnSettings {
    pub policy: SpawnPolicy,
    pub helper_model: SpawnHelperModel,
    pub max_depth: u32,
    pub max_children: usize,
    pub wait_poll_secs: u64,
    pub wait_timeout_secs: u64,
    pub wait_eta_secs: i64,
}
impl Default for SpawnSettings {
    fn default() -> Self {
        Self {
            policy: SpawnPolicy::Allowed,
            helper_model: SpawnHelperModel::Same,
            max_depth: 2,
            max_children: 4,
            wait_poll_secs: 5,
            wait_timeout_secs: 600,
            wait_eta_secs: 900,
        }
    }
}
/// `orchestration.subagents` (TASK-594): caps of the child runs a parent
/// executor starts with `kanban sub spawn`. Subagents never pass through the
/// board queue, so these are their only caps. Absent keys fall back to the
/// defaults; `max_children` falls back to the deprecated
/// `spawn.max_children`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SubagentSettings {
    /// Default child-run policy; absent keeps the legacy `spawn.policy` value.
    pub policy: Option<SpawnPolicy>,
    /// Default child-run helper model; absent keeps the legacy `spawn.helper_model` value.
    pub helper_model: Option<SpawnHelperModel>,
    /// Maximum live subagents a parent may have before spawn is refused.
    pub max_parallel_per_parent: usize,
    /// Subagents running at once on the whole board (machine guard).
    pub max_running_total: usize,
    /// Subagents one parent may create in total.
    pub max_children: Option<usize>,
    /// Nesting bound: a task at this subagent depth may not spawn. `1`
    /// means a subagent cannot create subagents.
    pub max_depth: u32,
    /// Seconds a running subagent may go without transcript/log progress
    /// before the watchdog marks it failed and wakes its parent.
    pub stall_timeout: i64,
    /// Characters of `sub spawn --context` excerpts kept in a subagent's
    /// prompt ("Context from parent"); the rest is cut.
    pub context_budget_chars: usize,
}
impl Default for SubagentSettings {
    fn default() -> Self {
        Self {
            policy: None,
            helper_model: None,
            max_parallel_per_parent: 3,
            max_running_total: 6,
            max_children: None,
            max_depth: 1,
            stall_timeout: 7200,
            context_budget_chars: 4000,
        }
    }
}
#[derive(Debug, Clone, serde::Serialize)]
pub struct EffectiveSpawn {
    pub requires_helper: bool,
    pub policy: SpawnPolicy,
    pub source: &'static str,
    pub helper_model: SpawnHelperModel,
    pub helper_source: &'static str,
    pub depth: u32,
    pub max_depth: u32,
    pub max_children: usize,
}
/// `orchestration.orchestrator`: bounds on a planning pass. There is no
/// `enabled` key — the orchestrator is a per-task opt-in
/// ([`Task::use_orchestrator`]) and runs on the task's own backend/model, so
/// nothing here selects a bot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrchestratorSettings {
    /// Most nodes one plan may create. A refused plan costs one message; an
    /// accepted 200-node plan costs 200 sessions.
    pub max_subtasks: i64,
    /// Character budget for the whole *Upstream results* section a dependent
    /// task is prompted with, split across its dependencies.
    pub upstream_budget_chars: i64,
    /// What a planned node with no `role:` runs on. Without this every node
    /// inherited the planner's own (usually expensive) assignment, which also
    /// made the node look explicitly assigned and locked the executor pools
    /// out of it.
    pub default_role: DefaultRole,
}

/// `orchestration.orchestrator.default_role`: the profile a plan node with no
/// `role:` is assigned. `Cheap`/`Middle` name the executor pool of that name
/// (falling back to a same-named `orchestration.roles` roster), `Inherit`
/// keeps the legacy behaviour of copying the planner's own assignment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefaultRole {
    Cheap,
    Middle,
    Inherit,
}

impl DefaultRole {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "cheap" => Some(Self::Cheap),
            "middle" => Some(Self::Middle),
            "inherit" => Some(Self::Inherit),
            _ => None,
        }
    }

    /// The role profile name to assign, or `None` for "inherit the planner".
    pub fn profile(self) -> Option<&'static str> {
        match self {
            Self::Cheap => Some("cheap"),
            Self::Middle => Some("middle"),
            Self::Inherit => None,
        }
    }
}

/// `orchestration.executors.thresholds`: the *remaining*-percent floors a
/// provider must clear before a pool candidate counts as usable. Inclusive
/// (exactly the floor passes).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PoolThresholds {
    pub week_percent: f64,
    pub five_hour_percent: f64,
}

impl Default for PoolThresholds {
    fn default() -> Self {
        Self {
            week_percent: 5.0,
            five_hour_percent: 15.0,
        }
    }
}

/// `orchestration.executors`: the board-level executor pools. `cheap` is the
/// default role for orchestrator plan nodes (never for hand-made tasks), `middle` the
/// opt-in "smart" pool (reviews, designers, or `role_profile: middle`). Both
/// are ordered — the first candidate with provider headroom runs — and hold
/// at most three entries. Empty pools mean today's behaviour.
#[derive(Debug, Clone, PartialEq)]
pub struct ExecutorPools {
    pub middle: Vec<RoleCandidate>,
    pub cheap: Vec<RoleCandidate>,
    pub thresholds: PoolThresholds,
    /// Added to the earliest provider reset when every candidate is blocked.
    pub ask_grace_secs: i64,
}

impl Default for ExecutorPools {
    fn default() -> Self {
        Self {
            middle: Vec::new(),
            cheap: Vec::new(),
            thresholds: PoolThresholds::default(),
            ask_grace_secs: 60,
        }
    }
}

impl ExecutorPools {
    /// Parsed from the loaded (defaults-merged) `orchestration.executors`
    /// mapping. Same entry spellings as `orchestration.roles`.
    pub(crate) fn from_mapping(mapping: &Mapping) -> Self {
        let pool_at = |key: &str| -> Vec<RoleCandidate> {
            mapping
                .get(Value::String(key.to_owned()))
                .and_then(Value::as_sequence)
                .map(|items| items.iter().filter_map(parse_role_candidate).collect())
                .unwrap_or_default()
        };
        let thresholds = mapping
            .get(Value::String("thresholds".to_owned()))
            .and_then(Value::as_mapping);
        let percent_at = |key: &str| -> Option<f64> {
            thresholds
                .and_then(|t| t.get(Value::String(key.to_owned())))
                .and_then(|value| match value {
                    Value::Number(number) => number.as_f64(),
                    Value::String(text) => text.trim().parse::<f64>().ok(),
                    _ => None,
                })
        };
        let ask_grace_secs = mapping
            .get(Value::String("ask_grace_secs".to_owned()))
            .and_then(as_int)
            .unwrap_or(60);
        Self {
            middle: pool_at("middle"),
            cheap: pool_at("cheap"),
            thresholds: PoolThresholds {
                week_percent: percent_at("week_percent").unwrap_or(5.0),
                five_hour_percent: percent_at("five_hour_percent").unwrap_or(15.0),
            },
            ask_grace_secs,
        }
    }
}

/// One entry in an `orchestration.roles` roster: a launch the orchestrator may
/// assign to a node. Candidates are tried in order — the next one takes over
/// when the current one fails on a provider limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleCandidate {
    pub backend: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub agent: Option<String>,
}

impl RoleCandidate {
    /// `claude/sonnet`-style label for prompts, logs and the detail view.
    pub fn label(&self) -> String {
        match (self.backend.as_deref(), self.model.as_deref()) {
            (Some(backend), Some(model)) => format!("{backend}/{model}"),
            (Some(backend), None) => backend.to_string(),
            (None, Some(model)) => model.to_string(),
            (None, None) => "default".to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ReviewerSettings {
    pub enabled: bool,
    pub backend: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub agent: Option<String>,
    pub on_changes_requested: OnChangesRequested,
    /// Consecutive bot-review bounces before falling through to human Review.
    /// `0` means unlimited.
    pub max_rounds: i64,
}

/// `orchestration.isolation.mode`: when a task's agent runs in an isolated
/// git worktree. `auto` isolates when the work path is a git repo new enough
/// for `merge-tree` (>= 2.38) and the project is registered, else falls back
/// to the shared-directory behavior; `required` refuses to launch when
/// isolation is unavailable; `off` is always the shared directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IsolationMode {
    Auto,
    Off,
    Required,
}

/// `orchestration.isolation.seed`: what a task branch starts from — a
/// snapshot of the dirty work path (`live`) or committed `HEAD` (`head`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IsolationSeed {
    Live,
    Head,
}

/// `orchestration.isolation.land`: how a finished task branch reaches the
/// user's working tree — materialized automatically (`worktree`) or left to
/// the human (`manual`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IsolationLand {
    Worktree,
    Manual,
}

/// `orchestration.isolation.on_conflict`: what happens when the merge back
/// conflicts — hand to human Review (`review`) or merge into the task's own
/// worktree for the resolver flow (`resolver`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IsolationOnConflict {
    Review,
    Resolver,
}

/// `orchestration.isolation.cleanup`: remove the worktree and branch when the
/// branch has landed (`on_land`) or keep them (`keep`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IsolationCleanup {
    OnLand,
    Keep,
}

macro_rules! isolation_choice {
    ($name:ident { $($variant:ident => $value:literal),+ $(,)? }) => {
        impl $name {
            pub fn parse(text: &str) -> Option<Self> {
                match text {
                    $($value => Some($name::$variant),)+
                    _ => None,
                }
            }

            pub fn as_str(&self) -> &'static str {
                match self {
                    $($name::$variant => $value),+
                }
            }
        }
    };
}

isolation_choice!(IsolationMode {
    Auto => "auto",
    Off => "off",
    Required => "required",
});

isolation_choice!(IsolationSeed {
    Live => "live",
    Head => "head",
});

isolation_choice!(IsolationLand {
    Worktree => "worktree",
    Manual => "manual",
});

isolation_choice!(IsolationOnConflict {
    Review => "review",
    Resolver => "resolver",
});

isolation_choice!(IsolationCleanup {
    OnLand => "on_land",
    Keep => "keep",
});

/// Typed view of `orchestration.isolation`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IsolationSettings {
    pub mode: IsolationMode,
    pub branch_prefix: String,
    pub integration_ref: String,
    pub seed: IsolationSeed,
    pub land: IsolationLand,
    pub on_conflict: IsolationOnConflict,
    pub cleanup: IsolationCleanup,
    /// Template for agent commits inside the task worktree; `{task_id}` and
    /// `{title}` are substituted at launch time.
    pub commit_message: String,
}

impl OrchestrationSettings {
    pub fn designer_enabled_for(&self, task: &Task) -> bool {
        self.designer.enabled || task.use_designer
    }

    pub fn promptmax_enabled_for(&self, task: &Task) -> bool {
        self.promptmax.bot.enabled || task.use_promptmax
    }

    pub fn reviewer_enabled_for(&self, task: &Task) -> bool {
        self.reviewer.enabled || task.use_reviewer
    }
}

impl OrchestrationSettings {
    /// The candidate a node with this role profile and roster position runs
    /// on. An index past the end of the roster clamps to the last entry, so a
    /// task whose failover ran out keeps a usable assignment instead of
    /// silently losing its profile.
    pub fn role_candidate(&self, profile: &str, index: u32) -> Option<&RoleCandidate> {
        let roster = self.roster(profile)?;
        Some(&roster[(index as usize).min(roster.len() - 1)])
    }

    /// Whether a further candidate exists after `index` — i.e. whether a
    /// limit failure can fail over instead of waiting for the quota window.
    pub fn has_next_role_candidate(&self, profile: &str, index: u32) -> bool {
        self.roster(profile)
            .is_some_and(|roster| (index as usize + 1) < roster.len())
    }

    /// The candidate list behind a profile name. `orchestration.roles` wins —
    /// an explicitly configured roster is never shadowed — and the `middle` /
    /// `cheap` executor pools are addressable as profiles of the same name so
    /// the orchestrator can plan onto the board's pools instead of only onto
    /// hand-written rosters.
    pub fn roster(&self, profile: &str) -> Option<&[RoleCandidate]> {
        if let Some(roster) = self.roles.get(profile).filter(|r| !r.is_empty()) {
            return Some(roster);
        }
        let pool = match profile {
            "middle" => &self.executors.middle,
            "cheap" => &self.executors.cheap,
            _ => return None,
        };
        (!pool.is_empty()).then_some(pool.as_slice())
    }

    /// Every profile name a plan node may name: the configured rosters plus
    /// whichever executor pools are non-empty.
    pub fn known_role_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.roles.keys().cloned().collect();
        for pool in ["middle", "cheap"] {
            if self.roster(pool).is_some() && !names.iter().any(|known| known == pool) {
                names.push(pool.to_owned());
            }
        }
        names
    }
}

/// Parse one roster/pool entry: a mapping (`{backend: claude, model:
/// sonnet}`) or the `<backend>/<model>` shorthand string; a bare string with
/// no slash is a backend on its own defaults.
pub(crate) fn parse_role_candidate(item: &Value) -> Option<RoleCandidate> {
    let field = |m: &Mapping, key: &str| -> Option<String> {
        m.get(Value::String(key.to_owned()))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    match item {
        Value::Mapping(m) => Some(RoleCandidate {
            backend: field(m, "backend"),
            model: field(m, "model"),
            effort: field(m, "effort"),
            agent: field(m, "agent"),
        }),
        Value::String(spec) => {
            let spec = spec.trim();
            if spec.is_empty() {
                return None;
            }
            let (backend, model) = match spec.split_once('/') {
                Some((backend, model)) => (backend, Some(model.to_owned())),
                None => (spec, None),
            };
            Some(RoleCandidate {
                backend: Some(backend.to_owned()),
                model,
                effort: None,
                agent: None,
            })
        }
        _ => None,
    }
}

/// Parse `orchestration.roles` into ordered rosters. Two spellings per entry:
/// a mapping or the `<backend>/<model>` shorthand. Malformed entries are
/// dropped here and rejected with a message by
/// [`Config::validate_orchestration`].
fn parse_role_rosters(mapping: &Mapping) -> BTreeMap<String, Vec<RoleCandidate>> {
    let mut rosters = BTreeMap::new();
    for (name, value) in mapping {
        let Some(name) = name.as_str().map(str::to_owned) else {
            continue;
        };
        // Both `roles.x: [..]` and `roles.x.models: [..]` are accepted; the
        // second leaves room for future per-profile keys.
        let items = match value {
            Value::Sequence(items) => Some(items),
            Value::Mapping(m) => m.get("models").and_then(Value::as_sequence),
            _ => None,
        };
        let Some(items) = items else {
            continue;
        };
        let candidates: Vec<RoleCandidate> =
            items.iter().filter_map(parse_role_candidate).collect();
        if !candidates.is_empty() {
            rosters.insert(name, candidates);
        }
    }
    rosters
}

impl ReviewerSettings {
    /// Launch settings for the reviewer bot (backend/model/effort/agent).
    pub fn bot(&self) -> BotSettings {
        BotSettings {
            enabled: self.enabled,
            backend: self.backend.clone(),
            model: self.model.clone(),
            effort: self.effort.clone(),
            agent: self.agent.clone(),
        }
    }
}

/// How often an automatic snapshot also archives agent artifacts
/// (`backup.artifacts`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BackupArtifacts {
    Off,
    #[default]
    Weekly,
    Always,
}

impl BackupArtifacts {
    pub fn parse(value: &str) -> Self {
        match value.trim() {
            "off" => Self::Off,
            "always" => Self::Always,
            _ => Self::Weekly,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Weekly => "weekly",
            Self::Always => "always",
        }
    }
}

/// Defaults for `backup:` in `<store>/config.yaml`. Business logic reads the
/// loaded [`BackupPolicy`]; these constants are the fallback for a missing
/// or unusable key.
pub const BACKUP_INTERVAL_HOURS: u64 = 24;
pub const BACKUP_KEEP_DAILY: usize = 7;
pub const BACKUP_KEEP_WEEKLY: usize = 4;
pub const BACKUP_KEEP_MONTHLY: usize = 6;
pub const BACKUP_KEEP_MANUAL: usize = 10;
pub const BACKUP_MAX_TOTAL_MB: u64 = 2048;
pub const BACKUP_PRE_RESTORE_DAYS: i64 = 7;
pub const BACKUP_ARTIFACT_WEEKLY_DAYS: i64 = 7;
/// Default for `trash.retention_days` in `<store>/config.yaml`: how long a
/// removed project stays restorable from the trash.
pub const TRASH_RETENTION_DAYS: i64 = 7;

/// Machine-local backup policy. `dir: None` means [`default_backup_dir`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupPolicy {
    pub auto: bool,
    pub interval_hours: u64,
    pub dir: Option<PathBuf>,
    pub keep_daily: usize,
    pub keep_weekly: usize,
    pub keep_monthly: usize,
    pub keep_manual: usize,
    pub max_total_mb: u64,
    pub artifacts: BackupArtifacts,
}

impl Default for BackupPolicy {
    fn default() -> Self {
        Self {
            auto: true,
            interval_hours: BACKUP_INTERVAL_HOURS,
            dir: None,
            keep_daily: BACKUP_KEEP_DAILY,
            keep_weekly: BACKUP_KEEP_WEEKLY,
            keep_monthly: BACKUP_KEEP_MONTHLY,
            keep_manual: BACKUP_KEEP_MANUAL,
            max_total_mb: BACKUP_MAX_TOTAL_MB,
            artifacts: BackupArtifacts::Weekly,
        }
    }
}

impl BackupPolicy {
    /// Missing keys stay at the defaults. A non-positive interval or size
    /// limit, or a relative `dir`, is ignored so a hand-edited file cannot
    /// disable the cadence or point the snapshot at the working directory.
    pub fn from_mapping(map: &Mapping) -> Self {
        let mut policy = Self::default();
        let get = |key: &str| map.get(Value::String(key.to_string()));
        if let Some(value) = get("auto").and_then(as_bool) {
            policy.auto = value;
        }
        if let Some(value) = get("interval_hours").and_then(positive_u64) {
            policy.interval_hours = value;
        }
        if let Some(value) = get("dir").and_then(Value::as_str) {
            let path = PathBuf::from(value.trim());
            if path.is_absolute() {
                policy.dir = Some(path);
            }
        }
        if let Some(value) = get("keep_daily").and_then(non_negative_usize) {
            policy.keep_daily = value;
        }
        if let Some(value) = get("keep_weekly").and_then(non_negative_usize) {
            policy.keep_weekly = value;
        }
        if let Some(value) = get("keep_monthly").and_then(non_negative_usize) {
            policy.keep_monthly = value;
        }
        if let Some(value) = get("keep_manual").and_then(non_negative_usize) {
            policy.keep_manual = value;
        }
        if let Some(value) = get("max_total_mb").and_then(positive_u64) {
            policy.max_total_mb = value;
        }
        if let Some(value) = get("artifacts").and_then(Value::as_str) {
            policy.artifacts = BackupArtifacts::parse(value);
        }
        policy
    }

    pub fn max_total_bytes(&self) -> u64 {
        self.max_total_mb.saturating_mul(1024 * 1024)
    }
}

/// `$XDG_STATE_HOME/kanban4ai/backups`, else `~/.local/state/kanban4ai/backups`.
/// Intentionally not under `KANBAN_HOME`: removing a scratch store must not
/// remove its snapshots, and tests pass `--dir` or set `XDG_STATE_HOME`.
pub fn default_backup_dir() -> PathBuf {
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute());
    let base = state.unwrap_or_else(|| {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .map(|home| home.join(".local/state"))
            .unwrap_or_else(|| PathBuf::from("/tmp"))
    });
    base.join("kanban4ai").join("backups")
}

fn positive_u64(value: &Value) -> Option<u64> {
    let parsed = match value {
        Value::Number(n) => n
            .as_u64()
            .or_else(|| n.as_i64().and_then(|i| u64::try_from(i).ok())),
        Value::String(s) => s.trim().parse::<u64>().ok(),
        _ => None,
    };
    parsed.filter(|n| *n > 0)
}

fn non_negative_usize(value: &Value) -> Option<usize> {
    let parsed = match value {
        Value::Number(n) => n
            .as_u64()
            .or_else(|| n.as_i64().and_then(|i| u64::try_from(i).ok())),
        Value::String(s) => s.trim().parse::<u64>().ok(),
        _ => None,
    }?;
    usize::try_from(parsed).ok()
}

pub(crate) fn as_bool(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(b) => Some(*b),
        Value::String(s) => match s.to_lowercase().as_str() {
            "true" | "yes" | "1" => Some(true),
            "false" | "no" | "0" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn as_int(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        Value::Bool(b) => Some(*b as i64),
        _ => None,
    }
}

/// Insert every key from `defaults` that `target` is missing.
fn merge_missing(target: &mut Mapping, defaults: &Mapping) {
    for (key, value) in defaults {
        if !target.contains_key(key) {
            target.insert(key.clone(), value.clone());
        }
    }
}

/// Like [`merge_missing`], but recurses into nested mappings so a
/// partially-specified section gets its sibling defaults filled in. Used only
/// for `orchestration`; every other section keeps the exact shallow semantics
/// it has always had.
fn merge_missing_deep(target: &mut Mapping, defaults: &Mapping) {
    for (key, value) in defaults {
        match target.get_mut(key) {
            Some(Value::Mapping(existing)) => {
                if let Value::Mapping(default_value) = value {
                    merge_missing_deep(existing, default_value);
                }
            }
            Some(_) => {}
            None => {
                target.insert(key.clone(), value.clone());
            }
        }
    }
}

/// Add new built-in choices to an existing catalog while preserving its order
/// and any user-defined entries.
fn merge_missing_sequence_values(target: &mut Mapping, defaults: &Mapping, key: &str) {
    let yaml_key = Value::String(key.to_owned());
    let Some(default_values) = defaults.get(&yaml_key).and_then(Value::as_sequence) else {
        return;
    };
    let Some(values) = target.get_mut(&yaml_key).and_then(Value::as_sequence_mut) else {
        return;
    };
    for value in default_values {
        if !values.contains(value) {
            values.push(value.clone());
        }
    }
}

fn sub_mapping_mut<'a>(section: &'a mut Mapping, key: &str) -> Option<&'a mut Mapping> {
    match section.get_mut(Value::String(key.to_owned())) {
        Some(Value::Mapping(m)) => Some(m),
        _ => None,
    }
}

/// Coerce a boolean config key in place (string spellings accepted, like the
/// `rules:` section). Present-but-uncoercible is a config error.
fn coerce_bool_field(map: &mut Mapping, key: &str, path: &str) -> Result<()> {
    let yaml_key = Value::String(key.to_owned());
    let Some(value) = map.get(&yaml_key) else {
        return Ok(());
    };
    if matches!(value, Value::Bool(_) | Value::Null) {
        return Ok(());
    }
    match as_bool(value) {
        Some(coerced) => {
            map.insert(yaml_key, Value::Bool(coerced));
            Ok(())
        }
        None => Err(KanbanError::Invalid(format!(
            "Invalid boolean value for {path}.{key}: {value:?}"
        ))),
    }
}

/// Coerce a scalar non-negative int cap in place. `0` means unlimited;
/// negative or unparseable values are a config error.
fn coerce_int_cap(map: &mut Mapping, key: &str) -> Result<()> {
    let yaml_key = Value::String(key.to_owned());
    let Some(value) = map.get(&yaml_key) else {
        return Ok(());
    };
    if matches!(value, Value::Null) {
        return Ok(());
    }
    let parsed = as_int(value).ok_or_else(|| {
        KanbanError::Invalid(format!(
            "Invalid integer value for orchestration.{key}: {value:?}"
        ))
    })?;
    if parsed < 0 {
        return Err(KanbanError::Invalid(format!(
            "orchestration.{key} must not be negative (0 means unlimited): {parsed}"
        )));
    }
    map.insert(yaml_key, Value::Number(parsed.into()));
    Ok(())
}

/// Validate one cap mapping (`max_running_per_backend`, `..._per_backend_model`,
/// `..._per_role`): every value is a coerced non-negative int; for
/// `max_running_per_backend_model` every key must be `<known-backend>/<model>`
/// — split on the FIRST slash only, because model ids themselves contain
/// slashes (`opencode/openai/gpt-5.5`). A bare model id would silently never
/// match any census key, so it is rejected outright. `..._per_role` keys are a
/// closed set (`executor` / `orchestrator` / `promptmaxer` / `designer` / `reviewer`) and are checked for the
/// same reason: a typo would cap nothing and look like it worked.
///
/// `max_running_per_backend` keys are checked too, but only as a *warning*:
/// backends are user-extensible, so a cap left behind for an agent that was
/// since dropped from `agents:` would otherwise make the whole board
/// unloadable — and `load` runs on every command, so there would be no way
/// back in to fix it. The cap still does nothing; the user is told so.
fn validate_cap_map(
    section: &mut Mapping,
    key: &str,
    known_backends: &[String],
    warnings: &mut Vec<String>,
) -> Result<()> {
    let yaml_key = Value::String(key.to_owned());
    let check_keys = key == "max_running_per_backend_model";
    let check_roles = key == "max_running_per_role";
    let warn_backends = key == "max_running_per_backend";
    match section.get_mut(&yaml_key) {
        None | Some(Value::Null) => Ok(()),
        Some(Value::Mapping(caps)) => {
            let snapshot: Vec<(Value, Value)> =
                caps.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            for (cap_key, value) in snapshot {
                let Some(key_str) = cap_key.as_str() else {
                    return Err(KanbanError::Invalid(format!(
                        "orchestration '{key}' keys must be strings: {cap_key:?}"
                    )));
                };
                if check_keys {
                    let Some((backend, model)) =
                        OrchestrationSettings::parse_backend_model_key(key_str)
                    else {
                        return Err(KanbanError::Invalid(format!(
                            "orchestration '{key}' entry '{key_str}' must be '<backend>/<model>' (a bare model id would silently never match)"
                        )));
                    };
                    if model.is_empty() {
                        return Err(KanbanError::Invalid(format!(
                            "orchestration '{key}' entry '{key_str}' has an empty model id"
                        )));
                    }
                    if !known_backends.iter().any(|b| b == backend) {
                        return Err(KanbanError::Invalid(format!(
                            "orchestration '{key}' entry '{key_str}' names unknown backend '{backend}' (known: {})",
                            known_backends.join(", ")
                        )));
                    }
                }
                if warn_backends && !known_backends.iter().any(|b| b == key_str) {
                    warnings.push(format!(
                        "orchestration '{key}' entry '{key_str}' names unknown backend '{key_str}' and caps nothing (known: {})",
                        known_backends.join(", ")
                    ));
                }
                if check_roles && key_str.parse::<Role>().is_err() {
                    return Err(KanbanError::Invalid(format!(
                        "orchestration '{key}' entry '{key_str}' is not a role (known: executor, orchestrator, promptmaxer, designer, reviewer)"
                    )));
                }
                let parsed = as_int(&value).ok_or_else(|| {
                    KanbanError::Invalid(format!(
                        "Invalid integer value for orchestration '{key}' entry '{key_str}': {value:?}"
                    ))
                })?;
                if parsed < 0 {
                    return Err(KanbanError::Invalid(format!(
                        "orchestration '{key}' entry '{key_str}' must not be negative (0 means unlimited): {parsed}"
                    )));
                }
                caps.insert(cap_key, Value::Number(parsed.into()));
            }
            Ok(())
        }
        Some(other) => Err(KanbanError::Invalid(format!(
            "orchestration '{key}' must be a mapping, got: {other:?}"
        ))),
    }
}

/// `auto_restart.delays_minutes`: a sequence of positive ints (minutes before
/// each crash-restart attempt). Zero/negative or unparseable entries are a
/// config error.
/// One closed-set `orchestration.isolation` key: the value must parse into
/// the typed choice or be absent/null. An unknown spelling (a typo, or a
/// value for a mode later tasks do not implement) is rejected rather than
/// silently falling back to the default.
fn validate_isolation_choice<T>(
    iso: &Mapping,
    key: &str,
    allowed: &str,
    parse: impl Fn(&str) -> Option<T>,
) -> Result<()> {
    let Some(value) = iso.get(Value::String(key.to_owned())) else {
        return Ok(());
    };
    if matches!(value, Value::Null) {
        return Ok(());
    }
    if value.as_str().and_then(parse).is_some() {
        return Ok(());
    }
    Err(KanbanError::Invalid(format!(
        "orchestration.isolation.{key} must be one of {allowed}, got: {value:?}"
    )))
}

/// One free-form `orchestration.isolation` string key (`branch_prefix`,
/// `integration_ref`, `commit_message`): must be a string when present. A
/// non-string would otherwise be silently replaced by the default.
fn validate_isolation_string(iso: &Mapping, key: &str) -> Result<()> {
    let Some(value) = iso.get(Value::String(key.to_owned())) else {
        return Ok(());
    };
    if matches!(value, Value::Null | Value::String(_)) {
        return Ok(());
    }
    Err(KanbanError::Invalid(format!(
        "orchestration.isolation.{key} must be a string, got: {value:?}"
    )))
}

/// `orchestration.executors`: pools hold at most three entries each (the
/// user-specified "up to 3"), every entry must parse, and an unknown backend
/// is a warning (the entry stays and behaves exactly like an unknown
/// `roles` entry: the launch falls back to the task's own assignment).
/// Thresholds are percentages (0..=100); `ask_grace_secs` is non-negative.
fn validate_executor_pools(
    orch: &Mapping,
    known_backends: &[String],
    warnings: &mut Vec<String>,
) -> Result<()> {
    let yaml_key = Value::String("executors".to_owned());
    let Some(executors) = orch.get(&yaml_key).filter(|v| !matches!(v, Value::Null)) else {
        return Ok(());
    };
    let Some(executors) = executors.as_mapping() else {
        return Err(KanbanError::Invalid(format!(
            "orchestration.executors must be a mapping (middle, cheap, thresholds), got: {executors:?}"
        )));
    };
    for pool in ["middle", "cheap"] {
        let pool_key = Value::String(pool.to_owned());
        let Some(value) = executors
            .get(&pool_key)
            .filter(|v| !matches!(v, Value::Null))
        else {
            continue;
        };
        let Some(items) = value.as_sequence() else {
            return Err(KanbanError::Invalid(format!(
                "orchestration.executors.{pool} must be a list of '<backend>/<model>' strings or \
                 {{backend, model}} mappings, got: {value:?}"
            )));
        };
        if items.len() > 3 {
            return Err(KanbanError::Invalid(format!(
                "orchestration.executors.{pool} holds {} entries; a pool holds at most 3",
                items.len()
            )));
        }
        for item in items {
            let Some(candidate) = parse_role_candidate(item) else {
                return Err(KanbanError::Invalid(format!(
                    "orchestration.executors.{pool} entry {item:?} is not a '<backend>/<model>' \
                     string or a {{backend, model}} mapping"
                )));
            };
            if let Some(backend) = candidate.backend.as_deref()
                && !known_backends.iter().any(|known| known == backend)
            {
                warnings.push(format!(
                    "orchestration.executors.{pool} entry '{}' names unknown backend '{backend}' \
                     and falls back to the task's own settings (known: {})",
                    candidate.label(),
                    known_backends.join(", ")
                ));
            }
        }
    }
    if let Some(thresholds) = executors
        .get(Value::String("thresholds".to_owned()))
        .and_then(Value::as_mapping)
    {
        for key in ["week_percent", "five_hour_percent"] {
            let Some(value) = thresholds
                .get(Value::String(key.to_owned()))
                .filter(|v| !matches!(v, Value::Null))
                .cloned()
            else {
                continue;
            };
            let parsed = match &value {
                Value::Number(number) => number.as_f64(),
                Value::String(text) => text.trim().parse::<f64>().ok(),
                _ => None,
            }
            .ok_or_else(|| {
                KanbanError::Invalid(format!(
                    "Invalid percentage for orchestration.executors.thresholds.{key}: {value:?}"
                ))
            })?;
            if !(0.0..=100.0).contains(&parsed) {
                return Err(KanbanError::Invalid(format!(
                    "orchestration.executors.thresholds.{key} must be 0..=100, got {parsed}"
                )));
            }
        }
    }
    if let Some(value) = executors
        .get(Value::String("ask_grace_secs".to_owned()))
        .filter(|v| !matches!(v, Value::Null))
        .cloned()
    {
        let parsed = as_int(&value).ok_or_else(|| {
            KanbanError::Invalid(format!(
                "Invalid integer for orchestration.executors.ask_grace_secs: {value:?}"
            ))
        })?;
        if parsed < 0 {
            return Err(KanbanError::Invalid(format!(
                "orchestration.executors.ask_grace_secs must not be negative: {parsed}"
            )));
        }
    }
    Ok(())
}

/// `orchestration.roles`: every profile must be a non-empty roster whose
/// entries name a known backend. A roster the orchestrator would find empty is
/// an error (it would silently drop the assignment); an unknown backend is a
/// warning, matching `max_running_per_backend` — the board still runs, the
/// profile just falls back to the task's own settings.
fn validate_role_rosters(
    orch: &Mapping,
    known_backends: &[String],
    warnings: &mut Vec<String>,
) -> Result<()> {
    let yaml_key = Value::String("roles".to_owned());
    let Some(roles) = orch.get(&yaml_key).filter(|v| !matches!(v, Value::Null)) else {
        return Ok(());
    };
    let Some(roles) = roles.as_mapping() else {
        return Err(KanbanError::Invalid(format!(
            "orchestration.roles must be a mapping of profile name to model roster, got: {roles:?}"
        )));
    };
    let parsed = parse_role_rosters(roles);
    for (name, _) in roles {
        let Some(name) = name.as_str() else {
            return Err(KanbanError::Invalid(
                "orchestration.roles profile names must be strings".to_string(),
            ));
        };
        let Some(candidates) = parsed.get(name) else {
            return Err(KanbanError::Invalid(format!(
                "orchestration.roles '{name}' has no usable model: give a list of \
                 '<backend>/<model>' strings or {{backend, model}} mappings"
            )));
        };
        for candidate in candidates {
            let Some(backend) = candidate.backend.as_deref() else {
                continue;
            };
            if !known_backends.iter().any(|known| known == backend) {
                warnings.push(format!(
                    "orchestration.roles '{name}' entry '{}' names unknown backend '{backend}' \
                     and falls back to the task's own settings (known: {})",
                    candidate.label(),
                    known_backends.join(", ")
                ));
            }
        }
    }
    Ok(())
}

/// `orchestration.isolation`: strict validation of the worktree-isolation
/// block. Unknown values for the closed-set keys and non-string values for
/// the free-form keys are config errors.
fn validate_isolation(orch: &Mapping) -> Result<()> {
    let yaml_key = Value::String("isolation".to_owned());
    let Some(iso) = orch.get(&yaml_key) else {
        return Ok(());
    };
    if matches!(iso, Value::Null) {
        return Ok(());
    }
    let Some(iso) = iso.as_mapping() else {
        return Err(KanbanError::Invalid(format!(
            "orchestration.isolation must be a mapping, got: {iso:?}"
        )));
    };
    validate_isolation_choice(
        iso,
        "mode",
        "'auto', 'off', 'required'",
        IsolationMode::parse,
    )?;
    validate_isolation_choice(iso, "seed", "'live', 'head'", IsolationSeed::parse)?;
    validate_isolation_choice(iso, "land", "'worktree', 'manual'", IsolationLand::parse)?;
    validate_isolation_choice(
        iso,
        "on_conflict",
        "'review', 'resolver'",
        IsolationOnConflict::parse,
    )?;
    validate_isolation_choice(iso, "cleanup", "'on_land', 'keep'", IsolationCleanup::parse)?;
    validate_isolation_string(iso, "branch_prefix")?;
    validate_isolation_string(iso, "integration_ref")?;
    validate_isolation_string(iso, "commit_message")
}

fn validate_delays_minutes(auto_restart: &mut Mapping) -> Result<()> {
    let yaml_key = Value::String("delays_minutes".to_owned());
    match auto_restart.get_mut(&yaml_key) {
        None | Some(Value::Null) => Ok(()),
        Some(Value::Sequence(items)) => {
            let mut parsed_values = Vec::with_capacity(items.len());
            for item in items.iter() {
                let parsed = as_int(item).ok_or_else(|| {
                    KanbanError::Invalid(format!(
                        "Invalid integer value for orchestration.auto_restart.delays_minutes: {item:?}"
                    ))
                })?;
                if parsed <= 0 {
                    return Err(KanbanError::Invalid(format!(
                        "orchestration.auto_restart.delays_minutes entries must be positive minutes, got: {parsed}"
                    )));
                }
                parsed_values.push(parsed);
            }
            *items = parsed_values
                .into_iter()
                .map(|n| Value::Number(n.into()))
                .collect();
            Ok(())
        }
        Some(other) => Err(KanbanError::Invalid(format!(
            "orchestration.auto_restart.delays_minutes must be a sequence of positive integers, got: {other:?}"
        ))),
    }
}

impl OrchestrationSettings {
    /// Canonical census key for a backend/model pair — one spelling shared by
    /// config keys (`max_running_per_backend_model`), the running-agent
    /// census, the settings UI and the docs.
    pub fn backend_model_key(backend: &str, model: &str) -> String {
        format!("{backend}/{model}")
    }

    /// Split a `<backend>/<model>` key on the FIRST slash only: model ids
    /// themselves contain slashes, so `opencode/openai/gpt-5.5` is backend
    /// `opencode`, model `openai/gpt-5.5`.
    pub fn parse_backend_model_key(key: &str) -> Option<(&str, &str)> {
        key.split_once('/')
    }

    /// Build the typed snapshot from a loaded (defaults-merged) mapping.
    /// Every key falls back to the built-in default so callers never see a
    /// missing value.
    pub fn from_mapping(mapping: &Mapping) -> Self {
        let defaults = BoardConfig::default().orchestration;
        let bool_at = |key: &str| -> bool {
            mapping
                .get(key)
                .and_then(as_bool)
                .or_else(|| defaults.get(key).and_then(as_bool))
                .unwrap_or(false)
        };
        let int_at = |key: &str| -> i64 {
            mapping
                .get(key)
                .and_then(as_int)
                .or_else(|| defaults.get(key).and_then(as_int))
                .unwrap_or(0)
        };
        let str_opt_at = |section: &Mapping, key: &str| -> Option<String> {
            section
                .get(Value::String(key.to_owned()))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned)
        };
        let cap_map_at = |key: &str| -> HashMap<String, i64> {
            match mapping
                .get(Value::String(key.to_owned()))
                .or_else(|| defaults.get(key))
            {
                Some(Value::Mapping(m)) => m
                    .iter()
                    .filter_map(|(k, v)| {
                        let name = k.as_str()?.to_owned();
                        as_int(v).map(|n| (name, n))
                    })
                    .collect(),
                _ => HashMap::new(),
            }
        };
        let bot_at = |section: &Mapping| -> BotSettings {
            BotSettings {
                enabled: section.get("enabled").and_then(as_bool).unwrap_or(false),
                backend: str_opt_at(section, "backend"),
                model: str_opt_at(section, "model"),
                effort: str_opt_at(section, "effort"),
                agent: str_opt_at(section, "agent"),
            }
        };
        let default_section =
            |key: &str| -> Option<&Mapping> { defaults.get(key).and_then(Value::as_mapping) };
        let designer = mapping
            .get("designer")
            .and_then(Value::as_mapping)
            .or_else(|| default_section("designer"))
            .expect("built-in defaults contain orchestration.designer");
        let promptmax = designer
            .get("promptmax")
            .and_then(Value::as_mapping)
            .or_else(|| {
                default_section("designer")
                    .and_then(|d| d.get("promptmax"))
                    .and_then(Value::as_mapping)
            })
            .expect("built-in defaults contain orchestration.designer.promptmax");
        let reviewer = mapping
            .get("reviewer")
            .and_then(Value::as_mapping)
            .or_else(|| default_section("reviewer"))
            .expect("built-in defaults contain orchestration.reviewer");
        let on_changes_requested = reviewer
            .get("on_changes_requested")
            .and_then(Value::as_str)
            .and_then(|s| match s {
                "todo" => Some(OnChangesRequested::Todo),
                "in_progress" => Some(OnChangesRequested::InProgress),
                _ => None,
            })
            .unwrap_or(OnChangesRequested::InProgress);
        let max_rounds = reviewer
            .get("max_rounds")
            .and_then(as_int)
            .or_else(|| {
                default_section("reviewer")
                    .and_then(|m| m.get("max_rounds"))
                    .and_then(as_int)
            })
            .unwrap_or(3);
        let delays = mapping
            .get("auto_restart")
            .and_then(|v| v.get("delays_minutes"))
            .and_then(Value::as_sequence);
        let auto_restart_enabled = mapping
            .get("auto_restart")
            .and_then(|v| v.get("enabled"))
            .and_then(as_bool)
            .or_else(|| {
                defaults
                    .get("auto_restart")
                    .and_then(|v| v.get("enabled"))
                    .and_then(as_bool)
            })
            .unwrap_or(true);
        let auto_restart_delays_minutes = delays
            .map(|items| items.iter().filter_map(as_int).collect::<Vec<i64>>())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| {
                defaults
                    .get("auto_restart")
                    .and_then(|v| v.get("delays_minutes"))
                    .and_then(Value::as_sequence)
                    .map(|items| items.iter().filter_map(as_int).collect())
                    .unwrap_or_default()
            });
        let isolation = mapping
            .get("isolation")
            .and_then(Value::as_mapping)
            .or_else(|| default_section("isolation"))
            .expect("built-in defaults contain orchestration.isolation");
        let choice_at = |key: &str, default: &str| -> String {
            isolation
                .get(key)
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| default.to_owned())
        };

        let orchestrator = mapping
            .get("orchestrator")
            .and_then(Value::as_mapping)
            .or_else(|| default_section("orchestrator"));
        let orchestrator_int = |key: &str, fallback: i64| -> i64 {
            orchestrator
                .and_then(|m| m.get(key))
                .and_then(as_int)
                .or_else(|| {
                    default_section("orchestrator")
                        .and_then(|m| m.get(key))
                        .and_then(as_int)
                })
                .unwrap_or(fallback)
        };
        let roles = mapping
            .get("roles")
            .and_then(Value::as_mapping)
            .map(parse_role_rosters)
            .unwrap_or_default();
        let executors = mapping
            .get("executors")
            .and_then(Value::as_mapping)
            .map(ExecutorPools::from_mapping)
            .unwrap_or_default();

        OrchestrationSettings {
            queue_enabled: bool_at("queue_enabled"),
            max_running_total: int_at("max_running_total"),
            max_running_per_backend: cap_map_at("max_running_per_backend"),
            max_running_per_backend_model: cap_map_at("max_running_per_backend_model"),
            max_running_per_role: cap_map_at("max_running_per_role"),
            auto_restart_enabled,
            auto_restart_delays_minutes,
            designer: bot_at(designer),
            promptmax: PromptmaxSettings {
                bot: bot_at(promptmax),
                style: promptmax
                    .get("style")
                    .and_then(Value::as_str)
                    .and_then(PromptmaxStyle::parse)
                    .unwrap_or(PromptmaxStyle::Expanded),
            },
            reviewer: ReviewerSettings {
                enabled: reviewer.get("enabled").and_then(as_bool).unwrap_or(false),
                backend: str_opt_at(reviewer, "backend"),
                model: str_opt_at(reviewer, "model"),
                effort: str_opt_at(reviewer, "effort"),
                agent: str_opt_at(reviewer, "agent"),
                on_changes_requested,
                max_rounds,
            },
            spawn: mapping
                .get("spawn")
                .and_then(|v| serde_yaml_ng::from_value(v.clone()).ok())
                .unwrap_or_default(),
            subagents: mapping
                .get("subagents")
                .and_then(|v| serde_yaml_ng::from_value(v.clone()).ok())
                .unwrap_or_default(),
            orchestrator: OrchestratorSettings {
                max_subtasks: orchestrator_int("max_subtasks", 12),
                upstream_budget_chars: orchestrator_int("upstream_budget_chars", 4000),
                default_role: orchestrator
                    .and_then(|m| m.get("default_role"))
                    .and_then(Value::as_str)
                    .and_then(DefaultRole::parse)
                    .unwrap_or(DefaultRole::Cheap),
            },
            roles,
            executors,
            isolation: IsolationSettings {
                mode: isolation
                    .get("mode")
                    .and_then(Value::as_str)
                    .and_then(IsolationMode::parse)
                    .unwrap_or(IsolationMode::Auto),
                branch_prefix: choice_at("branch_prefix", "kanban/"),
                integration_ref: choice_at("integration_ref", "refs/kanban/integration"),
                seed: isolation
                    .get("seed")
                    .and_then(Value::as_str)
                    .and_then(IsolationSeed::parse)
                    .unwrap_or(IsolationSeed::Live),
                land: isolation
                    .get("land")
                    .and_then(Value::as_str)
                    .and_then(IsolationLand::parse)
                    .unwrap_or(IsolationLand::Worktree),
                on_conflict: isolation
                    .get("on_conflict")
                    .and_then(Value::as_str)
                    .and_then(IsolationOnConflict::parse)
                    .unwrap_or(IsolationOnConflict::Review),
                cleanup: isolation
                    .get("cleanup")
                    .and_then(Value::as_str)
                    .and_then(IsolationCleanup::parse)
                    .unwrap_or(IsolationCleanup::OnLand),
                commit_message: choice_at("commit_message", "kanban: {task_id} {title}"),
            },
        }
    }
}

/// `<store>/config.yaml` for a board whose data root is
/// `<store>/projects/<id>`; `None` for a board used in place.
fn store_global_file(data_root: &Path) -> Option<PathBuf> {
    let projects = data_root.parent()?;
    if projects.file_name()? != PROJECTS_DIR {
        return None;
    }
    Some(projects.parent()?.join(GLOBAL_CONFIG_FILE))
}

impl Default for OrchestrationSettings {
    fn default() -> Self {
        Self::from_mapping(&BoardConfig::default().orchestration)
    }
}

pub struct Config {
    pub project_path: PathBuf,
    pub kanban_dir: PathBuf,
    pub config_file: PathBuf,
    /// The machine-wide config inherited groups come from. `None` for a
    /// board outside the store (used in place), which inherits the
    /// built-in defaults.
    global_file: Option<PathBuf>,
    cache: RefCell<Option<LoadedConfig>>,
    /// Non-fatal problems found while validating the loaded config — a setting
    /// that is merely ineffective rather than wrong (see [`Self::warnings`]).
    /// Filled by the load that populated `cache`, so a cache hit keeps them.
    warnings: RefCell<Vec<String>>,
}

/// One load of both files. `global_stamp` is the global file's mtime at load
/// time; a later change invalidates the entry, so a long-lived process picks
/// up global edits on its next read.
#[derive(Clone)]
struct LoadedConfig {
    raw: BoardConfig,
    effective: BoardConfig,
    inherit: InheritFlags,
    global_stamp: Option<SystemTime>,
}

impl Config {
    pub fn new(project_path: impl AsRef<Path>) -> Self {
        let project_path = project_path.as_ref().to_path_buf();
        let kanban_dir = project_path.join(".kanban");
        let config_file = kanban_dir.join("config.yaml");
        let global_file = store_global_file(&project_path);
        Config {
            project_path,
            kanban_dir,
            config_file,
            global_file,
            cache: RefCell::new(None),
            warnings: RefCell::new(Vec::new()),
        }
    }

    /// Point inheritance at another global config file (tests, tools).
    pub fn with_global_file(mut self, global_file: Option<PathBuf>) -> Self {
        self.global_file = global_file;
        *self.cache.borrow_mut() = None;
        self
    }

    pub fn global_file(&self) -> Option<&Path> {
        self.global_file.as_deref()
    }

    /// The global file's mtime, `None` when it is absent. Cheap enough for a
    /// per-tick change check.
    pub fn global_stamp(&self) -> Option<SystemTime> {
        self.global_file
            .as_ref()
            .and_then(|path| fs::metadata(path).ok())
            .and_then(|metadata| metadata.modified().ok())
    }

    /// The machine-wide config this board inherits from. An unreadable or
    /// unparseable file reads as defaults: it is shared by every board, so
    /// it must never make one unloadable.
    pub fn load_global(&self) -> (GlobalConfig, Option<String>) {
        let Some(path) = &self.global_file else {
            return (GlobalConfig::default(), None);
        };
        match crate::core::global::read_global_config(path) {
            Ok(global) => (global, None),
            Err(err) => (
                GlobalConfig::default(),
                Some(format!(
                    "global config {} is unreadable ({err}); inherited settings use built-in defaults",
                    path.display()
                )),
            ),
        }
    }

    /// Settings that loaded cleanly but will not do what they look like they
    /// do — currently a concurrency cap keyed by a backend the board does not
    /// know. These are reported rather than rejected: a cap left behind for an
    /// agent the user has since removed from `agents:` must not make an
    /// existing board unloadable, and `load` runs on every command.
    ///
    /// Empty until the config has been loaded at least once.
    pub fn warnings(&self) -> Vec<String> {
        self.warnings.borrow().clone()
    }

    pub fn exists(&self) -> bool {
        self.config_file.exists()
    }

    pub fn init(&self) -> Result<()> {
        fs::create_dir_all(&self.kanban_dir)?;
        atomic_write_text(&self.config_file, DEFAULT_CONFIG_YAML)?;
        Ok(())
    }

    /// The effective config: the project file with every inherited group
    /// taken from the global config. Everything that *reads* settings uses
    /// this; anything that writes the project file back must start from
    /// [`Self::load_raw`] instead, or global values would be baked in.
    pub fn load(&self) -> Result<BoardConfig> {
        Ok(self.loaded()?.effective)
    }

    /// The project file alone (defaults merged, nothing inherited) — the
    /// base for every read-modify-write of `.kanban/config.yaml`.
    pub fn load_raw(&self) -> Result<BoardConfig> {
        Ok(self.loaded()?.raw)
    }

    /// Which groups currently follow the global config.
    pub fn inherit_flags(&self) -> Result<InheritFlags> {
        Ok(self.loaded()?.inherit)
    }

    fn loaded(&self) -> Result<LoadedConfig> {
        let stamp = self.global_stamp();
        if let Some(cached) = self.cache.borrow().as_ref()
            && cached.global_stamp == stamp
        {
            return Ok(cached.clone());
        }
        if !self.exists() {
            self.init()?;
        }
        let raw = fs::read_to_string(&self.config_file)?;
        let mut config: BoardConfig = if raw.trim().is_empty() {
            BoardConfig::default()
        } else {
            serde_yaml_ng::from_str(&raw)?
        };
        let inherit = InheritFlags::from_unmerged(&config);
        if config.columns.is_empty() {
            config.columns = BoardConfig::default().columns;
        }
        let mut warnings = Vec::new();
        Self::validate(&mut config, &mut warnings)?;
        let effective = if InheritGroup::ALL.iter().any(|group| inherit.get(*group)) {
            let (global, problem) = self.load_global();
            warnings.clear();
            let effective = resolve_inherited(&config, &inherit, &global, &mut warnings);
            warnings.extend(problem);
            effective
        } else {
            config.clone()
        };
        let loaded = LoadedConfig {
            raw: config,
            effective,
            inherit,
            global_stamp: stamp,
        };
        *self.warnings.borrow_mut() = warnings;
        *self.cache.borrow_mut() = Some(loaded.clone());
        Ok(loaded)
    }

    /// Discard this instance's cached view and reload the current files.
    /// Callers that perform a locked read-modify-write use
    /// [`Self::load_raw_fresh`] to avoid overwriting changes made by another
    /// process after an earlier read.
    pub fn load_fresh(&self) -> Result<BoardConfig> {
        *self.cache.borrow_mut() = None;
        self.load()
    }

    pub fn load_raw_fresh(&self) -> Result<BoardConfig> {
        *self.cache.borrow_mut() = None;
        self.load_raw()
    }

    /// Write the project file. `config` must come from [`Self::load_raw`]
    /// (or be built for the project file), never from the effective view.
    pub fn save(&self, config: &BoardConfig) -> Result<()> {
        fs::create_dir_all(&self.kanban_dir)?;
        atomic_write_text(&self.config_file, &serde_yaml_ng::to_string(config)?)?;
        *self.cache.borrow_mut() = None;
        Ok(())
    }

    fn validate(config: &mut BoardConfig, warnings: &mut Vec<String>) -> Result<()> {
        if config.column_ids().is_empty() {
            return Err(KanbanError::Invalid(
                "Config must have at least one column".into(),
            ));
        }

        Self::ensure_defaults(config);
        if config
            .runner
            .get("default")
            .and_then(Value::as_str)
            .and_then(Runner::parse)
            .is_none()
        {
            return Err(KanbanError::Invalid(
                "runner.default must be auto, server, here, laptop or mobile".into(),
            ));
        }
        let order = config
            .runner
            .get("auto_order")
            .and_then(Value::as_sequence)
            .ok_or_else(|| {
                KanbanError::Invalid("runner.auto_order must be a non-empty sequence".into())
            })?;
        if order.is_empty()
            || order.iter().any(|v| {
                !matches!(
                    v.as_str().and_then(Runner::parse),
                    Some(Runner::Server | Runner::Here | Runner::Laptop | Runner::Mobile)
                )
            })
        {
            return Err(KanbanError::Invalid(
                "runner.auto_order must contain server, here, laptop or mobile (not auto)".into(),
            ));
        }

        let rules = config.rules.clone();
        for (key, value) in &rules {
            if matches!(value, Value::String(_)) {
                match as_bool(value) {
                    Some(coerced) => {
                        config.rules.insert(key.clone(), Value::Bool(coerced));
                    }
                    None => {
                        return Err(KanbanError::Invalid(format!(
                            "Invalid boolean value for rule '{}': {:?}",
                            key.as_str().unwrap_or("?"),
                            value
                        )));
                    }
                }
            }
        }

        let thresholds = config.thresholds.clone();
        for (key, value) in &thresholds {
            if value.as_i64().is_none() {
                match as_int(value) {
                    Some(coerced) => {
                        config
                            .thresholds
                            .insert(key.clone(), Value::Number(coerced.into()));
                    }
                    None => {
                        return Err(KanbanError::Invalid(format!(
                            "Invalid integer value for threshold '{}': {:?}",
                            key.as_str().unwrap_or("?"),
                            value
                        )));
                    }
                }
            }
        }

        const BOOL_AUTO_LAUNCH: [&str; 4] = [
            "enabled",
            "use_tmux",
            "terminal_fallback",
            "auto_complete_on_exit",
        ];
        let auto_launch = config.auto_launch.clone();
        for (key, value) in &auto_launch {
            let Some(key_str) = key.as_str() else {
                continue;
            };
            if !BOOL_AUTO_LAUNCH.contains(&key_str) || !matches!(value, Value::String(_)) {
                continue;
            }
            match as_bool(value) {
                Some(coerced) => {
                    config.auto_launch.insert(key.clone(), Value::Bool(coerced));
                }
                None => {
                    return Err(KanbanError::Invalid(format!(
                        "Invalid boolean value for auto_launch '{key_str}': {value:?}"
                    )));
                }
            }
        }

        const BOOL_NOTIFICATIONS: [&str; 5] = [
            "enabled",
            "questions",
            "completion",
            "chained_start",
            "waiting",
        ];
        const INT_NOTIFICATIONS: [&str; 2] = ["timeout", "max_body_chars"];
        let notifications = config.notifications.clone();
        for (key, value) in &notifications {
            let Some(key_str) = key.as_str() else {
                continue;
            };
            if BOOL_NOTIFICATIONS.contains(&key_str) && matches!(value, Value::String(_)) {
                match as_bool(value) {
                    Some(coerced) => {
                        config
                            .notifications
                            .insert(key.clone(), Value::Bool(coerced));
                    }
                    None => {
                        return Err(KanbanError::Invalid(format!(
                            "Invalid boolean value for notifications '{key_str}': {value:?}"
                        )));
                    }
                }
            } else if INT_NOTIFICATIONS.contains(&key_str) && value.as_i64().is_none() {
                match as_int(value) {
                    Some(coerced) => {
                        config
                            .notifications
                            .insert(key.clone(), Value::Number(coerced.into()));
                    }
                    None => {
                        return Err(KanbanError::Invalid(format!(
                            "Invalid integer value for notifications '{key_str}': {value:?}"
                        )));
                    }
                }
            }
        }

        Self::validate_orchestration(config, warnings)?;

        Ok(())
    }

    /// Coercion and validation for the `orchestration:` section. Runs after
    /// [`Self::ensure_defaults`], so the full default structure is present.
    fn validate_orchestration(config: &mut BoardConfig, warnings: &mut Vec<String>) -> Result<()> {
        // Known backends for `<backend>/<model>` key checks: the built-ins
        // plus anything the user configured under `agents:`.
        let known_backends: Vec<String> = [
            "opencode", "claude", "codex", "omp", "pi", "omo", "grok", "kimi",
        ]
        .into_iter()
        .map(str::to_owned)
        .chain(
            config
                .agents
                .keys()
                .filter_map(|k| k.as_str().map(str::to_owned)),
        )
        .collect();
        let orch = &mut config.orchestration;
        if let Some(value) = orch.get("spawn") {
            let settings: SpawnSettings = serde_yaml_ng::from_value(value.clone())
                .map_err(|e| KanbanError::Invalid(format!("orchestration.spawn: {e}")))?;
            if settings.wait_poll_secs == 0
                || settings.wait_timeout_secs == 0
                || settings.wait_eta_secs < 1
            {
                return Err(KanbanError::Invalid(
                    "orchestration.spawn wait durations must be positive".into(),
                ));
            }
        }

        if let Some(value) = orch.get("subagents") {
            let settings: SubagentSettings = serde_yaml_ng::from_value(value.clone())
                .map_err(|e| KanbanError::Invalid(format!("orchestration.subagents: {e}")))?;
            if settings.max_parallel_per_parent == 0
                || settings.max_running_total == 0
                || settings.stall_timeout < 1
            {
                return Err(KanbanError::Invalid(
                    "orchestration.subagents caps and stall_timeout must be positive".into(),
                ));
            }
        }

        coerce_bool_field(orch, "queue_enabled", "orchestration")?;
        coerce_int_cap(orch, "max_running_total")?;

        validate_cap_map(orch, "max_running_per_backend", &known_backends, warnings)?;
        validate_cap_map(
            orch,
            "max_running_per_backend_model",
            &known_backends,
            warnings,
        )?;
        validate_cap_map(orch, "max_running_per_role", &known_backends, warnings)?;

        if let Some(auto_restart) = sub_mapping_mut(orch, "auto_restart") {
            coerce_bool_field(auto_restart, "enabled", "orchestration.auto_restart")?;
            validate_delays_minutes(auto_restart)?;
        }
        for role in ["designer", "reviewer"] {
            let Some(bot) = sub_mapping_mut(orch, role) else {
                continue;
            };
            coerce_bool_field(bot, "enabled", &format!("orchestration.{role}"))?;
        }
        if let Some(promptmax) =
            sub_mapping_mut(orch, "designer").and_then(|d| sub_mapping_mut(d, "promptmax"))
        {
            coerce_bool_field(promptmax, "enabled", "orchestration.designer.promptmax")?;
            if let Some(style) = promptmax.get("style").filter(|v| !matches!(v, Value::Null))
                && style.as_str().and_then(PromptmaxStyle::parse).is_none()
            {
                return Err(KanbanError::Invalid(format!(
                    "orchestration.designer.promptmax.style must be 'expanded' or 'mega', got {style:?}"
                )));
            }
        }
        if let Some(reviewer) = sub_mapping_mut(orch, "reviewer") {
            let yaml_key = Value::String("on_changes_requested".into());
            if let Some(value) = reviewer
                .get(&yaml_key)
                .filter(|v| !matches!(v, Value::Null))
            {
                match value.as_str() {
                    Some("in_progress") | Some("todo") => {}
                    other => {
                        return Err(KanbanError::Invalid(format!(
                            "orchestration.reviewer.on_changes_requested must be 'in_progress' or 'todo', got {other:?}"
                        )));
                    }
                }
            }
            let max_key = Value::String("max_rounds".into());
            if let Some(value) = reviewer
                .get(&max_key)
                .filter(|v| !matches!(v, Value::Null))
                .cloned()
            {
                let parsed = as_int(&value).ok_or_else(|| {
                    KanbanError::Invalid(format!(
                        "Invalid integer value for orchestration.reviewer.max_rounds: {value:?}"
                    ))
                })?;
                if parsed < 0 {
                    return Err(KanbanError::Invalid(format!(
                        "orchestration.reviewer.max_rounds must not be negative (0 means unlimited): {parsed}"
                    )));
                }
                reviewer.insert(max_key, Value::Number(parsed.into()));
            }
        }

        if let Some(orchestrator) = sub_mapping_mut(orch, "orchestrator") {
            for key in ["max_subtasks", "upstream_budget_chars"] {
                let yaml_key = Value::String(key.into());
                let Some(value) = orchestrator
                    .get(&yaml_key)
                    .filter(|v| !matches!(v, Value::Null))
                    .cloned()
                else {
                    continue;
                };
                let parsed = as_int(&value).ok_or_else(|| {
                    KanbanError::Invalid(format!(
                        "Invalid integer value for orchestration.orchestrator.{key}: {value:?}"
                    ))
                })?;
                if parsed <= 0 {
                    return Err(KanbanError::Invalid(format!(
                        "orchestration.orchestrator.{key} must be positive: {parsed}"
                    )));
                }
                orchestrator.insert(yaml_key, Value::Number(parsed.into()));
            }
            let role_key = Value::String("default_role".into());
            if let Some(value) = orchestrator
                .get(&role_key)
                .filter(|v| !matches!(v, Value::Null))
                .cloned()
            {
                let parsed = value.as_str().and_then(DefaultRole::parse).ok_or_else(|| {
                    KanbanError::Invalid(format!(
                        "orchestration.orchestrator.default_role must be one of cheap, \
                             middle, inherit, got: {value:?}"
                    ))
                })?;
                let canonical = match parsed {
                    DefaultRole::Cheap => "cheap",
                    DefaultRole::Middle => "middle",
                    DefaultRole::Inherit => "inherit",
                };
                orchestrator.insert(role_key, Value::String(canonical.to_owned()));
            }
        }

        validate_role_rosters(orch, &known_backends, warnings)?;
        validate_executor_pools(orch, &known_backends, warnings)?;
        validate_isolation(orch)?;

        Ok(())
    }

    fn ensure_defaults(config: &mut BoardConfig) {
        let defaults = BoardConfig::default();
        merge_missing(&mut config.rules, &defaults.rules);
        merge_missing(&mut config.thresholds, &defaults.thresholds);
        merge_missing(&mut config.tui, &defaults.tui);
        merge_missing(&mut config.auto_launch, &defaults.auto_launch);
        merge_missing(&mut config.notifications, &defaults.notifications);
        merge_missing(&mut config.verification, &defaults.verification);
        // Preserve the legacy child cap before filling in the canonical default.
        if config
            .orchestration
            .get("subagents")
            .is_none_or(Value::is_mapping)
            && config
                .orchestration
                .get("subagents")
                .and_then(|v| v.get("max_children"))
                .is_none_or(Value::is_null)
            && let Some(limit) = child_limit(&config.orchestration).cloned()
        {
            set_child_limit(&mut config.orchestration, limit);
        }
        merge_missing_deep(&mut config.orchestration, &defaults.orchestration);
        merge_missing(&mut config.runner, &defaults.runner);
        for (backend, settings) in &defaults.agents {
            match config.agents.get_mut(backend) {
                Some(Value::Mapping(existing)) => {
                    if let Value::Mapping(default_settings) = settings {
                        merge_missing(existing, default_settings);
                        merge_missing_sequence_values(existing, default_settings, "models");
                    }
                }
                _ => {
                    config.agents.insert(backend.clone(), settings.clone());
                }
            }
        }
    }

    pub fn get_column_ids(&self) -> Result<Vec<String>> {
        Ok(self.load()?.column_ids())
    }

    pub fn get_column_names(&self) -> Result<Vec<String>> {
        Ok(self.load()?.column_names())
    }

    /// Threshold by key, falling back to the built-in default. Unknown keys are
    /// a programming error (mirrors the Python `KeyError`).
    pub fn get_threshold(&self, key: &str) -> Result<i64> {
        let config = self.load()?;
        if let Some(value) = config.thresholds.get(key).and_then(as_int) {
            return Ok(value);
        }
        Self::default_threshold(key)
    }

    /// A built-in default threshold that needs no project on disk. Store-wide
    /// commands (e.g. `kanban stats --compact`) can run outside any single
    /// board; they read the same defaults a board file would start from.
    pub fn default_threshold(key: &str) -> Result<i64> {
        BoardConfig::default()
            .thresholds
            .get(key)
            .and_then(as_int)
            .ok_or_else(|| KanbanError::Invalid(format!("unknown threshold: {key}")))
    }

    pub fn get_rule(&self, key: &str) -> Result<bool> {
        let config = self.load()?;
        if let Some(value) = config.rules.get(key).and_then(as_bool) {
            return Ok(value);
        }
        BoardConfig::default()
            .rules
            .get(key)
            .and_then(as_bool)
            .ok_or_else(|| KanbanError::Invalid(format!("unknown rule: {key}")))
    }

    pub fn get_notifications(&self) -> Result<Mapping> {
        Ok(self.load()?.notifications)
    }

    /// Typed snapshot of the `orchestration:` section. Business logic (queue
    /// dispatcher, crash restarts, role bots) reads this — never the raw
    /// `Mapping`.
    /// The project's extra agent instructions, `None` when unset or blank.
    pub fn get_instructions(&self) -> Result<Option<String>> {
        let text = self.load()?.instructions;
        let text = text.trim();
        Ok((!text.is_empty()).then(|| text.to_string()))
    }

    pub fn effective_spawn(&self, task: &Task, depth: u32) -> Result<EffectiveSpawn> {
        let orch = self.get_orchestration()?;
        let legacy = orch.spawn;
        let settings = &orch.subagents;
        let max_children = settings.max_children.unwrap_or(legacy.max_children);
        let max_depth = settings.max_depth;
        let inherit = self.inherit_flags()?;
        let source = |dedicated| {
            let group = if dedicated {
                InheritGroup::Subagents
            } else {
                InheritGroup::FanOut
            };
            if self.global_file.is_some() && inherit.get(group) {
                "global"
            } else {
                "project"
            }
        };
        let mut result = EffectiveSpawn {
            requires_helper: false,
            policy: task
                .spawn_policy
                .unwrap_or(settings.policy.unwrap_or(legacy.policy)),
            source: if task.spawn_policy.is_some() {
                "task"
            } else {
                source(settings.policy.is_some())
            },
            helper_model: task
                .spawn_helper_model
                .unwrap_or(self.load()?.subagent_model()),
            helper_source: if task.spawn_helper_model.is_some() {
                "task"
            } else {
                source(settings.helper_model.is_some())
            },
            depth,
            max_depth,
            max_children,
        };
        if task.spawned && task.spawn_policy.is_none() && result.policy == SpawnPolicy::Forced {
            result.policy = SpawnPolicy::Allowed;
            result.source = "spawned child";
        }
        if depth >= max_depth {
            result.policy = SpawnPolicy::Forbidden;
            result.source = "depth limit";
        }
        // A helper is only required when spawning is actually possible: the
        // depth limit still allows children and max_children is not zero.
        // Requiring the impossible would make `spawn` and `done` refuse each
        // other forever.
        result.requires_helper = result.policy == SpawnPolicy::Forced && max_children > 0;
        Ok(result)
    }

    pub fn get_orchestration(&self) -> Result<OrchestrationSettings> {
        Ok(OrchestrationSettings::from_mapping(
            &self.load()?.orchestration,
        ))
    }

    /// Verification gate command, if configured and non-empty. Empty or unset
    /// means the gate is disabled and completions bypass it.
    pub fn get_verification_command(&self) -> Result<Option<String>> {
        let config = self.load()?;
        let command = config
            .verification
            .get("command")
            .and_then(|v| match v {
                Value::String(s) => Some(s.clone()),
                _ => None,
            })
            .filter(|s| !s.trim().is_empty());
        Ok(command)
    }

    /// Whether a failed verification gate should block the InProgress→Review
    /// transition. Defaults to true when the verification block is present.
    pub fn get_verification_block_on_failure(&self) -> Result<bool> {
        let config = self.load()?;
        if let Some(value) = config
            .verification
            .get("block_on_failure")
            .and_then(as_bool)
        {
            return Ok(value);
        }
        BoardConfig::default()
            .verification
            .get("block_on_failure")
            .and_then(as_bool)
            .ok_or_else(|| KanbanError::Invalid("unknown verification block_on_failure".into()))
    }
}
