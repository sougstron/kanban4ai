//! End-to-end CLI smoke tests: the binary must speak the same contract as the
//! Python `kanban` CLI (same commands, same key output lines).

mod common;

use std::path::{Path, PathBuf};

use assert_cmd::Command;
use kanban4ai::core::daemon;
use kanban4ai::core::operations::Operations;
use kanban4ai::core::project::ProjectStore;
use predicates::prelude::*;

/// Isolated work folder + store. Every binary invocation sets `KANBAN_HOME`
/// so the suite never touches the developer's real store.
struct Env {
    work: tempfile::TempDir,
    store: tempfile::TempDir,
}

impl Env {
    fn new() -> Self {
        Self {
            work: tempfile::tempdir().unwrap(),
            store: tempfile::tempdir().unwrap(),
        }
    }

    fn work(&self) -> &Path {
        self.work.path()
    }

    fn store(&self) -> &Path {
        self.store.path()
    }

    fn data_root(&self) -> PathBuf {
        ProjectStore::at(self.store.path())
            .resolve_from_cwd(self.work())
            .expect("resolve store")
            .expect("cwd is a registered project")
            .data_root
    }

    fn kanban(&self) -> PathBuf {
        self.data_root().join(".kanban")
    }
}

fn kanban(env: &Env) -> Command {
    let mut cmd = Command::cargo_bin("kanban4ai").expect("binary builds");
    cmd.current_dir(env.work());
    cmd.env("KANBAN_HOME", env.store.path());
    cmd.env_remove("KANBAN_SESSION");
    cmd.env_remove("KANBAN_PROJECT");
    cmd
}

fn board() -> Env {
    let env = Env::new();
    kanban(&env).arg("init").assert().success();
    common::write_quiet_config(&env.data_root(), false);
    env
}

