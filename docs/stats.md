# Usage statistics (`core/stats.rs`)

Reference detail split out of [AGENTS.md](../AGENTS.md) so it is not
auto-loaded into every agent session. Read it when you are touching
`core/stats.rs` or the hooks that call into it.

## What it collects

Two numbers, per task/session, with the same "обвес" (backend, model, effort,
agent name) on each: tokens spent and time spent. Purely programmatic — the
board itself appends one small JSON line at state transitions it already
drives (a session starting/ending, a declared wait, a queue entry, a
crash-restart backoff); no agent ever writes to it, unlike `core/provenance`
(agent-driven, harvested from the backend's own transcript) or the live
`core/telemetry` progress reader (never persisted).

## Storage

`.kanban/stats/events.jsonl`, per project (alongside `sessions/`, `logs/`).
One JSON object per line, one of two shapes:

- **Phase edge**: `{"kind":"phase","ts":...,"task_id":...,"phase":"running|queued|waiting|retry","edge":"enter|exit", backend?, model?, effort?, agent?}`.
  Tags are only ever present on a `running` `enter` — the other phases carry
  no backend/model breakdown in the report, so recording them there would be
  dead weight.
- **Usage**: `{"kind":"usage","ts":...,"task_id":...,"session_id":...,"tokens":N, backend?, model?, effort?, agent?, input?, input_fresh?, output?, cache_read?, cache_write?}` —
  one session's final token tally, recorded once when the session closes.
  `input` stays the whole prompt (fresh + cache read + cache write) so an
  older binary reading the same file still sees the total it always did.
  `input_fresh` is the uncached prompt. `output` / `cache_read` /
  `cache_write` are the other sides of the transcript's `TokenBreakdown`
  (`core/telemetry.rs`), where `input` in memory is the fresh part.
  A record with `input`/`output` but no `input_fresh` (written by 0.8.x
  before this field) recovers fresh as `input - cache_read - cache_write`.
  A record with only `tokens` is **mixed**: it stays in the historical total
  and in its own "Mixed (no split)" bucket, and is never added to the fresh
  or cache columns. kimi's stream-json transcript has no usage object, so a
  kimi session has no split to record.

A call site never has to know when the *previous* edge happened; it only
records the edge in front of it. Pairing `enter`/`exit` per `(task_id, phase)`
into closed `[start, end)` spans happens once, lazily, when a report is
rendered (`pair_records`). An edge whose partner never arrives — the process
died before writing it, or the events file starts mid-history — is simply
dropped rather than guessed at: an `exit` with no open `enter` is discarded,
and a still-open `enter` (a session that is still running right now) is not
counted until it actually closes.

## Phases and where they are recorded

`Running` covers Design/Execute/Review alike — the report does not split
sub-phases, only "an agent session is live and not in a declared wait":

- **Enter**: `SessionManager::link_session` / `link_named_session` — every
  session start, whichever role or launch path claimed it (dispatcher, direct
  launch, revoke, designer→executor handoff). Tags come off the task's
  current launch fields (`Tags::from_task`) at that exact moment.
- **Exit**: `SessionManager::close_session` / `crash_session`, which also
  tally the session's final tokens (`telemetry::read_session_progress` against
  the full transcript) into a `Usage` record. Which phase actually closes —
  `Running` or `Waiting` — is decided by whether the session still carried a
  `wait_until` at that instant, mirroring the `was_paused` check already used
  elsewhere for the same purpose. A no-op re-close (already non-`Active`) is a
  no-op here too, so calling `close_session` twice never double-records.

`Queued` — parked in the dispatcher queue (`run_phase == Queued`):

