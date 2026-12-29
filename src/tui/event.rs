use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

use notify::{Config, RecommendedWatcher, RecursiveMode, Watcher};
use ratatui::Terminal;
use ratatui::backend::Backend;
use ratatui::crossterm::event::{self, Event as CrosstermEvent, KeyEvent, KeyEventKind};

use crate::core::error::Result;
use crate::core::project::Project;

use super::app::App;
use super::board;
use super::diag;

#[derive(Debug)]
pub enum AppEvent {
    Input(CrosstermEvent),
    /// A paste key press with the clipboard text captured when it arrived.
    PasteShortcut(KeyEvent, Option<String>),
    InputError(String),
    FsChanged,
    FsDebounced(u64),
    Tick,
    /// Read-only tick work completed without blocking terminal input.
    TickReady(Box<super::tick_worker::TickResult>),
    FileViewedReady {
        worker_id: u64,
        generation: u64,
        status: String,
    },
    /// A background launch finished; its report is waiting on the app.
    LaunchDone,
}

/// Why the per-project event loop returned. `run` keeps the input/tick threads
/// and starts a new loop for the next target.
#[derive(Debug, Clone)]
pub enum LoopOutcome {
    Quit,
    OpenProject(Project),
    ShowProjects { return_to: Option<Project> },
}

pub struct EventThreads {
    pub tx: Sender<AppEvent>,
    pub rx: Receiver<AppEvent>,
    /// Feeds the one debounce thread; `FsChanged` generations go in,
    /// `FsDebounced` comes out of `tx` once the burst has settled.
    pub debounce_tx: Sender<u64>,
}

pub fn spawn_shared_threads(tick: Duration) -> EventThreads {
    let (tx, rx) = mpsc::channel();
    spawn_input_thread(tx.clone());
    spawn_tick_thread(tick, tx.clone());
    let debounce_tx = spawn_debounce_thread(tx.clone());
    EventThreads {
        tx,
        rx,
        debounce_tx,
    }
}

pub fn run_event_loop<B: Backend<Error = std::io::Error>>(
    terminal: &mut Terminal<B>,
    app: &mut App,
    threads: &EventThreads,
    network: &mut crate::core::net::Manager,
) -> Result<LoopOutcome> {
    let _watcher = start_watcher(app.watch_root(), threads.tx.clone());
    app.enable_background_launches(threads.tx.clone());
    let mut window_title = String::new();

    refresh_limits(app);
    app.poll_update_banner();
    sync_window_title(app, &mut window_title);
    diag::busy("draw");
    terminal.draw(|frame| board::ui(frame, app))?;
    // Dirty-flag rendering: a frame is drawn only after an event that may
    // have changed what the screen shows. The once-per-second tick keeps
    // arriving while the board is idle, and an idle board no longer renders
    // a full frame for it.
    loop {
        if let Some(outcome) = app.take_loop_outcome() {
            return Ok(outcome);
        }
        diag::idle();
        let event = match threads.rx.recv() {
            Ok(event) => event,
            Err(_) => return Ok(LoopOutcome::Quit),
        };
        diag::busy(event_phase(&event));
        let mut event_timer = diag::PhaseTimer::new(event_phase(&event));
        let mut needs_draw = true;
        match event {
            AppEvent::Input(input) => needs_draw = handle_input(app, input)?,
            AppEvent::PasteShortcut(key, clipboard) => app.handle_paste_shortcut(key, clipboard)?,
            AppEvent::InputError(message) => app.stop_after_input_error(message),
            // Nothing visible changes until the debounced reload, so no
            // frame is drawn; the shared debounce thread waits out the burst.
            AppEvent::FsChanged => {
                let generation = app.note_fs_changed();
                let _ = threads.debounce_tx.send(generation);
                continue;
            }
            AppEvent::FsDebounced(generation) => match app.pending_fs_change() {
                // Defensive: the debounce thread only reports settled bursts,
                // but if a change raced in anyway, wait for quiet again.
                Some(current) if current != generation => {
                    let _ = threads.debounce_tx.send(current);
                    continue;
                }
                _ => app.reload_debounced_change(generation)?,
            },
            AppEvent::LaunchDone => needs_draw = app.poll_launches(),
            AppEvent::TickReady(result) => app.apply_tick_result(*result)?,
            AppEvent::FileViewedReady {
                worker_id,
                generation,
                status,
            } => {
                app.apply_file_viewed_result(worker_id, generation, status);
            }
            AppEvent::Tick => {
                if let Err(error) = network.tick() {
                    app.status = error.to_string();
                }
                event_timer.mark("network");
                diag::busy("tick: limits");
                needs_draw = refresh_limits(app);
                needs_draw |= app.poll_update_banner();
                event_timer.mark("limits_update");
                needs_draw |= app.tick()?;
            }
        }
        event_timer.mark("event");
        if let Some(text) = app.take_pending_copy() {
            diag::busy("copy");
            app.finish_copy(super::image::copy_text(&text));
            needs_draw = true;
        }
        // A requested full redraw implies a frame, clear and all.
        needs_draw |= app.take_full_redraw();
        if !needs_draw {
            if let Some(outcome) = app.take_loop_outcome() {
                return Ok(outcome);
            }
            continue;
        }
        if app.take_full_redraw() {
            terminal.clear()?;
        }
        if let Some(outcome) = app.take_loop_outcome() {
            return Ok(outcome);
        }
        sync_window_title(app, &mut window_title);
        diag::busy("draw");
        terminal.draw(|frame| board::ui(frame, app))?;
        event_timer.mark("draw");
    }
}

