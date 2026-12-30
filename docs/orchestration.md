# Run phases, scheduling and the daemon

Reference detail split out of [AGENTS.md](../AGENTS.md) so it is not
auto-loaded into every agent session. Read it when you are touching run phases, the queue dispatcher, the headless daemon, crash restart or chaining.

## Run Phases (In Progress sub-states)

The board columns are unchanged. What is new is a sub-state on In Progress:
`Task.run_phase`, one of `queued`, `orchestrate`, `design`, `execute`,
`review`. `None` means
"In Progress the old way" and reads as `execute` everywhere a phase is needed,
so legacy boards keep working untouched.

```
To Do            manual start only, or a graph node whose dependencies are all done
In Progress      queued → [orchestrate] → [design] → execute → [bot review]
Review           human review
Done             human only (unchanged)
```

| phase | badge | meaning |
|---|---|---|
| `queued` | `⏸ queued` | waiting for a free agent slot; the dispatcher starts it. No session runs, so a queued task occupies no slot. A paused task whose wait deadline passed or that was revoked while paused is parked here too |
| `orchestrate` | `◧ plan` | the orchestrator bot is decomposing the task into a subtask graph (only when the task has `use_orchestrator`) |
| `promptmax` | `✍ brief` | the promptmaxer is writing the executor's brief (only when `orchestration.designer.promptmax.enabled` or the task's `use_promptmax`) |
| `design` | `✎ design` | the designer bot is planning (only when `orchestration.designer.enabled`) |
| `execute` | `▶ running` | the task's own assigned bot is doing the work |
| `review` | `⚖ review` | the reviewer bot is checking the result; the task is still In Progress |

The badge still derives live/waiting/crashed from the session record; the phase
only overrides the *label*, and a pending crash-restart shows `↻ retry HH:MM`
from `restart_at` instead. Worktree isolation adds two badges of its own:
`⑂ worktree` while the task holds an isolated checkout, and `⚠ conflict`
(error color) when `integration: conflict` — the one blocking state, so it
leads the card and displaces the plain worktree badge it implies.

**To Do stays manual-start-only.** The dispatcher never pulls from To Do. A
task reaches In Progress only through an explicit start (`r` Run, `Q` queue, a
move, `take --agent`) or one of the two declared automatic edges: the chaining
rule, and a `depends_on` set whose tasks have all finished (see **Task
Dependencies**). Both are edges a human or an orchestrator wrote on the task on
purpose; a task with neither is never started for you. **Done stays human-only** — rule 2
is unchanged and every role prompt repeats it.

How a task enters each phase:

- **`r` Run** (`queue_run` + one immediate `dispatch_queue` pump) — the normal
  human entry into the queue: the task lands In Progress with phase `queued`
  and the pump starts it on the spot when a slot is free; a full board parks it
  with the `⏸ queued` badge. When the queue could never drain
  (`queue_enabled: false` or auto-launch off) `r` falls back to the old direct
  `start_task` (`take_task_inner(immediate: true)`), which always launches,
  bypassing the queue and clearing any queued marker — the same path the `F`
  run-now hotkey uses. The one thing neither bypasses is an enabled designer:
  the planning pass still runs first (phase `design`). `kanban rerun` (no
  `--now`) and the TUI `Ctrl+R` re-run go through the same queue entry, folding
  the review edits first; `--now` / a disabled queue launch directly.
- **`take --agent`** — queue-aware. When `auto_launch_on_delegate` would launch
  but every applicable cap is full (`queue_is_full`), the task lands In Progress
  with phase `queued` instead of launching, and the dispatcher starts it later.
- **`Q`** — explicit enqueue. A To Do task moves to In Progress, an idle In
  Progress task stays put; either way the phase becomes `queued`, the
  human-restart counters reset, and nothing launches. `Q` on an already-queued
  task unqueues it (phase back to `None`, run it manually). A task with a live
  session cannot be queued.
- **`orchestrate` → the graph** — the orchestrator's `kanban done` closes the
  planning session, and the task leaves In Progress: it goes back to **To Do**
  as the join node of the graph it planned, carrying `depends_on` for every
  subtask. The graph's root nodes are queued immediately; the join node is
  re-queued by the readiness sweep once every subtask has reached Review or
  Done, and runs then as an ordinary executor (the integration pass). Finishing
  without an accepted plan is refused. See **Orchestrator mode**.
- **`promptmax` → `design` | `execute`** — the promptmaxer's `kanban done`
  (refused while `.kanban/prompts/<id>.md` is empty) closes its session, sets
  `promptmaxed: true`, and launches the designer (when it still owes a pass)
  or the task's own bot on the same slot. See **Promptmaxer**.
- **`design` → `execute`** — the designer's `kanban done` closes the design
  session, sets `designed: true`, flips the phase to `execute`, and launches the task's own bot
  directly on the same slot (re-queueing would stall a task whose slot is
  already paid for). The plan reaches the executor through the thread.
- **`execute` → `review`** — when `orchestration.reviewer.enabled` or this task has `use_reviewer`, the point
  where `auto_move_on_complete` would move the task to Review instead keeps it
  In Progress, sets phase `review`, increments `review_rounds`, and launches the
  reviewer bot with the reviewer's own backend/model.
- **`review` → out** — only `kanban verdict`. `--approve` clears the phase and
  moves to human Review. `--changes` folds the text into the thread and then
  routes on `reviewer.on_changes_requested`: `todo` returns the task to To Do
  with a cleared phase (manual restart), `in_progress` sets phase `queued` so
  the dispatcher restarts **the task's own bot**, never the reviewer, with the
  edits already in the thread. Once `review_rounds` reaches
  `reviewer.max_rounds` the bounce falls through to human Review and notifies.

Every phase change posts a one-line audit note on the task thread
(`▶ dispatcher started session …`, `↻ crash restart scheduled at …`,
`⚖ reviewer approved — handing to human Review`, …).

Whether a run starts at `design` or `execute` is decided by the task's
`designed` flag, never by a counter. A crash restart, a `Q` re-queue or a
review bounce of a task that already has its plan resumes the **executor**;
only a task with no plan yet goes to the designer, and only when the designer is on for the project or this task (`use_designer`). `designed` is cleared when a
human sends the task back to To Do (`recover`, or a human move whose target is
To Do) — that is a fresh attempt, so the next run plans again. A reviewer
bounce routed by `on_changes_requested: todo` does **not** clear it: the plan
is still the plan, and the requested edits are already on the thread.

