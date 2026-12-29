# Data model and on-disk formats

Reference detail split out of [AGENTS.md](../AGENTS.md) so it is not
auto-loaded into every agent session. Read it when the task/thread file format, the board directory layout, or the project store.

## Data Model
- **Task**: id (TASK-NNN), title, description, status (todo/in_progress/review/done/archive), session, has_questions, interactive, permission (legacy readonly), silence, use_designer, use_promptmax, use_reviewer, use_orchestrator, agent_role, subagent_model (per-task primary role and subagent roster; omitted while they follow the board), depends_on, needs, parent_task, role_profile, roster_index, orchestrated, ai_model, ai_effort, explicit_assignment, agent_backend, agent_name, chained_to, launch_at, review_edits, auto_resumes, completed_at, run_phase, crash_restarts, restart_at, review_rounds, designed, promptmaxed, worktree, branch, base_commit, integration, queued_at, conflict_held, resolver_runs (the merge-conflict queue hold and auto-mode resolver budget; machine-local under sync, omitted while unset), result_path (the one result folder/file an agent pinned with `kanban result`; checkout-relative when pinned inside the worktree or work folder, absolute otherwise; omitted while unset). `explicit_assignment` is set when a human named a backend, model, effort, or agent, so a later save tells it apart from "Default" even when it equals the board defaults; executor pools only ever reassign orchestrator plan nodes. Omitted while false. `description` is the **user-authored task body**; agent replies and progress belong to the sidecar thread. `permission: readonly` (also read from legacy `readonly: true`) instructs delegated agents to investigate and report through board commands without modifying project files or producing project-local artifacts. `silence` forbids questions on this task: `kanban ask` and `kanban ask-form` are refused, the agent decides ambiguous points itself, and each dispute is recorded with `kanban suggest`. It wins over `interactive`. Omitted while false. Planned subtasks inherit it from the orchestrator task.
- **Session**: id, task_id, started_at, status (active/closed/crashed), last_seen, wait_until, wait_note, wait_exited, wait_trigger, resume_of. `resume_of` names the closed session a `sub wait` wake should reopen natively; a human restart leaves it unset. `wait_until`/`wait_note` are set by `kanban waiting`; `wait_trigger: subagents` (with no `wait_until`) is set by `kanban sub wait`; `wait_exited` means the agent process ended during the declared wait — at the deadline the pause is handed back to the queue (or, with the queue off, the agent is relaunched directly) to check the result.
- **MessageRole** / **MessageKind** / **MessageStatus**: enums for thread message author, type, and lifecycle state. `MessageKind` is one of `system`, `task`, `question`, `suggestion`, `context`, or `review_edit`.
- New tasks initialize their sidecar thread with `system` and `task` messages: `MSG-001` records creation metadata, `MSG-002` stores the initial user-authored task body so the TUI can render the whole conversation from the thread.
- **Message**: thread entry with `id` (MSG-NNN), role, kind, status, body, `parent_id`, `variants`, author, timestamps, and resolution metadata. Answered questions also store `answer` and `answered_by_role`; open questions may carry a `draft` (the human's in-progress typed answer, stashed by the TUI when the detail closes — cleared when the question is answered).
- **Thread**: sidecar per-task conversation state with `task_id`, `rev`, and ordered `messages`.
- **BoardConfig**: columns, rules, thresholds (all configurable per-project).
- **Decision**: id (`D-NNN`), title, summary, reason, status (`draft`/`active`/`superseded`), tags, `created_at`, `updated_at`, and a markdown body (the long description). Not a task. See **Decisions**.

## Storage Format
```markdown
---
id: TASK-001
title: Fix login bug
status: todo
session: null
created_at: '2026-06-01T10:00:00'
updated_at: '2026-06-01T10:00:00'
has_questions: false
interactive: false
readonly: false
ai_model: openai/gpt-5.5
review_edits: ''
---
User-authored task description only — agent context is NOT embedded here.
```

The orchestration fields are written only when they carry a value, so a board
that never used the queue round-trips byte-identically against the golden
fixtures: `run_phase` and `restart_at` are omitted while `None`,
`crash_restarts` and `review_rounds` while `0`, `designed` while `false`. A task mid-run looks like this:

```yaml
status: in_progress
run_phase: queued
crash_restarts: 1
restart_at: '2026-06-01T14:32:00'
review_rounds: 1
```

`restart_at` uses the same timestamp dialect as every other datetime field.

Timestamps use the Python `datetime.isoformat()` dialect (naive local time,
microseconds omitted when zero) — `src/core/timefmt.rs` is the single
implementation. Legacy boards that embedded a `## Context` heading in the
description (or spilled to `.kanban/context/<task>.md`) are still read for
back-compat, but new context is always written to the thread.

## Context, questions & review edits
The task `description` holds **only** what the human wrote. Everything the agent
adds, and the human's review feedback, lives in the sidecar thread:
- **Agent context** — `kanban context <id> <text>` posts a `context` message.
- **Questions** — `kanban ask` posts a single `question`; once answered the
  reply is stored on the same message (`answer` + `answered_by_role`). For one
  or more structured questions at once, `kanban ask-form <id> --file <path>`
  reads a strict YAML form and posts one `question` per entry, mapping each
  entry's `options` onto the message `variants` (the selectable answers in the
  TUI answer panel). The form schema (agents are instructed to write this):

  ```yaml
  questions:
    - id: q1                 # optional, agent-facing label
      prompt: Which backend? # required, non-empty
      options: [OAuth2, API key]   # optional → answer variants
      allow_custom: true     # optional, default true; false + options appends
                             # a "pick one of the listed options" hint (advisory)
    - prompt: Any constraints?     # add as many entries as needed
  ```

  Empty `questions` or a blank `prompt` is rejected; malformed YAML is a YAML
  error. Delegated agents are prompted to prefer `ask-form` and to proactively
  file non-blocking ideas via `kanban suggest`. A task with `silence: true`
  refuses every `ask` and `ask-form` (agent or human). The prompt tells the
  agent to decide and to record each dispute as a suggestion. The
  executor-pool quota question is board infrastructure and is not an ask, so
  a parked silent task can still be reassigned.

  Answering the task's **last** open question wakes the agent (rule
  `resume_after_last_answer`, gated by `auto_launch.enabled`),
  for every task — `interactive` only selects the `ask --wait` guidance. A live
  `ask --wait` poller is left alone because it wakes itself on the answer; a
  session whose heartbeat went stale is marked crashed and replaced. A woken
  pause re-enters the queue instead of launching past the caps (only the
  `wake_expired_waits` / revoke paths hold that fence; see "Run Phases"). With
  `questions_go_to_review: true` the ask moves the task to Review, so the
  In-Progress fence means answering there does not auto-resume.
