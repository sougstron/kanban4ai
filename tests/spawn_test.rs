mod common;

use kanban4ai::core::config::SpawnHelperModel;
use kanban4ai::core::context::ContextManager;
use kanban4ai::core::models::{MessageKind, MessageRole, RunPhase, SubState, Task, TaskStatus};
use kanban4ai::core::operations::{Operations, SpawnRequest};
use kanban4ai::core::session::SessionManager;
use kanban4ai::core::storage::NewTask;

fn parent(ops: &Operations) -> Task {
    let mut cfg = ops.config.load_raw().unwrap();
    cfg.auto_launch.insert("role".into(), "orchestrator".into());
    ops.config.save(&cfg).unwrap();
    let task = ops
        .create_task(NewTask {
            title: "Parent".into(),
            silence: true,
            permission: Some("readonly".into()),
            ..Default::default()
        })
        .unwrap();
    ops.take_task(&task.id, "ses-parent", true)
        .unwrap()
        .unwrap()
}
fn request(parent: &Task) -> SpawnRequest {
    SpawnRequest {
        parent_id: parent.id.clone(),
        title: "Helper".into(),
        ..Default::default()
    }
}
fn sub_config(ops: &Operations, yaml: &str) {
    let mut cfg = ops.config.load_raw().unwrap();
    cfg.inherit.insert("agent".into(), false.into());
    cfg.inherit.insert("limits".into(), false.into());
    cfg.orchestration
        .insert("subagents".into(), serde_yaml_ng::from_str(yaml).unwrap());
    ops.config.save(&cfg).unwrap();
}

#[test]
fn spawn_links_queues_inherits_permissions_and_assignment() {
    let (_dir, ops, _) = common::ops_with_recorder(false);
    let parent = parent(&ops);
    let child = ops.spawn_task(request(&parent), "ses-parent").unwrap();
    assert_eq!(child.parent_task.as_deref(), Some(parent.id.as_str()));
    assert!(child.spawned && child.silence && child.explicit_assignment);
    assert!(child.is_subagent());
    assert_eq!(child.permission(), Some("readonly"));
    assert_eq!(child.agent_backend, parent.agent_backend);
    assert_eq!(child.ai_model, parent.ai_model);
    assert_eq!(child.ai_effort, parent.ai_effort);
    assert!(!child.use_orchestrator && !child.use_designer && !child.use_reviewer);
    assert!(
        ops.get_task(&parent.id)
            .unwrap()
            .unwrap()
            .depends_on
            .is_empty()
    );
}

#[test]
fn spawn_starts_helper_directly_when_queue_cannot_dispatch() {
    let (_dir, ops, _) = common::ops_with_recorder(false);
    let parent = parent(&ops);
    let child = ops.spawn_task(request(&parent), "ses-parent").unwrap();
    // With the queue unable to dispatch (auto-launch off here) a queue entry
    // would never drain: the helper starts instead of being stranded Queued.
    assert_eq!(child.status, TaskStatus::InProgress);
    assert_ne!(child.run_phase, Some(RunPhase::Queued));
    assert!(child.session.is_some());
    assert!(ops.dispatch_queue().unwrap().is_empty());
}

#[test]
fn spawn_starts_subagent_outside_the_queue_even_when_it_can_dispatch() {
    let (_dir, ops, _) = common::ops_with_recorder(false);
    let mut cfg = ops.config.load_raw().unwrap();
    cfg.rules
        .insert("auto_launch_on_delegate".into(), false.into());
    cfg.auto_launch.insert("enabled".into(), true.into());
    ops.config.save(&cfg).unwrap();
    let parent = parent(&ops);
    let child = ops.spawn_task(request(&parent), "ses-parent").unwrap();
    assert_ne!(child.run_phase, Some(RunPhase::Queued));
    assert_eq!(child.sub_state, Some(SubState::Running));
}

