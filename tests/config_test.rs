//! Configuration compatibility behavior from the earlier implementation.

mod common;

use std::fs;

use kanban4ai::core::config::{
    AgentRole, Config, InheritFlags, InheritGroup, IsolationCleanup, IsolationLand, IsolationMode,
    IsolationOnConflict, IsolationSeed, OnChangesRequested, OrchestrationSettings,
    SpawnHelperModel,
};

#[test]
fn agent_role_and_subagent_model_prefer_new_keys_and_migrate_legacy_values() {
    for (legacy, global) in [
        (
            "orchestration:\n  spawn: {policy: forced, helper_model: executor_cheap, max_depth: 2}\n",
            false,
        ),
        (
            "orchestration:\n  subagents: {policy: forced, helper_model: executor_cheap}\n",
            true,
        ),
        (
            "orchestration:\n  spawn: {policy: forced, helper_model: executor_cheap}\n",
            true,
        ),
    ] {
        let (_store, config) = if global {
            store_board("", Some(legacy))
        } else {
            store_board(legacy, None)
        };
        let effective = config.load().unwrap();
        assert_eq!(effective.agent_role(), AgentRole::Orchestrator, "{legacy}");
        assert_eq!(effective.subagent_model(), SpawnHelperModel::ExecutorCheap);
    }

    let legacy = "orchestration:\n  subagents: {policy: forced, helper_model: executor_cheap}\n";
    let explicit = "auto_launch: {role: executor, subagent_model: executor_middle}\n";
    let (_store, config) = store_board(&format!("{explicit}{legacy}"), None);
    let effective = config.load().unwrap();
    assert_eq!(effective.agent_role(), AgentRole::Executor);
    assert_eq!(effective.subagent_model(), SpawnHelperModel::ExecutorMiddle);

    let (_store, config) = store_board(
        &format!("{explicit}inherit: {{agent: true}}\n"),
        Some("auto_launch: {role: orchestrator, subagent_model: executor_cheap}\n"),
    );
    let effective = config.load().unwrap();
    assert_eq!(effective.agent_role(), AgentRole::Orchestrator);
    assert_eq!(effective.subagent_model(), SpawnHelperModel::ExecutorCheap);
}

#[test]
fn task_role_overrides_the_board_and_steps_down_after_planning() {
    let (_store, config) = store_board("auto_launch: {role: executor}\n", None);
    let board = config.load().unwrap();
    let mut task = kanban4ai::core::models::Task::new("TASK-001", "t");
    assert_eq!(board.task_role(&task), AgentRole::Executor);
    task.agent_role = Some("orchestrator".into());
    task.subagent_model = Some("executor_cheap".into());
    assert_eq!(board.task_role(&task), AgentRole::Orchestrator);
    assert_eq!(
        board.task_subagent_model(&task),
        SpawnHelperModel::ExecutorCheap
    );
    // A planner still heads the planning pass; its join run is solo.
    task.use_orchestrator = true;
    assert_eq!(board.task_role(&task), AgentRole::Orchestrator);
    task.orchestrated = true;
    assert_eq!(board.task_role(&task), AgentRole::Executor);
}

fn write_config(dir: &tempfile::TempDir, content: &str) -> Config {
    let kanban = dir.path().join(".kanban");
    fs::create_dir_all(&kanban).unwrap();
    fs::write(kanban.join("config.yaml"), content).unwrap();
    Config::new(dir.path())
}

#[test]
fn init_writes_defaults_and_load_reads_them() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    assert!(!config.exists());
    config.init().unwrap();
    assert!(config.exists());

    assert_eq!(
        config.get_threshold("context_embed_max_size").unwrap(),
        5120
    );
    assert_eq!(config.get_threshold("question_poll_interval").unwrap(), 3);
    assert_eq!(config.get_threshold("question_wait_timeout").unwrap(), 600);
    assert!(config.get_rule("user_only_review_to_done").unwrap());
    assert!(!config.get_rule("questions_go_to_review").unwrap());
    assert_eq!(
        config.get_column_names().unwrap(),
        vec!["To Do", "In Progress", "Review", "Done"]
    );
}

#[test]
fn default_opencode_agent_options_exclude_obsolete_hephaestus() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());

    config.init().unwrap();
    let board = config.load().unwrap();
    let options = board
        .agents
        .get("opencode")
        .and_then(|value| value.get("agent_options"))
        .and_then(|value| value.as_sequence())
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap())
        .collect::<Vec<_>>();

    assert_eq!(options, ["sisyphus", "prometheus", "atlas"]);
    assert_eq!(
        board
            .agents
            .get("opencode")
            .and_then(|value| value.get("agent"))
            .and_then(|value| value.as_str()),
        Some("sisyphus")
    );
}

#[test]
fn load_creates_config_when_missing() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    config.load().unwrap();
    assert!(dir.path().join(".kanban/config.yaml").is_file());
}

#[test]
fn string_booleans_and_integers_are_coerced() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_config(
        &dir,
        r#"columns:
- name: To Do
  id: todo
rules:
  one_task_per_instance: "true"
  user_only_review_to_done: "no"
thresholds:
  context_warning: "42"
auto_launch:
  enabled: "yes"
notifications:
  enabled: "1"
  timeout: "9"
"#,
    );

    assert!(config.get_rule("one_task_per_instance").unwrap());
    assert!(!config.get_rule("user_only_review_to_done").unwrap());
    assert_eq!(config.get_threshold("context_warning").unwrap(), 42);

    let board = config.load().unwrap();
    assert_eq!(
        board.auto_launch.get("enabled").and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(
        board.notifications.get("timeout").and_then(|v| v.as_i64()),
        Some(9)
    );
}

#[test]
fn invalid_boolean_rule_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_config(
        &dir,
        "columns:\n- name: To Do\n  id: todo\nrules:\n  one_task_per_instance: \"maybe\"\n",
    );
    assert!(config.load().is_err());
}

