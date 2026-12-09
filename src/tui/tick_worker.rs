//! Board reads and telemetry never hold the input/render thread hostage.
//! The UI owns scheduling (one request in flight); this thread owns its caches.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use chrono::NaiveDateTime;

use super::app::BoardSnapshot;
use super::diag::PhaseTimer;
use super::event::AppEvent;
use crate::core::models::{SubState, Task};
use crate::core::operations::{Operations, OperationsSeed};
use crate::core::session::SessionState;
use crate::core::stats::{self, EventsStamp, TaskAnalytics};
use crate::core::storage::BoardStamps;
use crate::core::task_diff::TaskDiff;
use crate::core::telemetry::{self, SessionProgress, TokenBreakdown};

pub(super) struct LiveTask {
    id: String,
    session: String,
    backend: String,
    created_at: NaiveDateTime,
}

pub(super) fn live_tasks(board: &BoardSnapshot) -> Vec<LiveTask> {
    let mut live: Vec<LiveTask> = board
        .columns
        .iter()
        .flat_map(|column| &column.tasks)
        .filter_map(|task| {
            if !matches!(
                board.session_states.get(&task.id),
                Some(SessionState::Live | SessionState::Waiting)
            ) {
                return None;
            }
            Some(LiveTask {
                id: task.id.clone(),
                session: task.session.clone()?,
                backend: task
                    .agent_backend
                    .clone()
                    .unwrap_or_else(|| "claude".into()),
                created_at: task.created_at,
            })
        })
        .collect();
    // Live subagent sessions too: the parent detail's subagent rows show the
    // live run's tokens, which no stats event carries until the run closes.
    live.extend(board.subagents.values().flatten().filter_map(|sub| {
        if sub.sub_state != Some(SubState::Running) || sub.restart_at.is_some() {
            return None;
        }
        if !matches!(
            board.sub_runs.get(&sub.id).and_then(|run| run.state),
            Some(SessionState::Live | SessionState::Waiting)
        ) {
            return None;
        }
        Some(LiveTask {
            id: sub.id.clone(),
            session: sub.session.clone()?,
            backend: sub.agent_backend.clone().unwrap_or_else(|| "claude".into()),
            created_at: sub.created_at,
        })
    }));
    live
}

pub(super) struct TickRequest {
    pub generation: u64,
    pub main_stamps: BoardStamps,
    #[cfg(test)]
    pub before_read: Option<(mpsc::Receiver<()>, Sender<()>)>,
    /// The global config changed: reload even if the board stamps match.
    pub global_changed: bool,
    pub live: Vec<LiveTask>,
    /// The task whose detail is open: its diff is (re)computed here.
    pub diff_task: Option<(u64, Task)>,
}

pub(super) struct FileViewed {
    pub generation: u64,
    pub task_id: String,
    pub path: String,
    pub fingerprint: String,
}

impl FileViewed {
    pub fn save(&self, ops: &Operations) -> String {
        match ops.toggle_file_viewed(&self.task_id, &self.path, &self.fingerprint) {
            Ok(Some(task)) if task.viewed_files.contains_key(&self.path) => {
                "Marked file viewed".into()
            }
            Ok(Some(_)) => "Marked file unviewed".into(),
            Ok(None) => "Could not update the mark: file or task changed".into(),
            Err(err) => format!("Could not update the mark: {err}"),
        }
    }
}

#[derive(Debug)]
pub struct TickResult {
    pub(super) worker_id: u64,
    pub(super) path: PathBuf,
    pub(super) tasks_changed: bool,
    pub(super) generation: u64,
    pub(super) board: Option<BoardSnapshot>,
    pub(super) progress: HashMap<String, SessionProgress>,
    pub(super) tokens: HashMap<String, TokenBreakdown>,
    /// The open detail's diff and the detail generation it was requested for.
    pub(super) diff: Option<(u64, Option<TaskDiff>)>,
    pub(super) error: Option<String>,
}

/// A task's worktree changes without any board stamp moving, so the diff is
/// re-read at most this often while its detail stays open.
const DIFF_REFRESH: Duration = Duration::from_secs(5);

/// The last computed diff: reused while the task is unchanged and the result
/// is fresher than [`DIFF_REFRESH`].
#[derive(Default)]
pub(super) struct DiffCache {
    entry: Option<(Task, Instant, Option<TaskDiff>)>,
}

impl DiffCache {
    pub(super) fn get(&mut self, ops: &Operations, task: &Task) -> Option<TaskDiff> {
        if let Some((cached, at, diff)) = &self.entry
            && cached == task
            && at.elapsed() < DIFF_REFRESH
        {
            return diff.clone();
        }
        let diff = ops.task_diff(task);
        self.entry = Some((task.clone(), Instant::now(), diff.clone()));
        diff
    }
}

#[derive(Default)]
pub(super) struct ProgressCache {
    analytics: HashMap<String, (EventsStamp, NaiveDateTime, TaskAnalytics)>,
}

