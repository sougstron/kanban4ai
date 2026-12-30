//! Subagents v2 (TASK-594): child runs inside a parent executor. They never
//! reach a board column, Review, or landing; they run outside the board
//! queue; and a parent in `sub wait` wakes exactly once, on the event, never
//! on a timer.

mod common;

use common::RecordingLauncher;
use kanban4ai::core::context::ContextManager;
use kanban4ai::core::error::Result;
use kanban4ai::core::models::{
    IntegrationState, RunMode, SessionStatus, SubState, Task, TaskStatus,
};
use kanban4ai::core::operations::AgentLauncher;
use kanban4ai::core::operations::{AgentExitOutcome, Operations};
use kanban4ai::core::project::ProjectStore;
use kanban4ai::core::project::Roots;
use kanban4ai::core::session::SessionManager;
use kanban4ai::core::stats;
use kanban4ai::core::storage::{NewTask, Storage};
use kanban4ai::core::subagents::{SubSpawnRequest, SubWait};
use kanban4ai::core::telemetry::TokenBreakdown;
use kanban4ai::core::thread::ThreadManager;
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;

fn orchestration(ops: &Operations, key: &str, yaml: &str) {
    let mut cfg = ops.config.load_raw().unwrap();
    cfg.orchestration
        .insert(key.into(), serde_yaml_ng::from_str(yaml).unwrap());
    ops.config.save(&cfg).unwrap();
}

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

fn spawn(ops: &Operations, parent: &Task, title: &str) -> Task {
    ops.sub_spawn(
        SubSpawnRequest {
            parent_id: parent.id.clone(),
            title: title.into(),
            ..Default::default()
        },
        "ses-parent",
    )
    .unwrap()
}

#[test]
fn auto_can_delegate_by_purpose_and_observe_capacity() {
    let (dir, ops, _) = common::ops_with_recorder(true);
    let mut parent = parent(&ops);
    parent.agent_role = Some("auto".into());
    ops.storage.save_task(&parent).unwrap();
    orchestration(&ops, "executors", "review: claude/haiku");
    orchestration(&ops, "subagents", "max_children: 1");
    let child = spawn(&ops, &parent, "Review API");
    assert_eq!(child.agent_backend.as_deref(), Some("claude"));
    assert_eq!(child.ai_model.as_deref(), Some("haiku"));
    let report = stats::family_report(dir.path(), &parent, &[child], 500).unwrap();
    assert!(
        report.contains("slots_left=0") && report.contains("next=wait"),
        "{report}"
    );
}

#[test]
fn spawn_validates_overrides_before_creating_children() {
    let (_dir, ops, _) = common::ops_with_recorder(false);
    orchestration(&ops, "roles", "research: [codex/gpt-5]");
    let parent = parent(&ops);
    for (backend, model) in [
        (Some("codex"), Some("same")),
        (Some("codex"), Some("executor_middle")),
        (Some("codex"), Some("executor_cheap")),
        (Some("codex"), Some("middle")),
        (Some("codex"), Some("cheap")),
        (Some("codex"), Some("research")),
        (Some("codex"), Some("claude/haiku")),
        (Some("unknown"), Some("gpt-5")),
    ] {
        let error = ops
            .sub_spawn(
                SubSpawnRequest {
                    parent_id: parent.id.clone(),
                    title: "Invalid".into(),
                    backend: backend.map(str::to_owned),
                    model: model.map(str::to_owned),
                    ..Default::default()
                },
                "ses-parent",
            )
            .unwrap_err()
            .to_string();
        assert!(error.contains("omit --backend/--model/--effort"), "{error}");
        assert!(error.contains("subagent model (same)"), "{error}");
        assert!(ops.subagents_of(&parent.id).unwrap().is_empty());
    }
    for backend in ["opencode", "pi", "omp", "omo"] {
        let child = ops
            .sub_spawn(
                SubSpawnRequest {
                    parent_id: parent.id.clone(),
                    title: backend.into(),
                    backend: Some(backend.into()),
                    model: Some("codex/gpt-5".into()),
                    ..Default::default()
                },
                "ses-parent",
            )
            .unwrap();
        assert_eq!(child.ai_model.as_deref(), Some("codex/gpt-5"));
        ops.sub_cancel(&child.id, "ses-parent").unwrap();
    }
}

fn load(ops: &Operations, id: &str) -> Task {
    ops.get_task(id).unwrap().unwrap()
}

fn launches(recorder: &RecordingLauncher, id: &str) -> usize {
    recorder.calls().iter().filter(|call| call.0 == id).count()
}

/// The parent declares `sub wait` and its process exits, as a real agent
/// does after exit code 3.
fn parent_waits(ops: &Operations, parent: &Task) {
    let session = parent.session.as_deref().unwrap();
    assert!(matches!(
        ops.sub_wait(&parent.id, session, &[]).unwrap(),
        SubWait::Waiting(_)
    ));
    assert!(matches!(
        ops.reconcile_agent_exit(&parent.id, session, 0).unwrap(),
        AgentExitOutcome::Waiting
    ));
}

/// Make a pending crash restart due now.
fn restart_now(ops: &Operations, id: &str) {
    let mut task = load(ops, id);
    assert!(task.restart_at.is_some(), "{id} has no pending restart");
    task.restart_at = Some(kanban4ai::core::timefmt::now() - chrono::Duration::seconds(1));
    ops.storage.save_task(&task).unwrap();
}

/// Age a session's heartbeat by `secs`.
fn age_heartbeat(dir: &Path, session_id: &str, secs: i64) {
    let mgr = SessionManager::new(dir);
    let mut session = mgr.load_session(session_id).unwrap();
    session.last_seen -= chrono::Duration::seconds(secs);
    mgr.save_session(&session).unwrap();
}

fn finish(ops: &Operations, id: &str, summary: &str) -> Task {
    let sub = load(ops, id);
    ops.sub_done(id, sub.session.as_deref(), Some(summary))
        .unwrap()
}

#[test]
fn done_skips_review_and_landing_and_wakes_the_parent() {
    let (dir, ops, recorder) = common::ops_with_recorder(true);
    let parent = parent(&ops);
    let child = spawn(&ops, &parent, "Research");
    assert_eq!(child.sub_state, Some(SubState::Running));
    assert_eq!(launches(&recorder, &child.id), 1);
    // Never on the board.
    assert!(
        ops.list_tasks(None, None, "number", "asc")
            .unwrap()
            .iter()
            .all(|task| task.id != child.id)
    );
    parent_waits(&ops, &parent);
    let before = launches(&recorder, &parent.id);

    let done = finish(&ops, &child.id, "Result: the answer is 42");
    assert_eq!(done.sub_state, Some(SubState::Done));
    assert_eq!(done.status, TaskStatus::Done);
    assert!(!done.review_unseen);
    assert_eq!(done.integration, IntegrationState::None);

    // Woken at once, outside the queue, without spending auto_resumes.
    assert_eq!(launches(&recorder, &parent.id), before + 1);
    let woken = load(&ops, &parent.id);
    assert_eq!(woken.auto_resumes, 0);
    assert_ne!(woken.session.as_deref(), Some("ses-parent"));
    let thread = ThreadManager::new(dir.path())
        .unwrap()
        .load(&parent.id)
        .unwrap();
    assert!(
        thread
            .messages
            .iter()
            .any(|m| { m.body == format!("Subagents finished: {} done", child.id) })
    );
    assert!(
        ops.task_output(&child.id)
            .unwrap()
            .digest
            .contains("the answer is 42")
    );
    let sessions = SessionManager::new(dir.path());
    assert_eq!(
        sessions.load_session("ses-parent").unwrap().status,
        SessionStatus::Closed
    );
    assert_eq!(
        sessions
            .load_session(woken.session.as_deref().unwrap())
            .unwrap()
            .resume_of
            .as_deref(),
        Some("ses-parent")
    );
}

