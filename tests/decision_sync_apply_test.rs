//! Incoming decision ops project files, keep replicated timestamps, rebuild
//! INDEX and never re-capture their own writes (no echo). Collision
//! allocation, tags.yaml sync and bootstrap are later slices; display ids are
//! assumed noncolliding here.
use kanban4ai::core::decision::{DecisionStore, NewDecision};
use kanban4ai::core::sync::{Hlc, Journal, Operation};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;

fn op(node: &str, seq: u64, wall: u64, entity: &str, id: &str, set: Value) -> Operation {
    Operation {
        v: 1,
        op: format!("{node}:{seq}"),
        hlc: Hlc(wall, 0, node.into()),
        store: String::new(),
        project: "project-uid".into(),
        entity: entity.into(),
        id: id.into(),
        set: serde_json::from_value(set).unwrap(),
        prev: BTreeMap::new(),
        actor: "agent".into(),
        extra: BTreeMap::new(),
    }
}

fn project() -> Operation {
    op(
        "a",
        1,
        1,
        "project",
        "demo",
        json!({"id":"demo", "name":"Demo", "uid":"project-uid", "created_at":"2026-01-01T00:00:00"}),
    )
}

fn create() -> Operation {
    op(
        "a",
        2,
        2,
        "decision",
        "u-decision-1",
        json!({
            "id": "D-001",
            "title": "Use Rust",
            "summary": "Rust only",
            "reason": "Team choice",
            "status": "active",
            "tags": ["lang"],
            "created_at": "2026-01-02T03:04:05",
            "updated_at": "2026-01-02T03:04:05",
            "body": "All services are written in Rust."
        }),
    )
}

fn edit() -> Operation {
    op(
        "b",
        1,
        9,
        "decision",
        "u-decision-1",
        json!({
            "title": "Use Rust everywhere",
            "updated_at": "2026-01-05T09:00:00"
        }),
    )
}

fn tombstone() -> Operation {
    op(
        "a",
        3,
        3,
        "tombstone",
        "u-decision-1",
        json!({"entity": "decision", "id": "D-001"}),
    )
}

fn restore() -> Operation {
    op(
        "a",
        4,
        4,
        "restore",
        "u-decision-1",
        json!({"entity": "decision"}),
    )
}

fn tag_op(node: &str, seq: u64, wall: u64, set: Value) -> Operation {
    op(node, seq, wall, "decision_tag", "tags", set)
}

fn tag_tombstone() -> Operation {
    op(
        "a",
        7,
        7,
        "tombstone",
        "tags",
        json!({"entity": "decision_tag", "deleted": true}),
    )
}

fn tag_restore() -> Operation {
    op(
        "a",
        8,
        8,
        "restore",
        "tags",
        json!({"entity": "decision_tag"}),
    )
}

fn apply(journal: &Journal, ops: &[Operation]) {
    for original in ops {
        let mut incoming = original.clone();
        incoming.store = journal.node.store_id.clone();
        journal.apply_remote(&[incoming.clone()], 0).unwrap();
        // Redelivery, including an old sequence after a newer one, is harmless.
        journal.apply_remote(&[incoming], 0).unwrap();
    }
}

fn synced_journal() -> (tempfile::TempDir, Journal) {
    let dir = tempfile::tempdir().unwrap();
    kanban4ai::core::sync::enable_sync(dir.path()).unwrap();
    let journal = Journal::open(dir.path()).unwrap();
    (dir, journal)
}

fn decision_file(root: &std::path::Path) -> std::path::PathBuf {
    root.join(".kanban/decisions/D-001.md")
}

fn index_file(root: &std::path::Path) -> std::path::PathBuf {
    root.join(".kanban/decisions/INDEX.md")
}

fn tags_file(root: &std::path::Path) -> std::path::PathBuf {
    root.join(".kanban/decisions/tags.yaml")
}

fn local_ops(journal: &Journal) -> Vec<Operation> {
    journal
        .operations(None)
        .unwrap()
        .into_iter()
        .filter(|op| op.hlc.2 == journal.node.node_id)
        .collect()
}

