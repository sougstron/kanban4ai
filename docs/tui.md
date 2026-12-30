# TUI keyboard shortcuts

Reference detail split out of [AGENTS.md](../AGENTS.md) so it is not
auto-loaded into every agent session. Read it when you are changing TUI key handling or dialogs.

## Markdown in task threads

Markdown pipe tables in message bodies render as bordered, aligned columns
with a bold header. Both `| A | B |` and `A | B` rows are supported; the
header must be followed by a separator such as `| --- | ---: |`.
Colon markers select left, center, or right alignment. Escaped pipes (`\|`)
remain part of a cell.

Column widths follow the thread panel width. Long cell text wraps inside its
column (including wide Unicode text); at widths too small for a grid, rows
render as `Header: value` pairs instead. Thread scrolling and mouse text
selection use the rendered rows. Tables inside fenced code blocks remain
literal text. Messages on disk are not rewritten.

Thread bodies support CommonMark headings (`#` through `######`, plus setext
headings), bold, italic, strikethrough, inline code, fenced/indented code,
bulleted and numbered lists, nested lists, task checkboxes, blockquotes and
horizontal rules. Code contents stay literal; fence delimiters are hidden.
HTML is displayed as text, not executed; formulas are not interpreted.

Markdown links display their label rather than their destination, including
reference links and autolinks. Hover underlines the link; left click opens it
with the desktop URL handler. HTTP, HTTPS and mailto destinations are supported;
other schemes are not clickable. Image syntax displays its alt text as a link,
not an embedded image. Shift-drag remains available for selecting link text.
Links retain their targets through table layout, Unicode wrapping and scrolling.
Linux requires `xdg-open` and a registered browser/mail handler; macOS uses
`open`. A missing opener is reported in the TUI status bar.

## TUI Keyboard Shortcuts

### Phone portrait layout

Below 70 terminal columns, the board shows only the focused column.
Cards occupy one row (task ID and truncated title); `?` marks open questions
and `●` marks unseen review updates. The selected row is inverted.
`←`/`→` and `Tab`/`Shift+Tab` switch columns; `↑`/`↓` and the wheel
scroll cards as on the desktop board. Resize to 70 columns or wider to restore
the side-by-side board without losing the selected column.

The top `‹ 1/4 ›` pager is also tappable: its left half selects the previous
column, its right half selects the next (wrapping at the ends). A card tap
selects it and opens its detail on release. The terminal must translate taps
into mouse events; no native touch/swipe protocol is required. Dialogs,
including nested agent/options panels, use the full terminal width in portrait
mode; forms keep their existing field scrolling and Save/Cancel controls.


Action hotkeys work on both the board (focused card) and the open detail view.

Detail type-to-edit: a Review task opens on the thread, so `Esc` closes the
detail at once. While the detail has a text panel (the Review editor, or the
answer box of an open question), a plain printable key never fires an action:
on the thread it moves focus into that panel (Review editor first) and is
typed there. `Tab` or a click focuses the editor explicitly. Actions then
live on `Alt+letter` from every panel (`Alt+y` approve, `Alt+r` run,
`Alt+Shift+f` run now, `Alt+x` reject, `Alt+q` close, …), shown as `M-y` on the
action buttons and status hints; buttons stay clickable. `Esc` leaves a text
panel, then closes the detail; `[`/`]`, arrows, PgUp/PgDn and the wheel still
drive the thread. Because every `Alt+letter` is a hotkey in the detail, the
textarea's own Alt bindings (`Alt+b/f/d/v`) are unavailable there — use
`Ctrl+←/→` to jump by word and `Alt+←/→`, `Ctrl/Alt+Backspace` or
`Ctrl/Alt+Delete` to delete a word. A detail with no text panel keeps
the plain-letter hotkeys.

Pinned result: when an agent pinned the folder (or file) holding its result
with `kanban result`, the detail meta shows a `Result:` line and the status
bar `o result`. `o` hands that path to the file manager (a pinned file opens
its folder), using the same `tui.file_manager` opener as the projects list.
It is the one plain letter that works on the thread of a Review detail
instead of starting to type; from a text panel use `Alt+o`. Without a pin,
`o` types as usual.

Unseen review: opening a task drops the yellow card border and `●`.
Reaching the bottom of a completed task's thread does the same — arrows,
PgUp/PgDn, the wheel, or End — so a completion that arrives while the
thread is open stays marked until the end of the thread is in view.
The Diff tab does not count; the thread itself has to be showing that end.

- `↑/↓/←/→`: Move focus between tasks/columns; plain `←` in the To Do column opens the projects list instead — other columns, `BackTab`, and `Alt+←` keep moving column focus
- `Shift+↑/↓`: Move 3 tasks within the focused board column, or scroll 3
  rendered rows while the detail thread is focused
- `Ctrl+↑/↓`: Move 10 tasks within the focused board column, or scroll 10
  rendered rows while the detail thread is focused. Ctrl takes precedence
  over Shift; both stop at the beginning/end, matching the Stats text pager.
  Answer/review text panels keep their editor arrow bindings
- `Alt+↑/↓`: jump to the block above/below from anywhere in the detail —
  thread/answer/editor panels — even out of a text caret or a card
  selection, where the plain arrows keep their local meaning, and between
  the fields of the small flat dialogs (move, add message, answer). The task
  and settings forms use block navigation instead (see *Dialog block
  navigation*)
