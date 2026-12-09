use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::symbols;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::core::models::{IntegrationState, RunPhase, SubState, Task, TaskStatus};
use crate::core::session::SessionState;
use crate::core::telemetry::{SessionProgress, TokenBreakdown};

use super::app::App;
use super::theme::Theme;

pub fn render_card(
    frame: &mut Frame<'_>,
    app: &App,
    task: &Task,
    area: Rect,
    focused: bool,
    hovered: bool,
    dragging: bool,
) {
    let session_state = app.board.session_states.get(&task.id).copied();
    let retrying = task.restart_at.is_some();
    let border = if session_state == Some(SessionState::Crashed) && !retrying {
        app.theme.err
    } else if retrying || task.review_unseen || (task.has_questions && !hovered) {
        app.theme.warn
    } else if focused || hovered {
        app.theme.focus
    } else {
        app.theme.border
    };
    let compact = area.height == 1;
    let line_width = if compact {
        area.width
    } else {
        area.width.saturating_sub(2)
    }
    .max(1) as usize;
    let query = app.search.text();
    let id_style = if focused || hovered {
        Style::default()
            .fg(app.theme.focus)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(app.theme.muted)
    };
    let visible_id = truncate_display(&sanitize_terminal_text(&task.id), line_width);
    let title_width = if compact {
        line_width.saturating_sub(
            UnicodeWidthStr::width(visible_id.as_str())
                + 1
                + 2 * usize::from(task.review_unseen)
                + 2 * usize::from(task.has_questions),
        )
    } else {
        line_width
    };
    let visible_title = truncate_display(&sanitize_terminal_text(&task.title), title_width);
    let mut title_spans = Vec::new();
    if task.review_unseen {
        title_spans.push(Span::styled("● ", Style::default().fg(app.theme.warn)));
    }
    if compact && task.has_questions {
        title_spans.push(Span::styled("? ", Style::default().fg(app.theme.warn)));
    }
    title_spans.extend(highlight_matches(
        &visible_id,
        &query,
        id_style,
        app.theme.warn,
    ));
    title_spans.push(Span::raw(" "));
    title_spans.extend(highlight_matches(
        &visible_title,
        &query,
        Style::default(),
        app.theme.warn,
    ));
    if compact {
        let style = Style::default().bg(app.theme.bg).fg(app.theme.fg);
        let style = if focused || hovered || dragging {
            style.add_modifier(Modifier::REVERSED)
        } else {
            style
        };
        frame.render_widget(Paragraph::new(Line::from(title_spans)).style(style), area);
        return;
    }
    let mut lines = vec![Line::from(title_spans)];
    let extra = app.board.extras.get(&task.id);
    // The open question goes right under the title: it is the thing the
    // human must act on, and short cards truncate from the bottom.
    if let Some(preview) = extra.and_then(|extra| extra.question_preview.as_deref()) {
        lines.push(Line::from(Span::styled(
            truncate_display(
                &format!("? {}", sanitize_terminal_text(preview)),
                line_width,
            ),
            Style::default()
                .fg(app.theme.warn)
                .add_modifier(Modifier::BOLD),
        )));
    }
    let mut badges = badges(task, session_state, app);
    if extra.is_some_and(|extra| extra.waiting) {
        badges.push(("⏳ waiting".to_string(), app.theme.ok));
    }
    if !badges.is_empty() {
        let badge_spans = badges
            .drain(..)
            .enumerate()
            .flat_map(|(index, (badge, color))| {
                let separator = (index > 0).then(|| Span::raw(" "));
                separator.into_iter().chain(std::iter::once(Span::styled(
                    truncate_display(&badge, line_width),
                    Style::default().fg(color),
                )))
            })
            .collect::<Vec<_>>();
        lines.push(Line::from(badge_spans));
    }
    // A live designer/reviewer earns its own "▶ running" row in the role
    // color: those stages run long, and the colored row marks the burning
    // card at a glance. Executor keeps the badge-only look.
    if session_state == Some(SessionState::Live)
        && matches!(
            task.run_phase,
            Some(RunPhase::Promptmax | RunPhase::Design | RunPhase::Review)
        )
    {
        lines.push(Line::from(Span::styled(
            "▶ running",
            Style::default()
                .fg(phase_color(&app.theme, task.run_phase))
                .add_modifier(Modifier::BOLD),
        )));
    }
    // Live agent telemetry replaces the description on a running card: what the
    // agent is doing now is more actionable than the static blurb, and it keeps
    // the card's height bounded.
    let progress = app.session_progress.get(&task.id).filter(|p| p.has_data());
    if let Some(progress) = progress {
        lines.extend(telemetry_lines(
            progress,
            app.task_tokens.get(&task.id),
            phase_color(&app.theme, task.run_phase),
            app.theme.muted,
            line_width,
        ));
    } else if !task.description.is_empty() {
        let description = truncate_display(
            &sanitize_terminal_text(&task.description).replace('\n', " "),
            line_width,
        );
        lines.push(Line::from(highlight_matches(
            &description,
            &query,
            Style::default().fg(app.theme.muted),
            app.theme.warn,
        )));
    }
    // The card in flight is inverted and bold-bordered so the source of a drag
    // stays visible while the cursor is off over the drop column.
    let border_style = if dragging {
        Style::default().fg(border).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(border)
    };
    let mut card_style = Style::default().bg(app.theme.bg).fg(app.theme.fg);
    if dragging {
        card_style = card_style.add_modifier(Modifier::REVERSED);
    }
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_style(border_style);
    // Suggestion counter in the top-right corner of the border, on every
    // column: it costs no content line and reads as "ideas left in here".
    if let Some(count) = app
        .board
        .suggestions
        .get(&task.id)
        .map(|suggestions| suggestions.count)
        .filter(|count| *count > 0)
    {
        block = block.title_top(
            Line::from(Span::styled(
                count.to_string(),
                Style::default()
                    .fg(app.theme.focus)
                    .add_modifier(Modifier::BOLD),
            ))
            .right_aligned(),
        );
    }
    frame.render_widget(Paragraph::new(lines).block(block).style(card_style), area);
}