#[test]
fn tag_purpose_create_edit_remove_project_and_rebuild_index() {
    let (dir, journal) = synced_journal();
    apply(&journal, &[project()]);
    let root = dir.path().join("projects/demo");

    // Create: the purpose lands and the navigator is regenerated locally.
    apply(
        &journal,
        &[tag_op("a", 5, 5, json!({"lang": "Language choices"}))],
    );
    assert_eq!(
        fs::read_to_string(tags_file(&root)).unwrap(),
        "lang: Language choices\n"
    );
    let index = fs::read_to_string(index_file(&root)).unwrap();
    assert!(index.contains("- lang — Language choices"), "{index}");

    // Another node adds a different tag; both survive, redelivery is inert.
    apply(
        &journal,
        &[tag_op("b", 1, 6, json!({"review": "Review gates"}))],
    );
    apply(
        &journal,
        &[tag_op("a", 5, 5, json!({"lang": "Language choices"}))],
    );
    let text = fs::read_to_string(tags_file(&root)).unwrap();
    assert!(text.contains("lang: Language choices"), "{text}");
    assert!(text.contains("review: Review gates"), "{text}");

    // Edit by HLC; the stale value loses on redelivery, review is untouched.
    apply(
        &journal,
        &[tag_op("a", 6, 10, json!({"lang": "Which languages"}))],
    );
    apply(
        &journal,
        &[tag_op("a", 5, 5, json!({"lang": "Language choices"}))],
    );
    let text = fs::read_to_string(tags_file(&root)).unwrap();
    assert!(text.contains("lang: Which languages"), "{text}");
    assert!(text.contains("review: Review gates"), "{text}");

    // Removal drops only that tag's entry.
    apply(&journal, &[tag_op("b", 2, 11, json!({"review": null}))]);
    assert_eq!(
        fs::read_to_string(tags_file(&root)).unwrap(),
        "lang: Which languages\n"
    );
    let index = fs::read_to_string(index_file(&root)).unwrap();
    assert!(index.contains("lang"), "{index}");
    assert!(!index.contains("review"), "{index}");

    // A whole-file tombstone removes tags.yaml; restore rebuilds it from the
    // replicated fields, and the navigator follows both times.
    apply(&journal, &[tag_tombstone()]);
    assert!(!tags_file(&root).exists());
    let index = fs::read_to_string(index_file(&root)).unwrap();
    assert!(!index.contains("lang"), "{index}");
    apply(&journal, &[tag_restore()]);
    assert_eq!(
        fs::read_to_string(tags_file(&root)).unwrap(),
        "lang: Which languages\n"
    );

    // Projection never echoes back as local operations.
    assert!(local_ops(&journal).is_empty(), "{:?}", local_ops(&journal));
}

#[test]
fn create_projects_file_body_index_and_redelivery_does_not_echo() {
    let (dir, journal) = synced_journal();
    apply(&journal, &[project(), create()]);

    let root = dir.path().join("projects/demo");
    let text = fs::read_to_string(decision_file(&root)).unwrap();
    let parsed = kanban4ai::core::decision::parse(&text).unwrap();
    assert_eq!(parsed.id, "D-001");
    assert_eq!(parsed.title, "Use Rust");
    assert_eq!(parsed.summary, "Rust only");
    assert_eq!(parsed.reason, "Team choice");
    assert_eq!(parsed.status.as_str(), "active");
    assert_eq!(parsed.tags, vec!["lang".to_owned()]);
    assert_eq!(parsed.body, "All services are written in Rust.");
    // Replicated timestamps land verbatim: apply must not stamp updated_at.
    let expected =
        chrono::NaiveDateTime::parse_from_str("2026-01-02T03:04:05", "%Y-%m-%dT%H:%M:%S").unwrap();
    assert_eq!(parsed.created_at, expected);
    assert_eq!(parsed.updated_at, expected);

    let index = fs::read_to_string(index_file(&root)).unwrap();
    assert!(index.contains("- lang"), "index lists the tag: {index}");

    // The projected uid is bound, so local captures reuse it.
    let state = journal.state().unwrap();
    let bound = state
        .decision_uids
        .iter()
        .find(|(_, uid)| uid.as_str() == "u-decision-1")
        .expect("uid bound to a display id");
    let (bound_project, _, display) =
        serde_json::from_str::<(String, String, String)>(bound.0).unwrap();
    assert_eq!(
        (bound_project.as_str(), display.as_str()),
        ("project-uid", "D-001")
    );

    // Re-apply triggers a drift-scan reconcile: the projected file must not
    // come back as a local operation (no echo), and the redelivered create is
    // deduplicated by sequence.
    apply(&journal, &[project(), create()]);
    assert!(
        local_ops(&journal).is_empty(),
        "projection echoed as local ops: {:?}",
        local_ops(&journal)
    );
    assert_eq!(fs::read_to_string(decision_file(&root)).unwrap(), text);
}

