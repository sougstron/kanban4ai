//! Agent work-context for a task.
//!
//! Context lives in the task's sidecar thread as `MessageKind::Context`
//! messages (a sibling of questions and suggestions), keeping the task
//! `description` the user-authored task only. Legacy boards that embedded a
//! `## Context` heading in the description (or spilled it to
//! `.kanban/context/<task>.md`) are still read for back-compat, but new
//! context is never written there.

use std::fs;
use std::path::{Path, PathBuf};

use crate::core::error::Result;
use crate::core::models::{Message, MessageKind, MessageRole, MessageStatus};
use crate::core::storage::Storage;
use crate::core::thread::ThreadManager;
use crate::core::timefmt;

pub struct ContextManager {
    pub project_path: PathBuf,
    pub context_dir: PathBuf,
}

pub fn role_for_source(source: &str) -> MessageRole {
    match source.trim().to_lowercase().as_str() {
        "user" | "human" => MessageRole::Human,
        "system" => MessageRole::System,
        _ => MessageRole::Agent,
    }
}

impl ContextManager {
    pub fn new(project_path: impl AsRef<Path>) -> Self {
        let project_path = project_path.as_ref().to_path_buf();
        let context_dir = project_path.join(".kanban").join("context");
        ContextManager {
            project_path,
            context_dir,
        }
    }

    fn context_file(&self, task_id: &str) -> PathBuf {
        self.context_dir.join(format!("{task_id}.md"))
    }

    fn thread_manager(&self) -> Result<ThreadManager> {
        ThreadManager::new(&self.project_path)
    }

    fn format_entry(message: &Message) -> String {
        let author = message
            .author
            .clone()
            .unwrap_or_else(|| message.role.as_str().to_string());
        format!(
            "## Context Entry - {} ({})\n{}\n",
            timefmt::format(&message.created_at),
            author,
            message.body
        )
    }

    /// Post a `context` thread message and refresh the task's `context_size`.
    pub fn append_context(
        &self,
        task_id: &str,
        text: &str,
        source: &str,
        storage: &Storage,
    ) -> Result<()> {
        self.append_context_with_session(task_id, text, source, None, storage)
    }

    /// Post a `context` thread message with optional caller session provenance.
    /// A session-specific origin is accepted only while that session still owns
    /// the task, preventing a revoked agent from being attributed to its successor.
    pub fn append_context_with_session(
        &self,
        task_id: &str,
        text: &str,
        source: &str,
        session_id: Option<&str>,
        storage: &Storage,
    ) -> Result<()> {
        let _guard = storage.lock()?;
        let role = role_for_source(source);
        let task = storage.load_task(task_id)?;
        let origin = match role {
            MessageRole::Agent => session_id
                .filter(|session_id| {
                    task.as_ref().and_then(|task| task.session.as_deref()) == Some(*session_id)
                })
                .map(|session_id| format!("agent:{session_id}"))
                .or_else(|| Some("agent".to_string())),
            MessageRole::Human => Some("human".to_string()),
            MessageRole::System => Some("kanban".to_string()),
        };
        self.thread_manager()?.post_with_origin(
            task_id,
            role,
            MessageKind::Context,
            text.trim_matches('\n'),
            None,
            vec![],
            Some(source.to_string()),
            origin,
        )?;

        if let Some(mut task) = task {
            let context = self.gather_context(task_id, Some(&task))?;
            task.context_file = None;
            task.context_size = context.len() as u64;
            task.updated_at = timefmt::now();
            storage.save_task(&task)?;
        }
        Ok(())
    }

    fn gather_context(
        &self,
        task_id: &str,
        task: Option<&crate::core::models::Task>,
    ) -> Result<String> {
        let mut parts: Vec<String> = Vec::new();

        // Live context lives in the thread as CONTEXT messages. Rejected
        // messages are quarantined: they stay in the thread for audit but are
        // never fed back into the supply chain.
        for message in self
            .thread_manager()?
            .messages_of_kind(task_id, MessageKind::Context)?
            .into_iter()
            .filter(|message| message.status != MessageStatus::Rejected)
        {
            parts.push(Self::format_entry(&message));
        }

        // Back-compat: external spill file from older boards.
        let context_file = self.context_file(task_id);
        if context_file.exists()
            && let Ok(legacy) = fs::read_to_string(&context_file)
        {
            let legacy = legacy.trim();
            if !legacy.is_empty() {
                parts.push(legacy.to_string());
            }
        }

        // Back-compat: '## Context' heading embedded in the description.
        if let Some(task) = task
            && let Some(start) = task.description.find("## Context")
        {
            let legacy = task.description[start..].trim();
            if !legacy.is_empty() {
                parts.push(legacy.to_string());
            }
        }

        Ok(parts.join("\n").trim().to_string())
    }

