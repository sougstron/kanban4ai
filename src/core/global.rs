//! Machine-wide settings at the store root (`<store>/config.yaml`).
//!
//! Unlike the per-project `.kanban/config.yaml` this file is shared by every
//! board on the machine, so the Projects screen — which has no board context —
//! is where it is edited. Like [`crate::core::config::BoardConfig`] the file is
//! kept as a loose YAML mapping so keys this version does not know survive a
//! load/save round trip.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_yaml_ng::{Mapping, Value};

use super::config::{BackupPolicy, BoardConfig, InheritGroup, as_bool, copy_group};
use super::error::{KanbanError, Result};
use super::project::ProjectStore;
use super::storage::atomic_write_text;

/// The settings file directly under the store root.
pub const GLOBAL_CONFIG_FILE: &str = "config.yaml";

/// Projects-list ordering: alphabetical by display name (the default).
pub const PROJECT_SORT_NAME: &str = "name";
/// Projects-list ordering: newest project first.
pub const PROJECT_SORT_NEWEST: &str = "newest";
/// Projects-list ordering: unread rows first, then rows with running agents,
/// then most recently opened first.
pub const PROJECT_SORT_SMART: &str = "smart";
/// Projects-list ordering: like [`PROJECT_SORT_SMART`] but the final stage is
/// alphabetical by display name instead of recency.
pub const PROJECT_SORT_SMART_NAME: &str = "smart_name";
/// Whole days after which an active project decision is stale. `0` disables the warning.
pub const DEFAULT_DECISION_STALE_DAYS: u32 = 60;
/// Word `decision list` appends, and the JSON `"stale"` key, when a rule is stale.
pub const DECISION_STALE_MARK: &str = "stale";

/// Default `kanban daemon` tick interval when the store config omits one.
pub const DEFAULT_DAEMON_INTERVAL_SECS: u64 = 60;

/// Default hours between automatic update checks (`updates.check_interval_hours`).
pub const DEFAULT_CHECK_INTERVAL_HOURS: u64 = 24;

/// Default seconds an arbiter run may take before its questions fall back to
/// the `decide` answer (`auto_mode.arbiter_timeout`).
pub const DEFAULT_ARBITER_TIMEOUT_SECS: u64 = 900;

/// Default automatic conflict-resolver runs per task before auto mode leaves
/// the conflict to the human (`auto_mode.max_resolver_runs`).
pub const DEFAULT_MAX_RESOLVER_RUNS: u32 = 3;

/// What auto mode does with an agent question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoQuestions {
    /// Questions are refused (open ones are answered with a "decide
    /// yourself" note): the agent works on its own judgment.
    Decide,
    /// A separate arbiter agent reads the task context and answers.
    Arbiter,
}

impl AutoQuestions {
    pub fn as_str(self) -> &'static str {
        match self {
            AutoQuestions::Decide => "decide",
            AutoQuestions::Arbiter => "arbiter",
        }
    }

    /// Unknown values read as `decide`, the mode that needs no extra agent.
    pub fn parse(value: &str) -> Self {
        match value.trim() {
            "arbiter" => AutoQuestions::Arbiter,
            _ => AutoQuestions::Decide,
        }
    }
}

/// Auto mode: autonomous, unattended work on every project. Questions never
/// wait for a human, and a conflicted landing is sent straight back to the
/// same model for resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoMode {
    pub enabled: bool,
    pub questions: AutoQuestions,
    /// The arbiter bot (`auto_mode.arbiter.{backend,model,effort,agent}`);
    /// blanks inherit the default agent and its configured defaults.
    pub arbiter_backend: Option<String>,
    pub arbiter_model: Option<String>,
    pub arbiter_effort: Option<String>,
    pub arbiter_agent: Option<String>,
    pub arbiter_timeout_secs: u64,
    pub max_resolver_runs: u32,
}

impl Default for AutoMode {
    fn default() -> Self {
        AutoMode {
            enabled: false,
            questions: AutoQuestions::Decide,
            arbiter_backend: None,
            arbiter_model: None,
            arbiter_effort: None,
            arbiter_agent: None,
            arbiter_timeout_secs: DEFAULT_ARBITER_TIMEOUT_SECS,
            max_resolver_runs: DEFAULT_MAX_RESOLVER_RUNS,
        }
    }
}

impl AutoMode {
    /// The arbiter as role-bot settings for launch resolution.
    pub fn arbiter_bot(&self) -> super::config::BotSettings {
        super::config::BotSettings {
            enabled: true,
            backend: self.arbiter_backend.clone(),
            model: self.arbiter_model.clone(),
            effort: self.arbiter_effort.clone(),
            agent: self.arbiter_agent.clone(),
        }
    }
}