#[test]
fn first_terminal_wakes_once_while_sibling_runs() {
    use kanban4ai::core::models::WaitTrigger;
    let (_dir, ops, recorder) = common::ops_with_recorder(true);
    let parent = parent(&ops);
    let first = spawn(&ops, &parent, "First");
    let other = spawn(&ops, &parent, "Slow");
    let ids = [first.id.clone(), other.id.clone()];
    let before = launches(&recorder, &parent.id);
    assert!(matches!(
        ops.wait_for_subagents(&parent.id, "ses-parent", &ids, WaitTrigger::AnySubagent)
            .unwrap(),
        SubWait::Waiting(_)
    ));
    ops.reconcile_agent_exit(&parent.id, "ses-parent", 0)
        .unwrap();
    finish(&ops, &first.id, "PASS");
    assert_eq!(launches(&recorder, &parent.id), before + 1);
    assert!(load(&ops, &other.id).is_live_subagent());
    let resumed = load(&ops, &parent.id);
    assert!(matches!(
        ops.wait_for_subagents(
            &parent.id,
            resumed.session.as_deref().unwrap(),
            &ids,
            WaitTrigger::AnySubagent
        )
        .unwrap(),
        SubWait::Finished(_)
    ));
    finish(&ops, &other.id, "PASS");
    assert_eq!(launches(&recorder, &parent.id), before + 1);
}

#[test]
fn source_history_is_private_but_facts_follow_content() {
    use kanban4ai::core::coordination::Query;
    let (dir, ops, _) = common::ops_with_recorder(true);
    let parent = parent(&ops);
    let child = spawn(&ops, &parent, "Investigation");
    let file = "unit.rs";
    let p = dir.path().join(file);
    fs::write(&p, "fn a() {}\nfn b() {}\nfn c() {}\n").unwrap();
    let read = |start, end, repeat| Query::Read {
        file,
        start,
        end: Some(end),
        repeat,
        outline: false,
        symbol: None,
    };
    let run = |q| ops.coordinate(&parent.id, "ses-parent", q).unwrap();
    assert!(run(read(1, 2, false)).contains("fn b"));
    let overlap = run(read(2, 3, false));
    assert!(!overlap.contains("fn b") && overlap.contains("fn c"));
    assert!(run(read(2, 2, true)).contains("fn b"));
    assert!(
        run(Query::Read {
            file,
            start: 1,
            end: None,
            repeat: true,
            outline: false,
            symbol: Some("c")
        })
        .starts_with("3:")
    );
    run(Query::Map {
        file: Some(file),
        fact: Some("b calls a"),
    });
    let sibling = |q| {
        ops.coordinate(&child.id, child.session.as_deref().unwrap(), q)
            .unwrap()
    };
    assert!(sibling(read(1, 2, false)).contains("fn b"));
    assert!(
        sibling(Query::Map {
            file: None,
            fact: None
        })
        .contains("b calls a")
    );
    fs::write(&p, "fn d() {}\n").unwrap();
    assert!(run(read(1, 1, false)).contains("fn d"));
    let stale = sibling(Query::Map {
        file: None,
        fact: None,
    });
    assert!(stale.contains("STALE") && !stale.contains("b calls a"));
    assert!(
        ops.coordinate(
            &parent.id,
            "ses-parent",
            Query::Read {
                file: "/etc/passwd",
                start: 1,
                end: None,
                repeat: false,
                outline: false,
                symbol: None
            }
        )
        .is_err()
    );
    assert!(run(Query::Budget).contains("target=100000"));
    let report = stats::family_report(dir.path(), &parent, &[child], 100000).unwrap();
    assert!(report.contains("repeated_lines=3"));
}

#[test]
fn review_history_keeps_evidence_and_counts_reopened_ids() {
    use kanban4ai::core::coordination::Query;
    let (dir, ops, _) = common::ops_with_recorder(true);
    let parent = parent(&ops);
    for (title, summary) in [
        ("Review", "FINDINGS\nFinding: R1 OPEN file:1"),
        ("Fix", "PASS\nFinding: R1 FIXED test_a"),
        ("Review again", "FINDINGS\nFinding: R1 REOPENED test_b"),
    ] {
        let child = spawn(&ops, &parent, title);
        finish(&ops, &child.id, summary);
    }
    let history = ops
        .coordinate(&parent.id, "ses-parent", Query::Review)
        .unwrap();
    assert!(history.contains("R1 FIXED test_a") && history.contains("R1 REOPENED test_b"));
    assert!(history.contains("unique=1 repeated=1"));
    let report = stats::family_report(
        dir.path(),
        &parent,
        &ops.subagents_of(&parent.id).unwrap(),
        0,
    )
    .unwrap();
    assert!(report.contains("Additional reviews=1 fix→review=1"));
}

#[test]
fn sub_wait_wake_closes_the_old_session_before_launch() {
    let (dir, _, _) = common::ops_with_recorder(true);
    let closed_at_launch = Arc::new(Mutex::new(Vec::new()));
    let named = Arc::new(Mutex::new(Vec::new()));
    let ops = Operations::with_launcher(
        dir.path(),
        Box::new(ObserveLaunch {
            closed_at_launch: closed_at_launch.clone(),
            named: named.clone(),
        }),
    );
    let parent = parent(&ops);
    let child = spawn(&ops, &parent, "Research");
    parent_waits(&ops, &parent);
    finish(&ops, &child.id, "done");
    assert_eq!(closed_at_launch.lock().unwrap().as_slice(), &[true]);
    assert_eq!(
        named.lock().unwrap().as_slice(),
        &["ses-parent".to_string()]
    );
    assert_eq!(load(&ops, &parent.id).auto_resumes, 0);
}

struct ObserveLaunch {
    closed_at_launch: Arc<Mutex<Vec<bool>>>,
    named: Arc<Mutex<Vec<String>>>,
}

impl AgentLauncher for ObserveLaunch {
    fn launch(
        &self,
        roots: Roots<'_>,
        _task: &Task,
        session_id: &str,
        _revert: bool,
    ) -> Result<bool> {
        let sessions = SessionManager::new(roots.data_root);
        if let Some(current) = sessions.load_session(session_id) {
            if let Some(old) = current.resume_of.as_deref() {
                let closed = sessions
                    .load_session(old)
                    .is_some_and(|session| session.status == SessionStatus::Closed);
                self.closed_at_launch.lock().unwrap().push(closed);
                self.named.lock().unwrap().push(old.to_string());
            }
        }
        Ok(true)
    }
}

