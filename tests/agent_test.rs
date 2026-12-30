mod common;

use std::fs;

use kanban4ai::agent::{
    build_agent_prompt, build_launch_plan, build_resume_prompt, cached_opencode_catalog,
    load_pi_catalog, load_pi_catalog_from_dir, parse_codex_models_json, parse_grok_models_cache,
    parse_grok_models_text, parse_kimi_config_models, parse_omp_models_json,
    parse_opencode_agent_list, parse_opencode_models_verbose, parse_pi_builtin_catalog,
    parse_pi_models_json, parse_pi_models_store, pi_builtin_data_dir, recent_models,
    record_recent_model, sort_efforts, sort_opencode_models,
};
use kanban4ai::core::context::ContextManager;
use kanban4ai::core::decision::{DecisionStatus, DecisionStore, NewDecision};
use kanban4ai::core::models::{
    MessageKind, MessageRole, Role, RunPhase, Task, TaskKind, TaskStatus,
};
use kanban4ai::core::operations::Operations;
use kanban4ai::core::project::{ProjectStore, Roots};
use kanban4ai::core::provenance::{self, InputManifest};
use kanban4ai::core::session::SessionManager;
use kanban4ai::core::storage::{NewTask, Storage};
use kanban4ai::core::thread::ThreadManager;

#[test]
fn opencode_launch_plan_uses_task_overrides_and_prompt_contract() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path());
    storage.init_board().unwrap();
    write_agent_config(
        dir.path(),
        r#"auto_launch:
  enabled: true
  use_tmux: false
  terminal_fallback: true
  auto_complete_on_exit: false
  default_agent: opencode
notifications:
  enabled: false
agents:
  opencode:
    command: /bin/echo
    model: default-model
    agent: default-agent
    extra_args:
    - --debug
"#,
    );
    let task = storage
        .create_task(NewTask {
            title: "Implement launcher".into(),
            description: "Wire phase 3".into(),
            ai_model: Some("task-model".into()),
            agent_backend: Some("opencode".into()),
            agent_name: Some("hephaestus".into()),
            interactive: true,
            ..Default::default()
        })
        .unwrap();

    let plan = build_launch_plan(dir.path(), &task, "ses-opencode-test", false).unwrap();

    assert_eq!(plan.backend, "opencode");
    assert_eq!(plan.command, "/bin/echo");
    // `run --format json` enables the machine transcript, then configured
    // extra_args (`--debug`) follow.
    assert!(plan.args.starts_with(&[
        "run".to_string(),
        "--format".to_string(),
        "json".to_string(),
        "--debug".to_string(),
    ]));
    assert!(has_arg_pair(&plan.args, "--format", "json"));
    assert!(plan.transcript_file.is_some());
    assert!(has_arg_pair(&plan.args, "--model", "task-model"));
    // The requested name stays in args; the registered form is resolved at
    // run time inside the wrapper script (see LaunchPlan::resolve_agent).
    assert!(has_arg_pair(&plan.args, "--agent", "hephaestus"));
    assert_eq!(plan.resolve_agent.as_deref(), Some("hephaestus"));
    assert!(has_arg_pair(
        &plan.args,
        "--title",
        "TASK-001: Implement launcher"
    ));
    assert!(
        !plan.args.iter().any(|arg| arg == &plan.prompt),
        "prompt body must not be placed on argv"
    );
    assert_eq!(
        plan.prompt_file.as_ref(),
        Some(&plan.log_file.with_file_name("ses-opencode-test.prompt.txt"))
    );
    assert_eq!(
        std::fs::read_to_string(plan.prompt_file.as_ref().unwrap()).unwrap(),
        plan.prompt
    );
    assert!(
        plan.prompt
            .contains("KANBAN_SESSION is set to ses-opencode-test")
    );
    assert!(plan.prompt.contains(&format!(
        "copy it to {}/",
        dir.path()
            .canonicalize()
            .unwrap()
            .join(".kanban/backups/TASK-001")
            .display()
    )));
    assert!(plan.prompt.contains("KANBAN_CMD is set"));
    assert!(
        plan.prompt
            .contains("\"$KANBAN_CMD\" done TASK-001 --session ses-opencode-test --agent")
    );
    assert!(plan.prompt.contains(
        "\"$KANBAN_CMD\" ask TASK-001 <question> --agent --wait --session ses-opencode-test"
    ));
    assert!(plan.prompt.contains(
        "\"$KANBAN_CMD\" detach TASK-001 --session ses-opencode-test --eta <expected-seconds> \
         --note <what you wait for> -- <command> [args...]"
    ));
    assert!(plan.prompt.contains(
        "\"$KANBAN_CMD\" waiting TASK-001 --session ses-opencode-test --eta <expected-seconds> \
         --note <what you wait for>"
    ));
    assert!(
        plan.prompt
            .contains("never start it as a plain shell background job")
    );
}

/// With the board in the store, board files (log, transcript, prompt paths)
/// hang off the data root while the agent is told to work in the code folder.
/// Every `.kanban` path the agent is handed must be absolute — a relative one
/// would resolve against its cwd and write into the user's repo.
#[test]
fn launch_plan_splits_board_files_from_the_agent_work_folder() {
    let data_root = tempfile::tempdir().unwrap();
    let work_path = tempfile::tempdir().unwrap();
    let storage = Storage::new(data_root.path());
    storage.init_board().unwrap();
    write_agent_config(
        data_root.path(),
        r#"auto_launch:
  enabled: true
  use_tmux: false
notifications:
  enabled: false
agents:
  opencode:
    command: /bin/echo
"#,
    );
    let task = storage.create_task(NewTask::titled("Split roots")).unwrap();

    let roots = Roots::new(data_root.path(), work_path.path(), Some("split"));
    let plan = build_launch_plan(roots, &task, "ses-split", false).unwrap();

    let board = data_root.path().canonicalize().unwrap().join(".kanban");
    assert!(plan.log_file.starts_with(data_root.path().join(".kanban")));
    assert!(
        plan.transcript_file
            .as_ref()
            .is_some_and(|file| file.starts_with(data_root.path().join(".kanban")))
    );
    assert!(plan.prompt.contains(&format!(
        "working in project: {}",
        work_path.path().display()
    )));
    assert!(plan.prompt.contains(&format!(
        "copy it to {}/",
        board.join("backups").join(&task.id).display()
    )));
    assert!(
        plan.prompt.contains(
            &board
                .join("detached")
                .join("<task>-<stamp>.log")
                .display()
                .to_string()
        )
    );
    // The prompt-contract guard: no bare `.kanban/…` instruction survives.
    for line in plan.prompt.lines().filter(|line| line.contains(".kanban")) {
        assert!(
            line.contains(&board.display().to_string()),
            "prompt line points at a relative board path: {line}"
        );
    }
}

#[test]
fn prompt_nudges_suggestions_and_ask_form_for_plain_tasks() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path());
    storage.init_board().unwrap();
    // A plain (non-interactive) task: the guidance must be present anyway.
    let task = storage
        .create_task(NewTask {
            title: "Plain task".into(),
            description: "Do the thing".into(),
            ..Default::default()
        })
        .unwrap();

    let prompt = build_agent_prompt(dir.path(), &task, "ses-plain", false, Role::Executor).unwrap();

    assert!(prompt.contains("\"$KANBAN_CMD\" suggest TASK-001 <idea>"));
    // Board paths are absolute: the agent's cwd is the code folder.
    let form_file = dir
        .path()
        .canonicalize()
        .unwrap()
        .join(".kanban/forms/TASK-001.ask.yaml");
    assert!(prompt.contains(&format!(
        "\"$KANBAN_CMD\" ask-form TASK-001 --file {} --agent --session ses-plain",
        form_file.display()
    )));
    assert!(prompt.contains(&format!("Write {} then submit it", form_file.display())));
    assert!(prompt.contains("Schema and examples: \"$KANBAN_CMD\" ask-form --help."));
    assert!(!prompt.contains("- prompt: <question text>"));
    assert!(prompt.contains("Role: executor"), "{prompt}");
    assert!(prompt.contains("Never move a task to Done"));
    assert!(prompt.contains("lands the task in Review or starts bot review"));
}

#[test]
fn designer_prompt_plans_and_forbids_implementation() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path());
    storage.init_board().unwrap();
    let mut task = storage
        .create_task(NewTask {
            title: "Add login".into(),
            description: "Users should sign in with OAuth".into(),
            ..Default::default()
        })
        .unwrap();
    task.run_phase = Some(RunPhase::Design);
    storage.save_task(&task).unwrap();

    let prompt =
        build_agent_prompt(dir.path(), &task, "ses-design", false, Role::Designer).unwrap();

    assert!(prompt.contains("DESIGNER"), "{prompt}");
    assert!(prompt.contains("Role: designer"), "{prompt}");
    assert!(prompt.contains("plan, not to implement"), "{prompt}");
    assert!(prompt.contains("Do not implement the task"));
    assert!(prompt.contains("Do not move the task between columns"));
    assert!(prompt.contains("Do not move this task out of In Progress"));
    assert!(prompt.contains("Finish the design phase only"));
    assert!(prompt.contains("\"$KANBAN_CMD\" context TASK-001 <text> --source agent"));
    assert!(prompt.contains("\"$KANBAN_CMD\" done TASK-001 --session ses-design --agent"));
    assert!(prompt.contains("Users should sign in with OAuth"));
    assert!(
        !prompt.contains("Before editing an existing file"),
        "designer must not be told to edit files:\n{prompt}"
    );
}

#[test]
fn reviewer_prompt_requires_verdict_and_forbids_done() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path());
    storage.init_board().unwrap();
    let mut task = storage
        .create_task(NewTask {
            title: "Add login".into(),
            description: "Users should sign in with OAuth".into(),
            ..Default::default()
        })
        .unwrap();
    task.run_phase = Some(RunPhase::Review);
    storage.save_task(&task).unwrap();

    let prompt =
        build_agent_prompt(dir.path(), &task, "ses-review", false, Role::Reviewer).unwrap();

    assert!(prompt.contains("REVIEWER"), "{prompt}");
    assert!(prompt.contains("Role: reviewer"), "{prompt}");
    assert!(prompt.contains("AGENTS.md"));
    assert!(prompt.contains("CLAUDE.md"));
    assert!(prompt.contains("thread"));
    assert!(
        prompt.contains("\"$KANBAN_CMD\" verdict TASK-001 --approve --session ses-review --agent")
    );
    assert!(prompt.contains("\"$KANBAN_CMD\" verdict TASK-001 --changes"));
    assert!(prompt.contains("Never call done"));
    assert!(prompt.contains("Do not implement fixes"));
    assert!(prompt.contains("Your only exit is kanban verdict"));
    assert!(prompt.contains("Users should sign in with OAuth"));
    assert!(
        !prompt.contains("When implementation and verification are complete"),
        "reviewer must not be given the executor done contract:\n{prompt}"
    );
}

