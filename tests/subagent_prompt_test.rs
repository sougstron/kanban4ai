//! Subagents v2, part 2 (TASK-595): the subagent's own short prompt, the
//! parent's controls, and the summary as the subagent's result.

mod common;

use kanban4ai::agent::{build_agent_prompt, build_resume_prompt};
use kanban4ai::core::config::Config;
use kanban4ai::core::context::ContextManager;
use kanban4ai::core::global::GlobalConfig;
use kanban4ai::core::models::{Role, SubCollected, SubState, Task};
use kanban4ai::core::operations::Operations;
use kanban4ai::core::storage::NewTask;
use kanban4ai::core::subagents::{SubSpawnRequest, SubWait};
use kanban4ai::core::thread::ThreadManager;
use std::fs;

/// Bytes a subagent's prompt may take without its task text.
const SUBAGENT_PROMPT_BUDGET: usize = 2048;

fn parent(ops: &Operations) -> Task {
    let mut cfg = ops.config.load_raw().unwrap();
    cfg.auto_launch.insert("role".into(), "orchestrator".into());
    ops.config.save(&cfg).unwrap();
    let task = ops
        .create_task(NewTask {
            title: "Parent".into(),
            silence: true,
            ..Default::default()
        })
        .unwrap();
    ops.take_task(&task.id, "ses-parent", true)
        .unwrap()
        .unwrap()
}

fn spawn_with(ops: &Operations, parent: &Task, request: SubSpawnRequest) -> Task {
    ops.sub_spawn(
        SubSpawnRequest {
            parent_id: parent.id.clone(),
            ..request
        },
        "ses-parent",
    )
    .unwrap()
}

fn spawn(ops: &Operations, parent: &Task, title: &str) -> Task {
    spawn_with(
        ops,
        parent,
        SubSpawnRequest {
            title: title.into(),
            description: "Find the cache bug".into(),
            ..Default::default()
        },
    )
}

fn load(ops: &Operations, id: &str) -> Task {
    ops.get_task(id).unwrap().unwrap()
}

fn set_project_instructions(ops: &Operations, text: &str) {
    let mut cfg = ops.config.load_raw().unwrap();
    cfg.instructions = text.into();
    ops.config.save(&cfg).unwrap();
}

#[test]
fn subagent_prompt_is_short_and_carries_no_board_rules() {
    let (dir, ops, _recorder) = common::ops_with_recorder(true);
    let parent = parent(&ops);
    let child = load(&ops, &spawn(&ops, &parent, "Research").id);
    let session = child.session.clone().unwrap();
    let prompt = build_agent_prompt(dir.path(), &child, &session, false, Role::Executor).unwrap();

    for banned in [
        "Column ownership",
        "spawn",
        "Review",
        "suggest",
        "detach",
        "waiting",
        "heartbeat",
        "result ",
        "backups",
    ] {
        assert!(!prompt.contains(banned), "{banned:?} in:\n{prompt}");
    }
    assert!(
        prompt.contains("Project decisions: none on this board. Do not run decision index."),
        "{prompt}"
    );
    assert!(!prompt.contains("decision list --all --tag <tag>"));
    assert!(!prompt.contains("decision show <D-ID>"));
    assert!(!prompt.contains("Name it in the summary so the parent can ask the human."));
    assert!(!prompt.contains("decision show D-"));
    assert!(prompt.contains(&format!(
        "\"$KANBAN_CMD\" sub done {} --session {session} --summary",
        child.id
    )));
    assert!(prompt.contains(&parent.id));
    assert!(prompt.contains("Role: subagent"));
    assert!(prompt.contains("Workflow: investigate the assigned slice"));
    for requirement in [
        "FIRST LINE is a one-line outcome",
        "`Files: <changed or inspected paths>`",
        "Changes:, Checks: (commands and outcomes), Decisions:, Risks:",
        "paths/lines or logs",
        "not patches or transcripts",
    ] {
        assert!(prompt.contains(requirement), "missing {requirement}");
    }
    assert!(prompt.contains("foreground"));
    assert!(prompt.contains("Never ask"));
    let without_task = prompt.replace("Find the cache bug", "");
    assert!(
        without_task.len() <= SUBAGENT_PROMPT_BUDGET,
        "subagent prompt is {} bytes without its task:\n{without_task}",
        without_task.len()
    );

    // Readonly adds one line, still within budget.
    let readonly = spawn_with(
        &ops,
        &parent,
        SubSpawnRequest {
            title: "Look only".into(),
            readonly: true,
            ..Default::default()
        },
    );
    let readonly = load(&ops, &readonly.id);
    let prompt = build_agent_prompt(
        dir.path(),
        &readonly,
        readonly.session.as_deref().unwrap(),
        false,
        Role::Executor,
    )
    .unwrap();
    assert!(prompt.contains("Readonly (mandatory)"));
    assert!(prompt.len() <= SUBAGENT_PROMPT_BUDGET);
}