#[test]
fn trigger_wait_ignores_time_and_wakes_exactly_once() {
    let (dir, ops, recorder) = common::ops_with_recorder(true);
    let parent = parent(&ops);
    let a = spawn(&ops, &parent, "A");
    let b = spawn(&ops, &parent, "B");
    parent_waits(&ops, &parent);
    // However much time passes, a trigger wait has no deadline.
    let mgr = SessionManager::new(dir.path());
    let mut session = mgr.load_session("ses-parent").unwrap();
    assert!(session.wait_until.is_none() && session.wait_trigger.is_some());
    session.last_seen -= chrono::Duration::days(1);
    session.started_at -= chrono::Duration::days(1);
    mgr.save_session(&session).unwrap();
    let before = launches(&recorder, &parent.id);
    for _ in 0..3 {
        ops.wake_expired_waits().unwrap();
        ops.dispatch_queue().unwrap();
    }
    assert_eq!(launches(&recorder, &parent.id), before);
    assert_eq!(
        mgr.load_session("ses-parent").unwrap().status,
        SessionStatus::Active
    );

    finish(&ops, &a.id, "A done");
    assert_eq!(launches(&recorder, &parent.id), before);
    ops.sub_cancel(&b.id, "not needed").unwrap();
    assert_eq!(launches(&recorder, &parent.id), before + 1);
    ops.wake_expired_waits().unwrap();
    ops.pump_subagents().unwrap();
    assert_eq!(launches(&recorder, &parent.id), before + 1);
    assert_eq!(load(&ops, &parent.id).auto_resumes, 0);
}

#[test]
fn simultaneous_sibling_exits_fail_both_and_wake_parent_once() {
    let (dir, ops, _recorder) = common::ops_with_recorder(true);
    orchestration(&ops, "subagents", "crash_restarts: 0");
    let parent = parent(&ops);
    let a = spawn(&ops, &parent, "A");
    let b = spawn(&ops, &parent, "B");
    parent_waits(&ops, &parent);
    let parent_session = load(&ops, &parent.id).session.unwrap();
    let root = dir.path().to_path_buf();
    let ids = [
        (a.id.clone(), a.session.clone().unwrap()),
        (b.id.clone(), b.session.clone().unwrap()),
    ];

    let threads: Vec<_> = ids
        .into_iter()
        .map(|(task_id, session_id)| {
            let root = root.clone();
            thread::spawn(move || {
                Operations::with_launcher(&root, Box::new(RecordingLauncher::new()))
                    .reconcile_agent_exit(&task_id, &session_id, 0)
                    .unwrap()
            })
        })
        .collect();
    let outcomes: Vec<_> = threads
        .into_iter()
        .map(|thread| thread.join().unwrap())
        .collect();
    assert!(
        outcomes
            .iter()
            .all(|outcome| matches!(outcome, AgentExitOutcome::ResumeExhausted))
    );
    assert_eq!(load(&ops, &a.id).sub_state, Some(SubState::Failed));
    assert_eq!(load(&ops, &b.id).sub_state, Some(SubState::Failed));
    let woken = load(&ops, &parent.id).session.unwrap();
    assert_ne!(woken, parent_session);
    ops.wake_subagent_waits().unwrap();
    assert_eq!(
        load(&ops, &parent.id).session.as_deref(),
        Some(woken.as_str())
    );
}

#[test]
fn check_sessions_repairs_preclosed_running_subagent() {
    let (dir, ops, recorder) = common::ops_with_recorder(true);
    let parent = parent(&ops);
    let child = spawn(&ops, &parent, "Already closed");
    parent_waits(&ops, &parent);
    let session_id = child.session.clone().unwrap();
    let sessions = SessionManager::new(dir.path());
    sessions.close_session(&session_id).unwrap();
    let mut row = sessions.load_session(&session_id).unwrap();
    row.ended_at = Some(kanban4ai::core::timefmt::now() - chrono::Duration::seconds(120));
    sessions.save_session(&row).unwrap();

    ops.pump_subagents().unwrap();

    // An orphaned run is a crash: one relaunch, shown as restarting.
    let restarting = load(&ops, &child.id);
    assert_eq!(restarting.sub_state, Some(SubState::Running));
    assert_eq!(
        ops.sub_states(std::slice::from_ref(&child.id)).unwrap()[0].state,
        "restarting"
    );
    assert_eq!(launches(&recorder, &parent.id), 1);
    restart_now(&ops, &child.id);
    ops.pump_subagents().unwrap();
    let relaunched = load(&ops, &child.id);
    assert_eq!(relaunched.crash_restarts, 1);
    assert_eq!(launches(&recorder, &child.id), 2);

    // Orphaned again: the budget is spent, so it fails and wakes the parent.
    let session_id = relaunched.session.clone().unwrap();
    sessions.close_session(&session_id).unwrap();
    let mut row = sessions.load_session(&session_id).unwrap();
    row.ended_at = Some(kanban4ai::core::timefmt::now() - chrono::Duration::seconds(120));
    sessions.save_session(&row).unwrap();
    ops.pump_subagents().unwrap();

    assert_eq!(load(&ops, &child.id).sub_state, Some(SubState::Failed));
    assert_eq!(launches(&recorder, &parent.id), 2);
}

#[test]
fn heartbeat_timeout_relaunches_once_then_fails() {
    let (dir, ops, recorder) = common::ops_with_recorder(true);
    let parent = parent(&ops);
    let child = spawn(&ops, &parent, "Host died");
    parent_waits(&ops, &parent);
    let timeout = ops
        .config
        .get_threshold("session_heartbeat_timeout")
        .unwrap();

    // The whole wrapper died: no exit callback, only a silent heartbeat.
    let first = child.session.clone().unwrap();
    age_heartbeat(dir.path(), &first, timeout + 60);
    ops.dispatch_queue().unwrap();
    let crashed = load(&ops, &child.id);
    assert_eq!(crashed.sub_state, Some(SubState::Running));
    assert!(crashed.restart_at.is_some());
    assert_eq!(
        SessionManager::new(dir.path())
            .load_session(&first)
            .unwrap()
            .status,
        SessionStatus::Crashed
    );
    restart_now(&ops, &child.id);
    ops.dispatch_queue().unwrap();
    let relaunched = load(&ops, &child.id);
    assert_eq!(relaunched.crash_restarts, 1);
    assert_ne!(relaunched.session.as_deref(), Some(first.as_str()));
    assert_eq!(launches(&recorder, &child.id), 2);
    assert_eq!(launches(&recorder, &parent.id), 1);

    age_heartbeat(
        dir.path(),
        relaunched.session.as_deref().unwrap(),
        timeout + 60,
    );
    ops.dispatch_queue().unwrap();
    let failed = load(&ops, &child.id);
    assert_eq!(failed.sub_state, Some(SubState::Failed));
    assert!(failed.sub_reason.unwrap().contains("budget"));
    assert_eq!(launches(&recorder, &parent.id), 2);
}

#[test]
fn stale_heartbeat_needs_three_missed_beats_plus_margin() {
    let (dir, ops, _recorder) = common::ops_with_recorder(true);
    let parent = parent(&ops);
    let child = spawn(&ops, &parent, "Silent");
    let timeout = ops
        .config
        .get_threshold("session_heartbeat_timeout")
        .unwrap();
    let interval = kanban4ai::core::session::heartbeat_interval_secs(timeout);
    let session_id = child.session.clone().unwrap();
    // The wrapper beats every interval plus the heartbeat command's own
    // time: two late beats are still a live process.
    age_heartbeat(dir.path(), &session_id, 2 * interval + 30);
    ops.pump_subagents().unwrap();
    let live = load(&ops, &child.id);
    assert!(live.restart_at.is_none());
    assert_eq!(
        SessionManager::new(dir.path())
            .load_session(&session_id)
            .unwrap()
            .status,
        SessionStatus::Active
    );

    age_heartbeat(dir.path(), &session_id, interval + 60);
    ops.pump_subagents().unwrap();

    let crashed = load(&ops, &child.id);
    assert_eq!(crashed.sub_state, Some(SubState::Running));
    assert!(crashed.restart_at.is_some());
    assert_eq!(
        kanban4ai::core::subagents::state_label(&crashed),
        "restarting"
    );
    assert_eq!(
        SessionManager::new(dir.path())
            .load_session(&session_id)
            .unwrap()
            .status,
        SessionStatus::Crashed
    );
}