/// The hole a lifted card leaves behind: the exact slot it occupied, drawn as
/// an empty dash-dot rectangle. Nothing else in the column shifts while the
/// card rides the cursor, so the drop reads as "back here or somewhere else".
pub fn render_drag_placeholder(frame: &mut Frame<'_>, theme: &Theme, area: Rect) {
    let dash_dot = symbols::border::Set {
        top_left: "┌",
        top_right: "┐",
        bottom_left: "└",
        bottom_right: "┘",
        vertical_left: "┆",
        vertical_right: "┆",
        horizontal_top: "┄",
        horizontal_bottom: "┄",
    };
    frame.render_widget(Clear, area);
    frame.render_widget(
        Block::default()
            .borders(Borders::ALL)
            .border_set(dash_dot)
            .border_style(Style::default().fg(theme.muted))
            .style(Style::default().bg(theme.bg)),
        area,
    );
}

#[cfg(test)]
pub fn highlight_title_matches(
    title: &str,
    query: &str,
    warn: ratatui::style::Color,
) -> Vec<Span<'static>> {
    highlight_matches(title, query, Style::default(), warn)
}

pub fn highlight_matches(
    title: &str,
    query: &str,
    base: Style,
    warn: ratatui::style::Color,
) -> Vec<Span<'static>> {
    if query.is_empty() {
        return vec![Span::styled(title.to_string(), base)];
    }
    let chars = title.chars().collect::<Vec<_>>();
    let ranges = case_insensitive_match_ranges(&chars, query);
    let mut spans = Vec::new();
    let mut plain_start = 0;
    for (start, end) in ranges {
        if plain_start < start {
            spans.push(Span::styled(
                chars[plain_start..start].iter().collect::<String>(),
                base,
            ));
        }
        spans.push(Span::styled(
            chars[start..end].iter().collect::<String>(),
            base.fg(warn),
        ));
        plain_start = end;
    }
    if plain_start < chars.len() {
        spans.push(Span::styled(
            chars[plain_start..].iter().collect::<String>(),
            base,
        ));
    }
    spans
}

pub fn case_insensitive_match(text: &str, query: &str) -> bool {
    !case_insensitive_match_ranges(&text.chars().collect::<Vec<_>>(), query).is_empty()
}

