//! `kanban decision`: read and write project decisions.
//!
//! Writes go through [`DecisionStore`] (`create`, `update`, `delete`,
//! `set_tag_purpose`, `remove_tag_purpose`), which journal sync ops, stamp the
//! timestamps, and rebuild the navigator. This module never writes a decision
//! file itself, and never adds a second top-level command.

use std::process::ExitCode;

use clap::Subcommand;
use serde::Serialize;

use crate::core::decision::{Decision, DecisionFilter, DecisionStatus, DecisionStore, NewDecision};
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
    /// Create a decision rule. The id and both timestamps are assigned.
    Create {
        /// Single-line title.
        title: String,
        /// Short description (the summary field).
        #[arg(long, default_value = "")]
        summary: String,
        /// Long description; the markdown body of the rule file.
        #[arg(long, default_value = "")]
        body: String,
        /// Why the rule exists.
        #[arg(long, default_value = "")]
        reason: String,
        /// Start status: draft, active, or superseded. Default: active.
        #[arg(long)]
        status: Option<String>,
        /// Tag the rule. Repeat for several tags.
        #[arg(long = "tag")]
        tag: Vec<String>,
        /// Print the created rule as JSON (like `show --json`).
        #[arg(long)]
        json: bool,
    },
    /// Edit a decision rule. Omitted fields keep their values.
    Edit {
        /// Decision id (`D-NNN`). A retired id resolves to the current file.
        id: String,
        /// Replace the title.
        #[arg(long)]
        title: Option<String>,
        /// Replace the short description.
        #[arg(long)]
        summary: Option<String>,
        /// Replace the long description.
        #[arg(long)]
        body: Option<String>,
        /// Replace the reason.
        #[arg(long)]
        reason: Option<String>,
        /// Set the status: draft, active, or superseded.
        #[arg(long)]
        status: Option<String>,
        /// Replace the whole tag list. Repeat for several tags.
        #[arg(long = "tag")]
        tag: Vec<String>,
        /// Add one tag, keeping the others. Repeatable.
        #[arg(long = "add-tag")]
        add_tag: Vec<String>,
        /// Remove one tag. Repeatable.
        #[arg(long = "remove-tag")]
        remove_tag: Vec<String>,
        /// Print the updated rule as JSON (like `show --json`).
        #[arg(long)]
        json: bool,
    },
    /// Delete a decision rule. A synced board records a tombstone.
    Delete {
        /// Decision id (`D-NNN`). A retired id resolves to the current file.
        id: String,
    },
    /// Set what a tag is for; `decision index` shows the purpose.
    Tag {
        /// Tag name.
        tag: String,
        /// Purpose text; omit to store an empty purpose.
        purpose: Vec<String>,
        /// Remove the tag entry instead of setting a purpose.
        #[arg(long, conflicts_with = "purpose")]
        remove: bool,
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
        DecisionCommand::Create {
            title,
            summary,
            body,
            reason,
            status,
            tag,
            json,
        } => {
            let new = NewDecision {
                title,
                summary,
                body,
                reason,
                status: parse_status(status)?,
                tags: tag,
            };
            create(&store, new, json)
        }
        DecisionCommand::Edit {
            id,
            title,
            summary,
            body,
            reason,
            status,
            tag,
            add_tag,
            remove_tag,
            json,
        } => edit(
            &store,
            &id,
            DecisionEdits {
                title,
                summary,
                body,
                reason,
                status,
                tag,
                add_tag,
                remove_tag,
            },
            json,
        ),
        DecisionCommand::Delete { id } => delete(&store, &id),
        DecisionCommand::Tag {
            tag,
            purpose,
            remove,
        } => tag_purpose(&store, &tag, &purpose, remove),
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
    println!("{:<8} {:<12} Title — summary  [tags]", "ID", "Status");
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

fn create(store: &DecisionStore, new: NewDecision, json: bool) -> Result<ExitCode> {
    let decision = store.create(new)?;
    emit(&decision, "Created", json)
}

struct DecisionEdits {
    title: Option<String>,
    summary: Option<String>,
    body: Option<String>,
    reason: Option<String>,
    status: Option<String>,
    tag: Vec<String>,
    add_tag: Vec<String>,
    remove_tag: Vec<String>,
}

impl DecisionEdits {
    fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.summary.is_none()
            && self.body.is_none()
            && self.reason.is_none()
            && self.status.is_none()
            && self.tag.is_empty()
            && self.add_tag.is_empty()
            && self.remove_tag.is_empty()
    }
}

