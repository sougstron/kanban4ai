use std::time::{Duration, Instant};

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::style::{Modifier, Style};
use ratatui_textarea::{CursorMove, TextArea, WrapMode};

use crate::core::models::{IntegrationState, RunPhase, TaskStatus};
use crate::core::operations::{Operations, TaskPatch};
use crate::core::project::ProjectStore;
use crate::core::session::SessionManager;
use crate::core::storage::{NewTask, Storage};
use crate::core::thread::ThreadManager;

use super::app::{
    App, DetailFocus, HitAction, Screen, UiAction, load_log_tail, normalize_command_key,
};
use super::board;
use super::dialogs::{
    AgentSlot, DialogField, Modal, ModalButton, ModalState, SelectOption, SettingsTab,
};
use super::event::LoopOutcome;
use super::theme::Theme;

pub(super) fn app_with_board() -> (tempfile::TempDir, App) {
    let dir = tempfile::tempdir().expect("tempdir");
    Storage::new(dir.path()).init_board().expect("init board");
    // Point opencode at a nonexistent binary so option lists come from the
    // configured `models` fallback instead of the machine's live catalog.
    std::fs::write(
        dir.path().join(".kanban/config.yaml"),
        "notifications:\n  enabled: false\nauto_launch:\n  enabled: false\nagents:\n  opencode:\n    command: /nonexistent/opencode-disabled-for-tests\n",
    )
    .expect("quiet config");
    let app = App::new(dir.path()).expect("create app");
    (dir, app)
}

#[test]
fn log_tail_rejects_invalid_session_id() {
    let (dir, _app) = app_with_board();
    std::fs::write(dir.path().join("outside.log"), "secret log contents").expect("outside log");

    assert_eq!(
        load_log_tail(dir.path(), "../outside"),
        vec!["(invalid session id)".to_string()]
    );
}

#[test]
fn task_description_soft_wraps_and_preserves_data_cursor_after_resize() {
    let (_dir, mut app) = app_with_board();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    let prose = "Soft wrapping keeps normal prose readable in a narrow terminal. ";
    let token = "unbroken".repeat(16);
    let description = format!("{prose}{token}");
    {
        let modal = app.modal.as_mut().expect("new task modal");
        modal.focus_field(DialogField::Description);
        modal.description.insert_str(&description);
        modal.description.input(key(KeyCode::Home));
    }

    let prose_view = render_at(&mut app, 72, 40);
    assert!(prose_view.contains("Soft wrapping"));
    app.modal
        .as_mut()
        .expect("modal")
        .description
        .input(key(KeyCode::End));

    let _ = render_at(&mut app, 160, 48);
    let logical_cursor = app.modal.as_ref().expect("modal").description.cursor();
    let wide_cursor = app
        .modal
        .as_ref()
        .expect("modal")
        .description
        .screen_cursor();
    let narrow = render_at(&mut app, 72, 40);
    let modal = app.modal.as_ref().expect("modal");
    assert_eq!(
        modal.description.lines(),
        std::slice::from_ref(&description)
    );
    assert_eq!(modal.description.cursor(), logical_cursor);
    assert!(modal.description.screen_cursor().row > wide_cursor.row);
    assert!(narrow.contains("unbroken"));
    assert!(!narrow.contains(&token), "long token must be glyph-wrapped");

    let narrow_cursor = modal.description.screen_cursor();
    let modal = app.modal.as_mut().expect("modal");
    modal.description.input(key(KeyCode::Up));
    assert_eq!(
        modal.description.screen_cursor().row + 1,
        narrow_cursor.row,
        "Up must move by one visual wrapped row"
    );
    assert_eq!(
        modal.description.lines(),
        std::slice::from_ref(&description)
    );
    modal.description.input(key(KeyCode::Down));
    assert_eq!(modal.description.cursor(), logical_cursor);
    modal
        .description
        .input(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT));
    assert!(modal.description.selection_range().is_some());
    assert_eq!(modal.description.lines(), [description]);
}

#[test]
fn task_description_height_is_bounded_and_other_editors_remain_unwrapped() {
    let (_dir, mut app) = app_with_board();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    // Tall enough that the description could reach its cap even after the
    // filterable Model and Chain-to selectors claim their filter rows.
    let _ = render_at(&mut app, 120, 80);

    // The empty field sits at its minimum: window size no longer stretches it.
    let description = modal_hitbox(&app, HitAction::ModalField(DialogField::Description));
    assert_eq!(description.height.saturating_sub(2), 5);
    let modal = app.modal.as_ref().expect("modal");
    assert_eq!(modal.description.wrap_mode(), WrapMode::WordOrGlyph);
    assert_eq!(modal.title.wrap_mode(), WrapMode::None);
    assert_eq!(modal.answer.wrap_mode(), WrapMode::None);
    assert_eq!(app.search.query.wrap_mode(), WrapMode::None);

    let add_message = ModalState::new(Modal::AddMessage {
        task_id: "TASK-001".to_string(),
    });
    assert_eq!(add_message.description.wrap_mode(), WrapMode::None);
}

#[test]
fn constrained_task_form_keeps_description_and_buttons_separate() {
    let (_dir, mut app) = app_with_board();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    app.modal
        .as_mut()
        .expect("modal")
        .focus_field(DialogField::Description);

    let _ = render_at(&mut app, 60, 18);
    let description = modal_hitbox(&app, HitAction::ModalField(DialogField::Description));
    assert!((5..=15).contains(&description.height));
    let save = modal_hitbox(&app, HitAction::ModalButton(ModalButton::Save));
    let cancel = modal_hitbox(&app, HitAction::ModalButton(ModalButton::Cancel));
    assert!(!overlaps(description, save));
    assert!(!overlaps(description, cancel));
    let _ = render_at(&mut app, 24, 8);
}

/// The chain selector stays compact (filter + "No chain" minimum, hard cap
/// of 8) while the description keeps its content-driven height and spare
/// rows go to the selectors instead.
#[test]
fn chain_selector_height_clamps_and_description_grows_taller() {
    let (_dir, mut app) = app_with_board();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    let _ = render_at(&mut app, 120, 80);
    let chain = modal_hitbox(&app, HitAction::ModalField(DialogField::ChainTo));
    assert_eq!(
        chain.height, 4,
        "only the filter and the No chain entry remain"
    );
    drop(app);

    let (_dir, mut app) = plain_tasks_app(6);
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    let _ = render_at(&mut app, 120, 80);
    let chain = modal_hitbox(&app, HitAction::ModalField(DialogField::ChainTo));
    assert_eq!(chain.height, 8, "many chain candidates must cap at 8 rows");
    let description = modal_hitbox(&app, HitAction::ModalField(DialogField::Description));
    assert_eq!(
        description.height.saturating_sub(2),
        5,
        "an empty description keeps its minimum; spare rows feed the selectors"
    );
}

/// The description follows its own text: soft wrap at the current width sets
/// the height (wider window, fewer rows), edits grow it up to the 15-row cap,
/// deleting shrinks it back to the 5-row minimum, and the caret survives the
/// measurement.
#[test]
fn task_description_height_follows_its_text() {
    let (_dir, mut app) = app_with_board();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    {
        let modal = app.modal.as_mut().expect("new task modal");
        modal.focus_field(DialogField::Description);
    }
    let description_height = |app: &App| {
        modal_hitbox(app, HitAction::ModalField(DialogField::Description))
            .height
            .saturating_sub(2)
    };

    let _ = render_at(&mut app, 120, 80);
    assert_eq!(
        description_height(&app),
        5,
        "empty field sits at the minimum"
    );

    {
        let modal = app.modal.as_mut().expect("modal");
        let paragraph = "word ".repeat(200); // wraps to well over 5 rows at 120 columns
        modal.description.insert_str(&paragraph);
        modal.description.move_cursor(CursorMove::Jump(0, 0));
    }
    let _ = render_at(&mut app, 120, 80);
    let wide = description_height(&app);
    assert!(wide > 5, "wrapped prose must grow the field");
    let _ = render_at(&mut app, 60, 80);
    let narrow = description_height(&app);
    assert!(
        narrow > wide,
        "the same text must wrap taller in a narrower window"
    );

    // Past five lines the height tracks the line count; 30 lines hit the cap.
    {
        let modal = app.modal.as_mut().expect("modal");
        modal.description.delete_str(10_000);
        for _ in 0..30 {
            modal.description.insert_char('x');
            modal.description.insert_newline();
        }
    }
    let _ = render_at(&mut app, 120, 80);
    assert_eq!(
        description_height(&app),
        15,
        "31 lines must clamp at the 15-row cap"
    );

    let caret;
    {
        let modal = app.modal.as_mut().expect("modal");
        modal.description.move_cursor(CursorMove::Jump(0, 0));
        modal.description.delete_str(10_000);
        caret = modal.description.cursor();
    }
    let _ = render_at(&mut app, 120, 80);
    assert_eq!(description_height(&app), 5, "clearing shrinks back");
    let modal = app.modal.as_ref().expect("modal");
    assert_eq!(
        modal.description.cursor(),
        caret,
        "the caret must survive the height measurement"
    );
}

#[test]
fn task_description_shows_five_to_fifteen_text_rows_before_scrolling() {
    let (_dir, mut app) = app_with_board();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    app.modal
        .as_mut()
        .expect("modal")
        .focus_field(DialogField::Description);

    for count in 1..=22 {
        if count == 1 {
            app.handle_paste("visible-line-01").expect("paste");
        } else {
            app.handle_key(key(KeyCode::Enter)).expect("newline");
            app.handle_paste(&format!("visible-line-{count:02}"))
                .expect("paste");
        }
        let screen = render_at(&mut app, 120, 80);
        let field = modal_hitbox(&app, HitAction::ModalField(DialogField::Description));
        let visible_rows = count.clamp(5, 15);
        assert_eq!(field.height.saturating_sub(2), visible_rows);
        for line in 1..=count {
            assert_eq!(
                screen.contains(&format!("visible-line-{line:02}")),
                line > count.saturating_sub(15),
                "line {line} at {count} text rows"
            );
        }
    }
}

fn settings_app() -> (tempfile::TempDir, App) {
    let dir = tempfile::tempdir().expect("tempdir");
    Storage::new(dir.path()).init_board().expect("init board");
    std::fs::write(
        dir.path().join(".kanban/config.yaml"),
        r#"tui:
  name: Existing project
  theme: textual-light
auto_launch:
  enabled: false
  default_agent: opencode
  model: legacy-model-must-stay
  agent: legacy-agent-must-stay
agents:
  opencode:
    command: /nonexistent/opencode-disabled-for-tests
    model: openai/gpt-5.5
    models: [openai/gpt-5.5]
    effort: high
    agent: sisyphus
    agent_options: [sisyphus, prometheus]
  claude:
    command: claude
    model: sonnet
    models: [fable, sonnet]
    effort: medium
    efforts: [low, medium, high]
    agent: null
inherit:
  agent: false
  limits: false
  common: false
  task_sort: false
  designer: false
  reviewer: false
  executor: false
"#,
    )
    .expect("settings config");
    let app = App::new(dir.path()).expect("create app");
    (dir, app)
}

fn populated_app() -> (tempfile::TempDir, App) {
    let (dir, mut app) = app_with_board();
    let ops = Operations::new(dir.path());
    let first = ops
        .create_task(NewTask {
            title: "Question card".to_string(),
            description: "Needs an answer".to_string(),
            interactive: true,
            ..Default::default()
        })
        .expect("create question task");
    ops.ask_question(
        &first.id,
        "Choose a route?",
        "agent",
        vec!["Fast path".to_string(), "Safe path".to_string()],
    )
    .expect("ask question");
    let second = ops
        .create_task(NewTask {
            title: "Implement selectors".to_string(),
            description: "Dropdown work".to_string(),
            agent_backend: Some("claude".to_string()),
            ai_model: Some("sonnet".to_string()),
            ..Default::default()
        })
        .expect("create second task");
    ops.move_task(&second.id, "review", false)
        .expect("move task");
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    (dir, app)
}

/// A board of `count` plain todo cards in one column, for selection tests
/// that need several unremarkable cards (no questions, no badges).
fn plain_tasks_app(count: usize) -> (tempfile::TempDir, App) {
    let (dir, mut app) = app_with_board();
    let ops = Operations::new(dir.path());
    for n in 1..=count {
        ops.create_task(NewTask {
            title: format!("Plain task {n}"),
            ..Default::default()
        })
        .expect("create plain task");
    }
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    (dir, app)
}

pub(super) fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl_key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::CONTROL)
}

fn alt_key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::ALT)
}

#[cfg(unix)]
fn make_sleeping_opencode(dir: &std::path::Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let command = dir.join("slow-opencode");
    std::fs::write(&command, "#!/bin/sh\nsleep 2\nexit 0\n").expect("write fake opencode");
    let mut permissions = std::fs::metadata(&command)
        .expect("fake opencode metadata")
        .permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&command, permissions).expect("chmod fake opencode");
    command
}

#[cfg(unix)]
fn make_marker_opencode(dir: &std::path::Path) -> (std::path::PathBuf, std::path::PathBuf) {
    use std::os::unix::fs::PermissionsExt;

    let command = dir.join("marker-opencode");
    let marker = dir.join("opencode-started");
    std::fs::write(
        &command,
        format!("#!/bin/sh\ntouch {}\nsleep 2\nexit 0\n", marker.display()),
    )
    .expect("write marker opencode");
    let mut permissions = std::fs::metadata(&command)
        .expect("marker opencode metadata")
        .permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&command, permissions).expect("chmod marker opencode");
    (command, marker)
}

#[cfg(unix)]
fn make_catalog_opencode(dir: &std::path::Path) -> (std::path::PathBuf, std::path::PathBuf) {
    use std::os::unix::fs::PermissionsExt;

    let command = dir.join(format!(
        "catalog-opencode-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock")
            .as_nanos()
    ));
    let marker = dir.join("opencode-catalog-started");
    std::fs::write(
        &command,
        format!(
            "#!/bin/sh\ntouch {}\ncat <<'EOF'\nopenai/gpt-5.5\n{{\n  \"variants\": {{\n    \"high\": {{\n      \"reasoningEffort\": \"high\"\n    }}\n  }}\n}}\nopencode-go/minimax-m3\n{{\n  \"variants\": {{}}\n}}\nEOF\n",
            marker.display()
        ),
    )
    .expect("write catalog opencode");
    let mut permissions = std::fs::metadata(&command)
        .expect("catalog opencode metadata")
        .permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&command, permissions).expect("chmod catalog opencode");
    (command, marker)
}

/// Card regions from the hitbox registry as `(column, card, area)` triples.
fn card_hits(app: &App) -> Vec<(usize, usize, ratatui::layout::Rect)> {
    app.hitboxes
        .iter()
        .filter_map(|hitbox| match hitbox.action {
            HitAction::FocusCard { column, card } => Some((column, card, hitbox.area)),
            _ => None,
        })
        .collect()
}

pub(super) fn render_snapshot(app: &mut App) -> String {
    render_at(app, 96, 28)
}

fn render_at(app: &mut App, width: u16, height: u16) -> String {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).expect("terminal");
    terminal.draw(|frame| board::ui(frame, app)).expect("draw");
    let buffer = terminal.backend().buffer();
    format!(
        "{}\n\n--- style runs ---\n{}",
        buffer_to_string(buffer),
        style_runs(buffer)
    )
}

fn modal_hitbox(app: &App, action: HitAction) -> ratatui::layout::Rect {
    app.hitboxes
        .iter()
        .find(|hitbox| hitbox.action == action)
        .expect("modal hitbox")
        .area
}

fn overlaps(left: ratatui::layout::Rect, right: ratatui::layout::Rect) -> bool {
    left.x < right.x.saturating_add(right.width)
        && right.x < left.x.saturating_add(left.width)
        && left.y < right.y.saturating_add(right.height)
        && right.y < left.y.saturating_add(left.height)
}

fn rendered_buffer(app: &mut App, width: u16, height: u16) -> ratatui::buffer::Buffer {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).expect("terminal");
    terminal.draw(|frame| board::ui(frame, app)).expect("draw");
    terminal.backend().buffer().clone()
}

fn symbol_at(buffer: &ratatui::buffer::Buffer, x: u16, y: u16) -> String {
    buffer.cell((x, y)).expect("cell").symbol().to_string()
}

fn row_text(buffer: &ratatui::buffer::Buffer, y: u16) -> String {
    (0..buffer.area.width)
        .map(|x| symbol_at(buffer, x, y))
        .collect()
}

/// Column area registered by the last frame.
fn column_hit(app: &App, column: usize) -> ratatui::layout::Rect {
    app.hitboxes
        .iter()
        .find(|hitbox| hitbox.action == HitAction::ColumnFocus(column))
        .expect("column area")
        .area
}

/// An empty spot inside a column: below every card the column drew, so a drop
/// there is a column drop and not a drop onto another card.
fn empty_spot_in_column(app: &App, column: usize) -> (u16, u16) {
    let area = column_hit(app, column);
    let lowest = card_hits(app)
        .into_iter()
        .filter(|(hit_column, _, _)| *hit_column == column)
        .map(|(_, _, rect)| rect.y + rect.height)
        .max()
        .unwrap_or(area.y + 1);
    (area.x + 1, lowest.max(area.y + 1).min(area.bottom() - 2))
}

fn mouse(kind: MouseEventKind, x: u16, y: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column: x,
        row: y,
        modifiers: KeyModifiers::NONE,
    }
}

/// Lift the card at `source` and release it at `(x, y)`.
fn drag_card(app: &mut App, source: ratatui::layout::Rect, x: u16, y: u16) {
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        source.x + 1,
        source.y + 1,
    ))
    .expect("lift card");
    app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), x, y))
        .expect("drag card");
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), x, y))
        .expect("drop card");
}

fn style_at(app: &mut App, width: u16, height: u16, x: u16, y: u16) -> Style {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).expect("terminal");
    terminal.draw(|frame| board::ui(frame, app)).expect("draw");
    terminal
        .backend()
        .buffer()
        .cell((x, y))
        .expect("cell")
        .style()
}

fn buffer_to_string(buffer: &ratatui::buffer::Buffer) -> String {
    let area = buffer.area;
    (0..area.height)
        .map(|y| {
            let line = (0..area.width)
                .map(|x| buffer.cell((x, y)).expect("cell").symbol())
                .collect::<String>();
            normalize_elapsed(line)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn normalize_elapsed(line: String) -> String {
    let timestamp = regex::Regex::new(
        r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?|\d{2}\.\d{2}\.\d{4} - \d{2}:\d{2}",
    )
    .expect("static timestamp regex");
    if !timestamp.is_match(&line) {
        return line;
    }
    let width = line.chars().count();
    let replaced = timestamp.replace_all(&line, "<timestamp>").into_owned();
    let last = replaced.chars().last().unwrap_or(' ');
    if matches!(last, '│' | '┤' | '┐' | '┘' | '█') {
        let border_len = last.len_utf8();
        let without = replaced[..replaced.len() - border_len].trim_end();
        let pad = width.saturating_sub(without.chars().count() + 1);
        format!("{without}{}{last}", " ".repeat(pad))
    } else {
        let pad = width.saturating_sub(replaced.chars().count());
        format!("{replaced}{}", " ".repeat(pad))
    }
}

fn style_runs(buffer: &Buffer) -> String {
    let area = buffer.area;
    let mut runs = Vec::new();
    for y in 0..area.height {
        let mut start = 0;
        let mut style = buffer.cell((0, y)).expect("cell").style();
        for x in 1..=area.width {
            let next = (x < area.width).then(|| buffer.cell((x, y)).expect("cell").style());
            if next != Some(style) {
                if style != ratatui::style::Style::default() {
                    runs.push(format!("{y}:{start}-{x} {style:?}"));
                }
                if let Some(next) = next {
                    start = x;
                    style = next;
                }
            }
        }
    }
    runs.join("\n")
}

#[test]
fn renders_empty_and_populated_boards_in_both_themes() {
    let (_dir, mut app) = app_with_board();
    insta::assert_snapshot!("empty_board_dark", render_snapshot(&mut app));

    app.theme = Theme::named("light");
    insta::assert_snapshot!("empty_board_light", render_snapshot(&mut app));

    let (_dir, mut app) = populated_app();
    insta::assert_snapshot!("populated_board", render_snapshot(&mut app));
}

#[test]
fn portrait_board_snapshots() {
    for width in [40, 50, 60] {
        let (_dir, mut app) = plain_tasks_app(3);
        app.ops
            .create_task(NewTask::titled(
                "Длинное название задачи для телефона 界界界",
            ))
            .unwrap();
        app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
        insta::assert_snapshot!(
            format!("portrait_board_{width}"),
            render_at(&mut app, width, 24)
        );
        app.handle_key(key(KeyCode::Char('n'))).unwrap();
        insta::assert_snapshot!(
            format!("portrait_dialog_{width}"),
            render_at(&mut app, width, 24)
        );
    }
}

#[test]
fn portrait_navigation_scrolling_and_taps() {
    for width in [40, 50, 60, 69] {
        let (_dir, mut app) = plain_tasks_app(30);
        let _ = render_at(&mut app, width, 12);
        let hits = card_hits(&app);
        assert!(
            hits.iter().all(|(column, _, area)| *column == 0
                && area.height == 1
                && area.width == width - 2)
        );
        let second = hits[1].2;
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            second.x + 1,
            second.y,
        ))
        .unwrap();
        assert_eq!(app.focused_card, 1);
        app.handle_mouse(mouse(
            MouseEventKind::Up(MouseButton::Left),
            second.x + 1,
            second.y,
        ))
        .unwrap();
        assert_eq!(app.current_task().unwrap().title, "Plain task 2");
        assert_eq!(app.screen, Screen::Detail);
        app.handle_key(key(KeyCode::Esc)).unwrap();
        for _ in 0..15 {
            app.handle_key(key(KeyCode::Down)).unwrap();
        }
        let _ = render_at(&mut app, width, 12);
        assert!(app.column_offsets[0] > 0);
        assert!(
            card_hits(&app)
                .iter()
                .any(|(_, card, _)| *card == app.focused_card)
        );
        app.handle_key(key(KeyCode::Right)).unwrap();
        let _ = render_at(&mut app, width, 12);
        assert_eq!(app.focused_column, 1);
        assert!(card_hits(&app).is_empty());
        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), width - 1, 0))
            .unwrap();
        assert_eq!(app.focused_column, 2);
        let _ = render_at(&mut app, width, 12);
        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 0, 0))
            .unwrap();
        assert_eq!(app.focused_column, 1);
        app.handle_key(key(KeyCode::Left)).unwrap();
        let _ = render_at(&mut app, 70, 24);
        assert_eq!(
            app.hitboxes
                .iter()
                .filter(|hit| matches!(hit.action, HitAction::ColumnFocus(_)))
                .count(),
            app.board.columns.len()
        );
    }
}

fn review_card_border(app: &mut App) -> Style {
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload board");
    let _ = render_at(app, 96, 28);
    let (_, _, area) = card_hits(app)
        .into_iter()
        .find(|(column, _, _)| *column == 2)
        .expect("review card");
    style_at(app, 96, 28, area.x, area.y)
}

fn agent_review_task(app: &App, title: &str) -> String {
    let task = app.ops.create_task(NewTask::titled(title)).unwrap();
    app.ops.move_task(&task.id, "review", true).unwrap();
    assert!(
        app.ops.get_task(&task.id).unwrap().unwrap().review_unseen,
        "agent completion marks the card unseen"
    );
    task.id
}

#[test]
fn unseen_review_cards_use_the_yellow_notifier_border() {
    let (_dir, mut app) = app_with_board();
    agent_review_task(&app, "Agent finished this");
    app.focused_column = 0;
    app.focused_card = 0;
    let style = review_card_border(&mut app);
    assert_eq!(
        style.fg,
        Some(app.theme.warn),
        "an unread Review card should use the yellow notifier border"
    );
}

#[test]
fn seen_review_cards_drop_the_yellow_notifier_border() {
    let (_dir, mut app) = app_with_board();
    let task_id = agent_review_task(&app, "Agent finished this");
    app.ops.mark_review_seen(&task_id).unwrap();
    assert!(
        !app.ops.get_task(&task_id).unwrap().unwrap().review_unseen,
        "opening detail clears the unseen marker"
    );
    app.focused_column = 0;
    app.focused_card = 0;
    let style = review_card_border(&mut app);
    assert_eq!(
        style.fg,
        Some(app.theme.border),
        "a read Review card should drop the yellow notifier"
    );
}

#[test]
fn focused_unseen_review_card_stays_yellow() {
    let (_dir, mut app) = app_with_board();
    agent_review_task(&app, "Still unread");
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload board");
    app.focused_column = 2;
    app.focused_card = 0;
    let style = review_card_border(&mut app);
    assert_eq!(
        style.fg,
        Some(app.theme.warn),
        "keyboard/hover focus must not hide the unread Review notifier"
    );
}

#[test]
fn opening_review_detail_clears_the_unseen_notifier() {
    let (_dir, mut app) = app_with_board();
    let task_id = agent_review_task(&app, "Open me");
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload board");
    app.focused_column = 2;
    app.focused_card = 0;
    app.handle_key(key(KeyCode::Enter)).expect("open detail");
    assert_eq!(app.screen, Screen::Detail);
    assert!(
        !app.ops.get_task(&task_id).unwrap().unwrap().review_unseen,
        "opening detail is the human-read signal"
    );
    app.handle_key(alt_key(KeyCode::Char('q')))
        .expect("close detail");
    app.focused_column = 0;
    app.focused_card = 0;
    let style = review_card_border(&mut app);
    assert_eq!(
        style.fg,
        Some(app.theme.border),
        "after the human reads the card, the yellow notifier goes out"
    );
}

/// TASK-560: on a synced store the read-marker write waits for the journal
/// lock and fsyncs, so it must not hold up the open itself.
#[test]
fn opening_unread_review_detail_does_not_wait_for_the_board_lock() {
    let (_dir, mut app) = app_with_board();
    let task_id = agent_review_task(&app, "Open me fast");
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload board");
    app.focused_column = 2;
    app.focused_card = 0;
    let (wake_tx, wake_rx) = std::sync::mpsc::channel();
    app.enable_background_launches(wake_tx);

    // Another process-like holder keeps the board lock while the human opens.
    let root = app.ops.data_root().to_path_buf();
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        let storage = crate::core::storage::Storage::new(&root);
        let _guard = storage.lock().expect("hold board lock");
        locked_tx.send(()).unwrap();
        let _ = release_rx.recv();
    });
    locked_rx.recv().unwrap();

    app.handle_key(key(KeyCode::Enter)).expect("open detail");
    assert_eq!(app.screen, Screen::Detail, "the open must not block");
    assert!(
        app.board.columns[2]
            .tasks
            .iter()
            .all(|task| !task.review_unseen),
        "the card drops its notifier at once"
    );

    release_tx.send(()).unwrap();
    holder.join().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while app.ops.get_task(&task_id).unwrap().unwrap().review_unseen {
        assert!(Instant::now() < deadline, "the worker persists the read");
        let _ = wake_rx.recv_timeout(Duration::from_millis(50));
        app.poll_launches();
    }
}

fn post_long_thread(dir: &std::path::Path, task_id: &str) {
    let thread_manager = ThreadManager::new(dir).unwrap();
    for index in 0..30 {
        thread_manager
            .post(
                task_id,
                crate::core::models::MessageRole::Agent,
                crate::core::models::MessageKind::Context,
                &format!("Context line {index}"),
                None,
                Vec::new(),
                Some("agent".to_string()),
            )
            .unwrap();
    }
}

fn open_thread_at_top(app: &mut App) {
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload board");
    app.clamp_focus();
    app.handle_key(key(KeyCode::Enter)).expect("open detail");
    let _ = render_at(app, 96, 20);
    app.handle_key(key(KeyCode::Home)).expect("scroll to top");
    let _ = render_at(app, 96, 20);
    let detail = app.detail.as_ref().unwrap();
    assert!(
        detail.max_scroll > 0,
        "thread must be taller than the panel"
    );
    assert_eq!(detail.scroll, 0);
}

#[test]
fn reaching_the_bottom_of_a_completed_thread_marks_it_read() {
    let (dir, mut app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask::titled("Finish while open"))
        .unwrap();
    post_long_thread(dir.path(), &task.id);
    open_thread_at_top(&mut app);

    app.ops.move_task(&task.id, "review", true).unwrap();
    app.reload_if_changed()
        .expect("completion lands while the thread is open");
    let _ = render_at(&mut app, 96, 20);
    let detail = app.detail.as_ref().unwrap();
    assert!(
        detail.scroll < detail.max_scroll,
        "the completion must not jump the open thread to the bottom"
    );
    assert!(
        app.ops.get_task(&task.id).unwrap().unwrap().review_unseen,
        "a completion while the thread is open stays unread until the bottom"
    );

    app.handle_key(key(KeyCode::End))
        .expect("jump to thread bottom");
    assert_eq!(
        app.detail.as_ref().unwrap().scroll,
        app.detail.as_ref().unwrap().max_scroll,
        "End lands on the thread bottom"
    );
    let _ = render_at(&mut app, 96, 20);
    assert!(
        !app.ops.get_task(&task.id).unwrap().unwrap().review_unseen,
        "reaching the bottom marks the completed task read"
    );

    app.handle_key(alt_key(KeyCode::Char('q')))
        .expect("close detail");
    let style = review_card_border(&mut app);
    assert_eq!(
        style.fg,
        Some(app.theme.border),
        "the yellow notifier drops once the thread bottom has been read"
    );
    let board = rendered_lines(&mut app, 96, 28);
    let card = board
        .iter()
        .find(|line| line.contains(&task.id))
        .expect("review card");
    assert!(
        !card.contains('\u{25cf}'),
        "the unread circle drops with the read marker: {card}"
    );
}

#[test]
fn reaching_the_bottom_of_an_unfinished_review_thread_keeps_the_notifier() {
    let (dir, mut app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask::titled("Question, not done"))
        .unwrap();
    post_long_thread(dir.path(), &task.id);
    open_thread_at_top(&mut app);

    let mut stored = app.ops.get_task(&task.id).unwrap().unwrap();
    stored.status = TaskStatus::Review;
    stored.review_unseen = true;
    stored.completed_at = None;
    app.ops.storage.save_task(&stored).unwrap();
    app.reload_if_changed().expect("unfinished review reloads");
    app.handle_key(key(KeyCode::End))
        .expect("jump to thread bottom");
    let _ = render_at(&mut app, 96, 20);
    assert_eq!(
        app.detail.as_ref().unwrap().scroll,
        app.detail.as_ref().unwrap().max_scroll
    );
    assert!(
        app.ops.get_task(&task.id).unwrap().unwrap().review_unseen,
        "only a completed task drops its notifier at the thread bottom"
    );
}

/// The badge answers "which board am I looking at", and the guessing happens
/// while reading tasks, so it has to hold on every screen a task can be read
/// from — not just the board.
#[test]
fn project_badge_names_the_open_project_on_every_board_screen() {
    let (_dir, mut app) = populated_app();
    app.settings.project_name = "Kanban".to_string();

    let board = rendered_lines(&mut app, 160, 28);
    assert!(board[0].contains("▸ Kanban"), "{}", board[0]);

    app.handle_key(key(KeyCode::Enter)).expect("open detail");
    assert_eq!(app.screen, Screen::Detail);
    let detail = rendered_lines(&mut app, 160, 28);
    assert!(detail[0].contains("▸ Kanban"), "{}", detail[0]);

    for screen in [Screen::Sessions, Screen::Archive] {
        app.screen = screen;
        let lines = rendered_lines(&mut app, 160, 28);
        assert!(lines[0].contains("▸ Kanban"), "{screen:?}: {}", lines[0]);
    }
}

/// The badge shares its row with the last block's own title, so it gives way
/// rather than colliding: full name, then truncated, then gone.
#[test]
fn project_badge_degrades_instead_of_colliding_with_a_column_title() {
    let (_dir, mut app) = populated_app();
    app.settings.project_name = "Long Project Name".to_string();

    let wide = rendered_lines(&mut app, 160, 28);
    assert!(wide[0].contains("▸ Long Project Name"), "{}", wide[0]);

    let medium = rendered_lines(&mut app, 96, 28);
    assert!(medium[0].contains("▸ Long P…"), "{}", medium[0]);
    assert!(medium[0].contains("Done (0)"), "{}", medium[0]);
}

/// The badge sits inside the last column's area, so it has to be hit-tested
/// ahead of that column or a click on it would only move focus.
#[test]
fn project_badge_click_target_wins_over_the_column_underneath() {
    let (_dir, mut app) = populated_app();
    let _ = render_snapshot(&mut app);

    let badge = &app.hitboxes[0];
    assert_eq!(badge.action, HitAction::Action(UiAction::OpenProjects));
    let last = app.board.columns.len() - 1;
    let column = app
        .hitboxes
        .iter()
        .find(|hitbox| hitbox.action == HitAction::ColumnFocus(last))
        .expect("column hitbox");
    assert!(overlaps(badge.area, column.area));
}

/// The projects list has no open project; its placeholder name must not be
/// rendered as if it were one.
#[test]
fn projects_list_carries_no_project_badge() {
    let work = tempfile::tempdir().expect("work");
    let (_store, mut app) = projects_app(work.path(), None);

    let lines = rendered_lines(&mut app, 120, 24);
    assert_eq!(app.screen, Screen::Projects);
    assert!(!lines[0].contains('▸'), "{}", lines[0]);
}

/// The title is written inside an OSC escape and read in a tab bar, so it is
/// one line of printable text or nothing.
#[test]
fn window_title_names_the_project_without_leaking_control_characters() {
    let (_dir, mut app) = app_with_board();
    app.settings.project_name = "Kanban".to_string();
    assert_eq!(app.window_title(), "Kanban — kanban4ai");

    app.settings.project_name = "bad\u{7}name\nsecond".to_string();
    let title = app.window_title();
    assert!(!title.chars().any(char::is_control), "{title}");
    assert_eq!(title, "bad name second — kanban4ai");

    app.settings.project_name = "   ".to_string();
    assert_eq!(app.window_title(), "kanban4ai");

    app.settings.project_name = "N".repeat(200);
    let long = app.window_title();
    assert!(long.starts_with(&format!("{}…", "N".repeat(63))), "{long}");

    let work = tempfile::tempdir().expect("work");
    let (_store, projects) = projects_app(work.path(), None);
    assert!(!projects.has_board());
    assert_eq!(projects.window_title(), "kanban4ai");
}

#[cfg(unix)]
#[test]
fn new_task_dialog_does_not_wait_for_live_opencode_catalog() {
    let dir = tempfile::tempdir().expect("tempdir");
    Storage::new(dir.path()).init_board().expect("init board");
    let command = make_sleeping_opencode(dir.path());
    std::fs::write(
        dir.path().join(".kanban/config.yaml"),
        format!(
            "notifications:\n  enabled: false\nauto_launch:\n  enabled: false\n  default_agent: opencode\n  model: openai/gpt-5.5\n  models: [openai/gpt-5.5]\nagents:\n  opencode:\n    command: {}\n    model: openai/gpt-5.5\n    models: [openai/gpt-5.5]\n",
            command.display()
        ),
    )
    .expect("slow opencode config");

    let mut app = App::new(dir.path()).expect("create app");
    let started = Instant::now();
    app.handle_key(key(KeyCode::Char('n')))
        .expect("open new task");

    assert!(
        started.elapsed() < Duration::from_millis(100),
        "new task dialog waited for opencode catalog"
    );
    assert!(matches!(
        app.modal.as_ref().map(|modal| &modal.modal),
        Some(Modal::NewTask { .. })
    ));
}

#[cfg(unix)]
#[test]
fn new_task_dialog_does_not_start_live_opencode_catalog_probe() {
    let dir = tempfile::tempdir().expect("tempdir");
    Storage::new(dir.path()).init_board().expect("init board");
    let (command, marker) = make_marker_opencode(dir.path());
    std::fs::write(
        dir.path().join(".kanban/config.yaml"),
        format!(
            "notifications:\n  enabled: false\nauto_launch:\n  enabled: false\n  default_agent: opencode\n  model: openai/gpt-5.5\n  models: [openai/gpt-5.5]\nagents:\n  opencode:\n    command: {}\n    model: openai/gpt-5.5\n    models: [openai/gpt-5.5]\n",
            command.display()
        ),
    )
    .expect("marker opencode config");

    let mut app = App::new(dir.path()).expect("create app");
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && !marker.exists() {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(marker.exists(), "startup did not start the catalog warmup");
    std::fs::remove_file(&marker).expect("clear startup marker");

    app.handle_key(key(KeyCode::Char('n')))
        .expect("open new task");
    std::thread::sleep(Duration::from_millis(150));

    assert!(
        !marker.exists(),
        "opening a new task started the live opencode catalog probe"
    );
}

#[cfg(unix)]
#[test]
fn startup_warms_live_opencode_catalog_without_blocking_dialogs() {
    let dir = tempfile::tempdir().expect("tempdir");
    Storage::new(dir.path()).init_board().expect("init board");
    let (command, marker) = make_catalog_opencode(dir.path());
    std::fs::write(
        dir.path().join(".kanban/config.yaml"),
        format!(
            "notifications:\n  enabled: false\nauto_launch:\n  enabled: false\n  default_agent: opencode\n  model: openai/gpt-5.5\n  models: [fallback/model]\nagents:\n  opencode:\n    command: {}\n    model: openai/gpt-5.5\n    models: [fallback/model]\n",
            command.display()
        ),
    )
    .expect("catalog opencode config");

    let started = Instant::now();
    let mut app = App::new(dir.path()).expect("create app");
    assert!(
        started.elapsed() < Duration::from_millis(100),
        "App::new waited for opencode catalog"
    );

    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && !marker.exists() {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(marker.exists(), "startup did not warm the opencode catalog");

    app.handle_key(key(KeyCode::Char('n')))
        .expect("open new task");
    // The marker only proves the warm subprocess started; keep ticking
    // until the harvested catalog reaches the open dialog instead of
    // assuming one tick is enough on a loaded machine.
    let deadline = Instant::now() + Duration::from_secs(5);
    let values = loop {
        app.tick().expect("refresh warm catalog");
        let values = app
            .modal
            .as_ref()
            .expect("modal")
            .model_options
            .iter()
            .map(|option| option.value.as_deref())
            .collect::<Vec<_>>();
        if !values.contains(&Some("fallback/model")) || Instant::now() >= deadline {
            break values;
        }
        std::thread::sleep(Duration::from_millis(20));
    };

    assert!(values.contains(&Some("openai/gpt-5.5")));
    assert!(values.contains(&Some("opencode-go/minimax-m3")));
    assert!(!values.contains(&Some("fallback/model")));
}

#[test]
fn new_task_dialog_uses_recent_models_cached_at_startup() {
    let dir = tempfile::tempdir().expect("tempdir");
    Storage::new(dir.path()).init_board().expect("init board");
    std::fs::write(dir.path().join(".kanban/recent_models"), "z-model\n")
        .expect("initial recent models");
    std::fs::write(
        dir.path().join(".kanban/config.yaml"),
        "notifications:\n  enabled: false\nauto_launch:\n  enabled: false\n  default_agent: opencode\nagents:\n  opencode:\n    command: /nonexistent/opencode-disabled-for-tests\n    models: [a-model, m-model, z-model]\n",
    )
    .expect("config");

    let mut app = App::new(dir.path()).expect("create app");
    std::fs::write(dir.path().join(".kanban/recent_models"), "a-model\n")
        .expect("changed recent models");

    app.handle_key(key(KeyCode::Char('n')))
        .expect("open new task");
    let model_values = app
        .modal
        .as_ref()
        .expect("new-task modal")
        .model_options
        .iter()
        .filter_map(|option| option.value.as_deref())
        .collect::<Vec<_>>();

    assert_eq!(model_values.get(1), Some(&"z-model"));
}

#[test]
fn renders_detail_search_and_every_modal() {
    let (_dir, mut app) = populated_app();
    app.handle_key(key(KeyCode::Enter)).expect("detail");
    insta::assert_snapshot!("detail_thread", render_snapshot(&mut app));

    app.handle_key(key(KeyCode::Esc)).expect("back");
    app.handle_key(key(KeyCode::Char('/')))
        .expect("search open");
    app.handle_key(key(KeyCode::Char('Q')))
        .expect("search input");
    insta::assert_snapshot!("search_active", render_snapshot(&mut app));
    app.handle_key(key(KeyCode::Esc)).expect("close search");

    app.handle_key(key(KeyCode::Char('n'))).unwrap();
    let _ = render_snapshot(&mut app);
    app.handle_key(key(KeyCode::Esc)).unwrap();
    app.handle_key(key(KeyCode::Char('e'))).unwrap();
    let _ = render_snapshot(&mut app);
    app.handle_key(key(KeyCode::Esc)).unwrap();
    app.handle_key(key(KeyCode::Char('m'))).unwrap();
    insta::assert_snapshot!("modal_move", render_snapshot(&mut app));
    app.handle_key(key(KeyCode::Esc)).unwrap();
    app.handle_key(key(KeyCode::Char('d'))).unwrap();
    insta::assert_snapshot!("modal_delete", render_snapshot(&mut app));
    app.handle_key(key(KeyCode::Esc)).unwrap();
    app.handle_key(key(KeyCode::Char('c'))).unwrap();
    insta::assert_snapshot!("modal_add_message", render_snapshot(&mut app));
    app.handle_key(key(KeyCode::Esc)).unwrap();
    app.handle_key(key(KeyCode::Char('w'))).unwrap();
    insta::assert_snapshot!("modal_answer", render_snapshot(&mut app));
    app.handle_key(key(KeyCode::Esc)).unwrap();
}

#[test]
fn task_form_move_and_answer_selectors_follow_keyboard_contract() {
    let (_dir, mut app) = populated_app();

    app.handle_key(key(KeyCode::Char('n'))).expect("new");
    let modal = app.modal.as_ref().expect("modal");
    assert_eq!(modal.active_field(), DialogField::Title);
    assert_eq!(modal.backend_options[0].value, None);
    assert_eq!(modal.backend_options[0].label, "Default backend (opencode)");
    assert_eq!(modal.backend_text(), None);
    assert!(
        modal
            .backend_options
            .iter()
            .any(|option| option.value.as_deref() == Some("opencode"))
    );
    assert!(
        modal
            .model_options
            .iter()
            .any(|option| option.value.as_deref() == Some("openai/gpt-5.5"))
    );
    app.handle_key(key(KeyCode::Tab)).expect("description");
    app.handle_key(key(KeyCode::Tab)).expect("agent settings");
    app.handle_key(key(KeyCode::Enter)).expect("open popup");
    app.handle_key(key(KeyCode::Enter))
        .expect("step into backend");
    app.handle_key(key(KeyCode::Down)).expect("select backend");
    let modal = app.modal.as_ref().expect("modal");
    assert_eq!(modal.active_field(), DialogField::Backend);
    assert_eq!(modal.backend_text().as_deref(), Some("opencode"));
    app.handle_key(key(KeyCode::Down)).expect("select claude");
    let modal = app.modal.as_ref().expect("modal");
    assert_eq!(modal.active_field(), DialogField::Backend);
    assert_eq!(modal.backend_text().as_deref(), Some("claude"));
    for claude_model in ["fable", "opus", "sonnet", "haiku"] {
        assert!(
            modal
                .model_options
                .iter()
                .any(|option| option.value.as_deref() == Some(claude_model)),
            "missing claude model {claude_model}"
        );
    }
    let claude_efforts: Vec<Option<&str>> = modal
        .effort_options
        .iter()
        .map(|option| option.value.as_deref())
        .collect();
    assert_eq!(
        claude_efforts,
        [
            None,
            Some("low"),
            Some("medium"),
            Some("high"),
            Some("xhigh"),
            Some("max")
        ]
    );
    assert!(
        modal
            .agent_options
            .iter()
            .all(|option| option.value.is_none())
    );
    app.handle_key(ctrl_key(KeyCode::Char('s')))
        .expect("stage popup");
    app.handle_key(key(KeyCode::BackTab)).expect("backtab");
    assert_eq!(
        app.modal.as_ref().expect("modal").active_field(),
        DialogField::Description
    );
    app.handle_key(key(KeyCode::Esc)).expect("discard prompt");
    app.handle_key(key(KeyCode::Char('y'))).expect("discard");

    app.handle_key(key(KeyCode::Char('m'))).expect("move");
    let modal = app.modal.as_ref().expect("modal");
    assert_eq!(
        modal.modal,
        Modal::MoveTask {
            task_id: "TASK-001".to_string()
        }
    );
    assert!(
        modal
            .status_options
            .iter()
            .any(|option| option.value.as_deref() == Some("review"))
    );
    app.handle_key(key(KeyCode::Esc)).expect("close");

    app.handle_key(key(KeyCode::Char('w'))).expect("answer");
    let modal = app.modal.as_ref().expect("modal");
    assert_eq!(modal.active_field(), DialogField::Question);
    app.handle_key(key(KeyCode::Tab)).expect("variants");
    app.handle_key(key(KeyCode::Down)).expect("first variant");
    let modal = app.modal.as_ref().expect("modal");
    assert_eq!(modal.answer_text(), "Fast path");
}

#[test]
fn task_parent_form_opens_nested_agent_settings_without_interactive_field() {
    // Given a new-task parent form.
    let (_dir, mut app) = populated_app();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");

    // When the launcher is activated.
    app.modal
        .as_mut()
        .expect("modal")
        .focus_field(DialogField::AgentSettings);
    app.handle_key(key(KeyCode::Enter)).expect("open popup");

    // Then the primary picker owns focus while the parent remains open.
    let modal = app.modal.as_ref().expect("modal");
    assert_eq!(modal.agent_popup_slot(), Some(AgentSlot::Primary));
    assert_eq!(modal.active_field(), DialogField::Backend);
}

#[test]
fn agent_settings_cancel_restores_values_selection_and_parent_view() {
    // Given a task form with its launcher focused at a known parent scroll.
    let (_dir, mut app) = populated_app();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    {
        let modal = app.modal.as_mut().expect("modal");
        modal.focus_field(DialogField::AgentSettings);
        modal.form_scroll = 2;
    }
    let before = {
        let modal = app.modal.as_ref().expect("modal");
        (
            modal.backend_text(),
            modal.model_text(),
            modal.effort_text(),
            modal.agent_text(),
            modal.backend_selected,
            modal.model_selected,
            modal.effort_selected,
            modal.agent_selected,
        )
    };
    app.handle_key(key(KeyCode::Enter)).expect("open popup");
    app.handle_key(key(KeyCode::Down)).expect("change backend");

    // When Esc cancels the popup.
    app.handle_key(key(KeyCode::Esc)).expect("cancel popup");

    // Then the exact picker state and parent viewport are restored.
    let modal = app.modal.as_ref().expect("parent remains open");
    assert_eq!(modal.agent_popup_slot(), None);
    assert_eq!(modal.active_field(), DialogField::AgentSettings);
    assert_eq!(modal.form_scroll, 2);
    assert_eq!(
        (
            modal.backend_text(),
            modal.model_text(),
            modal.effort_text(),
            modal.agent_text(),
            modal.backend_selected,
            modal.model_selected,
            modal.effort_selected,
            modal.agent_selected,
        ),
        before
    );
}

#[test]
fn agent_settings_save_stages_changes_and_returns_to_parent() {
    // Given an open primary-agent popup on a new task.
    let (_dir, mut app) = populated_app();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    app.modal
        .as_mut()
        .expect("modal")
        .focus_field(DialogField::AgentSettings);
    app.handle_key(key(KeyCode::Enter)).expect("open popup");
    app.handle_key(key(KeyCode::Down)).expect("choose backend");
    let staged_backend = app.modal.as_ref().expect("modal").backend_text();

    // When the popup is saved with Ctrl+S.
    app.handle_key(ctrl_key(KeyCode::Char('s')))
        .expect("save popup");

    // Then only the popup closes and its values remain staged in the parent.
    let modal = app.modal.as_ref().expect("parent remains open");
    assert_eq!(modal.agent_popup_slot(), None);
    assert_eq!(modal.active_field(), DialogField::AgentSettings);
    assert_eq!(modal.backend_text(), staged_backend);
    assert!(
        app.board
            .columns
            .iter()
            .flat_map(|column| column.tasks.iter())
            .all(|task| !task.title.is_empty())
    );
}

#[test]
fn settings_agent_cancel_restores_staged_values_after_backend_change() {
    // Given staged primary settings that differ from the persisted defaults.
    let (_dir, mut app) = settings_app();
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");
    app.modal
        .as_mut()
        .expect("settings")
        .focus_field(DialogField::AgentSettings);
    app.handle_key(key(KeyCode::Enter)).expect("open popup");
    *app.modal.as_mut().expect("popup").model = TextArea::new(vec!["staged/model".into()]);
    app.handle_key(ctrl_key(KeyCode::Char('s')))
        .expect("stage popup");
    app.handle_key(key(KeyCode::Enter)).expect("reopen popup");
    app.handle_key(key(KeyCode::Down)).expect("change backend");

    // When Esc cancels the second visit.
    app.handle_key(key(KeyCode::Esc)).expect("cancel popup");

    // Then the staged value from the opening snapshot survives.
    assert_eq!(
        app.modal
            .as_ref()
            .expect("settings")
            .model_text()
            .as_deref(),
        Some("staged/model")
    );
}

#[test]
fn task_form_agent_settings_edit_role_and_subagent_model() {
    // Given a new task form with its agent popup open.
    let (_dir, mut app) = populated_app();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    let modal = app.modal.as_mut().expect("modal");
    *modal.title = TextArea::new(vec!["Role task".into()]);
    modal.focus_field(DialogField::AgentSettings);
    app.handle_key(key(KeyCode::Enter)).expect("open popup");
    let fields = app.modal.as_ref().expect("popup").fields();
    assert!(fields.contains(&DialogField::AgentRole));
    assert!(fields.contains(&DialogField::SubagentModel));
    assert!(render_at(&mut app, 120, 50).contains("executor"));

    // When the role and subagent model are switched and the task is saved.
    let modal = app.modal.as_mut().expect("popup");
    modal.focus_field(DialogField::AgentRole);
    app.handle_key(key(KeyCode::Enter)).expect("edit role");
    app.handle_key(key(KeyCode::Char(' '))).expect("cycle role");
    app.handle_key(key(KeyCode::Tab)).expect("next field");
    app.handle_key(key(KeyCode::Enter)).expect("edit model");
    app.handle_key(key(KeyCode::Char(' ')))
        .expect("cycle model");
    app.handle_key(ctrl_key(KeyCode::Char('s')))
        .expect("save popup");
    app.modal
        .as_mut()
        .expect("modal")
        .focus_field(DialogField::Confirm);
    app.handle_key(key(KeyCode::Enter)).expect("create task");

    // Then the task stores both.
    let task = app
        .ops
        .list_tasks(None, Some("Role task"), "id", "asc")
        .expect("tasks")
        .into_iter()
        .find(|task| task.title == "Role task")
        .expect("created");
    assert_eq!(task.agent_role.as_deref(), Some("orchestrator"));
    assert_eq!(task.subagent_model.as_deref(), Some("executor_middle"));
}

#[test]
fn agent_settings_save_clears_visit_filter() {
    // Given a popup with a backend filter typed during this visit.
    let (_dir, mut app) = populated_app();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    app.modal
        .as_mut()
        .expect("modal")
        .focus_field(DialogField::AgentSettings);
    app.handle_key(key(KeyCode::Enter)).expect("open popup");
    app.handle_key(key(KeyCode::Char('o'))).expect("filter");
    assert_eq!(app.modal.as_ref().expect("popup").backend_filter, "o");

    // When the popup is saved and opened again.
    app.handle_key(ctrl_key(KeyCode::Char('s')))
        .expect("save popup");
    app.handle_key(key(KeyCode::Enter)).expect("reopen popup");

    // Then the visit-local filter is gone.
    assert!(app.modal.as_ref().expect("popup").backend_filter.is_empty());
}

#[test]
fn role_agent_options_show_hover_feedback() {
    // Given the designer popup rendered with clickable options.
    let (_dir, mut app) = settings_app();
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");
    app.modal
        .as_mut()
        .expect("settings")
        .focus_field(DialogField::DesignerAgentSettings);
    app.handle_key(key(KeyCode::Enter)).expect("open popup");
    let _ = render_at(&mut app, 120, 40);
    let option = modal_hitbox(
        &app,
        HitAction::ModalOption {
            field: DialogField::DesignerBackend,
            index: 0,
        },
    );

    // When the pointer moves over that option.
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: option.x,
        row: option.y,
        modifiers: KeyModifiers::NONE,
    })
    .expect("hover option");

    // Then the option receives the same bold focus treatment as primary options.
    let hovered = style_at(&mut app, 120, 40, option.x, option.y);
    assert!(hovered.add_modifier.contains(Modifier::BOLD));
    assert_eq!(hovered.fg, Some(app.theme.focus));
}

#[test]
fn agent_launcher_summary_sanitizes_terminal_controls() {
    // Given a stored backend value containing a terminal escape.
    let (_dir, mut app) = populated_app();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    *app.modal.as_mut().expect("modal").backend = TextArea::new(vec!["bad\u{001b}name".into()]);

    // When the parent form renders its launcher summary.
    let rendered = render_at(&mut app, 100, 32);

    // Then the escape is replaced before reaching the terminal buffer.
    assert!(!rendered.contains('\u{001b}'));
    assert!(rendered.contains("bad�name"));
}

#[test]
fn agent_popup_render_exposes_only_popup_hitboxes() {
    // Given a rendered parent form and then its nested popup.
    let (_dir, mut app) = populated_app();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    app.modal
        .as_mut()
        .expect("modal")
        .focus_field(DialogField::AgentSettings);
    app.handle_key(key(KeyCode::Enter)).expect("open popup");

    // When the frame registers hitboxes.
    let rendered = render_at(&mut app, 100, 40);

    // Then popup controls are clickable and the dimmed parent is not.
    assert!(rendered.contains("Primary agent settings"), "{rendered}");
    assert!(
        !rendered.contains("Default agent"),
        "the persona row is not part of agent settings: {rendered}"
    );
    assert!(
        app.hitboxes
            .iter()
            .any(|hitbox| { hitbox.action == HitAction::ModalField(DialogField::Backend) })
    );
    assert!(
        !app.hitboxes.iter().any(|hitbox| {
            matches!(
                hitbox.action,
                HitAction::ModalField(
                    DialogField::Agent
                        | DialogField::DesignerAgent
                        | DialogField::PromptmaxAgent
                        | DialogField::ReviewerAgent
                        | DialogField::ArbiterAgent
                )
            )
        }),
        "persona fields must stay out of the popup"
    );
    assert!(
        !app.hitboxes
            .iter()
            .any(|hitbox| { hitbox.action == HitAction::ModalField(DialogField::AgentSettings) })
    );
}

#[test]
fn options_popup_save_stages_toggles_and_esc_restores() {
    // Given a new-task form with the Options launcher focused.
    let (_dir, mut app) = populated_app();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    app.modal
        .as_mut()
        .expect("modal")
        .focus_field(DialogField::TaskOptions);
    app.handle_key(key(KeyCode::Enter)).expect("open popup");
    let modal = app.modal.as_ref().expect("modal");
    assert!(modal.popup_open());
    assert_eq!(modal.active_field(), DialogField::Silence);

    // Toggling then cancelling restores the exact opening state.
    app.handle_key(key(KeyCode::Char(' ')))
        .expect("toggle silence");
    app.handle_key(key(KeyCode::Esc)).expect("cancel popup");
    let modal = app.modal.as_ref().expect("parent remains open");
    assert!(!modal.popup_open());
    assert_eq!(modal.active_field(), DialogField::TaskOptions);
    assert!(!modal.silence, "cancel must roll the toggle back");

    // Toggling then saving stages the value on the parent form.
    app.handle_key(key(KeyCode::Enter)).expect("reopen popup");
    app.handle_key(key(KeyCode::Char(' ')))
        .expect("toggle silence");
    app.handle_key(ctrl_key(KeyCode::Char('s')))
        .expect("save popup");
    let modal = app.modal.as_ref().expect("parent remains open");
    assert!(!modal.popup_open());
    assert_eq!(modal.active_field(), DialogField::TaskOptions);
    assert!(modal.silence, "save must stage the toggle");
}

#[test]
fn options_popup_render_exposes_only_popup_hitboxes() {
    // Given a rendered parent form and then its nested options popup.
    let (_dir, mut app) = populated_app();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    app.modal
        .as_mut()
        .expect("modal")
        .focus_field(DialogField::TaskOptions);
    app.handle_key(key(KeyCode::Enter)).expect("open popup");

    // When the frame registers hitboxes.
    let rendered = render_at(&mut app, 100, 40);

    // Then popup controls are clickable and the dimmed parent is not.
    assert!(rendered.contains("Task options"), "{rendered}");
    assert!(
        app.hitboxes
            .iter()
            .any(|hitbox| { hitbox.action == HitAction::ModalField(DialogField::UseDesigner) })
    );
    assert!(
        !app.hitboxes
            .iter()
            .any(|hitbox| { hitbox.action == HitAction::ModalField(DialogField::TaskOptions) })
    );
}

#[test]
fn invalid_launch_time_validation_opens_the_options_popup() {
    // Given a task with planned launch enabled but no usable time.
    let (_dir, mut app) = populated_app();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    type_text(&mut app, "Scheduled");
    app.modal
        .as_mut()
        .expect("modal")
        .focus_field(DialogField::TaskOptions);
    app.handle_key(key(KeyCode::Enter)).expect("open popup");
    app.modal
        .as_mut()
        .expect("popup")
        .focus_field(DialogField::PlannedLaunch);
    app.handle_key(key(KeyCode::Char(' ')))
        .expect("enable planned launch");
    app.handle_key(ctrl_key(KeyCode::Char('s')))
        .expect("save popup");
    app.modal
        .as_mut()
        .expect("modal")
        .focus_field(DialogField::Confirm);

    // When the form is submitted.
    app.handle_key(key(KeyCode::Enter)).expect("submit");

    // Then validation reopens the Options popup on the offending field.
    let modal = app.modal.as_ref().expect("modal remains open");
    assert_eq!(
        modal.error.as_deref(),
        Some("Launch time must be HH:MM (local time), e.g. 09:30")
    );
    assert!(modal.popup_open());
    assert_eq!(modal.active_field(), DialogField::LaunchTime);
}

#[test]
fn project_settings_has_separate_role_agent_launchers() {
    // Given project settings.
    let (_dir, mut app) = settings_app();
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");

    // Then every tab carries its own launcher and the flat role fields are
    // gone: the primary launcher lives on Common, the role launchers on
    // their own tabs.
    let modal = app.modal.as_ref().expect("settings");
    assert!(
        modal.fields().contains(&DialogField::AgentSettings),
        "missing AgentSettings on the Common tab"
    );
    for (tab, field) in [
        (SettingsTab::Designer, DialogField::DesignerAgentSettings),
        (SettingsTab::Reviewer, DialogField::ReviewerAgentSettings),
    ] {
        let modal = app.modal.as_mut().expect("settings");
        modal.set_settings_tab(tab);
        let modal = app.modal.as_ref().expect("settings");
        assert!(modal.fields().contains(&field), "missing {field:?}");
        assert!(
            !modal.fields().contains(&DialogField::DesignerBackend),
            "flat DesignerBackend must stay gone"
        );
        assert!(
            !modal.fields().contains(&DialogField::ReviewerBackend),
            "flat ReviewerBackend must stay gone"
        );
    }
}

/// Every settings tab shows exactly its own page; Save/Cancel render under
/// all four because they persist the whole dialog.
#[test]
fn settings_tabs_split_fields_and_keep_buttons_on_every_tab() {
    let (_dir, mut app) = settings_app();
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");
    for (tab, contains, excludes) in [
        (
            SettingsTab::Common,
            &[
                DialogField::Title,
                DialogField::AgentSettings,
                DialogField::IsolationStatus,
            ][..],
            &[DialogField::DesignerEnabled, DialogField::ReviewerEnabled][..],
        ),
        (
            SettingsTab::Designer,
            &[
                DialogField::DesignerEnabled,
                DialogField::DesignerAgentSettings,
            ][..],
            &[DialogField::Title, DialogField::ReviewerEnabled][..],
        ),
        (
            SettingsTab::Reviewer,
            &[
                DialogField::ReviewerEnabled,
                DialogField::ReviewerOnChanges,
                DialogField::ReviewerMaxRounds,
            ][..],
            &[DialogField::Title, DialogField::DesignerEnabled][..],
        ),
        (
            SettingsTab::Executor,
            &[
                DialogField::ExecutorMiddle1,
                DialogField::ExecutorCheap3,
                DialogField::ExecutorWeekThreshold,
                DialogField::ExecutorFiveHourThreshold,
            ][..],
            &[DialogField::Title, DialogField::ReviewerEnabled][..],
        ),
        (
            SettingsTab::Decisions,
            &[DialogField::DecisionList, DialogField::DecisionTags][..],
            &[DialogField::Title, DialogField::ReviewerEnabled][..],
        ),
    ] {
        app.modal.as_mut().expect("settings").set_settings_tab(tab);
        let modal = app.modal.as_ref().expect("settings");
        let fields = modal.fields();
        for field in contains {
            assert!(fields.contains(field), "{tab:?} must show {field:?}");
        }
        for field in excludes {
            assert!(!fields.contains(field), "{tab:?} must hide {field:?}");
        }
        assert!(
            fields.contains(&DialogField::Confirm) && fields.contains(&DialogField::Cancel),
            "{tab:?} must offer Save/Cancel"
        );
    }
}

/// While picking blocks Left/Right walk the tab strip from any field — text
/// fields and selectors included. Inside a block they belong to the block.
#[test]
fn settings_arrows_switch_tabs_while_picking_blocks() {
    let (_dir, mut app) = settings_app();
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");

    // Title picked from the outside: Right switches the tab.
    app.handle_key(key(KeyCode::Right)).expect("next tab");
    assert_eq!(
        app.modal.as_ref().unwrap().settings_tab,
        SettingsTab::Designer
    );
    app.handle_key(key(KeyCode::Left)).expect("previous tab");
    assert_eq!(
        app.modal.as_ref().unwrap().settings_tab,
        SettingsTab::Common
    );

    // Inside Title the arrows move the caret and never leave the page.
    app.handle_key(key(KeyCode::Enter))
        .expect("step into title");
    assert!(app.modal.as_ref().unwrap().is_editing());
    app.handle_key(key(KeyCode::Left)).expect("caret left");
    app.handle_key(key(KeyCode::Right)).expect("caret right");
    app.handle_key(key(KeyCode::Up)).expect("caret up");
    app.handle_key(key(KeyCode::Down)).expect("caret down");
    let modal = app.modal.as_ref().unwrap();
    assert_eq!(modal.settings_tab, SettingsTab::Common);
    assert_eq!(modal.active_field(), DialogField::Title);

    // Esc steps back out; Right switches tabs again.
    app.handle_key(key(KeyCode::Esc)).expect("back to blocks");
    assert!(app.modal.is_some(), "Esc inside a block keeps the dialog");
    assert!(!app.modal.as_ref().unwrap().is_editing());
    app.handle_key(key(KeyCode::Right)).expect("next tab");
    assert_eq!(
        app.modal.as_ref().unwrap().settings_tab,
        SettingsTab::Designer
    );

    // MaxRunningPerBackend is a textarea: inside, its arrows stay put.
    let modal = app.modal.as_mut().unwrap();
    modal.set_settings_tab(SettingsTab::Common);
    modal.focus_field(DialogField::MaxRunningPerBackend);
    app.handle_key(key(KeyCode::Enter)).expect("step inside");
    app.handle_key(key(KeyCode::Left)).expect("caret left");
    app.handle_key(key(KeyCode::Right)).expect("caret right");
    assert_eq!(
        app.modal.as_ref().unwrap().settings_tab,
        SettingsTab::Common
    );
}

/// Tab navigation wraps around both ends of the strip, while Tab/BackTab
/// never leave the visible page.
#[test]
fn settings_tab_arrows_wrap_and_tab_stays_in_page() {
    let (_dir, mut app) = settings_app();
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");

    // Left from the first tab wraps to the last one.
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::QueueEnabled);
    app.handle_key(key(KeyCode::Left)).expect("wrap left");
    assert_eq!(
        app.modal.as_ref().unwrap().settings_tab,
        SettingsTab::Instructions
    );
    // Right from the last tab wraps back to the first.
    app.handle_key(key(KeyCode::Right)).expect("wrap right");
    assert_eq!(
        app.modal.as_ref().unwrap().settings_tab,
        SettingsTab::Common
    );

    // Tab walks the Executor page to its own Cancel, then wraps within it.
    let modal = app.modal.as_mut().unwrap();
    modal.set_settings_tab(SettingsTab::Executor);
    assert_eq!(modal.active_field(), DialogField::InheritExecutor);
    for _ in 0..(modal
        .fields()
        .iter()
        .filter(|field| modal.field_enabled(**field))
        .count()
        - 1)
    {
        app.handle_key(key(KeyCode::Tab)).expect("next field");
    }
    assert_eq!(
        app.modal.as_ref().unwrap().active_field(),
        DialogField::Cancel
    );
    assert_eq!(
        app.modal.as_ref().unwrap().settings_tab,
        SettingsTab::Executor
    );
    app.handle_key(key(KeyCode::Tab)).expect("wrap in page");
    assert_eq!(
        app.modal.as_ref().unwrap().active_field(),
        DialogField::InheritExecutor
    );
}

/// Tab labels are clickable, and a click on a field of the active tab still
/// focuses that field.
#[test]
fn settings_tab_click_switches_tabs_and_field_click_focuses() {
    let (_dir, mut app) = settings_app();
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");
    let _ = render_at(&mut app, 120, 32);
    let tab_hit = modal_hitbox(&app, HitAction::ModalTab(SettingsTab::Executor));
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: tab_hit.x,
        row: tab_hit.y,
        modifiers: KeyModifiers::NONE,
    })
    .expect("click Executor tab");
    assert_eq!(
        app.modal.as_ref().unwrap().settings_tab,
        SettingsTab::Executor
    );

    let _ = render_at(&mut app, 120, 32);
    let field_hit = modal_hitbox(&app, HitAction::ModalField(DialogField::ExecutorMiddle1));
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: field_hit.x,
        row: field_hit.y,
        modifiers: KeyModifiers::NONE,
    })
    .expect("click Middle 1st slot");
    assert_eq!(
        app.modal.as_ref().unwrap().active_field(),
        DialogField::ExecutorMiddle1
    );
}

/// A validation error names a field that may live on a hidden tab: the
/// dialog must surface that tab with the field focused.
#[test]
fn settings_validation_error_focuses_the_field_tab() {
    let (_dir, mut app) = settings_app();
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");
    {
        let modal = app.modal.as_mut().expect("settings");
        *modal.max_running_total = TextArea::new(vec!["not-a-number".to_string()]);
        modal.set_settings_tab(SettingsTab::Executor);
        modal.field_index = modal.fields().len() - 2;
    }
    app.handle_key(key(KeyCode::Enter)).expect("save rejected");
    let modal = app.modal.as_ref().expect("stays open");
    assert_eq!(modal.settings_tab, SettingsTab::Common);
    assert_eq!(modal.active_field(), DialogField::MaxRunningTotal);
    assert!(modal.error.is_some(), "{:?}", modal.error);
}

/// `Alt+Left/Right` switch the settings tabs from fields that own the plain
/// arrows — a text caret, a per-backend cap textarea, a filtered selector.
#[test]
fn settings_alt_arrows_switch_tabs_from_owning_fields() {
    let (_dir, mut app) = settings_app();
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");

    // From Title (text caret): Alt+Right switches tabs, Alt+Left returns.
    app.handle_key(alt_key(KeyCode::Right)).expect("alt right");
    assert_eq!(
        app.modal.as_ref().unwrap().settings_tab,
        SettingsTab::Designer
    );
    app.handle_key(alt_key(KeyCode::Left)).expect("alt left");
    assert_eq!(
        app.modal.as_ref().unwrap().settings_tab,
        SettingsTab::Common
    );

    // From the per-backend cap textarea (owns the plain arrows).
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::MaxRunningPerBackend);
    app.handle_key(alt_key(KeyCode::Right)).expect("alt right");
    assert_eq!(
        app.modal.as_ref().unwrap().settings_tab,
        SettingsTab::Designer
    );

    // From a filtered selector (owns both arrows).
    let modal = app.modal.as_mut().unwrap();
    modal.set_settings_tab(SettingsTab::Designer);
    modal.focus_field(DialogField::DesignerBackend);
    app.handle_key(alt_key(KeyCode::Left)).expect("alt left");
    assert_eq!(
        app.modal.as_ref().unwrap().settings_tab,
        SettingsTab::Common
    );
}

/// While picking blocks Up/Down walk the form without wrapping and ignore
/// what is inside a block; once inside a selector they move its selection
/// and never leave it, at either edge.
#[test]
fn arrows_pick_blocks_outside_and_stay_inside_a_selector() {
    let (_dir, mut app) = populated_app();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::ChainTo);
    let visible = app
        .modal
        .as_ref()
        .unwrap()
        .visible_options(DialogField::ChainTo);
    assert!(visible.len() >= 2, "need several chain options");
    app.modal
        .as_mut()
        .unwrap()
        .select_option(DialogField::ChainTo, visible[1]);

    // Picking: the arrows walk blocks and leave the selection alone.
    app.handle_key(key(KeyCode::Up)).expect("up");
    assert_eq!(
        app.modal.as_ref().unwrap().active_field(),
        DialogField::Permission
    );
    app.handle_key(key(KeyCode::Down)).expect("down");
    app.handle_key(key(KeyCode::Down)).expect("down");
    assert_eq!(
        app.modal.as_ref().unwrap().active_field(),
        DialogField::TaskOptions
    );
    assert_eq!(app.modal.as_ref().unwrap().chain_selected, visible[1]);
    app.handle_key(key(KeyCode::Up)).expect("back up");

    // Inside: the arrows move the selection and stop at both edges.
    app.handle_key(key(KeyCode::Enter)).expect("step inside");
    for _ in 0..visible.len() + 2 {
        app.handle_key(key(KeyCode::Up)).expect("up");
    }
    let modal = app.modal.as_ref().unwrap();
    assert_eq!(modal.active_field(), DialogField::ChainTo);
    assert_eq!(modal.chain_selected, visible[0]);
    for _ in 0..visible.len() + 2 {
        app.handle_key(key(KeyCode::Down)).expect("down");
    }
    let modal = app.modal.as_ref().unwrap();
    assert_eq!(modal.active_field(), DialogField::ChainTo);
    assert_eq!(modal.chain_selected, *visible.last().unwrap());
    app.handle_key(alt_key(KeyCode::Down)).expect("alt down");
    assert_eq!(
        app.modal.as_ref().unwrap().active_field(),
        DialogField::ChainTo,
        "no chord walks out of a block"
    );

    // Esc steps out; the selection stays.
    app.handle_key(key(KeyCode::Esc)).expect("out");
    let modal = app.modal.as_ref().unwrap();
    assert!(!modal.is_editing());
    assert_eq!(modal.chain_selected, *visible.last().unwrap());

    // The agent popup nests the same two levels: Backend is picked, Down
    // walks to Model without touching the backend.
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::AgentSettings);
    app.handle_key(key(KeyCode::Enter)).expect("open popup");
    let modal = app.modal.as_ref().unwrap();
    assert_eq!(modal.active_field(), DialogField::Backend);
    assert!(!modal.is_editing());
    let backend = modal.backend_selected;
    app.handle_key(key(KeyCode::Down)).expect("down");
    let modal = app.modal.as_ref().unwrap();
    assert_eq!(modal.active_field(), DialogField::Model);
    assert_eq!(modal.backend_selected, backend);
    // Esc while picking closes the popup, not the dialog.
    app.handle_key(key(KeyCode::Esc)).expect("close popup");
    let modal = app.modal.as_ref().unwrap();
    assert!(!modal.popup_open());
    assert_eq!(modal.active_field(), DialogField::AgentSettings);
}

/// Inside a block Tab/Shift+Tab hop straight into the next/previous block's
/// inside; while picking they only move the pick.
#[test]
fn tab_keeps_the_level_it_was_pressed_on() {
    let (_dir, mut app) = app_with_board();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    let modal = app.modal.as_ref().unwrap();
    assert_eq!(modal.active_field(), DialogField::Title);
    assert!(!modal.is_editing(), "the form opens picking blocks");

    app.handle_key(key(KeyCode::Tab)).unwrap();
    let modal = app.modal.as_ref().unwrap();
    assert_eq!(modal.active_field(), DialogField::Description);
    assert!(!modal.is_editing());

    app.handle_key(key(KeyCode::Enter))
        .expect("inside description");
    for c in "first line\nsecond line".chars() {
        let k = if c == '\n' {
            key(KeyCode::Enter)
        } else {
            key(KeyCode::Char(c))
        };
        app.handle_key(k).unwrap();
    }
    app.handle_key(key(KeyCode::Up)).unwrap();
    app.handle_key(key(KeyCode::Up)).unwrap();
    let modal = app.modal.as_ref().unwrap();
    assert_eq!(modal.description.cursor().0, 0);
    assert_eq!(modal.active_field(), DialogField::Description);

    app.handle_key(key(KeyCode::BackTab)).unwrap();
    let modal = app.modal.as_ref().unwrap();
    assert_eq!(modal.active_field(), DialogField::Title);
    assert!(modal.is_editing(), "Shift+Tab lands inside the title");
    app.handle_key(key(KeyCode::Char('x'))).unwrap();
    assert_eq!(app.modal.as_ref().unwrap().title_text(), "x");

    app.handle_key(key(KeyCode::Esc)).unwrap();
    app.handle_key(key(KeyCode::Down)).unwrap();
    app.handle_key(key(KeyCode::Down)).unwrap();
    let modal = app.modal.as_ref().unwrap();
    assert_eq!(modal.active_field(), DialogField::AgentSettings);
    assert!(!modal.is_editing());
}

/// A flag flips on Space while picking, and on Enter (or Space) once
/// inside.
#[test]
fn flags_flip_on_space_outside_and_enter_inside() {
    let (_dir, mut app) = app_with_board();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::Permission);
    app.handle_key(key(KeyCode::Char(' '))).unwrap();
    let modal = app.modal.as_ref().unwrap();
    assert_eq!(modal.permission.as_deref(), Some("readonly"));
    assert!(!modal.is_editing());
    app.handle_key(key(KeyCode::Enter)).expect("inside");
    assert!(app.modal.as_ref().unwrap().is_editing());
    app.handle_key(key(KeyCode::Enter)).expect("flip");
    assert_eq!(
        app.modal.as_ref().unwrap().permission.as_deref(),
        Some("edits")
    );
    app.handle_key(key(KeyCode::Down)).unwrap();
    let modal = app.modal.as_ref().unwrap();
    assert_eq!(modal.active_field(), DialogField::Permission);
    app.handle_key(key(KeyCode::Tab)).unwrap();
    let modal = app.modal.as_ref().unwrap();
    assert_eq!(modal.active_field(), DialogField::ChainTo);
    assert!(modal.is_editing());
    app.handle_key(key(KeyCode::Esc)).unwrap();
    assert!(!app.modal.as_ref().unwrap().is_editing());
}

/// Without tabs `Alt+Left/Right` does nothing: not on the board's columns,
/// not inside a plain dialog, not on a Yes/No confirmation.
#[test]
fn alt_left_right_is_a_noop_without_tabs() {
    let (_dir, mut app) = populated_app();
    let start = (app.focused_column, app.focused_card);
    app.handle_key(alt_key(KeyCode::Left)).unwrap();
    app.handle_key(alt_key(KeyCode::Right)).unwrap();
    assert_eq!((app.focused_column, app.focused_card), start);

    // The plain arrows keep moving columns.
    app.handle_key(key(KeyCode::Right)).unwrap();
    assert_eq!(app.focused_column, start.0 + 1);
    app.handle_key(key(KeyCode::Left)).unwrap();
    assert_eq!(app.focused_column, start.0);

    // A dialog without tabs: field focus and text unchanged.
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    let field_before = app.modal.as_ref().unwrap().active_field();
    let title_before = app.modal.as_ref().unwrap().title.lines().join("\n");
    app.handle_key(alt_key(KeyCode::Left)).unwrap();
    app.handle_key(alt_key(KeyCode::Right)).unwrap();
    assert_eq!(app.modal.as_ref().unwrap().active_field(), field_before);
    assert_eq!(
        app.modal.as_ref().unwrap().title.lines().join("\n"),
        title_before
    );
    app.handle_key(key(KeyCode::Esc)).unwrap();
    assert!(app.modal.is_none(), "clean dialog closed");

    // A Yes/No confirmation: Alt+Left does not flip the selection.
    app.handle_key(key(KeyCode::Char('d')))
        .expect("delete dialog");
    assert!(matches!(
        app.modal.as_ref().unwrap().modal,
        Modal::DeleteConfirm { .. }
    ));
    assert!(!app.modal.as_ref().unwrap().confirm_yes_selected);
    app.handle_key(alt_key(KeyCode::Left)).unwrap();
    assert!(!app.modal.as_ref().unwrap().confirm_yes_selected);
    app.handle_key(key(KeyCode::Left)).unwrap();
    assert!(app.modal.as_ref().unwrap().confirm_yes_selected);
}

/// `Alt+Up/Down` jump between the detail's panels from any caret position
/// (no walking to a panel edge first), and `Alt+Left/Right` — the detail
/// has no tabs — change neither focus nor text. With an open question the
/// answer panel joins the ladder, even from a mid-list variant selection.
#[test]
fn detail_alt_arrows_jump_blocks_and_switch_the_diff_tab() {
    let (_dir, mut app) = open_focused_review_editor("abcdef");
    // Park the caret mid-text: plain Up/Down stay in the editor.
    app.handle_key(key(KeyCode::Home)).unwrap();
    for _ in 0..3 {
        app.handle_key(key(KeyCode::Right)).unwrap();
    }
    app.handle_key(key(KeyCode::Up)).unwrap();
    assert_eq!(
        app.detail.as_ref().unwrap().review_edits.cursor(),
        (0, 0),
        "plain Up stays inside the text"
    );

    app.handle_key(alt_key(KeyCode::Up)).expect("alt up");
    assert_eq!(app.detail.as_ref().unwrap().focus, DetailFocus::Thread);
    app.handle_key(alt_key(KeyCode::Down)).expect("alt down");
    assert_eq!(app.detail.as_ref().unwrap().focus, DetailFocus::Edits);
    // The ends do not wrap.
    app.handle_key(alt_key(KeyCode::Up))
        .expect("no wrap above the thread");
    assert_eq!(app.detail.as_ref().unwrap().focus, DetailFocus::Thread);
    app.handle_key(alt_key(KeyCode::Down)).expect("alt down");
    assert_eq!(app.detail.as_ref().unwrap().focus, DetailFocus::Edits);
    app.handle_key(alt_key(KeyCode::Down))
        .expect("editor is the last block");
    assert_eq!(app.detail.as_ref().unwrap().focus, DetailFocus::Edits);

    // Alt+Left/Right own the Thread │ Diff tabs from any panel: they focus
    // the lower panel and never touch the editor's text.
    let text = app.detail.as_ref().unwrap().review_edits.lines().to_vec();
    app.handle_key(alt_key(KeyCode::Right)).unwrap();
    let detail = app.detail.as_ref().unwrap();
    assert_eq!(detail.focus, DetailFocus::Thread);
    assert!(detail.diff.open, "Alt+→ shows the Diff tab");
    assert_eq!(detail.review_edits.lines(), text, "the editor text stays");
    app.handle_key(alt_key(KeyCode::Right)).unwrap();
    assert!(
        app.detail.as_ref().unwrap().diff.open,
        "Alt+→ does not toggle"
    );
    app.handle_key(alt_key(KeyCode::Left)).unwrap();
    assert!(
        !app.detail.as_ref().unwrap().diff.open,
        "Alt+← shows the Thread"
    );
    app.handle_key(alt_key(KeyCode::Down)).expect("alt down");
    assert_eq!(app.detail.as_ref().unwrap().focus, DetailFocus::Edits);
    app.handle_key(key(KeyCode::Esc)).unwrap();
    assert_eq!(app.detail.as_ref().unwrap().focus, DetailFocus::Thread);
    app.handle_key(key(KeyCode::Esc)).unwrap();
    assert_eq!(app.screen, Screen::Board);

    // The answer panel of an open question sits between thread and editor.
    let (_dir, mut app) = populated_app();
    app.handle_key(key(KeyCode::Enter)).expect("open detail");
    app.handle_key(alt_key(KeyCode::Down)).expect("alt down");
    assert_eq!(app.detail.as_ref().unwrap().focus, DetailFocus::Answer);
    app.handle_key(key(KeyCode::Down)).unwrap();
    assert_eq!(app.detail.as_ref().unwrap().variant_selected, 1);
    app.handle_key(alt_key(KeyCode::Up))
        .expect("out of the variant list");
    assert_eq!(app.detail.as_ref().unwrap().focus, DetailFocus::Thread);
    app.handle_key(alt_key(KeyCode::Down)).expect("alt down");
    assert_eq!(app.detail.as_ref().unwrap().focus, DetailFocus::Answer);
}

/// Edits made on different tabs all live in the one dialog state: they
/// survive a tab round-trip and a single Save persists them together.
#[test]
fn settings_edits_survive_tab_round_trips_and_one_save_persists_all() {
    let (_dir, mut app) = settings_app();
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");
    {
        let modal = app.modal.as_mut().expect("settings");
        modal.set_settings_tab(SettingsTab::Designer);
        modal.designer_enabled = true;
    }
    {
        let modal = app.modal.as_mut().expect("settings");
        modal.set_settings_tab(SettingsTab::Executor);
        let sonnet = modal
            .executor_slot_options
            .iter()
            .position(|option| option.value.as_deref() == Some("claude/sonnet"))
            .expect("claude/sonnet option");
        modal.executor_selected[3] = sonnet;
        *modal.executor_week_threshold = TextArea::new(vec!["9".to_string()]);
    }

    // A round-trip through Common and back must not drop either edit.
    {
        let modal = app.modal.as_mut().expect("settings");
        modal.set_settings_tab(SettingsTab::Common);
        modal.set_settings_tab(SettingsTab::Executor);
    }
    let modal = app.modal.as_ref().expect("settings");
    assert!(modal.designer_enabled);
    assert_eq!(modal.executor_week_threshold.lines(), ["9"]);

    // Save from the Executor tab persists both tabs' edits.
    let modal = app.modal.as_mut().expect("settings");
    modal.field_index = modal.fields().len() - 2;
    app.handle_key(key(KeyCode::Enter)).expect("save settings");
    assert!(app.modal.is_none(), "save should close the dialog");
    let saved = app.ops.config.load_fresh().expect("reload");
    let orch = crate::core::config::OrchestrationSettings::from_mapping(&saved.orchestration);
    assert!(orch.designer.enabled);
    assert_eq!(
        orch.executors
            .cheap
            .first()
            .and_then(|candidate| candidate.backend.as_deref()),
        Some("claude")
    );
    assert_eq!(
        orch.executors
            .cheap
            .first()
            .and_then(|candidate| candidate.model.as_deref()),
        Some("sonnet")
    );
    assert_eq!(orch.executors.thresholds.week_percent, 9.0);
}

/// The four tabs, rendered: the strip, the rule and each tab's page. The
/// limits cache is pinned first so the Executor tab's quota annotations are
/// identical on every machine.
#[test]
fn settings_tab_pages_render() {
    let now = crate::core::limits::now_secs_for_tests();
    let window = |label: &str, remaining: f64| crate::core::limits::LimitWindow {
        label: label.to_string(),
        remaining_percent: remaining,
        resets_at: Some(now + 3_600),
        rolling: false,
    };
    crate::core::limits::set_cached_snapshot_for_tests(crate::core::limits::LimitsSnapshot {
        fetched_at: now,
        providers: vec![
            crate::core::limits::ProviderLimits {
                provider: "claude".to_string(),
                state: crate::core::limits::ProviderState::Ready,
                windows: vec![window("5h", 66.0), window("7d", 95.0)],
                observed_at: None,
            },
            crate::core::limits::ProviderLimits {
                provider: "codex".to_string(),
                state: crate::core::limits::ProviderState::Ready,
                windows: vec![window("5h", 1.0), window("7d", 2.0)],
                observed_at: None,
            },
        ],
    });
    let (_dir, mut app) = settings_app();
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");
    insta::assert_snapshot!("settings_tab_common", render_at(&mut app, 80, 24));
    let modal = app.modal.as_mut().unwrap();
    modal.set_settings_tab(SettingsTab::Designer);
    insta::assert_snapshot!("settings_tab_designer", render_at(&mut app, 80, 24));
    let modal = app.modal.as_mut().unwrap();
    modal.set_settings_tab(SettingsTab::Reviewer);
    insta::assert_snapshot!("settings_tab_reviewer", render_at(&mut app, 80, 24));
    let modal = app.modal.as_mut().unwrap();
    modal.set_settings_tab(SettingsTab::Executor);
    insta::assert_snapshot!("settings_tab_executor", render_at(&mut app, 80, 24));
    let modal = app.modal.as_mut().unwrap();
    modal.set_settings_tab(SettingsTab::Decisions);
    insta::assert_snapshot!("settings_tab_decisions", render_at(&mut app, 80, 24));
    let modal = app.modal.as_mut().unwrap();
    modal.set_settings_tab(SettingsTab::Instructions);
    insta::assert_snapshot!("settings_tab_instructions", render_at(&mut app, 80, 24));
}

/// A settings app whose project carries two tagged decision rules:
/// D-1 "Rust everywhere" (lang, arch) and D-2 "Postgres queue" (storage).
/// D-001's `updated_at` is pinned to 2026-12-08 so the editor snapshot does
/// not move at midnight. D-002 stays stamped with `now()`: the stale-threshold
/// test reads that date and asserts it is not stale.
fn decisions_settings_app() -> (tempfile::TempDir, App) {
    let (dir, app) = settings_app();
    let store = crate::core::decision::DecisionStore::new(dir.path());
    for (title, summary, tags) in [
        (
            "Rust everywhere",
            "Core tooling stays Rust",
            vec!["lang", "arch"],
        ),
        (
            "Postgres queue",
            "Queue rows live in Postgres",
            vec!["storage"],
        ),
    ] {
        store
            .create(crate::core::decision::NewDecision {
                title: title.into(),
                summary: summary.into(),
                body: "body".into(),
                reason: "because".into(),
                status: crate::core::decision::DecisionStatus::Active,
                tags: tags.into_iter().map(Into::into).collect(),
            })
            .expect("create decision");
    }
    // `save` would stamp the file fresh again, so rewrite it directly.
    let mut first = store
        .get(&crate::core::decision::format_id(1))
        .expect("load D-001")
        .expect("D-001 exists");
    first.updated_at = crate::core::timefmt::parse("2026-12-08T00:00:00").expect("pinned date");
    std::fs::write(
        store.dir().join(format!("{}.md", first.id)),
        crate::core::decision::render(&first).expect("render D-001"),
    )
    .expect("rewrite D-001");
    store.rebuild().expect("rebuild decisions");
    (dir, app)
}

fn open_decisions_tab(app: &mut App) {
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");
    assert_eq!(app.modal.as_ref().unwrap().modal, Modal::Settings);
    app.modal
        .as_mut()
        .unwrap()
        .set_settings_tab(SettingsTab::Decisions);
}

#[test]
fn settings_decisions_tab_lists_rows_and_filters_by_any_tag() {
    let (_dir, mut app) = decisions_settings_app();
    open_decisions_tab(&mut app);

    // The leading row creates a record; every decision shows under it.
    let rendered = render_at(&mut app, 100, 40);
    assert!(rendered.contains("New decision"));
    assert!(rendered.contains("Rust everywhere"));
    assert!(rendered.contains("Core tooling stays Rust"));
    assert!(rendered.contains("Postgres queue"));
    assert!(rendered.contains("Filter by tag"));
    assert!(rendered.contains("☐ lang"));

    // Enter steps into the list. Down walks off "New decision" onto the rules.
    let modal = app.modal.as_mut().unwrap();
    modal.focus_field(DialogField::DecisionList);
    assert!(modal.enter_block());
    assert!(modal.decision_new_selected());
    app.handle_key(key(KeyCode::Down)).unwrap();
    app.handle_key(key(KeyCode::Down)).unwrap();
    let modal = app.modal.as_ref().unwrap();
    assert_eq!(modal.decision_selected, 2);
    assert_eq!(
        modal
            .selected_decision()
            .map(|decision| decision.title.as_str()),
        Some("Postgres queue")
    );

    // The tag checklist filters on any selected tag.
    let modal = app.modal.as_mut().unwrap();
    modal.focus_field(DialogField::DecisionTags);
    assert!(modal.enter_block());
    app.handle_key(key(KeyCode::Down)).unwrap(); // lang
    app.handle_key(key(KeyCode::Char(' '))).unwrap();
    let rendered = render_at(&mut app, 100, 40);
    assert!(rendered.contains("Rust everywhere"));
    assert!(!rendered.contains("Postgres queue"));
    let modal = app.modal.as_ref().unwrap();
    assert_eq!(
        modal
            .selected_decision()
            .map(|decision| decision.title.as_str()),
        Some("Rust everywhere"),
        "filtering keeps the selected decision visible"
    );

    app.handle_key(key(KeyCode::Down)).unwrap(); // storage
    app.handle_key(key(KeyCode::Char(' '))).unwrap();
    let rendered = render_at(&mut app, 100, 40);
    assert!(rendered.contains("Rust everywhere"));
    assert!(
        rendered.contains("Postgres queue"),
        "match any selected tag"
    );

    app.handle_key(key(KeyCode::Up)).unwrap(); // lang
    app.handle_key(key(KeyCode::Char(' '))).unwrap();
    let rendered = render_at(&mut app, 100, 40);
    assert!(!rendered.contains("Rust everywhere"));
    assert!(rendered.contains("Postgres queue"));
    let modal = app.modal.as_ref().unwrap();
    assert_eq!(
        modal
            .selected_decision()
            .map(|decision| decision.title.as_str()),
        Some("Postgres queue"),
        "a filtered-out selection falls back to the clamped slot"
    );

    app.handle_key(key(KeyCode::Down)).unwrap(); // storage
    app.handle_key(key(KeyCode::Char(' '))).unwrap();
    let rendered = render_at(&mut app, 100, 40);
    assert!(rendered.contains("Rust everywhere"));
    assert!(rendered.contains("Postgres queue"), "no tag shows all");
}

#[test]
fn settings_decisions_tab_resets_filter_when_settings_reopen() {
    let (_dir, mut app) = decisions_settings_app();
    open_decisions_tab(&mut app);
    let modal = app.modal.as_mut().unwrap();
    modal.focus_field(DialogField::DecisionTags);
    assert!(modal.enter_block());
    app.handle_key(key(KeyCode::Down)).unwrap(); // lang
    app.handle_key(key(KeyCode::Char(' '))).unwrap();
    assert!(!render_at(&mut app, 100, 40).contains("Postgres queue"));

    // Esc leaves the block, Esc closes the dialog; a browse filter is not
    // a dirty edit, so the close needs no confirmation.
    app.handle_key(key(KeyCode::Esc)).unwrap();
    app.handle_key(key(KeyCode::Esc)).unwrap();
    assert!(app.modal.is_none());

    open_decisions_tab(&mut app);
    let modal = app.modal.as_ref().unwrap();
    assert!(modal.decision_tags.iter().all(|row| !row.selected));
    assert_eq!(modal.decision_selected, 0);
    assert!(render_at(&mut app, 100, 40).contains("Postgres queue"));
}

/// Click on either line of a two-line decision row — the title line or the
/// summary line — selects that decision, not its neighbour.
#[test]
fn settings_decisions_tab_clicks_select_the_clicked_two_line_row() {
    let (_dir, mut app) = decisions_settings_app();
    open_decisions_tab(&mut app);
    let modal = app.modal.as_mut().unwrap();
    modal.focus_field(DialogField::DecisionList);

    let buffer = rendered_buffer(&mut app, 100, 40);
    let row_hitbox = |app: &App, index: usize| {
        app.hitboxes
            .iter()
            .find(|hitbox| {
                matches!(
                    hitbox.action,
                    HitAction::ModalOption {
                        field: DialogField::DecisionList,
                        index: found,
                    } if found == index
                )
            })
            .copied()
            .expect("decision row hitbox")
    };
    let click = |app: &mut App, x: u16, y: u16| {
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        })
        .expect("click decision row");
    };

    // The leading row is one line. A click opens a blank record.
    let hit = row_hitbox(&app, 0);
    assert_eq!(hit.area.height, 1);
    assert!(row_text(&buffer, hit.area.y).contains("New decision"));
    click(&mut app, hit.area.x, hit.area.y);
    {
        let modal = app.modal.as_ref().unwrap();
        assert!(modal.popup_open());
        assert!(
            modal
                .decision_edits()
                .expect("blank edits")
                .snapshot
                .is_none()
        );
    }
    app.handle_key(key(KeyCode::Esc)).unwrap();
    let buffer = rendered_buffer(&mut app, 100, 40);

    // Each rule hitbox spans both of its lines.
    let hit = row_hitbox(&app, 1);
    assert_eq!(hit.area.height, 2);
    assert!(row_text(&buffer, hit.area.y).contains("Rust everywhere"));
    click(&mut app, hit.area.x, hit.area.y);
    {
        let modal = app.modal.as_ref().unwrap();
        assert_eq!(modal.decision_selected, 1);
        assert_eq!(
            modal
                .selected_decision()
                .map(|decision| decision.title.as_str()),
            Some("Rust everywhere")
        );
    }

    // ...so the summary line of the first rule still selects that rule
    // instead of bleeding into the next one.
    let hit = row_hitbox(&app, 1);
    assert!(row_text(&buffer, hit.area.y + 1).contains("Core tooling stays Rust"));
    click(&mut app, hit.area.x, hit.area.y + 1);
    {
        let modal = app.modal.as_ref().unwrap();
        assert_eq!(modal.decision_selected, 1);
        assert_eq!(
            modal
                .selected_decision()
                .map(|decision| decision.title.as_str()),
            Some("Rust everywhere")
        );
    }

    // And the summary line of the second rule selects the second rule.
    let hit = row_hitbox(&app, 2);
    assert_eq!(hit.area.height, 2);
    click(&mut app, hit.area.x, hit.area.y + 1);
    {
        let modal = app.modal.as_ref().unwrap();
        assert_eq!(modal.decision_selected, 2);
        assert_eq!(
            modal
                .selected_decision()
                .map(|decision| decision.title.as_str()),
            Some("Postgres queue")
        );
    }
}

/// The row hitboxes follow the tag filter: a click lands on the filtered
/// row under the pointer, not on the slot the unfiltered list would have.
#[test]
fn settings_decisions_tab_clicks_select_through_the_tag_filter() {
    let (_dir, mut app) = decisions_settings_app();
    open_decisions_tab(&mut app);
    {
        let modal = app.modal.as_mut().unwrap();
        modal.focus_field(DialogField::DecisionTags);
        assert!(modal.enter_block());
    }
    app.handle_key(key(KeyCode::Down)).unwrap(); // lang
    app.handle_key(key(KeyCode::Down)).unwrap(); // storage
    app.handle_key(key(KeyCode::Char(' '))).unwrap();
    let modal = app.modal.as_mut().unwrap();
    modal.focus_field(DialogField::DecisionList);

    let buffer = rendered_buffer(&mut app, 100, 40);
    let hit = app
        .hitboxes
        .iter()
        .find(|hitbox| {
            matches!(
                hitbox.action,
                HitAction::ModalOption {
                    field: DialogField::DecisionList,
                    index: 1,
                }
            )
        })
        .copied()
        .expect("filtered decision row hitbox");
    assert_eq!(hit.area.height, 2);
    assert!(row_text(&buffer, hit.area.y).contains("Postgres queue"));
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: hit.area.x,
        row: hit.area.y + 1,
        modifiers: KeyModifiers::NONE,
    })
    .expect("click filtered row");
    let modal = app.modal.as_ref().unwrap();
    assert_eq!(modal.decision_selected, 1);
    assert_eq!(
        modal
            .selected_decision()
            .map(|decision| decision.title.as_str()),
        Some("Postgres queue")
    );
}

/// With more decisions than the viewport shows, the row hitboxes follow the
/// scroll: every visible row's two lines match the rule rendered there.
#[test]
fn settings_decisions_tab_clicks_track_a_scrolled_two_line_list() {
    let (dir, mut app) = settings_app();
    let store = crate::core::decision::DecisionStore::new(dir.path());
    for n in 1..=7 {
        store
            .create(crate::core::decision::NewDecision {
                title: format!("Rule {n}"),
                summary: format!("Summary {n}"),
                body: "body".into(),
                reason: "because".into(),
                status: crate::core::decision::DecisionStatus::Active,
                tags: Vec::new(),
            })
            .expect("create decision");
    }
    open_decisions_tab(&mut app);
    {
        let modal = app.modal.as_mut().unwrap();
        modal.focus_field(DialogField::DecisionList);
        assert!(modal.enter_block());
    }
    app.handle_key(key(KeyCode::End)).unwrap(); // scroll to the last row

    // Walk the visible rows bottom-up so every click leaves the next row
    // on screen, re-rendering between clicks the way the live TUI does.
    for index in (3..=7).rev() {
        let expected_title = format!("Rule {index}");
        let buffer = rendered_buffer(&mut app, 100, 40);
        let hit = app
            .hitboxes
            .iter()
            .find(|hitbox| {
                matches!(
                    hitbox.action,
                    HitAction::ModalOption {
                        field: DialogField::DecisionList,
                        index: found,
                    } if found == index
                )
            })
            .copied()
            .expect("scrolled decision row hitbox");
        assert_eq!(hit.area.height, 2);
        // Both lines of the hitbox sit on the rule it selects: the title
        // line and the summary line beneath it.
        assert!(
            row_text(&buffer, hit.area.y).contains(&format!("Rule {index}")),
            "row hitbox {index} must start on its own title line"
        );
        assert!(
            row_text(&buffer, hit.area.y + 1).contains(&format!("Summary {index}")),
            "row hitbox {index} must cover its own summary line"
        );
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: hit.area.x,
            row: hit.area.y + 1,
            modifiers: KeyModifiers::NONE,
        })
        .expect("click scrolled row");
        let modal = app.modal.as_ref().unwrap();
        assert_eq!(modal.decision_selected, index);
        assert_eq!(
            modal
                .selected_decision()
                .map(|decision| decision.title.as_str()),
            Some(expected_title.as_str()),
        );
    }
}

#[test]
fn decisions_popup_opens_on_enter_and_n_and_cancels_without_changes() {
    let (dir, mut app) = decisions_settings_app();
    let store = crate::core::decision::DecisionStore::new(dir.path());
    open_decisions_tab(&mut app);

    // The leading row opens a blank record; Down reaches the rules.
    let modal = app.modal.as_mut().unwrap();
    modal.focus_field(DialogField::DecisionList);
    assert!(modal.enter_block());
    app.handle_key(key(KeyCode::Enter)).unwrap();
    {
        let modal = app.modal.as_ref().unwrap();
        assert!(modal.popup_open());
        assert!(
            modal
                .decision_edits()
                .expect("blank edits")
                .snapshot
                .is_none()
        );
    }
    app.handle_key(key(KeyCode::Esc)).unwrap();
    app.handle_key(key(KeyCode::Down)).unwrap(); // D-001
    app.handle_key(key(KeyCode::Down)).unwrap(); // D-002
    app.handle_key(key(KeyCode::Enter)).unwrap();
    {
        let modal = app.modal.as_ref().unwrap();
        assert!(modal.popup_open());
        assert_eq!(modal.active_field(), DialogField::DecisionTitle);
        let edits = modal.decision_edits().expect("popup edits");
        assert_eq!(
            edits.snapshot.as_ref().map(|d| d.id.as_str()),
            Some("D-002")
        );
        assert_eq!(edits.title, "Postgres queue");
        assert_eq!(edits.status, crate::core::decision::DecisionStatus::Active);
    }
    assert!(render_at(&mut app, 100, 40).contains("D-002 · last change"));

    // Typing edits the staged copy only; Esc leaves the block, Esc cancels.
    type_text(&mut app, "X");
    app.handle_key(key(KeyCode::Esc)).unwrap();
    app.handle_key(key(KeyCode::Esc)).unwrap();
    {
        let modal = app.modal.as_ref().unwrap();
        assert!(!modal.popup_open());
        assert_eq!(modal.active_field(), DialogField::DecisionList);
    }
    let decision = store.get("D-002").unwrap().expect("decision survives");
    assert_eq!(decision.title, "Postgres queue");

    // `n` opens a blank record; cancelling it creates nothing.
    app.handle_key(key(KeyCode::Char('n'))).unwrap();
    {
        let modal = app.modal.as_ref().unwrap();
        assert!(modal.popup_open());
        let edits = modal.decision_edits().expect("blank edits");
        assert!(edits.snapshot.is_none());
        assert_eq!(edits.title, "");
        assert_eq!(edits.status, crate::core::decision::DecisionStatus::Active);
    }
    assert!(render_at(&mut app, 100, 40).contains("New decision"));
    app.handle_key(key(KeyCode::Esc)).unwrap();
    assert!(!app.modal.as_ref().unwrap().popup_open());
    assert!(store.get("D-003").unwrap().is_none());
}

#[test]
fn decisions_popup_creates_a_record_and_refreshes_rows_and_tags() {
    let (dir, mut app) = decisions_settings_app();
    let store = crate::core::decision::DecisionStore::new(dir.path());
    open_decisions_tab(&mut app);

    app.handle_key(key(KeyCode::Char('n'))).unwrap();

    // An empty title refuses the save and keeps the popup open.
    app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL))
        .unwrap();
    {
        let modal = app.modal.as_ref().unwrap();
        assert!(modal.popup_open());
        assert_eq!(modal.active_field(), DialogField::DecisionTitle);
    }
    assert!(
        render_at(&mut app, 100, 40).contains("single non-empty line"),
        "empty-title error on screen"
    );
    assert!(store.get("D-003").unwrap().is_none());

    // Fill the record: Title → Summary → Body → Reason → Tags → Status.
    type_text(&mut app, "No Windows-only steps");
    app.handle_key(key(KeyCode::Tab)).unwrap();
    type_text(&mut app, "CI runs on Linux");
    app.handle_key(key(KeyCode::Tab)).unwrap();
    type_text(&mut app, "Every workflow step runs in containers.");
    app.handle_key(key(KeyCode::Tab)).unwrap();
    type_text(&mut app, "Reproducibility");
    app.handle_key(key(KeyCode::Tab)).unwrap();
    type_text(&mut app, "ci, windows");
    app.handle_key(key(KeyCode::Tab)).unwrap();
    app.handle_key(key(KeyCode::Char(' '))).unwrap(); // Active → Superseded
    // Esc leaves the block, Down walks to Save; Enter only presses a button
    // from block-pick mode (the same flow as the Options popup).
    app.handle_key(key(KeyCode::Esc)).unwrap();
    app.handle_key(key(KeyCode::Down)).unwrap(); // to Save
    assert_eq!(
        app.modal.as_ref().unwrap().active_field(),
        DialogField::Confirm
    );
    assert_eq!(
        app.modal
            .as_ref()
            .unwrap()
            .decision_edits()
            .expect("edits")
            .status,
        crate::core::decision::DecisionStatus::Superseded
    );
    app.handle_key(key(KeyCode::Enter)).unwrap();
    assert!(!app.modal.as_ref().unwrap().popup_open());

    let created = store.get("D-003").unwrap().expect("created");
    assert_eq!(created.title, "No Windows-only steps");
    assert_eq!(created.summary, "CI runs on Linux");
    assert_eq!(created.body, "Every workflow step runs in containers.");
    assert_eq!(created.reason, "Reproducibility");
    assert_eq!(created.tags, vec!["ci", "windows"]);
    assert_eq!(
        created.status,
        crate::core::decision::DecisionStatus::Superseded
    );

    // The tab shows the new record and its tags joined the checklist.
    let modal = app.modal.as_ref().unwrap();
    assert!(modal.decisions.iter().any(|d| d.id == "D-003"));
    assert!(modal.decision_tags.iter().any(|row| row.tag == "ci"));
    assert!(modal.decision_tags.iter().any(|row| row.tag == "windows"));
    assert_eq!(
        modal
            .selected_decision()
            .map(|decision| decision.title.as_str()),
        Some("No Windows-only steps"),
        "selection follows the saved record"
    );
    let rendered = render_at(&mut app, 100, 40);
    assert!(rendered.contains("No Windows-only steps"));
    assert!(rendered.contains("☐ windows"));
}

#[test]
fn decisions_popup_edits_an_existing_record_via_ctrl_s() {
    let (dir, mut app) = decisions_settings_app();
    let store = crate::core::decision::DecisionStore::new(dir.path());
    open_decisions_tab(&mut app);

    let modal = app.modal.as_mut().unwrap();
    modal.focus_field(DialogField::DecisionList);
    assert!(modal.enter_block());
    app.handle_key(key(KeyCode::Down)).unwrap(); // off "New decision", onto D-001
    app.handle_key(key(KeyCode::Enter)).unwrap(); // D-001 under the cursor
    assert!(app.modal.as_ref().unwrap().popup_open());
    let before = store.get("D-001").unwrap().unwrap();

    // Title → Summary → Body → Reason → TagList, then replace the tags.
    for _ in 0..4 {
        app.handle_key(key(KeyCode::Down)).unwrap();
    }
    assert_eq!(
        app.modal.as_ref().unwrap().active_field(),
        DialogField::DecisionTagList
    );
    // The prefilled field starts with the cursor at line start: step inside
    // the block, jump to the end, then append.
    app.handle_key(key(KeyCode::Enter)).unwrap();
    app.handle_key(key(KeyCode::End)).unwrap();
    type_text(&mut app, ", tooling");
    app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(!app.modal.as_ref().unwrap().popup_open());

    let edited = store.get("D-001").unwrap().unwrap();
    assert_eq!(edited.title, "Rust everywhere", "title untouched");
    assert_eq!(edited.tags, vec!["lang", "arch", "tooling"]);
    assert_eq!(edited.created_at, before.created_at, "created_at survives");
    let modal = app.modal.as_ref().unwrap();
    assert_eq!(
        modal
            .selected_decision()
            .map(|decision| decision.id.as_str()),
        Some("D-001"),
        "selection stays on the edited record"
    );
}

#[test]
fn decision_tag_editor_text_round_trips_comma_bearing_tags() {
    use super::dialogs::{decision_tags_editor_text, parse_decision_tags_editor_text};

    // Ordinary entry is unchanged: plain commas split into separate tags.
    assert_eq!(
        parse_decision_tags_editor_text("ci, windows"),
        vec!["ci", "windows"]
    );
    assert_eq!(parse_decision_tags_editor_text("rust,"), vec!["rust"]);
    assert_eq!(parse_decision_tags_editor_text(""), Vec::<String>::new());

    // The staged text escapes commas inside a stored tag; the round trip
    // through the editor keeps it one tag next to plain tags.
    let tags = vec!["lang".to_owned(), "ci, windows".to_owned()];
    let text = decision_tags_editor_text(&tags);
    assert_eq!(text, "lang, ci\\, windows");
    assert_eq!(parse_decision_tags_editor_text(&text), tags);

    // A lone comma tag and a literal-backslash tag round trip too.
    for tags in [vec!["a,b".to_owned()], vec!["C:\\path".to_owned()]] {
        assert_eq!(
            parse_decision_tags_editor_text(&decision_tags_editor_text(&tags)),
            tags
        );
    }

    // A typed escape is the deliberate way to enter a comma tag, while a
    // backslash that escapes nothing keeps its literal meaning.
    assert_eq!(parse_decision_tags_editor_text("a\\,b"), vec!["a,b"]);
    assert_eq!(
        parse_decision_tags_editor_text("C:\\path"),
        vec!["C:\\path"]
    );
}

#[test]
fn decisions_popup_preserves_comma_bearing_tags_through_edit_and_save() {
    let (dir, mut app) = decisions_settings_app();
    let store = crate::core::decision::DecisionStore::new(dir.path());
    store
        .create(crate::core::decision::NewDecision {
            title: "Comma tag rule".into(),
            summary: "Carries a tag with a comma".into(),
            body: "body".into(),
            reason: "because".into(),
            status: crate::core::decision::DecisionStatus::Active,
            tags: vec!["rust".into(), "ci, windows".into()],
        })
        .expect("create decision");
    open_decisions_tab(&mut app);

    // Select the new row (third in numeric-id order) and open the editor.
    let modal = app.modal.as_mut().unwrap();
    modal.focus_field(DialogField::DecisionList);
    assert!(modal.enter_block());
    app.handle_key(key(KeyCode::Down)).unwrap();
    app.handle_key(key(KeyCode::Down)).unwrap();
    app.handle_key(key(KeyCode::Down)).unwrap();
    app.handle_key(key(KeyCode::Enter)).unwrap();
    assert!(app.modal.as_ref().unwrap().popup_open());

    // The staged tag field keeps the comma tag escaped; saving without
    // touching it stores the same two tags.
    {
        let modal = app.modal.as_ref().unwrap();
        assert_eq!(
            modal.decision_edits().expect("edits").tags,
            vec!["rust", "ci, windows"]
        );
    }
    app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(!app.modal.as_ref().unwrap().popup_open());
    let saved = store.get("D-003").unwrap().expect("saved");
    assert_eq!(
        saved.tags,
        vec!["rust".to_owned(), "ci, windows".to_owned()]
    );

    // Reopen and append an ordinary tag: the appended comma splits while the
    // escaped comma stays inside the one tag.
    let modal = app.modal.as_mut().unwrap();
    modal.focus_field(DialogField::DecisionList);
    assert!(modal.enter_block());
    app.handle_key(key(KeyCode::Down)).unwrap();
    app.handle_key(key(KeyCode::Down)).unwrap();
    app.handle_key(key(KeyCode::Enter)).unwrap();
    for _ in 0..4 {
        app.handle_key(key(KeyCode::Down)).unwrap();
    }
    assert_eq!(
        app.modal.as_ref().unwrap().active_field(),
        DialogField::DecisionTagList
    );
    app.handle_key(key(KeyCode::Enter)).unwrap();
    app.handle_key(key(KeyCode::End)).unwrap();
    type_text(&mut app, ", tooling");
    app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL))
        .unwrap();
    let edited = store.get("D-003").unwrap().unwrap();
    assert_eq!(
        edited.tags,
        vec![
            "rust".to_owned(),
            "ci, windows".to_owned(),
            "tooling".to_owned()
        ]
    );
}

#[test]
fn decisions_popup_delete_cancel_confirm_and_last_item() {
    let (dir, mut app) = decisions_settings_app();
    let store = crate::core::decision::DecisionStore::new(dir.path());
    open_decisions_tab(&mut app);
    let modal = app.modal.as_mut().unwrap();
    modal.focus_field(DialogField::DecisionTags);
    assert!(modal.enter_block());
    app.handle_key(key(KeyCode::Down)).unwrap(); // lang
    app.handle_key(key(KeyCode::Char(' '))).unwrap();
    let modal = app.modal.as_mut().unwrap();
    modal.focus_field(DialogField::DecisionList);
    assert!(modal.enter_block());
    app.handle_key(key(KeyCode::Down)).unwrap(); // off "New decision", onto D-001
    app.handle_key(key(KeyCode::Enter)).unwrap();
    type_text(&mut app, "X");
    let staged = app.modal.as_ref().unwrap().decision_edits().unwrap().title;
    let delete = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
    app.handle_key(delete).unwrap();
    assert!(render_at(&mut app, 100, 40).contains("Delete decision D-001?"));
    app.handle_key(key(KeyCode::Enter)).unwrap(); // default No
    assert_eq!(
        app.modal.as_ref().unwrap().decision_edits().unwrap().title,
        staged
    );
    assert_eq!(
        store.get("D-001").unwrap().unwrap().title,
        "Rust everywhere"
    );

    app.handle_key(delete).unwrap();
    app.handle_key(key(KeyCode::Char('y'))).unwrap();
    assert!(store.get("D-001").unwrap().is_none());
    assert!(store.get("D-002").unwrap().is_some());
    let modal = app.modal.as_ref().unwrap();
    assert!(!modal.popup_open());
    assert_eq!(modal.selected_decision().unwrap().id, "D-002");
    assert_eq!(modal.decision_selected, 1);

    let modal = app.modal.as_mut().unwrap();
    modal.focus_field(DialogField::DecisionList);
    assert!(modal.enter_block());
    app.handle_key(key(KeyCode::Enter)).unwrap();
    app.handle_key(delete).unwrap();
    app.handle_key(key(KeyCode::Char('y'))).unwrap();
    let modal = app.modal.as_ref().unwrap();
    assert!(!modal.popup_open());
    assert!(modal.selected_decision().is_none());
    assert_eq!(modal.decision_selected, 0);
    assert!(store.get("D-002").unwrap().is_none());

    app.handle_key(key(KeyCode::Char('n'))).unwrap();
    app.handle_key(delete).unwrap();
    assert!(!app.modal.as_ref().unwrap().decision_delete_confirm);
    assert!(!render_at(&mut app, 100, 40).contains("Ctrl+D delete"));
}

#[test]
fn decisions_popup_delete_missing_keeps_editor_and_edits() {
    let (dir, mut app) = decisions_settings_app();
    let store = crate::core::decision::DecisionStore::new(dir.path());
    open_decisions_tab(&mut app);
    let modal = app.modal.as_mut().unwrap();
    modal.focus_field(DialogField::DecisionList);
    assert!(modal.enter_block());
    app.handle_key(key(KeyCode::Down)).unwrap(); // off "New decision", onto D-001
    app.handle_key(key(KeyCode::Enter)).unwrap();
    type_text(&mut app, "X");
    let staged = app.modal.as_ref().unwrap().decision_edits().unwrap().title;
    assert!(store.delete("D-001").unwrap());
    app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL))
        .unwrap();
    app.handle_key(key(KeyCode::Char('y'))).unwrap();
    let modal = app.modal.as_ref().unwrap();
    assert!(modal.popup_open());
    assert_eq!(modal.decision_edits().unwrap().title, staged);
    assert!(modal.error.as_deref().unwrap().contains("not found"));
}

#[test]
fn decisions_popup_stale_save_is_refused_and_keeps_unsaved_input() {
    let (dir, mut app) = decisions_settings_app();
    let store = crate::core::decision::DecisionStore::new(dir.path());
    open_decisions_tab(&mut app);
    let modal = app.modal.as_mut().unwrap();
    modal.focus_field(DialogField::DecisionList);
    assert!(modal.enter_block());
    app.handle_key(key(KeyCode::Down)).unwrap(); // off "New decision", onto D-001
    app.handle_key(key(KeyCode::Enter)).unwrap(); // D-001 under the cursor
    type_text(&mut app, "X");
    let staged = app.modal.as_ref().unwrap().decision_edits().unwrap().title;

    // Another writer lands while the popup is open.
    store
        .update("D-001", None, |decision| {
            decision.summary = "Changed underneath".into();
            Ok(())
        })
        .unwrap();

    app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL))
        .unwrap();
    let modal = app.modal.as_ref().unwrap();
    assert!(modal.popup_open(), "a stale save keeps the editor open");
    assert_eq!(modal.decision_edits().unwrap().title, staged);
    let error = modal.error.as_deref().expect("the conflict is reported");
    assert!(error.contains("changed elsewhere"), "{error}");

    let decision = store.get("D-001").unwrap().unwrap();
    assert_eq!(decision.title, "Rust everywhere", "stale title not written");
    assert_eq!(decision.summary, "Changed underneath");
}

#[test]
fn decisions_popup_save_after_an_external_delete_is_refused() {
    let (dir, mut app) = decisions_settings_app();
    let store = crate::core::decision::DecisionStore::new(dir.path());
    open_decisions_tab(&mut app);
    let modal = app.modal.as_mut().unwrap();
    modal.focus_field(DialogField::DecisionList);
    assert!(modal.enter_block());
    app.handle_key(key(KeyCode::Down)).unwrap(); // off "New decision", onto D-001
    app.handle_key(key(KeyCode::Enter)).unwrap(); // D-001 under the cursor
    type_text(&mut app, "X");
    let staged = app.modal.as_ref().unwrap().decision_edits().unwrap().title;
    assert!(store.delete("D-001").unwrap());

    app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL))
        .unwrap();
    let modal = app.modal.as_ref().unwrap();
    assert!(modal.popup_open(), "a refused save keeps the editor open");
    assert_eq!(modal.decision_edits().unwrap().title, staged);
    let error = modal.error.as_deref().expect("the conflict is reported");
    assert!(error.contains("not found"), "{error}");
    assert!(store.get("D-001").unwrap().is_none());
}

#[test]
fn decisions_popup_description_grows_with_wrapped_text() {
    let (_dir, mut app) = decisions_settings_app();
    open_decisions_tab(&mut app);
    let modal = app.modal.as_mut().unwrap();
    modal.focus_field(DialogField::DecisionList);
    assert!(modal.enter_block());
    app.handle_key(key(KeyCode::Enter)).unwrap();
    for _ in 0..2 {
        app.handle_key(key(KeyCode::Tab)).unwrap();
    }
    let height = |app: &mut App, width| {
        let _ = render_at(app, width, 80);
        modal_hitbox(app, HitAction::ModalField(DialogField::DecisionBody)).height - 2
    };
    assert_eq!(height(&mut app, 120), 5);
    app.handle_paste(&"word ".repeat(120)).unwrap();
    let wide = height(&mut app, 120);
    assert!(wide > 5);
    assert!(height(&mut app, 90) > wide);
    app.handle_paste(&"\nline".repeat(16)).unwrap();
    assert_eq!(height(&mut app, 120), 15);
}

#[test]
fn decisions_popup_renders_the_record_editor() {
    let (_dir, mut app) = decisions_settings_app();
    open_decisions_tab(&mut app);
    let modal = app.modal.as_mut().unwrap();
    modal.focus_field(DialogField::DecisionList);
    assert!(modal.enter_block());
    app.handle_key(key(KeyCode::Down)).unwrap(); // off "New decision", onto D-001
    app.handle_key(key(KeyCode::Enter)).unwrap(); // D-001 under the cursor
    insta::assert_snapshot!("decisions_popup_editor", render_at(&mut app, 100, 40));
}

#[test]
fn settings_decisions_tab_dates_turn_red_past_the_global_threshold() {
    let (_dir, mut app) = decisions_settings_app();
    let store = crate::core::decision::DecisionStore::new(_dir.path());
    let fresh_date = store
        .get(&crate::core::decision::format_id(2))
        .unwrap()
        .unwrap()
        .updated_at
        .format("%d.%m.%Y")
        .to_string();
    {
        // Age D-1 well past the threshold, written straight to the file
        // because `save` would stamp it fresh again.
        let mut decision = store
            .get(&crate::core::decision::format_id(1))
            .unwrap()
            .unwrap();
        decision.updated_at = crate::core::timefmt::now() - chrono::Duration::days(100);
        let old_date = decision.updated_at.format("%d.%m.%Y").to_string();
        std::fs::write(
            store.dir().join(format!("{}.md", decision.id)),
            crate::core::decision::render(&decision).unwrap(),
        )
        .unwrap();
        store.rebuild().unwrap();

        open_decisions_tab(&mut app);
        // The global threshold (default 60) is captured at open; 0 disables.
        let modal = app.modal.as_ref().unwrap();
        assert_eq!(
            modal.decision_stale_threshold,
            crate::core::global::DEFAULT_DECISION_STALE_DAYS
        );
        assert!(modal.decision_is_stale(&modal.decisions[0], crate::core::timefmt::now()));

        let rendered = render_at(&mut app, 100, 40);
        let row = rendered
            .lines()
            .enumerate()
            .find(|(_, line)| line.contains("Rust everywhere"))
            .expect("stale decision row on screen");
        let y = row.0 as u16;
        let x = row.1.find(&old_date).expect("stale date on the title line") as u16;
        assert_eq!(style_at(&mut app, 100, 40, x, y).fg, Some(app.theme.err));

        let row = rendered
            .lines()
            .enumerate()
            .find(|(_, line)| line.contains("Postgres queue"))
            .expect("fresh decision row on screen");
        let y = row.0 as u16;
        let x = row
            .1
            .find(&fresh_date)
            .expect("fresh date on the title line") as u16;
        assert_eq!(style_at(&mut app, 100, 40, x, y).fg, Some(app.theme.muted));
    }
}

#[test]
fn decisions_popup_delete_refuses_an_unseen_replacement_and_tells_how_to_reload() {
    let (dir, mut app) = decisions_settings_app();
    let store = crate::core::decision::DecisionStore::new(dir.path());
    open_decisions_tab(&mut app);
    let modal = app.modal.as_mut().unwrap();
    modal.focus_field(DialogField::DecisionList);
    assert!(modal.enter_block());
    app.handle_key(key(KeyCode::Down)).unwrap(); // off "New decision", onto D-001
    app.handle_key(key(KeyCode::Enter)).unwrap(); // D-001 under the cursor
    type_text(&mut app, "X");
    let staged = app.modal.as_ref().unwrap().decision_edits().unwrap().title;

    // A sync collision renumbering seats another rule under D-001 while the
    // editor shows the old one.
    let mut winner = store.get("D-001").unwrap().unwrap();
    winner.title = "The winner".into();
    winner.summary = "written by sync".into();
    std::fs::write(
        store.dir().join("D-001.md"),
        crate::core::decision::render(&winner).unwrap(),
    )
    .unwrap();

    app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL))
        .unwrap();
    app.handle_key(key(KeyCode::Char('y'))).unwrap();
    let modal = app.modal.as_ref().unwrap();
    assert!(modal.popup_open(), "a refused delete keeps the editor");
    assert!(!modal.decision_delete_confirm);
    assert_eq!(modal.decision_edits().unwrap().title, staged);
    let error = modal.error.as_deref().expect("the refusal is reported");
    assert!(error.contains("delete refused"), "{error}");
    assert!(error.contains("reopen to reload"), "{error}");
    let rendered = render_at(&mut app, 100, 40);
    assert!(
        rendered.contains("reopen to reload"),
        "the way out is on screen, not cut off: {rendered}"
    );
    assert_eq!(store.get("D-001").unwrap().unwrap().title, "The winner");

    // The same record, reloaded, deletes; the editor closes. Esc leaves the
    // block, Esc again closes the popup.
    app.handle_key(key(KeyCode::Esc)).unwrap();
    app.handle_key(key(KeyCode::Esc)).unwrap();
    assert!(!app.modal.as_ref().unwrap().popup_open());
    let modal = app.modal.as_mut().unwrap();
    modal.focus_field(DialogField::DecisionList);
    assert!(modal.enter_block());
    app.handle_key(key(KeyCode::Enter)).unwrap();
    app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL))
        .unwrap();
    app.handle_key(key(KeyCode::Char('y'))).unwrap();
    assert!(store.get("D-001").unwrap().is_none());
    assert!(!app.modal.as_ref().unwrap().popup_open());
}

#[test]
fn decisions_popup_refused_save_tells_how_to_reload() {
    let (dir, mut app) = decisions_settings_app();
    let store = crate::core::decision::DecisionStore::new(dir.path());
    open_decisions_tab(&mut app);
    let modal = app.modal.as_mut().unwrap();
    modal.focus_field(DialogField::DecisionList);
    assert!(modal.enter_block());
    app.handle_key(key(KeyCode::Down)).unwrap(); // off "New decision", onto D-001
    app.handle_key(key(KeyCode::Enter)).unwrap();
    store
        .update("D-001", None, |decision| {
            decision.summary = "Changed underneath".into();
            Ok(())
        })
        .unwrap();
    app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL))
        .unwrap();
    let error = app
        .modal
        .as_ref()
        .unwrap()
        .error
        .as_deref()
        .unwrap()
        .to_string();
    assert!(error.contains("save refused"), "{error}");
    assert!(error.contains("reopen to reload"), "{error}");
    assert!(
        render_at(&mut app, 100, 40).contains("reopen to reload"),
        "the way out is on screen"
    );
}

#[test]
fn decisions_popup_delete_button_opens_the_confirm_by_keyboard_and_mouse() {
    let (dir, mut app) = decisions_settings_app();
    let store = crate::core::decision::DecisionStore::new(dir.path());
    open_decisions_tab(&mut app);
    let modal = app.modal.as_mut().unwrap();
    modal.focus_field(DialogField::DecisionList);
    assert!(modal.enter_block());
    app.handle_key(key(KeyCode::Down)).unwrap(); // off "New decision", onto D-001
    app.handle_key(key(KeyCode::Enter)).unwrap(); // D-001
    let rendered = render_at(&mut app, 100, 40);
    assert!(
        rendered.contains("[ Save ]  [ Delete ]  [ Cancel ]"),
        "{rendered}"
    );

    // Keyboard: Right from Save reaches Delete, Enter asks.
    let modal = app.modal.as_mut().unwrap();
    modal.focus_field(DialogField::Confirm);
    app.handle_key(key(KeyCode::Right)).unwrap();
    assert_eq!(
        app.modal.as_ref().unwrap().active_field(),
        DialogField::DecisionDelete
    );
    app.handle_key(key(KeyCode::Left)).unwrap();
    assert_eq!(
        app.modal.as_ref().unwrap().active_field(),
        DialogField::Confirm
    );
    app.handle_key(key(KeyCode::Right)).unwrap();
    app.handle_key(key(KeyCode::Enter)).unwrap();
    assert!(app.modal.as_ref().unwrap().decision_delete_confirm);
    assert!(render_at(&mut app, 100, 40).contains("Delete decision D-001?"));
    app.handle_key(key(KeyCode::Char('n'))).unwrap();
    assert!(!app.modal.as_ref().unwrap().decision_delete_confirm);
    assert!(store.get("D-001").unwrap().is_some(), "No keeps the record");

    // Mouse: the Delete hitbox asks the same question.
    render_at(&mut app, 100, 40);
    let delete = app
        .hitboxes
        .iter()
        .find(|hitbox| hitbox.action == HitAction::ModalButton(ModalButton::Delete))
        .copied()
        .expect("Delete is clickable");
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: delete.area.x,
        row: delete.area.y,
        modifiers: KeyModifiers::empty(),
    })
    .unwrap();
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: delete.area.x,
        row: delete.area.y,
        modifiers: KeyModifiers::empty(),
    })
    .unwrap();
    assert!(app.modal.as_ref().unwrap().decision_delete_confirm);
    app.handle_key(key(KeyCode::Char('y'))).unwrap();
    assert!(store.get("D-001").unwrap().is_none());
    assert!(!app.modal.as_ref().unwrap().popup_open());

    // A new record has nothing to delete: no button, and Tab never lands on it.
    let modal = app.modal.as_mut().unwrap();
    modal.focus_field(DialogField::DecisionList);
    app.handle_key(key(KeyCode::Char('n'))).unwrap();
    let rendered = render_at(&mut app, 100, 40);
    assert!(rendered.contains("[ Save ]  [ Cancel ]"), "{rendered}");
    assert!(!rendered.contains("[ Delete ]"), "{rendered}");
    assert!(
        !app.hitboxes
            .iter()
            .any(|hitbox| hitbox.action == HitAction::ModalButton(ModalButton::Delete))
    );
    for _ in 0..10 {
        app.handle_key(key(KeyCode::Tab)).unwrap();
        assert_ne!(
            app.modal.as_ref().unwrap().active_field(),
            DialogField::DecisionDelete
        );
    }
}

#[test]
fn settings_decisions_tab_rows_lead_with_date_and_status() {
    let (dir, mut app) = decisions_settings_app();
    let store = crate::core::decision::DecisionStore::new(dir.path());
    let long = "A rule whose title goes on".to_string() + &" and on".repeat(30);
    store
        .create(crate::core::decision::NewDecision {
            title: long.clone(),
            summary: "short summary".into(),
            body: String::new(),
            reason: String::new(),
            status: crate::core::decision::DecisionStatus::Superseded,
            tags: Vec::new(),
        })
        .unwrap();
    let third = store.get("D-003").unwrap().unwrap();
    open_decisions_tab(&mut app);

    // 80 columns: the list is about fifty wide and only a few rows tall,
    // the title far longer. The leading "New decision" row owns the first
    // line, so step onto the first rule before checking its date and status.
    let modal = app.modal.as_mut().unwrap();
    modal.focus_field(DialogField::DecisionList);
    assert!(modal.enter_block());
    app.handle_key(key(KeyCode::Down)).unwrap();
    let first = store.get("D-001").unwrap().unwrap();
    let first_date = first.updated_at.format("%d.%m.%Y").to_string();
    let rendered = render_at(&mut app, 80, 24);
    let lines: Vec<&str> = rendered.lines().collect();
    let first_row = lines
        .iter()
        .position(|line| line.contains("Rust everywhere"))
        .expect("first row");
    assert!(lines[first_row].contains(&first_date));
    assert!(lines[first_row + 1].contains("active"));
    assert!(lines[first_row + 1].contains("Core tooling stays Rust"));

    // End selects the long superseded rule and scrolls it into view.
    let modal = app.modal.as_mut().unwrap();
    modal.focus_field(DialogField::DecisionList);
    assert!(modal.enter_block());
    app.handle_key(key(KeyCode::End)).unwrap();
    let date = third.updated_at.format("%d.%m.%Y").to_string();
    let rendered = render_at(&mut app, 80, 24);
    let lines: Vec<&str> = rendered.lines().collect();
    let title_row = lines
        .iter()
        .position(|line| line.contains("A rule whose title goes on"))
        .expect("long title row");
    assert!(
        lines[title_row].contains(&date),
        "the date survives a long title: {:?}",
        &lines[title_row]
    );
    assert!(
        lines[title_row].contains(&format!("› {date}  A rule whose title goes on")),
        "date leads the row: {:?}",
        &lines[title_row]
    );
    assert!(
        lines[title_row + 1].contains("superseded"),
        "status on the summary line: {:?}",
        &lines[title_row + 1]
    );
    assert!(lines[title_row + 1].contains("short summary"));
}

#[test]
fn settings_decisions_tab_keeps_tab_strip_behavior() {
    let (_dir, mut app) = decisions_settings_app();
    open_decisions_tab(&mut app);
    assert_eq!(
        app.modal.as_ref().unwrap().settings_tab,
        SettingsTab::Decisions
    );
    // Left/Right still walk the strip from the Decisions tab.
    app.handle_key(key(KeyCode::Right)).unwrap();
    assert_eq!(
        app.modal.as_ref().unwrap().settings_tab,
        SettingsTab::Instructions
    );
    app.handle_key(key(KeyCode::Left)).unwrap();
    assert_eq!(
        app.modal.as_ref().unwrap().settings_tab,
        SettingsTab::Decisions
    );
    app.handle_key(key(KeyCode::Left)).unwrap();
    assert_eq!(
        app.modal.as_ref().unwrap().settings_tab,
        SettingsTab::Executor
    );
}

/// The Prompt tab edits `instructions:` in the project config: Enter breaks
/// lines, Save writes the text, reopening loads it back, and clearing it
/// drops the key again.
#[test]
fn settings_instructions_tab_round_trips_through_config() {
    let (dir, mut app) = settings_app();
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");
    let modal = app.modal.as_mut().unwrap();
    modal.set_settings_tab(SettingsTab::Instructions);
    assert_eq!(modal.active_field(), DialogField::Description);
    for ch in "Use pnpm".chars() {
        app.handle_key(key(KeyCode::Char(ch))).unwrap();
    }
    app.handle_key(key(KeyCode::Enter)).unwrap();
    for ch in "No emojis".chars() {
        app.handle_key(key(KeyCode::Char(ch))).unwrap();
    }
    assert!(app.modal.is_some(), "Enter must not submit the dialog");
    app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(app.modal.is_none(), "{:?}", app.status);
    let config = crate::core::config::Config::new(dir.path());
    assert_eq!(
        config.get_instructions().unwrap().as_deref(),
        Some("Use pnpm\nNo emojis")
    );

    app.handle_key(key(KeyCode::Char('s')))
        .expect("reopen settings");
    let modal = app.modal.as_mut().unwrap();
    assert_eq!(modal.description_text(), "Use pnpm\nNo emojis");
    *modal.description = TextArea::default();
    app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(app.modal.is_none(), "{:?}", app.status);
    let config = crate::core::config::Config::new(dir.path());
    assert_eq!(config.get_instructions().unwrap(), None);
    let raw = std::fs::read_to_string(dir.path().join(".kanban/config.yaml")).unwrap();
    assert!(!raw.contains("instructions"), "{raw}");
}

#[test]
fn settings_follow_hyprland_theme_checkbox_persists_and_locks_quick_toggle() {
    let (dir, mut app) = settings_app();
    assert!(!app.settings.follow_hyprland_theme);
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");
    for _ in 0..2 {
        app.handle_key(key(KeyCode::Tab))
            .expect("theme, hyprland box");
    }
    assert_eq!(
        app.modal.as_ref().unwrap().active_field(),
        DialogField::FollowHyprlandTheme
    );
    app.handle_key(key(KeyCode::Char(' '))).expect("tick it");
    assert!(app.modal.as_ref().unwrap().follow_hyprland_theme);
    app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(app.modal.is_none(), "{:?}", app.status);
    assert!(app.settings.follow_hyprland_theme);
    let raw = std::fs::read_to_string(dir.path().join(".kanban/config.yaml")).unwrap();
    assert!(raw.contains("follow_hyprland_theme: true"), "{raw}");
    assert!(raw.contains("theme: light"), "fallback theme kept: {raw}");

    app.handle_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL))
        .expect("quick toggle");
    assert_eq!(app.settings.theme_name, "light");
    assert!(app.status.contains("follows Hyprland"), "{}", app.status);

    app.handle_key(key(KeyCode::Char('s')))
        .expect("reopen settings");
    assert!(app.modal.as_ref().unwrap().follow_hyprland_theme);
}

/// Slot options carry the live provider numbers from the cached limits
/// snapshot, with an `(out of quota)` mark where the gate rejects a pair.
#[test]
fn settings_executor_tab_annotates_slots_with_live_quota() {
    let now = crate::core::limits::now_secs_for_tests();
    let window = |label: &str, remaining: f64| crate::core::limits::LimitWindow {
        label: label.to_string(),
        remaining_percent: remaining,
        resets_at: Some(now + 3_600),
        rolling: false,
    };
    crate::core::limits::set_cached_snapshot_for_tests(crate::core::limits::LimitsSnapshot {
        fetched_at: now,
        providers: vec![
            crate::core::limits::ProviderLimits {
                provider: "claude".to_string(),
                state: crate::core::limits::ProviderState::Ready,
                windows: vec![window("5h", 66.0), window("7d", 95.0)],
                observed_at: None,
            },
            crate::core::limits::ProviderLimits {
                provider: "codex".to_string(),
                state: crate::core::limits::ProviderState::Ready,
                windows: vec![window("5h", 1.0), window("7d", 2.0)],
                observed_at: None,
            },
        ],
    });

    let (_dir, mut app) = settings_app();
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");
    let modal = app.modal.as_mut().expect("settings");
    modal.set_settings_tab(SettingsTab::Executor);
    modal.focus_field(DialogField::ExecutorMiddle1);
    // Only the first slot's first options fit the frame; filter it down to
    // the claude pairs so their annotations are on screen.
    app.handle_key(key(KeyCode::Char('c'))).expect("filter");
    app.handle_key(key(KeyCode::Char('l'))).expect("filter");
    app.handle_key(key(KeyCode::Char('a'))).expect("filter");
    let rendered = render_at(&mut app, 120, 40);
    assert!(
        rendered.contains("claude/sonnet  5h 66%  7d 95%"),
        "{rendered}"
    );
    let modal = app.modal.as_mut().expect("settings");
    modal.executor_filters[0].clear();
    let rendered = render_at(&mut app, 120, 40);
    assert!(rendered.contains("(out of quota)"), "{rendered}");
}

#[test]
fn editing_task_does_not_overwrite_persisted_interactive_state() {
    // Given an edit dialog opened before another writer enables interactive.
    let (_dir, mut app) = populated_app();
    app.handle_key(key(KeyCode::Char('e'))).expect("edit task");
    let mut task = app
        .ops
        .get_task("TASK-001")
        .expect("load task")
        .expect("task");
    task.interactive = true;
    app.ops
        .storage
        .save_task(&task)
        .expect("persist concurrent flag");

    // When the TUI edits and saves another field.
    app.modal
        .as_mut()
        .expect("modal")
        .title
        .insert_str(" updated");
    app.modal
        .as_mut()
        .expect("modal")
        .focus_field(DialogField::Confirm);
    app.handle_key(key(KeyCode::Enter)).expect("save edit");

    // Then the hidden compatibility field is preserved.
    let saved = app.ops.get_task("TASK-001").expect("reload").expect("task");
    assert!(saved.interactive);
}
#[test]
fn task_form_default_backend_inherits_settings_agent() {
    let (_dir, mut app) = populated_app();

    // Create a task without touching the backend selector: save snapshots
    // auto_launch.default_agent and that backend's configured model.
    app.handle_key(key(KeyCode::Char('n'))).expect("new");
    let modal = app.modal.as_mut().expect("modal");
    modal.title.insert_str("Follows settings");
    modal.field_index = modal.fields().len() - 2;
    app.handle_key(key(KeyCode::Enter)).expect("save task");
    let created_id = app.board.columns[0]
        .tasks
        .iter()
        .find(|task| task.title == "Follows settings")
        .map(|task| task.id.clone())
        .expect("created task");
    let task = app
        .ops
        .get_task(&created_id)
        .expect("load task")
        .expect("task present");
    assert_eq!(task.agent_backend.as_deref(), Some("opencode"));
    assert_eq!(task.ai_model.as_deref(), Some("openai/gpt-5.5"));
    assert!(!task.interactive, "new TUI tasks stay non-interactive");

    // Re-saving Default snapshots the same current board defaults.
    app.focused_column = 0;
    app.focused_card = app.board.columns[0]
        .tasks
        .iter()
        .position(|task| task.id == created_id)
        .expect("created task index");
    app.handle_key(key(KeyCode::Char('e'))).expect("edit");
    let modal = app.modal.as_ref().expect("edit modal");
    assert_eq!(modal.backend_options[0].value, None);
    assert_eq!(modal.backend_text().as_deref(), Some("opencode"));
    let modal = app.modal.as_mut().expect("edit modal");
    modal.field_index = modal.fields().len() - 2;
    app.handle_key(key(KeyCode::Enter)).expect("save edit");
    let task = app
        .ops
        .get_task(&created_id)
        .expect("reload")
        .expect("task");
    assert_eq!(task.agent_backend.as_deref(), Some("opencode"));
    assert_eq!(task.ai_model.as_deref(), Some("openai/gpt-5.5"));

    // A task with a pinned backend can be switched back to Default, which
    // snapshots the current default agent instead of leaving the field empty.
    app.focused_column = 2;
    app.focused_card = 0;
    app.handle_key(key(KeyCode::Char('e')))
        .expect("edit claude task");
    let modal = app.modal.as_ref().expect("edit modal");
    assert_eq!(modal.backend_text().as_deref(), Some("claude"));
    app.handle_key(key(KeyCode::Tab)).expect("description");
    app.handle_key(key(KeyCode::Tab)).expect("agent settings");
    app.handle_key(key(KeyCode::Enter)).expect("open popup");
    app.handle_key(key(KeyCode::Enter))
        .expect("step into backend");
    app.handle_key(key(KeyCode::Up)).expect("to opencode");
    app.handle_key(key(KeyCode::Up)).expect("to default");
    assert_eq!(app.modal.as_ref().expect("modal").backend_text(), None);
    app.handle_key(ctrl_key(KeyCode::Char('s')))
        .expect("stage popup");
    let modal = app.modal.as_mut().expect("edit modal");
    modal.field_index = modal.fields().len() - 2;
    app.handle_key(key(KeyCode::Enter)).expect("save edit");
    let task = app.ops.get_task("TASK-002").expect("reload").expect("task");
    assert_eq!(task.agent_backend.as_deref(), Some("opencode"));
}

/// Enter, Shift+Enter, and Alt+Enter all break lines inside the description.
/// Terminals (and tmux without extended-keys) deliver Shift+Enter as a bare
/// Enter, so the field must treat that the same as the modified chords. Tab
/// is what leaves the field.
#[test]
fn description_enter_shift_and_alt_enter_break_lines() {
    let (_dir, mut app) = app_with_board();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    app.modal
        .as_mut()
        .expect("modal")
        .focus_field(DialogField::Description);
    app.handle_key(key(KeyCode::Char('l'))).expect("type");
    app.handle_key(key(KeyCode::Char('i'))).expect("type");
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT))
        .expect("shift newline");
    app.handle_key(key(KeyCode::Char('2'))).expect("type");
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT))
        .expect("alt newline");
    app.handle_key(key(KeyCode::Char('3'))).expect("type");
    app.handle_key(key(KeyCode::Enter)).expect("plain newline");
    app.handle_key(key(KeyCode::Char('4'))).expect("type");
    assert_eq!(
        app.modal.as_ref().expect("modal").description.lines(),
        ["li", "2", "3", "4"]
    );
    assert_eq!(
        app.modal.as_ref().expect("modal").active_field(),
        DialogField::Description
    );

    app.handle_key(key(KeyCode::Tab)).expect("leave field");
    assert_ne!(
        app.modal.as_ref().expect("modal").active_field(),
        DialogField::Description
    );
}

#[test]
fn description_ctrl_delete_and_backspace_remove_words() {
    let (_dir, mut app) = app_with_board();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    let modal = app.modal.as_mut().expect("modal");
    modal.focus_field(DialogField::Description);
    modal.enter_block();
    modal.description.insert_str("hello world foo");

    app.handle_key(key(KeyCode::End)).expect("end");
    app.handle_key(ctrl_key(KeyCode::Backspace))
        .expect("ctrl-backspace");
    assert_eq!(
        app.modal.as_ref().expect("modal").description.lines(),
        ["hello world "]
    );

    app.handle_key(key(KeyCode::Home)).expect("home");
    app.handle_key(ctrl_key(KeyCode::Delete))
        .expect("ctrl-delete");
    assert_eq!(
        app.modal.as_ref().expect("modal").description.lines(),
        [" world "]
    );
}

#[test]
fn description_ctrl_delete_removes_next_word_after_wrap_render() {
    let (_dir, mut app) = app_with_board();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    let modal = app.modal.as_mut().expect("modal");
    modal.focus_field(DialogField::Description);
    modal.enter_block();
    modal.description.insert_str("hello world foo");
    let _ = render_at(&mut app, 72, 40);

    app.handle_key(key(KeyCode::Home)).expect("home");
    app.handle_key(ctrl_key(KeyCode::Delete))
        .expect("ctrl-delete");
    assert_eq!(
        app.modal.as_ref().expect("modal").description.lines(),
        [" world foo"]
    );

    app.handle_key(key(KeyCode::Home)).expect("home");
    app.handle_key(alt_key(KeyCode::Delete))
        .expect("alt-delete");
    assert_eq!(
        app.modal.as_ref().expect("modal").description.lines(),
        [" foo"]
    );
}

/// Up on the first row of a multiline field jumps to the line start and Down
/// on the last row to the line end, instead of stalling at the boundary.
#[test]
fn multiline_up_at_top_and_down_at_bottom_reach_line_edges() {
    let (_dir, mut app) = app_with_board();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    app.modal
        .as_mut()
        .expect("new task modal")
        .focus_field(DialogField::Description);
    {
        let modal = app.modal.as_mut().expect("modal");
        *modal.description = TextArea::from(["first", "second", "third"]);
        modal.enter_block();
    }

    app.handle_key(key(KeyCode::Down)).expect("down");
    app.handle_key(key(KeyCode::Down)).expect("down");
    let cursor = app.modal.as_ref().expect("modal").description.cursor();
    assert_eq!((cursor.0, cursor.1), (2, 0));
    app.handle_key(key(KeyCode::Down)).expect("down at bottom");
    let cursor = app.modal.as_ref().expect("modal").description.cursor();
    assert_eq!(
        (cursor.0, cursor.1),
        (2, 5),
        "Down on the last row must land on the line end"
    );

    app.handle_key(key(KeyCode::Up)).expect("up");
    app.handle_key(key(KeyCode::Up)).expect("up");
    let cursor = app.modal.as_ref().expect("modal").description.cursor();
    assert_eq!((cursor.0, cursor.1), (0, 5));
    app.handle_key(key(KeyCode::Up)).expect("up at top");
    let cursor = app.modal.as_ref().expect("modal").description.cursor();
    assert_eq!(
        (cursor.0, cursor.1),
        (0, 0),
        "Up on the first row must land on the line start"
    );
}

/// The review editor shares the multiline boundary rescue.
#[test]
fn review_editor_up_down_reach_line_edges_too() {
    let (_dir, mut app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask::titled("Edge arrows"))
        .expect("task");
    app.ops.set_review_edits(&task.id, "one\ntwo").unwrap();
    app.ops.move_task(&task.id, "review", false).unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    app.focused_column = review_column(&app);
    app.focused_card = 0;
    app.handle_key(key(KeyCode::Enter)).expect("open detail");
    app.handle_key(key(KeyCode::Tab)).expect("focus editor");
    app.handle_key(key(KeyCode::End))
        .expect("end of first line");
    let cursor = app.detail.as_ref().expect("detail").review_edits.cursor();
    assert_eq!((cursor.0, cursor.1), (0, 3));

    app.handle_key(key(KeyCode::Down))
        .expect("down to last row");
    app.handle_key(key(KeyCode::Home)).expect("line start");
    app.handle_key(key(KeyCode::Down)).expect("down at bottom");
    let cursor = app.detail.as_ref().expect("detail").review_edits.cursor();
    assert_eq!(
        (cursor.0, cursor.1),
        (1, 3),
        "Down on the last row must land on the line end"
    );

    app.handle_key(key(KeyCode::Up)).expect("up one row");
    let cursor = app.detail.as_ref().expect("detail").review_edits.cursor();
    assert_eq!((cursor.0, cursor.1), (0, 3));
    app.handle_key(key(KeyCode::Up)).expect("up at top");
    let cursor = app.detail.as_ref().expect("detail").review_edits.cursor();
    assert_eq!(
        (cursor.0, cursor.1),
        (0, 0),
        "Up on the first row must land on the line start"
    );
}

#[test]
fn settings_hotkey_navigates_fields_and_reloads_backend_defaults() {
    let (_dir, mut app) = settings_app();
    assert_eq!(app.settings.theme_name, "light", "legacy theme normalizes");

    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");
    let modal = app.modal.as_ref().expect("settings modal");
    assert_eq!(modal.modal, Modal::Settings);
    assert_eq!(modal.active_field(), DialogField::Title);
    assert_eq!(modal.title_text(), "Existing project");
    assert_eq!(modal.backend_text().as_deref(), Some("opencode"));

    for _ in 0..4 {
        app.handle_key(key(KeyCode::Tab))
            .expect("theme, hyprland box, inherit box, agent settings");
    }
    assert_eq!(
        app.modal.as_ref().unwrap().active_field(),
        DialogField::AgentSettings
    );
    app.handle_key(key(KeyCode::Enter))
        .expect("open agent settings");
    app.handle_key(key(KeyCode::Enter))
        .expect("step into backend");
    app.handle_key(key(KeyCode::Down)).expect("choose claude");
    let modal = app.modal.as_ref().expect("settings modal");
    assert_eq!(modal.active_field(), DialogField::Backend);
    assert_eq!(modal.backend_text().as_deref(), Some("claude"));
    assert_eq!(modal.model_text().as_deref(), Some("sonnet"));
    assert_eq!(modal.effort_text().as_deref(), Some("medium"));
    assert_eq!(modal.agent_text(), None);
    assert_eq!(modal.agent_options[0].label, "No default agent");

    app.handle_key(key(KeyCode::Tab)).expect("model field");
    app.handle_key(key(KeyCode::Tab)).expect("effort field");
    assert_eq!(
        app.modal.as_ref().unwrap().active_field(),
        DialogField::Effort
    );
    assert_eq!(
        app.modal.as_ref().unwrap().effort_options[0].label,
        "No default effort"
    );

    app.handle_key(ctrl_key(KeyCode::Char('s')))
        .expect("stage agent settings");
    app.handle_key(key(KeyCode::Esc))
        .expect("discard confirmation");
    assert!(app.modal.as_ref().unwrap().discard_confirm);
    app.handle_key(key(KeyCode::Char('n')))
        .expect("keep editing");
    assert!(app.modal.is_some());
    app.handle_key(key(KeyCode::Esc))
        .expect("discard confirmation again");
    app.handle_key(key(KeyCode::Char('y')))
        .expect("discard settings");
    assert!(app.modal.is_none());

    app.ops
        .create_task(NewTask::titled("Detail settings"))
        .expect("task");
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    app.handle_key(key(KeyCode::Enter)).expect("open detail");
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings from detail");
    assert!(matches!(
        app.modal.as_ref().map(|modal| &modal.modal),
        Some(Modal::Settings)
    ));
}

#[test]
fn project_settings_offers_all_builtin_themes() {
    let (_dir, mut app) = settings_app();
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");
    let values = app
        .modal
        .as_ref()
        .expect("settings modal")
        .theme_options
        .iter()
        .filter_map(|option| option.value.as_deref())
        .collect::<Vec<_>>();
    assert_eq!(
        values,
        vec![
            "dark",
            "light",
            "nord",
            "green",
            "solarized",
            "solarized-dark",
            "dracula",
            "gruvbox-dark",
            "catppuccin-mocha",
            "tokyo-night",
            "rose-pine",
            "kanagawa",
            "one-dark",
            "github-dark",
        ]
    );
}

#[test]
fn settings_save_persists_effective_keys_clears_nulls_and_applies_theme() {
    let (_dir, mut app) = settings_app();
    assert_eq!(app.settings.task_sort, "task_number");
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");
    {
        let modal = app.modal.as_mut().expect("settings modal");
        *modal.title = TextArea::new(vec!["Renamed project".to_string()]);
        modal.focus_field(DialogField::AgentSettings);
    }
    app.handle_key(key(KeyCode::Enter))
        .expect("open agent settings");
    app.handle_key(key(KeyCode::Enter))
        .expect("step into backend");
    app.handle_key(key(KeyCode::Down)).expect("claude");
    app.handle_key(key(KeyCode::Tab)).expect("model");
    app.handle_key(key(KeyCode::Left)).expect("clear model");
    app.handle_key(key(KeyCode::Left)).expect("clear model");
    app.handle_key(key(KeyCode::Tab)).expect("effort");
    app.handle_key(key(KeyCode::Left)).expect("clear effort");
    app.handle_key(key(KeyCode::Left)).expect("clear effort");
    app.handle_key(key(KeyCode::Tab)).expect("role");
    app.handle_key(ctrl_key(KeyCode::Char('s')))
        .expect("stage agent settings");
    app.modal.as_mut().unwrap().focus_field(DialogField::Theme);
    app.handle_key(key(KeyCode::Enter))
        .expect("step into theme");
    app.handle_key(key(KeyCode::Up)).expect("dark theme");
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::TaskSort);
    app.handle_key(key(KeyCode::Enter))
        .expect("step into sorting");
    app.handle_key(key(KeyCode::Down))
        .expect("task number down");
    app.handle_key(key(KeyCode::Down))
        .expect("updated ascending sorting");
    let save_field = app.modal.as_ref().unwrap().fields().len() - 2;
    app.modal.as_mut().unwrap().field_index = save_field;
    app.handle_key(key(KeyCode::Enter)).expect("save settings");

    assert!(app.modal.is_none());
    assert_eq!(app.settings.project_name, "Renamed project");
    assert_eq!(app.settings.theme_name, "dark");
    assert_eq!(app.settings.task_sort, "updated_at_asc");
    assert_eq!(app.theme.bg, Theme::named("dark").bg);

    let config = app.ops.config.load().expect("cached saved config");
    assert_eq!(
        config.tui.get("name").and_then(|value| value.as_str()),
        Some("Renamed project")
    );
    assert_eq!(
        config.tui.get("theme").and_then(|value| value.as_str()),
        Some("dark")
    );
    assert_eq!(
        config.tui.get("task_sort").and_then(|value| value.as_str()),
        Some("updated_at_asc")
    );
    assert_eq!(
        config
            .auto_launch
            .get("default_agent")
            .and_then(|value| value.as_str()),
        Some("claude")
    );
    assert_eq!(
        config
            .auto_launch
            .get("model")
            .and_then(|value| value.as_str()),
        Some("legacy-model-must-stay")
    );
    assert_eq!(
        config
            .auto_launch
            .get("agent")
            .and_then(|value| value.as_str()),
        Some("legacy-agent-must-stay")
    );
    let claude = config
        .agents
        .get("claude")
        .and_then(|value| value.as_mapping())
        .unwrap();
    for key in ["model", "effort", "agent"] {
        assert!(
            claude.get(key).is_some_and(serde_yaml_ng::Value::is_null),
            "{key} must be null"
        );
    }
}

#[test]
fn updated_sort_setting_applies_both_directions_to_every_column() {
    let (_dir, mut app) = settings_app();
    let mut expected_by_column = Vec::new();
    for status in ["todo", "in_progress", "review", "done"] {
        let older = app
            .ops
            .create_task(NewTask::titled(format!("Older {status}")))
            .unwrap();
        let newer = app
            .ops
            .create_task(NewTask::titled(format!("Newer {status}")))
            .unwrap();
        if status != "todo" {
            app.ops.move_task(&older.id, status, false).unwrap();
            app.ops.move_task(&newer.id, status, false).unwrap();
        }
        let mut older_task = app.ops.get_task(&older.id).unwrap().unwrap();
        older_task.updated_at = crate::core::timefmt::parse("2026-07-17T10:00:00").unwrap();
        app.ops.storage.save_task(&older_task).unwrap();
        let mut newer_task = app.ops.get_task(&newer.id).unwrap().unwrap();
        newer_task.updated_at = crate::core::timefmt::parse("2026-07-18T10:00:00").unwrap();
        app.ops.storage.save_task(&newer_task).unwrap();
        expected_by_column.push((older.id, newer.id));
    }

    let mut config = app.ops.config.load_fresh().unwrap();
    config.tui.insert(
        serde_yaml_ng::Value::String("task_sort".to_string()),
        serde_yaml_ng::Value::String("updated_at_asc".to_string()),
    );
    app.ops.config.save(&config).unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    assert_eq!(app.board.columns.len(), expected_by_column.len());
    for (column, (older, newer)) in app.board.columns.iter().zip(&expected_by_column) {
        assert_eq!(column.tasks[0].id, *older);
        assert_eq!(column.tasks[1].id, *newer);
    }

    config.tui.insert(
        serde_yaml_ng::Value::String("task_sort".to_string()),
        serde_yaml_ng::Value::String("updated_at_desc".to_string()),
    );
    app.ops.config.save(&config).unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    for (column, (older, newer)) in app.board.columns.iter().zip(&expected_by_column) {
        assert_eq!(column.tasks[0].id, *newer);
        assert_eq!(column.tasks[1].id, *older);
    }
}

#[test]
fn newest_chain_sort_groups_whole_board_and_orders_dag_run_layers() {
    let (_dir, mut app) = settings_app();
    let titles = [
        "standalone older",
        "standalone newer",
        "old root",
        "old child",
        "orchestrated join",
        "first branch",
        "second branch",
        "downstream",
        "review root",
        "review child",
    ];
    let mut tasks = titles
        .into_iter()
        .map(|title| app.ops.create_task(NewTask::titled(title)).unwrap())
        .collect::<Vec<_>>();
    for task in &mut tasks {
        task.updated_at = crate::core::timefmt::parse("2026-07-17T10:00:00").unwrap();
    }
    tasks[1].updated_at = crate::core::timefmt::parse("2026-07-30T10:00:00").unwrap();
    tasks[3].chained_to = Some(tasks[2].id.clone());
    tasks[3].updated_at = crate::core::timefmt::parse("2026-07-18T10:00:00").unwrap();
    for index in [5, 6, 7] {
        tasks[index].parent_task = Some(tasks[4].id.clone());
    }
    tasks[7].depends_on = vec![tasks[5].id.clone(), tasks[6].id.clone()];
    tasks[4].depends_on = vec![tasks[7].id.clone()];
    // A newer downstream node must not leapfrog either ready branch.
    tasks[7].updated_at = crate::core::timefmt::parse("2026-07-20T10:00:00").unwrap();
    tasks[6].updated_at = crate::core::timefmt::parse("2026-07-19T10:00:00").unwrap();
    tasks[8].status = TaskStatus::Review;
    tasks[8].updated_at = crate::core::timefmt::parse("2026-07-21T10:00:00").unwrap();
    tasks[9].chained_to = Some(tasks[8].id.clone());
    let _lock = app.ops.storage.lock().unwrap();
    for task in &tasks {
        app.ops.storage.save_task(task).unwrap();
    }
    drop(_lock);
    let mut config = app.ops.config.load_fresh().unwrap();
    config.tui.insert(
        serde_yaml_ng::Value::String("task_sort".to_string()),
        serde_yaml_ng::Value::String("updated_at_desc_chains".to_string()),
    );
    app.ops.config.save(&config).unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    let todo = app
        .board
        .columns
        .iter()
        .find(|col| col.id == "todo")
        .unwrap();
    assert_eq!(
        todo.tasks
            .iter()
            .map(|task| task.id.as_str())
            .collect::<Vec<_>>(),
        [9, 6, 5, 7, 4, 2, 3, 1, 0].map(|i| tasks[i].id.as_str())
    );
    // Modifying any member promotes the entire chain, not just that card.
    tasks[2].updated_at = crate::core::timefmt::parse("2026-07-22T10:00:00").unwrap();
    let _lock = app.ops.storage.lock().unwrap();
    app.ops.storage.save_task(&tasks[2]).unwrap();
    drop(_lock);
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    let todo = app
        .board
        .columns
        .iter()
        .find(|col| col.id == "todo")
        .unwrap();
    assert_eq!(
        todo.tasks
            .iter()
            .map(|task| task.id.as_str())
            .collect::<Vec<_>>(),
        [2, 3, 9, 6, 5, 7, 4, 1, 0].map(|i| tasks[i].id.as_str())
    );
}

#[test]
fn newest_chain_sort_preserves_other_columns_and_handles_cycles() {
    use crate::core::operations::sort_tasks;
    let mut tasks = (1..=7)
        .map(|i| {
            let mut task = crate::core::models::Task::new(format!("TASK-{i}"), format!("Task {i}"));
            task.updated_at =
                crate::core::timefmt::parse(&format!("2026-07-{i:02}T10:00:00")).unwrap();
            task
        })
        .collect::<Vec<_>>();
    tasks[0].chained_to = Some(tasks[1].id.clone());
    tasks[1].chained_to = Some(tasks[0].id.clone());
    tasks[2].parent_task = Some(tasks[0].id.clone());
    tasks[3].status = TaskStatus::InProgress;
    tasks[4].status = TaskStatus::InProgress;
    tasks[5].status = TaskStatus::Done;
    tasks[6].status = TaskStatus::Done;
    sort_tasks(&mut tasks, "updated_chains", "desc");
    for (status, expected) in [
        (TaskStatus::Todo, vec!["TASK-3", "TASK-2", "TASK-1"]),
        (TaskStatus::InProgress, vec!["TASK-5", "TASK-4"]),
        (TaskStatus::Done, vec!["TASK-7", "TASK-6"]),
    ] {
        assert_eq!(
            tasks
                .iter()
                .filter(|task| task.status == status)
                .map(|task| task.id.as_str())
                .collect::<Vec<_>>(),
            expected
        );
    }
}

#[test]
fn task_number_sort_applies_both_directions_to_every_column() {
    let (_dir, mut app) = settings_app();
    let mut expected_by_column = Vec::new();
    for status in ["todo", "in_progress", "review", "done"] {
        // Tasks are created in ascending id order within each column.
        let older = app
            .ops
            .create_task(NewTask::titled(format!("First {status}")))
            .unwrap();
        let middle = app
            .ops
            .create_task(NewTask::titled(format!("Second {status}")))
            .unwrap();
        if status != "todo" {
            app.ops.move_task(&older.id, status, false).unwrap();
            app.ops.move_task(&middle.id, status, false).unwrap();
        }
        expected_by_column.push((older.id, middle.id));
    }

    let mut config = app.ops.config.load_fresh().unwrap();
    config.tui.insert(
        serde_yaml_ng::Value::String("task_sort".to_string()),
        serde_yaml_ng::Value::String("task_number_desc".to_string()),
    );
    app.ops.config.save(&config).unwrap();
    assert_eq!(
        super::app::normalize_task_sort("task_number_desc"),
        "task_number_desc"
    );
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    assert_eq!(app.board.columns.len(), expected_by_column.len());
    for (column, (older, newer)) in app.board.columns.iter().zip(&expected_by_column) {
        assert_eq!(
            column.tasks[0].id, *newer,
            "descending sort puts the highest task number first"
        );
        assert_eq!(column.tasks[1].id, *older);
    }
}

#[test]
fn board_renders_with_descending_task_number_sort() {
    let (dir, mut app) = populated_app();
    let ops = Operations::new(dir.path());
    let mut config = ops.config.load_fresh().unwrap();
    config.tui.insert(
        serde_yaml_ng::Value::String("task_sort".to_string()),
        serde_yaml_ng::Value::String("task_number_desc".to_string()),
    );
    ops.config.save(&config).unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    insta::assert_snapshot!("board_task_sort_desc", render_snapshot(&mut app));
}

#[test]
fn legacy_completion_sort_maps_to_updated_descending() {
    assert_eq!(
        super::app::normalize_task_sort("completion_date"),
        "updated_at_desc"
    );
}

#[test]
fn settings_preserves_custom_defaults_missing_from_selector_sources() {
    let (dir, mut app) = settings_app();
    std::fs::write(
        dir.path().join(".kanban/config.yaml"),
        r#"tui:
  name: Custom defaults
  theme: dark
auto_launch:
  enabled: false
  default_agent: opencode
agents:
  opencode:
    command: /nonexistent/opencode-disabled-for-tests
    model: custom/model
    models: [listed/model]
    effort: custom-effort
    agent: custom-persona
    agent_options: [listed-persona]
"#,
    )
    .expect("external settings edit");

    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");
    let modal = app.modal.as_ref().expect("settings modal");
    for (value, options) in [
        ("custom/model", &modal.model_options),
        ("custom-effort", &modal.effort_options),
        ("custom-persona", &modal.agent_options),
    ] {
        assert!(
            options
                .iter()
                .any(|option| option.value.as_deref() == Some(value)),
            "missing preserved option {value}"
        );
    }
    let save_field = app.modal.as_ref().unwrap().fields().len() - 2;
    app.modal.as_mut().unwrap().field_index = save_field;
    app.handle_key(key(KeyCode::Enter))
        .expect("save unchanged settings");

    let opencode = app
        .ops
        .config
        .load()
        .unwrap()
        .agents
        .get("opencode")
        .and_then(|value| value.as_mapping())
        .unwrap()
        .clone();
    assert_eq!(
        opencode.get("model").and_then(|value| value.as_str()),
        Some("custom/model")
    );
    assert_eq!(
        opencode.get("effort").and_then(|value| value.as_str()),
        Some("custom-effort")
    );
    assert_eq!(
        opencode.get("agent").and_then(|value| value.as_str()),
        Some("custom-persona")
    );
    let saved: serde_yaml_ng::Value = serde_yaml_ng::from_str(
        &std::fs::read_to_string(dir.path().join(".kanban/config.yaml")).unwrap(),
    )
    .unwrap();
    let auto_launch = saved
        .as_mapping()
        .and_then(|mapping| mapping.get("auto_launch"))
        .and_then(|value| value.as_mapping())
        .unwrap();
    for key in ["model", "models", "agent"] {
        assert!(
            !auto_launch.contains_key(key),
            "settings must not serialize absent legacy auto_launch.{key}"
        );
    }
}

#[test]
fn settings_open_uses_fresh_external_config() {
    let (dir, mut app) = settings_app();
    std::fs::write(
        dir.path().join(".kanban/config.yaml"),
        r#"tui:
  name: Fresh external project
  theme: textual-dark
auto_launch:
  enabled: false
  default_agent: claude
agents:
  claude:
    command: claude
    model: opus
    models: [sonnet, opus]
    effort: high
    efforts: [low, high]
    agent: null
"#,
    )
    .expect("external settings edit");

    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");
    let modal = app.modal.as_ref().expect("settings modal");
    assert_eq!(modal.title_text(), "Fresh external project");
    assert_eq!(modal.backend_text().as_deref(), Some("claude"));
    assert_eq!(modal.model_text().as_deref(), Some("opus"));
    assert_eq!(modal.effort_text().as_deref(), Some("high"));
    assert_eq!(modal.theme_text().as_deref(), Some("dark"));
    std::fs::write(
        dir.path().join(".kanban/config.yaml"),
        r#"tui:
  name: Fresh external project
  theme: textual-dark
auto_launch:
  enabled: false
  default_agent: claude
agents:
  claude:
    command: claude
    model: opus
    models: [sonnet, opus]
    effort: high
    efforts: [low, high]
    agent: null
external_integration:
  preserve_me: true
"#,
    )
    .expect("concurrent external edit");
    let save_field = app.modal.as_ref().unwrap().fields().len() - 2;
    app.modal.as_mut().unwrap().field_index = save_field;
    app.handle_key(key(KeyCode::Enter))
        .expect("save over fresh external edit");
    assert_eq!(
        app.ops
            .config
            .load()
            .unwrap()
            .extras
            .get("external_integration")
            .and_then(|value| value.get("preserve_me"))
            .and_then(|value| value.as_bool()),
        Some(true)
    );
}

#[test]
fn settings_symlink_refusal_preserves_modal_and_staged_values() {
    let (dir, mut app) = settings_app();
    let config_file = dir.path().join(".kanban/config.yaml");
    let target = dir.path().join("external-config.yaml");
    std::fs::rename(&config_file, &target).expect("move config target");
    std::os::unix::fs::symlink(&target, &config_file).expect("symlink config");

    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");
    let modal = app.modal.as_mut().expect("settings modal");
    *modal.title = TextArea::new(vec!["Staged project name".to_string()]);
    modal.field_index = modal.fields().len() - 2;
    app.handle_key(key(KeyCode::Enter))
        .expect("refuse symlink save");

    let modal = app.modal.as_ref().expect("settings stays open");
    assert_eq!(modal.title_text(), "Staged project name");
    assert!(
        modal
            .error
            .as_deref()
            .is_some_and(|error| error.contains("symlinked"))
    );
}

#[test]
fn clicking_selected_settings_backend_preserves_staged_values() {
    let (_dir, mut app) = settings_app();
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::AgentSettings);
    app.handle_key(key(KeyCode::Enter))
        .expect("open agent settings");
    let backend_index = app.modal.as_ref().unwrap().backend_selected;
    *app.modal.as_mut().unwrap().model = TextArea::new(vec!["staged/model".to_string()]);
    let _ = render_at(&mut app, 120, 32);
    let hit = app
        .hitboxes
        .iter()
        .find(|hitbox| matches!(
            hitbox.action,
            HitAction::ModalOption { field: DialogField::Backend, index } if index == backend_index
        ))
        .copied()
        .expect("selected backend option hitbox");
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: hit.area.x,
        row: hit.area.y,
        modifiers: KeyModifiers::NONE,
    })
    .expect("click selected backend");
    assert_eq!(
        app.modal.as_ref().unwrap().model_text().as_deref(),
        Some("staged/model")
    );
}

#[test]
fn settings_modal_remains_navigable_at_constrained_height() {
    let (_dir, mut app) = settings_app();
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");
    assert!(render_at(&mut app, 80, 16).contains("Project settings"));
    app.handle_key(key(KeyCode::Tab))
        .expect("next settings field");
    assert_eq!(
        app.modal.as_ref().unwrap().active_field(),
        DialogField::Theme
    );
    assert!(render_at(&mut app, 80, 16).contains("Theme"));
}

#[test]
fn settings_dialog_loads_orchestration_defaults() {
    let (_dir, mut app) = settings_app();
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");
    let modal = app.modal.as_ref().expect("settings modal");
    assert!(modal.queue_enabled);
    assert_eq!(modal.max_running_total.lines(), ["3"]);
    assert_eq!(modal.max_running_designer.lines(), ["1"]);
    assert_eq!(modal.max_running_reviewer.lines(), ["1"]);
    assert_eq!(modal.max_running_executor.lines(), ["3"]);
    let per_backend = modal.max_running_per_backend.lines().join("\n");
    assert!(per_backend.contains("claude: 2"));
    assert!(per_backend.contains("opencode: 2"));
    assert!(modal.auto_restart_enabled);
    assert_eq!(modal.auto_restart_delays.lines(), ["1, 30, 270"]);
    assert!(!modal.designer_enabled);
    assert_eq!(
        modal
            .backend_text_for(super::dialogs::AgentSlot::Designer)
            .as_deref(),
        Some("claude")
    );
    assert_eq!(
        modal
            .model_text_for(super::dialogs::AgentSlot::Designer)
            .as_deref(),
        Some("sonnet")
    );
    assert!(!modal.reviewer_enabled);
    assert_eq!(
        modal.reviewer_on_changes_text().as_deref(),
        Some("in_progress")
    );
    assert_eq!(modal.reviewer_max_rounds.lines(), ["3"]);
    assert!(
        modal
            .fields()
            .contains(&DialogField::MaxRunningPerBackendModel),
        "model cap field must be on the form"
    );
}

#[test]
fn form_scrolls_only_as_far_as_the_focused_block_needs() {
    // Given project settings on a short terminal.
    let (_dir, mut app) = settings_app();
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");
    render_at(&mut app, 80, 24);
    app.handle_key(key(KeyCode::Tab)).expect("next field");
    render_at(&mut app, 80, 24);
    assert_eq!(
        app.modal.as_ref().unwrap().form_scroll,
        0,
        "visible focus never scrolls"
    );

    // When focus lands on a block below the fold.
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::MaxRunningTotal);
    let below = render_at(&mut app, 80, 24);
    let scrolled = app.modal.as_ref().unwrap().form_scroll;

    // Then the form scrolls just until that block fits at the bottom, keeping
    // the block above it on screen instead of pinning focus to the top.
    assert!(scrolled > 0);
    assert!(below.contains("Max running total"), "{below}");
    assert!(below.contains("queue enabled"), "{below}");

    // Stepping back onto a visible block leaves the view alone.
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::QueueEnabled);
    render_at(&mut app, 80, 24);
    assert_eq!(app.modal.as_ref().unwrap().form_scroll, scrolled);

    // A taller window re-fits on the next frame and gives hidden rows back.
    render_at(&mut app, 80, 70);
    assert!(app.modal.as_ref().unwrap().form_scroll < scrolled);

    // Focus above the view scrolls up exactly to it.
    render_at(&mut app, 80, 24);
    app.modal.as_mut().unwrap().focus_field(DialogField::Title);
    render_at(&mut app, 80, 24);
    assert_eq!(app.modal.as_ref().unwrap().form_scroll, 0);
}

#[test]
fn settings_orchestration_snapshots_are_grouped() {
    let (_dir, mut app) = settings_app();
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");
    insta::assert_snapshot!("settings_orchestration_top", render_at(&mut app, 80, 24));

    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::MaxRunningTotal);
    let limits = render_at(&mut app, 80, 24);
    assert!(limits.contains("queue enabled"));
    assert!(limits.contains("Max running total"));
    insta::assert_snapshot!("settings_orchestration_limits", limits);

    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::MaxRunningPerBackendModel);
    let model_cap = render_at(&mut app, 80, 24);
    assert!(
        model_cap.contains("Max tasks per backend/model"),
        "{model_cap}"
    );
    insta::assert_snapshot!("settings_orchestration_model_cap", model_cap);

    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::AutoRestartEnabled);
    insta::assert_snapshot!(
        "settings_orchestration_restarts",
        render_at(&mut app, 80, 24)
    );

    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::DesignerEnabled);
    let designer = render_at(&mut app, 80, 24);
    assert!(designer.contains("Designer"));
    insta::assert_snapshot!("settings_orchestration_designer", designer);

    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::ReviewerEnabled);
    let reviewer = render_at(&mut app, 80, 24);
    assert!(reviewer.contains("Reviewer"));
    insta::assert_snapshot!("settings_orchestration_reviewer", reviewer);
}

#[test]
fn settings_save_persists_orchestration_and_keeps_unknown_keys() {
    let (dir, mut app) = settings_app();
    let config_path = dir.path().join(".kanban/config.yaml");
    let mut raw = std::fs::read_to_string(&config_path).expect("read config");
    raw.push_str(
        "\norchestration:\n  queue_enabled: true\n  extra_user_key: keep-me\n  designer:\n    enabled: false\n    note: leave-this\n",
    );
    std::fs::write(&config_path, raw).expect("write orchestration extras");

    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");
    {
        let modal = app.modal.as_mut().expect("settings");
        modal.queue_enabled = false;
        *modal.max_running_total = TextArea::new(vec!["4".to_string()]);
        *modal.max_running_designer = TextArea::new(vec!["2".to_string()]);
        *modal.max_running_per_backend_model =
            TextArea::new(vec!["claude/opus: 1".to_string(), "opus: 2".to_string()]);
        modal.auto_restart_enabled = false;
        *modal.auto_restart_delays = TextArea::new(vec!["5, 15".to_string()]);
        modal.designer_enabled = true;
        modal.reviewer_enabled = true;
        *modal.reviewer_on_changes = TextArea::new(vec!["todo".to_string()]);
        *modal.reviewer_max_rounds = TextArea::new(vec!["4".to_string()]);
        modal.field_index = modal.fields().len() - 2;
    }
    app.handle_key(key(KeyCode::Enter)).expect("save");
    assert!(app.modal.is_none(), "save should close the dialog");

    let saved = app.ops.config.load_fresh().expect("reload");
    let orch = crate::core::config::OrchestrationSettings::from_mapping(&saved.orchestration);
    assert!(!orch.queue_enabled);
    assert_eq!(orch.max_running_total, 4);
    assert_eq!(orch.max_running_per_role.get("designer").copied(), Some(2));
    assert_eq!(
        orch.max_running_per_backend_model
            .get("claude/opus")
            .copied(),
        Some(1)
    );
    assert_eq!(
        orch.max_running_per_backend_model
            .get("opencode/opus")
            .copied(),
        Some(2),
        "bare opus is prefixed with the selected default backend: {:?}",
        orch.max_running_per_backend_model
    );
    assert!(!orch.auto_restart_enabled);
    assert_eq!(orch.auto_restart_delays_minutes, vec![5, 15]);
    assert!(orch.designer.enabled);
    assert!(orch.reviewer.enabled);
    assert_eq!(
        orch.reviewer.on_changes_requested,
        crate::core::config::OnChangesRequested::Todo
    );
    assert_eq!(orch.reviewer.max_rounds, 4);
    assert_eq!(
        saved
            .orchestration
            .get("extra_user_key")
            .and_then(|value| value.as_str()),
        Some("keep-me")
    );
    assert_eq!(
        saved
            .orchestration
            .get("designer")
            .and_then(|value| value.get("note"))
            .and_then(|value| value.as_str()),
        Some("leave-this")
    );
}

#[test]
fn settings_model_cap_rejects_unknown_backend_and_empty_model() {
    let (_dir, mut app) = settings_app();
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");
    {
        let modal = app.modal.as_mut().expect("settings");
        *modal.max_running_per_backend_model = TextArea::new(vec!["mystery/model: 1".to_string()]);
        modal.field_index = modal.fields().len() - 2;
    }
    app.handle_key(key(KeyCode::Enter)).expect("save rejected");
    let modal = app.modal.as_ref().expect("stays open");
    assert_eq!(modal.active_field(), DialogField::MaxRunningPerBackendModel);
    assert!(
        modal
            .error
            .as_deref()
            .is_some_and(|error| error.contains("Unknown backend")),
        "{:?}",
        modal.error
    );

    {
        let modal = app.modal.as_mut().expect("settings");
        *modal.max_running_per_backend_model = TextArea::new(vec!["claude/".to_string()]);
        modal.field_index = modal.fields().len() - 2;
    }
    app.handle_key(key(KeyCode::Enter))
        .expect("save rejected empty model");
    let modal = app.modal.as_ref().expect("stays open");
    assert!(
        modal
            .error
            .as_deref()
            .is_some_and(|error| error.contains("model id")),
        "{:?}",
        modal.error
    );
}

#[test]
fn settings_model_cap_prefills_backend_prefix_on_first_edit() {
    let (_dir, mut app) = settings_app();
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::MaxRunningPerBackendModel);
    *app.modal.as_mut().unwrap().max_running_per_backend_model = TextArea::default();
    app.handle_key(key(KeyCode::Char('o'))).expect("type model");
    let text = app
        .modal
        .as_ref()
        .unwrap()
        .max_running_per_backend_model
        .lines()
        .join("");
    assert_eq!(text, "opencode/o");
}

#[test]
fn settings_designer_backend_change_does_not_clobber_default_model() {
    let (_dir, mut app) = settings_app();
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");
    let primary_model = app
        .modal
        .as_ref()
        .unwrap()
        .model_text()
        .expect("primary model");
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::DesignerAgentSettings);
    app.handle_key(key(KeyCode::Enter))
        .expect("open designer settings");
    app.handle_key(key(KeyCode::Down))
        .expect("change designer backend");
    assert_eq!(
        app.modal.as_ref().unwrap().model_text().as_deref(),
        Some(primary_model.as_str()),
        "changing the designer backend must not rewrite the project default model"
    );
    assert!(
        app.modal
            .as_ref()
            .unwrap()
            .backend_text_for(super::dialogs::AgentSlot::Designer)
            .is_some()
    );
}

#[test]
fn mouse_backend_selection_refreshes_each_role_popup() {
    // Given each Project Settings agent launcher in turn.
    for (launcher, slot, backend_field) in [
        (
            DialogField::AgentSettings,
            AgentSlot::Primary,
            DialogField::Backend,
        ),
        (
            DialogField::DesignerAgentSettings,
            AgentSlot::Designer,
            DialogField::DesignerBackend,
        ),
        (
            DialogField::ReviewerAgentSettings,
            AgentSlot::Reviewer,
            DialogField::ReviewerBackend,
        ),
    ] {
        let (_dir, mut app) = settings_app();
        app.handle_key(key(KeyCode::Char('s')))
            .expect("open settings");
        app.modal.as_mut().expect("settings").focus_field(launcher);
        app.handle_key(key(KeyCode::Enter)).expect("open popup");
        let current = app.modal.as_ref().expect("popup").backend_text_for(slot);
        let target = app
            .modal
            .as_ref()
            .expect("popup")
            .options_for(backend_field)
            .iter()
            .enumerate()
            .find(|(_, option)| option.value.is_some() && option.value != current)
            .map(|(index, option)| (index, option.value.clone()))
            .expect("alternate backend");
        let _ = render_at(&mut app, 120, 40);
        let hit = modal_hitbox(
            &app,
            HitAction::ModalOption {
                field: backend_field,
                index: target.0,
            },
        );

        // When the backend option is clicked.
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: hit.x,
            row: hit.y,
            modifiers: KeyModifiers::NONE,
        })
        .expect("select backend");

        // Then the role keeps its popup and receives refreshed dependent options.
        let modal = app.modal.as_ref().expect("popup remains");
        assert_eq!(modal.agent_popup_slot(), Some(slot));
        assert_eq!(modal.backend_text_for(slot), target.1);
        assert!(!modal.options_for(backend_field).is_empty());
        let model_field = match slot {
            AgentSlot::Primary => DialogField::Model,
            AgentSlot::Designer => DialogField::DesignerModel,
            AgentSlot::Promptmax => DialogField::PromptmaxModel,
            AgentSlot::Reviewer => DialogField::ReviewerModel,
            AgentSlot::Arbiter => DialogField::ArbiterModel,
        };
        assert!(modal.options_for(model_field).len() > 1);
    }
}

#[test]
fn wide_board_status_bar_is_not_clickable() {
    let (_dir, mut app) = settings_app();
    let _ = render_at(&mut app, 240, 28);
    let status_row = 28u16 - 1;
    assert!(
        !app.hitboxes
            .iter()
            .any(|hitbox| hitbox.area.y == status_row),
        "status bar must register no hitboxes"
    );
}

#[test]
fn opencode_model_options_order_default_then_recent_then_alphabetical() {
    let dir = tempfile::tempdir().expect("tempdir");
    Storage::new(dir.path()).init_board().expect("init board");
    std::fs::write(
        dir.path().join(".kanban/config.yaml"),
        "notifications:\n  enabled: false\nauto_launch:\n  enabled: false\nagents:\n  opencode:\n    command: /nonexistent/opencode-disabled-for-tests\n",
    )
    .expect("quiet config");
    // Two known recent models (the default among them is not repeated), plus
    // one that the model list no longer contains.
    std::fs::write(
        dir.path().join(".kanban/recent_models"),
        "opencode-go/minimax-m3\nopenai/gpt-5.5\nopencode-go/mimo-v2.5\ngone/model\n",
    )
    .expect("recent models");
    let mut app = App::new(dir.path()).expect("create app");

    app.handle_key(key(KeyCode::Char('n'))).expect("new");
    let modal = app.modal.as_ref().expect("modal");
    let values: Vec<Option<&str>> = modal
        .model_options
        .iter()
        .map(|option| option.value.as_deref())
        .collect();
    assert_eq!(
        values,
        [
            None,
            Some("openai/gpt-5.5"),
            Some("opencode-go/minimax-m3"),
            Some("opencode-go/mimo-v2.5"),
            Some("opencode-go/deepseek-v4-flash"),
            Some("opencode-go/kimi-k2.7-code"),
            Some("opencode/deepseek-v4-flash-free"),
        ]
    );
    // Without a live opencode catalog no variants are known, so the effort
    // selector only offers the backend default.
    let modal = app.modal.as_ref().expect("modal");
    assert_eq!(modal.effort_options.len(), 1);
    assert!(modal.effort_options[0].value.is_none());
    app.handle_key(key(KeyCode::Esc)).expect("close");
}

#[test]
fn mouse_click_opens_card_detail_on_first_release() {
    let (_dir, mut app) = populated_app();
    let _ = render_snapshot(&mut app);
    let (column, card, area) = card_hits(&app)[1];
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: area.x + 1,
        row: area.y + 1,
        modifiers: KeyModifiers::NONE,
    };
    app.handle_mouse(click).expect("press");
    assert_eq!(app.focused_column, column);
    assert_eq!(app.focused_card, card);
    assert_eq!(app.screen, Screen::Board);
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        ..click
    })
    .expect("release first click");
    assert_eq!(app.screen, Screen::Detail);
}

#[test]
fn mouse_drag_selects_rendered_text_and_marks_it_for_copy() {
    let (_dir, mut app) = app_with_board();
    app.status = "select me".to_string();
    let _ = render_at(&mut app, 96, 28);
    let row = 27;

    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 1,
        row,
        modifiers: KeyModifiers::NONE,
    })
    .expect("start selection");
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Drag(MouseButton::Left),
        column: 9,
        row,
        modifiers: KeyModifiers::NONE,
    })
    .expect("extend selection");

    let selected_style = style_at(&mut app, 96, 28, 1, row);
    assert!(selected_style.add_modifier.contains(Modifier::REVERSED));
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: 9,
        row,
        modifiers: KeyModifiers::NONE,
    })
    .expect("copy selection");
    assert_eq!(app.take_pending_copy().as_deref(), Some("select me"));
}

fn drag_select(app: &mut App, from: (u16, u16), to: (u16, u16)) -> Option<String> {
    for (kind, (column, row)) in [
        (MouseEventKind::Down(MouseButton::Left), from),
        (MouseEventKind::Drag(MouseButton::Left), to),
        (MouseEventKind::Up(MouseButton::Left), to),
    ] {
        app.handle_mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
        .expect("drag select");
    }
    app.take_pending_copy()
}

fn find_on_screen(screen: &str, needle: &str) -> (u16, u16) {
    screen
        .lines()
        .enumerate()
        .find_map(|(row, line)| {
            let byte = line.find(needle)?;
            let column = line[..byte].chars().count();
            Some((column as u16, row as u16))
        })
        .unwrap_or_else(|| panic!("{needle:?} not on screen:\n{screen}"))
}

#[test]
fn copying_thread_paragraphs_drops_frames_and_rejoins_wrapped_lines() {
    let (dir, mut app) = app_with_board();
    let task = app.ops.create_task(NewTask::titled("Copy me")).unwrap();
    let first = format!("Alpha {}omega.", "lorem ipsum dolor sit amet ".repeat(8));
    let body = format!("{first}\n\nSecond paragraph stays apart.\n- list item one");
    ThreadManager::new(dir.path())
        .unwrap()
        .post(
            &task.id,
            crate::core::models::MessageRole::Agent,
            crate::core::models::MessageKind::Context,
            &body,
            None,
            Vec::new(),
            Some("agent".to_string()),
        )
        .unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    app.clamp_focus();
    app.handle_key(key(KeyCode::Enter)).unwrap();

    let screen = render_at(&mut app, 60, 40);
    let start = find_on_screen(&screen, "Alpha");
    let end = find_on_screen(&screen, "list item one");
    // Drag past the pane's right edge, as a sweep over whole lines does.
    let copied = drag_select(&mut app, start, (59, end.1)).expect("copied text");

    assert_eq!(
        copied,
        format!("{first}\n\nSecond paragraph stays apart.\n• list item one")
    );
}

#[test]
fn markdown_link_hover_tracks_scrolled_table_cells() {
    let (dir, mut app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask::titled("Markdown links"))
        .unwrap();
    ThreadManager::new(dir.path()).unwrap().post(
        &task.id,
        crate::core::models::MessageRole::Agent,
        crate::core::models::MessageKind::Context,
        &format!("### Heading\n\n| Name | Value |\n| --- | --- |\n| [**Benchmark** methodology](https://example.org/bench#cold) | *OK* |\n\n{}", "Tail\n".repeat(20)),
        None, Vec::new(), Some("agent".to_owned()),
    ).unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    app.clamp_focus();
    app.handle_key(key(KeyCode::Enter)).unwrap();
    let before = rendered_buffer(&mut app, 60, 30);
    let (area, target) = app.thread_links.first().cloned().expect("visible link");
    assert_eq!(target, "https://example.org/bench#cold");
    assert!(
        !before[(area.x, area.y)]
            .modifier
            .contains(Modifier::UNDERLINED)
    );
    app.handle_mouse(mouse(MouseEventKind::Moved, area.x, area.y))
        .unwrap();
    let hovered = rendered_buffer(&mut app, 60, 30);
    assert!(
        hovered[(area.x, area.y)]
            .modifier
            .contains(Modifier::UNDERLINED)
    );
    assert_eq!(hovered[(area.x, area.y)].symbol(), "B");
    app.handle_mouse(mouse(MouseEventKind::Moved, 0, 0))
        .unwrap();
    let after = rendered_buffer(&mut app, 60, 30);
    assert!(
        !after[(area.x, area.y)]
            .modifier
            .contains(Modifier::UNDERLINED)
    );
    app.detail.as_mut().unwrap().scroll += 1;
    let scrolled = rendered_buffer(&mut app, 60, 30);
    let (shifted, _) = app.thread_links.first().unwrap();
    assert_eq!(shifted.y, area.y - 1);
    assert_eq!(scrolled[(shifted.x, shifted.y)].symbol(), "B");
}

#[test]
fn copying_a_scrolled_thread_skips_the_scrollbar_column() {
    let (dir, mut app) = app_with_board();
    let task = app.ops.create_task(NewTask::titled("Scrolled")).unwrap();
    let body = (0..30)
        .map(|index| format!("line number {index}"))
        .collect::<Vec<_>>()
        .join("\n");
    ThreadManager::new(dir.path())
        .unwrap()
        .post(
            &task.id,
            crate::core::models::MessageRole::Agent,
            crate::core::models::MessageKind::Context,
            &body,
            None,
            Vec::new(),
            Some("agent".to_string()),
        )
        .unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    app.clamp_focus();
    app.handle_key(key(KeyCode::Enter)).unwrap();

    let screen = render_at(&mut app, 60, 24);
    assert!(app.detail.as_ref().unwrap().max_scroll > 0, "{screen}");
    let start = find_on_screen(&screen, "line number 0");
    let end = find_on_screen(&screen, "line number 2");
    let copied = drag_select(&mut app, start, (59, end.1)).expect("copied text");

    assert_eq!(copied, "line number 0\nline number 1\nline number 2");
}

#[test]
fn copying_several_card_rows_keeps_only_the_card_text() {
    let (_dir, mut app) = populated_app();
    let _ = render_snapshot(&mut app);
    let (_, _, area) = card_hits(&app)[0];
    let copied = drag_select(
        &mut app,
        (area.x + 1, area.y + 1),
        (area.x + area.width - 1, area.y + area.height - 2),
    )
    .expect("copied card text");

    assert!(copied.lines().count() > 1, "copied: {copied:?}");
    for glyph in ['│', '─', '┌', '┐', '└', '┘', '╭', '╮', '╰', '╯'] {
        assert!(
            !copied.contains(glyph),
            "frame {glyph:?} leaked: {copied:?}"
        );
    }
}

#[test]
fn selected_text_keeps_wide_unicode_cells_once() {
    let (_dir, mut app) = app_with_board();
    app.status = "界x".to_string();
    let _ = render_at(&mut app, 96, 28);
    let row = 27;

    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Drag(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        app.handle_mouse(MouseEvent {
            kind,
            column: if matches!(kind, MouseEventKind::Down(_)) {
                1
            } else {
                3
            },
            row,
            modifiers: KeyModifiers::NONE,
        })
        .expect("select unicode text");
    }

    assert_eq!(app.take_pending_copy().as_deref(), Some("界x"));
}

#[test]
fn drag_selects_card_text_without_moving_or_opening_it() {
    let (_dir, mut app) = populated_app();
    let _ = render_snapshot(&mut app);
    let (column, card, area) = card_hits(&app)[0];
    let task_id = app.visible_tasks_for_column(column)[card].id.clone();
    let original_status = app.ops.get_task(&task_id).unwrap().unwrap().status;
    let row = area.y + 1;

    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: area.x + 2,
        row,
        modifiers: KeyModifiers::NONE,
    })
    .expect("start card text selection");
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Drag(MouseButton::Left),
        column: area.x + 8,
        row,
        modifiers: KeyModifiers::NONE,
    })
    .expect("select card text");
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: area.x + 8,
        row,
        modifiers: KeyModifiers::NONE,
    })
    .expect("copy card text");

    assert!(app.take_pending_copy().is_some());
    assert_eq!(app.screen, Screen::Board);
    assert!(app.dragging.is_none());
    assert_eq!(
        app.ops.get_task(&task_id).unwrap().unwrap().status,
        original_status
    );
}

#[test]
fn ctrl_c_copies_only_the_viewed_task_to_todo_from_every_column() {
    for status in ["todo", "in_progress", "review", "done", "archive"] {
        let (_dir, mut app) = app_with_board();
        let source = app
            .ops
            .create_task(NewTask::titled("Copy this task"))
            .expect("create source task");
        app.ops.move_task(&source.id, status, false).unwrap();
        app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
        if status == "archive" {
            app.handle_key(key(KeyCode::Char('a'))).unwrap();
        } else {
            app.focused_column = app
                .board
                .columns
                .iter()
                .position(|column| column.id == status)
                .unwrap();
        }
        app.handle_key(key(KeyCode::Enter)).unwrap();
        assert_eq!(app.screen, Screen::Detail);
        assert_eq!(app.detail.as_ref().unwrap().focus, DetailFocus::Thread);

        app.handle_key(ctrl_key(KeyCode::Char('c'))).unwrap();

        let copied = app.focused_task().expect("focus copied task");
        assert_ne!(copied.id, source.id);
        assert_eq!(copied.title, source.title);
        assert_eq!(copied.status, TaskStatus::Todo);
        assert!(copied.completed_at.is_none());
        assert_eq!(app.screen, Screen::Board);
        assert!(!app.should_quit);
        assert_eq!(
            app.ops
                .get_task(&source.id)
                .unwrap()
                .unwrap()
                .status
                .as_str(),
            status
        );
    }
}

#[test]
fn ctrl_c_exits_without_copying_on_board_dialogs_and_detail_text_panels() {
    for context in ["board", "new", "edit", "review_edits", "answer", "search"] {
        let (_dir, mut app) = app_with_board();
        let source = app.ops.create_task(NewTask::titled("Do not copy")).unwrap();
        if context == "review_edits" {
            app.ops.move_task(&source.id, "review", false).unwrap();
        } else if context == "answer" {
            app.ops
                .ask_question(&source.id, "Question?", "agent", vec![])
                .unwrap();
        }
        app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
        let status = app.ops.get_task(&source.id).unwrap().unwrap().status;
        app.focused_column = app
            .board
            .columns
            .iter()
            .position(|column| column.id == status.as_str())
            .unwrap();
        match context {
            "new" => app.dispatch(UiAction::NewTask).unwrap(),
            "edit" => app.dispatch(UiAction::EditTask).unwrap(),
            "review_edits" | "answer" => {
                app.handle_key(key(KeyCode::Enter)).unwrap();
                app.detail.as_mut().unwrap().focus = if context == "answer" {
                    DetailFocus::Answer
                } else {
                    DetailFocus::Edits
                };
            }
            "search" => app.handle_key(key(KeyCode::Char('/'))).unwrap(),
            _ => {}
        }
        app.handle_key(ctrl_key(KeyCode::Char('c'))).unwrap();
        assert!(!app.should_quit, "{context}");
        app.handle_key(ctrl_key(KeyCode::Char('c'))).unwrap();
        assert!(app.should_quit, "{context}");
        assert_eq!(
            app.ops
                .list_tasks(None, None, "created", "asc")
                .unwrap()
                .into_iter()
                .map(|task| task.id)
                .collect::<Vec<_>>(),
            vec![source.id],
            "{context}"
        );
    }
}

#[test]
fn copied_notice_restores_previous_status_after_three_seconds() {
    let (_dir, mut app) = app_with_board();
    app.status = "previous status".to_string();

    app.finish_copy(Ok(()));
    assert_eq!(app.status, "Copied selected text to clipboard");
    app.finish_copy(Ok(()));
    app.expire_copy_notice_at(Instant::now() + Duration::from_secs(4));
    assert_eq!(app.status, "previous status");
}

#[test]
fn mouse_move_highlights_board_cards() {
    let (_dir, mut app) = populated_app();
    let _ = render_snapshot(&mut app);
    let (column, card, area) = card_hits(&app)[1];

    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: area.x + 1,
        row: area.y + 1,
        modifiers: KeyModifiers::NONE,
    })
    .expect("hover card");

    assert!(app.is_hovered(HitAction::FocusCard { column, card }));
    let style = style_at(&mut app, 96, 28, area.x, area.y);
    assert_eq!(style.fg, Some(app.theme.focus));
}
#[test]
fn hover_selects_the_card_so_enter_opens_it() {
    let (_dir, mut app) = populated_app();
    let _ = render_snapshot(&mut app);
    assert_eq!((app.focused_column, app.focused_card), (0, 0));
    let (column, card, area) = card_hits(&app)[1];
    let hovered_id = app.visible_tasks_for_column(column)[card].id.clone();

    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: area.x + 1,
        row: area.y + 1,
        modifiers: KeyModifiers::NONE,
    })
    .expect("hover card");

    assert_eq!((app.focused_column, app.focused_card), (column, card));
    app.handle_key(key(KeyCode::Enter))
        .expect("open hovered card");
    assert_eq!(app.screen, Screen::Detail);
    assert_eq!(
        app.detail.as_ref().expect("detail open").task_id,
        hovered_id
    );
}

#[test]
fn keyboard_navigation_retires_the_selection_under_the_pointer() {
    let (_dir, mut app) = plain_tasks_app(3);
    let _ = render_snapshot(&mut app);
    let (_, hovered, hover_area) = card_hits(&app)[1];
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: hover_area.x + 1,
        row: hover_area.y + 1,
        modifiers: KeyModifiers::NONE,
    })
    .expect("hover middle card");
    assert_eq!(app.focused_card, hovered);

    // The pointer never moves, yet the selection does: the card under the
    // resting pointer must stop reading as selected.
    app.handle_key(key(KeyCode::Down)).expect("move selection");
    assert_eq!(app.focused_card, hovered + 1);
    let retired = style_at(&mut app, 96, 28, hover_area.x, hover_area.y);
    assert_ne!(retired.fg, Some(app.theme.focus));
}

#[test]
fn hovering_a_card_takes_the_selection_from_the_keyboard() {
    let (_dir, mut app) = plain_tasks_app(3);
    let _ = render_snapshot(&mut app);
    app.handle_key(key(KeyCode::Down)).expect("keyboard select");
    let (_, _, second_area) = card_hits(&app)[1];
    let (_, _, third_area) = card_hits(&app)[2];

    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: third_area.x + 1,
        row: third_area.y + 1,
        modifiers: KeyModifiers::NONE,
    })
    .expect("hover third card");

    assert_eq!(app.focused_card, 2);
    let dropped = style_at(&mut app, 96, 28, second_area.x, second_area.y);
    assert_ne!(dropped.fg, Some(app.theme.focus));
    let selected = style_at(&mut app, 96, 28, third_area.x, third_area.y);
    assert_eq!(selected.fg, Some(app.theme.focus));
}

#[test]
fn a_card_drag_sweeps_the_pointer_without_stealing_the_selection() {
    let (_dir, mut app) = populated_app();
    let _ = render_snapshot(&mut app);
    let (column, _, source) = card_hits(&app)[0];
    let (_, _, target) = card_hits(&app)[1];
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: source.x + 2,
        row: source.y + 1,
        modifiers: KeyModifiers::NONE,
    })
    .expect("lift card");
    assert_eq!((app.focused_column, app.focused_card), (column, 0));

    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Drag(MouseButton::Left),
        column: target.x + 2,
        row: target.y + 1,
        modifiers: KeyModifiers::NONE,
    })
    .expect("drag over another column");
    assert_eq!((app.focused_column, app.focused_card), (column, 0));
}

#[test]
fn hovering_behind_an_open_modal_keeps_the_selection() {
    let (_dir, mut app) = plain_tasks_app(3);
    let _ = render_snapshot(&mut app);
    let (_, _, area) = card_hits(&app)[2];
    app.handle_key(key(KeyCode::Char('n')))
        .expect("open dialog");

    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: area.x + 1,
        row: area.y + 1,
        modifiers: KeyModifiers::NONE,
    })
    .expect("hover behind modal");
    assert_eq!((app.focused_column, app.focused_card), (0, 0));
}

#[test]
fn hovering_the_question_preview_selects_its_card() {
    let (_dir, mut app) = populated_app();
    let _ = render_snapshot(&mut app);
    let preview = app
        .hitboxes
        .iter()
        .find(|hitbox| matches!(hitbox.action, HitAction::OpenAnswer { .. }))
        .copied()
        .expect("question preview hitbox");
    let HitAction::OpenAnswer { column, card } = preview.action else {
        unreachable!("checked above");
    };
    app.handle_key(key(KeyCode::Right))
        .expect("focus in-progress");
    app.handle_key(key(KeyCode::Right)).expect("focus review");

    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: preview.area.x + 1,
        row: preview.area.y,
        modifiers: KeyModifiers::NONE,
    })
    .expect("hover preview line");
    assert_eq!((app.focused_column, app.focused_card), (column, card));
}

#[test]
fn mouse_move_highlights_detail_buttons_and_answer_choices() {
    let (_dir, mut app) = populated_app();
    let _ = render_snapshot(&mut app);
    let (column, card, _) = card_hits(&app)[0];
    app.focused_column = column;
    app.focused_card = card;
    app.handle_key(key(KeyCode::Enter)).expect("detail");

    let _ = render_snapshot(&mut app);
    let run_hit = app
        .hitboxes
        .iter()
        .find(|hitbox| hitbox.action == HitAction::Action(UiAction::Run))
        .copied()
        .expect("run button hitbox");
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: run_hit.area.x + 2,
        row: run_hit.area.y,
        modifiers: KeyModifiers::NONE,
    })
    .expect("hover run button");
    let button_style = style_at(&mut app, 96, 28, run_hit.area.x + 2, run_hit.area.y);
    assert_eq!(button_style.fg, Some(app.theme.focus));
    assert!(button_style.add_modifier.contains(Modifier::BOLD));

    let _ = render_snapshot(&mut app);
    let answer_hit = app
        .hitboxes
        .iter()
        .find(|hitbox| hitbox.action == HitAction::DetailAnswerOption { index: 1 })
        .copied()
        .expect("answer option hitbox");
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: answer_hit.area.x + 1,
        row: answer_hit.area.y,
        modifiers: KeyModifiers::NONE,
    })
    .expect("hover answer option");
    let answer_style = style_at(&mut app, 96, 28, answer_hit.area.x + 1, answer_hit.area.y);
    assert_eq!(answer_style.fg, Some(app.theme.focus));
    assert!(answer_style.add_modifier.contains(Modifier::BOLD));
}

#[test]
fn mouse_move_highlights_modal_fields_options_and_buttons() {
    let (_dir, mut app) = populated_app();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");

    app.modal
        .as_mut()
        .expect("modal")
        .focus_field(DialogField::AgentSettings);
    app.handle_key(key(KeyCode::Enter)).expect("open popup");
    let _ = render_at(&mut app, 120, 32);
    let backend_hit = app
        .hitboxes
        .iter()
        .find(|hitbox| hitbox.action == HitAction::ModalField(DialogField::Backend))
        .copied()
        .expect("backend field hitbox");
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: backend_hit.area.x + 1,
        row: backend_hit.area.y + 1,
        modifiers: KeyModifiers::NONE,
    })
    .expect("hover backend field");
    let field_style = style_at(&mut app, 120, 32, backend_hit.area.x, backend_hit.area.y);
    assert_eq!(field_style.fg, Some(app.theme.focus));

    let _ = render_at(&mut app, 120, 32);
    let option_hit = app
        .hitboxes
        .iter()
        .find(|hitbox| {
            hitbox.action
                == HitAction::ModalOption {
                    field: DialogField::Backend,
                    index: 0,
                }
        })
        .copied()
        .expect("backend option hitbox");
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: option_hit.area.x + 1,
        row: option_hit.area.y,
        modifiers: KeyModifiers::NONE,
    })
    .expect("hover backend option");
    let option_style = style_at(&mut app, 120, 32, option_hit.area.x + 1, option_hit.area.y);
    assert_eq!(option_style.fg, Some(app.theme.focus));
    assert!(option_style.add_modifier.contains(Modifier::BOLD));

    let _ = render_at(&mut app, 120, 32);
    let save_hit = app
        .hitboxes
        .iter()
        .find(|hitbox| hitbox.action == HitAction::ModalButton(ModalButton::Save))
        .copied()
        .expect("save button hitbox");
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: save_hit.area.x + 2,
        row: save_hit.area.y,
        modifiers: KeyModifiers::NONE,
    })
    .expect("hover save button");
    let save_style = style_at(&mut app, 120, 32, save_hit.area.x + 2, save_hit.area.y);
    assert_eq!(save_style.fg, Some(app.theme.focus));
    assert!(save_style.add_modifier.contains(Modifier::BOLD));
}

#[test]
fn modal_and_help_block_mouse_click_through() {
    let (_dir, mut app) = populated_app();
    let _ = render_snapshot(&mut app);
    let (_, _, area) = card_hits(&app)[1];
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: area.x + 1,
        row: area.y + 1,
        modifiers: KeyModifiers::NONE,
    };
    let original_focus = (app.focused_column, app.focused_card);
    app.handle_key(key(KeyCode::Char('n'))).unwrap();
    app.handle_mouse(click).unwrap();
    assert!(app.modal.is_some());
    assert_eq!((app.focused_column, app.focused_card), original_focus);
    app.handle_key(key(KeyCode::Esc)).unwrap();
    app.handle_key(key(KeyCode::Char('?'))).unwrap();
    app.handle_mouse(click).unwrap();
    assert_eq!(app.screen, Screen::Help);
    assert_eq!((app.focused_column, app.focused_card), original_focus);
}

#[test]
fn review_editor_navigation_and_thread_focus_are_distinct() {
    let (_dir, mut app) = app_with_board();
    let task = app.ops.create_task(NewTask::titled("Edit review")).unwrap();
    app.ops.set_review_edits(&task.id, "abcdef").unwrap();
    app.ops.move_task(&task.id, "review", false).unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    app.focused_column = review_column(&app);
    app.focused_card = 0;
    app.handle_key(key(KeyCode::Enter)).unwrap();

    // Review opens on the thread: arrows scroll, and one Esc closes the detail.
    assert_eq!(app.detail.as_ref().unwrap().focus, DetailFocus::Thread);
    app.handle_key(key(KeyCode::Down)).unwrap();
    assert_eq!(app.detail.as_ref().unwrap().scroll, 1);
    assert_eq!(
        app.detail.as_ref().unwrap().review_edits.lines().join("\n"),
        "abcdef"
    );
    app.handle_key(key(KeyCode::Esc)).unwrap();
    assert_eq!(app.screen, Screen::Board);
    assert!(app.detail.is_none());

    app.handle_key(key(KeyCode::Enter)).unwrap();
    assert_eq!(app.detail.as_ref().unwrap().focus, DetailFocus::Thread);
    // Tab focuses the editor (task is in Review, no open questions).
    app.handle_key(key(KeyCode::Tab)).unwrap();
    assert_eq!(app.detail.as_ref().unwrap().focus, DetailFocus::Edits);
    app.handle_key(key(KeyCode::End)).unwrap();
    assert_eq!(app.detail.as_ref().unwrap().review_edits.cursor(), (0, 6));
    app.handle_key(key(KeyCode::Left)).unwrap();
    app.handle_key(key(KeyCode::Char('т'))).unwrap();
    assert_eq!(
        app.detail.as_ref().unwrap().review_edits.lines().join("\n"),
        "abcdeтf"
    );

    // Esc leaves the editor first, then closes the task detail from thread focus.
    app.handle_key(key(KeyCode::Esc)).unwrap();
    assert_eq!(app.screen, Screen::Detail);
    assert_eq!(app.detail.as_ref().unwrap().focus, DetailFocus::Thread);
    app.handle_key(key(KeyCode::Esc)).unwrap();
    assert_eq!(app.screen, Screen::Board);
    assert!(app.detail.is_none());
}

#[test]
fn review_editor_ctrl_arrows_move_by_word_when_focused() {
    let (_dir, mut app) = open_focused_review_editor("hello world foo");

    app.handle_key(key(KeyCode::End)).unwrap();
    assert_eq!(app.detail.as_ref().unwrap().review_edits.cursor(), (0, 15));

    app.handle_key(ctrl_key(KeyCode::Left)).unwrap();
    assert_eq!(app.detail.as_ref().unwrap().review_edits.cursor(), (0, 12));
    app.handle_key(ctrl_key(KeyCode::Left)).unwrap();
    assert_eq!(app.detail.as_ref().unwrap().review_edits.cursor(), (0, 6));

    app.handle_key(ctrl_key(KeyCode::Right)).unwrap();
    assert_eq!(app.detail.as_ref().unwrap().review_edits.cursor(), (0, 12));
    assert_eq!(
        app.detail.as_ref().unwrap().review_edits.lines().join("\n"),
        "hello world foo"
    );
}

#[test]
fn review_editor_ctrl_backspace_and_delete_remove_words_when_focused() {
    let (_dir, mut app) = open_focused_review_editor("hello world foo");

    app.handle_key(key(KeyCode::End)).unwrap();
    app.handle_key(ctrl_key(KeyCode::Backspace)).unwrap();
    assert_eq!(
        app.detail.as_ref().unwrap().review_edits.lines().join("\n"),
        "hello world "
    );

    app.handle_key(key(KeyCode::Home)).unwrap();
    app.handle_key(ctrl_key(KeyCode::Delete)).unwrap();
    assert_eq!(
        app.detail.as_ref().unwrap().review_edits.lines().join("\n"),
        " world "
    );
}

#[test]
fn review_editor_alt_delete_removes_next_word_like_description() {
    let (_dir, mut app) = open_focused_review_editor("hello world foo");

    app.handle_key(key(KeyCode::Home)).unwrap();
    app.handle_key(alt_key(KeyCode::Delete)).unwrap();
    assert_eq!(
        app.detail.as_ref().unwrap().review_edits.lines().join("\n"),
        " world foo"
    );
}

#[test]
fn review_editor_ctrl_delete_removes_next_word_after_wrap_render() {
    let (_dir, mut app) = open_focused_review_editor("hello world foo");
    let _ = render_at(&mut app, 72, 40);

    app.handle_key(key(KeyCode::Home)).unwrap();
    app.handle_key(ctrl_key(KeyCode::Delete)).unwrap();
    assert_eq!(
        app.detail.as_ref().unwrap().review_edits.lines().join("\n"),
        " world foo"
    );

    app.handle_key(key(KeyCode::Home)).unwrap();
    app.handle_key(KeyEvent::new(
        KeyCode::Delete,
        KeyModifiers::CONTROL | KeyModifiers::ALT,
    ))
    .unwrap();
    assert_eq!(
        app.detail.as_ref().unwrap().review_edits.lines().join("\n"),
        " foo"
    );
}

#[test]
fn review_editor_ctrl_s_still_saves_after_word_hotkeys() {
    let (_dir, mut app) = open_focused_review_editor("hello world foo");

    app.handle_key(key(KeyCode::End)).unwrap();
    app.handle_key(ctrl_key(KeyCode::Backspace)).unwrap();
    app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL))
        .unwrap();

    let task_id = app.detail.as_ref().unwrap().task_id.clone();
    let saved = app.ops.get_task(&task_id).unwrap().unwrap();
    assert_eq!(saved.review_edits, "hello world ");
}

#[test]
fn clicking_review_editor_focuses_it_and_highlights_panel() {
    let (_dir, mut app) = app_with_board();
    let task = app.ops.create_task(NewTask::titled("Edit review")).unwrap();
    app.ops.set_review_edits(&task.id, "abcdef").unwrap();
    app.ops.move_task(&task.id, "review", false).unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    app.focused_column = review_column(&app);
    app.focused_card = 0;
    app.handle_key(key(KeyCode::Enter)).unwrap();

    let initial = render_at(&mut app, 96, 28);
    assert!(
        initial.contains("Review edits · type or Tab to edit"),
        "initial render should advertise keyboard focus path:\n{initial}"
    );
    let edits = app
        .hitboxes
        .iter()
        .find(|hitbox| hitbox.action == HitAction::DetailEdits)
        .copied()
        .expect("review edits hitbox");

    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: edits.area.x + 1,
        row: edits.area.y + 1,
        modifiers: KeyModifiers::NONE,
    };
    app.handle_mouse(click).unwrap();

    assert_eq!(app.detail.as_ref().unwrap().focus, DetailFocus::Edits);
    let focused = render_at(&mut app, 96, 28);
    assert!(
        focused.contains("Review edits [focused]"),
        "focused render should show review editor highlight title:\n{focused}"
    );
}

/// Input-provenance — files read/written, URLs, MCP the agent actually consumed,
/// sourced from a harvested manifest — is kept out of the thread entirely and
/// shown only in the `v` popup, so the conversation panel stays clean.
#[test]
fn input_provenance_shows_in_v_popup_not_thread() {
    let (dir, mut app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask {
            title: "Provenance card".to_string(),
            agent_backend: Some("claude".to_string()),
            ..Default::default()
        })
        .unwrap();
    ThreadManager::new(dir.path())
        .unwrap()
        .post(
            &task.id,
            crate::core::models::MessageRole::System,
            crate::core::models::MessageKind::AgentStep,
            "■ exit session=ses-prov code=0 outcome=Closed auto_resumes=0 \
             reads=1 writes=1 urls=1 mcp=1 → provenance: .kanban/provenance/ses-prov.yaml",
            None,
            Vec::new(),
            Some("kanban".to_string()),
        )
        .unwrap();
    crate::core::provenance::write_manifest(
        &app.ops.storage.provenance_dir,
        &crate::core::provenance::InputManifest {
            session_id: "ses-prov".to_string(),
            backend: "claude".to_string(),
            reads: vec!["src/core/operations.rs".to_string()],
            writes: vec!["src/core/config.rs".to_string()],
            urls: vec!["https://example.com/doc".to_string()],
            mcp: vec!["github:list_prs".to_string()],
            generated_at: "2026-07-21T00:00:00".to_string(),
            ..Default::default()
        },
    )
    .unwrap();

    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    app.clamp_focus();
    app.handle_key(key(KeyCode::Enter)).unwrap();

    // The thread panel must not carry the provenance section any more.
    let thread = render_snapshot(&mut app);
    assert!(
        !thread.contains("Inputs (provenance)"),
        "provenance must not render in the thread panel:\n{thread}"
    );

    // It lives only in the `v` popup.
    app.handle_key(key(KeyCode::Char('v')))
        .expect("open inputs popup");
    assert_eq!(app.screen, Screen::TextView);
    insta::assert_snapshot!("detail_provenance", render_snapshot(&mut app));
}

/// The thread wraps its lines, so a narrow terminal renders one logical line
/// over several rows. End must still reach the thread's last row there.
#[test]
fn detail_thread_scrolls_to_last_line_in_a_narrow_terminal() {
    let (dir, mut app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask::titled("Wrapped thread"))
        .unwrap();
    let thread_manager = ThreadManager::new(dir.path()).unwrap();
    let long_body = "wrapped body ".repeat(16);
    for index in 0..12 {
        thread_manager
            .post(
                &task.id,
                crate::core::models::MessageRole::Agent,
                crate::core::models::MessageKind::Context,
                &format!("{long_body} marker{index}"),
                None,
                Vec::new(),
                Some("agent".to_string()),
            )
            .unwrap();
    }
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    app.clamp_focus();
    app.handle_key(key(KeyCode::Enter)).unwrap();

    for width in [40, 60, 96] {
        app.detail.as_mut().unwrap().scroll = 0;
        let _ = render_at(&mut app, width, 14);
        app.handle_key(key(KeyCode::End)).unwrap();
        let bottom = render_at(&mut app, width, 14);
        assert!(
            bottom.contains("marker11"),
            "End must reach the thread's last line at width {width}:\n{bottom}"
        );
    }
}

#[test]
fn mouse_wheel_scrolls_detail_thread_under_cursor() {
    let (dir, mut app) = app_with_board();
    let task = app.ops.create_task(NewTask::titled("Long thread")).unwrap();
    let thread_manager = ThreadManager::new(dir.path()).unwrap();
    for index in 0..24 {
        thread_manager
            .post(
                &task.id,
                crate::core::models::MessageRole::Agent,
                crate::core::models::MessageKind::Context,
                &format!("Context line {index}"),
                None,
                Vec::new(),
                Some("agent".to_string()),
            )
            .unwrap();
    }
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    app.clamp_focus();
    app.handle_key(key(KeyCode::Enter)).unwrap();

    let _ = render_at(&mut app, 96, 20);
    let thread_area = app
        .hitboxes
        .iter()
        .find(|hitbox| hitbox.action == HitAction::DetailThread)
        .map(|hitbox| hitbox.area)
        .expect("thread hitbox");
    assert!(app.detail.as_ref().unwrap().max_scroll > 0);
    app.handle_key(key(KeyCode::Home)).unwrap();
    assert_eq!(app.detail.as_ref().unwrap().scroll, 0);

    let scroll_down = MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: thread_area.x + 1,
        row: thread_area.y + 1,
        modifiers: KeyModifiers::NONE,
    };
    app.handle_mouse(scroll_down).unwrap();
    assert_eq!(app.detail.as_ref().unwrap().scroll, 1);

    let scroll_up = MouseEvent {
        kind: MouseEventKind::ScrollUp,
        ..scroll_down
    };
    app.handle_mouse(scroll_up).unwrap();
    assert_eq!(app.detail.as_ref().unwrap().scroll, 0);
}

#[test]
fn hide_kanban_messages_filters_thread_but_keeps_sidecar() {
    let (dir, mut app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask::titled("Filter kanban lines"))
        .unwrap();
    let thread_manager = ThreadManager::new(dir.path()).unwrap();
    thread_manager
        .post(
            &task.id,
            crate::core::models::MessageRole::System,
            crate::core::models::MessageKind::System,
            "KANBAN-AUDIT-NOTE",
            None,
            Vec::new(),
            Some("kanban".to_string()),
        )
        .unwrap();
    thread_manager
        .post(
            &task.id,
            crate::core::models::MessageRole::Agent,
            crate::core::models::MessageKind::Context,
            "AGENT-REPLY-BODY",
            None,
            Vec::new(),
            Some("agent-reply".to_string()),
        )
        .unwrap();
    app.settings.hide_kanban_messages = true;
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    app.clamp_focus();
    app.handle_key(key(KeyCode::Enter)).unwrap();

    let rendered = render_snapshot(&mut app);
    assert!(
        rendered.contains("AGENT-REPLY-BODY"),
        "non-kanban messages must stay visible:\n{rendered}"
    );
    assert!(
        !rendered.contains("KANBAN-AUDIT-NOTE"),
        "kanban messages must be hidden:\n{rendered}"
    );
    assert!(
        !rendered.contains("Task created:"),
        "initial kanban system message must be hidden:\n{rendered}"
    );

    let stored = thread_manager.load(&task.id).unwrap();
    assert!(
        stored
            .messages
            .iter()
            .any(|message| message.body.contains("KANBAN-AUDIT-NOTE")),
        "filter must not delete sidecar messages"
    );
}

#[test]
fn settings_save_persists_hide_kanban_messages() {
    let (_dir, mut app) = settings_app();
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");
    {
        let modal = app.modal.as_mut().expect("settings");
        modal.focus_field(DialogField::HideKanbanMessages);
        assert!(!modal.hide_kanban_messages);
    }
    app.handle_key(key(KeyCode::Char(' ')))
        .expect("toggle hide");
    assert!(app.modal.as_ref().expect("settings").hide_kanban_messages);
    let save_field = app.modal.as_ref().unwrap().fields().len() - 2;
    app.modal.as_mut().unwrap().field_index = save_field;
    app.handle_key(key(KeyCode::Enter)).expect("save settings");

    assert!(app.settings.hide_kanban_messages);
    let config = app.ops.config.load().expect("saved config");
    assert_eq!(
        config
            .tui
            .get("hide_kanban_messages")
            .and_then(|value| value.as_bool()),
        Some(true)
    );
}

#[test]
fn opening_short_thread_does_not_scroll() {
    let (_dir, mut app) = app_with_board();
    app.ops
        .create_task(NewTask::titled("Short thread"))
        .unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    app.clamp_focus();
    app.handle_key(key(KeyCode::Enter)).unwrap();
    let rendered = render_at(&mut app, 96, 28);
    assert_eq!(app.detail.as_ref().unwrap().scroll, 0);
    assert_eq!(app.detail.as_ref().unwrap().max_scroll, 0);
    assert!(
        rendered.contains("Task created:"),
        "short thread stays at the top:\n{rendered}"
    );
}

#[test]
fn opening_long_thread_pins_last_message_without_blank_tail() {
    let (dir, mut app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask::titled("Long thread pin"))
        .unwrap();
    let thread_manager = ThreadManager::new(dir.path()).unwrap();
    thread_manager
        .post(
            &task.id,
            crate::core::models::MessageRole::Agent,
            crate::core::models::MessageKind::Context,
            "FIRST-MARKER",
            None,
            Vec::new(),
            Some("agent".to_string()),
        )
        .unwrap();
    for index in 0..24 {
        thread_manager
            .post(
                &task.id,
                crate::core::models::MessageRole::Agent,
                crate::core::models::MessageKind::Context,
                &format!("Context line {index}"),
                None,
                Vec::new(),
                Some("agent".to_string()),
            )
            .unwrap();
    }
    thread_manager
        .post(
            &task.id,
            crate::core::models::MessageRole::Agent,
            crate::core::models::MessageKind::Context,
            "LAST-MARKER",
            None,
            Vec::new(),
            Some("agent".to_string()),
        )
        .unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    app.clamp_focus();
    app.handle_key(key(KeyCode::Enter)).unwrap();

    let rendered = render_at(&mut app, 96, 20);
    let detail = app.detail.as_ref().unwrap();
    assert!(detail.max_scroll > 0);
    assert_eq!(detail.scroll, detail.max_scroll);
    assert!(
        rendered.contains("LAST-MARKER"),
        "last message must be in view:\n{rendered}"
    );
    assert!(
        !rendered.contains("FIRST-MARKER"),
        "first extra message must be scrolled away:\n{rendered}"
    );
}

#[test]
fn opening_with_filter_pins_last_visible_message() {
    let (dir, mut app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask::titled("Filtered pin"))
        .unwrap();
    let thread_manager = ThreadManager::new(dir.path()).unwrap();
    for index in 0..20 {
        thread_manager
            .post(
                &task.id,
                crate::core::models::MessageRole::Agent,
                crate::core::models::MessageKind::Context,
                &format!("VISIBLE-LINE-{index}"),
                None,
                Vec::new(),
                Some("agent".to_string()),
            )
            .unwrap();
        thread_manager
            .post(
                &task.id,
                crate::core::models::MessageRole::System,
                crate::core::models::MessageKind::System,
                &format!("HIDDEN-LINE-{index}"),
                None,
                Vec::new(),
                Some("kanban".to_string()),
            )
            .unwrap();
    }
    thread_manager
        .post(
            &task.id,
            crate::core::models::MessageRole::Agent,
            crate::core::models::MessageKind::Context,
            "VISIBLE-LAST",
            None,
            Vec::new(),
            Some("agent".to_string()),
        )
        .unwrap();
    thread_manager
        .post(
            &task.id,
            crate::core::models::MessageRole::System,
            crate::core::models::MessageKind::System,
            "HIDDEN-LAST",
            None,
            Vec::new(),
            Some("kanban".to_string()),
        )
        .unwrap();
    app.settings.hide_kanban_messages = true;
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    app.clamp_focus();
    app.handle_key(key(KeyCode::Enter)).unwrap();

    let rendered = render_at(&mut app, 96, 20);
    assert!(
        rendered.contains("VISIBLE-LAST"),
        "last visible message must be in view:\n{rendered}"
    );
    assert!(
        !rendered.contains("HIDDEN-LAST"),
        "filtered kanban tail must stay hidden:\n{rendered}"
    );
    let detail = app.detail.as_ref().unwrap();
    assert!(
        detail.thread_selected.is_none(),
        "opening a task must not pre-highlight a message"
    );
}

#[test]
fn opening_tall_last_message_puts_header_at_top() {
    let (dir, mut app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask::titled("Tall last message"))
        .unwrap();
    let thread_manager = ThreadManager::new(dir.path()).unwrap();
    thread_manager
        .post(
            &task.id,
            crate::core::models::MessageRole::Agent,
            crate::core::models::MessageKind::Context,
            "FIRST-MARKER",
            None,
            Vec::new(),
            Some("agent".to_string()),
        )
        .unwrap();
    for index in 0..8 {
        thread_manager
            .post(
                &task.id,
                crate::core::models::MessageRole::Agent,
                crate::core::models::MessageKind::Context,
                &format!("Context line {index}"),
                None,
                Vec::new(),
                Some("agent".to_string()),
            )
            .unwrap();
    }
    let last_body = (0..40)
        .map(|index| format!("LAST-BODY-{index}"))
        .collect::<Vec<_>>()
        .join("\n");
    thread_manager
        .post(
            &task.id,
            crate::core::models::MessageRole::Agent,
            crate::core::models::MessageKind::Context,
            &last_body,
            None,
            Vec::new(),
            Some("agent".to_string()),
        )
        .unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    app.clamp_focus();
    app.handle_key(key(KeyCode::Enter)).unwrap();

    let rendered = render_at(&mut app, 96, 20);
    let detail = app.detail.as_ref().unwrap();
    assert!(detail.max_scroll > 0);
    assert!(
        detail.scroll < detail.max_scroll,
        "tall last message should pin its header, not the thread tail"
    );
    assert!(
        rendered.contains("LAST-BODY-0"),
        "first line of last message must be in view:\n{rendered}"
    );
    assert!(
        !rendered.contains("FIRST-MARKER"),
        "earlier messages must be scrolled away:\n{rendered}"
    );
}

fn review_column(app: &App) -> usize {
    app.board
        .columns
        .iter()
        .position(|column| column.id == "review")
        .expect("review column")
}

fn in_progress_column(app: &App) -> usize {
    app.board
        .columns
        .iter()
        .position(|column| column.id == "in_progress")
        .expect("in_progress column")
}

fn open_focused_review_editor(text: &str) -> (tempfile::TempDir, App) {
    let (dir, mut app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask::titled("Edit review"))
        .expect("create task");
    app.ops
        .set_review_edits(&task.id, text)
        .expect("set review edits");
    app.ops
        .move_task(&task.id, "review", false)
        .expect("move to review");
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload board");
    app.focused_column = review_column(&app);
    app.focused_card = 0;
    app.handle_key(key(KeyCode::Enter)).expect("open detail");
    // A Review detail opens on the thread; Tab focuses the editor.
    assert_eq!(app.detail.as_ref().unwrap().focus, DetailFocus::Thread);
    app.handle_key(key(KeyCode::Tab)).expect("focus editor");
    assert_eq!(app.detail.as_ref().unwrap().focus, DetailFocus::Edits);
    (dir, app)
}

#[test]
fn closing_detail_saves_unsaved_review_edits() {
    let (_dir, mut app) = open_focused_review_editor("abcdef");
    app.handle_key(key(KeyCode::End)).unwrap();
    for c in " xyz".chars() {
        app.handle_key(key(KeyCode::Char(c))).unwrap();
    }
    // Esc leaves the text panel, Esc closes the detail.
    app.handle_key(key(KeyCode::Esc)).unwrap();
    app.handle_key(key(KeyCode::Esc)).unwrap();
    assert!(app.detail.is_none(), "detail closed");

    let task_id = app.ops.get_task("TASK-001").unwrap().unwrap().id;
    let persisted = app.ops.get_task(&task_id).unwrap().unwrap();
    assert_eq!(
        persisted.review_edits, "abcdef xyz",
        "closing the detail persists unsaved review edits"
    );

    // Reopen: the text is there as is.
    app.handle_key(key(KeyCode::Enter)).unwrap();
    assert_eq!(
        app.detail.as_ref().unwrap().review_edits.lines().join("\n"),
        "abcdef xyz"
    );
}

#[test]
fn closing_detail_saves_typed_answer_draft() {
    let (_dir, mut app) = populated_app();
    app.handle_key(key(KeyCode::Enter)).expect("open detail");
    // Focus order: Thread -> Answer (the card has an open question).
    app.handle_key(key(KeyCode::Tab)).unwrap();
    assert_eq!(app.detail.as_ref().unwrap().focus, DetailFocus::Answer);
    let task_id = app.detail.as_ref().unwrap().task_id.clone();
    for c in "use the safe path".chars() {
        app.handle_key(key(KeyCode::Char(c))).unwrap();
    }
    app.handle_key(key(KeyCode::Esc)).unwrap();
    app.handle_key(key(KeyCode::Esc)).unwrap();
    assert!(app.detail.is_none(), "detail closed");

    // The draft landed on the question message in the thread.
    let open = app.ops.list_open_messages(&task_id).unwrap();
    assert_eq!(
        open[0].draft, "use the safe path",
        "closing the detail persists the typed answer draft"
    );

    // Reopen: the typed text is back in the answer panel.
    app.handle_key(key(KeyCode::Enter)).expect("reopen detail");
    assert_eq!(
        app.detail.as_ref().unwrap().answer_input.lines().join("\n"),
        "use the safe path"
    );
}

#[test]
fn review_edits_soft_wraps_like_task_description() {
    let prose = "Soft wrapping keeps normal prose readable in a narrow terminal. ";
    let token = "unbroken".repeat(16);
    let edits = format!("{prose}{token}");
    let (_dir, mut app) = open_focused_review_editor(&edits);

    assert_eq!(
        app.detail
            .as_ref()
            .expect("detail")
            .review_edits
            .wrap_mode(),
        WrapMode::WordOrGlyph
    );

    app.detail
        .as_mut()
        .expect("detail")
        .review_edits
        .input(key(KeyCode::Home));
    let prose_view = render_at(&mut app, 72, 40);
    assert!(prose_view.contains("Soft wrapping"));
    app.detail
        .as_mut()
        .expect("detail")
        .review_edits
        .input(key(KeyCode::End));

    let _ = render_at(&mut app, 160, 48);
    let logical_cursor = app.detail.as_ref().expect("detail").review_edits.cursor();
    let wide_cursor = app
        .detail
        .as_ref()
        .expect("detail")
        .review_edits
        .screen_cursor();
    let narrow = render_at(&mut app, 72, 40);
    let detail = app.detail.as_ref().expect("detail");
    assert_eq!(detail.review_edits.lines(), std::slice::from_ref(&edits));
    assert_eq!(detail.review_edits.cursor(), logical_cursor);
    assert!(detail.review_edits.screen_cursor().row > wide_cursor.row);
    assert!(narrow.contains("unbroken"));
    assert!(!narrow.contains(&token), "long token must be glyph-wrapped");

    let narrow_cursor = detail.review_edits.screen_cursor();
    let detail = app.detail.as_mut().expect("detail");
    detail.review_edits.input(key(KeyCode::Up));
    assert_eq!(
        detail.review_edits.screen_cursor().row + 1,
        narrow_cursor.row,
        "Up must move by one visual wrapped row"
    );
    assert_eq!(detail.review_edits.lines(), std::slice::from_ref(&edits));
    detail.review_edits.input(key(KeyCode::Down));
    assert_eq!(detail.review_edits.cursor(), logical_cursor);
}

#[test]
fn review_edits_save_and_rerun_are_separate_actions() {
    let (dir, mut app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask::titled("Review this"))
        .expect("create task");
    app.ops
        .move_task(&task.id, "review", false)
        .expect("move to review");
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    app.focused_column = review_column(&app);
    app.focused_card = 0;
    app.handle_key(key(KeyCode::Enter)).expect("open detail");
    app.detail
        .as_mut()
        .expect("detail")
        .review_edits
        .insert_str("Please tighten validation");

    // Ctrl+S only persists the buffer; the task stays in Review.
    app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL))
        .expect("save");
    let saved = app.ops.get_task(&task.id).unwrap().unwrap();
    assert_eq!(saved.status.as_str(), "review");
    assert_eq!(saved.review_edits, "Please tighten validation");
    assert_eq!(app.screen, Screen::Detail);

    // Ctrl+R folds the edits into the thread and re-runs the agent.
    app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL))
        .expect("rerun");
    let rerun = app.ops.get_task(&task.id).unwrap().unwrap();
    assert_eq!(rerun.status.as_str(), "in_progress");
    assert!(rerun.review_edits.is_empty());
    let thread = ThreadManager::new(dir.path())
        .unwrap()
        .load(&task.id)
        .unwrap();
    assert!(
        thread
            .messages
            .iter()
            .any(|message| message.body == "Please tighten validation")
    );
    assert_eq!(app.screen, Screen::Board);
    assert_eq!(app.focused_column, in_progress_column(&app));
    assert_eq!(
        app.focused_task().map(|focused| focused.id.as_str()),
        Some(task.id.as_str())
    );
}

#[test]
fn review_edits_rerun_saves_visible_buffer_first() {
    let (dir, mut app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask::titled("Review this"))
        .expect("create task");
    app.ops
        .move_task(&task.id, "review", false)
        .expect("move to review");
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    app.focused_column = review_column(&app);
    app.focused_card = 0;
    app.handle_key(key(KeyCode::Enter)).expect("open detail");
    app.detail
        .as_mut()
        .expect("detail")
        .review_edits
        .insert_str("Return Escape for closing the task detail");

    app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL))
        .expect("rerun");

    let rerun = app.ops.get_task(&task.id).unwrap().unwrap();
    assert_eq!(rerun.status.as_str(), "in_progress");
    assert!(rerun.review_edits.is_empty());
    let edits = ThreadManager::new(dir.path())
        .unwrap()
        .messages_of_kind(&task.id, crate::core::models::MessageKind::ReviewEdit)
        .unwrap();
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].body, "Return Escape for closing the task detail");
    assert_eq!(app.screen, Screen::Board);
    assert_eq!(app.focused_column, in_progress_column(&app));
    assert_eq!(
        app.focused_task().map(|focused| focused.id.as_str()),
        Some(task.id.as_str())
    );
}

#[test]
fn review_rerun_from_board_focuses_in_progress() {
    let (_dir, mut app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask::titled("Rework me"))
        .expect("create task");
    app.ops
        .move_task(&task.id, "review", false)
        .expect("move to review");
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    app.focused_column = review_column(&app);
    app.focused_card = 0;

    app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL))
        .expect("rerun");
    assert!(
        app.take_full_redraw(),
        "rerun must request a full terminal redraw"
    );

    assert_eq!(app.screen, Screen::Board);
    assert_eq!(app.focused_column, in_progress_column(&app));
    assert_eq!(
        app.focused_task().map(|focused| focused.id.as_str()),
        Some(task.id.as_str())
    );
    assert_eq!(
        app.ops.get_task(&task.id).unwrap().unwrap().status.as_str(),
        "in_progress"
    );
}

/// A runner-accepted re-run out of Review refocuses the board on the task
/// exactly like the local route (TASK-543: on a sync-enabled board every
/// runner-less task counts as "remote").
#[test]
fn rerun_report_focuses_the_review_task_on_the_runner_route_too() {
    let (_dir, app) = app_with_board();
    let report = super::app::rerun_launch_report(
        &app.ops,
        "TASK-001",
        true,
        true,
        true,
        crate::core::models::RunMode::Immediate,
    );
    assert_eq!(report.focus.as_deref(), Some("TASK-001"));
    assert_eq!(
        report.status.as_deref(),
        Some("Re-run requested for TASK-001 on its runner")
    );
}

#[test]
fn rerun_report_keeps_focus_for_in_progress_reruns() {
    let (_dir, app) = app_with_board();
    for remote in [false, true] {
        let report = super::app::rerun_launch_report(
            &app.ops,
            "TASK-001",
            true,
            false,
            remote,
            crate::core::models::RunMode::Immediate,
        );
        assert!(report.focus.is_none());
    }
}

/// Nothing was started (busy runner refused, task gone): no refocus on
/// either route.
#[test]
fn rerun_report_without_a_started_run_never_moves_focus() {
    let (_dir, app) = app_with_board();
    for remote in [false, true] {
        let report = super::app::rerun_launch_report(
            &app.ops,
            "TASK-001",
            false,
            true,
            remote,
            crate::core::models::RunMode::Queued,
        );
        assert!(report.focus.is_none());
    }
}

#[test]
fn run_hotkey_falls_back_to_direct_start_when_auto_launch_is_off() {
    let (dir, mut app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask::titled("Run me"))
        .expect("create task");
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    app.clamp_focus();

    app.handle_key(key(KeyCode::Char('r'))).expect("run");
    assert!(
        app.take_full_redraw(),
        "run must request a full terminal redraw"
    );

    assert!(app.modal.is_none(), "run must not open any dialog");
    assert!(app.status.starts_with("Started"), "status: {}", app.status);
    let started = app.ops.get_task(&task.id).unwrap().unwrap();
    assert_eq!(started.status.as_str(), "in_progress");
    let session_id = started.session.expect("session assigned");
    assert!(SessionManager::new(dir.path()).is_session_active(&session_id));

    // On In Progress the same key becomes Revoke and replaces the session.
    app.focused_column = app
        .board
        .columns
        .iter()
        .position(|column| column.id == "in_progress")
        .expect("in_progress column");
    app.focused_card = 0;
    SessionManager::new(dir.path())
        .mark_wait_exited(&session_id)
        .expect("agent process exited");
    app.handle_key(key(KeyCode::Char('r'))).expect("revoke");
    assert!(
        app.take_full_redraw(),
        "revoke must request a full terminal redraw"
    );
    assert!(app.status.contains("Revoked and woke"), "{}", app.status);
    let revoked = app.ops.get_task(&task.id).unwrap().unwrap();
    assert_ne!(revoked.session.as_deref(), Some(session_id.as_str()));
    assert!(!SessionManager::new(dir.path()).is_session_active(&session_id));
}

/// Launch calls recorded by [`QueueLaunchSpy`]: (task_id, session_id).
#[derive(Default, Clone)]
struct QueueLaunchSpy(std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>>);

impl QueueLaunchSpy {
    fn calls(&self) -> Vec<(String, String)> {
        self.0.lock().unwrap().clone()
    }
}

impl crate::core::operations::AgentLauncher for QueueLaunchSpy {
    fn launch(
        &self,
        _roots: crate::core::project::Roots<'_>,
        task: &crate::core::models::Task,
        session_id: &str,
        _revert: bool,
    ) -> crate::core::error::Result<bool> {
        self.0
            .lock()
            .unwrap()
            .push((task.id.clone(), session_id.to_string()));
        Ok(true)
    }
}

/// Board with the queue on, auto-launch on, a total cap of one agent, and a
/// spy launcher standing in for the real backend spawn.
fn queue_run_app() -> (tempfile::TempDir, App, QueueLaunchSpy) {
    let dir = tempfile::tempdir().expect("tempdir");
    Storage::new(dir.path()).init_board().expect("init board");
    std::fs::write(
        dir.path().join(".kanban/config.yaml"),
        "notifications:\n  enabled: false\nauto_launch:\n  enabled: true\norchestration:\n  queue_enabled: true\n  max_running_total: 1\n  max_running_per_backend: {}\n  max_running_per_role: {}\nagents:\n  opencode:\n    command: /nonexistent/opencode-disabled-for-tests\n",
    )
    .expect("quiet config");
    let spy = QueueLaunchSpy::default();
    let mut app = App::new(dir.path()).expect("create app");
    app.ops = Operations::with_launcher(dir.path(), Box::new(spy.clone()));
    (dir, app, spy)
}

/// An In Progress task with a live session that consumes the board's single
/// agent slot.
fn occupy_the_only_slot(dir: &std::path::Path, app: &mut App) {
    let occupier = app
        .ops
        .create_task(NewTask::titled("Occupier"))
        .expect("occupier");
    let mut current = app.ops.get_task(&occupier.id).unwrap().unwrap();
    current.status = TaskStatus::InProgress;
    current.session = Some("ses-occupy".to_string());
    app.ops.storage.save_task(&current).unwrap();
    SessionManager::new(dir)
        .link_named_session(&occupier.id, "ses-occupy", "Occupier")
        .unwrap();
}

#[test]
fn run_hotkey_queues_and_pumps_the_queue() {
    let (dir, mut app, spy) = queue_run_app();
    let task = app
        .ops
        .create_task(NewTask::titled("Run me"))
        .expect("create task");
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    app.clamp_focus();

    app.handle_key(key(KeyCode::Char('r'))).expect("run");
    assert!(
        app.take_full_redraw(),
        "run must request a full terminal redraw"
    );
    assert!(app.modal.is_none(), "run must not open any dialog");
    assert!(app.status.starts_with("Started"), "status: {}", app.status);

    // The immediate pump started the queued task on the spot, and the queue
    // note is on the thread for the audit trail.
    let started = app.ops.get_task(&task.id).unwrap().unwrap();
    assert_eq!(started.status, TaskStatus::InProgress);
    assert_ne!(started.run_phase, Some(RunPhase::Queued));
    let session_id = started.session.expect("session assigned");
    assert!(SessionManager::new(dir.path()).is_session_active(&session_id));
    let calls = spy.calls();
    assert_eq!(calls.len(), 1, "the pump must launch the queued task");
    assert_eq!(calls[0].0, task.id);
    let thread = ThreadManager::new(dir.path())
        .unwrap()
        .load(&task.id)
        .unwrap();
    assert!(thread.messages.iter().any(|m| m.body.contains("queued")));

    // On In Progress the same key becomes Revoke and replaces the session.
    app.focused_column = app
        .board
        .columns
        .iter()
        .position(|column| column.id == "in_progress")
        .expect("in_progress column");
    app.focused_card = 0;
    SessionManager::new(dir.path())
        .mark_wait_exited(&session_id)
        .expect("agent process exited");
    app.handle_key(key(KeyCode::Char('r'))).expect("revoke");
    assert!(app.status.contains("Revoked and woke"), "{}", app.status);
    let revoked = app.ops.get_task(&task.id).unwrap().unwrap();
    assert_ne!(revoked.session.as_deref(), Some(session_id.as_str()));
}

/// A launcher that may leave the UI thread and blocks every launch until the
/// test opens the gate — a stand-in for a slow worktree snapshot + spawn.
#[derive(Clone, Default)]
struct GatedLauncher {
    gate: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    spy: QueueLaunchSpy,
}

impl GatedLauncher {
    fn open(&self) {
        let (open, cvar) = &*self.gate;
        *open.lock().unwrap() = true;
        cvar.notify_all();
    }
}

/// Opens the gate on drop, so a failed assertion never leaves `App::drop`
/// joining a worker that waits forever.
struct OpenOnDrop(GatedLauncher);

impl Drop for OpenOnDrop {
    fn drop(&mut self) {
        self.0.open();
    }
}

impl crate::core::operations::AgentLauncher for GatedLauncher {
    fn launch(
        &self,
        roots: crate::core::project::Roots<'_>,
        task: &crate::core::models::Task,
        session_id: &str,
        revert: bool,
    ) -> crate::core::error::Result<bool> {
        let (open, cvar) = &*self.gate;
        let _open = cvar
            .wait_while(open.lock().unwrap(), |open| !*open)
            .unwrap();
        self.spy.launch(roots, task, session_id, revert)
    }

    fn detach(&self) -> Option<Box<dyn crate::core::operations::AgentLauncher + Send>> {
        Some(Box::new(self.clone()))
    }
}

#[test]
fn run_hotkey_launches_on_a_worker_without_blocking_the_ui() {
    let (_dir, mut app, _) = queue_run_app();
    let launcher = GatedLauncher::default();
    app.ops = Operations::with_launcher(app.ops.data_root(), Box::new(launcher.clone()));
    let _release = OpenOnDrop(launcher.clone());
    let (wake_tx, wake_rx) = std::sync::mpsc::channel();
    app.enable_background_launches(wake_tx);
    let task = app
        .ops
        .create_task(NewTask::titled("Slow start"))
        .expect("create task");
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    app.clamp_focus();

    // The key returns while the launch is still parked on the gate.
    app.handle_key(key(KeyCode::Char('r'))).expect("run");
    assert!(app.status.contains("dispatching"), "status: {}", app.status);
    assert!(launcher.spy.calls().is_empty(), "launch is still gated");
    // Queueing runs on the worker too (it waits for the board lock); the
    // pump then parks on the gate with the task still queued.
    let deadline = Instant::now() + Duration::from_secs(10);
    while app.ops.get_task(&task.id).unwrap().unwrap().run_phase != Some(RunPhase::Queued) {
        assert!(Instant::now() < deadline, "the worker queues the task");
        std::thread::sleep(Duration::from_millis(5));
    }

    // A second press of the same task is refused, not double-started.
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    app.focused_column = app
        .board
        .columns
        .iter()
        .position(|column| column.id == "in_progress")
        .expect("in_progress column");
    app.focused_card = 0;
    app.handle_key(key(KeyCode::Char('r'))).expect("run again");
    assert!(
        app.status.contains("still starting"),
        "status: {}",
        app.status
    );

    launcher.open();
    wake_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("worker wakes the event loop");
    app.poll_launches();
    assert!(app.status.starts_with("Started"), "status: {}", app.status);
    assert_eq!(launcher.spy.calls().len(), 1);
    let started = app.ops.get_task(&task.id).unwrap().unwrap();
    assert!(started.session.is_some());
    assert_ne!(started.run_phase, Some(RunPhase::Queued));
}

/// Poll launch reports until the status no longer shows `pending`; the tick
/// worker shares the wake channel, so one wake is not necessarily the launch.
fn drain_launch_reports(
    app: &mut App,
    wake_rx: &std::sync::mpsc::Receiver<super::event::AppEvent>,
    pending: &str,
) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while app.status.contains(pending) {
        assert!(Instant::now() < deadline, "launch report never landed");
        let _ = wake_rx.recv_timeout(Duration::from_millis(50));
        app.poll_launches();
    }
}

/// TASK-556: Run on the detail screen hides it at once, before the slow
/// launch finishes, so the queued → running progress plays out on the board.
#[test]
fn detail_run_closes_the_detail_before_the_launch_finishes() {
    let (_dir, mut app, _) = queue_run_app();
    let launcher = GatedLauncher::default();
    app.ops = Operations::with_launcher(app.ops.data_root(), Box::new(launcher.clone()));
    let _release = OpenOnDrop(launcher.clone());
    let (wake_tx, wake_rx) = std::sync::mpsc::channel();
    app.enable_background_launches(wake_tx);
    let task = app
        .ops
        .create_task(NewTask::titled("Slow detail start"))
        .expect("create task");
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    app.clamp_focus();
    app.handle_key(key(KeyCode::Enter)).expect("open detail");
    assert_eq!(app.screen, Screen::Detail);

    app.handle_key(key(KeyCode::Char('r'))).expect("run");
    assert_eq!(app.screen, Screen::Board, "detail must close on the press");
    assert!(app.detail.is_none());
    assert!(launcher.spy.calls().is_empty(), "launch is still gated");

    launcher.open();
    drain_launch_reports(&mut app, &wake_rx, "dispatching");
    assert_eq!(app.screen, Screen::Board);
    assert_eq!(app.focused_column, in_progress_column(&app));
    assert_eq!(
        app.focused_task().map(|focused| focused.id.as_str()),
        Some(task.id.as_str())
    );
}

/// TASK-556: Ctrl+R on the Review detail hides it at once, before the slow
/// re-run lands, and the board follows the task to In Progress.
#[test]
fn review_detail_rerun_closes_the_detail_before_the_launch_finishes() {
    let (_dir, mut app, _) = queue_run_app();
    let launcher = GatedLauncher::default();
    app.ops = Operations::with_launcher(app.ops.data_root(), Box::new(launcher.clone()));
    let _release = OpenOnDrop(launcher.clone());
    let (wake_tx, wake_rx) = std::sync::mpsc::channel();
    app.enable_background_launches(wake_tx);
    let task = app
        .ops
        .create_task(NewTask::titled("Slow rework"))
        .expect("create task");
    app.ops
        .move_task(&task.id, "review", false)
        .expect("move to review");
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    app.focused_column = review_column(&app);
    app.focused_card = 0;
    app.handle_key(key(KeyCode::Enter)).expect("open detail");
    app.detail
        .as_mut()
        .expect("detail")
        .review_edits
        .insert_str("Rework this");

    app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL))
        .expect("rerun");
    assert_eq!(app.screen, Screen::Board, "detail must close on the press");
    assert!(app.detail.is_none());
    // The worker can fold the saved edits into the thread before it reaches
    // GatedLauncher. Both durable states prove the visible text was saved.
    let saved = app.ops.get_task(&task.id).unwrap().unwrap();
    assert!(
        saved.review_edits == "Rework this"
            || crate::core::thread::ThreadManager::new(app.ops.data_root())
                .unwrap()
                .messages_of_kind(&task.id, crate::core::models::MessageKind::ReviewEdit)
                .unwrap()
                .iter()
                .any(|message| message.body == "Rework this"),
        "visible edits are saved before the detail closes"
    );

    launcher.open();
    drain_launch_reports(&mut app, &wake_rx, "Re-running");
    assert_eq!(app.screen, Screen::Board);
    assert_eq!(app.focused_column, in_progress_column(&app));
    assert_eq!(
        app.focused_task().map(|focused| focused.id.as_str()),
        Some(task.id.as_str())
    );
}

#[test]
fn project_switch_hands_off_in_flight_launches_instead_of_waiting() {
    let (_dir, mut app, _) = queue_run_app();
    let launcher = GatedLauncher::default();
    app.ops = Operations::with_launcher(app.ops.data_root(), Box::new(launcher.clone()));
    let _release = OpenOnDrop(launcher.clone());
    let (wake_tx, wake_rx) = std::sync::mpsc::channel();
    app.enable_background_launches(wake_tx.clone());
    app.ops
        .create_task(NewTask::titled("Slow start"))
        .expect("create task");
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    app.clamp_focus();
    app.handle_key(key(KeyCode::Char('r'))).expect("run");
    assert!(launcher.spy.calls().is_empty(), "launch is still gated");

    // Switching screens drops the old app while its launch is parked on the
    // gate; joining it there would block this test until the watchdog fires.
    let next_dir = tempfile::tempdir().expect("tempdir");
    Storage::new(next_dir.path())
        .init_board()
        .expect("init board");
    let mut next = App::new(next_dir.path()).expect("next app");
    next.enable_background_launches(wake_tx);
    let watchdog = launcher.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(10));
        watchdog.open();
    });
    let started = Instant::now();
    app.hand_off_background(&mut next);
    drop(app);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "switch waited {:?} for a background launch",
        started.elapsed()
    );

    // The next screen reaps the inherited worker once it finishes.
    launcher.open();
    wake_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("worker wakes the event loop");
    next.poll_launches();
    assert_eq!(launcher.spy.calls().len(), 1);
}

#[test]
fn run_hotkey_leaves_task_queued_when_caps_are_full() {
    let (dir, mut app, spy) = queue_run_app();
    occupy_the_only_slot(dir.path(), &mut app);
    let mine = app
        .ops
        .create_task(NewTask::titled("Queue me"))
        .expect("create task");
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    app.clamp_focus();
    assert_eq!(
        app.focused_task().map(|focused| focused.id.clone()),
        Some(mine.id.clone()),
        "the only To Do card is the pressed one"
    );

    app.handle_key(key(KeyCode::Char('r'))).expect("run");

    let stored = app.ops.get_task(&mine.id).unwrap().unwrap();
    assert_eq!(stored.status, TaskStatus::InProgress);
    assert_eq!(stored.run_phase, Some(RunPhase::Queued));
    assert_eq!(stored.session, None, "a queued task owns no session");
    assert!(spy.calls().is_empty(), "a full board must not launch");
    assert_eq!(app.status, "Queued TASK-002 — starts when a slot frees");
}

#[test]
fn run_now_hotkey_bypasses_the_queue() {
    let (dir, mut app, spy) = queue_run_app();
    occupy_the_only_slot(dir.path(), &mut app);
    let mine = app
        .ops
        .create_task(NewTask::titled("Run me now"))
        .expect("create task");
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    app.clamp_focus();

    app.handle_key(key(KeyCode::Char('F'))).expect("run now");

    let stored = app.ops.get_task(&mine.id).unwrap().unwrap();
    assert_eq!(stored.status, TaskStatus::InProgress);
    assert_ne!(
        stored.run_phase,
        Some(RunPhase::Queued),
        "F must not park the task in the queue"
    );
    let session_id = stored.session.expect("session assigned");
    assert!(SessionManager::new(dir.path()).is_session_active(&session_id));
    let calls = spy.calls();
    assert_eq!(calls.len(), 1, "F launches despite the full board");
    assert_eq!(calls[0].0, mine.id);
    assert!(app.status.starts_with("Started"), "status: {}", app.status);
}

#[test]
fn run_hotkey_starts_directly_when_the_queue_is_disabled() {
    let (dir, mut app, spy) = queue_run_app();
    std::fs::write(
        dir.path().join(".kanban/config.yaml"),
        "notifications:\n  enabled: false\nauto_launch:\n  enabled: true\norchestration:\n  queue_enabled: false\nagents:\n  opencode:\n    command: /nonexistent/opencode-disabled-for-tests\n",
    )
    .expect("quiet config");
    let task = app
        .ops
        .create_task(NewTask::titled("Run regardless"))
        .expect("create task");
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    app.clamp_focus();

    app.handle_key(key(KeyCode::Char('r'))).expect("run");

    assert!(app.status.starts_with("Started"), "status: {}", app.status);
    assert!(
        app.status.contains("queue is off"),
        "the status must say why the run went direct: {}",
        app.status
    );
    let stored = app.ops.get_task(&task.id).unwrap().unwrap();
    assert_ne!(stored.run_phase, Some(RunPhase::Queued));
    let session_id = stored.session.expect("session assigned");
    assert!(SessionManager::new(dir.path()).is_session_active(&session_id));
    assert_eq!(spy.calls().len(), 1);
}

#[test]
fn review_rerun_lands_queued_when_the_queue_is_on() {
    let (dir, mut app, spy) = queue_run_app();
    let task = app
        .ops
        .create_task(NewTask::titled("Review queue"))
        .expect("create task");
    app.ops
        .move_task(&task.id, "review", false)
        .expect("move to review");
    app.ops.set_review_edits(&task.id, "Queued rework").unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    app.focused_column = review_column(&app);
    app.focused_card = 0;

    app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL))
        .expect("rerun");

    // Free caps: the pump picked the queued re-run up immediately, the edits
    // are folded, and the board focus followed the task to In Progress.
    let stored = app.ops.get_task(&task.id).unwrap().unwrap();
    assert_eq!(stored.status, TaskStatus::InProgress);
    assert_ne!(stored.run_phase, Some(RunPhase::Queued));
    assert!(stored.review_edits.is_empty());
    assert_eq!(spy.calls().len(), 1);
    assert_eq!(app.screen, Screen::Board);
    assert_eq!(app.focused_column, in_progress_column(&app));
    assert_eq!(
        app.focused_task().map(|focused| focused.id.as_str()),
        Some(task.id.as_str())
    );
    let thread = ThreadManager::new(dir.path())
        .unwrap()
        .load(&task.id)
        .unwrap();
    assert!(
        thread.messages.iter().any(|m| m.body == "Queued rework"),
        "the folded edits must be on the thread"
    );
}

#[test]
fn review_rerun_parks_queued_when_caps_are_full() {
    let (dir, mut app, spy) = queue_run_app();
    occupy_the_only_slot(dir.path(), &mut app);
    let task = app
        .ops
        .create_task(NewTask::titled("Review parked"))
        .expect("create task");
    app.ops
        .move_task(&task.id, "review", false)
        .expect("move to review");
    app.ops.set_review_edits(&task.id, "Fold me later").unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    app.focused_column = review_column(&app);
    app.focused_card = 0;

    app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL))
        .expect("rerun");

    let stored = app.ops.get_task(&task.id).unwrap().unwrap();
    assert_eq!(stored.status, TaskStatus::InProgress);
    assert_eq!(stored.run_phase, Some(RunPhase::Queued));
    assert!(stored.session.is_none());
    assert!(stored.review_edits.is_empty());
    assert!(spy.calls().is_empty(), "a full board must not launch");
    assert_eq!(app.status, "Queued TASK-002 for re-run");
    assert_eq!(app.focused_column, in_progress_column(&app));
    let thread = ThreadManager::new(dir.path())
        .unwrap()
        .load(&task.id)
        .unwrap();
    assert!(
        thread
            .messages
            .iter()
            .any(|m| m.kind == crate::core::models::MessageKind::ReviewEdit),
        "the edits fold even when the run parks in the queue"
    );
}

#[test]
fn in_progress_detail_shows_revoke_instead_of_run() {
    let (_dir, mut app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask::titled("Revoke me"))
        .expect("create task");
    app.ops
        .take_task(&task.id, "ses-revoke-detail", true)
        .unwrap()
        .unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    app.focused_column = app
        .board
        .columns
        .iter()
        .position(|column| column.id == "in_progress")
        .unwrap();
    app.focused_card = 0;
    app.handle_key(key(KeyCode::Enter)).expect("detail");

    let rendered = render_at(&mut app, 100, 24);

    assert!(rendered.contains("Revoke r"), "{rendered}");
    assert!(rendered.contains("Stop k"), "{rendered}");
    assert!(rendered.contains("r revoke"), "{rendered}");
    assert!(rendered.contains("k stop"), "{rendered}");
    assert!(
        app.hitboxes
            .iter()
            .any(|hitbox| hitbox.action == HitAction::Action(UiAction::Revoke))
    );
    assert!(
        app.hitboxes
            .iter()
            .any(|hitbox| hitbox.action == HitAction::Action(UiAction::Stop))
    );
    assert!(
        app.hitboxes
            .iter()
            .all(|hitbox| hitbox.action != HitAction::Action(UiAction::Run))
    );
}

#[test]
fn board_stop_hotkey_closes_session_without_relaunch() {
    let (dir, mut app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask::titled("Stop from board"))
        .expect("create task");
    app.ops
        .take_task(&task.id, "ses-board-stop", true)
        .unwrap()
        .unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    app.focused_column = app
        .board
        .columns
        .iter()
        .position(|column| column.id == "in_progress")
        .expect("in_progress column");
    app.focused_card = 0;

    app.handle_key(key(KeyCode::Char('k'))).expect("stop");
    assert!(matches!(
        app.modal.as_ref().expect("stop confirm").modal,
        Modal::KillSessionConfirm { .. }
    ));
    app.handle_key(key(KeyCode::Char('y')))
        .expect("confirm stop");
    assert!(
        app.status.starts_with("Stopped ses-board-stop"),
        "{}",
        app.status
    );

    let stopped = app.ops.get_task(&task.id).unwrap().unwrap();
    assert_eq!(stopped.status.as_str(), "in_progress");
    assert_eq!(stopped.session.as_deref(), Some("ses-board-stop"));
    assert!(!SessionManager::new(dir.path()).is_session_active("ses-board-stop"));
    assert_eq!(app.primary_run_action_for(&stopped), UiAction::Run);

    app.handle_key(key(KeyCode::Char('k'))).expect("idle stop");
    assert!(app.modal.is_none());
    assert_eq!(app.status, "No running session to stop");
}

#[test]
fn enter_launches_todo_task_from_detail() {
    let (dir, mut app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask::titled("Run from detail"))
        .expect("create task");
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    app.clamp_focus();

    app.handle_key(key(KeyCode::Enter)).expect("open detail");
    assert_eq!(app.screen, Screen::Detail);
    assert_eq!(app.detail.as_ref().unwrap().task_id, task.id);

    app.handle_key(key(KeyCode::Enter))
        .expect("run from detail");

    assert!(app.modal.is_none(), "enter must not open any dialog");
    assert_eq!(app.screen, Screen::Board);
    assert!(app.status.starts_with("Started"), "status: {}", app.status);
    let started = app.ops.get_task(&task.id).unwrap().unwrap();
    assert_eq!(started.status.as_str(), "in_progress");
    let session_id = started.session.expect("session assigned");
    assert!(SessionManager::new(dir.path()).is_session_active(&session_id));
}

#[test]
fn enter_is_inactive_on_non_todo_detail_task() {
    let (_dir, mut app) = populated_app();
    app.focused_column = review_column(&app);
    app.focused_card = 0;
    app.handle_key(key(KeyCode::Enter)).expect("open detail");
    let task_id = app.detail.as_ref().unwrap().task_id.clone();

    app.handle_key(key(KeyCode::Enter))
        .expect("ignore enter in detail");

    assert!(app.modal.is_none(), "enter must not open any dialog");
    assert_eq!(app.screen, Screen::Detail);
    assert_eq!(app.detail.as_ref().unwrap().task_id, task_id);
    let unchanged = app.ops.get_task(&task_id).unwrap().unwrap();
    assert_eq!(unchanged.status.as_str(), "review");
    assert!(unchanged.session.is_none());
}

#[test]
fn detail_hotkeys_operate_on_open_task() {
    let (_dir, mut app) = populated_app();
    app.focused_column = review_column(&app);
    app.focused_card = 0;
    app.handle_key(key(KeyCode::Enter)).expect("open detail");
    assert_eq!(app.detail.as_ref().unwrap().focus, DetailFocus::Thread);
    let task_id = app.detail.as_ref().unwrap().task_id.clone();

    // Review hotkeys live on Alt; Alt+e opens the form for the detail task.
    app.handle_key(alt_key(KeyCode::Char('e'))).expect("edit");
    assert_eq!(
        app.modal.as_ref().expect("edit modal").modal,
        Modal::EditTask {
            task_id: task_id.clone()
        }
    );
    app.handle_key(key(KeyCode::Esc)).expect("discard prompt");
    app.handle_key(key(KeyCode::Char('y'))).expect("discard");

    // Alt+y approves from the open detail, thread focus included.
    app.handle_key(alt_key(KeyCode::Char('y')))
        .expect("approve");
    assert_eq!(app.screen, Screen::Detail);
    let approved = app.ops.get_task(&task_id).unwrap().unwrap();
    assert_eq!(approved.status.as_str(), "done");

    // Approving again reports the task is no longer in Review.
    app.handle_key(alt_key(KeyCode::Char('y')))
        .expect("approve again");
    assert!(app.status.contains("not in Review"), "{}", app.status);
}

/// A stray letter on a Review detail can never fire an action: from the
/// thread it jumps into the editor and is typed there, Cyrillic included.
#[test]
fn review_detail_plain_letters_type_instead_of_firing_hotkeys() {
    let (_dir, mut app) = populated_app();
    app.focused_column = review_column(&app);
    app.focused_card = 0;
    app.handle_key(key(KeyCode::Enter)).expect("open detail");
    let task_id = app.detail.as_ref().unwrap().task_id.clone();
    let before = app.detail.as_ref().unwrap().review_edits.lines().join("\n");

    assert_eq!(app.detail.as_ref().unwrap().focus, DetailFocus::Thread);
    for ch in ['y', 'н', 'Q', 'q'] {
        app.handle_key(key(KeyCode::Char(ch))).expect("type");
    }
    let detail = app.detail.as_ref().expect("detail stays open");
    assert_eq!(app.screen, Screen::Detail);
    assert_eq!(detail.focus, DetailFocus::Edits);
    assert!(app.modal.is_none());
    assert_eq!(
        detail.review_edits.lines().join("\n"),
        format!("yнQq{before}")
    );
    let task = app.ops.get_task(&task_id).unwrap().unwrap();
    assert_eq!(task.status.as_str(), "review");

    // `[`/`]` still pick thread messages, and Alt+q closes the detail.
    app.handle_key(key(KeyCode::Esc)).expect("leave editor");
    app.handle_key(key(KeyCode::Char('[')))
        .expect("select message");
    assert_eq!(app.detail.as_ref().unwrap().focus, DetailFocus::Thread);
    app.handle_key(alt_key(KeyCode::Char('q'))).expect("close");
    assert_eq!(app.screen, Screen::Board);
}

#[test]
fn detail_answer_panel_submits_variant_answer() {
    let (_dir, mut app) = populated_app();
    app.handle_key(key(KeyCode::Enter)).expect("open detail");
    let task_id = app.detail.as_ref().unwrap().task_id.clone();

    app.handle_key(key(KeyCode::Tab)).expect("focus answer");
    assert_eq!(app.detail.as_ref().unwrap().focus, DetailFocus::Answer);
    app.handle_key(key(KeyCode::Down))
        .expect("select variant 1");
    app.handle_key(key(KeyCode::Enter)).expect("submit");

    let answered = app.ops.get_task(&task_id).unwrap().unwrap();
    assert!(!answered.has_questions);
    let question = app
        .detail
        .as_ref()
        .unwrap()
        .messages
        .iter()
        .find(|message| message.body == "Choose a route?")
        .expect("question message")
        .clone();
    assert_eq!(question.answer.as_deref(), Some("Fast path"));
    assert_eq!(app.detail.as_ref().unwrap().focus, DetailFocus::Thread);
}

#[test]
fn clicking_question_preview_opens_answer_panel() {
    let (_dir, mut app) = populated_app();
    let _ = render_snapshot(&mut app);
    let preview = app
        .hitboxes
        .iter()
        .find(|hitbox| matches!(hitbox.action, HitAction::OpenAnswer { .. }))
        .copied()
        .expect("question preview hitbox");
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: preview.area.x,
        row: preview.area.y,
        modifiers: KeyModifiers::NONE,
    };
    app.handle_mouse(click).expect("click preview");
    assert_eq!(app.screen, Screen::Detail);
    assert_eq!(app.detail.as_ref().unwrap().focus, DetailFocus::Answer);
}

#[test]
fn stale_debounce_is_ignored_and_thread_change_refreshes_detail() {
    let (dir, mut app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask::titled("Refresh me"))
        .expect("create task");
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    app.handle_key(key(KeyCode::Enter)).expect("open detail");
    let initial_messages = app.detail.as_ref().unwrap().messages.len();

    let stale = app.note_fs_changed();
    ThreadManager::new(dir.path())
        .unwrap()
        .post(
            &task.id,
            crate::core::models::MessageRole::Agent,
            crate::core::models::MessageKind::Context,
            "fresh context",
            None,
            vec![],
            None,
        )
        .unwrap();
    let current = app.note_fs_changed();
    app.reload_debounced_change(stale).expect("ignore stale");
    assert_eq!(
        app.detail.as_ref().unwrap().messages.len(),
        initial_messages
    );
    app.reload_debounced_change(current)
        .expect("refresh current");
    assert_eq!(
        app.detail.as_ref().unwrap().messages.len(),
        initial_messages + 1
    );
}

#[test]
fn fs_reload_preserves_unsaved_review_edits() {
    let (dir, mut app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask::titled("Do not clear review"))
        .expect("create task");
    app.ops
        .move_task(&task.id, "review", false)
        .expect("move to review");
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    app.focused_column = review_column(&app);
    app.focused_card = 0;
    app.handle_key(key(KeyCode::Enter)).expect("open detail");
    app.handle_key(key(KeyCode::Tab)).expect("focus editor");
    app.detail
        .as_mut()
        .expect("detail")
        .review_edits
        .insert_str("Please keep this while the board refreshes");

    ThreadManager::new(dir.path())
        .unwrap()
        .post(
            &task.id,
            crate::core::models::MessageRole::Agent,
            crate::core::models::MessageKind::Context,
            "background context update",
            None,
            vec![],
            None,
        )
        .unwrap();
    app.reload_if_changed().expect("refresh detail");

    let detail = app.detail.as_ref().expect("detail after reload");
    assert_eq!(detail.focus, DetailFocus::Edits);
    assert_eq!(
        detail.review_edits.lines().join("\n"),
        "Please keep this while the board refreshes"
    );
    assert_eq!(detail.messages.len(), 3);
    assert!(
        app.ops
            .get_task(&task.id)
            .unwrap()
            .unwrap()
            .review_edits
            .is_empty()
    );
}

#[test]
fn fs_reload_preserves_inline_answer_draft() {
    let (dir, mut app) = populated_app();
    app.handle_key(key(KeyCode::Enter)).expect("open detail");
    app.handle_key(key(KeyCode::Tab)).expect("focus answer");
    let detail = app.detail.as_mut().expect("detail");
    detail
        .answer_input
        .insert_str("Keep this answer while the board refreshes");
    detail.variant_selected = 1;

    let task_id = detail.task_id.clone();
    ThreadManager::new(dir.path())
        .unwrap()
        .post(
            &task_id,
            crate::core::models::MessageRole::Agent,
            crate::core::models::MessageKind::Context,
            "background context update",
            None,
            vec![],
            None,
        )
        .unwrap();
    app.reload_if_changed().expect("refresh detail");

    let detail = app.detail.as_ref().expect("detail after reload");
    assert_eq!(detail.focus, DetailFocus::Answer);
    assert_eq!(
        detail.answer_input.lines().join("\n"),
        "Keep this answer while the board refreshes"
    );
    assert_eq!(detail.variant_selected, 1);
    assert!(
        detail
            .messages
            .iter()
            .any(|message| message.body == "background context update")
    );
}

#[test]
fn sessions_render_and_controls_use_cached_sessions() {
    let (dir, mut app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask::titled("Running"))
        .expect("create task");
    SessionManager::new(dir.path())
        .link_named_session(&task.id, "ses-tmux-live", "Persisted Running")
        .expect("link session");
    std::fs::remove_file(
        dir.path()
            .join(".kanban/tasks/todo")
            .join(format!("{}.md", task.id)),
    )
    .expect("remove task file");
    let log_file = dir.path().join(".kanban/logs/ses-tmux-live.log");
    std::fs::write(&log_file, "tokens: 17").expect("write initial token log");

    app.handle_key(key(KeyCode::Char('l')))
        .expect("open sessions");
    assert_eq!(app.active_sessions.len(), 1);
    SessionManager::new(dir.path()).unlink_session("ses-tmux-live");
    std::fs::write(&log_file, "tokens: 99").expect("overwrite token log");
    let rendered = render_snapshot(&mut app);
    assert!(rendered.contains("ses-tmux-live"));
    assert!(rendered.contains("Persisted Running"));
    assert!(rendered.contains("tokens: 17"));
    assert!(!rendered.contains("tokens: 99"));
    assert!(render_snapshot(&mut app).contains("ses-tmux-live"));
    app.handle_key(key(KeyCode::Down))
        .expect("navigate cached sessions");
    app.handle_key(key(KeyCode::Enter))
        .expect("open session log");
    assert_eq!(app.screen, Screen::LogView);
}

#[test]
fn sessions_cache_refreshes_after_fingerprint_change() {
    let (dir, mut app) = app_with_board();
    let first = app
        .ops
        .create_task(NewTask::titled("First running"))
        .expect("create first task");
    SessionManager::new(dir.path())
        .link_session(&first.id, "ses-first")
        .expect("link first session");
    app.handle_key(key(KeyCode::Char('l')))
        .expect("open sessions");
    assert_eq!(app.active_sessions.len(), 1);

    let second = app
        .ops
        .create_task(NewTask::titled("Second running"))
        .expect("create second task");
    SessionManager::new(dir.path())
        .link_session(&second.id, "ses-second")
        .expect("link second session");
    app.reload_if_changed().expect("refresh sessions cache");

    assert_eq!(app.active_sessions.len(), 2);
    assert!(
        app.active_sessions
            .iter()
            .any(|active_session| active_session.session.id == "ses-second")
    );
}

#[test]
fn phase_five_search_popup_escape_clears_and_enter_preserves_filter() {
    let (_dir, mut app) = app_with_board();
    app.ops
        .create_task(NewTask::titled("Authentication gateway"))
        .expect("create task");
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");

    app.handle_key(key(KeyCode::Char('/')))
        .expect("open search");
    for character in "AUTH".chars() {
        app.handle_key(key(KeyCode::Char(character)))
            .expect("type search");
    }
    app.handle_key(key(KeyCode::Enter)).expect("keep filter");
    assert!(!app.search.active);
    assert_eq!(app.search.text(), "AUTH");
    let rendered = render_snapshot(&mut app);
    assert!(rendered.contains("Filter: \"AUTH\" · Esc clear"));
    insta::assert_snapshot!("phase_five_filter_indicator_and_highlight", rendered);

    app.handle_key(key(KeyCode::Esc))
        .expect("clear board filter");
    assert_eq!(app.screen, Screen::Board);
    assert!(app.search.text().is_empty());
    assert!(!app.should_quit);
    app.handle_key(key(KeyCode::Esc))
        .expect("ignore board escape");
    assert!(!app.should_quit);

    let (_dir, mut app) = app_with_board();
    app.handle_key(key(KeyCode::Char('/')))
        .expect("open search");
    app.handle_key(key(KeyCode::Char('x')))
        .expect("type search");
    app.handle_key(key(KeyCode::Esc)).expect("discard search");
    assert!(!app.search.active);
    assert!(app.search.text().is_empty());

    app.search.query.insert_str("kept");
    app.handle_key(key(KeyCode::Char('q')))
        .expect("q does not quit from board");
    assert!(!app.should_quit);
    assert_eq!(app.search.text(), "kept", "q must not clear the filter");
}

#[test]
fn phase_five_archive_and_sessions_search_filter_and_clamp_selection() {
    let (dir, mut app) = app_with_board();
    let archive_match = app
        .ops
        .create_task(NewTask::titled("Archived needle"))
        .expect("create archived match");
    let archive_other = app
        .ops
        .create_task(NewTask::titled("Archived other"))
        .expect("create archived other");
    app.ops
        .move_task(&archive_match.id, "archive", false)
        .expect("archive match");
    app.ops
        .move_task(&archive_other.id, "archive", false)
        .expect("archive other");

    app.handle_key(key(KeyCode::Char('a')))
        .expect("open archive");
    app.archive_selected = 1;
    app.handle_key(key(KeyCode::Char('/')))
        .expect("activate archive search");
    for character in "needle".chars() {
        app.handle_key(key(KeyCode::Char(character)))
            .expect("filter archive");
    }
    assert_eq!(app.archive_selected, 0);
    app.handle_key(key(KeyCode::Enter))
        .expect("close archive search");
    let archive = render_snapshot(&mut app);
    assert!(archive.contains("Archived needle"));
    assert!(!archive.contains("Archived other"));
    app.handle_key(key(KeyCode::Esc))
        .expect("return from archive");
    assert_eq!(app.screen, Screen::Board);

    app.search = Default::default();
    let session_match = app
        .ops
        .create_task(NewTask::titled("Session needle"))
        .expect("create session match");
    let session_other = app
        .ops
        .create_task(NewTask::titled("Session other"))
        .expect("create session other");
    SessionManager::new(dir.path())
        .link_session(&session_match.id, "ses-needle")
        .expect("link matching session");
    SessionManager::new(dir.path())
        .link_session(&session_other.id, "ses-other")
        .expect("link other session");
    app.handle_key(key(KeyCode::Char('l')))
        .expect("open sessions");
    app.session_selected = 1;
    app.handle_key(key(KeyCode::Char('/')))
        .expect("activate sessions search");
    for character in "needle".chars() {
        app.handle_key(key(KeyCode::Char(character)))
            .expect("filter sessions");
    }
    assert_eq!(app.session_selected, 0);
    app.handle_key(key(KeyCode::Enter))
        .expect("close sessions search");
    let sessions = render_snapshot(&mut app);
    assert!(sessions.contains("ses-needle"));
    assert!(!sessions.contains("ses-other"));

    app.handle_key(key(KeyCode::Char('/')))
        .expect("open no-match search");
    for character in "absent".chars() {
        app.handle_key(key(KeyCode::Char(character)))
            .expect("filter to no sessions");
    }
    app.handle_key(key(KeyCode::Enter))
        .expect("close no-match search");
    assert!(render_snapshot(&mut app).contains("No sessions match filter"));
}

#[test]
fn phase_five_archive_cache_filters_ids_and_does_not_load_during_render() {
    let (dir, mut app) = app_with_board();
    let first = app
        .ops
        .create_task(NewTask::titled("Archive title without identifier"))
        .expect("create first archive task");
    let second = app
        .ops
        .create_task(NewTask::titled("Cached after file removal"))
        .expect("create second archive task");
    app.ops
        .move_task(&first.id, "archive", false)
        .expect("archive first task");
    app.ops
        .move_task(&second.id, "archive", false)
        .expect("archive second task");

    app.handle_key(key(KeyCode::Char('a')))
        .expect("open refreshed archive");
    app.search.query.insert_str(first.id.to_lowercase());
    assert_eq!(app.filtered_archived_tasks().len(), 1);
    assert_eq!(app.filtered_archived_tasks()[0].id, first.id);
    app.search = Default::default();

    let archived_file = dir
        .path()
        .join(".kanban/tasks/archive")
        .join(format!("{}.md", second.id));
    std::fs::remove_file(archived_file).expect("remove archived source after cache refresh");
    let rendered = render_snapshot(&mut app);
    assert!(rendered.contains("Cached after file removal"));
    assert_eq!(
        app.archived_tasks.len(),
        2,
        "render must use cached archive data"
    );
}

#[test]
fn phase_five_archive_refresh_clamps_selection_and_enter_uses_visible_cache_row() {
    let (_dir, mut app) = app_with_board();
    let first = app
        .ops
        .create_task(NewTask::titled("First remaining archive task"))
        .expect("create first archive task");
    let second = app
        .ops
        .create_task(NewTask::titled("Removed archive task"))
        .expect("create second archive task");
    app.ops
        .move_task(&first.id, "archive", false)
        .expect("archive first task");
    app.ops
        .move_task(&second.id, "archive", false)
        .expect("archive second task");
    app.handle_key(key(KeyCode::Char('a')))
        .expect("open archive");
    app.archive_selected = 1;

    app.ops
        .move_task(&second.id, "todo", false)
        .expect("external archive change");
    app.reload_if_changed().expect("refresh archive cache");
    assert_eq!(app.archived_tasks.len(), 1);
    assert_eq!(app.archive_selected, 0);
    assert_eq!(app.filtered_archived_tasks()[0].id, first.id);

    app.handle_key(key(KeyCode::Enter))
        .expect("open visible archived task");
    assert_eq!(app.screen, Screen::Detail);
    assert_eq!(app.detail.as_ref().expect("detail").task_id, first.id);
}

#[test]
fn phase_five_title_highlights_only_the_visible_truncated_text() {
    use ratatui::style::Color;

    let visible = super::card::truncate_display("Authentication overflow", 8);
    assert_eq!(visible, "Authent…");
    let spans = super::card::highlight_title_matches(&visible, "AUTH", Color::Yellow);
    assert_eq!(
        spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>(),
        visible
    );
    assert_eq!(
        spans
            .iter()
            .filter(|span| span.style.fg == Some(Color::Yellow))
            .count(),
        1
    );
    assert!(
        super::card::highlight_title_matches(&visible, "overflow", Color::Yellow)
            .iter()
            .all(|span| span.style.fg != Some(Color::Yellow))
    );
}

#[test]
fn phase_five_unicode_filter_and_highlight_cover_the_same_original_title_span() {
    use ratatui::style::Color;

    let (_dir, mut app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask::titled("İstanbul"))
        .expect("create Unicode title");
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload board");
    app.search.query.insert_str("i");

    assert!(
        app.visible_tasks_for_column(0)
            .iter()
            .any(|visible| visible.id == task.id),
        "the Board filter must match the title"
    );
    let spans = super::card::highlight_title_matches("İstanbul", &app.search.text(), Color::Yellow);
    assert_eq!(spans[0].content.as_ref(), "İ");
    assert_eq!(spans[0].style.fg, Some(Color::Yellow));
}

#[test]
fn russian_layout_maps_commands_without_changing_text_input() {
    for (russian, latin) in [
        ('й', 'q'),
        ('т', 'n'),
        ('у', 'e'),
        ('ь', 'm'),
        ('ы', 's'),
        ('ц', 'w'),
        ('в', 'd'),
        ('к', 'r'),
        ('н', 'y'),
        ('и', 'b'),
        ('г', 'u'),
        ('ф', 'a'),
        ('д', 'l'),
        ('с', 'c'),
        ('е', 't'),
        ('м', 'v'),
        ('Ф', 'A'),
        ('К', 'R'),
        ('Ы', 'S'),
        ('ч', 'x'),
        ('щ', 'o'),
        ('з', 'p'),
        ('З', 'P'),
        ('.', '/'),
        (',', '?'),
    ] {
        assert_eq!(
            normalize_command_key(key(KeyCode::Char(russian))).code,
            KeyCode::Char(latin)
        );
    }
    for (russian, latin) in [('с', 'c'), ('е', 't'), ('ы', 's'), ('м', 'v')] {
        assert_eq!(
            normalize_command_key(KeyEvent::new(KeyCode::Char(russian), KeyModifiers::CONTROL))
                .code,
            KeyCode::Char(latin)
        );
    }

    let (_dir, mut app) = app_with_board();
    app.ops
        .create_task(NewTask::titled("Russian commands"))
        .expect("create task");
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    app.handle_key(key(KeyCode::Char('д')))
        .expect("RU sessions hotkey");
    assert_eq!(app.screen, Screen::Sessions);
    app.handle_key(key(KeyCode::Char('й')))
        .expect("RU back hotkey");
    assert_eq!(app.screen, Screen::Board);
    app.handle_key(key(KeyCode::Char('т')))
        .expect("RU new-task hotkey");
    app.handle_key(key(KeyCode::Char('т')))
        .expect("title text input");
    assert_eq!(app.modal.as_ref().expect("new modal").title_text(), "т");
    app.handle_key(key(KeyCode::Esc)).expect("out of the title");
    app.handle_key(key(KeyCode::Esc)).expect("discard prompt");
    app.handle_key(key(KeyCode::Char('y'))).expect("discard");

    // Run via the Cyrillic alias: immediate, no confirmation dialog.
    app.handle_key(key(KeyCode::Char('к'))).expect("RU run");
    assert!(app.modal.is_none());
    assert!(app.status.starts_with("Started"), "{}", app.status);

    app.handle_key(key(KeyCode::Char('/')))
        .expect("open search");
    app.handle_key(key(KeyCode::Char('т')))
        .expect("search text input");
    assert_eq!(app.search.text(), "т");
}

#[test]
fn board_scrolls_only_after_focus_leaves_rendered_viewport() {
    let (_dir, mut app) = app_with_board();
    let _ = render_snapshot(&mut app);
    let capacity = app.visible_card_capacities[0];
    for index in 0..=capacity {
        app.ops
            .create_task(NewTask::titled(format!("Card {index}")))
            .expect("create card");
    }
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    app.clamp_focus();
    let _ = render_snapshot(&mut app);

    for _ in 1..capacity {
        app.handle_key(key(KeyCode::Down))
            .expect("move within viewport");
        assert_eq!(app.column_offsets[0], 0);
    }
    app.handle_key(key(KeyCode::Down))
        .expect("move beyond viewport");
    assert_eq!(app.focused_card, capacity);
    assert_eq!(app.column_offsets[0], 1);
}

#[test]
fn board_capacity_matches_bordered_inner_viewport_at_height_25() {
    let (_dir, mut app) = app_with_board();
    for index in 0..6 {
        app.ops
            .create_task(NewTask::titled(format!("Boundary card {index}")))
            .expect("create card");
    }
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    let _ = render_at(&mut app, 96, 25);

    let capacity = app.visible_card_capacities[0];
    let rendered_cards = card_hits(&app)
        .iter()
        .filter(|(column, _, _)| *column == 0)
        .count();
    assert_eq!(capacity, 5);
    assert_eq!(capacity, rendered_cards);

    for _ in 1..=capacity {
        app.handle_key(key(KeyCode::Down))
            .expect("move across boundary");
    }
    let _ = render_at(&mut app, 96, 25);
    assert!(
        card_hits(&app)
            .iter()
            .any(|(column, card, _)| *column == 0 && *card == app.focused_card)
    );
}

#[test]
fn mouse_wheel_scrolls_column_under_cursor_without_stealing_focus() {
    let (_dir, mut app) = app_with_board();
    let _ = render_snapshot(&mut app);
    let capacity = app.visible_card_capacities[0];
    for index in 0..capacity + 2 {
        app.ops
            .create_task(NewTask::titled(format!("Card {index}")))
            .expect("create card");
    }
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    app.clamp_focus();
    app.handle_key(key(KeyCode::Right)).expect("focus column 1");
    assert_eq!(app.focused_column, 1);
    let _ = render_snapshot(&mut app);

    let (_, _, area) = card_hits(&app)
        .into_iter()
        .find(|(column, card, _)| *column == 0 && *card == 0)
        .expect("first card of column 0");
    let scroll_down = MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: area.x + 1,
        row: area.y + 1,
        modifiers: KeyModifiers::NONE,
    };
    app.handle_mouse(scroll_down).expect("scroll down");
    assert_eq!(app.column_offsets[0], 1);
    assert_eq!(app.focused_column, 1, "wheel must not steal focus");

    let scroll_up = MouseEvent {
        kind: MouseEventKind::ScrollUp,
        ..scroll_down
    };
    app.handle_mouse(scroll_up).expect("scroll up");
    assert_eq!(app.column_offsets[0], 0);
}

#[test]
fn mouse_wheel_on_focused_column_drags_focus_into_view() {
    let (_dir, mut app) = app_with_board();
    let _ = render_snapshot(&mut app);
    let capacity = app.visible_card_capacities[0];
    for index in 0..capacity + 2 {
        app.ops
            .create_task(NewTask::titled(format!("Card {index}")))
            .expect("create card");
    }
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    app.clamp_focus();
    let _ = render_snapshot(&mut app);
    assert_eq!(app.focused_card, 0);

    let (_, _, area) = card_hits(&app)
        .into_iter()
        .find(|(column, card, _)| *column == 0 && *card == 0)
        .expect("first card of column 0");
    let scroll_down = MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: area.x + 1,
        row: area.y + 1,
        modifiers: KeyModifiers::NONE,
    };
    app.handle_mouse(scroll_down).expect("scroll down");
    assert_eq!(app.column_offsets[0], 1);
    assert_eq!(
        app.focused_card, 1,
        "focus follows the viewport so the render clamp keeps the scroll"
    );
    let _ = render_snapshot(&mut app);
    assert_eq!(app.column_offsets[0], 1, "render must not undo the scroll");
}

#[test]
fn footer_does_not_render_refresh_elapsed_text() {
    let (_dir, mut app) = app_with_board();
    app.ops
        .create_task(NewTask::titled("External board change"))
        .expect("create task");
    app.reload_if_changed().expect("reload board");
    assert!(
        !render_snapshot(&mut app)
            .to_lowercase()
            .contains("refreshed")
    );
}

#[test]
fn sessions_keeps_global_ctrl_shortcuts_with_russian_aliases() {
    let (_dir, mut app) = app_with_board();
    app.handle_key(key(KeyCode::Char('l')))
        .expect("open sessions");

    let initial_theme = app.settings.theme_name.clone();
    app.handle_key(KeyEvent::new(KeyCode::Char('е'), KeyModifiers::CONTROL))
        .expect("switch theme from sessions");
    assert_ne!(app.settings.theme_name, initial_theme);
    assert_eq!(app.screen, Screen::Sessions);

    app.handle_key(KeyEvent::new(KeyCode::Char('с'), KeyModifiers::CONTROL))
        .expect("prompt from sessions");
    assert!(!app.should_quit);
    assert_eq!(app.status, "Press ctrl + C again to close");
    app.handle_key(KeyEvent::new(KeyCode::Char('с'), KeyModifiers::CONTROL))
        .expect("quit from sessions");
    assert!(app.should_quit);
}

#[test]
fn ctrl_c_exit_prompt_expires_after_three_seconds() {
    let (_dir, mut app) = app_with_board();

    app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL))
        .expect("first ctrl-c prompts");
    assert_eq!(app.status, "Press ctrl + C again to close");

    app.expire_ctrl_c_prompt_at(Instant::now() + Duration::from_secs(4));
    assert!(!app.should_quit);
    assert!(app.status.is_empty());

    app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL))
        .expect("expired prompt restarts");
    assert!(!app.should_quit);
    assert_eq!(app.status, "Press ctrl + C again to close");
}

#[test]
fn archive_enter_opens_selected_archived_task() {
    let (_dir, mut app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask::titled("Archived detail"))
        .expect("create task");
    app.ops
        .move_task(&task.id, "archive", false)
        .expect("archive task");

    app.handle_key(key(KeyCode::Char('a')))
        .expect("open archive");
    app.handle_key(key(KeyCode::Enter))
        .expect("open archived detail");

    assert_eq!(app.screen, Screen::Detail);
    assert_eq!(app.detail.as_ref().unwrap().task_id, task.id);
}

#[test]
fn phase_three_headers_new_task_always_targets_todo_and_bulk_confirmation_work() {
    let (_dir, mut app) = app_with_board();
    let in_progress = app
        .board
        .columns
        .iter()
        .position(|column| column.id == "in_progress")
        .expect("in progress column");
    app.focused_column = in_progress;
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    let modal = app.modal.as_mut().expect("new modal");
    assert_eq!(
        modal.modal,
        Modal::NewTask {
            target_status: Some("todo".to_string())
        }
    );
    modal.title.insert_str("Targeted");
    modal.field_index = modal.fields().len() - 2;
    app.handle_key(key(KeyCode::Enter))
        .expect("create targeted task");
    assert_eq!(
        app.ops
            .list_tasks(Some("todo"), None, "created", "asc")
            .unwrap()
            .len(),
        1
    );
    let task = app
        .ops
        .list_tasks(Some("todo"), None, "created", "asc")
        .unwrap()
        .remove(0);
    app.ops.move_task(&task.id, "review", false).unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();

    app.handle_key(key(KeyCode::Char('b')))
        .expect("review-done dialog");
    assert!(matches!(
        app.modal.as_ref().expect("confirm modal").modal,
        Modal::BulkConfirm { .. }
    ));
    app.handle_key(key(KeyCode::Char('y'))).unwrap();
    assert!(app.status.contains("Marked 1 Review task(s) Done"));
    assert_eq!(
        app.ops
            .list_tasks(Some("done"), None, "created", "asc")
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn new_task_dialog_planned_launch_round_trips_to_the_task() {
    let (_dir, mut app) = app_with_board();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    {
        let modal = app.modal.as_mut().expect("new task modal");
        modal.title.insert_str("Scheduled work");
        modal.focus_field(DialogField::TaskOptions);
    }
    app.handle_key(key(KeyCode::Enter)).expect("open options");
    {
        let modal = app.modal.as_mut().expect("modal");
        modal.focus_field(DialogField::PlannedLaunch);
    }
    app.handle_key(key(KeyCode::Char(' ')))
        .expect("enable planned launch");
    {
        let modal = app.modal.as_mut().expect("modal");
        assert!(modal.planned_launch);
        modal.focus_field(DialogField::LaunchTime);
        modal.launch_time.insert_str("09:30");
    }
    app.handle_key(ctrl_key(KeyCode::Char('s')))
        .expect("save options");
    {
        let modal = app.modal.as_mut().expect("modal");
        modal.focus_field(DialogField::Confirm);
    }
    app.handle_key(key(KeyCode::Enter)).expect("create task");

    let task = app
        .ops
        .list_tasks(Some("todo"), None, "created", "asc")
        .unwrap()
        .into_iter()
        .next()
        .expect("created task");
    let launch_at = task.launch_at.expect("planned launch stored");
    assert_eq!(launch_at.format("%H:%M").to_string(), "09:30");
    // The next local occurrence is never in the past.
    assert!(launch_at > crate::core::timefmt::now() - chrono::Duration::seconds(5));
}

#[test]
fn new_task_dialog_rejects_an_invalid_launch_time_and_stays_open() {
    let (_dir, mut app) = app_with_board();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    {
        let modal = app.modal.as_mut().expect("new task modal");
        modal.title.insert_str("Bad time");
        modal.planned_launch = true;
        modal.focus_field(DialogField::Confirm);
    }

    // Empty time: refused, dialog stays open, focus lands on the time field.
    app.handle_key(key(KeyCode::Enter))
        .expect("confirm with empty time");
    let modal = app.modal.as_ref().expect("dialog must stay open");
    assert!(
        modal
            .error
            .as_deref()
            .is_some_and(|error| error.contains("HH:MM")),
        "error: {:?}",
        modal.error
    );
    assert_eq!(modal.active_field(), DialogField::LaunchTime);
    assert!(
        app.ops
            .list_tasks(Some("todo"), None, "created", "asc")
            .unwrap()
            .is_empty(),
        "no task may be created on a refused confirm"
    );

    // Garbage value: refused the same way.
    {
        let modal = app.modal.as_mut().expect("modal");
        *modal.launch_time = TextArea::new(vec!["25:99".to_string()]);
    }
    app.handle_key(ctrl_key(KeyCode::Char('s')))
        .expect("save options popup");
    app.modal
        .as_mut()
        .expect("modal")
        .focus_field(DialogField::Confirm);
    app.handle_key(key(KeyCode::Enter))
        .expect("confirm with garbage time");
    let modal = app
        .modal
        .as_ref()
        .expect("invalid time keeps the dialog open");
    assert!(
        modal
            .error
            .as_deref()
            .is_some_and(|error| error.contains("HH:MM")),
        "error: {:?}",
        modal.error
    );
    assert_eq!(modal.active_field(), DialogField::LaunchTime);

    // A valid value goes through.
    {
        let modal = app.modal.as_mut().expect("modal");
        *modal.launch_time = TextArea::new(vec!["08:15".to_string()]);
    }
    app.handle_key(ctrl_key(KeyCode::Char('s')))
        .expect("save options popup");
    app.modal
        .as_mut()
        .expect("modal")
        .focus_field(DialogField::Confirm);
    app.handle_key(key(KeyCode::Enter))
        .expect("confirm with valid time");
    assert!(app.modal.is_none());
    let task = app
        .ops
        .list_tasks(Some("todo"), None, "created", "asc")
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(
        task.launch_at.expect("stored").format("%H:%M").to_string(),
        "08:15"
    );
}

#[test]
fn edit_task_dialog_prefills_and_clears_planned_launch() {
    let (_dir, mut app) = app_with_board();
    let at = crate::core::timefmt::next_launch_at(
        chrono::NaiveTime::parse_from_str("23:45", "%H:%M").unwrap(),
    );
    let task = app
        .ops
        .create_task(NewTask {
            title: "Scheduled".to_string(),
            launch_at: Some(at),
            ..NewTask::default()
        })
        .unwrap();

    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    app.focused_column = 0;
    app.focused_card = 0;
    app.handle_key(key(KeyCode::Char('e'))).expect("edit task");
    {
        let modal = app.modal.as_ref().expect("edit modal");
        assert!(modal.planned_launch, "checkbox pre-filled from the task");
        assert_eq!(modal.launch_time_text(), "23:45");
    }

    // Unchecking and saving clears the pending schedule.
    {
        let modal = app.modal.as_mut().expect("edit modal");
        modal.focus_field(DialogField::TaskOptions);
    }
    app.handle_key(key(KeyCode::Enter)).expect("open options");
    {
        let modal = app.modal.as_mut().expect("edit modal");
        modal.focus_field(DialogField::PlannedLaunch);
    }
    app.handle_key(key(KeyCode::Char(' ')))
        .expect("disable planned launch");
    app.handle_key(ctrl_key(KeyCode::Char('s')))
        .expect("save options popup");
    {
        app.modal
            .as_mut()
            .expect("edit modal")
            .focus_field(DialogField::Confirm);
    }
    app.handle_key(key(KeyCode::Enter)).expect("save edit");
    assert!(app.modal.is_none());
    let stored = app.ops.get_task(&task.id).unwrap().unwrap();
    assert_eq!(stored.launch_at, None, "unchecking must clear the schedule");
}

#[test]
fn phase_three_column_headers_render_name_and_count_only() {
    let (_dir, mut app) = app_with_board();
    let task = app.ops.create_task(NewTask::titled("Bulk target")).unwrap();
    app.ops.move_task(&task.id, "in_progress", false).unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    let rendered = render_snapshot(&mut app);

    assert!(rendered.contains("In Progress (1)"));
    assert!(!rendered.contains("in_progress"));
    assert!(!rendered.contains("[+]"));
    assert!(!rendered.contains("⇒Review"));
}

#[test]
fn phase_three_question_focus_and_drag_hitboxes_drive_board_state() {
    let (_dir, mut app) = populated_app();
    let _ = render_snapshot(&mut app);
    app.focus_first_question();
    assert!(
        app.focused_task()
            .expect("focused question task")
            .has_questions
    );
    app.focused_column = 2;
    app.focused_card = 0;

    let source = card_hits(&app)[0];
    let source_task = app.visible_tasks_for_column(source.0)[source.1].id.clone();
    let target = app
        .hitboxes
        .iter()
        .find(|hitbox| matches!(hitbox.action, HitAction::ColumnFocus(2)))
        .copied()
        .expect("review column area");
    let down = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: source.2.x + 1,
        row: source.2.y + 1,
        modifiers: KeyModifiers::NONE,
    };
    app.handle_mouse(down).expect("start drag");
    assert!(app.dragging.is_some());
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Drag(MouseButton::Left),
        column: target.area.x + 1,
        row: target.area.y + 10,
        modifiers: KeyModifiers::NONE,
    })
    .expect("drag over target");
    assert_eq!(app.dragging.as_ref().unwrap().target_column, Some(2));
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: target.area.x + 1,
        row: target.area.y + 10,
        modifiers: KeyModifiers::NONE,
    })
    .expect("drop");
    assert!(app.dragging.is_none());
    assert_eq!(
        app.ops
            .get_task(&source_task)
            .unwrap()
            .unwrap()
            .status
            .as_str(),
        "review"
    );
}

#[test]
fn drag_is_visualized_with_lifted_card_drop_target_and_status_hint() {
    let (_dir, mut app) = populated_app();
    let _ = render_snapshot(&mut app);
    let (column, card, source_rect) = card_hits(&app)[0];
    app.focused_column = column;
    app.focused_card = card;
    let source_task = app.visible_tasks_for_column(column)[card].id.clone();
    let target_column = (0..app.board.columns.len())
        .find(|&index| index != column)
        .expect("a second column");
    let target_name = app.board.columns[target_column].name.clone();
    let target = app
        .hitboxes
        .iter()
        .find(|hitbox| hitbox.action == HitAction::ColumnFocus(target_column))
        .copied()
        .expect("target column area");

    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: source_rect.x + 1,
        row: source_rect.y + 1,
        modifiers: KeyModifiers::NONE,
    })
    .expect("start drag");
    assert!(app.dragging.is_some());
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Drag(MouseButton::Left),
        column: target.area.x + 1,
        row: target.area.y + 10,
        modifiers: KeyModifiers::NONE,
    })
    .expect("drag over target");
    assert_eq!(app.drop_target_column(), Some(target_column));

    let ok = app.theme.ok;
    let snapshot = render_snapshot(&mut app);
    assert!(
        snapshot.contains(&format!("Moving {source_task} → {target_name}")),
        "status bar should announce the pending move:\n{snapshot}"
    );

    // The destination column border reads as a bold green drop zone, distinct
    // from ordinary blue focus.
    let border = style_at(&mut app, 96, 28, target.area.x, target.area.y);
    assert_eq!(border.fg, Some(ok));
    assert!(border.add_modifier.contains(Modifier::BOLD));

    // The slot the card was lifted from keeps its size and is drawn as an
    // empty dash-dot rectangle, so nothing else in the column shifts.
    let buffer = rendered_buffer(&mut app, 96, 28);
    assert_eq!(symbol_at(&buffer, source_rect.x + 1, source_rect.y), "┄");
    assert_eq!(symbol_at(&buffer, source_rect.x, source_rect.y + 1), "┆");
    let placeholder_body = (1..source_rect.height.saturating_sub(1))
        .map(|line| row_text(&buffer, source_rect.y + line))
        .collect::<String>();
    assert!(
        !placeholder_body.contains(&source_task),
        "the placeholder should be empty:\n{placeholder_body}"
    );

    // The card itself hangs off the cursor, keeping the grab offset it was
    // lifted with.
    let flying = row_text(&buffer, target.area.y + 10);
    assert!(
        flying.contains(&source_task),
        "the dragged card should follow the pointer:\n{flying}"
    );
}

/// The whole mid-drag frame: placeholder in the source slot, card on the
/// cursor, drop column lit up, and the hint in the status bar.
#[test]
fn board_mid_drag_snapshot() {
    let (_dir, mut app) = plain_tasks_app(3);
    let _ = render_snapshot(&mut app);
    let (_, _, source_rect) = card_hits(&app)[0];
    let in_progress = app
        .board
        .columns
        .iter()
        .position(|column| column.id == TaskStatus::InProgress.as_str())
        .expect("in progress column");
    let target = column_hit(&app, in_progress);
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        source_rect.x + 3,
        source_rect.y + 1,
    ))
    .expect("lift card");
    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        target.x + 6,
        target.y + 6,
    ))
    .expect("drag over in progress");
    insta::assert_snapshot!("board_mid_drag", render_snapshot(&mut app));
}

#[test]
fn every_column_under_the_pointer_lights_up_during_a_drag() {
    let (_dir, mut app) = populated_app();
    let _ = render_snapshot(&mut app);
    let (column, _, source_rect) = card_hits(&app)[0];
    let ok = app.theme.ok;

    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        source_rect.x + 1,
        source_rect.y + 1,
    ))
    .expect("lift card");

    for target_column in 0..app.board.columns.len() {
        let area = column_hit(&app, target_column);
        app.handle_mouse(mouse(
            MouseEventKind::Drag(MouseButton::Left),
            area.x + 1,
            area.bottom() - 2,
        ))
        .expect("drag over column");
        assert_eq!(app.drag_hover_column(), Some(target_column));
        let border = style_at(&mut app, 96, 28, area.x, area.y);
        assert_eq!(
            border.fg,
            Some(ok),
            "column {target_column} should read as a drop zone (source was {column})"
        );
    }
}

#[test]
fn dropping_a_card_onto_another_card_chains_the_two_tasks() {
    let (_dir, mut app) = plain_tasks_app(2);
    let _ = render_snapshot(&mut app);
    let hits = card_hits(&app);
    let source_rect = hits[0].2;
    let target_rect = hits[1].2;
    let source_task = app.visible_tasks_for_column(hits[0].0)[hits[0].1]
        .id
        .clone();
    let target_task = app.visible_tasks_for_column(hits[1].0)[hits[1].1]
        .id
        .clone();

    drag_card(&mut app, source_rect, target_rect.x + 2, target_rect.y + 1);

    let source = app
        .ops
        .get_task(&source_task)
        .expect("load source")
        .expect("source task");
    assert_eq!(source.chained_to.as_deref(), Some(target_task.as_str()));
    // Chaining links the cards where they are: neither task changes column.
    assert_eq!(source.status, TaskStatus::Todo);
    let target = app
        .ops
        .get_task(&target_task)
        .expect("load target")
        .expect("target task");
    assert_eq!(target.chained_to, None);
    assert_eq!(target.status, TaskStatus::Todo);
    assert!(
        app.status
            .contains(&format!("Chained {source_task} to run after {target_task}"))
    );
    assert!(!app.status.contains(&format!("Chained {target_task}")));
}

#[test]
fn dropping_a_card_into_in_progress_queues_it() {
    let (_dir, mut app) = plain_tasks_app(1);
    let _ = render_snapshot(&mut app);
    let (_, _, source_rect) = card_hits(&app)[0];
    let task_id = app.visible_tasks_for_column(0)[0].id.clone();
    let in_progress = app
        .board
        .columns
        .iter()
        .position(|column| column.id == TaskStatus::InProgress.as_str())
        .expect("in progress column");
    let (x, y) = empty_spot_in_column(&app, in_progress);

    drag_card(&mut app, source_rect, x, y);

    let queued = app
        .ops
        .get_task(&task_id)
        .expect("load task")
        .expect("task");
    assert_eq!(queued.status, TaskStatus::InProgress);
    assert_eq!(queued.run_phase, Some(RunPhase::Queued));
    assert!(
        app.status.contains(&format!("Queued {task_id}")),
        "status should announce the queue: {}",
        app.status
    );
}

#[test]
fn dropping_a_running_card_back_into_todo_stops_its_agent() {
    let (dir, mut app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask::titled("Running work"))
        .expect("create task");
    app.ops
        .take_task(&task.id, "ses-drop-stop", true)
        .expect("take task")
        .expect("taken");
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    let _ = render_snapshot(&mut app);
    let (_, _, source_rect) = card_hits(&app)[0];
    let todo = app
        .board
        .columns
        .iter()
        .position(|column| column.id == TaskStatus::Todo.as_str())
        .expect("todo column");
    let (x, y) = empty_spot_in_column(&app, todo);

    drag_card(&mut app, source_rect, x, y);

    let parked = app.ops.get_task(&task.id).unwrap().unwrap();
    assert_eq!(parked.status, TaskStatus::Todo);
    assert!(!SessionManager::new(dir.path()).is_session_active("ses-drop-stop"));
    assert!(
        app.status.contains("stopped its agent"),
        "status should report the stop: {}",
        app.status
    );
}

#[test]
fn dropping_a_card_into_review_starts_every_chained_task() {
    let (_dir, mut app) = plain_tasks_app(2);
    let _ = render_snapshot(&mut app);
    let source_task = app.visible_tasks_for_column(0)[0].id.clone();
    let chained_task = app.visible_tasks_for_column(0)[1].id.clone();
    app.ops
        .update_task(
            &chained_task,
            crate::core::operations::TaskPatch {
                chained_to: Some(Some(source_task.clone())),
                ..Default::default()
            },
        )
        .expect("chain the second task");
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    let _ = render_snapshot(&mut app);
    let (_, _, source_rect) = card_hits(&app)[0];
    let review = app
        .board
        .columns
        .iter()
        .position(|column| column.id == TaskStatus::Review.as_str())
        .expect("review column");
    let (x, y) = empty_spot_in_column(&app, review);

    drag_card(&mut app, source_rect, x, y);

    assert_eq!(
        app.ops
            .get_task(&source_task)
            .expect("load source")
            .expect("source task")
            .status,
        TaskStatus::Review
    );
    // Auto-launch is off in the test config, so the chained task is started by
    // the drop itself rather than by the chain rule.
    assert_eq!(
        app.ops
            .get_task(&chained_task)
            .expect("load chained")
            .expect("chained task")
            .status,
        TaskStatus::InProgress
    );
    assert!(
        app.status.contains("started 1 chained task"),
        "status should report the started chain: {}",
        app.status
    );
}

#[test]
fn phase_three_focused_card_can_be_dragged_without_opening_detail() {
    let (_dir, mut app) = populated_app();
    let _ = render_snapshot(&mut app);
    let (column, card, source) = card_hits(&app)[0];
    app.focused_column = column;
    app.focused_card = card;
    let target_column = (column + 1) % app.board.columns.len();
    let target = app
        .hitboxes
        .iter()
        .find(|hitbox| hitbox.action == HitAction::ColumnFocus(target_column))
        .copied()
        .expect("target column");
    let task_id = app.visible_tasks_for_column(column)[card].id.clone();

    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: source.x + 1,
        row: source.y + 1,
        modifiers: KeyModifiers::NONE,
    })
    .expect("press focused card");
    assert_eq!(app.screen, Screen::Board);
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Drag(MouseButton::Left),
        column: target.area.x + 1,
        row: target.area.y + 2,
        modifiers: KeyModifiers::NONE,
    })
    .expect("drag focused card");
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: target.area.x + 1,
        row: target.area.y + 2,
        modifiers: KeyModifiers::NONE,
    })
    .expect("drop focused card");

    assert_eq!(app.screen, Screen::Board);
    assert_eq!(
        app.ops.get_task(&task_id).unwrap().unwrap().status.as_str(),
        app.board.columns[target_column].id
    );
}

#[test]
fn phase_three_scroll_truncation_and_session_cache_render() {
    let (dir, mut app) = app_with_board();
    app.settings.max_tasks_per_column = 2;
    let mut running = app.ops.create_task(NewTask::titled("Running")).unwrap();
    SessionManager::new(dir.path())
        .link_session(&running.id, "ses-running")
        .unwrap();
    running.session = Some("ses-running".to_string());
    app.ops.storage.save_task(&running).unwrap();
    for number in 0..3 {
        app.ops
            .create_task(NewTask::titled(format!("Truncated {number}")))
            .unwrap();
    }
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    let output = render_at(&mut app, 96, 18);
    assert!(output.contains("(2 of 4)"));
    assert!(output.contains("↓ 2 below"));
    insta::assert_snapshot!("phase_three_scroll_indicators", output);
    app.settings.max_tasks_per_column = 10;
    let output = render_at(&mut app, 96, 12);
    assert!(output.contains("↓"));
    assert!(output.contains("▶ running"));
    app.focused_card = 1;
    app.column_offsets[0] = 1;
    assert!(render_at(&mut app, 96, 12).contains("↑ 1 above"));
    assert_eq!(
        app.board.session_states.get(&running.id),
        Some(&crate::core::session::SessionState::Live)
    );
    SessionManager::new(dir.path())
        .crash_session("ses-running")
        .unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    assert_eq!(
        app.board.session_states.get(&running.id),
        Some(&crate::core::session::SessionState::Crashed)
    );
    app.column_offsets[0] = 0;
    let crashed = render_at(&mut app, 96, 18);
    assert!(crashed.contains("✖ crashed"));
    insta::assert_snapshot!("phase_three_crashed_card", crashed);
}

#[test]
fn running_card_and_sessions_show_live_telemetry() {
    let (dir, mut app) = app_with_board();
    let mut running = app.ops.create_task(NewTask::titled("Telemetry")).unwrap();
    SessionManager::new(dir.path())
        .link_session(&running.id, "ses-tel")
        .unwrap();
    running.session = Some("ses-tel".to_string());
    running.agent_backend = Some("claude".to_string());
    app.ops.storage.save_task(&running).unwrap();
    // A claude transcript: 2/3 todos completed, 12k in / 400 out, last
    // tool an Edit. The card and Sessions list both derive from this on tick.
    let transcript = dir.path().join(".kanban/logs/ses-tel.transcript.jsonl");
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    std::fs::write(
        &transcript,
        concat!(
            r#"{"type":"assistant","message":{"usage":{"input_tokens":12000,"output_tokens":400},"content":[{"type":"tool_use","name":"TodoWrite","input":{"todos":[{"content":"a","status":"completed"},{"content":"b","status":"completed"},{"content":"c","status":"pending"}]}},{"type":"tool_use","name":"Edit","input":{"file_path":"src/auth/mod.rs"}}]}}"#,
            "\n",
        ),
    )
    .unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    assert_eq!(
        app.board.session_states.get(&running.id),
        Some(&crate::core::session::SessionState::Live)
    );
    app.tick().unwrap();

    let board = render_at(&mut app, 120, 18);
    assert!(board.contains("▓"), "card shows a progress bar:\n{board}");
    assert!(board.contains("2/3"), "card shows todo count:\n{board}");
    assert!(
        board.contains("12.0k/400 tok"),
        "card shows humanized input/output tokens:\n{board}"
    );
    assert!(
        board.contains("→ Edit src/auth/mod.rs"),
        "card shows last activity:\n{board}"
    );

    // The Sessions list surfaces the same signals.
    app.handle_key(key(KeyCode::Char('l'))).unwrap();
    let sessions = render_at(&mut app, 120, 18);
    assert!(
        sessions.contains("2/3"),
        "sessions row shows todos:\n{sessions}"
    );
    assert!(
        sessions.contains("→ Edit"),
        "sessions row shows activity:\n{sessions}"
    );
}

#[test]
fn live_design_and_review_cards_show_the_role_running_row() {
    for (phase, badge, color) in [
        (RunPhase::Design, "✎ design", "Rgb(106, 153, 255)"),
        (RunPhase::Review, "⚖ review", "Rgb(210, 95, 180)"),
    ] {
        let (dir, mut app) = app_with_board();
        let mut running = app.ops.create_task(NewTask::titled("Palette")).unwrap();
        SessionManager::new(dir.path())
            .link_session(&running.id, "ses-pal")
            .unwrap();
        running.session = Some("ses-pal".to_string());
        running.agent_backend = Some("claude".to_string());
        running.run_phase = Some(phase);
        app.ops.storage.save_task(&running).unwrap();
        // Same claude transcript as the executor telemetry test: tokens and a
        // last-tool line, no todos.
        let transcript = dir.path().join(".kanban/logs/ses-pal.transcript.jsonl");
        std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        std::fs::write(
            &transcript,
            concat!(
                r#"{"type":"assistant","message":{"usage":{"input_tokens":12000,"output_tokens":400},"content":[{"type":"tool_use","name":"Edit","input":{"file_path":"src/x.rs"}}]}}"#,
                "\n",
            ),
        )
        .unwrap();
        app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
        app.tick().unwrap();

        let board = render_at(&mut app, 120, 18);
        assert!(board.contains(badge), "phase badge:\n{board}");
        // The badge names the phase, so "▶ running" can only come from the
        // dedicated role-colored row under it.
        assert!(board.contains("▶ running"), "running row:\n{board}");
        assert!(board.contains("12.0k/400 tok"), "tokens:\n{board}");
        assert!(board.contains(color), "role color:\n{board}");
        // Title + badge + running row + stats + activity.
        assert_eq!(super::card::card_line_count(&app, &running), 5);
    }

    // An executor run keeps the badge-only card: no extra row, and without a
    // transcript no telemetry rows either.
    let (dir, mut app) = app_with_board();
    let mut running = app.ops.create_task(NewTask::titled("Executor")).unwrap();
    SessionManager::new(dir.path())
        .link_session(&running.id, "ses-exec")
        .unwrap();
    running.session = Some("ses-exec".to_string());
    app.ops.storage.save_task(&running).unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    assert_eq!(super::card::card_line_count(&app, &running), 2);
}

#[test]
fn phase_three_mark_review_done_reconfirms_when_source_set_changes() {
    let (_dir, mut app) = app_with_board();
    let first = app.ops.create_task(NewTask::titled("First")).unwrap();
    app.ops.move_task(&first.id, "review", false).unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    app.handle_key(key(KeyCode::Char('b'))).unwrap();

    let second = app.ops.create_task(NewTask::titled("Second")).unwrap();
    app.ops.move_task(&second.id, "review", false).unwrap();
    app.handle_key(key(KeyCode::Char('y'))).unwrap();

    assert!(app.status.contains("Tasks changed"));
    assert!(matches!(
        app.modal.as_ref().map(|modal| &modal.modal),
        Some(Modal::BulkConfirm { task_ids, .. }) if task_ids.len() == 2
    ));
    assert_eq!(
        app.ops
            .list_tasks(Some("review"), None, "created", "asc")
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn phase_three_drop_outside_cancels_after_hovering_a_target() {
    let (_dir, mut app) = populated_app();
    let _ = render_snapshot(&mut app);
    let (column, card, source) = card_hits(&app)[0];
    let task_id = app.visible_tasks_for_column(column)[card].id.clone();
    let original = app.ops.get_task(&task_id).unwrap().unwrap().status;
    let target_column = (column + 1) % app.board.columns.len();
    let target = app
        .hitboxes
        .iter()
        .find(|hitbox| hitbox.action == HitAction::ColumnFocus(target_column))
        .copied()
        .unwrap();
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: source.x + 1,
        row: source.y + 1,
        modifiers: KeyModifiers::NONE,
    })
    .unwrap();
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Drag(MouseButton::Left),
        column: target.area.x + 1,
        row: target.area.y + 2,
        modifiers: KeyModifiers::NONE,
    })
    .unwrap();
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: 500,
        row: 500,
        modifiers: KeyModifiers::NONE,
    })
    .unwrap();

    assert!(app.dragging.is_none());
    assert_eq!(
        app.ops.get_task(&task_id).unwrap().unwrap().status,
        original
    );
}

#[test]
fn phase_three_clamps_nonfocused_offsets_after_filtering() {
    let (_dir, mut app) = app_with_board();
    for title in ["Other 1", "Other 2", "Needle", "Other 3"] {
        let task = app.ops.create_task(NewTask::titled(title)).unwrap();
        app.ops.move_task(&task.id, "review", false).unwrap();
    }
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    let review = review_column(&app);
    app.column_offsets[review] = 3;
    app.search.query.insert_str("Needle");
    app.clamp_focus();

    assert_eq!(app.column_offsets[review], 0);
    assert!(render_at(&mut app, 96, 18).contains("Needle"));
}

#[test]
fn phase_three_question_count_matches_filtered_and_capped_tasks() {
    let (_dir, mut app) = app_with_board();
    app.ops.create_task(NewTask::titled("Visible")).unwrap();
    let hidden = app.ops.create_task(NewTask::titled("Hidden")).unwrap();
    app.ops
        .ask_question(&hidden.id, "Hidden question?", "agent", vec![])
        .unwrap();
    app.settings.max_tasks_per_column = 1;
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();

    let output = render_at(&mut app, 96, 18);
    assert!(!output.contains("? 1 questions"));
    app.focus_first_question();
    assert_eq!(app.status, "No tasks have open questions");
}

#[test]
fn phase_three_cached_live_session_expires_without_a_file_change() {
    let (dir, mut app) = app_with_board();
    let mut task = app.ops.create_task(NewTask::titled("Expiring")).unwrap();
    SessionManager::new(dir.path())
        .link_session(&task.id, "ses-expiring")
        .unwrap();
    task.session = Some("ses-expiring".to_string());
    app.ops.storage.save_task(&task).unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    let deadline = app.board.session_deadlines[&task.id];

    app.expire_session_states_at(deadline + chrono::Duration::seconds(1));

    assert_eq!(
        app.board.session_states.get(&task.id),
        Some(&crate::core::session::SessionState::Crashed)
    );
    assert!(render_at(&mut app, 96, 18).contains("✖ crashed"));
}

#[test]
fn phase_three_waiting_session_shows_deadline_across_tui() {
    let (dir, mut app) = app_with_board();
    let mut task = app
        .ops
        .create_task(NewTask::titled("Waiting export"))
        .unwrap();
    task.status = crate::core::models::TaskStatus::InProgress;
    task.session = Some("ses-wait-card".to_string());
    app.ops.storage.save_task(&task).unwrap();
    let manager = SessionManager::new(dir.path());
    manager.link_session(&task.id, "ses-wait-card").unwrap();
    let deadline = crate::core::timefmt::now() + chrono::Duration::hours(1);
    manager
        .set_wait(
            "ses-wait-card",
            deadline,
            Some("analytics export".to_string()),
        )
        .unwrap();
    let expected = format!("until {}", deadline.format("%H:%M"));
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();

    let board = render_at(&mut app, 120, 18);
    assert!(board.contains(&expected), "{board}");

    app.focused_column = 1;
    app.dispatch(UiAction::OpenDetail).unwrap();
    let detail = render_at(&mut app, 120, 24);
    assert!(
        detail.contains(&format!("Waiting until {}", deadline.format("%H:%M"))),
        "{detail}"
    );
    assert!(detail.contains("analytics export"), "{detail}");

    app.handle_key(key(KeyCode::Char('l'))).unwrap();
    let sessions = render_at(&mut app, 120, 18);
    assert!(sessions.contains("⏳"), "{sessions}");
    assert!(sessions.contains("ses-wait-card"), "{sessions}");
    assert!(sessions.contains(&expected), "{sessions}");
}

#[test]
fn phase_three_waiting_session_deadline_expiry_does_not_mark_crashed_locally() {
    let (dir, mut app) = app_with_board();
    let mut task = app
        .ops
        .create_task(NewTask::titled("Still waiting"))
        .unwrap();
    task.status = crate::core::models::TaskStatus::InProgress;
    task.session = Some("ses-wait-expire".to_string());
    app.ops.storage.save_task(&task).unwrap();
    let manager = SessionManager::new(dir.path());
    manager.link_session(&task.id, "ses-wait-expire").unwrap();
    let deadline = crate::core::timefmt::now() + chrono::Duration::seconds(1);
    manager
        .set_wait("ses-wait-expire", deadline, Some("still alive".to_string()))
        .unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();

    app.expire_session_states_at(deadline + chrono::Duration::seconds(1));

    assert_eq!(
        app.board.session_states.get(&task.id),
        Some(&crate::core::session::SessionState::Waiting)
    );
    let board = render_at(&mut app, 120, 18);
    assert!(!board.contains("✖ crashed"), "{board}");
}

#[test]
fn phase_three_live_session_detail_does_not_show_wait_deadline() {
    let (dir, mut app) = app_with_board();
    let mut task = app
        .ops
        .create_task(NewTask::titled("Just running"))
        .unwrap();
    task.status = crate::core::models::TaskStatus::InProgress;
    task.session = Some("ses-live-detail".to_string());
    app.ops.storage.save_task(&task).unwrap();
    SessionManager::new(dir.path())
        .link_session(&task.id, "ses-live-detail")
        .unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();

    app.focused_column = 1;
    app.dispatch(UiAction::OpenDetail).unwrap();
    let detail = render_at(&mut app, 120, 24);

    assert!(!detail.contains("Waiting until"), "{detail}");
    assert!(!detail.contains("blocked on a question"), "{detail}");
}

#[test]
fn phase_three_questioned_task_with_closed_session_is_not_marked_crashed() {
    let (dir, mut app) = app_with_board();
    let mut task = app
        .ops
        .create_task(NewTask {
            title: "Needs answer".to_string(),
            interactive: true,
            ..Default::default()
        })
        .unwrap();
    task.status = crate::core::models::TaskStatus::InProgress;
    task.session = Some("ses-question-closed".to_string());
    app.ops.storage.save_task(&task).unwrap();
    app.ops
        .ask_question(&task.id, "Please answer?", "agent", vec![])
        .unwrap();
    let manager = SessionManager::new(dir.path());
    manager
        .link_session(&task.id, "ses-question-closed")
        .unwrap();
    manager.close_session("ses-question-closed").unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();

    let board = render_at(&mut app, 120, 18);

    assert!(board.contains("? Please answer?"), "{board}");
    assert!(!board.contains("✖ crashed"), "{board}");
    assert!(!board.contains("u recover"), "{board}");
}

#[test]
fn phase_three_closed_session_in_progress_is_idle_not_crashed() {
    let (dir, mut app) = app_with_board();
    let mut task = app
        .ops
        .create_task(NewTask::titled("Finished asking"))
        .unwrap();
    task.status = crate::core::models::TaskStatus::InProgress;
    task.session = Some("ses-closed".to_string());
    app.ops.storage.save_task(&task).unwrap();
    let manager = SessionManager::new(dir.path());
    manager.link_session(&task.id, "ses-closed").unwrap();
    manager.close_session("ses-closed").unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();

    let board = render_at(&mut app, 120, 18);
    assert!(!board.contains("✖ crashed"), "{board}");
    assert!(!app.board.session_states.contains_key(&task.id));
    assert!(board.contains("r queue"), "{board}");
    assert!(!board.contains("r revoke"), "{board}");

    app.focused_column = 1;
    app.dispatch(UiAction::OpenDetail).unwrap();
    let detail = render_at(&mut app, 120, 24);
    assert!(!detail.contains("press u / Recover"), "{detail}");
    assert!(!detail.contains("[ Recover u ]"), "{detail}");
    assert!(detail.contains("Queue r"), "{detail}");
    assert!(!detail.contains("Revoke r"), "{detail}");

    app.handle_key(key(KeyCode::Char('r'))).unwrap();
    assert!(
        app.status.starts_with("Started"),
        "closed In Progress must run, not revoke: {}",
        app.status
    );
}

#[test]
fn phase_three_missing_session_file_in_progress_is_still_crashed() {
    let (_dir, mut app) = app_with_board();
    let mut task = app
        .ops
        .create_task(NewTask::titled("Lost session"))
        .unwrap();
    task.status = crate::core::models::TaskStatus::InProgress;
    task.session = Some("ses-gone".to_string());
    app.ops.storage.save_task(&task).unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();

    let board = render_at(&mut app, 120, 18);
    assert!(board.contains("✖ crashed · u recover"), "{board}");

    app.focused_column = 1;
    app.dispatch(UiAction::OpenDetail).unwrap();
    let detail = render_at(&mut app, 120, 24);
    assert!(detail.contains("press u / Recover"), "{detail}");
    assert!(detail.contains("[ Recover u ]"), "{detail}");
}

#[test]
fn phase_three_wide_unicode_headers_stay_minimal() {
    let (_dir, mut app) = app_with_board();
    app.board.columns[1].name = "進行中🙂🙂".to_string();
    let output = render_at(&mut app, 120, 18);
    assert!(output.contains("(0)"));
    assert!(!output.contains("[+]"));
    assert!(!output.contains("⇒Review"));
    assert!(!output.contains("in_progress"));
}

#[test]
fn phase_six_sessions_show_state_kill_confirm_and_log_view() {
    let (dir, mut app) = app_with_board();
    let live = app.ops.create_task(NewTask::titled("Live task")).unwrap();
    let crashed = app
        .ops
        .create_task(NewTask::titled("Crashed task"))
        .unwrap();
    let manager = SessionManager::new(dir.path());
    manager.link_session(&live.id, "ses-live").unwrap();
    manager.link_session(&crashed.id, "ses-lost").unwrap();
    manager.crash_session("ses-lost").unwrap();
    std::fs::create_dir_all(dir.path().join(".kanban/logs")).unwrap();
    std::fs::write(
        dir.path().join(".kanban/logs/ses-live.log"),
        "line one\nline two\ntokens: 5\n",
    )
    .unwrap();

    app.handle_key(key(KeyCode::Char('l'))).unwrap();
    assert_eq!(app.active_sessions.len(), 2);
    let rendered = render_snapshot(&mut app);
    assert!(rendered.contains("▶ ses-live"));
    assert!(rendered.contains("✖ ses-lost"));
    insta::assert_snapshot!("phase_six_sessions_states", rendered);

    // `v` opens a pager over the log tail; `q` returns to the list.
    app.session_selected = app
        .filtered_active_sessions()
        .iter()
        .position(|active| active.session.id == "ses-live")
        .unwrap();
    app.handle_key(key(KeyCode::Char('v'))).unwrap();
    assert_eq!(app.screen, Screen::LogView);
    let log = render_snapshot(&mut app);
    assert!(log.contains("line one"));
    insta::assert_snapshot!("phase_six_log_view", log);
    app.handle_key(key(KeyCode::Esc)).unwrap();
    assert_eq!(app.screen, Screen::Sessions);

    // `x` kills only after the confirmation.
    app.session_selected = app
        .filtered_active_sessions()
        .iter()
        .position(|active| active.session.id == "ses-live")
        .unwrap();
    app.handle_key(key(KeyCode::Char('x'))).unwrap();
    assert!(matches!(
        app.modal.as_ref().expect("kill confirm").modal,
        Modal::KillSessionConfirm { .. }
    ));
    app.handle_key(key(KeyCode::Char('y'))).unwrap();
    assert!(app.status.starts_with("Stopped ses-live"), "{}", app.status);
    assert!(
        app.filtered_active_sessions()
            .iter()
            .all(|active| active.session.id != "ses-live")
    );
}

#[test]
fn phase_six_session_task_detail_returns_to_sessions() {
    let (dir, mut app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask::titled("Session task"))
        .unwrap();
    SessionManager::new(dir.path())
        .link_session(&task.id, "ses-open")
        .unwrap();
    app.handle_key(key(KeyCode::Char('l'))).unwrap();
    app.handle_key(key(KeyCode::Char('o'))).unwrap();
    assert_eq!(app.screen, Screen::Detail);
    assert_eq!(app.detail.as_ref().unwrap().task_id, task.id);
    app.handle_key(key(KeyCode::Char('q'))).unwrap();
    assert_eq!(app.screen, Screen::Sessions);
    assert!(app.detail.is_none());
    app.handle_key(key(KeyCode::Esc)).unwrap();
    assert_eq!(app.screen, Screen::Board);
}

#[test]
fn phase_six_archive_restore_confirms_and_returns_task_to_todo() {
    let (_dir, mut app) = app_with_board();
    let task = app.ops.create_task(NewTask::titled("Restore me")).unwrap();
    app.ops.move_task(&task.id, "archive", false).unwrap();
    app.handle_key(key(KeyCode::Char('a'))).unwrap();
    app.handle_key(key(KeyCode::Char('u'))).unwrap();
    assert!(matches!(
        app.modal.as_ref().expect("restore confirm").modal,
        Modal::RestoreConfirm { .. }
    ));
    app.handle_key(key(KeyCode::Char('y'))).unwrap();
    assert!(app.status.contains("Restored"), "{}", app.status);
    assert_eq!(
        app.ops.get_task(&task.id).unwrap().unwrap().status.as_str(),
        "todo"
    );
    assert_eq!(app.screen, Screen::Archive);

    // The detail of an archived task offers only Restore/Delete; `u` restores
    // from there too, and Esc returns to the archive list.
    let second = app
        .ops
        .create_task(NewTask::titled("Archived detail"))
        .unwrap();
    app.ops.move_task(&second.id, "archive", false).unwrap();
    app.reload_if_changed().unwrap();
    app.handle_key(key(KeyCode::Enter)).unwrap();
    assert_eq!(app.screen, Screen::Detail);
    let rendered = render_snapshot(&mut app);
    assert!(rendered.contains("[ Restore u ]"));
    assert!(!rendered.contains("[ ▶ Run r ]"));
    app.handle_key(key(KeyCode::Char('u'))).unwrap();
    app.handle_key(key(KeyCode::Char('y'))).unwrap();
    assert_eq!(
        app.ops
            .get_task(&second.id)
            .unwrap()
            .unwrap()
            .status
            .as_str(),
        "todo"
    );
    app.handle_key(key(KeyCode::Esc)).unwrap();
    assert_eq!(app.screen, Screen::Archive);
    assert!(app.detail.is_none());
}

#[test]
fn phase_seven_status_bar_is_contextual_and_not_clickable() {
    let (_dir, mut app) = app_with_board();
    let rendered = render_at(&mut app, 140, 18);
    assert!(rendered.contains("n new"));
    assert!(rendered.contains("b review done"));
    // The status bar is an informational hotkey panel: no hitboxes on its row.
    let status_row = 18u16 - 1;
    assert!(
        !app.hitboxes
            .iter()
            .any(|hitbox| hitbox.area.y == status_row),
        "status bar must register no hitboxes"
    );

    app.handle_key(key(KeyCode::Char('l'))).unwrap();
    let sessions = render_snapshot(&mut app);
    assert!(sessions.contains("x kill"));
    // The Sessions status bar is informational too: its hints carry no hitboxes.
    assert!(
        !app.hitboxes
            .iter()
            .any(|hitbox| hitbox.action == HitAction::Action(UiAction::ViewLog)),
        "sessions status bar must register no hitboxes"
    );
    app.handle_key(key(KeyCode::Char('q'))).unwrap();

    // A narrow terminal drops low-priority segments instead of clipping.
    let narrow = render_at(&mut app, 48, 18);
    assert!(narrow.contains("r queue"));
    assert!(!narrow.contains("b review done"));
}

#[test]
fn phase_seven_help_overlay_scrolls_and_toggles() {
    let (_dir, mut app) = app_with_board();
    app.handle_key(key(KeyCode::Char('?'))).unwrap();
    let rendered = render_at(&mut app, 80, 20);
    assert!(
        rendered.contains(concat!("kanban4ai TUI v", env!("CARGO_PKG_VERSION"))),
        "help overlay should show the current app version: {rendered}"
    );
    assert!(app.help_max_scroll > 0, "help must scroll at 80x20");
    app.handle_key(key(KeyCode::Down)).unwrap();
    assert_eq!(app.help_scroll, 1);
    app.handle_key(key(KeyCode::End)).unwrap();
    assert_eq!(app.help_scroll, app.help_max_scroll);
    app.handle_key(key(KeyCode::Char('?'))).unwrap();
    assert_eq!(app.screen, Screen::Board);
}

#[test]
fn phase_seven_first_click_on_keyboard_focused_card_opens_detail() {
    let (_dir, mut app) = populated_app();
    let _ = render_snapshot(&mut app);
    let (column, card, area) = card_hits(&app)[0];
    assert_eq!((app.focused_column, app.focused_card), (column, card));
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: area.x + 1,
        row: area.y + 1,
        modifiers: KeyModifiers::NONE,
    };
    let release = MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        ..click
    };
    app.handle_mouse(click).unwrap();
    assert_eq!(
        app.screen,
        Screen::Board,
        "press still allows drag cancellation"
    );
    app.handle_mouse(release).unwrap();
    assert_eq!(app.screen, Screen::Detail);
}

#[test]
fn phase_four_confirm_buttons_support_one_key_and_mouse() {
    let (_dir, mut app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask::titled("Delete by click"))
        .unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    app.handle_key(key(KeyCode::Char('d'))).unwrap();
    let output = render_at(&mut app, 80, 24);
    assert!(output.contains("[ Yes ]  [ No ]"));
    insta::assert_snapshot!("phase_four_confirm_buttons", output);
    let yes = app
        .hitboxes
        .iter()
        .find(|hitbox| hitbox.action == HitAction::ModalButton(ModalButton::Yes))
        .copied()
        .unwrap();
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: yes.area.x,
        row: yes.area.y,
        modifiers: KeyModifiers::NONE,
    })
    .unwrap();
    assert!(app.ops.get_task(&task.id).unwrap().is_none());
}

#[test]
fn phase_four_forms_scroll_validate_and_protect_dirty_input() {
    let (_dir, mut app) = populated_app();
    app.handle_key(key(KeyCode::Char('n'))).unwrap();
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::ChainTo);
    let output = render_at(&mut app, 80, 24);
    assert!(output.contains("Chain to"));
    insta::assert_snapshot!("phase_four_form_scrolled_80x24", output);

    app.handle_key(key(KeyCode::Esc)).unwrap();
    app.handle_key(key(KeyCode::Char('n'))).unwrap();
    assert!(!app.modal.as_ref().unwrap().is_dirty());
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::Confirm);
    app.handle_key(key(KeyCode::Enter)).unwrap();
    assert_eq!(
        app.modal.as_ref().unwrap().error.as_deref(),
        Some("Task title cannot be empty")
    );
    assert_eq!(
        app.modal.as_ref().unwrap().active_field(),
        DialogField::Title
    );
    assert!(render_at(&mut app, 80, 24).contains("Task title cannot be empty"));
    app.modal.as_mut().unwrap().focus_field(DialogField::Title);
    app.handle_key(key(KeyCode::Char('x'))).unwrap();
    app.handle_key(key(KeyCode::Esc)).unwrap();
    assert!(
        !app.modal.as_ref().unwrap().discard_confirm,
        "Esc leaves the title first"
    );
    app.handle_key(key(KeyCode::Esc)).unwrap();
    assert!(app.modal.as_ref().unwrap().discard_confirm);
    app.handle_key(key(KeyCode::Char('n'))).unwrap();
    assert_eq!(app.modal.as_ref().unwrap().title_text(), "x");
    app.handle_key(key(KeyCode::Esc)).unwrap();
    app.handle_key(key(KeyCode::Char('y'))).unwrap();
    assert!(app.modal.is_none());
}

#[test]
fn phase_four_dirty_escape_preserves_whitespace_only_input() {
    let (_dir, mut app) = app_with_board();
    app.handle_key(key(KeyCode::Char('n'))).unwrap();
    app.handle_key(key(KeyCode::Char(' '))).unwrap();
    assert!(app.modal.as_ref().unwrap().is_dirty());

    app.handle_key(key(KeyCode::Esc)).unwrap();
    app.handle_key(key(KeyCode::Esc)).unwrap();
    assert!(app.modal.as_ref().unwrap().discard_confirm);
    app.handle_key(key(KeyCode::Char('n'))).unwrap();
    assert_eq!(app.modal.as_ref().unwrap().title.lines(), [" "]);
}

#[test]
fn phase_four_scrolled_selector_click_uses_visible_option_index() {
    let (_dir, mut app) = populated_app();
    for title in ["Chain one", "Chain two", "Chain three", "Chain four"] {
        app.ops.create_task(NewTask::titled(title)).unwrap();
    }
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    app.handle_key(key(KeyCode::Char('n'))).unwrap();
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::ChainTo);
    app.handle_key(key(KeyCode::Enter)).unwrap();
    for _ in 0..4 {
        app.handle_key(key(KeyCode::Down)).unwrap();
    }
    assert_eq!(app.modal.as_ref().unwrap().chain_selected, 4);

    let _ = render_at(&mut app, 80, 24);
    // The chain row is capped small at this size, so the list is scrolled:
    // clicking the single visible option must map the visible row back to
    // its absolute option index.
    let visible = app
        .hitboxes
        .iter()
        .find(|hitbox| {
            matches!(
                hitbox.action,
                HitAction::ModalOption {
                    field: DialogField::ChainTo,
                    ..
                }
            )
        })
        .copied()
        .expect("visible scrolled option");
    let HitAction::ModalOption {
        field: DialogField::ChainTo,
        index: visible_index,
    } = visible.action
    else {
        unreachable!("matched above");
    };
    assert_ne!(visible_index, 0, "the selector must be scrolled");
    let expected = app.modal.as_ref().unwrap().chain_options[visible_index]
        .value
        .clone();
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: visible.area.x,
        row: visible.area.y,
        modifiers: KeyModifiers::NONE,
    })
    .unwrap();
    let modal = app.modal.as_ref().unwrap();
    assert_eq!(modal.chain_selected, visible_index);
    assert_eq!(modal.chain_text(), expected);
}

#[test]
fn phase_four_tall_form_expands_visible_task_selector_options() {
    let (_dir, mut app) = populated_app();
    for number in 0..8 {
        app.ops
            .create_task(NewTask::titled(format!("Tall chain {number}")))
            .unwrap();
    }
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    app.handle_key(key(KeyCode::Char('n'))).unwrap();
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::ChainTo);
    let _ = render_at(&mut app, 100, 60);
    let visible_options = app
        .hitboxes
        .iter()
        .filter(|hitbox| {
            matches!(
                hitbox.action,
                HitAction::ModalOption {
                    field: DialogField::ChainTo,
                    ..
                }
            )
        })
        .count();
    assert!(visible_options > 2, "visible options: {visible_options}");
}

#[test]
fn phase_four_answer_reselection_and_boundary_keys_preserve_typed_answer() {
    let (_dir, mut app) = populated_app();
    app.handle_key(key(KeyCode::Char('w'))).unwrap();
    app.handle_key(key(KeyCode::Tab)).unwrap();
    app.handle_key(key(KeyCode::Tab)).unwrap();
    for character in "typed answer".chars() {
        app.handle_key(key(KeyCode::Char(character))).unwrap();
    }
    app.modal.as_mut().unwrap().error = Some("keep this error".to_string());
    let _ = render_at(&mut app, 96, 28);

    for field in [
        DialogField::Variant,
        DialogField::Question,
        DialogField::Variant,
    ] {
        let hit = app
            .hitboxes
            .iter()
            .find(|hitbox| hitbox.action == HitAction::ModalOption { field, index: 0 })
            .copied()
            .unwrap();
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: hit.area.x,
            row: hit.area.y,
            modifiers: KeyModifiers::NONE,
        })
        .unwrap();
        app.handle_key(key(KeyCode::Enter)).unwrap();
        app.handle_key(key(KeyCode::Up)).unwrap();
    }

    let modal = app.modal.as_ref().unwrap();
    assert_eq!(modal.answer_text(), "typed answer");
    assert_eq!(modal.error.as_deref(), Some("keep this error"));
}

#[test]
fn phase_four_modal_mouse_routes_fields_options_and_add_message_buttons() {
    let (_dir, mut app) = populated_app();
    let original_focus = (app.focused_column, app.focused_card);
    app.handle_key(key(KeyCode::Char('n'))).unwrap();
    let _ = render_at(&mut app, 96, 28);
    let launcher = app
        .hitboxes
        .iter()
        .find(|hitbox| hitbox.action == HitAction::ModalField(DialogField::AgentSettings))
        .copied()
        .unwrap();
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: launcher.area.x,
        row: launcher.area.y,
        modifiers: KeyModifiers::NONE,
    })
    .unwrap();
    let _ = render_at(&mut app, 96, 28);
    let option = app
        .hitboxes
        .iter()
        .find(|hitbox| {
            hitbox.action
                == HitAction::ModalOption {
                    field: DialogField::Backend,
                    index: 1,
                }
        })
        .copied()
        .unwrap();
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: option.area.x,
        row: option.area.y,
        modifiers: KeyModifiers::NONE,
    })
    .unwrap();
    assert_eq!(
        app.modal.as_ref().unwrap().backend_text().as_deref(),
        Some("opencode")
    );
    assert_eq!((app.focused_column, app.focused_card), original_focus);
    // The click stepped inside Backend: Esc leaves it, Esc closes the
    // popup, Esc closes the clean dialog.
    assert!(app.modal.as_ref().unwrap().is_editing());
    app.handle_key(key(KeyCode::Esc)).unwrap();
    app.handle_key(key(KeyCode::Esc)).unwrap();
    app.handle_key(key(KeyCode::Esc)).unwrap();
    assert!(app.modal.is_none());

    app.handle_key(key(KeyCode::Char('c'))).unwrap();
    let output = render_at(&mut app, 96, 28);
    assert!(output.contains("[ Save ]  [ Cancel ]"));
    let save_hint = "(Ctrl + S)";
    let nav_hint = "use Tab, Enter or Shift + Tab to navigate";
    let hint_line = output
        .lines()
        .find(|line| line.contains(save_hint))
        .expect("save hint row");
    let save_hint_start = hint_line.find(save_hint).expect("save hint position");
    let nav_hint_start = hint_line.find(nav_hint).expect("navigation hint position");
    assert!(hint_line[..save_hint_start].ends_with('│'));
    assert!(hint_line[nav_hint_start + nav_hint.len()..].starts_with('│'));
    let save = app
        .hitboxes
        .iter()
        .find(|hitbox| hitbox.action == HitAction::ModalButton(ModalButton::Save))
        .copied()
        .unwrap();
    app.modal
        .as_mut()
        .unwrap()
        .description
        .insert_str("clicked save");
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: save.area.x,
        row: save.area.y,
        modifiers: KeyModifiers::NONE,
    })
    .unwrap();
    assert!(app.modal.is_none());
}

/// A task with a recorded prompt dump and harvested input-provenance exposes the
/// two read-only viewer buttons; activating each opens a `TextView` pager over
/// the matching content and `q` returns to the detail screen. Provenance is not
/// in the thread — the `v` popup is its only home.
#[test]
fn prompt_and_inputs_buttons_open_read_only_viewers() {
    let (dir, mut app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask::titled("Viewer task"))
        .expect("create task");

    // A prompt dump is written per launched session; simulate one launch.
    let session_id = "ses-viewer-1";
    let mut stored = app.ops.get_task(&task.id).unwrap().unwrap();
    stored.session = Some(session_id.to_string());
    app.ops.storage.save_task(&stored).expect("save session");
    std::fs::write(
        dir.path()
            .join(".kanban/logs")
            .join(format!("{session_id}.prompt.txt")),
        "PROMPT-MARKER assembled body\nsecond line\n",
    )
    .expect("write prompt dump");

    // Provenance is referenced from an agent_step exit line and loaded by id.
    ThreadManager::new(dir.path())
        .unwrap()
        .post(
            &task.id,
            crate::core::models::MessageRole::System,
            crate::core::models::MessageKind::AgentStep,
            &format!(
                "■ exit session={session_id} code=0 outcome=Closed → \
                 provenance: .kanban/provenance/{session_id}.yaml"
            ),
            None,
            Vec::new(),
            Some("kanban".to_string()),
        )
        .unwrap();
    crate::core::provenance::write_manifest(
        &app.ops.storage.provenance_dir,
        &crate::core::provenance::InputManifest {
            session_id: session_id.to_string(),
            backend: "claude".to_string(),
            reads: vec!["src/INPUT-MARKER.rs".to_string()],
            generated_at: "2026-07-21T00:00:00".to_string(),
            ..Default::default()
        },
    )
    .expect("write manifest");

    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    app.handle_key(key(KeyCode::Enter)).expect("open detail");
    assert_eq!(app.screen, Screen::Detail);

    let detail = app.detail.as_ref().expect("detail state");
    assert!(detail.has_prompt, "prompt dump should be detected");
    assert!(detail.has_provenance, "provenance should be detected");

    // Wide enough that the action bar fits every button, including the
    // viewers that a narrower terminal drops first.
    let rendered = render_at(&mut app, 140, 28);
    assert!(rendered.contains("Prompt p"), "prompt button missing");
    assert!(rendered.contains("Inputs v"), "inputs button missing");

    // View inputs (provenance).
    app.handle_key(key(KeyCode::Char('v')))
        .expect("view inputs");
    assert_eq!(app.screen, Screen::TextView);
    let view = app.text_view.as_ref().expect("inputs view");
    assert!(view.title.contains("Inputs (provenance)"));
    assert!(view.lines.iter().any(|line| line.contains("INPUT-MARKER")));
    app.handle_key(key(KeyCode::Char('q')))
        .expect("back to detail");
    assert_eq!(app.screen, Screen::Detail);
    assert!(app.text_view.is_none());

    // View prompt.
    app.handle_key(key(KeyCode::Char('p')))
        .expect("view prompt");
    assert_eq!(app.screen, Screen::TextView);
    let view = app.text_view.as_ref().expect("prompt view");
    assert!(view.title.contains("Prompt"));
    assert!(view.lines.iter().any(|line| line.contains("PROMPT-MARKER")));

    insta::assert_snapshot!("prompt_view", render_snapshot(&mut app));

    app.handle_key(key(KeyCode::Esc))
        .expect("esc back to detail");
    assert_eq!(app.screen, Screen::Detail);
}

/// The prompt viewer wraps a line that is wider than the viewport onto the next
/// row instead of running past the right edge, so a token that sits beyond the
/// window width stays visible (matching the detail description panel).
#[test]
fn prompt_viewer_wraps_long_lines() {
    let (dir, mut app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask::titled("Wrapping task"))
        .expect("create task");

    let session_id = "ses-wrap-1";
    let mut stored = app.ops.get_task(&task.id).unwrap().unwrap();
    stored.session = Some(session_id.to_string());
    app.ops.storage.save_task(&stored).expect("save session");
    // A single logical line far wider than the 96-column snapshot viewport, with
    // a unique marker at the very end that only a wrapped render can show.
    let long_line = format!("{}END-WRAP-MARKER\n", "filler ".repeat(40));
    std::fs::write(
        dir.path()
            .join(".kanban/logs")
            .join(format!("{session_id}.prompt.txt")),
        long_line,
    )
    .expect("write prompt dump");

    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    app.handle_key(key(KeyCode::Enter)).expect("open detail");
    app.handle_key(key(KeyCode::Char('p')))
        .expect("view prompt");
    assert_eq!(app.screen, Screen::TextView);

    let rendered = render_snapshot(&mut app);
    assert!(
        rendered.contains("END-WRAP-MARKER"),
        "long line should wrap so its tail stays visible"
    );
}

/// Speedup scrolling in the text pager (the stats/prompt/inputs viewers):
/// plain arrows move one row, Shift+arrows three, Ctrl+arrows ten.
#[test]
fn text_pager_arrow_scroll_steps() {
    let (dir, mut app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask::titled("Scroll task"))
        .expect("create task");

    let session_id = "ses-scroll-1";
    let mut stored = app.ops.get_task(&task.id).unwrap().unwrap();
    stored.session = Some(session_id.to_string());
    app.ops.storage.save_task(&stored).expect("save session");
    let body: String = (0..60).map(|i| format!("line {i}\n")).collect();
    std::fs::write(
        dir.path()
            .join(".kanban/logs")
            .join(format!("{session_id}.prompt.txt")),
        body,
    )
    .expect("write prompt dump");

    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    app.handle_key(key(KeyCode::Enter)).expect("open detail");
    app.handle_key(key(KeyCode::Char('p')))
        .expect("view prompt");
    assert_eq!(app.screen, Screen::TextView);

    let scroll = |app: &App| app.text_view.as_ref().expect("view").scroll;
    app.handle_key(key(KeyCode::Down)).expect("plain down");
    assert_eq!(scroll(&app), 1);
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT))
        .expect("shift down");
    assert_eq!(scroll(&app), 4);
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::CONTROL))
        .expect("ctrl down");
    assert_eq!(scroll(&app), 14);
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::CONTROL))
        .expect("ctrl up");
    assert_eq!(scroll(&app), 4);
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT))
        .expect("shift up");
    assert_eq!(scroll(&app), 1);
    app.handle_key(key(KeyCode::Up)).expect("plain up");
    assert_eq!(scroll(&app), 0);
}

#[test]
fn board_and_thread_arrow_scroll_acceleration() {
    let (dir, mut app) = app_with_board();
    for index in 0..24 {
        app.ops
            .create_task(NewTask::titled(format!("Scroll task {index}")))
            .unwrap();
    }
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    app.clamp_focus();
    let task_id = app.current_task().unwrap().id.clone();
    ThreadManager::new(dir.path())
        .unwrap()
        .post(
            &task_id,
            crate::core::models::MessageRole::Agent,
            crate::core::models::MessageKind::Context,
            &(0..80)
                .map(|i| format!("Thread row {i}\n"))
                .collect::<String>(),
            None,
            Vec::new(),
            Some("agent".to_string()),
        )
        .unwrap();

    for screen in [Screen::Board, Screen::Detail] {
        if screen == Screen::Detail {
            app.handle_key(key(KeyCode::Enter)).unwrap();
        }
        let _ = render_at(&mut app, 96, 20);
        app.handle_key(key(KeyCode::Home)).unwrap();
        let position = |app: &App| match screen {
            Screen::Board => app.focused_card as u16,
            _ => app.detail.as_ref().unwrap().scroll,
        };
        for (code, modifiers, expected) in [
            (KeyCode::Down, KeyModifiers::NONE, 1),
            (KeyCode::Down, KeyModifiers::SHIFT, 4),
            (KeyCode::Down, KeyModifiers::CONTROL, 14),
            (KeyCode::Up, KeyModifiers::CONTROL | KeyModifiers::SHIFT, 4),
            (KeyCode::Up, KeyModifiers::SHIFT, 1),
            (KeyCode::Up, KeyModifiers::CONTROL, 0),
            (KeyCode::Up, KeyModifiers::SHIFT, 0),
        ] {
            app.handle_key(KeyEvent::new(code, modifiers)).unwrap();
            let _ = render_at(&mut app, 96, 20);
            assert_eq!(
                position(&app),
                expected,
                "{screen:?} {code:?} {modifiers:?}"
            );
        }
        app.handle_key(key(KeyCode::End)).unwrap();
        let bottom = position(&app);
        app.handle_key(ctrl_key(KeyCode::Down)).unwrap();
        assert_eq!(position(&app), bottom, "{screen:?} must clamp at the end");
        app.handle_key(key(KeyCode::Home)).unwrap();
    }
}

/// A task with neither a prompt dump nor provenance hides both viewer buttons.
#[test]
fn viewer_buttons_absent_without_prompt_or_provenance() {
    let (_dir, mut app) = app_with_board();
    app.ops
        .create_task(NewTask::titled("Bare task"))
        .expect("create task");
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    app.handle_key(key(KeyCode::Enter)).expect("open detail");

    let detail = app.detail.as_ref().expect("detail state");
    assert!(!detail.has_prompt);
    assert!(!detail.has_provenance);

    let rendered = render_snapshot(&mut app);
    assert!(!rendered.contains("Prompt p"));
    assert!(!rendered.contains("Inputs v"));

    // The keybindings no-op (with a status hint) rather than opening an
    // empty viewer.
    app.handle_key(key(KeyCode::Char('p'))).expect("prompt key");
    assert_eq!(app.screen, Screen::Detail);
    app.handle_key(key(KeyCode::Char('v'))).expect("inputs key");
    assert_eq!(app.screen, Screen::Detail);
}

/// A bracketed paste is one edit in the focused field: tabs and newlines stay
/// as text instead of hopping fields and pressing the focused button.
#[test]
fn bracketed_paste_lands_whole_in_the_focused_dialog_field() {
    let (_dir, mut app) = app_with_board();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    app.modal
        .as_mut()
        .expect("new task modal")
        .focus_field(DialogField::Description);

    app.handle_paste("83\tspeed gen 5\t338ab\n84\tprofit gen 9\t422ab")
        .expect("paste");

    let modal = app.modal.as_ref().expect("modal still open");
    assert_eq!(modal.active_field(), DialogField::Description);
    assert_eq!(
        modal.description.lines(),
        ["83\tspeed gen 5\t338ab", "84\tprofit gen 9\t422ab"]
    );
}

/// The title holds one line, so a pasted block is flattened rather than
/// truncated to whatever fragment followed the last newline.
#[test]
fn paste_into_single_line_field_keeps_every_line() {
    let (_dir, mut app) = app_with_board();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    app.modal
        .as_mut()
        .expect("new task modal")
        .focus_field(DialogField::Title);

    app.handle_paste("first line\r\nsecond line")
        .expect("paste");

    let modal = app.modal.as_ref().expect("modal still open");
    assert_eq!(modal.title.lines(), ["first line second line"]);
}

/// Escape sequences in pasted text never reach the terminal.
#[test]
fn paste_sanitizes_control_sequences() {
    let (_dir, mut app) = app_with_board();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    app.modal
        .as_mut()
        .expect("new task modal")
        .focus_field(DialogField::Description);

    app.handle_paste("safe\u{001b}[31mred").expect("paste");

    let modal = app.modal.as_ref().expect("modal still open");
    assert_eq!(modal.description.lines(), ["safe\u{fffd}[31mred"]);
}

/// Dictation tools such as Handy paste with a synthetic Ctrl+V, which the
/// terminal forwards as a key; the captured clipboard text lands in the field.
#[test]
fn ctrl_v_pastes_clipboard_text_into_focused_field() {
    let (_dir, mut app) = app_with_board();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    app.modal
        .as_mut()
        .expect("new task modal")
        .focus_field(DialogField::Title);

    app.handle_paste_shortcut(ctrl_key(KeyCode::Char('v')), Some("dictated text".into()))
        .expect("paste");
    app.handle_paste_shortcut(
        KeyEvent::new(KeyCode::Insert, KeyModifiers::SHIFT),
        Some(" again".into()),
    )
    .expect("paste");

    let modal = app.modal.as_ref().expect("modal still open");
    assert_eq!(modal.title.lines(), ["dictated text again"]);
}

/// Text on the clipboard wins over the image fallback in Description.
#[test]
fn ctrl_v_pastes_text_into_description() {
    let (_dir, mut app) = app_with_board();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    app.modal
        .as_mut()
        .expect("new task modal")
        .focus_field(DialogField::Description);

    app.handle_paste_shortcut(
        KeyEvent::new(
            KeyCode::Char('V'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        ),
        Some("line one\nline two".into()),
    )
    .expect("paste");

    let modal = app.modal.as_ref().expect("modal still open");
    assert_eq!(modal.description.lines(), ["line one", "line two"]);
}

/// With no text field focused the paste key keeps its board meaning and the
/// clipboard is not typed out as shortcuts.
#[test]
fn ctrl_v_without_a_text_field_is_not_a_paste() {
    let (_dir, mut app) = app_with_board();

    app.handle_paste_shortcut(ctrl_key(KeyCode::Char('v')), Some("nnnq".into()))
        .expect("key");

    assert!(app.modal.is_none());
    assert_eq!(app.screen, Screen::Board);
    assert!(!app.status.contains("Nothing pasted"));
}

/// On the board a paste is dropped instead of being replayed as shortcuts.
#[test]
fn paste_without_a_text_field_is_ignored() {
    let (_dir, mut app) = app_with_board();

    app.handle_paste("nnnq").expect("paste");

    assert!(app.modal.is_none());
    assert_eq!(app.screen, Screen::Board);
    assert!(app.status.contains("Nothing pasted"));
}

/// The answer panel must not submit on Shift/Alt+Enter — those break a line
/// in the custom answer box. Plain Enter submits.
#[test]
fn answer_panel_shift_enter_breaks_a_line_instead_of_submitting() {
    let (_dir, mut app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask::titled("Question holder"))
        .expect("task");
    app.ops
        .ask_question(&task.id, "Which one?", "agent", vec![])
        .expect("ask");
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    app.handle_key(key(KeyCode::Enter)).expect("open detail");
    app.handle_key(key(KeyCode::Tab)).expect("focus answer");
    assert_eq!(
        app.detail.as_ref().expect("detail state").focus,
        DetailFocus::Answer
    );

    app.handle_key(key(KeyCode::Char('o'))).expect("type");
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT))
        .expect("shift newline");
    app.handle_key(key(KeyCode::Char('k'))).expect("type");
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT))
        .expect("alt newline");
    app.handle_key(key(KeyCode::Char('9'))).expect("type");
    let detail = app.detail.as_ref().expect("detail state");
    assert_eq!(detail.answer_input.lines(), ["o", "k", "9"]);
    assert!(
        app.ops.get_task(&task.id).unwrap().unwrap().has_questions,
        "Shift/Alt+Enter must not submit the answer"
    );

    // Plain Enter submits the custom answer and clears the question.
    app.handle_key(key(KeyCode::Enter)).expect("submit");
    assert!(
        !app.ops.get_task(&task.id).unwrap().unwrap().has_questions,
        "plain Enter must submit"
    );
}

/// The review editor takes the same newline keys as the dialogs: Shift+Enter
/// and Alt+Enter both break a line (plain Enter already does).
#[test]
fn review_editor_shift_and_alt_enter_break_lines() {
    let (_dir, mut app) = app_with_board();
    let task = app.ops.create_task(NewTask::titled("Edit review")).unwrap();
    app.ops.set_review_edits(&task.id, "abcdef").unwrap();
    app.ops.move_task(&task.id, "review", false).unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    app.focused_column = review_column(&app);
    app.focused_card = 0;
    app.handle_key(key(KeyCode::Enter)).unwrap();
    assert_eq!(
        app.detail.as_ref().expect("detail").focus,
        DetailFocus::Thread
    );
    app.handle_key(key(KeyCode::Tab)).expect("focus editor");
    app.handle_key(key(KeyCode::End)).expect("cursor to end");

    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT))
        .expect("shift newline");
    app.handle_key(key(KeyCode::Char('s'))).expect("type");
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT))
        .expect("alt newline");
    app.handle_key(key(KeyCode::Char('a'))).expect("type");
    assert_eq!(
        app.detail
            .as_ref()
            .expect("detail")
            .review_edits
            .lines()
            .join("\n"),
        "abcdef\ns\na"
    );
}

/// In the detail answer panel ←/→ move the custom-answer caret; switching
/// questions happens through the explicit prev/next buttons only.
#[test]
fn detail_answer_arrows_edit_text_and_buttons_switch_questions() {
    let (_dir, mut app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask::titled("Two questions"))
        .expect("task");
    app.ops
        .ask_question(&task.id, "First?", "agent", vec!["one".to_string()])
        .expect("first question");
    app.ops
        .ask_question(
            &task.id,
            "Second?",
            "agent",
            vec!["alpha".to_string(), "beta".to_string()],
        )
        .expect("second question");
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    app.handle_key(key(KeyCode::Enter)).expect("open detail");
    app.handle_key(key(KeyCode::Tab)).expect("focus answer");
    assert_eq!(
        app.detail.as_ref().expect("detail state").focus,
        DetailFocus::Answer
    );

    for character in "hello world".chars() {
        app.handle_key(key(KeyCode::Char(character)))
            .expect("type answer");
    }
    app.handle_key(key(KeyCode::Left)).expect("left");
    app.handle_key(key(KeyCode::Left)).expect("left");
    let detail = app.detail.as_ref().expect("detail state");
    assert_eq!(detail.answer_input.lines(), ["hello world"]);
    let cursor = detail.answer_input.cursor();
    assert_eq!((cursor.0, cursor.1), (0, 9), "← moves the answer caret");
    assert_eq!(detail.question_index, 0, "← must not switch questions");
    assert_eq!(detail.variant_selected, 0);
    app.handle_key(key(KeyCode::Home)).expect("home");
    let cursor = app
        .detail
        .as_ref()
        .expect("detail state")
        .answer_input
        .cursor();
    assert_eq!((cursor.0, cursor.1), (0, 0));
    assert_eq!(app.detail.as_ref().expect("detail state").question_index, 0);

    // Only "next question >" is offered on the first question, and clicking
    // it swaps to the second question with a fresh answer draft.
    let _ = render_snapshot(&mut app);
    assert!(
        !app.hitboxes
            .iter()
            .any(|hitbox| hitbox.action == HitAction::DetailPrevQuestion),
        "previous is disabled on the first question"
    );
    let next = app
        .hitboxes
        .iter()
        .find(|hitbox| hitbox.action == HitAction::DetailNextQuestion)
        .copied()
        .expect("next question button");
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: next.area.x,
        row: next.area.y,
        modifiers: KeyModifiers::NONE,
    })
    .expect("click next question");
    let detail = app.detail.as_ref().expect("detail state");
    assert_eq!(detail.question_index, 1);
    assert!(detail.answer_input.lines()[0].is_empty(), "draft resets");
    assert_eq!(detail.variant_selected, 0);

    // On the last question only "< previous question" remains.
    let _ = render_snapshot(&mut app);
    assert!(
        !app.hitboxes
            .iter()
            .any(|hitbox| hitbox.action == HitAction::DetailNextQuestion),
        "next is disabled on the last question"
    );
    let prev = app
        .hitboxes
        .iter()
        .find(|hitbox| hitbox.action == HitAction::DetailPrevQuestion)
        .copied()
        .expect("previous question button");
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: prev.area.x,
        row: prev.area.y,
        modifiers: KeyModifiers::NONE,
    })
    .expect("click previous question");
    assert_eq!(app.detail.as_ref().expect("detail state").question_index, 0);
}

/// The description title names Enter as the newline key so a terminal that
/// cannot report Shift+Enter still documents a working chord.
#[test]
fn description_title_names_enter_as_newline() {
    let (_dir, mut app) = app_with_board();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    let full = render_at(&mut app, 120, 30);
    assert!(full.contains("Enter newline"), "{full}");
}

/// Only a tmux server that reports extended keys in CSI-u form may be asked
/// for modifyOtherKeys: the xterm format it would otherwise use is not
/// parseable here and would swallow every modified key.
#[test]
fn tmux_option_scan_requires_csi_u_extended_keys() {
    assert!(super::tmux_reports_csi_u(
        "escape-time 10\nextended-keys on\nextended-keys-format csi-u\n"
    ));
    assert!(super::tmux_reports_csi_u(
        "extended-keys always\nextended-keys-format csi-u"
    ));
    assert!(!super::tmux_reports_csi_u(
        "extended-keys off\nextended-keys-format csi-u\n"
    ));
    assert!(!super::tmux_reports_csi_u(
        "extended-keys on\nextended-keys-format xterm\n"
    ));
    assert!(
        !super::tmux_reports_csi_u("escape-time 10\n"),
        "options missing entirely"
    );
}

/// The detail answer box takes pasted text on the current line.
#[test]
fn paste_fills_the_detail_answer_box() {
    let (_dir, mut app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask::titled("Question holder"))
        .expect("create task");
    app.ops
        .ask_question(&task.id, "Which one?", "agent", vec![])
        .expect("ask");
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    app.handle_key(key(KeyCode::Enter)).expect("open detail");
    app.handle_key(key(KeyCode::Tab)).expect("focus answer");
    assert_eq!(
        app.detail.as_ref().expect("detail state").focus,
        DetailFocus::Answer
    );

    app.handle_paste("use\nthe second one").expect("paste");

    let detail = app.detail.as_ref().expect("detail state");
    assert_eq!(detail.answer_input.lines(), ["use the second one"]);
}

fn write_task_file(root: &std::path::Path, status: &str, id: &str) {
    let dir = root.join(".kanban/tasks").join(status);
    std::fs::create_dir_all(&dir).expect("task status dir");
    std::fs::write(
        dir.join(format!("{id}.md")),
        format!("---\nid: {id}\ntitle: {id}\nstatus: {status}\n---\n"),
    )
    .expect("task file");
}

/// Like [`write_task_file`] but with extra frontmatter lines, so a task can
/// carry `review_unseen: true` or `has_questions: true` for the projects-list
/// flags scan.
fn write_task_file_with_flags(root: &std::path::Path, status: &str, id: &str, extra: &str) {
    let dir = root.join(".kanban/tasks").join(status);
    std::fs::create_dir_all(&dir).expect("task status dir");
    std::fs::write(
        dir.join(format!("{id}.md")),
        format!("---\nid: {id}\ntitle: {id}\nstatus: {status}\n{extra}---\n"),
    )
    .expect("task file");
}

/// Stamp a project's `created_at` so list ordering by age is deterministic.
fn set_project_created_at(data_root: &std::path::Path, stamp: &str) {
    let file = data_root.join("project.yaml");
    let raw = std::fs::read_to_string(&file).expect("project.yaml");
    let updated = raw
        .lines()
        .map(|line| {
            if line.starts_with("created_at:") {
                format!("created_at: '{stamp}'")
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&file, format!("{updated}\n")).expect("rewrite project.yaml");
}

/// Stamp a project's `last_opened_at` so the smart sort's recency stage is
/// deterministic (it mirrors the visible "Last opened" column). A project
/// never opened has no `last_opened_at:` line at all, so insert one then.
fn set_project_last_opened_at(data_root: &std::path::Path, stamp: &str) {
    let file = data_root.join("project.yaml");
    let raw = std::fs::read_to_string(&file).expect("project.yaml");
    let mut replaced = false;
    let mut lines: Vec<String> = raw
        .lines()
        .map(|line| {
            if line.starts_with("last_opened_at:") {
                replaced = true;
                format!("last_opened_at: '{stamp}'")
            } else {
                line.to_string()
            }
        })
        .collect();
    if !replaced {
        lines.push(format!("last_opened_at: '{stamp}'"));
    }
    std::fs::write(&file, format!("{}\n", lines.join("\n"))).expect("rewrite project.yaml");
}

/// A live session file, so the row's Agents count (`▶N`) is nonzero.
fn write_active_session(data_root: &std::path::Path, id: &str) {
    let dir = data_root.join(".kanban/sessions");
    std::fs::create_dir_all(&dir).expect("sessions dir");
    std::fs::write(
        dir.join(format!("{id}.yaml")),
        format!(
            "id: {id}\ntask_id: TASK-001\nstarted_at: '2026-08-17T10:00:00'\nstatus: active\nlast_seen: '2026-08-17T10:00:00'\n"
        ),
    )
    .expect("session file");
}

fn loaded_projects_at(
    store: ProjectStore,
    return_project: Option<crate::core::project::Project>,
    create_cwd: Option<std::path::PathBuf>,
) -> crate::core::error::Result<App> {
    let mut app = App::projects_at(store, return_project, create_cwd.clone())?;
    app.reload_if_changed()?;
    app.create_cwd = create_cwd;
    app.project_selected = 0;
    Ok(app)
}

fn projects_app(
    work: &std::path::Path,
    create_cwd: Option<std::path::PathBuf>,
) -> (tempfile::TempDir, App) {
    let store_dir = tempfile::tempdir().expect("store");
    std::fs::create_dir_all(work).expect("work dir");
    let store = ProjectStore::at(store_dir.path());
    let added = store.add(work, Some("Demo Board")).expect("add project");
    write_task_file(&added.project.data_root, "todo", "TASK-001");
    write_task_file(&added.project.data_root, "in_progress", "TASK-002");
    let app = loaded_projects_at(store, None, create_cwd).expect("projects app");
    (store_dir, app)
}

/// A projects screen opened from a board (via `P`), so a return project
/// lies behind the list.
fn projects_app_with_return(work: &std::path::Path) -> (tempfile::TempDir, App) {
    let store_dir = tempfile::tempdir().expect("store");
    std::fs::create_dir_all(work).expect("work dir");
    let store = ProjectStore::at(store_dir.path());
    let added = store.add(work, Some("Demo Board")).expect("add project");
    let app = loaded_projects_at(store, Some(added.project.clone()), None).expect("projects app");
    (store_dir, app)
}

#[test]
fn projects_list_opens_on_the_project_exited_from() {
    let store_dir = tempfile::tempdir().expect("store");
    let work_beta = tempfile::tempdir().expect("work beta");
    let work_alpha = tempfile::tempdir().expect("work alpha");
    let store = ProjectStore::at(store_dir.path());
    let beta = store
        .add(work_beta.path(), Some("Beta Board"))
        .expect("add beta")
        .project;
    let alpha = store
        .add(work_alpha.path(), Some("Alpha Board"))
        .expect("add alpha")
        .project;
    // Exited from the Beta board (Esc, ← from To Do, P): the list opens with
    // the cursor on Beta even though Alpha sorts first by name.
    let app = App::projects_at(store, Some(beta.clone()), None).expect("projects app");
    assert!(matches!(
        &app.visible_project_items()[app.project_selected],
        super::projects::ProjectListItem::Project(row) if row.project.id == beta.id
    ));
    // Fresh entry with no board behind the list: the cursor stays on the
    // first visible row instead.
    let store = ProjectStore::at(store_dir.path());
    let app = App::projects_at(store, None, None).expect("projects app");
    assert_eq!(app.project_selected, 0);
    assert!(matches!(
        &app.visible_project_items()[0],
        super::projects::ProjectListItem::Project(row) if row.project.id == alpha.id
    ));
}

#[test]
fn projects_screen_ticks_retry_deadlines_on_registered_boards() {
    let store_dir = tempfile::tempdir().expect("store");
    let work = tempfile::tempdir().expect("work");
    let store = ProjectStore::at(store_dir.path());
    let project = store
        .add(work.path(), Some("Background Board"))
        .expect("add project")
        .project;
    Storage::new(&project.data_root)
        .init_board()
        .expect("init board");
    std::fs::write(
        project.data_root.join(".kanban/config.yaml"),
        "notifications:\n  enabled: false\nauto_launch:\n  enabled: true\norchestration:\n  queue_enabled: true\n  max_running_total: 1\n  auto_restart:\n    enabled: true\n    delays_minutes: [1]\nagents:\n  opencode:\n    command: /nonexistent/opencode-disabled-for-tests\n",
    )
    .expect("queue config");

    let ops = Operations::for_project(&project);
    let occupier = ops
        .create_task(NewTask::titled("Occupy the only slot"))
        .expect("occupier");
    let mut occupier = ops.get_task(&occupier.id).unwrap().unwrap();
    occupier.status = TaskStatus::InProgress;
    occupier.run_phase = Some(RunPhase::Execute);
    occupier.session = Some("ses-occupier".to_string());
    ops.storage.save_task(&occupier).expect("save occupier");
    SessionManager::new(&project.data_root)
        .link_named_session(&occupier.id, "ses-occupier", "Occupier")
        .expect("occupier session");

    let retry = ops
        .create_task(NewTask::titled("Retry while another board is visible"))
        .expect("retry task");
    let mut retry = ops.get_task(&retry.id).unwrap().unwrap();
    retry.status = TaskStatus::InProgress;
    retry.run_phase = Some(RunPhase::Queued);
    retry.restart_at = Some(crate::core::timefmt::now() - chrono::Duration::minutes(1));
    ops.storage.save_task(&retry).expect("save retry task");

    let mut app = loaded_projects_at(store, None, None).expect("projects app");
    app.tick().expect("global TUI tick");

    let retried = ops.get_task(&retry.id).unwrap().unwrap();
    assert_eq!(retried.crash_restarts, 1);
    assert_eq!(retried.restart_at, None);
    assert_eq!(retried.run_phase, Some(RunPhase::Queued));
    assert!(
        retried.session.is_none(),
        "the occupied slot keeps the retry queued"
    );
}

#[test]
fn projects_screen_lists_rows_and_create_cwd() {
    let work = std::path::PathBuf::from("/tmp/k4ai-snap-work");
    let cwd = std::path::PathBuf::from("/tmp/k4ai-snap-cwd");
    let _ = std::fs::remove_dir_all(&work);
    let _ = std::fs::remove_dir_all(&cwd);
    std::fs::create_dir_all(&cwd).expect("cwd");
    let (_store, mut app) = projects_app(&work, Some(cwd.clone()));
    assert_eq!(app.screen, Screen::Projects);
    assert_eq!(app.visible_project_items().len(), 2);
    let rendered = render_snapshot(&mut app);
    assert!(rendered.contains("Demo Board"), "{rendered}");
    assert!(rendered.contains("Create project for"), "{rendered}");
    assert!(
        rendered.contains("To Do  Doing  Review  Done"),
        "{rendered}"
    );
    insta::assert_snapshot!("projects_list", rendered);
    let _ = std::fs::remove_dir_all(&work);
    let _ = std::fs::remove_dir_all(&cwd);
}

/// Column of `needle` in `line`, counted in characters so a row can be
/// compared against the header line it sits under.
fn column_of(line: &str, needle: &str) -> usize {
    let byte = line
        .find(needle)
        .unwrap_or_else(|| panic!("missing {needle} in: {line}"));
    line[..byte].chars().count()
}

/// The character the row shows in the last column of a right-aligned header.
fn cell_under(header: &str, row: &str, label: &str) -> char {
    let end = column_of(header, label) + label.chars().count();
    row.chars()
        .nth(end - 1)
        .unwrap_or_else(|| panic!("row is shorter than the {label} column: {row}"))
}

#[test]
fn projects_table_keeps_its_columns_across_mixed_rows() {
    let store_dir = tempfile::tempdir().expect("store");
    let store = ProjectStore::at(store_dir.path());
    let root = std::path::PathBuf::from("/tmp/k4ai-table");
    let _ = std::fs::remove_dir_all(&root);

    // A busy board: two unreviewed tasks, an open question and a live agent.
    let busy = root.join("busy-service");
    std::fs::create_dir_all(&busy).expect("work dir");
    let added = store.add(&busy, Some("Busy Service")).expect("add busy");
    for id in ["TASK-001", "TASK-002", "TASK-003"] {
        write_task_file(&added.project.data_root, "done", id);
    }
    let review = added.project.data_root.join(".kanban/tasks/review");
    std::fs::create_dir_all(&review).expect("review dir");
    std::fs::write(
        review.join("TASK-004.md"),
        "---\nid: TASK-004\ntitle: TASK-004\nstatus: review\nreview_unseen: true\n---\n",
    )
    .expect("unseen review");
    let in_progress = added.project.data_root.join(".kanban/tasks/in_progress");
    std::fs::create_dir_all(&in_progress).expect("in_progress dir");
    std::fs::write(
        in_progress.join("TASK-005.md"),
        "---\nid: TASK-005\ntitle: TASK-005\nstatus: in_progress\nhas_questions: true\n---\n",
    )
    .expect("questioned task");
    std::fs::create_dir_all(added.project.data_root.join(".kanban/sessions")).expect("sessions");
    std::fs::write(
        added.project.data_root.join(".kanban/sessions/ses-a.yaml"),
        "id: ses-a\ntask_id: TASK-005\nstatus: active\nstarted_at: '2026-08-14T11:00:00'\nlast_seen: '2026-08-14T11:00:00'\n",
    )
    .expect("session");

    // A quiet board, and one whose folder was deleted after registration.
    let quiet = root.join("quiet");
    std::fs::create_dir_all(&quiet).expect("work dir");
    store.add(&quiet, Some("Quiet")).expect("add quiet");
    let gone = root.join("moved-away");
    std::fs::create_dir_all(&gone).expect("work dir");
    store
        .add(&gone, Some("A very long project name that will not fit"))
        .expect("add gone");
    std::fs::remove_dir_all(&gone).expect("drop work dir");

    let mut app = loaded_projects_at(store, None, None).expect("projects app");
    app.project_selected = 1;
    let rendered = render_at(&mut app, 100, 20);
    insta::assert_snapshot!("projects_table", rendered);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn projects_table_drops_trailing_columns_on_a_narrow_terminal() {
    let work = std::path::PathBuf::from("/tmp/k4ai-narrow-work");
    let _ = std::fs::remove_dir_all(&work);
    let (_store, mut app) = projects_app(&work, None);

    let wide = rendered_lines(&mut app, 100, 12).join("\n");
    assert!(
        wide.contains("Last opened") && wide.contains("Agents"),
        "{wide}"
    );

    let narrow = rendered_lines(&mut app, 70, 12).join("\n");
    assert!(narrow.contains("To Do"), "counts stay: {narrow}");
    assert!(
        narrow.contains("Agents"),
        "agents still fit at 70: {narrow}"
    );
    assert!(!narrow.contains("Last opened"), "{narrow}");

    let tiny = rendered_lines(&mut app, 50, 12).join("\n");
    assert!(tiny.contains("To Do") && tiny.contains("Done"), "{tiny}");
    assert!(!tiny.contains("Agents"), "{tiny}");
    assert!(tiny.contains("Demo Board"), "{tiny}");

    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn mouse_move_preselects_a_project_row_without_taking_the_selection() {
    let store_dir = tempfile::tempdir().expect("store");
    let store = ProjectStore::at(store_dir.path());
    let root = tempfile::tempdir().expect("work root");
    for index in 1..=2 {
        let work = root.path().join(format!("p{index:02}"));
        std::fs::create_dir_all(&work).expect("work dir");
        store
            .add(&work, Some(&format!("Project {index:02}")))
            .expect("add project");
    }
    let mut app = loaded_projects_at(store, None, None).expect("projects app");
    let _ = render_at(&mut app, 100, 16);

    let hovered_row = app
        .hitboxes
        .iter()
        .find(|hitbox| hitbox.action == HitAction::FocusProject { index: 1 })
        .copied()
        .expect("second project hitbox")
        .area;
    let selected_row = app
        .hitboxes
        .iter()
        .find(|hitbox| hitbox.action == HitAction::FocusProject { index: 0 })
        .copied()
        .expect("first project hitbox")
        .area;
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: hovered_row.x + 1,
        row: hovered_row.y,
        modifiers: KeyModifiers::NONE,
    })
    .expect("hover project row");

    assert!(app.is_hovered(HitAction::FocusProject { index: 1 }));
    // Preselection paints a row, it does not move the keyboard selection.
    assert_eq!(app.project_selected, 0);
    let hover_style = style_at(&mut app, 100, 16, hovered_row.x, hovered_row.y);
    let selected_style = style_at(&mut app, 100, 16, selected_row.x, selected_row.y);
    assert_eq!(hover_style.bg, Some(app.theme.hover));
    assert_eq!(selected_style.bg, Some(app.theme.border));
    assert_ne!(app.theme.hover, app.theme.border);
    assert_ne!(app.theme.hover, app.theme.bg);
}

/// The `o` hotkey hands the selected project's work folder to the
/// configured file manager, with the folder appended to the command.
#[test]
fn the_open_folder_button_hands_the_work_folder_to_the_file_manager() {
    let store_dir = tempfile::tempdir().expect("store");
    let root = tempfile::tempdir().expect("work root");
    let work = root.path().join("opened");
    std::fs::create_dir_all(&work).expect("work dir");
    let marker = root.path().join("marker");
    let store = ProjectStore::at(store_dir.path());
    store.add(&work, Some("Opened")).expect("add project");
    // A stand-in for the desktop opener: it records the path it was handed
    // instead of putting a window on the developer's screen.
    let mut config = store.load_global_config().expect("global config");
    config.tui.insert(
        serde_yaml_ng::Value::String("file_manager".to_string()),
        serde_yaml_ng::Value::String(format!("sh -c 'printf %s \"$0\" > {}'", marker.display())),
    );
    store.save_global_config(&config).expect("save config");

    let mut app =
        loaded_projects_at(ProjectStore::at(store_dir.path()), None, None).expect("projects app");
    let rendered = render_at(&mut app, 120, 16);
    assert!(rendered.contains("o folder"), "{rendered}");
    // The status bar is informational: the hint is not itself clickable.
    assert!(
        !app.hitboxes
            .iter()
            .any(|hitbox| hitbox.action == HitAction::Action(UiAction::OpenProjectFolder))
    );

    app.handle_key(key(KeyCode::Char('o')))
        .expect("press open-folder");
    assert!(
        app.status.starts_with("Opened "),
        "unexpected status: {}",
        app.status
    );

    // The opener is spawned detached, so wait for the path it recorded.
    let mut recorded = None;
    for _ in 0..200 {
        if let Ok(content) = std::fs::read_to_string(&marker) {
            recorded = Some(content);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(recorded.as_deref(), Some(work.to_string_lossy().as_ref()));
}

/// `o` on the board does what it does on the projects list, for the board
/// that is open: its work folder goes to the desktop file manager.
#[test]
fn o_on_the_board_opens_the_open_projects_folder() {
    let (dir, mut app) = app_with_board();
    let store_dir = tempfile::tempdir().expect("store");
    let marker = store_dir.path().join("marker");
    let store = ProjectStore::at(store_dir.path());
    let mut config = store.load_global_config().expect("global config");
    config.tui.insert(
        serde_yaml_ng::Value::String("file_manager".to_string()),
        serde_yaml_ng::Value::String(format!("sh -c 'printf %s \"$0\" > {}'", marker.display())),
    );
    store.save_global_config(&config).expect("save config");
    app.set_project_store(store);

    let rendered = render_at(&mut app, 200, 16);
    assert!(rendered.contains("o folder"), "{rendered}");

    app.handle_key(key(KeyCode::Char('o')))
        .expect("press open-folder");
    assert!(
        app.status.starts_with("Opened "),
        "unexpected status: {}",
        app.status
    );
    let mut recorded = None;
    for _ in 0..200 {
        if let Ok(content) = std::fs::read_to_string(&marker) {
            recorded = Some(content);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(
        recorded.as_deref(),
        Some(dir.path().to_string_lossy().as_ref())
    );
}

/// Review opens on the thread, and `o` there hands the agent's pinned result
/// to the file manager instead of starting to type review edits. Without a
/// pin `o` keeps typing into the editor.
#[test]
fn o_in_review_detail_opens_the_pinned_result() {
    let (dir, mut app) = app_with_board();
    app.settings.detail_header_expanded = true;
    let store_dir = tempfile::tempdir().expect("store");
    let marker = store_dir.path().join("marker");
    let store = ProjectStore::at(store_dir.path());
    let mut config = store.load_global_config().expect("global config");
    config.tui.insert(
        serde_yaml_ng::Value::String("file_manager".to_string()),
        serde_yaml_ng::Value::String(format!("sh -c 'printf %s \"$0\" > {}'", marker.display())),
    );
    store.save_global_config(&config).expect("save config");
    app.set_project_store(store);

    let plain = app.ops.create_task(NewTask::titled("No result")).unwrap();
    app.ops.move_task(&plain.id, "review", false).unwrap();
    let task = app.ops.create_task(NewTask::titled("Report")).unwrap();
    let reports = dir.path().join("reports");
    std::fs::create_dir_all(&reports).unwrap();
    std::fs::write(reports.join("summary.md"), "# Summary\n").unwrap();
    app.ops
        .set_result_path(&task.id, Some(&reports.join("summary.md")))
        .unwrap();
    app.ops.move_task(&task.id, "review", false).unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    app.focused_column = review_column(&app);

    let card_of = |app: &App, id: &str| {
        app.visible_tasks_for_column(app.focused_column)
            .iter()
            .position(|task| task.id == id)
            .unwrap()
    };
    app.focused_card = card_of(&app, &plain.id);
    app.handle_key(key(KeyCode::Enter)).unwrap();
    app.handle_key(key(KeyCode::Char('o'))).unwrap();
    assert_eq!(
        app.detail.as_ref().unwrap().review_edits.lines().join("\n"),
        "o"
    );
    app.handle_key(key(KeyCode::Esc)).unwrap();
    app.handle_key(key(KeyCode::Esc)).unwrap();
    assert_eq!(app.screen, Screen::Board);

    app.focused_card = card_of(&app, &task.id);
    app.handle_key(key(KeyCode::Enter)).unwrap();
    assert_eq!(app.detail.as_ref().unwrap().focus, DetailFocus::Thread);
    let rendered = render_at(&mut app, 200, 30);
    assert!(rendered.contains("Result: "), "{rendered}");
    assert!(rendered.contains("o result"), "{rendered}");

    app.handle_key(key(KeyCode::Char('o'))).unwrap();
    assert!(
        app.status.starts_with("Opened "),
        "unexpected status: {}",
        app.status
    );
    assert!(app.detail.as_ref().unwrap().review_edits.is_empty());
    let mut recorded = None;
    for _ in 0..200 {
        if let Ok(content) = std::fs::read_to_string(&marker) {
            recorded = Some(content);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    // A pinned file opens the folder that holds it.
    assert_eq!(
        recorded.map(std::path::PathBuf::from),
        Some(app.ops.work_path().join("reports"))
    );
}

#[test]
fn opening_a_missing_project_folder_reports_it_instead_of_launching() {
    let store_dir = tempfile::tempdir().expect("store");
    let root = tempfile::tempdir().expect("work root");
    let work = root.path().join("gone");
    std::fs::create_dir_all(&work).expect("work dir");
    let store = ProjectStore::at(store_dir.path());
    store.add(&work, Some("Gone")).expect("add project");
    std::fs::remove_dir_all(&work).expect("remove work dir");

    let mut app = loaded_projects_at(store, None, None).expect("projects app");
    app.handle_key(key(KeyCode::Char('o'))).expect("press o");
    assert!(
        app.status.contains("Folder is missing"),
        "unexpected status: {}",
        app.status
    );
}

#[test]
fn projects_list_scrolls_the_selection_into_view_and_keeps_hitboxes_on_it() {
    let store_dir = tempfile::tempdir().expect("store");
    let store = ProjectStore::at(store_dir.path());
    let root = tempfile::tempdir().expect("work root");
    for index in 1..=10 {
        let work = root.path().join(format!("p{index:02}"));
        std::fs::create_dir_all(&work).expect("work dir");
        store
            .add(&work, Some(&format!("Project {index:02}")))
            .expect("add project");
    }
    let mut app = loaded_projects_at(store, None, None).expect("projects app");

    let top = rendered_lines(&mut app, 100, 16).join("\n");
    assert!(top.contains("Project 01"), "{top}");
    assert!(!top.contains("Project 10"), "{top}");

    for _ in 0..9 {
        app.handle_key(key(KeyCode::Down)).expect("down");
    }
    let lines = rendered_lines(&mut app, 100, 16);
    let scrolled = lines.join("\n");
    assert!(scrolled.contains("Project 10"), "{scrolled}");
    assert!(!scrolled.contains("Project 01"), "{scrolled}");

    // Every row the mouse can hit sits on the project it claims to be.
    let items = app.visible_project_items();
    let hits = app
        .hitboxes
        .iter()
        .filter_map(|hitbox| match hitbox.action {
            HitAction::FocusProject { index } => Some((index, hitbox.area.y)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(!hits.is_empty(), "{scrolled}");
    for (index, y) in hits {
        let super::projects::ProjectListItem::Project(row) = &items[index] else {
            panic!("hitbox {index} is not a project row");
        };
        assert!(
            lines[y as usize].contains(&row.display_name),
            "hitbox for {} is on the wrong line: {}",
            row.display_name,
            lines[y as usize]
        );
    }
}

/// Register `work` under its folder name and give the board a settings name.
fn project_with_board_name(
    store_dir: &std::path::Path,
    work: &std::path::Path,
    board_name: &str,
) -> ProjectStore {
    std::fs::create_dir_all(work).expect("work dir");
    let store = ProjectStore::at(store_dir);
    let added = store.add(work, None).expect("add project");
    let kanban = added.project.data_root.join(".kanban");
    std::fs::create_dir_all(&kanban).expect("kanban dir");
    std::fs::write(
        kanban.join("config.yaml"),
        format!("tui:\n  name: {board_name}\n  theme: textual-dark\n"),
    )
    .expect("board config");
    store
}

#[test]
fn projects_list_names_a_project_from_its_board_settings() {
    let store_dir = tempfile::tempdir().expect("store");
    let work = tempfile::tempdir().expect("work");
    let store = project_with_board_name(store_dir.path(), work.path(), "Ledger");
    let mut app = loaded_projects_at(store, None, None).expect("projects app");

    let folder = work
        .path()
        .file_name()
        .and_then(|name| name.to_str())
        .expect("folder name");
    assert_eq!(
        app.projects[0].project.name, folder,
        "registry keeps the folder name"
    );
    assert_eq!(app.projects[0].display_name, "Ledger");

    let rendered = render_at(&mut app, 96, 12);
    assert!(rendered.contains("Ledger"), "{rendered}");
}

#[test]
fn renaming_a_project_also_renames_it_in_the_board_settings() {
    let store_dir = tempfile::tempdir().expect("store");
    let work = tempfile::tempdir().expect("work");
    let store = project_with_board_name(store_dir.path(), work.path(), "Ledger");
    let mut app = loaded_projects_at(store, None, None).expect("projects app");

    app.handle_key(key(KeyCode::Char('r'))).expect("rename");
    let modal = app.modal.as_mut().expect("rename modal");
    assert_eq!(
        modal.title_text(),
        "Ledger",
        "the dialog offers the shown name"
    );
    *modal.title = TextArea::new(vec!["Ledger Book".to_string()]);
    app.handle_key(key(KeyCode::Tab)).expect("focus save");
    app.handle_key(key(KeyCode::Enter)).expect("save rename");
    assert!(app.modal.is_none(), "{}", app.status);

    assert_eq!(app.projects[0].display_name, "Ledger Book");
    assert_eq!(app.projects[0].project.name, "Ledger Book");
    let config = std::fs::read_to_string(
        app.projects[0]
            .project
            .data_root
            .join(".kanban/config.yaml"),
    )
    .expect("board config");
    assert!(config.contains("name: Ledger Book"), "{config}");
    // A rename has no business adding keys the board never had.
    assert!(!config.contains("auto_launch"), "{config}");
}

#[test]
fn project_row_lines_its_counts_up_under_the_column_headers() {
    let work = std::path::PathBuf::from("/tmp/k4ai-status-work");
    let _ = std::fs::remove_dir_all(&work);
    let (_store, mut app) = projects_app(&work, None);
    let lines = rendered_lines(&mut app, 96, 12);
    let row_at = lines
        .iter()
        .position(|line| line.contains("Demo Board"))
        .unwrap_or_else(|| panic!("missing project row: {lines:?}"));
    let header = lines
        .iter()
        .find(|line| line.contains("To Do"))
        .unwrap_or_else(|| panic!("missing table header: {lines:?}"));
    let row = &lines[row_at];

    assert_eq!(cell_under(header, row, "To Do"), '1');
    assert_eq!(cell_under(header, row, "Doing"), '1');
    assert_eq!(cell_under(header, row, "Review"), '0');
    assert_eq!(cell_under(header, row, "Done"), '0');
    assert!(
        column_of(row, "Demo Board") < column_of(header, "To Do"),
        "the name column comes first, got: {row}"
    );

    // The folder sits on the row's second line, under the name.
    let folder = &lines[row_at + 1];
    assert_eq!(
        column_of(folder, "/tmp/k4ai-status-work"),
        column_of(row, "Demo Board"),
        "the folder should start in the name column, got: {folder}"
    );
    assert_eq!(
        column_of(header, "Project"),
        column_of(row, "Demo Board"),
        "the name should start under its header, got: {row}"
    );
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn project_row_places_running_and_unreviewed_status_next_to_the_name() {
    let work = std::path::PathBuf::from("/tmp/k4ai-status-run");
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).expect("work dir");
    let store_dir = tempfile::tempdir().expect("store");
    let store = ProjectStore::at(store_dir.path());
    let added = store.add(&work, Some("Demo Board")).expect("add project");
    write_task_file(&added.project.data_root, "todo", "TASK-001");
    write_task_file(&added.project.data_root, "in_progress", "TASK-002");
    let review_dir = added.project.data_root.join(".kanban/tasks/review");
    std::fs::create_dir_all(&review_dir).expect("review dir");
    std::fs::write(
        review_dir.join("TASK-003.md"),
        "---\nid: TASK-003\ntitle: TASK-003\nstatus: review\nreview_unseen: true\n---\n",
    )
    .expect("unseen review");
    std::fs::create_dir_all(added.project.data_root.join(".kanban/sessions")).expect("sessions");
    std::fs::write(
        added
            .project
            .data_root
            .join(".kanban/sessions/ses-test.yaml"),
        "id: ses-test\ntask_id: TASK-002\nstatus: active\nstarted_at: '2026-08-14T11:00:00'\nlast_seen: '2026-08-14T11:00:00'\n",
    )
    .expect("session");
    let mut app = loaded_projects_at(store, None, None).expect("projects app");
    let lines = rendered_lines(&mut app, 96, 12);
    let row_at = lines
        .iter()
        .position(|line| line.contains("Demo Board"))
        .unwrap_or_else(|| panic!("missing project row: {lines:?}"));
    let header = lines
        .iter()
        .find(|line| line.contains("To Do"))
        .unwrap_or_else(|| panic!("missing table header: {lines:?}"));
    let row = &lines[row_at];

    let name_at = column_of(row, "Demo Board");
    let unseen_at = row.chars().position(|ch| ch == '●').expect("unreviewed");
    let running_at = row.chars().position(|ch| ch == '▶').expect("running");
    assert!(
        unseen_at < name_at && name_at < column_of(header, "To Do") && running_at > name_at,
        "unreviewed work marks the row and running agents sit in their own column, got: {row}"
    );
    assert_eq!(cell_under(header, row, "Review"), '1');
    assert_eq!(
        cell_under(header, row, "Agents"),
        '1',
        "▶1 is right-aligned"
    );
    assert!(
        lines[row_at + 1].contains("/tmp/k4ai-status-run"),
        "the folder sits on the row's second line, got: {:?}",
        lines[row_at + 1]
    );
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn project_row_shows_paused_tasks_next_to_running_agents() {
    let work = std::path::PathBuf::from("/tmp/k4ai-status-paused");
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).expect("work dir");
    let store_dir = tempfile::tempdir().expect("store");
    let store = ProjectStore::at(store_dir.path());
    let added = store.add(&work, Some("Demo Board")).expect("add project");
    write_task_file(&added.project.data_root, "in_progress", "TASK-001");
    write_task_file_with_flags(
        &added.project.data_root,
        "in_progress",
        "TASK-002",
        "run_phase: queued\n",
    );
    write_active_session(&added.project.data_root, "ses-running");

    let mut app = loaded_projects_at(store, None, None).expect("projects app");
    let counts = &app.projects[0].counts;
    assert_eq!(counts.sessions, 1);
    assert_eq!(counts.paused, 1);

    let rendered = render_at(&mut app, 96, 12);
    assert!(rendered.contains("▶1 ⏸1"), "{rendered}");
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn scan_counts_includes_open_questions_from_any_column() {
    let root = tempfile::tempdir().expect("root");
    write_task_file(root.path(), "todo", "TASK-001");
    let in_progress = root.path().join(".kanban/tasks/in_progress");
    std::fs::create_dir_all(&in_progress).expect("in_progress dir");
    std::fs::write(
        in_progress.join("TASK-002.md"),
        "---\nid: TASK-002\ntitle: TASK-002\nstatus: in_progress\nhas_questions: true\n---\n",
    )
    .expect("questioned task");
    let review = root.path().join(".kanban/tasks/review");
    std::fs::create_dir_all(&review).expect("review dir");
    std::fs::write(
        review.join("TASK-003.md"),
        "---\nid: TASK-003\ntitle: TASK-003\nstatus: review\nreview_unseen: true\n---\n",
    )
    .expect("unseen review");

    let counts = super::projects::scan_counts(root.path());
    assert_eq!(counts.todo, 1);
    assert_eq!(counts.in_progress, 1);
    assert_eq!(counts.review, 1);
    assert_eq!(counts.questions, 1);
    assert_eq!(counts.review_unseen, 1);
}

#[test]
fn scan_counts_excludes_subagent_tasks() {
    let root = tempfile::tempdir().expect("root");
    write_task_file(root.path(), "done", "TASK-001");
    let done = root.path().join(".kanban/tasks/done");
    std::fs::write(
        done.join("TASK-001-1.md"),
        "---\nid: TASK-001-1\ntitle: TASK-001-1\nstatus: done\nhas_questions: true\n---\n",
    )
    .expect("subagent task");

    let counts = super::projects::scan_counts(root.path());
    assert_eq!(counts.done, 1);
    assert_eq!(counts.total_tasks(), 1);
    assert_eq!(counts.questions, 0);
}

#[test]
fn project_row_shows_yellow_question_mark_when_any_task_has_a_question() {
    let work = std::path::PathBuf::from("/tmp/k4ai-status-ask");
    let cwd = std::path::PathBuf::from("/tmp/k4ai-status-ask-cwd");
    let _ = std::fs::remove_dir_all(&work);
    let _ = std::fs::remove_dir_all(&cwd);
    std::fs::create_dir_all(&cwd).expect("cwd");
    std::fs::create_dir_all(&work).expect("work dir");
    let store_dir = tempfile::tempdir().expect("store");
    let store = ProjectStore::at(store_dir.path());
    let added = store.add(&work, Some("Demo Board")).expect("add project");
    write_task_file(&added.project.data_root, "todo", "TASK-001");
    let in_progress = added.project.data_root.join(".kanban/tasks/in_progress");
    std::fs::create_dir_all(&in_progress).expect("in_progress dir");
    std::fs::write(
        in_progress.join("TASK-002.md"),
        "---\nid: TASK-002\ntitle: TASK-002\nstatus: in_progress\nhas_questions: true\n---\n",
    )
    .expect("questioned task");
    let mut app = loaded_projects_at(store, None, Some(cwd.clone())).expect("projects app");
    let rendered = render_at(&mut app, 96, 12);
    let lines = rendered
        .split("\n\n--- style runs ---")
        .next()
        .expect("frame text")
        .lines()
        .collect::<Vec<_>>();
    let row_y = lines
        .iter()
        .position(|line| line.contains("Demo Board"))
        .unwrap_or_else(|| panic!("missing project row: {rendered}"));
    let line = lines[row_y];
    let question_at = line
        .chars()
        .position(|ch| ch == '?')
        .expect("question mark");
    let name_col = line
        .find("Demo Board")
        .map(|index| line[..index].chars().count())
        .expect("project name");
    assert!(
        question_at < name_col,
        "question mark should sit before the project name, got: {line}"
    );
    let style = style_at(&mut app, 96, 12, question_at as u16, row_y as u16);
    assert_eq!(
        style.fg,
        Some(Theme::named("dark").warn),
        "question mark should be yellow, got: {style:?}"
    );
    let _ = std::fs::remove_dir_all(&work);
    let _ = std::fs::remove_dir_all(&cwd);
}

#[test]
fn projects_enter_on_create_cwd_registers_without_a_dialog() {
    let work = tempfile::tempdir().expect("work");
    let cwd = tempfile::tempdir().expect("cwd");
    let (_store, mut app) = projects_app(work.path(), Some(cwd.path().to_path_buf()));
    app.project_selected = 0;
    app.handle_key(key(KeyCode::Enter)).expect("create cwd");
    match app.take_loop_outcome() {
        Some(LoopOutcome::OpenProject(project)) => {
            assert_eq!(project.work_path, cwd.path());
        }
        other => panic!("expected OpenProject, got {other:?}"),
    }
}

#[test]
fn projects_enter_opens_the_selected_project() {
    let work = tempfile::tempdir().expect("work");
    let (_store, mut app) = projects_app(work.path(), None);
    app.handle_key(key(KeyCode::Enter)).expect("open");
    match app.take_loop_outcome() {
        Some(LoopOutcome::OpenProject(project)) => {
            assert_eq!(project.name, "Demo Board");
        }
        other => panic!("expected OpenProject, got {other:?}"),
    }
}

#[test]
fn projects_right_opens_the_selected_project() {
    let work = tempfile::tempdir().expect("work");
    let (_store, mut app) = projects_app(work.path(), None);
    app.handle_key(key(KeyCode::Right)).expect("open");
    match app.take_loop_outcome() {
        Some(LoopOutcome::OpenProject(project)) => {
            assert_eq!(project.name, "Demo Board");
        }
        other => panic!("expected OpenProject, got {other:?}"),
    }
}

#[test]
fn projects_right_on_the_create_cwd_row_does_nothing() {
    let work = tempfile::tempdir().expect("work");
    let (_store, mut app) = projects_app(work.path(), Some(work.path().to_path_buf()));
    let items = app.visible_project_items();
    assert!(
        matches!(
            items.get(app.project_selected),
            Some(super::projects::ProjectListItem::CreateCwd { .. })
        ),
        "selection starts on the pinned create row: {items:?}"
    );
    app.handle_key(key(KeyCode::Right)).expect("Right");
    assert!(
        app.take_loop_outcome().is_none(),
        "Right must not switch screens from the create-cwd row"
    );
}

#[test]
fn projects_q_quits_even_when_a_board_lies_behind_the_list() {
    let work = tempfile::tempdir().expect("work");
    let (_store, mut app) = projects_app_with_return(work.path());
    app.handle_key(key(KeyCode::Char('q'))).expect("q");
    assert!(app.should_quit, "q must quit the TUI, not reopen the board");
    assert!(matches!(app.take_loop_outcome(), Some(LoopOutcome::Quit)));
}

#[test]
fn projects_escape_returns_to_the_board_behind_the_list() {
    let work = tempfile::tempdir().expect("work");
    let (_store, mut app) = projects_app_with_return(work.path());
    app.handle_key(key(KeyCode::Esc)).expect("Esc");
    assert!(!app.should_quit);
    match app.take_loop_outcome() {
        Some(LoopOutcome::OpenProject(project)) => {
            assert_eq!(project.name, "Demo Board");
        }
        other => panic!("expected OpenProject, got {other:?}"),
    }
}

#[test]
fn projects_q_quits_when_the_list_is_the_entry_screen() {
    let work = tempfile::tempdir().expect("work");
    let (_store, mut app) = projects_app(work.path(), None);
    app.handle_key(key(KeyCode::Char('q'))).expect("q");
    assert!(app.should_quit);
    assert!(matches!(app.take_loop_outcome(), Some(LoopOutcome::Quit)));
}

#[test]
fn board_uppercase_p_switches_to_the_projects_list() {
    let (_dir, mut app) = app_with_board();
    app.handle_key(key(KeyCode::Char('P'))).expect("P");
    match app.take_loop_outcome() {
        Some(LoopOutcome::ShowProjects { return_to }) => assert!(return_to.is_none()),
        other => panic!("expected ShowProjects, got {other:?}"),
    }
}

#[test]
fn board_russian_uppercase_ze_switches_to_the_projects_list() {
    let (_dir, mut app) = app_with_board();
    app.handle_key(key(KeyCode::Char('З'))).expect("RU P");
    match app.take_loop_outcome() {
        Some(LoopOutcome::ShowProjects { return_to }) => assert!(return_to.is_none()),
        other => panic!("expected ShowProjects, got {other:?}"),
    }
}

/// Columns are configurable, so the To Do column is found by id.
fn todo_column(app: &App) -> usize {
    app.board
        .columns
        .iter()
        .position(|column| column.id == TaskStatus::Todo.as_str())
        .expect("todo column")
}

#[test]
fn board_left_in_the_todo_column_opens_the_projects_list() {
    let (_dir, mut app) = app_with_board();
    let todo = todo_column(&app);
    app.focused_column = todo;
    app.handle_key(key(KeyCode::Left)).expect("Left");
    match app.take_loop_outcome() {
        Some(LoopOutcome::ShowProjects { return_to }) => assert!(return_to.is_none()),
        other => panic!("expected ShowProjects, got {other:?}"),
    }
}

#[test]
fn board_left_in_a_non_todo_column_still_moves_column_focus() {
    let (_dir, mut app) = app_with_board();
    let in_progress = app
        .board
        .columns
        .iter()
        .position(|column| column.id == TaskStatus::InProgress.as_str())
        .expect("in-progress column");
    app.focused_column = in_progress;
    app.handle_key(key(KeyCode::Left)).expect("Left");
    assert_eq!(app.focused_column, in_progress - 1);
    assert!(app.take_loop_outcome().is_none());
}

#[test]
fn board_backtab_from_the_todo_column_still_moves_column_focus() {
    let (_dir, mut app) = app_with_board();
    let todo = todo_column(&app);
    app.focused_column = todo;
    app.handle_key(key(KeyCode::BackTab)).expect("BackTab");
    assert!(
        app.take_loop_outcome().is_none(),
        "BackTab must not open the projects list"
    );
    assert_eq!(app.focused_column, todo.saturating_sub(1));
}

#[test]
fn board_alt_left_from_the_todo_column_does_nothing() {
    let (_dir, mut app) = app_with_board();
    let todo = todo_column(&app);
    app.focused_column = todo;
    app.handle_key(alt_key(KeyCode::Left)).expect("Alt+Left");
    assert!(app.take_loop_outcome().is_none());
    assert_eq!(app.focused_column, todo);
}

#[test]
fn projects_russian_uppercase_yeru_opens_stats() {
    let work = tempfile::tempdir().expect("work");
    let (_store, mut app) = projects_app(work.path(), None);
    app.handle_key(key(KeyCode::Char('Ы')))
        .expect("RU stats hotkey");
    assert_eq!(app.screen, Screen::TextView);
    assert_eq!(
        app.text_view.as_ref().map(|view| view.title.as_str()),
        Some("Stats")
    );
}

#[test]
fn projects_stats_shows_incomplete_events_at_the_top() {
    let store_dir = std::path::PathBuf::from("/tmp/k4ai-stats-quality-store");
    let work = std::path::PathBuf::from("/tmp/k4ai-stats-quality-work");
    let _ = std::fs::remove_dir_all(&store_dir);
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).expect("work dir");
    let store = ProjectStore::at(&store_dir);
    let added = store
        .add(&work, Some("Quality Board"))
        .expect("add project");
    let events = added.project.data_root.join(".kanban/stats/events.jsonl");
    std::fs::create_dir_all(events.parent().unwrap()).expect("stats dir");
    std::fs::write(
        &events,
        b"{\"kind\":\"usage\",\"ts\":\"2026-01-01T12:00:00\",\"task_id\":\"TASK-1\",\"tokens\":10}\n{bad\n",
    )
    .expect("broken events");
    let mut app = loaded_projects_at(store, None, None).expect("projects app");
    app.handle_key(key(KeyCode::Char('S'))).expect("open stats");
    assert_eq!(app.screen, Screen::TextView);
    let view = app.text_view.as_ref().expect("stats view");
    assert_eq!(view.title, "Stats · incomplete data");
    assert!(
        view.lines
            .iter()
            .take(4)
            .any(|line| line.contains("DATA QUALITY")),
        "section should be visible without scrolling: {:?}",
        view.lines.iter().take(6).collect::<Vec<_>>()
    );
    assert!(
        app.status.contains("stats report incomplete"),
        "{}",
        app.status
    );
    let rendered = render_snapshot(&mut app);
    assert!(rendered.contains("incomplete"), "{rendered}");
    assert!(rendered.contains("DATA QUALITY"), "{rendered}");
    insta::assert_snapshot!("stats_incomplete_data", rendered);
    let _ = std::fs::remove_dir_all(&store_dir);
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn board_escape_stays_on_board_when_escape_to_projects_is_off() {
    let (_dir, mut app) = app_with_board();
    assert!(!app.settings.escape_to_projects);
    app.handle_key(key(KeyCode::Esc)).expect("Esc");
    assert_eq!(app.screen, Screen::Board);
    assert!(app.take_loop_outcome().is_none());
}

#[test]
fn board_escape_opens_projects_when_setting_is_on() {
    let (_dir, mut app) = app_with_board();
    app.settings.escape_to_projects = true;
    app.handle_key(key(KeyCode::Esc)).expect("Esc");
    match app.take_loop_outcome() {
        Some(LoopOutcome::ShowProjects { return_to }) => assert!(return_to.is_none()),
        other => panic!("expected ShowProjects, got {other:?}"),
    }
}

#[test]
fn board_escape_clears_search_before_opening_projects() {
    let (_dir, mut app) = app_with_board();
    app.settings.escape_to_projects = true;
    app.handle_key(key(KeyCode::Char('/'))).expect("search");
    app.handle_key(key(KeyCode::Char('x'))).expect("query");
    assert!(!app.search.text().is_empty());
    app.handle_key(key(KeyCode::Esc)).expect("clear search");
    assert!(app.search.text().is_empty());
    assert_eq!(app.screen, Screen::Board);
    assert!(app.take_loop_outcome().is_none());
}

#[test]
fn project_settings_dialog_no_longer_carries_the_escape_toggle() {
    let (_dir, mut app) = settings_app();
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");
    let modal = app.modal.as_ref().expect("settings modal");
    assert_eq!(modal.modal, Modal::Settings);
    assert!(
        !modal.fields().contains(&DialogField::EscapeToProjects),
        "the toggle moved to the global settings dialog: {:?}",
        modal.fields()
    );
}

#[test]
fn projects_screen_global_settings_toggle_persists_to_the_store() {
    let work = std::path::PathBuf::from("/tmp/k4ai-glob-settings");
    let _ = std::fs::remove_dir_all(&work);
    let (store_dir, mut app) = projects_app(&work, None);
    assert!(!app.settings.escape_to_projects);

    app.handle_key(key(KeyCode::Char('s')))
        .expect("open global settings");
    let modal = app.modal.as_ref().expect("global settings modal");
    assert_eq!(modal.modal, Modal::GlobalSettings);
    assert_eq!(modal.active_field(), DialogField::Theme);
    assert!(!modal.escape_to_projects);
    app.handle_key(key(KeyCode::Tab)).expect("hyprland box");
    app.handle_key(key(KeyCode::Tab)).expect("escape box");
    assert_eq!(
        app.modal.as_ref().unwrap().active_field(),
        DialogField::EscapeToProjects
    );

    app.handle_key(key(KeyCode::Char(' '))).expect("toggle");
    assert!(
        app.modal
            .as_ref()
            .expect("global settings modal")
            .escape_to_projects
    );
    let rendered = render_snapshot(&mut app);
    assert!(rendered.contains("Global settings"), "{rendered}");
    assert!(
        rendered.contains("Esc from board opens projects"),
        "{rendered}"
    );
    assert!(rendered.contains("☑"), "{rendered}");
    app.handle_key(key(KeyCode::Tab)).expect("focus sort");
    app.handle_key(key(KeyCode::Tab))
        .expect("focus updates checkbox");
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::Confirm);
    app.handle_key(key(KeyCode::Enter)).expect("save settings");

    assert!(app.modal.is_none());
    assert!(app.settings.escape_to_projects);
    assert_eq!(app.status, "Global settings saved");
    let store = ProjectStore::at(store_dir.path());
    let config = store.load_global_config().expect("saved global config");
    assert!(config.escape_to_projects());

    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn projects_screen_theme_is_picked_in_global_settings() {
    let work = std::path::PathBuf::from("/tmp/k4ai-glob-theme");
    let _ = std::fs::remove_dir_all(&work);
    let (store_dir, mut app) = projects_app(&work, None);
    assert_eq!(app.settings.theme_name, "dark");

    app.handle_key(key(KeyCode::Char('s')))
        .expect("open global settings");
    assert_eq!(
        app.modal.as_ref().unwrap().active_field(),
        DialogField::Theme
    );
    let rendered = render_snapshot(&mut app);
    assert!(rendered.contains("Theme"), "{rendered}");
    assert!(rendered.contains("follow the Hyprland theme"), "{rendered}");
    app.handle_key(key(KeyCode::Enter)).expect("step inside");
    app.handle_key(key(KeyCode::Down)).expect("light");
    assert_eq!(
        app.modal.as_ref().unwrap().theme_text(),
        Some("light".to_string())
    );
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::Confirm);
    app.handle_key(key(KeyCode::Enter)).expect("save settings");
    assert!(app.modal.is_none(), "{}", app.status);
    assert_eq!(app.settings.theme_name, "light");
    assert_eq!(app.theme.bg, Theme::named("light").bg);
    let store = ProjectStore::at(store_dir.path());
    let config = store.load_global_config().unwrap();
    assert_eq!(config.projects_theme(), "light");
    assert!(!config.projects_follow_hyprland_theme());

    // Ctrl+T cycles the projects theme and saves it globally.
    app.handle_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL))
        .expect("quick toggle");
    let next = Theme::next_name("light");
    assert_eq!(app.settings.theme_name, next);
    assert_eq!(store.load_global_config().unwrap().projects_theme(), next);

    // The Hyprland box persists and locks the quick toggle.
    app.handle_key(key(KeyCode::Char('s')))
        .expect("reopen global settings");
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::FollowHyprlandTheme);
    app.handle_key(key(KeyCode::Char(' '))).expect("tick it");
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::Confirm);
    app.handle_key(key(KeyCode::Enter)).expect("save settings");
    assert!(app.settings.follow_hyprland_theme);
    assert!(
        store
            .load_global_config()
            .unwrap()
            .projects_follow_hyprland_theme()
    );
    app.handle_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL))
        .expect("locked toggle");
    assert_eq!(app.settings.theme_name, next);
    assert!(app.status.contains("global settings"), "{}", app.status);

    // A fresh projects list starts with the saved choice.
    let reopened =
        loaded_projects_at(ProjectStore::at(store_dir.path()), None, None).expect("projects app");
    assert_eq!(reopened.settings.theme_name, next);
    assert!(reopened.settings.follow_hyprland_theme);

    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn global_settings_projects_tab_hides_and_restores_a_project() {
    let work = std::path::PathBuf::from("/tmp/k4ai-glob-hide");
    let _ = std::fs::remove_dir_all(&work);
    let (store_dir, mut app) = projects_app(&work, None);
    let project_rows = |app: &App| {
        app.visible_project_items()
            .iter()
            .filter(|item| matches!(item, super::projects::ProjectListItem::Project(_)))
            .count()
    };
    assert_eq!(project_rows(&app), 1);

    // Left from Common wraps onto Sync, then the consolidated Global tab.
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open global settings");
    app.handle_key(key(KeyCode::Left)).expect("sync tab");
    app.handle_key(key(KeyCode::Left)).expect("global tab");
    let modal = app.modal.as_ref().expect("global settings modal");
    assert_eq!(modal.settings_tab, SettingsTab::Global);
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::ProjectVisibility);
    let modal = app.modal.as_ref().unwrap();
    assert_eq!(modal.active_field(), DialogField::ProjectVisibility);
    assert!(modal.project_visibility[0].visible);
    app.handle_key(key(KeyCode::Enter))
        .expect("step into the list");
    app.handle_key(key(KeyCode::Char(' '))).expect("untick");
    insta::assert_snapshot!("global_settings_projects_tab", render_at(&mut app, 80, 24));
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::Confirm);
    app.handle_key(key(KeyCode::Enter)).expect("save settings");

    assert!(app.modal.is_none());
    assert_eq!(project_rows(&app), 0);
    let store = ProjectStore::at(store_dir.path());
    let hidden = store.load_global_config().unwrap().hidden_projects();
    assert_eq!(hidden.len(), 1);
    assert!(
        store.list().unwrap().iter().any(|p| p.id == hidden[0]),
        "project kept"
    );
    let rendered = render_snapshot(&mut app);
    assert!(rendered.contains("All projects are hidden"), "{rendered}");
    assert!(rendered.contains("1 hidden"), "{rendered}");

    // Ticking it again brings the row back.
    app.handle_key(key(KeyCode::Char('s'))).expect("reopen");
    app.handle_key(key(KeyCode::Left)).expect("sync tab");
    app.handle_key(key(KeyCode::Left)).expect("global tab");
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::ProjectVisibility);
    assert!(!app.modal.as_ref().unwrap().project_visibility[0].visible);
    app.handle_key(key(KeyCode::Enter))
        .expect("step into the list");
    app.handle_key(key(KeyCode::Enter)).expect("tick");
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::Confirm);
    app.handle_key(key(KeyCode::Enter)).expect("save settings");
    assert_eq!(project_rows(&app), 1);
    assert!(
        store
            .load_global_config()
            .unwrap()
            .hidden_projects()
            .is_empty()
    );

    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn global_settings_limits_tab_hides_and_restores_a_provider() {
    let work = std::path::PathBuf::from("/tmp/k4ai-glob-limits");
    let _ = std::fs::remove_dir_all(&work);
    let (store_dir, mut app) = projects_app(&work, None);

    // Left from Common wraps onto Sync, then the consolidated Global tab.
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open global settings");
    app.handle_key(key(KeyCode::Left)).expect("sync tab");
    app.handle_key(key(KeyCode::Left)).expect("global tab");
    let modal = app.modal.as_ref().expect("global settings modal");
    assert_eq!(modal.settings_tab, SettingsTab::Global);
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::LimitsVisibility);
    let modal = app.modal.as_ref().unwrap();
    assert_eq!(modal.active_field(), DialogField::LimitsVisibility);
    let providers: Vec<&str> = modal
        .limits_visibility
        .iter()
        .map(|row| row.id.as_str())
        .collect();
    assert_eq!(providers, crate::core::limits::PROVIDERS);
    assert!(modal.limits_visibility.iter().all(|row| row.visible));
    // Step into the list, walk to codex and untick it.
    app.handle_key(key(KeyCode::Enter))
        .expect("step into the list");
    app.handle_key(key(KeyCode::Down)).expect("codex");
    app.handle_key(key(KeyCode::Char(' '))).expect("untick");
    insta::assert_snapshot!("global_settings_limits_tab", render_at(&mut app, 80, 24));
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::Confirm);
    app.handle_key(key(KeyCode::Enter)).expect("save settings");

    assert!(app.modal.is_none());
    assert_eq!(app.settings.hidden_limits, vec!["codex".to_string()]);
    let store = ProjectStore::at(store_dir.path());
    assert_eq!(
        store.load_global_config().unwrap().hidden_limits(),
        vec!["codex".to_string()]
    );

    // Reopening shows it unticked; ticking it again clears the key.
    app.handle_key(key(KeyCode::Char('s'))).expect("reopen");
    app.handle_key(key(KeyCode::Left)).expect("sync tab");
    app.handle_key(key(KeyCode::Left)).expect("limits tab");
    assert!(!app.modal.as_ref().unwrap().limits_visibility[1].visible);
    app.modal
        .as_mut()
        .unwrap()
        .select_option(DialogField::LimitsVisibility, 1);
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::Confirm);
    app.handle_key(key(KeyCode::Enter)).expect("save settings");
    assert!(app.settings.hidden_limits.is_empty());
    assert!(
        store
            .load_global_config()
            .unwrap()
            .hidden_limits()
            .is_empty()
    );
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn global_settings_backends_tab_reorders_backend_pickers() {
    let work = std::path::PathBuf::from("/tmp/k4ai-glob-backends");
    let _ = std::fs::remove_dir_all(&work);
    let (store_dir, mut app) = projects_app(&work, None);

    // Left from Common wraps onto Sync, then the consolidated Global tab.
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open global settings");
    app.handle_key(key(KeyCode::Left)).expect("sync tab");
    app.handle_key(key(KeyCode::Left)).expect("global tab");
    let modal = app.modal.as_ref().expect("global settings modal");
    assert_eq!(modal.settings_tab, SettingsTab::Global);
    assert_eq!(modal.active_field(), DialogField::BackendOrder);
    let before = modal.backend_order.clone();
    assert!(before.len() >= 2, "{before:?}");

    // Carry the first backend down one place, then the (new) last one up.
    app.handle_key(key(KeyCode::Enter))
        .expect("step into the list");
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT))
        .expect("move down");
    let modal = app.modal.as_ref().unwrap();
    assert_eq!(modal.backend_order[0], before[1]);
    assert_eq!(modal.backend_order[1], before[0]);
    assert_eq!(modal.backend_order_selected, 1);
    app.handle_key(key(KeyCode::End)).expect("last");
    app.handle_key(key(KeyCode::Char('K'))).expect("move up");
    let expected = app.modal.as_ref().unwrap().backend_order.clone();
    assert_eq!(expected[expected.len() - 2], before[before.len() - 1]);
    // Space unticks the focused backend; a second press would tick it again.
    app.handle_key(key(KeyCode::Char(' ')))
        .expect("hide backend");
    let hidden = vec![expected[expected.len() - 2].clone()];
    assert_eq!(app.modal.as_ref().unwrap().hidden_backends, hidden);
    insta::assert_snapshot!("global_settings_backends_tab", render_at(&mut app, 80, 24));

    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::Confirm);
    app.handle_key(key(KeyCode::Enter)).expect("save settings");
    assert!(app.modal.is_none());
    assert_eq!(app.settings.backend_order, expected);
    assert_eq!(app.settings.hidden_backends, hidden);
    let store = ProjectStore::at(store_dir.path());
    let saved = store.load_global_config().unwrap();
    assert_eq!(saved.backend_order(), expected);
    assert_eq!(saved.hidden_backends(), hidden);

    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn global_settings_auto_tab_saves_auto_mode() {
    let work = std::path::PathBuf::from("/tmp/k4ai-glob-auto");
    let _ = std::fs::remove_dir_all(&work);
    let (store_dir, mut app) = projects_app(&work, None);

    // Left from Common wraps onto Sync, Global, Prompt, then Auto.
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open global settings");
    for _ in 0..4 {
        app.handle_key(key(KeyCode::Left)).expect("previous tab");
    }
    let modal = app.modal.as_ref().expect("global settings modal");
    assert_eq!(modal.settings_tab, SettingsTab::Auto);
    assert_eq!(modal.active_field(), DialogField::AutoModeEnabled);
    assert!(!modal.auto_mode_enabled);

    app.handle_key(key(KeyCode::Char(' ')))
        .expect("enable auto mode");
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::AutoModeArbiter);
    app.handle_key(key(KeyCode::Char(' ')))
        .expect("arbiter answers");
    insta::assert_snapshot!("global_settings_auto_tab", render_at(&mut app, 100, 30));

    // The arbiter picker is its own agent slot with the backend catalog.
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::ArbiterAgentSettings);
    app.handle_key(key(KeyCode::Enter))
        .expect("open arbiter picker");
    let modal = app.modal.as_ref().unwrap();
    assert_eq!(modal.agent_popup_slot(), Some(AgentSlot::Arbiter));
    assert!(modal.options_for(DialogField::ArbiterBackend).len() > 1);
    app.handle_key(key(KeyCode::Esc))
        .expect("close arbiter picker");
    assert!(app.modal.as_ref().unwrap().agent_popup_slot().is_none());

    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::Confirm);
    app.handle_key(key(KeyCode::Enter)).expect("save settings");
    assert!(app.modal.is_none());
    let mode = ProjectStore::at(store_dir.path())
        .load_global_config()
        .unwrap()
        .auto_mode();
    assert!(mode.enabled);
    assert_eq!(mode.questions, crate::core::global::AutoQuestions::Arbiter);
    assert_eq!(mode.arbiter_timeout_secs, 900);

    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn task_form_backend_picker_follows_the_global_backend_order() {
    let (_dir, mut app) = populated_app();
    app.settings.backend_order = vec!["codex".to_string(), "claude".to_string()];
    app.handle_key(key(KeyCode::Char('n'))).expect("new");
    let values = app
        .modal
        .as_ref()
        .expect("modal")
        .backend_options
        .iter()
        .map(|option| option.value.clone())
        .collect::<Vec<_>>();
    assert_eq!(values[0], None, "default entry stays first");
    assert_eq!(values[1].as_deref(), Some("codex"));
    assert_eq!(values[2].as_deref(), Some("claude"));
    assert!(
        values
            .iter()
            .any(|value| value.as_deref() == Some("opencode"))
    );
}

#[test]
fn hidden_backends_leave_pickers_but_keep_an_existing_selection() {
    let (_dir, mut app) = populated_app();
    app.settings.hidden_backends = vec!["claude".to_string(), "codex".to_string()];
    let backend_values = |app: &App| {
        app.modal
            .as_ref()
            .expect("modal")
            .backend_options
            .iter()
            .filter_map(|option| option.value.clone())
            .collect::<Vec<_>>()
    };

    // A new task never offers a hidden backend.
    app.handle_key(key(KeyCode::Char('n'))).expect("new");
    let values = backend_values(&app);
    assert!(values.iter().any(|value| value == "opencode"), "{values:?}");
    assert!(!values.iter().any(|value| value == "claude"), "{values:?}");
    assert!(!values.iter().any(|value| value == "codex"), "{values:?}");
    app.handle_key(key(KeyCode::Esc)).expect("close");

    // A task that already runs on a hidden backend keeps it selectable.
    for _ in 0..8 {
        if app
            .current_task()
            .is_some_and(|task| task.agent_backend.as_deref() == Some("claude"))
        {
            break;
        }
        app.handle_key(key(KeyCode::Right)).expect("next column");
    }
    app.handle_key(key(KeyCode::Char('e'))).expect("edit");
    let modal = app.modal.as_ref().expect("modal");
    assert_eq!(modal.backend_text().as_deref(), Some("claude"));
    let values = backend_values(&app);
    assert!(values.iter().any(|value| value == "claude"), "{values:?}");
    assert!(!values.iter().any(|value| value == "codex"), "{values:?}");
}

#[test]
fn project_settings_never_show_the_projects_tab() {
    let modal = ModalState::new(Modal::Settings);
    assert!(!modal.settings_tabs().contains(&SettingsTab::Global));
    assert_eq!(
        SettingsTab::Instructions.next(modal.settings_tabs()),
        SettingsTab::Common
    );
}

#[test]
fn projects_screen_reflects_the_saved_global_escape_setting() {
    let work = std::path::PathBuf::from("/tmp/k4ai-glob-preload");
    let _ = std::fs::remove_dir_all(&work);
    let store_dir = tempfile::tempdir().expect("store");
    let store = ProjectStore::at(store_dir.path());
    store
        .save_global_config(&{
            let mut config = crate::core::global::GlobalConfig::default();
            config.set_escape_to_projects(true);
            config
        })
        .expect("seed global config");
    std::fs::create_dir_all(&work).expect("work dir");
    let added = store.add(&work, Some("Demo Board")).expect("add project");
    write_task_file(&added.project.data_root, "todo", "TASK-001");

    let app = loaded_projects_at(store, None, None).expect("projects app");
    assert!(app.settings.escape_to_projects);

    let _ = std::fs::remove_dir_all(&work);
}

/// Registry names of the visible project rows, in list order.
fn visible_project_names(app: &App) -> Vec<String> {
    app.visible_project_items()
        .iter()
        .filter_map(|item| match item {
            super::projects::ProjectListItem::Project(row) => Some(row.project.name.clone()),
            _ => None,
        })
        .collect()
}

/// Alpha (oldest, quiet), Beta (newest, one running agent), Gamma (middle
/// age, one unseen Review task): the three orderings each pick a different
/// winner.
fn sorted_projects_store() -> (tempfile::TempDir, ProjectStore) {
    let store_dir = tempfile::tempdir().expect("store");
    let store = ProjectStore::at(store_dir.path());
    let alpha_work = tempfile::tempdir().expect("alpha work");
    let beta_work = tempfile::tempdir().expect("beta work");
    let gamma_work = tempfile::tempdir().expect("gamma work");
    let alpha = store
        .add(alpha_work.path(), Some("Alpha"))
        .expect("add alpha");
    let beta = store.add(beta_work.path(), Some("Beta")).expect("add beta");
    let gamma = store
        .add(gamma_work.path(), Some("Gamma"))
        .expect("add gamma");
    set_project_created_at(&alpha.project.data_root, "2026-01-01T10:00:00");
    set_project_created_at(&beta.project.data_root, "2026-03-01T10:00:00");
    set_project_created_at(&gamma.project.data_root, "2026-02-01T10:00:00");
    write_active_session(&beta.project.data_root, "ses-pi-sort-live");
    write_task_file_with_flags(
        &gamma.project.data_root,
        "review",
        "TASK-001",
        "review_unseen: true\n",
    );
    (store_dir, store)
}

#[test]
fn projects_screen_orders_rows_by_the_sort_setting() {
    let (_store_dir, store) = sorted_projects_store();
    let mut app = loaded_projects_at(store, None, None).expect("projects app");

    // Default: alphabetical.
    assert_eq!(app.settings.project_sort, "name");
    assert_eq!(visible_project_names(&app), ["Alpha", "Beta", "Gamma"]);

    // Newest first: Beta (Mar) before Gamma (Feb) before Alpha (Jan).
    app.settings.project_sort = "newest".to_string();
    assert_eq!(visible_project_names(&app), ["Beta", "Gamma", "Alpha"]);

    // Smart: unread Gamma first, running Beta second, quiet Alpha last.
    app.settings.project_sort = "smart".to_string();
    assert_eq!(visible_project_names(&app), ["Gamma", "Beta", "Alpha"]);

    // Unknown values fall back to the default order.
    app.settings.project_sort = "bogus".to_string();
    assert_eq!(visible_project_names(&app), ["Alpha", "Beta", "Gamma"]);
}

#[test]
fn projects_screen_sort_applies_to_the_filtered_list() {
    let store_dir = tempfile::tempdir().expect("store");
    let store = ProjectStore::at(store_dir.path());
    let apple_work = tempfile::tempdir().expect("apple work");
    let birch_work = tempfile::tempdir().expect("birch work");
    let cedar_work = tempfile::tempdir().expect("cedar work");
    let apple = store
        .add(apple_work.path(), Some("AppleQXK"))
        .expect("add apple");
    let birch = store
        .add(birch_work.path(), Some("BirchQXK"))
        .expect("add birch");
    let cedar = store
        .add(cedar_work.path(), Some("Cedar"))
        .expect("add cedar");
    set_project_created_at(&apple.project.data_root, "2026-01-01T10:00:00");
    set_project_created_at(&birch.project.data_root, "2026-03-01T10:00:00");
    set_project_created_at(&cedar.project.data_root, "2026-02-01T10:00:00");
    let mut app = loaded_projects_at(store, None, None).expect("projects app");
    app.settings.project_sort = "newest".to_string();
    // Distinctive token so a tempfile path cannot accidentally match.
    app.search.query.insert_str("QXK");
    assert_eq!(visible_project_names(&app), ["BirchQXK", "AppleQXK"]);
    let _ = (store_dir, apple_work, birch_work, cedar_work);
}

#[test]
fn projects_screen_sort_keeps_create_cwd_pinned() {
    let (_store_dir, store) = sorted_projects_store();
    let cwd = tempfile::tempdir().expect("cwd");
    let mut app =
        loaded_projects_at(store, None, Some(cwd.path().to_path_buf())).expect("projects app");
    app.settings.project_sort = "newest".to_string();
    let items = app.visible_project_items();
    assert!(
        matches!(
            items.first(),
            Some(super::projects::ProjectListItem::CreateCwd { .. })
        ),
        "create-cwd stays above the sorted rows: {items:?}"
    );
    assert_eq!(visible_project_names(&app), ["Beta", "Gamma", "Alpha"]);
}

#[test]
fn projects_screen_smart_sort_prefers_unread_over_running() {
    let (_store_dir, store) = sorted_projects_store();
    // Beta (running, newest) also gets unseen review work: unread still wins.
    let beta_row = store
        .list()
        .expect("list")
        .into_iter()
        .find(|p| p.name == "Beta")
        .expect("beta");
    write_task_file_with_flags(
        &beta_row.data_root,
        "review",
        "TASK-009",
        "review_unseen: true\n",
    );
    let mut app = loaded_projects_at(store, None, None).expect("projects app");
    app.settings.project_sort = "smart".to_string();
    // Both unread; the tie-break is newest first, so Beta outranks Gamma.
    assert_eq!(visible_project_names(&app), ["Beta", "Gamma", "Alpha"]);
}

#[test]
fn projects_screen_smart_sort_counts_open_questions_as_unread() {
    let (_store_dir, store) = sorted_projects_store();
    let alpha_row = store
        .list()
        .expect("list")
        .into_iter()
        .find(|p| p.name == "Alpha")
        .expect("alpha");
    write_task_file_with_flags(
        &alpha_row.data_root,
        "todo",
        "TASK-007",
        "has_questions: true\n",
    );
    let mut app = loaded_projects_at(store, None, None).expect("projects app");
    app.settings.project_sort = "smart".to_string();
    // Alpha (questions) and Gamma (unseen review) share the unread tier;
    // newest unread wins, and both still outrank running Beta.
    assert_eq!(visible_project_names(&app), ["Gamma", "Alpha", "Beta"]);
}

#[test]
fn projects_screen_smart_sort_orders_tiers_by_last_opened() {
    // A dedicated store so the recency stage is exercised inside one tier:
    // Beta and Alpha are both quiet, and their last opened order
    // deliberately contradicts their created_at order.
    let store_dir = tempfile::tempdir().expect("store");
    let store = ProjectStore::at(store_dir.path());
    let alpha_work = tempfile::tempdir().expect("alpha work");
    let beta_work = tempfile::tempdir().expect("beta work");
    let gamma_work = tempfile::tempdir().expect("gamma work");
    let alpha = store
        .add(alpha_work.path(), Some("Alpha"))
        .expect("add alpha");
    let beta = store.add(beta_work.path(), Some("Beta")).expect("add beta");
    let gamma = store
        .add(gamma_work.path(), Some("Gamma"))
        .expect("add gamma");
    set_project_created_at(&alpha.project.data_root, "2026-01-01T10:00:00");
    set_project_created_at(&beta.project.data_root, "2026-03-01T10:00:00");
    set_project_created_at(&gamma.project.data_root, "2026-02-01T10:00:00");
    set_project_last_opened_at(&alpha.project.data_root, "2026-09-03T09:10:00");
    set_project_last_opened_at(&beta.project.data_root, "2026-09-01T21:37:00");
    write_task_file_with_flags(
        &gamma.project.data_root,
        "review",
        "TASK-001",
        "review_unseen: true\n",
    );
    let mut app = loaded_projects_at(store, None, None).expect("projects app");
    app.settings.project_sort = "smart".to_string();
    // Unread Gamma first; the quiet tier follows Last opened (Alpha Sep 3
    // before Beta Sep 1) even though Beta is the newer registration.
    assert_eq!(visible_project_names(&app), ["Gamma", "Alpha", "Beta"]);
}

#[test]
fn projects_screen_smart_name_sort_orders_tiers_by_display_name() {
    let (store_dir, store) = sorted_projects_store();
    // A fourth, newest-created project with no unread work and no agents:
    // under `smart` it would lead the quiet tier, under `smart_name` it must
    // come after Alpha because the stage is the display name.
    let zulu_work = tempfile::tempdir().expect("zulu work");
    let zulu = store.add(zulu_work.path(), Some("Zulu")).expect("add zulu");
    set_project_created_at(&zulu.project.data_root, "2026-04-01T10:00:00");
    let mut app = loaded_projects_at(store, None, None).expect("projects app");
    app.settings.project_sort = "smart_name".to_string();
    // Unread Gamma, running Beta, then the quiet tier alphabetical: Alpha
    // (created Jan) before Zulu (created Apr) — recency is irrelevant here.
    assert_eq!(
        visible_project_names(&app),
        ["Gamma", "Beta", "Alpha", "Zulu"]
    );

    // Renaming a quiet row reorders its tier, proving the stage is name.
    let store = ProjectStore::at(store_dir.path());
    let zulu = store
        .list()
        .expect("list")
        .into_iter()
        .find(|p| p.name == "Zulu")
        .expect("zulu");
    store.rename(&zulu.id, "Aardvark").expect("rename zulu");
    let mut app = loaded_projects_at(store, None, None).expect("projects app");
    app.settings.project_sort = "smart_name".to_string();
    assert_eq!(
        visible_project_names(&app),
        ["Gamma", "Beta", "Aardvark", "Alpha"]
    );
}

#[test]
fn projects_screen_reflects_the_saved_global_project_sort() {
    let (_store_dir, store) = sorted_projects_store();
    store
        .save_global_config(&{
            let mut config = crate::core::global::GlobalConfig::default();
            config.set_project_sort("newest");
            config
        })
        .expect("seed global config");
    let app = loaded_projects_at(store, None, None).expect("projects app");
    assert_eq!(app.settings.project_sort, "newest");
    assert_eq!(visible_project_names(&app), ["Beta", "Gamma", "Alpha"]);
}

#[test]
fn projects_screen_global_settings_project_sort_persists_to_the_store() {
    let work = std::path::PathBuf::from("/tmp/k4ai-glob-sort");
    let _ = std::fs::remove_dir_all(&work);
    let (store_dir, mut app) = projects_app(&work, None);
    assert_eq!(app.settings.project_sort, "name");

    app.handle_key(key(KeyCode::Char('s')))
        .expect("open global settings");
    let modal = app.modal.as_ref().expect("global settings modal");
    assert_eq!(modal.active_field(), DialogField::Theme);
    assert_eq!(modal.archive_retention_days.lines(), &["30"]);
    *app.modal.as_mut().unwrap().archive_retention_days = super::dialogs::one_line("0");
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::ProjectSort);
    assert_eq!(
        app.modal.as_ref().unwrap().settings_tab,
        SettingsTab::Global
    );
    let rendered = render_snapshot(&mut app);
    assert!(rendered.contains("Project sorting"), "{rendered}");
    assert!(rendered.contains("By name"), "{rendered}");

    // On the selector, pick the third option (Smart).
    app.handle_key(key(KeyCode::Enter)).expect("step inside");
    app.handle_key(key(KeyCode::Right)).expect("newest");
    app.handle_key(key(KeyCode::Right)).expect("smart");
    assert_eq!(
        app.modal.as_ref().expect("modal").project_sort_text(),
        Some("smart".to_string())
    );
    app.handle_key(key(KeyCode::Tab))
        .expect("focus updates checkbox");
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::Confirm);
    app.handle_key(key(KeyCode::Enter)).expect("save settings");

    assert!(app.modal.is_none());
    assert_eq!(app.settings.project_sort, "smart");
    assert_eq!(app.status, "Global settings saved");
    let store = ProjectStore::at(store_dir.path());
    let saved = store.load_global_config().unwrap();
    assert_eq!(saved.project_sort(), "smart");
    assert_eq!(saved.archive_retention_days(), 0);

    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn global_settings_decision_stale_days_round_trips() {
    let work = std::path::PathBuf::from("/tmp/k4ai-decision-stale");
    let _ = std::fs::remove_dir_all(&work);
    let (store_dir, mut app) = projects_app(&work, None);
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open global settings");
    assert_eq!(
        app.modal
            .as_ref()
            .expect("modal")
            .decision_stale_days
            .lines(),
        &["60"]
    );
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::DecisionStaleDays);
    let rendered = render_snapshot(&mut app);
    assert!(
        rendered.contains("Decision stale, days (0 = off)"),
        "{rendered}"
    );

    *app.modal.as_mut().unwrap().decision_stale_days = super::dialogs::one_line("nope");
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::Confirm);
    app.handle_key(key(KeyCode::Enter)).expect("reject");
    assert!(
        app.modal.is_some(),
        "invalid input must keep the dialog open"
    );
    assert!(
        app.status
            .contains("Decision stale days must be a non-negative number of days"),
        "{}",
        app.status
    );
    *app.modal.as_mut().unwrap().decision_stale_days = super::dialogs::one_line("-1");
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::Confirm);
    app.handle_key(key(KeyCode::Enter))
        .expect("reject negative");
    assert!(app.modal.is_some());
    assert!(
        app.status
            .contains("Decision stale days must be a non-negative number of days"),
        "{}",
        app.status
    );

    *app.modal.as_mut().unwrap().decision_stale_days = super::dialogs::one_line("0");
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::Confirm);
    app.handle_key(key(KeyCode::Enter)).expect("save 0");
    assert!(app.modal.is_none());
    let store = ProjectStore::at(store_dir.path());
    assert_eq!(store.load_global_config().unwrap().decision_stale_days(), 0);
    let raw = std::fs::read_to_string(store.global_config_path()).unwrap();
    assert!(
        raw.lines().any(|line| line == "decision_stale_days: 0"),
        "{raw}"
    );

    app.handle_key(key(KeyCode::Char('s'))).expect("reopen");
    assert_eq!(
        app.modal.as_ref().unwrap().decision_stale_days.lines(),
        &["0"]
    );
    *app.modal.as_mut().unwrap().decision_stale_days = super::dialogs::one_line("45");
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::Confirm);
    app.handle_key(key(KeyCode::Enter)).expect("save 45");
    assert_eq!(
        store.load_global_config().unwrap().decision_stale_days(),
        45
    );
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn board_app_ignores_stale_per_project_escape_to_projects() {
    let dir = tempfile::tempdir().expect("tempdir");
    Storage::new(dir.path()).init_board().expect("init board");
    std::fs::write(
        dir.path().join(".kanban/config.yaml"),
        "tui:\n  escape_to_projects: true\nnotifications:\n  enabled: false\nauto_launch:\n  enabled: false\n",
    )
    .expect("stale per-project key");

    let app = App::new(dir.path()).expect("create app");
    assert!(
        !app.settings.escape_to_projects,
        "the per-project key must be ignored after the move to store-wide settings"
    );
}

#[test]
fn projects_delete_dialog_unregisters_by_default() {
    let work = std::path::PathBuf::from("/tmp/k4ai-snap-work-delete");
    let _ = std::fs::remove_dir_all(&work);
    let (_store, mut app) = projects_app(&work, None);
    app.project_selected = 0;
    app.handle_key(key(KeyCode::Char('d'))).expect("delete");
    let modal = app.modal.as_ref().expect("delete modal");
    assert!(matches!(modal.modal, Modal::DeleteProject { .. }));
    assert!(!modal.purge_data);
    let rendered = render_snapshot(&mut app);
    assert!(rendered.contains("Unregister"), "{rendered}");
    assert!(
        rendered.contains("also move board data to the trash"),
        "{rendered}"
    );
    insta::assert_snapshot!("projects_delete", rendered);
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn projects_trash_restores_and_purges_a_removed_project() {
    let work = std::path::PathBuf::from("/tmp/k4ai-snap-work-trash");
    let _ = std::fs::remove_dir_all(&work);
    let (store_dir, mut app) = projects_app(&work, None);
    let store = ProjectStore::at(store_dir.path());
    app.project_selected = 0;
    app.handle_key(key(KeyCode::Char('d'))).expect("delete");
    app.handle_key(key(KeyCode::Char(' ')))
        .expect("toggle purge");
    let rendered = render_snapshot(&mut app);
    assert!(rendered.contains("Move to trash"), "{rendered}");
    app.handle_key(key(KeyCode::Char('y'))).expect("confirm");
    assert!(store.list().expect("list").is_empty());
    assert!(app.status.contains("trash"), "{}", app.status);

    app.handle_key(key(KeyCode::Char('t'))).expect("open trash");
    assert_eq!(app.screen, Screen::Trash);
    assert_eq!(app.trash_items.len(), 1);
    // Pin the stamps so the snapshot does not depend on the clock.
    let stamp = crate::core::timefmt::parse("2026-10-24T12:00:00").expect("stamp");
    app.trash_items[0].deleted_at = stamp;
    app.trash_items[0].expires_at = stamp;
    let rendered = render_snapshot(&mut app);
    assert!(rendered.contains("Demo Board"), "{rendered}");
    assert!(rendered.contains("deleted 2026-10-24 12:00"), "{rendered}");
    insta::assert_snapshot!("projects_trash", rendered);

    app.handle_key(key(KeyCode::Enter)).expect("restore");
    assert!(app.trash_items.is_empty());
    let restored = store.list().expect("list");
    assert_eq!(restored.len(), 1);
    assert!(
        restored[0]
            .kanban_dir()
            .join("tasks/todo/TASK-001.md")
            .is_file()
    );

    store.remove(&restored[0].id, true).expect("trash again");
    app.handle_key(key(KeyCode::Esc)).expect("back");
    assert_eq!(app.screen, Screen::Projects);
    app.handle_key(key(KeyCode::Char('t')))
        .expect("reopen trash");
    app.handle_key(key(KeyCode::Char('d'))).expect("purge");
    assert!(matches!(
        app.modal.as_ref().map(|modal| &modal.modal),
        Some(Modal::PurgeTrashedConfirm { .. })
    ));
    app.handle_key(key(KeyCode::Char('y')))
        .expect("confirm purge");
    assert!(app.trash_items.is_empty());
    assert!(store.trash_list().expect("trash").is_empty());
    let _ = std::fs::remove_dir_all(&work);
}

/// A limits snapshot pinned relative to `now` so the rendered countdowns are
/// stable regardless of when the test runs.
fn limits_fixture() -> std::sync::Arc<crate::core::limits::LimitsSnapshot> {
    use crate::core::limits::{LimitWindow, LimitsSnapshot, ProviderLimits, ProviderState};

    let now = chrono::Utc::now().timestamp();
    let window = |label: &str, remaining: f64, resets_in: i64| LimitWindow {
        label: label.to_string(),
        remaining_percent: remaining,
        resets_at: Some(now + resets_in),
        rolling: false,
    };
    std::sync::Arc::new(LimitsSnapshot {
        fetched_at: now,
        providers: vec![
            ProviderLimits {
                provider: "claude".to_string(),
                state: ProviderState::Ready,
                windows: vec![
                    window("5h", 66.0, 3 * 3600 + 1830),
                    window("7d", 95.0, 6 * 86_400 + 11 * 3600 + 30),
                ],
                observed_at: None,
            },
            ProviderLimits {
                provider: "codex".to_string(),
                state: ProviderState::Ready,
                windows: vec![window("mon", 75.0, 18 * 86_400 + 3600)],
                observed_at: Some(now - 7 * 86_400 - 3600),
            },
            ProviderLimits {
                provider: "grok".to_string(),
                state: ProviderState::SignedOut,
                windows: Vec::new(),
                observed_at: None,
            },
        ],
    })
}

fn rendered_lines(app: &mut App, width: u16, height: u16) -> Vec<String> {
    render_at(app, width, height)
        .split("\n\n--- style runs ---")
        .next()
        .expect("frame text")
        .lines()
        .map(str::to_string)
        .collect()
}

#[test]
fn limits_row_sits_above_the_status_bar_and_lists_every_provider() {
    let (_dir, mut app) = populated_app();
    app.limits = Some(limits_fixture());

    let lines = rendered_lines(&mut app, 120, 28);
    let upper = &lines[lines.len() - 3];
    let lower = &lines[lines.len() - 2];
    let status = &lines[lines.len() - 1];

    // claude has both kinds of window, so the row is two lines: the 5h window
    // beside the name, the weekly one stacked under it.
    assert!(upper.contains("✳ claude 5h 66% ↻3h30m"), "{upper}");
    assert!(lower.contains("7d 95% ↻6d11h"), "{lower}");
    let column = |line: &str, text: &str| {
        unicode_width::UnicodeWidthStr::width(&line[..line.find(text).expect(text)])
    };
    assert_eq!(column(upper, "5h"), column(lower, "7d"), "{upper}\n{lower}");
    assert!(!lower.contains("claude"), "{lower}");
    // The cached codex reading shows its reset countdown beside the name.
    assert!(upper.contains("✺ codex mon 75% ↻18d  │"), "{upper}");
    assert!(upper.contains("✕ grok signed out"), "{upper}");
    // Separators line up across both lines.
    assert_eq!(column(upper, "│"), column(lower, "│"), "{upper}\n{lower}");
    // The status bar keeps the last line, and the board keeps its columns.
    assert!(status.contains("n new"), "{status}");
    assert!(lines[0].contains("To Do"), "{}", lines[0]);
    assert!(
        lines.iter().any(|line| line.contains("Question card")),
        "{lines:?}"
    );
}

#[test]
fn limits_row_stacks_weekly_windows_under_short_ones_snapshot() {
    let (_dir, mut app) = populated_app();
    app.limits = Some(limits_fixture());

    let lines = rendered_lines(&mut app, 100, 20);
    insta::assert_snapshot!(
        "limits_row_two_lines",
        lines[lines.len() - 3..lines.len() - 1].join("\n")
    );
}

#[test]
fn limits_row_drops_reset_times_then_names_as_the_terminal_narrows() {
    let (_dir, mut app) = populated_app();
    app.limits = Some(limits_fixture());

    // Full needs 70 columns, NoReset 58, Percent 26 (16 without grok, 6 for
    // claude alone) — 60 keeps the NoReset rung and 12 forces the row to drop
    // providers from the right.
    let medium = rendered_lines(&mut app, 60, 20);
    let medium_row = medium[medium.len() - 3..medium.len() - 1].join("\n");
    let narrow = rendered_lines(&mut app, 12, 20);
    let narrow_row = narrow[narrow.len() - 3..narrow.len() - 1].join("\n");

    assert!(medium_row.contains("claude 5h 66%"), "{medium_row}");
    assert!(medium_row.contains("7d 95%"), "{medium_row}");
    assert!(!medium_row.contains('↻'), "{medium_row}");
    // Too narrow even for names: icons and percentages only, and the providers
    // that no longer fit are dropped from the right.
    assert!(narrow_row.contains("✳ 66%"), "{narrow_row}");
    assert!(narrow_row.contains("95%"), "{narrow_row}");
    assert!(!narrow_row.contains("claude"), "{narrow_row}");
    assert!(!narrow_row.contains('✺'), "{narrow_row}");
    assert!(!narrow_row.contains('✕'), "{narrow_row}");
}

/// A window whose reset time has passed holds a percentage for a period that
/// is over — the row drops it instead of freezing yesterday's number, and says
/// so when nothing current is left.
#[test]
fn limits_row_drops_windows_that_have_already_reset() {
    use crate::core::limits::{LimitWindow, LimitsSnapshot, ProviderLimits, ProviderState};

    let (_dir, mut app) = populated_app();
    let now = chrono::Utc::now().timestamp();
    let window = |label: &str, remaining: f64, resets_at: i64| LimitWindow {
        label: label.to_string(),
        remaining_percent: remaining,
        resets_at: Some(resets_at),
        rolling: false,
    };
    app.limits = Some(std::sync::Arc::new(LimitsSnapshot {
        fetched_at: now,
        providers: vec![
            ProviderLimits {
                provider: "claude".to_string(),
                state: ProviderState::Ready,
                windows: vec![
                    window("5h", 1.0, now - 3_600),
                    // +12h keeps `format_span` on the "6d…" rung however far
                    // the render's clock drifts from the fixture's `now`.
                    window("7d", 95.0, now + 6 * 86_400 + 12 * 3_600),
                ],
                observed_at: None,
            },
            ProviderLimits {
                provider: "codex".to_string(),
                state: ProviderState::Ready,
                windows: vec![window("5h", 40.0, now - 60)],
                observed_at: Some(now - 86_400),
            },
        ],
    }));

    let lines = rendered_lines(&mut app, 120, 28);
    let row = &lines[lines.len() - 2];

    assert!(row.contains("✳ claude 7d 95% ↻6d"), "{row}");
    assert!(!row.contains("1%"), "{row}");
    // Every codex window has rolled over, so the segment says so instead of
    // showing a percentage for a period that is finished.
    assert!(row.contains("✺ codex stale"), "{row}");
    assert!(!row.contains("40%"), "{row}");
}

#[test]
fn limits_row_leaves_out_hidden_providers() {
    let (_dir, mut app) = populated_app();
    app.limits = Some(limits_fixture());
    app.settings.hidden_limits = vec!["codex".to_string(), "grok".to_string()];

    let lines = rendered_lines(&mut app, 120, 28);
    let upper = &lines[lines.len() - 3];
    assert!(upper.contains("✳ claude 5h 66%"), "{upper}");
    assert!(!upper.contains("codex"), "{upper}");
    assert!(!upper.contains("grok"), "{upper}");

    // Hiding every provider with an entry drops the row entirely.
    app.settings.hidden_limits.push("claude".to_string());
    let lines = rendered_lines(&mut app, 120, 28);
    assert!(!lines[lines.len() - 2].contains("claude"), "{lines:?}");
    assert!(!lines[lines.len() - 3].contains("claude"), "{lines:?}");
    assert!(lines[lines.len() - 1].contains("n new"), "{lines:?}");
}

#[test]
fn limits_row_stacks_yolo_day_window_under_its_hour_window() {
    use crate::core::limits::{LimitWindow, LimitsSnapshot, ProviderLimits, ProviderState};

    let (_dir, mut app) = populated_app();
    let now = chrono::Utc::now().timestamp();
    let window = |label: &str, remaining: f64, resets_in: i64| LimitWindow {
        label: label.to_string(),
        remaining_percent: remaining,
        resets_at: Some(now + resets_in),
        rolling: false,
    };
    app.limits = Some(std::sync::Arc::new(LimitsSnapshot {
        fetched_at: now,
        providers: vec![ProviderLimits {
            provider: "yolo".to_string(),
            state: ProviderState::Ready,
            windows: vec![
                window("1h", 70.0, 40 * 60 + 30),
                window("24h", 99.0, 14 * 3600 + 40 * 60 + 30),
            ],
            observed_at: None,
        }],
    }));

    let lines = rendered_lines(&mut app, 120, 28);
    let upper = &lines[lines.len() - 3];
    let lower = &lines[lines.len() - 2];
    assert!(upper.contains("↯ yolo 1h 70% ↻40m"), "{lines:?}");
    assert!(!upper.contains("24h"), "{lines:?}");
    assert!(lower.contains("24h 99% ↻14h40m"), "{lines:?}");
    let column = |line: &str, needle: &str| line[..line.find(needle).unwrap()].chars().count();
    assert_eq!(column(upper, "1h"), column(lower, "24h"), "{lines:?}");

    app.settings.hidden_limits = vec!["yolo".to_string()];
    let lines = rendered_lines(&mut app, 120, 28);
    assert!(!lines.iter().any(|line| line.contains("yolo")), "{lines:?}");
}

#[test]
fn limits_row_is_absent_without_a_snapshot_when_disabled_and_off_screen() {
    let (_dir, mut app) = populated_app();

    let bare = rendered_lines(&mut app, 120, 28);
    assert!(!bare[bare.len() - 2].contains("claude"), "{bare:?}");
    assert!(bare[bare.len() - 1].contains("n new"), "{bare:?}");

    app.limits = Some(limits_fixture());
    app.settings.show_limits = false;
    let disabled = rendered_lines(&mut app, 120, 28);
    assert!(
        !disabled[disabled.len() - 2].contains("claude"),
        "{disabled:?}"
    );

    app.settings.show_limits = true;
    app.screen = Screen::Sessions;
    let sessions = rendered_lines(&mut app, 120, 28);
    assert!(
        !sessions[sessions.len() - 2].contains("claude"),
        "{sessions:?}"
    );
}

#[test]
fn limits_row_renders_on_the_projects_screen() {
    let work = tempfile::tempdir().expect("work");
    let (_store, mut app) = projects_app(work.path(), None);
    app.limits = Some(limits_fixture());

    let lines = rendered_lines(&mut app, 120, 24);
    let row = &lines[lines.len() - 3];

    assert_eq!(app.screen, Screen::Projects);
    assert!(row.contains("✳ claude 5h 66%"), "{row}");
    assert!(lines[lines.len() - 1].contains("Enter open"), "{lines:?}");
}

#[test]
fn limits_row_registers_refresh_hitboxes_on_every_provider() {
    use crate::core::limits::{LimitWindow, LimitsSnapshot, ProviderLimits, ProviderState};

    let (_dir, mut app) = populated_app();
    let now = chrono::Utc::now().timestamp();
    let window = |label: &str, remaining: f64| LimitWindow {
        label: label.to_string(),
        remaining_percent: remaining,
        resets_at: Some(now + 86_400),
        rolling: false,
    };
    app.limits = Some(std::sync::Arc::new(LimitsSnapshot {
        fetched_at: now,
        providers: crate::core::limits::PROVIDERS
            .map(|provider| ProviderLimits {
                provider: provider.to_string(),
                state: ProviderState::Ready,
                windows: vec![window("5h", 66.0)],
                observed_at: None,
            })
            .into(),
    }));

    let lines = rendered_lines(&mut app, 160, 28);
    let row_index = lines.len() - 2;
    let row_y = row_index as u16;
    let row_text = &lines[row_index];

    let refresh_hit = |provider: &'static str| {
        app.hitboxes.iter().find(|hitbox| {
            hitbox.area.y == row_y
                && hitbox.action == HitAction::Action(UiAction::RefreshLimits(provider))
        })
    };
    // Each hitbox covers its provider's own text on the rendered row.
    let covers = |hitbox: &super::app::Hitbox, text: &str| {
        let byte = row_text.find(text).expect("provider text");
        let column = unicode_width::UnicodeWidthStr::width(&row_text[..byte]) as u16;
        hitbox.area.x <= column && column < hitbox.area.x + hitbox.area.width
    };
    for provider in crate::core::limits::PROVIDERS {
        let hit = refresh_hit(provider).unwrap_or_else(|| panic!("{provider} hitbox"));
        assert!(covers(hit, provider), "{hit:?} vs {row_text}");
    }
}

fn click_limits_segment(app: &mut App, provider: &'static str) {
    let hit = app
        .hitboxes
        .iter()
        .find(|hitbox| hitbox.action == HitAction::Action(UiAction::RefreshLimits(provider)))
        .copied()
        .unwrap_or_else(|| panic!("{provider} hitbox"));
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: hit.area.x,
        row: hit.area.y,
        modifiers: KeyModifiers::NONE,
    })
    .expect("click");
}

/// The click-refresh in-flight flag (`CLI_REFRESHING`) is one process-wide
/// static shared by every test in the binary. Tests that force it around
/// their ticks hold this lock, so a parallel test cannot flip it between a
/// `force_provider_refresh_in_flight` call and the `tick` that reads it.
static LIMITS_REFRESH_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn limits_refresh_lock() -> std::sync::MutexGuard<'static, ()> {
    LIMITS_REFRESH_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[test]
fn clicking_claude_limits_segment_reports_a_refresh_in_the_status() {
    let (_dir, mut app) = populated_app();
    app.limits = Some(limits_fixture());
    let _ = render_at(&mut app, 120, 28);

    click_limits_segment(&mut app, "claude");

    assert!(
        app.status.contains("Refreshing claude limits"),
        "{}",
        app.status
    );
}

#[test]
fn limits_refresh_status_returns_to_ready_after_update() {
    let _refresh = limits_refresh_lock();
    crate::core::limits::force_provider_refresh_in_flight(false);
    let (_dir, mut app) = populated_app();
    app.limits = Some(limits_fixture());
    let _ = render_at(&mut app, 120, 28);

    crate::core::limits::force_provider_refresh_in_flight(true);
    click_limits_segment(&mut app, "grok");
    assert_eq!(app.status, "Refreshing grok limits…");

    app.tick().expect("tick while refreshing");
    assert_eq!(app.status, "Refreshing grok limits…");

    crate::core::limits::force_provider_refresh_in_flight(false);
    app.tick().expect("tick after refresh");
    assert_eq!(app.status, "grok limits not refreshed: signed out");

    app.expire_limits_status_at(Instant::now() + Duration::from_secs(4));
    assert_eq!(app.status, "TUI ready");
}

/// "updated" only when the provider now holds live numbers: a refresh that
/// leaves days-old data on the row says so instead.
#[test]
fn limits_refresh_status_reports_stale_data_honestly() {
    let _refresh = limits_refresh_lock();
    crate::core::limits::force_provider_refresh_in_flight(false);
    let (_dir, mut app) = populated_app();
    app.limits = Some(limits_fixture());
    let _ = render_at(&mut app, 120, 28);

    for (provider, expected) in [
        ("claude", "claude limits updated"),
        (
            "codex",
            "codex limits not refreshed: showing data from 7d ago",
        ),
    ] {
        crate::core::limits::force_provider_refresh_in_flight(true);
        click_limits_segment(&mut app, provider);
        crate::core::limits::force_provider_refresh_in_flight(false);
        app.tick().expect("tick after refresh");
        assert_eq!(app.status, expected);
        app.expire_limits_status_at(Instant::now() + Duration::from_secs(4));
        assert_eq!(app.status, "TUI ready");
    }
}

#[test]
fn review_editor_focus_status_returns_to_ready() {
    let (_dir, mut app) = app_with_board();
    let task = app.ops.create_task(NewTask::titled("Edit review")).unwrap();
    app.ops.set_review_edits(&task.id, "abcdef").unwrap();
    app.ops.move_task(&task.id, "review", false).unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    app.focused_column = review_column(&app);
    app.focused_card = 0;
    app.handle_key(key(KeyCode::Enter)).unwrap();
    assert_eq!(app.detail.as_ref().unwrap().focus, DetailFocus::Thread);
    app.handle_key(key(KeyCode::Tab)).unwrap();

    assert_eq!(app.detail.as_ref().unwrap().focus, DetailFocus::Edits);
    assert_eq!(app.status, "Review editor focused");

    app.tick().expect("arm notice timer");
    assert_eq!(app.status, "Review editor focused");

    app.expire_transient_status_at(Instant::now() + Duration::from_secs(4));
    assert_eq!(app.status, "TUI ready");
    assert_eq!(app.detail.as_ref().unwrap().focus, DetailFocus::Edits);
}

#[test]
fn action_status_returns_to_ready_after_notice_window() {
    let (_dir, mut app) = app_with_board();
    app.status = "Created TASK-001".to_string();
    app.tick().expect("arm notice timer");
    assert_eq!(app.status, "Created TASK-001");

    app.expire_transient_status_at(Instant::now() + Duration::from_secs(4));
    assert_eq!(app.status, "TUI ready");
}

#[test]
fn projects_idle_status_does_not_expire() {
    let store_dir = tempfile::tempdir().expect("tempdir");
    let store = ProjectStore::at(store_dir.path());
    let mut app = loaded_projects_at(store, None, None).expect("projects app");
    assert_eq!(app.status, "Projects");
    app.expire_transient_status_at(Instant::now() + Duration::from_secs(4));
    assert_eq!(app.status, "Projects");
}

#[test]
fn limits_progress_status_does_not_expire_while_refreshing() {
    let _refresh = limits_refresh_lock();
    crate::core::limits::force_provider_refresh_in_flight(true);
    let (_dir, mut app) = populated_app();
    app.limits = Some(limits_fixture());
    let _ = render_at(&mut app, 120, 28);
    click_limits_segment(&mut app, "grok");
    assert_eq!(app.status, "Refreshing grok limits…");

    app.expire_transient_status_at(Instant::now() + Duration::from_secs(4));
    assert_eq!(app.status, "Refreshing grok limits…");
    crate::core::limits::force_provider_refresh_in_flight(false);
}

/// Tab four times from the Title field lands on Chain to in the task form.
fn open_new_task_on_chain(app: &mut App) {
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    for _ in 0..4 {
        app.handle_key(key(KeyCode::Tab)).expect("tab");
    }
    assert_eq!(
        app.modal.as_ref().expect("modal").active_field(),
        DialogField::ChainTo
    );
}

fn type_text(app: &mut App, text: &str) {
    for character in text.chars() {
        app.handle_key(key(KeyCode::Char(character))).expect("type");
    }
}

#[test]
fn chain_filter_narrows_options_and_keeps_selection_on_a_match() {
    let (_dir, mut app) = populated_app();
    open_new_task_on_chain(&mut app);
    // TASK-002 sits in Review, so only TASK-001 is offered as a chain target.
    let modal = app.modal.as_ref().expect("modal");
    assert_eq!(modal.visible_options(DialogField::ChainTo).len(), 2);

    type_text(&mut app, "question");
    let modal = app.modal.as_ref().expect("modal");
    let visible = modal.visible_options(DialogField::ChainTo);
    assert_eq!(visible.len(), 1, "only the question card matches");
    assert_eq!(modal.chain_selected, visible[0]);
    assert_eq!(modal.chain_text().as_deref(), Some("TASK-001"));

    // Backspacing back to nothing keeps every option available again.
    for _ in 0.."question".len() {
        app.handle_key(key(KeyCode::Backspace)).expect("backspace");
    }
    let modal = app.modal.as_ref().expect("modal");
    assert_eq!(modal.chain_filter, "");
    assert_eq!(modal.visible_options(DialogField::ChainTo).len(), 2);
}

#[test]
fn chain_filter_matches_the_default_entry_too() {
    let (_dir, mut app) = populated_app();
    open_new_task_on_chain(&mut app);
    type_text(&mut app, "no ch");
    let modal = app.modal.as_ref().expect("modal");
    assert_eq!(modal.visible_options(DialogField::ChainTo), vec![0]);
    assert_eq!(modal.chain_text(), None, "\"No chain\" carries no value");
}

#[test]
fn enter_on_a_single_filter_match_selects_it_and_stays() {
    let (_dir, mut app) = populated_app();
    open_new_task_on_chain(&mut app);
    type_text(&mut app, "question");
    app.handle_key(key(KeyCode::Enter)).expect("enter");

    let modal = app.modal.as_ref().expect("modal");
    assert_eq!(modal.chain_text().as_deref(), Some("TASK-001"));
    assert_eq!(
        modal.active_field(),
        DialogField::ChainTo,
        "Enter commits the match without leaving the block"
    );
    assert_eq!(modal.filter_error, None);
}

#[test]
fn enter_without_filter_matches_marks_the_section_and_holds_focus() {
    let (_dir, mut app) = populated_app();
    open_new_task_on_chain(&mut app);
    let before = app.modal.as_ref().expect("modal").chain_text();
    type_text(&mut app, "zzz");
    app.handle_key(key(KeyCode::Enter)).expect("enter");

    let modal = app.modal.as_ref().expect("modal");
    assert!(modal.visible_options(DialogField::ChainTo).is_empty());
    assert_eq!(modal.filter_error, Some(DialogField::ChainTo));
    assert_eq!(
        modal.active_field(),
        DialogField::ChainTo,
        "focus stays put"
    );
    assert_eq!(modal.chain_text(), before, "nothing was selected");

    // Editing the filter clears the error colouring again.
    app.handle_key(key(KeyCode::Backspace)).expect("backspace");
    assert_eq!(app.modal.as_ref().expect("modal").filter_error, None);
}

#[test]
fn enter_on_a_selector_with_no_options_raises_no_error() {
    let (_dir, mut app) = populated_app();
    open_new_task_on_chain(&mut app);
    // An empty list is not a filter miss: Enter inside raises no error.
    app.modal.as_mut().expect("modal").set_chain_options(vec![]);
    app.handle_key(key(KeyCode::Enter)).expect("step inside");
    app.handle_key(key(KeyCode::Enter)).expect("enter");

    let modal = app.modal.as_ref().expect("modal");
    assert_eq!(modal.filter_error, None);
    assert_eq!(modal.active_field(), DialogField::ChainTo);
}

#[test]
fn selecting_an_option_clears_the_filter_error() {
    let (_dir, mut app) = populated_app();
    open_new_task_on_chain(&mut app);
    type_text(&mut app, "zzz");
    app.handle_key(key(KeyCode::Enter)).expect("enter");
    assert_eq!(
        app.modal.as_ref().expect("modal").filter_error,
        Some(DialogField::ChainTo)
    );

    app.modal
        .as_mut()
        .expect("modal")
        .select_option(DialogField::ChainTo, 1);
    assert_eq!(app.modal.as_ref().expect("modal").filter_error, None);
}

#[test]
fn leaving_a_selector_clears_its_filter() {
    let (_dir, mut app) = populated_app();
    open_new_task_on_chain(&mut app);
    type_text(&mut app, "question");
    let selected = app.modal.as_ref().expect("modal").chain_selected;
    assert_eq!(
        app.modal
            .as_ref()
            .expect("modal")
            .visible_options(DialogField::ChainTo)
            .len(),
        1
    );

    app.handle_key(key(KeyCode::Tab)).expect("tab away");
    app.handle_key(key(KeyCode::BackTab)).expect("tab back");
    let modal = app.modal.as_ref().expect("modal");
    assert_eq!(modal.active_field(), DialogField::ChainTo);
    assert_eq!(
        modal.chain_filter, "",
        "the filter does not outlive a visit"
    );
    assert_eq!(modal.visible_options(DialogField::ChainTo).len(), 2);
    assert_eq!(modal.chain_selected, selected, "the pick itself survives");
}

#[test]
fn leaving_a_selector_clears_the_filter_error_too() {
    let (_dir, mut app) = populated_app();
    open_new_task_on_chain(&mut app);
    type_text(&mut app, "zzz");
    app.handle_key(key(KeyCode::Enter)).expect("enter");
    assert_eq!(
        app.modal.as_ref().expect("modal").filter_error,
        Some(DialogField::ChainTo)
    );

    app.handle_key(key(KeyCode::Tab)).expect("tab away");
    let modal = app.modal.as_ref().expect("modal");
    assert_eq!(modal.filter_error, None);
    assert_eq!(modal.chain_filter, "");
}

#[test]
fn backend_filters_like_the_other_long_selectors() {
    let (_dir, mut app) = populated_app();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    app.modal
        .as_mut()
        .expect("modal")
        .focus_field(DialogField::AgentSettings);
    app.handle_key(key(KeyCode::Enter)).expect("open popup");
    let count = app.modal.as_ref().expect("modal").backend_options.len();
    assert!(count > 1, "fixture backends: {count}");

    type_text(&mut app, "default");
    let modal = app.modal.as_ref().expect("modal");
    assert_eq!(modal.visible_options(DialogField::Backend), vec![0]);

    app.handle_key(key(KeyCode::Enter)).expect("enter");
    let modal = app.modal.as_ref().expect("modal");
    assert_eq!(modal.backend_selected, 0);
    assert_eq!(
        modal.active_field(),
        DialogField::Backend,
        "Enter stays inside"
    );
    app.handle_key(key(KeyCode::Esc)).expect("leave the block");
    let modal = app.modal.as_ref().expect("modal");
    assert!(modal.popup_open(), "Esc inside a block keeps the popup");
    assert_eq!(modal.backend_filter, "");
}

#[test]
fn short_selectors_take_typed_characters_as_no_filter() {
    let (_dir, mut app) = populated_app();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    app.modal
        .as_mut()
        .expect("modal")
        .focus_field(DialogField::AgentSettings);
    app.handle_key(key(KeyCode::Enter)).expect("open popup");
    let field = DialogField::Effort;
    app.modal.as_mut().expect("modal").focus_field(field);
    let before = app.modal.as_ref().expect("modal").visible_options(field);
    type_text(&mut app, "zz");
    let modal = app.modal.as_ref().expect("modal");
    assert_eq!(modal.field_filter(field), None, "{field:?} has no filter");
    assert_eq!(modal.visible_options(field), before);
}

#[test]
fn filtered_selector_click_resolves_to_the_unfiltered_option_index() {
    let (_dir, mut app) = populated_app();
    open_new_task_on_chain(&mut app);
    type_text(&mut app, "task-");
    let _ = render_at(&mut app, 100, 60);
    // "task-" matches only the To Do TASK-001; TASK-002 sits in Review and is
    // not offered.
    let expected = app.modal.as_ref().expect("modal").chain_options[1]
        .value
        .clone();

    let hit = modal_hitbox(
        &app,
        HitAction::ModalOption {
            field: DialogField::ChainTo,
            index: 1,
        },
    );
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: hit.x,
        row: hit.y,
        modifiers: KeyModifiers::NONE,
    })
    .expect("click option");
    let modal = app.modal.as_ref().expect("modal");
    assert_eq!(modal.chain_selected, 1);
    assert_eq!(modal.chain_text(), expected);
    assert!(
        !app.hitboxes.iter().any(|hitbox| hitbox.action
            == HitAction::ModalOption {
                field: DialogField::ChainTo,
                index: 0,
            }),
        "the filtered-out \"No chain\" row is not clickable"
    );
}

#[test]
fn title_enter_stays_and_description_enter_writes_a_newline() {
    let (_dir, mut app) = populated_app();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    type_text(&mut app, "Title text");
    app.handle_key(key(KeyCode::Enter)).expect("enter on title");
    assert_eq!(
        app.modal.as_ref().expect("modal").active_field(),
        DialogField::Title,
        "Enter never walks out of a block"
    );
    app.handle_key(key(KeyCode::Tab)).expect("into description");
    assert_eq!(
        app.modal.as_ref().expect("modal").active_field(),
        DialogField::Description
    );
    assert_eq!(
        app.modal.as_ref().expect("modal").title_text(),
        "Title text"
    );

    type_text(&mut app, "first");
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT))
        .expect("shift enter");
    type_text(&mut app, "second");
    app.handle_key(key(KeyCode::Enter)).expect("plain enter");
    type_text(&mut app, "third");
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT))
        .expect("alt enter");
    type_text(&mut app, "fourth");
    assert_eq!(
        app.modal.as_ref().expect("modal").description_text(),
        "first\nsecond\nthird\nfourth"
    );
    assert_eq!(
        app.modal.as_ref().expect("modal").active_field(),
        DialogField::Description
    );

    app.handle_key(key(KeyCode::Tab)).expect("tab on body");
    assert_eq!(
        app.modal.as_ref().expect("modal").active_field(),
        DialogField::AgentSettings
    );
}

#[test]
fn new_task_mode_toggles_save_on_the_task() {
    let (_dir, mut app) = populated_app();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    app.modal
        .as_mut()
        .expect("modal")
        .title
        .insert_str("Per-task bots");
    // Title → Description → AgentSettings → Readonly.
    for _ in 0..3 {
        app.handle_key(key(KeyCode::Tab)).expect("tab");
    }
    assert_eq!(
        app.modal.as_ref().expect("modal").active_field(),
        DialogField::Permission
    );
    app.handle_key(key(KeyCode::Char(' '))).expect("space");
    app.handle_key(key(KeyCode::Down)).expect("down");
    assert_eq!(
        app.modal.as_ref().expect("modal").active_field(),
        DialogField::ChainTo
    );

    // The orchestration opt-ins live in the nested Options popup.
    app.handle_key(key(KeyCode::Tab)).expect("tab to options");
    assert_eq!(
        app.modal.as_ref().expect("modal").active_field(),
        DialogField::TaskOptions
    );
    app.handle_key(key(KeyCode::Enter)).expect("open options");
    assert!(app.modal.as_ref().expect("modal").popup_open());
    for (field, toggle) in [
        (DialogField::Silence, true),
        (DialogField::UseOrchestrator, true),
        (DialogField::UsePromptmax, true),
        (DialogField::UseDesigner, true),
        (DialogField::UseReviewer, true),
        (DialogField::PlannedLaunch, false),
        (DialogField::LaunchTime, false),
    ] {
        assert_eq!(app.modal.as_ref().expect("modal").active_field(), field);
        if toggle {
            app.handle_key(key(KeyCode::Char(' '))).expect("space");
        }
        app.handle_key(key(KeyCode::Down)).expect("down");
    }
    // Focus landed on the popup's Save button; Enter stages the options.
    assert_eq!(
        app.modal.as_ref().expect("modal").active_field(),
        DialogField::Confirm
    );
    app.handle_key(key(KeyCode::Enter)).expect("save popup");
    assert!(!app.modal.as_ref().expect("modal").popup_open());
    assert_eq!(
        app.modal.as_ref().expect("modal").active_field(),
        DialogField::TaskOptions
    );

    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::Confirm);
    app.handle_key(key(KeyCode::Enter)).expect("save");

    let created = app
        .ops
        .list_tasks(None, Some("Per-task bots"), "created", "asc")
        .unwrap()
        .into_iter()
        .find(|task| task.title == "Per-task bots")
        .expect("created task");
    assert_eq!(created.permission(), Some("readonly"));
    assert!(created.silence);
    assert!(created.use_orchestrator);
    assert!(created.use_promptmax);
    assert!(created.use_designer);
    assert!(created.use_reviewer);
}

#[test]
fn task_runner_override_can_be_saved_and_cleared_to_inherit() {
    use crate::core::config::Runner;
    let (_dir, mut app) = populated_app();
    app.handle_key(key(KeyCode::Char('n'))).unwrap();
    type_text(&mut app, "Runner override");
    app.modal.as_mut().unwrap().focus_field(DialogField::Runner);
    app.handle_key(key(KeyCode::Left)).unwrap();
    assert_eq!(
        app.modal.as_ref().unwrap().runner,
        None,
        "picking ignores ←"
    );
    app.handle_key(key(KeyCode::Enter)).unwrap();
    app.handle_key(key(KeyCode::Left)).unwrap();
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::Confirm);
    app.handle_key(key(KeyCode::Enter)).unwrap();
    let task = app
        .ops
        .list_tasks(None, Some("Runner override"), "created", "asc")
        .unwrap()
        .into_iter()
        .find(|task| task.title == "Runner override")
        .unwrap();
    assert_eq!(task.runner, Some(Runner::Mobile));
    app.modal = Some(ModalState::for_task(
        Modal::EditTask {
            task_id: task.id.clone(),
        },
        &task,
    ));
    app.modal.as_mut().unwrap().focus_field(DialogField::Runner);
    app.handle_key(key(KeyCode::Enter)).unwrap();
    app.handle_key(key(KeyCode::Right)).unwrap();
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::Confirm);
    app.handle_key(key(KeyCode::Enter)).unwrap();
    assert_eq!(app.ops.get_task(&task.id).unwrap().unwrap().runner, None);
}

#[test]
fn enter_still_submits_and_cancels_from_the_form_buttons() {
    let (_dir, mut app) = populated_app();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    type_text(&mut app, "Enter submits");
    app.modal
        .as_mut()
        .expect("modal")
        .focus_field(DialogField::Confirm);
    app.handle_key(key(KeyCode::Enter)).expect("enter");
    assert!(app.modal.is_none(), "Save button still submits on Enter");
    assert!(
        app.board
            .columns
            .iter()
            .flat_map(|column| column.tasks.iter())
            .any(|task| task.title == "Enter submits")
    );
}

#[test]
fn model_filter_survives_a_catalog_refresh_and_stays_on_a_visible_option() {
    let (_dir, mut app) = populated_app();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    app.modal
        .as_mut()
        .expect("modal")
        .focus_field(DialogField::AgentSettings);
    app.handle_key(key(KeyCode::Enter)).expect("open popup");
    app.modal
        .as_mut()
        .expect("modal")
        .focus_field(DialogField::Model);
    let modal = app.modal.as_mut().expect("modal");
    modal.set_model_options(vec![
        SelectOption {
            label: "Default model".to_string(),
            value: None,
        },
        SelectOption {
            label: "sonnet".to_string(),
            value: Some("sonnet".to_string()),
        },
        SelectOption {
            label: "opus".to_string(),
            value: Some("opus".to_string()),
        },
    ]);
    type_text(&mut app, "opus");
    let modal = app.modal.as_ref().expect("modal");
    assert_eq!(modal.model_text().as_deref(), Some("opus"));

    // A warmed catalog replaces the list; the typed filter must still hold.
    let modal = app.modal.as_mut().expect("modal");
    modal.set_model_options(vec![
        SelectOption {
            label: "Default model".to_string(),
            value: None,
        },
        SelectOption {
            label: "opus-4".to_string(),
            value: Some("opus-4".to_string()),
        },
    ]);
    let modal = app.modal.as_ref().expect("modal");
    assert_eq!(modal.model_filter, "opus");
    assert_eq!(modal.visible_options(DialogField::Model), vec![1]);
    assert_eq!(modal.model_text().as_deref(), Some("opus-4"));
}

#[test]
fn chain_filter_renders_matches_and_the_empty_filter_error() {
    let (_dir, mut app) = populated_app();
    open_new_task_on_chain(&mut app);
    type_text(&mut app, "task-00");
    insta::assert_snapshot!("chain_filter_matches", render_at(&mut app, 80, 24));

    type_text(&mut app, "9");
    app.handle_key(key(KeyCode::Enter)).expect("enter");
    insta::assert_snapshot!("chain_filter_no_matches", render_at(&mut app, 80, 24));
}

// ------------------------------------------------------- queued run phase

#[test]
fn queued_design_and_review_phases_render_phase_badges() {
    let (_dir, mut app) = app_with_board();
    let mut queued = app.ops.create_task(NewTask::titled("Queued task")).unwrap();
    queued.run_phase = Some(RunPhase::Queued);
    app.ops.storage.save_task(&queued).unwrap();
    let mut design = app.ops.create_task(NewTask::titled("Design task")).unwrap();
    design.run_phase = Some(RunPhase::Design);
    app.ops.storage.save_task(&design).unwrap();
    let mut review = app
        .ops
        .create_task(NewTask::titled("Bot review task"))
        .unwrap();
    review.run_phase = Some(RunPhase::Review);
    app.ops.storage.save_task(&review).unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();

    let output = render_at(&mut app, 120, 30);
    assert!(output.contains("⏸ queued"), "queued badge missing");
    assert!(output.contains("✎ design"), "design badge missing");
    assert!(output.contains("⚖ review"), "review badge missing");
    insta::assert_snapshot!("phase_queued_badges", output);
}

#[test]
fn a_woken_pause_renders_the_queued_badge() {
    let (dir, mut app) = app_with_board();
    // The state a paused task is left in when its wait ends: the old session
    // is closed and cleared, and the task parks in the queue.
    let mut paused = app.ops.create_task(NewTask::titled("Woken pause")).unwrap();
    SessionManager::new(dir.path())
        .link_session(&paused.id, "ses-paused-1")
        .unwrap();
    paused.status = TaskStatus::InProgress;
    paused.run_phase = Some(RunPhase::Queued);
    paused.session = None;
    app.ops.storage.save_task(&paused).unwrap();
    SessionManager::new(dir.path())
        .close_session("ses-paused-1")
        .unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();

    let output = render_at(&mut app, 120, 24);
    assert!(
        output.contains("⏸ queued"),
        "a woken pause must wear the queued badge:\n{output}"
    );
    assert!(
        !output.contains("✖ crashed"),
        "a parked task owns no session and must not read crashed:\n{output}"
    );
    insta::assert_snapshot!("paused_woken_to_queued_card", output);
}

#[test]
fn live_session_shows_running_even_if_phase_is_still_queued() {
    let (dir, mut app) = app_with_board();
    let mut running = app
        .ops
        .create_task(NewTask::titled("Queued but live"))
        .unwrap();
    SessionManager::new(dir.path())
        .link_session(&running.id, "ses-q-live")
        .unwrap();
    running.session = Some("ses-q-live".to_string());
    running.status = TaskStatus::InProgress;
    running.run_phase = Some(RunPhase::Queued);
    app.ops.storage.save_task(&running).unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();

    let output = render_at(&mut app, 120, 24);
    assert!(
        output.contains("▶ running"),
        "a live session must not wear the queued badge:\n{output}"
    );
    assert!(
        !output.contains("⏸ queued"),
        "queued is waiting-for-a-slot, not a live overlay:\n{output}"
    );
    assert!(!output.contains("✖ crashed"));
}

#[test]
fn live_design_session_shows_the_design_badge() {
    let (dir, mut app) = app_with_board();
    let mut design = app
        .ops
        .create_task(NewTask::titled("Designing now"))
        .unwrap();
    SessionManager::new(dir.path())
        .link_session(&design.id, "ses-design-live")
        .unwrap();
    design.session = Some("ses-design-live".to_string());
    design.status = TaskStatus::InProgress;
    design.run_phase = Some(RunPhase::Design);
    app.ops.storage.save_task(&design).unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();

    let output = render_at(&mut app, 120, 24);
    assert!(
        output.contains("✎ design"),
        "design badge missing:\n{output}"
    );
    // TASK-300: a live design session now also gets the role-colored
    // "▶ running" row under the phase badge (the badge keeps naming the phase).
    assert!(
        output.contains("▶ running"),
        "design phase must still show the running row:\n{output}"
    );
}

#[test]
fn detail_meta_shows_the_run_phase() {
    let (_dir, mut app) = app_with_board();
    app.settings.detail_header_expanded = true;
    let task = app
        .ops
        .create_task(NewTask::titled("Detail phase"))
        .unwrap();
    app.ops.enqueue_task(&task.id).unwrap().unwrap();
    let queued = app.ops.get_task(&task.id).unwrap().unwrap();
    assert_eq!(queued.run_phase, Some(RunPhase::Queued));
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    // The enqueued card sits in the In Progress column now.
    assert_eq!(app.board.columns[1].tasks.len(), 1);
    app.focused_column = 1;
    app.handle_key(key(KeyCode::Enter)).expect("open detail");
    assert_eq!(app.screen, Screen::Detail);

    let output = render_at(&mut app, 100, 40);
    assert!(
        output.contains("Status: in_progress · queued"),
        "status line with phase missing"
    );
    insta::assert_snapshot!("phase_queued_detail_meta", output);
}

#[test]
fn q_toggles_enqueue_and_dequeue() {
    let (_dir, mut app) = app_with_board();
    let task = app.ops.create_task(NewTask::titled("Toggle me")).unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();

    // Enqueue: To Do moves to In Progress queued, nothing launches.
    app.handle_key(key(KeyCode::Char('Q'))).unwrap();
    let current = app.ops.get_task(&task.id).unwrap().unwrap();
    assert_eq!(current.status, TaskStatus::InProgress);
    assert_eq!(current.run_phase, Some(RunPhase::Queued));
    assert_eq!(
        app.status,
        "Queued TASK-001 — the dispatcher starts it when a slot frees"
    );

    // Dequeue: back to a plain idle In Progress task for manual `r`. The
    // card jumped to the In Progress column, so follow it before pressing Q.
    assert_eq!(app.board.columns[1].tasks.len(), 1);
    app.focused_column = 1;
    app.focused_card = 0;
    app.handle_key(key(KeyCode::Char('Q'))).unwrap();
    let current = app.ops.get_task(&task.id).unwrap().unwrap();
    assert_eq!(current.run_phase, None);
    assert_eq!(current.status, TaskStatus::InProgress);
}

#[test]
fn q_does_nothing_where_the_queue_has_no_meaning() {
    let (_dir, mut app) = app_with_board();
    let task = app.ops.create_task(NewTask::titled("Finished")).unwrap();
    app.ops.move_task(&task.id, "done", false).unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    // Follow the card into the Done column.
    app.focused_column = 3;
    app.focused_card = 0;
    let before = app.status.clone();

    assert_eq!(
        app.queue_action_for(&app.current_task().unwrap()),
        None,
        "the hint bar offers nothing here, so the key must do nothing"
    );
    app.handle_key(key(KeyCode::Char('Q'))).unwrap();

    let current = app.ops.get_task(&task.id).unwrap().unwrap();
    assert_eq!(current.status, TaskStatus::Done);
    assert_eq!(current.run_phase, None);
    assert_eq!(app.status, before, "no error banner from an unbound key");
}

#[test]
fn chain_and_interactive_badges_follow_the_column() {
    let (_dir, mut app) = app_with_board();
    let make = |title: &str| {
        app.ops
            .create_task(NewTask {
                title: title.to_string(),
                interactive: true,
                chained_to: Some("TASK-154".to_string()),
                ..Default::default()
            })
            .unwrap()
    };
    let todo = make("Chained starter");
    let running = make("Chained running");
    app.ops
        .move_task(&running.id, "in_progress", false)
        .unwrap();
    let review = make("Chained review");
    app.ops.move_task(&review.id, "review", false).unwrap();
    let done = make("Chained done");
    app.ops.move_task(&done.id, "done", false).unwrap();
    let archived = make("Chained archived");
    app.ops.move_task(&archived.id, "archive", false).unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();

    let badge_labels = |app: &App, id: &str| {
        let task = app.ops.get_task(id).unwrap().unwrap();
        super::card::badges(&task, None, app)
            .into_iter()
            .map(|(label, _)| label)
            .collect::<Vec<_>>()
    };

    let todo_badges = badge_labels(&app, &todo.id);
    assert!(
        todo_badges.iter().any(|label| label == "☑ interactive"),
        "interactive badge missing on To Do: {todo_badges:?}"
    );
    assert!(
        todo_badges.iter().any(|label| label == "↪ chain -> 154"),
        "chain badge must name its target on To Do: {todo_badges:?}"
    );

    let running_badges = badge_labels(&app, &running.id);
    assert!(
        running_badges.iter().any(|label| label == "☑ interactive"),
        "interactive badge missing on In Progress: {running_badges:?}"
    );
    assert!(
        !running_badges.iter().any(|label| label.contains("chain")),
        "chain badge must hide on In Progress: {running_badges:?}"
    );

    for id in [&review.id, &done.id, &archived.id] {
        let labels = badge_labels(&app, id);
        assert!(
            !labels
                .iter()
                .any(|label| label.contains("interactive") || label.contains("chain")),
            "chain/interactive badges must hide past In Progress: {labels:?}"
        );
    }

    let output = render_at(&mut app, 200, 30);
    assert!(
        output.contains("↪ chain -> 154"),
        "chain target missing on the board:\n{output}"
    );
}

#[test]
fn graph_badges_show_planning_and_waiting_nodes() {
    let (_dir, mut app) = app_with_board();
    let planner = app
        .ops
        .create_task(NewTask {
            title: "Big feature".to_string(),
            use_orchestrator: true,
            ..Default::default()
        })
        .unwrap();
    let node = app
        .ops
        .create_task(NewTask {
            title: "Planned node".to_string(),
            depends_on: vec![planner.id.clone()],
            ..Default::default()
        })
        .unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();

    let badge_labels = |app: &App, id: &str| {
        let task = app.ops.get_task(id).unwrap().unwrap();
        super::card::badges(&task, None, app)
            .into_iter()
            .map(|(label, _)| label)
            .collect::<Vec<_>>()
    };

    let planner_badges = badge_labels(&app, &planner.id);
    assert!(
        planner_badges.iter().any(|label| label == "◧ plan"),
        "a task that still owes a plan is marked: {planner_badges:?}"
    );
    let node_badges = badge_labels(&app, &node.id);
    assert!(
        node_badges.iter().any(|label| label == "⇢ after 1"),
        "a waiting node names how many edges hold it: {node_badges:?}"
    );

    // Once the plan is in, the planner is the join node instead.
    let mut planned = app.ops.get_task(&planner.id).unwrap().unwrap();
    planned.orchestrated = true;
    planned.depends_on = vec![node.id.clone()];
    app.ops.storage.save_task(&planned).unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    let planner_badges = badge_labels(&app, &planner.id);
    assert!(
        planner_badges.iter().any(|label| label == "◧ joins 1"),
        "the join node is distinguished from a plain waiting node: {planner_badges:?}"
    );
    assert!(
        !planner_badges.iter().any(|label| label == "◧ plan"),
        "a planned task does not still advertise a pending plan: {planner_badges:?}"
    );

    let output = render_at(&mut app, 200, 30);
    assert!(output.contains("⇢ after 1"), "board:\n{output}");
}

#[test]
fn design_and_review_marks_last_until_the_stage_completes() {
    let dir = tempfile::tempdir().expect("tempdir");
    Storage::new(dir.path()).init_board().expect("init board");
    std::fs::write(
        dir.path().join(".kanban/config.yaml"),
        "notifications:\n  enabled: false\nauto_launch:\n  enabled: false\nagents:\n  opencode:\n    command: /nonexistent/opencode-disabled-for-tests\norchestration:\n  designer:\n    enabled: true\n  reviewer:\n    enabled: true\n",
    )
    .expect("quiet config");
    let app = App::new(dir.path()).expect("create app");

    let labels = |app: &App, id: &str| {
        let task = app.ops.get_task(id).unwrap().unwrap();
        super::card::badges(&task, None, app)
            .into_iter()
            .map(|(label, _)| label)
            .collect::<Vec<_>>()
    };

    // Project-wide bots: a fresh To Do task carries both pending marks.
    let task = app.ops.create_task(NewTask::titled("Pipelined")).unwrap();
    let todo = labels(&app, &task.id);
    assert!(
        todo.iter().any(|label| label == "✎ design"),
        "design mark missing on To Do: {todo:?}"
    );
    assert!(
        todo.iter().any(|label| label == "⚖ review"),
        "review mark missing on To Do: {todo:?}"
    );

    // The design stage completed (`designed`) → design mark drops, review
    // stays pending.
    let mut done_designing = app.ops.get_task(&task.id).unwrap().unwrap();
    done_designing.designed = true;
    app.ops.storage.save_task(&done_designing).unwrap();
    let mid = labels(&app, &task.id);
    assert!(
        !mid.iter().any(|label| label == "✎ design"),
        "design mark must drop once designed: {mid:?}"
    );
    assert!(
        mid.iter().any(|label| label == "⚖ review"),
        "review mark must stay until bot review completes: {mid:?}"
    );

    // While a stage's bot actually runs (phase set, no live session yet) the
    // active phase badge shows it and no duplicate mark is added.
    let mut designing = app.ops.get_task(&task.id).unwrap().unwrap();
    designing.designed = false;
    designing.run_phase = Some(RunPhase::Design);
    app.ops.storage.save_task(&designing).unwrap();
    let active = labels(&app, &task.id);
    assert_eq!(
        active.iter().filter(|label| **label == "✎ design").count(),
        1,
        "active design badge must not be duplicated: {active:?}"
    );

    // Review landed: past In Progress neither mark survives.
    app.ops.move_task(&task.id, "review", false).unwrap();
    let review = labels(&app, &task.id);
    assert!(
        !review
            .iter()
            .any(|label| label == "✎ design" || label == "⚖ review"),
        "stage marks must hide past In Progress: {review:?}"
    );
}

#[test]
fn per_task_bot_opt_in_shows_marks_with_bots_off() {
    let (_dir, app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask {
            title: "Opted in".to_string(),
            use_designer: true,
            use_reviewer: true,
            ..Default::default()
        })
        .unwrap();
    let labels = |app: &App, id: &str| {
        let task = app.ops.get_task(id).unwrap().unwrap();
        super::card::badges(&task, None, app)
            .into_iter()
            .map(|(label, _)| label)
            .collect::<Vec<_>>()
    };
    let marks = labels(&app, &task.id);
    assert!(
        marks.iter().any(|label| label == "✎ design"),
        "per-task designer opt-in must show the design mark: {marks:?}"
    );
    assert!(
        marks.iter().any(|label| label == "⚖ review"),
        "per-task reviewer opt-in must show the review mark: {marks:?}"
    );

    // A plain task on the same board (bots off) carries neither mark.
    let plain = app.ops.create_task(NewTask::titled("No bots")).unwrap();
    let plain_marks = labels(&app, &plain.id);
    assert!(
        !plain_marks
            .iter()
            .any(|label| label == "✎ design" || label == "⚖ review"),
        "marks must require the bot or the opt-in: {plain_marks:?}"
    );
}

/// Hold while seeding, polling, or rendering against the process-wide update
/// cache, so parallel tests cannot wipe a seeded status or see it mid-test.
fn update_cache_guard() -> std::sync::MutexGuard<'static, ()> {
    crate::core::update::CACHE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn force_update_cache(version: Option<&str>) {
    let status = version.map(|version| {
        std::sync::Arc::new(crate::core::update::UpdateStatus {
            checked_at: 1_787_000_000,
            latest_version: version.to_string(),
            tag: format!("v{version}"),
            asset_url: Some("https://example.com/kanban4ai.tar.gz".to_string()),
            checksum_url: None,
            notes_url: "https://example.com/notes".to_string(),
            published_at: Some(chrono::Utc::now().timestamp() - 20 * 24 * 3600),
            dismissed_version: None,
        })
    });
    crate::core::update::force_cache(status);
}

fn update_banner(version: &str) -> String {
    format!("↑ kanban4ai {version} available - open Settings to update")
}

fn global_settings_app() -> (tempfile::TempDir, App) {
    let dir = tempfile::tempdir().expect("store");
    let store = ProjectStore::at(dir.path());
    let app = loaded_projects_at(store, None, None).expect("projects app");
    (dir, app)
}

fn open_global_settings(app: &mut App) {
    app.handle_key(key(KeyCode::Char('s')))
        .expect("global settings");
    assert!(
        matches!(
            app.modal.as_ref().map(|modal| &modal.modal),
            Some(Modal::GlobalSettings)
        ),
        "s must open the global settings dialog"
    );
}

#[test]
fn global_prompt_tab_saves_both_instruction_fields() {
    let (dir, mut app) = global_settings_app();
    open_global_settings(&mut app);
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::Description);
    for code in [KeyCode::Char('A'), KeyCode::Enter, KeyCode::Char('B')] {
        app.handle_key(key(code)).unwrap();
    }
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::SubagentInstructions);
    for code in [KeyCode::Char('C'), KeyCode::Enter, KeyCode::Char('D')] {
        app.handle_key(key(code)).unwrap();
    }
    app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(app.modal.is_none(), "{}", app.status);
    let global = ProjectStore::at(dir.path()).load_global_config().unwrap();
    assert_eq!(global.instructions, "A\nB");
    assert_eq!(global.subagent_instructions, "C\nD");
}

#[test]
fn update_banner_shows_once_persists_dismissal_and_reopens_on_newer() {
    let _cache = update_cache_guard();
    force_update_cache(Some("9.9.9"));
    let (_dir, mut app) = app_with_board();
    app.poll_update_banner();
    assert_eq!(app.status, update_banner("9.9.9"));

    // Showing persisted the dismissal in the process-wide cache, so a
    // relaunch (a fresh App here) does not nag again for the same version.
    let (_dir2, mut relaunched) = app_with_board();
    relaunched.poll_update_banner();
    assert_eq!(relaunched.status, "TUI ready");

    // A newer tag reopens the banner.
    force_update_cache(Some("9.10.0"));
    relaunched.poll_update_banner();
    assert_eq!(relaunched.status, update_banner("9.10.0"));
    force_update_cache(None);
}

#[test]
fn update_available_banner_snapshot() {
    let _cache = update_cache_guard();
    force_update_cache(Some("9.9.9"));
    let (_dir, mut app) = app_with_board();
    app.poll_update_banner();
    let rendered = render_at(&mut app, 96, 28);
    assert!(
        rendered.contains(&update_banner("9.9.9")),
        "banner missing from the status bar:\n{rendered}"
    );
    insta::assert_snapshot!("update_available", rendered);
    force_update_cache(None);
}

#[test]
fn global_settings_updates_rows_snapshot() {
    let _cache = update_cache_guard();
    force_update_cache(Some("9.9.9"));
    let (_dir, mut app) = global_settings_app();
    open_global_settings(&mut app);
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::UpdateCheckOnOpen);
    let rendered = render_at(&mut app, 96, 36);
    assert!(
        rendered.contains("kanban4ai 9.9.9 available (released 20d ago)"),
        "{rendered}"
    );
    assert!(rendered.contains("[ Check now ]"), "{rendered}");
    assert!(rendered.contains("[ Update now ]"), "{rendered}");
    assert!(
        rendered.contains("check for updates when kanban4ai opens"),
        "{rendered}"
    );
    insta::assert_snapshot!("global_settings_updates", rendered);
    force_update_cache(None);
}

#[test]
fn global_settings_up_to_date_row_hides_update_button() {
    let _cache = update_cache_guard();
    force_update_cache(Some(crate::core::update::installed_version()));
    let (_dir, mut app) = global_settings_app();
    open_global_settings(&mut app);
    let rendered = render_at(&mut app, 96, 28);
    assert!(
        rendered.contains(&format!(
            "kanban4ai {} - up to date",
            crate::core::update::installed_version()
        )),
        "{rendered}"
    );
    assert!(!rendered.contains("[ Update now ]"), "{rendered}");
    force_update_cache(None);
}

#[test]
fn global_settings_check_now_failure_shows_reason_row() {
    let _cache = update_cache_guard();
    let (_dir, mut app) = global_settings_app();
    open_global_settings(&mut app);
    // cfg(test) makes check_latest fail without a network request, which is
    // exactly the failure row this test wants to see.
    app.dispatch(UiAction::CheckUpdates).expect("check now");
    assert!(
        app.modal
            .as_ref()
            .expect("dialog stays open")
            .update_check_error
            .is_some(),
        "the failure must reach the dialog state"
    );
    let rendered = render_at(&mut app, 96, 28);
    assert!(rendered.contains("Check failed:"), "{rendered}");
    assert!(!rendered.contains("[ Update now ]"), "{rendered}");
    force_update_cache(None);
}

#[test]
fn global_settings_check_on_open_toggle_persists() {
    let (dir, mut app) = {
        let _cache = update_cache_guard();
        global_settings_app()
    };
    open_global_settings(&mut app);
    {
        let modal = app.modal.as_mut().expect("dialog");
        assert!(modal.update_check_on_open, "default is on");
        modal.focus_field(DialogField::UpdateCheckOnOpen);
        modal.input(key(KeyCode::Char(' ')));
        assert!(!modal.update_check_on_open);
        modal.field_index = modal.fields().len() - 2;
    }
    app.handle_key(key(KeyCode::Enter)).expect("save");
    assert!(app.modal.is_none(), "save closes the dialog");
    let saved = ProjectStore::at(dir.path())
        .load_global_config()
        .expect("reload global config");
    assert!(!saved.update_check_on_open());
}

#[test]
fn isolation_and_conflict_badges_follow_integration_state() {
    let (_dir, mut app) = app_with_board();
    let mut isolated = app
        .ops
        .create_task(NewTask::titled("Isolated work"))
        .unwrap();
    isolated.worktree = Some("TASK-001".to_string());
    isolated.branch = Some("kanban/TASK-001".to_string());
    isolated.base_commit = Some("0123456789abcdef".to_string());
    app.ops.storage.save_task(&isolated).unwrap();

    let mut conflict = app
        .ops
        .create_task(NewTask::titled("Conflicted work"))
        .unwrap();
    conflict.worktree = Some("TASK-002".to_string());
    conflict.branch = Some("kanban/TASK-002".to_string());
    conflict.base_commit = Some("0123456789abcdef".to_string());
    conflict.integration = IntegrationState::Conflict;
    app.ops.storage.save_task(&conflict).unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();

    let labels = |id: &str| {
        let task = app.ops.get_task(id).unwrap().unwrap();
        super::card::badges(&task, None, &app)
            .into_iter()
            .map(|(label, _)| label)
            .collect::<Vec<_>>()
    };

    let isolated_badges = labels(&isolated.id);
    assert!(
        isolated_badges.iter().any(|label| label == "⑂ worktree"),
        "worktree badge missing: {isolated_badges:?}"
    );
    assert!(
        !isolated_badges
            .iter()
            .any(|label| label.contains("conflict")),
        "plain worktree badge must not claim conflict: {isolated_badges:?}"
    );

    let conflict_badges = labels(&conflict.id);
    assert!(
        conflict_badges.iter().any(|label| label == "⚠ conflict"),
        "conflict badge missing: {conflict_badges:?}"
    );
    assert!(
        !conflict_badges
            .iter()
            .any(|label| label.contains("worktree")),
        "conflict displaces the plain worktree badge: {conflict_badges:?}"
    );

    let output = render_at(&mut app, 120, 30);
    assert!(output.contains("⚠ conflict"), "conflict badge not rendered");
}

#[test]
fn conflict_detail_shows_worktree_branch_base_and_urgent_rerun() {
    let (dir, mut app) = app_with_board();
    app.settings.detail_header_expanded = true;
    let task = app
        .ops
        .create_task(NewTask::titled("Landing went sideways"))
        .unwrap();
    app.ops.move_task(&task.id, "review", false).unwrap();
    let mut task = app.ops.get_task(&task.id).unwrap().unwrap();
    task.worktree = Some("TASK-001".to_string());
    task.branch = Some("kanban/TASK-001".to_string());
    task.base_commit = Some("0123456789abcdef".to_string());
    task.integration = IntegrationState::Conflict;
    task.review_edits = "conflict in src/main.rs: base abc, ours def, theirs 123".to_string();
    app.ops.storage.save_task(&task).unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    app.focused_column = 2; // Review
    app.focused_card = 0;

    app.handle_key(key(KeyCode::Enter)).expect("open detail");
    let output = render_at(&mut app, 100, 32).replace(&dir.path().display().to_string(), "<board>");
    assert!(output.contains("Worktree: <board>"), "{output}");
    assert!(output.contains("Branch: kanban/TASK-001"), "{output}");
    assert!(output.contains("Base: 0123456"), "{output}");
    assert!(
        output.contains("⚠ Integration conflict"),
        "conflict action line missing: {output}"
    );
    assert!(output.contains("[ Re-run ^R ]"), "{output}");
    insta::assert_snapshot!("isolation_conflict_detail", output);
}

#[test]
fn project_settings_shows_isolation_availability() {
    let (_dir, mut app) = app_with_board();
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");
    {
        let modal = app.modal.as_mut().expect("settings");
        modal.focus_field(DialogField::IsolationStatus);
    }
    let output = render_at(&mut app, 80, 24);
    // The test board's work folder is not a git repository, so the probe has
    // a deterministic answer here.
    assert!(
        output.contains("Worktree isolation:"),
        "isolation row missing: {output}"
    );
    assert!(output.contains("unavailable"), "{output}");
    insta::assert_snapshot!("settings_isolation_status", output);
}

/// The one-row custom answer preview windows its tail so the text cursor
/// stays visible on long answers instead of being truncated away.
#[test]
fn answer_preview_windows_to_keep_the_cursor_visible() {
    let (_dir, mut app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask::titled("Long answer"))
        .expect("task");
    app.ops
        .ask_question(&task.id, "Only?", "agent", vec![])
        .expect("ask");
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    app.handle_key(key(KeyCode::Enter)).expect("open detail");
    app.handle_key(key(KeyCode::Tab)).expect("focus answer");
    // 60 chars: wider than the 50-column panel's 31-column answer area.
    for character in "headmark zzzzzzzzzz zzzzzzzzzz zzzzzzzzzz zzzzzzzzzz tailmark".chars() {
        app.handle_key(key(KeyCode::Char(character)))
            .expect("type answer");
    }
    let rendered = render_at(&mut app, 50, 24);
    assert!(
        rendered.contains("tailmark"),
        "cursor end must stay visible: {rendered}"
    );
    assert!(
        !rendered.contains("headmark"),
        "the overflowed head must be scrolled off: {rendered}"
    );
}

// ---------------------------------------------------------------------------
// Global configs: "Inherit from global" checkboxes.
// ---------------------------------------------------------------------------

const INHERIT_TEST_GLOBAL: &str = r#"tui:
  task_sort: updated_at_desc
auto_launch:
  role: orchestrator
  subagent_model: executor_cheap
agents:
  opencode:
    command: /nonexistent/opencode-disabled-for-tests
orchestration:
  max_running_total: 7
  designer:
    enabled: true
    backend: claude
"#;

/// A board inside a store layout so it inherits from `<store>/config.yaml`.
/// The project file holds dormant values that differ from the global ones.
fn inherit_settings_app(inherit: bool) -> (tempfile::TempDir, App) {
    let store = tempfile::tempdir().expect("store");
    let data_root = store.path().join("projects").join("demo");
    Storage::new(&data_root).init_board().expect("init board");
    std::fs::write(store.path().join("config.yaml"), INHERIT_TEST_GLOBAL).expect("global");
    std::fs::write(
        data_root.join(".kanban/config.yaml"),
        format!(
            "tui:\n  name: Inheriting\n  task_sort: task_number\nauto_launch:\n  enabled: false\n  role: executor\n  subagent_model: same\n\
             agents:\n  opencode:\n    command: /nonexistent/opencode-disabled-for-tests\n\
             orchestration:\n  max_running_total: 2\n  designer:\n    enabled: false\n\
             inherit:\n  agent: {inherit}\n  limits: {inherit}\n  common: {inherit}\n  \
             task_sort: {inherit}\n  designer: {inherit}\n  reviewer: {inherit}\n  \
             executor: {inherit}\n"
        ),
    )
    .expect("project config");
    let app = App::new(&data_root).expect("create app");
    (store, app)
}

fn raw_project_config(app: &App) -> serde_yaml_ng::Value {
    serde_yaml_ng::from_str(&std::fs::read_to_string(&app.ops.config.config_file).unwrap()).unwrap()
}

#[test]
fn project_subagent_limit_can_override_global_and_rejects_zero() {
    let (_store, mut app) = inherit_settings_app(true);
    app.handle_key(key(KeyCode::Char('s'))).unwrap();
    let modal = app.modal.as_mut().unwrap();
    modal.focus_field(DialogField::InheritSubagents);
    assert!(!modal.field_enabled(DialogField::SubagentMaxParallel));
    app.handle_key(key(KeyCode::Char(' '))).unwrap();

    let save = KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL);
    let modal = app.modal.as_mut().unwrap();
    assert!(modal.field_enabled(DialogField::SubagentMaxParallel));
    *modal.subagent_max_parallel = TextArea::new(vec!["0".into()]);
    app.handle_key(save).unwrap();
    let modal = app.modal.as_mut().unwrap();
    assert_eq!(modal.active_field(), DialogField::SubagentMaxParallel);
    assert!(modal.error.as_deref().unwrap().contains("at least 1"));
    *modal.subagent_max_parallel = TextArea::new(vec!["2".into()]);
    app.handle_key(save).unwrap();

    assert!(app.modal.is_none(), "{}", app.status);
    assert_eq!(
        raw_project_config(&app)["inherit"]["subagents"].as_bool(),
        Some(false)
    );
    assert_eq!(
        app.ops
            .config
            .get_orchestration()
            .unwrap()
            .subagents
            .max_parallel_per_parent,
        2
    );
}

#[test]
fn inherited_groups_show_global_values_and_cannot_be_focused() {
    let (_store, mut app) = inherit_settings_app(true);
    assert_eq!(
        app.settings.task_sort, "updated_at_desc",
        "board sorts by global"
    );
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");
    let modal = app.modal.as_ref().expect("settings");
    assert_eq!(modal.max_running_total.lines()[0], "7");
    assert!(modal.designer_enabled);
    assert_eq!(modal.task_sort_text().as_deref(), Some("updated_at_desc"));
    assert!(!modal.field_enabled(DialogField::SpawnMaxChildren));
    assert!(!modal.field_enabled(DialogField::AgentSettings));
    assert!(modal.field_enabled(DialogField::InheritAgent));
    assert!(modal.field_enabled(DialogField::Theme));

    // Disabled rows are not clickable. The page scrolls: bring the limits
    // group into view first.
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::InheritLimits);
    let _ = render_at(&mut app, 120, 60);
    assert!(
        !app.hitboxes
            .iter()
            .any(|hitbox| hitbox.action == HitAction::ModalField(DialogField::MaxRunningTotal))
    );
    assert!(
        app.hitboxes
            .iter()
            .any(|hitbox| hitbox.action == HitAction::ModalField(DialogField::InheritLimits))
    );
}

#[test]
fn inherited_settings_tab_renders_dimmed_global_values() {
    let (_store, mut app) = inherit_settings_app(true);
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");
    app.modal
        .as_mut()
        .unwrap()
        .set_settings_tab(SettingsTab::Designer);
    insta::assert_snapshot!(
        "settings_tab_designer_inherited",
        render_at(&mut app, 80, 24)
    );
}

#[test]
fn unticking_a_group_saves_its_shown_values_and_leaves_inherited_groups_alone() {
    let (_store, mut app) = inherit_settings_app(true);
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");
    {
        let modal = app.modal.as_mut().unwrap();
        modal.focus_field(DialogField::InheritLimits);
    }
    app.handle_key(key(KeyCode::Char(' ')))
        .expect("untick limits");
    {
        let modal = app.modal.as_mut().unwrap();
        assert!(!modal.field_enabled(DialogField::SpawnMaxChildren));
        assert!(modal.field_enabled(DialogField::MaxRunningTotal));
        // Unticking keeps the global value as the project's starting point.
        assert_eq!(modal.max_running_total.lines()[0], "7");
        modal.focus_field(DialogField::Confirm);
    }
    app.handle_key(key(KeyCode::Enter)).expect("save");
    assert!(app.modal.is_none(), "{:?}", app.status);

    let raw = raw_project_config(&app);
    assert_eq!(raw["inherit"]["limits"].as_bool(), Some(false));
    assert_eq!(raw["inherit"]["designer"].as_bool(), Some(true));
    assert_eq!(raw["orchestration"]["max_running_total"].as_i64(), Some(7));
    // Inherited groups keep their dormant project values on disk.
    assert_eq!(
        raw["orchestration"]["designer"]["enabled"].as_bool(),
        Some(false)
    );
    assert_eq!(raw["tui"]["task_sort"].as_str(), Some("task_number"));
    // ...while the board keeps reading the global ones.
    let orch = app.ops.config.get_orchestration().unwrap();
    assert!(orch.designer.enabled);
    assert_eq!(orch.max_running_total, 7);
    assert_eq!(app.settings.task_sort, "updated_at_desc");
}

#[test]
fn ticking_a_group_shows_global_values_and_save_keeps_the_project_keys() {
    let (_store, mut app) = inherit_settings_app(false);
    assert_eq!(app.settings.task_sort, "task_number");
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");
    {
        let modal = app.modal.as_mut().unwrap();
        assert!(!modal.designer_enabled);
        modal.focus_field(DialogField::InheritDesigner);
    }
    app.handle_key(key(KeyCode::Char(' ')))
        .expect("tick designer");
    {
        let modal = app.modal.as_mut().unwrap();
        assert!(modal.designer_enabled, "the global value is shown");
        assert_eq!(
            modal.backend_text_for(AgentSlot::Designer).as_deref(),
            Some("claude")
        );
        assert!(!modal.field_enabled(DialogField::DesignerEnabled));
        modal.focus_field(DialogField::InheritTaskSort);
    }
    app.handle_key(key(KeyCode::Char(' ')))
        .expect("tick task sort");
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::Confirm);
    app.handle_key(key(KeyCode::Enter)).expect("save");
    assert!(app.modal.is_none(), "{:?}", app.status);

    let raw = raw_project_config(&app);
    assert_eq!(raw["inherit"]["designer"].as_bool(), Some(true));
    assert_eq!(raw["inherit"]["limits"].as_bool(), Some(false));
    assert_eq!(
        raw["orchestration"]["designer"]["enabled"].as_bool(),
        Some(false),
        "ticking never overwrites the project's own values"
    );
    assert!(app.ops.config.get_orchestration().unwrap().designer.enabled);
    assert_eq!(app.settings.task_sort, "updated_at_desc");
}

#[test]
fn global_settings_edit_and_save_the_inheritable_groups() {
    let (dir, mut app) = global_settings_app();
    open_global_settings(&mut app);
    {
        let modal = app.modal.as_mut().unwrap();
        assert!(modal.fields().contains(&DialogField::MaxRunningTotal));
        assert!(!modal.fields().contains(&DialogField::InheritLimits));
        assert!(!modal.fields().contains(&DialogField::Title));
        *modal.spawn_max_children = TextArea::new(vec!["12".to_string()]);
        *modal.max_running_total = TextArea::new(vec!["9".to_string()]);
        modal.set_settings_tab(SettingsTab::Designer);
        assert_eq!(modal.active_field(), DialogField::DesignerEnabled);
    }
    app.modal
        .as_mut()
        .unwrap()
        .set_settings_tab(SettingsTab::Common);
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::AgentSettings);
    app.handle_key(key(KeyCode::Enter))
        .expect("open agent settings");
    {
        let modal = app.modal.as_mut().unwrap();
        *modal.role = TextArea::new(vec!["orchestrator".into()]);
        *modal.subagent_model = TextArea::new(vec!["executor_cheap".into()]);
    }
    app.handle_key(ctrl_key(KeyCode::Char('s')))
        .expect("stage agent settings");
    app.modal
        .as_mut()
        .unwrap()
        .set_settings_tab(SettingsTab::Designer);
    app.handle_key(key(KeyCode::Char(' ')))
        .expect("enable designer");
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::Confirm);
    app.handle_key(key(KeyCode::Enter)).expect("save");
    assert!(app.modal.is_none(), "{:?}", app.status);

    let saved = ProjectStore::at(dir.path()).load_global_config().unwrap();
    assert_eq!(
        saved.orchestration["subagents"]["max_children"].as_u64(),
        Some(12)
    );
    assert_eq!(saved.orchestration["max_running_total"].as_i64(), Some(9));
    assert_eq!(
        saved.orchestration["designer"]["enabled"].as_bool(),
        Some(true)
    );
    assert_eq!(
        saved.auto_launch["default_agent"].as_str(),
        Some("opencode")
    );
    assert_eq!(saved.auto_launch["role"].as_str(), Some("orchestrator"));
    assert_eq!(
        saved.auto_launch["subagent_model"].as_str(),
        Some("executor_cheap")
    );
    // Project-only orchestration never lands in the global file.
    assert!(!saved.orchestration.contains_key("isolation"));
    assert!(!saved.orchestration.contains_key("orchestrator"));
}

#[test]
fn project_agent_settings_inherit_and_round_trip() {
    let (store, mut app) = inherit_settings_app(true);
    app.handle_key(key(KeyCode::Char('s'))).unwrap();
    {
        let modal = app.modal.as_ref().unwrap();
        assert!(!modal.field_enabled(DialogField::AgentSettings));
        assert_eq!(modal.role.lines()[0], "orchestrator");
        assert_eq!(modal.subagent_model.lines()[0], "executor_cheap");
    }
    // Unticking inheritance starts from the values currently shown (the global ones).
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::InheritAgent);
    app.handle_key(key(KeyCode::Char(' '))).unwrap();
    {
        let modal = app.modal.as_ref().unwrap();
        assert!(modal.field_enabled(DialogField::AgentSettings));
        assert_eq!(modal.role.lines()[0], "orchestrator");
        assert_eq!(modal.subagent_model.lines()[0], "executor_cheap");
    }
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::AgentSettings);
    app.handle_key(key(KeyCode::Enter)).unwrap();
    assert_eq!(
        app.modal.as_ref().unwrap().fields(),
        &[
            DialogField::Backend,
            DialogField::Model,
            DialogField::Effort,
            DialogField::AgentRole,
            DialogField::SubagentModel,
        ]
    );
    // Enter opens each role/model block; Space then cycles its value.
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::AgentRole);
    app.handle_key(key(KeyCode::Enter)).unwrap();
    app.handle_key(key(KeyCode::Char(' '))).unwrap();
    app.handle_key(key(KeyCode::Tab)).unwrap();
    app.handle_key(key(KeyCode::Enter)).unwrap();
    app.handle_key(key(KeyCode::Char(' '))).unwrap();
    {
        let modal = app.modal.as_ref().unwrap();
        assert_eq!(modal.role.lines()[0], "executor");
        assert_eq!(modal.subagent_model.lines()[0], "same");
    }
    app.handle_key(ctrl_key(KeyCode::Char('s'))).unwrap();
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::Confirm);
    app.handle_key(key(KeyCode::Enter)).unwrap();
    assert!(app.modal.is_none(), "{}", app.status);

    let raw = raw_project_config(&app);
    assert_eq!(raw["inherit"]["agent"].as_bool(), Some(false));
    assert_eq!(raw["auto_launch"]["role"].as_str(), Some("executor"));
    assert_eq!(raw["auto_launch"]["subagent_model"].as_str(), Some("same"));

    let mut reopened = App::new(&store.path().join("projects/demo")).unwrap();
    reopened.handle_key(key(KeyCode::Char('s'))).unwrap();
    {
        let modal = reopened.modal.as_ref().unwrap();
        assert!(modal.field_enabled(DialogField::AgentSettings));
        assert_eq!(modal.role.lines()[0], "executor");
        assert_eq!(modal.subagent_model.lines()[0], "same");
    }
    // Ticking inheritance back on shows the global values again.
    reopened
        .modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::InheritAgent);
    reopened.handle_key(key(KeyCode::Char(' '))).unwrap();
    {
        let modal = reopened.modal.as_ref().unwrap();
        assert!(!modal.field_enabled(DialogField::AgentSettings));
        assert_eq!(modal.role.lines()[0], "orchestrator");
        assert_eq!(modal.subagent_model.lines()[0], "executor_cheap");
    }
}

#[test]
fn detail_analytics_panel_sums_runs_and_tokens() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::new(dir.path()).unwrap();
    app.settings.detail_header_expanded = true;
    let task = app
        .ops
        .create_task(NewTask {
            title: "Analytics card".to_string(),
            ..Default::default()
        })
        .unwrap();
    let at = |minutes: i64| {
        crate::core::timefmt::format(&(task.created_at + chrono::Duration::minutes(minutes)))
    };
    let events = [
        format!(
            r#"{{"kind":"phase","ts":"{}","task_id":"{}","phase":"running","edge":"enter"}}"#,
            at(1),
            task.id
        ),
        format!(
            r#"{{"kind":"phase","ts":"{}","task_id":"{}","phase":"running","edge":"exit"}}"#,
            at(41),
            task.id
        ),
        format!(
            r#"{{"kind":"usage","ts":"{}","task_id":"{}","session_id":"ses-a","tokens":1,"input":1200000,"output":45600,"cache_read":1080000,"cache_write":0}}"#,
            at(41),
            task.id
        ),
        format!(
            r#"{{"kind":"phase","ts":"{}","task_id":"{}","phase":"running","edge":"enter"}}"#,
            at(50),
            task.id
        ),
        format!(
            r#"{{"kind":"phase","ts":"{}","task_id":"{}","phase":"running","edge":"exit"}}"#,
            at(55),
            task.id
        ),
    ];
    let stats_dir = dir.path().join(".kanban/stats");
    std::fs::create_dir_all(&stats_dir).unwrap();
    std::fs::write(stats_dir.join("events.jsonl"), events.join("\n")).unwrap();

    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    app.clamp_focus();
    app.handle_key(key(KeyCode::Enter)).unwrap();

    let rendered = render_snapshot(&mut app);
    assert!(
        rendered.contains("│Time 45m · 2 runs │ Input 120.0k · Cache R 1.1M · Cache W 0 · Output 45.6k · Cache hit 90.0%"),
        "analytics row missing:\n{rendered}"
    );
    let wide = render_at(&mut app, 160, 28);
    // The card's model is openai/gpt-5.5, so output weighs 8×:
    // 120_000 + 1_080_000×0.1 + 45_600×8 = 592_800.
    assert!(
        wide.contains(
            "Input 120.0k · Cache R 1.1M · Cache W 0 · Output 45.6k · Cache hit 90.0% · ≈592.8k eq"
        ),
        "full analytics line missing:\n{wide}"
    );
    insta::assert_snapshot!("detail_analytics_split", wide);
}

/// The task's limit shares get a second Analytics row: one value per role,
/// in the role colors, grouped by provider and window.
#[test]
fn detail_analytics_panel_shows_limit_shares_per_role() {
    use crate::core::limit_share::LimitShare;
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::new(dir.path()).unwrap();
    app.settings.detail_header_expanded = true;
    app.ops
        .create_task(NewTask {
            title: "Limit shares".to_string(),
            ..Default::default()
        })
        .unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    app.clamp_focus();
    app.handle_key(key(KeyCode::Enter)).unwrap();
    let share = |provider: &str, label: &str, role: &str, percent: f64| LimitShare {
        provider: provider.to_string(),
        label: label.to_string(),
        role: role.to_string(),
        percent,
    };
    app.detail.as_mut().unwrap().analytics.limit_shares = vec![
        share("claude", "5h", "designer", 0.42),
        share("claude", "5h", "executor", 3.1),
        share("claude", "7d", "executor", 0.02),
        share("codex", "7d", "reviewer", 1.25),
    ];

    let rendered = render_snapshot(&mut app);
    assert!(
        rendered.contains("│Limits claude 5h ✎0.4% ▶3.1% · 7d ▶<0.1% │ codex 7d ⚖1.2%"),
        "limit shares row missing:\n{rendered}"
    );
    insta::assert_snapshot!("detail_analytics_limit_shares", rendered);
}

/// Inside a text field Up/Down only move the caret, at its edges too; while
/// picking blocks they walk the form. Confirm and Cancel share a row.
#[test]
fn arrows_inside_text_never_leave_the_block() {
    let (_dir, mut app) = app_with_board();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    let active = |app: &App| app.modal.as_ref().expect("modal").active_field();
    assert_eq!(active(&app), DialogField::Title);
    app.handle_key(key(KeyCode::Up)).expect("up on first");
    assert_eq!(active(&app), DialogField::Title);

    // Typing steps inside the title; the arrows then stay there.
    type_text(&mut app, "Title");
    app.handle_key(key(KeyCode::Down)).expect("down");
    app.handle_key(key(KeyCode::Down)).expect("down");
    assert_eq!(active(&app), DialogField::Title);
    app.handle_key(key(KeyCode::Esc)).expect("out");
    app.handle_key(key(KeyCode::Down))
        .expect("pick description");
    assert_eq!(active(&app), DialogField::Description);
    assert!(!app.modal.as_ref().unwrap().is_editing());

    app.handle_key(key(KeyCode::Enter)).expect("inside");
    type_text(&mut app, "ab");
    app.handle_key(key(KeyCode::Enter)).expect("newline");
    type_text(&mut app, "cd");
    for _ in 0..3 {
        app.handle_key(key(KeyCode::Up)).expect("up");
    }
    assert_eq!(active(&app), DialogField::Description);
    assert_eq!(
        app.modal.as_ref().unwrap().description.cursor(),
        ratatui_textarea::DataCursor(0, 0)
    );
    for _ in 0..3 {
        app.handle_key(key(KeyCode::Down)).expect("down");
    }
    assert_eq!(active(&app), DialogField::Description);
    assert_eq!(
        app.modal.as_ref().unwrap().description.cursor(),
        ratatui_textarea::DataCursor(1, 2)
    );
    app.handle_key(key(KeyCode::Esc)).expect("out");
    app.handle_key(key(KeyCode::Down)).expect("next block");
    assert_eq!(active(&app), DialogField::AgentSettings);

    // Confirm and Cancel share a row: Up from Cancel skips Confirm, Down
    // from the buttons stays put.
    app.modal.as_mut().unwrap().focus_field(DialogField::Cancel);
    app.handle_key(key(KeyCode::Down)).expect("down on buttons");
    assert_eq!(active(&app), DialogField::Cancel);
    app.handle_key(key(KeyCode::Up)).expect("leave buttons");
    assert!(!matches!(
        active(&app),
        DialogField::Confirm | DialogField::Cancel
    ));
}

/// Up from the top of the review editor climbs back to the thread.
#[test]
fn up_from_review_editor_top_returns_to_thread() {
    let (_dir, mut app) = open_focused_review_editor("ab\ncd");
    app.handle_key(key(KeyCode::Down)).expect("second row");
    app.handle_key(key(KeyCode::Up)).expect("caret moves");
    assert_eq!(app.detail.as_ref().unwrap().focus, DetailFocus::Edits);
    app.handle_key(key(KeyCode::Home)).expect("home");
    app.handle_key(key(KeyCode::Up)).expect("leave editor");
    assert_eq!(app.detail.as_ref().unwrap().focus, DetailFocus::Thread);
}

/// Terminal cell where `needle` starts inside `area`, for ASCII-only rows.
fn find_text_in(
    buffer: &ratatui::buffer::Buffer,
    area: ratatui::layout::Rect,
    needle: &str,
) -> (u16, u16) {
    (area.y..area.bottom())
        .find_map(|y| {
            let row: String = (area.x..area.right())
                .map(|x| symbol_at(buffer, x, y))
                .collect();
            row.find(needle)
                .map(|byte| (area.x + row[..byte].chars().count() as u16, y))
        })
        .unwrap_or_else(|| panic!("{needle:?} not drawn in {area:?}"))
}

#[test]
fn clicking_a_text_field_places_the_caret_under_the_pointer() {
    let (_dir, mut app) = app_with_board();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    {
        let modal = app.modal.as_mut().expect("modal");
        modal
            .description
            .insert_str("first line\nsecond words here\nthird");
        modal
            .description
            .move_cursor(ratatui_textarea::CursorMove::Top);
        modal
            .description
            .move_cursor(ratatui_textarea::CursorMove::Head);
    }
    let buffer = rendered_buffer(&mut app, 120, 40);
    let description = modal_hitbox(&app, HitAction::ModalField(DialogField::Description));
    let (x, y) = find_text_in(&buffer, description, "words");
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), x + 2, y))
        .expect("click description");
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), x + 2, y))
        .expect("release");
    let modal = app.modal.as_ref().expect("modal");
    assert_eq!(modal.active_field(), DialogField::Description);
    assert_eq!(modal.description.cursor(), (1, "second wo".len()));
    assert!(modal.description.selection_range().is_none());
    assert!(
        app.take_pending_copy().is_none(),
        "a plain click copies nothing"
    );

    // Past the end of a short line the caret lands at that line's end.
    let (x, y) = find_text_in(&buffer, description, "third");
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), x + 30, y))
        .expect("click after text");
    assert_eq!(
        app.modal.as_ref().unwrap().description.cursor(),
        (2, "third".len())
    );
}

#[test]
fn clicking_a_horizontally_scrolled_field_accounts_for_the_scroll() {
    let (_dir, mut app) = app_with_board();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    let title = format!("{}MARK-tail", "x".repeat(200));
    app.modal.as_mut().expect("modal").title.insert_str(&title);
    let buffer = rendered_buffer(&mut app, 120, 40);
    let field = modal_hitbox(&app, HitAction::ModalField(DialogField::Title));
    let (x, y) = find_text_in(&buffer, field, "MARK");
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), x + 1, y))
        .expect("click title");
    assert_eq!(
        app.modal.as_ref().unwrap().title.cursor(),
        (0, title.find("MARK").unwrap() + 1)
    );
}

#[test]
fn dragging_inside_a_text_field_selects_and_copies() {
    let (_dir, mut app) = app_with_board();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    {
        let modal = app.modal.as_mut().expect("modal");
        modal.description.insert_str("alpha beta\ngamma delta");
    }
    let buffer = rendered_buffer(&mut app, 120, 40);
    let description = modal_hitbox(&app, HitAction::ModalField(DialogField::Description));
    let (from_x, from_y) = find_text_in(&buffer, description, "beta");
    let (to_x, to_y) = find_text_in(&buffer, description, "delta");
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        from_x,
        from_y,
    ))
    .expect("press");
    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        to_x + 3,
        to_y,
    ))
    .expect("drag");
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), to_x + 3, to_y))
        .expect("release");
    assert_eq!(app.take_pending_copy().as_deref(), Some("beta\ngamma del"));
    let modal = app.modal.as_ref().expect("modal");
    assert_eq!(modal.description.selection_range(), Some(((0, 6), (1, 9))));
    assert_eq!(modal.description.lines(), ["alpha beta", "gamma delta"]);
}

#[test]
fn wheel_scrolls_the_text_field_under_the_pointer() {
    let (_dir, mut app) = app_with_board();
    app.handle_key(key(KeyCode::Char('n'))).expect("new task");
    {
        let modal = app.modal.as_mut().expect("modal");
        let lines: Vec<String> = (0..60).map(|n| format!("line {n:02}")).collect();
        modal.description.insert_str(lines.join("\n"));
        modal
            .description
            .move_cursor(ratatui_textarea::CursorMove::Jump(0, 0));
    }
    let _ = rendered_buffer(&mut app, 120, 40);
    let description = modal_hitbox(&app, HitAction::ModalField(DialogField::Description));
    let (x, y) = (description.x + 3, description.y + 2);
    for _ in 0..5 {
        app.handle_mouse(mouse(MouseEventKind::ScrollDown, x, y))
            .expect("wheel down");
    }
    let buffer = rendered_buffer(&mut app, 120, 40);
    let first_row: String = (description.x + 1..description.right() - 1)
        .map(|x| symbol_at(&buffer, x, description.y + 1))
        .collect();
    assert!(first_row.starts_with("line 05"), "{first_row:?}");
    app.handle_mouse(mouse(MouseEventKind::ScrollUp, x, y))
        .expect("wheel up");
    let buffer = rendered_buffer(&mut app, 120, 40);
    let first_row: String = (description.x + 1..description.right() - 1)
        .map(|x| symbol_at(&buffer, x, description.y + 1))
        .collect();
    assert!(first_row.starts_with("line 04"), "{first_row:?}");
}

// ---------------------------------------------------------------------------
// Answer UX: word-wise chords, mouse caret/selection on the answer row, the
// variant wheel, and Ctrl+V image targeting.
// ---------------------------------------------------------------------------

/// A board whose focused card has one open question, ready for the answer
/// surfaces (press `w` for the dialog, `Enter`+`Tab` for the detail panel).
fn question_app(question: &str, variants: &[&str]) -> (tempfile::TempDir, App, String) {
    let (_dir, mut app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask::titled("Answer UX holder"))
        .expect("create task");
    app.ops
        .ask_question(
            &task.id,
            question,
            "agent",
            variants.iter().map(|variant| variant.to_string()).collect(),
        )
        .expect("ask question");
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    (_dir, app, task.id)
}

fn open_answer_panel(app: &mut App) {
    app.handle_key(key(KeyCode::Enter)).expect("open detail");
    app.handle_key(key(KeyCode::Tab)).expect("focus answer");
    assert_eq!(
        app.detail.as_ref().expect("detail state").focus,
        DetailFocus::Answer
    );
}

#[test]
fn detail_answer_word_keys_jump_and_delete_by_word() {
    let (_dir, mut app, _task) = question_app("Which one?", &[]);
    open_answer_panel(&mut app);
    for character in "alpha beta gamma".chars() {
        app.handle_key(key(KeyCode::Char(character)))
            .expect("type answer");
    }
    app.handle_key(key(KeyCode::Home)).expect("to start");

    app.handle_key(ctrl_key(KeyCode::Right))
        .expect("word forward");
    assert_eq!(
        app.detail.as_ref().unwrap().answer_input.cursor(),
        (0, 6),
        "Ctrl+→ lands after `alpha `"
    );
    app.handle_key(ctrl_key(KeyCode::Right))
        .expect("word forward");
    assert_eq!(
        app.detail.as_ref().unwrap().answer_input.cursor(),
        (0, 11),
        "Ctrl+→ lands after `beta `"
    );
    app.handle_key(ctrl_key(KeyCode::Left)).expect("word back");
    assert_eq!(
        app.detail.as_ref().unwrap().answer_input.cursor(),
        (0, 6),
        "Ctrl+← walks back to the word start"
    );

    app.handle_key(ctrl_key(KeyCode::Delete))
        .expect("delete word");
    let detail = app.detail.as_ref().unwrap();
    assert_eq!(detail.answer_input.lines(), ["alpha  gamma"]);
    assert_eq!(detail.answer_input.cursor(), (0, 6));

    // Alt+←/→ switch the Thread │ Diff tabs here; Alt+Backspace/Delete
    // still delete by word.
    app.handle_key(alt_key(KeyCode::Backspace))
        .expect("delete word back");
    let detail = app.detail.as_ref().unwrap();
    assert_eq!(detail.answer_input.lines(), [" gamma"]);
    assert_eq!(detail.answer_input.cursor(), (0, 0));

    app.handle_key(alt_key(KeyCode::Delete))
        .expect("delete word forward");
    let detail = app.detail.as_ref().unwrap();
    assert_eq!(detail.answer_input.lines(), [""]);
    assert_eq!(detail.answer_input.cursor(), (0, 0));
}

#[test]
fn answer_dialog_field_jumps_and_deletes_by_word() {
    let (_dir, mut app, _task) = question_app("Which one?", &["First", "Second"]);
    app.handle_key(key(KeyCode::Char('w')))
        .expect("answer dialog");
    app.modal
        .as_mut()
        .expect("modal")
        .focus_field(DialogField::Answer);
    for character in "alpha beta".chars() {
        app.handle_key(key(KeyCode::Char(character)))
            .expect("type answer");
    }
    app.handle_key(key(KeyCode::Home)).expect("to start");

    app.handle_key(ctrl_key(KeyCode::Right))
        .expect("word forward");
    assert_eq!(
        app.modal.as_ref().unwrap().answer.cursor(),
        (0, 6),
        "Ctrl+→ lands after `alpha `"
    );

    app.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::ALT))
        .expect("alt+backspace deletes the word");
    assert_eq!(
        app.modal.as_ref().unwrap().answer.lines(),
        ["beta"],
        "Alt+Backspace removes `alpha ` before the caret"
    );
    assert_eq!(app.modal.as_ref().unwrap().answer.cursor(), (0, 0));
}

#[test]
fn clicking_the_detail_answer_row_places_the_caret() {
    let (_dir, mut app, _task) = question_app("Which one?", &["One", "Two"]);
    open_answer_panel(&mut app);
    // Park the selection on a variant: the click must return it to the
    // custom input before steering the caret.
    app.handle_key(key(KeyCode::Down)).expect("pick variant");
    assert_eq!(app.detail.as_ref().unwrap().variant_selected, 1);
    for character in "hello world".chars() {
        app.handle_key(key(KeyCode::Char(character)))
            .expect("type answer");
    }
    let buffer = rendered_buffer(&mut app, 120, 40);
    let row = app
        .hitboxes
        .iter()
        .find(|hitbox| hitbox.action == HitAction::DetailAnswerInput)
        .expect("answer input hitbox")
        .area;
    let (x, y) = find_text_in(&buffer, row, "world");

    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), x + 2, y))
        .expect("press answer row");
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), x + 2, y))
        .expect("release");
    let detail = app.detail.as_ref().expect("detail state");
    assert_eq!(detail.focus, DetailFocus::Answer);
    assert_eq!(detail.variant_selected, 0, "the click reselects the input");
    assert_eq!(
        detail.answer_input.cursor(),
        (0, 8),
        "the caret lands on the clicked character"
    );
    assert!(
        app.take_pending_copy().is_none(),
        "a plain click copies nothing"
    );
}

#[test]
fn dragging_in_the_answer_row_selects_and_copies() {
    let (_dir, mut app, _task) = question_app("Which one?", &[]);
    open_answer_panel(&mut app);
    for character in "hello world".chars() {
        app.handle_key(key(KeyCode::Char(character)))
            .expect("type answer");
    }
    let buffer = rendered_buffer(&mut app, 120, 40);
    let row = app
        .hitboxes
        .iter()
        .find(|hitbox| hitbox.action == HitAction::DetailAnswerInput)
        .expect("answer input hitbox")
        .area;
    let (from_x, from_y) = find_text_in(&buffer, row, "world");
    let (to_x, to_y) = find_text_in(&buffer, row, "d");

    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        from_x,
        from_y,
    ))
    .expect("press");
    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        to_x + 1,
        to_y,
    ))
    .expect("drag");
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), to_x + 1, to_y))
        .expect("release");
    assert_eq!(app.take_pending_copy().as_deref(), Some("world"));
    assert_eq!(
        app.detail.as_ref().unwrap().answer_input.selection_range(),
        Some(((0, 6), (0, 11)))
    );
}

#[test]
fn wheel_over_the_answer_panel_steps_the_variants() {
    let (_dir, mut app, _task) = question_app("Which one?", &["One", "Two", "Three"]);
    open_answer_panel(&mut app);
    let _ = rendered_buffer(&mut app, 120, 40);
    let row = app
        .hitboxes
        .iter()
        .find(|hitbox| hitbox.action == HitAction::DetailAnswerInput)
        .expect("answer input hitbox")
        .area;
    let (x, y) = (row.x + 2, row.y);

    app.handle_mouse(mouse(MouseEventKind::ScrollDown, x, y))
        .expect("wheel down");
    assert_eq!(app.detail.as_ref().unwrap().variant_selected, 1);
    app.handle_mouse(mouse(MouseEventKind::ScrollDown, x, y))
        .expect("wheel down");
    assert_eq!(app.detail.as_ref().unwrap().variant_selected, 2);
    app.handle_mouse(mouse(MouseEventKind::ScrollUp, x, y))
        .expect("wheel up");
    assert_eq!(app.detail.as_ref().unwrap().variant_selected, 1);
}

#[test]
fn ctrl_v_in_the_answer_panel_keeps_the_draft_and_never_types_v() {
    let (_dir, mut app, _task) = question_app("Pics?", &[]);
    open_answer_panel(&mut app);
    for character in "keep".chars() {
        app.handle_key(key(KeyCode::Char(character)))
            .expect("type answer");
    }

    // The panel is an image target now, but text on the clipboard (as here —
    // the test cannot control it) still pastes as text, and an image-only
    // clipboard attaches a markdown link or fails gracefully. Either way the
    // draft stays at the head and the chord never leaks a `v` keystroke.
    app.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL))
        .expect("ctrl+v");

    let detail = app.detail.as_ref().expect("detail state");
    let text = detail.answer_input.lines().join("\n");
    assert!(
        text.starts_with("keep"),
        "Ctrl+V must not clobber the draft or type v: {text:?}"
    );
}

#[test]
fn only_the_focused_text_field_draws_a_cursor() {
    let (_dir, mut app) = populated_app();
    app.handle_key(key(KeyCode::Char('n'))).unwrap();

    let styled_cells = |app: &mut App, modifier: Modifier| {
        let mut terminal = Terminal::new(TestBackend::new(96, 28)).expect("terminal");
        terminal.draw(|frame| board::ui(frame, app)).expect("draw");
        let buffer = terminal.backend().buffer().clone();
        [DialogField::Title, DialogField::Description].map(|field| {
            let area = modal_hitbox(app, HitAction::ModalField(field));
            area.positions()
                .filter(|&position| buffer[position].style().add_modifier.contains(modifier))
                .count()
        })
    };

    // Picked but not entered: no caret anywhere.
    assert_eq!(styled_cells(&mut app, Modifier::REVERSED), [0, 0]);
    app.handle_key(key(KeyCode::Enter)).unwrap();
    assert_eq!(styled_cells(&mut app, Modifier::REVERSED), [1, 0]);
    app.handle_key(key(KeyCode::Char('x'))).unwrap();
    let [title, description] = styled_cells(&mut app, Modifier::UNDERLINED);
    assert!(title > 0 && description == 0);
    app.handle_key(key(KeyCode::Tab)).unwrap();
    app.handle_key(key(KeyCode::Char('y'))).unwrap();
    assert_eq!(styled_cells(&mut app, Modifier::REVERSED), [0, 1]);
    let [title, description] = styled_cells(&mut app, Modifier::UNDERLINED);
    assert!(title == 0 && description > 0);
}

#[test]
fn card_shows_suggestion_count_in_top_right_corner_on_done() {
    let (dir, mut app) = app_with_board();
    let ops = Operations::new(dir.path());
    let task = ops
        .create_task(NewTask {
            title: "Shipped".to_string(),
            ..Default::default()
        })
        .expect("create task");
    ops.move_task(&task.id, "done", false)
        .expect("move to done");
    for idea in ["First idea", "Second idea"] {
        ops.suggest_improvement(&task.id, idea, "agent", vec![])
            .expect("suggest");
    }
    app.board =
        super::app::BoardSnapshot::load_reusing(&app.ops, Some(&app.board)).expect("reload");
    assert_eq!(app.board.suggestions[&task.id].count, 2);

    let backend = TestBackend::new(96, 28);
    let mut terminal = Terminal::new(backend).expect("terminal");
    terminal
        .draw(|frame| board::ui(frame, &mut app))
        .expect("draw");
    let (_, _, area) = card_hits(&app)[0];
    let buffer = terminal.backend().buffer();
    let corner = &buffer[(area.x + area.width - 2, area.y)];
    assert_eq!(corner.symbol(), "2");
    assert_eq!(corner.fg, app.theme.focus);

    // A cached count is reused only while the thread file is unchanged.
    ops.suggest_improvement(&task.id, "Third idea", "agent", vec![])
        .expect("suggest");
    app.board =
        super::app::BoardSnapshot::load_reusing(&app.ops, Some(&app.board)).expect("reload");
    assert_eq!(app.board.suggestions[&task.id].count, 3);
}

#[test]
fn session_change_refreshes_card_state_without_rereading_tasks() {
    let (dir, mut app) = app_with_board();
    let ops = Operations::new(dir.path());
    let task = ops
        .create_task(NewTask::titled("Running"))
        .expect("create task");
    ops.take_task(&task.id, "ses-live", true)
        .expect("take")
        .expect("task");
    app.reload_if_changed().expect("reload");
    assert_eq!(
        app.board.session_states.get(&task.id),
        Some(&crate::core::session::SessionState::Live)
    );
    let tasks_stamp = app.board.stamps.tasks;

    SessionManager::new(dir.path())
        .crash_session("ses-live")
        .expect("crash");
    app.reload_if_changed().expect("reload");
    assert_eq!(
        app.board.stamps.tasks, tasks_stamp,
        "tasks were not touched"
    );
    assert_eq!(
        app.board.session_states.get(&task.id),
        Some(&crate::core::session::SessionState::Crashed)
    );
}

#[test]
fn archive_list_comes_from_the_board_snapshot() {
    let (dir, mut app) = app_with_board();
    let ops = Operations::new(dir.path());
    let task = ops
        .create_task(NewTask::titled("Old news"))
        .expect("create task");
    ops.move_task(&task.id, "archive", false).expect("archive");
    app.reload_if_changed().expect("reload");
    assert_eq!(app.archived_tasks.len(), 1);
    assert_eq!(app.archived_tasks[0].id, task.id);
    assert!(
        app.board
            .columns
            .iter()
            .all(|column| column.tasks.is_empty()),
        "archived tasks have no board column"
    );
}

#[test]
fn project_summaries_follow_task_edits_session_waits_names_and_removal() {
    let store_dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let store = ProjectStore::at(store_dir.path());
    let added = store.add(work.path(), Some("Summary")).unwrap();
    let ops = Operations::for_project(&added.project);
    ops.storage.init_board().unwrap();
    let task = ops.create_task(NewTask::titled("Tracked")).unwrap();
    let manager = SessionManager::new(&added.project.data_root);
    let mut session = manager.link_session(&task.id, "ses-summary").unwrap();
    session.wait_until = Some(crate::core::timefmt::now() + chrono::Duration::minutes(1));
    manager.save_session(&session).unwrap();
    let mut cache = super::projects::ProjectCache::default();
    let first = cache.load(&store).unwrap();
    assert_eq!(
        (
            first[0].counts.todo,
            first[0].counts.sessions,
            first[0].counts.paused
        ),
        (1, 0, 1)
    );

    // A session rewrite ends the wait and invalidates only its cached input.
    session.wait_until = Some(crate::core::timefmt::now() - chrono::Duration::seconds(1));
    manager.save_session(&session).unwrap();
    let second = cache.load(&store).unwrap();
    assert_eq!((second[0].counts.sessions, second[0].counts.paused), (1, 0));
    let unchanged = cache.load(&store).unwrap();
    assert_eq!(unchanged, second);

    let mut changed = ops.get_task(&task.id).unwrap().unwrap();
    changed.status = TaskStatus::Review;
    changed.review_unseen = true;
    changed.has_questions = true;
    ops.storage.save_task(&changed).unwrap();
    crate::core::migrate::set_board_display_name(&added.project.data_root, "Renamed summary")
        .unwrap();
    let third = cache.load(&store).unwrap();
    assert_eq!((third[0].counts.todo, third[0].counts.review), (0, 1));
    assert_eq!(
        (third[0].counts.review_unseen, third[0].counts.questions),
        (1, 1)
    );
    assert_eq!(third[0].display_name, "Renamed summary");
    manager.close_session("ses-summary").unwrap();
    assert_eq!(cache.load(&store).unwrap()[0].counts.sessions, 0);
    store.remove(&added.project.id, false).unwrap();
    assert!(cache.load(&store).unwrap().is_empty());
}

#[test]
fn projects_background_scan_preserves_selection_and_applies_updates() {
    let store_dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let store = ProjectStore::at(store_dir.path());
    let added = store.add(work.path(), Some("Background summary")).unwrap();
    let ops = Operations::for_project(&added.project);
    ops.storage.init_board().unwrap();
    let task = ops.create_task(NewTask::titled("Initial")).unwrap();
    let mut app = App::projects_at(store, None, None).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    app.enable_background_launches(tx);
    rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.projects[0].counts.todo != 1 {
        app.poll_launches();
        assert!(
            std::time::Instant::now() < deadline,
            "Projects scan stalled"
        );
        std::thread::yield_now();
    }
    app.poll_launches();
    assert_eq!(app.projects[0].counts.todo, 1);
    assert!(matches!(
        &app.visible_project_items()[app.project_selected],
        super::projects::ProjectListItem::Project(row) if row.project.id == added.project.id
    ));

    let mut changed = ops.get_task(&task.id).unwrap().unwrap();
    changed.status = TaskStatus::Review;
    changed.review_unseen = true;
    ops.storage.save_task(&changed).unwrap();
    app.reload_if_changed().unwrap();
    rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.projects[0].counts.review != 1 {
        app.poll_launches();
        assert!(
            std::time::Instant::now() < deadline,
            "Projects scan stalled"
        );
        std::thread::yield_now();
    }
    app.poll_launches();
    assert_eq!(
        (app.projects[0].counts.todo, app.projects[0].counts.review),
        (0, 1)
    );
    assert_eq!(app.projects[0].counts.review_unseen, 1);
    assert!(matches!(
        &app.visible_project_items()[app.project_selected],
        super::projects::ProjectListItem::Project(row) if row.project.id == added.project.id
    ));
}

/// Global Settings → Sync with two paired nodes written straight into the
/// store config, the way pairing leaves them.
fn sync_tab_app(work: &std::path::Path) -> (tempfile::TempDir, App) {
    let _ = std::fs::remove_dir_all(work);
    let (store_dir, mut app) = projects_app(work, None);
    let store = ProjectStore::at(store_dir.path());
    let mut config = store.load_global_config().unwrap();
    // Star topology: an explicit sync server, sync enabled, and the probe
    // thresholds discovery::config validates are all positive.
    config.extras.insert(
        "sync".into(),
        serde_yaml_ng::from_str(
            "enabled: true\n\
             probe_timeout: 3\n\
             interval: 30\n\
             run_heartbeat: 60\n\
             log_interval: 60\n\
             server: {node_id: n-server, name: server, urls: ['http://192.168.0.20:7420']}\n",
        )
        .unwrap(),
    );
    store.save_global_config(&config).unwrap();
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open global settings");
    app.handle_key(key(KeyCode::Left)).expect("sync tab");
    app.settings.refresh_interval = std::time::Duration::from_secs(60);
    let sync = &mut app.modal.as_mut().unwrap().sync;
    if let Some(request) = sync.request.take() {
        sync.execute(store_dir.path(), request);
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while sync.busy() {
        sync.poll(store_dir.path(), std::time::Duration::from_secs(60), false);
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    (store_dir, app)
}

#[test]
fn global_settings_sync_tab_snapshot() {
    use crate::cli::serve::settings::{Peer, Server, View};
    use crate::core::sync::NodeRole;
    let (_store_dir, mut app) = sync_tab_app(std::path::Path::new("/tmp/k4ai-sync-tab"));
    let modal = app.modal.as_mut().expect("global settings modal");
    assert_eq!(modal.settings_tab, SettingsTab::Sync);
    assert_eq!(modal.active_field(), DialogField::SyncPanel);
    let loaded = modal.sync.view.as_ref().expect("loaded on first show");
    assert_eq!(loaded.name, "laptop");
    assert!(loaded.server.is_some());
    assert!(!loaded.probed);
    // Live probe results are network-bound, so the snapshot pins them.
    modal.sync.view = Some(View {
        name: "laptop".into(),
        role: NodeRole::Laptop,
        api_enabled: true,
        api_active: Some(true),
        server: Some(Server {
            id: "n-server".into(),
            name: "server".into(),
            urls: vec!["192.168.0.20:7420".into()],
            route: "LAN".into(),
            code: "ONLINE".into(),
            message: "Сервер в сети".into(),
            exchange: Some("12:30".into()),
            pending: 3,
            last_seq: 41,
            head: 41,
        }),
        nodes: vec![Peer {
            id: "n-phone".into(),
            name: "phone".into(),
            role: NodeRole::Mobile,
            route: "phone dials in".into(),
            code: String::new(),
            message: "Телефон: был в сети 09:15".into(),
            exchange: None,
            pending: 7,
            clones: Vec::new(),
            cursor: 34,
            lag: 7,
        }],
        conflicts: vec!["demo/task TASK-001 · title: kept «Fix login», lost «Fix auth»".into()],
        local_clones: vec!["demo: missing · /tmp/k4ai-sync-tab · integration —".into()],
        probed: true,
    });
    insta::assert_snapshot!("global_settings_sync_tab", render_at(&mut app, 100, 40));
    // At a small terminal size the lower read-only sections remain reachable
    // from inside the panel.
    app.handle_key(key(KeyCode::Enter))
        .expect("step into the sync panel");
    for _ in 0..10 {
        app.handle_key(key(KeyCode::PageDown)).unwrap();
    }
    let rendered = render_at(&mut app, 80, 24);
    assert!(rendered.contains("Fix auth"), "{rendered}");
    assert!(rendered.contains("integration —"), "{rendered}");
    insta::assert_snapshot!("global_settings_sync_scrolled", rendered);
}

#[test]
fn global_settings_sync_tab_disabled_snapshot() {
    let (_store_dir, mut app) = projects_app(std::path::Path::new("/tmp/k4ai-sync-disabled"), None);
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open global settings");
    app.handle_key(key(KeyCode::Left)).expect("sync tab");
    let rendered = render_at(&mut app, 100, 40);
    assert!(
        rendered.contains("Sync выключен — подключите sync server (kanban serve --pair)"),
        "{rendered}"
    );
    assert!(!_store_dir.path().join("sync").exists());
    insta::assert_snapshot!("global_settings_sync_disabled", rendered);
}

/// Only a server issues pairing codes in the star topology.
fn as_server(root: &std::path::Path, app: &mut App) {
    crate::cli::serve::settings::save_node(root, "laptop", crate::core::sync::NodeRole::Server)
        .unwrap();
    let sync = &mut app.modal.as_mut().unwrap().sync;
    sync.execute(root, super::sync_tab::Request::Load);
}

#[test]
fn global_settings_sync_tab_changes_node_name_and_pairing_code() {
    let (store_dir, mut app) = sync_tab_app(std::path::Path::new("/tmp/k4ai-sync-actions"));
    as_server(store_dir.path(), &mut app);
    app.handle_key(key(KeyCode::Enter))
        .expect("step into the sync panel");
    let root = store_dir.path();

    // Enter on the name opens a one-line form; Enter saves it.
    app.handle_key(key(KeyCode::Up)).expect("name row");
    app.handle_key(key(KeyCode::Enter)).expect("rename form");
    assert!(app.modal.as_ref().unwrap().sync_overlay_open());
    for _ in 0.."laptop".len() {
        app.handle_key(key(KeyCode::Backspace)).expect("erase");
    }
    for c in "home-srv".chars() {
        app.handle_key(key(KeyCode::Char(c))).expect("type");
    }
    insta::assert_snapshot!("global_settings_sync_rename", render_at(&mut app, 100, 30));
    app.handle_key(key(KeyCode::Enter)).expect("save name");
    let modal = app.modal.as_ref().expect("dialog stays open");
    assert!(!modal.sync_overlay_open());
    assert_eq!(modal.sync.view.as_ref().unwrap().name, "home-srv");
    assert_eq!(
        crate::core::sync::Journal::open(root).unwrap().node.name,
        "home-srv"
    );

    // An invalid name is refused with a message, nothing saved.
    app.handle_key(key(KeyCode::Enter)).expect("rename form");
    app.handle_key(key(KeyCode::Char('X'))).expect("type");
    app.handle_key(key(KeyCode::Enter)).expect("refused");
    let notice = app.modal.as_ref().unwrap().sync.notice.clone();
    assert!(matches!(notice, Some((_, true))), "{notice:?}");

    // Pairing code: an empty address gives a bare code, Esc closes it.
    app.handle_key(key(KeyCode::End)).expect("refresh row");
    app.handle_key(key(KeyCode::Up)).expect("code row");
    app.handle_key(key(KeyCode::Enter)).expect("code form");
    app.handle_key(key(KeyCode::Enter)).expect("make code");
    let (code, qr) = app
        .modal
        .as_ref()
        .unwrap()
        .sync
        .pairing
        .clone()
        .expect("code");
    assert_eq!(code.len(), 6);
    assert!(qr.is_none());
    assert!(root.join("sync/pair-code.yaml").exists());
    app.handle_key(key(KeyCode::Esc)).expect("close code");
    let modal = app.modal.as_ref().expect("Esc closes only the overlay");
    assert!(modal.sync.pairing.is_none());

    // Save leaves everything above in place.
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::Confirm);
    app.handle_key(key(KeyCode::Enter)).expect("save settings");
    assert!(app.modal.is_none());
    assert_eq!(
        crate::core::sync::Journal::open(root).unwrap().node.name,
        "home-srv"
    );
}

#[test]
fn global_settings_sync_tab_qr_needs_a_server_address() {
    let (_store_dir, mut app) = sync_tab_app(std::path::Path::new("/tmp/k4ai-sync-qr"));
    as_server(_store_dir.path(), &mut app);
    app.handle_key(key(KeyCode::Enter))
        .expect("step into the sync panel");
    app.handle_key(key(KeyCode::End)).expect("refresh row");
    app.handle_key(key(KeyCode::Up)).expect("code row");
    app.handle_key(key(KeyCode::Enter)).expect("code form");
    for c in "https://example.test/store".chars() {
        app.handle_key(key(KeyCode::Char(c))).expect("type");
    }
    app.handle_key(key(KeyCode::Enter)).expect("refused");
    let sync = &app.modal.as_ref().unwrap().sync;
    assert!(sync.pairing.is_none());
    assert!(matches!(&sync.notice, Some((text, true)) if text.contains("server's address")));

    app.handle_key(key(KeyCode::Enter)).expect("code form");
    for c in "192.168.0.10:7420".chars() {
        app.handle_key(key(KeyCode::Char(c))).expect("type");
    }
    app.handle_key(key(KeyCode::Enter)).expect("make QR");
    let (_, qr) = app
        .modal
        .as_ref()
        .unwrap()
        .sync
        .pairing
        .clone()
        .expect("code");
    let (command, qr) = qr.expect("phone invite");
    assert!(command.starts_with("kanban4ai join ") && command.ends_with("@192.168.0.10:7420"));
    assert!(qr.lines().count() > 10);
}

#[test]
fn global_settings_network_snapshots() {
    use super::sync_tab::Row;
    use crate::core::net::Mode;
    let (_store, mut app) = sync_tab_app(std::path::Path::new("/tmp/k4ai-network-snapshots"));
    app.handle_key(key(KeyCode::Enter))
        .expect("step into the sync panel");
    let tab = &mut app.modal.as_mut().unwrap().sync;
    tab.network_mode = Some(Mode::Managed);
    tab.network = Some(Ok(serde_json::json!({
        "BackendState": "Running",
        "TailscaleIPs": ["100.64.0.7"],
        "Self": {"UserID": 42},
        "User": {"42": {"LoginName": "example@example.com"}},
        "Peer": {
            "a": {"HostName":"server", "Online":true, "CurAddr":"192.168.0.20:41641"},
            "b": {"HostName":"phone", "Online":true, "CurAddr":"", "Relay":"fra"},
            "c": {"HostName":"offline", "Online":false}
        }
    })));
    tab.selected = tab
        .rows()
        .iter()
        .position(|row| *row == Row::NetworkMode)
        .unwrap();
    for width in [40, 50, 60, 100] {
        insta::assert_snapshot!(
            format!("global_settings_network_{width}"),
            render_at(&mut app, width, 36)
        );
    }
    let tab = &mut app.modal.as_mut().unwrap().sync;
    tab.selected = tab
        .rows()
        .iter()
        .position(|row| *row == Row::Logout)
        .unwrap();
    insta::assert_snapshot!(
        "global_settings_network_actions_40",
        render_at(&mut app, 40, 24)
    );
    let tab = &mut app.modal.as_mut().unwrap().sync;
    tab.selected = tab
        .rows()
        .iter()
        .position(|row| *row == Row::AuthKey)
        .unwrap();
    tab.input(key(KeyCode::Enter));
    app.handle_paste("tskey-auth-private-never-visible")
        .unwrap();
    let text = render_at(&mut app, 40, 24);
    assert!(!text.contains("tskey"));
    insta::assert_snapshot!("global_settings_network_auth_40", text);
    app.handle_key(key(KeyCode::Enter)).unwrap();
    assert_eq!(
        app.modal.as_ref().unwrap().sync.auth_key,
        "tskey-auth-private-never-visible"
    );
    app.handle_key(key(KeyCode::Enter)).unwrap();
    app.handle_key(key(KeyCode::Esc)).unwrap();
    assert!(
        app.modal.as_ref().unwrap().sync.auth_key.is_empty(),
        "Cancel discards the key"
    );
    let tab = &mut app.modal.as_mut().unwrap().sync;
    let url = "https://login.tailscale.com/a/snapshot-login";
    tab.login_url = Some(url.into());
    tab.login_qr = Some(
        qrcode::QrCode::new(url.as_bytes())
            .unwrap()
            .render::<qrcode::render::unicode::Dense1x2>()
            .build(),
    );
    for width in [40, 50, 60] {
        let text = render_at(&mut app, width, 30);
        assert!(text.contains("login.tailscale.com"));
        insta::assert_snapshot!(format!("global_settings_network_login_{width}"), text);
    }
}

#[test]
fn global_settings_network_mode_is_immediate_and_system_is_read_only() {
    use super::sync_tab::Row;
    use crate::core::net::{self, Mode};
    let (store_dir, mut app) = sync_tab_app(std::path::Path::new("/tmp/k4ai-network-actions"));
    app.handle_key(key(KeyCode::Enter))
        .expect("step into the sync panel");
    let store = ProjectStore::at(store_dir.path());
    let mut config = store.load_global_config().unwrap();
    config.extras.insert(
        "net".into(),
        serde_yaml_ng::from_str("tailscale:\n  mode: off\n  socks_port: 11055\n").unwrap(),
    );
    store.save_global_config(&config).unwrap();
    let tab = &mut app.modal.as_mut().unwrap().sync;
    tab.selected = tab
        .rows()
        .iter()
        .position(|row| *row == Row::NetworkMode)
        .unwrap();
    for expected in [Mode::System, Mode::Managed, Mode::Off] {
        app.handle_key(key(KeyCode::Char(' '))).unwrap();
        let tab = &mut app.modal.as_mut().unwrap().sync;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while tab.busy() {
            tab.poll(store_dir.path(), std::time::Duration::from_secs(60), false);
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert_eq!(net::settings(store_dir.path()).unwrap().mode, expected);
        assert_eq!(net::settings(store_dir.path()).unwrap().socks_port, 11055);
        if expected == Mode::System {
            tab.selected = tab
                .rows()
                .iter()
                .position(|row| *row == Row::Connect)
                .unwrap();
            tab.input(key(KeyCode::Enter));
            assert!(tab.request.is_none());
            assert!(matches!(&tab.notice, Some((text, true)) if text.contains("read-only")));
            tab.selected = tab
                .rows()
                .iter()
                .position(|row| *row == Row::NetworkMode)
                .unwrap();
        }
    }
    // Cancel closes the draft dialog, not these already-applied local controls.
    app.handle_key(key(KeyCode::Esc)).unwrap();
    app.handle_key(key(KeyCode::Esc)).unwrap();
    assert!(app.modal.is_none());
    assert_eq!(net::settings(store_dir.path()).unwrap().mode, Mode::Off);
    assert!(
        store.load_global_config().unwrap().extras["net"]["tailscale"]
            .get("auth_key")
            .is_none()
    );
}

#[test]
fn sync_board_status_and_conflicts_snapshots() {
    use crate::cli::serve::settings::BoardPeer;
    use crate::core::sync::{Conflict, Hlc};
    let (_dir, mut app) = populated_app();
    app.sync_board.peers = vec![BoardPeer {
        role: crate::core::sync::NodeRole::Server,
        code: "NODE_UNREACHABLE".into(),
        pending: 14,
    }];
    let id = app.board.columns[0].tasks[0].id.clone();
    app.sync_board.tasks = vec![id.clone()];
    app.sync_board.conflicts = vec![Conflict {
        project: "demo".into(),
        entity: "task".into(),
        id,
        field: "title".into(),
        winner: Hlc(4, 0, "server".into()),
        loser: Hlc(3, 0, "laptop".into()),
        winner_value: serde_json::json!("Fix login"),
        loser_value: serde_json::json!("Fix auth"),
    }];
    insta::assert_snapshot!("sync_board_offline_conflict", render_snapshot(&mut app));
    app.handle_key(key(KeyCode::Enter)).unwrap();
    insta::assert_snapshot!("sync_detail_conflict", render_snapshot(&mut app));
    app.sync_board.conflicts.push(crate::core::sync::Conflict {
        field: "description".into(),
        ..app.sync_board.conflicts[0].clone()
    });
    app.sync_board.tasks.push(app.sync_board.tasks[0].clone());
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL))
        .unwrap();
    assert!(render_snapshot(&mut app).contains("task / description"));
    app.screen = Screen::Board;
    app.sync_board.peers[0].code = "ONLINE".into();
    insta::assert_snapshot!("sync_board_syncing", render_snapshot(&mut app));
    app.sync_board.peers[0].pending = 0;
    insta::assert_snapshot!("sync_board_online", render_snapshot(&mut app));
}

#[test]
fn quit_during_sync_asks_first_with_the_remaining_count() {
    use crate::cli::serve::settings::BoardPeer;
    use crate::core::sync::NodeRole;
    let (_dir, mut app) = populated_app();
    let ctrl_c = || KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    app.sync_board.peers = vec![BoardPeer {
        role: NodeRole::Server,
        code: "ONLINE".into(),
        pending: 7,
    }];
    app.handle_key(ctrl_c()).unwrap();
    app.handle_key(ctrl_c()).unwrap();
    assert!(!app.should_quit);
    app.sync_board.peers[0].pending = 3;
    app.modal = None;
    app.handle_key(ctrl_c()).unwrap();
    app.handle_key(ctrl_c()).unwrap();
    assert!(matches!(
        app.modal.as_ref().expect("quit confirm").modal,
        Modal::QuitConfirm {
            remaining: 3,
            total: 7
        }
    ));
    insta::assert_snapshot!("quit_confirm_sync_in_progress", render_snapshot(&mut app));
    app.handle_key(key(KeyCode::Esc)).unwrap();
    assert!(!app.should_quit && app.modal.is_none());
    app.handle_key(ctrl_c()).unwrap();
    app.handle_key(ctrl_c()).unwrap();
    app.handle_key(key(KeyCode::Char('y'))).unwrap();
    assert!(app.should_quit);
    // Offline: the backlog just waits, so quitting does not ask.
    let (_dir, mut app) = populated_app();
    app.sync_board.peers = vec![BoardPeer {
        role: NodeRole::Server,
        code: "OFFLINE".into(),
        pending: 7,
    }];
    app.handle_key(ctrl_c()).unwrap();
    app.handle_key(ctrl_c()).unwrap();
    assert!(app.should_quit);
}

#[test]
fn sync_status_light_states_and_colors() {
    use super::sync_board::SyncLevel;
    use crate::cli::serve::settings::BoardPeer;
    use crate::core::sync::NodeRole;
    let (_dir, mut app) = populated_app();
    let peer = |role, code: &str, pending| BoardPeer {
        role,
        code: code.into(),
        pending,
    };
    let light = |app: &App| app.sync_board.indicator();
    assert_eq!(light(&app), (SyncLevel::Offline, "Offline".into()));
    app.sync_board.peers = vec![
        peer(NodeRole::Mobile, "NODE_UNREACHABLE", 0),
        peer(NodeRole::Laptop, "OFFLINE", 3),
    ];
    assert_eq!(light(&app), (SyncLevel::Offline, "Offline".into()));
    app.sync_board.peers[1].code = "AUTH_FAILED".into();
    assert_eq!(light(&app), (SyncLevel::Error, "Sync error".into()));
    app.sync_board.peers[1].code = "ONLINE".into();
    assert_eq!(light(&app), (SyncLevel::Syncing, "Syncing 3".into()));
    app.sync_board.peers[1].pending = 0;
    assert_eq!(light(&app), (SyncLevel::Synced, "Synced".into()));
    // A configured server outranks other peers.
    app.sync_board
        .peers
        .push(peer(NodeRole::Server, "NODE_UNREACHABLE", 0));
    assert_eq!(light(&app), (SyncLevel::Error, "Connection error".into()));
    app.sync_board.error = Some("journal locked".into());
    assert_eq!(light(&app), (SyncLevel::Error, "Sync error".into()));

    // The dot takes the theme colour for each level, pinned to the right.
    let backend = TestBackend::new(80, 12);
    let mut terminal = Terminal::new(backend).unwrap();
    for (peers, error, color) in [
        (vec![], None, app.theme.muted),
        (vec![], Some("x".to_string()), app.theme.err),
        (
            vec![peer(NodeRole::Server, "ONLINE", 2)],
            None,
            app.theme.warn,
        ),
        (
            vec![peer(NodeRole::Server, "ONLINE", 0)],
            None,
            app.theme.ok,
        ),
    ] {
        app.sync_board.peers = peers;
        app.sync_board.error = error;
        let (_, label) = app.sync_board.indicator();
        terminal.draw(|frame| board::ui(frame, &mut app)).unwrap();
        let buffer = terminal.backend().buffer();
        let x = 80 - label.chars().count() as u16 - 3;
        let cell = &buffer[(x, 11)];
        assert_eq!(cell.symbol(), "●");
        assert_eq!(cell.fg, color);
    }
}

/// The task form's "Runs after" row shows both link kinds — the human chain
/// and the orchestrator's `depends_on` — and its button clears them together.
#[test]
fn task_form_links_row_shows_and_clears_chain_and_dependencies() {
    let (_dir, mut app) = plain_tasks_app(3);
    let ids: Vec<String> = app
        .ops
        .list_tasks(None, None, "created", "asc")
        .unwrap()
        .into_iter()
        .map(|task| task.id)
        .collect();
    let (task_id, chain, dep) = (&ids[0], &ids[1], &ids[2]);
    app.ops
        .update_task(
            task_id,
            crate::core::operations::TaskPatch {
                chained_to: Some(Some(chain.clone())),
                depends_on: Some(vec![dep.clone()]),
                ..Default::default()
            },
        )
        .unwrap();
    app.ops.move_task(dep, "review", false).unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    let task = app.ops.get_task(task_id).unwrap().unwrap();
    app.modal = Some(ModalState::for_task(
        Modal::EditTask {
            task_id: task_id.clone(),
        },
        &task,
    ));
    let screen = render_at(&mut app, 96, 60);
    assert!(
        screen.contains(&format!("chain: {chain} · plan: {dep} ✓")),
        "{screen}"
    );
    insta::assert_snapshot!(
        "task_form_links_row",
        screen.split("\n\n--- style").next().unwrap()
    );

    app.modal.as_mut().unwrap().focus_field(DialogField::Links);
    app.handle_key(key(KeyCode::Enter)).unwrap();
    let modal = app.modal.as_ref().unwrap();
    assert_eq!(modal.chain_text(), None);
    assert!(modal.depends_on.is_empty());
    assert!(render_at(&mut app, 96, 60).contains("│none"));

    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::Confirm);
    app.handle_key(key(KeyCode::Enter)).unwrap();
    let saved = app.ops.get_task(task_id).unwrap().unwrap();
    assert_eq!(saved.chained_to, None);
    assert!(saved.depends_on.is_empty());
}

#[test]
fn permission_selector_custom_and_badges_snapshots() {
    let (_dir, mut app) = app_with_board();
    app.settings.detail_header_expanded = true;
    app.handle_key(key(KeyCode::Char('n'))).unwrap();
    let modal = app.modal.as_mut().unwrap();
    modal.permission_choices.push(Some("audit".into()));
    modal.permission = Some("audit".into());
    modal.focus_field(DialogField::Permission);
    insta::assert_snapshot!("permission_selector_custom", render_snapshot(&mut app));
    app.modal = None;
    let task = app
        .ops
        .create_task(NewTask {
            title: "Restricted edits".into(),
            permission: Some("edits".into()),
            ..Default::default()
        })
        .unwrap();
    app.reload_if_changed().unwrap();
    let card = render_snapshot(&mut app);
    assert!(
        card.lines()
            .any(|line| line.contains("🔒") && line.contains("edits"))
    );
    insta::assert_snapshot!("permission_card_edits", card);
    app.handle_key(key(KeyCode::Enter)).unwrap();
    let detail = render_snapshot(&mut app);
    assert!(detail.contains("Permission: edits"));
    insta::assert_snapshot!("permission_detail_edits", detail);
    app.handle_key(key(KeyCode::Esc)).unwrap();
    app.ops
        .update_task(
            &task.id,
            TaskPatch {
                permission: Some(Some("full".into())),
                ..Default::default()
            },
        )
        .unwrap();
    app.reload_if_changed().unwrap();
    let full = render_snapshot(&mut app);
    assert!(!full.contains("🔒"));
    insta::assert_snapshot!("permission_card_full", full);
}

#[test]
fn permission_selector_loads_legacy_cycles_and_clears_on_save() {
    let (_dir, mut app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask {
            title: "Legacy readonly".into(),
            permission: Some("readonly".into()),
            ..Default::default()
        })
        .unwrap();
    assert!(task.legacy_readonly);
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    app.handle_key(key(KeyCode::Char('e'))).unwrap();
    let modal = app.modal.as_mut().unwrap();
    assert_eq!(modal.permission.as_deref(), Some("readonly"));
    modal.focus_field(DialogField::Permission);
    app.handle_key(key(KeyCode::Char(' '))).unwrap();
    assert_eq!(
        app.modal.as_ref().unwrap().permission.as_deref(),
        Some("edits")
    );
    app.handle_key(key(KeyCode::Char(' '))).unwrap();
    assert_eq!(
        app.modal.as_ref().unwrap().permission.as_deref(),
        Some("full")
    );
    app.handle_key(key(KeyCode::Char(' '))).unwrap();
    assert_eq!(app.modal.as_ref().unwrap().permission, None);
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::Confirm);
    app.handle_key(key(KeyCode::Enter)).unwrap();
    assert_eq!(
        app.ops.get_task(&task.id).unwrap().unwrap().permission(),
        None
    );
}

#[test]
fn fanout_project_settings_snapshots() {
    let (_dir, mut app) = settings_app();
    app.handle_key(key(KeyCode::Char('s'))).unwrap();
    app.modal
        .as_mut()
        .unwrap()
        .set_settings_tab(SettingsTab::Executor);
    app.modal
        .as_mut()
        .unwrap()
        .inherit
        .set(crate::core::config::InheritGroup::Subagents, false);
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::SpawnMaxDepth);
    insta::assert_snapshot!("fanout_project_settings", render_at(&mut app, 100, 40));
    app.modal
        .as_mut()
        .unwrap()
        .inherit
        .set(crate::core::config::InheritGroup::Subagents, true);
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::InheritSubagents);
    insta::assert_snapshot!(
        "fanout_project_settings_inherited",
        render_at(&mut app, 100, 40)
    );
}

#[test]
fn fanout_global_settings_snapshot() {
    let (_dir, mut app) = global_settings_app();
    open_global_settings(&mut app);
    app.modal
        .as_mut()
        .unwrap()
        .set_settings_tab(SettingsTab::Executor);
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::SpawnMaxDepth);
    insta::assert_snapshot!("fanout_global_settings", render_at(&mut app, 100, 40));
}

/// A parent in `sub wait` on three subagents: one running, one done with a
/// summary, one failed. Times are fixed so snapshots stay stable.
fn board_with_subagents() -> (tempfile::TempDir, App, String, Vec<String>) {
    use crate::core::models::{SubState, TaskKind, WaitTrigger};
    let (dir, mut app) = app_with_board();
    let mut parent = app
        .ops
        .create_task(NewTask::titled("Parent with helpers"))
        .unwrap();
    parent.status = TaskStatus::InProgress;
    parent.session = Some("ses-parent".into());
    app.ops.storage.save_task(&parent).unwrap();
    let sessions = SessionManager::new(dir.path());
    sessions.link_session(&parent.id, "ses-parent").unwrap();
    let now = crate::core::timefmt::now();
    let mut ids = Vec::new();
    for (title, state, summary) in [
        ("Scan the cache", SubState::Running, None),
        (
            "Read the logs",
            SubState::Done,
            Some("Leak is in cache.rs:42\nmore"),
        ),
        ("Run the fuzzer", SubState::Failed, None),
    ] {
        let mut sub = app
            .ops
            .create_task(NewTask {
                title: title.into(),
                parent_task: Some(parent.id.clone()),
                ..NewTask::default()
            })
            .unwrap();
        sub.kind = Some(TaskKind::Subagent);
        sub.spawned = true;
        sub.sub_state = Some(state);
        sub.agent_backend = Some("claude".into());
        sub.ai_model = Some("sonnet".into());
        sub.created_at = now - chrono::Duration::seconds(125);
        sub.sub_summary = summary.map(str::to_owned);
        if state.is_terminal() {
            sub.status = TaskStatus::Done;
            sub.completed_at = Some(sub.created_at + chrono::Duration::seconds(65));
        } else {
            sub.status = TaskStatus::InProgress;
        }
        if state == SubState::Failed {
            sub.sub_reason = Some("stalled".into());
        }
        app.ops.storage.save_task(&sub).unwrap();
        ids.push(sub.id);
    }
    sessions
        .set_trigger_wait("ses-parent", WaitTrigger::Subagents, ids.clone(), None)
        .unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    // Focus the parent's card in In Progress.
    app.focused_column = app
        .board
        .columns
        .iter()
        .position(|column| column.id == "in_progress")
        .unwrap();
    app.focused_card = 0;
    (dir, app, parent.id, ids)
}

#[test]
fn subagents_stay_off_the_board_and_badge_their_parent() {
    let (_dir, mut app, parent, ids) = board_with_subagents();
    assert!(
        app.board
            .columns
            .iter()
            .flat_map(|column| column.tasks.iter())
            .all(|task| !ids.contains(&task.id)),
        "subagents never sit in a column"
    );
    let in_progress = app
        .board
        .columns
        .iter()
        .find(|column| column.id == "in_progress")
        .unwrap();
    assert_eq!(in_progress.tasks.len(), 1);
    let rendered = render_at(&mut app, 150, 20);
    assert!(rendered.contains("⑂ 1▶ 1✓ 1✗"), "{rendered}");
    assert!(rendered.contains("сабагенты 2/3"), "{rendered}");
    assert!(!rendered.contains("Scan the cache"));
    insta::assert_snapshot!("subagents_parent_card", render_at(&mut app, 150, 20));
    // Search in columns never finds a subagent.
    app.handle_key(key(KeyCode::Char('/'))).unwrap();
    for character in "Scan the".chars() {
        app.handle_key(key(KeyCode::Char(character))).unwrap();
    }
    app.handle_key(key(KeyCode::Enter)).unwrap();
    assert!(
        (0..app.board.columns.len()).all(|column| app.visible_tasks_for_column(column).is_empty())
    );
    let _ = parent;
}

#[test]
fn parent_detail_lists_subagents_and_controls_them_through_operations() {
    let (_dir, mut app, parent, ids) = board_with_subagents();
    app.handle_key(key(KeyCode::Enter)).unwrap();
    assert_eq!(app.screen, Screen::Detail);
    assert_eq!(app.detail.as_ref().unwrap().task_id, parent);
    insta::assert_snapshot!("subagents_detail_section", render_at(&mut app, 120, 30));

    // Tab reaches the section; arrows pick a row; Enter opens its thread.
    app.handle_key(key(KeyCode::Tab)).unwrap();
    assert_eq!(app.detail.as_ref().unwrap().focus, DetailFocus::Subagents);
    // A fresh open starts on the last (most recent) subagent.
    assert_eq!(app.detail.as_ref().unwrap().subagent_selected, 2);
    insta::assert_snapshot!("subagents_detail_focused", render_at(&mut app, 120, 30));
    app.handle_key(key(KeyCode::Up)).unwrap();
    app.handle_key(key(KeyCode::Enter)).unwrap();
    assert_eq!(app.detail.as_ref().unwrap().task_id, ids[1]);
    // Board actions on a subagent's own detail are off.
    app.handle_key(key(KeyCode::Char('d'))).unwrap();
    assert!(app.modal.is_none());
    app.handle_key(key(KeyCode::Esc)).unwrap();
    assert_eq!(app.screen, Screen::Detail);
    let detail = app.detail.as_ref().unwrap();
    assert_eq!(detail.task_id, parent);
    assert_eq!(detail.focus, DetailFocus::Subagents);
    assert_eq!(detail.subagent_selected, 1);

    // `x` on the running one asks first, then cancels through operations.
    app.handle_key(key(KeyCode::Up)).unwrap();
    app.handle_key(key(KeyCode::Char('x'))).unwrap();
    assert!(matches!(
        app.modal.as_ref().unwrap().modal,
        Modal::SubagentConfirm { .. }
    ));
    app.handle_key(key(KeyCode::Char('y'))).unwrap();
    assert_eq!(
        app.ops.get_task(&ids[0]).unwrap().unwrap().sub_state,
        Some(crate::core::models::SubState::Cancelled)
    );
    // `d` discards a finished one.
    app.handle_key(key(KeyCode::Down)).unwrap();
    app.handle_key(key(KeyCode::Char('d'))).unwrap();
    app.handle_key(key(KeyCode::Char('y'))).unwrap();
    assert_eq!(
        app.ops.get_task(&ids[1]).unwrap().unwrap().sub_collected,
        Some(crate::core::models::SubCollected::Discarded)
    );
}

/// A parent whose subagents are in every non-terminal state: the badge splits
/// the waiting group (queued behind a cap, or crashed and awaiting its
/// restart) out of the running count (TASK-674).
#[test]
fn subagent_badge_splits_off_the_waiting_group() {
    use crate::core::models::{SubState, TaskKind};
    let (_dir, mut app) = app_with_board();
    let mut parent = app
        .ops
        .create_task(NewTask::titled("Parent with waiting helpers"))
        .unwrap();
    parent.status = TaskStatus::InProgress;
    app.ops.storage.save_task(&parent).unwrap();
    let now = crate::core::timefmt::now();
    for (title, state, restart) in [
        ("Running", Some(SubState::Running), false),
        ("Queued", None, false),
        ("Restarting", Some(SubState::Running), true),
        ("Done", Some(SubState::Done), false),
        ("Failed", Some(SubState::Failed), false),
    ] {
        let mut sub = app
            .ops
            .create_task(NewTask {
                title: title.into(),
                parent_task: Some(parent.id.clone()),
                ..NewTask::default()
            })
            .unwrap();
        sub.kind = Some(TaskKind::Subagent);
        sub.spawned = true;
        sub.sub_state = state;
        sub.created_at = now;
        if restart {
            sub.restart_at = Some(now + chrono::Duration::minutes(5));
            sub.status = TaskStatus::InProgress;
        } else if state.is_some_and(|state| state.is_terminal()) {
            sub.status = TaskStatus::Done;
            sub.completed_at = Some(now);
        } else {
            sub.status = TaskStatus::InProgress;
        }
        app.ops.storage.save_task(&sub).unwrap();
    }
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    assert_eq!(
        super::card::subagent_badge(&app, &parent.id),
        Some("⑂ 1▶ 2⏳ 1✓ 1✗".to_string())
    );
    // No waiting subagent: the group disappears and the badge is as before.
    let (_dir, app, parent, _ids) = board_with_subagents();
    assert_eq!(
        super::card::subagent_badge(&app, &parent),
        Some("⑂ 1▶ 1✓ 1✗".to_string())
    );
}

/// TASK-674 / MSG-131: a subagent row counts its run time from the LAST
/// session's start — not from the subagent's creation, which would fold in
/// the queue or quota wait before the launch — shows the session's waiting
/// state, and reads tokens from the live session while no stats event has
/// landed yet (a running subagent no longer reads as 0 tokens).
#[test]
fn subagent_rows_show_session_state_last_run_time_and_live_tokens() {
    use crate::core::models::{SubState, TaskKind};
    use crate::core::telemetry::{SessionProgress, TokenBreakdown};
    let (dir, mut app) = app_with_board();
    let mut parent = app
        .ops
        .create_task(NewTask::titled("Parent of timed helpers"))
        .unwrap();
    parent.status = TaskStatus::InProgress;
    app.ops.storage.save_task(&parent).unwrap();
    let now = crate::core::timefmt::now();
    let mut ids = Vec::new();
    // Created two hours ago (it sat out a provider quota), launched 30s ago.
    let mut running = app
        .ops
        .create_task(NewTask {
            title: "Late starter".into(),
            parent_task: Some(parent.id.clone()),
            ..NewTask::default()
        })
        .unwrap();
    running.kind = Some(TaskKind::Subagent);
    running.spawned = true;
    running.sub_state = Some(SubState::Running);
    running.status = TaskStatus::InProgress;
    running.created_at = now - chrono::Duration::hours(2);
    running.session = Some("ses-sub-run".into());
    app.ops.storage.save_task(&running).unwrap();
    ids.push(running.id.clone());
    // Running, but its session is in a declared wait.
    let mut waiting = app
        .ops
        .create_task(NewTask {
            title: "Waiting helper".into(),
            parent_task: Some(parent.id.clone()),
            ..NewTask::default()
        })
        .unwrap();
    waiting.kind = Some(TaskKind::Subagent);
    waiting.spawned = true;
    waiting.sub_state = Some(SubState::Running);
    waiting.status = TaskStatus::InProgress;
    waiting.created_at = now - chrono::Duration::minutes(10);
    waiting.session = Some("ses-sub-wait".into());
    app.ops.storage.save_task(&waiting).unwrap();
    ids.push(waiting.id.clone());

    let sessions = SessionManager::new(dir.path());
    sessions.link_session(&running.id, "ses-sub-run").unwrap();
    let mut session = sessions.load_session("ses-sub-run").unwrap();
    session.started_at = now - chrono::Duration::seconds(30);
    sessions.save_session(&session).unwrap();
    sessions.link_session(&waiting.id, "ses-sub-wait").unwrap();
    sessions
        .set_wait(
            "ses-sub-wait",
            now + chrono::Duration::minutes(10),
            Some("quota reset".into()),
        )
        .unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).expect("reload");
    // The live session's transcript split; no stats event exists for it yet.
    app.session_progress.insert(
        running.id.clone(),
        SessionProgress {
            breakdown: Some(TokenBreakdown {
                input: 1000,
                output: 200,
                cache_read: 0,
                cache_write: 0,
            }),
            ..Default::default()
        },
    );
    app.focused_column = app
        .board
        .columns
        .iter()
        .position(|column| column.id == "in_progress")
        .unwrap();
    app.focused_card = 0;
    app.handle_key(key(KeyCode::Enter)).unwrap();
    let rendered = render_at(&mut app, 140, 30);
    let row = |id: &str| {
        rendered
            .lines()
            .find(|line| line.contains(id))
            .unwrap_or_else(|| panic!("no row for {id}:\n{rendered}"))
            .to_string()
    };
    let running_row = row(&running.id);
    assert!(
        running_row.contains("30s"),
        "run time from the last session: {running_row}"
    );
    assert!(
        !running_row.contains("2h00m"),
        "creation-to-now leaked in: {running_row}"
    );
    assert!(
        running_row.contains("1.2k"),
        "live session tokens: {running_row}"
    );
    let waiting_row = row(&waiting.id);
    assert!(waiting_row.contains('⏳'), "waiting glyph: {waiting_row}");
    assert!(
        waiting_row.contains("waiting"),
        "waiting label: {waiting_row}"
    );
}

/// MSG-131: with a session on record, the header and the Analytics panel show
/// that session's own time and tokens instead of the all-runs totals — the
/// totals would fold a provider-quota wait between sessions into the run
/// time.
#[test]
fn detail_header_prefers_the_last_sessions_own_numbers() {
    let (dir, mut app) = app_with_board();
    app.settings.detail_header_expanded = true;
    let mut task = app
        .ops
        .create_task(NewTask::titled("Sat out a quota"))
        .unwrap();
    let at = |minutes: i64| {
        crate::core::timefmt::format(&(task.created_at + chrono::Duration::minutes(minutes)))
    };
    let events = [
        format!(
            r#"{{"kind":"phase","ts":"{}","task_id":"{}","phase":"running","edge":"enter"}}"#,
            at(1),
            task.id
        ),
        format!(
            r#"{{"kind":"phase","ts":"{}","task_id":"{}","phase":"running","edge":"exit"}}"#,
            at(41),
            task.id
        ),
        format!(
            r#"{{"kind":"usage","ts":"{}","task_id":"{}","session_id":"ses-old","tokens":1,"input":1200000,"output":45600,"cache_read":1080000,"cache_write":0}}"#,
            at(41),
            task.id
        ),
        format!(
            r#"{{"kind":"phase","ts":"{}","task_id":"{}","phase":"running","edge":"enter"}}"#,
            at(50),
            task.id
        ),
        format!(
            r#"{{"kind":"phase","ts":"{}","task_id":"{}","phase":"running","edge":"exit"}}"#,
            at(55),
            task.id
        ),
    ];
    let stats_dir = dir.path().join(".kanban/stats");
    std::fs::create_dir_all(&stats_dir).unwrap();
    std::fs::write(stats_dir.join("events.jsonl"), events.join("\n")).unwrap();
    // The current run started five minutes ago; the all-runs total is 45m.
    task.status = TaskStatus::InProgress;
    task.session = Some("ses-new".into());
    app.ops.storage.save_task(&task).unwrap();
    let sessions = SessionManager::new(dir.path());
    sessions.link_session(&task.id, "ses-new").unwrap();
    let mut session = sessions.load_session("ses-new").unwrap();
    session.started_at = crate::core::timefmt::now() - chrono::Duration::minutes(5);
    sessions.save_session(&session).unwrap();

    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    app.focused_column = app
        .board
        .columns
        .iter()
        .position(|column| column.id == "in_progress")
        .unwrap();
    app.focused_card = 0;
    app.handle_key(key(KeyCode::Enter)).unwrap();

    let expanded = render_at(&mut app, 96, 28);
    assert!(
        expanded.contains("Time 5m · last of 2 runs"),
        "analytics row shows the last session only:\n{expanded}"
    );
    assert!(!expanded.contains("Time 45m"), "{expanded}");
    app.handle_key(key(KeyCode::Char('z'))).unwrap();
    let collapsed = render_at(&mut app, 96, 28);
    assert!(
        collapsed.contains("▶ 5m · last of 2 runs"),
        "collapsed header shows the last session only:\n{collapsed}"
    );
}

#[test]
fn z_and_a_header_click_toggle_the_collapsed_task_header() {
    let (dir, mut app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask {
            title: "Header card".to_string(),
            description: "First line of the description".to_string(),
            ..Default::default()
        })
        .unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    app.clamp_focus();
    app.handle_key(key(KeyCode::Enter)).unwrap();
    assert_eq!(app.detail.as_ref().unwrap().task_id, task.id);

    let collapsed = render_at(&mut app, 96, 28);
    assert!(collapsed.contains("Task ▸ z"), "{collapsed}");
    assert!(!collapsed.contains("Description:"), "{collapsed}");
    assert!(!collapsed.contains(" Analytics "), "{collapsed}");
    insta::assert_snapshot!("detail_header_collapsed", collapsed);

    app.handle_key(key(KeyCode::Char('z'))).unwrap();
    assert!(app.settings.detail_header_expanded);
    let expanded = render_at(&mut app, 96, 28);
    assert!(expanded.contains("Task ▾ z"), "{expanded}");
    assert!(expanded.contains("Description:"), "{expanded}");
    assert!(expanded.contains(" Analytics "), "{expanded}");
    // The choice is saved in the board's tui config.
    let config = std::fs::read_to_string(dir.path().join(".kanban/config.yaml")).unwrap();
    assert!(config.contains("detail_header_expanded: true"), "{config}");

    // A click on the header body collapses it again.
    let header = app
        .hitboxes
        .iter()
        .find(|hitbox| hitbox.action == HitAction::Action(UiAction::ToggleDetailHeader))
        .copied()
        .expect("header hitbox");
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        header.area.x + 2,
        header.area.y + 1,
    ))
    .unwrap();
    assert!(!app.settings.detail_header_expanded);

    // A short terminal keeps it collapsed even when expanded is saved.
    app.settings.detail_header_expanded = true;
    let short = render_at(&mut app, 96, 20);
    assert!(short.contains("Task ▸ z"), "{short}");
}

#[test]
fn alt_arrows_switch_the_diff_tab_and_arrows_move_between_its_panes() {
    let (dir, mut app) = app_with_board();
    let task = app.ops.create_task(NewTask::titled("Diff card")).unwrap();
    // A non-isolated run: originals in the task's backups, edits in place.
    let backups = dir.path().join(".kanban/backups").join(&task.id);
    std::fs::create_dir_all(backups.join("src")).unwrap();
    std::fs::write(backups.join("src/a.txt"), "one\ntwo\nthree\n").unwrap();
    std::fs::write(backups.join("notes.md"), "old\n").unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/a.txt"), "one\nTWO\nthree\nfour\n").unwrap();
    std::fs::write(dir.path().join("notes.md"), "new\n").unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    app.clamp_focus();
    app.handle_key(key(KeyCode::Enter)).unwrap();
    assert_eq!(app.detail.as_ref().unwrap().task_id, task.id);
    app.tick().unwrap();

    let thread = render_at(&mut app, 96, 28);
    assert!(
        thread.contains("Thread │ Diff +3 −2 (2) · M-←→"),
        "{thread}"
    );
    assert!(thread.contains("Δ +3 −2 · 2 files · M-→"), "{thread}");

    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::ALT))
        .unwrap();
    let list = render_at(&mut app, 96, 28);
    assert!(
        list.contains("backups vs current files · +3 −2 · 2 files"),
        "{list}"
    );
    // Files on the left, the first file's hunk on the right.
    assert!(list.contains("│notes.md  "), "{list}");
    assert!(list.contains("│src/a.txt  "), "{list}");
    assert!(list.contains("│+new"), "{list}");
    assert!(!list.contains("+TWO"), "{list}");

    // ↓ on the list selects the second file and shows its lines.
    app.handle_key(key(KeyCode::Down)).unwrap();
    let split = render_at(&mut app, 96, 28);
    assert!(split.contains("│@@ -1,3 +1,4 @@"), "{split}");
    assert!(split.contains("│+TWO"), "{split}");
    assert!(!split.contains("+new"), "{split}");
    insta::assert_snapshot!("detail_diff_tab_split", split);

    // → focuses the lines: ↓ scrolls them and keeps the selected file.
    app.handle_key(key(KeyCode::Right)).unwrap();
    assert!(app.detail.as_ref().unwrap().diff.lines_focused);
    render_at(&mut app, 96, 12);
    let max = app.detail.as_ref().unwrap().diff.max_scroll;
    assert!(max > 0, "a short panel overflows the hunk");
    app.handle_key(key(KeyCode::Down)).unwrap();
    let view = &app.detail.as_ref().unwrap().diff;
    assert_eq!((view.selected, view.scroll), (1, 1));
    // Ctrl moves by ten, clamped to the end.
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(app.detail.as_ref().unwrap().diff.scroll, max);
    // ← returns to the list; ↑ selects the first file again from the top.
    app.handle_key(key(KeyCode::Left)).unwrap();
    app.handle_key(key(KeyCode::Up)).unwrap();
    let view = &app.detail.as_ref().unwrap().diff;
    assert_eq!(
        (view.lines_focused, view.selected, view.scroll),
        (false, 0, 0)
    );

    // A click on a file row selects it and focuses the list.
    app.handle_key(key(KeyCode::Enter)).unwrap();
    assert!(app.detail.as_ref().unwrap().diff.lines_focused);
    render_at(&mut app, 96, 28);
    let second = app
        .hitboxes
        .iter()
        .find(|hitbox| hitbox.action == HitAction::Action(UiAction::SelectDiffFile(1)))
        .copied()
        .expect("file row hitbox");
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        second.area.x + 1,
        second.area.y,
    ))
    .unwrap();
    let view = &app.detail.as_ref().unwrap().diff;
    assert_eq!((view.lines_focused, view.selected), (false, 1));

    // Alt+← returns to the thread; a plain g no longer touches the tabs.
    app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::ALT))
        .unwrap();
    let back = render_at(&mut app, 96, 28);
    assert!(back.contains("MSG-001"), "{back}");
}

pub(super) fn review_diff_app() -> (tempfile::TempDir, App, String) {
    let (dir, mut app) = app_with_board();
    let task = app
        .ops
        .create_task(NewTask::titled("Review patch"))
        .unwrap();
    app.ops.move_task(&task.id, "review", false).unwrap();
    let diffs = dir.path().join(".kanban/diffs");
    std::fs::create_dir_all(&diffs).unwrap();
    std::fs::write(
        diffs.join(format!("{}-{}.patch", task.id, task.created_at.and_utc().timestamp_micros())),
        concat!(
            "diff --git a/notes.md b/notes.md\n",
            "--- a/notes.md\n+++ b/notes.md\n@@ -1 +1 @@\n-old\n+new\n",
            "diff --git a/src/old.rs b/src/new.rs\n",
            "similarity index 100%\nrename from src/old.rs\nrename to src/new.rs\n",
            "index 0123456789012345678901234567890123456789..0123456789012345678901234567890123456789\n",
        ),
    ).unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    app.focused_column = review_column(&app);
    app.handle_key(key(KeyCode::Enter)).unwrap();
    app.tick().unwrap();
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::ALT))
        .unwrap();
    (dir, app, task.id)
}

#[test]
fn review_diff_shows_rename_viewed_progress_and_shortcuts() {
    let (_dir, mut app, _) = review_diff_app();
    app.handle_key(key(KeyCode::End)).unwrap();
    let mark = KeyEvent::new(KeyCode::Char('g'), KeyModifiers::ALT);
    app.handle_key(mark).unwrap();
    app.tick().unwrap();
    let rendered = render_snapshot(&mut app);
    assert!(
        rendered.contains("Viewed 1/2 · M-g mark · M-i comment"),
        "{rendered}"
    );
    assert!(rendered.contains("src/old.rs → src/new.rs"), "{rendered}");
    assert!(rendered.contains("R ✓ src/new.rs"), "{rendered}");
    assert!(rendered.contains("M ○ notes.md"), "{rendered}");
    insta::assert_snapshot!("review_diff", rendered);

    app.handle_key(key(KeyCode::Right)).unwrap();
    app.handle_key(mark).unwrap();
    app.tick().unwrap();
    assert!(render_snapshot(&mut app).contains("Viewed 0/2"));
}

#[test]
fn review_diff_comment_shortcut_appends_to_the_unsaved_draft() {
    let (dir, mut app, task_id) = review_diff_app();
    let comment = KeyEvent::new(KeyCode::Char('i'), KeyModifiers::ALT);
    let save = KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL);
    app.handle_key(key(KeyCode::Char('i'))).unwrap();
    assert_eq!(app.detail.as_ref().unwrap().focus, DetailFocus::Edits);
    app.handle_paste("nline feedback").unwrap();
    app.handle_key(comment).unwrap();
    assert!(
        app.modal.is_none(),
        "comment chord belongs to the Diff panes"
    );
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::ALT))
        .unwrap();
    app.handle_key(key(KeyCode::End)).unwrap();
    app.handle_key(key(KeyCode::Right)).unwrap();
    app.handle_key(comment).unwrap();
    assert!(matches!(
        app.modal.as_ref().map(|modal| &modal.modal),
        Some(Modal::ReviewFileComment { path, .. }) if path == "src/new.rs"
    ));
    app.handle_key(save).unwrap();
    assert!(app.modal.as_ref().unwrap().error.is_some());
    app.handle_paste("Explain the change").unwrap();
    app.handle_key(key(KeyCode::Enter)).unwrap();
    app.handle_paste("Add a regression test").unwrap();
    app.handle_key(key(KeyCode::Tab)).unwrap();
    app.handle_paste("2").unwrap();
    app.handle_key(save).unwrap();
    assert!(app.modal.is_none());
    let body = "Explain the change\nAdd a regression test";
    let formatted =
        crate::core::operations::format_file_review_edit("src/new.rs", Some(2), body).unwrap();
    let draft = format!("inline feedback\n{formatted}");
    assert_eq!(
        app.detail.as_ref().unwrap().review_edits.lines().join("\n"),
        draft
    );
    assert!(
        app.ops
            .get_task(&task_id)
            .unwrap()
            .unwrap()
            .review_edits
            .is_empty()
    );

    app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL))
        .unwrap();
    let edits = ThreadManager::new(dir.path())
        .unwrap()
        .messages_of_kind(&task_id, crate::core::models::MessageKind::ReviewEdit)
        .unwrap();
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].body, draft);
}

/// `Ctrl+O` on the Diff tab hands the selected file's folder to the file
/// manager; a deleted file falls back to its nearest existing folder.
#[test]
fn ctrl_o_on_the_diff_tab_opens_the_selected_files_folder() {
    let (dir, mut app) = app_with_board();
    let task = app.ops.create_task(NewTask::titled("Diff card")).unwrap();
    let backups = dir.path().join(".kanban/backups").join(&task.id);
    std::fs::create_dir_all(backups.join("gone/deep")).unwrap();
    std::fs::create_dir_all(backups.join("src")).unwrap();
    std::fs::write(backups.join("gone/deep/x.txt"), "old\n").unwrap();
    std::fs::write(backups.join("src/a.txt"), "one\n").unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/a.txt"), "ONE\n").unwrap();
    let store_dir = tempfile::tempdir().expect("store");
    let marker = store_dir.path().join("marker");
    let store = ProjectStore::at(store_dir.path());
    let mut config = store.load_global_config().expect("global config");
    config.tui.insert(
        serde_yaml_ng::Value::String("file_manager".to_string()),
        serde_yaml_ng::Value::String(format!("sh -c 'printf %s \"$0\" > {}'", marker.display())),
    );
    store.save_global_config(&config).expect("save config");
    app.set_project_store(store);
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    app.clamp_focus();
    app.handle_key(key(KeyCode::Enter)).unwrap();
    app.tick().unwrap();
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::ALT))
        .unwrap();

    let ctrl_o = KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL);
    let opened = |app: &mut App| {
        let _ = std::fs::remove_file(&marker);
        app.handle_key(ctrl_o).unwrap();
        assert!(app.status.starts_with("Opened "), "{}", app.status);
        for _ in 0..200 {
            if let Ok(content) = std::fs::read_to_string(&marker) {
                return content;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("opener never ran");
    };
    // Files list sorted: gone/deep/x.txt first, src/a.txt second.
    assert_eq!(opened(&mut app), dir.path().to_string_lossy());
    app.handle_key(key(KeyCode::Down)).unwrap();
    assert_eq!(opened(&mut app), dir.path().join("src").to_string_lossy());
}

/// `tui.detail_tab: diff` opens a task on its Diff tab once the diff shows
/// changes; a task without changes stays on the thread.
#[test]
fn detail_tab_diff_setting_opens_tasks_with_changes_on_the_diff_tab() {
    let (dir, mut app) = app_with_board();
    app.settings.detail_tab_diff = true;
    let plain = app.ops.create_task(NewTask::titled("Plain card")).unwrap();
    let changed = app.ops.create_task(NewTask::titled("Diff card")).unwrap();
    let backups = dir.path().join(".kanban/backups").join(&changed.id);
    std::fs::create_dir_all(&backups).unwrap();
    std::fs::write(backups.join("notes.md"), "old\n").unwrap();
    std::fs::write(dir.path().join("notes.md"), "new\n").unwrap();
    app.board = super::app::BoardSnapshot::load(&app.ops).unwrap();
    app.clamp_focus();
    // Both cards share a column: Enter opens the focused one, Esc returns.
    let open = |app: &mut App, second: bool| {
        if app.detail.is_some() {
            app.handle_key(key(KeyCode::Esc)).unwrap();
        }
        app.clamp_focus();
        app.handle_key(key(KeyCode::Up)).unwrap();
        if second {
            app.handle_key(key(KeyCode::Down)).unwrap();
        }
        app.handle_key(key(KeyCode::Enter)).unwrap();
    };

    open(&mut app, false);
    assert_eq!(app.detail.as_ref().unwrap().task_id, plain.id);
    app.tick().unwrap();
    let detail = app.detail.as_ref().unwrap();
    assert!(!detail.diff.open, "no changes: the thread stays");
    assert!(!detail.diff.open_when_loaded);

    open(&mut app, true);
    assert_eq!(app.detail.as_ref().unwrap().task_id, changed.id);
    assert!(
        !app.detail.as_ref().unwrap().diff.open,
        "waits for the diff"
    );
    app.tick().unwrap();
    assert!(app.detail.as_ref().unwrap().diff.open, "changes: Diff tab");

    // Alt+← back to the thread sticks across later diff refreshes.
    app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::ALT))
        .unwrap();
    app.tick().unwrap();
    assert!(!app.detail.as_ref().unwrap().diff.open);

    // The default (thread) never switches on its own.
    app.settings.detail_tab_diff = false;
    open(&mut app, false);
    open(&mut app, true);
    assert_eq!(app.detail.as_ref().unwrap().task_id, changed.id);
    app.tick().unwrap();
    assert!(!app.detail.as_ref().unwrap().diff.open);
}

#[test]
fn project_settings_save_the_detail_tab_and_inherit_it_by_default() {
    let (_store, mut app) = inherit_settings_app(true);
    assert!(
        !app.settings.detail_tab_diff,
        "global default is the thread"
    );
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");
    {
        let modal = app.modal.as_mut().unwrap();
        assert!(
            modal
                .inherit
                .get(crate::core::config::InheritGroup::DetailTab)
        );
        assert!(!modal.field_enabled(DialogField::DetailTabDiff));
        modal.focus_field(DialogField::InheritDetailTab);
    }
    app.handle_key(key(KeyCode::Char(' ')))
        .expect("untick task screen");
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::DetailTabDiff);
    app.handle_key(key(KeyCode::Char(' '))).expect("tick diff");
    app.modal
        .as_mut()
        .unwrap()
        .focus_field(DialogField::Confirm);
    app.handle_key(key(KeyCode::Enter)).expect("save");
    assert!(app.modal.is_none(), "{:?}", app.status);

    let raw = raw_project_config(&app);
    assert_eq!(raw["inherit"]["detail_tab"].as_bool(), Some(false));
    assert_eq!(raw["tui"]["detail_tab"].as_str(), Some("diff"));
    assert!(app.settings.detail_tab_diff);
}

#[test]
fn settings_designer_tab_edits_and_saves_the_promptmaxer() {
    let (_dir, mut app) = settings_app();
    app.handle_key(key(KeyCode::Char('s')))
        .expect("open settings");
    app.modal
        .as_mut()
        .unwrap()
        .set_settings_tab(SettingsTab::Designer);
    insta::assert_snapshot!(
        "settings_tab_designer_promptmax",
        render_at(&mut app, 80, 40)
    );
    {
        let modal = app.modal.as_mut().expect("settings");
        assert!(
            modal
                .options_for(DialogField::PromptmaxModel)
                .iter()
                .any(|option| option.value.as_deref() == Some("same")),
            "promptmax model list offers same"
        );
        modal.focus_field(DialogField::PromptmaxEnabled);
    }
    app.handle_key(key(KeyCode::Char(' '))).expect("enable");
    app.handle_key(key(KeyCode::Down)).expect("to mega");
    assert_eq!(
        app.modal.as_ref().unwrap().active_field(),
        DialogField::PromptmaxMega
    );
    app.handle_key(key(KeyCode::Char(' '))).expect("mega");
    app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL))
        .expect("save");
    assert!(app.modal.is_none(), "save should close the dialog");

    let saved = app.ops.config.load_fresh().expect("reload");
    let orch = crate::core::config::OrchestrationSettings::from_mapping(&saved.orchestration);
    assert!(orch.promptmax.bot.enabled);
    assert_eq!(
        orch.promptmax.style,
        crate::core::config::PromptmaxStyle::Mega
    );
    assert_eq!(orch.promptmax.bot.model.as_deref(), Some("same"));
}

/// `ModalState` holds every modal's state and is moved by value through deep
/// TUI call chains. Debug test threads have a 2 MiB stack, so large inline
/// fields caused stack overflows (TASK-605/606). Box new large fields
/// (pickers, TextAreas) instead of raising the budget.
#[test]
fn modal_state_size_budget() {
    let size = std::mem::size_of::<ModalState>();
    assert!(
        size <= 4096,
        "ModalState is {size} bytes, over the 4096-byte budget; box new large \
         fields (pickers, TextAreas) instead of raising the budget"
    );
}