#[test]
fn spawn_posts_board_notes_instead_of_agent_context() {
    let (dir, ops, _) = common::ops_with_recorder(false);
    let parent = parent(&ops);
    let child = ops.spawn_task(request(&parent), "ses-parent").unwrap();
    let threads = kanban4ai::core::thread::ThreadManager::new(dir.path()).unwrap();
    let parent_thread = threads.load(&parent.id).unwrap();
    assert!(
        parent_thread
            .messages
            .iter()
            .all(|m| !(m.kind == MessageKind::Context && m.role == MessageRole::Agent))
    );
    assert!(
        parent_thread
            .messages
            .iter()
            .any(|m| m.body.contains("Subagent") && m.body.contains(&child.id))
    );
    let child_thread = threads.load(&child.id).unwrap();
    assert!(
        child_thread
            .messages
            .iter()
            .any(|m| m.body.contains(&format!("Subagent of {}", parent.id)))
    );
}

#[test]
fn spawn_requires_live_executor_session_and_ignores_legacy_policy() {
    let (_dir, ops, _) = common::ops_with_recorder(false);
    sub_config(&ops, "policy: forbidden");
    let mut parent = parent(&ops);
    assert!(ops.spawn_task(request(&parent), "wrong").is_err());
    for phase in [RunPhase::Design, RunPhase::Orchestrate, RunPhase::Review] {
        parent.run_phase = Some(phase);
        ops.storage.save_task(&parent).unwrap();
        assert!(ops.spawn_task(request(&parent), "ses-parent").is_err());
    }
    parent.run_phase = None;
    ops.storage.save_task(&parent).unwrap();
    write_legacy_policy(&ops, &parent, "forbidden");
    let child = ops.spawn_task(request(&parent), "ses-parent").unwrap();
    assert!(child.is_subagent());
}

#[test]
fn auto_can_finish_solo() {
    let (_dir, ops, _) = common::ops_with_recorder(false);
    let mut task = parent(&ops);
    task.agent_role = Some("auto".into());
    ops.storage.save_task(&task).unwrap();
    record_result(&ops, &task);
    assert_eq!(
        ops.complete_task(&task.id, "ses-parent", true)
            .unwrap()
            .unwrap()
            .status,
        TaskStatus::Review
    );
}

#[test]
fn executor_role_rejects_subagent_creation() {
    let (_dir, ops, _) = common::ops_with_recorder(false);
    sub_config(&ops, "policy: forced");
    let parent = parent(&ops);
    let mut cfg = ops.config.load_raw().unwrap();
    cfg.auto_launch.insert("role".into(), "executor".into());
    ops.config.save(&cfg).unwrap();
    write_legacy_policy(&ops, &parent, "forced");
    let error = ops.spawn_task(request(&parent), "ses-parent").unwrap_err();
    assert!(error.to_string().contains("executor role is solo"));
    record_result(&ops, &parent);
    assert_eq!(
        ops.complete_task(&parent.id, "ses-parent", true)
            .unwrap()
            .unwrap()
            .status,
        TaskStatus::Review
    );
}

fn write_legacy_policy(ops: &Operations, task: &Task, policy: &str) {
    let path = ops
        .storage
        .tasks_dir
        .join("in_progress")
        .join(format!("{}.md", task.id));
    let text = std::fs::read_to_string(&path).unwrap().replacen(
        "---\n",
        &format!("---\nspawn_policy: {policy}\nspawn_helper_model: executor_cheap\n"),
        1,
    );
    std::fs::write(path, text).unwrap();
}

fn record_result(ops: &Operations, task: &Task) {
    ContextManager::new(ops.data_root())
        .append_context(&task.id, "Result recorded.", "agent", &ops.storage)
        .unwrap();
}