- Plain `↑/↓` in a flat dialog leave a field from its edge: a text field
  from its top line/end, a selector from its first or last visible option;
  inside, they move the caret or selection
- `Alt+←/→`: where no tabs own the chord (the detail's Thread │ Diff tabs
  and the settings tabs do) it deletes a
  word: in every dialog text field `Alt+←`
  removes the word before the caret and `Alt+→` the one after it (the board
  keeps its columns plain-arrow only, and Yes/No confirmation prompts ignore
  the chord). As with `Alt+letter`, `Ctrl+Alt` is left
  alone — that is AltGr on some layouts
- `Tab` / `Shift+Tab`: Next/previous column (board) · cycle
  thread/answer/editor panels (detail)
- `Enter`: Show task detail. Between the Task and Thread panels an
  Analytics row shows the agent run time, run count, and input/output
  tokens with the cache hit rate, plus a `Limits` row with the
  task's share of each provider window per role (`✎` designer, `▶` executor,
  `⚖` reviewer, in the card role colors) once one exists (`docs/stats.md`).
  With a session on record the time and tokens are that LAST session's own
  (`last of N runs`), so a queue or quota wait between sessions never reads
  as run time and a live session's tokens show before its stats event lands;
  without one the row falls back to the cumulative totals.
  The Task header starts collapsed to two rows — `TASK-N title │ status ·
  phase │ badges` and `▶ time · runs │ tokens · cache · ≈eq │ Δ +a −r · n
  files │ backend/model` (the same last-session numbers) — with the
  Analytics panel folded into the second
  row; alarm lines (blocked, waiting, crash, integration conflict) always
  show. `z` (`Alt+z` while a text panel takes letters) or a click on the
  header expands it to the full Task block plus Analytics; the choice is
  saved per board as `tui.detail_header_expanded`. A detail area under 24
  rows stays collapsed regardless
- `Alt+←/→` (detail, from any panel): switch the lower panel to
  **Thread** / **Diff** (the border title is the tab strip; clicking a tab
  label also switches).
  The Diff tab is split like a review page: the changed files with their
  `+/−` counts on the left (25–55% of the width, sized to the longest
  `path +a −r` row; long paths are cut from the left), the selected file's
  hunks on the right. `←/→` (or `Enter`, or a click) move the keyboard
  between the panes; `↑/↓` select a file on the left and scroll lines on
  the right (Shift x3, Ctrl x10; the wheel follows the pane under it),
  `Ctrl+O` shows the selected file's folder in the file manager (the
  worktree's copy for a worktree diff, else the work folder's; the nearest
  existing folder for a deleted file), and PgUp/PgDn/Home/End page or jump
  in the focused pane. When the executor submits work, the board saves the
  patch under `.kanban/diffs/`. The **review snapshot** stays readable after
  cleanup and later edits. A resubmission replaces the task's saved patch.
  A newer submission from a peer makes the previous local snapshot ineligible.
  Active executors and tasks without a local snapshot use the first available
  source in this order: worktree against base, branch against base, landing
  commit, or backed-up originals against current files. Files and git
  checkouts outside the project recorded with `kanban track` follow under
  their absolute paths (source **tracked outside files** when nothing in the
  project changed). If two entries track the same path, its first recorded
  baseline wins. The tick worker reads
  the diff while the detail is open (at most every 5 s).
  In Review, each file shows its change type (`A` added, `M` modified,
  `D` deleted, `R` renamed, `?` unknown) and its viewed mark (`✓` viewed,
  `○` unviewed, `·` unavailable). The right pane shows both paths for a
  rename. `Viewed N/M` counts the current diff. `Alt+g` toggles the selected
  file's mark from either Diff pane. Truncated patches are labelled in their
  own pane and cannot be marked Viewed. `Alt+i` opens a file comment with an
  optional line number. `Ctrl+S` adds it to the visible review draft with a
  `path[:line]` prefix. Saving or closing the detail stores the draft, and `Ctrl+R` sends
  its contents to the agent as ordinary review edits.
- `r`: **Run (= queue) / Revoke** — put the task into the orchestration queue
  (To Do moves to In Progress with phase `queued`; Review folds its edits and
  joins the queue) and pump the queue once, so on an idle board the task starts
  on the spot while a full board parks it with the `⏸ queued` badge. When the
  queue could never drain (`queue_enabled: false` or auto-launch off) `r`
  falls back to the direct launch and says so in the status line. For an In
  Progress task whose session is still live or crashed, `r` stays Revoke: it
  kills the run and wakes a fresh one (the one human action that still
  bypasses the queue). On a paused card (declared wait) `r` revokes too, but
  the wake re-enters the queue instead of launching past the caps; `F` is the
  unconditional direct override there as well. A cleanly closed session stays
  idle: `r` queues a
  fresh run, not recover (the board is human-managed and agent-executed;
  "delegate" terminology and its confirmation dialog were removed)
- `F`: **Run now** — the direct launch `r` used to do: start the agent
  immediately, bypassing the queue and its caps (debug escape hatch). Also a
  detail action-bar button (`⚡ Now F`)
- `k`: **Stop** — kill a live or waiting agent session on the focused In Progress
  task (or its detail). The task stays In Progress so `r` can run it again.
  Confirm first. Distinct from revoke (`r`), which stops and immediately starts
  a fresh session. Sessions view still uses `x` to kill a selected session.
