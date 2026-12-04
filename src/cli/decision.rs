//! `kanban decision`: read project decisions.
//!
//! Further variants of [`DecisionCommand`] (create, edit, retire, tag purpose)
//! are the extension point. Dispatch them from [`run`]; do not add a second
//! top-level command.

use std::process::ExitCode;

use clap::Subcommand;
use serde::Serialize;

use crate::core::decision::{Decision, DecisionFilter, DecisionStore};
use crate::core::error::{KanbanError, Result};
use crate::core::global::{DECISION_STALE_MARK, decision_age_is_stale};
use crate::core::project::ProjectStore;
use crate::core::timefmt;

use super::resolve;

#[derive(Subcommand)]
pub(super) enum DecisionCommand {
    /// Print the tag navigator.
    Index,
    /// List decisions. Active only unless `--all`.
    List {
        /// Include draft and superseded rules.
        #[arg(long)]
        all: bool,
        /// Keep a rule that has this tag. Repeat to match any of the tags.
        #[arg(long = "tag")]
        tag: Vec<String>,
        /// Print JSON. Every rule has `"stale": true` or `false`.
        #[arg(long)]
        json: bool,
    },
    /// Show one decision, including its body.
    Show {
        /// Decision id (`D-NNN`). A retired id resolves to the current file.
        id: String,
        /// Print JSON, including `"stale": true` or `false`.
        #[arg(long)]
        json: bool,
    },
}

pub(super) fn run(project: Option<&str>, command: DecisionCommand) -> Result<ExitCode> {
    let board = resolve::resolve_project(project)?
        .operations()
        .data_root()
        .to_path_buf();
    let store = DecisionStore::new(&board);
    match command {
        DecisionCommand::Index => {
            print!("{}", store.index_text()?);
            Ok(ExitCode::SUCCESS)
        }
        DecisionCommand::List { all, tag, json } => list(&store, all, tag, json),
        DecisionCommand::Show { id, json } => show(&store, &id, json),
    }
}

fn list(store: &DecisionStore, all: bool, tags: Vec<String>, json: bool) -> Result<ExitCode> {
    let filter = if all {
        DecisionFilter::all()
    } else {
        DecisionFilter::active()
    }
    .with_tags(tags);
    let decisions = store.list(&filter)?;
    let (now, days) = clock()?;
    if json {
        let rows: Vec<DecisionJson> = decisions
            .iter()
            .map(|decision| DecisionJson::from_decision(decision, is_stale(decision, now, days)))
            .collect();
        println!("{}", to_json(&rows)?);
        return Ok(ExitCode::SUCCESS);
    }
    if decisions.is_empty() {
        println!("No decisions found.");
        return Ok(ExitCode::SUCCESS);
    }
    println!("{:<8} {:<12} Title", "ID", "Status");
    for decision in &decisions {
        println!("{}", row(decision, is_stale(decision, now, days)));
    }
    Ok(ExitCode::SUCCESS)
}

fn show(store: &DecisionStore, id: &str, json: bool) -> Result<ExitCode> {
    let Some(decision) = store.get(id)? else {
        return Err(KanbanError::Invalid(format!("decision not found: {id}")));
    };
    let (now, days) = clock()?;
    let stale = is_stale(&decision, now, days);
    if json {
        println!(
            "{}",
            to_json(&DecisionJson::from_decision(&decision, stale))?
        );
        return Ok(ExitCode::SUCCESS);
    }
    print_show(&decision, stale);
    Ok(ExitCode::SUCCESS)
}

/// Store global config, not the project board config.
fn clock() -> Result<(chrono::NaiveDateTime, u32)> {
    let days = ProjectStore::open()?
        .load_global_config()?
        .decision_stale_days();
    Ok((timefmt::now(), days))
}

fn is_stale(decision: &Decision, now: chrono::NaiveDateTime, days: u32) -> bool {
    decision.status.is_binding() && decision_age_is_stale(decision.updated_at, now, days)
}

fn row(decision: &Decision, stale: bool) -> String {
    let mark = if stale {
        format!("  {DECISION_STALE_MARK}")
    } else {
        String::new()
    };
    format!(
        "{:<8} {:<12} {}  {}{}",
        decision.id,
        decision.status,
        decision.title,
        bracket_tags(&decision.tags),
        mark
    )
}

fn bracket_tags(tags: &[String]) -> String {
    if tags.is_empty() {
        "-".to_string()
    } else {
        format!("[{}]", tags.join(", "))
    }
}

fn print_show(decision: &Decision, stale: bool) {
    println!("ID: {}", decision.id);
    println!("Title: {}", decision.title);
    println!("Status: {}", decision.status);
    println!(
        "Tags: {}",
        if decision.tags.is_empty() {
            "-".to_string()
        } else {
            decision.tags.join(", ")
        }
    );
    println!("Summary: {}", decision.summary);
    println!("Reason: {}", decision.reason);
    println!("Created: {}", timefmt::format(&decision.created_at));
    println!("Updated: {}", timefmt::format(&decision.updated_at));
    if stale {
        println!("{DECISION_STALE_MARK}");
    }
    if !decision.body.is_empty() {
        println!();
        println!("{}", decision.body);
    }
}

#[derive(Serialize)]
struct DecisionJson {
    id: String,
    title: String,
    summary: String,
    reason: String,
    status: String,
    tags: Vec<String>,
    created_at: String,
    updated_at: String,
    body: String,
    stale: bool,
}

impl DecisionJson {
    fn from_decision(decision: &Decision, stale: bool) -> Self {
        Self {
            id: decision.id.clone(),
            title: decision.title.clone(),
            summary: decision.summary.clone(),
            reason: decision.reason.clone(),
            status: decision.status.as_str().to_string(),
            tags: decision.tags.clone(),
            created_at: timefmt::format(&decision.created_at),
            updated_at: timefmt::format(&decision.updated_at),
            body: decision.body.clone(),
            stale,
        }
    }
}

fn to_json(value: &impl Serialize) -> Result<String> {
    serde_json::to_string_pretty(value)
        .map_err(|err| KanbanError::Invalid(format!("cannot serialize decision: {err}")))
}