/// Watchdog label for the work one event starts.
fn event_phase(event: &AppEvent) -> &'static str {
    match event {
        AppEvent::Input(CrosstermEvent::Key(_)) => "input: key",
        AppEvent::Input(CrosstermEvent::Mouse(_)) => "input: mouse",
        AppEvent::Input(CrosstermEvent::Paste(_)) => "input: paste",
        AppEvent::Input(_) => "input",
        AppEvent::PasteShortcut(..) => "input: paste shortcut",
        AppEvent::InputError(_) => "input error",
        AppEvent::FsChanged => "fs change",
        AppEvent::FsDebounced(_) => "board reload",
        AppEvent::Tick => "tick: network",
        AppEvent::TickReady(_) => "tick: apply",
        AppEvent::FileViewedReady { .. } => "diff: mark viewed",
        AppEvent::LaunchDone => "launch done",
    }
}

/// Keep the terminal's window title in step with the open project. A rename
/// lands mid-loop, so the title is diffed here rather than re-emitted on every
/// frame — the escape would otherwise fight the multiplexer once a second.
fn sync_window_title(app: &App, current: &mut String) {
    let next = app.window_title();
    if *current != next {
        super::set_window_title(&next);
        *current = next;
    }
}

/// Keep the provider-limits row current. The fetch itself runs on its own
/// thread and only starts when the cached snapshot has aged out, so ticking
/// this every second costs nothing; it lives here rather than in `App::tick`
/// so nothing outside a real terminal session ever polls a provider.
/// Returns whether the drawn limits row changed.
fn refresh_limits(app: &mut App) -> bool {
    if !app.settings.show_limits {
        if app.limits.is_some() {
            app.limits = None;
            return true;
        }
        return false;
    }
    let before = app.limits.clone();
    crate::core::limits::refresh_if_stale(app.settings.limits_refresh_interval);
    app.limits = crate::core::limits::cached();
    app.limits.as_ref().map(Arc::as_ptr) != before.as_ref().map(Arc::as_ptr)
}

/// Returns whether the input may have changed what the screen shows.
fn handle_input(app: &mut App, input: CrosstermEvent) -> Result<bool> {
    match input {
        // The kitty keyboard protocol can report repeats and releases; only
        // presses drive the UI.
        CrosstermEvent::Key(key)
            if matches!(
                key.kind,
                ratatui::crossterm::event::KeyEventKind::Press
                    | ratatui::crossterm::event::KeyEventKind::Repeat
            ) =>
        {
            app.handle_key(key).map(|()| true)
        }
        CrosstermEvent::Key(_) => Ok(false),
        CrosstermEvent::Mouse(mouse) => app.handle_mouse(mouse).map(|()| true),
        CrosstermEvent::Paste(text) => app.handle_paste(&text).map(|()| true),
        // The backend only learns the new size while drawing.
        CrosstermEvent::Resize(_, _) => Ok(true),
        _ => Ok(false),
    }
}