#[test]
fn invalid_integer_threshold_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_config(
        &dir,
        "columns:\n- name: To Do\n  id: todo\nthresholds:\n  context_warning: \"lots\"\n",
    );
    assert!(config.load().is_err());
}

#[test]
fn missing_sections_are_filled_with_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_config(&dir, "columns:\n- name: Only\n  id: only\n");

    // rules/thresholds/agents absent in the file, but defaults kick in
    assert!(config.get_rule("auto_move_on_assign").unwrap());
    assert_eq!(
        config.get_threshold("session_heartbeat_timeout").unwrap(),
        1800
    );
    assert_eq!(config.get_threshold("max_auto_resumes").unwrap(), 3);
    assert_eq!(config.get_threshold("waiting_min_eta").unwrap(), 10);
    assert_eq!(config.get_threshold("waiting_max_eta").unwrap(), 604800);
    assert_eq!(config.get_threshold("waiting_default_eta").unwrap(), 900);
    assert_eq!(config.get_threshold("waiting_eta_multiplier").unwrap(), 2);
    assert_eq!(
        config.get_threshold("waiting_note_max_chars").unwrap(),
        1000
    );

    let board = config.load().unwrap();
    assert!(board.agents.contains_key("opencode"));
    assert!(board.agents.contains_key("claude"));
    assert!(board.agents.contains_key("codex"));
    assert_eq!(board.column_ids(), vec!["only"]);
}

#[test]
fn partial_agent_backend_gets_default_keys_merged() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_config(
        &dir,
        r#"columns:
- name: To Do
  id: todo
agents:
  claude:
    model: opus
"#,
    );
    let board = config.load().unwrap();
    let claude = board.agents.get("claude").unwrap();
    // user override survives
    assert_eq!(claude.get("model").and_then(|v| v.as_str()), Some("opus"));
    // missing keys arrive from defaults
    assert_eq!(
        claude.get("command").and_then(|v| v.as_str()),
        Some("claude")
    );
    assert!(claude.get("extra_args").is_some());
}

#[test]
fn existing_agent_model_catalog_gets_new_defaults_merged() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_config(
        &dir,
        r#"columns:
- name: To Do
  id: todo
agents:
  claude:
    models:
    - sonnet
    - opus
    - haiku
    - custom-model
    extra_args: []
"#,
    );

    let board = config.load().unwrap();
    let claude = board.agents.get("claude").unwrap();
    let models = claude
        .get("models")
        .and_then(|value| value.as_sequence())
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap())
        .collect::<Vec<_>>();

    assert_eq!(
        models,
        vec!["sonnet", "opus", "haiku", "custom-model", "fable"]
    );
    assert!(
        claude
            .get("extra_args")
            .and_then(|value| value.as_sequence())
            .unwrap()
            .is_empty(),
        "user-customized non-catalog sequences must not be merged"
    );
}

#[test]
fn custom_keys_survive_save_and_reload() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_config(
        &dir,
        r#"columns:
- name: To Do
  id: todo
thresholds:
  my_custom_threshold: 777
"#,
    );
    let board = config.load().unwrap();
    config.save(&board).unwrap();

    let fresh = Config::new(dir.path());
    assert_eq!(fresh.get_threshold("my_custom_threshold").unwrap(), 777);
}

#[test]
fn unknown_top_level_section_survives_load_save_and_reload() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_config(
        &dir,
        r#"columns:
- name: To Do
  id: todo
custom_integration:
  endpoint: https://example.test
  enabled: true
"#,
    );

    let board = config.load().unwrap();
    assert_eq!(
        board
            .extras
            .get("custom_integration")
            .and_then(|value| value.get("endpoint"))
            .and_then(|value| value.as_str()),
        Some("https://example.test")
    );
    config.save(&board).unwrap();

    let fresh = Config::new(dir.path());
    assert_eq!(
        fresh
            .load()
            .unwrap()
            .extras
            .get("custom_integration")
            .and_then(|value| value.get("enabled"))
            .and_then(|value| value.as_bool()),
        Some(true)
    );
}

#[test]
fn empty_columns_is_an_error_or_defaulted() {
    let dir = tempfile::tempdir().unwrap();
    // completely empty file falls back to full defaults
    let config = write_config(&dir, "");
    let board = config.load().unwrap();
    assert_eq!(board.column_ids().len(), 4);
}

#[test]
fn legacy_board_without_orchestration_gets_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_config(
        &dir,
        "columns:\n- name: To Do\n  id: todo\nthresholds:\n  context_warning: 42\n",
    );

    let orch = config.get_orchestration().unwrap();
    assert!(orch.queue_enabled);
    assert_eq!(orch.max_running_total, 3);
    assert_eq!(orch.max_running_per_backend.get("claude"), Some(&2));
    assert_eq!(orch.max_running_per_backend.get("codex"), Some(&2));
    assert_eq!(orch.max_running_per_backend.get("opencode"), Some(&2));
    assert_eq!(orch.max_running_per_backend.get("omp"), Some(&2));
    assert_eq!(orch.max_running_per_backend.get("pi"), Some(&2));
    assert_eq!(orch.max_running_per_backend.get("omo"), Some(&2));
    assert_eq!(orch.max_running_per_backend.get("grok"), Some(&2));
    assert_eq!(orch.max_running_per_backend.get("kimi"), Some(&2));
    assert!(orch.max_running_per_backend_model.is_empty());
    assert_eq!(orch.max_running_per_role.get("designer"), Some(&1));
    assert_eq!(orch.max_running_per_role.get("reviewer"), Some(&1));
    assert_eq!(orch.max_running_per_role.get("executor"), Some(&3));
    assert!(orch.auto_restart_enabled);
    assert_eq!(orch.auto_restart_delays_minutes, vec![1, 30, 270]);
    assert!(!orch.designer.enabled);
    assert_eq!(orch.designer.backend.as_deref(), Some("claude"));
    assert_eq!(orch.designer.model.as_deref(), Some("sonnet"));
    assert_eq!(orch.designer.effort, None);
    assert!(!orch.reviewer.enabled);
    assert_eq!(orch.reviewer.max_rounds, 3);
}