#[test]
fn every_role_can_ask_for_clarification_and_interactive_tasks_can_wait() {
    // Given an interactive task launched under every role contract.
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path());
    storage.init_board().unwrap();
    let task = storage
        .create_task(NewTask {
            title: "Clarify requirements".into(),
            interactive: true,
            ..Default::default()
        })
        .unwrap();

    // When each role prompt is built.
    for role in [Role::Executor, Role::Designer, Role::Reviewer] {
        let prompt = build_agent_prompt(dir.path(), &task, "ses-questions", false, role).unwrap();

        // Then both structured questions and blocking interactive waits are available.
        assert!(
            prompt.contains("\"$KANBAN_CMD\" ask-form TASK-001"),
            "missing ask-form for {role:?}"
        );
        assert!(
            prompt.contains(
                "\"$KANBAN_CMD\" ask TASK-001 <question> --agent --wait --session ses-questions"
            ),
            "missing interactive wait for {role:?}"
        );
    }
}

#[test]
fn silence_mode_prompt_forbids_questions_for_every_role() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path());
    storage.init_board().unwrap();
    let task = storage
        .create_task(NewTask {
            title: "Decide yourself".into(),
            silence: true,
            interactive: true,
            ..Default::default()
        })
        .unwrap();

    for role in [
        Role::Executor,
        Role::Designer,
        Role::Reviewer,
        Role::Orchestrator,
    ] {
        let prompt = build_agent_prompt(dir.path(), &task, "ses-silence", false, role).unwrap();
        assert!(
            prompt.contains("Silence mode (mandatory)"),
            "missing silence rule for {role:?}:\n{prompt}"
        );
        assert!(prompt.contains("\"$KANBAN_CMD\" suggest TASK-001"));
        assert!(
            !prompt.contains("<question>"),
            "silence prompt still invites a question for {role:?}:\n{prompt}"
        );
        assert!(
            !prompt.contains("ask-form TASK-001"),
            "silence prompt still invites ask-form for {role:?}:\n{prompt}"
        );
        assert!(
            !prompt.contains("--wait"),
            "interactive wait must not override silence for {role:?}"
        );
    }
}

#[test]
fn every_role_prompt_names_decision_commands_before_work() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path());
    storage.init_board().unwrap();
    let task = storage
        .create_task(NewTask {
            title: "Follow the rules".into(),
            ..Default::default()
        })
        .unwrap();
    // A readable empty index is one line. Agents must not spend a round on
    // `decision index` before work.
    for role in [
        Role::Executor,
        Role::Designer,
        Role::Reviewer,
        Role::Orchestrator,
        Role::Promptmaxer,
    ] {
        let prompt = build_agent_prompt(dir.path(), &task, "ses-dec", false, role).unwrap();
        assert!(
            prompt.contains("Project decisions: none on this board. Do not run decision index."),
            "{role:?}\n{prompt}"
        );
        assert!(
            !prompt.contains("decision list --all --tag <tag>"),
            "empty index still asks for list/show: {role:?}"
        );
        assert!(!prompt.contains("decision show <D-ID>"), "{role:?}");
        assert!(
            !prompt.contains("Stale active"),
            "empty index still carries the stale ritual: {role:?}"
        );
    }

    DecisionStore::new(dir.path())
        .create(NewDecision {
            title: "Lock before writes".into(),
            summary: "Hold the board lock".into(),
            body: "Hold the board lock for read-modify-write cycles.".into(),
            reason: "atomicity".into(),
            status: DecisionStatus::Active,
            tags: vec!["storage".into()],
        })
        .unwrap();
    for role in [
        Role::Executor,
        Role::Designer,
        Role::Reviewer,
        Role::Orchestrator,
        Role::Promptmaxer,
    ] {
        let prompt = build_agent_prompt(dir.path(), &task, "ses-dec", false, role).unwrap();
        assert!(prompt.contains("- storage —"), "{role:?}\n{prompt}");
        assert!(prompt.contains("do not run decision index"), "{role:?}");
        assert!(
            prompt.contains("decision list --all --tag <tag>"),
            "{role:?}"
        );
        assert!(prompt.contains("decision show <D-ID>"), "{role:?}");
        assert!(
            prompt.contains("Stale active: do not use it until the human confirms"),
            "non-silence stale ask missing for {role:?}:\n{prompt}"
        );
        assert!(
            !prompt.contains("status: active"),
            "decision body in {role:?}"
        );
        assert!(
            !prompt.contains("none on this board"),
            "active index still claims the board is empty: {role:?}"
        );
    }

    let mut silent = task.clone();
    silent.silence = true;
    for role in [
        Role::Executor,
        Role::Designer,
        Role::Reviewer,
        Role::Orchestrator,
        Role::Promptmaxer,
    ] {
        let prompt = build_agent_prompt(dir.path(), &silent, "ses-dec", false, role).unwrap();
        assert!(
            prompt.contains("\"$KANBAN_CMD\" suggest TASK-001 <what you skipped>"),
            "silence stale skip missing for {role:?}:\n{prompt}"
        );
        assert!(
            !prompt.contains("until the human confirms"),
            "silence prompt asks about a stale rule for {role:?}"
        );
    }

    let resume =
        build_resume_prompt(dir.path(), &task, "ses-next", "ses-dec", Role::Executor).unwrap();
    assert!(resume.contains("- storage —"), "{resume}");
    assert!(resume.contains("do not run decision index"), "{resume}");
    assert!(resume.contains("decision show <D-ID>"), "{resume}");
    assert!(resume.contains("until the human confirms"), "{resume}");
}

#[test]
fn readonly_task_prompt_forbids_project_writes_but_allows_board_output() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path());
    storage.init_board().unwrap();
    let task = storage
        .create_task(NewTask {
            title: "Investigate only".into(),
            permission: Some("readonly".into()),
            ..Default::default()
        })
        .unwrap();

    let prompt =
        build_agent_prompt(dir.path(), &task, "ses-readonly", false, Role::Executor).unwrap();
    assert!(prompt.contains("Readonly mode (mandatory)"));
    assert!(prompt.contains("do not create, edit, delete, rename, or move any project file"));
    assert!(prompt.contains("Board operations remain fully available"));
    assert!(prompt.contains("create or edit tasks"));
    assert!(prompt.contains("finishing this task"));
    assert!(prompt.contains("usual role and column rules still apply"));
}

#[test]
fn prompt_follows_role_not_run_phase() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path());
    storage.init_board().unwrap();
    let task = storage
        .create_task(NewTask {
            title: "No phase".into(),
            description: "Body".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(task.run_phase, None);

    let designer = build_agent_prompt(dir.path(), &task, "ses-r", false, Role::Designer).unwrap();
    assert!(designer.contains("Role: designer"), "{designer}");
    assert!(!designer.contains("Role: executor"));

    let reviewer = build_agent_prompt(dir.path(), &task, "ses-r", false, Role::Reviewer).unwrap();
    assert!(reviewer.contains("Role: reviewer"), "{reviewer}");
    assert!(reviewer.contains("Your only exit is kanban verdict"));
}

#[test]
fn launch_prompt_includes_thread_review_feedback() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path());
    storage.init_board().unwrap();
    write_agent_config(
        dir.path(),
        r#"auto_launch:
  enabled: true
  use_tmux: false
  terminal_fallback: true
  default_agent: opencode
notifications:
  enabled: false
agents:
  opencode:
    command: /bin/echo
"#,
    );
    let task = storage
        .create_task(NewTask {
            title: "Review task".into(),
            description: "Initial implementation".into(),
            ..Default::default()
        })
        .unwrap();
    let thread = ThreadManager::new(dir.path()).unwrap();
    thread
        .post(
            &task.id,
            MessageRole::Human,
            MessageKind::ReviewEdit,
            "Return Escape for closing the task detail",
            None,
            vec![],
            Some("user".to_string()),
        )
        .unwrap();

    let plan = build_launch_plan(dir.path(), &task, "ses-opencode-rerun", false).unwrap();

    assert!(plan.prompt.contains("Thread context and review feedback:"));
    assert!(plan.prompt.contains("[human review_edit"));
    assert!(
        plan.prompt
            .contains("Return Escape for closing the task detail")
    );
}

#[test]
fn prompt_points_pasted_images_at_absolute_board_paths() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path());
    storage.init_board().unwrap();
    let task = storage
        .create_task(NewTask {
            title: "Screenshot bug".into(),
            description: "See ![pasted image](.kanban/assets/images/desc.png)".into(),
            ..Default::default()
        })
        .unwrap();
    ThreadManager::new(dir.path())
        .unwrap()
        .post(
            &task.id,
            MessageRole::Human,
            MessageKind::ReviewEdit,
            "Still broken: ![pasted image](.kanban/assets/images/review.png)",
            None,
            vec![],
            Some("user".to_string()),
        )
        .unwrap();

    let roots = kanban4ai::core::project::Roots::new(dir.path(), work.path(), None);
    let prompt = build_agent_prompt(roots, &task, "ses-img", false, Role::Executor).unwrap();

    let images = roots.data_path("assets/images");
    assert!(prompt.contains(&format!("]({}/desc.png)", images.display())));
    assert!(prompt.contains(&format!("]({}/review.png)", images.display())));
    assert!(!prompt.contains("](.kanban/assets/"));
}

#[test]
fn claude_launch_plan_uses_print_and_default_model() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path());
    storage.init_board().unwrap();
    write_agent_config(
        dir.path(),
        r#"auto_launch:
  enabled: true
  use_tmux: false
  terminal_fallback: true
  default_agent: claude
notifications:
  enabled: false
agents:
  claude:
    command: claude
    model: sonnet
    extra_args:
    - --dangerously-skip-permissions
"#,
    );
    let task = storage
        .create_task(NewTask {
            title: "Claude task".into(),
            agent_name: Some("ignored-persona".into()),
            ..Default::default()
        })
        .unwrap();

    let plan = build_launch_plan(dir.path(), &task, "ses-claude-test", false).unwrap();

    assert_eq!(plan.backend, "claude");
    assert_eq!(plan.command, "claude");
    assert_eq!(plan.args[0], "--print");
    assert!(has_arg_pair(&plan.args, "--model", "sonnet"));
    assert!(
        plan.args
            .contains(&"--dangerously-skip-permissions".to_string())
    );
    assert!(!plan.args.contains(&"--title".to_string()));
    assert!(!plan.args.contains(&"--agent".to_string()));
    assert!(!plan.args.contains(&"ignored-persona".to_string()));
}