- **Suggestions** — `kanban suggest <id> <text>` posts a non-blocking
  `suggestion` message. Every delegated-agent prompt now nudges agents to record
  ideas, risks, and better alternatives this way without stopping their work.
- **Agent reply** — when an agent session exits, its closing answer (the
  summary it printed as its last words) is posted as a `context` message
  authored by `agent-reply`. See "Agent Reply Capture".
- **Review edits** — while a task sits in Review the human types feedback into
  the single `review_edits` buffer (`kanban edits`, or the TUI Review-edits
  field). On the next re-run (`kanban rerun` / TUI "Save & Re-run") the buffer
  is folded into the thread as a permanent `review_edit` message and cleared.

## Thread Storage Format
Sidecar YAML at `.kanban/threads/TASK-NNN.yaml`: `task_id`, `rev`, ordered
`messages`. Saves are optimistic read-modify-write: the manager re-reads the
file, merges concurrent changes by message id (additions from both sides
survive; a message is only overwritten by a writer that actually changed it
relative to its loaded base), and writes `rev + 1` atomically.

Task ids are recycled (`Storage::get_next_id` hands out `max + 1`), so a thread
must never outlive its task: `abandon_task` deletes the sidecar with the task,
and task creation drops any thread already sitting on the fresh id. Otherwise a
new task adopts the deleted task's messages — `initialize_task_thread` keeps an
existing thread as-is — and shows them in the detail view and in the agent's
prompt.