#[test]
fn spawn_depth_children_and_dependency_deadlocks_are_bounded() {
    let (_dir, ops, _) = common::ops_with_recorder(false);
    sub_config(&ops, "max_depth: 1\nmax_children: 1");
    let parent = parent(&ops);
    let mut invalid = request(&parent);
    invalid.depends_on = vec![parent.id.clone()];
    assert!(ops.spawn_task(invalid, "ses-parent").is_err());
    let child = ops.spawn_task(request(&parent), "ses-parent").unwrap();
    let mut second = request(&parent);
    second.title = "Second helper".into();
    assert!(
        ops.spawn_task(second, "ses-parent")
            .unwrap_err()
            .to_string()
            .contains("max_children")
    );
    assert!(
        ops.spawn_task(request(&child), child.session.as_deref().unwrap())
            .unwrap_err()
            .to_string()
            .contains("max_depth")
    );
}

#[test]
fn orchestrator_done_requires_a_successful_child_run() {
    let (_dir, ops, _) = common::ops_with_recorder(false);
    let parent = parent(&ops);
    let requires_successful_child = || {
        ops.complete_task(&parent.id, "ses-parent", true)
            .unwrap_err()
            .to_string()
            .contains("orchestrator role requires a successful subagent")
    };
    assert!(requires_successful_child());
    let child = ops.spawn_task(request(&parent), "ses-parent").unwrap();
    // A live subagent blocks the parent's done until it finishes.
    assert!(
        ops.complete_task(&parent.id, "ses-parent", true)
            .unwrap_err()
            .to_string()
            .contains("live subagents")
    );
    ops.fail_subagent(&child.id, "failed").unwrap();
    ops.sub_merge(&child.id).unwrap();
    assert!(requires_successful_child());
    let child = ops.spawn_task(request(&parent), "ses-parent").unwrap();
    ops.sub_cancel(&child.id, "cancelled").unwrap();
    assert!(requires_successful_child());

    let mut legacy = ops
        .create_task(NewTask {
            title: "Legacy helper".into(),
            parent_task: Some(parent.id.clone()),
            ..Default::default()
        })
        .unwrap();
    for (spawned, status) in [(true, TaskStatus::Done), (false, TaskStatus::Review)] {
        legacy.spawned = spawned;
        legacy.status = status;
        ops.storage.save_task(&legacy).unwrap();
        assert!(requires_successful_child());
    }

    let child = ops.spawn_task(request(&parent), "ses-parent").unwrap();
    ops.sub_done(&child.id, child.session.as_deref(), Some("Found it."))
        .unwrap();
    // The spawn note is a board note now; it no longer satisfies the
    // recorded-context gate on the parent's behalf.
    record_result(&ops, &parent);
    assert_eq!(
        ops.complete_task(&parent.id, "ses-parent", true)
            .unwrap()
            .unwrap()
            .status,
        TaskStatus::Review
    );
}

#[test]
fn orchestrator_must_use_done_instead_of_agent_move_to_review() {
    let (_dir, ops, _) = common::ops_with_recorder(false);
    let parent = parent(&ops);
    let mut cfg = ops.config.load_raw().unwrap();
    cfg.rules
        .insert("user_only_review_to_done".into(), false.into());
    ops.config.save(&cfg).unwrap();
    assert!(
        ops.move_task(&parent.id, "review", true)
            .unwrap_err()
            .to_string()
            .contains("orchestrator cannot move a task to Review")
    );
    assert_eq!(
        ops.get_task(&parent.id).unwrap().unwrap().status,
        TaskStatus::InProgress
    );
    assert_eq!(
        ops.move_task(&parent.id, "review", false)
            .unwrap()
            .unwrap()
            .status,
        TaskStatus::Review
    );
}

#[test]
fn orchestrator_revert_exemption_requires_a_revert_launch() {
    let (_dir, ops, launcher) = common::ops_with_recorder(false);
    let parent = parent(&ops);
    let backup_dir = ops.backup_dir(&parent.id);
    std::fs::create_dir_all(&backup_dir).unwrap();
    std::fs::write(backup_dir.join("old.txt"), "original").unwrap();
    let other = ops
        .create_task(NewTask {
            title: "Ordinary task with a revert-like session ID".into(),
            ..Default::default()
        })
        .unwrap();
    ops.take_task(&other.id, "revert-fake", true).unwrap();
    record_result(&ops, &other);
    assert!(
        ops.complete_task(&other.id, "revert-fake", true)
            .unwrap_err()
            .to_string()
            .contains("requires a successful subagent")
    );

    assert!(ops.launch_revert(&parent.id, "ses-restore").unwrap());
    assert_eq!(
        launcher.calls(),
        [(parent.id.clone(), "ses-restore".into(), true)]
    );
    record_result(&ops, &parent);
    assert_eq!(
        ops.complete_task(&parent.id, "ses-restore", true)
            .unwrap()
            .unwrap()
            .status,
        TaskStatus::Review
    );
}