/// Start a live background process group recorded for `session_id` the way
/// the launcher records one, so the relaunch has something to stop.
#[cfg(target_os = "linux")]
fn record_background_process(ops: &Operations, session_id: &str) -> std::process::Child {
    use std::os::unix::process::CommandExt;
    let child = Command::new("sleep")
        .arg("300")
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let stat = fs::read_to_string(format!("/proc/{}/stat", child.id())).unwrap();
    let ticks = stat
        .rsplit_once(')')
        .unwrap()
        .1
        .split_whitespace()
        .nth(19)
        .unwrap()
        .to_owned();
    fs::create_dir_all(&ops.storage.logs_dir).unwrap();
    fs::write(
        ops.storage.logs_dir.join(format!("{session_id}.pid")),
        format!("{} {ticks}", child.id()),
    )
    .unwrap();
    child
}

#[cfg(target_os = "linux")]
#[test]
fn relaunch_stops_the_crashed_process_first() {
    let (dir, ops, recorder) = common::ops_with_recorder(true);
    let parent = parent(&ops);
    let child = spawn(&ops, &parent, "Hung");
    let first = child.session.clone().unwrap();
    // A hung host: the heartbeat went silent but the process still runs.
    let mut process = record_background_process(&ops, &first);
    let timeout = ops
        .config
        .get_threshold("session_heartbeat_timeout")
        .unwrap();
    age_heartbeat(dir.path(), &first, 2 * timeout);
    ops.pump_subagents().unwrap();
    assert!(load(&ops, &child.id).restart_at.is_some());

    restart_now(&ops, &child.id);
    ops.pump_subagents().unwrap();

    assert_eq!(launches(&recorder, &child.id), 2);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let status = loop {
        if let Some(status) = process.try_wait().unwrap() {
            break Some(status);
        }
        if std::time::Instant::now() > deadline {
            let _ = process.kill();
            break None;
        }
        thread::sleep(std::time::Duration::from_millis(20));
    };
    assert!(
        status.is_some(),
        "the crashed process must be stopped before the relaunch"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn final_crash_failure_stops_the_process() {
    let (dir, ops, _recorder) = common::ops_with_recorder(true);
    orchestration(&ops, "subagents", "crash_restarts: 0");
    let parent = parent(&ops);
    let child = spawn(&ops, &parent, "Hung");
    let first = child.session.clone().unwrap();
    let mut process = record_background_process(&ops, &first);
    let timeout = ops
        .config
        .get_threshold("session_heartbeat_timeout")
        .unwrap();
    age_heartbeat(dir.path(), &first, 2 * timeout);
    ops.pump_subagents().unwrap();
    assert_eq!(load(&ops, &child.id).sub_state, Some(SubState::Failed));

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let status = loop {
        if let Some(status) = process.try_wait().unwrap() {
            break Some(status);
        }
        if std::time::Instant::now() > deadline {
            let _ = process.kill();
            break None;
        }
        thread::sleep(std::time::Duration::from_millis(20));
    };
    assert!(
        status.is_some(),
        "a failed subagent's process must be stopped"
    );
}

#[test]
fn clean_exit_without_sub_done_relaunches_once() {
    let (dir, ops, recorder) = common::ops_with_recorder(true);
    let parent = parent(&ops);
    let child = spawn(&ops, &parent, "Forgot sub done");
    parent_waits(&ops, &parent);
    let first = child.session.clone().unwrap();

    assert!(matches!(
        ops.reconcile_agent_exit(&child.id, &first, 0).unwrap(),
        AgentExitOutcome::Crashed
    ));
    assert!(load(&ops, &child.id).restart_at.is_some());
    assert_eq!(
        SessionManager::new(dir.path())
            .load_session(&first)
            .unwrap()
            .status,
        SessionStatus::Crashed
    );
    restart_now(&ops, &child.id);
    ops.pump_subagents().unwrap();
    let relaunched = load(&ops, &child.id);
    assert_eq!(launches(&recorder, &child.id), 2);

    assert!(matches!(
        ops.reconcile_agent_exit(&child.id, relaunched.session.as_deref().unwrap(), 0)
            .unwrap(),
        AgentExitOutcome::ResumeExhausted
    ));
    assert_eq!(load(&ops, &child.id).sub_state, Some(SubState::Failed));
    assert_eq!(launches(&recorder, &parent.id), 2);
}

#[test]
fn check_sessions_repairs_sessionless_running_subagent() {
    let (_dir, ops, recorder) = common::ops_with_recorder(true);
    let parent = parent(&ops);
    let child = spawn(&ops, &parent, "Legacy sessionless");
    parent_waits(&ops, &parent);
    let mut stored = load(&ops, &child.id);
    stored.session = None;
    ops.storage.save_task(&stored).unwrap();

    ops.pump_subagents().unwrap();

    assert_eq!(load(&ops, &child.id).sub_state, Some(SubState::Failed));
    assert_eq!(launches(&recorder, &parent.id), 2);
}

#[test]
fn subagents_use_parent_ids_and_enforce_parallel_cap() {
    let (_dir, ops, recorder) = common::ops_with_recorder(true);
    let mut cfg = ops.config.load_raw().unwrap();
    cfg.orchestration
        .insert("max_running_total".into(), 1.into());
    ops.config.save(&cfg).unwrap();
    orchestration(&ops, "max_running_per_role", "executor: 1");
    orchestration(
        &ops,
        "subagents",
        "max_parallel_per_parent: 3\nmax_children: 6",
    );
    // The parent holds the only board slot.
    let parent = parent(&ops);
    let subs: Vec<Task> = (0..3)
        .map(|i| spawn(&ops, &parent, &format!("Sub {i}")))
        .collect();
    let states = |ops: &Operations| -> Vec<Option<SubState>> {
        subs.iter().map(|s| load(ops, &s.id).sub_state).collect()
    };
    let running = Some(SubState::Running);
    assert_eq!(states(&ops), vec![running, running, running]);
    assert_eq!(
        subs.iter().map(|task| task.id.as_str()).collect::<Vec<_>>(),
        ["TASK-001-1", "TASK-001-2", "TASK-001-3"]
    );
    let error = ops
        .sub_spawn(
            SubSpawnRequest {
                parent_id: parent.id.clone(),
                title: "Sub 3".into(),
                ..Default::default()
            },
            "ses-parent",
        )
        .unwrap_err()
        .to_string();
    assert!(error.contains("kanban sub wait") && error.contains("max_parallel_per_parent"));
    // Nothing ever enters the board queue.
    assert!(ops.dispatch_queue().unwrap().is_empty());
    finish(&ops, &subs[0].id, "first");
    let fourth = spawn(&ops, &parent, "Sub 3");
    assert_eq!(states(&ops), vec![Some(SubState::Done), running, running]);
    assert_eq!(load(&ops, &fourth.id).sub_state, running);
    assert_eq!(fourth.id, "TASK-001-4");
    assert_eq!(launches(&recorder, &fourth.id), 1);
}

#[test]
fn parent_stop_and_recover_cascade_and_done_is_refused_while_live() {
    let (dir, ops, _) = common::ops_with_recorder(true);
    let parent = parent(&ops);
    let a = spawn(&ops, &parent, "A");
    let b = spawn(&ops, &parent, "B");
    ContextManager::new(dir.path())
        .append_context(&parent.id, "Parent result.", "agent", &ops.storage)
        .unwrap();
    assert!(
        ops.complete_task(&parent.id, "ses-parent", true)
            .unwrap_err()
            .to_string()
            .contains("live subagents")
    );
    ops.stop_task(&parent.id).unwrap();
    let mgr = SessionManager::new(dir.path());
    for sub in [&a, &b] {
        let current = load(&ops, &sub.id);
        assert_eq!(current.sub_state, Some(SubState::Cancelled));
        assert!(!mgr.is_session_active(current.session.as_deref().unwrap()));
    }

    let other = ops.create_task(NewTask::titled("Other parent")).unwrap();
    ops.take_task(&other.id, "ses-other", true).unwrap();
    let c = ops
        .sub_spawn(
            SubSpawnRequest {
                parent_id: other.id.clone(),
                title: "C".into(),
                ..Default::default()
            },
            "ses-other",
        )
        .unwrap();
    ops.recover_task(&other.id).unwrap();
    assert_eq!(load(&ops, &c.id).sub_state, Some(SubState::Cancelled));
}

#[test]
fn crash_budget_fails_the_subagent_and_wakes_the_parent() {
    let (_dir, ops, recorder) = common::ops_with_recorder(true);
    // Subagent relaunch ignores the board's auto_restart ladder.
    orchestration(&ops, "auto_restart", "enabled: false");
    let parent = parent(&ops);
    let child = spawn(&ops, &parent, "Flaky");
    parent_waits(&ops, &parent);
    let before = launches(&recorder, &parent.id);

    // First crash: a restart inside the parent, never the board queue.
    let first = child.session.clone().unwrap();
    ops.reconcile_agent_exit(&child.id, &first, 1).unwrap();
    let mut crashed = load(&ops, &child.id);
    assert_eq!(crashed.sub_state, Some(SubState::Running));
    let delay = (crashed.restart_at.unwrap() - kanban4ai::core::timefmt::now()).num_seconds();
    assert!((0..=10).contains(&delay), "restart_delay_secs: {delay}");
    assert_ne!(
        crashed.run_phase,
        Some(kanban4ai::core::models::RunPhase::Queued)
    );
    crashed.restart_at = Some(kanban4ai::core::timefmt::now() - chrono::Duration::seconds(1));
    ops.storage.save_task(&crashed).unwrap();
    ops.pump_subagents().unwrap();
    let restarted = load(&ops, &child.id);
    assert_eq!(restarted.sub_state, Some(SubState::Running));
    assert_eq!(restarted.crash_restarts, 1);
    assert_ne!(restarted.session.as_deref(), Some(first.as_str()));
    assert_eq!(launches(&recorder, &parent.id), before);

    // Budget spent: failed, terminal, and the parent wakes.
    ops.reconcile_agent_exit(&child.id, restarted.session.as_deref().unwrap(), 1)
        .unwrap();
    let failed = load(&ops, &child.id);
    assert_eq!(failed.sub_state, Some(SubState::Failed));
    assert!(failed.sub_reason.unwrap().contains("budget"));
    assert_eq!(launches(&recorder, &parent.id), before + 1);
}

#[test]
fn stall_watchdog_fails_a_silent_subagent() {
    let (dir, ops, _) = common::ops_with_recorder(true);
    orchestration(&ops, "subagents", "stall_timeout: 1");
    let parent = parent(&ops);
    let child = spawn(&ops, &parent, "Hung");
    let mgr = SessionManager::new(dir.path());
    let mut session = mgr.load_session(child.session.as_deref().unwrap()).unwrap();
    session.started_at -= chrono::Duration::seconds(30);
    mgr.save_session(&session).unwrap();
    ops.pump_subagents().unwrap();
    let failed = load(&ops, &child.id);
    assert_eq!(failed.sub_state, Some(SubState::Failed));
    assert!(failed.sub_reason.unwrap().contains("stalled"));
}

#[test]
fn empty_omo_reply_fails_the_subagent_and_wakes_parent() {
    let (dir, ops, recorder) = common::ops_with_recorder(true);
    orchestration(&ops, "subagents", "crash_restarts: 0");
    let parent = parent(&ops);
    let mut child = spawn(&ops, &parent, "Empty Omo reply");
    child.agent_backend = Some("omo".into());
    ops.storage.save_task(&child).unwrap();
    parent_waits(&ops, &parent);
    let transcript = dir.path().join(".kanban/logs").join(format!(
        "{}.transcript.jsonl",
        child.session.as_deref().unwrap()
    ));
    fs::write(
        transcript,
        r#"{"type":"message_end","message":{"role":"assistant","content":[]}}
{"type":"compaction_end"}
"#,
    )
    .unwrap();
    let before = launches(&recorder, &parent.id);
    ops.pump_subagents().unwrap();
    assert_eq!(load(&ops, &child.id).sub_state, Some(SubState::Failed));
    assert!(
        load(&ops, &child.id)
            .sub_reason
            .unwrap()
            .contains("completed")
    );
    assert_eq!(launches(&recorder, &parent.id), before + 1);
}

/// Write a completed backend transcript for the subagent's current session.
fn complete_transcript(dir: &Path, child: &Task) {
    let transcript = dir.join(".kanban/logs").join(format!(
        "{}.transcript.jsonl",
        child.session.as_deref().unwrap()
    ));
    fs::write(
        transcript,
        r#"{"type":"message_end","message":{"role":"assistant","content":[]}}
{"type":"compaction_end"}
"#,
    )
    .unwrap();
}

#[test]
fn backend_complete_without_sub_done_relaunches_while_budget_lasts() {
    let (dir, ops, recorder) = common::ops_with_recorder(true);
    let parent = parent(&ops);
    let mut child = spawn(&ops, &parent, "Quits early");
    child.agent_backend = Some("omo".into());
    ops.storage.save_task(&child).unwrap();
    complete_transcript(dir.path(), &child);

    ops.pump_subagents().unwrap();
    let scheduled = load(&ops, &child.id);
    assert_eq!(scheduled.sub_state, Some(SubState::Running));
    assert!(scheduled.restart_at.is_some());
    assert_eq!(launches(&recorder, &child.id), 1);

    restart_now(&ops, &child.id);
    ops.pump_subagents().unwrap();
    assert_eq!(launches(&recorder, &child.id), 2);
    assert_eq!(load(&ops, &child.id).crash_restarts, 1);
}

/// A crashed session whose process cannot be confirmed stopped: its pid
/// record names a process whose start identity does not match, so the stop
/// is refused while the process keeps running.
#[cfg(target_os = "linux")]
#[test]
fn unconfirmed_stop_never_relaunches_and_fails_after_the_cap() {
    let (dir, ops, recorder) = common::ops_with_recorder(true);
    let parent = parent(&ops);
    let child = spawn(&ops, &parent, "Unstoppable");
    let first = child.session.clone().unwrap();
    let mut process = record_background_process(&ops, &first);
    fs::write(
        ops.storage.logs_dir.join(format!("{first}.pid")),
        format!("{} 0", process.id()),
    )
    .unwrap();
    let timeout = ops
        .config
        .get_threshold("session_heartbeat_timeout")
        .unwrap();
    age_heartbeat(dir.path(), &first, 2 * timeout);
    ops.pump_subagents().unwrap();
    assert!(load(&ops, &child.id).restart_at.is_some());

    restart_now(&ops, &child.id);
    ops.pump_subagents().unwrap();
    let mut retrying = load(&ops, &child.id);
    assert_eq!(retrying.sub_state, Some(SubState::Running));
    assert_eq!(launches(&recorder, &child.id), 1);

    retrying.restart_at = Some(kanban4ai::core::timefmt::now() - chrono::Duration::seconds(61));
    ops.storage.save_task(&retrying).unwrap();
    ops.pump_subagents().unwrap();
    let failed = load(&ops, &child.id);
    assert_eq!(failed.sub_state, Some(SubState::Failed));
    assert!(
        failed
            .sub_reason
            .unwrap()
            .contains("could not confirm crashed process stopped")
    );
    assert_eq!(launches(&recorder, &child.id), 1);
    let _ = process.kill();
    let _ = process.wait();
}

#[test]
fn compaction_noise_does_not_extend_the_subagent_watchdog() {
    let (dir, ops, _) = common::ops_with_recorder(true);
    orchestration(&ops, "subagents", "stall_timeout: 1");
    let parent = parent(&ops);
    let mut child = spawn(&ops, &parent, "Compaction loop");
    child.agent_backend = Some("omo".into());
    ops.storage.save_task(&child).unwrap();
    let mgr = SessionManager::new(dir.path());
    let mut session = mgr.load_session(child.session.as_deref().unwrap()).unwrap();
    session.started_at -= chrono::Duration::seconds(30);
    mgr.save_session(&session).unwrap();
    let transcript = dir.path().join(".kanban/logs").join(format!(
        "{}.transcript.jsonl",
        child.session.as_deref().unwrap()
    ));
    fs::write(
        transcript,
        r#"{"type":"compaction_end"}
"#,
    )
    .unwrap();
    ops.pump_subagents().unwrap();
    assert_eq!(load(&ops, &child.id).sub_state, Some(SubState::Failed));
    assert!(
        load(&ops, &child.id)
            .sub_reason
            .unwrap()
            .contains("stalled")
    );
}

#[test]
fn legacy_spawned_helpers_stay_visible_board_tasks() {
    let (_dir, ops, _) = common::ops_with_recorder(false);
    let parent = ops.create_task(NewTask::titled("Parent")).unwrap();
    let mut legacy = ops
        .create_task(NewTask {
            title: "Old helper".into(),
            parent_task: Some(parent.id.clone()),
            ..Default::default()
        })
        .unwrap();
    legacy.spawned = true;
    legacy.status = TaskStatus::Review;
    ops.storage.save_task(&legacy).unwrap();
    assert!(!legacy.is_subagent());
    let listed = ops
        .list_tasks(Some("review"), None, "number", "asc")
        .unwrap();
    assert!(listed.iter().any(|task| task.id == legacy.id));
    assert_eq!(
        ops.wait_poll(&[legacy.id.clone()]).unwrap()[0].state,
        "review"
    );
    ops.require_no_live_subagents(&parent.id).unwrap();
}

#[test]
fn archive_and_delete_cascade_to_subagents() {
    let (_dir, ops, _) = common::ops_with_recorder(true);
    let parent = parent(&ops);
    let child = spawn(&ops, &parent, "Child");
    finish(&ops, &child.id, "ok");
    ops.move_task(&parent.id, "archive", false).unwrap();
    assert_eq!(load(&ops, &child.id).status, TaskStatus::Archive);

    let other = ops.create_task(NewTask::titled("Other")).unwrap();
    ops.take_task(&other.id, "ses-other", true).unwrap();
    let gone = ops
        .sub_spawn(
            SubSpawnRequest {
                parent_id: other.id.clone(),
                title: "Gone".into(),
                ..Default::default()
            },
            "ses-other",
        )
        .unwrap();
    ops.abandon_task(&other.id).unwrap();
    assert!(ops.storage.load_task(&gone.id).unwrap().is_none());
}

#[test]
fn stats_fold_subagents_into_the_parent() {
    let (dir, ops, _) = common::ops_with_recorder(true);
    let parent = parent(&ops);
    let child = spawn(&ops, &parent, "Counted");
    let breakdown = TokenBreakdown {
        input: 600,
        output: 400,
        cache_read: 0,
        cache_write: 0,
    };
    stats::record_usage(
        dir.path(),
        &child.id,
        "ses-sub-usage",
        1000,
        Some(&breakdown),
        &stats::Tags::default(),
    );
    let analytics = stats::task_analytics(dir.path(), &parent.id, parent.created_at);
    assert_eq!(analytics.subagents.count, 1);
    assert_eq!(analytics.subagents.tokens, 1000);
    let logs = dir.path().join(".kanban/logs");
    fs::create_dir_all(&logs).unwrap();
    fs::write(
        logs.join("ses-sub-usage.transcript.jsonl"),
        r#"{"type":"tool_execution_end","toolName":"read","result":{"content":[{"text":"abc"}]}}
{"type":"agent_end","messages":[{"text":"abc"}]}"#,
    )
    .unwrap();
    assert!(
        ops.subagent_table(&parent.id, false)
            .unwrap()
            .contains("600f")
    );
    let family = stats::family_report(dir.path(), &parent, &[child], 500).unwrap();
    assert!(family.contains("600 0 0 400 0 OVER"));
    assert!(family.contains("remaining_target=0"));
    assert!(family.contains("\"read\": 3"));
    assert!(family.contains("Wave 1:") && family.contains("implementation: children=1 fresh=600"));
    assert!(family.contains("Children: 1 fresh=600 budget_per_child=500"));
    assert_eq!(analytics.breakdown.output, 400);
    let report = stats::load(dir.path());
    assert!(report.usage.iter().all(|usage| usage.task_id == parent.id));
}

#[test]
fn review_rerun_requires_new_child_work_and_renews_spawn_budget() {
    let (dir, ops, _) = common::ops_with_recorder(true);
    orchestration(&ops, "subagents", "max_children: 1");
    let parent = parent(&ops);
    let first = spawn(&ops, &parent, "Research original request");
    finish(&ops, &first.id, "Original result");
    let context = ContextManager::new(dir.path());
    context
        .append_context(&parent.id, "Original research.", "agent", &ops.storage)
        .unwrap();
    let review = ops
        .complete_task(&parent.id, "ses-parent", true)
        .unwrap()
        .unwrap();
    assert_eq!(review.status, TaskStatus::Review);

    ops.set_review_edits(&parent.id, "Research the revised request")
        .unwrap();
    let rerun = ops
        .rerun_review_task(&parent.id, Some("ses-review-rerun"), RunMode::Immediate)
        .unwrap()
        .unwrap();
    assert_eq!(rerun.completed_at, review.completed_at);
    let session = rerun.session.as_deref().unwrap();
    assert!(
        ops.complete_task(&parent.id, session, true)
            .unwrap_err()
            .to_string()
            .contains("requires a successful subagent")
    );

    let mut request = SubSpawnRequest {
        parent_id: parent.id.clone(),
        title: "Research revised request".into(),
        readonly: true,
        ..Default::default()
    };
    let second = ops.sub_spawn(request.clone(), session).unwrap();
    request.title = "Extra research".into();
    assert!(
        ops.sub_spawn(request, session)
            .unwrap_err()
            .to_string()
            .contains("max_children")
    );

    parent_waits(&ops, &rerun);
    finish(&ops, &second.id, "Revised result");
    let resumed = load(&ops, &parent.id);
    assert_ne!(resumed.session, rerun.session);
    assert_eq!(resumed.completed_at, review.completed_at);
    assert_eq!(
        load(&ops, &first.id).sub_summary.as_deref(),
        Some("Original result")
    );
    context
        .append_context(&parent.id, "Revised research.", "agent", &ops.storage)
        .unwrap();
    assert_eq!(
        ops.complete_task(&parent.id, resumed.session.as_deref().unwrap(), true)
            .unwrap()
            .unwrap()
            .status,
        TaskStatus::Review
    );
}

// ------------------------------------------------------------ git worktrees

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .output()
        .expect("git spawn");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn readonly_child_can_complete_research_in_a_dirty_shared_checkout() {
    let (dir, ops, _) = common::ops_with_recorder(false);
    git(dir.path(), &["init", "-q"]);
    fs::write(dir.path().join("untracked.txt"), "unrelated work\n").unwrap();
    let parent = parent(&ops);
    let child = ops
        .sub_spawn(
            SubSpawnRequest {
                parent_id: parent.id.clone(),
                title: "Investigate".into(),
                readonly: true,
                ..Default::default()
            },
            "ses-parent",
        )
        .unwrap();
    finish(&ops, &child.id, "Found it");
    ContextManager::new(dir.path())
        .append_context(&parent.id, "Research result.", "agent", &ops.storage)
        .unwrap();
    assert!(parent.worktree.is_none());
    assert_eq!(
        ops.complete_task(&parent.id, "ses-parent", true)
            .unwrap()
            .unwrap()
            .status,
        TaskStatus::Review
    );
}

fn isolated_ops(isolation: &str) -> (tempfile::TempDir, tempfile::TempDir, Operations) {
    let store = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    git(work.path(), &["init", "-q", "-b", "main"]);
    git(
        work.path(),
        &["config", "user.email", "kanban@example.test"],
    );
    git(work.path(), &["config", "user.name", "Kanban Test"]);
    fs::write(work.path().join("committed.txt"), "committed\n").unwrap();
    git(work.path(), &["add", "-A"]);
    git(work.path(), &["commit", "-q", "-m", "base"]);
    let project = ProjectStore::at(store.path())
        .add(work.path(), None)
        .unwrap()
        .project;
    Storage::new(&project.data_root).init_board().unwrap();
    common::write_quiet_config(&project.data_root, true);
    let ops = Operations::for_project_with_launcher(&project, Box::new(RecordingLauncher::new()));
    orchestration(&ops, "isolation", isolation);
    (store, work, ops)
}

#[test]
fn readonly_review_rerun_uses_the_retained_checkout_submission() {
    for settings in ["land: manual", "cleanup: keep"] {
        let (_store, work, ops) = isolated_ops(&format!("mode: required\n{settings}"));
        let parent = parent(&ops);
        let parent = load(&ops, &parent.id);
        let parent_wt = ops
            .storage
            .worktrees_dir
            .join(parent.worktree.as_deref().unwrap());

        let writer = spawn(&ops, &parent, "Write the original answer");
        let writer_wt = ops
            .storage
            .worktrees_dir
            .join(load(&ops, &writer.id).worktree.unwrap());
        fs::write(writer_wt.join("answer.txt"), "child answer\n").unwrap();
        finish(&ops, &writer.id, "Added the answer");
        ops.sub_merge(&writer.id).unwrap();
        // Manual landing leaves these project files dirty across submissions.
        fs::write(parent_wt.join("notes.txt"), "original notes\n").unwrap();
        fs::write(parent_wt.join("committed.txt"), "original update\n").unwrap();
        fs::write(parent_wt.join(".gitignore"), "*.ignored\n").unwrap();
        fs::write(parent_wt.join("submitted.ignored"), "staged submission\n").unwrap();
        git(&parent_wt, &["add", "-f", "submitted.ignored"]);
        ContextManager::new(ops.data_root())
            .append_context(&parent.id, "Original answer.", "agent", &ops.storage)
            .unwrap();
        let review = ops
            .complete_task(&parent.id, "ses-parent", true)
            .unwrap()
            .unwrap();
        assert_eq!(review.status, TaskStatus::Review);
        assert!(
            ops.task_diff(&review)
                .unwrap()
                .files
                .iter()
                .all(|file| file.path != "submitted.ignored")
        );
        git(work.path(), &["gc", "--prune=now"]);
        let tree = review.review_tree.as_deref().unwrap();
        assert_eq!(
            git(&parent_wt, &["show", &format!("{tree}:submitted.ignored")]),
            "staged submission"
        );

        ops.set_review_edits(&parent.id, "Explain the current answer")
            .unwrap();
        let session = "ses-review-retained";
        ops.rerun_review_task(&parent.id, Some(session), RunMode::Immediate)
            .unwrap()
            .unwrap();
        let reader = ops
            .sub_spawn(
                SubSpawnRequest {
                    parent_id: parent.id.clone(),
                    title: "Read the current answer".into(),
                    readonly: true,
                    ..Default::default()
                },
                session,
            )
            .unwrap();
        finish(&ops, &reader.id, "Explained the answer");

        let new_file = parent_wt.join("new.txt");
        let requires_writable_merge = || {
            assert!(
                ops.complete_task(&parent.id, session, true)
                    .unwrap_err()
                    .to_string()
                    .contains("requires a successful merged writable subagent")
            );
        };
        fs::write(&new_file, "new parent work\n").unwrap();
        requires_writable_merge();
        fs::remove_file(new_file).unwrap();
        let ignored_file = parent_wt.join("new.ignored");
        fs::write(&ignored_file, "new force-staged work\n").unwrap();
        git(&parent_wt, &["add", "-f", "new.ignored"]);
        requires_writable_merge();
        git(&parent_wt, &["reset", "-q", "--", "new.ignored"]);
        fs::remove_file(ignored_file).unwrap();
        let reviewed_again = ops
            .complete_task(&parent.id, session, true)
            .unwrap()
            .unwrap();
        assert_eq!(reviewed_again.status, TaskStatus::Review);
        assert_eq!(reviewed_again.base_commit, parent.base_commit);
    }
}

fn ref_exists(dir: &Path, reference: &str) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["show-ref", "--verify", "--quiet", reference])
        .status()
        .unwrap()
        .success()
}