```yaml
task_id: TASK-001
rev: 3
messages:
- id: MSG-001
  role: agent
  kind: question
  body: Should I use JWT?
  status: answered
  parent_id: null
  variants:
  - JWT
  - Session cookie
  author: opencode
  answer: Use JWT.
  created_at: '2026-06-01T10:00:00'
  updated_at: '2026-06-01T10:02:00'
  answered_by_role: human
  resolved_at: '2026-06-01T10:02:00'
```

## Storage Directories (under `<data_root>/.kanban/`)

Board data lives in the projects store, not in the work folder. The layout
inside `.kanban/` is unchanged (see **Projects & Store** for where
`<data_root>` is). An unregistered board still used in place keeps the same
tree at `<work>/.kanban/`.

- `tasks/<status>/` - task Markdown files (status = subdirectory)
- `decisions/` - decision Markdown (`D-NNN.md`), `tags.yaml` purposes, derived `INDEX.md`. Created on the first decision write, not by `init`. See **Decisions**
- `threads/` - per-task YAML threads with optimistic `rev` merge
- `context/` - legacy: large context from older boards (read-only back-compat)
- `sessions/` - per-session YAML (metadata + heartbeat)
- `logs/` - per-session agent run logs
- `detached/` - `kanban detach` job artifacts: `<task_id>-<stamp>.log` (output) and `.status` (exit code); cleared with the task's logs
- `worktrees/<task_id>/` - per-task isolated git checkouts (see "Worktree Isolation"); removed on land (with `cleanup: on_land`), Done, abandon, and by the GC pass
- `recent_models` - most recently launched catalog-backend models (opencode/omp/pi/grok/codex/kimi), newest first (drives TUI model-selector ordering)
- `stats/events.jsonl` - append-only usage-statistics event log the board writes itself (never agents); see `docs/stats.md`
- `prompts/<id>.md` - the promptmaxer's English brief for the task, appended to the designer and executor prompts once `promptmaxed` is set
- `instructions/<role>.md` - optional per-role prompt additions (`orchestrator`, `promptmaxer`, `designer`, `reviewer`, `executor`), appended only to that role's prompt when that role is launched — unlike `AGENTS.md`, which every session pays for
- `backups/<task_id>/` - pre-edit file backups for revert
- `assets/images/` - pasted image attachments
- `.lock` - board-wide flock serializing read-modify-write cycles

## Decisions

Project rules agents are expected to read before they work. They are not tasks
and they are not instruction blobs: their own directory, their own id counter,
their own sync identity.

```markdown
---
id: D-001
title: Quote timestamps
summary: Task files quote datetime scalars
reason: The Python loader keeps quoted scalars as strings
status: active
tags:
- storage
- yaml
created_at: '2026-12-04T16:00:00'
updated_at: '2026-12-04T16:00:00'
---
Long description. This body is not a frontmatter field.
```

Frontmatter keys, in this order: `id`, `title`, `summary`, `reason`, `status`,
`tags`, `created_at`, `updated_at`. Timestamps use the same quoted naive-local
dialect as tasks. `tags` is a YAML sequence (empty `tags: []`), unique, first-seen
order. The markdown after the closing `---` is the long description; sync
flattens it as the field `body` (not `description`). Status is exactly
`draft`, `active`, or `superseded` — the misspelling `suspeeded` is rejected.
Agents see every status and follow only `active`.

`D-NNN` is `max(live files, sync historical) + 1`, zero-padded to 3
(`D-1000` once the counter passes 999). The counter is not `TASK-NNN`.
Allocation holds the board lock (`.kanban/.lock`) through the write. An
unsynced board may reuse a deleted number, the same way tasks do; a synced
board must not, because deleted and renumbered claims stay in the decision
history. A retired display id resolves to the current one when the old file
is gone.