- **Enter**: every place a task is freshly queued — `queue_run` (`Q`/`r`
  fallback), the auto-queue branch of `take_task_inner` (slots full on
  take), a bot-reviewer `VerdictRoute::Requeue`, the queued branch of
  rerun-from-In-Progress, `revoke_in_progress_task`'s wake-a-paused-task
  branch, and `queue_expired_wait` (a declared wait's deadline passing).
  `due_restarts` also re-enters here once a crash-restart backoff is due.
- **Exit**: `Operations::claim_run_phase` (every direct-launch path that
  claims a session outside the dispatcher) and `Scheduler::claim_queued_task`
  (the dispatcher's own launch) — the two and only places a task's phase
  actually leaves `Queued`.

`Waiting` — the agent declared a wait (`kanban waiting`):

- **Enter**/**Exit(Running)**: `SessionManager::set_wait`, but only on a
  *fresh* wait (`wait_until` was previously unset) — renewing an
  already-declared wait with a new ETA must not re-close a `Running` span
  that already ended at the first call.
- **Exit(Waiting)**: whichever `close_session`/`crash_session` call ends the
  session next (see `Running` above — the same check decides which phase it
  was in).

`Retry` — crashed, with a restart scheduled:

- **Enter**: `Scheduler::schedule_crash_restart_at`, the moment the backoff
  deadline is actually set. Note the on-disk `run_phase` field is set to
  `Queued` at the very same call (existing behaviour, unrelated to this
  module) even though the task is not really eligible to dispatch until
  `restart_at` passes — `dispatch_queue`/`claim_queued_task` both re-check
  `restart_at` before treating it as genuinely queued, and this module's
  `Retry` phase follows that real eligibility, not the field's literal name.
- **Exit**: `Scheduler::due_restarts`, when the deadline has actually passed
  and the task is hers back to the queue (paired with a `Queued` `Enter` at
  the same instant).

## Report

`render_report` (called by `collect_store_report`, which loads every
registered project via `ProjectStore::list()`) produces three sections as
plain text, read by both `kanban stats` and the TUI Stats window
(`Screen::TextView`, opened with `S` on the Projects screen — the only screen
with no single project in context, matching where the report aggregates
from):

1. **Tokens** — historical total, then a split block (fresh input, cache
   read, cache write, output, mixed, cost equivalent), then top backends,
   providers, models (max 10) and projects. Each of those tables is
   `name  tokens  fresh  cache_r  cache_w  output  eq`, still sorted by
   `tokens`. Windows: all time, this month (resets the 1st), this week
   (resets Monday). Cost equivalent is fresh-input-equivalent tokens
   (`fresh×1 + cache_read×w_r + cache_write×w_w + output×w_o`); mixed
   records add their `tokens` at 1.0× and the line says so. A `≈ $` figure
   is added only when every record in that total had `usd_per_mtok_input`.
   The Tasks section also prints average cost-equivalent per task, with the
   same backend/provider/model breakdown as average tokens.
2. **Time** — same shape, but only the `Running` phase. The single grand
   total is a wall-clock **union** of every running span (`union_seconds`):
   two tasks running at the same moment must not double the clock. The
   per-backend/provider/model/project breakdowns are plain sums instead —
   different backends running concurrently really are separate work, so
   summing them is correct and does not have the grand-total's
   double-counting problem.
3. **Tasks** (all time only) — task counts and per-task averages (tokens,
   time) by backend/provider/model, plus four *cumulative* totals (concurrent
   tasks summed, not deduplicated — the opposite of the Time section's single
   wall-clock total): running, waiting/pause, retry-wait, queue-wait.

Model breakdowns are capped at 10 entries everywhere; backends, providers and
projects are shown in full.

**Providers** are derived at report time from the model id — the segment
before its first slash (`openai/gpt-5.5` → `openai`, `zai/glm-4.7` → `zai`);
a bare model id has no provider and lands in `unknown`. Nothing new is stored
in the events file — existing logs report providers without re-recording.
Cost weights use that prefix when it exists, and otherwise infer a provider
from the backend (`claude` → `anthropic`, `codex` → `openai`, `grok` →
`xai`). The table itself is `token_costs` in the machine-wide store config
(see `docs/config.md`). Lookup per field is model id, then provider, then
the user's `default` row, then the compiled provider row when that provider
was not configured, then the compiled default
(`default`/`anthropic`: cache read 0.1, cache write 1.25, output 5;
`openai`: cache read 0.1, cache write 1.0, output 8). Fresh input is weight
1. A negative or non-numeric coefficient is ignored. `usd_per_mtok_input`
on a row turns the equivalent into dollars. Limit-share weights in
`core/limit_share.rs` stay the compiled anthropic ratios; they are not read
from this table.

## Per-task analytics (TUI detail)

`task_analytics(project, task_id, since)` feeds the detail view's
**Analytics** panel (between Task and Thread): run time, run count, declared
wait time, and the token split (fresh input, cache read, cache write,
output, cache hit rate, fresh-input equivalent), cumulative over every
session of the task — first run, review passes, reruns and crash restarts.
The hit rate is `cache_read / (fresh + cache_read + cache_write)`. The
equivalent uses the task's current backend and model (one approximation
when several models ran). Only events at or after the task's `created_at`
count, so a recycled id does not inherit an abandoned task's history. A
`Usage` record with no split is backfilled from its session's transcript
when that is still in `.kanban/logs/` (memoized per process); otherwise its
total shows as "+N mixed tok" and counts at 1.0× in the equivalent. The live session is
added at render time: its open `Running` span (`running_since`) while the
session is Live, and its tokens from `App::session_progress` unless its
`Usage` is already counted. Nothing involves the agent.

## Per-task limit shares (`core/limit_share.rs`)

The Analytics panel's second row, `Limits claude 5h ✎0.4% ▶3.1% · 7d ▶0.6%
│ codex 7d ⚖1.2%`: how many percentage points of each provider window the
task consumed, split by role (designer / executor / reviewer). Providers only
report a window's total spend, so it is reconstructed from two append-only
logs:

- **Limit history** (`<store>/limits-history.jsonl`): `{at, provider, label,
  used, resets_at?, rolling?}`, appended whenever a window's used percent
  changes (or its reset time jumps by more than 10 minutes). Written from
  `limits::store` (every persisted snapshot) and `store_claude_bridge` (the
  statusline shim and every headless claude `rate_limit_event`, i.e. after
  each API call of a delegated claude run). Unit tests never write it.
- **Token samples** (`.kanban/stats/samples.jsonl`, per project):
  `{at, task_id, session_id, weight, provider?, role?}` with `weight` the
  session's cumulative cost-weighted tokens (uncached input ×1, cache write
  ×1.25, cache read ×0.1, output ×5). A zero at `link_session`, one per
  `kanban heartbeat` while the transcript or log changed since the previous
  heartbeat (and the session is not in a declared wait), and the final tally
  at close. Provider and role are stamped only while the task still points at
  the session, resolved through `resolve_launch_settings` for its current
  phase (a designer/reviewer bot may run on another provider); a session's
  first tagged sample wins.

`attribute` walks consecutive readings of each window. Their increase — or,
across a reset, the whole later reading, counted from the reset time — is
split over every session on that provider, in every registered project, in
proportion to the weight each spent inside that interval (linear
interpolation between its samples). Parallel tasks and uneven consumption
fall out of this directly. Accepted approximations: non-kanban usage that
overlaps a kanban run is charged to the runs; spend before a window's first
or after its last reading is lost; rolling (synthetic) quotas count only
their increases; the weights are list-price ratios rather than each
provider's real limit formula; claude reports whole percents. Only sessions
started after this existed have samples.

## Two accepted approximations

Both fine for a for-fun feature, neither for anything load-bearing:

- **Task id recycling**: ids are reused after a task is abandoned
  (`docs/data-model.md`), so an all-time count keyed by task id can in
  principle conflate two different tasks that happened to reuse the same id
  months apart. Cross-project grouping (which must merge many projects' ids
  into one set) qualifies every task id by its project first
  (`project_task_key`) to rule out the far more likely collision — the same
  `TASK-005` existing in two different projects.
- **"Completed task"** is approximated as *a task id with at least one
  recorded `Usage` entry* (at least one of its sessions closed with tokens
  accounted for), not "reached the Done column" — Done status is not stable
  history (tasks get reopened, archived, or deleted) while the event log is
  append-only.

## Family report

`kanban stats --family TASK-052` shows the selected project's parent and each
child separately, then totals. Running and waiting seconds are summed, not
wall time: parallel runs overlap. Usage is for closed sessions; `unsplit`
is legacy usage without a recoverable breakdown. As in task detail, the
first final tally per task/session counts, even in old logs with repeated
snapshots. Records without a session ID count independently.

`orchestration.subagents.fresh_token_budget` is a soft target per child
across runs (100000 uncached input tokens by default, 0 disables it).
Children receive the target and the report marks excess usage `OVER`.
It does not interrupt work or suppress required verification.

Family reports group overlapping child lifetimes into waves (a rerun extends
the same card), showing wall time and the gap between the last two finishes.
Roles and fix→review transitions are inferred from title prefixes and readonly
mode, not a judgment of review quality. Additional reviews count cards after
the first. Finding IDs distinguish new from repeated reports. `sub read`
counts overlap by agent, path and content hash, including explicit repeats;
ordinary shell reads are not tracked. Tool bytes cover text parts of
`tool_execution_end` events in available usage-linked transcripts, not tokens.
The parent's collection table shows closed fresh input as `f`, flags budget
overruns and calls out three or more review cards.

OMP children receive a reminder on the next tool result at 70% (narrow
exploration) and 100% (explain
the overrun to the parent). Only the highest applicable reminder appears,
once per level per run. A final response without another tool result cannot
receive a reminder. Setting the target to zero disables reminders.

Only OMP children use a 12 KB tool output spill threshold with a 3 KB head
and a 5 KB tail (up to 100 tail lines). Read omitted details via the artifact
link. This profile is independent of the token target and does not change
global OMP settings.

## Compact CLI report

Opt in with `kanban stats --compact`. Totals, time windows, task counts,
averages and cumulative phase durations stay visible. Breakdown tables show
at most `thresholds.compact_report_top_n` rows (default 5, positive integer)
from the selected/current project's `.kanban/config.yaml`; outside a project
the built-in default applies. `--project` selects the configuration, while
statistics still cover the whole store. The existing model cap of 10 remains.

Before printing the summary, the command atomically writes the standard
report to `<store>/reports/stats-<timestamp>-<pid>.txt` and prints
`Full report: <path>`. A banner explicitly identifies the row cap. Report
files remain until manually removed. Write failures and invalid project
selectors fail visibly; a negative or zero row limit is rejected. Clean
inputs keep the previous report text. Incomplete inputs add the data-quality
section below to the default command, the compact summary, the saved full
report, and the TUI Stats window. Compact mode does not drop any readable
record the full report counts.

## Data-quality diagnostics

`kanban stats`, `kanban stats --compact`, and the TUI Projects `S` Stats
window say when the events they read are incomplete. A missing
`.kanban/stats/events.jsonl` is normal (the project never recorded a session)
and is not an issue. Blank and whitespace-only lines are ignored. Each other
line is decoded as UTF-8 on its own: a non-UTF-8 line is skipped with reason
`invalid UTF-8` and does not drop the rest of the file. A line `serde_json`
rejects is skipped with the serde error text and column only (the raw line
is never echoed, and serde's per-line `at line 1` is dropped so it cannot
contradict the file line number). An unterminated final line that fails to parse is reported as
`incomplete final line (possibly still being written): …`, because a live
writer may still be appending it.

When anything was skipped or an events file could not be read, the report
starts with `=== DATA QUALITY: REPORT INCOMPLETE ===` (in the compact report,
immediately after the compact banner). The section lists every affected path,
the skip or read error, and up to `thresholds.stats_issue_samples` sample
lines per file (default 3; `0` lists paths and counts only). Reasons are
truncated to 160 characters. The same section text is written into the saved
full report, so that file still matches plain `kanban stats` stdout. Totals
still count only the readable records. The command prints
`warning: stats report incomplete: …; see DATA QUALITY section` on stderr
(compact also names the full-report path) and exits 0.

`--project` selects the board whose `stats_issue_samples` and
`compact_report_top_n` apply, for both the plain and compact commands. A
missing project fails visibly. Outside a board the built-in defaults apply.
An unregistered `<cwd>/.kanban` supplies its thresholds in place; the report
never adopts it into the store.
The TUI Projects screen has no project in context and uses the built-in
`stats_issue_samples`. Its window title is `Stats · incomplete data` when the
report is incomplete, and the status line carries the one-line summary.

The per-task Analytics panel still skips malformed lines and unreadable files
without a diagnostic section. It does read each line as UTF-8, so one bad
byte no longer drops the whole file.

Reproduce the output comparison in an isolated temporary store:

```sh
python3 scripts/measure-compact-stats.py target/debug/kanban4ai
```

The fixture has 80 tasks, backends and providers, 1,000 tokens per task.
The script saves before/after stdout, verifies totals and the full-report
file, and prints character counts and artifact paths. CLI regression tests
also cover configurable caps, operation outside a board, invalid selectors
and report-write failures.

### Output audit (TASK-544)

- `stats`: repeated backend/provider/project tables across time windows and
  task metrics grow with store diversity. An explicit compact mode is safe
  because aggregates retain their meaning and the full standard report is saved.
- `show --with-context` and `questions`: unbounded prose can contain required
  constraints, errors or answer choices. No automatic truncation was added;
  save large results to a named file and inspect relevant ranges.
- `list`, `sessions`, project listings and JSON output grow with board/store
  size but have existing consumers. Their default contracts remain unchanged.
- External test, search, diff and merge output is controlled by the agent:
  narrow searches first, limited examples in summaries, full logs at a stated
  path, preserve errors and decision-relevant details. Never silently limit
  arbitrary tool stdout or re-read data already in context without a reason.

The launch guidance applies to executor, designer, reviewer and orchestrator.
AGENTS.md and native-resume behavior are unchanged.

Measured on 2026-10-23 on the test VM: **19,913 → 3,549 characters
(82.2% less)** with the default cap of 5. Counts include stdout's report-path
line; timestamp/path length and current month/week can change the exact size.
All 80,000 tokens and task totals survived, and the saved standard report
matched uncapped stdout byte-for-byte except its final print newline.
This measures command output, not a claimed reduction in total model tokens.