## Integration Model
Agents call kanban via shell commands. NOT a plugin. An agent must:
1. Use the session the launcher exported (`KANBAN_SESSION`, `KANBAN_TASK_ID`,
   and when registered `KANBAN_PROJECT` / `KANBAN_DATA_DIR`)
2. Use `--agent` flag for all commands
3. Call `kanban heartbeat` periodically while working
4. Add context via `kanban context`
5. Ask questions via `kanban ask`, or `kanban ask --wait --session <id>` when the task is interactive and the question is blocking. A task in silence mode (`silence: true`, the Options checkbox, or `kanban create --silence`) refuses both `ask` and `ask-form`; the agent decides and records each dispute with `kanban suggest`. Silence wins over `interactive`
6. On an error the agent must not work around (missing access, broken git, an unreachable service, a missing store or binary), an interactive agent asks. A silent agent runs `kanban fail <id> <reason> [--session <id>]`, which records `run_failure: AGENT_FAILED` and the reason on the thread. When that session exits, the task is crashed (stranded alert, subagent → failed) and is not auto-resumed. The next launch clears the code.
7. For long detached external work, prefer `kanban detach <id> --session <id> --eta SECONDS --note TEXT -- <command>` (starts the command so it survives the session and declares the wait in one step). A plain shell background job dies with the session's process group; when detaching manually (`setsid` + `nohup`, output to a file), declare the wait with `kanban waiting <id> --session <id> --eta SECONDS --note TEXT`. Either way the pause releases the agent slot and at the deadline the task re-enters the queue (or, with the queue off, the agent is relaunched directly) to check the result
8. Finish according to role — never `kanban move` a task to Done:
   - executor: `kanban done` (Review, or bot review when the reviewer is on)
   - designer: do not implement and do not move the task; record the plan with `kanban context` and finish the design phase with `kanban done`
   - reviewer: do not implement fixes and do not move the task; the only exit is `kanban verdict`

Closure invariant for non-interactive **executor** jobs: after implementation and verification are complete, do not stop at a progress update, green test report, or pending specialist review. Record final context and run `kanban done <id> --session <id> --agent` in the same execution unless a blocking ambiguity requires `kanban ask --agent` (not available in silence mode — decide and `kanban suggest` instead), or a long-running detached result requires `kanban waiting --session <id>` or `kanban detach --session <id>`, and an immediate stop. A designer finishes its phase with the same `done` command after recording the plan (no implementation). A reviewer finishes only with `kanban verdict`.