`tags.yaml` is a mapping of tag → purpose. An empty purpose is allowed. Tag
names are trimmed, case-sensitive, and must not contain `/`, `\`, or control
characters. Editing a purpose does not stamp decision `updated_at`.

`INDEX.md` is a derived navigator, regenerated under the board lock on every
local write and by `core::decision::rebuild_index(board)` after sync apply.
It lists tags and purposes in tag-name order, then an `Untagged (inspect these
even when no tag matches):` section with `D-NNN — title — summary` for every
rule without a tag, whatever its status. A rule file that does not parse is
isolated the way task enumeration isolates a bad task file: `list`, the
navigator and sync apply skip it (an I/O error still fails the read), the
navigator names it under `Unreadable (skipped everywhere; fix or remove by
hand):` with the reason, and nothing ever rewrites it or reuses its number
(`max(live)` counts file names). `INDEX.md` is not a sync entity (`target()`
must ignore it)
and is written with a raw atomic replace so capture never journals it. An
empty board has no `decisions/` directory; `index_text()` still returns a
readable navigator (`No decision tags yet.`). Reads do not create the
directory and do not change `updated_at`. `updated_at` moves only on a local
save (or when sync replicates a newer value).

Writes of `D-NNN.md` and `tags.yaml` go through `atomic_write_text`, so an
armed store captures them. Delete calls `capture(path, None)` before unlink,
so a synced delete becomes a tombstone rather than a missing file. A UI that
shows the record deletes through `DecisionStore::delete_if_unchanged(id,
snapshot)`: under the lock the live record must still be the snapshot (the
display id is not compared, so a rule moved by collision renumbering is
followed), and a different record now under the id, or an edit landed since,
is refused with `decision changed elsewhere since it was loaded; delete
refused to keep the newer changes` (`CHANGED_ELSEWHERE`, the prefix
`update` with `expected` also uses) — nothing is written. Confirming a delete
is a UI concern; the store does not prompt and does not use task abandon or
project trash.

Backup must copy the whole `decisions/` directory with the board
(`BOARD_DIRS` and the snapshot walk in `src/core/backup.rs`). Leaving it out
makes a restore look like every decision was deleted, and sync then tombstones
them. `INDEX.md` is included in that directory copy even though it is not
replicated; apply rebuilds it.

Provider limit snapshots are machine-wide, not per board: they live in
`<store>/limits.json`, next to the claude statusline bridge's
`claude-rate-limits.json` and the `claude-usage-poll` marker that spaces out
the OAuth usage polls (see **Projects & Store**).

The dispatcher daemon is machine-wide for the same reason — it ticks every
registered project — so its two files sit at the store root, not under any
board's `.kanban/`: `<store>/daemon.lock` (the exclusive single-instance
`flock`), `<store>/pump.lock` (held for one store-wide tick by whichever
TUI or daemon pumps; its mtime stamps the last tick) and
`<store>/logs/daemon.log` (one appended line per
resume/reap/restart/dispatch). See **Headless Dispatcher Daemon**.

## Projects & Store

Each registered project splits two roles that used to be the same folder:

- **work path** — the code folder; agent cwd, `kanban project path`
- **data root** — `<store>/projects/<id>`; contains `.kanban/` and `project.yaml`

Store root resolution (empty or relative values are ignored):

1. `$KANBAN_HOME` (explicit override; required in tests so the suite never
   touches the developer's real store)
2. `$XDG_DATA_HOME/kanban4ai`
3. `$HOME/.local/share/kanban4ai`

```
<store>/
├── .lock                       # flock, serializes registry mutations
├── daemon.lock                 # exclusive lock for `kanban daemon`
├── pump.lock                   # per-tick lock + stamp of the shared store pump
├── logs/daemon.log             # one line per daemon resume/reap/restart/dispatch
├── config.yaml                 # machine-wide settings (`daemon.interval`, TUI)
└── projects/
    └── <id>/                   # data_root; slug of the folder name, deduped
        ├── project.yaml        # id, name, work_path, timestamps, migrated_from
        └── .kanban/            # same board layout as before
