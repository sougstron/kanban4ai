use std::path::PathBuf;
use std::process::ExitCode;

use clap::Subcommand;

use crate::core::error::{KanbanError, Result};
use crate::core::storage::atomic_write_text;

const SKILL: &str = "---\nname: kanban4ai\ndescription: Use when KANBAN_CMD is set, or working on a kanban task or as a kanban subagent.\n---\n\nRun `\"$KANBAN_CMD\" guide agent` for executor, designer, promptmaxer, or reviewer; use `guide subagent`, `guide orchestrator`, or `guide planner` for those roles, and `guide controls` for TUI controls. The launch prompt already includes the decision index. If it says there are no decisions, do not run decision index. Otherwise run `decision list --all --tag <tag>` and `decision show <D-ID>` only for rules that apply; read the untagged rule summaries in the index even when no tag matches; follow active rules only, and ask before using a stale active rule (a subagent names it in the summary instead of `kanban ask`).\n\nCreate or change rules with `decision create <TITLE> [--summary TEXT] [--body TEXT] [--reason TEXT] [--status draft|active|superseded] [--tag TAG ...]`, `decision edit <D-ID> [--title TEXT] [--summary TEXT] [--body TEXT] [--reason TEXT] [--status STATUS] [--tag TAG ...] [--add-tag TAG ...] [--remove-tag TAG ...]` (omitted fields are kept), `decision delete <D-ID>`, and `decision tag <TAG> [PURPOSE ...]` (sets the index purpose; `--remove` drops the entry).\n";

#[derive(Subcommand)]
pub(super) enum SkillCommand {
    /// Install the bundled kanban4ai skill.
    Install {
        /// Install for Codex and other agents.
        #[arg(long, alias = "agents")]
        codex: bool,
        /// Install for Claude Code.
        #[arg(long)]
        claude: bool,
    },
}

pub(super) fn run(command: SkillCommand) -> Result<ExitCode> {
    let SkillCommand::Install { codex, claude } = command;
    let home = std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| KanbanError::Invalid("HOME is not set".into()))?;
    for (selected, dir) in [
        (codex || !claude, ".agents/skills/kanban4ai"),
        (claude || !codex, ".claude/skills/kanban4ai"),
    ] {
        if selected {
            let dir = home.join(dir);
            std::fs::create_dir_all(&dir)?;
            let path = dir.join("SKILL.md");
            atomic_write_text(&path, SKILL)?;
            println!("Installed {}", path.display());
        }
    }
    Ok(ExitCode::SUCCESS)
}
