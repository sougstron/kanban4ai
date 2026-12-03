//! Filesystem layer for tasks. The only module that touches `.kanban/tasks/`.
//!
//! Invariants carried over from the Python implementation:
//! - every write is atomic (temp file in the same dir + rename);
//! - a task's status IS the subdirectory it lives in
//!   (`.kanban/tasks/<status>/TASK-NNN.md`), so moving a task moves the file;
//! - any read-modify-write cycle must hold the board-wide lock
//!   (`.kanban/.lock`, flock) so concurrent `kanban` processes cannot
//!   resurrect a moved task as a phantom duplicate.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use fs2::FileExt;

use chrono::NaiveDateTime;

use crate::core::config::Config;
use crate::core::error::{KanbanError, Result};
use crate::core::models::{Task, TaskStatus};
use crate::core::thread::ThreadManager;
use crate::core::timefmt;

/// Split a task document on delimiter lines. Field values can contain `---`.
pub(crate) fn split_task_file(content: &str) -> Option<(&str, &str)> {
    let (opening, content) = content.trim_start().split_once('\n')?;
    if opening.trim_end() != "---" {
        return None;
    }
    let mut offset = 0;
    for line in content.split_inclusive('\n') {
        let next = offset + line.len();
        if line.trim_end() == "---" {
            return Some((&content[..offset], &content[next..]));
        }
        offset = next;
    }
    None
}

/// Atomically replace `path` with `content` (temp file + rename).
pub fn atomic_write_text(path: &Path, content: &str) -> Result<()> {
    if crate::core::sync::capture(path, Some(content))? {
        return Ok(());
    }
    atomic_write_text_raw(path, content)
}

/// Sync metadata bypasses capture to avoid recursive journal writes.
pub(crate) fn atomic_write_text_raw(path: &Path, content: &str) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| KanbanError::Invalid(format!("path has no parent: {}", path.display())))?;
    let mut tmp = tempfile::Builder::new()
        .prefix(".tmp_")
        .tempfile_in(parent)?;
    tmp.write_all(content.as_bytes())?;
    sync_file(tmp.as_file())?;
    tmp.persist(path).map_err(|e| KanbanError::Io(e.error))?;
    sync_dir(parent)?;
    Ok(())
}

thread_local! {
    /// Depth of [`durable`] scopes on this thread.
    static DURABLE: Cell<usize> = const { Cell::new(0) };
}

/// Run `action` with fsync enforced on every local write it makes.
///
/// Local writes skip fsync by default, as 0.7.6 did: temp file + rename is
/// already atomic, and the mainstream Linux filesystems persist these
/// rename/append sequences in order, so a crash loses the last moments of
/// work, never consistency. An fsync on a busy btrfs can wait seconds for a
/// whole transaction commit, and it used to run under the board and sync
/// locks on the UI thread. Durability is paid only where data is
/// acknowledged to another node: remote apply runs in this scope, and the
/// sync worker calls [`flush_store`] before it pushes.
pub(crate) fn durable<T>(action: impl FnOnce() -> T) -> T {
    struct Scope;
    impl Drop for Scope {
        fn drop(&mut self) {
            DURABLE.with(|depth| depth.set(depth.get() - 1));
        }
    }
    DURABLE.with(|depth| depth.set(depth.get() + 1));
    let _scope = Scope;
    action()
}

pub(crate) fn durable_now() -> bool {
    DURABLE.with(Cell::get) > 0
}

/// `File::sync_all` inside a [`durable`] scope, a no-op outside it.
pub(crate) fn sync_file(file: &File) -> std::io::Result<()> {
    if durable_now() {
        file.sync_all()
    } else {
        Ok(())
    }
}

/// `File::sync_data` inside a [`durable`] scope, a no-op outside it.
pub(crate) fn sync_file_data(file: &File) -> std::io::Result<()> {
    if durable_now() {
        file.sync_data()
    } else {
        Ok(())
    }
}