#[test]
fn subagent_instructions_reach_only_subagents_and_project_ones_never_do() {
    let (dir, ops, _recorder) = common::ops_with_recorder(true);
    set_project_instructions(&ops, "PROJECT-WIDE RULE");
    let instructions = dir.path().join(".kanban/instructions");
    fs::create_dir_all(&instructions).unwrap();
    fs::write(instructions.join("subagent.md"), "SUBAGENT-ONLY RULE\n").unwrap();
    fs::write(instructions.join("executor.md"), "EXECUTOR-ONLY RULE\n").unwrap();
    fs::write(
        instructions.join("orchestrator.md"),
        "ORCHESTRATOR-ONLY RULE\n",
    )
    .unwrap();
    let parent = parent(&ops);
    let child = load(&ops, &spawn(&ops, &parent, "Research").id);

    let sub_prompt = build_agent_prompt(
        dir.path(),
        &child,
        child.session.as_deref().unwrap(),
        false,
        Role::Executor,
    )
    .unwrap();
    assert!(sub_prompt.contains("SUBAGENT-ONLY RULE"));
    assert!(!sub_prompt.contains("PROJECT-WIDE RULE"));
    assert!(!sub_prompt.contains("EXECUTOR-ONLY RULE"));

    let sub_resume = build_resume_prompt(
        dir.path(),
        &child,
        "ses-sub-2",
        child.session.as_deref().unwrap(),
        Role::Executor,
    )
    .unwrap();
    assert!(sub_resume.contains("SUBAGENT-ONLY RULE"));
    assert!(sub_resume.contains("Role: subagent"));
    assert!(sub_resume.contains("Workflow: continue the assigned slice"));
    assert!(sub_resume.contains("KANBAN_CMD is set to the current kanban4ai executable"));
    assert!(sub_resume.contains("\"$KANBAN_CMD\" sub done"));
    assert!(!sub_resume.contains("PROJECT-WIDE RULE"));
    assert!(!sub_resume.contains("suggest"));
    assert!(!sub_resume.contains("heartbeat"));
    assert!(
        sub_resume.contains("Project decisions: none on this board. Do not run decision index.")
    );
    assert!(!sub_resume.contains("decision show <D-ID>"));
    assert!(!sub_resume.contains("Name it in the summary"));

    let parent_prompt =
        build_agent_prompt(dir.path(), &parent, "ses-parent", false, Role::Executor).unwrap();
    assert!(!parent_prompt.contains("SUBAGENT-ONLY RULE"));
    assert!(parent_prompt.contains("PROJECT-WIDE RULE"));
    assert!(parent_prompt.contains("ORCHESTRATOR-ONLY RULE"));
    assert!(!parent_prompt.contains("EXECUTOR-ONLY RULE"));
    // The parent's thread never reaches the subagent.
    ThreadManager::new(dir.path())
        .unwrap()
        .post_board_note(&parent.id, "PARENT-THREAD-SECRET")
        .unwrap();
    ContextManager::new(dir.path())
        .append_context(&parent.id, "PARENT-CONTEXT-SECRET", "agent", &ops.storage)
        .unwrap();
    let sub_prompt = build_agent_prompt(
        dir.path(),
        &child,
        child.session.as_deref().unwrap(),
        false,
        Role::Executor,
    )
    .unwrap();
    assert!(!sub_prompt.contains("PARENT-CONTEXT-SECRET"));
    assert!(!sub_prompt.contains("PARENT-THREAD-SECRET"));
}