#[test]
fn codex_launch_plan_uses_exec_json_and_reasoning_effort() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path());
    storage.init_board().unwrap();
    write_agent_config(
        dir.path(),
        r#"auto_launch:
  enabled: true
  use_tmux: false
  terminal_fallback: true
  default_agent: codex
notifications:
  enabled: false
agents:
  codex:
    command: /bin/echo
    model: gpt-5.5
    effort: medium
    extra_args:
    - --dangerously-bypass-approvals-and-sandbox
"#,
    );
    let task = storage
        .create_task(NewTask {
            title: "Codex task".into(),
            ai_model: Some("gpt-5.5".into()),
            ai_effort: Some("high".into()),
            agent_backend: Some("codex".into()),
            agent_name: Some("ignored-persona".into()),
            ..Default::default()
        })
        .unwrap();

    let plan = build_launch_plan(dir.path(), &task, "ses-codex-test", false).unwrap();

    assert_eq!(plan.backend, "codex");
    assert_eq!(plan.command, "/bin/echo");
    assert_eq!(plan.args[0..2], ["exec", "--json"]);
    assert!(
        plan.args
            .contains(&"--dangerously-bypass-approvals-and-sandbox".to_string())
    );
    assert!(has_arg_pair(&plan.args, "--model", "gpt-5.5"));
    assert!(has_arg_pair(
        &plan.args,
        "-c",
        "model_reasoning_effort=high"
    ));
    assert!(!plan.args.contains(&"--effort".to_string()));
    assert!(!plan.args.contains(&"--agent".to_string()));
    assert!(plan.transcript_file.is_some());
    assert!(!plan.args.iter().any(|arg| arg == &plan.prompt));
}

#[test]
fn opencode_launch_plan_passes_task_effort_as_variant() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path());
    storage.init_board().unwrap();
    write_agent_config(
        dir.path(),
        r#"auto_launch:
  enabled: true
  use_tmux: false
  terminal_fallback: true
  auto_complete_on_exit: false
  default_agent: opencode
notifications:
  enabled: false
agents:
  opencode:
    command: /bin/echo
    model: openai/gpt-5.5
"#,
    );
    let task = storage
        .create_task(NewTask {
            title: "Effort task".into(),
            ai_effort: Some("xhigh".into()),
            ..Default::default()
        })
        .unwrap();

    let plan = build_launch_plan(dir.path(), &task, "ses-variant-test", false).unwrap();

    assert_eq!(plan.model.as_deref(), Some("openai/gpt-5.5"));
    assert!(has_arg_pair(&plan.args, "--variant", "xhigh"));
    assert!(!plan.args.contains(&"--effort".to_string()));
    assert!(has_arg_pair(&plan.args, "--agent", "sisyphus"));
    assert_eq!(plan.resolve_agent.as_deref(), Some("sisyphus"));
}

#[test]
fn omp_launch_plan_uses_print_and_thinking_effort() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path());
    storage.init_board().unwrap();
    write_agent_config(
        dir.path(),
        r#"auto_launch:
  enabled: true
  use_tmux: false
  terminal_fallback: true
  default_agent: omp
notifications:
  enabled: false
agents:
  omp:
    command: omp
    model: null
"#,
    );
    let task = storage
        .create_task(NewTask {
            title: "Omp task".into(),
            ai_model: Some("openai-codex/gpt-5.6-sol".into()),
            ai_effort: Some("high".into()),
            agent_name: Some("ignored-persona".into()),
            ..Default::default()
        })
        .unwrap();

    let plan = build_launch_plan(dir.path(), &task, "ses-omp-test", false).unwrap();

    assert_eq!(plan.backend, "omp");
    assert_eq!(plan.command, "omp");
    // Non-interactive `-p`; prompt body is on disk, not the trailing argv.
    assert_eq!(plan.args[0], "-p");
    assert!(
        !plan.args.iter().any(|arg| arg == &plan.prompt),
        "prompt body must not be placed on argv"
    );
    assert_eq!(
        std::fs::read_to_string(plan.prompt_file.as_ref().unwrap()).unwrap(),
        plan.prompt
    );
    assert!(has_arg_pair(
        &plan.args,
        "--model",
        "openai-codex/gpt-5.6-sol"
    ));
    // Effort maps onto --thinking, not --effort/--variant.
    assert!(has_arg_pair(&plan.args, "--thinking", "high"));
    assert!(!plan.args.contains(&"--effort".to_string()));
    assert!(!plan.args.contains(&"--variant".to_string()));
    // omp has no launch-time persona, but `--mode json` gives it a parseable
    // transcript harvested exactly like claude/opencode.
    assert!(!plan.args.contains(&"--agent".to_string()));
    assert!(!plan.args.contains(&"ignored-persona".to_string()));
    assert!(!plan.args.contains(&"--title".to_string()));
    assert!(has_arg_pair(&plan.args, "--mode", "json"));
    assert!(plan.transcript_file.is_some());
    assert!(plan.resolve_agent.is_none());
    assert!(!plan.args.iter().any(|a| a.starts_with("--config=")));
    assert!(!plan.args.iter().any(|a| a.starts_with("--extension=")));

    let mut child = task.clone();
    child.kind = Some(TaskKind::Subagent);
    child.parent_task = Some(task.id.clone());
    child.id.push_str("-1");
    let child_plan = build_launch_plan(dir.path(), &child, "ses-omp-child", false).unwrap();
    for flag in ["--config=", "--extension="] {
        let path = child_plan
            .args
            .iter()
            .find_map(|arg| arg.strip_prefix(flag))
            .unwrap();
        assert!(std::path::Path::new(path).is_file());
    }
}

#[test]
fn grok_launch_plan_uses_prompt_file_and_reasoning_effort() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path());
    storage.init_board().unwrap();
    write_agent_config(
        dir.path(),
        r#"auto_launch:
  enabled: true
  use_tmux: false
  terminal_fallback: true
  default_agent: grok
notifications:
  enabled: false
agents:
  grok:
    command: grok
    model: grok-4.7
    extra_args:
    - --permission-mode
    - bypassPermissions
"#,
    );
    let task = storage
        .create_task(NewTask {
            title: "Grok task".into(),
            ai_model: Some("grok-4.5".into()),
            ai_effort: Some("high".into()),
            agent_name: Some("ignored-persona".into()),
            ..Default::default()
        })
        .unwrap();

    let plan = build_launch_plan(dir.path(), &task, "ses-grok-test", false).unwrap();

    assert_eq!(plan.backend, "grok");
    assert_eq!(plan.command, "grok");
    assert!(
        plan.prompt_file.is_none(),
        "wrapper must not also cat the prompt"
    );
    assert!(
        !plan.args.iter().any(|arg| arg == &plan.prompt),
        "prompt body must not be placed on argv"
    );
    let prompt_path = plan
        .args
        .windows(2)
        .find(|pair| pair[0] == "--prompt-file")
        .map(|pair| pair[1].as_str())
        .expect("prompt file flag");
    assert_eq!(std::fs::read_to_string(prompt_path).unwrap(), plan.prompt);
    assert!(has_arg_pair(
        &plan.args,
        "--output-format",
        "streaming-messages-json"
    ));
    assert!(plan.args.iter().any(|arg| arg == "--verbatim"));
    assert!(has_arg_pair(&plan.args, "--model", "grok-4.5"));
    assert!(has_arg_pair(&plan.args, "--reasoning-effort", "high"));
    assert!(has_arg_pair(
        &plan.args,
        "--permission-mode",
        "bypassPermissions"
    ));
    assert!(!plan.args.contains(&"--agent".to_string()));
    assert!(!plan.args.contains(&"ignored-persona".to_string()));
    assert!(!plan.args.contains(&"--variant".to_string()));
    assert!(!plan.args.contains(&"--thinking".to_string()));
    assert!(plan.transcript_file.is_some());
    assert!(plan.resolve_agent.is_none());
}

#[test]
fn grok_auto_relaunch_resumes_native_session() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path());
    storage.init_board().unwrap();
    write_agent_config(
        dir.path(),
        "auto_launch:\n  enabled: true\n  default_agent: grok\nnotifications:\n  enabled: false\nagents:\n  grok:\n    command: grok\n",
    );
    let mut task = storage.create_task(NewTask::titled("Resume grok")).unwrap();
    task.agent_backend = Some("grok".to_string());
    task.auto_resumes = 1;
    storage.save_task(&task).unwrap();

    let sessions = SessionManager::new(dir.path());
    let mut previous = sessions
        .link_named_session(&task.id, "ses-previous", "old")
        .unwrap();
    previous.status = kanban4ai::core::models::SessionStatus::Closed;
    previous.ended_at = Some(previous.last_seen);
    sessions.save_session(&previous).unwrap();
    provenance::write_manifest(
        &storage.provenance_dir,
        &InputManifest {
            session_id: previous.id.clone(),
            backend: "grok".to_string(),
            backend_session_id: Some("11111111-1111-1111-1111-111111111111".to_string()),
            ..InputManifest::default()
        },
    )
    .unwrap();

    let plan = build_launch_plan(dir.path(), &task, "ses-current", false).unwrap();
    assert!(has_arg_pair(
        &plan.args,
        "--resume",
        "11111111-1111-1111-1111-111111111111"
    ));
    assert!(plan.args.windows(2).any(|pair| pair[0] == "--prompt-file"));
    assert_eq!(
        plan.resumed_backend_session.as_deref(),
        Some("11111111-1111-1111-1111-111111111111")
    );
    assert!(plan.prompt.contains("KANBAN_SESSION=ses-current"));
}