/// Map any stored value onto a known ordering; unknown values read as `name`.
pub fn normalize_project_sort(value: &str) -> &'static str {
    match value {
        PROJECT_SORT_NEWEST => PROJECT_SORT_NEWEST,
        PROJECT_SORT_SMART => PROJECT_SORT_SMART,
        PROJECT_SORT_SMART_NAME => PROJECT_SORT_SMART_NAME,
        _ => PROJECT_SORT_NAME,
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalConfig {
    #[serde(default)]
    pub tui: Mapping,
    /// Cross-project daemon cadence. Everything else in the orchestration
    /// plan stays per-project; the daemon spans boards, so its interval
    /// lives here (`daemon.interval`, seconds, default 60).
    #[serde(default, skip_serializing_if = "Mapping::is_empty")]
    pub daemon: Mapping,
    /// Update-check settings (`updates.check_on_open`, `check_interval_hours`,
    /// `notify`). Machine-wide like everything else in this file: the update
    /// state is per install, not per board.
    #[serde(default, skip_serializing_if = "Mapping::is_empty")]
    pub updates: Mapping,
    /// Global halves of the inheritable project groups (see
    /// [`InheritGroup`]): same shapes as the project file's sections. Only
    /// the group-owned keys of `orchestration:` and `tui:` are read.
    #[serde(default, skip_serializing_if = "Mapping::is_empty")]
    pub auto_launch: Mapping,
    #[serde(default, skip_serializing_if = "Mapping::is_empty")]
    pub agents: Mapping,
    #[serde(default, skip_serializing_if = "Mapping::is_empty")]
    pub orchestration: Mapping,
    #[serde(default, skip_serializing_if = "Mapping::is_empty")]
    pub runner: Mapping,
    /// Machine-wide auto mode (see [`AutoMode`]): one switch for every
    /// project, so it lives here rather than in any board's config.
    #[serde(default, skip_serializing_if = "Mapping::is_empty")]
    pub auto_mode: Mapping,
    /// Store snapshots (`backup.auto`, retention, directory). Machine-local
    /// under sync, like `node` and `tui`.
    #[serde(default, skip_serializing_if = "Mapping::is_empty")]
    pub backup: Mapping,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_retention_days: Option<u32>,
    /// Whole days after which a closed task's transcripts (`.kanban/logs`)
    /// and its landed worktree's `target/` are pruned. `0` disables pruning.
    /// Machine-local: transcripts never sync, like `backup` and `trash`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logs_retention_days: Option<u32>,
    /// Whole days after `updated_at` at which an active project decision is stale.
    /// Missing is [`DEFAULT_DECISION_STALE_DAYS`]. `0` disables the warning.
    /// Replicated like [`Self::archive_retention_days`]: not a local-config section.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_stale_days: Option<u32>,
    /// Project trash (`trash.retention_days`). Machine-local like `backup`.
    #[serde(default, skip_serializing_if = "Mapping::is_empty")]
    pub trash: Mapping,
    /// Fresh-input-equivalent weights for the store-wide stats report.
    /// See [`crate::core::token_costs`].
    #[serde(default, skip_serializing_if = "Mapping::is_empty")]
    pub token_costs: Mapping,
    /// Machine-wide instructions applied to every non-subagent role.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub instructions: String,
    /// Machine-wide instructions applied only to subagents.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub subagent_instructions: String,
    #[serde(flatten, default)]
    pub extras: Mapping,
}

impl GlobalConfig {
    /// The inheritable sections shaped as a project config, for
    /// [`copy_group`]. Everything not set here reads as the built-in default
    /// once validated.
    pub fn board_sections(&self) -> BoardConfig {
        let mut tui = Mapping::new();
        for key in ["task_sort", "detail_tab", "hide_kanban_messages"] {
            if let Some(value) = self.tui.get(key) {
                tui.insert(Value::String(key.to_owned()), value.clone());
            }
        }
        BoardConfig {
            columns: Vec::new(),
            rules: Mapping::new(),
            thresholds: Mapping::new(),
            tui,
            auto_launch: self.auto_launch.clone(),
            notifications: Mapping::new(),
            agents: self.agents.clone(),
            verification: Mapping::new(),
            orchestration: self.orchestration.clone(),
            runner: self.runner.clone(),
            inherit: Mapping::new(),
            instructions: String::new(),
            extras: Mapping::new(),
        }
    }

    /// Store every inheritable group of `board` as the global value. Keys
    /// outside the groups (machine settings, unknown keys) are kept.
    pub fn store_board_sections(&mut self, board: &BoardConfig) {
        let mut sections = self.board_sections();
        for group in InheritGroup::ALL {
            copy_group(&mut sections, board, group);
        }
        self.auto_launch = sections.auto_launch;
        self.agents = sections.agents;
        self.orchestration = sections.orchestration;
        self.runner = sections.runner;
        for key in ["task_sort", "detail_tab", "hide_kanban_messages"] {
            match sections.tui.get(key) {
                Some(value) => {
                    self.tui
                        .insert(Value::String(key.to_owned()), value.clone());
                }
                None => {
                    self.tui.remove(key);
                }
            }
        }
    }

    /// Cost-equivalent table, or the compiled defaults when the key is absent.
    pub fn token_costs(&self) -> crate::core::token_costs::TokenCosts {
        crate::core::token_costs::TokenCosts::from_mapping(&self.token_costs)
    }

    /// Whatever its storage shape, the effective default is off.
    pub fn escape_to_projects(&self) -> bool {
        self.tui
            .get(Value::String("escape_to_projects".to_string()))
            .and_then(as_bool)
            .unwrap_or(false)
    }

    /// Command the Projects screen hands a work folder to. Unset (the usual
    /// case) means the platform default chain in [`crate::core::opener`]; a
    /// value here is for desktops where that picks the wrong application.
    pub fn file_manager(&self) -> Option<String> {
        self.tui
            .get(Value::String("file_manager".to_string()))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|command| !command.is_empty())
            .map(str::to_string)
    }

    pub fn set_escape_to_projects(&mut self, enabled: bool) {
        self.tui.insert(
            Value::String("escape_to_projects".to_string()),
            Value::Bool(enabled),
        );
    }

    /// Built-in theme of the Projects screen and its dialogs
    /// (`tui.projects_theme`). Stored as written; the TUI normalizes it.
    pub fn projects_theme(&self) -> &str {
        self.tui
            .get(Value::String("projects_theme".to_string()))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or("dark")
    }

    pub fn set_projects_theme(&mut self, name: &str) {
        self.tui.insert(
            Value::String("projects_theme".to_string()),
            Value::String(name.to_string()),
        );
    }

    /// Whether the Projects screen takes its colors from the active
    /// Hyprland theme (`tui.projects_follow_hyprland_theme`, default off).
    pub fn projects_follow_hyprland_theme(&self) -> bool {
        self.tui
            .get(Value::String("projects_follow_hyprland_theme".to_string()))
            .and_then(as_bool)
            .unwrap_or(false)
    }

    pub fn set_projects_follow_hyprland_theme(&mut self, enabled: bool) {
        self.tui.insert(
            Value::String("projects_follow_hyprland_theme".to_string()),
            Value::Bool(enabled),
        );
    }

    /// How the Projects screen orders its rows. Whatever its storage shape,
    /// the effective default is `name`.
    pub fn project_sort(&self) -> &'static str {
        self.tui
            .get(Value::String("project_sort".to_string()))
            .and_then(Value::as_str)
            .map(normalize_project_sort)
            .unwrap_or(PROJECT_SORT_NAME)
    }

    pub fn set_project_sort(&mut self, value: &str) {
        self.tui.insert(
            Value::String("project_sort".to_string()),
            Value::String(normalize_project_sort(value).to_string()),
        );
    }

    /// Registry ids of projects the Projects screen leaves out. A display
    /// filter only: the projects themselves are untouched and the Global
    /// Settings Projects tab shows them again.
    pub fn hidden_projects(&self) -> Vec<String> {
        self.tui
            .get(Value::String("hidden_projects".to_string()))
            .and_then(Value::as_sequence)
            .map(|ids| {
                ids.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// An empty list drops the key so an untouched file stays untouched.
    pub fn set_hidden_projects(&mut self, ids: &[String]) {
        let key = Value::String("hidden_projects".to_string());
        if ids.is_empty() {
            self.tui.remove(&key);
        } else {
            self.tui.insert(
                key,
                Value::Sequence(ids.iter().cloned().map(Value::String).collect()),
            );
        }
    }

    /// Providers the limits row above the status bar leaves out
    /// (`tui.hidden_limits`). A display filter only: limits are still fetched
    /// for `kanban limits` and the executor's threshold routing.
    pub fn hidden_limits(&self) -> Vec<String> {
        self.tui
            .get(Value::String("hidden_limits".to_string()))
            .and_then(Value::as_sequence)
            .map(|names| {
                names
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// An empty list drops the key so an untouched file stays untouched.
    pub fn set_hidden_limits(&mut self, providers: &[String]) {
        let key = Value::String("hidden_limits".to_string());
        if providers.is_empty() {
            self.tui.remove(&key);
        } else {
            self.tui.insert(
                key,
                Value::Sequence(providers.iter().cloned().map(Value::String).collect()),
            );
        }
    }

    /// Preferred backend order for every backend picker in the TUI
    /// (`tui.backend_order`). Display only: launch resolution never reads it.
    pub fn backend_order(&self) -> Vec<String> {
        let mut order: Vec<String> = Vec::new();
        for name in self
            .tui
            .get(Value::String("backend_order".to_string()))
            .and_then(Value::as_sequence)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            if !order.iter().any(|known| known == name) {
                order.push(name.to_string());
            }
        }
        order
    }

    /// An empty list drops the key so an untouched file stays untouched.
    pub fn set_backend_order(&mut self, names: &[String]) {
        let key = Value::String("backend_order".to_string());
        if names.is_empty() {
            self.tui.remove(&key);
        } else {
            self.tui.insert(
                key,
                Value::Sequence(names.iter().cloned().map(Value::String).collect()),
            );
        }
    }

    /// Backends the TUI's backend pickers leave out (`tui.hidden_backends`).
    /// A display filter only: a picker still lists a hidden backend that its
    /// current value already names, and launch resolution ignores the list.
    pub fn hidden_backends(&self) -> Vec<String> {
        let mut hidden: Vec<String> = Vec::new();
        for name in self
            .tui
            .get(Value::String("hidden_backends".to_string()))
            .and_then(Value::as_sequence)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            if !hidden.iter().any(|known| known == name) {
                hidden.push(name.to_string());
            }
        }
        hidden
    }

    /// An empty list drops the key so an untouched file stays untouched.
    pub fn set_hidden_backends(&mut self, names: &[String]) {
        let key = Value::String("hidden_backends".to_string());
        if names.is_empty() {
            self.tui.remove(&key);
        } else {
            self.tui.insert(
                key,
                Value::Sequence(names.iter().cloned().map(Value::String).collect()),
            );
        }
    }

    /// Seconds between daemon ticks. Missing, zero, or unparseable values
    /// read as 60 so a hand-edited file still yields a usable cadence.
    pub fn daemon_interval(&self) -> u64 {
        self.daemon
            .get(Value::String("interval".to_string()))
            .and_then(positive_u64)
            .unwrap_or(DEFAULT_DAEMON_INTERVAL_SECS)
    }

    /// Whether the TUI kicks off an update check on open
    /// (`updates.check_on_open`, default true).
    pub fn update_check_on_open(&self) -> bool {
        self.updates
            .get(Value::String("check_on_open".to_string()))
            .and_then(as_bool)
            .unwrap_or(true)
    }

    pub fn set_update_check_on_open(&mut self, enabled: bool) {
        self.updates.insert(
            Value::String("check_on_open".to_string()),
            Value::Bool(enabled),
        );
    }

    /// Hours a cached update check stays fresh
    /// (`updates.check_interval_hours`). Missing, zero, or unparseable
    /// values read as the default, so a hand-edited file still yields a
    /// usable cadence.
    pub fn update_check_interval_hours(&self) -> u64 {
        self.updates
            .get(Value::String("check_interval_hours".to_string()))
            .and_then(positive_u64)
            .unwrap_or(DEFAULT_CHECK_INTERVAL_HOURS)
    }

    pub fn set_update_check_interval_hours(&mut self, hours: u64) {
        self.updates.insert(
            Value::String("check_interval_hours".to_string()),
            Value::Number(hours.into()),
        );
    }

    /// Whether a newly seen version also fires a desktop notification
    /// (`updates.notify`, default false — the status-line banner covers it).
    pub fn update_notify(&self) -> bool {
        self.updates
            .get(Value::String("notify".to_string()))
            .and_then(as_bool)
            .unwrap_or(false)
    }

    pub fn set_update_notify(&mut self, enabled: bool) {
        self.updates
            .insert(Value::String("notify".to_string()), Value::Bool(enabled));
    }
}

impl GlobalConfig {
    pub fn archive_retention_days(&self) -> u32 {
        self.archive_retention_days.unwrap_or(30)
    }

    /// `logs_retention_days`. Missing is 30 whole days; `0` disables it.
    pub fn logs_retention_days(&self) -> u32 {
        self.logs_retention_days.unwrap_or(30)
    }

    /// `decision_stale_days`. Missing is [`DEFAULT_DECISION_STALE_DAYS`].
    /// `0` disables the stale warning.
    pub fn decision_stale_days(&self) -> u32 {
        self.decision_stale_days
            .unwrap_or(DEFAULT_DECISION_STALE_DAYS)
    }

    /// `backup:` with missing or unusable keys replaced by [`BackupPolicy::default`].
    pub fn backup_policy(&self) -> BackupPolicy {
        BackupPolicy::from_mapping(&self.backup)
    }

    /// `trash.retention_days`; a missing or non-positive value is the default.
    pub fn trash_retention_days(&self) -> i64 {
        self.trash
            .get(Value::String("retention_days".to_string()))
            .and_then(positive_u64)
            .and_then(|days| i64::try_from(days).ok())
            .unwrap_or(super::config::TRASH_RETENTION_DAYS)
    }

    /// The auto-mode section; missing or malformed keys read as defaults
    /// (auto mode off).
    pub fn auto_mode(&self) -> AutoMode {
        let get = |key: &str| self.auto_mode.get(Value::String(key.to_string()));
        let arbiter = get("arbiter").and_then(Value::as_mapping);
        let arbiter_str = |key: &str| {
            arbiter
                .and_then(|m| m.get(Value::String(key.to_string())))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_string)
        };
        AutoMode {
            enabled: get("enabled").and_then(as_bool).unwrap_or(false),
            questions: get("questions")
                .and_then(Value::as_str)
                .map(AutoQuestions::parse)
                .unwrap_or(AutoQuestions::Decide),
            arbiter_backend: arbiter_str("backend"),
            arbiter_model: arbiter_str("model"),
            arbiter_effort: arbiter_str("effort"),
            arbiter_agent: arbiter_str("agent"),
            arbiter_timeout_secs: get("arbiter_timeout")
                .and_then(positive_u64)
                .unwrap_or(DEFAULT_ARBITER_TIMEOUT_SECS),
            max_resolver_runs: get("max_resolver_runs")
                .and_then(|v| match v {
                    Value::Number(n) => n.as_u64(),
                    Value::String(s) => s.trim().parse().ok(),
                    _ => None,
                })
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or(DEFAULT_MAX_RESOLVER_RUNS),
        }
    }

    /// Store `mode` as the auto-mode section. Unknown keys in the section
    /// are kept; blank arbiter fields drop their key.
    pub fn set_auto_mode(&mut self, mode: &AutoMode) {
        let key = |k: &str| Value::String(k.to_string());
        self.auto_mode
            .insert(key("enabled"), Value::Bool(mode.enabled));
        self.auto_mode.insert(
            key("questions"),
            Value::String(mode.questions.as_str().to_string()),
        );
        let mut arbiter = self
            .auto_mode
            .get(key("arbiter"))
            .and_then(Value::as_mapping)
            .cloned()
            .unwrap_or_default();
        for (name, value) in [
            ("backend", &mode.arbiter_backend),
            ("model", &mode.arbiter_model),
            ("effort", &mode.arbiter_effort),
            ("agent", &mode.arbiter_agent),
        ] {
            match value.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
                Some(v) => {
                    arbiter.insert(key(name), Value::String(v.to_string()));
                }
                None => {
                    arbiter.remove(key(name));
                }
            }
        }
        if arbiter.is_empty() {
            self.auto_mode.remove(key("arbiter"));
        } else {
            self.auto_mode
                .insert(key("arbiter"), Value::Mapping(arbiter));
        }
        if mode.arbiter_timeout_secs != DEFAULT_ARBITER_TIMEOUT_SECS
            || self.auto_mode.contains_key(key("arbiter_timeout"))
        {
            self.auto_mode.insert(
                key("arbiter_timeout"),
                Value::Number(mode.arbiter_timeout_secs.into()),
            );
        }
        if mode.max_resolver_runs != DEFAULT_MAX_RESOLVER_RUNS
            || self.auto_mode.contains_key(key("max_resolver_runs"))
        {
            self.auto_mode.insert(
                key("max_resolver_runs"),
                Value::Number(mode.max_resolver_runs.into()),
            );
        }
    }
}

/// Parse a global config file; a missing or blank file yields defaults.
pub fn read_global_config(path: &Path) -> Result<GlobalConfig> {
    match fs::read_to_string(path) {
        Ok(raw) => {
            if raw.trim().is_empty() {
                return Ok(GlobalConfig::default());
            }
            Ok(serde_yaml_ng::from_str(&raw)?)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(GlobalConfig::default()),
        Err(err) => Err(err.into()),
    }
}

/// Sort backend names by `order` (see [`GlobalConfig::backend_order`]):
/// listed names first in that order, the rest after in their given order.
pub fn order_backends(names: &mut [String], order: &[String]) {
    names.sort_by_key(|name| {
        order
            .iter()
            .position(|known| known == name)
            .unwrap_or(order.len())
    });
}

/// Whether a decision last updated at `updated_at` is stale at `now`.
///
/// `stale_days == 0` is never stale. Otherwise the decision is stale when
/// `(now - updated_at).num_days() >= stale_days`: the same whole-day truncation
/// archive expiry uses (`>=`, not `>`). A future `updated_at` is not stale.
/// An age equal to the threshold is stale.
pub fn decision_age_is_stale(
    updated_at: chrono::NaiveDateTime,
    now: chrono::NaiveDateTime,
    stale_days: u32,
) -> bool {
    stale_days > 0 && (now - updated_at).num_days() >= i64::from(stale_days)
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

impl ProjectStore {
    pub fn global_config_path(&self) -> PathBuf {
        self.root().join(GLOBAL_CONFIG_FILE)
    }

    /// Load the machine-wide settings; a missing file yields defaults.
    pub fn load_global_config(&self) -> Result<GlobalConfig> {
        read_global_config(&self.global_config_path())
    }

    /// Persist machine-wide settings atomically. Callers that merge into the
    /// on-disk state hold [`ProjectStore::lock`] across the read-modify-write.
    pub fn save_global_config(&self, config: &GlobalConfig) -> Result<()> {
        let path = self.global_config_path();
        if let Ok(metadata) = fs::symlink_metadata(&path)
            && metadata.file_type().is_symlink()
        {
            return Err(KanbanError::Permission(
                "Refusing to save through symlinked global config".into(),
            ));
        }
        fs::create_dir_all(self.root())?;
        atomic_write_text(&path, &serde_yaml_ng::to_string(config)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_mode_defaults_round_trip_and_unknown_values() {
        let dir = tempfile::tempdir().expect("store");
        let store = ProjectStore::at(dir.path());
        let config = store.load_global_config().unwrap();
        assert_eq!(config.auto_mode(), AutoMode::default());

        let mut config = store.load_global_config().unwrap();
        config.set_auto_mode(&AutoMode {
            enabled: true,
            questions: AutoQuestions::Arbiter,
            arbiter_backend: Some("claude".into()),
            arbiter_model: Some("opus".into()),
            arbiter_effort: Some(" ".into()),
            arbiter_agent: None,
            arbiter_timeout_secs: 120,
            max_resolver_runs: 5,
        });
        store.save_global_config(&config).expect("save");
        let mode = store.load_global_config().unwrap().auto_mode();
        assert!(mode.enabled);
        assert_eq!(mode.questions, AutoQuestions::Arbiter);
        assert_eq!(mode.arbiter_backend.as_deref(), Some("claude"));
        assert_eq!(mode.arbiter_model.as_deref(), Some("opus"));
        assert_eq!(mode.arbiter_effort, None);
        assert_eq!(mode.arbiter_timeout_secs, 120);
        assert_eq!(mode.max_resolver_runs, 5);

        std::fs::write(
            store.global_config_path(),
            "auto_mode:\n  enabled: yes\n  questions: bogus\n  arbiter_timeout: 0\n",
        )
        .expect("seed");
        let mode = store.load_global_config().unwrap().auto_mode();
        assert!(mode.enabled);
        assert_eq!(mode.questions, AutoQuestions::Decide);
        assert_eq!(mode.arbiter_timeout_secs, DEFAULT_ARBITER_TIMEOUT_SECS);
    }

    #[test]
    fn missing_file_yields_defaults() {
        let dir = tempfile::tempdir().expect("store");
        let store = ProjectStore::at(dir.path());
        let config = store.load_global_config().expect("load defaults");
        assert!(!config.escape_to_projects());
        assert!(!store.global_config_path().exists());
    }

    #[test]
    fn save_load_round_trip_and_unknown_keys_survive() {
        let dir = tempfile::tempdir().expect("store");
        let store = ProjectStore::at(dir.path());
        std::fs::write(
            store.global_config_path(),
            "tui:\n  escape_to_projects: false\nfuture_section:\n  keep: me\n",
        )
        .expect("seed config");

        let mut config = store.load_global_config().expect("load");
        config.set_escape_to_projects(true);
        store.save_global_config(&config).expect("save");

        let reloaded = store.load_global_config().expect("reload");
        assert!(reloaded.escape_to_projects());
        let raw = std::fs::read_to_string(store.global_config_path()).expect("raw");
        assert!(
            raw.contains("future_section") && raw.contains("keep: me"),
            "unknown keys must survive save: {raw}"
        );
    }

    #[test]
    fn project_sort_round_trip_and_normalization() {
        let dir = tempfile::tempdir().expect("store");
        let store = ProjectStore::at(dir.path());
        assert_eq!(store.load_global_config().unwrap().project_sort(), "name");

        let mut config = store.load_global_config().unwrap();
        config.set_project_sort("smart");
        store.save_global_config(&config).expect("save");
        assert_eq!(store.load_global_config().unwrap().project_sort(), "smart");

        let mut config = store.load_global_config().unwrap();
        config.set_project_sort("smart_name");
        store.save_global_config(&config).expect("save");
        assert_eq!(
            store.load_global_config().unwrap().project_sort(),
            "smart_name"
        );

        // Unknown values normalize to the default rather than erroring, so a
        // hand-edited file still yields a usable ordering.
        let mut config = store.load_global_config().unwrap();
        config.set_project_sort("bogus");
        store.save_global_config(&config).expect("save");
        assert_eq!(store.load_global_config().unwrap().project_sort(), "name");
    }

    #[test]
    fn backend_order_round_trips_dedups_and_sorts() {
        let dir = tempfile::tempdir().expect("store");
        let store = ProjectStore::at(dir.path());
        let mut config = store.load_global_config().unwrap();
        assert!(config.backend_order().is_empty());
        let names = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        config.set_backend_order(&names(&["codex", " ", "claude", "codex"]));
        store.save_global_config(&config).expect("save");
        let order = store.load_global_config().unwrap().backend_order();
        assert_eq!(order, names(&["codex", "claude"]));

        let mut backends = names(&["opencode", "claude", "pi", "codex"]);
        order_backends(&mut backends, &order);
        assert_eq!(backends, names(&["codex", "claude", "opencode", "pi"]));

        config.set_backend_order(&[]);
        store.save_global_config(&config).expect("save");
        let raw = std::fs::read_to_string(store.global_config_path()).unwrap();
        assert!(!raw.contains("backend_order"), "{raw}");
    }

    #[test]
    fn hidden_backends_round_trip_dedup_and_empty_drops_key() {
        let dir = tempfile::tempdir().expect("store");
        let store = ProjectStore::at(dir.path());
        let mut config = store.load_global_config().unwrap();
        assert!(config.hidden_backends().is_empty());
        let names = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        config.set_hidden_backends(&names(&["grok", " ", "kimi", "grok"]));
        store.save_global_config(&config).expect("save");
        let hidden = store.load_global_config().unwrap().hidden_backends();
        assert_eq!(hidden, names(&["grok", "kimi"]));

        config.set_hidden_backends(&[]);
        store.save_global_config(&config).expect("save");
        let raw = std::fs::read_to_string(store.global_config_path()).unwrap();
        assert!(!raw.contains("hidden_backends"), "{raw}");
    }

    #[test]
    fn hidden_projects_round_trip_and_empty_drops_key() {
        let dir = tempfile::tempdir().expect("store");
        let store = ProjectStore::at(dir.path());
        assert!(
            store
                .load_global_config()
                .unwrap()
                .hidden_projects()
                .is_empty()
        );

        let mut config = store.load_global_config().unwrap();
        config.set_hidden_projects(&["a1".to_string(), "b2".to_string()]);
        store.save_global_config(&config).expect("save");
        assert_eq!(
            store.load_global_config().unwrap().hidden_projects(),
            vec!["a1".to_string(), "b2".to_string()]
        );

        let mut config = store.load_global_config().unwrap();
        config.set_hidden_projects(&[]);
        store.save_global_config(&config).expect("save");
        let raw = std::fs::read_to_string(store.global_config_path()).expect("raw");
        assert!(!raw.contains("hidden_projects"), "{raw}");
    }

    #[test]
    fn hidden_limits_round_trip_and_empty_drops_key() {
        let dir = tempfile::tempdir().expect("store");
        let store = ProjectStore::at(dir.path());
        assert!(
            store
                .load_global_config()
                .unwrap()
                .hidden_limits()
                .is_empty()
        );

        let mut config = store.load_global_config().unwrap();
        config.set_hidden_limits(&["codex".to_string(), "kimi".to_string()]);
        store.save_global_config(&config).expect("save");
        assert_eq!(
            store.load_global_config().unwrap().hidden_limits(),
            vec!["codex".to_string(), "kimi".to_string()]
        );

        let mut config = store.load_global_config().unwrap();
        config.set_hidden_limits(&[]);
        store.save_global_config(&config).expect("save");
        let raw = std::fs::read_to_string(store.global_config_path()).expect("raw");
        assert!(!raw.contains("hidden_limits"), "{raw}");
    }

    #[test]
    fn daemon_interval_defaults_and_rejects_zero() {
        let dir = tempfile::tempdir().expect("store");
        let store = ProjectStore::at(dir.path());
        assert_eq!(
            store.load_global_config().unwrap().daemon_interval(),
            DEFAULT_DAEMON_INTERVAL_SECS
        );

        std::fs::write(store.global_config_path(), "daemon:\n  interval: 15\n").expect("seed");
        assert_eq!(store.load_global_config().unwrap().daemon_interval(), 15);

        std::fs::write(store.global_config_path(), "daemon:\n  interval: 0\n").expect("seed");
        assert_eq!(
            store.load_global_config().unwrap().daemon_interval(),
            DEFAULT_DAEMON_INTERVAL_SECS
        );
    }

    #[test]
    fn updates_section_defaults_overrides_and_legacy_files() {
        let dir = tempfile::tempdir().expect("store");
        let store = ProjectStore::at(dir.path());

        // A missing file — and therefore a legacy config without the section —
        // loads with the defaults.
        let config = store.load_global_config().unwrap();
        assert!(config.update_check_on_open());
        assert_eq!(
            config.update_check_interval_hours(),
            DEFAULT_CHECK_INTERVAL_HOURS
        );
        assert!(!config.update_notify());

        std::fs::write(
            store.global_config_path(),
            "updates:\n  check_on_open: false\n  check_interval_hours: 12\n  notify: true\n",
        )
        .expect("seed updates");
        let config = store.load_global_config().unwrap();
        assert!(!config.update_check_on_open());
        assert_eq!(config.update_check_interval_hours(), 12);
        assert!(config.update_notify());

        // Setters round-trip through the file.
        let mut config = store.load_global_config().unwrap();
        config.set_update_check_on_open(true);
        config.set_update_check_interval_hours(48);
        config.set_update_notify(false);
        store.save_global_config(&config).expect("save");
        let config = store.load_global_config().unwrap();
        assert!(config.update_check_on_open());
        assert_eq!(config.update_check_interval_hours(), 48);
        assert!(!config.update_notify());

        // Zero is not a usable interval: read as the default.
        std::fs::write(
            store.global_config_path(),
            "updates:\n  check_interval_hours: 0\n",
        )
        .expect("seed zero");
        assert_eq!(
            store
                .load_global_config()
                .unwrap()
                .update_check_interval_hours(),
            DEFAULT_CHECK_INTERVAL_HOURS
        );
    }

    #[test]
    fn token_costs_round_trip_keeps_unknown_keys() {
        let dir = tempfile::tempdir().expect("store");
        let store = ProjectStore::at(dir.path());
        std::fs::write(
            store.global_config_path(),
            "token_costs:\n  anthropic:\n    cache_read: 0.2\n    note: keep-me\nextra_root: 1\n",
        )
        .expect("seed");
        let config = store.load_global_config().unwrap();
        let weights = config.token_costs().weights_for(Some("claude"), None);
        assert!((weights.cache_read - 0.2).abs() < 1e-9);
        assert!((weights.cache_write - 1.25).abs() < 1e-9);
        store.save_global_config(&config).expect("save");
        let raw = std::fs::read_to_string(store.global_config_path()).expect("raw");
        assert!(raw.contains("keep-me"), "{raw}");
        assert!(raw.contains("extra_root"), "{raw}");
    }

    #[test]
    fn decision_stale_days_defaults_round_trip_and_age_threshold() {
        let dir = tempfile::tempdir().expect("store");
        let store = ProjectStore::at(dir.path());
        let config = store.load_global_config().unwrap();
        assert_eq!(config.decision_stale_days(), DEFAULT_DECISION_STALE_DAYS);
        assert!(
            !crate::core::sync::local_config_sections().contains(&"decision_stale_days"),
            "decision_stale_days must replicate like archive_retention_days"
        );

        let updated =
            chrono::NaiveDateTime::parse_from_str("2026-01-01T00:00:00", "%Y-%m-%dT%H:%M:%S")
                .unwrap();
        let exactly = updated + chrono::Duration::days(60);
        let one_second_under = exactly - chrono::Duration::seconds(1);
        let future = updated + chrono::Duration::days(1);
        assert!(decision_age_is_stale(updated, exactly, 60));
        assert!(!decision_age_is_stale(updated, one_second_under, 60));
        assert!(!decision_age_is_stale(updated, future, 60));
        assert!(!decision_age_is_stale(updated, exactly, 0));
        assert!(!decision_age_is_stale(future, updated, 60));

        let mut config = store.load_global_config().unwrap();
        config.decision_stale_days = Some(0);
        config.archive_retention_days = Some(30);
        store.save_global_config(&config).unwrap();
        let loaded = store.load_global_config().unwrap();
        assert_eq!(loaded.decision_stale_days(), 0);
        assert_eq!(loaded.archive_retention_days(), 30);
        let raw = std::fs::read_to_string(store.global_config_path()).unwrap();
        assert!(
            raw.lines().any(|line| line == "decision_stale_days: 0"),
            "key must be top-level so sync replicates it: {raw}"
        );

        config.decision_stale_days = Some(45);
        store.save_global_config(&config).unwrap();
        assert_eq!(
            store.load_global_config().unwrap().decision_stale_days(),
            45
        );
        let at_45 = updated + chrono::Duration::days(45);
        let under_45 = at_45 - chrono::Duration::seconds(1);
        assert!(decision_age_is_stale(updated, at_45, 45));
        assert!(!decision_age_is_stale(updated, under_45, 45));
        assert!(decision_age_is_stale(updated, exactly, 45));
    }
}