#[test]
fn partial_orchestration_gets_sibling_defaults_deep_merged() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_config(
        &dir,
        r#"columns:
- name: To Do
  id: todo
orchestration:
  queue_enabled: false
  max_running_per_backend:
    claude: 5
  designer:
    enabled: true
"#,
    );

    let orch = config.get_orchestration().unwrap();
    // user values kept
    assert!(!orch.queue_enabled);
    assert_eq!(orch.max_running_per_backend.get("claude"), Some(&5));
    assert!(orch.designer.enabled);
    // sibling defaults filled in at every nesting level
    assert_eq!(orch.max_running_per_backend.get("opencode"), Some(&2));
    assert_eq!(orch.max_running_total, 3);
    assert_eq!(orch.designer.model.as_deref(), Some("sonnet"));
    assert_eq!(orch.designer.backend.as_deref(), Some("claude"));
    assert!(!orch.reviewer.enabled);
    assert_eq!(orch.auto_restart_delays_minutes, vec![1, 30, 270]);

    // the merged section survives save/reload with user keys intact
    let board = config.load().unwrap();
    config.save(&board).unwrap();
    let fresh = Config::new(dir.path());
    let orch = fresh.get_orchestration().unwrap();
    assert!(!orch.queue_enabled);
    assert_eq!(orch.max_running_per_backend.get("claude"), Some(&5));
    assert!(orch.designer.enabled);
    assert_eq!(orch.designer.model.as_deref(), Some("sonnet"));
}

#[test]
fn orchestration_strings_are_coerced() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_config(
        &dir,
        r#"columns:
- name: To Do
  id: todo
orchestration:
  queue_enabled: "yes"
  max_running_total: "7"
  max_running_per_backend:
    claude: "4"
  auto_restart:
    enabled: "no"
    delays_minutes: ["5", "10"]
"#,
    );

    let orch = config.get_orchestration().unwrap();
    assert!(orch.queue_enabled);
    assert_eq!(orch.max_running_total, 7);
    assert_eq!(orch.max_running_per_backend.get("claude"), Some(&4));
    assert!(!orch.auto_restart_enabled);
    assert_eq!(orch.auto_restart_delays_minutes, vec![5, 10]);
}

#[test]
fn zero_cap_means_unlimited_negative_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_config(
        &dir,
        "columns:\n- name: To Do\n  id: todo\norchestration:\n  max_running_total: 0\n",
    );
    assert_eq!(config.get_orchestration().unwrap().max_running_total, 0);

    let dir = tempfile::tempdir().unwrap();
    let config = write_config(
        &dir,
        "columns:\n- name: To Do\n  id: todo\norchestration:\n  max_running_total: -1\n",
    );
    assert!(config.load().is_err());
}

#[test]
fn bare_model_id_key_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_config(
        &dir,
        r#"columns:
- name: To Do
  id: todo
orchestration:
  max_running_per_backend_model:
    opus: 1
"#,
    );
    let err = format!("{}", config.load().unwrap_err());
    assert!(
        err.contains("<backend>/<model>"),
        "error should explain the key shape: {err}"
    );
}

#[test]
fn backend_model_key_splits_on_first_slash_and_validates_backend() {
    assert_eq!(
        OrchestrationSettings::parse_backend_model_key("opencode/openai/gpt-5.5"),
        Some(("opencode", "openai/gpt-5.5"))
    );
    assert_eq!(
        OrchestrationSettings::backend_model_key("claude", "opus"),
        "claude/opus"
    );

    let dir = tempfile::tempdir().unwrap();
    let config = write_config(
        &dir,
        r#"columns:
- name: To Do
  id: todo
orchestration:
  max_running_per_backend_model:
    opencode/openai/gpt-5.5: 1
"#,
    );
    let orch = config.get_orchestration().unwrap();
    assert_eq!(
        orch.max_running_per_backend_model
            .get("opencode/openai/gpt-5.5"),
        Some(&1)
    );

    let dir = tempfile::tempdir().unwrap();
    let config = write_config(
        &dir,
        r#"columns:
- name: To Do
  id: todo
orchestration:
  max_running_per_backend_model:
    nosuch/model: 1
"#,
    );
    assert!(config.load().is_err());
}

#[test]
fn unknown_role_cap_key_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_config(
        &dir,
        r#"columns:
- name: To Do
  id: todo
orchestration:
  max_running_per_role:
    reviewers: 1
"#,
    );
    let err = format!("{}", config.load().unwrap_err());
    assert!(
        err.contains("is not a role"),
        "a typo must not silently cap nothing: {err}"
    );

    let dir = tempfile::tempdir().unwrap();
    let config = write_config(
        &dir,
        r#"columns:
- name: To Do
  id: todo
orchestration:
  max_running_per_role:
    reviewer: 2
"#,
    );
    assert_eq!(
        config
            .get_orchestration()
            .unwrap()
            .max_running_per_role
            .get("reviewer"),
        Some(&2)
    );
}

#[test]
fn delays_minutes_must_be_positive_ints() {
    for bad in [
        "delays_minutes: [0]",
        "delays_minutes: [-3]",
        "delays_minutes: 5",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let config = write_config(
            &dir,
            &format!(
                "columns:\n- name: To Do\n  id: todo\norchestration:\n  auto_restart:\n    {bad}\n"
            ),
        );
        assert!(config.load().is_err(), "{bad} must be rejected");
    }
}

