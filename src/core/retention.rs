//! Disk retention for per-project transcripts and worktree build caches
//! (`retention:` knob in the global config). Agent transcripts under
//! `.kanban/logs` grow without bound — gigabytes over months of use — and a
//! landed worktree keeps its `target/` forever. This prunes both, at most
//! once a day per project, for tasks whose board life is over (Done or
//! Archive) or whose session record is already gone.
//!
//! Never touches a session marked Active: its transcript is live telemetry.

use std::fs;
use std::time::{Duration, SystemTime};

use crate::core::error::Result;
use crate::core::models::{SessionStatus, TaskStatus};
use crate::core::session::SessionManager;
use crate::core::storage::Storage;
use crate::core::timefmt;

/// How often one project is pruned.
const PRUNE_INTERVAL: Duration = Duration::from_secs(24 * 3600);
/// Marker file holding the last prune time, under `.kanban/`.
const PRUNE_STAMP_FILE: &str = ".logs-pruned-at";

/// Prune this project's transcripts and landed worktree `target/` dirs when
/// the daily stamp has expired. Returns a status line, or `None` when the
/// knob is off, the interval has not elapsed, or nothing was removed.
/// The global config is read through `Config`, so a board whose global config
/// cannot be read keeps the built-in default and stays prunable.
pub fn prune_if_due(project_path: &std::path::Path, days: u32) -> Option<String> {
    if days == 0 {
        return None;
    }
    let stamp = project_path.join(".kanban").join(PRUNE_STAMP_FILE);
    if fs::metadata(&stamp)
        .and_then(|meta| meta.modified())
        .is_ok_and(|modified| modified.elapsed().is_ok_and(|age| age < PRUNE_INTERVAL))
    {
        return None;
    }
    let cutoff = SystemTime::now().checked_sub(Duration::from_secs(u64::from(days) * 24 * 3600))?;
    let removed = match prune(project_path, cutoff) {
        Ok(count) => count,
        Err(err) => return Some(format!("log retention failed: {err}")),
    };
    // Stamp after every real pass, empty or not: the next pass is due a day
    // later either way, and a scan this cheap does not need to repeat.
    let _ = atomic_stamp(&stamp);
    (removed > 0).then(|| {
        format!("retention: removed {removed} transcript/worktree files older than {days}d")
    })
}

/// Files older than `cutoff` whose owning task is closed (Done/Archive), or
/// whose session record is gone. Returns how many paths were removed.
pub fn prune(project_path: &std::path::Path, cutoff: SystemTime) -> Result<usize> {
    let kanban = project_path.join(".kanban");
    let mut removed = 0;
    // Live sessions keep every one of their files.
    let live = live_session_ids(project_path);
    let logs = kanban.join("logs");
    if let Ok(entries) = fs::read_dir(&logs) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() || is_fresher(&path, cutoff) {
                continue;
            }
            let Some(session_id) = session_of_file(&path) else {
                continue;
            };
            if live.contains(&session_id) {
                continue;
            }
            if session_is_closed(project_path, &session_id) && fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        }
    }
    // Landed worktrees keep their sources; only the build cache goes.
    let worktrees = kanban.join("worktrees");
    if let Ok(entries) = fs::read_dir(&worktrees) {
        for entry in entries.flatten() {
            let target = entry.path().join("target");
            if !target.is_dir() || is_fresher(&target, cutoff) {
                continue;
            }
            let Some(task_id) = entry.file_name().into_string().ok() else {
                continue;
            };
            if task_is_closed(project_path, &task_id) && fs::remove_dir_all(&target).is_ok() {
                removed += 1;
            }
        }
    }
    Ok(removed)
}

/// Session ids with an Active session record.
fn live_session_ids(project_path: &std::path::Path) -> Vec<String> {
    let manager = SessionManager::new(project_path);
    let Ok(entries) = fs::read_dir(&manager.sessions_dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let session_id = name.strip_suffix(".yaml")?;
            manager
                .load_session(session_id)
                .filter(|session| session.status == SessionStatus::Active)
                .map(|_| session_id.to_string())
        })
        .collect()
}

/// `ses-…` out of `<session>.<ext>`; anything else is not a transcript.
fn session_of_file(path: &std::path::Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let stem = name.split_once('.')?.0;
    (!stem.is_empty()).then(|| stem.to_string())
}

/// A transcript belongs to a closed task (Done/Archive) or its session record
/// no longer exists — either way nothing reads it anymore.
fn session_is_closed(project_path: &std::path::Path, session_id: &str) -> bool {
    let manager = SessionManager::new(project_path);
    match manager.load_session(session_id) {
        Some(session) => task_is_closed(project_path, &session.task_id),
        None => true,
    }
}

fn task_is_closed(project_path: &std::path::Path, task_id: &str) -> bool {
    Storage::new(project_path)
        .load_task(task_id)
        .ok()
        .flatten()
        .is_some_and(|task| matches!(task.status, TaskStatus::Done | TaskStatus::Archive))
}

fn is_fresher(path: &std::path::Path, cutoff: SystemTime) -> bool {
    fs::metadata(path)
        .and_then(|meta| meta.modified())
        .is_ok_and(|modified| modified > cutoff)
}

/// Every registered project, each at most once a day. `days` comes from the
/// global config; callers that cannot read it simply do not call.
pub fn prune_all_if_due(projects: &[crate::core::project::Project], days: u32) -> Vec<String> {
    projects
        .iter()
        .filter_map(|project| prune_if_due(&project.data_root, days))
        .collect()
}

/// Best-effort stamp write; a failure only means the next pass retries.
fn atomic_stamp(path: &std::path::Path) -> Result<()> {
    crate::core::storage::atomic_write_text(path, &timefmt::format(&timefmt::now()).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_project() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_path_buf();
        std::fs::create_dir_all(root.join(".kanban/logs")).expect("logs dir");
        std::fs::create_dir_all(root.join(".kanban/sessions")).expect("sessions dir");
        (dir, root)
    }

    #[test]
    fn orphan_transcripts_older_than_cutoff_are_removed() {
        let (_dir, root) = temp_project();
        std::fs::write(root.join(".kanban/logs/ses-orphan.log"), "x").expect("write");
        // A cutoff of "now" is newer than the just-written file, so the file
        // counts as expired without touching mtimes by hand.
        let removed = prune(&root, SystemTime::now()).expect("prune");
        assert_eq!(removed, 1);
        assert!(!root.join(".kanban/logs/ses-orphan.log").exists());
    }

    #[test]
    fn files_fresher_than_cutoff_stay() {
        let (_dir, root) = temp_project();
        // One second of slack: same-second mtimes would read as expired.
        let cutoff = SystemTime::now() - Duration::from_secs(1);
        std::fs::write(root.join(".kanban/logs/ses-new.log"), "x").expect("write");
        let removed = prune(&root, cutoff).expect("prune");
        assert_eq!(removed, 0);
        assert!(root.join(".kanban/logs/ses-new.log").exists());
    }
}
