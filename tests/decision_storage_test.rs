//! Decision files, tag purposes, and the derived navigator.

mod common;

use std::fs;
use std::thread;
use std::time::Duration;

use common::temp_board;
use kanban4ai::core::decision::{
    Decision, DecisionFilter, DecisionStatus, DecisionStore, NewDecision, format_id, is_id, number,
    parse, rebuild_index,
};
use kanban4ai::core::storage::{NewTask, Storage};

fn store_at(path: &std::path::Path) -> DecisionStore {
    DecisionStore::new(path)
}

fn sample(title: &str) -> NewDecision {
    NewDecision {
        title: title.into(),
        summary: format!("{title} summary"),
        body: format!("{title} long description"),
        reason: format!("because {title}"),
        status: DecisionStatus::Active,
        tags: vec!["zeta".into(), "alpha".into(), "zeta".into(), "  ".into()],
    }
}

#[test]
fn empty_board_is_readable_without_creating_files() {
    let dir = tempfile::tempdir().unwrap();
    let store = store_at(dir.path());

    assert!(store.list(&DecisionFilter::all()).unwrap().is_empty());
    assert!(store.get("D-001").unwrap().is_none());
    assert!(store.tags().unwrap().is_empty());
    let text = store.index_text().unwrap();
    assert!(text.contains("No decision tags yet."));
    assert!(text.contains("Follow active decisions only."));
    rebuild_index(dir.path()).unwrap();

    assert!(!dir.path().join(".kanban").exists());
    assert!(!dir.path().join(".kanban/decisions").exists());
}

#[test]
fn create_assigns_sequential_ids_and_writes_quoted_frontmatter() {
    let dir = tempfile::tempdir().unwrap();
    let store = store_at(dir.path());
    let first = store.create(sample("First")).unwrap();
    let second = store.create(sample("Second")).unwrap();

    assert_eq!(first.id, "D-001");
    assert_eq!(second.id, "D-002");
    assert_eq!(first.created_at, first.updated_at);
    assert_eq!(first.tags, vec!["zeta".to_string(), "alpha".to_string()]);
    assert_eq!(first.status, DecisionStatus::Active);
    assert!(first.status.is_binding());
    assert!(!DecisionStatus::Draft.is_binding());

    let path = dir.path().join(".kanban/decisions/D-001.md");
    let raw = fs::read_to_string(&path).unwrap();
    let keys = [
        "id",
        "title",
        "summary",
        "reason",
        "status",
        "tags",
        "created_at",
        "updated_at",
    ];
    let mut previous = 0;
    for key in keys {
        let at = raw
            .lines()
            .position(|line| line.starts_with(&format!("{key}:")))
            .unwrap_or_else(|| panic!("missing {key}"));
        assert!(at > previous, "{key} out of order");
        previous = at;
    }
    assert!(raw.contains("\ncreated_at: '"));
    assert!(raw.contains("\nupdated_at: '"));
    assert!(!raw.contains("\ncreated_at: 20"));
    let closer = raw.find("\n---\n").unwrap();
    assert!(!raw[..closer].contains("\nbody:"));
    assert!(raw[closer..].contains("First long description"));
    assert!(!dir.path().join(".kanban/decisions/tags.yaml").exists());
    assert!(dir.path().join(".kanban/decisions/INDEX.md").is_file());
}