#[test]
fn reviewer_max_rounds_is_coerced_and_rejects_negatives() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_config(
        &dir,
        "columns:\n- name: To Do\n  id: todo\norchestration:\n  reviewer:\n    max_rounds: \"2\"\n",
    );
    assert_eq!(config.get_orchestration().unwrap().reviewer.max_rounds, 2);

    let dir = tempfile::tempdir().unwrap();
    let config = write_config(
        &dir,
        "columns:\n- name: To Do\n  id: todo\norchestration:\n  reviewer:\n    max_rounds: 0\n",
    );
    assert_eq!(config.get_orchestration().unwrap().reviewer.max_rounds, 0);

    let dir = tempfile::tempdir().unwrap();
    let config = write_config(
        &dir,
        "columns:\n- name: To Do\n  id: todo\norchestration:\n  reviewer:\n    max_rounds: -1\n",
    );
    assert!(config.load().is_err());
}

#[test]
fn on_changes_requested_is_restricted_to_todo_or_in_progress() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_config(
        &dir,
        "columns:\n- name: To Do\n  id: todo\norchestration:\n  reviewer:\n    on_changes_requested: todo\n",
    );
    assert_eq!(
        config
            .get_orchestration()
            .unwrap()
            .reviewer
            .on_changes_requested,
        OnChangesRequested::Todo
    );

    let dir = tempfile::tempdir().unwrap();
    let config = write_config(
        &dir,
        "columns:\n- name: To Do\n  id: todo\norchestration:\n  reviewer:\n    on_changes_requested: archive\n",
    );
    assert!(config.load().is_err());
}

#[test]
fn unknown_backend_cap_key_warns_but_still_loads() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_config(
        &dir,
        r#"columns:
- name: To Do
  id: todo
orchestration:
  max_running_per_backend:
    claude: 2
    opencodex: 1
"#,
    );
    // Rejecting would make the board unloadable, and `load` runs on every
    // command — there would be no way back in to fix the typo.
    config
        .load()
        .expect("an ineffective cap must not break the board");
    let orch = config.get_orchestration().unwrap();
    assert_eq!(orch.max_running_per_backend.get("claude"), Some(&2));

    let warnings = config.warnings();
    assert_eq!(warnings.len(), 1, "one warning: {warnings:?}");
    assert!(
        warnings[0].contains("opencodex") && warnings[0].contains("caps nothing"),
        "the user must be told the cap does nothing: {warnings:?}"
    );
}

#[test]
fn a_backend_added_under_agents_is_a_known_cap_key() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_config(
        &dir,
        r#"columns:
- name: To Do
  id: todo
agents:
  mybot:
    command: mybot
orchestration:
  max_running_per_backend:
    mybot: 1
"#,
    );
    config.load().unwrap();
    assert!(
        config.warnings().is_empty(),
        "a configured agent is a real backend: {:?}",
        config.warnings()
    );
}

#[test]
fn isolation_defaults_parse_without_the_block() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_config(&dir, "columns:\n- name: To Do\n  id: todo\n");

    let iso = config.get_orchestration().unwrap().isolation;
    assert_eq!(iso.mode, IsolationMode::Auto);
    assert_eq!(iso.branch_prefix, "kanban/");
    assert_eq!(iso.integration_ref, "refs/kanban/integration");
    assert_eq!(iso.seed, IsolationSeed::Live);
    assert_eq!(iso.land, IsolationLand::Worktree);
    assert_eq!(iso.on_conflict, IsolationOnConflict::Review);
    assert_eq!(iso.cleanup, IsolationCleanup::OnLand);
    assert_eq!(iso.commit_message, "kanban: {task_id} {title}");
}

#[test]
fn partial_isolation_gets_sibling_defaults_deep_merged() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_config(
        &dir,
        r#"columns:
- name: To Do
  id: todo
orchestration:
  isolation:
    mode: required
    branch_prefix: wip/
"#,
    );

    let iso = config.get_orchestration().unwrap().isolation;
    // user values kept
    assert_eq!(iso.mode, IsolationMode::Required);
    assert_eq!(iso.branch_prefix, "wip/");
    // sibling defaults filled in
    assert_eq!(iso.seed, IsolationSeed::Live);
    assert_eq!(iso.integration_ref, "refs/kanban/integration");
    assert_eq!(iso.commit_message, "kanban: {task_id} {title}");

    // the merged block survives save/reload
    let board = config.load().unwrap();
    config.save(&board).unwrap();
    let fresh = Config::new(dir.path());
    let iso = fresh.get_orchestration().unwrap().isolation;
    assert_eq!(iso.mode, IsolationMode::Required);
    assert_eq!(iso.branch_prefix, "wip/");
    assert_eq!(iso.cleanup, IsolationCleanup::OnLand);
}

#[test]
fn every_known_isolation_value_parses_through() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_config(
        &dir,
        r#"columns:
- name: To Do
  id: todo
orchestration:
  isolation:
    mode: off
    seed: head
    land: manual
    on_conflict: resolver
    cleanup: keep
    commit_message: "task {task_id}: {title}"
"#,
    );

    let iso = config.get_orchestration().unwrap().isolation;
    assert_eq!(iso.mode, IsolationMode::Off);
    assert_eq!(iso.seed, IsolationSeed::Head);
    assert_eq!(iso.land, IsolationLand::Manual);
    assert_eq!(iso.on_conflict, IsolationOnConflict::Resolver);
    assert_eq!(iso.cleanup, IsolationCleanup::Keep);
    assert_eq!(iso.commit_message, "task {task_id}: {title}");
}

#[test]
fn unknown_isolation_values_are_rejected() {
    for bad in [
        "mode: sometimes",
        "seed: dirty",
        "land: auto",
        "on_conflict: force",
        "cleanup: never",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let config = write_config(
            &dir,
            &format!(
                "columns:\n- name: To Do\n  id: todo\norchestration:\n  isolation:\n    {bad}\n"
            ),
        );
        let err = format!("{}", config.load().unwrap_err());
        assert!(
            err.contains("orchestration.isolation."),
            "{bad} must be rejected with a pointer at the key: {err}"
        );
    }
}