#[test]
fn kimi_launch_plan_runs_print_mode_with_prompt_last() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path());
    storage.init_board().unwrap();
    write_agent_config(
        dir.path(),
        "auto_launch:\n  enabled: true\n  use_tmux: false\n  default_agent: kimi\nnotifications:\n  enabled: false\nagents:\n  kimi:\n    command: kimi\n    model: kimi-code/kimi-for-coding\n",
    );
    let task = storage
        .create_task(NewTask {
            title: "Kimi task".into(),
            ai_model: Some("kimi-code/k3".into()),
            ai_effort: Some("no-thinking".into()),
            agent_name: Some("ignored-persona".into()),
            ..Default::default()
        })
        .unwrap();

    let plan = build_launch_plan(dir.path(), &task, "ses-kimi-test", false).unwrap();

    assert_eq!(plan.backend, "kimi");
    assert_eq!(plan.command, "kimi");
    assert!(plan.args.iter().any(|arg| arg == "--print"));
    assert!(has_arg_pair(&plan.args, "--output-format", "stream-json"));
    assert!(has_arg_pair(&plan.args, "--model", "kimi-code/k3"));
    assert!(plan.args.iter().any(|arg| arg == "--no-thinking"));
    assert!(!plan.args.contains(&"--agent".to_string()));
    // The wrapper appends the prompt file's contents as the value of the
    // trailing `--prompt`.
    assert_eq!(plan.args.last().map(String::as_str), Some("--prompt"));
    assert!(plan.prompt_file.is_some());
    assert!(plan.transcript_file.is_some());
}

#[test]
fn kimi_auto_relaunch_resumes_native_session() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path());
    storage.init_board().unwrap();
    write_agent_config(
        dir.path(),
        "auto_launch:\n  enabled: true\n  default_agent: kimi\nnotifications:\n  enabled: false\nagents:\n  kimi:\n    command: kimi\n",
    );
    let mut task = storage.create_task(NewTask::titled("Resume kimi")).unwrap();
    task.agent_backend = Some("kimi".to_string());
    task.auto_resumes = 1;
    storage.save_task(&task).unwrap();

    let sessions = SessionManager::new(dir.path());
    let mut previous = sessions
        .link_named_session(&task.id, "ses-previous", "old")
        .unwrap();
    previous.status = kanban4ai::core::models::SessionStatus::Closed;
    previous.ended_at = Some(previous.last_seen);
    sessions.save_session(&previous).unwrap();
    provenance::write_manifest(
        &storage.provenance_dir,
        &InputManifest {
            session_id: previous.id.clone(),
            backend: "kimi".to_string(),
            backend_session_id: Some("8aea524a-1ebe-48ea-9a41-e872f227e249".to_string()),
            ..InputManifest::default()
        },
    )
    .unwrap();

    let plan = build_launch_plan(dir.path(), &task, "ses-current", false).unwrap();
    assert!(has_arg_pair(
        &plan.args,
        "--session",
        "8aea524a-1ebe-48ea-9a41-e872f227e249"
    ));
    assert_eq!(plan.args.last().map(String::as_str), Some("--prompt"));
    assert_eq!(
        plan.resumed_backend_session.as_deref(),
        Some("8aea524a-1ebe-48ea-9a41-e872f227e249")
    );
}

#[test]
fn kimi_config_lists_models_default_first_with_thinking_toggle() {
    let text = r#"default_model = "kimi-code/kimi-for-coding"
default_thinking = true

[models."kimi-code/k3"]
provider = "managed:kimi-code"
model = "k3"
capabilities = ["thinking", "video_in", "image_in"]

[models."kimi-code/kimi-for-coding"]
provider = "managed:kimi-code"
capabilities = ["thinking", "image_in"]

[models."kimi-code/always"]
capabilities = ["always_thinking"]

[models."kimi-code/k3.1-pro"]
provider = "managed:kimi-code"
model = "k3.1-pro"
capabilities = ["thinking", "video_in", "image_in"]

[providers."managed:kimi-code"]
type = "kimi"

[services.moonshot_search]
base_url = "https://api.kimi.com/coding/v1/search"
"#;
    let catalog = parse_kimi_config_models(text);
    assert_eq!(
        catalog.models,
        [
            "kimi-code/kimi-for-coding",
            "kimi-code/k3",
            "kimi-code/always",
            "kimi-code/k3.1-pro"
        ]
    );
    assert_eq!(
        catalog.variants_for("kimi-code/k3.1-pro"),
        ["thinking", "no-thinking"]
    );
    assert_eq!(
        catalog.variants_for("kimi-code/k3"),
        ["thinking", "no-thinking"]
    );
    assert!(catalog.variants_for("kimi-code/always").is_empty());
}

#[test]
fn pi_family_auto_relaunch_resumes_native_conversation_with_delta_prompt() {
    for backend in ["pi", "omp", "omo"] {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path());
        storage.init_board().unwrap();
        write_agent_config(
            dir.path(),
            &format!(
                "auto_launch:\n  enabled: true\n  default_agent: {backend}\nnotifications:\n  enabled: false\nagents:\n  {backend}:\n    command: {backend}\n"
            ),
        );
        let mut task = storage.create_task(NewTask::titled("Resume me")).unwrap();
        task.agent_backend = Some(backend.to_string());
        task.auto_resumes = 1;
        storage.save_task(&task).unwrap();

        let sessions = SessionManager::new(dir.path());
        let mut previous = sessions
            .link_named_session(&task.id, "ses-previous", "old")
            .unwrap();
        previous.status = kanban4ai::core::models::SessionStatus::Closed;
        previous.ended_at = Some(previous.last_seen);
        sessions.save_session(&previous).unwrap();
        provenance::write_manifest(
            &storage.provenance_dir,
            &InputManifest {
                session_id: previous.id.clone(),
                backend: backend.to_string(),
                backend_session_id: Some("native-conversation-id".to_string()),
                ..InputManifest::default()
            },
        )
        .unwrap();
        post_with_test_origin(
            dir.path(),
            &task.id,
            "agent",
            "already known by native history",
            "agent:ses-previous",
        );
        ThreadManager::new(dir.path())
            .unwrap()
            .post(
                &task.id,
                MessageRole::Human,
                MessageKind::ReviewEdit,
                "new human feedback",
                None,
                vec![],
                Some("user".to_string()),
            )
            .unwrap();

        let plan = build_launch_plan(dir.path(), &task, "ses-current", false).unwrap();
        let resume_flag = if matches!(backend, "pi" | "omo") {
            "--session"
        } else {
            "--resume"
        };
        assert!(has_arg_pair(
            &plan.args,
            resume_flag,
            "native-conversation-id"
        ));
        assert_eq!(
            plan.resumed_backend_session.as_deref(),
            Some("native-conversation-id")
        );
        assert!(
            plan.prompt.contains("new human feedback"),
            "{}",
            plan.prompt
        );
        assert!(!plan.prompt.contains("already known by native history"));
        assert!(!plan.prompt.contains("Before editing an existing file"));
        assert!(plan.prompt.contains("KANBAN_SESSION=ses-current"));
    }
}

#[test]
fn codex_auto_relaunch_resumes_native_thread() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path());
    storage.init_board().unwrap();
    write_agent_config(
        dir.path(),
        r#"auto_launch:
  enabled: true
  default_agent: codex
notifications:
  enabled: false
agents:
  codex:
    command: codex
"#,
    );
    let mut task = storage
        .create_task(NewTask::titled("Resume Codex"))
        .unwrap();
    task.agent_backend = Some("codex".to_string());
    task.auto_resumes = 1;
    storage.save_task(&task).unwrap();

    let sessions = SessionManager::new(dir.path());
    let mut previous = sessions
        .link_named_session(&task.id, "ses-previous-codex", "old")
        .unwrap();
    previous.status = kanban4ai::core::models::SessionStatus::Closed;
    previous.ended_at = Some(previous.last_seen);
    sessions.save_session(&previous).unwrap();
    provenance::write_manifest(
        &storage.provenance_dir,
        &InputManifest {
            session_id: previous.id.clone(),
            backend: "codex".to_string(),
            backend_session_id: Some("codex-thread-id".to_string()),
            ..InputManifest::default()
        },
    )
    .unwrap();

    let plan = build_launch_plan(dir.path(), &task, "ses-current-codex", false).unwrap();

    assert_eq!(
        plan.args.get(0..3),
        Some(
            &[
                "exec".to_string(),
                "resume".to_string(),
                "codex-thread-id".to_string()
            ][..]
        )
    );
    assert!(plan.args.contains(&"--json".to_string()));
    assert_eq!(
        plan.resumed_backend_session.as_deref(),
        Some("codex-thread-id")
    );
    assert!(plan.prompt.contains("KANBAN_SESSION=ses-current-codex"));
}

#[test]
fn backend_switch_refreshes_project_instructions_for_fresh_and_resumed_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path());
    storage.init_board().unwrap();
    let config = "auto_launch:\n  enabled: true\n  default_agent: codex\nnotifications:\n  enabled: false\nagents:\n  codex:\n    command: codex\n  claude:\n    command: claude\n";
    write_agent_config(
        dir.path(),
        &format!("{config}instructions: Original project rule.\n"),
    );
    let mut task = storage
        .create_task(NewTask::titled("Switch backends"))
        .unwrap();
    task.agent_backend = Some("codex".to_string());
    let initial = build_launch_plan(dir.path(), &task, "ses-original", false).unwrap();
    assert!(initial.prompt.contains("Original project rule."));

    let sessions = SessionManager::new(dir.path());
    let mut previous = sessions
        .link_named_session(&task.id, "ses-original", "old")
        .unwrap();
    previous.status = kanban4ai::core::models::SessionStatus::Closed;
    previous.ended_at = Some(previous.last_seen);
    sessions.save_session(&previous).unwrap();
    provenance::write_manifest(
        &storage.provenance_dir,
        &InputManifest {
            session_id: previous.id.clone(),
            backend: "codex".to_string(),
            backend_session_id: Some("original-codex-thread".to_string()),
            ..InputManifest::default()
        },
    )
    .unwrap();

    write_agent_config(
        dir.path(),
        &format!("{config}instructions: Updated rule for Claude.\n"),
    );
    task.agent_backend = Some("claude".to_string());
    task.auto_resumes = 1;
    let fresh = build_launch_plan(dir.path(), &task, "ses-claude", false).unwrap();
    assert_eq!(fresh.backend, "claude");
    assert!(fresh.resumed_backend_session.is_none());
    assert!(fresh.prompt.contains("Updated rule for Claude."));
    assert!(!fresh.prompt.contains("Original project rule."));
    let mut switched = sessions
        .link_named_session(&task.id, "ses-claude", "switched")
        .unwrap();
    switched.status = kanban4ai::core::models::SessionStatus::Closed;
    switched.ended_at = Some(switched.last_seen);
    sessions.save_session(&switched).unwrap();
    provenance::write_manifest(
        &storage.provenance_dir,
        &InputManifest {
            session_id: switched.id,
            backend: "claude".to_string(),
            backend_session_id: Some("claude-conversation".to_string()),
            ..InputManifest::default()
        },
    )
    .unwrap();

    write_agent_config(
        dir.path(),
        &format!("{config}instructions: Current rule on return to Codex.\n"),
    );
    task.agent_backend = Some("codex".to_string());
    let resumed = build_launch_plan(dir.path(), &task, "ses-return", false).unwrap();
    assert_eq!(
        resumed.resumed_backend_session.as_deref(),
        Some("original-codex-thread")
    );
    assert!(resumed.prompt.contains("Current rule on return to Codex."));
    assert!(!resumed.prompt.contains("Original project rule."));
    assert!(!resumed.prompt.contains("Updated rule for Claude."));
}