#[test]
fn save_bumps_updated_at_and_read_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let store = store_at(dir.path());
    let created = store.create(NewDecision::titled("Keep")).unwrap();
    let path = dir.path().join(".kanban/decisions/D-001.md");
    let before = fs::read_to_string(&path).unwrap();
    let index_before = fs::read_to_string(dir.path().join(".kanban/decisions/INDEX.md")).unwrap();

    assert_eq!(store.get("D-001").unwrap().unwrap().title, "Keep");
    store.list(&DecisionFilter::all()).unwrap();
    let _ = store.index_text().unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), before);
    assert_eq!(
        fs::read_to_string(dir.path().join(".kanban/decisions/INDEX.md")).unwrap(),
        index_before
    );

    thread::sleep(Duration::from_millis(5));
    let mut edited = created.clone();
    edited.title = "Changed".into();
    edited.summary = " shorter ".into();
    edited.reason = " still needed ".into();
    edited.body = " longer text ".into();
    edited.status = DecisionStatus::Draft;
    edited.tags = vec!["alpha".into()];
    edited.created_at = created.created_at - chrono::Duration::days(3);
    let saved = store.save(&edited).unwrap();

    assert_eq!(saved.title, "Changed");
    assert_eq!(saved.summary, "shorter");
    assert_eq!(saved.body, "longer text");
    assert_eq!(saved.created_at, created.created_at);
    assert!(saved.updated_at > created.updated_at);
    assert_eq!(saved.status, DecisionStatus::Draft);
    let loaded = store.get("D-001").unwrap().unwrap();
    assert_eq!(loaded, saved);
}

#[test]
fn unsynced_delete_reuses_a_number_only_when_nothing_higher_is_live() {
    let dir = tempfile::tempdir().unwrap();
    let store = store_at(dir.path());
    store.create(NewDecision::titled("One")).unwrap();
    store.create(NewDecision::titled("Two")).unwrap();

    assert!(store.delete("D-002").unwrap());
    assert_eq!(
        store.create(NewDecision::titled("Two again")).unwrap().id,
        "D-002"
    );

    assert!(store.delete("D-001").unwrap());
    assert!(store.delete("D-002").unwrap());
    assert!(!dir.path().join(".kanban/decisions/D-001.md").exists());
    assert_eq!(
        store.create(NewDecision::titled("Fresh")).unwrap().id,
        "D-001"
    );
    assert!(!store.delete("D-009").unwrap());
    assert_eq!(store.resolve_alias("D-001").unwrap(), "D-001");
}

#[test]
fn bad_status_and_bad_id_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let store = store_at(dir.path());
    fs::create_dir_all(dir.path().join(".kanban/decisions")).unwrap();
    fs::write(
        dir.path().join(".kanban/decisions/D-001.md"),
        "---\nid: D-001\ntitle: T\nsummary: s\nreason: r\nstatus: suspeeded\ntags: []\ncreated_at: '2026-12-04T00:00:00'\nupdated_at: '2026-12-04T00:00:00'\n---\nbody\n",
    )
    .unwrap();

    assert!(store.get("D-001").is_err());
    assert!(store.list(&DecisionFilter::all()).is_err());
    assert!("suspeeded".parse::<DecisionStatus>().is_err());
    assert_eq!(
        "superseded".parse::<DecisionStatus>().unwrap(),
        DecisionStatus::Superseded
    );
    assert_eq!(DecisionStatus::Draft.cycle(), DecisionStatus::Active);
    assert!(store.get("TASK-001").is_err());
    assert!(store.get("../D-001").is_err());
    assert!(!is_id("D-001-1"));
    assert_eq!(number("D-1000"), Some(1000));
    assert_eq!(format_id(1000), "D-1000");

    let err = store
        .create(NewDecision {
            title: "  ".into(),
            ..NewDecision::titled("x")
        })
        .unwrap_err();
    assert!(err.to_string().contains("title"));
    let err = store
        .create(NewDecision {
            title: "Ok".into(),
            tags: vec!["a/b".into()],
            ..NewDecision::titled("Ok")
        })
        .unwrap_err();
    assert!(err.to_string().contains("tag"));
}