#[test]
fn global_prompt_text_is_segregated_on_fresh_and_resume_prompts() {
    let (dir, mut ops, _recorder) = common::ops_with_recorder(true);
    let global_path = dir.path().join("global.yaml");
    let global = GlobalConfig {
        instructions: "GLOBAL-COMMON".into(),
        subagent_instructions: "GLOBAL-SUBAGENT".into(),
        ..Default::default()
    };
    std::fs::write(&global_path, serde_yaml_ng::to_string(&global).unwrap()).unwrap();
    let role_dir = dir.path().join(".kanban/instructions");
    fs::create_dir_all(&role_dir).unwrap();
    fs::write(role_dir.join("orchestrator.md"), "ROLE-ONLY").unwrap();
    ops.config = Config::new(dir.path()).with_global_file(Some(global_path.clone()));

    let parent = parent(&ops);
    let child = load(&ops, &spawn(&ops, &parent, "Research").id);
    let roots =
        kanban4ai::core::project::Roots::same(dir.path()).with_global_file(Some(&global_path));
    let sub = build_agent_prompt(
        roots,
        &child,
        child.session.as_deref().unwrap(),
        false,
        Role::Executor,
    )
    .unwrap();
    assert!(sub.contains("GLOBAL-SUBAGENT"));
    assert!(!sub.contains("GLOBAL-COMMON"));
    assert!(sub.find("Role: subagent") < sub.find("GLOBAL-SUBAGENT"));
    let roots =
        kanban4ai::core::project::Roots::same(dir.path()).with_global_file(Some(&global_path));
    let resume = build_resume_prompt(
        roots,
        &child,
        "ses-sub-resume",
        child.session.as_deref().unwrap(),
        Role::Executor,
    )
    .unwrap();
    assert!(resume.contains("GLOBAL-SUBAGENT"));
    assert!(!resume.contains("GLOBAL-COMMON"));
    assert!(resume.find("Role: subagent") < resume.find("GLOBAL-SUBAGENT"));

    let roots =
        kanban4ai::core::project::Roots::same(dir.path()).with_global_file(Some(&global_path));
    let fresh = build_agent_prompt(roots, &parent, "ses-parent", false, Role::Reviewer).unwrap();
    assert!(fresh.contains("GLOBAL-COMMON"));
    assert!(!fresh.contains("GLOBAL-SUBAGENT"));
    let roots =
        kanban4ai::core::project::Roots::same(dir.path()).with_global_file(Some(&global_path));
    let resumed = build_resume_prompt(
        roots,
        &parent,
        "ses-parent-resume",
        "ses-parent",
        Role::Designer,
    )
    .unwrap();
    assert!(resumed.contains("GLOBAL-COMMON"));
    assert!(!resumed.contains("GLOBAL-SUBAGENT"));

    let roots =
        kanban4ai::core::project::Roots::same(dir.path()).with_global_file(Some(&global_path));
    let fresh = build_agent_prompt(roots, &parent, "ses-parent", false, Role::Executor).unwrap();
    assert!(fresh.contains("ROLE-ONLY"));
    assert!(fresh.find("ROLE-ONLY") < fresh.find("GLOBAL-COMMON"));
    let roots =
        kanban4ai::core::project::Roots::same(dir.path()).with_global_file(Some(&global_path));
    let resumed = build_resume_prompt(
        roots,
        &parent,
        "ses-parent-resume-2",
        "ses-parent",
        Role::Executor,
    )
    .unwrap();
    assert!(resumed.contains("ROLE-ONLY"));
    assert!(resumed.find("ROLE-ONLY") < resumed.find("GLOBAL-COMMON"));
}

#[test]
fn auto_delegation_is_optional_on_launch_and_resume() {
    let (dir, ops, _) = common::ops_with_recorder(true);
    let mut task = parent(&ops);
    task.agent_role = Some("auto".into());
    for prompt in [
        build_agent_prompt(dir.path(), &task, "ses-parent", false, Role::Executor).unwrap(),
        build_resume_prompt(dir.path(), &task, "ses-next", "ses-parent", Role::Executor).unwrap(),
    ] {
        assert!(prompt.contains("Delegation is optional"));
        assert!(prompt.contains("stats --family") && prompt.contains("counterexamples"));
        assert!(!prompt.contains("All implementation goes through children"));
    }
}