#[test]
fn full_prompt_does_not_replay_agent_reply_when_same_run_posted_context() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path());
    storage.init_board().unwrap();
    let task = storage
        .create_task(NewTask::titled("No duplicate"))
        .unwrap();
    for (author, body) in [
        ("agent", "concise progress"),
        ("agent-reply", "whole noisy run"),
    ] {
        post_with_test_origin(dir.path(), &task.id, author, body, "agent:ses-old");
    }
    let prompt = build_agent_prompt(dir.path(), &task, "ses-new", false, Role::Executor).unwrap();
    assert!(prompt.contains("concise progress"));
    assert!(!prompt.contains("whole noisy run"));
}

#[test]
fn thread_replay_respects_budget_keeping_newest_messages() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path());
    storage.init_board().unwrap();
    let task = storage.create_task(NewTask::titled("Budgeted")).unwrap();
    write_agent_config(
        dir.path(),
        "orchestration:\n  thread_context_budget_chars: 600\n",
    );
    for index in 0..6 {
        post_with_test_origin(
            dir.path(),
            &task.id,
            "agent",
            &format!("note {index} {}", "x".repeat(200)),
            &format!("agent:ses-{index}"),
        );
    }
    let prompt = build_agent_prompt(dir.path(), &task, "ses-new", false, Role::Executor).unwrap();
    assert!(prompt.contains("earlier messages omitted"));
    assert!(prompt.contains("note 5"));
    assert!(!prompt.contains("note 0 "));
    // `0` disables the budget: the whole thread replays again.
    write_agent_config(
        dir.path(),
        "orchestration:\n  thread_context_budget_chars: 0\n",
    );
    let prompt = build_agent_prompt(dir.path(), &task, "ses-new", false, Role::Executor).unwrap();
    assert!(!prompt.contains("earlier messages omitted"));
    assert!(prompt.contains("note 0 "));
}

#[test]
fn pi_launch_plan_uses_print_and_thinking_effort() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path());
    storage.init_board().unwrap();
    write_agent_config(
        dir.path(),
        r#"auto_launch:
  enabled: true
  use_tmux: false
  terminal_fallback: true
  default_agent: pi
notifications:
  enabled: false
agents:
  pi:
    command: pi
    model: null
    effort: minimal
"#,
    );
    let task = storage.create_task(NewTask::titled("Pi task")).unwrap();

    let plan = build_launch_plan(dir.path(), &task, "ses-pi-test", false).unwrap();

    assert_eq!(plan.backend, "pi");
    assert_eq!(plan.args[0], "-p");
    // Backend effort default flows through as --thinking.
    assert!(has_arg_pair(&plan.args, "--thinking", "minimal"));
    // `--mode json` yields a parseable transcript for telemetry/provenance.
    assert!(has_arg_pair(&plan.args, "--mode", "json"));
    assert!(plan.transcript_file.is_some());
}

#[test]
fn claude_launch_plan_passes_effort_with_config_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path());
    storage.init_board().unwrap();
    write_agent_config(
        dir.path(),
        r#"auto_launch:
  enabled: true
  use_tmux: false
  terminal_fallback: true
  default_agent: claude
notifications:
  enabled: false
agents:
  claude:
    command: claude
    model: fable
    effort: medium
"#,
    );
    let defaulted = storage
        .create_task(NewTask::titled("Config effort"))
        .unwrap();
    let plan = build_launch_plan(dir.path(), &defaulted, "ses-effort-default", false).unwrap();
    assert!(has_arg_pair(&plan.args, "--model", "fable"));
    assert!(has_arg_pair(&plan.args, "--effort", "medium"));
    assert!(!plan.args.contains(&"--variant".to_string()));

    let overridden = storage
        .create_task(NewTask {
            title: "Task effort".into(),
            ai_effort: Some("max".into()),
            ..Default::default()
        })
        .unwrap();
    let plan = build_launch_plan(dir.path(), &overridden, "ses-effort-task", false).unwrap();
    assert!(has_arg_pair(&plan.args, "--effort", "max"));
}

#[test]
fn opencode_models_sort_default_then_recent_then_alphabetical() {
    let models: Vec<String> = ["b/two", "a/one", "c/three", "d/four", "e/five", "f/six"]
        .into_iter()
        .map(String::from)
        .collect();
    // More than three recents: only the first three known non-default ones
    // are promoted; unknown and default entries are skipped.
    let recent: Vec<String> = [
        "gone/model",
        "d/four",
        "b/two",
        "c/three",
        "e/five",
        "a/one",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    assert_eq!(
        sort_opencode_models(&models, Some("b/two"), &recent),
        ["b/two", "d/four", "c/three", "e/five", "a/one", "f/six"]
    );
    assert_eq!(
        sort_opencode_models(&models, None, &[]),
        ["a/one", "b/two", "c/three", "d/four", "e/five", "f/six"]
    );
}

#[test]
fn efforts_sort_weakest_to_strongest() {
    let unsorted = ["xhigh", "max", "none", "high", "low", "medium", "custom"]
        .into_iter()
        .map(String::from)
        .collect();
    assert_eq!(
        sort_efforts(unsorted),
        ["none", "low", "medium", "high", "xhigh", "max", "custom"]
    );
}

#[test]
fn opencode_verbose_model_listing_yields_models_and_variants() {
    let text = r#"openai/gpt-5.5
{
  "id": "gpt-5.5",
  "variants": {
    "high": {
      "reasoningEffort": "high"
    },
    "low": {
      "reasoningEffort": "low"
    }
  }
}
opencode/plain
{
  "id": "plain",
  "variants": {}
}
"#;
    let catalog = parse_opencode_models_verbose(text);
    assert_eq!(catalog.models, ["openai/gpt-5.5", "opencode/plain"]);
    assert_eq!(catalog.variants_for("openai/gpt-5.5"), ["low", "high"]);
    assert!(catalog.variants_for("opencode/plain").is_empty());
    assert!(catalog.variants_for("unknown/model").is_empty());
}

#[test]
fn omp_models_json_yields_models_and_thinking_efforts() {
    let text = r#"{"models":[
        {"provider":"openai-codex","id":"gpt-5.6-sol","selector":"openai-codex/gpt-5.6-sol",
         "thinking":["high","low","max","medium"]},
        {"provider":"xai-oauth","id":"grok-build","selector":"xai-oauth/grok-build",
         "thinking":null}
    ]}"#;
    let catalog = parse_omp_models_json(text);
    assert_eq!(
        catalog.models,
        ["openai-codex/gpt-5.6-sol", "xai-oauth/grok-build"]
    );
    // Efforts are normalized weakest-to-strongest.
    assert_eq!(
        catalog.variants_for("openai-codex/gpt-5.6-sol"),
        ["low", "medium", "high", "max"]
    );
    assert!(catalog.variants_for("xai-oauth/grok-build").is_empty());
}

#[test]
fn grok_models_text_lists_ids_and_ignores_prose() {
    let text = "\
You are logged in with grok.com.\n\
\n\
Default model: grok-4.7\n\
\n\
Available models:\n\
  * grok-4.7 (default)\n\
  - grok-4.7-build-fast\n\
  - grok-4.6\n\
  - grok-4.5\n\
";
    let catalog = parse_grok_models_text(text);
    assert_eq!(
        catalog.models,
        ["grok-4.7", "grok-4.7-build-fast", "grok-4.6", "grok-4.5"]
    );
    assert!(parse_grok_models_text("not a listing").models.is_empty());
}

#[test]
fn codex_models_json_skips_hidden_and_orders_by_priority() {
    let text = r#"{
      "fetched_at": "2026-10-06T00:00:00Z",
      "models": [
        {"slug": "gpt-5.6-terra", "visibility": "list", "priority": 8,
         "supported_reasoning_levels": [{"effort": "ultra"}, {"effort": "low"}, {"effort": "max"}]},
        {"slug": "gpt-5.5", "visibility": "hide", "priority": 13,
         "supported_reasoning_levels": [{"effort": "low"}]},
        {"slug": "gpt-6-astra", "visibility": "list", "priority": 2,
         "supported_reasoning_levels": [{"effort": "medium"}, {"effort": "xhigh"}]}
      ]
    }"#;
    let catalog = parse_codex_models_json(text);
    assert_eq!(catalog.models, ["gpt-6-astra", "gpt-5.6-terra"]);
    assert_eq!(catalog.variants_for("gpt-6-astra"), ["medium", "xhigh"]);
    assert_eq!(
        catalog.variants_for("gpt-5.6-terra"),
        ["low", "max", "ultra"]
    );
    assert!(parse_codex_models_json("not json").models.is_empty());
}

#[test]
fn grok_models_cache_skips_hidden_and_sorts_efforts() {
    let text = r#"{
      "models": {
        "grok-4.7": {
          "info": {
            "id": "grok-4.7",
            "hidden": false,
            "reasoning_efforts": [
              {"id": "xhigh", "value": "xhigh"},
              {"id": "low", "value": "low"},
              {"id": "high", "value": "high"}
            ]
          }
        },
        "secret": {"info": {"id": "secret", "hidden": true, "reasoning_efforts": []}}
      }
    }"#;
    let catalog = parse_grok_models_cache(text);
    assert_eq!(catalog.models, ["grok-4.7"]);
    assert_eq!(catalog.variants_for("grok-4.7"), ["low", "high", "xhigh"]);
    assert!(parse_grok_models_cache("not json").models.is_empty());
}

#[test]
fn omp_models_json_ignores_invalid_json() {
    assert!(parse_omp_models_json("not json").models.is_empty());
}