#[test]
fn index_lists_tags_and_purposes_in_stable_order() {
    let dir = tempfile::tempdir().unwrap();
    let store = store_at(dir.path());
    store
        .create(NewDecision {
            tags: vec!["zeta".into(), "alpha".into()],
            ..NewDecision::titled("Tagged")
        })
        .unwrap();
    store
        .create(NewDecision {
            status: DecisionStatus::Superseded,
            tags: vec![],
            ..NewDecision::titled("Loose")
        })
        .unwrap();

    let before = fs::read_to_string(dir.path().join(".kanban/decisions/D-001.md")).unwrap();
    store
        .set_tag_purpose("  alpha ", "How requests are shaped.")
        .unwrap();
    store.set_tag_purpose("zeta", "   ").unwrap();
    store
        .set_tag_purpose("middle", "Kept even with no decision.")
        .unwrap();
    assert_eq!(
        fs::read_to_string(dir.path().join(".kanban/decisions/D-001.md")).unwrap(),
        before,
        "purpose edits must not stamp decision files"
    );

    let text = fs::read_to_string(dir.path().join(".kanban/decisions/INDEX.md")).unwrap();
    assert_eq!(text, store.index_text().unwrap());
    let alpha = text.find("- alpha —").unwrap();
    let middle = text.find("- middle —").unwrap();
    let zeta = text.find("- zeta —").unwrap();
    assert!(alpha < middle && middle < zeta);
    assert!(text.contains("- alpha — How requests are shaped."));
    assert!(text.contains("- zeta —\n"));
    assert!(text.contains("- middle — Kept even with no decision."));
    assert!(text.contains("Untagged (inspect these even when no tag matches):"));
    assert!(text.contains("- D-002 — Loose\n"));
    assert!(dir.path().join(".kanban/decisions/tags.yaml").is_file());

    let purposes = store.tags().unwrap();
    assert_eq!(
        purposes.get("alpha").map(String::as_str),
        Some("How requests are shaped.")
    );
    assert_eq!(purposes.get("zeta").map(String::as_str), Some(""));

    rebuild_index(dir.path()).unwrap();
    assert_eq!(
        fs::read_to_string(dir.path().join(".kanban/decisions/INDEX.md")).unwrap(),
        text
    );
}

#[test]
fn index_lists_untagged_title_and_summary() {
    let dir = tempfile::tempdir().unwrap();
    let store = store_at(dir.path());
    let mut new = NewDecision::titled("No tag rule");
    new.summary = "first line\n\nsecond   line".into();
    store.create(new).unwrap();

    let text = fs::read_to_string(dir.path().join(".kanban/decisions/INDEX.md")).unwrap();
    assert!(text.contains("Untagged (inspect these even when no tag matches):"));
    assert!(text.contains("- D-001 — No tag rule — first line second line\n"));
}

#[test]
fn list_filters_status_and_tags_in_numeric_order() {
    let dir = tempfile::tempdir().unwrap();
    let store = store_at(dir.path());
    fs::create_dir_all(dir.path().join(".kanban/decisions")).unwrap();
    for (id, status, tag) in [
        ("D-1000", DecisionStatus::Active, "api"),
        ("D-999", DecisionStatus::Draft, "api"),
        ("D-002", DecisionStatus::Active, "storage"),
    ] {
        let decision = Decision {
            id: id.into(),
            title: id.into(),
            summary: "s".into(),
            reason: "r".into(),
            status,
            tags: vec![tag.into()],
            created_at: kanban4ai::core::timefmt::now(),
            updated_at: kanban4ai::core::timefmt::now(),
            body: "body".into(),
        };
        fs::write(
            dir.path().join(format!(".kanban/decisions/{id}.md")),
            kanban4ai::core::decision::render(&decision).unwrap(),
        )
        .unwrap();
    }

    let all = store.list(&DecisionFilter::all()).unwrap();
    assert_eq!(
        all.iter().map(|d| d.id.as_str()).collect::<Vec<_>>(),
        vec!["D-002", "D-999", "D-1000"]
    );
    let active = store.list(&DecisionFilter::active()).unwrap();
    assert_eq!(
        active.iter().map(|d| d.id.as_str()).collect::<Vec<_>>(),
        vec!["D-002", "D-1000"]
    );
    let api = store
        .list(&DecisionFilter::all().with_tags(["api", "missing"]))
        .unwrap();
    assert_eq!(
        api.iter().map(|d| d.id.as_str()).collect::<Vec<_>>(),
        vec!["D-999", "D-1000"]
    );
    assert!(
        parse(&fs::read_to_string(dir.path().join(".kanban/decisions/D-1000.md")).unwrap()).is_ok()
    );
}