fn spawn_input_thread(tx: Sender<AppEvent>) {
    thread::spawn(move || {
        loop {
            // Blocking read: the input thread now wakes only when a key,
            // mouse or paste event actually arrives, instead of polling the
            // terminal twenty times a second.
            let input = event::read();
            match input {
                Ok(event) => {
                    // Raw mode swallows SIGINT, so a stuck main loop would
                    // otherwise leave no way out short of killing the shell.
                    if let CrosstermEvent::Key(key) = event
                        && key.kind == KeyEventKind::Press
                        && super::app::is_ctrl_c(key)
                    {
                        diag::ctrl_c_pressed();
                    }
                    if tx.send(input_event(event)).is_err() {
                        break;
                    }
                }
                Err(err) => {
                    let _ = tx.send(AppEvent::InputError(format!(
                        "Terminal input failed: {err}"
                    )));
                    break;
                }
            }
        }
    });
}

/// Read the clipboard right when a paste shortcut arrives: dictation tools
/// restore the previous clipboard shortly after sending the key.
fn input_event(event: CrosstermEvent) -> AppEvent {
    match event {
        CrosstermEvent::Key(key)
            if key.kind == KeyEventKind::Press && super::app::is_paste_shortcut(key) =>
        {
            AppEvent::PasteShortcut(key, super::image::clipboard_text())
        }
        event => AppEvent::Input(event),
    }
}

fn spawn_tick_thread(interval: Duration, tx: Sender<AppEvent>) {
    thread::spawn(move || {
        loop {
            thread::sleep(interval);
            if tx.send(AppEvent::Tick).is_err() {
                break;
            }
        }
    });
}

/// How long an fs-event burst must stay quiet before the board reloads.
const DEBOUNCE_WINDOW: Duration = Duration::from_millis(100);

/// One long-lived debounce thread replaces the timer thread that used to be
/// spawned per burst: an atomic board write produces many `FsChanged` events,
/// and each of them now costs a channel send, not a thread.
fn spawn_debounce_thread(tx: Sender<AppEvent>) -> Sender<u64> {
    let (generation_tx, generation_rx) = mpsc::channel::<u64>();
    thread::spawn(move || {
        while let Ok(mut generation) = generation_rx.recv() {
            // Wait for the burst to settle: the newest generation wins.
            loop {
                match generation_rx.recv_timeout(DEBOUNCE_WINDOW) {
                    Ok(fresh) => generation = generation.max(fresh),
                    Err(mpsc::RecvTimeoutError::Timeout) => break,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            }
            if tx.send(AppEvent::FsDebounced(generation)).is_err() {
                break;
            }
        }
    });
    generation_tx
}

/// Hold the notify watcher in the calling stack so dropping it unsubscribes.
/// notify already runs its own thread; the old park-forever wrapper leaked one.
fn start_watcher(project_path: Option<&Path>, tx: Sender<AppEvent>) -> Option<RecommendedWatcher> {
    let project_path = project_path?;
    let paths = ["tasks", "threads", "sessions"]
        .into_iter()
        .map(|name| project_path.join(".kanban").join(name))
        .collect::<Vec<_>>();
    let tx_events = tx;
    let mut watcher = RecommendedWatcher::new(
        move |res: notify::Result<notify::Event>| {
            if res.is_ok_and(|event| is_board_change(&event.kind)) {
                let _ = tx_events.send(AppEvent::FsChanged);
            }
        },
        Config::default(),
    )
    .ok()?;
    for path in paths.iter().filter(|path| path.exists()) {
        let _ = watcher.watch(path, RecursiveMode::Recursive);
    }
    Some(watcher)
}

fn is_board_change(kind: &notify::EventKind) -> bool {
    kind.is_create() || kind.is_modify() || kind.is_remove()
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use notify::EventKind;
    use notify::event::{AccessKind, CreateKind, ModifyKind, RemoveKind};

    use super::{is_board_change, start_watcher};

    #[test]
    fn watcher_ignores_reads_and_keeps_content_changes() {
        assert!(!is_board_change(&EventKind::Access(AccessKind::Any)));
        assert!(is_board_change(&EventKind::Create(CreateKind::Any)));
        assert!(is_board_change(&EventKind::Modify(ModifyKind::Any)));
        assert!(is_board_change(&EventKind::Remove(RemoveKind::Any)));
    }

    #[test]
    fn watcher_is_droppable_and_skips_a_missing_root() {
        let (tx, rx) = mpsc::channel();
        let watcher = start_watcher(None, tx);
        assert!(watcher.is_none());
        drop(watcher);
        assert!(rx.recv_timeout(Duration::from_millis(20)).is_err());
    }
}