fn case_insensitive_match_ranges(chars: &[char], query: &str) -> Vec<(usize, usize)> {
    let query = query.to_lowercase();
    if query.is_empty() {
        return Vec::new();
    }
    let mut ranges = Vec::new();
    let mut start = 0;
    while start < chars.len() {
        let mut folded = String::new();
        let mut end = start;
        let mut matched = None;
        while end < chars.len() {
            folded.extend(chars[end].to_lowercase());
            if folded == query || folded.starts_with(&query) {
                matched = Some(end + 1);
                break;
            }
            if !query.starts_with(&folded) {
                break;
            }
            end += 1;
        }
        if let Some(end) = matched {
            ranges.push((start, end));
            start = end;
        } else {
            start += 1;
        }
    }
    ranges
}

pub fn badges(
    task: &Task,
    session_state: Option<SessionState>,
    app: &App,
) -> Vec<(String, ratatui::style::Color)> {
    let mut badges = Vec::new();
    if task.run_duplicate {
        badges.push((
            "⚠ RUN_DUPLICATE · выбрать ветку в Review".into(),
            app.theme.err,
        ));
    }
    if let Some(node) = &task.landing_pending {
        badges.push((format!("ожидает landing на {node}"), app.theme.warn));
    }
    if let Some(runs) = app.board.remote_runs.get(&task.id) {
        for run in runs {
            badges.push((run.label(), app.theme.focus));
        }
    }
    if app.sync_board.has_conflict(&task.id) {
        badges.push(("⚠ sync".to_string(), app.theme.warn));
    }
    // Conflict is the one blocking isolation state (the report sits in
    // review_edits and a human must resolve it), so it leads the card and
    // displaces the plain worktree badge it implies.
    let conflicted = task.integration == IntegrationState::Conflict;
    if conflicted {
        badges.push(("⚠ conflict".to_string(), app.theme.err));
    }
    // Interactive is a persistent task flag, emitted first so a long volatile
    // session-state badge (`✖ crashed · u recover`) can never push it past the
    // card's right edge in a narrow column. It only matters while the task can
    // still run or is running; on Review/Done/Archive the flag is noise.
    if task.interactive && matches!(task.status, TaskStatus::Todo | TaskStatus::InProgress) {
        badges.push(("☑ interactive".to_string(), app.theme.ok));
    }
    // Design/review name the live bot. Queued never overlays a live session:
    // it means waiting for a slot. Live/waiting/crashed still come from
    // SessionState.
    let phase_badge = match task.run_phase {
        Some(RunPhase::Queued) => Some((
            match task.runner {
                Some(crate::core::config::Runner::Server) => "⏸ ждёт server",
                Some(crate::core::config::Runner::Laptop) => "⏸ ждёт laptop",
                Some(crate::core::config::Runner::Mobile) => "⏸ ждёт mobile",
                // Parked by the merge-conflict hold, not by a full board.
                _ if task.conflict_held => "⏸ conflict hold",
                _ => "⏸ queued",
            },
            app.theme.warn,
        )),
        Some(RunPhase::Orchestrate) => Some(("◧ plan", app.theme.focus)),
        Some(RunPhase::Promptmax) => Some(("✍ brief", app.theme.focus)),
        Some(RunPhase::Design) => Some(("✎ design", app.theme.focus)),
        Some(RunPhase::Review) => Some(("⚖ review", app.theme.review)),
        _ => None,
    };
    match session_state {
        Some(SessionState::Live) => {
            let label = match task.run_phase {
                Some(RunPhase::Orchestrate) => "◧ plan",
                Some(RunPhase::Promptmax) => "✍ brief",
                Some(RunPhase::Design) => "✎ design",
                Some(RunPhase::Review) => "⚖ review",
                _ => "▶ running",
            };
            badges.push((label.to_string(), phase_color(&app.theme, task.run_phase)));
        }
        Some(SessionState::Waiting) => {
            // A `sub wait` has no deadline: it ends when the subagents do.
            let label = match app.board.session_wait_subagents.get(&task.id) {
                Some(awaited) => subagent_wait_label(app, &task.id, awaited),
                None => app
                    .board
                    .session_wait_deadlines
                    .get(&task.id)
                    .map(|deadline| format!("⏳ until {}", deadline.format("%H:%M")))
                    .unwrap_or_else(|| "⏳ wait mode".to_string()),
            };
            badges.push((label, app.theme.warn));
        }
        Some(SessionState::Crashed) => match task.restart_at {
            Some(restart_at) => badges.push((retry_badge(restart_at), app.theme.warn)),
            None => badges.push(("✖ crashed · u recover".to_string(), app.theme.err)),
        },
        None => {
            if let Some(restart_at) = task.restart_at {
                badges.push((retry_badge(restart_at), app.theme.warn));
            } else if let Some((label, color)) = phase_badge {
                badges.push((label.to_string(), color));
            }
        }
    }
    if let Some(label) = subagent_badge(app, &task.id) {
        badges.push((label, app.theme.focus));
    }
    // Chaining only matters before the task runs: at In Progress the chain
    // already fired (or is moot) and past it the badge is noise, so the badge
    // lives on To Do alone and names the target task number.
    if task.status == TaskStatus::Todo
        && let Some(target) = task.chained_to.as_deref()
    {
        let number = target.rsplit('-').next().unwrap_or(target);
        badges.push((format!("↪ chain -> {number}"), app.theme.ok));
    }
    // A scheduled launch only matters while the task can still be picked up
    // by the timer, i.e. in To Do; once it runs the field is consumed.
    if task.status == TaskStatus::Todo
        && let Some(launch_at) = task.launch_at
    {
        badges.push((format!("🕐 {}", launch_at.format("%H:%M")), app.theme.focus));
    }
    if let Some(permission) = task.permission().filter(|p| *p != "full") {
        badges.push((
            format!("🔒 {}", sanitize_terminal_text(permission)),
            app.theme.muted,
        ));
    }
    if task.silence {
        badges.push(("🔇 silence".to_string(), app.theme.warn));
    }
    // Pending design/review stage marks, shown like the chain badge from the
    // moment the stage is scheduled (project-wide bot or the task's own
    // opt-in) until the stage completes: design until the plan is recorded
    // (`designed`), review until the verdict lands the task in human Review.
    // An active phase badge above already shows a running stage; it wins and
    // the pending mark stays off rather than duplicating it.
    // Waiting on a graph edge is the reason a To Do card is not running, so
    // it earns a badge of its own; `orchestrated` distinguishes the join node
    // (waiting for its own plan) from an ordinary planned node.
    if task.status == TaskStatus::Todo && !task.depends_on.is_empty() {
        badges.push((
            format!(
                "{} {}",
                if task.orchestrated {
                    "◧ joins"
                } else {
                    "⇢ after"
                },
                task.depends_on.len()
            ),
            app.theme.muted,
        ));
    }
    if matches!(task.status, TaskStatus::Todo | TaskStatus::InProgress) {
        if task.use_orchestrator
            && !task.orchestrated
            && !badges.iter().any(|(label, _)| label == "◧ plan")
        {
            badges.push(("◧ plan".to_string(), app.theme.focus));
        }
        if (app.board.promptmax_bot || task.use_promptmax)
            && !task.promptmaxed
            && !task.designed
            && !badges.iter().any(|(label, _)| label == "✍ brief")
        {
            badges.push(("✍ brief".to_string(), app.theme.focus));
        }
        if (app.board.designer_bot || task.use_designer)
            && !task.designed
            && !badges.iter().any(|(label, _)| label == "✎ design")
        {
            badges.push(("✎ design".to_string(), app.theme.focus));
        }
        if (app.board.reviewer_bot || task.use_reviewer)
            && !badges.iter().any(|(label, _)| label == "⚖ review")
        {
            badges.push(("⚖ review".to_string(), app.theme.review));
        }
    }
    if task.has_questions {
        badges.push(("? questions".to_string(), app.theme.warn));
    }
    // Isolation is passive information, so its badge trails the action ones.
    // The fields only exist while the worktree does (cleared on land-with-
    // cleanup, Done and abandon; kept on Conflict), except that a Conflict
    // task keeps its unmerged worktree — there the err-colored conflict badge
    // above already says what matters.
    if task.worktree.is_some() && !conflicted {
        badges.push(("⑂ worktree".to_string(), app.theme.muted));
    }
    badges
}

