//! Local, task-scoped observations. Never persist source text.
use super::error::{KanbanError, Result};
use super::models::Task;
use super::operations::Operations;
use super::storage::atomic_write_text;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Default, Serialize, Deserialize)]
struct Notebook {
    reads: Vec<Reading>,
    notes: Vec<Note>,
}

#[derive(Serialize, Deserialize)]
struct Reading {
    agent: String,
    file: String,
    hash: String,
    start: usize,
    end: usize,
    repeated: usize,
}

#[derive(Serialize, Deserialize)]
struct Note {
    agent: String,
    file: String,
    hash: String,
    fact: String,
}

fn path(project: &Path, parent: &Task) -> PathBuf {
    project.join(".kanban/stats/coordination").join(format!(
        "{}-{}.yaml",
        parent.id,
        parent.created_at.and_utc().timestamp_micros()
    ))
}

fn load(file: &Path) -> Result<Notebook> {
    match fs::read(file) {
        Ok(data) => Ok(serde_yaml_ng::from_slice(&data)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Notebook::default()),
        Err(e) => Err(e.into()),
    }
}

fn source(root: &Path, file: &str) -> Result<(String, String, String)> {
    let full = root.join(file).canonicalize()?;
    let relative = full
        .strip_prefix(root)
        .map_err(|_| KanbanError::Permission("Source outside checkout".into()))?;
    if relative
        .components()
        .any(|c| c.as_os_str() == ".kanban" || c.as_os_str() == ".git")
        || !full.is_file()
    {
        return Err(KanbanError::Permission(
            "Expected a project source file".into(),
        ));
    }
    let text = fs::read_to_string(&full)?;
    Ok((
        relative.to_string_lossy().into_owned(),
        format!("{:x}", Sha256::digest(text.as_bytes())),
        text,
    ))
}

pub enum Query<'a> {
    Read {
        file: &'a str,
        start: usize,
        end: Option<usize>,
        symbol: Option<&'a str>,
        outline: bool,
        repeat: bool,
    },
    Map {
        file: Option<&'a str>,
        fact: Option<&'a str>,
    },
    Budget,
    Review,
}