#[test]
fn decisions_are_invisible_to_task_storage() {
    let (dir, storage) = temp_board();
    let store = store_at(dir.path());
    store.create(sample("Rule")).unwrap();
    storage.create_task(NewTask::titled("Work")).unwrap();

    let tasks = storage.list_tasks(None).unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].id, "TASK-001");
    assert!(storage.get_next_id().unwrap() == "TASK-002");
    assert!(!tasks.iter().any(|task| task.id.starts_with("D-")));
    assert_eq!(store.list(&DecisionFilter::all()).unwrap().len(), 1);
    assert!(
        Storage::new(dir.path())
            .load_task("D-001")
            .unwrap()
            .is_none()
    );
}

#[test]
fn save_of_missing_decision_does_not_create_one() {
    let dir = tempfile::tempdir().unwrap();
    let store = store_at(dir.path());
    let now = kanban4ai::core::timefmt::now();
    let missing = Decision {
        id: "D-004".into(),
        title: "Nope".into(),
        summary: String::new(),
        reason: String::new(),
        status: DecisionStatus::Active,
        tags: Vec::new(),
        created_at: now,
        updated_at: now,
        body: String::new(),
    };
    assert!(store.save(&missing).is_err());
    assert!(!dir.path().join(".kanban/decisions").exists());
}

#[test]
fn update_applies_disjoint_fields_from_concurrent_writers() {
    let dir = tempfile::tempdir().unwrap();
    let store = store_at(dir.path());
    let created = store.create(NewDecision::titled("Keep")).unwrap();

    let store_a = store_at(dir.path());
    let store_b = store_at(dir.path());
    let a = thread::spawn(move || {
        store_a
            .update("D-001", None, |decision| {
                decision.title = "From A".into();
                Ok(())
            })
            .unwrap()
    });
    let b = thread::spawn(move || {
        store_b
            .update("D-001", None, |decision| {
                decision.summary = "From B summary".into();
                Ok(())
            })
            .unwrap()
    });
    a.join().unwrap();
    b.join().unwrap();

    let decision = store.get("D-001").unwrap().unwrap();
    assert_eq!(decision.title, "From A");
    assert_eq!(decision.summary, "From B summary");
    assert_eq!(decision.body, created.body);
    assert_eq!(decision.created_at, created.created_at);
}

#[test]
fn update_with_a_stale_snapshot_is_refused_without_writing() {
    let dir = tempfile::tempdir().unwrap();
    let store = store_at(dir.path());
    let snapshot = store.create(NewDecision::titled("Keep")).unwrap();

    store
        .update("D-001", None, |decision| {
            decision.reason = "newer reason".into();
            Ok(())
        })
        .unwrap();

    let err = store
        .update("D-001", Some(&snapshot), |decision| {
            decision.title = "Stale title".into();
            Ok(())
        })
        .unwrap_err();
    assert!(err.to_string().contains("changed elsewhere"), "{err}");

    let decision = store.get("D-001").unwrap().unwrap();
    assert_eq!(decision.title, "Keep", "the stale title was not written");
    assert_eq!(decision.reason, "newer reason");
}

#[test]
fn update_of_a_missing_decision_does_not_create_one() {
    let dir = tempfile::tempdir().unwrap();
    let store = store_at(dir.path());
    let err = store
        .update("D-004", None, |decision| {
            decision.title = "Nope".into();
            Ok(())
        })
        .unwrap_err();
    assert!(err.to_string().contains("not found"), "{err}");
    assert!(!dir.path().join(".kanban/decisions").exists());
}