#[test]
fn delete_task_removes_retained_review_tree_ref() {
    let (_store, work, ops) = isolated_ops("mode: required");
    let task = ops
        .create_task(NewTask {
            title: "Retained review".into(),
            ..Default::default()
        })
        .unwrap();
    let reference = format!("refs/kanban/review-tree/{}", task.id);
    let head = git(work.path(), &["rev-parse", "HEAD"]);
    git(work.path(), &["update-ref", &reference, &head]);
    assert!(ref_exists(work.path(), &reference));

    assert!(ops.delete_task(&task.id).unwrap());
    assert!(!ref_exists(work.path(), &reference));
}

#[test]
fn worktree_gc_removes_orphan_review_tree_refs_only() {
    let (_store, work, ops) = isolated_ops("mode: required");
    let live = ops
        .create_task(NewTask {
            title: "Live review".into(),
            ..Default::default()
        })
        .unwrap();
    let orphan = ops
        .create_task(NewTask {
            title: "Orphan review".into(),
            ..Default::default()
        })
        .unwrap();
    let head = git(work.path(), &["rev-parse", "HEAD"]);
    let live_ref = format!("refs/kanban/review-tree/{}", live.id);
    let orphan_ref = format!("refs/kanban/review-tree/{}", orphan.id);
    git(work.path(), &["update-ref", &live_ref, &head]);
    git(work.path(), &["update-ref", &orphan_ref, &head]);
    ops.storage.delete_task(&orphan.id).unwrap();

    ops.abandon_stalled_tasks().unwrap();

    assert!(ref_exists(work.path(), &live_ref));
    assert!(!ref_exists(work.path(), &orphan_ref));
}

