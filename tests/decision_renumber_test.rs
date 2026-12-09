//! Offline decisions colliding on the same display number both survive
//! exchange. Mirrors `sync_renumber_test.rs`: the earliest creation keeps the
//! number identically on every node, later edits and deletes target the right
//! UID, repeated delivery never renumbers, and a third node receiving both
//! colliding op sets in one batch lands on the same assignment.
use kanban4ai::core::decision::{DecisionFilter, DecisionStore, NewDecision};
use kanban4ai::core::storage::{Storage, atomic_write_text};
use kanban4ai::core::sync::{Journal, Operation};
use std::fs;
use std::path::Path;

fn ops(journal: &Journal) -> Vec<Operation> {
    journal.operations(None).unwrap()
}

/// A second node of `a`'s store, holding an empty replica of its board.
fn node(a: &Journal) -> (tempfile::TempDir, Journal) {
    let dir = tempfile::tempdir().unwrap();
    let journal = Journal::open(dir.path()).unwrap();
    let mut identity = journal.node.clone();
    identity.store_id = a.node.store_id.clone();
    fs::write(
        dir.path().join("sync/node.yaml"),
        serde_yaml_ng::to_string(&identity).unwrap(),
    )
    .unwrap();
    let journal = Journal::open(dir.path()).unwrap();
    kanban4ai::core::sync::enable_sync(dir.path()).unwrap();
    Storage::new(dir.path().join("projects/demo"))
        .init_board()
        .unwrap();
    (dir, journal)
}

fn origin() -> (tempfile::TempDir, Journal) {
    let dir = tempfile::tempdir().unwrap();
    let journal = Journal::open(dir.path()).unwrap();
    // Paired with a server that is never reachable.
    atomic_write_text(
        &dir.path().join("config.yaml"),
        &format!(
            "sync:\n  peers:\n    - node_id: 00000000-0000-4000-8000-000000000000\n      role: server\nnode:\n  node_id: {}\n  name: laptop\n  role: laptop\n",
            journal.node.node_id
        ),
    )
    .unwrap();
    kanban4ai::core::sync::enable_sync(dir.path()).unwrap();
    let board = Storage::new(dir.path().join("projects/demo"));
    board.init_board().unwrap();
    atomic_write_text(
        &board.project_path.join("project.yaml"),
        "id: demo\nname: Demo\ncreated_at: '2026-01-01T00:00:00'\n",
    )
    .unwrap();
    (dir, journal)
}

fn exchange(nodes: &[&Journal]) {
    for _ in 0..2 {
        for from in nodes {
            for to in nodes {
                if from.node.node_id != to.node.node_id {
                    to.apply_remote(&ops(from), 300_000).unwrap();
                }
            }
        }
    }
}

/// id, title, summary, body, updated_at of every decision on a board.
type DecisionView = (String, String, String, String, String);

/// Replicated view of a board's decisions.
fn view(root: &Path) -> Vec<DecisionView> {
    DecisionStore::new(root.join("projects/demo"))
        .list(&DecisionFilter::default())
        .unwrap()
        .into_iter()
        .map(|decision| {
            (
                decision.id.clone(),
                decision.title.clone(),
                decision.summary.clone(),
                decision.body.clone(),
                decision.updated_at.to_string(),
            )
        })
        .collect()
}