## Agent Auto-Launch
When a task is handed to an agent (`take --agent`, or the TUI `r` Run action) and auto-launch is enabled, the CLI spawns the agent itself:
- Builds a non-interactive command per backend (see "Agent Backends"). Model resolves from `task.ai_model`, else the backend default; reasoning effort from `task.ai_effort`, else the backend `effort` default. Automatic Codex/pi/omp/omo relaunches reopen the most recent native conversation (`codex exec resume <id>`, `pi --session <id>`, `omo --session <id>`, `omp --resume <id>`) when the completed run's provenance manifest captured one. A `sub wait` wake names that closed session on the new session's `resume_of` and reopens it the same way, without incrementing `auto_resumes`. The follow-up contains the new board session identity, current non-blank Project Settings instructions, and thread messages added after that run. First launches, human restarts, missing native conversations for the selected backend, and revert jobs keep the full fresh prompt; switching back to a backend with an eligible earlier conversation can resume it.
- The assembled prompt is written to `.kanban/logs/<session>.prompt.txt`. The wrapper feeds it as the last argument with `"$(cat -- <file>)"` so the body is never placed on the tmux/`bash -c` argv (ARG_MAX / `ps`).
- The prompt is role-scoped (`Role` from the task's run phase): an executor backs up touched files, records progress via `kanban context`, and finishes with `kanban done --agent` (never a move to Done); a designer records a plan and finishes the design phase with `done` without implementing or moving the task; a reviewer checks the result and exits only via `kanban verdict`. When `interactive: true`, blocking questions go through `kanban ask --wait --session <id>`. Silence mode replaces that instruction: questions are refused and disputes go to `kanban suggest`. Long detached waits go through `kanban detach --session <id> -- <command>` (preferred; survives the session and records output/exit code under `.kanban/detached/`) or a manual `setsid`/`nohup` launch plus `kanban waiting --session <id>` — the prompt warns that plain background jobs die with the session's process group. Clean exits that leave a task In Progress without `done`, `ask`, `verdict`, or `waiting` are automatically resumed up to `max_auto_resumes`. The prompt stays backend-neutral. An isolated task's prompt additionally opens with an Isolation paragraph: the checkout at `<data_root>/.kanban/worktrees/<TASK-ID>` was cut from a live snapshot of the project folder, so it already contains the human's uncommitted work; commit freely on the branch (it merges back when the task is done); never create, switch, or delete branches, and never touch the project folder's own checkout (see "Worktree Isolation").
- If `use_tmux` and tmux is available → `tmux new-session -d` with stdin/stdout/stderr detached from the TUI TTY (`-x`/`-y` size, `-c` work path; tmux stderr goes to `.kanban/logs/<session>.tmux.err`). A non-zero tmux exit takes the same background fallback as a missing tmux binary; the exact error is posted on the thread and returned to the TUI status bar instead of `eprintln`. Either way agent stdout/stderr is teed to `.kanban/logs/<session>.log`. Session ids are prefixed by backend (`ses-<backend>-...`).
- While the TUI owns the terminal, `operations` never writes to stderr (`eprintln`). After a TUI-initiated launch (run / revoke / re-run / revert, or an expired-wait relaunch) the event loop `terminal.clear()`s and fully redraws, so a leaked glyph cannot desync ratatui's buffer from the alternate screen.
- Agent exit is watched to reconcile task/session state. Transcript provenance and the agent reply are harvested before a possible automatic successor is spawned, so native resume can use the conversation id from the run that just ended.

## Queue Dispatcher (`core/scheduler.rs`)

`Operations::dispatch_queue()` starts queued tasks while the concurrency caps
have room. It is a plain library call with no TUI or terminal assumptions.

**Planned launches.** A To Do task may carry an optional `launch_at`
(`Task.launch_at`, a local timestamp; set from the TUI task form's "Planned
launch" checkbox + HH:MM field, or `kanban create --launch-at HH:MM`). Every
pump, before the queue walk, `due_launches()` scans To Do for schedules that
have come due and enqueues each one through the normal `queue_run` path —
so the same caps, claiming and crash-restart rules apply — and posts a
"planned launch" note on the thread. The schedule is consumed by the enqueue
(`queue_run` clears `launch_at`), so a task launches at most once per schedule.
When the queue can never dispatch (`queue_enabled: false` / auto-launch off)
the scan is a no-op and the schedule stays pending until the queue is on again.

**Occupied slots.** The census (`Slots::measure`) counts every **In Progress**
task whose session state is `Live`. A declared wait is a pause: the agent
process is normally already gone, so the pause releases its slot, and the task
re-enters the queue when the wait ends. Tasks in phase
`queued` own no session and count for nothing. Each counted task is bucketed by
its **resolved** launch settings (task override, else the backend default), so
a task that inherits the backend model is counted under the same
`<backend>/<model>` key as one that names it explicitly, and by its role
(`Role::from_phase`). Before counting, dispatch reaps dead sessions exactly as
`check-sessions` does — otherwise a session whose process died silently would
hold its slot until the `session_heartbeat_timeout` (30 min) — and runs
`due_restarts()`.

**Candidate order is the board's own sort.** `tui.task_sort` is mapped onto the
same `sort_tasks(by, order)` call the board screen uses (`task_number` →
id/asc, `task_number_desc` → id/desc, `updated_at_asc`/`updated_at_desc` →
updated/asc|desc, `updated_at_desc_chains` → updated/desc for the In Progress
queue, legacy `completion_date` → updated/desc, anything unknown → id/asc).
The new chain mode groups only To Do cards; it does not change the dispatcher’s
In Progress newest-first order. Changing the board sort therefore changes the queue priority. Only
queued tasks with no pending `restart_at` in the future are candidates.

**Merge-conflict queue hold** (every board, auto mode or not). While any
In Progress or Review task has `integration: conflict`, new work does not
start: parallel runs would only multiply conflicts and resolver runs. New
work is a queue entry stamped `queued_at` — `r` Run, `Q`, a review re-run, a
chain or dependency hand-off, a planned launch, or `take --agent` (which
queues instead of launching while the hold is on). Resumes of runs that
already started (expired waits, crash restarts, answered questions, reviewer
bounces) and the conflicted tasks themselves are never held, and running
agents are never stopped. A held task gets `conflict_held: true`, the card
badge `⏸ conflict hold`, and one thread note naming the conflicts. The
first conflict latches the board into conflict mode (`.kanban/conflict_mode`,
written by the conflicted landing or the dispatcher), which lasts until there
are no conflicts **and** no live agent (each running task could still land
into a new conflict) — even if the conflict was resolved before anything was
queued; then
the held tasks start first, in the order they entered the queue
(`queued_at`, FIFO), ahead of the board order.

**Caps.** For each candidate the dispatcher resolves the launch settings and
the phase it would enter (`upcoming_run_plan`: `design` when the designer is
enabled and no review bounce has happened yet, else `execute`), then asks
`Slots::blocking_cap` for the first cap that refuses one more agent. Caps are
checked total → backend → backend/model → role, and a cap of `0` or an absent
entry is unlimited.

- The **global total** is the only head-of-line-blocking cap: hitting it stops
  the walk (`DispatchDecision::Stop`).
- Every other cap only **skips** its own candidate and the walk continues, so a
  full claude quota never holds back an opencode task.

**Placement.** On a paired store, an unpinned queued task whose effective
runner is `here` (or this node’s name/role) uses the local dispatcher and its
normal caps. Remote and `auto` placement still goes through runner selection.
An existing non-Git work folder does not wait for clone preparation or the
store lock held by code publication.

**Claiming.** Because several pumps can run at once, a start is claimed under
the board lock: re-read the task, verify it is still In Progress with phase
`queued`, no live session and no future `restart_at`, re-measure the caps, mint
the session id, flip the phase and persist — all in one locked
read-modify-write. The launch itself happens outside the lock. A launch failure
hands the task to the crash-restart backoff instead of hot-looping.

**Pump points** — `dispatch_queue()` is a library call, not a process of its
own; something has to call it. Most callers need a human or agent process to
be present; the daemon is the headless clock:

1. `App::tick` → the daemon's store-wide tick, at most once every 5 s, from
   every TUI screen. It advances every registered project, not only the board
   currently on screen. An unregistered in-place board keeps the local
   `dispatch_queue_throttled` fallback. Errors land in the status line.
2. `kanban check-sessions` — the manual headless one-shot.
3. `reconcile_agent_exit` — an exit frees a slot, so the launch wrapper pumps
   the queue even with no TUI open.
4. `kanban verdict --changes` with `on_changes_requested: in_progress`, which
   re-queues the task and pumps immediately.
4b. `r` Run and the `Ctrl+R` re-run pump the queue once on the spot, so an
   idle board starts the pressed task immediately while a full board parks it
   `⏸ queued` (both fall back to the direct launch when the queue could never
   drain — see "Run Phases").
5. `kanban daemon` — the scheduled headless pump. `--once` is one tick; the
   looping form is what the systemd user unit runs. Without it and with no TUI
   open, a queued task or due crash-restart sits until something calls (2)–(4).

## Headless Dispatcher Daemon (`core/daemon.rs`, `cli/daemon.rs`)

This is the answer to "nothing starts while the TUI is closed". The TUI now
pumps every registered board while it is open, whether it shows a board or the
projects screen. The other interactive pump points still need a human or agent
to be present. When no TUI is running, `kanban daemon` is the one pump that
runs on a clock; without it, a queued task or due crash-restart can sit until
something calls another pump point.

```
kanban daemon [--interval SECONDS] [--once] [--project <id|name|path>]
```

It is a **foreground loop and never forks** — daemonizing is the supervisor's
job (systemd, or `&` in a shell). `core/daemon.rs` holds the store-wide tick
and the lock and has no terminal assumptions; `cli/daemon.rs` is the loop,
the sleep and the log append.

**Per-tick order.** For every project in the store registry
(`ProjectStore::list()`, or only the one named by the global `--project` flag),
`pump_project` runs four steps in a fixed order:

1. `wake_expired_waits()` — a declared wait whose `wait_until`
   (`eta × waiting_eta_multiplier`) has passed **and** whose process is gone
   (`wait_exited`, or silent longer than `session_heartbeat_timeout`) is ended:
   the task parks back into the queue (`run_phase = queued`, old session
   closed) and the same tick's `dispatch_queue` starts it when a slot is free;
   a still-heartbeating agent past its own ETA is left alone, and a task out
   of `max_auto_resumes` is crashed instead. With the queue or auto-launch off
   the agent is relaunched directly, as before.
2. **Reap** — `SessionManager::check_sessions(session_heartbeat_timeout)` marks
   dead sessions crashed, and each one is offered to `schedule_crash_restart`
   (which is itself a no-op when `auto_restart` is off or the backoff schedule
   is spent — see **Crash Auto-Restart**).
   Reaping comes **before** scheduling for the same reason it does inside
   `dispatch_queue`: `check_sessions` only returns sessions it *just* marked
   crashed, so a later tick would never see them again.
3. `due_restarts()` — crash-restarts whose `restart_at` has passed go back to
   phase `queued`.
4. `dispatch_ready_dependents()` — the graph's pull step: every To Do task
   whose `depends_on` are all satisfied is handed to the queue, so a node that
   became ready is started by the same tick.
5. `dispatch_queue()` — the normal cap-checked dispatch described above.

(The TUI's throttled pump and `kanban check-sessions` run steps 4 and 5 in the
same order.)

So a crash detected in tick *N* is scheduled in the same tick, and started in
whichever later tick its backoff comes due.

**Quiet skip.** After a full pump each process remembers the project's file
stamp (task, session and config `stat`s, taken after the pump's own writes)
and its next clock deadline: a session's heartbeat timeout or wait end, a
`restart_at`, a `launch_at`. While the stamp is unchanged and no deadline has
come, the next tick skips the project — pumping it could not act. A queued
task waiting for a slot keeps its board pumped every tick, and every board is
pumped at least once a minute (`QUIET_BACKSTOP`) for what no stamp shows, such
as a deferred cleanup waiting for a process to leave its worktree.

**Shared pump.** Every open TUI (every 5 s) and the daemon loop (every
`interval`) go through `shared_tick`, which `flock`s `<store>/pump.lock` for
the tick and uses its mtime as the last-tick stamp. A pump skips while another
process holds the lock or the last tick by anyone is younger than its own
gap, so N TUIs plus a daemon pump the store once, not N + 1 times. A daemon
with `--project` always pumps that project. The daemon adds no new rules: it
calls the same `Operations` methods the TUI does, and starts land under the
same locked claim, so a daemon and an open TUI pumping the same board at the
same time is safe.

**`--once` vs. the loop.** `--once` runs a single tick and exits — the cron /
systemd-*timer* entry point. Without it the process ticks, sleeps
`interval`, and repeats forever; that is what the systemd *service* runs.

**Interval.** Seconds between ticks, resolved as `--interval`, else the store
`daemon.interval`, else 60. `--interval 0` is rejected outright; a `0` or
unparseable `daemon.interval` in the config silently falls back to 60. This is
the only orchestration cadence that lives in **Global Settings**
(`<store>/config.yaml`) rather than a board's `.kanban/config.yaml`, because
the daemon spans projects — see **Global Settings**.

**Single instance.** Startup `flock`s `<store>/daemon.lock` (exclusive,
non-blocking). A second daemon exits with
`kanban daemon is already running (holds …)` rather than blocking or racing.
The lock is held for the process lifetime and released on exit. It does *not*
exclude a TUI or a `check-sessions` run — two daemons are merely pointless,
concurrent pumps are not unsafe.

**One bad project cannot kill the loop.** A project with
`orchestration.queue_enabled: false` is skipped silently. A project whose work
folder has disappeared is skipped with **one** warning (remembered in a
`warned_missing` set, so it is not repeated every tick). Any other per-project
error is printed as a `warning:` line and the loop continues to the next
project.

**Logging.** One timestamped line per `resume` / `reap` / `restart` /
`dispatch` (plus warnings), written to stdout *and* appended to
`<store>/logs/daemon.log`. Quiet otherwise, so `journalctl --user -u kanban4ai`
stays readable.

**systemd user unit.** `packaging/systemd/kanban4ai.service` — `Type=simple`,
`ExecStart=… daemon`, `Restart=on-failure`, `RestartSec=30`, `WantedBy=default.target`.
It is **never enabled automatically** by any install path:

- `scripts/install.sh --with-daemon` copies it to
  `${XDG_CONFIG_HOME:-~/.config}/systemd/user/kanban4ai.service`, rewriting
  `ExecStart` to the prefix that install used. Without the flag no unit is
  written at all (`scripts/test-packaging.sh` asserts both halves: no unit
  without the flag, and no `default.target.wants/` symlink with it).
- The AUR packages install the unit under `/usr/lib/systemd/user/` and stop
  there.

Enable it yourself:

```sh
systemctl --user enable --now kanban4ai.service
journalctl --user -u kanban4ai
```

**Non-systemd fallback.** A crontab line calling the one-shot form:

```
* * * * * kanban daemon --once
```

`kanban check-sessions` remains the manual one-shot equivalent for the current
project — same steps, no lock, no loop.

## Crash Auto-Restart

Distinct from `max_auto_resumes`, and deliberately on a separate counter —
these are different failure modes:

| | trigger | budget | field |
|---|---|---|---|
| auto-resume | **clean** exit that left the task stranded In Progress, or an expired wait (the task re-enters phase `queued` instead of launching) | `thresholds.max_auto_resumes` (3) | `auto_resumes` |
| crash restart | session **crashed**: non-zero exit or heartbeat timeout | `orchestration.auto_restart.delays_minutes` (`[1, 30, 270]`: 3 attempts, waiting 1 min after the first crash, 30 min after the second, 270 min after the third) | `crash_restarts` + `restart_at` |

On a crash, `schedule_crash_restart` sets
`restart_at = now + delays_minutes[crash_restarts]`, leaves the task In
Progress with phase `queued`, and the card shows `↻ retry HH:MM`. When the
deadline passes, `due_restarts()` — same pump points — increments
`crash_restarts`, clears `restart_at` and hands the task back to the normal
queue; the dispatcher starts it, so a retry after a subscription-limit crash is
gated by exactly the same caps as any other run. Once the schedule is spent the
task stays crashed and notifies, like an exhausted resume budget. Any human
action on the task (run, re-run, recover, take, queue, unqueue) resets
`crash_restarts` and `restart_at` via `Task::reset_human_restart()`. Setting
`auto_restart.enabled: false` disables the whole mechanism and restores the
previous behavior (crashed tasks wait for `u` recover).

Every failure on this path fires a desktop alert (`notifications.crash`,
urgency critical): with a retry pending it names the retry time and attempt;
with auto-restart off — or the queue unable to drain — it says so instead,
so a crashed task is never silent until a human happens to look at the board.
A spent schedule keeps the stronger stranded notification.

A backend transcript error with `isRetryable: false` (OpenCode credits/401,
and similar hard API failures) is posted on the thread as `✖ agent error: …`
and does **not** enter this backoff: the task stays crashed so a billing or
auth failure is not disguised as `↻ retry`. `format-stream` also renders
`type: error` events into the session log. A crash on a task that is already
`queued` but has no `restart_at` still gets a backoff — otherwise the
dispatcher immediately relaunches and a lone queued task hot-loops.

A retryable HTTP 429 that names when the exhausted window rolls over — an
`openai/*` opencode run on a spent ChatGPT plan answers
`usage_limit_reached` with `resets_at` / `resets_in_seconds`, and the
`x-codex-*` response headers carry the same instant — is scheduled *for that
moment* instead of the next ladder step, since every earlier attempt can only
429 again (a 1-minute backoff against a two-hour reset burns the whole budget
in three minutes). The deadline is floored a minute out (a reset already past
is clock skew) and ignored beyond `MAX_CRASH_RESTART_DELAY_HOURS` (24h); it
still consumes one budget step, so a backend that keeps failing cannot retry
forever, and the thread note reads `↻ crash restart scheduled at … (provider
quota resets then, attempt n/N)`. The usage headers on that error are also fed
to `limits::record_codex_usage`, so the limits row shows the spent quota
immediately rather than at its next poll.

Because a crash restart runs *through* the queue, `schedule_crash_restart` also
requires `orchestration.queue_enabled` **and** `auto_launch.enabled` to be on.
With either off it schedules nothing and the task simply stays crashed and
recoverable: promising a retry the dispatcher can never honour would leave the
card wearing a `↻ retry` badge forever.


## Executor Pools (pre-flight, limit-aware)

`orchestration.roles` fail over **after** a run dies on a provider limit; the
executor pools (`orchestration.executors`, documented in `docs/config.md`)
check **before** launching. When the dispatcher claims a queued task — inside
the claim's locked read-modify-write, so a concurrent pump can never pick a
different candidate — and also on direct executor launches (`r` Run with the
queue off, `F` run-now, chained starts), `Operations::apply_executor_pool`
walks the task's pool in priority order:

1. The first candidate whose provider passes the quota gate (cached snapshot
   only — see `docs/limits.md`) is materialized onto the task exactly like
   `advance_role_roster` does: `agent_backend` / `ai_model` / `ai_effort` /
   `agent_name` plus `role_profile` / `roster_index`, so the census, the caps,
   stats and the detail view all describe what will really run. The pools
   are the orchestrator's alone: only a plan node (`parent_task` set) whose
   `role_profile` is `cheap` or `middle` walks them. A hand-made task —
   explicit pick or "Default" — always runs its own assignment, and a failure
   goes through the crash restarts on that same model; `advance_role_roster`
   never switches it either. A hand-made task an earlier build already swapped
   onto a pool drops the pool profile and, unless pinned, returns to the board
   default on its next launch. The session id is minted from the backend the
   pool left on the task, so a pool swap cannot leave a `ses-grok-…` id on an
   opencode launch.
2. Every candidate blocked → the task **parks**: `restart_at` = earliest
   blocking reset + `ask_grace_secs`, phase `queued`, no session — this is not
   a crash, so `crash_restarts` is untouched and no crash notification fires.
   The thread gets `⏸ every executor candidate is out of quota — retrying at
   HH:MM (…)`, and the board posts **one** question (`source =
   kanban:executor-pool`) whose variants are the other configured providers
   that currently pass the gate, plus `Wait for the quota window`. The
   question is not re-posted while it stays unanswered.
3. **Whoever comes first wins.** An answer naming a variant materializes that
   candidate and clears `restart_at`, so the dispatcher starts it immediately
   (`Wait…` just leaves the park alone). The deadline instead re-queues the
   task via `due_restarts()`; the next pool walk either finds headroom — and
   withdraws the question as answered (`↻ quota window rolled over — question
   withdrawn`) so nothing dangles on the board — or parks again with a fresh
   wake time.

The post-mortem ladder stays as the safety net: a run that dies on a 429 the
pre-flight gate could not predict still fails over through
`advance_role_roster`, which reads the pool when the task's `role_profile`
names one.

## Task Chaining
A task may carry a `chained_to` target task id. When the **target** task enters Review — via `move` or an agent's `done` — every task whose `chained_to` equals that id and is still in **To Do** is auto-run with a fresh per-task session (its own backend/model/persona/description). Only the To-Do→Review transition fires it (re-entering Review does not). Gated by the `auto_launch_chained` rule and `auto_launch.enabled`.

Completion triggers chained starts and completion notifications before publishing
finished code to the sync remote, so a slow publication cannot delay the chain.
Reviewer verdicts likewise route the next run before publication.

## Task Dependencies (the DAG)

`chained_to` is the human's push: one target, fire-and-forget, no shared
context. `depends_on` is the orchestrator's graph and is a different mechanism
on purpose.

A task's `depends_on` is a list of task ids that must reach **Review or Done**
before it becomes ready. Two things ride on that edge:

- **ordering** — the node cannot start until every dependency has finished
  (an AND-join, unlike a chain's single parent);
- **context** — the node's prompt is opened with an *Upstream results* section
  built from each dependency's recorded context and harvested final reply,
  compacted by the existing rule-based compaction and capped by
  `orchestration.orchestrator.upstream_budget_chars` (split across the
  dependencies). Nothing is summarized by a model, so the section is
  deterministic. `Task.needs` — one or two sentences the orchestrator wrote
  about what this node takes from upstream — is printed above it.

The edge is **pulled, not pushed**. `dispatch_ready_dependents()` sweeps every
To Do task with edges and hands the ready ones to the queue in phase `queued`;
they start through the normal cap-checked dispatcher, so a wide fan-out cannot
bypass the concurrency caps. A sweep (rather than firing from the finished
task) is what makes an AND-join correct, picks up dependencies satisfied by a
*human* move, and stays idempotent enough to run on every tick.

A dependency whose task no longer exists counts as satisfied — a deleted
predecessor must not deadlock the graph — and the release is reported in the
thread note (`missing: TASK-nnn`).

**Cycles are refused at write time.** `kanban depends` and plan ingestion both
run a DFS over the whole board plus the proposed edges and reject anything that
closes a cycle, naming the path. Acyclicity is the termination guarantee: a
cyclic graph can never become ready.

```sh
kanban depends TASK-310                          # show edges, readiness, dependents
kanban depends TASK-310 --on TASK-308 --on TASK-309   # replace the set
kanban depends TASK-310 --clear
kanban create "Docs" --depends-on TASK-308
```

## Orchestrator Mode

### Primary agent role

Primary Agent Settings choose the execution workflow independently of the
`orchestrate` run phase described below. **Executor** is the solo workflow: it
investigates, implements, verifies, and finishes the task itself. **Orchestrator**
is the delegated workflow: it first sends a readonly investigation to a
subagent, waits for and reads the result, delegates implementation to child
agents, sends an independent review child, and runs its own final checks after
collecting the children. The configured subagent model applies to those child
runs. This role block is placed before the user task and Global Settings in
fresh and resumed prompts so generic instructions cannot silently override it.

**Auto** (`--role auto`) lets the primary model choose after inspection:
solo, local work with independent review, competing readonly hypotheses or
parallel implementation. It can finish without children. It does not enable
the separate Planner. For competing explanations compare reproductions and
counterexamples, not votes. Specify scope, interfaces, constraints, acceptance
checks, budget and evidence in each child's description.

Before each wave, `kanban stats --family TASK-ID` shows current-attempt
slots, parallel capacity and a suggested next action alongside lifetime usage.
Live transcript figures may be incomplete. Remaining fresh input is an
advisory target per child, not a shared monetary cap. Use `Investigation`,
`Implementation`, `Fix` or `Review` as title prefixes. Set the corresponding
lowercase key under `orchestration.executors` to `backend/model` in Agents.
Explicit launch overrides win, then the purpose model, then the task's
subagent policy. Project overrides inherit with the executor group.

The selected primary role overrides generic delegation advice. In explicit Orchestrator mode the coordinator
does not edit project files directly: it uses `"$KANBAN_CMD" sub spawn --parent
<task> <title> --description <instructions> --readonly --from-parent` for the
investigation, waits with `"$KANBAN_CMD" sub wait`, reads it with
`"$KANBAN_CMD" sub output <id>`, delegates implementation when needed with
`"$KANBAN_CMD" sub spawn --parent <task> <title> --description <instructions>
--from-parent`, and sends the independent review with the readonly/from-parent
form. It collects all prior children even if its current selection changes,
then performs its own final checks. This primary role is distinct from the DAG
`orchestrate` phase below.

Each task may override the board role and subagent model (`agent_role`,
`subagent_model`; task form Agent settings, `kanban create|edit --role
--subagent-model`, an empty value follows the board).

### Planner and orchestrator together

With both the **Planner** option and the orchestrator role, the orchestrator
heads the planning pass: it spawns readonly investigation subagents (the only
kind allowed in the `orchestrate` phase), waits for and reads them, then writes
and submits the graph. Once the graph exists both step down: plan nodes are
created with `agent_role: executor`, and the task's join run is solo
regardless of its stored role.

### Planner (`orchestrate` phase)

A per-task opt-in (`use_orchestrator`, the **Planner** checkbox in the
task form, `kanban create --planner`, alias `--orchestrator`). There is deliberately **no**
board-wide switch: an orchestrated run spends a whole graph of sessions, so it
is always a per-task decision. The orchestrator runs on the **task's own**
backend/model — the model is chosen on the task, not in `orchestration.*`.

The pass itself:

1. The task's first run enters phase `orchestrate` (before any design pass) and
   gets the orchestrator prompt: the DAG rules, the plan schema, the configured
   model rosters and the `max_subtasks` cap. That prompt is **role-scoped** —
   it is never added to `AGENTS.md`, which every session pays for.
2. The orchestrator writes a plan file and submits it with
   `kanban plan <task> --file <plan.yaml> --session <s> --agent`. The plan is
   validated whole (unknown references, duplicate or colliding keys, cycles,
   unknown role profiles, size) **before anything is created**; a refused plan
   costs one message, an accepted 200-node plan would cost 200 sessions.
3. Accepted, each node becomes a To Do task with its `depends_on` wired, its
   `needs` contract, its role profile, its `designer` / `promptmax` / `reviewer`
   opt-ins and `parent_task` set to the planner. A
   silent planner's nodes inherit `silence`, so the graph does not stop to ask. A
   node that named no `role:` takes
   `orchestration.orchestrator.default_role` (`cheap` by default, or `inherit`
   for the planner's own assignment) — the planner's model is not inherited by
   default, because a large planning model made every subtask expensive *and*
   made each subtask look explicitly assigned, which stopped the executor
   pools from ever replacing it. A profile's candidate is the node's whole
   assignment: a field the candidate leaves unset is that backend's default,
   never the planner's value. The
   planner itself becomes the **join node**: `depends_on` every node it created,
   `orchestrated: true`.
4. `kanban done` ends the phase: the planner returns to To Do, the graph's roots
   are queued, and the sweep drives the rest.

Moving an orchestrated task back to To Do by hand (a human move or `recover`)
drops its join (`orchestrated` and `depends_on` clear) so the next run plans
again — the same "start from the top" semantics `designed` has. A subtask's own
edges are never cleared this way: they are graph structure, not run state.

### Role model rosters (`orchestration.roles`)

Named, ordered lists of backend/model candidates the orchestrator may assign to
a node with `role:`. The assignable names are these rosters plus the non-empty
`orchestration.executors` pools (`middle`, `cheap`), which the plan validator
accepts and the orchestrator prompt lists with their contents; a roster shadows
a pool of the same name. A node assigned a pool starts on candidate #0 and is
re-resolved against provider headroom at launch like any other pooled task.

```yaml
orchestration:
  roles:
    cheap:
      - claude/haiku
      - opencode/openai/gpt-5.5
    heavy:
      - backend: claude
        model: opus
        effort: high
```

A node starts on the first candidate (materialized onto its own
backend/model/effort/agent fields, so the census, the caps and the detail view
all describe what will actually run). When a run dies on a **provider limit**,
`advance_role_roster` moves the node to the next candidate and re-queues it
immediately instead of parking it until the quota window rolls over. A failover
does not spend a crash-restart step — the roster length already bounds it, and
`roster_index` is never reset automatically. With no candidate left, the normal
crash-restart backoff takes over.

### Role-scoped instructions

`<board>/.kanban/instructions/<role>.md` (`orchestrator`, `designer`,
`reviewer`, `executor`) is appended to that role's prompt only, when that role
is actually launched. `AGENTS.md` and `CLAUDE.md` are loaded into *every*
session, so anything role-specific written there is charged to every run on the
board; a role file is the opposite. Missing or empty files are skipped.

The project-wide `instructions:` string from Project Settings (Prompt tab) is
appended to every role's fresh prompt, just ahead of the role file, whenever it
is not blank. Native resumes also reread this string, including when returning
to a previously used backend, so current settings supersede the instructions
from that backend's earlier run (see `docs/config.md`).

Subagents are the exception: they get neither the project-wide string nor
`executor.md`, only `<board>/.kanban/instructions/subagent.md` (edited in the
Prompt tab's second box). No other role ever sees that file.

## Subagents (`core/subagents.rs`)

A subagent is a child run of the current executor, not a board task. Use it
for dynamic side work discovered during one execution (research, an isolated
module, tests against an agreed API); a static up-front DAG of visible tasks
stays with the orchestrator's `kanban plan`. `kanban spawn` is a deprecated
alias of `kanban sub spawn`.

- **Storage.** A subagent is a task file with `kind: subagent`, `parent_task`
  and its own `sub_state` (`queued | running | done | failed | cancelled`).
  New subagents use child ids (`TASK-N-1`, `TASK-N-2`, …); existing legacy
  ids are never rewritten. These ids remain valid for storage lookup, display,
  and sync.
  It never appears in a board column, column search or counts, `kanban list`
  (`list --all` nests them under their parent), bulk moves or the board
  queue; `status` stays `in_progress`/`done` only for older readers. Legacy
  `spawned: true` helpers stay ordinary board tasks. `sub_summary`,
  `sub_context` and `sub_collected` (`merged | discarded`) are optional
  fields older readers ignore; the serve API nests subagents in their parent
  (`subagents`, each with `kind` and `parent_task`).
- **Launch, outside the queue.** `sub spawn` starts it at once and it never
  counts against `max_running_total` / `max_running_per_role` /
  `max_running_per_backend*`. Its caps are `orchestration.subagents`
  (`max_parallel_per_parent`, `max_running_total`, `max_children`,
  `max_depth`); once `max_parallel_per_parent` live siblings exist, creation
  is refused until the parent waits for a previous subagent with `sub wait`.
  The board-wide subagent cap still queues eligible children FIFO. An
  exhausted executor pool fails the subagent with the reason. Subagents
  run locally; auto-launch must
  be on (otherwise the launch fails and the parent is told).
- **Worktree.** By default (not `--readonly`, or with `--from-parent`) the
  checkout is cut from a snapshot of the parent's worktree, uncommitted edits
  included (`seed_commit`), so the subagent sees exactly what the parent has.
- **Finish.** `sub done --summary` records the summary (required, non-empty;
  an agent's plain `done` without one is refused) as its result, commits its
  worktree onto its branch and makes it terminal: no Review, no bot reviewer,
  no landing. The parent reads `sub output` — the summary, diffstat and
  changed files, not the thread tail — then `sub merge` (merge into the
  parent's worktree; the project changes only when the parent lands) or
  `sub discard`. `sub send` reruns a finished subagent with a follow-up;
  `sub cancel` kills it.
- **Handoff and review.** Each child summarizes changes, decisions and reasons,
  risks or disputes, and checks and results, citing paths/lines or logs rather
  than patches or transcripts. The parent starts with the filenames already in
  `sub output` (optionally per-file stats), without reading the full patch on a
  clean handoff. After merging implementation, a separate readonly child
  inspects the complete, untruncated task diff against the parent task baseline,
  including merged work; its own seed already contains that work and is not the
  baseline. The parent supplies the baseline and context. The reviewer reports
  each finding with severity and file:line evidence, or explicitly no findings.
  For a finding, disputed decision, suspicious file or failed check, the parent
  uses targeted grep and reads the relevant hunk or failing log.
- **Prompt (limited context).** A subagent's prompt stays under 2 KB without
  its task text (pinned by `tests/subagent_prompt_test.rs`): its id and
  parent, explicit `subagent` role, focused investigate/verify/report workflow,
  work folder (and whether it was seeded from the parent), readonly,
  foreground-only commands, "never ask" (unclear points go into the summary)
  and the one finish command. No columns, Review, backups, result pin,
  suggest/ask, detach/waiting, heartbeat or fan-out rules (`max_depth: 1`
  forbids nesting). It never sees the parent's thread, upstream digests or
  project instructions — only `instructions/subagent.md` and what the parent
  hands over with `sub spawn --context <file>` (repeatable; under "Context
  from parent", cut at `subagents.context_budget_chars`, default 4000).
- **Parent prompt.** The executor's Subagents block is the loop `sub spawn` →
  `sub wait` (end the reply; woken when all finish, no timer) → `sub output`
  → `sub merge|discard` / `sub send`, and forbids `waiting --eta` on
  subagents, redoing their work, or running done for them. Its fresh and
  resume prompts carry a table (id, state, time, title, one summary line) of
  the subagents still to collect — not merged/discarded, or failed. The wake
  note lists only the IDs and states that satisfied that wait. Older board
  snapshots remain in the thread but are omitted from prompts. Use
  `kanban sub list --parent TASK-ID` for collected results.
  Group related small edits, pass file/symbol boundaries and findings forward,
  launch independent children together and wait once per wave. Children are
  asked to read targeted ranges and save verbose output separately.
- **Failure.** A crash — nonzero exit, exit without `sub done`, an ended
  session, `session_heartbeat_timeout`, or three missed wrapper heartbeat
  intervals plus 60 s seen by the subagent pump — relaunches it inside the
  parent's queue after `subagents.restart_delay_secs`, up to
  `subagents.crash_restarts` times (it shows as `restarting` meanwhile); the
  crashed session's process is stopped first. Then, or on a non-retryable
  error, a declared `kanban fail`, or a provider reset over 30 minutes away,
  it is marked `failed` and the parent wakes. With no daemon, `sub wait`,
  `sub list`, `check-sessions` and the detached `wait-resume` monitor (started
  by a crashed subagent's exit and by a parent's `sub wait` exit) pump
  subagents. A watchdog replaces the wait ETA: a running subagent with no
  real transcript progress for `subagents.stall_timeout` is failed and killed;
  heartbeat and compaction noise do not reset the watchdog, and an empty Omo
  assistant reply is treated as a completed run even if its process remains
  alive.
- **Parent lifecycle.** Back to To Do, stop, recover, re-run or any move out
  of In Progress cancels and kills live subagents. The parent's `done` is
  refused while subagents are live unless `--cancel-subagents`. Archive and
  delete cascade to the subagents; the parent reaching Done drops their
  branches. Forced spawn policy counts created subagents.

### Waking the parent (`sub wait`)

`--any` sets `wait_trigger: any_subagent` and wakes on the first terminal
target after the parent exits. Use explicit IDs if early collection unblocks
independent work; otherwise keep the default barrier below.

Use Investigation, Implementation, Fix and Review title prefixes. Start summary
lines with PASS, FINDINGS or BLOCKED. Review the full task diff first. For a
follow-up, `sub review` supplies the previous seed and finding history: compare
the verified seed to the new snapshot, check affected dependencies, and verify
fixes independently with test evidence. Repeat full review if the revision is
missing, scope changes, or architecture or security boundaries change.

`kanban sub wait [<id>...]` (no ids: every live subagent) declares a wait with
**no deadline**: `wait_until` unset, `wait_trigger: subagents`,
`wait_for: [ids]`, and exits 3 — the agent ends its reply. Exit 0 (all done)
or 4 (some failed/cancelled) means nothing was declared. The parent wakes
exactly once, when every target is terminal and its process has exited:
`sub done`/`cancel`/failure check it immediately, the parent's own exit
checks it (in case everything finished first), and the dispatcher tick
(`dispatch_queue` → subagent pump, `wake_expired_waits`) is the fallback. The
wake relaunches the parent directly — its family already held the slot — with
a one-line note of the wait targets' states (not the family table, and not replayed on later wakes), and does not spend `auto_resumes`. The closed session is named on the new one (`resume_of`) so native resume can reopen it.
Trigger waits are never reaped by heartbeat and have no daemon deadline.
`waiting --eta` for external processes is unchanged; the legacy `kanban wait`
on old `spawned: true` helpers keeps its ETA-based wait.

Subagent tokens and time fold into the parent in `stats` and the detail
panel's analytics line (`subagents N: time · tokens`); the line also adds
the still-open subagent sessions, which reach the stats events only when
they close.

### In the TUI

The parent's card carries `⑂ R▶ W⏳ D✓ F✗` (running / waiting — queued
behind a cap or awaiting a crash restart; the group only appears when
non-empty / done / failed or cancelled); while it waits in `sub wait` its
phase reads `⏳ сабагенты N/M` (finished of awaited) instead of a deadline.
Its detail view has a "Сабагенты" section between analytics and thread: one
row per subagent with state, backend/model, time, tokens and a summary
line. The state mirrors the board cards: running ▶, queued or in a declared
wait ⏳, crash restart pending ↻, a stalled (crashed) session ✖, done ✓,
failed or cancelled ✗. The time counts from the subagent's LAST session
start, so a queue or provider-quota wait before the launch never reads as
run time, and the tokens come from the live session while it runs instead
of staying at the closed-runs total (0 before the first run closes). Tab focuses it;
arrows select, Enter opens the subagent's thread in the same view (Esc
returns to the parent), and `x` cancel / `m` merge / `d` discard each ask
first and go through operations. A subagent's own detail is read-only. In
the Sessions tab a subagent's sessions follow its parent's (`└`).

## Promptmaxer

An optional pre-launch bot that sits next to the designer
(`orchestration.designer.promptmax`, the Designer settings tab, the task
form's Promptmax checkbox, `kanban create --promptmax`,
`kanban edit <id> --promptmax on|off`, a plan node's `promptmax: true`). It runs first —
after the orchestrator, before the designer and the executor — researches
the task, and writes a self-contained **English** brief to
`.kanban/prompts/<id>.md`: goal, response language (the language the task is
written in), scope fence, stack and exact commands, a `path:line` codebase map,
hidden knowledge, the work breakdown, a subagent decision checked against the
task's spawn policy and caps, verification, decisions, and a definition of
done. The prompt (`agent/prompt.rs`, `build_promptmaxer_prompt`) feeds it the
run facts (executor model, permission, silence, isolation, designer/reviewer
on, subagent caps). It may ask the human through an ask form unless silence
mode is on.

Two styles: `expanded` (default) front-loads what a capable model would look
up first; `mega` spells out every edit, edge case, convention and command so
the weakest model cannot go wrong. Model `same` runs it on the task's own
backend and model (its own effort/agent still apply when set).

Once `promptmaxed` is set the brief is appended after the user task in the
designer and executor prompts; a stale file never reaches a task that has not
been promptmaxed. `promptmaxed` gates the phase like `designed` and is cleared
by the same To Do resets. A designed task or a review bounce skips it.