    pub fn get_context(&self, task_id: &str, storage: &Storage) -> Result<String> {
        let task = storage.load_task(task_id)?;
        self.gather_context(task_id, task.as_ref())
    }

    pub fn get_context_summary(
        &self,
        task_id: &str,
        max_length: usize,
        storage: &Storage,
    ) -> Result<String> {
        let context = self.get_context(task_id, storage)?;
        if context.chars().count() > max_length {
            let truncated: String = context.chars().take(max_length).collect();
            Ok(format!("{truncated}\n... (context truncated)"))
        } else {
            Ok(context)
        }
    }

    /// Remove all recorded context (thread messages, legacy spill file, legacy
    /// description block) and zero the task's context counters.
    pub fn clear_context(&self, task_id: &str, storage: &Storage) -> Result<()> {
        self.thread_manager()?
            .remove_kind(task_id, MessageKind::Context)?;

        let context_file = self.context_file(task_id);
        if context_file.exists() {
            let _ = fs::remove_file(&context_file);
        }

        let _guard = storage.lock()?;
        if let Some(mut task) = storage.load_task(task_id)? {
            if let Some(pos) = task.description.find("## Context") {
                task.description = task.description[..pos].trim_end().to_string();
            }
            task.context_file = None;
            task.context_size = 0;
            task.updated_at = timefmt::now();
            storage.save_task(&task)?;
        }
        Ok(())
    }
}

/// One dependency's result, newest first and truncated to `budget` characters.
/// Newest first because the last thing a task recorded is its conclusion; the
/// earlier entries are the road to it and are the right thing to lose.
///
/// The harvested whole-session reply (`author: agent-reply`) is skipped when
/// the run also posted explicit `kanban context` entries — the same rule
/// the prompt builder applies to a task's own thread. A reply is chat
/// prose addressed to the human: several kilobytes of tables and pleasantries
/// that, being the newest message, would spend the entire budget and evict
/// the deliberately compact progress notes the digest exists to carry.
///
/// A `sub wait` wake note (`author: kanban`, body starting with
/// [`SUBAGENT_WAKE_PREFIX`]) is skipped the same way: it is a roster, and
/// being the newest context message it would spend the whole upstream budget
/// and evict the conclusion the digest exists to carry.
pub const SUBAGENT_WAKE_PREFIX: &str = "Subagents finished:";

/// Board wake note, not a task result. Human context that happens to share
/// the prefix is kept: only kanban-authored notes match.
pub fn is_kanban_subagent_wake(author: Option<&str>, body: &str) -> bool {
    author == Some("kanban") && body.trim_start().starts_with(SUBAGENT_WAKE_PREFIX)
}

/// Only the newest recorded context entry: the conclusion a settled
/// (review/done) upstream reached. Its fix-and-review history is the road
/// there, and the road is what a downstream node never needs.
pub fn result_digest_latest(
    threads: &ThreadManager,
    task_id: &str,
    budget: usize,
) -> Result<String> {
    result_digest_bounded(threads, task_id, budget, 1)
}

pub fn result_digest(threads: &ThreadManager, task_id: &str, budget: usize) -> Result<String> {
    result_digest_bounded(threads, task_id, budget, usize::MAX)
}

fn result_digest_bounded(
    threads: &ThreadManager,
    task_id: &str,
    budget: usize,
    max_messages: usize,
) -> Result<String> {
    let thread = threads.load(task_id)?;
    let has_agent_context = thread.messages.iter().any(|message| {
        message.kind == MessageKind::Context
            && message.status != MessageStatus::Rejected
            && message.author.as_deref() == Some("agent")
    });
    let mut kept: Vec<String> = Vec::new();
    let mut used = 0usize;
    for message in thread
        .messages
        .iter()
        .rev()
        .filter(|message| message.kind == MessageKind::Context)
        .filter(|message| message.status != MessageStatus::Rejected)
        .filter(|message| !(has_agent_context && message.author.as_deref() == Some("agent-reply")))
        .filter(|message| !is_kanban_subagent_wake(message.author.as_deref(), &message.body))
    {
        let body = crate::core::compaction::compact_text(message.body.trim());
        if body.is_empty() {
            continue;
        }
        if kept.len() >= max_messages {
            break;
        }
        let remaining = budget.saturating_sub(used);
        if remaining == 0 {
            kept.push("…(earlier upstream context omitted)".to_string());
            break;
        }
        let body = if body.chars().count() > remaining {
            let truncated: String = body.chars().take(remaining).collect();
            format!("{truncated}…")
        } else {
            body
        };
        used += body.chars().count();
        kept.push(body);
    }
    kept.reverse();
    Ok(kept.join("\n"))
}