/// `⑂ 2▶ 1⏳ 1✓ 0✗`: a parent's subagents running, waiting (queued or
/// awaiting a crash restart), done, and failed or cancelled. The waiting
/// group only appears when non-empty. `None` without subagents.
pub fn subagent_badge(app: &App, task_id: &str) -> Option<String> {
    let subs = app.board.subagents.get(task_id).filter(|s| !s.is_empty())?;
    let (mut running, mut waiting, mut done, mut failed) = (0, 0, 0, 0);
    for sub in subs {
        match sub.sub_state {
            Some(SubState::Done) => done += 1,
            Some(SubState::Failed | SubState::Cancelled) => failed += 1,
            Some(SubState::Running) if sub.restart_at.is_none() => running += 1,
            // Queued behind a cap, or crashed and waiting for its restart.
            _ => waiting += 1,
        }
    }
    let waiting = if waiting > 0 {
        format!(" {waiting}⏳")
    } else {
        String::new()
    };
    Some(format!("⑂ {running}▶{waiting} {done}✓ {failed}✗"))
}

/// `⏳ сабагенты 2/5`: how many of the awaited subagents already finished.
fn subagent_wait_label(app: &App, task_id: &str, awaited: &[String]) -> String {
    let finished = app.board.subagents.get(task_id).map_or(0, |subs| {
        subs.iter()
            .filter(|sub| awaited.contains(&sub.id))
            .filter(|sub| sub.sub_state.is_some_and(SubState::is_terminal))
            .count()
    });
    format!("⏳ сабагенты {finished}/{}", awaited.len())
}