#[test]
fn solo_executor_prompt_omits_global_instructions() {
    let (dir, ops, _recorder) = common::ops_with_recorder(true);
    let global_path = dir.path().join("global.yaml");
    let global = GlobalConfig {
        instructions: "GLOBAL-COMMON dedicate subagents".into(),
        subagent_instructions: "GLOBAL-SUBAGENT".into(),
        ..Default::default()
    };
    fs::write(&global_path, serde_yaml_ng::to_string(&global).unwrap()).unwrap();
    let mut cfg = ops.config.load_raw().unwrap();
    cfg.auto_launch.insert("role".into(), "executor".into());
    cfg.instructions = "PROJECT-STAYS".into();
    ops.config.save(&cfg).unwrap();
    let task = ops
        .create_task(NewTask {
            title: "Solo".into(),
            ..Default::default()
        })
        .unwrap();
    let roots =
        kanban4ai::core::project::Roots::same(dir.path()).with_global_file(Some(&global_path));
    let fresh = build_agent_prompt(roots, &task, "ses-exec", false, Role::Executor).unwrap();
    assert!(fresh.contains("Do not delegate subagents"), "{fresh}");
    assert!(fresh.contains("PROJECT-STAYS"), "{fresh}");
    assert!(
        !fresh.contains("GLOBAL-COMMON"),
        "solo executor must not receive global instructions:\n{fresh}"
    );
    let roots =
        kanban4ai::core::project::Roots::same(dir.path()).with_global_file(Some(&global_path));
    let resumed =
        build_resume_prompt(roots, &task, "ses-exec-2", "ses-exec", Role::Executor).unwrap();
    assert!(resumed.contains("PROJECT-STAYS"), "{resumed}");
    assert!(
        !resumed.contains("GLOBAL-COMMON"),
        "solo executor resume must not receive global instructions:\n{resumed}"
    );
    let roots =
        kanban4ai::core::project::Roots::same(dir.path()).with_global_file(Some(&global_path));
    let orch = build_agent_prompt(roots, &task, "ses-exec", false, Role::Orchestrator).unwrap();
    assert!(orch.contains("GLOBAL-COMMON"), "{orch}");
}

#[test]
fn context_from_parent_is_the_only_handed_over_view_and_is_capped() {
    let (dir, ops, _recorder) = common::ops_with_recorder(true);
    let mut cfg = ops.config.load_raw().unwrap();
    cfg.orchestration.insert(
        "subagents".into(),
        serde_yaml_ng::from_str("context_budget_chars: 50").unwrap(),
    );
    ops.config.save(&cfg).unwrap();
    let parent = parent(&ops);
    let child = spawn_with(
        &ops,
        &parent,
        SubSpawnRequest {
            title: "With context".into(),
            context: Some(format!("### notes.md\nKEEP-ME {}", "x".repeat(200))),
            ..Default::default()
        },
    );
    let child = load(&ops, &child.id);
    let prompt = build_agent_prompt(
        dir.path(),
        &child,
        child.session.as_deref().unwrap(),
        false,
        Role::Executor,
    )
    .unwrap();
    let section = prompt
        .split("Context from parent:\n")
        .nth(1)
        .expect("context section");
    assert!(section.contains("KEEP-ME"));
    assert!(section.contains("cut at subagents.context_budget_chars = 50"));
    assert!(!section.contains(&"x".repeat(60)));
}

#[test]
fn planner_and_orchestrator_prompts_leave_subagent_assignment_to_board() {
    let (dir, ops, _recorder) = common::ops_with_recorder(true);
    let mut parent = parent(&ops);
    parent.subagent_model = Some("executor_cheap".into());
    for role in [Role::Orchestrator, Role::Executor] {
        let fresh = build_agent_prompt(dir.path(), &parent, "ses-parent", false, role).unwrap();
        let resume =
            build_resume_prompt(dir.path(), &parent, "ses-next", "ses-parent", role).unwrap();
        for prompt in [fresh, resume] {
            for instruction in [
                "sub spawn --parent TASK-001 <title> --description <instructions> --readonly",
                "Do not pass `--backend`, `--model`, or `--effort`",
                "the board assigns the subagent model (`executor_cheap`)",
                "Wrong: `--model same`, `--model executor_cheap`, `--model codex/same`",
            ] {
                assert!(
                    prompt.contains(instruction),
                    "missing {instruction}:\n{prompt}"
                );
            }
            assert!(!prompt.to_lowercase().contains("helper model"));
        }
    }
}