#[test]
fn pi_models_store_yields_provider_slash_id_selectors_and_efforts() {
    let text = r#"{
      "anthropic": {
        "models": [
          {"id":"claude-fable-5","provider":"anthropic",
           "thinkingLevelMap":{"off":null,"max":"max","xhigh":"xhigh"}},
          {"id":"claude-haiku-4-5","provider":"anthropic"}
        ]
      },
      "xai": {
        "models": [
          {"id":"grok-4.5","provider":"xai","thinking":["high","low"]}
        ]
      }
    }"#;
    let catalog = parse_pi_models_store(text);
    assert!(
        catalog
            .models
            .contains(&"anthropic/claude-fable-5".to_string())
    );
    assert!(
        catalog
            .models
            .contains(&"anthropic/claude-haiku-4-5".to_string())
    );
    assert!(catalog.models.contains(&"xai/grok-4.5".to_string()));
    // thinkingLevelMap keys become the model's efforts, weakest-to-strongest.
    assert_eq!(
        catalog.variants_for("anthropic/claude-fable-5"),
        ["off", "xhigh", "max"]
    );
    // No thinking metadata -> no efforts.
    assert!(
        catalog
            .variants_for("anthropic/claude-haiku-4-5")
            .is_empty()
    );
    // Falls back to a plain `thinking` array when present.
    assert_eq!(catalog.variants_for("xai/grok-4.5"), ["low", "high"]);
}

#[test]
fn pi_models_json_yields_custom_provider_selectors() {
    let text = r#"{
      "providers": {
        "Yolo-Auto": {
          "baseUrl": "https://example.test/v1",
          "api": "openai-completions",
          "models": [
            {"id": "qwen3.8-27b", "name": "qwen3.8-27b", "reasoning": true}
          ]
        }
      }
    }"#;
    let catalog = parse_pi_models_json(text);
    assert!(
        catalog
            .models
            .contains(&"Yolo-Auto/qwen3.8-27b".to_string())
    );
    assert!(catalog.variants_for("Yolo-Auto/qwen3.8-27b").is_empty());
}

#[test]
fn pi_models_json_ignores_missing_providers_and_invalid_json() {
    assert!(parse_pi_models_json("{}").models.is_empty());
    assert!(parse_pi_models_json("not json").models.is_empty());
}

#[test]
fn pi_catalog_merges_store_with_custom_models_json() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("models-store.json"),
        r#"{
          "xai": {
            "models": [
              {"id":"grok-4.5","provider":"xai","thinking":["high","low"]}
            ]
          }
        }"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("models.json"),
        r#"{
          "providers": {
            "Yolo-Auto": {
              "models": [{"id": "qwen3.8-27b"}]
            }
          }
        }"#,
    )
    .unwrap();

    let catalog = load_pi_catalog_from_dir(dir.path());
    assert!(catalog.models.contains(&"xai/grok-4.5".to_string()));
    assert!(
        catalog
            .models
            .contains(&"Yolo-Auto/qwen3.8-27b".to_string())
    );
    assert_eq!(catalog.variants_for("xai/grok-4.5"), ["low", "high"]);
}

#[test]
fn pi_catalog_from_models_json_alone_includes_custom_providers() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("models.json"),
        r#"{
          "providers": {
            "Yolo-Auto": {
              "models": [{"id": "qwen3.8-27b"}]
            }
          }
        }"#,
    )
    .unwrap();

    let catalog = load_pi_catalog_from_dir(dir.path());
    assert_eq!(catalog.models, vec!["Yolo-Auto/qwen3.8-27b".to_string()]);
}

#[test]
fn pi_catalog_store_thinking_map_wins_on_duplicate_selector() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("models-store.json"),
        r#"{
          "Yolo-Auto": {
            "models": [
              {"id":"qwen3.8-27b","thinkingLevelMap":{"low":null,"high":null}}
            ]
          }
        }"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("models.json"),
        r#"{
          "providers": {
            "Yolo-Auto": {
              "models": [{"id": "qwen3.8-27b"}]
            }
          }
        }"#,
    )
    .unwrap();

    let catalog = load_pi_catalog_from_dir(dir.path());
    assert_eq!(catalog.models, vec!["Yolo-Auto/qwen3.8-27b".to_string()]);
    assert_eq!(
        catalog.variants_for("Yolo-Auto/qwen3.8-27b"),
        ["low", "high"]
    );
}

#[test]
fn pi_builtin_catalog_yields_grouped_provider_slash_id_selectors() {
    let text = r#"{
      "openai-completions": {
        "anthropic/claude-sonnet-5": {
          "id": "anthropic/claude-sonnet-5",
          "provider": "openrouter",
          "thinkingLevelMap": {"off": null, "xhigh": "xhigh", "max": "max"}
        },
        "auto": {
          "id": "auto",
          "provider": "openrouter"
        }
      }
    }"#;
    let catalog = parse_pi_builtin_catalog(text);
    assert!(
        catalog
            .models
            .contains(&"openrouter/anthropic/claude-sonnet-5".to_string())
    );
    assert!(catalog.models.contains(&"openrouter/auto".to_string()));
    assert_eq!(
        catalog.variants_for("openrouter/anthropic/claude-sonnet-5"),
        ["off", "xhigh", "max"]
    );
}

#[test]
fn pi_builtin_catalog_ignores_invalid_json() {
    assert!(parse_pi_builtin_catalog("not json").models.is_empty());
    assert!(parse_pi_builtin_catalog("[]").models.is_empty());
}

#[test]
fn pi_catalog_merges_authenticated_builtin_openrouter() {
    let agent = tempfile::tempdir().unwrap();
    fs::write(
        agent.path().join("models-store.json"),
        r#"{"xai":{"models":[{"id":"grok-4.5","provider":"xai"}]}}"#,
    )
    .unwrap();
    fs::write(
        agent.path().join("auth.json"),
        r#"{"openrouter":{"type":"api_key","key":"sk-test"},"xai":{"type":"oauth"}}"#,
    )
    .unwrap();

    let data = tempfile::tempdir().unwrap();
    fs::write(
        data.path().join("openrouter.json"),
        r#"{
          "openai-completions": {
            "moonshotai/kimi-k2.6": {
              "id": "moonshotai/kimi-k2.6",
              "provider": "openrouter"
            }
          }
        }"#,
    )
    .unwrap();
    fs::write(
        data.path().join("google.json"),
        r#"{
          "google-generative-ai": {
            "gemini-3.1-pro": {"id": "gemini-3.1-pro", "provider": "google"}
          }
        }"#,
    )
    .unwrap();

    let catalog = load_pi_catalog(agent.path(), Some(data.path()));
    assert!(catalog.models.contains(&"xai/grok-4.5".to_string()));
    assert!(
        catalog
            .models
            .contains(&"openrouter/moonshotai/kimi-k2.6".to_string())
    );
    assert!(!catalog.models.iter().any(|m| m.starts_with("google/")));
}

#[test]
fn pi_catalog_skips_builtin_without_auth() {
    let agent = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    fs::write(
        data.path().join("openrouter.json"),
        r#"{
          "openai-completions": {
            "auto": {"id": "auto", "provider": "openrouter"}
          }
        }"#,
    )
    .unwrap();

    let catalog = load_pi_catalog(agent.path(), Some(data.path()));
    assert!(catalog.models.is_empty());
}

#[test]
fn pi_catalog_store_wins_over_builtin_duplicate() {
    let agent = tempfile::tempdir().unwrap();
    fs::write(
        agent.path().join("models-store.json"),
        r#"{
          "openrouter": {
            "models": [
              {"id":"auto","provider":"openrouter","thinking":["low","high"]}
            ]
          }
        }"#,
    )
    .unwrap();
    fs::write(
        agent.path().join("auth.json"),
        r#"{"openrouter":{"type":"api_key","key":"sk-test"}}"#,
    )
    .unwrap();
    let data = tempfile::tempdir().unwrap();
    fs::write(
        data.path().join("openrouter.json"),
        r#"{
          "openai-completions": {
            "auto": {"id": "auto", "provider": "openrouter"}
          }
        }"#,
    )
    .unwrap();

    let catalog = load_pi_catalog(agent.path(), Some(data.path()));
    assert_eq!(catalog.models, vec!["openrouter/auto".to_string()]);
    assert_eq!(catalog.variants_for("openrouter/auto"), ["low", "high"]);
}

#[test]
fn pi_builtin_data_dir_walks_from_pi_command() {
    let root = tempfile::tempdir().unwrap();
    let data = root
        .path()
        .join("node_modules")
        .join("@earendil-works")
        .join("pi-ai")
        .join("dist")
        .join("providers")
        .join("data");
    fs::create_dir_all(&data).unwrap();
    let command = root.path().join("dist").join("cli.js");
    fs::create_dir_all(command.parent().unwrap()).unwrap();
    fs::write(&command, "#!/usr/bin/env node\n").unwrap();

    let found = pi_builtin_data_dir(command.to_str().unwrap()).expect("catalog dir");
    assert_eq!(found, data);
}

#[test]
fn installed_pi_openrouter_catalog_parses_when_pi_is_on_path() {
    let Some(data) = pi_builtin_data_dir("pi") else {
        return;
    };
    let path = data.join("openrouter.json");
    let Ok(text) = fs::read_to_string(&path) else {
        return;
    };
    let parsed = parse_pi_builtin_catalog(&text);
    assert!(
        parsed
            .models
            .iter()
            .any(|model| model.starts_with("openrouter/")),
        "installed {} should yield openrouter selectors",
        path.display()
    );

    let agent = tempfile::tempdir().unwrap();
    fs::write(
        agent.path().join("auth.json"),
        r#"{"openrouter":{"type":"api_key","key":"x"}}"#,
    )
    .unwrap();
    let catalog = load_pi_catalog(agent.path(), Some(&data));
    assert!(
        catalog.models.len() > 100,
        "expected a full OpenRouter catalog, got {}",
        catalog.models.len()
    );
    assert!(
        catalog
            .models
            .iter()
            .any(|model| model == "openrouter/auto" || model.starts_with("openrouter/"))
    );
}

#[test]
fn cached_opencode_catalog_is_non_blocking_on_cold_cache() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock")
        .as_nanos();
    let command = format!("/definitely/missing/opencode-{unique}");
    let started = std::time::Instant::now();

    assert!(cached_opencode_catalog(&command).is_none());

    assert!(started.elapsed() < std::time::Duration::from_millis(50));
}

#[test]
fn recent_models_history_moves_latest_first_and_dedupes() {
    let dir = tempfile::tempdir().unwrap();
    Storage::new(dir.path()).init_board().unwrap();
    assert!(recent_models(dir.path()).is_empty());

    record_recent_model(dir.path(), "a/one");
    record_recent_model(dir.path(), "b/two");
    record_recent_model(dir.path(), "a/one");
    assert_eq!(recent_models(dir.path()), ["a/one", "b/two"]);
}