/// Role color for a delegated run: blue for design/planning, purple for
/// review, the default ok green for the executor. Shared by the live badge,
/// the "▶ running" row and the telemetry stats line so all three agree.
pub(super) fn phase_color(theme: &Theme, phase: Option<RunPhase>) -> Color {
    match phase {
        Some(RunPhase::Orchestrate | RunPhase::Promptmax | RunPhase::Design) => theme.focus,
        Some(RunPhase::Review) => theme.review,
        _ => theme.ok,
    }
}

pub fn retry_badge(restart_at: chrono::NaiveDateTime) -> String {
    format!("↻ retry {}", restart_at.format("%H:%M"))
}

/// The two live-telemetry rows for a running agent: a stats line (todo progress
/// bar, tokens, cost) and, when known, a `→ <last tool>` activity line. Either
/// may be empty; callers only reach here when [`SessionProgress::has_data`].
/// `tokens` is the task's cumulative split (`input/output`, matching the
/// detail Analytics panel); without one the live session's estimate shows.
/// `color` tints the stats line with the run role's color; `muted` styles the
/// activity line.
fn telemetry_lines(
    progress: &SessionProgress,
    tokens: Option<&TokenBreakdown>,
    color: Color,
    muted: Color,
    line_width: usize,
) -> Vec<Line<'static>> {
    let mut rows = Vec::new();
    let mut stats: Vec<String> = Vec::new();
    if let Some((done, total)) = progress.todos() {
        stats.push(format!("{} {done}/{total}", progress_bar(done, total, 5)));
    }
    if let Some(tokens) = tokens {
        stats.push(format!(
            "{}/{} tok",
            format_tokens(tokens.input),
            format_tokens(tokens.output)
        ));
    } else if let Some(tokens) = progress.tokens {
        stats.push(format!("{} tok", format_tokens(tokens)));
    }
    if let Some(cost) = progress.cost_usd {
        stats.push(format!("${cost:.2}"));
    }
    if let Some(tokens) = tokens.filter(|tokens| tokens.cache_read > 0) {
        let cache = format!("· cr {}", format_tokens(tokens.cache_read));
        let current = stats.join("  ");
        let gap = usize::from(!current.is_empty()) * 2;
        if current.width() + gap + cache.width() <= line_width {
            stats.push(cache);
        }
    }
    if !stats.is_empty() {
        rows.push(Line::from(Span::styled(
            truncate_display(&stats.join("  "), line_width),
            Style::default().fg(color),
        )));
    }
    if let Some(activity) = progress.last_activity.as_deref() {
        rows.push(Line::from(Span::styled(
            truncate_display(
                &format!("→ {}", sanitize_terminal_text(activity)),
                line_width,
            ),
            Style::default().fg(muted),
        )));
    }
    rows
}