#[test]
fn isolation_must_be_a_mapping_with_string_free_form_keys() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_config(
        &dir,
        "columns:\n- name: To Do\n  id: todo\norchestration:\n  isolation: 5\n",
    );
    let err = format!("{}", config.load().unwrap_err());
    assert!(err.contains("must be a mapping"), "{err}");

    let dir = tempfile::tempdir().unwrap();
    let config = write_config(
        &dir,
        "columns:\n- name: To Do\n  id: todo\norchestration:\n  isolation:\n    branch_prefix: [wip]\n",
    );
    let err = format!("{}", config.load().unwrap_err());
    assert!(err.contains("branch_prefix must be a string"), "{err}");
}

#[test]
fn executor_pools_parse_both_candidate_spellings() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_config(
        &dir,
        "columns:\n- name: To Do\n  id: todo\norchestration:\n  executors:\n    middle:\n      - backend: claude\n        model: opus\n        effort: high\n      - opencode/openai/gpt-5.5\n    cheap:\n      - claude/haiku\n",
    );
    let orch = config.get_orchestration().unwrap();
    assert_eq!(orch.executors.middle.len(), 2);
    assert_eq!(
        orch.executors.middle[0],
        kanban4ai::core::config::RoleCandidate {
            backend: Some("claude".into()),
            model: Some("opus".into()),
            effort: Some("high".into()),
            agent: None,
        }
    );
    assert_eq!(orch.executors.middle[1].label(), "opencode/openai/gpt-5.5");
    assert_eq!(orch.executors.cheap.len(), 1);
    assert_eq!(orch.executors.cheap[0].label(), "claude/haiku");
    // Defaults survive a partial block.
    assert_eq!(orch.executors.thresholds.week_percent, 5.0);
    assert_eq!(orch.executors.thresholds.five_hour_percent, 15.0);
    assert_eq!(orch.executors.ask_grace_secs, 60);
}

#[test]
fn executor_pools_reject_more_than_three_entries() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_config(
        &dir,
        "columns:\n- name: To Do\n  id: todo\norchestration:\n  executors:\n    cheap:\n      - claude/haiku\n      - claude/opus\n      - codex/gpt-5.5\n      - codex/gpt-5.6\n",
    );
    let err = format!("{}", config.load().unwrap_err());
    assert!(err.contains("at most 3"), "{err}");
}

#[test]
fn executor_pools_warn_on_unknown_backend() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_config(
        &dir,
        "columns:\n- name: To Do\n  id: todo\norchestration:\n  executors:\n    cheap:\n      - nosuchbackend/model-x\n",
    );
    let board = config.load().unwrap();
    let warnings = config.warnings();
    assert!(
        warnings
            .iter()
            .any(|warning| warning.contains("nosuchbackend")),
        "unknown backend must warn: {warnings:?}"
    );
    // The entry still round-trips in the typed view (same policy as roles).
    let orch = OrchestrationSettings::from_mapping(&board.orchestration);
    assert_eq!(orch.executors.cheap.len(), 1);
}

#[test]
fn executor_pool_thresholds_must_be_percentages() {
    for bad in ["-1", "101"] {
        let dir = tempfile::tempdir().unwrap();
        let config = write_config(
            &dir,
            &format!(
                "columns:\n- name: To Do\n  id: todo\norchestration:\n  executors:\n    thresholds:\n      week_percent: {bad}\n"
            ),
        );
        let err = format!("{}", config.load().unwrap_err());
        assert!(
            err.contains("week_percent must be 0..=100"),
            "{bad} must be rejected: {err}"
        );
    }
}

#[test]
fn executor_pool_ask_grace_must_not_be_negative() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_config(
        &dir,
        "columns:\n- name: To Do\n  id: todo\norchestration:\n  executors:\n    ask_grace_secs: -5\n",
    );
    let err = format!("{}", config.load().unwrap_err());
    assert!(err.contains("ask_grace_secs"), "{err}");
}

#[test]
fn executor_pools_defaults_when_block_is_absent() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_config(&dir, "columns:\n- name: To Do\n  id: todo\n");
    let orch = config.get_orchestration().unwrap();
    assert!(orch.executors.middle.is_empty());
    assert!(orch.executors.cheap.is_empty());
    assert_eq!(orch.executors.thresholds.week_percent, 5.0);
    assert_eq!(orch.executors.ask_grace_secs, 60);
}

#[test]
fn executor_pools_round_trip_preserves_unknown_keys_and_effort() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".kanban/config.yaml");
    let config = write_config(
        &dir,
        "columns:\n- name: To Do\n  id: todo\norchestration:\n  executors:\n    cheap:\n      - backend: claude\n        model: haiku\n        effort: max\n        agent: builder\n    custom_note: keep-me\n",
    );
    let loaded = config.load().unwrap();
    // A save must not lose the unknown key or the per-candidate effort.
    config.save(&loaded).unwrap();
    let _ = &config;
    let raw = fs::read_to_string(&path).unwrap();
    assert!(raw.contains("custom_note: keep-me"), "{raw}");
    assert!(raw.contains("effort: max"), "{raw}");
    assert!(raw.contains("agent: builder"), "{raw}");
}

// ---------------------------------------------------------------------------
// Global configs: per-group inheritance from `<store>/config.yaml`.
// ---------------------------------------------------------------------------

/// A board inside a store layout (`<store>/projects/demo`), so `Config::new`
/// finds `<store>/config.yaml` on its own.
fn store_board(project: &str, global: Option<&str>) -> (tempfile::TempDir, Config) {
    let store = tempfile::tempdir().unwrap();
    let data_root = store.path().join("projects").join("demo");
    fs::create_dir_all(data_root.join(".kanban")).unwrap();
    fs::write(data_root.join(".kanban/config.yaml"), project).unwrap();
    if let Some(global) = global {
        fs::write(store.path().join("config.yaml"), global).unwrap();
    }
    let config = Config::new(&data_root);
    (store, config)
}