```

There is no central index and no pointer file in the work folder. Listing is a
scan of `projects/*/project.yaml`. The `id` is stable (`rename` changes only
`name`); collisions get `-2`, `-3`, …. A missing work folder stays listed
(struck through in the TUI); agent launches fail until `project set-path`.

**Which project a command talks to** (`cli::resolve`):

1. `--project <id|name|path>`
2. `$KANBAN_PROJECT` (exported by the agent wrapper so callbacks stay
   unambiguous after `cd`)
3. The registered project whose work path is the deepest ancestor of cwd
4. Silent adoption: `<cwd>/.kanban` exists but the folder is not registered →
   register and **move** that board into the store, then continue. Lookup is
   cwd-only (never an ancestor). On active sessions or a failed move, the
   board is left in place and one warning is printed to stderr; the next
   command retries
5. Nothing resolves: `init` / `project add` create; `tui` / bare `kanban`
   open the projects list; `daemon` ticks every registered project; every
   other command errors
   (`not inside a kanban project; run kanban init or kanban project add`)

**Migration** (`init`, `project add`, TUI add, silent adoption) is one path:
rename first, verified copy on `EXDEV`, source removed last. `--copy` leaves
the source. Active sessions refuse unless `--force`. Unregister without
`--purge` renames `project.yaml` to `project.yaml.removed`; re-adding the same
folder restores that board and id. With `--purge` the whole project directory
is renamed to `<store>/trash/<id>~<YYYYMMDD-HHMMSS>/` with a `trash.yaml`
(original `id`, `deleted_at`) and deleted for good once `trash.retention_days`
pass. The trash is outside `projects/`, so sync sees the removal as a delete;
restoring renames it back and reconciles sync, so the board wins over its
tombstones.

Agent-facing paths in the prompt are **absolute** under the data root (cwd is
the work folder, so a relative `.kanban/…` would land in the repo). The
wrapper also exports `KANBAN_DATA_DIR`. `ask-form --file` and `context --file`
try cwd first, then the data root.

### Permission override

`permission: <preset>` optionally overrides the project's `default_permission`.
An absent value uses the project default; with neither set, launch behavior is
unchanged. Legacy `readonly: true` is read as the `readonly` preset and remains
the serialized spelling when readonly is selected, preserving older clients and
byte-stable task round trips. An explicit `permission` takes precedence if both
keys exist. Other presets serialize as `permission`, omitting `readonly`.

### Dynamic helpers

Optional task frontmatter `spawn_policy` (`allowed`, `forbidden`, `forced`) and
`spawn_helper_model` (`same`, `executor_middle`, `executor_cheap`) remain legacy
runtime overrides for dynamic helpers. Fresh role prompts use the configured
`orchestration.subagents` caps and helper model; the runtime still enforces
these task overrides for compatibility. Absent fields preserve inheritance.
`spawned: true` marks a dynamic helper whose `parent_task` identifies its parent;
plan children omit this flag. These fields are omitted when unset/false,
preserving legacy task serialization. Copying a task clears its helper identity.

Sessions may carry `wait_for: [TASK-N, ...]` alongside the existing waiting
deadline. The board can wake a departed session early when every target has a
terminal result. Ordinary `waiting` renewals clear this target list.

### Subagents

A subagent (`kanban sub`, TASK-594) is a task file with these extra keys, each
written only when set:

- `kind: subagent` — a child run of `parent_task`; never shown in a column.
  `spawned: true` is still written for older readers; a task with `spawned:
  true` and no `kind` is a legacy helper and stays an ordinary board task.
- `sub_state: queued | running | done | failed | cancelled` — its lifecycle;
  the last three are terminal. `status` is kept `in_progress`/`done` only for
  compatibility.
- `sub_reason` — why it failed or was cancelled.
- `seed_commit` — the snapshot of the parent's worktree its checkout starts
  from (`--from-parent`).
- `sub_summary` — the result reported with `sub done --summary`.
- `sub_context` — the excerpts the parent handed over (`sub spawn --context`),
  already capped.
- `sub_collected: merged | discarded` — what the parent did with the result.

The parent stores no list; subagents are found by `parent_task`. A session
waiting on subagents has no `wait_until` and carries `wait_trigger:
subagents` with the targets in `wait_for`.
