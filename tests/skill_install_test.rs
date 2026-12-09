use assert_cmd::Command;

#[test]
fn installs_thin_skill_in_selected_locations() {
    for (args, agents, claude) in [
        (vec![], true, true),
        (vec!["--codex"], true, false),
        (vec!["--agents"], true, false),
        (vec!["--claude"], false, true),
        (vec!["--codex", "--claude"], true, true),
    ] {
        let home = tempfile::tempdir().unwrap();
        Command::cargo_bin("kanban4ai")
            .unwrap()
            .current_dir(home.path())
            .env("HOME", home.path())
            .env_remove("KANBAN_SESSION")
            .env_remove("KANBAN_PROJECT")
            .args(["skill", "install"])
            .args(args)
            .assert()
            .success();
        for (dir, expected) in [(".agents", agents), (".claude", claude)] {
            let path = home.path().join(dir).join("skills/kanban4ai/SKILL.md");
            assert_eq!(path.exists(), expected);
            if expected {
                let content = std::fs::read_to_string(path).unwrap();
                assert!(content.contains("name: kanban4ai\n"));
                assert!(content.contains("KANBAN_CMD"));
                assert!(content.contains("kanban task"));
                assert!(content.contains("subagent"));
                assert!(
                    content
                        .contains("guide agent` for executor, designer, promptmaxer, or reviewer")
                );
                assert!(content.contains("decision index"));
                assert!(content.contains("decision list --all --tag"));
                assert!(content.contains("decision show <D-ID>"));
                assert!(content.contains("decision create <TITLE>"));
                assert!(content.contains("decision edit <D-ID>"));
                assert!(content.contains("decision delete <D-ID>"));
                assert!(content.contains("decision tag <TAG>"));
                assert!(content.contains("stale active rule"));
                for topic in ["subagent", "orchestrator", "planner", "controls"] {
                    assert!(content.contains(&format!("guide {topic}")));
                }
            }
        }
    }
}