#[test]
fn parent_prompt_teaches_sub_wait_not_waiting_eta() {
    let (dir, ops, _recorder) = common::ops_with_recorder(true);
    let parent = parent(&ops);
    let prompt =
        build_agent_prompt(dir.path(), &parent, "ses-parent", false, Role::Executor).unwrap();
    let block = prompt
        .split("\nSubagents (")
        .nth(1)
        .expect("subagent block")
        .split("\n\n")
        .next()
        .unwrap();
    for needle in [
        "sub spawn",
        "sub wait",
        "sub output",
        "sub merge",
        "--discard",
        "sub send",
    ] {
        assert!(block.contains(needle), "{needle} missing in:\n{block}");
    }
    assert!(block.contains("kanban plan"));
    // `waiting --eta` appears only as the prohibition.
    for line in block.lines().filter(|line| line.contains("waiting --eta")) {
        assert!(
            line.starts_with("Never put waiting --eta on subagents"),
            "{line}"
        );
    }
    assert!(block.contains("never run done for them"));
    for requirement in [
        "changed filenames in sub output",
        "on a clean handoff do not read the full patch",
        "findings, disputed decisions, suspicious files or failed checks",
        "targeted grep",
        "complete, untruncated task diff including merged work",
        "reviewer's seed is not that baseline",
        "severity and file:line evidence, or explicitly no findings",
    ] {
        assert!(block.contains(requirement), "missing {requirement}");
    }
}

#[test]
fn legacy_wakes_do_not_replay_family_tables_or_remove_human_context() {
    use kanban4ai::core::models::{Message, MessageKind, MessageRole};
    let (dir, ops, _) = common::ops_with_recorder(true);
    let parent = parent(&ops);
    let child = spawn(&ops, &parent, "Uncollected");
    let manager = ThreadManager::new(dir.path()).unwrap();
    let mut thread = manager.load(&parent.id).unwrap();
    let rows: String = (1..=49)
        .map(|id| format!("| TASK-052-{id} | done | 1m | old | obsolete |\n"))
        .collect();
    for i in 1..=40 {
        let mut msg = Message::new(
            format!("wake-{i}"),
            MessageRole::System,
            MessageKind::Context,
            format!(
                "Subagents finished: TASK-052-{i} done. Read each with kanban sub output <id>\n| id | state | time | title | summary |\n|---|---|---|---|---|\n{rows}"
            ),
        );
        msg.author = Some("kanban".into());
        msg.origin = Some("kanban".into());
        thread.messages.push(msg);
    }
    thread.messages.push(Message::new(
        "human",
        MessageRole::Human,
        MessageKind::Context,
        "Subagents finished: example\n| user | table |",
    ));
    manager.save(&parent.id, &mut thread).unwrap();
    for prompt in [
        build_agent_prompt(dir.path(), &parent, "ses-next", false, Role::Executor).unwrap(),
        build_resume_prompt(
            dir.path(),
            &parent,
            "ses-next",
            "ses-parent",
            Role::Executor,
        )
        .unwrap(),
    ] {
        assert_eq!(
            prompt
                .matches("| id | state | time | title | summary |")
                .count(),
            1
        );
        assert!(prompt.contains(&format!("| {} | running |", child.id)));
        assert!(prompt.contains("| user | table |"));
        assert!(!prompt.contains("obsolete"));
        assert!(prompt.contains("TASK-052-40 done"));
    }
    assert!(
        manager
            .load(&parent.id)
            .unwrap()
            .messages
            .iter()
            .any(|m| m.body.contains("obsolete"))
    );
}

#[test]
fn primary_orchestrator_resume_reuses_finished_investigation() {
    let (dir, ops, _recorder) = common::ops_with_recorder(true);
    let parent = parent(&ops);
    let investigation = spawn_with(
        &ops,
        &parent,
        SubSpawnRequest {
            title: "Readonly investigation".into(),
            readonly: true,
            ..Default::default()
        },
    );
    ops.sub_done(
        &investigation.id,
        load(&ops, &investigation.id).session.as_deref(),
        Some("Found the cache bug"),
    )
    .unwrap();
    ops.sub_discard(&investigation.id).unwrap();
    let implementation = spawn(&ops, &parent, "Implementation");

    let resume = build_resume_prompt(
        dir.path(),
        &parent,
        "ses-next",
        "ses-parent",
        Role::Executor,
    )
    .unwrap();
    assert!(!resume.contains("Found the cache bug"));
    assert!(resume.contains("sub list --parent TASK-001"));
    assert!(resume.contains(&format!("| {} | running |", implementation.id)));
    for instruction in [
        "Collect existing children and continue at the next incomplete step",
        "If investigation is still missing",
        "If independent review is still needed",
        "\"$KANBAN_CMD\" sub wait --session ses-next",
        "On exit 3, end your reply immediately",
        "\"$KANBAN_CMD\" sub output <id> --discard",
        "\"$KANBAN_CMD\" sub merge <id>",
        "\"$KANBAN_CMD\" sub spawn --parent TASK-001 <title> --description <instructions> --readonly --from-parent",
    ] {
        assert!(
            resume.contains(instruction),
            "missing {instruction}:\n{resume}"
        );
    }
    assert!(!resume.contains("first delegate"));
    assert!(!resume.contains("`kanban plan"));
    assert!(!resume.contains("Previous Review submission"));
}