/// Persist a directory's entries inside a [`durable`] scope.
pub(crate) fn sync_dir(dir: &Path) -> std::io::Result<()> {
    if durable_now() {
        File::open(dir)?.sync_all()
    } else {
        Ok(())
    }
}

/// Durability barrier for everything written so far under `root`: one
/// `syncfs` of its filesystem. Called off the UI thread, without board or
/// sync locks, before local operations leave this node.
pub fn flush_store(root: &Path) -> Result<()> {
    use std::os::fd::AsRawFd;
    let dir = File::open(root)?;
    // SAFETY: `dir` owns a valid open descriptor for the whole call.
    if unsafe { libc::syncfs(dir.as_raw_fd()) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

struct LockEntry {
    file: File,
    depth: usize,
}

thread_local! {
    /// Per-thread registry of held board locks, keyed by lock-file path.
    /// Makes the flock reentrant within one thread (nested `lock()` calls in
    /// the same call stack don't deadlock), same as the Python `_BoardLock`.
    static BOARD_LOCKS: RefCell<HashMap<PathBuf, LockEntry>> = RefCell::new(HashMap::new());
}

/// RAII guard for a reentrant flock; released (or de-nested) on drop.
pub struct BoardGuard {
    key: PathBuf,
}

impl Drop for BoardGuard {
    fn drop(&mut self) {
        BOARD_LOCKS.with(|locks| {
            let mut locks = locks.borrow_mut();
            let remove = match locks.get_mut(&self.key) {
                Some(entry) => {
                    entry.depth -= 1;
                    entry.depth == 0
                }
                None => false,
            };
            if remove && let Some(entry) = locks.remove(&self.key) {
                let _ = FileExt::unlock(&entry.file);
            }
        });
    }
}

/// Acquire an exclusive flock on `lock_path` (created if missing; its parent
/// directory must exist). Reentrant within a thread, like the board lock —
/// nested calls for the same file bump a depth counter instead of deadlocking.
pub fn lock_file_reentrant(lock_path: &Path) -> Result<BoardGuard> {
    // Canonicalize the parent so every alias of the same file maps to one key.
    let key = match (lock_path.parent(), lock_path.file_name()) {
        (Some(parent), Some(name)) => parent
            .canonicalize()
            .unwrap_or_else(|_| parent.to_path_buf())
            .join(name),
        _ => lock_path.to_path_buf(),
    };
    BOARD_LOCKS
        .with(|locks| {
            let mut locks = locks.borrow_mut();
            if let Some(entry) = locks.get_mut(&key) {
                entry.depth += 1;
                return Ok(());
            }
            let file = File::create(lock_path)?;
            file.lock_exclusive()?;
            locks.insert(key.clone(), LockEntry { file, depth: 1 });
            Ok(())
        })
        .map(|_: ()| BoardGuard { key })
        .map_err(KanbanError::Io)
}

/// [`lock_file_reentrant`] without waiting: `None` while another thread or
/// process holds the lock. Lets UI-thread readers skip a lock that a
/// background writer holds instead of freezing behind it.
pub fn try_lock_file_reentrant(lock_path: &Path) -> Result<Option<BoardGuard>> {
    let key = match (lock_path.parent(), lock_path.file_name()) {
        (Some(parent), Some(name)) => parent
            .canonicalize()
            .unwrap_or_else(|_| parent.to_path_buf())
            .join(name),
        _ => lock_path.to_path_buf(),
    };
    let taken = BOARD_LOCKS.with(|locks| {
        let mut locks = locks.borrow_mut();
        if let Some(entry) = locks.get_mut(&key) {
            entry.depth += 1;
            return Ok(true);
        }
        let file = File::create(lock_path)?;
        match file.try_lock_exclusive() {
            Ok(()) => {}
            Err(e) if e.kind() == fs2::lock_contended_error().kind() => return Ok(false),
            Err(e) => return Err(e),
        }
        locks.insert(key.clone(), LockEntry { file, depth: 1 });
        Ok(true)
    });
    match taken {
        Ok(true) => Ok(Some(BoardGuard { key })),
        Ok(false) => Ok(None),
        Err(e) => Err(KanbanError::Io(e)),
    }
}

/// Change-detection signature: `(file_count, max_mtime_ns, total_bytes)`.
pub type Fingerprint = (u64, u128, u64);

pub struct Storage {
    pub project_path: PathBuf,
    pub kanban_dir: PathBuf,
    pub tasks_dir: PathBuf,
    pub context_dir: PathBuf,
    pub sessions_dir: PathBuf,
    pub threads_dir: PathBuf,
    pub logs_dir: PathBuf,
    pub provenance_dir: PathBuf,
    pub backups_dir: PathBuf,
    pub assets_dir: PathBuf,
    /// Root of the per-task git worktrees (`.kanban/worktrees/<TASK-ID>`).
    /// Under the data root, never inside work_path, so a worktree can never
    /// be swept into the user's own commits or .gitignore.
    pub worktrees_dir: PathBuf,
}

impl Storage {
    pub fn new(project_path: impl AsRef<Path>) -> Self {
        let project_path = project_path.as_ref().to_path_buf();
        let kanban_dir = project_path.join(".kanban");
        Storage {
            tasks_dir: kanban_dir.join("tasks"),
            context_dir: kanban_dir.join("context"),
            sessions_dir: kanban_dir.join("sessions"),
            threads_dir: kanban_dir.join("threads"),
            logs_dir: kanban_dir.join("logs"),
            provenance_dir: kanban_dir.join("provenance"),
            backups_dir: kanban_dir.join("backups"),
            assets_dir: kanban_dir.join("assets"),
            worktrees_dir: kanban_dir.join("worktrees"),
            kanban_dir,
            project_path,
        }
    }

    /// Acquire the board-wide lock. Wrap any read-modify-write cycle in this
    /// so concurrent `kanban` processes serialize. Reentrant within a thread.
    pub fn lock(&self) -> Result<BoardGuard> {
        fs::create_dir_all(&self.kanban_dir)?;
        lock_file_reentrant(&self.kanban_dir.join(".lock"))
    }

    pub fn init_board(&self) -> Result<()> {
        fs::create_dir_all(&self.kanban_dir)?;
        fs::create_dir_all(&self.tasks_dir)?;
        fs::create_dir_all(&self.context_dir)?;
        fs::create_dir_all(&self.sessions_dir)?;
        fs::create_dir_all(&self.threads_dir)?;
        fs::create_dir_all(&self.logs_dir)?;
        fs::create_dir_all(&self.provenance_dir)?;
        fs::create_dir_all(&self.backups_dir)?;
        fs::create_dir_all(self.assets_dir.join("images"))?;
        fs::create_dir_all(&self.worktrees_dir)?;
        for status in TaskStatus::ALL {
            fs::create_dir_all(self.tasks_dir.join(status.as_str()))?;
        }
        let config = Config::new(&self.project_path);
        if !config.exists() {
            config.init()?;
        }
        Ok(())
    }

    fn status_dirs(&self) -> Vec<PathBuf> {
        let Ok(entries) = fs::read_dir(&self.tasks_dir) else {
            return Vec::new();
        };
        entries
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect()
    }

    fn get_task_path(&self, task_id: &str) -> Option<PathBuf> {
        for status_dir in self.status_dirs() {
            let task_file = status_dir.join(format!("{task_id}.md"));
            if task_file.exists() {
                return Some(task_file);
            }
        }
        None
    }

    pub fn parse_task_file(&self, filepath: &Path) -> Result<Task> {
        let content = fs::read_to_string(filepath)?;
        let (frontmatter, body) = split_task_file(&content)
            .ok_or_else(|| KanbanError::InvalidTaskFile(filepath.to_path_buf()))?;
        let mut task: Task = serde_yaml_ng::from_str(frontmatter)?;
        task.description = body.trim().to_string();
        Ok(task)
    }

    fn write_task_file(&self, filepath: &Path, task: &Task) -> Result<()> {
        let frontmatter = timefmt::quote_yaml_timestamp_fields(
            &serde_yaml_ng::to_string(task)?,
            &[
                "created_at",
                "updated_at",
                "archived_at",
                "completed_at",
                "restart_at",
                "launch_at",
            ],
        );
        let content = format!("---\n{frontmatter}---\n{}\n", task.description);
        atomic_write_text(filepath, &content)
    }

    pub fn create_task(&self, new_task: NewTask) -> Result<Task> {
        self.create_task_in_status(new_task, TaskStatus::Todo)
    }

    pub fn create_task_in_status(&self, new_task: NewTask, status: TaskStatus) -> Result<Task> {
        let _guard = self.lock()?;
        let task_id = self.get_next_id()?;
        self.create_task_with_id(new_task, status, task_id, |_| {})
    }

    /// Create a task with a caller-provided id. The caller must hold the
    /// board lock when the id was allocated.
    pub(crate) fn create_task_with_id(
        &self,
        new_task: NewTask,
        status: TaskStatus,
        task_id: String,
        initialize: impl FnOnce(&mut Task),
    ) -> Result<Task> {
        if self.get_task_path(&task_id).is_some() {
            return Err(KanbanError::Invalid(format!(
                "task id already exists: {task_id}"
            )));
        }
        let mut task = Task::new(task_id.clone(), new_task.title);
        task.runner = new_task.runner;
        task.description = new_task.description;
        task.ai_model = new_task.ai_model;
        task.ai_effort = new_task.ai_effort;
        task.explicit_assignment = new_task.explicit_assignment;
        task.agent_backend = new_task.agent_backend;
        task.agent_name = new_task.agent_name;
        task.interactive = new_task.interactive;
        task.set_permission(new_task.permission);
        task.silence = new_task.silence;
        task.use_designer = new_task.use_designer;
        task.use_promptmax = new_task.use_promptmax;
        task.use_reviewer = new_task.use_reviewer;
        task.use_orchestrator = new_task.use_orchestrator;
        task.chained_to = new_task.chained_to;
        task.launch_at = new_task.launch_at;
        task.depends_on = new_task.depends_on;
        task.needs = new_task.needs;
        task.parent_task = new_task.parent_task;
        task.role_profile = new_task.role_profile;
        task.agent_role = new_task.agent_role;
        task.subagent_model = new_task.subagent_model;
        task.set_status(status, task.created_at);
        if matches!(status, TaskStatus::Review | TaskStatus::Done) {
            task.completed_at = Some(task.created_at);
        }

        initialize(&mut task);
        let filepath = self
            .tasks_dir
            .join(task.status.as_str())
            .join(format!("{task_id}.md"));
        if let Some(parent) = filepath.parent() {
            fs::create_dir_all(parent)?;
        }
        self.write_task_file(&filepath, &task)?;
        let threads = ThreadManager::new(&self.project_path)?;
        // The id is fresh (`max + 1`), so any thread already sitting on it is a
        // leftover of a deleted task; adopting it would show the new task the
        // old task's messages and feed them to its agent.
        threads.discard_thread(&task_id)?;
        threads.initialize_task_thread(&task)?;
        Ok(task)
    }

    /// Allocate the next child id for a parent, preserving the parent's
    /// display id. The caller must hold the board lock through creation.
    pub(crate) fn get_next_subagent_id(&self, parent_id: &str) -> Result<String> {
        let prefix = format!("{parent_id}-");
        if !is_subagent_id(&format!("{prefix}1")) {
            return Err(KanbanError::Invalid(format!(
                "invalid parent task id: {parent_id}"
            )));
        }
        let next = self
            .status_dirs()
            .into_iter()
            .flat_map(|dir| task_files_in(&dir))
            .filter_map(|path| {
                let name = path.file_stem()?.to_str()?;
                name.strip_prefix(&prefix)?.parse::<u64>().ok()
            })
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or_else(|| KanbanError::Invalid("subagent IDs exhausted".into()))?;
        Ok(format!("{parent_id}-{next}"))
    }

    pub fn load_task(&self, task_id: &str) -> Result<Option<Task>> {
        match self.get_task_path(task_id) {
            Some(path) => Ok(Some(self.parse_task_file(&path)?)),
            None => Ok(None),
        }
    }

    pub fn save_task(&self, task: &Task) -> Result<()> {
        let threads = ThreadManager::new(&self.project_path)?;
        let description_unchanged = {
            let _guard = self.lock()?;
            // The thread's task message mirrors the description; when it is
            // unchanged (most saves are status/session/flag updates) there
            // is no need to parse the whole thread to compare it.
            let description_unchanged = threads.stamp(&task.id).is_some()
                && self
                    .get_task_path(&task.id)
                    .and_then(|path| self.parse_task_file(&path).ok())
                    .is_some_and(|old| old.description.trim() == task.description.trim());
            let new_path = self
                .tasks_dir
                .join(task.status.as_str())
                .join(format!("{}.md", task.id));
            if let Some(parent) = new_path.parent() {
                fs::create_dir_all(parent)?;
            }
            // Write the canonical copy first (atomic temp+rename) so the task is
            // never absent from disk, then self-heal by sweeping every status dir
            // and removing any other copy of this id. Under the board lock the
            // sweep can never delete a live concurrent copy.
            self.write_task_file(&new_path, task)?;
            for status_dir in self.status_dirs() {
                let other = status_dir.join(format!("{}.md", task.id));
                if other != new_path && other.exists() {
                    let _ = fs::remove_file(&other);
                }
            }
            description_unchanged
        };
        if !description_unchanged {
            threads.update_task_message(task)?;
        }
        Ok(())
    }

    pub fn delete_task(&self, task_id: &str) -> Result<bool> {
        let _guard = self.lock()?;
        match self.get_task_path(task_id) {
            Some(path) => {
                if crate::core::sync::capture(&path, None)? {
                    return Ok(true);
                }
                fs::remove_file(path)?;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    pub fn task_exists(&self, task_id: &str) -> bool {
        self.get_task_path(task_id).is_some()
    }

    /// max(live, historical) + 1, always local and offline. Synced boards
    /// also count deleted and replicated numbers; a concurrent claim of the
    /// same number on another node is renumbered deterministically by sync.
    /// Caller creation holds this lock through writing the task.
    pub fn get_next_id(&self) -> Result<String> {
        let _guard = self.lock()?;
        let max_num = self
            .max_task_number()
            .max(crate::core::sync::historical_max(self)?);
        let next = max_num
            .checked_add(1)
            .ok_or_else(|| KanbanError::Invalid("task IDs exhausted".into()))?;
        Ok(format!("TASK-{next:03}"))
    }

    fn max_task_number(&self) -> u64 {
        let mut max_num: u64 = 0;
        for status_dir in self.status_dirs() {
            for num in task_numbers_in(&status_dir) {
                max_num = max_num.max(num);
            }
        }
        max_num
    }

    pub fn list_tasks(&self, status: Option<&str>) -> Result<Vec<Task>> {
        let status_dirs = match status {
            Some(status) => vec![self.tasks_dir.join(status)],
            None => self.status_dirs(),
        };
        let mut tasks = Vec::new();
        for status_dir in status_dirs {
            if !status_dir.is_dir() {
                continue;
            }
            for path in task_files_in(&status_dir) {
                if let Ok(task) = self.parse_task_file(&path) {
                    tasks.push(task);
                }
            }
        }
        Ok(tasks)
    }

    /// Every task outside the archive. The archive only grows, so periodic
    /// scans that never act on archived tasks should not parse it.
    pub fn list_unarchived_tasks(&self) -> Result<Vec<Task>> {
        let archive = self.tasks_dir.join(TaskStatus::Archive.as_str());
        let mut tasks = Vec::new();
        for status_dir in self.status_dirs() {
            if status_dir == archive {
                continue;
            }
            for path in task_files_in(&status_dir) {
                if let Ok(task) = self.parse_task_file(&path) {
                    tasks.push(task);
                }
            }
        }
        Ok(tasks)
    }

    pub fn get_all_tasks(&self) -> Result<Vec<Task>> {
        self.list_tasks(None)
    }

    pub fn get_tasks_by_status(&self, status: &str) -> Result<Vec<Task>> {
        self.list_tasks(Some(status))
    }

    pub fn move_task(
        &self,
        task_id: &str,
        target_status: &str,
        is_agent: bool,
    ) -> Result<Option<Task>> {
        let Some(mut task) = self.load_task(task_id)? else {
            return Ok(None);
        };
        let previous_status = task.status;
        let next_status = TaskStatus::from_str(target_status)?;
        let now = timefmt::now();
        task.set_status(next_status, now);
        task.updated_at = now;
        if previous_status != next_status
            && matches!(next_status, TaskStatus::Review | TaskStatus::Done)
        {
            task.completed_at = Some(now);
        }
        // An agent moving a task into Review marks it unseen so the board shows
        // the review notifier until the user opens the detail. A human move
        // always clears it: the user is acting on the task directly.
        if is_agent && previous_status != TaskStatus::Review && next_status == TaskStatus::Review {
            task.review_unseen = true;
        } else if !is_agent {
            task.review_unseen = false;
        }
        self.save_task(&task)?;
        Ok(Some(task))
    }

    /// Cheap change-detection signature `(file_count, max_mtime_ns, total_bytes)`
    /// over every `TASK-*.md`, without parsing YAML. Status dir mtimes are
    /// included so a task moved between columns (rename, count unchanged) is
    /// still detected.
    ///
    /// The total size is part of the signature because mtime alone is not
    /// reliable enough: filesystems differ in timestamp granularity (some
    /// carry only whole seconds), so a write landing inside the same tick as
    /// the previous read would leave the signature unchanged and the TUI
    /// would sit on a stale board. Sizes come from the `stat` already being
    /// made for the mtime, so this costs nothing extra.
    pub fn tasks_fingerprint(&self) -> Fingerprint {
        let mut count: u64 = 0;
        let mut max_mtime: u128 = 0;
        let mut total_size: u64 = 0;
        for status_dir in self.status_dirs() {
            if let Some((mtime, _)) = stat_ns(&status_dir) {
                max_mtime = max_mtime.max(mtime);
            }
            for path in task_files_in(&status_dir) {
                count += 1;
                if let Some((mtime, size)) = stat_ns(&path) {
                    max_mtime = max_mtime.max(mtime);
                    total_size = total_size.saturating_add(size);
                }
            }
        }
        (count, max_mtime, total_size)
    }

    /// Cheap signature for every file source rendered by the TUI. In addition
    /// to tasks, detail and sessions views depend on sidecar thread/session
    /// files, so task-only change detection is not sufficient.
    pub fn tui_fingerprint(&self) -> Fingerprint {
        let (mut count, mut max_mtime, mut total_size) = self.tasks_fingerprint();
        for directory in [&self.threads_dir, &self.sessions_dir] {
            let (dir_count, dir_mtime, dir_size) = dir_fingerprint(directory);
            count += dir_count;
            max_mtime = max_mtime.max(dir_mtime);
            total_size = total_size.saturating_add(dir_size);
        }
        (count, max_mtime, total_size)
    }

    /// The same signature over `sessions/` alone: heartbeats, waits, closes
    /// and crashes all rewrite a session file.
    pub fn sessions_fingerprint(&self) -> Fingerprint {
        let local = dir_fingerprint(&self.sessions_dir);
        let Some(store) = crate::core::sync::store_for_board(&self.project_path) else {
            return local;
        };
        let remote = dir_fingerprint(&store.join("sync/meta"));
        (
            local.0 + remote.0,
            local.1.max(remote.1),
            local.2.saturating_add(remote.2),
        )
    }

    /// [`Self::tui_fingerprint`] split by source, so a reader can tell a
    /// heartbeat or a thread post apart from a task change and refresh only
    /// what depends on it.
    pub fn board_stamps(&self) -> BoardStamps {
        BoardStamps {
            tasks: self.tasks_fingerprint(),
            threads: dir_fingerprint(&self.threads_dir),
            sessions: self.sessions_fingerprint(),
        }
    }

    /// Every task (archive included), parsing only files whose
    /// `(mtime, size)` changed since `cache` last saw them. Files written
    /// within [`RACY_WINDOW_NS`] of their parse are parsed again, since a
    /// coarse mtime can hide a same-size rewrite in that window (the
    /// "racily clean" rule git uses for its index).
    pub fn list_tasks_cached(&self, cache: &mut TaskCache) -> Vec<Task> {
        let now = now_ns();
        let mut tasks = Vec::new();
        let mut seen = HashMap::with_capacity(cache.entries.len());
        for status_dir in self.status_dirs() {
            for path in task_files_in(&status_dir) {
                let Some(stamp) = stat_ns(&path) else {
                    continue;
                };
                let entry = match cache.entries.remove(&path) {
                    Some(entry)
                        if entry.stamp == stamp
                            && stamp.0.saturating_add(RACY_WINDOW_NS) < entry.parsed_at =>
                    {
                        entry
                    }
                    _ => match self.parse_task_file(&path) {
                        Ok(task) => CachedTask {
                            stamp,
                            parsed_at: now,
                            task,
                        },
                        Err(_) => continue,
                    },
                };
                tasks.push(entry.task.clone());
                seen.insert(path, entry);
            }
        }
        cache.entries = seen;
        tasks
    }
}

/// Change signatures of the file sources the TUI renders; see
/// [`Storage::board_stamps`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BoardStamps {
    pub tasks: Fingerprint,
    pub threads: Fingerprint,
    pub sessions: Fingerprint,
}

/// Parsed task files keyed by path; see [`Storage::list_tasks_cached`].
#[derive(Debug, Clone, Default)]
pub struct TaskCache {
    entries: HashMap<PathBuf, CachedTask>,
}

#[derive(Debug, Clone)]
struct CachedTask {
    stamp: (u128, u64),
    parsed_at: u128,
    task: Task,
}

/// A file whose mtime is this close to the moment it was parsed may have
/// been rewritten since without its stamp changing.
const RACY_WINDOW_NS: u128 = 2_000_000_000;

fn now_ns() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos())
}

/// Whether a directory entry is a regular file. `DirEntry::file_type` comes
/// from the directory listing itself on Linux, so this needs no `stat`;
/// only a symlink is followed.
fn is_file_entry(entry: &fs::DirEntry) -> bool {
    match entry.file_type() {
        Ok(kind) if kind.is_symlink() => entry.path().is_file(),
        Ok(kind) => kind.is_file(),
        Err(_) => false,
    }
}

/// `(file_count, max_mtime_ns, total_bytes)` over the plain files directly
/// in `directory`, the directory's own mtime included.
fn dir_fingerprint(directory: &Path) -> Fingerprint {
    let (mut count, mut max_mtime, mut total_size) = (0, 0, 0u64);
    if let Some((mtime, _)) = stat_ns(directory) {
        max_mtime = mtime;
    }
    let Ok(entries) = fs::read_dir(directory) else {
        return (count, max_mtime, total_size);
    };
    for entry in entries.filter_map(|entry| entry.ok()) {
        if !is_file_entry(&entry) {
            continue;
        }
        let path = entry.path();
        count += 1;
        if let Some((mtime, size)) = stat_ns(&path) {
            max_mtime = max_mtime.max(mtime);
            total_size = total_size.saturating_add(size);
        }
    }
    (count, max_mtime, total_size)
}

/// Parameters for [`Storage::create_task`].
#[derive(Debug, Default, Clone)]
pub struct NewTask {
    pub title: String,
    pub description: String,
    pub ai_model: Option<String>,
    pub ai_effort: Option<String>,
    /// See [`crate::core::models::Task::explicit_assignment`]. Set by
    /// [`crate::core::operations::Operations`] from the pre-materialize
    /// fields; stored here so `create_task` can persist it.
    pub explicit_assignment: bool,
    pub agent_backend: Option<String>,
    pub agent_name: Option<String>,
    pub interactive: bool,
    pub permission: Option<String>,
    pub silence: bool,
    pub use_designer: bool,
    pub use_promptmax: bool,
    pub use_reviewer: bool,
    pub use_orchestrator: bool,
    pub chained_to: Option<String>,
    /// One-shot scheduled launch (see [`Task::launch_at`]).
    pub launch_at: Option<NaiveDateTime>,
    /// DAG edges for an orchestrator-planned node (see [`Task::depends_on`]).
    pub depends_on: Vec<String>,
    pub needs: Option<String>,
    pub parent_task: Option<String>,
    pub role_profile: Option<String>,
    pub agent_role: Option<String>,
    pub subagent_model: Option<String>,
    pub runner: Option<crate::core::config::Runner>,
}

impl NewTask {
    pub fn titled(title: impl Into<String>) -> Self {
        NewTask {
            title: title.into(),
            ..Default::default()
        }
    }
}

fn task_files_in(status_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(status_dir) else {
        return Vec::new();
    };
    entries
        .filter_map(|e| e.ok())
        .filter(is_file_entry)
        .map(|e| e.path())
        .filter(|p| task_file_name_valid(p))
        .collect()
}

fn task_numbers_in(status_dir: &Path) -> Vec<u64> {
    task_files_in(status_dir)
        .iter()
        .filter_map(|p| task_number(p))
        .collect()
}

/// `TASK-042.md` → `Some(42)`; anything else → `None`.
fn task_number(path: &Path) -> Option<u64> {
    let name = path.file_name()?.to_str()?;
    let digits = name.strip_prefix("TASK-")?.strip_suffix(".md")?;
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn task_file_name_valid(path: &Path) -> bool {
    task_number(path).is_some()
        || path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(".md"))
            .is_some_and(is_subagent_id)
}

pub(crate) fn is_subagent_id(id: &str) -> bool {
    id.strip_prefix("TASK-").is_some_and(|numbers| {
        numbers.contains('-')
            && numbers.split('-').all(|number| {
                number.bytes().all(|byte| byte.is_ascii_digit()) && number.parse::<u64>().is_ok()
            })
    })
}

pub(crate) fn stat_ns(path: &Path) -> Option<(u128, u64)> {
    let metadata = fs::metadata(path).ok()?;
    let mtime = metadata
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some((mtime, metadata.len()))
}

#[cfg(test)]
mod durability_tests {
    use super::*;

    #[test]
    fn local_writes_are_relaxed_outside_a_durable_scope() {
        assert!(!durable_now());
        durable(|| {
            assert!(durable_now());
            durable(|| assert!(durable_now()));
            assert!(durable_now(), "a nested scope keeps the outer one");
        });
        assert!(!durable_now());
        let dir = tempfile::tempdir().unwrap();
        flush_store(dir.path()).unwrap();
        atomic_write_text_raw(&dir.path().join("a.txt"), "one").unwrap();
        durable(|| atomic_write_text_raw(&dir.path().join("a.txt"), "two")).unwrap();
        assert_eq!(fs::read_to_string(dir.path().join("a.txt")).unwrap(), "two");
    }
}
