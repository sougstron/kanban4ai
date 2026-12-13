//! Agent session tracking (`.kanban/sessions/<id>.yaml`): linking sessions to
//! tasks, heartbeats, and crash detection via heartbeat timeout.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use chrono::NaiveDateTime;
use regex::Regex;

use crate::agent::resolve_launch_settings;
use crate::core::config::Config;
use crate::core::error::{KanbanError, Result};
use crate::core::limit_share;
use crate::core::limits;
use crate::core::models::{MessageKind, MessageRole, Role, Session, SessionStatus, Task};
use crate::core::stats;
use crate::core::storage::{Storage, atomic_write_text};
use crate::core::telemetry;
use crate::core::thread::ThreadManager;
use crate::core::timefmt;

/// Seconds between the launch wrapper's background heartbeats, derived from
/// the board's `session_heartbeat_timeout` so a live process is never marked
/// crashed while it works without calling heartbeat itself.
pub fn heartbeat_interval_secs(heartbeat_timeout: i64) -> i64 {
    (heartbeat_timeout / 3).clamp(10, 600)
}

/// Display liveness of a session, computed from its record and heartbeat age.
/// Unlike `SessionStatus` this never requires mutating the session file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    Live,
    /// The agent declared a wait (`kanban waiting`) whose deadline has not
    /// passed yet; the session counts as alive even without heartbeats.
    Waiting,
    Crashed,
}

fn state_of(
    session: &Session,
    heartbeat_timeout: i64,
    now: &chrono::NaiveDateTime,
) -> SessionState {
    if session.status != SessionStatus::Active {
        return SessionState::Crashed;
    }
    if session.wait_pending(now) {
        return SessionState::Waiting;
    }
    if (*now - session.last_seen).num_seconds() <= heartbeat_timeout {
        SessionState::Live
    } else {
        SessionState::Crashed
    }
}

pub struct SessionManager {
    pub project_path: PathBuf,
    pub sessions_dir: PathBuf,
}

impl SessionManager {
    pub fn new(project_path: impl AsRef<Path>) -> Self {
        let project_path = project_path.as_ref().to_path_buf();
        let sessions_dir = project_path.join(".kanban").join("sessions");
        SessionManager {
            project_path,
            sessions_dir,
        }
    }

    fn session_file(&self, session_id: &str) -> PathBuf {
        self.sessions_dir.join(format!("{session_id}.yaml"))
    }

    pub fn validate_session_id(session_id: &str) -> Result<()> {
        let valid = !session_id.is_empty()
            && session_id.len() <= 128
            && session_id
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
            && !session_id.contains("..");
        if valid {
            Ok(())
        } else {
            Err(KanbanError::Invalid(format!(
                "Invalid session id: {session_id}"
            )))
        }
    }

    pub fn link_session(&self, task_id: &str, session_id: &str) -> Result<Session> {
        self.link(Session::new(session_id, task_id))
    }

    pub fn link_named_session(
        &self,
        task_id: &str,
        session_id: &str,
        name: &str,
    ) -> Result<Session> {
        self.link(Session::named(session_id, task_id, name))
    }

    pub(crate) fn link_revert_session(
        &self,
        task_id: &str,
        session_id: &str,
        name: &str,
    ) -> Result<Session> {
        let mut session = Session::named(session_id, task_id, name);
        session.revert = true;
        self.link(session)
    }

    fn link(&self, session: Session) -> Result<Session> {
        Self::validate_session_id(&session.id)?;
        self.save_session(&session)?;
        self.record_stats_running_start(&session.task_id, &session.id);
        Ok(session)
    }

    /// Every session start is a `Running` phase beginning, whatever role it
    /// runs as (executor/designer/reviewer) or path claimed it (dispatcher,
    /// direct launch, revoke). Tags come off the task's current launch fields
    /// — best effort: a task that vanished between the caller's own lookup
    /// and this one just yields untagged stats instead of failing the launch.
    ///
    /// Also opens the session's token-sample curve at zero for the per-task
    /// limit shares (`core::limit_share`).
    fn record_stats_running_start(&self, task_id: &str, session_id: &str) {
        let tags = Storage::new(&self.project_path)
            .load_task(task_id)
            .ok()
            .flatten()
            .map(|task| stats::Tags::from_task(&task))
            .unwrap_or_default();
        stats::record_enter(&self.project_path, task_id, stats::Phase::Running, &tags);
        limit_share::record_sample(&self.project_path, task_id, session_id, 0.0, None, None);
    }