#[test]
fn runner_precedence_and_legacy_inheritance() {
    use kanban4ai::core::config::Runner;
    let global = "runner:\n  default: server\n  auto_order: [mobile, here]\n";
    for (project, expected) in [
        ("", Runner::Server),
        ("runner:\n  default: laptop\n", Runner::Laptop),
        (
            "runner:\n  default: mobile\ninherit:\n  placement: true\n",
            Runner::Server,
        ),
        (
            "runner:\n  default: here\ninherit:\n  placement: false\n",
            Runner::Here,
        ),
    ] {
        let (_store, config) = store_board(project, Some(global));
        let effective = config.load().unwrap();
        assert_eq!(effective.runner_for(None), expected);
        assert_eq!(effective.runner_for(Some(Runner::Auto)), Runner::Auto);
        assert_eq!(effective.runner_for(Some(Runner::Mobile)), Runner::Mobile);
        if expected == Runner::Server {
            assert_eq!(
                effective.runner_auto_order(),
                [Runner::Mobile, Runner::Here]
            );
        }
    }
}

#[test]
fn invalid_runner_order_is_rejected_and_invalid_global_falls_back() {
    use kanban4ai::core::config::Runner;
    for value in ["[]", "[auto]", "[unknown]", "server", "[3]"] {
        let (_store, config) = store_board(
            &format!("runner:\n  auto_order: {value}\ninherit:\n  placement: false\n"),
            None,
        );
        assert!(config.load().is_err(), "{value}");
    }
    let (_store, config) = store_board("", Some("runner:\n  default: unknown\n"));
    assert_eq!(config.load().unwrap().runner_for(None), Runner::Auto);
}

const GLOBAL_GROUPS: &str = r#"tui:
  escape_to_projects: true
  task_sort: updated_at_desc
  hide_kanban_messages: true
auto_launch:
  default_agent: claude
agents:
  claude:
    model: opus
orchestration:
  max_running_total: 7
  subagents: {policy: forbidden, helper_model: executor_cheap, max_parallel_per_parent: 2, max_depth: 4, max_children: 9}
  auto_restart:
    enabled: false
  designer:
    enabled: true
    backend: codex
  reviewer:
    enabled: true
    max_rounds: 9
  executors:
    cheap: [claude/haiku]
"#;

fn all_inherit(value: bool) -> String {
    format!(
        "inherit:\n  agent: {value}\n  limits: {value}\n  common: {value}\n  task_sort: {value}\n  \
         designer: {value}\n  reviewer: {value}\n  executor: {value}\n  placement: {value}\n  subagents: {value}\n"
    )
}

#[test]
fn store_board_finds_the_global_config_and_in_place_boards_do_not() {
    let (store, config) = store_board("", None);
    assert_eq!(
        config.global_file(),
        Some(store.path().join("config.yaml").as_path())
    );
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(Config::new(dir.path()).global_file(), None);
}

#[test]
fn inherited_groups_take_every_value_from_the_global_config() {
    let (_store, config) = store_board(&all_inherit(true), Some(GLOBAL_GROUPS));
    let effective = config.load().unwrap();
    assert_eq!(effective.tui["task_sort"].as_str(), Some("updated_at_desc"));
    assert_eq!(effective.tui["hide_kanban_messages"].as_bool(), Some(true));
    assert_eq!(
        effective.auto_launch["default_agent"].as_str(),
        Some("claude")
    );
    assert_eq!(effective.agents["claude"]["model"].as_str(), Some("opus"));
    // Missing per-backend keys still come from the built-in defaults.
    assert_eq!(
        effective.agents["claude"]["command"].as_str(),
        Some("claude")
    );
    let orch = config.get_orchestration().unwrap();
    assert_eq!(orch.max_running_total, 7);
    assert_eq!(orch.subagents.max_children, Some(9));
    assert_eq!(effective.agent_role(), AgentRole::Executor);
    assert_eq!(effective.subagent_model(), SpawnHelperModel::ExecutorCheap);
    assert_eq!(orch.subagents.max_parallel_per_parent, 2);
    assert_eq!(orch.subagents.max_depth, 4);
    assert_eq!(orch.max_running_per_role.get("executor"), Some(&3));
    assert!(!orch.auto_restart_enabled);
    assert_eq!(orch.auto_restart_delays_minutes, vec![1, 30, 270]);
    assert!(orch.designer.enabled);
    assert_eq!(orch.designer.backend.as_deref(), Some("codex"));
    assert!(orch.reviewer.enabled);
    assert_eq!(orch.reviewer.max_rounds, 9);
    assert_eq!(orch.executors.cheap[0].label(), "claude/haiku");
    // Project-only settings never inherit.
    assert_eq!(effective.tui["name"].as_str(), Some("Kanban"));
    assert!(config.inherit_flags().unwrap().get(InheritGroup::Designer));
}

#[test]
fn explicit_subagent_inheritance_overrides_legacy_child_limit_inheritance() {
    let global = "orchestration:\n  subagents: {max_children: 8, max_parallel_per_parent: 2}\n";
    for (flags, children, parallel) in [
        ("limits: true, subagents: false", 0, 1),
        ("limits: false, subagents: true", 8, 2),
        ("limits: true, fan_out: false", 8, 1),
        ("limits: false, fan_out: true", 0, 1),
    ] {
        let project = format!(
            "inherit: {{{flags}}}\norchestration:\n  spawn: {{max_children: 0}}\n  subagents: {{max_parallel_per_parent: 1}}\n"
        );
        let (_store, config) = store_board(&project, Some(global));
        let settings = config.get_orchestration().unwrap().subagents;
        assert_eq!(settings.max_children, Some(children), "{flags}");
        assert_eq!(settings.max_parallel_per_parent, parallel, "{flags}");
    }
}