#[test]
fn helper_pool_and_explicit_override() {
    for (setting, profile) in [
        (SpawnHelperModel::ExecutorMiddle, "middle"),
        (SpawnHelperModel::ExecutorCheap, "cheap"),
    ] {
        let (_dir, ops, _) = common::ops_with_recorder(false);
        let mut cfg = ops.config.load_raw().unwrap();
        cfg.auto_launch
            .insert("subagent_model".into(), setting.as_str().into());
        cfg.orchestration.insert("executors".into(), serde_yaml_ng::from_str("middle:\n- backend: codex\n  model: gpt-5\ncheap:\n- backend: codex\n  model: gpt-5-mini").unwrap());
        ops.config.save(&cfg).unwrap();
        let parent = parent(&ops);
        write_legacy_policy(&ops, &parent, "allowed");
        let child = ops.spawn_task(request(&parent), "ses-parent").unwrap();
        assert_eq!(child.role_profile.as_deref(), Some(profile));
        assert!(!child.explicit_assignment);
        let mut explicit = request(&parent);
        explicit.title = "Explicit helper".into();
        explicit.backend = Some("codex".into());
        explicit.model = Some("gpt-5".into());
        let child = ops.spawn_task(explicit, "ses-parent").unwrap();
        assert!(child.explicit_assignment);
        assert!(child.role_profile.is_none());
        assert_eq!(child.ai_model.as_deref(), Some("gpt-5"));
    }
}

#[test]
fn legacy_spawn_rejects_reserved_model() {
    let (_dir, ops, _) = common::ops_with_recorder(false);
    let parent = parent(&ops);
    let mut invalid = request(&parent);
    invalid.model = Some("executor_cheap".into());
    assert!(
        ops.spawn_task(invalid, "ses-parent")
            .unwrap_err()
            .to_string()
            .contains("omit --backend/--model/--effort")
    );
    assert!(ops.subagents_of(&parent.id).unwrap().is_empty());
}

#[test]
fn legacy_wait_records_targets_and_wakes_early_only_after_children_finish() {
    let (dir, ops, _) = common::ops_with_recorder(true);
    let parent = parent(&ops);
    // A legacy helper: an ordinary board task with `spawned: true`.
    let mut child = ops
        .create_task(NewTask {
            title: "Legacy helper".into(),
            parent_task: Some(parent.id.clone()),
            ..Default::default()
        })
        .unwrap();
    child.spawned = true;
    child.status = TaskStatus::InProgress;
    child.run_phase = Some(RunPhase::Queued);
    ops.storage.save_task(&child).unwrap();
    ops.declare_waiting_for(&parent.id, "ses-parent", &[child.id.clone()])
        .unwrap();
    let mgr = SessionManager::new(dir.path());
    let mut session = mgr.load_session("ses-parent").unwrap();
    assert_eq!(session.wait_for, vec![child.id.clone()]);
    session.wait_exited = true;
    mgr.save_session(&session).unwrap();
    assert!(ops.wake_expired_waits().unwrap().is_empty());
    child.status = TaskStatus::Review;
    ops.storage.save_task(&child).unwrap();
    assert_eq!(ops.wake_expired_waits().unwrap().len(), 1);
}