    /// Append one cumulative weighted-token sample for a session of `task`.
    /// The sample is tagged with the provider and role the session runs as
    /// only while the task still points at it: the launch paths link the
    /// session before saving the claimed task, and a closing session's task
    /// may already have moved on to its next phase. The provider follows the
    /// phase's real launch settings (a designer or reviewer bot can differ
    /// from the task's executor).
    fn record_token_sample(&self, task: &Task, session_id: &str, weight: f64) {
        let tags = (task.session.as_deref() == Some(session_id))
            .then(|| {
                let config = Config::new(&self.project_path).load().ok()?;
                let settings = resolve_launch_settings(&config, task).ok()?;
                let provider = limits::provider_for(&settings.backend, settings.model.as_deref())?;
                Some((provider, Role::from_phase(task.run_phase).as_str()))
            })
            .flatten();
        limit_share::record_sample(
            &self.project_path,
            &task.id,
            session_id,
            weight,
            tags.map(|tags| tags.0),
            tags.map(|tags| tags.1),
        );
    }

    /// Sample a live session's tokens on its heartbeat, so the limit shares
    /// can see *when* inside a run the tokens were spent. Skipped while the
    /// session sits in a declared wait or when neither its transcript nor its
    /// log changed since `previous_seen` (the heartbeat before this one).
    pub fn sample_live_tokens(&self, session_id: &str, previous_seen: NaiveDateTime) {
        let Some(session) = self.load_session(session_id) else {
            return;
        };
        if session.status != SessionStatus::Active || session.is_waiting() {
            return;
        }
        let logs = self.project_path.join(".kanban").join("logs");
        let changed = ["transcript.jsonl", "log"].iter().any(|ext| {
            fs::metadata(logs.join(format!("{session_id}.{ext}")))
                .and_then(|meta| meta.modified())
                .is_ok_and(|modified| {
                    chrono::DateTime::<chrono::Local>::from(modified).naive_local() > previous_seen
                })
        });
        if !changed {
            return;
        }
        let Some(task) = Storage::new(&self.project_path)
            .load_task(&session.task_id)
            .ok()
            .flatten()
        else {
            return;
        };
        let backend = task.agent_backend.as_deref().unwrap_or("claude");
        let progress = telemetry::read_session_progress(&self.project_path, session_id, backend);
        if let Some(weight) = limit_share::weigh_progress(&progress) {
            self.record_token_sample(&task, session_id, weight);
        }
    }

    /// End whichever phase a session was actually in when it stopped
    /// (`Waiting` if a declared wait was still pending, `Running` otherwise),
    /// and tally its final tokens. Called from [`Self::close_session`] and
    /// [`Self::crash_session`] before the session record is mutated, so
    /// `session` still carries its pre-close `wait_until`/status.
    ///
    /// Returns the run's tags when its transcript carried no tokens yet, for
    /// the caller to keep on the session as [`Session::pending_usage`].
    fn record_stats_session_end(&self, session: &Session) -> Option<stats::Tags> {
        if session.status != SessionStatus::Active {
            return None; // already ended — never double-record a re-close.
        }
        let phase = if session.is_waiting() {
            stats::Phase::Waiting
        } else {
            stats::Phase::Running
        };
        stats::record_exit(&self.project_path, &session.task_id, phase);

        let task = Storage::new(&self.project_path)
            .load_task(&session.task_id)
            .ok()
            .flatten()?;
        let tags = stats::Tags::from_task(&task);
        if self.record_session_usage(&task, &session.id, &tags) {
            None
        } else {
            Some(tags)
        }
    }