impl ProgressCache {
    pub(super) fn refresh(
        &mut self,
        root: &Path,
        live: &[LiveTask],
    ) -> (
        HashMap<String, SessionProgress>,
        HashMap<String, TokenBreakdown>,
    ) {
        let mut timer = PhaseTimer::new("session progress");
        let stamp = stats::events_stamp(root);
        let missing: Vec<_> = live
            .iter()
            .filter(|task| {
                !self
                    .analytics
                    .get(&task.id)
                    .is_some_and(|(cached, since, _)| *cached == stamp && *since == task.created_at)
            })
            .map(|task| (task.id.clone(), task.created_at))
            .collect();
        let mut loaded = stats::tasks_analytics(root, &missing);
        timer.mark("task_analytics");
        let mut fresh = HashMap::with_capacity(live.len());
        let mut progress = HashMap::new();
        let mut tokens = HashMap::new();
        for task in live {
            let found = telemetry::read_session_progress(root, &task.session, &task.backend);
            let analytics = loaded
                .remove(&task.id)
                .or_else(|| {
                    self.analytics
                        .remove(&task.id)
                        .map(|(_, _, analytics)| analytics)
                })
                .unwrap_or_default();
            let total = analytics.tokens_with_live(Some(&task.session), found.breakdown.as_ref());
            if !total.is_empty() {
                tokens.insert(task.id.clone(), total);
            }
            fresh.insert(task.id.clone(), (stamp, task.created_at, analytics));
            if found.has_data() {
                progress.insert(task.id.clone(), found);
            }
        }
        timer.mark("read_session_progress");
        self.analytics = fresh;
        (progress, tokens)
    }
}

pub(super) struct TickWorker {
    pub id: u64,
    tx: Sender<Work>,
    handle: JoinHandle<()>,
}

enum Work {
    Refresh(Box<TickRequest>),
    FileViewed(FileViewed),
}

impl TickWorker {
    pub fn spawn(seed: OperationsSeed, wake: Sender<AppEvent>) -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        let handle = thread::spawn(move || {
            let ops = seed.build();
            let mut mirror = None;
            let mut cache = ProgressCache::default();
            let mut diffs = DiffCache::default();
            while let Ok(work) = rx.recv() {
                let event = match work {
                    Work::Refresh(request) => {
                        #[cfg(test)]
                        if let Some((gate, entered)) = &request.before_read {
                            let _ = entered.send(());
                            let _ = gate.recv();
                        }
                        let result =
                            refresh(&ops, id, *request, &mut mirror, &mut cache, &mut diffs);
                        AppEvent::TickReady(Box::new(result))
                    }
                    Work::FileViewed(mark) => {
                        let status = mark.save(&ops);
                        diffs = DiffCache::default();
                        AppEvent::FileViewedReady {
                            worker_id: id,
                            generation: mark.generation,
                            status,
                        }
                    }
                };
                if wake.send(event).is_err() {
                    break;
                }
            }
        });
        Self { id, tx, handle }
    }

    pub fn finished(&self) -> bool {
        self.handle.is_finished()
    }

    pub fn request(&self, request: TickRequest) -> bool {
        self.tx.send(Work::Refresh(Box::new(request))).is_ok()
    }

    pub fn set_file_viewed(&self, mark: FileViewed) -> bool {
        self.tx.send(Work::FileViewed(mark)).is_ok()
    }
}

// Dropping the sender lets the worker finish its queued requests.
// Never join on project switch: a slow filesystem must not freeze navigation.
fn refresh(
    ops: &Operations,
    worker_id: u64,
    request: TickRequest,
    mirror: &mut Option<BoardSnapshot>,
    cache: &mut ProgressCache,
    diffs: &mut DiffCache,
) -> TickResult {
    let mut timer = PhaseTimer::new("tick worker");
    let stamps = ops.storage.board_stamps();
    timer.mark("stamps");
    let loaded = (|| -> crate::core::error::Result<()> {
        if request.global_changed
            || mirror
                .as_ref()
                .is_none_or(|board| board.stamps.tasks != stamps.tasks)
        {
            ops.config.load_fresh()?;
            *mirror = Some(BoardSnapshot::load_reusing(ops, mirror.as_ref())?);
        } else if let Some(board) = mirror.as_mut()
            && board.stamps != stamps
        {
            board.refresh_sidecars(ops, stamps)?;
        }
        Ok(())
    })();
    timer.mark("snapshot");
    let (progress, tokens) = cache.refresh(ops.data_root(), &request.live);
    timer.mark("progress");
    let diff = request
        .diff_task
        .as_ref()
        .map(|(generation, task)| (*generation, diffs.get(ops, task)));
    timer.mark("diff");
    let board = if loaded.is_ok() {
        mirror
            .as_ref()
            .filter(|board| request.global_changed || board.stamps != request.main_stamps)
            .cloned()
    } else {
        None
    };
    TickResult {
        worker_id,
        path: ops.data_root().to_path_buf(),
        generation: request.generation,
        tasks_changed: request.global_changed || stamps.tasks != request.main_stamps.tasks,
        board,
        progress,
        tokens,
        diff,
        error: loaded.err().map(|error| error.to_string()),
    }
}