#[test]
fn revert_prompt_is_restrictive() {
    let task = Task::new("TASK-777", "Undo bad edit");
    let prompt = build_agent_prompt(
        std::path::Path::new("/repo"),
        &task,
        "ses-revert",
        true,
        Role::Executor,
    )
    .unwrap();

    assert!(prompt.contains("revert agent"));
    assert!(prompt.contains("Restore every file from /repo/.kanban/backups/TASK-777/"));
    assert!(prompt.contains("Do not make unrelated edits"));
    assert!(prompt.contains("KANBAN_CMD is set"));
    assert!(prompt.contains("\"$KANBAN_CMD\" done TASK-777 --session ses-revert --agent"));
}

#[test]
fn opencode_agent_list_parser_prefers_matching_token() {
    let list = "- oh-my-openagent:hephaestus Senior worker\n- prometheus planner";
    assert_eq!(
        parse_opencode_agent_list(list, "hephaestus"),
        Some("oh-my-openagent:hephaestus".to_string())
    );
}

/// Real `opencode agent list` lines are `<registered name> (<mode>)` where the
/// name may contain spaces and zero-width ordering characters; `--agent` needs
/// the full name verbatim, only without the mode marker.
#[test]
fn opencode_agent_list_parser_keeps_full_name_before_mode_marker() {
    let list = "build (subagent)\n\u{200B}\u{200B}Hephaestus - Deep Agent (primary)\n\u{200B}Sisyphus - Ultraworker (primary)";
    assert_eq!(
        parse_opencode_agent_list(list, "hephaestus"),
        Some("\u{200B}\u{200B}Hephaestus - Deep Agent".to_string())
    );
    assert_eq!(
        parse_opencode_agent_list(list, "sisyphus"),
        Some("\u{200B}Sisyphus - Ultraworker".to_string())
    );
}

fn write_agent_config(project: &std::path::Path, body: &str) {
    let config = format!(
        "columns:\n- name: To Do\n  id: todo\n- name: In Progress\n  id: in_progress\n- name: Review\n  id: review\n- name: Done\n  id: done\nrules:\n  one_task_per_instance: true\n  user_only_review_to_done: true\n  auto_move_on_assign: true\n  auto_move_on_complete: true\n  questions_go_to_review: false\n  auto_launch_on_delegate: true\n  auto_launch_chained: true\nthresholds:\n  context_embed_max_size: 5120\n  context_warning: 51200\n  context_auto_compact: 102400\n  context_summary_max_length: 5000\n  session_heartbeat_timeout: 300\n  question_poll_interval: 0\n  question_wait_timeout: 0\n{body}"
    );
    fs::write(project.join(".kanban/config.yaml"), config).unwrap();
}

#[test]
fn primary_orchestrator_launch_checks_delegation_caps() {
    let (dir, storage) = common::temp_board();
    let task = storage.create_task(NewTask::titled("Research")).unwrap();
    let build = |task: &Task, revert| build_launch_plan(dir.path(), task, "ses-caps", revert);
    for (caps, expected) in [
        ("  subagents: {max_depth: 0}", "max_depth to at least 1"),
        ("  subagents: {max_children: 0}", "has 0 child slots"),
        ("  subagents: {max_children: 1}", "has 1 child slots"),
        ("  spawn: {max_children: 0}", "has 0 child slots"),
    ] {
        write_agent_config(
            dir.path(),
            &format!(
                "auto_launch: {{role: orchestrator, auto_complete_on_exit: true}}\norchestration:\n{caps}\n"
            ),
        );
        for phase in [None, Some(RunPhase::Execute)] {
            let mut primary = task.clone();
            primary.run_phase = phase;
            let error = build(&primary, false).unwrap_err().to_string();
            assert!(error.contains(expected), "{error}");
        }
    }
    assert!(!dir.path().join(".kanban/logs/ses-caps.prompt.txt").exists());
    let revert = build(&task, true).unwrap();
    assert!(revert.prompt.contains("revert agent"));
    assert!(revert.auto_complete_on_exit);
    for phase in [
        RunPhase::Orchestrate,
        RunPhase::Promptmax,
        RunPhase::Design,
        RunPhase::Review,
    ] {
        let mut special = task.clone();
        special.run_phase = Some(phase);
        assert!(
            build(&special, false).unwrap().auto_complete_on_exit,
            "{phase:?}"
        );
    }
    let mut sub = task.clone();
    sub.kind = Some(TaskKind::Subagent);
    let subagent = build(&sub, false).unwrap();
    assert!(subagent.prompt.contains("Role: subagent"));
    assert!(subagent.auto_complete_on_exit);
    write_agent_config(
        dir.path(),
        "auto_launch: {role: executor, auto_complete_on_exit: true}\norchestration:\n  subagents: {max_children: 0, max_depth: 0}\n",
    );
    let executor = build(&task, false).unwrap();
    assert!(executor.prompt.contains("solo primary agent"));
    assert!(executor.auto_complete_on_exit);

    write_agent_config(
        dir.path(),
        "auto_launch: {role: orchestrator, auto_complete_on_exit: true}\norchestration:\n  subagents: {max_children: 2}\n",
    );
    let orchestrator = build(&task, false).unwrap();
    assert!(!orchestrator.auto_complete_on_exit);
    let mut execute = task;
    execute.run_phase = Some(RunPhase::Execute);
    assert!(!build(&execute, false).unwrap().auto_complete_on_exit);
    let prompt = orchestrator.prompt;
    assert!(prompt.contains("Two slots cover research-only work"));
    assert!(prompt.contains("Reserve a slot for independent review"));
    assert!(prompt.contains("Raise orchestration.subagents.max_children to <required total>"));
}

#[test]
fn cli_done_reports_refused_completion_and_keeps_repeated_success() {
    let work = tempfile::tempdir().unwrap();
    let store = tempfile::tempdir().unwrap();
    let project = ProjectStore::at(store.path())
        .add(work.path(), None)
        .unwrap()
        .project;
    let ops = Operations::for_project(&project);
    ops.storage.init_board().unwrap();
    let configure = |role| {
        write_agent_config(
            ops.data_root(),
            &format!(
                "notifications: {{enabled: false}}\nauto_launch: {{enabled: false, role: {role}}}\n"
            ),
        );
    };
    configure("orchestrator");
    let task = ops
        .create_task(NewTask::titled("Guarded completion"))
        .unwrap();
    let session = "ses-cli-done";
    ops.take_task(&task.id, session, true).unwrap().unwrap();
    ContextManager::new(ops.data_root())
        .append_context(&task.id, "Research findings", "agent", &ops.storage)
        .unwrap();
    let done = || {
        let mut cmd = assert_cmd::Command::cargo_bin("kanban4ai").unwrap();
        cmd.current_dir(work.path())
            .env("KANBAN_HOME", store.path())
            .env_remove("KANBAN_PROJECT")
            .env_remove("KANBAN_TASK_ID")
            .env_remove("KANBAN_SESSION")
            .args(["done", &task.id, "--session", session, "--agent"]);
        cmd.assert()
    };
    done()
        .code(1)
        .stderr(predicates::str::contains("requires a successful subagent"));
    assert_eq!(
        ops.get_task(&task.id).unwrap().unwrap().status,
        TaskStatus::InProgress
    );

    configure("executor");
    done()
        .success()
        .stdout(predicates::str::contains("marked as review"));
    done().success().stdout(predicates::str::contains(
        "already completed by this session",
    ));
}

fn post_with_test_origin(
    root: &std::path::Path,
    task_id: &str,
    author: &str,
    body: &str,
    origin: &str,
) {
    let manager = ThreadManager::new(root).unwrap();
    let posted = manager
        .post(
            task_id,
            MessageRole::Agent,
            MessageKind::Context,
            body,
            None,
            vec![],
            Some(author.to_string()),
        )
        .unwrap();
    let mut thread = manager.load(task_id).unwrap();
    thread
        .messages
        .iter_mut()
        .find(|message| message.id == posted.id)
        .unwrap()
        .origin = Some(origin.to_string());
    manager.save(task_id, &mut thread).unwrap();
}

fn has_arg_pair(args: &[String], key: &str, value: &str) -> bool {
    args.windows(2)
        .any(|pair| pair[0] == key && pair[1] == value)
}

#[test]
fn project_default_readonly_reaches_launch_prompt_and_unsupported_presets_fail() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path());
    storage.init_board().unwrap();
    std::fs::write(
        dir.path().join(".kanban/config.yaml"),
        "default_permission: readonly\nauto_launch:\n  default_agent: claude\n",
    )
    .unwrap();
    let task = storage
        .create_task(NewTask::titled("Default restriction"))
        .unwrap();
    let plan =
        kanban4ai::agent::build_launch_plan(dir.path(), &task, "ses-permission", false).unwrap();
    assert!(plan.prompt.contains("Readonly mode (mandatory)"));
    assert!(plan.permission_warning.is_some());
    assert!(
        plan.args
            .iter()
            .any(|a| a.starts_with("--disallowedTools="))
    );
    let mut task = task;
    task.agent_backend = Some("kimi".into());
    task.set_permission(Some("edits".into()));
    let error = kanban4ai::agent::build_launch_plan(dir.path(), &task, "ses-unsupported", false)
        .unwrap_err();
    assert!(error.to_string().contains("edits"));
    assert!(error.to_string().contains("kimi"));
}

#[test]
fn promptmaxer_prompt_researches_in_english_and_writes_the_brief() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path());
    storage.init_board().unwrap();
    write_agent_config(dir.path(), "auto_launch:\n  role: orchestrator\n");
    let mut task = storage
        .create_task(NewTask {
            title: "Добавить вход".into(),
            description: "Пользователи входят через OAuth".into(),
            silence: true,
            ..Default::default()
        })
        .unwrap();
    task.run_phase = Some(RunPhase::Promptmax);
    storage.save_task(&task).unwrap();

    let prompt = build_agent_prompt(dir.path(), &task, "ses-pm", false, Role::Promptmaxer).unwrap();
    let brief = Roots::same(dir.path()).promptmax_brief("TASK-001");

    assert!(prompt.contains("PROMPTMAXER"), "{prompt}");
    assert!(prompt.contains("Role: promptmaxer"), "{prompt}");
    assert!(prompt.contains(&brief.display().to_string()), "{prompt}");
    assert!(prompt.contains("English only, strictly"), "{prompt}");
    assert!(prompt.contains("Response language (mandatory section)"));
    assert!(prompt.contains("8. Subagents"));
    assert!(
        prompt.contains("Style: EXPANDED"),
        "default style is expanded"
    );
    assert!(!prompt.contains("Style: MEGA"));
    assert!(prompt.contains("Silence mode: the executor cannot ask"));
    assert!(
        prompt.contains("Subagents: allowed for this task"),
        "{prompt}"
    );
    assert!(prompt.contains("\"$KANBAN_CMD\" done TASK-001 --session ses-pm --agent"));
    assert!(prompt.contains("Пользователи входят через OAuth"));
    assert!(!prompt.contains("Before editing an existing file"));
}