#[test]
fn subagent_crash_restart_keys_default_and_validate() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_config(&dir, "columns:\n- name: Only\n  id: only\n");
    let settings = config.get_orchestration().unwrap().subagents;
    assert_eq!(settings.crash_restarts, 1);
    assert_eq!(settings.restart_delay_secs, 10);

    let dir = tempfile::tempdir().unwrap();
    let config = write_config(
        &dir,
        "columns:\n- name: Only\n  id: only\norchestration:\n  subagents:\n    \
         crash_restarts: 0\n    restart_delay_secs: 0\n",
    );
    let settings = config.get_orchestration().unwrap().subagents;
    assert_eq!(settings.crash_restarts, 0);
    assert_eq!(settings.restart_delay_secs, 0);

    let dir = tempfile::tempdir().unwrap();
    let config = write_config(
        &dir,
        "columns:\n- name: Only\n  id: only\norchestration:\n  subagents:\n    \
         restart_delay_secs: -1\n",
    );
    assert!(config.load().is_err());

    // Bounded, so a huge delay cannot overflow the restart timestamp.
    for (delay, ok) in [(1800, true), (1801, false), (i64::MAX, false)] {
        let dir = tempfile::tempdir().unwrap();
        let config = write_config(
            &dir,
            &format!(
                "columns:\n- name: Only\n  id: only\norchestration:\n  subagents:\n    \
                 restart_delay_secs: {delay}\n"
            ),
        );
        assert_eq!(config.load().is_ok(), ok, "restart_delay_secs: {delay}");
    }
}

#[test]
fn invalid_global_subagent_section_uses_defaults() {
    let (_store, config) = store_board(
        "inherit: {subagents: true}\n",
        Some("orchestration: {subagents: invalid}\n"),
    );
    let settings = config.get_orchestration().unwrap().subagents;
    assert_eq!(settings.max_parallel_per_parent, 3);
    assert_eq!(settings.max_children, Some(4));
}

#[test]
fn unchecked_groups_keep_the_project_values() {
    let project = format!(
        "tui:\n  task_sort: task_number_desc\norchestration:\n  max_running_total: 2\n  \
         designer:\n    enabled: false\n{}",
        all_inherit(false)
    );
    let (_store, config) = store_board(&project, Some(GLOBAL_GROUPS));
    let effective = config.load().unwrap();
    assert_eq!(
        effective.tui["task_sort"].as_str(),
        Some("task_number_desc")
    );
    assert_eq!(
        effective.auto_launch["default_agent"].as_str(),
        Some("opencode")
    );
    let orch = config.get_orchestration().unwrap();
    assert_eq!(orch.max_running_total, 2);
    assert!(!orch.designer.enabled);
}

#[test]
fn a_missing_group_key_in_an_inherit_section_means_inherit() {
    let project = "orchestration:\n  max_running_total: 2\ninherit:\n  limits: false\n";
    let (_store, config) = store_board(project, Some(GLOBAL_GROUPS));
    let flags = config.inherit_flags().unwrap();
    assert!(!flags.get(InheritGroup::Limits));
    assert!(flags.get(InheritGroup::Designer));
    let orch = config.get_orchestration().unwrap();
    assert_eq!(orch.max_running_total, 2);
    assert!(orch.designer.enabled);
}

#[test]
fn legacy_boards_without_markers_inherit_only_the_groups_they_omit() {
    // Written before global configs: no `inherit:` section. Every group the
    // file sets stays the project's; the omitted task sort follows global.
    let project = "tui:\n  hide_kanban_messages: false\nauto_launch:\n  enabled: false\n\
                   orchestration:\n  queue_enabled: true\n  designer:\n    enabled: false\n";
    let (_store, config) = store_board(project, Some(GLOBAL_GROUPS));
    let flags = config.inherit_flags().unwrap();
    for group in [
        InheritGroup::Agent,
        InheritGroup::Limits,
        InheritGroup::Common,
        InheritGroup::Designer,
    ] {
        assert!(!flags.get(group), "{group:?} is defined by the board");
    }
    for group in [
        InheritGroup::TaskSort,
        InheritGroup::Reviewer,
        InheritGroup::Executor,
    ] {
        assert!(flags.get(group), "{group:?} is omitted by the board");
    }
    let effective = config.load().unwrap();
    assert_eq!(effective.tui["task_sort"].as_str(), Some("updated_at_desc"));
    assert_eq!(effective.tui["hide_kanban_messages"].as_bool(), Some(false));
    assert!(!config.get_orchestration().unwrap().designer.enabled);
}

#[test]
fn a_full_legacy_board_is_unchanged_by_a_global_config() {
    // Every board written before this feature carries every section.
    let mut legacy: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(kanban4ai::core::config::DEFAULT_CONFIG_YAML).unwrap();
    legacy.as_mapping_mut().unwrap().remove("inherit");
    let project = serde_yaml_ng::to_string(&legacy).unwrap();
    let (_store, config) = store_board(&project, Some(GLOBAL_GROUPS));
    assert_eq!(config.inherit_flags().unwrap(), InheritFlags::all(false));
    let raw = config.load_raw().unwrap();
    let effective = config.load().unwrap();
    assert_eq!(
        serde_yaml_ng::to_string(&effective).unwrap(),
        serde_yaml_ng::to_string(&raw).unwrap()
    );
}

#[test]
fn new_boards_inherit_every_group() {
    let store = tempfile::tempdir().unwrap();
    fs::write(store.path().join("config.yaml"), GLOBAL_GROUPS).unwrap();
    let config = Config::new(store.path().join("projects").join("fresh"));
    config.init().unwrap();
    assert_eq!(config.inherit_flags().unwrap(), InheritFlags::all(true));
    assert!(config.get_orchestration().unwrap().designer.enabled);
}