#[test]
fn offline_decisions_colliding_on_one_number_converge_and_stay_editable() {
    let (a, ja) = origin();
    let (b, jb) = node(&ja);
    // One exchange so both boards resolve `demo` to the same project UID;
    // otherwise each node keeps its own project identity and the decisions
    // never share a numbering space.
    exchange(&[&ja, &jb]);
    let da = DecisionStore::new(a.path().join("projects/demo"));
    let db = DecisionStore::new(b.path().join("projects/demo"));
    let mine = da.create(NewDecision::titled("from a")).unwrap();
    assert_eq!(mine.id, "D-001");
    std::thread::sleep(std::time::Duration::from_millis(5));
    let theirs = db.create(NewDecision::titled("from b")).unwrap();
    assert_eq!(theirs.id, "D-001");

    exchange(&[&ja, &jb]);

    // The earlier creation keeps D-001 on both nodes; the loser is renumbered
    // to the next number nobody claimed.
    assert_eq!(
        da.get("D-001").unwrap().unwrap().title,
        "from a",
        "winner keeps the number on its own node"
    );
    assert_eq!(db.get("D-001").unwrap().unwrap().title, "from a");
    assert_eq!(da.get("D-002").unwrap().unwrap().title, "from b");
    assert_eq!(db.get("D-002").unwrap().unwrap().title, "from b");
    // The renumbered local file physically moved on the losing node.
    assert!(
        fs::read_to_string(b.path().join("projects/demo/.kanban/decisions/D-002.md"))
            .unwrap()
            .contains("from b")
    );
    assert!(
        !fs::read_to_string(b.path().join("projects/demo/.kanban/decisions/D-001.md"))
            .unwrap()
            .contains("from b"),
        "the winner's file must not contain the loser's rule"
    );

    // A third node receives both colliding op sets at once, in another
    // order, and lands on the same assignment.
    let (c, jc) = node(&ja);
    let mut all = ops(&jb);
    all.extend(ops(&ja));
    all.reverse();
    jc.apply_remote(&all, 300_000).unwrap();
    exchange(&[&ja, &jb]);
    exchange(&[&ja, &jb, &jc]);
    let expected = view(a.path());
    assert_eq!(expected.len(), 2);
    assert_eq!(view(b.path()), expected);
    assert_eq!(view(c.path()), expected);

    // Repeated delivery does not renumber.
    exchange(&[&ja, &jb, &jc]);
    assert_eq!(view(a.path()), expected);

    // An edit of the renumbered decision targets its own UID everywhere and
    // leaves the winner untouched.
    let mut moved = db.get("D-002").unwrap().unwrap();
    moved.title = "from b, edited".into();
    moved.body = "loser body".into();
    let saved = db.save(&moved).unwrap();
    assert_eq!(saved.id, "D-002");
    exchange(&[&ja, &jb, &jc]);
    assert_eq!(da.get("D-002").unwrap().unwrap().title, "from b, edited");
    assert_eq!(view(c.path()), view(a.path()));
    assert_eq!(da.get("D-001").unwrap().unwrap().title, "from a");
    assert_eq!(view(a.path()), view(b.path()));

    // Deleting the winner removes only the winner everywhere.
    let mut stale_winner = da.get("D-001").unwrap().unwrap();
    assert!(da.delete("D-001").unwrap());
    exchange(&[&ja, &jb, &jc]);
    for root in [a.path(), b.path(), c.path()] {
        assert!(
            !root
                .join("projects/demo/.kanban/decisions/D-001.md")
                .exists()
        );
        let decisions = DecisionStore::new(root.join("projects/demo"));
        assert_eq!(
            decisions.get("D-002").unwrap().unwrap().title,
            "from b, edited"
        );
    }

    // The deleted winner still owns D-001; its competing alias must not
    // redirect stale operations to the surviving D-002.
    stale_winner.title = "stale edit".into();
    for decisions in [&da, &db] {
        assert!(decisions.get("D-001").unwrap().is_none());
        assert_eq!(decisions.resolve_alias("D-001").unwrap(), "D-001");
        assert!(!decisions.delete("D-001").unwrap());
        assert!(decisions.save(&stale_winner).is_err());
        assert_eq!(
            decisions.get("D-002").unwrap().unwrap().title,
            "from b, edited"
        );
    }
    exchange(&[&ja, &jb, &jc]);
    assert_eq!(view(a.path()), view(b.path()));
    assert_eq!(view(c.path()), view(b.path()));
    assert_eq!(da.get("D-002").unwrap().unwrap().title, "from b, edited");
    assert_eq!(db.create(NewDecision::titled("next")).unwrap().id, "D-003");
    exchange(&[&ja, &jb, &jc]);
    assert_eq!(view(a.path()), view(b.path()));
    assert_eq!(view(c.path()), view(b.path()));
}

/// A snapshot taken before a collision renumber must not overwrite the record
/// that now owns the old number: `update` with `expected` resolves the id
/// under the lock, sees the live record differs, and refuses.
#[test]
fn stale_snapshot_of_a_renumbered_decision_is_refused_and_keeps_the_winner() {
    let (a, ja) = origin();
    let (b, jb) = node(&ja);
    exchange(&[&ja, &jb]);
    let da = DecisionStore::new(a.path().join("projects/demo"));
    let db = DecisionStore::new(b.path().join("projects/demo"));
    let mine = da.create(NewDecision::titled("from a")).unwrap();
    assert_eq!(mine.id, "D-001");
    std::thread::sleep(std::time::Duration::from_millis(5));
    let theirs = db.create(NewDecision::titled("from b")).unwrap();
    assert_eq!(theirs.id, "D-001");

    // The exchange renumbers node b's file to D-002; the snapshot still
    // says D-001, which now belongs to the winner's record.
    exchange(&[&ja, &jb]);
    assert_eq!(db.get("D-002").unwrap().unwrap().title, "from b");

    let err = db
        .update("D-001", Some(&theirs), |decision| {
            decision.title = "stale edit".into();
            Ok(())
        })
        .unwrap_err();
    assert!(err.to_string().contains("changed elsewhere"), "{err}");
    assert_eq!(db.get("D-001").unwrap().unwrap().title, "from a");
    assert_eq!(db.get("D-002").unwrap().unwrap().title, "from b");

    // Fresh partial edits follow the current identity and keep each other's
    // fields.
    let edited = db
        .update("D-002", None, |decision| {
            decision.summary = "loser summary".into();
            Ok(())
        })
        .unwrap();
    assert_eq!(edited.id, "D-002");
    assert_eq!(edited.title, "from b");
    let winner = da
        .update("D-001", None, |decision| {
            decision.summary = "winner summary".into();
            Ok(())
        })
        .unwrap();
    assert_eq!(winner.id, "D-001");
    assert_eq!(winner.title, "from a");
    assert_eq!(db.get("D-002").unwrap().unwrap().summary, "loser summary");
    assert_eq!(da.get("D-001").unwrap().unwrap().summary, "winner summary");
}
