//! Version-matched guidance; command syntax comes from the same clap tree.
use std::process::ExitCode;

use clap::{CommandFactory, ValueEnum};

use super::Cli;
use crate::core::error::Result;

#[derive(Clone, Copy, ValueEnum)]
pub(super) enum Topic {
    Agent,
    Subagent,
    Orchestrator,
    Planner,
    Controls,
}

pub(super) fn run(topic: Topic) -> Result<ExitCode> {
    println!("kanban4ai {} guide\n", env!("CARGO_PKG_VERSION"));
    let commands: &[&str] = match topic {
        Topic::Agent => {
            println!(
                r#"Executor lifecycle: read the task and its instructions, take it with your session, do the work, verify it, record useful context, heartbeat periodically, and finish with done. An agent's done sends work to Review; only the user moves Review to Done. Do not use move to bypass this. Track external paths before editing them; pin a result when useful. If blocked, fail with a reason. Interactive agents can ask --wait; in silence mode decide and use suggest instead.

Correct: kanban take TASK-1 --session "$KANBAN_SESSION" --agent
Correct: kanban done TASK-1 --session "$KANBAN_SESSION" --agent
Incorrect: kanban move TASK-1 done --agent
Designer: record a plan with context and finish with done; do not implement or move. Promptmaxer: write .kanban/prompts/<id>.md then done. Reviewer: do not edit or move; finish with verdict.
Project decisions: the launch prompt already includes the decision index. If it says there are no decisions, do not run decision index. Otherwise run decision list --all --tag <tag> for each relevant tag, then decision show <D-ID> for each rule that applies. Read the untagged rule summaries in the index even when no tag matches. Follow active rules only. If list or show marks an active rule stale, ask the human before using it. In silence mode, do not use it and record the skip with suggest.
"#
            );
            &[
                "show",
                "take",
                "context",
                "ask",
                "ask-form",
                "suggest",
                "track",
                "result",
                "waiting",
                "detach",
                "heartbeat",
                "fail",
                "done",
                "verdict",
            ]
        }
        Topic::Subagent => {
            println!(
                r#"Subagent lifecycle: the active parent executor spawns a focused child, waits, reads its output, and merges or discards the finished branch. Children do not delegate and finish with a non-empty summary. Writable children use a checkout seeded from the parent by default; readonly children use the project checkout by default. Use --from-parent for a readonly checkout seeded from the parent. Parent and session default to KANBAN_TASK_ID and KANBAN_SESSION. Exit 3 from sub wait means end the reply; the board wakes the parent when children are terminal. Exit 4 means a child failed or was cancelled.

Correct: kanban sub done TASK-1-1 --session "$KANBAN_SESSION" --summary 'Changed files and checks'
Incorrect: kanban done TASK-1-1 --agent
Correct: kanban sub output TASK-1-1
Incorrect: merge a child before inspecting its result.
Project decisions: the launch prompt already includes the decision index. If it says there are no decisions, do not run decision index. Otherwise run decision list --all --tag <tag> for each relevant tag, then decision show <D-ID> for each rule that applies. Read the untagged rule summaries in the index even when no tag matches. Follow active rules only. If list or show marks an active rule stale, do not use it; name it in the summary so the parent can ask the human. Do not use kanban ask.
"#
            );
            &["sub"]
        }
        Topic::Orchestrator => {
            println!(
                r#"Orchestrator lifecycle: define focused independent work, spawn children from the current executor session, wait, inspect each output and merge or discard its branch. Send a finished child a follow-up when needed; cancel work that must stop. Subagents do not manage other subagents. Finish the parent with done only after live children are resolved.

Correct: kanban sub spawn 'Review merged work' --description 'Report findings' --readonly --from-parent
Correct: kanban sub wait
Incorrect: kanban done TASK-1 --agent while children are live.
For a board task graph use guide planner; subagents are separate child runs.
Project decisions: the launch prompt already includes the decision index. If it says there are no decisions, do not run decision index. Otherwise run decision list --all --tag <tag> and decision show <D-ID> for rules that apply. Read the untagged rule summaries in the index even when no tag matches. Follow active only; ask before using a stale active rule. In silence mode record the skip with suggest instead of asking.
"#
            );
            &["sub", "done", "output"]
        }
        Topic::Planner => {
            println!(
                r#"Planner lifecycle: inspect the parent and requirements, create a YAML plan, and submit it for validation. Each node becomes a task; depends_on accepts plan keys or existing task IDs, waits for all dependencies and passes their results forward. A chain starts a task when its single target enters Review; it is not an AND-join and does not provide dependency context. Plans reject duplicate or unknown keys, cycles, unknown roles and excessive size before creation.

Correct plan:
  summary: Implement then test
  nodes:
    - key: implement
      title: Implement change
      description: Implement the requested change
    - key: test
      title: Verify change
      depends_on: [implement]
      needs: Changed behavior and files
Correct: kanban plan TASK-1 --file plan.yaml --session "$KANBAN_SESSION" --agent
Incorrect: depends_on: [missing_key]
Incorrect: use a chain to wait for several tasks.
Project decisions: the launch prompt already includes the decision index. If it says there are no decisions, do not run decision index. Otherwise run decision list --all --tag <tag> and decision show <D-ID> for rules that apply. Read the untagged rule summaries in the index even when no tag matches. Follow active only; ask before using a stale active rule. In silence mode record the skip with suggest instead of asking.
"#
            );
            &["plan", "depends", "chain", "create"]
        }
        Topic::Controls => {
            println!(
                "TUI controls (embedded docs/tui.md):\n{}",
                include_str!("../../docs/tui.md")
            );
            println!(
                "\nCorrect: press r on a task to queue it.\nIncorrect: expect Ctrl+S in review to rerun the agent; use Ctrl+R."
            );
            &[]
        }
    };
    let mut command_names: Vec<&str> = commands.to_vec();
    if matches!(
        topic,
        Topic::Agent | Topic::Subagent | Topic::Orchestrator | Topic::Planner
    ) && Cli::command().find_subcommand("decision").is_some()
        && !command_names.contains(&"decision")
    {
        command_names.insert(0, "decision");
    }
    let mut root = Cli::command();
    for name in &command_names {
        let command = root
            .find_subcommand_mut(name)
            .expect("guide command exists");
        println!("\n{}\n", command.render_long_help());
        if *name == "sub" {
            for sub in command.get_subcommands_mut() {
                println!("\n{}\n", sub.render_long_help());
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}