    /// Record a session's token sample and final usage under `tags`. False
    /// when its transcript has no token count (yet).
    fn record_session_usage(&self, task: &Task, session_id: &str, tags: &stats::Tags) -> bool {
        let backend = tags.backend.as_deref().unwrap_or("claude");
        let progress = telemetry::read_session_progress(&self.project_path, session_id, backend);
        if let Some(weight) = limit_share::weigh_progress(&progress) {
            self.record_token_sample(task, session_id, weight);
        }
        let Some(tokens) = progress.tokens else {
            return false;
        };
        stats::record_usage(
            &self.project_path,
            &task.id,
            session_id,
            tokens,
            progress.breakdown.as_ref(),
            tags,
        );
        true
    }

    /// Record the usage a session's close could not see yet. Called once its
    /// agent process has exited and the transcript is final, so the pending
    /// mark is cleared whether or not tokens turned up.
    pub fn settle_pending_usage(&self, session_id: &str) -> Result<()> {
        Self::validate_session_id(session_id)?;
        let storage = Storage::new(&self.project_path);
        let _guard = storage.lock()?;
        let Some(mut session) = self.load_session(session_id) else {
            return Ok(());
        };
        if session.status == SessionStatus::Active {
            return Ok(());
        }
        let Some(tags) = session.pending_usage.take() else {
            return Ok(());
        };
        if let Some(task) = storage.load_task(&session.task_id).ok().flatten() {
            self.record_session_usage(&task, session_id, &tags);
        }
        self.save_session(&session)
    }

    pub fn unlink_session(&self, session_id: &str) {
        if Self::validate_session_id(session_id).is_err() {
            return;
        }
        let _ = fs::remove_file(self.session_file(session_id));
    }

    pub fn get_task_by_session(&self, session_id: &str) -> Option<String> {
        let session = self.load_session(session_id)?;
        if session.status == SessionStatus::Active {
            Some(session.task_id)
        } else {
            None
        }
    }

    pub fn is_session_active(&self, session_id: &str) -> bool {
        matches!(
            self.load_session(session_id),
            Some(session) if session.status == SessionStatus::Active
        )
    }