#[test]
fn output_shares_upstream_digest_and_wait_classifies_terminal_states() {
    let (dir, ops, _) = common::ops_with_recorder(false);
    let parent = parent(&ops);
    let output = ops.task_output(&parent.id).unwrap();
    let threads = kanban4ai::core::thread::ThreadManager::new(dir.path()).unwrap();
    let budget = ops
        .config
        .get_orchestration()
        .unwrap()
        .orchestrator
        .upstream_budget_chars as usize;
    assert_eq!(
        output.digest,
        kanban4ai::core::context::result_digest(&threads, &parent.id, budget).unwrap()
    );
    assert!(!output.state.terminal);
    let states = ops.wait_poll(&["TASK-999".into()]).unwrap();
    assert_eq!(states[0].state, "missing");
    assert!(states[0].terminal && !states[0].success);
}

#[test]
fn spawn_alias_rejects_dependencies() {
    let (_dir, ops, _) = common::ops_with_recorder(true);
    let parent = parent(&ops);
    let dependency = ops.create_task(NewTask::titled("Upstream")).unwrap();
    let mut req = request(&parent);
    req.depends_on.push(dependency.id.clone());
    assert!(
        ops.spawn_task(req, "ses-parent")
            .unwrap_err()
            .to_string()
            .contains("kanban plan")
    );
}

#[test]
fn concurrent_spawns_cannot_exceed_child_cap() {
    let (dir, ops, _) = common::ops_with_recorder(false);
    sub_config(&ops, "max_children: 1");
    let parent = parent(&ops);
    let handles: Vec<_> = (0..2)
        .map(|_| {
            let root = dir.path().to_path_buf();
            let req = request(&parent);
            std::thread::spawn(move || Operations::new(root).spawn_task(req, "ses-parent").is_ok())
        })
        .collect();
    assert_eq!(
        handles
            .into_iter()
            .map(|h| usize::from(h.join().unwrap()))
            .sum::<usize>(),
        1
    );
}

#[test]
fn concurrent_duplicate_spawns_keep_one_live_sibling() {
    let (dir, ops, _) = common::ops_with_recorder(false);
    sub_config(&ops, "max_children: 2");
    let parent = parent(&ops);
    let handles: Vec<_> = (0..2)
        .map(|_| {
            let root = dir.path().to_path_buf();
            let req = request(&parent);
            std::thread::spawn(move || {
                let ops =
                    Operations::with_launcher(root, Box::new(common::RecordingLauncher::new()));
                ops.spawn_task(req, "ses-parent")
            })
        })
        .collect();
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    let child = results
        .into_iter()
        .find_map(Result::ok)
        .expect("one spawn succeeds");
    let mut legacy_child = child.clone();
    legacy_child.description = "  ".into();
    ops.storage.save_task(&legacy_child).unwrap();
    let mut duplicate = request(&parent);
    duplicate.description = "  ".into();
    let error = Operations::with_launcher(dir.path(), Box::new(common::RecordingLauncher::new()))
        .spawn_task(duplicate, "ses-parent")
        .unwrap_err()
        .to_string();
    assert!(error.contains(&child.id));

    let mut finished = child.clone();
    finished.sub_state = Some(SubState::Done);
    ops.storage.save_task(&finished).unwrap();
    let mut allowed = request(&parent);
    allowed.description = "  ".into();
    assert!(
        Operations::with_launcher(dir.path(), Box::new(common::RecordingLauncher::new()),)
            .spawn_task(allowed, "ses-parent")
            .is_ok()
    );
}

#[test]
fn caps_do_not_allow_an_orchestrator_to_complete_solo() {
    for (yaml, cap) in [
        ("max_depth: 0", "max_depth"),
        ("max_children: 0", "max_children"),
    ] {
        let (_dir, ops, _) = common::ops_with_recorder(false);
        sub_config(&ops, yaml);
        let parent = parent(&ops);
        assert!(
            ops.spawn_task(request(&parent), "ses-parent")
                .unwrap_err()
                .to_string()
                .contains(cap)
        );
        record_result(&ops, &parent);
        assert!(
            ops.complete_task(&parent.id, "ses-parent", true)
                .unwrap_err()
                .to_string()
                .contains("orchestrator role requires a successful subagent")
        );
    }
}