- `Q`: **Queue / Unqueue** — on an idle card a synonym of `r` without the pump
  (To Do moves to In Progress, an idle In Progress task stays put; phase
  becomes `queued` and nothing launches), or take an already-queued task back
  out. The status bar hint flips between `Q queue` and `Q unqueue`; a task with
  a live session cannot be queued
- `n`: New task — always created in To Do, regardless of the focused column
- `s`: Open Project Settings from Board or Detail. The dialog is split into
  four **tabs** — `Common │ Agents │ Decisions │ Prompt` — rendered as a
  labelled strip with a rule under it. **Left/Right switch tabs** (wrapping at
  the ends) while picking blocks, from any field; inside a block they belong
  to the block (see *Dialog block navigation*). Tab/BackTab keep
  cycling inside the active tab, and a tab label is also clickable with the
  mouse. Each tab shows only its own page, but Save/Cancel sit under every
  tab and persist the **whole** dialog, so switching tabs never loses an
  edit; a validation error flips to the tab owning the offending field.
  Each inheritable group opens with a one-row `☑ Inherit <group> from global`
  checkbox (Space toggles; ticked by default on new boards). While ticked the
  group's fields show the global values dimmed, and Tab, the mouse and Save
  skip them; unticking makes them editable, starting from those global
  values. See `docs/config.md` ("Inheriting settings from the global config").
  - **Common**: project name, theme, task sorting, the thread/restart group (hide kanban messages,
    crash-restart schedule), the limits group (queue switch, the four cap
    groups), and the read-only Worktree isolation row (`available`, or
    `unavailable — <reason>`; probed once when the dialog opens, since the
    probe runs git)
  - **Agents**: default primary agent first, including its execution role
    (Executor, Orchestrator or Auto). Next come the designer's enable-for-all toggle and nested
    agent-settings launcher, then the promptmaxer: its enable-for-all toggle,
    the Mega checkbox (off = expanded brief) and its own launcher, whose model
    list adds `same` (the task's own backend and model).
    Reviewer settings include its toggle, launcher, where `--changes` verdicts
    drop the task, and the review bounce cap. Choose individual backend/model
    overrides for investigation, implementation, fix and review, followed by
    the six ordered pool slots (`Middle 1st–3rd`, `Cheap
    1st–3rd`, filterable `backend/model` selectors annotated with live quota
    numbers from the limits cache and an `(out of quota)` mark), the resolved
    `next:` order line, and the two quota floors (`Week %`, `5h %`). See
    `docs/config.md` (`orchestration.executors`) and `docs/orchestration.md`
    (Executor Pools).
  - **Decisions**: the first row is always `New decision` (one line; Enter
    or a click opens a blank record, including when the tag filter hides
    every rule). Each rule is two lines — the last-change date then the title
    on the first (the date red once it passes the global stale threshold,
    whatever the status), the status then the short description on the
    second. Both lines start fixed, so a long title or description can only
    push its own end off. Select a rule and press Enter to edit it, or `n`
    from the list to create one. In an existing decision editor, `Ctrl+D` or the **Delete**
    button (Tab/Shift+Tab to the buttons, Left/Right between them, or click)
    asks to delete it; `y` confirms, while `n`, Esc or the default No button
    returns to the editor without losing unsaved changes. New decisions have
    no Delete button. A refused save or delete (the record changed elsewhere
    while the editor was open) keeps the editor and its input and says so in
    the footer: Esc closes it, reopening the row loads the current record.
  - **Prompt**: a multi-line `Instructions for every task` box (Enter
    breaks lines, plain-text paste) stored as `instructions:` in
    `.kanban/config.yaml`; when not blank it is injected into every task's
    agent prompt. See `docs/config.md` ("Project Instructions"). Below it,
    `Instructions for subagents only` edits `.kanban/instructions/subagent.md`
    (see `docs/orchestration.md`, "Role-scoped instructions").
  On the Projects screen `s` instead opens Global Settings (see "Global
  Settings"): the same tabs minus Prompt and the inherit checkboxes, project
  name, theme and isolation row — they edit the global values the projects
  inherit. Its Common tab adds the machine-only settings (Updates section,
  Esc-from-board, project sorting, update check on open) and the replicated
  store keys **Archive retention, days (0 = off)** and **Decision stale, days
  (0 = off)** (`decision_stale_days`, default 60; see `docs/decisions.md`). Its **Auto** tab
  edits auto mode (`docs/config.md`, "Auto mode"): the on/off switch,
  **Questions** (ticked: an arbiter agent answers; unticked: the agent
  decides itself), the arbiter's agent settings (same picker as the
  designer/reviewer bots), the arbiter timeout and the resolver-run budget.
  A queued card parked by the merge-conflict hold shows `⏸ conflict hold`.
- `e`: Edit task
- `d` / `Ctrl+d` / `Delete` / `Backspace`: Delete task
- `m`: Move task
- `w`: Open the answer-question dialog
- `L`: Task log from Board/Detail. A foreign runner's bounded tail is fetched
  asynchronously once per second (live from the runner when it is the server,
  otherwise the tail the runner last uploaded to the sync server). The pager header shows the runner and snapshot age; `q`
  returns to the originating screen. Finished runs remain readable.
  Remote stop confirmation and rerun enqueue journal requests; completion
  depends on sync delivery and the runner's daemon, not a local session.
- `Ctrl+W` opens **Продолжить на узле** for the selected task: publishes WIP,
  releases the source runner and creates a new session with thread context on
  the chosen node. The dialog warns that a live session is not transferred.
  An unavailable source requires a second confirmation to use its last
  published WIP; unpublished edits and stopping the old session are not possible.
  Normal TUI exit forces a final WIP publication (see `sync.md` §7.3).
- `y`: Approve — move a Review task to Done
- `c`: Add a context/suggestion message to the task thread
- `u`: Recover crashed task (restore to To Do); on an archived task (Archive
  list or its detail) the same key restores it to To Do after a confirmation
- `Ctrl+r`: Fold saved review edits into the thread, re-queue the run (a free
  slot starts it on the spot; a full board parks it `⏸ queued` — same fallback
  to the direct launch as `r` when the queue is off), and switch board focus to
  the task in In Progress (closes Review detail)
- `Ctrl+s`: Save the review-edits buffer (detail; save only, no re-run)
- `a`: Show archived tasks
- `A`: Confirm archiving all Done tasks
- `R`: Confirm marking all Review tasks Done
- `l`: Show running sessions
- `P`: Open the projects list (from Board, Detail, Archive, Sessions; not while typing). The same physical key works on a Russian layout (`З`).
- `←` on the Board: from the To Do column, opens the projects list (other columns move column focus; `BackTab` and `Alt+←` always stay on the board)
- `→` on the Projects screen: open the selected project's board — the same as `Enter`; it does nothing on the pinned `Create project for <cwd>` row
- `t` on the Projects screen: open the trash — projects removed with their board data (the delete dialog's toggle), newest first with time left. `Enter`/`u` restores, `d` deletes one for good, `D` empties the trash (both confirm), `q`/`Esc` back
- `Esc` on the Board: clears an active search filter; if the global
  `tui.escape_to_projects` setting is on and the filter is empty, opens the
  projects list
- Leaving a board for the projects list (`P`, `←`, `Esc`) puts the list cursor
  on the project just exited, so `Enter` reopens that board; a fresh entry
  without a board behind the list starts on the first row
- `Ctrl+t`: Quick theme toggle (persisted to config)
- `/`: Search
- `?`: Help overlay (scrollable, sized to its content; lists mouse gestures)
- `q`: Back from detail/secondary screens — on the Projects screen `q` quits
  the TUI; quit the TUI with `Ctrl+C` twice (within three seconds)
- `Ctrl+C` in an open task's thread: copy the task and its thread to a fresh
  To Do task, regardless of the original column (including Archive).
  The board selects the copy. Everywhere else, including the board, new/edit
  dialogs and the detail's answer/review-edit inputs, `Ctrl+C` is for exiting,
  not copying.
- `Ctrl+C` while the board has stopped responding (its main loop stuck in
  one step for 2 s or more): restores the terminal and exits with status 130
  immediately, after writing a stall report to `tui.log` (below).

## Diagnostics log

While the TUI runs, stderr is redirected to `<store>/logs/tui.log` (rotated
to `tui.log.1` past 2 MiB on start), so the embedded sync worker, child
processes and background-thread panics can no longer print over the board.
The log records start/exit, panics with their thread name, and every
main-loop step (`input: key`, `tick: queue pump`, `draw`, …) that runs past
5 s, re-reported at 20 s, 80 s, …: each report lists every thread's kernel
wait channel and the `/proc/locks` holders and waiters of the `.lock` files
the process has open, with their command lines. A panic off the TUI thread
is logged and leaves the terminal alone; only a TUI-thread panic tears it
down.

Each main-loop event, tick, board refresh and background tick-worker pass
that takes 50 ms or more logs one `profile <name> total=… <phase>=…` line
with its phase timings; set `KANBAN_TUI_PROFILE=1` before starting the TUI to
log every pass. Board stamps, snapshot reloads and live-session progress run
on that tick worker, so a slow store delays card updates, never key handling.

Board writes that can wait on the board lock, the sync journal or git follow
the same rule (TASK-572). Approve (`y`), the move dialog, archive/restore,
the bulk Archive Done / Review Done confirmations, a card drop, and Run
(`r`/`F`) move the card on screen at once and run the write on a launch
worker. A launch shows the card In Progress as `⏸ queued` until its report
lands. Until the worker reports, every board reload keeps the pending move.
The report then reloads the board from disk, so a failed write puts the card
back and shows the error in the status bar. A board refresh reads remote runs
only if it can take the sync lock without waiting. Otherwise it keeps the runs
it showed before and retries on the next tick.

Clipboard pastes use bracketed paste: the whole block is inserted into the
focused text field in one edit (flattened to a single line for one-line fields
such as Title, search, and the answer box). Without it the terminal replays a
paste as key events, so tabs jump between dialog fields, newlines press the
focused button, and a paste on the board fires one shortcut per character — the
way earlier boards ended up with tasks whose title and description were random
fragments of the pasted text. A paste with no text field focused is dropped
with a status hint instead of being executed.

`Ctrl+V`, `Ctrl+Shift+V`, and `Shift+Insert` reach the board as keys when the
terminal does not turn them into a paste — notably the synthetic `Ctrl+V` that
dictation tools such as Handy send after placing a transcript on the clipboard.
With a text field focused the board reads the clipboard itself (`pbpaste`,
`wl-paste`, `xclip`/`xsel`) on the input thread the instant the key arrives,
because those tools restore the old clipboard moments later, and inserts the
text like a bracketed paste. Description, Review edits, and the answer
surfaces — the detail's answer panel and the answer dialog's custom field —
attach a clipboard image instead when there is no text (or the text is an
image file path). With no text field focused the keys keep their normal
meaning.

The mouse edits text fields (dialog text fields, the Review edits editor, and
the detail's custom-answer row) in place: a click puts the caret on the
clicked character (or the end of a shorter line), a drag selects inside the
field and copies the selection on release, and the wheel scrolls the field
under the pointer. Shift+drag keeps the plain screen-text selection. On the
answer panel the wheel has nothing to scroll — the preview is one row — so it
steps the variant list instead, exactly like the panel's ↑/↓ keys.

Copying (drag across text on the board, then release) puts the selection on the
system clipboard through a native helper first — `pbcopy` on macOS, `wl-copy`
when `WAYLAND_DISPLAY` is set, `xclip`/`xsel` when `DISPLAY` is set, `clip.exe`
under WSL — and only falls back to the OSC 52 escape when no helper exists, as
on a remote session. The helper runs first because OSC 52 is write-only and
fails silently: tmux drops it unless `set-clipboard`/`allow-passthrough` are
enabled and several terminals refuse clipboard writes, which leaves the status
bar reporting a copy that cannot be pasted anywhere. The fallback wraps the
sequence in the tmux DCS passthrough (sending the bare form too, since only one
of the two survives any given tmux configuration) and in chunked DCS
passthroughs under `screen`. Helper output is discarded rather than captured
because helpers that daemonise to own the X11 selection hold the inherited
pipes open; a helper still resident after the handoff counts as success.

Sessions view: each row shows the session state (`▶` live heartbeat, `⏳`
declared wait, `✖` crashed), its task, the token count, the agent's todo
progress and its last activity; waiting rows also show the relaunch deadline.
`Enter` opens the session log (same as `v`), `i`
opens a read-only session-info panel (elapsed time, tokens, cost, todos, last
activity, and the input provenance harvested so far) in the text pager, `v`
opens a scrollable pager over the tail (last 64 KB) of `.kanban/logs/<id>.log`
that follows new output on the refresh tick, `x` kills the session after a
confirmation (`Operations::stop_session`), and `o` opens the session's task
detail — `Esc` returns to the sessions list. Archive view: `Enter` opens the archived task's
detail (its action bar offers only Restore/Delete), `u` restores the selected
task to To Do after a confirmation.

Projects view: a table with a labelled header and two-line rows. The
name is the board's Project Settings `tui.name` when that is set to
something other than the default `Kanban`; otherwise the registry name
(folder basename at add time, or a later `project rename`). The
`~`-shortened work path sits on the second line (struck through when
the folder is missing). Count columns (To Do / Doing / Review / Done)
stay right-aligned under their labels; Agents (`▶N` when live, `⏸N` when
queued, retrying, or waiting) and Last opened drop on a narrow terminal
rather than squeezing the name.
A yellow `?` marks open questions and a `●` marks unseen Review work,
both in a flags column left of the name.
The first frame uses registry names while `Loading project counts…` is shown.
Board-specific names and summaries arrive from a background scan; subsequent
scans reuse unchanged task counts, sessions and names independently. Session
wait expiry still updates counts without a file write. Only one scan runs at
a time, and rename/delete/path changes discard an older in-flight result.
Selection follows the project id when refreshed summaries change row ordering.
The selected row carries a border-coloured background; the row the mouse
rests on is preselected with a fainter `theme.hover` background, so the
pointer target is visible without moving the keyboard selection.
When the current directory is not registered, a pinned
`+ Create project for <cwd>` row is first: `Enter` or `n` on it registers
immediately (name = folder basename; a local `.kanban` is migrated). `n` on a
normal row opens a path+name dialog. `r` renames, `p` changes the work path,
`o` (status-bar `o folder`) opens the selected row's work folder in the
desktop's own file manager — outside the TUI, in a real window, using
`tui.file_manager` or the platform default chain (see "Global Settings"); on
the pinned create row it opens the folder that row offers to register. `o` on
the board itself (status-bar `o folder`) does the same for the open board's
work folder. The
opener is spawned detached with its streams closed so it cannot write over the
frame, and a folder that no longer exists is reported in the status bar instead
of being launched. `s` opens the Global Settings dialog, `S` (`Ы` in a Russian
layout) opens the read-only usage-stats report (tokens and time spent, by backend/model/project,
across every registered project — see `docs/stats.md`) in the text pager
(↑/↓ scroll one row, Shift+↑/↓ three, Ctrl+↑/↓ ten),
`d` opens the remove
dialog (unregister by default; Space toggles
“also delete board data”), `/` filters. `q` quits the TUI outright; `Esc`
returns to the board this list was opened from, or quits when the list is the
entry screen.

### Board synchronization and conflicts

With paired peers, the board and task detail reserve one header row for sync:
`синхронизировано с server 3 с назад`, or
`server: офлайн с 18:02, 14 операций ждут · NODE_UNREACHABLE`.
The timestamp comes from a confirmed exchange; pending counts come from the
peer's acknowledged version vector. Probes run off the UI thread and refresh
at the TUI refresh interval. Without peers, the header takes no space.
An absent mobile peer stays neutral (`был в сети`), without an error code.

Cards with active replicated task or message field conflicts show `⚠ sync`,
separately from worktree integration conflicts. Task detail shows the winning
and losing values and node IDs above the task panel. `Ctrl+←/→` or the `<` / `>`
buttons select a conflict. **Взять другую версию** (`Ctrl+V`, or click) restores
that field's losing value as a new human operation with a fresh HLC, including
while offline. A stale choice is rejected rather than overwriting a newer edit.
Resolved conflicts disappear from cards and the panel; their audit records
and board notes remain available. Long values are truncated to terminal width.

### Global Settings → Sync

From the Projects screen, `s` opens Global Settings. Select **Sync** in the
tab strip (`←/→` while picking blocks, or a click). The page is one block:
Enter steps inside it to walk and press its rows. The page shows this node's name and
role (`laptop`, `server`, `mobile`), the API user-unit switch, Tailscale mode,
the **Sync server** block (addresses, path, outbox = own operations not yet
confirmed by the server, `last_seq` / hub head, last error), the read-only
node list as the server reports it (on the server: clients with their cursor
and lag), field conflicts and project clone statuses.

- `↑/↓` selects a control; `Enter` or Space activates it. Name, role, API,
  pairing and Refresh controls also accept a mouse click.
- Name opens an input; role cycles through the three roles. API enables and
  starts `kanban4ai-serve.service` with `systemctl --user`, or stops and
  disables it. When no unit is installed, the page installs one for the
  current executable and store. A mobile node cannot enable an inbound API.
- **Connect to the sync server** asks for the server's LAN/tailnet `host:port`
  or `https://` URL and its one-time code (or a whole phone invite with an
  empty code). Clients never pair with each other.
- **Show a pairing code / phone QR** (server only) creates a one-time code.
  Leave the address empty for a code only; enter the server's address for a
  phone QR. The QR uses the full terminal area; `Enter` or `Esc` closes it.
- **Refresh status** (`r`) probes the server and fetches its node list without
  blocking the page. Codes have human-readable explanations; an absent phone
  is neutral, not an error.
- `PgUp/PgDn` scrolls the read-only details, conflicts and clones when they
  exceed the dialog height. Arrow navigation returns to the selected control.

Sync changes apply immediately, independently of the dialog's Save/Cancel.

**Сеть / Network** controls machine-local Tailscale networking:

- Mode cycles **Off → System → Managed** and saves immediately. Switching
  away from Managed disconnects its private sidecar without deleting login state.
  System only reads the installed daemon; use the system Tailscale app/CLI to
  connect, disconnect or log out.
- Status refreshes in the background at the configured TUI refresh interval:
  account, tailnet IPs, online peer count and each online peer's direct/DERP route.
  Missing binaries, login requirements and stopped sidecars remain visible.
- **Подключить / Connect** opens the Tailscale login link and full-screen QR.
  The overlay closes automatically after login, or with `Enter`/`Esc`.
  When the QR does not fit, the complete link wraps instead of clipping.
- **Auth key** accepts typing or paste into a masked one-time input. Confirm
  it, then select Connect. It is never stored in config, logs, or argv; its
  private temporary file is removed after either success or failure.
  Cancelling the input discards the key.
- **Отключить / Disconnect** preserves `<store>/net/tailscale/` for the next
  Connect or application start; **Выйти из аккаунта / Logout** revokes login.
  Disconnect suppresses automatic restart until Connect.
- Keyboard navigation and mouse clicks reach every control. At 40–60 columns
  Sync uses the available terminal area; long status details wrap and selected
  controls scroll into view.

Board refresh tracks task, session and thread files separately. A heartbeat
refreshes session-derived card state without parsing every task again; a
thread post refreshes thread-derived flags and counts. Changed task files are
parsed through a per-file cache, and the Archive view uses the same snapshot.
An open detail reloads for its task/thread/session changes, not every unrelated
heartbeat; polling remains the fallback to filesystem notifications.

The open project is named in two places, both free of screen space. On screen,
a ` ▸ <name> ` badge is right-aligned into the top border row of the rightmost
block — the row that already carries that block's own title — on Board, Detail,
Sessions and Archive, so a board opened in one of several terminals identifies
itself without leaving the screen. It degrades on its own ladder (full name →
truncated → dropped once fewer than four columns of name would survive) so it
never collides with the title it shares the row with, it is hit-tested ahead of
the column underneath it and clicking it opens the Projects list, and it is
suppressed on the Projects screen, which has no open project to name. Off
screen, the terminal window title is set to `<name> — kanban4ai` (project first,
because tab bars truncate from the right) whenever the open project changes,
including after a child process that renamed the terminal hands it back; the
name is collapsed to one line of printable text and clipped to 64 columns
before it goes into the escape. The title found on entry is saved and restored
with the XTWINOPS title stack (`ESC[22;2t` / `ESC[23;2t`) alongside the
alternate-screen teardown, on the panic path too.

The status bar is contextual per screen (Board, Detail, Sessions, Archive,
Projects, log view); it is an informational hotkey panel and not clickable —
nothing in it reads as a button, so it registers no hitboxes. When the
terminal is narrow the least important segments are dropped instead of
clipping. Column headers show
only the column name and visible task count. Drag a card to a different
column to move it in human mode. A single click on a card opens its detail;
a drag still moves it between columns without opening the detail view. The drag
is visible: the card in flight hangs off the cursor at the offset it was
grabbed with, the slot it came from keeps its size as an empty dash-dot
rectangle (nothing else on the board shifts until the drop), every column the
pointer crosses — the source column included — gets a bold green border, and
the status bar shows `Moving <task> → <column>` with the action a release
would perform.

A drop carries the run semantics of the column it lands on, so the mouse
drives a run and not just a status change:

| Drop target | What happens |
|---|---|
| empty space in In Progress | move, then queue the task for the dispatcher (run phase `Queued`) |
| empty space in Review | stop the task's agent, move, then start every task chained to it |
| empty space in To Do / Done | stop the task's agent and move it |
| another card | chain the dragged task: it gets `chained_to = <card under the pointer>`, so it auto-starts when the drop target reaches Review. Neither card moves. |

Stopping is best effort — a task with no live agent is simply moved. The
chain start ignores the `auto_launch_chained` rule (the drop is an explicit
human request) and skips chained tasks that already left To Do.

Cards have exactly one selection, driven by whichever input moved last.
Hovering a card *is* selecting it — `Enter` and every card hotkey act on the
card under the pointer — and the next keyboard navigation moves that selection
away for good: the card a stationary pointer rests on stops being painted as
selected until the pointer moves onto a card again. Hover-steering is
suspended mid-drag (a lifted card keeps the selection) and while a modal is
open.

Note: the opencode subscription/usage overlay (`u` in the Python version) was
dropped in the rewrite — it never worked reliably; `u` now means recover.

The detail view renders the thread (open questions, variants, suggestions,
resolved entries) plus the task's `chained_to` target, and a bottom action bar
with clickable, context-sensitive buttons (Run/Stop/Answer/Approve/Re-run/
Edit/Move/+Ctx/Revert/Del). An isolated task gets a meta line with the worktree
path (home-shortened), the branch, the `base_commit` short sha, and
`Integration: <state>` when set; a Conflict task also shows a bold
`⚠ Integration conflict — resolve in the worktree, then Re-run (Ctrl+R)` line,
its Re-run button is painted in the alarm color (the report sits in
review_edits, and re-dispatch after resolving is how a conflict gets acted on),
and the edits panel is retitled `conflict report`. When the task has open questions an inline
**answer panel** appears between the thread and the review-edits editor:
`←/→` switch between questions, `↑/↓` pick one of the agent's variants or the
custom-input row, typing fills the custom answer, `Enter` submits. Closing the
detail (or switching questions) saves the typed answer as a draft on the
question message, so reopening the task restores the text as it was left;
submitting the answer (or clearing the text and closing) drops the draft.
Cards with
open questions show the question text as a preview line; clicking it jumps
straight to the answer panel. Interactive tasks whose agent is blocked on
`kanban ask --wait` show a `⏳ waiting` badge; tasks in declared wait mode show
`⏳ until HH:MM`. A session that is actually crashed (status crashed, stale
heartbeat, or missing session file) shows `✖ crashed · u recover`. A cleanly
closed session on In Progress is idle — `r` runs a fresh agent; it is not
painted crashed.
A live design or review session also earns its own bold `▶ running` row under
the card's badges — blue for the designer, purple for the reviewer — and the
live token/cost stats line is tinted in the same role color (executor runs
keep the green badge-only card).
The review-edits editor is
editable only while the task is in Review (read-only or hidden otherwise), and
saving (`Ctrl+S`) no longer re-runs the agent — re-running is the separate
`Ctrl+R` / action-bar button. Unsaved editor text is written to the task's
`review_edits` buffer automatically when the detail closes, so reopening the
task restores it without an explicit save. Create/edit dialogs group the form
as: Title, Description, an `Agent settings` row that opens a nested popup for
backend, model, and effort, a Permission selector (project default, readonly,
edits, full, or a custom preset), a "Chain to task" selector,
and an `Options` row that opens a second nested popup holding the
Silence, Orchestrator, Promptmax, Designer, and Reviewer checkboxes plus the "Planned
launch" checkbox with an HH:MM time field. Silence forbids questions on this
task: the agent decides ambiguous points itself and records each dispute as a
suggestion. Orchestrator, Promptmax, Designer, and Reviewer are per-task opt-ins; models
and agents come from project settings. The Options summary names the toggles
that are on (`silence`, `orchestrator`, `promptmax`, `designer`, `reviewer`, `launch at
HH:MM`), and a silence task shows a `🔇 silence` badge. Below Runner, a
read-only `Runs after` row lists the nearest tasks this one starts after: the
chain target (`chain: TASK-…`, live with the selector) and the orchestrator's
`depends_on` edges (`plan: TASK-…`, `✓` once finished, `(gone)` when deleted),
or `none`. Enter, Space or a click on it clears the chain and every dependency
at once; nothing is written until Save. The Description box sizes itself from its own text the way
the option selectors size from their option count: at least 5 visible text rows,
growing one row at a time with the soft-wrapped text up to 15 visible rows and
shrinking again on delete. The borders add two rows outside these limits.
Content beyond 15 rows scrolls within the field; a short terminal still clips
the field to the available space. Window size no longer stretches it — spare
rows go to the selectors below instead. The popup has no persona row. Opencode
launches use `sisyphus` when `agents.opencode.agent` and the task's `agent_name`
are both empty; a hand-written value still overrides that, and other backends
ignore a persona. Both popups stage
values on Save and restore the exact
opening state on Cancel. When planned launch is on the time is required (an
empty or invalid value keeps the dialog open with an error and reopens the
Options popup on the time field), and saving stores the next local occurrence
of that time as `launch_at`, which the queue dispatcher enqueues when it comes
due (see `docs/orchestration.md`). The card shows a `🕐 HH:MM` badge while the
schedule is pending, and the detail view lists the full timestamp. The TUI no longer exposes the legacy `interactive` switch:
TUI-created tasks use `interactive: false`, and TUI edits leave an existing
value untouched; CLI/YAML compatibility remains. The backend selector leads with
"Default backend" (model and effort have matching Default entries). Saving
with those selected snapshots the board's current defaults onto the task —
`auto_launch.default_agent` and that backend's configured model and effort,
plus `sisyphus` (or the configured persona) when the backend is opencode —
so the detail view and usage stats show the concrete values instead of
`-`/`default`/`unknown`. The selector labels still show what Default would
resolve to.

The task form's **Runner** row cycles with Space (or, inside the block, Enter
and Left/Right) through
**Inherit from project / Auto / Сервер / Это устройство / Laptop / Mobile**.
Create and Edit use the same control; inherit leaves no task-level override.
Global Settings has **Default runner**; Project Settings has **Runner** and
**Inherit runner from global** on Common. Inherited placement is read-only
until the checkbox is unticked. These controls save placement preferences;
remote execution/availability selection belongs to Runner 02.

#### Dialog block navigation

The New task / Edit task forms, Project Settings and Global Settings (and
their nested Agent settings / Options popups) split the keys into two levels:

- **Picking a block** (the dialog opens here): `↑/↓` walk the blocks without
  wrapping (Confirm/Cancel count as one row) and ignore what is inside them;
  `←/→` switch settings tabs (in the task form they flip Save/Cancel on the
  button row); `Tab`/`Shift+Tab` move to the next/previous block, wrapping.
  `Space` flips a flag (checkboxes, inherit boxes) or cycles the Runner
  straight away. `Enter` steps inside the picked block — or opens a popup
  launcher, or presses Save/Cancel. `Esc` closes the popup or the dialog.
  Typing into a text field or a filterable selector steps inside it with that
  first keystroke, and so does a paste or a mouse click on a field.
- **Inside a block** (thick border; only here do text carets and the coloured
  selection highlight show): every key belongs to the block — arrows move the
  caret or selection and stop at the edges, `Enter` inserts a newline in
  multi-line text, commits a filter match in a selector, flips a flag, cycles
  the Runner, ticks the focused checklist row or presses the Sync page's
  focused control. Only `Tab`/`Shift+Tab` (straight into the next/previous
  block's inside) and `Esc` (back to picking; the Sync page closes its open
  form first) leave. `Ctrl+S` saves from either level.

The small flat dialogs (move, add message, answer, project dialogs) keep one
level: Enter advances like Tab except in multi-line text, and Up/Down leave a
field from its edge. Multi-line text inserts a newline on Enter, Shift+Enter,
and Alt+Enter — many terminals, and tmux without `extended-keys`, deliver
Shift+Enter as a bare Enter. In the task detail, Up from the top of the review editor
climbs to the answer panel (or thread), and the answer panel's variant list
hands off to the thread above and the review editor below. The TUI requests
`DISAMBIGUATE_ESCAPE_CODES` at startup where the terminal supports it
and pops the flag again for foreground children and on every teardown path.

The Backend, Model and "Chain to" selectors carry a filter row as their first
line (shown as `/ …`). Typing narrows the list case-insensitively on the option
label, including the leading "Default …" / "No chain" entry; Backspace edits
the filter and Delete clears it. Arrow keys step only through visible matches,
and the selection follows the filter, so narrowing to a single match leaves it
selected and Enter picks it. Enter on a filter that
matches nothing is an error: the section border and filter row turn the theme's
error colour and focus stays put, cleared again by any edit to the filter or
any selection. A selector that has no options at all is not an error. The remaining selectors (effort, agent, status, theme, sorting)
have no filter row: their lists are short and fixed, so the row would cost a
line of the dialog without saving a keystroke.

A filter lasts only as long as the visit that typed it. Every focus change —
Tab, Shift+Tab, Esc out of the block, or a click on another field — clears the filter of the
field being left along with any error it was showing, so returning to a
selector always starts from the full list rather than a stale narrowing. The
option that was picked while filtered stays selected.

The task form's **Permission** selector replaces the Readonly checkbox. Space
cycles Project default → readonly → edits → full → configured custom presets;
Left/Right cycle while inside the field. A task's removed custom preset remains
visible when editing. Project default follows `default_permission`. Cards and
detail show `🔒 <preset>` for explicit restrictions; full and project default
have no badge. Backend enforcement and unsupported-preset errors are described
in [configuration](config.md#named-permission-presets).

### Agent role and subagent model

The primary **Agent settings** popup in Project Settings and Global Settings
also contains **Role** (`executor`, `auto` or `orchestrator`) and **Subagent model**
(`same`, `executor_middle`, or `executor_cheap`). Project values inherit from
Global Settings with the other agent settings; changing the inheritance toggle,
saving, and reopening preserves the effective values. These settings are stored
under `auto_launch.role` and `auto_launch.subagent_model`.

The task form's **Agent settings** popup (new and edit task) shows the same
two rows right after Backend/Model/Effort/Agent. A new task starts from the
board values; saving stores them on the task (`agent_role`,
`subagent_model`), and the launcher row names `orchestrator` when selected.
In task **Options** the DAG planning switch is labeled **Planner**.

Task Options no longer contains the old Spawn Policy or Helper Model controls;
subagent limits remain on the Executor settings page.