#[test]
fn delta_outrunning_create_skips_then_converges() {
    let (dir, journal) = synced_journal();
    // The edit arrives from another node before the project and the create.
    apply(&journal, &[edit()]);
    assert!(
        !dir.path()
            .join("projects")
            .join("project-uid")
            .join(".kanban/decisions/D-001.md")
            .exists(),
        "a delta must not publish an incomplete decision"
    );
    apply(&journal, &[project(), create()]);

    let root = dir.path().join("projects/demo");
    let parsed =
        kanban4ai::core::decision::parse(&fs::read_to_string(decision_file(&root)).unwrap())
            .unwrap();
    // Field-level LWW: the edit wins title and updated_at, the create carries
    // everything else, including body.
    assert_eq!(parsed.title, "Use Rust everywhere");
    let expected =
        chrono::NaiveDateTime::parse_from_str("2026-01-05T09:00:00", "%Y-%m-%dT%H:%M:%S").unwrap();
    assert_eq!(parsed.updated_at, expected);
    let created =
        chrono::NaiveDateTime::parse_from_str("2026-01-02T03:04:05", "%Y-%m-%dT%H:%M:%S").unwrap();
    assert_eq!(parsed.created_at, created);
    assert_eq!(parsed.body, "All services are written in Rust.");
    assert!(
        !dir.path()
            .join("projects")
            .join("project-uid")
            .join(".kanban/decisions/D-001.md")
            .exists()
    );
}

#[test]
fn tombstone_removes_restore_returns_and_number_stays_claimed() {
    let (dir, journal) = synced_journal();
    let root = dir.path().join("projects/demo");
    apply(&journal, &[project(), create()]);
    let before = fs::read_to_string(decision_file(&root)).unwrap();

    apply(&journal, &[tombstone()]);
    assert!(!decision_file(&root).exists());
    let index = fs::read_to_string(index_file(&root)).unwrap();
    assert!(
        !index.contains("lang"),
        "index rebuilt without the tag: {index}"
    );

    let decisions = DecisionStore::new(&root);
    assert_eq!(decisions.allocate_id().unwrap(), "D-002");

    apply(&journal, &[restore()]);
    assert_eq!(fs::read_to_string(decision_file(&root)).unwrap(), before);

    // Whole-batch redelivery after tombstone and restore changes nothing.
    apply(&journal, &[project(), create(), tombstone(), restore()]);
    assert_eq!(fs::read_to_string(decision_file(&root)).unwrap(), before);
    assert!(local_ops(&journal).is_empty());
}

#[test]
fn local_edit_of_remote_decision_journals_under_remote_uid() {
    let (dir, journal) = synced_journal();
    apply(&journal, &[project(), create()]);

    let root = dir.path().join("projects/demo");
    let decisions = DecisionStore::new(&root);
    let mut rule = decisions.get("D-001").unwrap().unwrap();
    rule.title = "Local edit".into();
    let saved = decisions.save(&rule).unwrap();
    assert!(saved.updated_at > saved.created_at);

    let echo = journal
        .operations(None)
        .unwrap()
        .into_iter()
        .filter(|op| op.entity == "decision")
        .next_back()
        .expect("local edit captured");
    assert_eq!(echo.id, "u-decision-1", "same uid as the remote decision");
    assert_eq!(echo.hlc.2, journal.node.node_id);
    assert_eq!(
        echo.set.get("title").and_then(Value::as_str),
        Some("Local edit")
    );

    let parsed =
        kanban4ai::core::decision::parse(&fs::read_to_string(decision_file(&root)).unwrap())
            .unwrap();
    assert_eq!(parsed.title, "Local edit");
    let created =
        chrono::NaiveDateTime::parse_from_str("2026-01-02T03:04:05", "%Y-%m-%dT%H:%M:%S").unwrap();
    assert_eq!(parsed.created_at, created, "created_at preserved");
}