#[test]
fn from_parent_sees_uncommitted_work_and_merge_reaches_only_the_parent() {
    let (_store, work, ops) = isolated_ops("mode: required");
    orchestration(&ops, "subagents", "max_children: 8");

    let parent = parent(&ops);
    let parent = load(&ops, &parent.id);
    let parent_wt = ops
        .storage
        .worktrees_dir
        .join(parent.worktree.as_deref().expect("parent worktree"));

    // Uncommitted parent work the subagent must see.
    fs::write(parent_wt.join("draft.txt"), "parent draft\n").unwrap();
    let reviewer = ops
        .sub_spawn(
            SubSpawnRequest {
                parent_id: parent.id.clone(),
                title: "Review the parent's draft".into(),
                readonly: true,
                from_parent: Some(true),
                ..Default::default()
            },
            "ses-parent",
        )
        .unwrap();
    finish(&ops, &reviewer.id, "Reviewed");
    ContextManager::new(ops.data_root())
        .append_context(&parent.id, "Draft reviewed.", "agent", &ops.storage)
        .unwrap();
    let requires_writable_merge = || {
        assert!(
            ops.complete_task(&parent.id, "ses-parent", true)
                .unwrap_err()
                .to_string()
                .contains("requires a successful merged writable subagent")
        );
    };
    requires_writable_merge(); // untracked draft in the parent's worktree
    git(&parent_wt, &["add", "draft.txt"]);
    requires_writable_merge(); // staged draft
    ops.sub_merge(&reviewer.id).unwrap();
    assert!(git(&parent_wt, &["status", "--porcelain"]).is_empty());
    requires_writable_merge(); // the readonly merge committed the draft
    let mut without_worktree = load(&ops, &parent.id);
    let worktree = without_worktree.worktree.take();
    ops.storage.save_task(&without_worktree).unwrap();
    requires_writable_merge(); // the isolated branch still has the draft
    without_worktree.worktree = worktree;
    ops.storage.save_task(&without_worktree).unwrap();

    let discarded = spawn(&ops, &parent, "Discarded implementation");
    finish(&ops, &discarded.id, "Result to discard");
    ops.sub_discard(&discarded.id).unwrap();
    assert!(ops.sub_merge(&discarded.id).is_err());
    requires_writable_merge();

    let unchanged = spawn(&ops, &parent, "Writable child with no project changes");
    let unchanged = load(&ops, &unchanged.id);
    let unchanged_wt = ops.storage.worktrees_dir.join(unchanged.worktree.unwrap());
    git(&unchanged_wt, &["commit", "--allow-empty", "-m", "empty"]);
    finish(&ops, &unchanged.id, "No changes needed");
    ops.sub_merge(&unchanged.id).unwrap();
    assert!(!load(&ops, &unchanged.id).sub_merged_changes);
    requires_writable_merge();

    let duplicate = spawn(&ops, &parent, "Work already present in parent");
    let duplicate = load(&ops, &duplicate.id);
    let duplicate_wt = ops.storage.worktrees_dir.join(duplicate.worktree.unwrap());
    fs::write(duplicate_wt.join("same.txt"), "same work\n").unwrap();
    fs::write(parent_wt.join("same.txt"), "same work\n").unwrap();
    finish(&ops, &duplicate.id, "Wrote same.txt");
    ops.sub_merge(&duplicate.id).unwrap();
    assert!(!load(&ops, &duplicate.id).sub_merged_changes);
    requires_writable_merge();

    let child = spawn(&ops, &parent, "Extend the draft");
    let child = load(&ops, &child.id);
    let child_wt = ops
        .storage
        .worktrees_dir
        .join(child.worktree.as_deref().expect("child worktree"));
    assert_eq!(
        fs::read_to_string(child_wt.join("draft.txt")).unwrap(),
        "parent draft\n"
    );
    fs::write(child_wt.join("result.txt"), "subagent result\n").unwrap();
    finish(&ops, &child.id, "wrote result.txt");
    requires_writable_merge();
    // Done never lands: the project is untouched, the branch is kept.
    assert!(!work.path().join("result.txt").exists());
    let branch = load(&ops, &child.id).branch.expect("branch kept");
    git(work.path(), &["rev-parse", "--verify", &branch]);
    assert!(
        ops.task_output(&child.id)
            .unwrap()
            .diff_stat
            .is_some_and(|stat| stat.contains("1 file"))
    );

    ops.sub_merge(&child.id).unwrap();
    assert_eq!(
        fs::read_to_string(parent_wt.join("result.txt")).unwrap(),
        "subagent result\n"
    );
    assert_eq!(
        fs::read_to_string(parent_wt.join("draft.txt")).unwrap(),
        "parent draft\n"
    );
    assert!(!work.path().join("result.txt").exists());
    let merged = load(&ops, &child.id);
    assert!(merged.branch.is_none() && merged.worktree.is_none());
    assert_eq!(merged.integration, IntegrationState::Landed);
    assert!(merged.sub_merged_changes);

    let conflict = spawn(&ops, &parent, "Conflicting implementation");
    let conflict = load(&ops, &conflict.id);
    let conflict_wt = ops.storage.worktrees_dir.join(conflict.worktree.unwrap());
    fs::write(conflict_wt.join("result.txt"), "child change\n").unwrap();
    fs::write(parent_wt.join("result.txt"), "parent change\n").unwrap();
    finish(&ops, &conflict.id, "Changed result.txt");
    assert!(
        ops.sub_merge(&conflict.id)
            .unwrap_err()
            .to_string()
            .contains("merge conflict")
    );
    fs::write(parent_wt.join("result.txt"), "child change\n").unwrap();
    git(&parent_wt, &["add", "result.txt"]);
    git(&parent_wt, &["commit", "-m", "resolve child merge"]);
    ops.sub_merge(&conflict.id).unwrap();
    assert!(load(&ops, &conflict.id).sub_merged_changes);
    assert_eq!(
        ops.complete_task(&parent.id, "ses-parent", true)
            .unwrap()
            .unwrap()
            .status,
        TaskStatus::Review
    );
}