impl Operations {
    pub fn coordinate(&self, id: &str, session: &str, query: Query<'_>) -> Result<String> {
        let task = self
            .get_task(id)?
            .ok_or_else(|| KanbanError::Invalid("Unknown task".into()))?;
        self.require_current_agent_session(&task, session)?;
        if matches!(query, Query::Budget) {
            let budget = self
                .config
                .get_orchestration()?
                .subagents
                .fresh_token_budget;
            let stats = super::stats::task_analytics(self.data_root(), id, task.created_at);
            let live = super::telemetry::read_session_progress(
                self.data_root(),
                session,
                &self.resolve_backend(&task)?,
            );
            let fresh = stats
                .tokens_with_live(Some(session), live.breakdown.as_ref())
                .input;
            let action = if budget == 0 {
                "target disabled"
            } else if fresh.cast_unsigned() >= budget {
                "report progress, remaining work and cause; keep required checks"
            } else if fresh.cast_unsigned() >= budget.saturating_mul(7).div_ceil(10) {
                "narrow exploration"
            } else {
                "within target"
            };
            let coverage = if live.breakdown.is_none() || stats.unsplit_tokens > 0 {
                " (partial)"
            } else {
                ""
            };
            return Ok(format!(
                "fresh={fresh}{coverage} target={budget} {action}\n"
            ));
        }
        let parent = if task.is_subagent() {
            self.get_task(task.parent_task.as_deref().unwrap_or_default())?
                .ok_or_else(|| KanbanError::Invalid("Missing parent".into()))?
        } else {
            task.clone()
        };
        if matches!(query, Query::Review) {
            return review_report(self.data_root(), &self.subagents_of(&parent.id)?);
        }
        let root = if task.worktree.is_some() {
            self.task_worktree_path(&task)
                .ok_or_else(|| KanbanError::Invalid("Missing checkout".into()))?
        } else {
            self.work_path().to_owned()
        }
        .canonicalize()?;
        let store = path(self.data_root(), &parent);
        let mut out = String::new();
        let update = match query {
            Query::Read {
                file,
                mut start,
                end,
                symbol,
                outline,
                repeat,
            } => {
                let (file, hash, text) = source(&root, file)?;
                if outline || symbol.is_some() {
                    let declarations=regex::Regex::new(r"^\s*(?:(?:pub(?:\([^)]*\))?|export|default|async|unsafe|static|abstract)\s+)*(?:fn|def|function|func|class|enum|trait|struct|interface|impl|mod|type|const)\s+([\w$]+)").unwrap();
                    let mut found = false;
                    for (n, line) in text.lines().enumerate() {
                        if let Some(c) = declarations.captures(line) {
                            if outline {
                                writeln!(out, "{}: {}", n + 1, line.trim()).unwrap();
                            } else if Some(&c[1]) == symbol {
                                start = n + 1;
                                found = true;
                                break;
                            }
                        }
                    }
                    if outline {
                        return Ok(out);
                    }
                    if !found {
                        return Err(KanbanError::Invalid(
                            "Declaration not found; use --start and --end".into(),
                        ));
                    }
                }
                let end = end
                    .unwrap_or_else(|| start.saturating_add(59))
                    .min(text.lines().count());
                if start == 0 || start > end {
                    return Err(KanbanError::Invalid("Invalid source range".into()));
                }
                let _guard = self.storage.lock()?;
                let mut book = load(&store)?;
                let mut repeated = 0;
                let mut ranges = book
                    .reads
                    .iter()
                    .filter(|r| {
                        r.agent == id
                            && r.file == file
                            && r.hash == hash
                            && r.start <= end
                            && r.end >= start
                    })
                    .map(|r| (r.start, r.end))
                    .collect::<Vec<_>>();
                ranges.sort_unstable();
                let mut ranges = ranges.into_iter().peekable();
                let mut covered = 0;
                for (n, line) in text.lines().enumerate().take(end).skip(start - 1) {
                    while let Some((_, last)) = ranges.next_if(|(first, _)| *first <= n + 1) {
                        covered = covered.max(last);
                    }
                    if covered > n {
                        repeated += 1;
                        if !repeat {
                            continue;
                        }
                    }
                    writeln!(out, "{}: {line}", n + 1).unwrap();
                }
                if repeated > 0 {
                    writeln!(
                        out,
                        "{repeated} previously read lines (same version; --repeat shows all)"
                    )
                    .unwrap();
                }
                book.reads.push(Reading {
                    agent: id.into(),
                    file,
                    hash,
                    start,
                    end,
                    repeated,
                });
                return save(&store, &book).map(|()| out);
            }
            Query::Map {
                file: Some(file),
                fact: Some(fact),
            } => {
                let (file, hash, _) = source(&root, file)?;
                Note {
                    agent: id.into(),
                    file,
                    hash,
                    fact: fact.into(),
                }
            }
            Query::Map { file, fact: None } => {
                let book = load(&store)?;
                let mut versions = std::collections::HashMap::new();
                for note in &book.notes {
                    if file.is_some_and(|f| f != note.file) {
                        continue;
                    }
                    let current = versions
                        .entry(&note.file)
                        .or_insert_with(|| source(&root, &note.file).ok().map(|(_, hash, _)| hash));
                    if current.as_ref() == Some(&note.hash) {
                        writeln!(out, "{} {}: {}", note.agent, note.file, note.fact).unwrap();
                    } else {
                        writeln!(out, "{} {}: STALE", note.agent, note.file).unwrap();
                    }
                }
                return Ok(out);
            }
            _ => return Err(KanbanError::Invalid("Specify a file for --note".into())),
        };
        let _guard = self.storage.lock()?;
        let mut book = load(&store)?;
        book.notes.push(update);
        save(&store, &book)?;
        Ok(out)
    }
}

fn save(file: &Path, book: &Notebook) -> Result<()> {
    fs::create_dir_all(file.parent().unwrap())?;
    atomic_write_text(file, &serde_yaml_ng::to_string(book)?)
}

pub(crate) fn read_counts(project: &Path, parent: &Task) -> Result<(usize, usize)> {
    let book = load(&path(project, parent))?;
    Ok((
        book.reads.len(),
        book.reads.iter().map(|r| r.repeated).sum(),
    ))
}

pub(crate) fn phase(task: &Task) -> &'static str {
    child_phase(&task.title, task.permission() == Some("readonly"))
}

pub(crate) fn child_phase(title: &str, readonly: bool) -> &'static str {
    let title = title.to_lowercase();
    if title.starts_with("review") || title.starts_with("ревью") {
        "review"
    } else if title.starts_with("fix") || title.starts_with("исправ") {
        "fix"
    } else if readonly || title.starts_with("investigat") {
        "investigation"
    } else {
        "implementation"
    }
}

