//! User-facing output of `kanban decision index|list|show`.

mod common;

use std::path::{Path, PathBuf};
use std::thread;

use assert_cmd::Command;
use kanban4ai::core::decision::{Decision, DecisionStatus, DecisionStore, NewDecision, render};
use kanban4ai::core::project::ProjectStore;
use kanban4ai::core::timefmt;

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
        ProjectStore::at(self.store())
            .resolve_from_cwd(self.work())
            .expect("resolve store")
            .expect("cwd is a registered project")
            .data_root
    }
}

fn kanban(env: &Env) -> Command {
    let mut cmd = Command::cargo_bin("kanban4ai").expect("binary builds");
    cmd.current_dir(env.work());
    cmd.env("KANBAN_HOME", env.store());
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

fn add(root: &Path, title: &str, status: DecisionStatus, tags: &[&str]) -> Decision {
    DecisionStore::new(root)
        .create(NewDecision {
            title: title.into(),
            summary: format!("{title} summary"),
            body: format!("{title} body"),
            reason: format!("because {title}"),
            status,
            tags: tags.iter().map(|tag| (*tag).to_string()).collect(),
        })
        .unwrap()
}

fn rewind(root: &Path, decision: &Decision, days: i64) {
    let mut decision = decision.clone();
    decision.updated_at = timefmt::now() - chrono::Duration::days(days);
    let path = root
        .join(".kanban/decisions")
        .join(format!("{}.md", decision.id));
    std::fs::write(&path, render(&decision).unwrap()).unwrap();
}

fn set_store_days(env: &Env, days: u32) {
    let store = ProjectStore::at(env.store());
    let mut config = store.load_global_config().unwrap();
    config.decision_stale_days = Some(days);
    store.save_global_config(&config).unwrap();
}

fn set_project_days(env: &Env, days: u32) {
    let path = env.data_root().join(".kanban/config.yaml");
    let config = std::fs::read_to_string(&path).unwrap();
    let mut lines: Vec<String> = config
        .lines()
        .filter(|line| !line.starts_with("decision_stale_days:"))
        .map(str::to_string)
        .collect();
    lines.push(format!("decision_stale_days: {days}"));
    std::fs::write(path, lines.join("\n") + "\n").unwrap();
}

fn stdout(cmd: &mut Command) -> String {
    let output = cmd.assert().success().get_output().stdout.clone();
    String::from_utf8(output).unwrap()
}

fn row<'a>(text: &'a str, id: &str) -> &'a str {
    text.lines()
        .find(|line| line.split_whitespace().next() == Some(id))
        .unwrap_or_else(|| panic!("{id} missing in {text}"))
}

fn json_rows(cmd: &mut Command) -> Vec<serde_json::Value> {
    let text = stdout(cmd);
    serde_json::from_str(&text).unwrap_or_else(|err| panic!("{err}: {text}"))
}

#[test]
fn help_names_read_and_write_commands() {
    let env = Env::new();
    let help = stdout(kanban(&env).args(["decision", "--help"]));
    for name in ["index", "list", "show", "create", "edit", "delete", "tag"] {
        assert!(help.contains(name), "{help}");
    }
    let list = stdout(kanban(&env).args(["decision", "list", "--help"]));
    assert!(list.contains("--all"));
    assert!(list.contains("--tag"));
    assert!(list.contains("--json"));
    let create = stdout(kanban(&env).args(["decision", "create", "--help"]));
    for flag in [
        "--summary",
        "--body",
        "--reason",
        "--status",
        "--tag",
        "--json",
    ] {
        assert!(create.contains(flag), "{create}");
    }
    let edit = stdout(kanban(&env).args(["decision", "edit", "--help"]));
    for flag in [
        "--title",
        "--summary",
        "--body",
        "--reason",
        "--status",
        "--tag",
        "--add-tag",
        "--remove-tag",
    ] {
        assert!(edit.contains(flag), "{edit}");
    }
}