#[test]
fn promptmaxer_prompt_follows_the_mega_style() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path());
    storage.init_board().unwrap();
    write_agent_config(
        dir.path(),
        "orchestration:\n  designer:\n    promptmax:\n      enabled: true\n      style: mega\n",
    );
    let mut task = storage.create_task(NewTask::titled("Fix it")).unwrap();
    task.run_phase = Some(RunPhase::Promptmax);
    storage.save_task(&task).unwrap();

    let prompt = build_agent_prompt(dir.path(), &task, "ses-pm", false, Role::Promptmaxer).unwrap();
    assert!(prompt.contains("Style: MEGA"), "{prompt}");
    assert!(prompt.contains("Common mistakes to avoid"));
    assert!(!prompt.contains("Style: EXPANDED"));
}

#[test]
fn executor_prompt_carries_the_brief_only_after_a_finished_pass() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path());
    storage.init_board().unwrap();
    let mut task = storage.create_task(NewTask::titled("Fix it")).unwrap();
    let brief = Roots::same(dir.path()).promptmax_brief(&task.id);
    fs::create_dir_all(brief.parent().unwrap()).unwrap();
    fs::write(&brief, "## Goal\nPatch src/lib.rs:10 only.\n").unwrap();

    let stale = build_agent_prompt(dir.path(), &task, "ses-x", false, Role::Executor).unwrap();
    assert!(!stale.contains("Patch src/lib.rs:10 only."), "{stale}");

    task.promptmaxed = true;
    let prompt = build_agent_prompt(dir.path(), &task, "ses-x", false, Role::Executor).unwrap();
    assert!(prompt.contains("Prepared brief"), "{prompt}");
    assert!(prompt.contains("Patch src/lib.rs:10 only."), "{prompt}");
    task.run_phase = Some(RunPhase::Design);
    let design = build_agent_prompt(dir.path(), &task, "ses-d", false, Role::Designer).unwrap();
    assert!(design.contains("Patch src/lib.rs:10 only."), "{design}");
}

#[test]
fn nonempty_decision_index_is_inlined_and_does_not_ask_for_the_tool() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path());
    storage.init_board().unwrap();
    let mut created = kanban4ai::core::decision::NewDecision::titled("Keep the cache");
    created.summary = "Do not drop the cache on retry".into();
    created.body = "SECRET-BODY-NOT-IN-PROMPT".into();
    kanban4ai::core::decision::DecisionStore::new(dir.path())
        .create(created)
        .unwrap();
    let task = storage.create_task(NewTask::titled("Follow it")).unwrap();
    let prompt = build_agent_prompt(dir.path(), &task, "ses-dec", false, Role::Executor).unwrap();
    assert!(prompt.contains("Keep the cache"), "{prompt}");
    assert!(
        prompt.contains("Do not drop the cache on retry"),
        "{prompt}"
    );
    assert!(prompt.contains("do not run decision index"), "{prompt}");
    assert!(
        prompt.contains("decision list --all --tag <tag>"),
        "{prompt}"
    );
    assert!(prompt.contains("decision show <D-ID>"), "{prompt}");
    assert!(
        prompt.contains("Stale active: do not use it until the human confirms"),
        "{prompt}"
    );
    assert!(!prompt.contains("SECRET-BODY-NOT-IN-PROMPT"), "{prompt}");
    assert!(!prompt.contains("mandatory, before work"), "{prompt}");

    let mut silent = task.clone();
    silent.silence = true;
    let silent_prompt =
        build_agent_prompt(dir.path(), &silent, "ses-dec", false, Role::Executor).unwrap();
    assert!(silent_prompt.contains("\"$KANBAN_CMD\" suggest TASK-001 <what you skipped>"));
    assert!(!silent_prompt.contains("until the human confirms"));

    let mut child = task.clone();
    child.parent_task = Some(task.id.clone());
    child.kind = Some(TaskKind::Subagent);
    let child_prompt =
        build_agent_prompt(dir.path(), &child, "ses-child", false, Role::Executor).unwrap();
    assert!(child_prompt.contains("Keep the cache"), "{child_prompt}");
    assert!(child_prompt.contains("Name it in the summary so the parent can ask the human."));
    assert!(!child_prompt.contains("SECRET-BODY-NOT-IN-PROMPT"));
}

#[test]
fn result_digest_skips_kanban_wake_notes() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path());
    storage.init_board().unwrap();
    let task = storage.create_task(NewTask::titled("Digest")).unwrap();
    let threads = ThreadManager::new(dir.path()).unwrap();
    threads
        .post(
            &task.id,
            MessageRole::Agent,
            MessageKind::Context,
            "the real conclusion",
            None,
            vec![],
            Some("agent".into()),
        )
        .unwrap();
    threads
        .post(
            &task.id,
            MessageRole::System,
            MessageKind::Context,
            "Subagents finished: TASK-002 done\n| id | state |\n| TASK-002 | done | huge roster that must not spend the upstream budget",
            None,
            vec![],
            Some("kanban".into()),
        )
        .unwrap();
    let digest = kanban4ai::core::context::result_digest(&threads, &task.id, 80).unwrap();
    assert!(digest.contains("the real conclusion"), "{digest}");
    assert!(!digest.contains("Subagents finished"), "{digest}");
    assert!(!digest.contains("huge roster"), "{digest}");
}

#[test]
fn result_digest_latest_keeps_only_the_newest_entry() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path());
    storage.init_board().unwrap();
    let task = storage.create_task(NewTask::titled("Digest")).unwrap();
    let threads = ThreadManager::new(dir.path()).unwrap();
    for (author, body) in [
        ("agent", "older intermediate note"),
        ("agent", "the final conclusion"),
    ] {
        threads
            .post(
                &task.id,
                MessageRole::Agent,
                MessageKind::Context,
                body,
                None,
                vec![],
                Some(author.into()),
            )
            .unwrap();
    }
    let digest = kanban4ai::core::context::result_digest_latest(&threads, &task.id, 200).unwrap();
    assert!(digest.contains("the final conclusion"), "{digest}");
    assert!(!digest.contains("older intermediate note"), "{digest}");
}

#[test]
fn wake_history_replays_only_the_newest_note() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path());
    storage.init_board().unwrap();
    let task = storage.create_task(NewTask::titled("Replay")).unwrap();
    post_with_test_origin(
        dir.path(),
        &task.id,
        "human",
        "human said keep this",
        "human",
    );
    post_system_kanban(
        dir.path(),
        &task.id,
        "Subagents finished: TASK-OLD done\n| id | state |\n| TASK-OLD | done |",
    );
    post_system_kanban(
        dir.path(),
        &task.id,
        "Subagents finished: TASK-NEW done. Read each with kanban sub output <id>.\n| id | state |\n| TASK-NEW | done |",
    );
    post_with_test_origin(
        dir.path(),
        &task.id,
        "human",
        "Subagents finished: kept because a human wrote it",
        "human",
    );
    let prompt = build_agent_prompt(dir.path(), &task, "ses-new", false, Role::Executor).unwrap();
    assert_eq!(prompt.matches("Subagents finished:").count(), 2, "{prompt}");
    assert!(
        prompt.contains("Subagents finished: TASK-NEW done"),
        "{prompt}"
    );
    assert!(!prompt.contains("TASK-OLD"), "{prompt}");
    assert!(!prompt.contains("Read each"), "{prompt}");
    assert!(!prompt.contains("| id |"), "{prompt}");
    assert!(prompt.contains("human said keep this"), "{prompt}");
    assert!(prompt.contains("kept because a human wrote it"), "{prompt}");
}

#[test]
fn sub_wait_resume_of_reopens_native_session_without_auto_resumes() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path());
    storage.init_board().unwrap();
    write_agent_config(
        dir.path(),
        r#"auto_launch:
  enabled: true
  default_agent: codex
notifications:
  enabled: false
agents:
  codex:
    command: codex
"#,
    );
    let mut task = storage.create_task(NewTask::titled("Wake resume")).unwrap();
    task.agent_backend = Some("codex".into());
    task.auto_resumes = 0;
    task.crash_restarts = 0;
    storage.save_task(&task).unwrap();

    let sessions = SessionManager::new(dir.path());
    let mut previous = sessions
        .link_named_session(&task.id, "ses-waited", "waited")
        .unwrap();
    previous.status = kanban4ai::core::models::SessionStatus::Closed;
    previous.ended_at = Some(previous.last_seen);
    sessions.save_session(&previous).unwrap();
    provenance::write_manifest(
        &storage.provenance_dir,
        &InputManifest {
            session_id: previous.id.clone(),
            backend: "codex".into(),
            backend_session_id: Some("codex-waited-thread".into()),
            ..InputManifest::default()
        },
    )
    .unwrap();

    let mut current = sessions
        .link_named_session(&task.id, "ses-wake", "wake")
        .unwrap();
    current.resume_of = Some(previous.id.clone());
    sessions.save_session(&current).unwrap();

    let plan = build_launch_plan(dir.path(), &task, "ses-wake", false).unwrap();
    assert_eq!(
        plan.args.get(0..3),
        Some(
            &[
                "exec".to_string(),
                "resume".to_string(),
                "codex-waited-thread".to_string()
            ][..]
        )
    );
    assert!(
        plan.prompt.starts_with("Resume kanban4ai task"),
        "{}",
        plan.prompt
    );
    assert!(
        !plan.prompt.contains("Before editing an existing file"),
        "{}",
        plan.prompt
    );
    assert_eq!(
        storage.load_task(&task.id).unwrap().unwrap().auto_resumes,
        0
    );

    let fresh = build_launch_plan(dir.path(), &task, "ses-human", false).unwrap();
    assert!(fresh.resumed_backend_session.is_none());
    assert!(
        fresh.prompt.contains("Before editing an existing file"),
        "{}",
        fresh.prompt
    );
}

fn post_system_kanban(root: &std::path::Path, task_id: &str, body: &str) {
    let manager = ThreadManager::new(root).unwrap();
    let posted = manager
        .post(
            task_id,
            MessageRole::System,
            MessageKind::Context,
            body,
            None,
            vec![],
            Some("kanban".into()),
        )
        .unwrap();
    let mut thread = manager.load(task_id).unwrap();
    thread
        .messages
        .iter_mut()
        .find(|message| message.id == posted.id)
        .unwrap()
        .origin = Some("kanban".into());
    manager.save(task_id, &mut thread).unwrap();
}