pub(crate) fn review_report(project: &Path, children: &[Task]) -> Result<String> {
    use super::models::{MessageKind, MessageRole};
    let threads = super::thread::ThreadManager::new(project)?;
    let mut ordered = Vec::new();
    for child in children {
        for msg in threads.load(&child.id)?.messages {
            if msg.created_at >= child.created_at
                && msg.role == MessageRole::Agent
                && msg.kind == MessageKind::Context
                && (child.sub_summary.as_deref() == Some(msg.body.as_str())
                    || msg.body.lines().any(|line| line.starts_with("Finding:")))
            {
                ordered.push((msg.created_at, child, msg.body));
            }
        }
    }
    ordered.sort_by_key(|entry| entry.0);
    let mut out = String::new();
    let mut seen = std::collections::HashSet::new();
    let mut repeated = 0;
    for (_, t, summary) in &ordered {
        if phase(t) == "review" {
            writeln!(
                out,
                "{} seed={} {:.120}",
                t.id,
                t.seed_commit.as_deref().unwrap_or("unknown"),
                summary.lines().next().unwrap_or_default()
            )
            .unwrap();
        }
        for line in summary.lines() {
            let mut fields = line.split_whitespace();
            if let (
                Some("Finding:"),
                Some(key),
                Some(state @ ("OPEN" | "FIXED" | "VERIFIED" | "REOPENED")),
            ) = (fields.next(), fields.next(), fields.next())
            {
                if matches!(state, "OPEN" | "REOPENED") && !seen.insert(key) {
                    repeated += 1;
                }
                writeln!(out, "{} {line}", t.id).unwrap();
            }
        }
    }
    if !out.is_empty() {
        writeln!(out, "Findings: unique={} repeated={repeated}", seen.len()).unwrap();
    }
    Ok(out)
}

pub(crate) fn wave_report(
    children: &[Task],
    fresh: &std::collections::HashMap<&str, i64>,
) -> String {
    let mut sorted: Vec<_> = children.iter().collect();
    sorted.sort_by_key(|t| t.created_at);
    let mut out = String::new();
    let mut roles = std::collections::BTreeMap::new();
    let mut wave = 0;
    let mut fixes = 0;
    let mut fixing = false;
    let mut rest = sorted.as_slice();
    while let Some(first) = rest.first() {
        wave += 1;
        let mut until = first.completed_at;
        let mut count = 0;
        let mut tokens = 0;
        for t in rest {
            if count != 0 && until.is_some_and(|end| t.created_at > end) {
                break;
            }
            until = until.zip(t.completed_at).map(|(a, b)| a.max(b));
            count += 1;
            let input = fresh[t.id.as_str()];
            tokens += input;
            let role = phase(t);
            let entry = roles.entry(role).or_insert((0usize, 0i64));
            entry.0 += 1;
            entry.1 += input;
            if role == "fix" {
                fixing = true;
            }
            if role == "review" && fixing {
                fixes += 1;
                fixing = false;
            }
        }
        let duration = until.map_or_else(
            || "live".into(),
            |end| (end - first.created_at).num_seconds().to_string(),
        );
        let mut ends = rest[..count]
            .iter()
            .filter_map(|t| t.completed_at)
            .collect::<Vec<_>>();
        ends.sort_unstable();
        let tail = match ends.as_slice() {
            [.., a, b] if until.is_some() => (*b - *a).num_seconds().to_string(),
            _ => "-".into(),
        };
        writeln!(out,"Wave {wave}: first={} children={count} fresh={tokens} wall_s={duration} last_alone_s={tail}",first.id).unwrap();
        rest = &rest[count..];
    }
    let reviews = roles.get("review").map_or(0, |r| r.0);
    for (role, (count, tokens)) in roles {
        writeln!(out, "{role}: children={count} fresh={tokens}").unwrap();
    }
    writeln!(
        out,
        "Additional reviews={} fix→review={fixes}",
        reviews.saturating_sub(1)
    )
    .unwrap();
    out
}

/// Count tool payloads only once, not the copies replayed in agent_end.
pub(crate) fn tool_bytes(
    project: &Path,
    sessions: &std::collections::HashSet<String>,
) -> Result<String> {
    use std::io::{BufRead, BufReader};
    let mut totals = std::collections::BTreeMap::<String, usize>::new();
    let mut missing = 0;
    let mut malformed = 0;
    for session in sessions {
        if super::session::SessionManager::validate_session_id(session).is_err() {
            missing += 1;
            continue;
        }
        let path = project
            .join(".kanban/logs")
            .join(format!("{session}.transcript.jsonl"));
        let file = match fs::File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                missing += 1;
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        let mut reader = BufReader::new(file);
        let mut raw = String::new();
        loop {
            raw.clear();
            if reader.read_line(&mut raw)? == 0 {
                break;
            }
            if !raw.contains("tool_execution_end") {
                continue;
            }
            let Ok(event) = serde_json::from_str::<serde_json::Value>(&raw) else {
                malformed += 1;
                continue;
            };
            if event["type"] != "tool_execution_end" {
                continue;
            }
            if let (Some(name), Some(parts)) = (
                event["toolName"].as_str(),
                event["result"]["content"].as_array(),
            ) {
                *totals.entry(name.into()).or_default() += parts
                    .iter()
                    .filter_map(|p| p["text"].as_str())
                    .map(str::len)
                    .sum::<usize>();
            }
        }
    }
    Ok(format!(
        "Tool text bytes (tool_execution_end): {totals:?} missing={missing} malformed={malformed}\n"
    ))
}