#[test]
fn index_is_readable_without_creating_files() {
    let env = board();
    let text = stdout(kanban(&env).args(["decision", "index"]));
    assert!(text.contains("Follow active decisions only."));
    assert!(text.contains("No decision tags yet."));
    assert!(!env.data_root().join(".kanban/decisions").exists());

    let listed = stdout(kanban(&env).args(["decision", "list"]));
    assert_eq!(listed, "No decisions found.\n");
    let json = json_rows(kanban(&env).args(["decision", "list", "--json"]));
    assert!(json.is_empty());
    assert!(!env.data_root().join(".kanban/decisions").exists());
}

#[test]
fn outside_a_board_is_refused() {
    let env = Env::new();
    kanban(&env)
        .args(["decision", "index"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("not inside a kanban project"));
}

#[test]
fn list_is_active_by_default_and_tags_are_a_union() {
    let env = board();
    let root = env.data_root();
    let alpha = add(&root, "Alpha rule", DecisionStatus::Active, &["alpha"]);
    let beta = add(&root, "Beta rule", DecisionStatus::Active, &["beta"]);
    let both = add(
        &root,
        "Both rule",
        DecisionStatus::Active,
        &["alpha", "beta"],
    );
    let gamma = add(&root, "Gamma rule", DecisionStatus::Active, &["gamma"]);
    let draft = add(&root, "Draft rule", DecisionStatus::Draft, &["alpha"]);
    let bare = add(&root, "Bare rule", DecisionStatus::Active, &[]);

    let index = stdout(kanban(&env).args(["decision", "index"]));
    assert!(index.contains("- alpha —"));
    assert!(index.contains("- beta —"));
    assert!(index.contains(&bare.id));

    let active = stdout(kanban(&env).args(["decision", "list"]));
    assert!(active.contains(&alpha.id));
    assert!(active.contains(&beta.id));
    assert!(active.contains(&both.id));
    assert!(active.contains(&gamma.id));
    assert!(active.contains(&bare.id));
    assert!(!active.contains(&draft.id));
    assert!(active.contains("[alpha, beta]"));
    assert!(row(&active, &bare.id).contains("  -"));
    assert!(!row(&active, &alpha.id).contains("stale"));

    let union = stdout(kanban(&env).args(["decision", "list", "--tag", "alpha", "--tag", "beta"]));
    assert!(union.contains(&alpha.id));
    assert!(union.contains(&beta.id));
    assert!(union.contains(&both.id));
    assert!(!union.contains(&gamma.id));
    assert!(!union.contains(&draft.id));
    assert_eq!(
        union.lines().filter(|line| line.contains("rule")).count(),
        3
    );

    let all = stdout(kanban(&env).args(["decision", "list", "--all", "--tag", "alpha"]));
    assert!(all.contains(&alpha.id));
    assert!(all.contains(&both.id));
    assert!(all.contains(&draft.id));
    assert!(row(&all, &draft.id).contains("draft"));
    assert!(!all.contains(&beta.id));
}

#[test]
fn stale_mark_follows_store_threshold_not_project_config() {
    let env = board();
    let root = env.data_root();
    let aged = add(&root, "Aged rule", DecisionStatus::Active, &["alpha"]);
    let almost = add(&root, "Almost rule", DecisionStatus::Active, &["alpha"]);
    let fresh = add(&root, "Fresh rule", DecisionStatus::Active, &["alpha"]);
    let future = add(&root, "Future rule", DecisionStatus::Active, &["alpha"]);
    let old_draft = add(&root, "Old draft", DecisionStatus::Draft, &["alpha"]);
    let old_super = add(
        &root,
        "Old superseded",
        DecisionStatus::Superseded,
        &["alpha"],
    );
    rewind(&root, &aged, 60);
    rewind(&root, &almost, 59);
    rewind(&root, &future, -1);
    rewind(&root, &old_draft, 400);
    rewind(&root, &old_super, 400);
    // Project file must not win, in either direction.
    set_project_days(&env, 0);

    let text = stdout(kanban(&env).args(["decision", "list", "--all"]));
    assert!(row(&text, &aged.id).ends_with(" stale"), "{text}");
    assert!(!row(&text, &almost.id).contains("stale"), "{text}");
    assert!(!row(&text, &fresh.id).contains("stale"), "{text}");
    assert!(!row(&text, &future.id).contains("stale"), "{text}");
    assert!(!row(&text, &old_draft.id).contains("stale"), "{text}");
    assert!(!row(&text, &old_super.id).contains("stale"), "{text}");

    let rows = json_rows(kanban(&env).args(["decision", "list", "--all", "--json"]));
    let by_id = |id: &str| {
        rows.iter()
            .find(|row| row["id"] == id)
            .unwrap_or_else(|| panic!("{id} missing in {rows:?}"))
            .clone()
    };
    assert_eq!(by_id(&aged.id)["stale"], true);
    assert_eq!(by_id(&aged.id)["status"], "active");
    assert_eq!(by_id(&almost.id)["stale"], false);
    assert_eq!(by_id(&fresh.id)["stale"], false);
    assert_eq!(by_id(&future.id)["stale"], false);
    assert_eq!(by_id(&old_draft.id)["stale"], false);
    assert_eq!(by_id(&old_super.id)["stale"], false);
    assert!(by_id(&aged.id).get("stale").is_some());

    set_project_days(&env, 1);
    set_store_days(&env, 0);
    let off = json_rows(kanban(&env).args(["decision", "list", "--all", "--json"]));
    assert!(off.iter().all(|row| row["stale"] == false), "{off:?}");
    let off_text = stdout(kanban(&env).args(["decision", "list", "--all"]));
    assert!(!off_text.contains("stale"), "{off_text}");
}

#[test]
fn show_prints_the_rule_and_the_same_stale_mark() {
    let env = board();
    let root = env.data_root();
    let aged = add(
        &root,
        "Aged rule",
        DecisionStatus::Active,
        &["alpha", "beta"],
    );
    let fresh = add(&root, "Fresh rule", DecisionStatus::Active, &["alpha"]);
    let old_draft = add(&root, "Old draft", DecisionStatus::Draft, &[]);
    rewind(&root, &aged, 60);
    rewind(&root, &old_draft, 400);

    let text = stdout(kanban(&env).args(["decision", "show", &aged.id]));
    assert!(text.contains(&format!("ID: {}\n", aged.id)));
    assert!(text.contains("Title: Aged rule\n"));
    assert!(text.contains("Status: active\n"));
    assert!(text.contains("Tags: alpha, beta\n"));
    assert!(text.contains("Summary: Aged rule summary\n"));
    assert!(text.contains("Reason: because Aged rule\n"));
    assert!(text.lines().any(|line| line == "stale"), "{text}");
    assert!(text.contains("\nAged rule body\n"));

    let fresh_text = stdout(kanban(&env).args(["decision", "show", &fresh.id]));
    assert!(
        !fresh_text.lines().any(|line| line == "stale"),
        "{fresh_text}"
    );
    assert!(fresh_text.contains("Fresh rule body"));

    let draft_text = stdout(kanban(&env).args(["decision", "show", &old_draft.id]));
    assert!(draft_text.contains("Status: draft\n"));
    assert!(draft_text.contains("Tags: -\n"));
    assert!(!draft_text.lines().any(|line| line == "stale"));

    let json = stdout(kanban(&env).args(["decision", "show", &aged.id, "--json"]));
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(value["id"], aged.id);
    assert_eq!(value["stale"], true);
    assert_eq!(value["body"], "Aged rule body");
    assert_eq!(value["tags"], serde_json::json!(["alpha", "beta"]));

    let fresh_json = stdout(kanban(&env).args(["decision", "show", &fresh.id, "--json"]));
    let fresh_value: serde_json::Value = serde_json::from_str(&fresh_json).unwrap();
    assert_eq!(fresh_value["stale"], false);

    kanban(&env)
        .args(["decision", "show", "D-999"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("decision not found: D-999"));
    kanban(&env)
        .args(["decision", "show", "nope"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("invalid decision id"));
}

#[test]
fn create_edit_delete_round_trip_preserves_untouched_fields() {
    let env = board();

    let created = stdout(kanban(&env).args([
        "decision",
        "create",
        "API rule",
        "--summary",
        "Rate limits for the public API",
        "--body",
        "Long description of the rule.\n\nSecond paragraph.",
        "--reason",
        "Because callers dropped requests",
        "--status",
        "draft",
        "--tag",
        "api",
        "--tag",
        "limits",
    ]));
    assert!(created.contains("Created D-001"), "{created}");

    let shown = stdout(kanban(&env).args(["decision", "show", "D-001", "--json"]));
    let value: serde_json::Value = serde_json::from_str(&shown).unwrap();
    assert_eq!(value["id"], "D-001");
    assert_eq!(value["title"], "API rule");
    assert_eq!(value["summary"], "Rate limits for the public API");
    assert_eq!(
        value["body"],
        "Long description of the rule.\n\nSecond paragraph."
    );
    assert_eq!(value["reason"], "Because callers dropped requests");
    assert_eq!(value["status"], "draft");
    assert_eq!(value["tags"], serde_json::json!(["api", "limits"]));
    assert_eq!(value["stale"], false);
    let created_at = value["created_at"].as_str().unwrap().to_string();
    let updated_at = value["updated_at"].as_str().unwrap().to_string();

    // Partial edit: title only. Everything else, including created_at, survives.
    let edited = stdout(kanban(&env).args([
        "decision",
        "edit",
        "D-001",
        "--title",
        "Renamed rule",
        "--json",
    ]));
    let value: serde_json::Value = serde_json::from_str(&edited).unwrap();
    assert_eq!(value["title"], "Renamed rule");
    assert_eq!(value["summary"], "Rate limits for the public API");
    assert_eq!(
        value["body"],
        "Long description of the rule.\n\nSecond paragraph."
    );
    assert_eq!(value["reason"], "Because callers dropped requests");
    assert_eq!(value["status"], "draft");
    assert_eq!(value["tags"], serde_json::json!(["api", "limits"]));
    assert_eq!(
        value["created_at"], created_at,
        "created_at must survive an edit"
    );
    assert!(
        value["updated_at"].as_str().unwrap() >= updated_at.as_str(),
        "updated_at must be restamped"
    );

    // Status and tag edits compose.
    let promoted = stdout(kanban(&env).args(["decision", "edit", "D-001", "--status", "active"]));
    assert_eq!(promoted, "Updated D-001\n");
    let tags_edited = stdout(kanban(&env).args([
        "decision",
        "edit",
        "D-001",
        "--add-tag",
        "web",
        "--remove-tag",
        "limits",
        "--json",
    ]));
    let value: serde_json::Value = serde_json::from_str(&tags_edited).unwrap();
    assert_eq!(value["status"], "active");
    assert_eq!(value["tags"], serde_json::json!(["api", "web"]));

    // --tag replaces the whole list.
    let replaced = stdout(kanban(&env).args([
        "decision", "edit", "D-001", "--tag", "web", "--tag", "api", "--json",
    ]));
    let value: serde_json::Value = serde_json::from_str(&replaced).unwrap();
    assert_eq!(value["tags"], serde_json::json!(["web", "api"]));

    // The id counter is its own sequence.
    let second = stdout(kanban(&env).args(["decision", "create", "Second rule"]));
    assert!(second.contains("Created D-002"), "{second}");

    // A no-field edit is refused: it would stamp updated_at for nothing.
    kanban(&env)
        .args(["decision", "edit", "D-001"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("nothing to edit"));
    kanban(&env)
        .args(["decision", "edit", "D-999", "--title", "x"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("decision not found: D-999"));
    kanban(&env)
        .args(["decision", "edit", "D-001", "--status", "archived"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("invalid decision status"));

    let deleted = stdout(kanban(&env).args(["decision", "delete", "D-001"]));
    assert_eq!(deleted, "Deleted D-001\n");
    kanban(&env)
        .args(["decision", "show", "D-001"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("decision not found: D-001"));
    kanban(&env)
        .args(["decision", "delete", "D-001"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("decision not found: D-001"));
    let listed = stdout(kanban(&env).args(["decision", "list", "--all"]));
    assert!(listed.contains("Second rule"));
    assert!(!listed.contains("Renamed rule"));
}

#[test]
fn tag_purpose_sets_reads_and_removes() {
    let env = board();

    let set =
        stdout(kanban(&env).args(["decision", "tag", "api", "rules about", "the public API"]));
    assert_eq!(set, "Tag purpose set: api\n");
    let index = stdout(kanban(&env).args(["decision", "index"]));
    assert!(
        index.contains("- api — rules about the public API"),
        "{index}"
    );

    // Omitting the purpose stores an empty one.
    stdout(kanban(&env).args(["decision", "tag", "api"]));
    let index = stdout(kanban(&env).args(["decision", "index"]));
    assert!(index.contains("- api —"), "{index}");

    // Purpose writes never create or stamp a decision file.
    assert!(!env.data_root().join(".kanban/decisions/D-001.md").exists());

    kanban(&env)
        .args(["decision", "tag", "--remove", "missing"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("decision tag not found: missing"));
    let removed = stdout(kanban(&env).args(["decision", "tag", "--remove", "api"]));
    assert_eq!(removed, "Tag purpose removed: api\n");
    let index = stdout(kanban(&env).args(["decision", "index"]));
    assert!(index.contains("No decision tags yet."), "{index}");
}

#[test]
fn concurrent_disjoint_cli_edits_both_land() {
    let env = board();
    let root = env.data_root();
    add(&root, "Original", DecisionStatus::Active, &[]);

    // Two processes at once, each touching a different field of D-001. Each
    // edit reads and writes under the board lock, so both must survive in
    // either finish order.
    let mut title_cmd = kanban(&env);
    title_cmd.args(["decision", "edit", "D-001", "--title", "Retitled by A"]);
    let mut summary_cmd = kanban(&env);
    summary_cmd.args(["decision", "edit", "D-001", "--summary", "Summarized by B"]);
    let a = thread::spawn(move || title_cmd.assert().success());
    let b = thread::spawn(move || summary_cmd.assert().success());
    a.join().unwrap();
    b.join().unwrap();

    let decision = DecisionStore::new(&root).get("D-001").unwrap().unwrap();
    assert_eq!(decision.title, "Retitled by A");
    assert_eq!(decision.summary, "Summarized by B");
    assert_eq!(decision.body, "Original body");
}

#[test]
fn list_text_rows_carry_the_summary() {
    let env = board();
    let root = env.data_root();
    let bare = add(&root, "Bare rule", DecisionStatus::Active, &[]);
    let tagged = add(&root, "Tagged rule", DecisionStatus::Active, &["alpha"]);
    std::fs::write(
        root.join(".kanban/decisions")
            .join(format!("{}.md", bare.id)),
        render(&Decision {
            summary: "  Spaced   out\nsummary  ".into(),
            ..bare.clone()
        })
        .unwrap(),
    )
    .unwrap();

    // Agents pick rules by tag from this text; the summary rides on the row.
    let text = stdout(kanban(&env).args(["decision", "list", "--all"]));
    assert!(
        text.contains(&format!("{} — Spaced out summary  -", bare.title)),
        "{text}"
    );
    assert!(
        text.contains(&format!("{} — Tagged rule summary  [alpha]", tagged.title)),
        "{text}"
    );
    assert!(
        row(&text, &bare.id).contains(&format!("active       {}", bare.title)),
        "status column stays: {text}"
    );
    let header = text.lines().next().unwrap();
    assert!(header.contains("Title — summary"), "{header}");

    let filtered = stdout(kanban(&env).args(["decision", "list", "--tag", "alpha"]));
    assert!(filtered.contains("Tagged rule summary"));
    assert!(!filtered.contains("Bare rule"));
}