fn edit(store: &DecisionStore, id: &str, edits: DecisionEdits, json: bool) -> Result<ExitCode> {
    if edits.is_empty() {
        return Err(KanbanError::Invalid(
            "nothing to edit: pass a field flag such as --title".into(),
        ));
    }
    // One board lock across read-modify-write: omitted fields keep the latest
    // on-disk values even when another writer lands between our start and save.
    let decision = store.update(id, None, |decision| {
        if let Some(title) = edits.title {
            decision.title = title;
        }
        if let Some(summary) = edits.summary {
            decision.summary = summary;
        }
        if let Some(body) = edits.body {
            decision.body = body;
        }
        if let Some(reason) = edits.reason {
            decision.reason = reason;
        }
        if let Some(status) = edits.status {
            decision.status = status.parse::<DecisionStatus>()?;
        }
        if !edits.tag.is_empty() {
            decision.tags = edits.tag;
        }
        decision.tags.extend(edits.add_tag);
        for tag in edits.remove_tag {
            let tag = tag.trim();
            decision.tags.retain(|existing| existing != tag);
        }
        Ok(())
    })?;
    emit(&decision, "Updated", json)
}

fn delete(store: &DecisionStore, id: &str) -> Result<ExitCode> {
    let id = store.resolve_alias(id)?;
    if store.delete(&id)? {
        println!("Deleted {id}");
    } else {
        return Err(KanbanError::Invalid(format!("decision not found: {id}")));
    }
    Ok(ExitCode::SUCCESS)
}

fn tag_purpose(
    store: &DecisionStore,
    tag: &str,
    purpose: &[String],
    remove: bool,
) -> Result<ExitCode> {
    if remove {
        if store.remove_tag_purpose(tag)? {
            println!("Tag purpose removed: {tag}");
        } else {
            return Err(KanbanError::Invalid(format!(
                "decision tag not found: {tag}"
            )));
        }
    } else {
        store.set_tag_purpose(tag, &purpose.join(" "))?;
        println!("Tag purpose set: {tag}");
    }
    Ok(ExitCode::SUCCESS)
}

fn parse_status(status: Option<String>) -> Result<DecisionStatus> {
    match status {
        Some(status) => status.parse::<DecisionStatus>(),
        None => Ok(DecisionStatus::Active),
    }
}

/// One confirmation line, or the full rule as JSON (`show --json` shape).
fn emit(decision: &Decision, verb: &str, json: bool) -> Result<ExitCode> {
    if json {
        let (now, days) = clock()?;
        let stale = is_stale(decision, now, days);
        println!(
            "{}",
            to_json(&DecisionJson::from_decision(decision, stale))?
        );
    } else {
        println!("{verb} {}", decision.id);
    }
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

/// One text row: id, status, `title — summary`, tags, then the stale mark.
/// The summary is on the row because agents pick rules by tag from this
/// text and must see what each rule says without a second `show`.
fn row(decision: &Decision, stale: bool) -> String {
    let mark = if stale {
        format!("  {DECISION_STALE_MARK}")
    } else {
        String::new()
    };
    let summary = decision
        .summary
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let text = if summary.is_empty() {
        decision.title.clone()
    } else {
        format!("{} — {summary}", decision.title)
    };
    format!(
        "{:<8} {:<12} {text}  {}{}",
        decision.id,
        decision.status.as_str(),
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