/// A fixed-width block-glyph progress bar (`▓▓▓░░`). An empty list renders all
/// hollow rather than dividing by zero.
fn progress_bar(done: usize, total: usize, width: usize) -> String {
    // Round to the nearest cell so a nearly-complete bar is not shown full;
    // `checked_div` yields `None` (→ 0 filled) when the list is empty.
    let filled = ((done * width) + total / 2)
        .checked_div(total)
        .unwrap_or(0)
        .min(width);
    "▓".repeat(filled) + &"░".repeat(width - filled)
}

/// Compact token count: `842`, `12.4k`, `1.2M`.
pub(crate) fn format_tokens(tokens: i64) -> String {
    match tokens {
        n if n < 1_000 => n.to_string(),
        n if n < 1_000_000 => format!("{:.1}k", n as f64 / 1_000.0),
        n => format!("{:.1}M", n as f64 / 1_000_000.0),
    }
}

/// Inner content-line count a card needs (excludes the border). The column
/// layout grows every card to the tallest card in that column, so this must
/// mirror the line-pushing order in [`render_card`] exactly.
pub(crate) fn card_line_count(app: &App, task: &Task) -> u16 {
    let session_state = app.board.session_states.get(&task.id).copied();
    let extra = app.board.extras.get(&task.id);
    let mut lines: u16 = 1; // title
    if extra
        .and_then(|extra| extra.question_preview.as_deref())
        .is_some()
    {
        lines += 1;
    }
    let mut badge_count = badges(task, session_state, app).len();
    if extra.is_some_and(|extra| extra.waiting) {
        badge_count += 1;
    }
    if badge_count > 0 {
        lines += 1;
    }
    // Mirrors render_card: a live design/review phase adds the "▶ running" row.
    if session_state == Some(SessionState::Live)
        && matches!(
            task.run_phase,
            Some(RunPhase::Promptmax | RunPhase::Design | RunPhase::Review)
        )
    {
        lines += 1;
    }
    // The description is deliberately excluded: it stays the one row allowed to
    // clip, so a column of plain described cards keeps the configured height and
    // only questioned/running cards grow. Telemetry rows, by contrast, are
    // must-see and force growth.
    if let Some(progress) = app.session_progress.get(&task.id).filter(|p| p.has_data()) {
        if progress.todos().is_some()
            || progress.tokens.is_some()
            || app.task_tokens.contains_key(&task.id)
            || progress.cost_usd.is_some()
        {
            lines += 1;
        }
        if progress.last_activity.is_some() {
            lines += 1;
        }
    }
    lines
}

pub fn truncate_display(text: &str, max_width: usize) -> String {
    if UnicodeWidthStr::width(text) <= max_width {
        return text.to_string();
    }
    let mut out = String::new();
    let limit = max_width.saturating_sub(1);
    let mut width = 0;
    for ch in text.chars() {
        let ch_width = UnicodeWidthChar::width(ch).unwrap_or(0);
        if width + ch_width > limit {
            break;
        }
        width += ch_width;
        out.push(ch);
    }
    out.push('…');
    out
}

/// Clipboard text made safe to insert into a text field: line endings collapse
/// to `\n`, everything else goes through the terminal sanitizer.
pub fn sanitize_paste_text(text: &str) -> String {
    sanitize_terminal_text(&text.replace("\r\n", "\n").replace('\r', "\n"))
}