#[test]
fn stats_family_selects_one_board_task() {
    let env = board();
    kanban(&env).args(["create", "Parent"]).assert().success();
    kanban(&env)
        .args(["stats", "--family", "TASK-001"])
        .assert()
        .success()
        .stdout(predicate::str::contains("TASK-001 0 0 0 0 0 0 0 0"));
    kanban(&env)
        .args(["stats", "--family", "TASK-999"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not found"));
}

#[test]
fn compact_stats_preserves_totals_report_and_errors() {
    let env = board();
    let stats_dir = env.kanban().join("stats");
    std::fs::create_dir_all(&stats_dir).unwrap();
    let events: String = (0..80)
        .map(|i| {
            serde_json::json!({"kind": "usage", "ts": "2026-01-01T12:00:00",
                "task_id": format!("TASK-{i}"), "tokens": 1000,
                "backend": format!("backend-{i:03}"), "model": format!("provider-{i:03}/model")
            })
            .to_string()
                + "\n"
        })
        .collect();
    std::fs::write(stats_dir.join("events.jsonl"), events).unwrap();
    let full = kanban(&env)
        .arg("stats")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let compact = kanban(&env)
        .args(["stats", "--compact"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let full = String::from_utf8(full).unwrap();
    let compact = String::from_utf8(compact).unwrap();
    assert!(compact.len() < full.len() / 2);
    for line in full
        .lines()
        .filter(|line| line.starts_with("Total") || line.starts_with("Average"))
    {
        assert!(compact.lines().any(|candidate| candidate == line), "{line}");
    }
    assert!(compact.contains("80,000"));
    let report = compact
        .lines()
        .find_map(|line| line.strip_prefix("Full report: "))
        .unwrap();
    assert_eq!(std::fs::read_to_string(report).unwrap() + "\n", full);
    std::fs::write(
        env.kanban().join("config.yaml"),
        "thresholds:\n  compact_report_top_n: 1\n",
    )
    .unwrap();
    let smaller = kanban(&env)
        .args(["stats", "--compact"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    assert!(smaller.len() < compact.len());
    std::fs::write(
        env.kanban().join("config.yaml"),
        "thresholds:\n  compact_report_top_n: -1\n",
    )
    .unwrap();
    kanban(&env)
        .args(["stats", "--compact"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("must be a positive integer"));
    std::fs::write(
        env.kanban().join("config.yaml"),
        "thresholds:\n  compact_report_top_n: 5\n",
    )
    .unwrap();
    std::fs::remove_dir_all(env.store().join("reports")).unwrap();
    std::fs::write(env.store().join("reports"), "blocked").unwrap();
    kanban(&env)
        .args(["stats", "--compact"])
        .assert()
        .failure()
        .stdout(predicate::str::contains("Full report:").not());
    kanban(&env)
        .args(["--project", "missing-project", "stats", "--compact"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no such project"));
}

fn quality_section(report: &str) -> &str {
    let start = report
        .find("=== DATA QUALITY")
        .expect("data-quality section");
    let rest = &report[start..];
    let end = rest.find("=== TOKENS").expect("tokens follow the section");
    &rest[..end]
}

#[test]
fn stats_reports_malformed_lines_and_keeps_valid_totals() {
    let env = board();
    let stats_dir = env.kanban().join("stats");
    std::fs::create_dir_all(&stats_dir).unwrap();
    let path = stats_dir.join("events.jsonl");
    let mut bytes = Vec::new();
    bytes.extend(
        br#"{"kind":"usage","ts":"2026-01-01T12:00:00","task_id":"TASK-1","tokens":1000,"backend":"claude","model":"anthropic/opus"}"#
            ,
    );
    bytes.push(b'\n');
    bytes.extend(br#"{"kind":"nope"}"#);
    bytes.push(b'\n');
    bytes.extend([0xff, 0xfe]);
    bytes.push(b'\n');
    std::fs::write(&path, &bytes).unwrap();

    let plain = kanban(&env).arg("stats").assert().success();
    let stdout = String::from_utf8(plain.get_output().stdout.clone()).unwrap();
    let stderr = String::from_utf8(plain.get_output().stderr.clone()).unwrap();
    assert!(stdout.contains("=== DATA QUALITY: REPORT INCOMPLETE ==="));
    assert!(stdout.contains(&path.display().to_string()));
    assert!(stdout.contains("2 malformed lines"));
    assert!(stdout.contains("Total tokens: 1,000"));
    assert!(stderr.contains("warning:"));
    assert!(stderr.contains("DATA QUALITY"));

    let compact_cmd = kanban(&env).args(["stats", "--compact"]).assert().success();
    let compact = String::from_utf8(compact_cmd.get_output().stdout.clone()).unwrap();
    let compact_err = String::from_utf8(compact_cmd.get_output().stderr.clone()).unwrap();
    assert_eq!(quality_section(&stdout), quality_section(&compact));
    assert!(compact_err.contains("warning:"));
    let report = compact
        .lines()
        .find_map(|line| line.strip_prefix("Full report: "))
        .unwrap();
    assert_eq!(std::fs::read_to_string(report).unwrap() + "\n", stdout);

    std::fs::write(
        env.kanban().join("config.yaml"),
        "thresholds:\n  stats_issue_samples: 0\n",
    )
    .unwrap();
    let hidden = String::from_utf8(
        kanban(&env)
            .arg("stats")
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert!(hidden.contains(&path.display().to_string()));
    assert!(hidden.contains("2 malformed lines"));
    assert!(
        !hidden
            .lines()
            .any(|line| line.trim_start().starts_with("line "))
    );

    std::fs::write(
        env.kanban().join("config.yaml"),
        "thresholds:\n  stats_issue_samples: -1\n",
    )
    .unwrap();
    kanban(&env)
        .arg("stats")
        .assert()
        .failure()
        .stderr(predicate::str::contains("non-negative"));
    kanban(&env)
        .args(["--project", "missing-project", "stats"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no such project"));
}

#[test]
fn stats_reports_an_unreadable_events_file() {
    let env = board();
    let path = env.kanban().join("stats").join("events.jsonl");
    std::fs::create_dir_all(&path).unwrap();
    let asserted = kanban(&env).arg("stats").assert().success();
    let stdout = String::from_utf8(asserted.get_output().stdout.clone()).unwrap();
    assert!(stdout.contains("unreadable"));
    assert!(stdout.contains(&path.display().to_string()));
    assert!(stdout.contains("=== DATA QUALITY: REPORT INCOMPLETE ==="));
}

#[test]
fn stats_reads_an_unregistered_local_board_in_place() {
    let env = Env::new();
    let local = env.work().join(".kanban");
    std::fs::create_dir_all(&local).unwrap();
    std::fs::write(
        local.join("config.yaml"),
        "thresholds:\n  stats_issue_samples: -1\n",
    )
    .unwrap();
    // The local config is read (its invalid threshold is reported) ...
    kanban(&env)
        .arg("stats")
        .assert()
        .failure()
        .stderr(predicate::str::contains("stats_issue_samples"));
    std::fs::write(local.join("config.yaml"), "thresholds:\n").unwrap();
    kanban(&env).arg("stats").assert().success();
    kanban(&env).args(["stats", "--compact"]).assert().success();
    // ... but a read-only report never adopts the board into the store.
    assert!(local.join("config.yaml").is_file());
    assert!(ProjectStore::at(env.store()).list().unwrap().is_empty());
}

#[test]
fn compact_stats_works_outside_a_board_and_is_scoped_to_stats() {
    let env = Env::new();
    kanban(&env)
        .args(["stats", "--compact"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Full report:"));
    kanban(&env)
        .args(["show", "TASK-001", "--compact"])
        .assert()
        .failure();
}

#[test]
fn init_creates_board() {
    let dir = Env::new();
    kanban(&dir)
        .arg("init")
        .assert()
        .success()
        .stdout(predicate::str::contains("Initialized project "))
        .stdout(predicate::str::contains(" for "));
    assert!(dir.kanban().join("config.yaml").is_file());
    assert!(
        !dir.work().join(".kanban").exists(),
        "init must not create a local .kanban"
    );
}

#[test]
fn create_list_show_flow() {
    let dir = board();
    kanban(&dir)
        .args([
            "create",
            "Fix login bug",
            "--description",
            "Users cannot log in",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Created task TASK-001: Fix login bug",
        ));

    kanban(&dir)
        .arg("list")
        .assert()
        .success()
        .stdout(predicate::str::contains("TASK-001"))
        .stdout(predicate::str::contains("todo"));

    kanban(&dir)
        .args(["show", "TASK-001"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Title: Fix login bug"))
        .stdout(predicate::str::contains("Users cannot log in"));
}

#[test]
fn create_can_opt_one_task_into_designer_and_reviewer() {
    let dir = board();
    kanban(&dir)
        .args(["create", "Just this task", "--designer", "--reviewer"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Created task TASK-001"));

    let ops = Operations::new(dir.data_root());
    let task = ops.get_task("TASK-001").unwrap().unwrap();
    assert!(task.use_designer);
    assert!(task.use_reviewer);
    assert!(!task.interactive);
}

#[test]
fn create_and_edit_set_the_task_role_and_subagent_model() {
    let dir = board();
    kanban(&dir)
        .args([
            "create",
            "Lead",
            "--role",
            "orchestrator",
            "--subagent-model",
            "executor_cheap",
            "--planner",
        ])
        .assert()
        .success();
    let ops = Operations::new(dir.data_root());
    let task = ops.get_task("TASK-001").unwrap().unwrap();
    assert_eq!(task.agent_role.as_deref(), Some("orchestrator"));
    assert_eq!(task.subagent_model.as_deref(), Some("executor_cheap"));
    assert!(task.use_orchestrator);
    kanban(&dir)
        .args(["show", "TASK-001"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Role: orchestrator"))
        .stdout(predicate::str::contains("Planner: on"));

    kanban(&dir)
        .args(["edit", "TASK-001", "--role", "", "--subagent-model", ""])
        .assert()
        .success();
    let task = ops.get_task("TASK-001").unwrap().unwrap();
    assert_eq!(task.agent_role, None);
    assert_eq!(task.subagent_model, None);

    kanban(&dir)
        .args(["edit", "TASK-001", "--role", "designer"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("unknown role"));
}

#[test]
fn create_can_mark_a_task_silent() {
    let dir = board();
    kanban(&dir)
        .args(["create", "Decide yourself", "--silence"])
        .assert()
        .success();

    let task = Operations::new(dir.data_root())
        .get_task("TASK-001")
        .unwrap()
        .unwrap();
    assert!(task.silence);
    kanban(&dir)
        .args(["show", "TASK-001"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Silence: on"));

    kanban(&dir)
        .args(["ask", "TASK-001", "Which approach?", "--agent"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("silence mode"))
        .stderr(predicate::str::contains("kanban suggest"));
    kanban(&dir)
        .args(["ask", "TASK-001", "Which approach?"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("silence mode"));

    let form = dir.work().join("ask.yaml");
    std::fs::write(&form, "questions:\n  - prompt: Which one?\n").unwrap();
    kanban(&dir)
        .args([
            "ask-form",
            "TASK-001",
            "--file",
            form.to_str().unwrap(),
            "--agent",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("silence mode"));

    kanban(&dir)
        .args(["suggest", "TASK-001", "Picked the smaller API"])
        .assert()
        .success();
}

#[test]
fn create_can_mark_a_task_readonly() {
    let dir = board();
    kanban(&dir)
        .args(["create", "Investigate only", "--readonly"])
        .assert()
        .success();

    let task = Operations::new(dir.data_root())
        .get_task("TASK-001")
        .unwrap()
        .unwrap();
    assert_eq!(task.permission(), Some("readonly"));
    kanban(&dir)
        .args(["show", "TASK-001"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Permission: readonly"));
}

#[test]
fn create_with_launch_at_schedules_the_next_local_occurrence() {
    let dir = board();
    kanban(&dir)
        .args(["create", "Nightly job", "--launch-at", "03:30"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Created task TASK-001"))
        .stdout(predicate::str::contains("Planned launch at "));

    let ops = Operations::new(dir.data_root());
    let task = ops.get_task("TASK-001").unwrap().unwrap();
    let launch_at = task.launch_at.expect("schedule stored");
    assert_eq!(launch_at.format("%H:%M").to_string(), "03:30");
    assert!(launch_at > kanban4ai::core::timefmt::now());

    // `show` surfaces the schedule; `list --format json` carries it in the dump.
    kanban(&dir)
        .args(["show", "TASK-001"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Planned launch: "));
    let json = kanban(&dir)
        .args(["list", "--format", "json"])
        .output()
        .unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    assert!(parsed[0]["launch_at"].is_string());
}

#[test]
fn create_rejects_an_invalid_launch_at() {
    let dir = board();
    for bad in ["25:00", "10:60", "tomorrow", ""] {
        kanban(&dir)
            .args(["create", "Bad schedule", "--launch-at", bad])
            .assert()
            .failure()
            .stderr(predicate::str::contains("invalid --launch-at"));
    }
    let ops = Operations::new(dir.data_root());
    assert!(
        ops.list_tasks(Some("todo"), None, "created", "asc")
            .unwrap()
            .is_empty(),
        "no task may be created on a refused --launch-at"
    );
}

#[test]
fn list_json_is_valid_and_complete() {
    let dir = board();
    kanban(&dir)
        .args([
            "create",
            "Json task",
            "--model",
            "opus",
            "--backend",
            "claude",
        ])
        .assert()
        .success();

    let output = kanban(&dir)
        .args(["list", "--format", "json"])
        .output()
        .unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let task = &parsed[0];
    assert_eq!(task["id"], "TASK-001");
    assert_eq!(task["status"], "todo");
    assert_eq!(task["ai_model"], "opus");
    assert_eq!(task["agent_backend"], "claude");
    assert!(task["created_at"].is_string());
}

#[test]
fn move_and_agent_rules() {
    let dir = board();
    kanban(&dir).args(["create", "Rules"]).assert().success();

    kanban(&dir)
        .args(["move", "TASK-001", "review"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Task TASK-001 moved to review"));

    kanban(&dir)
        .args(["move", "TASK-001", "done", "--agent"])
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "Permission denied: Agent cannot move tasks to Done",
        ));

    kanban(&dir)
        .args(["move", "TASK-001", "nowhere"])
        .assert()
        .success()
        .stderr(predicate::str::contains("Invalid status 'nowhere'"));

    kanban(&dir)
        .args(["move", "TASK-001", "done"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Task TASK-001 moved to done"));
}

#[test]
fn take_and_done_agent_flow() {
    let dir = board();
    kanban(&dir)
        .args(["create", "Agent job"])
        .assert()
        .success();

    kanban(&dir)
        .args(["take", "TASK-001", "--session", "ses-cli", "--agent"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Task TASK-001 assigned to session ses-cli",
        ))
        .stdout(predicate::str::contains("Status: in_progress"));

    // agent done without context is refused
    kanban(&dir)
        .args(["done", "TASK-001", "--session", "ses-cli", "--agent"])
        .assert()
        .success()
        .stderr(predicate::str::contains("without recording context"));

    kanban(&dir)
        .args(["context", "TASK-001", "implemented the fix"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Context added to TASK-001"));

    kanban(&dir)
        .args(["done", "TASK-001", "--session", "ses-cli", "--agent"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Task TASK-001 marked as review"));

    // human confirms
    kanban(&dir)
        .args(["done", "TASK-001", "--session", "ses-cli"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Task TASK-001 marked as done"));
}

#[test]
fn question_pipeline_via_cli() {
    let dir = board();
    kanban(&dir).args(["create", "Ask me"]).assert().success();

    kanban(&dir)
        .args([
            "ask",
            "TASK-001",
            "Tabs or spaces?",
            "--agent",
            "--variants",
            "Tabs",
            "--variants",
            "Spaces",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Question added to TASK-001"))
        .stdout(predicate::str::contains("Task has pending questions."));

    kanban(&dir)
        .args(["questions", "TASK-001"])
        .assert()
        .success()
        .stdout(predicate::str::contains("[question] Tabs or spaces?"))
        .stdout(predicate::str::contains("variants: Tabs, Spaces"));

    kanban(&dir)
        .args(["answer", "TASK-001", "0", "Spaces"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Answer added to TASK-001"));

    kanban(&dir)
        .args(["questions", "TASK-001"])
        .assert()
        .success()
        .stdout(predicate::str::contains("No open messages."));

    kanban(&dir)
        .args(["suggest", "TASK-001", "Could also add linting"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Suggestion added to TASK-001"));
}

#[test]
fn answer_reports_remaining_questions_and_resume_state() {
    let dir = board();
    kanban(&dir).args(["create", "Two asks"]).assert().success();
    kanban(&dir)
        .args(["move", "TASK-001", "in_progress"])
        .assert()
        .success();
    kanban(&dir)
        .args(["ask", "TASK-001", "First?"])
        .assert()
        .success();
    kanban(&dir)
        .args(["ask", "TASK-001", "Second?"])
        .assert()
        .success();

    kanban(&dir)
        .args(["answer", "TASK-001", "0", "One"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Answer added to TASK-001"))
        .stdout(predicate::str::contains("1 question(s) still open"));

    // auto_launch is disabled on the quiet board, so the last answer reports
    // the skipped resume instead of a relaunched session.
    kanban(&dir)
        .args(["answer", "TASK-001", "0", "Two"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "All questions answered; agent was not running and auto-resume is off",
        ));
}

#[test]
fn ask_form_posts_questions_from_yaml_file() {
    let dir = board();
    kanban(&dir).args(["create", "Form me"]).assert().success();

    let form_path = dir.work().join("form.yaml");
    std::fs::write(
        &form_path,
        "questions:\n  - prompt: Which backend?\n    options: [OAuth2, API key]\n  - prompt: Any constraints?\n",
    )
    .unwrap();

    kanban(&dir)
        .args(["ask-form", "TASK-001", "--file"])
        .arg(&form_path)
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Posted 2 question(s) from form to TASK-001",
        ))
        .stdout(predicate::str::contains("Task has pending questions."));

    kanban(&dir)
        .args(["questions", "TASK-001"])
        .assert()
        .success()
        .stdout(predicate::str::contains("[question] Which backend?"))
        .stdout(predicate::str::contains("variants: OAuth2, API key"))
        .stdout(predicate::str::contains("[question] Any constraints?"));
}

/// An agent's cwd is the code folder, so `--file .kanban/forms/…` (the shape
/// the prompt used before the split, and habit afterwards) cannot be found
/// there; the path is retried against the board.
#[test]
fn ask_form_and_context_resolve_a_file_against_the_board() {
    let dir = board();
    kanban(&dir)
        .args(["create", "Board-relative file"])
        .assert()
        .success();

    let forms = dir.kanban().join("forms");
    std::fs::create_dir_all(&forms).unwrap();
    std::fs::write(
        forms.join("TASK-001.ask.yaml"),
        "questions:\n  - prompt: Which root?\n",
    )
    .unwrap();
    std::fs::write(dir.kanban().join("note.txt"), "board-relative note\n").unwrap();

    kanban(&dir)
        .args([
            "ask-form",
            "TASK-001",
            "--file",
            ".kanban/forms/TASK-001.ask.yaml",
            "--agent",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Posted 1 question(s)"));

    kanban(&dir)
        .args(["context", "TASK-001", "", "--file", "note.txt"])
        .assert()
        .success();

    kanban(&dir)
        .args(["questions", "TASK-001"])
        .assert()
        .success()
        .stdout(predicate::str::contains("[question] Which root?"));
    let thread_file = dir.kanban().join("threads/TASK-001.yaml");
    assert!(
        std::fs::read_to_string(&thread_file)
            .unwrap()
            .contains("board-relative note")
    );
}

#[test]
fn ask_form_rejects_an_invalid_form() {
    let dir = board();
    kanban(&dir).args(["create", "Bad form"]).assert().success();

    let form_path = dir.work().join("bad.yaml");
    std::fs::write(&form_path, "questions: []\n").unwrap();

    kanban(&dir)
        .args(["ask-form", "TASK-001", "--file"])
        .arg(&form_path)
        .assert()
        .failure();

    // Nothing was posted.
    kanban(&dir)
        .args(["questions", "TASK-001"])
        .assert()
        .success()
        .stdout(predicate::str::contains("No open messages."));
}

#[test]
fn reject_and_unreject_quarantine_a_context_message() {
    let dir = board();
    kanban(&dir)
        .args(["create", "Reject me"])
        .assert()
        .success();

    // MSG-001/002 are the seeded system/task messages, so this context lands
    // on MSG-003.
    kanban(&dir)
        .args(["context", "TASK-001", "poisoned note", "--source", "agent"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Context added to TASK-001"));

    kanban(&dir)
        .args(["reject", "TASK-001", "MSG-003"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Message MSG-003 rejected on TASK-001",
        ));

    let raw = std::fs::read_to_string(dir.kanban().join("threads/TASK-001.yaml")).unwrap();
    assert!(raw.contains("status: rejected"));

    kanban(&dir)
        .args(["reject", "TASK-001", "MSG-404"])
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "Message MSG-404 not found on TASK-001",
        ));

    kanban(&dir)
        .args(["unreject", "TASK-001", "MSG-003"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Message MSG-003 restored on TASK-001",
        ));

    let raw = std::fs::read_to_string(dir.kanban().join("threads/TASK-001.yaml")).unwrap();
    assert!(!raw.contains("status: rejected"));
}

#[test]
fn chain_set_show_clear() {
    let dir = board();
    kanban(&dir).args(["create", "Target"]).assert().success();
    kanban(&dir).args(["create", "Follower"]).assert().success();

    kanban(&dir)
        .args(["chain", "TASK-002", "TASK-001"])
        .assert()
        .success()
        .stdout(predicate::str::contains("TASK-002 chained to TASK-001"));

    kanban(&dir)
        .args(["chain", "TASK-002"])
        .assert()
        .success()
        .stdout(predicate::str::contains("TASK-002 is chained to TASK-001"));

    kanban(&dir)
        .args(["chain", "TASK-002", "TASK-002"])
        .assert()
        .success()
        .stderr(predicate::str::contains("cannot be chained to itself"));

    kanban(&dir)
        .args(["chain", "TASK-002", "--clear"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Chain removed from TASK-002"));
}

#[test]
fn edits_and_rerun() {
    let dir = board();
    kanban(&dir)
        .args(["create", "Reviewable"])
        .assert()
        .success();
    kanban(&dir)
        .args(["move", "TASK-001", "review"])
        .assert()
        .success();

    kanban(&dir)
        .args(["edits", "TASK-001", "Handle the edge case too"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Review edits saved on TASK-001"));

    kanban(&dir)
        .args(["rerun", "TASK-001"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Task TASK-001 re-running (ses-"));
}

#[test]
fn rerun_queues_by_default_and_now_launches() {
    let dir = board();
    let sleeper = dir.work().join("fake-agent.sh");
    std::fs::write(&sleeper, "#!/bin/sh\nexec sleep 30\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&sleeper).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&sleeper, perms).unwrap();
    }
    write_board_config(
        &dir,
        &format!(
            "notifications:\n  enabled: false\n\
auto_launch:\n  enabled: true\n  use_tmux: true\n  terminal_fallback: true\n  default_agent: opencode\n\
agents:\n  opencode:\n    command: {}\n    extra_args: []\n",
            sleeper.display()
        ),
    );
    kanban(&dir)
        .args(["create", "Reviewable"])
        .assert()
        .success();
    kanban(&dir)
        .args(["move", "TASK-001", "review"])
        .assert()
        .success();
    kanban(&dir)
        .args(["edits", "TASK-001", "Fold these edits"])
        .assert()
        .success();

    // Default: with the queue able to dispatch, the re-run parks in the
    // queue; the CLI does not pump it, so the next tick starts the run.
    kanban(&dir)
        .args(["rerun", "TASK-001"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Task TASK-001 queued for re-run"));
    let task = project_ops(&dir).get_task("TASK-001").unwrap().unwrap();
    assert_eq!(
        task.run_phase,
        Some(kanban4ai::core::models::RunPhase::Queued)
    );
    assert_eq!(task.session, None);

    // --now bypasses the queue and launches immediately.
    kanban(&dir)
        .args(["move", "TASK-001", "review"])
        .assert()
        .success();
    kanban(&dir)
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .args(["rerun", "TASK-001", "--now"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Task TASK-001 re-running (ses-"));
    let task = project_ops(&dir).get_task("TASK-001").unwrap().unwrap();
    assert_ne!(
        task.run_phase,
        Some(kanban4ai::core::models::RunPhase::Queued)
    );
    assert!(task.session.is_some());
    kanban(&dir).args(["stop", "TASK-001"]).assert().success();
}

#[test]
fn archive_flow() {
    let dir = board();
    kanban(&dir).args(["create", "Old work"]).assert().success();
    kanban(&dir)
        .args(["move", "TASK-001", "done"])
        .assert()
        .success();

    kanban(&dir)
        .arg("archive-done")
        .assert()
        .success()
        .stdout(predicate::str::contains("Archived 1 done task(s)."));

    kanban(&dir)
        .arg("archive")
        .assert()
        .success()
        .stdout(predicate::str::contains("TASK-001"))
        .stdout(predicate::str::contains("Old work"));
}

#[test]
fn detach_runs_command_and_declares_wait() {
    let dir = board();
    kanban(&dir)
        .args(["create", "Long export"])
        .assert()
        .success();
    kanban(&dir)
        .args(["take", "TASK-001", "--session", "ses-detach-cli", "--agent"])
        .assert()
        .success();

    kanban(&dir)
        .args([
            "detach",
            "TASK-001",
            "--session",
            "ses-detach-cli",
            "--eta",
            "30",
            "--note",
            "cli smoke export",
            "--",
            "sh",
            "-c",
            "echo cli-detached-ok",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Detached pid"))
        .stdout(predicate::str::contains(".kanban/detached/TASK-001-"))
        .stdout(predicate::str::contains("Relaunch deadline:"));

    let detached_dir = dir.kanban().join("detached");
    let status_file = wait_for_status_file(&detached_dir);
    assert_eq!(
        std::fs::read_to_string(&status_file).unwrap().trim(),
        "0",
        "detached command records a clean exit"
    );

    // A command is required after `--`.
    kanban(&dir)
        .args(["detach", "TASK-001", "--session", "ses-detach-cli"])
        .assert()
        .failure();
}

/// Poll `.kanban/detached/` until the job's `.status` file lands.
fn wait_for_status_file(detached_dir: &std::path::Path) -> std::path::PathBuf {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        if let Ok(entries) = std::fs::read_dir(detached_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().is_some_and(|ext| ext == "status") {
                    return path;
                }
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "detached status file never appeared in {}",
            detached_dir.display()
        );
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

#[test]
fn sessions_heartbeat_check_recover() {
    let dir = board();
    kanban(&dir).args(["create", "Crashy"]).assert().success();
    kanban(&dir)
        .args(["take", "TASK-001", "--session", "ses-hb", "--agent"])
        .assert()
        .success();

    kanban(&dir)
        .args(["heartbeat", "--session", "ses-hb"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Heartbeat updated for session ses-hb",
        ));

    kanban(&dir)
        .arg("sessions")
        .assert()
        .success()
        .stdout(predicate::str::contains("ses-hb"))
        .stdout(predicate::str::contains("Crashy"));

    kanban(&dir)
        .arg("check-sessions")
        .assert()
        .success()
        .stdout(predicate::str::contains("No crashed sessions found."))
        // not a git repository is the deterministic answer in the test board
        .stdout(predicate::str::contains(
            "Isolation: unavailable — not a git repository",
        ));

    kanban(&dir)
        .args(["recover", "TASK-001"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Task TASK-001 recovered and moved to To Do",
        ));
}

/// check-sessions surfaces provenance overlaps: two tasks whose sessions ran
/// concurrently and both wrote the same file get one report line.
#[test]
fn check_sessions_reports_provenance_overlaps() {
    let dir = board();
    kanban(&dir).args(["create", "Writer A"]).assert().success();
    kanban(&dir).args(["create", "Writer B"]).assert().success();
    kanban(&dir)
        .args(["take", "TASK-001", "--session", "ses-ovl-a", "--agent"])
        .assert()
        .success();
    kanban(&dir)
        .args(["take", "TASK-002", "--session", "ses-ovl-b", "--agent"])
        .assert()
        .success();

    // Both sessions are still active, so their lifetimes overlap; seed the
    // manifests their exits would have left behind.
    let provenance_dir = dir.kanban().join("provenance");
    std::fs::create_dir_all(&provenance_dir).unwrap();
    for session in ["ses-ovl-a", "ses-ovl-b"] {
        std::fs::write(
            provenance_dir.join(format!("{session}.yaml")),
            format!("session_id: {session}\nbackend: claude\nwrites:\n- src/lib.rs\ngenerated_at: '2026-08-27T20:00:00'\n"),
        )
        .unwrap();
    }

    kanban(&dir)
        .arg("check-sessions")
        .assert()
        .success()
        .stdout(predicate::str::contains("Provenance overlap:"))
        .stdout(predicate::str::contains("TASK-001 (ses-ovl-a)"))
        .stdout(predicate::str::contains("TASK-002 (ses-ovl-b)"))
        .stdout(predicate::str::contains(
            "both wrote src/lib.rs while running concurrently",
        ));
}

#[test]
fn stop_closes_active_session_and_keeps_task_in_progress() {
    let dir = board();
    kanban(&dir).args(["create", "Stop me"]).assert().success();
    kanban(&dir)
        .args(["take", "TASK-001", "--session", "ses-cli-stop", "--agent"])
        .assert()
        .success();

    kanban(&dir)
        .args(["stop", "TASK-001"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Stopped TASK-001 session ses-cli-stop",
        ));

    kanban(&dir)
        .arg("sessions")
        .assert()
        .success()
        .stdout(predicate::str::contains("No active sessions."));

    kanban(&dir)
        .args(["show", "TASK-001"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Status: in_progress"))
        .stdout(predicate::str::contains("ses-cli-stop"));

    kanban(&dir)
        .args(["stop", "TASK-001"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("has no active session"));

    kanban(&dir)
        .args(["stop", "TASK-404"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("Task TASK-404 not found"));
}

#[test]
fn sessions_uses_saved_name_when_task_file_is_missing() {
    let dir = board();
    kanban(&dir)
        .args(["create", "Missing task label"])
        .assert()
        .success();
    kanban(&dir)
        .args([
            "take",
            "TASK-001",
            "--session",
            "ses-missing-task",
            "--agent",
        ])
        .assert()
        .success();
    std::fs::remove_file(dir.kanban().join("tasks/in_progress/TASK-001.md")).unwrap();

    kanban(&dir)
        .arg("sessions")
        .assert()
        .success()
        .stdout(predicate::str::contains("ses-missing-task"))
        .stdout(predicate::str::contains("Missing task label"));
}

#[test]
fn compact_reports_no_context() {
    let dir = board();
    kanban(&dir).args(["create", "Empty"]).assert().success();
    kanban(&dir)
        .args(["compact", "TASK-001"])
        .assert()
        .success()
        .stdout(predicate::str::contains("No context found for this task."));
}

#[test]
fn revert_command_reports_missing_backups() {
    let dir = board();
    kanban(&dir)
        .args(["create", "Needs revert"])
        .assert()
        .success();

    kanban(&dir)
        .args(["revert", "TASK-001", "--session", "ses-revert-test"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("Failed to launch revert"));
}

#[test]
fn version_flag_works() {
    let dir = Env::new();
    kanban(&dir)
        .arg("--version")
        .assert()
        .success()
        .stdout(predicate::str::contains("kanban"));
}

#[test]
fn tui_requires_interactive_terminal() {
    let dir = board();
    kanban(&dir)
        .arg("tui")
        .assert()
        .failure()
        .stderr(predicate::str::contains("interactive terminal"));

    kanban(&dir)
        .assert()
        .failure()
        .stderr(predicate::str::contains("interactive terminal"));
}

#[test]
fn init_is_a_noop_when_already_registered() {
    let dir = board();
    kanban(&dir).args(["create", "Keep me"]).assert().success();

    kanban(&dir)
        .arg("init")
        .assert()
        .success()
        .stdout(predicate::str::contains("already initialized"));

    kanban(&dir)
        .arg("list")
        .assert()
        .success()
        .stdout(predicate::str::contains("TASK-001"))
        .stdout(predicate::str::contains("Keep me"));
    assert!(!dir.work().join(".kanban").exists());
}

#[test]
fn create_context_and_heartbeat_do_not_create_local_kanban() {
    let dir = board();
    kanban(&dir)
        .args(["create", "Keep work clean"])
        .assert()
        .success();
    kanban(&dir)
        .args(["context", "TASK-001", "note"])
        .assert()
        .success();
    kanban(&dir)
        .args(["heartbeat", "--session", "ses-missing"])
        .assert()
        .success();
    assert!(
        !dir.work().join(".kanban").exists(),
        "board commands must not recreate .kanban in the work folder"
    );
}

#[test]
fn init_migrates_a_legacy_local_board() {
    let dir = Env::new();
    std::fs::create_dir_all(dir.work().join(".kanban/tasks/todo")).unwrap();
    std::fs::write(
        dir.work().join(".kanban/config.yaml"),
        "tui:\n  name: Legacy\n",
    )
    .unwrap();
    std::fs::write(dir.work().join(".kanban/tasks/todo/TASK-001.md"), "old").unwrap();

    kanban(&dir)
        .arg("init")
        .assert()
        .success()
        .stdout(predicate::str::contains("Initialized project Legacy"));

    assert!(!dir.work().join(".kanban").exists());
    assert!(dir.kanban().join("tasks/todo/TASK-001.md").is_file());
}

#[test]
fn list_without_a_project_exits_one() {
    let dir = Env::new();
    kanban(&dir)
        .arg("list")
        .assert()
        .failure()
        .stderr(predicate::str::contains("not inside a kanban project"));
}

#[test]
fn project_add_list_rename_remove_and_path() {
    let dir = Env::new();
    kanban(&dir)
        .args(["project", "add", ".", "--name", "Board One"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Added project Board One"));

    kanban(&dir)
        .args(["project", "list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Board One"));

    kanban(&dir)
        .args(["project", "rename", "Board One", "Board Two"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Renamed project"));

    kanban(&dir)
        .args(["project", "path", "Board Two"])
        .assert()
        .success()
        .stdout(predicate::str::contains(dir.work().display().to_string()));

    kanban(&dir)
        .args(["project", "remove", "Board Two", "--yes"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Unregistered project"));

    kanban(&dir)
        .args(["project", "list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("No projects registered."));
}

#[test]
fn project_rename_updates_the_board_settings_name() {
    let dir = Env::new();
    kanban(&dir)
        .args(["project", "add", ".", "--name", "Folder Name"])
        .assert()
        .success();

    let config = dir.kanban().join("config.yaml");
    let before = std::fs::read_to_string(&config).expect("board config");
    assert!(
        before.contains("name: Kanban") || before.contains("name: Folder Name"),
        "{before}"
    );

    kanban(&dir)
        .args(["project", "rename", "Folder Name", "Ledger Book"])
        .assert()
        .success();

    let after = std::fs::read_to_string(&config).expect("board config after rename");
    assert!(
        after.contains("name: Ledger Book"),
        "the projects list reads tui.name, so a CLI rename must write it: {after}"
    );
}

#[test]
fn project_flag_selects_a_registered_board() {
    let dir = board();
    kanban(&dir).args(["create", "Flagged"]).assert().success();

    let elsewhere = tempfile::tempdir().unwrap();
    let mut cmd = Command::cargo_bin("kanban4ai").expect("binary builds");
    cmd.current_dir(elsewhere.path());
    cmd.env("KANBAN_HOME", dir.store());
    cmd.env_remove("KANBAN_SESSION");
    cmd.env_remove("KANBAN_PROJECT");
    cmd.args(["--project", dir.work().to_str().unwrap(), "list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Flagged"));
}

#[test]
fn list_silently_adopts_an_unregistered_local_board() {
    let dir = Env::new();
    std::fs::create_dir_all(dir.work().join(".kanban/tasks/todo")).unwrap();
    std::fs::write(
        dir.work().join(".kanban/config.yaml"),
        "tui:\n  name: Adopted\n",
    )
    .unwrap();

    kanban(&dir)
        .arg("list")
        .assert()
        .success()
        .stdout(predicate::str::contains("No tasks found."));

    assert!(!dir.work().join(".kanban").exists());
    assert!(dir.kanban().join("config.yaml").is_file());

    kanban(&dir)
        .arg("list")
        .assert()
        .success()
        .stdout(predicate::str::contains("No tasks found."));
}

#[test]
fn list_leaves_a_board_in_place_when_a_session_is_live() {
    let dir = Env::new();
    std::fs::create_dir_all(dir.work().join(".kanban/sessions")).unwrap();
    std::fs::write(
        dir.work().join(".kanban/config.yaml"),
        "tui:\n  name: Live\n",
    )
    .unwrap();
    let now = kanban4ai::core::timefmt::format(&kanban4ai::core::timefmt::now());
    std::fs::write(
        dir.work().join(".kanban/sessions/ses-live.yaml"),
        format!(
            "id: ses-live\ntask_id: TASK-001\nstatus: active\nstarted_at: '{now}'\nlast_seen: '{now}'\n"
        ),
    )
    .unwrap();

    kanban(&dir)
        .arg("list")
        .assert()
        .success()
        .stderr(predicate::str::contains("active agent sessions"))
        .stdout(predicate::str::contains("No tasks found."));

    assert!(dir.work().join(".kanban/config.yaml").is_file());
}

#[test]
fn init_copy_leaves_the_local_board() {
    let dir = Env::new();
    std::fs::create_dir_all(dir.work().join(".kanban/tasks/todo")).unwrap();
    std::fs::write(
        dir.work().join(".kanban/config.yaml"),
        "tui:\n  name: Copy\n",
    )
    .unwrap();
    std::fs::write(dir.work().join(".kanban/tasks/todo/TASK-001.md"), "stay").unwrap();

    kanban(&dir).args(["init", "--copy"]).assert().success();

    assert!(dir.work().join(".kanban/tasks/todo/TASK-001.md").is_file());
    assert_eq!(
        std::fs::read_to_string(dir.kanban().join("tasks/todo/TASK-001.md")).unwrap(),
        "stay"
    );
}

#[test]
fn list_from_a_subdirectory_uses_the_registered_project() {
    let dir = board();
    kanban(&dir).args(["create", "Nested"]).assert().success();
    let nested = dir.work().join("src/lib");
    std::fs::create_dir_all(&nested).unwrap();

    let mut cmd = Command::cargo_bin("kanban4ai").expect("binary builds");
    cmd.current_dir(&nested);
    cmd.env("KANBAN_HOME", dir.store());
    cmd.env_remove("KANBAN_SESSION");
    cmd.env_remove("KANBAN_PROJECT");
    cmd.arg("list")
        .assert()
        .success()
        .stdout(predicate::str::contains("Nested"));
}

#[test]
fn statusline_bridge_feeds_the_claude_limits_row() {
    let dir = Env::new();
    let payload = r#"{"session_id":"ses-1","model":{"id":"claude-opus-5"},"rate_limits":{
        "five_hour":{"used_percentage":34.0,"resets_at":2000000000},
        "seven_day":{"used_percentage":3.0,"resets_at":2000000000}}}"#;

    kanban(&dir)
        .arg("statusline-bridge")
        .write_stdin(payload)
        .assert()
        .success()
        .stdout("");

    let bridge: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.store().join("claude-rate-limits.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(bridge["windows"][0]["label"], "5h");
    assert_eq!(bridge["windows"][0]["remaining_percent"], 66.0);
    assert_eq!(bridge["windows"][1]["label"], "7d");
    assert_eq!(bridge["windows"][1]["remaining_percent"], 97.0);

    // A current bridge answers without polling the usage endpoint, so the
    // claude entry is deterministic even with the network unreachable.
    let output = kanban(&dir)
        .args(["limits", "--format", "json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let limits: serde_json::Value = serde_json::from_slice(&output).unwrap();
    let claude = limits["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["provider"] == "claude")
        .unwrap();
    assert_eq!(claude["state"], "ready");
    assert_eq!(claude["windows"][0]["label"], "5h");
    assert_eq!(claude["windows"][0]["remaining_percent"], 66.0);
}

#[test]
fn statusline_bridge_ignores_payloads_without_rate_limits() {
    let dir = Env::new();

    kanban(&dir)
        .arg("statusline-bridge")
        .write_stdin(r#"{"session_id":"ses-1","context_window":{"total_input_tokens":10}}"#)
        .assert()
        .success()
        .stdout("");

    assert!(!dir.store().join("claude-rate-limits.json").exists());
}

#[test]
fn limits_bridge_install_wraps_and_restores_the_statusline() {
    let dir = Env::new();
    let config = tempfile::tempdir().unwrap();
    let settings = config.path().join("settings.json");
    std::fs::write(
        &settings,
        r#"{"model":"claude-opus-5","statusLine":{"type":"command","command":"tr a-z A-Z","refreshInterval":60}}"#,
    )
    .unwrap();

    let install = |dir: &Env| {
        let mut cmd = kanban(dir);
        cmd.env("CLAUDE_CONFIG_DIR", config.path());
        cmd.args(["limits", "bridge", "install"]).assert().success();
    };
    install(&dir);

    let settings_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
    let command = settings_json["statusLine"]["command"].as_str().unwrap();
    assert!(command.contains("claude-statusline-bridge.sh"));
    assert_eq!(settings_json["statusLine"]["type"], "command");
    assert_eq!(settings_json["statusLine"]["refreshInterval"], 60);
    assert_eq!(settings_json["model"], "claude-opus-5");
    assert!(
        settings
            .with_file_name("settings.json.kanban4ai-bak")
            .exists()
    );

    let wrapper = dir.store().join("claude-statusline-bridge.sh");
    let script = std::fs::read_to_string(&wrapper).unwrap();
    assert!(script.contains("statusline-bridge"));
    assert!(script.contains("printf '%s' \"$payload\" | tr a-z A-Z"));
    use std::os::unix::fs::PermissionsExt;
    assert!(std::fs::metadata(&wrapper).unwrap().permissions().mode() & 0o111 != 0);
    assert_eq!(
        std::fs::read_to_string(dir.store().join("claude-statusline-bridge.original"))
            .unwrap()
            .trim(),
        "tr a-z A-Z"
    );

    // Reinstall does not nest the wrap; the sidecar keeps the true original.
    install(&dir);
    let reinstalled: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
    assert_eq!(
        reinstalled["statusLine"]["command"].as_str().unwrap(),
        command
    );

    // The wrapper records a statusline payload and passes it through to the
    // original command unchanged.
    assert_cmd::Command::new("sh")
        .arg(&wrapper)
        .env("KANBAN_HOME", dir.store())
        .write_stdin(
            r#"{"rate_limits":{"five_hour":{"used_percentage":10.0,"resets_at":2000000000}}}"#,
        )
        .assert()
        .success()
        .stdout(predicate::str::contains("RATE_LIMITS"));
    let bridge: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.store().join("claude-rate-limits.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(bridge["windows"][0]["remaining_percent"], 90.0);

    let mut cmd = kanban(&dir);
    cmd.env("CLAUDE_CONFIG_DIR", config.path());
    cmd.args(["limits", "bridge", "remove"]).assert().success();

    let restored: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
    assert_eq!(restored["statusLine"]["command"], "tr a-z A-Z");
    assert_eq!(restored["model"], "claude-opus-5");
    assert!(!dir.store().join("claude-statusline-bridge.sh").exists());
    assert!(
        !dir.store()
            .join("claude-statusline-bridge.original")
            .exists()
    );
    assert!(
        !settings
            .with_file_name("settings.json.kanban4ai-bak")
            .exists()
    );
}

fn project_ops(env: &Env) -> Operations {
    let project = ProjectStore::at(env.store())
        .resolve_from_cwd(env.work())
        .expect("resolve")
        .expect("registered");
    Operations::for_project(&project)
}

fn write_board_config(env: &Env, body: &str) {
    std::fs::write(env.kanban().join("config.yaml"), body).expect("config");
}

/// Notifications stay enabled in the board file, but the test harness must
/// not deliver `notify-send` into the desktop session that launched `cargo test`.
#[test]
fn desktop_notifications_stay_off_the_session_during_cargo_test() {
    let env = Env::new();
    kanban(&env).arg("init").assert().success();
    write_board_config(
        &env,
        "notifications:\n  enabled: true\nauto_launch:\n  enabled: false\n",
    );

    let spy_dir = env.work().join("spy-bin");
    std::fs::create_dir_all(&spy_dir).unwrap();
    let log = env.work().join("notify.log");
    let spy = spy_dir.join("notify-send");
    std::fs::write(
        &spy,
        format!("#!/bin/sh\nprintf '%s\\n' \"$@\" >> {}\n", log.display()),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&spy).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&spy, perms).unwrap();
    }
    let path = format!(
        "{}:{}",
        spy_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    let run = |args: &[&str]| {
        kanban(&env)
            .env("PATH", &path)
            .args(args)
            .assert()
            .success();
    };
    run(&["create", "Quiet job"]);
    run(&["take", "TASK-001", "--session", "ses-quiet", "--agent"]);
    run(&["context", "TASK-001", "implemented the fix"]);
    run(&["done", "TASK-001", "--session", "ses-quiet", "--agent"]);
    run(&["done", "TASK-001"]);

    assert!(
        !log.exists(),
        "cargo test must not deliver notify-send to the desktop session: {}",
        std::fs::read_to_string(&log).unwrap_or_default()
    );
}

#[test]
fn daemon_once_is_quiet_on_an_empty_store() {
    let env = Env::new();
    kanban(&env)
        .args(["daemon", "--once"])
        .assert()
        .success()
        .stdout(predicate::str::is_empty());
}

#[test]
fn daemon_refuses_a_second_instance() {
    let env = board();
    let store = ProjectStore::at(env.store());
    let _lock = daemon::try_lock(&store).expect("hold daemon.lock");
    kanban(&env)
        .args(["daemon", "--once"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("already running"));
}

#[test]
fn daemon_once_releases_the_lock() {
    let env = board();
    kanban(&env).args(["daemon", "--once"]).assert().success();
    kanban(&env).args(["daemon", "--once"]).assert().success();
}

#[test]
fn daemon_interval_zero_is_rejected() {
    let env = Env::new();
    kanban(&env)
        .args(["daemon", "--once", "--interval", "0"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "--interval must be greater than 0",
        ));
}

#[test]
fn daemon_skips_a_missing_work_folder_with_one_warning() {
    let env = board();
    let project = ProjectStore::at(env.store())
        .resolve_from_cwd(env.work())
        .unwrap()
        .unwrap();
    let work = env.work().to_path_buf();
    std::fs::remove_dir_all(&work).expect("remove work folder");
    kanban(&env)
        .current_dir(env.store())
        .args(["daemon", "--once"])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("work folder is gone")
                .and(predicate::str::contains(&project.id)),
        );
}

#[test]
fn daemon_skips_a_project_with_queue_disabled() {
    let env = board();
    write_board_config(
        &env,
        "notifications:\n  enabled: false\nauto_launch:\n  enabled: true\norchestration:\n  queue_enabled: false\n",
    );
    kanban(&env).args(["create", "Parked"]).assert().success();
    project_ops(&env).enqueue_task("TASK-001").unwrap();
    kanban(&env)
        .args(["daemon", "--once"])
        .assert()
        .success()
        .stdout(predicate::str::is_empty());
    let task = project_ops(&env).get_task("TASK-001").unwrap().unwrap();
    assert_eq!(
        task.run_phase,
        Some(kanban4ai::core::models::RunPhase::Queued)
    );
}

#[test]
fn daemon_unknown_project_is_an_error() {
    let env = board();
    kanban(&env)
        .args(["daemon", "--once", "--project", "no-such-board"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no such project: no-such-board"));
}

#[test]
fn daemon_launches_a_queued_task_without_a_terminal() {
    let env = board();
    let sleeper = env.work().join("fake-agent.sh");
    std::fs::write(&sleeper, "#!/bin/sh\nexec sleep 30\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&sleeper).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&sleeper, perms).unwrap();
    }
    write_board_config(
        &env,
        &format!(
            "notifications:\n  enabled: false\n\
auto_launch:\n  enabled: true\n  use_tmux: true\n  terminal_fallback: true\n  default_agent: opencode\n\
agents:\n  opencode:\n    command: {}\n    extra_args: []\n",
            sleeper.display()
        ),
    );
    kanban(&env)
        .args(["create", "Daemon launch", "--backend", "opencode"])
        .assert()
        .success();
    project_ops(&env).enqueue_task("TASK-001").unwrap();

    let output = kanban(&env)
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .args(["daemon", "--once"])
        .assert()
        .success()
        .stdout(predicate::str::contains("dispatch TASK-001"))
        .get_output()
        .stdout
        .clone();
    let stdout = String::from_utf8_lossy(&output);
    let log = std::fs::read_to_string(env.store().join("logs/daemon.log")).expect("daemon.log");
    assert!(log.contains("dispatch TASK-001"), "{log}");

    let task = project_ops(&env).get_task("TASK-001").unwrap().unwrap();
    let session = task.session.expect("session pinned");
    assert!(
        stdout.contains(&session),
        "dispatch line should name the session: {stdout}"
    );

    if which("tmux") {
        let attached = std::process::Command::new("tmux")
            .args(["has-session", "-t", &format!("={session}")])
            .status()
            .expect("tmux has-session")
            .success();
        assert!(attached, "tmux session {session} should be attachable");
    }

    kanban(&env).args(["stop", "TASK-001"]).assert().success();
}

fn which(command: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|paths| {
        std::env::split_paths(&paths).any(|dir| {
            let path = dir.join(command);
            path.is_file()
        })
    })
}

/// Seed `<store>/update-status.json` as if a check had just answered, so the
/// CLI's cache path answers without any network.
fn seed_update_status(store: &Path, latest_version: &str, tag: &str) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let status = serde_json::json!({
        "checked_at": now,
        "latest_version": latest_version,
        "tag": tag,
        "asset_url": null,
        "checksum_url": null,
        "notes_url": "https://example.com/release",
    });
    std::fs::write(store.join("update-status.json"), status.to_string()).unwrap();
}

#[test]
fn update_check_is_offline_and_project_independent() {
    // The work folder is registered nowhere: `update` is matched before any
    // project resolution, so the command must not care.
    let dir = Env::new();
    // No curl on PATH → the blocking check fails fast instead of dialing
    // out or hanging; the suite stays network-free like the limits tests.
    kanban(&dir)
        .args(["update", "--check"])
        .env("PATH", "/nonexistent")
        .assert()
        .success()
        .stdout(predicate::str::contains("No cached update status yet"));
    assert!(
        !dir.store().join("update-status.json").exists(),
        "--check must not write a status the check never produced"
    );
}

#[test]
fn update_check_reports_a_cached_status() {
    let dir = Env::new();
    std::fs::create_dir_all(dir.store()).unwrap();
    seed_update_status(dir.store(), "9.9.9", "v9.9.9");

    kanban(&dir)
        .args(["update", "--check"])
        .env("PATH", "/nonexistent")
        .assert()
        .success()
        .stdout(predicate::str::contains("Update available"))
        .stdout(predicate::str::contains("9.9.9"));

    seed_update_status(dir.store(), "0.0.1", "v0.0.1");
    kanban(&dir)
        .args(["update", "--check"])
        .env("PATH", "/nonexistent")
        .assert()
        .success()
        .stdout(predicate::str::contains("is up to date"));
}

#[test]
fn integrate_reports_tasks_without_an_isolated_branch() {
    let dir = board();
    kanban(&dir)
        .args(["create", "Not isolated"])
        .assert()
        .success();

    kanban(&dir)
        .args(["integrate", "TASK-001"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no isolated branch"));

    kanban(&dir)
        .args(["integrate", "TASK-999"])
        .assert()
        .success()
        .stderr(predicate::str::contains("not found"));
}

#[test]
fn auto_mode_command_shows_and_changes_store_settings() {
    let dir = board();
    kanban(&dir)
        .arg("auto-mode")
        .assert()
        .success()
        .stdout(predicate::str::contains("Auto mode: off"));
    kanban(&dir)
        .args([
            "auto-mode",
            "on",
            "--questions",
            "arbiter",
            "--arbiter-backend",
            "claude",
            "--max-resolver-runs",
            "2",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Auto mode: on"))
        .stdout(predicate::str::contains("Questions: arbiter"))
        .stdout(predicate::str::contains("backend=claude"))
        .stdout(predicate::str::contains("per task: 2"));
    let global = std::fs::read_to_string(dir.store().join("config.yaml")).unwrap();
    assert!(global.contains("auto_mode:"), "{global}");
    kanban(&dir)
        .args(["auto-mode", "off"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Auto mode: off"))
        .stdout(predicate::str::contains("Questions: arbiter"));
}

/// The arbiter runs the configured backend with the task context; the
/// backend answers through `kanban answer`. A stub backend stands in for the
/// model: it answers the first question id it finds in its prompt.
#[cfg(unix)]
#[test]
fn arbiter_answers_open_questions_through_its_backend() {
    use std::os::unix::fs::PermissionsExt;
    let dir = board();
    let stub = dir.work().join("arbiter-stub.sh");
    std::fs::write(
        &stub,
        "#!/bin/sh\nfor last; do :; done\nid=$(printf '%s\\n' \"$last\" | sed -n 's/^- \\(MSG-[^:]*\\):.*/\\1/p' | head -n1)\n\"$KANBAN_CMD\" answer \"$KANBAN_TASK_ID\" \"$id\" \"take b\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    let config = dir.kanban().join("config.yaml");
    let mut yaml = std::fs::read_to_string(&config).unwrap();
    yaml.push_str(&format!(
        "agents:\n  stub:\n    command: {}\n",
        stub.display()
    ));
    std::fs::write(&config, yaml).unwrap();

    kanban(&dir).args(["create", "Ask me"]).assert().success();
    kanban(&dir)
        .args(["ask", "TASK-001", "a or b?", "--agent"])
        .assert()
        .success();
    kanban(&dir)
        .args([
            "auto-mode",
            "on",
            "--questions",
            "arbiter",
            "--arbiter-backend",
            "stub",
        ])
        .assert()
        .success();
    kanban(&dir)
        .args(["arbiter", "TASK-001"])
        .assert()
        .success();

    let thread = std::fs::read_to_string(dir.kanban().join("threads/TASK-001.yaml")).unwrap();
    assert!(thread.contains("answer: take b"), "{thread}");
    assert!(!dir.kanban().join("arbiter/TASK-001.run").exists());
    kanban(&dir)
        .args(["questions", "TASK-001"])
        .assert()
        .success()
        .stdout(predicate::str::contains("a or b?").not());
}

#[test]
fn named_permissions_create_edit_clear_and_validate() {
    let dir = board();
    kanban(&dir)
        .args(["create", "Restricted", "--permission", "edits"])
        .assert()
        .success();
    let ops = Operations::new(dir.data_root());
    assert_eq!(
        ops.get_task("TASK-001").unwrap().unwrap().permission(),
        Some("edits")
    );
    kanban(&dir)
        .args(["edit", "TASK-001", "--permission", "readonly"])
        .assert()
        .success();
    assert_eq!(
        ops.get_task("TASK-001").unwrap().unwrap().permission(),
        Some("readonly")
    );
    kanban(&dir)
        .args(["list", "--format", "json"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"permission\": \"readonly\""))
        .stdout(predicate::str::contains("\"readonly\": true"));
    kanban(&dir)
        .args(["edit", "TASK-001", "--permission", ""])
        .assert()
        .success();
    assert_eq!(
        ops.get_task("TASK-001").unwrap().unwrap().permission(),
        None
    );
    kanban(&dir)
        .args(["create", "Bad", "--permission", "missing"])
        .assert()
        .failure();
    kanban(&dir)
        .args(["create", "Conflict", "--readonly", "--permission", "full"])
        .assert()
        .failure();
}

/// A fake opencode backend for subagent CLI tests: a subagent finishes
/// itself through the real `sub done` callback after a second; TASK-001
/// (the parent) and `slow` runs just sleep.
fn fake_subagent_backend(env: &Env, auto_launch: bool) -> PathBuf {
    let slow = env.work().join("slow.flag");
    let script = env.work().join("fake-agent.sh");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\ncase \"$KANBAN_TASK_ID\" in TASK-001) exit 0;; esac\n\
[ -f {} ] && exec sleep 30\nsleep 1\n\
\"$KANBAN_CMD\" sub done \"$KANBAN_TASK_ID\" --session \"$KANBAN_SESSION\" --summary \"fake result\"\n",
            slow.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
    }
    write_board_config(
        env,
        &format!(
            "notifications:\n  enabled: false\n\
auto_launch:\n  enabled: {auto_launch}\n  use_tmux: true\n  terminal_fallback: true\n  default_agent: opencode\n  role: orchestrator\n\
agents:\n  opencode:\n    command: {}\n    extra_args: []\n",
            script.display()
        ),
    );
    slow
}

fn opencode_parent(env: &Env) -> kanban4ai::core::models::Task {
    use kanban4ai::core::storage::NewTask;
    let ops = Operations::new(env.data_root());
    let parent = ops
        .create_task(NewTask {
            title: "Parent".into(),
            agent_backend: Some("opencode".into()),
            ..Default::default()
        })
        .unwrap();
    // Taken without a launch: auto-launch is still off here.
    ops.take_task(&parent.id, "ses-parent", true).unwrap();
    parent
}

#[test]
fn warmed_catalog_is_used_by_spawn_processes() {
    if let Some(command) = std::env::var_os("KANBAN_TEST_CATALOG_COMMAND") {
        assert!(kanban4ai::agent::backend_catalog("opencode", command.to_str().unwrap()).is_some());
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let env = board();
    let parent = opencode_parent(&env);
    let script = env.work().join("catalog.sh");
    let calls = env.work().join("calls");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\necho called >> '{}'\necho provider/known\n",
            calls.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    fake_subagent_backend(&env, false);
    let config = format!(
        "notifications:\n  enabled: false\nauto_launch:\n  enabled: false\n  role: orchestrator\nagents:\n  opencode:\n    command: {}\n",
        script.display()
    );
    write_board_config(&env, &config);
    assert!(
        std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "warmed_catalog_is_used_by_spawn_processes"])
            .env("KANBAN_HOME", env.store())
            .env("KANBAN_TEST_CATALOG_COMMAND", &script)
            .status()
            .unwrap()
            .success()
    );
    for (args, warned) in [
        (
            vec!["sub", "spawn", "Known", "--model", "provider/known"],
            false,
        ),
        (
            vec!["sub", "spawn", "Unknown", "--model", "provider/missing"],
            true,
        ),
        (vec!["spawn", "Legacy", "--model", "provider/missing"], true),
    ] {
        let output = kanban(&env)
            .env("KANBAN_SESSION", "ses-parent")
            .env("KANBAN_TASK_ID", &parent.id)
            .args(args)
            .assert()
            .success()
            .get_output()
            .stderr
            .clone();
        assert_eq!(
            String::from_utf8_lossy(&output).contains("absent from the cached"),
            warned
        );
    }
    assert_eq!(std::fs::read_to_string(calls).unwrap().lines().count(), 1);
}

#[test]
fn fanout_cli_spawn_output_wait_and_role() {
    let env = board();
    let ops = Operations::new(env.data_root());
    let parent = opencode_parent(&env);
    let slow = fake_subagent_backend(&env, true);
    std::fs::write(&slow, "").unwrap();
    let output = kanban(&env)
        .env("KANBAN_SESSION", "ses-parent")
        .env("KANBAN_TASK_ID", &parent.id)
        .args(["spawn", "--parent", &parent.id, "Helper", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let child: serde_json::Value = serde_json::from_slice(&output).unwrap();
    let id = child["id"].as_str().unwrap();
    assert_eq!(child["parent_task"], parent.id);
    assert_eq!(child["kind"], "subagent");
    assert!(child.get("spawn_policy").is_none());
    assert!(child.get("spawn_helper_model").is_none());
    kanban(&env)
        .args(["output", id, "--json"])
        .assert()
        .success()
        .stdout(predicate::str::contains("digest"));
    kanban(&env)
        .env_remove("KANBAN_TASK_ID")
        .args(["wait", id, "--timeout", "0"])
        .assert()
        .code(2);
    kanban(&env)
        .env("KANBAN_SESSION", "ses-parent")
        .env("KANBAN_TASK_ID", &parent.id)
        .args(["wait", id])
        .assert()
        .code(3)
        .stdout(predicate::str::contains("Waiting declared"));
    // Only the parent controls its subagents.
    kanban(&env)
        .env("KANBAN_TASK_ID", "TASK-999")
        .args(["sub", "cancel", id])
        .assert()
        .failure()
        .stderr(predicate::str::contains("only its parent"));
    kanban(&env)
        .env("KANBAN_TASK_ID", &parent.id)
        .args(["sub", "cancel", id])
        .assert()
        .success();
    kanban(&env)
        .env_remove("KANBAN_TASK_ID")
        .args(["wait", id])
        .assert()
        .code(4)
        .stdout(predicate::str::contains("cancelled"));
    let mut cfg = ops.config.load_raw().unwrap();
    cfg.auto_launch.insert("role".into(), "executor".into());
    ops.config.save(&cfg).unwrap();
    kanban(&env)
        .env("KANBAN_SESSION", "ses-parent")
        .env("KANBAN_TASK_ID", &parent.id)
        .args(["spawn", "Denied"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("executor role is solo"));
    kanban(&env)
        .env("KANBAN_SESSION", "ses-parent")
        .env("KANBAN_TASK_ID", &parent.id)
        .args(["sub", "send", id, "Try again"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("executor role is solo"));
    kanban(&env)
        .args(["show", &parent.id])
        .assert()
        .success()
        .stdout(predicate::str::contains("Spawn policy").not())
        .stdout(predicate::str::contains("Spawn helper model").not());
}

#[test]
fn sub_done_from_a_fake_backend_wakes_the_parent_without_review() {
    use kanban4ai::core::models::{SubState, TaskStatus};
    let env = board();
    let ops = Operations::new(env.data_root());
    let parent = opencode_parent(&env);
    fake_subagent_backend(&env, true);
    let id = String::from_utf8(
        kanban(&env)
            .env("KANBAN_SESSION", "ses-parent")
            .env("KANBAN_TASK_ID", &parent.id)
            .args(["sub", "spawn", "Research", "--description", "Find it"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap()
    .trim()
    .to_string();
    kanban(&env)
        .env("KANBAN_SESSION", "ses-parent")
        .env("KANBAN_TASK_ID", &parent.id)
        .args(["sub", "wait"])
        .assert()
        .code(3)
        .stdout(predicate::str::contains("no deadline"));
    kanban(&env)
        .args([
            "agent-exit",
            &parent.id,
            "--session",
            "ses-parent",
            "--status",
            "0",
        ])
        .assert()
        .success();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let child = ops.get_task(&id).unwrap().unwrap();
        let woken = ops
            .get_task(&parent.id)
            .unwrap()
            .unwrap()
            .session
            .as_deref()
            != Some("ses-parent");
        if child.sub_state == Some(SubState::Done) && woken {
            assert_eq!(child.status, TaskStatus::Done);
            assert!(!child.review_unseen);
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "subagent {:?}, parent woken {woken}",
            child.sub_state
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    let thread = kanban4ai::core::thread::ThreadManager::new(env.data_root())
        .unwrap()
        .load(&parent.id)
        .unwrap();
    assert!(
        thread
            .messages
            .iter()
            .any(|m| m.body.contains(&format!("Subagents finished: {id} done")))
    );
    kanban(&env)
        .env("KANBAN_TASK_ID", &parent.id)
        .args(["sub", "output", &id])
        .assert()
        .success()
        .stdout(predicate::str::contains("fake result"));
    kanban(&env)
        .args(["list"])
        .assert()
        .success()
        .stdout(predicate::str::contains(&id).not());
    // `--all` nests subagents under their parent; `show` lists them.
    kanban(&env)
        .args(["list", "--all"])
        .assert()
        .success()
        .stdout(predicate::str::contains(format!("  └ {id}")));
    kanban(&env)
        .args(["show", &parent.id])
        .assert()
        .success()
        .stdout(predicate::str::contains("Subagents:"))
        .stdout(predicate::str::contains(format!("| {id} | done")));
    // Stop the parent's fake relaunch loop.
    fake_subagent_backend(&env, false);
}

#[test]
fn parent_done_cancellation_does_not_count_as_success() {
    let env = board();
    let ops = Operations::new(env.data_root());
    let parent = opencode_parent(&env);
    let slow = fake_subagent_backend(&env, true);
    std::fs::write(&slow, "").unwrap();
    kanban(&env)
        .env("KANBAN_SESSION", "ses-parent")
        .env("KANBAN_TASK_ID", &parent.id)
        .args(["sub", "spawn", "Slow"])
        .assert()
        .success();
    kanban(&env)
        .args(["context", &parent.id, "Parent result."])
        .assert()
        .success();
    kanban(&env)
        .env("KANBAN_SESSION", "ses-parent")
        .args(["done", &parent.id, "--agent"])
        .assert()
        .stderr(predicate::str::contains("live subagents"));
    kanban(&env)
        .env("KANBAN_SESSION", "ses-parent")
        .args(["done", &parent.id, "--agent", "--cancel-subagents"])
        .assert()
        .stderr(predicate::str::contains("requires a successful subagent"))
        .stdout(predicate::str::contains(format!(
            "Cancelled subagent {}-1",
            parent.id
        )));
    assert_eq!(
        ops.get_task(&parent.id).unwrap().unwrap().status,
        kanban4ai::core::models::TaskStatus::InProgress
    );
}

#[test]
fn edit_toggles_the_per_task_bot_opt_ins() {
    let dir = board();
    kanban(&dir)
        .args(["create", "Toggle me"])
        .assert()
        .success();
    kanban(&dir)
        .args(["edit", "TASK-001", "--promptmax", "on", "--designer", "on"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Updated task TASK-001"));
    let ops = Operations::new(dir.data_root());
    let task = ops.get_task("TASK-001").unwrap().unwrap();
    assert!(task.use_promptmax);
    assert!(task.use_designer);
    assert!(!task.use_reviewer);

    kanban(&dir)
        .args(["edit", "TASK-001", "--promptmax", "off", "--reviewer", "on"])
        .assert()
        .success();
    let task = ops.get_task("TASK-001").unwrap().unwrap();
    assert!(!task.use_promptmax);
    assert!(task.use_designer, "an untouched flag keeps its value");
    assert!(task.use_reviewer);

    kanban(&dir)
        .args(["edit", "TASK-001", "--promptmax", "maybe"])
        .assert()
        .failure();
    kanban(&dir).args(["edit", "TASK-001"]).assert().failure();
    kanban(&dir)
        .args(["edit", "TASK-404", "--promptmax", "on"])
        .assert()
        .failure();
}

#[test]
fn guides_work_outside_a_board_and_include_live_help() {
    let env = Env::new();
    for (topic, expected) in [
        ("agent", "Executor lifecycle"),
        ("subagent", "subagent"),
        ("orchestrator", "Orchestrator lifecycle"),
        ("planner", "depends_on"),
        ("controls", "TUI Keyboard Shortcuts"),
    ] {
        kanban(&env)
            .args(["guide", topic])
            .assert()
            .success()
            .stdout(predicate::str::contains(expected));
    }
    kanban(&env)
        .args(["guide", "subagent"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--summary"))
        .stdout(predicate::str::contains("--from-project"))
        .stdout(predicate::str::contains(
            "readonly children use the project checkout by default",
        ));
    kanban(&env)
        .args(["guide", "orchestrator"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--readonly --from-parent"));
    kanban(&env)
        .args(["guide", "agent"])
        .assert()
        .success()
        .stdout(predicate::str::contains("heartbeat periodically"))
        .stdout(predicate::str::contains("Update session heartbeat"))
        .stdout(predicate::str::contains("decision index"))
        .stdout(predicate::str::contains("decision show <D-ID>"));
    kanban(&env)
        .args(["guide", "subagent"])
        .assert()
        .success()
        .stdout(predicate::str::contains("decision index"))
        .stdout(predicate::str::contains("Do not use kanban ask"));
    kanban(&env)
        .args(["guide", "orchestrator"])
        .assert()
        .success()
        .stdout(predicate::str::contains("decision index"));
    kanban(&env)
        .args(["guide", "planner"])
        .assert()
        .success()
        .stdout(predicate::str::contains("decision index"));
    kanban(&env)
        .arg("guide")
        .assert()
        .success()
        .stdout(predicate::str::contains("Executor lifecycle"));
    kanban(&env).args(["guide", "unknown"]).assert().failure();
}