    pub fn list_sessions(&self) -> Vec<Session> {
        let Ok(entries) = fs::read_dir(&self.sessions_dir) else {
            return Vec::new();
        };
        entries
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|ext| ext == "yaml"))
            .filter_map(|p| self.load_session_from_file(&p))
            .collect()
    }

    pub fn list_active_sessions(&self) -> Vec<Session> {
        self.list_sessions()
            .into_iter()
            .filter(|s| s.status == SessionStatus::Active)
            .collect()
    }

    /// Non-closed sessions with their computed display state: `Live` for an
    /// active session with a fresh heartbeat, `Crashed` for explicitly crashed
    /// ones and actives whose heartbeat went stale. Read-only: unlike
    /// `check_sessions`, nothing is marked crashed on disk.
    pub fn list_sessions_with_state(&self, heartbeat_timeout: i64) -> Vec<(Session, SessionState)> {
        let now = timefmt::now();
        self.list_sessions()
            .into_iter()
            .filter(|s| s.status != SessionStatus::Closed)
            .map(|s| {
                let state = state_of(&s, heartbeat_timeout, &now);
                (s, state)
            })
            .collect()
    }

    /// Display state of one session; `None` for missing or closed sessions.
    pub fn session_state(&self, session_id: &str, heartbeat_timeout: i64) -> Option<SessionState> {
        let session = self.load_session(session_id)?;
        if session.status == SessionStatus::Closed {
            return None;
        }
        Some(state_of(&session, heartbeat_timeout, &timefmt::now()))
    }

    pub fn heartbeat(&self, session_id: &str) -> Result<()> {
        self.heartbeat_seen(session_id).map(|_| ())
    }

    /// [`Self::heartbeat`], returning the `last_seen` it replaced (`None`
    /// when the session does not exist).
    pub fn heartbeat_seen(&self, session_id: &str) -> Result<Option<NaiveDateTime>> {
        Self::validate_session_id(session_id)?;
        let _guard = Storage::new(&self.project_path).lock()?;
        let Some(mut session) = self.load_session(session_id) else {
            return Ok(None);
        };
        let previous = session.last_seen;
        session.last_seen = timefmt::now();
        self.save_session(&session)?;
        Ok(Some(previous))
    }

    /// Record a wait the agent declared: the session stays alive (no crash
    /// detection) until `wait_until` passes. Returns `false` when the session
    /// is missing or not active.
    pub fn set_wait(
        &self,
        session_id: &str,
        wait_until: chrono::NaiveDateTime,
        note: Option<String>,
    ) -> Result<bool> {
        Self::validate_session_id(session_id)?;
        let _guard = Storage::new(&self.project_path).lock()?;
        let Some(mut session) = self.load_session(session_id) else {
            return Ok(false);
        };
        if session.status != SessionStatus::Active {
            return Ok(false);
        }
        // Only a *fresh* wait is a Running→Waiting transition; renewing an
        // already-declared wait (a new ETA before the old one expires) must
        // not re-close a Running span that already ended at the first call.
        let was_waiting = session.is_waiting();
        session.wait_until = Some(wait_until);
        session.wait_trigger = None;
        session.wait_note = note;
        session.wake_reason = None;
        session.wait_for.clear();
        session.wait_exited = false;
        session.last_seen = timefmt::now();
        self.save_session(&session)?;
        if !was_waiting {
            stats::record_exit(&self.project_path, &session.task_id, stats::Phase::Running);
            stats::record_enter(
                &self.project_path,
                &session.task_id,
                stats::Phase::Waiting,
                &stats::Tags::default(),
            );
        }
        Ok(true)
    }

    /// Record a wait with no deadline that ends on `trigger` instead (TASK-594:
    /// `kanban sub wait`). The session stays alive without heartbeats until
    /// the trigger fires; nothing relaunches it on a timer. Returns `false`
    /// when the session is missing or not active.
    pub fn set_trigger_wait(
        &self,
        session_id: &str,
        trigger: crate::core::models::WaitTrigger,
        wait_for: Vec<String>,
        note: Option<String>,
    ) -> Result<bool> {
        Self::validate_session_id(session_id)?;
        let _guard = Storage::new(&self.project_path).lock()?;
        let Some(mut session) = self.load_session(session_id) else {
            return Ok(false);
        };
        if session.status != SessionStatus::Active {
            return Ok(false);
        }
        let was_waiting = session.is_waiting();
        session.wait_until = None;
        session.wait_trigger = Some(trigger);
        session.wait_for = wait_for;
        session.wait_note = note;
        session.wake_reason = None;
        session.wait_exited = false;
        session.last_seen = timefmt::now();
        self.save_session(&session)?;
        if !was_waiting {
            stats::record_exit(&self.project_path, &session.task_id, stats::Phase::Running);
            stats::record_enter(
                &self.project_path,
                &session.task_id,
                stats::Phase::Waiting,
                &stats::Tags::default(),
            );
        }
        Ok(true)
    }

    /// Mark that the agent process exited while its declared wait is still
    /// pending. The session stays active; the deadline relaunch picks it up.
    pub fn mark_wait_exited(&self, session_id: &str) -> Result<()> {
        Self::validate_session_id(session_id)?;
        let _guard = Storage::new(&self.project_path).lock()?;
        if let Some(mut session) = self.load_session(session_id)
            && session.status == SessionStatus::Active
        {
            session.wait_exited = true;
            self.save_session(&session)?;
        }
        Ok(())
    }

    pub fn close_session(&self, session_id: &str) -> Result<()> {
        Self::validate_session_id(session_id)?;
        let _guard = Storage::new(&self.project_path).lock()?;
        if let Some(mut session) = self.load_session(session_id) {
            if let Some(tags) = self.record_stats_session_end(&session) {
                session.pending_usage = Some(tags);
            }
            session.status = SessionStatus::Closed;
            session.ended_at = Some(timefmt::now());
            self.save_session(&session)?;
        }
        Ok(())
    }

    /// Mark an active session crashed and record a system message on its task.
    pub fn crash_session(&self, session_id: &str) -> Result<()> {
        Self::validate_session_id(session_id)?;
        let _guard = Storage::new(&self.project_path).lock()?;
        let Some(mut session) = self.load_session(session_id) else {
            return Ok(());
        };
        if session.status != SessionStatus::Active {
            return Ok(());
        }
        if let Some(tags) = self.record_stats_session_end(&session) {
            session.pending_usage = Some(tags);
        }
        let now = timefmt::now();
        session.status = SessionStatus::Crashed;
        self.save_session(&session)?;
        self.post_stalled_message(&session, &now)?;
        Ok(())
    }

    fn post_stalled_message(&self, session: &Session, when: &chrono::NaiveDateTime) -> Result<()> {
        ThreadManager::new(&self.project_path)?.post(
            &session.task_id,
            MessageRole::System,
            MessageKind::System,
            &format!(
                "Session stalled and was marked crashed.\nSession: {}\nDetected at: {}",
                session.id,
                timefmt::format(when)
            ),
            None,
            vec![],
            Some("kanban".to_string()),
        )?;
        Ok(())
    }

    /// Crash every active session whose heartbeat is older than `timeout`
    /// seconds. Sessions inside a declared, unexpired wait are exempt: the
    /// agent said it is waiting, so a silent heartbeat is not a crash.
    pub fn check_sessions(&self, timeout: i64) -> Result<Vec<Session>> {
        let now = timefmt::now();
        let mut crashed = Vec::new();
        for session in self.list_active_sessions() {
            if session.wait_pending(&now) {
                continue;
            }
            let elapsed = (now - session.last_seen).num_seconds();
            if elapsed > timeout {
                self.crash_session(&session.id)?;
                crashed.push(session);
            }
        }
        Ok(crashed)
    }

    pub fn save_session(&self, session: &Session) -> Result<()> {
        Self::validate_session_id(&session.id)?;
        let _guard = Storage::new(&self.project_path).lock()?;
        fs::create_dir_all(&self.sessions_dir)?;
        atomic_write_text(
            &self.session_file(&session.id),
            timefmt::quote_yaml_timestamp_fields(
                &serde_yaml_ng::to_string(session)?,
                &["started_at", "last_seen", "ended_at", "wait_until"],
            )
            .as_str(),
        )?;
        Ok(())
    }

    pub fn load_session(&self, session_id: &str) -> Option<Session> {
        if Self::validate_session_id(session_id).is_err() {
            return None;
        }
        let file = self.session_file(session_id);
        if !file.exists() {
            return None;
        }
        self.load_session_from_file(&file)
    }

    pub fn load_session_from_file(&self, session_file: &Path) -> Option<Session> {
        let raw = fs::read_to_string(session_file).ok()?;
        serde_yaml_ng::from_str(&raw).ok()
    }
}