pub fn sanitize_terminal_text(text: &str) -> String {
    text.chars()
        .map(|ch| match ch {
            '\n' | '\t' => ch,
            '\u{001b}' | '\u{007f}'..='\u{009f}' => '�',
            ch if ch.is_control() => '�',
            ch => ch,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use ratatui::style::Color;

    use chrono::NaiveDate;

    use crate::core::models::RunPhase;
    use crate::core::telemetry::{SessionProgress, TokenBreakdown};
    use crate::tui::theme::Theme;

    use super::{
        case_insensitive_match, format_tokens, highlight_title_matches, phase_color, progress_bar,
        retry_badge, sanitize_terminal_text, telemetry_lines, truncate_display,
    };

    #[test]
    fn retry_badge_shows_the_deadline_clock() {
        let at = NaiveDate::from_ymd_opt(2026, 8, 23)
            .and_then(|d| d.and_hms_opt(14, 32, 0))
            .expect("valid fixture timestamp");
        assert_eq!(retry_badge(at), "↻ retry 14:32");
    }

    #[test]
    fn progress_bar_fills_and_rounds() {
        assert_eq!(progress_bar(0, 5, 5), "░░░░░");
        assert_eq!(progress_bar(5, 5, 5), "▓▓▓▓▓");
        assert_eq!(progress_bar(3, 5, 5), "▓▓▓░░");
        // 4/5 rounds up to 4 cells but must never overfill.
        assert_eq!(progress_bar(4, 5, 5), "▓▓▓▓░");
        // An empty list divides safely to all-hollow.
        assert_eq!(progress_bar(0, 0, 5), "░░░░░");
    }

    #[test]
    fn format_tokens_is_compact() {
        assert_eq!(format_tokens(842), "842");
        assert_eq!(format_tokens(12_400), "12.4k");
        assert_eq!(format_tokens(1_200_000), "1.2M");
    }

    #[test]
    fn sanitizes_terminal_control_sequences() {
        let malicious = "title\u{001b}]52;c;secret\u{0007}\u{001b}[2J";
        let sanitized = sanitize_terminal_text(malicious);
        assert!(!sanitized.contains('\u{001b}'));
        assert!(!sanitized.contains('\u{0007}'));
        assert!(sanitized.contains('�'));
    }

    #[test]
    fn preserves_safe_whitespace_and_unicode() {
        assert_eq!(
            sanitize_terminal_text("Привет\n世界\t🙂"),
            "Привет\n世界\t🙂"
        );
    }

    #[test]
    fn truncates_by_display_width() {
        assert_eq!(truncate_display("世界界", 5), "世界…");
        assert_eq!(truncate_display("task", 4), "task");
    }

    #[test]
    fn highlights_case_insensitive_unicode_matches_without_byte_indices() {
        let spans = highlight_title_matches("İSTANBUL İSTANBUL", "i̇s", Color::Yellow);
        assert_eq!(
            spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>(),
            "İSTANBUL İSTANBUL"
        );
        assert_eq!(
            spans
                .iter()
                .filter(|span| span.style.fg == Some(Color::Yellow))
                .count(),
            2
        );
    }

    #[test]
    fn filtering_and_highlighting_agree_for_expanded_unicode_lowercase() {
        let spans = highlight_title_matches("İstanbul", "i", Color::Yellow);
        assert!(case_insensitive_match("İstanbul", "i"));
        assert_eq!(spans[0].content.as_ref(), "İ");
        assert_eq!(spans[0].style.fg, Some(Color::Yellow));
    }

    #[test]
    fn phase_color_maps_run_roles_to_theme_colors() {
        let theme = Theme::named("dark");
        assert_eq!(phase_color(&theme, Some(RunPhase::Design)), theme.focus);
        assert_eq!(
            phase_color(&theme, Some(RunPhase::Orchestrate)),
            theme.focus
        );
        assert_eq!(phase_color(&theme, Some(RunPhase::Review)), theme.review);
        assert_eq!(phase_color(&theme, Some(RunPhase::Execute)), theme.ok);
        assert_eq!(phase_color(&theme, None), theme.ok);
    }

    #[test]
    fn telemetry_stats_line_takes_the_role_color() {
        let theme = Theme::named("dark");
        let progress = SessionProgress {
            tokens: Some(12_400),
            last_activity: Some("Edit src/x.rs".to_string()),
            ..SessionProgress::default()
        };
        let rows = telemetry_lines(&progress, None, theme.focus, theme.muted, 40);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].spans.len(), 1);
        assert_eq!(rows[0].spans[0].style.fg, Some(theme.focus));
        assert_eq!(rows[0].spans[0].content.as_ref(), "12.4k tok");
        assert_eq!(rows[1].spans[0].style.fg, Some(theme.muted));
    }

    #[test]
    fn telemetry_shows_task_input_output_split() {
        let theme = Theme::named("dark");
        let progress = SessionProgress {
            tokens: Some(12_400),
            ..SessionProgress::default()
        };
        let total = TokenBreakdown {
            input: 1_200_000,
            output: 15_300,
            ..TokenBreakdown::default()
        };
        let rows = telemetry_lines(&progress, Some(&total), theme.focus, theme.muted, 40);
        assert_eq!(rows[0].spans[0].content.as_ref(), "1.2M/15.3k tok");
    }
}