#[test]
fn an_invalid_global_group_falls_back_to_defaults_with_a_warning() {
    let global =
        "orchestration:\n  max_running_total: 5\n  reviewer:\n    on_changes_requested: bogus\n";
    let (_store, config) = store_board(&all_inherit(true), Some(global));
    let orch = config.get_orchestration().unwrap();
    assert_eq!(
        orch.reviewer.on_changes_requested,
        OnChangesRequested::InProgress
    );
    assert!(!orch.reviewer.enabled);
    // The valid groups still inherit.
    assert_eq!(orch.max_running_total, 5);
    assert!(
        config
            .warnings()
            .iter()
            .any(|warning| warning.contains("global reviewer settings are invalid")),
        "{:?}",
        config.warnings()
    );
}

#[test]
fn an_unparseable_global_file_never_breaks_the_board() {
    let (_store, config) = store_board(&all_inherit(true), Some("tui: [not, a, mapping"));
    let orch = config.get_orchestration().unwrap();
    assert_eq!(orch.max_running_total, 3);
    assert!(
        config
            .warnings()
            .iter()
            .any(|warning| warning.contains("global config")),
        "{:?}",
        config.warnings()
    );
}

#[test]
fn saving_the_raw_config_never_bakes_in_global_values() {
    let project = format!(
        "orchestration:\n  max_running_total: 2\n{}",
        all_inherit(true)
    );
    let (_store, config) = store_board(&project, Some(GLOBAL_GROUPS));
    assert_eq!(config.get_orchestration().unwrap().max_running_total, 7);
    let mut raw = config.load_raw().unwrap();
    raw.tui.insert("theme".into(), "dark".into());
    config.save(&raw).unwrap();
    let on_disk = fs::read_to_string(&config.config_file).unwrap();
    assert!(on_disk.contains("max_running_total: 2"), "{on_disk}");
    assert!(!on_disk.contains("updated_at_desc"), "{on_disk}");
    assert!(on_disk.contains("inherit:"), "{on_disk}");
    // Unticking later restores the dormant project value.
    let mut raw = config.load_raw().unwrap();
    raw.inherit = InheritFlags::all(false).to_mapping();
    config.save(&raw).unwrap();
    assert_eq!(config.get_orchestration().unwrap().max_running_total, 2);
}

#[test]
fn a_changed_global_file_invalidates_the_cached_effective_config() {
    let (store, config) = store_board(
        &all_inherit(true),
        Some("orchestration:\n  max_running_total: 4\n"),
    );
    assert_eq!(config.get_orchestration().unwrap().max_running_total, 4);
    let path = store.path().join("config.yaml");
    fs::write(&path, "orchestration:\n  max_running_total: 6\n").unwrap();
    // Force a distinct mtime regardless of filesystem timestamp granularity.
    let file = fs::File::options().write(true).open(&path).unwrap();
    file.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(5))
        .unwrap();
    assert_eq!(config.get_orchestration().unwrap().max_running_total, 6);
}

#[test]
fn global_group_sections_round_trip_and_unknown_keys_survive() {
    let store = tempfile::tempdir().unwrap();
    let projects = kanban4ai::core::project::ProjectStore::at(store.path());
    fs::write(
        projects.global_config_path(),
        format!("{GLOBAL_GROUPS}future:\n  keep: me\n"),
    )
    .unwrap();
    let mut global = projects.load_global_config().unwrap();
    let mut board = global.board_sections();
    board
        .orchestration
        .insert("max_running_total".into(), 11.into());
    global.store_board_sections(&board);
    projects.save_global_config(&global).unwrap();
    let saved = fs::read_to_string(projects.global_config_path()).unwrap();
    assert!(saved.contains("keep: me"), "{saved}");
    assert!(saved.contains("escape_to_projects: true"), "{saved}");
    let reloaded = projects.load_global_config().unwrap();
    assert_eq!(
        reloaded.orchestration["max_running_total"].as_i64(),
        Some(11)
    );
    assert_eq!(reloaded.tui["task_sort"].as_str(), Some("updated_at_desc"));
}

#[test]
fn permission_defaults_and_custom_presets_follow_agent_inheritance() {
    let global = "auto_launch:\n  default_permission: audit\nagents:\n  claude:\n    permissions:\n      audit: [--permission-mode, plan]\n";
    let (_store, config) = store_board(&all_inherit(true), Some(global));
    let effective = config.load().unwrap();
    assert_eq!(effective.default_permission().as_deref(), Some("audit"));
    assert_eq!(
        effective.permission_names(),
        ["readonly", "edits", "full", "audit"]
    );
    assert_eq!(
        effective
            .configured_permission_args("claude", "audit")
            .unwrap()
            .unwrap(),
        ["--permission-mode", "plan"]
    );
}

#[test]
fn detail_tab_defaults_to_thread_and_projects_inherit_or_override_it() {
    // Built-in default: the thread, for a board that never mentions it.
    let (_store, config) = store_board("", None);
    assert_eq!(
        config.load().unwrap().tui["detail_tab"].as_str(),
        Some("thread")
    );

    // A project follows the global value, with or without an inherit section.
    let global = "tui:\n  detail_tab: diff\n";
    for project in ["", "inherit:\n  task_sort: false\n"] {
        let (_store, config) = store_board(project, Some(global));
        assert_eq!(
            config.load().unwrap().tui["detail_tab"].as_str(),
            Some("diff"),
            "{project:?}"
        );
    }

    // Unticked, the project's own value wins.
    let (_store, config) = store_board(
        "tui:\n  detail_tab: thread\ninherit:\n  detail_tab: false\n",
        Some(global),
    );
    assert_eq!(
        config.load().unwrap().tui["detail_tab"].as_str(),
        Some("thread")
    );
}