/// Approximate token count parsed from the agent's `.kanban/logs/<session>.log`.
///
/// Called on every TUI tick for a live agent whose transcript reports no
/// usage, and agent logs grow without bound, so the scan is incremental: each
/// call reads only the lines appended since the last one (see [`LogTokenScan`]).
pub fn estimate_session_tokens(project_path: &Path, session_id: &str) -> Option<i64> {
    use std::collections::HashMap;
    use std::io::{Read, Seek, SeekFrom};
    use std::sync::Mutex;

    if SessionManager::validate_session_id(session_id).is_err() {
        return None;
    }
    let log_file = project_path
        .join(".kanban")
        .join("logs")
        .join(format!("{session_id}.log"));
    let mut file = fs::File::open(&log_file).ok()?;
    let len = file.metadata().ok()?.len();

    static SCANS: LazyLock<Mutex<HashMap<PathBuf, LogTokenScan>>> = LazyLock::new(Default::default);
    let mut scans = SCANS.lock().unwrap_or_else(|poison| poison.into_inner());
    scans.retain(|path, scan| path == &log_file || scan.used.elapsed() < LOG_SCAN_IDLE);
    let scan = scans.entry(log_file).or_default();
    scan.used = std::time::Instant::now();
    if len < scan.offset {
        // Truncated or replaced: start over.
        *scan = LogTokenScan::default();
    }
    let mut fresh = Vec::new();
    file.seek(SeekFrom::Start(scan.offset)).ok()?;
    file.read_to_end(&mut fresh).ok()?;
    // Whole lines only, so a number still being written is not cut short; the
    // unterminated tail is folded into this answer alone.
    let complete = fresh
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |index| index + 1);
    scan.feed(&String::from_utf8_lossy(&fresh[..complete]));
    scan.offset += complete as u64;
    let mut latest = scan.clone();
    latest.feed(&String::from_utf8_lossy(&fresh[complete..]));
    latest.estimate()
}