#[test]
fn primary_orchestrator_prompts_scope_child_results_to_current_review_cycle() {
    let (dir, ops, _recorder) = common::ops_with_recorder(true);
    let mut parent = parent(&ops);
    parent.completed_at = Some(kanban4ai::core::timefmt::parse("2026-12-03T03:00:00").unwrap());

    let fresh = build_agent_prompt(dir.path(), &parent, "ses-next", false, Role::Executor).unwrap();
    let resume = build_resume_prompt(
        dir.path(),
        &parent,
        "ses-next",
        "ses-parent",
        Role::Executor,
    )
    .unwrap();
    for prompt in [fresh, resume] {
        assert!(prompt.contains("Previous Review submission: 2026-12-03T03:00:00"));
        assert!(prompt.contains("Earlier child results are context"));
        assert!(prompt.contains("child work completed after that submission"));
        assert!(prompt.contains("\"$KANBAN_CMD\" sub list --parent TASK-001 --json"));
    }
}

#[test]
fn summary_is_required_and_is_the_result_the_parent_reads() {
    let (dir, ops, _recorder) = common::ops_with_recorder(true);
    let parent = parent(&ops);
    let first = spawn(&ops, &parent, "First");
    let second = spawn(&ops, &parent, "Second");
    let session = load(&ops, &first.id).session.unwrap();

    // No summary from the agent: refused, also through plain `done`.
    assert!(ops.sub_done(&first.id, Some(&session), Some("  ")).is_err());
    assert!(ops.sub_done(&first.id, Some(&session), None).is_err());
    assert_eq!(load(&ops, &first.id).sub_state, Some(SubState::Running));

    assert!(matches!(
        ops.sub_wait(&parent.id, "ses-parent", &[]).unwrap(),
        SubWait::Waiting(_)
    ));
    let done = ops
        .sub_done(
            &first.id,
            Some(&session),
            Some("Found it in cache.rs\nmore detail"),
        )
        .unwrap();
    assert_eq!(
        done.sub_summary.as_deref(),
        Some("Found it in cache.rs\nmore detail")
    );
    let output = ops.task_output(&first.id).unwrap();
    assert_eq!(output.digest, "Found it in cache.rs\nmore detail");
    ops.sub_cancel(&second.id, "not needed").unwrap();

    // The parent's table: id, state, time, title, one summary line.
    let table = ops.subagent_table(&parent.id, false).unwrap();
    assert!(table.starts_with("| id | state | time | title | summary |"));
    assert!(table.contains(&format!("| {} | done |", first.id)));
    assert!(table.contains("| First | Found it in cache.rs |"));
    assert!(!table.contains("more detail"));
    assert!(table.contains(&format!("| {} | cancelled |", second.id)));
    assert!(table.contains("not needed"));

    // Collected subagents leave the parent's resume table; failed or
    // uncollected ones stay.
    ops.sub_discard(&first.id).unwrap();
    assert_eq!(
        load(&ops, &first.id).sub_collected,
        Some(SubCollected::Discarded)
    );
    let open = ops.subagent_table(&parent.id, true).unwrap();
    assert!(!open.contains(&first.id));
    assert!(open.contains(&second.id));
    let mut cfg = ops.config.load_raw().unwrap();
    cfg.auto_launch.insert("role".into(), "executor".into());
    ops.config.save(&cfg).unwrap();
    let resume = build_resume_prompt(
        dir.path(),
        &parent,
        "ses-parent-2",
        "ses-parent",
        Role::Executor,
    )
    .unwrap();
    assert!(resume.contains("Your subagents still to collect"));
    assert!(resume.contains(&second.id));
    assert!(!resume.contains(&format!("| {} |", first.id)));
}