#[test]
fn local_create_after_remote_create_claims_the_next_number() {
    let (dir, journal) = synced_journal();
    apply(&journal, &[project(), create()]);

    let root = dir.path().join("projects/demo");
    let decisions = DecisionStore::new(&root);
    let local = decisions
        .create(NewDecision::titled("Second rule"))
        .unwrap();
    assert_eq!(local.id, "D-002", "remote D-001 is historical");
    assert!(root.join(".kanban/decisions/D-002.md").is_file());
    let state = journal.state().unwrap();
    let bound: Vec<_> = state
        .decision_uids
        .values()
        .filter(|uid| uid.as_str() != "u-decision-1")
        .collect();
    assert_eq!(bound.len(), 1, "one fresh uid for the local decision");
}

#[test]
fn interrupted_navigator_rebuild_stays_replayable_and_recovery_refreshes() {
    let (dir, journal) = synced_journal();
    apply(&journal, &[project(), create()]);
    let root = dir.path().join("projects/demo");
    assert!(index_file(&root).is_file());

    // Sabotage the derived navigator so the rebuild fails after `finish`
    // already committed the decision files: a directory at the INDEX.md path
    // defeats the raw write while D-001.md and tags.yaml land fine.
    fs::remove_file(index_file(&root)).unwrap();
    fs::create_dir(index_file(&root)).unwrap();

    let mut incoming = tag_op("b", 1, 20, json!({"review": "Review gates"}));
    incoming.store = journal.node.store_id.clone();
    assert!(
        journal.apply_remote(&[incoming.clone()], 0).is_err(),
        "a failed navigator rebuild must surface as an error"
    );
    let pending = dir.path().join("sync/remote-pending.json");
    assert!(pending.exists(), "rebuild errors retain replayability");
    // The decision data itself landed; only the derived navigator is stale.
    let tags = fs::read_to_string(tags_file(&root)).unwrap();
    assert!(tags.contains("review: Review gates"), "{tags}");

    // Repair the sabotage; the next apply replays the retained batch,
    // refreshes the navigator, and only then drops the intent.
    fs::remove_dir(index_file(&root)).unwrap();
    apply(&journal, &[incoming]);
    assert!(!pending.exists(), "successful recovery drops the intent");
    let index = fs::read_to_string(index_file(&root)).unwrap();
    assert!(index.contains("lang"), "{index}");
    assert!(index.contains("review"), "{index}");
    assert!(local_ops(&journal).is_empty());
}

#[test]
fn malformed_local_decision_file_does_not_stall_apply() {
    let (dir, journal) = synced_journal();
    apply(&journal, &[project(), create()]);
    let root = dir.path().join("projects/demo");
    let decisions = root.join(".kanban/decisions");

    // A hand-broken rule file on this node.
    let broken = decisions.join("D-002.md");
    fs::write(&broken, "---\ntitle: no id here\n---\n").unwrap();

    let mut incoming = tag_op("b", 1, 20, json!({"review": "Review gates"}));
    incoming.store = journal.node.store_id.clone();
    journal.apply_remote(&[incoming.clone()], 0).unwrap();
    let pending = dir.path().join("sync/remote-pending.json");
    assert!(
        !pending.exists(),
        "the navigator rebuild tolerates the bad file and the batch completes"
    );
    let index = fs::read_to_string(index_file(&root)).unwrap();
    assert!(index.contains("review"), "{index}");
    assert!(index.contains("Unreadable"), "{index}");
    assert!(index.contains("D-002.md"), "{index}");
    assert_eq!(
        fs::read_to_string(&broken).unwrap(),
        "---\ntitle: no id here\n---\n",
        "apply never rewrites the broken file"
    );
    assert!(
        local_ops(&journal).is_empty(),
        "the bad file is not captured as a local op"
    );

    // Rules and numbering keep working around it.
    let decisions = DecisionStore::new(&root);
    assert_eq!(decisions.list(&Default::default()).unwrap().len(), 1);
    assert_eq!(
        decisions.create(NewDecision::titled("Third")).unwrap().id,
        "D-003"
    );
}