/// Entries unread this long are dropped from the [`estimate_session_tokens`] memo.
const LOG_SCAN_IDLE: std::time::Duration = std::time::Duration::from_secs(600);

/// How far one log was scanned and the last capture of each token pattern in
/// it — all a whole-file "last match" scan needs to answer again.
#[derive(Clone)]
struct LogTokenScan {
    offset: u64,
    /// Last capture of `[total, trailing, input, output]`.
    latest: [Option<String>; 4],
    used: std::time::Instant,
}

impl Default for LogTokenScan {
    fn default() -> Self {
        Self {
            offset: 0,
            latest: Default::default(),
            used: std::time::Instant::now(),
        }
    }
}

impl LogTokenScan {
    fn feed(&mut self, text: &str) {
        static PATTERNS: LazyLock<[Regex; 4]> = LazyLock::new(|| {
            [
                r"(?i)(?:total\s+)?tokens(?:\s+used)?\s*[:=]\s*([\d,]+)",
                r"(?i)([\d,]+)\s+(?:total\s+)?tokens\b",
                r"(?i)input\s+tokens\s*[:=]\s*([\d,]+)",
                r"(?i)output\s+tokens\s*[:=]\s*([\d,]+)",
            ]
            .map(|pattern| Regex::new(pattern).expect("valid token pattern"))
        });
        if text.is_empty() {
            return;
        }
        for (latest, pattern) in self.latest.iter_mut().zip(PATTERNS.iter()) {
            if let Some(value) = last_capture(text, pattern) {
                *latest = Some(value);
            }
        }
    }

    /// A total wins over the input/output pair, as in a whole-file scan.
    fn estimate(&self) -> Option<i64> {
        let [total, trailing, input, output] = &self.latest;
        if let Some(value) = total.as_ref().or(trailing.as_ref()) {
            return parse_int(value);
        }
        let input = input.as_deref().and_then(parse_int);
        let output = output.as_deref().and_then(parse_int);
        if input.is_some() || output.is_some() {
            return Some(input.unwrap_or(0) + output.unwrap_or(0));
        }
        None
    }
}

fn last_capture(text: &str, re: &Regex) -> Option<String> {
    re.captures_iter(text)
        .last()
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

fn parse_int(value: &str) -> Option<i64> {
    value.replace(',', "").parse().ok()
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::estimate_session_tokens;

    #[test]
    fn token_estimate_follows_appends_and_rewrites() {
        let dir = tempfile::tempdir().unwrap();
        let logs = dir.path().join(".kanban/logs");
        std::fs::create_dir_all(&logs).unwrap();
        let path = logs.join("ses-scan.log");
        std::fs::write(&path, "tokens used: 1,000\n").unwrap();
        assert_eq!(estimate_session_tokens(dir.path(), "ses-scan"), Some(1000));

        // Appended lines are scanned on top of what was already seen, and an
        // unterminated tail counts until its line completes.
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        writeln!(file, "tokens used: 1,500").unwrap();
        assert_eq!(estimate_session_tokens(dir.path(), "ses-scan"), Some(1500));
        write!(file, "tokens used: 7").unwrap();
        assert_eq!(estimate_session_tokens(dir.path(), "ses-scan"), Some(7));
        writeln!(file, "0").unwrap();
        assert_eq!(estimate_session_tokens(dir.path(), "ses-scan"), Some(70));

        // A truncated log is read again from the start.
        std::fs::write(&path, "output tokens: 3\n").unwrap();
        assert_eq!(estimate_session_tokens(dir.path(), "ses-scan"), Some(3));
    }
}
