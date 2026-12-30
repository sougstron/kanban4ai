# Configuration reference

Reference detail split out of [AGENTS.md](../AGENTS.md) so it is not
auto-loaded into every agent session. Read it when you are reading or adding a setting in `.kanban/config.yaml` or the store `config.yaml`.

## Configurable Thresholds (per-project .kanban/config.yaml)
- `context_embed_max_size`: 5120 (5KB) - inline vs separate file
- `context_warning`: 51200 (50KB) - warn about large context
- `context_auto_compact`: 102400 (100KB) - auto-compress
- `session_heartbeat_timeout`: 1800 (30 min) - mark crashed
- `deferred_cleanup_retry_interval`: 600 (sec) - persist the next retry time
  on a task after post-landing worktree cleanup fails; shared across processes
- `context_summary_max_length`: 5000 chars
- `tui_refresh_interval`: 1 (sec) - TUI refresh fallback (primary refresh is inotify)
- `question_poll_interval`: 3 (sec) - poll interval for `kanban ask --wait`
- `question_wait_timeout`: 600 (sec) - default timeout for `kanban ask --wait`
- `max_auto_resumes`: 3 - cap consecutive automatic relaunches after stranded exits or expired waits
- `waiting_min_eta`: 10 (sec) - lower bound for `kanban waiting --eta`
- `waiting_max_eta`: 604800 (sec) - upper bound for `kanban waiting --eta`
- `waiting_default_eta`: 900 (sec) - default expected wait for `kanban waiting`
- `waiting_eta_multiplier`: 2 - safety multiplier applied to the ETA before relaunch
- `waiting_note_max_chars`: 1000 - maximum stored wait note length
- `agent_reply_max_chars`: 32768 - maximum length of the agent's session answer (every assistant text of the run, in order) recorded on the thread at exit (`0` disables recording it); the budget is spent from the last message backwards
- `agent_reply_message_max_chars`: 8192 - maximum length kept from any single *earlier* message of that answer, so one long mid-run message cannot eat the whole budget (`0` disables the per-message cap)
- `compact_report_top_n`: 5 - maximum rows in each breakdown table of `kanban stats --compact` (a positive integer; the model cap of 10 still applies). `--project` selects the board; outside a board the built-in default applies
- `stats_issue_samples`: 3 - malformed-line samples shown per events file in the stats data-quality section (`0` shows counts and paths only; a negative value is rejected). Same `--project` resolution as `compact_report_top_n`. The TUI Projects screen uses the built-in default. See `docs/stats.md`
- `limits_refresh_interval`: 120 (sec) - how long a provider-limits snapshot stays fresh before the TUI refreshes it in the background

## Project Instructions (.kanban/config.yaml `instructions:`)
- `instructions`: free-form multi-line text, edited on the Project Settings
  **Prompt** tab. When it is not blank it is injected into the prompt of every
  task on this board (all roles: orchestrator, designer, executor, reviewer),
  ahead of `.kanban/instructions/<role>.md`. Subagents never get it: the
  Prompt tab's second box edits `.kanban/instructions/subagent.md`, which only
  subagents read. Project-only — never inherited from
  the global config; a blank value removes the key.
  The current non-blank value is read on every launch, including backend
  switches and native conversation resumes; it supersedes earlier Project
  Settings instructions in a resumed conversation.

## TUI Settings (.kanban/config.yaml `tui:`)
- `card_height_lines`: 4 - task card height
- `card_line_max_symbols`: 40 - fixed one-line preview length before adding `...`
- `max_tasks_per_column`: 100 - cap rendered per column
- `name`: project name shown in Project Settings
- `theme`: `dark`, `light`, `nord`, `green`, `solarized` (Solarized Light),
  `solarized-dark`, `dracula`, `gruvbox-dark`, `catppuccin-mocha`
  (Catppuccin Mocha), `tokyo-night`, `rose-pine`, `kanagawa`, `one-dark`,
  or `github-dark`. Quick-toggle/persist via `Ctrl+T`, or edit in Project
  Settings. Legacy aliases `textual-dark`, `textual-light`, `nordic`, and
  `solarized-light` are accepted.
- `follow_hyprland_theme`: false - Project Settings **Hyprland** checkbox.
  When on, colors come from the active Hyprland theme picker palette
  (`$XDG_CONFIG_HOME/hypr/themes/current` looked up in `themes.json`, the
  source of Konsole's `Hypr` scheme) and update live when it switches;
  `theme` stays the fallback when those files are missing, and `Ctrl+T` is
  disabled while following.
- `detail_tab`: `thread` (default) or `diff` — the tab a task's detail opens
  on. `diff` switches to the Diff tab once the task's diff arrives with
  changes (worktree, branch, landed commit or backups, e.g. in Review); a task
  without changes stays on the thread. **Task screen** in Settings → Common.
- `task_sort`: `task_number` (default, ascending TASK id), `task_number_desc`
  (descending TASK id — highest task number first; doubles as the
  queue-priority control for the dispatcher), `updated_at_asc` (least recently
  modified first), `updated_at_desc` (most recently modified first), or
  `updated_at_desc_chains` (**Updated (newest chains first)** in Project Settings).
  The chain mode keeps other columns newest-first. In To Do, connected chains
  (`chained_to`) and orchestrated families (`depends_on` / `parent_task`) come
  before standalone tasks. Each group is ordered by its most recently modified
  member, including members in other columns. Within a group, ready tasks come
  first, then successive dependency layers; equally ready tasks use newest-first
  order with numeric task IDs breaking timestamp ties. Review/Done prerequisites
  are already satisfied; parent links group siblings without imposing run order.
  Invalid cyclic dependencies remain visible after runnable nodes. Standalone
  tasks below the groups retain newest-first order.
  Legacy `completion_date` values are read as `updated_at_desc`; unknown
  values read as `task_number`.
- `show_limits`: true - draw the provider subscription-limits row above the
  status bar on the Board and Projects screens (two lines when a provider has
  both a short window and a weekly/monthly one: short above, long below)
- `hide_kanban_messages`: false - when true, the task-detail thread hides
  messages authored by kanban (audit notes). They stay on the sidecar; this
  is a display filter only. Opening a task pins the first line of the last
  visible message as high as possible without blank rows under the thread;
  a thread that already fits is left at scroll 0.

## Global Settings (<store>/config.yaml)
Machine-wide settings shared by every board, stored at the store root (the
KANBAN_HOME/XDG directory, next to `limits.json`), not in any PROJECT's
`.kanban`. Because the Projects screen has no board context, this is where
they are edited: press `s` on the Projects screen. Saved under the store
`.lock`; unknown keys survive load/save.
- `tui.escape_to_projects`: false - when true, Esc on the Board (with no
  active search filter) opens the projects list. Moved out of the per-project
  `tui.escape_to_projects` (TASK-178): the stale per-project key is now
  ignored, so boards that had it enabled need the toggle re-enabled globally.
- `tui.projects_theme`: `dark` - theme of the Projects screen and everything
  opened from it (Global Settings, trash, stats, dialogs); same names as the
  per-project `theme`. Picked in Global Settings or cycled with `Ctrl+T` on
  the Projects screen. Boards keep their own per-project theme.
- `tui.projects_follow_hyprland_theme`: false - Global Settings **Hyprland**
  checkbox: the Projects screen follows the active Hyprland theme like the
  per-project `follow_hyprland_theme`, with `projects_theme` as fallback.
- `tui.project_sort`: `name` (default, alphabetical by the name the list
  displays), `newest` (most recently created first), `smart` (unread work
  first — unseen Review or open questions — then rows with running agents,
  then most recently opened), or `smart_name` (the same tiers, but
  alphabetical by display name within each). Unknown values read as `name`.
  Edited on the Global Settings **Display** tab (`s` on the Projects screen).
- `tui.hidden_projects`: unset - registry ids of projects the Projects
  screen leaves out. A display filter only: the projects, their boards and
  `kanban` commands are untouched. Edited on the Global Settings **Display** tab
  (one checkbox per registered project, ticked = shown); ticking every row
  and saving drops the key. The list footer counts hidden projects.
- `tui.hidden_limits`: unset - provider names (`claude`, `codex`, `grok`,
  `zai`, `synthetic`, `kimi`, `qwen`, `yolo`) the limits row above the status bar
  leaves out. A display filter only: limits are still fetched, `kanban limits`
  prints every provider and executor threshold routing is unaffected — except
  `yolo`, whose read spends a request, so hiding it also stops that probe. Edited on the
  Global Settings **Display** tab (one checkbox per provider, ticked = shown);
  ticking every row and saving drops the key. Hiding every configured
  provider removes the row entirely.
- `tui.backend_order`: unset - backend names in the order every project's
  backend pickers list them (task form, settings, executor-pool slots).
  Backends it does not name follow in config order. Display only: launch
  resolution and defaults ignore it. Edited on the Global Settings **Display**
  tab (Shift+↑/↓ or K/J moves the focused backend).
- `tui.hidden_backends`: unset - backend names every project's backend
  pickers (task form, settings, executor-pool slots) leave out. A display
  filter only: a picker still lists a hidden backend its current value
  already names (a task, role, default agent or pool picked it before it was
  hidden), and launch resolution ignores the list. Edited on the Global
  Settings **Display** tab (Space unticks/ticks the focused backend); ticking
  every row and saving drops the key.
- `instructions` and `subagent_instructions`: optional text edited on the
  Global Settings **Prompt** tab. Common instructions reach orchestrator,
  designer, reviewer, and promptmaxer prompts, not the solo executor (that
  role cannot spawn subagents, so a global "delegate" instruction would only
  be refused). Subagent instructions reach child agents. Each is added before
  the corresponding project instructions on fresh and resumed runs.
- `daemon.interval`: 60 - seconds between `kanban daemon` ticks. `--interval` on the command line overrides. This is the only orchestration cadence that lives in the store config, because the daemon spans projects.
- `tui.file_manager`: unset - command the Projects screen's `o folder` button
  hands the work folder to (the folder is appended as the last argument;
  the value is split like a shell word list, e.g. `nautilus --new-window`).
  Unset means the first of `xdg-open`, `gio open`, `nautilus`, `dolphin`,
  `thunar`, `nemo`, `pcmanfm`, `pcmanfm-qt`, `caja` found on PATH (`open` on
  macOS). When `xdg-mime` says the `inode/directory` handler is a terminal
  (`Terminal=true` or category `TerminalEmulator`), `xdg-open` and `gio` are
  skipped so a window manager does not open a terminal instead of a file
  manager; if no file manager is on PATH, those generic openers are used
  anyway. Set the key when that chain picks the wrong application. There is
  no dialog field for this key; it is edited in the file.
- `updates.check_on_open`: true - whether the TUI kicks off a background
  update check when it opens (`core::update::warm_check`; no-ops inside the
  `check_interval_hours` TTL). When a newer release is seen, the status line
  shows a one-time banner (`↑ kanban4ai X.Y.Z available - open Settings to
  update`); showing persists `dismissed_version` into
  `<store>/update-status.json`, so the same version never nags again but a
  newer tag reopens the banner. The Global Settings dialog's Updates section
  shows the status row, a `Check now` button (one deliberate blocking check),
  the checkbox for this key, and — only on unmanaged installs — an
  `Update now` button running the same apply path as `kanban update`;
  package-managed installs see the upgrade command instead of the button.
- `updates.check_interval_hours`: 24 - how long a cached update check stays
  fresh before the next on-open check runs.
- `updates.notify`: false - reserved for firing a desktop notification on a
  newly seen version; the status-line banner is the only surface for now.
- `auto_launch:`, `agents:`, the group keys of `orchestration:`, and
  `tui.task_sort` / `tui.detail_tab` / `tui.hide_kanban_messages`: the global half of the
  inheritable groups below, same shapes as in the project file. Absent keys
  read as the built-in defaults. Edited on the Global Settings tabs.
- `net.tailscale.mode`: `off` (default), `system` (read-only status of the installed systemd/kernel-tun Tailscale service), or `managed` (private userspace sidecar supervised by TUI/daemon/serve). System login/logout and service lifecycle belong to the administrator; `net up/down/logout` refuse to change that service.
- `net.tailscale.hostname`: `kanban-<role>` from machine-local `sync/node.yaml`, falling back to `kanban-laptop`; DNS hostname label.
- `net.tailscale.socks_port`: `1055`, loopback SOCKS5 listener in managed mode.
- `net.tailscale.auth_key_file`: null, or a one-time key file path (relative paths resolve under the store). Used by `net up` and managed startup; chmod 0600, deleted only after confirmed login. No key content is stored in config or passed in process arguments. These settings and `<store>/net/` stay machine-local; see `docs/sync.md` §11.5.
- `backup.auto`: true - write a daily core snapshot from the daemon/TUI tick when the newest `daily` archive is older than `backup.interval_hours`. Failures are warned once and do not fail the tick.
- `backup.interval_hours`: 24 - minimum age of the newest daily archive before another automatic core snapshot. A non-positive value is ignored.
- `backup.dir`: `$XDG_STATE_HOME/kanban4ai/backups` (else `~/.local/state/kanban4ai/backups`). Must be absolute and must not sit inside the store. Relative values are ignored.
- `backup.keep_daily` / `backup.keep_weekly` / `backup.keep_monthly` / `backup.keep_manual`: 7 / 4 / 6 / 10. Grandfather-father-son counts. Zero is allowed and keeps none of that bucket. `pre-restore` archives are kept for 7 days and are not part of these counts.
- `backup.max_total_mb`: 2048 - cap on core and artifact archives together. The newest verified core archive is never deleted to meet the cap. A non-positive value is ignored.
- `backup.artifacts`: `weekly` (`off`, `weekly`, or `always`). `weekly` adds the artifacts archive when the newest one is at least 7 days old; `always` adds it to every due core snapshot. Unknown values read as `weekly`.
- `trash.retention_days`: 7 - days a project removed with its board data stays in `<store>/trash/` before the hourly prune deletes it. Machine-local under sync. A non-positive value is ignored.
- `token_costs`: fresh-input-equivalent weights for `kanban stats` and the
  TUI Stats window. Fresh input is always weight 1. Built-in rows, used when
  a row is absent: `default` and `anthropic` are cache read 0.1, cache write
  1.25, output 5; `openai` is cache read 0.1, cache write 1.0, output 8.
  A row overrides only the fields it sets. Lookup is model id, then provider
  (model prefix, else `claude`→`anthropic`, `codex`→`openai`, `grok`→`xai`),
  then `default`. Optional `usd_per_mtok_input` enables the `≈ $` column.
  Negative or non-numeric values are ignored. Edited in the file; there is
  no dialog field. Detail: `docs/stats.md`.

`backup` is machine-local and is not replicated. Detail: `docs/backup.md`.

### Auto mode (`auto_mode:`)
One machine-wide switch for unattended, long autonomous work on every
project; turned on and off only here (Global Settings → Auto tab, or
`kanban auto-mode on|off`). It may be switched while tasks run or already
have open questions — every queue pump (`dispatch_queue`, from the TUI tick,
the daemon, `check-sessions` and agent exits) runs `auto_mode_sweep` and
handles what is already on the board.
- `auto_mode.enabled`: false.
- `auto_mode.questions`: `decide` (default) or `arbiter`.
  - `decide`: agent questions (`ask`, `ask-form`, `ask --wait`) are refused
    and the prompt is the silence-mode prompt; questions already open are
    answered by the system with "decide yourself, record it with
    `kanban suggest`".
  - `arbiter`: questions are accepted, but never move the task to Review.
    A detached `kanban arbiter <TASK-ID>` runs the arbiter bot with the task
    description, context and open questions; it answers through
    `kanban answer`, and the answer resumes the run as usual. A question the
    arbiter leaves open, an arbiter that cannot start, or one that outlives
    `arbiter_timeout` (marker `.kanban/arbiter/<TASK-ID>.run`) falls back to
    the `decide` answer, so no question waits for a human.
  - Human-authored questions and the executor-pool quota question are never
    answered. A task an earlier question parked in Review is handed back to
    the queue once its questions are answered.
- `auto_mode.arbiter.{backend,model,effort,agent}`: the arbiter bot; blanks
  inherit the default agent and that backend's defaults (like the
  designer/reviewer bots).
- `auto_mode.arbiter_timeout`: 900 seconds.
- `auto_mode.max_resolver_runs`: 3 - a conflicted landing goes straight back
  to the same task model for resolution (as `isolation.on_conflict:
  resolver` does), also for conflicts already sitting in Review, until this
  many resolver runs did not clear it; then it is left for the human. The
  count (`Task.resolver_runs`) resets on a clean landing or a human restart.
- `auto_mode` stays machine-local under sync.

### Inheriting settings from the global config
Project settings come in eight groups, each of which either follows the
global config or uses the project's own keys. The project file records the
choice in a top-level `inherit:` section:

| `inherit:` key | Project keys the group owns |
|---|---|
| `agent` | `auto_launch:` and `agents:` (they move together: `default_agent` names a backend under `agents:`) |
| `limits` | `orchestration.queue_enabled`, `max_running_total`, `max_running_per_backend`, `max_running_per_backend_model`, `max_running_per_role` |
| `subagents` | `orchestration.subagents` |
| `common` | `orchestration.auto_restart`, `tui.hide_kanban_messages` |
| `task_sort` | `tui.task_sort` |
| `detail_tab` | `tui.detail_tab` |
| `designer` | `orchestration.designer` |
| `reviewer` | `orchestration.reviewer` |
| `executor` | `orchestration.executors` |
| `placement` | `runner:` (`default` and `auto_order`) |

Everything else — `tui.name`, `tui.theme`, the other `tui:` keys, `columns`,
`rules`, `thresholds`, `notifications`, `verification`, and
`orchestration.isolation` / `orchestrator` / `roles` — is always per project.

- `true` (the default for every group on a new board): every read takes the
  group from `<store>/config.yaml`, so a global edit applies on the next use
  (an open TUI notices the file's mtime). The project's own keys for that group
  stay in the file untouched but ignored, so switching back is lossless.
- `false`: the project's keys win. Unticking a group in Project Settings
  saves the values it was showing — the global ones — as the project's.
- A group key missing from an existing `inherit:` section means `true`. A file
  with no `inherit:` section at all (written before global configs) inherits
  exactly the groups it does not define, so upgraded boards keep their values.
- Inherited groups are validated on their own; an invalid global group falls
  back to the built-in defaults with a warning (and an unparseable global file
  to all defaults) instead of making every board unloadable.
- Only boards in the store (`<store>/projects/<id>`) read the global file; a
  board used in place inherits the built-in defaults.
- Code that rewrites the project file starts from `Config::load_raw` (project
  file only); `Config::load` is the effective view every reader uses.

## Runner placement

The replicated `runner:` section exists in both `<store>/config.yaml` and
the project `.kanban/config.yaml`:

```yaml
runner:
  default: auto
  auto_order: [server, here]
inherit:
  placement: true # project file only
```

- `runner.default`: `auto`, `server`, `here`, `laptop`, or `mobile`.
  Global Settings offers **Auto / Сервер / Это устройство**; Project Settings
  additionally offers Laptop and Mobile. `inherit.placement: true` follows
  global placement; untick **Inherit runner from global** to override it.
- `runner.auto_order`: a non-empty ordered list of `server`, `here`, `laptop`,
  or `mobile`. `auto` cannot occur inside the list. Edited in YAML; inherited
  together with `runner.default`, preserved when the UI changes the default.
- Task `runner`: the same five values; absent/null means **Inherit from
  project**. Explicit `auto` overrides a project's fixed runner. Returning a
  task to inherit removes the override, so subsequent project edits apply.
- Precedence: task override → effective project placement → global placement
  → built-in `auto` with `[server, here]`. Legacy projects that omit `runner:`
  inherit; ones that define it without inheritance flags keep their placement.

TASK-417 implements configuration, persistence and replication only. Availability
selection, resolving `here`/`auto` at launch, and routing execution are Runner 02.

## Notification Settings (.kanban/config.yaml `notifications:`)
- `enabled`: true - master switch for desktop notifications
- `questions`: true - notify when a task raises a question
- `completion`: true - notify when a task is completed or ready for review
- `chained_start`: true - notify when a chained task auto-starts
- `waiting`: true - notify when an agent declares a wait
- `crash`: true - notify when a task run fails (non-zero exit, heartbeat
  timeout, failed launch); the body names the scheduled retry, or that no
  automatic retry is configured
- `command`: `notify-send` - notification command. During `cargo test`, a session notifier (`notify-send`, `dunstify`, `notify-desktop`) is not delivered to the desktop, including from a `kanban4ai` binary the test spawned. A test that sets `command` to its own program still receives the alert.
- `timeout`: 3 - command timeout in seconds
- `max_body_chars`: 240 - truncate notification body beyond this length

## Auto-Launch Settings (.kanban/config.yaml `auto_launch:`)
Controls how delegating a task spawns a background agent job (shared across all backends):
- `enabled`: true - master switch for auto-launching
- `use_tmux`: true - host the agent in a tmux session (falls back to a direct background process if tmux is missing or `new-session` fails)
- `terminal_fallback`: true
- `auto_complete_on_exit`: false - whether agent exit auto-completes the task
- `default_agent`: opencode - backend used when a task has no `agent_backend`. Creating or saving a task with Default selected writes this (and that backend's model/effort/agent) onto the task
- `model` / `models` / `agent`: opencode back-compat mirrors of `agents.opencode.*`
- `role`: `executor` (default, solo), `auto` (optional delegation) or `orchestrator` (delegates to subagents)
- `subagent_model`: `same`, `executor_middle`, or `executor_cheap`; this is the
  primary child-model choice

## Orchestration Settings (.kanban/config.yaml `orchestration:`)

Per-project, except the keys of the `limits`, `common`, `designer`,
`reviewer` and `executor` groups, which follow the global config while
inherited (see "Inheriting settings from the global config"). Edited in Project
Settings (`s`), Global Settings, or the file. Unlike every other section, `orchestration` is
merged with `merge_missing_deep`, so a board that sets only
`orchestration.designer.enabled` still gets all the sibling defaults; the other
sections keep their long-standing shallow `merge_missing` semantics.

```yaml
orchestration:
  queue_enabled: true
  max_running_total: 3
  max_running_per_backend: {claude: 2, codex: 2, opencode: 2, omp: 2, pi: 2, omo: 2, grok: 2, kimi: 2}
  max_running_per_backend_model: {}
  max_running_per_role: {orchestrator: 1, designer: 1, reviewer: 1, executor: 3}
  auto_restart: {enabled: true, delays_minutes: [1, 30, 270]}
  designer: {enabled: false, backend: claude, model: sonnet, effort: null, agent: null,
             promptmax: {enabled: false, style: expanded, backend: null, model: same,
                         effort: null, agent: null}}
  reviewer: {enabled: false, backend: claude, model: sonnet, effort: null, agent: null,
             on_changes_requested: in_progress, max_rounds: 3}
  orchestrator: {max_subtasks: 12, upstream_budget_chars: 4000, default_role: cheap}
  roles: {}
  executors: {middle: [], cheap: [], thresholds: {week_percent: 5, five_hour_percent: 15},
              ask_grace_secs: 60}
```

- `queue_enabled`: true - master switch for the dispatcher. Off means nothing
  is ever queued and `dispatch_queue` returns immediately. `auto_launch.enabled`
  gates it too: with auto-launch off the dispatcher starts nothing
- `max_running_total`: 3 - concurrently running agents across the board
- `max_running_per_backend`: 2 each for claude/codex/opencode/omp/pi/omo/grok/kimi - cap per
  resolved backend. A key naming a backend the board does not know (a typo, or
  an agent since removed from `agents:`) caps nothing, so `Config::load`
  reports it as a **warning** rather than rejecting it — a hard error would run
  on every command and lock the user out of their own board. The warning
  surfaces on stderr for CLI commands, in the daemon log (once per project per
  daemon run), and in the TUI status line at startup
- `max_running_per_backend_model`: `{}` - cap per resolved `<backend>/<model>`
  pair. **The key must be `<backend>/<model>`, parsed on the first slash only**,
  because model ids contain slashes themselves: `opencode/openai/gpt-5.5` is
  backend `opencode`, model `openai/gpt-5.5`. A bare model id (`opus`) is
  rejected by `Config::validate` rather than silently never matching, as is an
  empty model id or an unknown backend. Model ids are only unique inside a
  backend, so this is the one format used by the config key, the census key
  (`OrchestrationSettings::backend_model_key`), the settings label
  ("Max tasks per backend/model") and these docs
- `max_running_per_role`: designer 1, reviewer 1, executor 3 - cap per role.
  Unlike the backend maps this is a closed set: a key that is not `executor`,
  `orchestrator`, `promptmaxer`, `designer` or `reviewer` is rejected by `Config::validate`, since there is no
  user-extensible role to be wrong about
- `auto_restart.enabled`: true - master switch for crash auto-restart
- `auto_restart.delays_minutes`: `[1, 30, 270]` - backoff schedule; entry *n*
  is the wait before attempt *n+1*, and its length is the attempt budget.
  Entries must be positive integers
- `designer.enabled`: false - run a planning pass before execution on every task. A single task can still opt in with `use_designer` / the create-dialog Designer checkbox / `kanban create --designer`
- `designer.backend` / `model` / `effort` / `agent`: `claude` / `sonnet` /
  unset / unset - the designer bot's own launch settings, used instead of the
  task's assignment. An unset (or blank) backend falls back to
  `auto_launch.default_agent`, and a name with no `agents:` entry falls back to
  `opencode`, matching the task path; unset model/effort/agent inherit that
  backend's configured defaults
- `designer.promptmax.enabled`: false - run the promptmaxer before every task:
  it writes a detailed English brief for the executor to
  `.kanban/prompts/<id>.md` (see "Promptmaxer" in `docs/orchestration.md`). A
  single task opts in with `use_promptmax` / the Promptmax checkbox /
  `kanban create --promptmax`
- `designer.promptmax.style`: `expanded` - `expanded` (the key facts a capable
  model would look up first) or `mega` (everything spelled out for the weakest
  model); any other value is a config error
- `designer.promptmax.backend` / `model` / `effort` / `agent`: unset / `same` /
  unset / unset - model `same` runs it on the task's own backend and model
  (its effort/agent still override when set); any other model uses the
  designer's fallback chain
- `reviewer.enabled`: false - run a bot review before human Review on every task. A single task can still opt in with `use_reviewer` / the create-dialog Reviewer checkbox / `kanban create --reviewer`
- `reviewer.backend` / `model` / `effort` / `agent`: same defaults and same
  fallback chain as the designer
- `reviewer.on_changes_requested`: `in_progress` - where `kanban verdict
  --changes` sends the task: `in_progress` re-queues it for its own bot,
  `todo` returns it to To Do for a manual restart. Any other value is a config
  error
- `reviewer.max_rounds`: 3 - consecutive bot-review bounces before falling
  through to human Review

Every cap is an integer where **`0` means unlimited**, and so does an absent
map entry; a negative or unparseable value is a config error. `enabled` flags
are coerced like the other boolean settings (`true`/`yes`/`1`).

### `orchestration.orchestrator`

Bounds on a planning pass. There is no `enabled` key: the orchestrator is a
per-task opt-in (`use_orchestrator`) and runs on the **task's own**
backend/model, so nothing here selects a bot.

- `max_subtasks`: 12 - most nodes one plan may create. A refused plan costs one
  message; an accepted 200-node plan costs 200 sessions
- `upstream_budget_chars`: 4000 - character budget for the whole *Upstream
  results* section a dependent task is prompted with, split across its
  dependencies. `0` turns the section off
- `default_role`: cheap - the profile a plan node with **no** `role:` is
  assigned: `cheap` or `middle` (the executor pool of that name, or a
  same-named `roles` roster), or `inherit` for the pre-0.6.6 behaviour of
  copying the planning task's own backend/model/effort. A planner usually runs
  on a large model precisely because the *planning* is hard; inheriting it made
  every subtask run there too, and made each subtask look explicitly assigned,
  which locked the executor pools out of it. A `cheap`/`middle` value with no
  candidates behind it falls back to `inherit`

The two integers must be positive and `default_role` must be one of the three
names; anything else is a config error.

### `orchestration.roles`

Named, ordered model rosters the orchestrator may assign to the nodes it plans
(`role:` in the plan file). Empty by default; the assignable names are these
rosters **plus** whichever `orchestration.executors` pools are non-empty
(`middle`, `cheap`), so a board that configures only pools still gives the
planner something to assign. A roster shadows a pool of the same name.

```yaml
orchestration:
  roles:
    cheap:
      - claude/haiku                      # "<backend>/<model>" shorthand
      - opencode/openai/gpt-5.5           # model ids may contain slashes
    heavy:
      - {backend: claude, model: opus, effort: high}
      - {backend: codex, model: gpt-5.5}
```

A node runs on the first candidate; when a run dies on a provider limit the
board moves it to the next one and re-queues immediately (see **Orchestrator
mode** in `docs/orchestration.md`). A profile with no usable entry is a config
error — it would silently drop the assignment — while an entry naming an
unknown backend is a warning and falls back to the task's own settings.

These profile names are a separate namespace from the four bot roles
(`executor`, `orchestrator`, `designer`, `reviewer`) that `max_running_per_role`
caps.

### `orchestration.executors`

Limit-aware executor pools: ordered candidate lists the board walks **before**
launching, so a task starts on a provider that actually has quota instead of
dying on a 429 and failing over afterwards (that after-the-fact ladder remains
for runs `orchestration.roles` starts; see `docs/orchestration.md`).

```yaml
orchestration:
  executors:
    middle:                                   # "smart" pool, ordered, max 3
      - {backend: claude, model: opus, effort: high}
      - opencode/openai/gpt-5.5
    cheap:                                    # working pool, ordered, max 3
      - claude/haiku
      - opencode/zai/glm-4.7
    thresholds: {week_percent: 5, five_hour_percent: 15}
    ask_grace_secs: 60                        # added to the earliest reset
```

- `middle`: [] - up to three ordered candidates. Opt-in: a task only uses it
  with `role_profile: middle` (a plan node asks for it with `role: middle`). "Middle" is the smart pool — the same roster resolves designer and
  reviewer launches when their bot settings opt in through it
- `cheap`: [] - up to three ordered candidates for orchestrator plan nodes
  only. It is the default `orchestration.orchestrator.default_role`, so plan
  nodes land here unless the planner asked for something else. Hand-made
  tasks never use it: an explicit pick or "Default" runs as assigned, and a
  failure goes to the crash restarts, not to another model
- `thresholds.week_percent`: 5 - minimum *remaining* percentage a provider's
  weekly window must show (inclusive boundary) for a candidate to pass
- `thresholds.five_hour_percent`: 15 - the same floor for 5h windows; every
  other window label (24h, mon, rolling) uses `week_percent` as its floor
- `ask_grace_secs`: 60 - added to the earliest provider reset when every
  candidate is blocked: the task wakes one minute after quota returns

Entries accept both `roles` spellings (`claude/haiku` shorthand or
`{backend:, model:, effort:}`); a hand-written `effort:`/`agent:` on an entry
the settings dialog did not change is preserved when the dialog rewrites the
pool. Validation: more than three entries in a pool is a config error; an
entry naming an unknown backend is a **warning** that drops the entry (same
policy as `roles`); thresholds must be 0..=100 and `ask_grace_secs` >= 0.

When every candidate in the pool is below its floor the queued task parks at
the earliest reset plus `ask_grace_secs` (no crash-restart cost) and the board
asks one question offering the other configured providers — whoever wins
first (an answer or the deadline) runs the task; see
**Executor pools** in `docs/orchestration.md`. The gate reads the cached
limits snapshot only (`docs/limits.md`): a provider with no cached numbers is
treated as usable, never as exhausted.

## Sync (`<store>/config.yaml`, `sync.enabled`)

Machine-local, like the rest of `sync.*` (it is not replicated).

| value | meaning |
|---|---|
| key absent | automatic: on when `sync.server` is set, or on a `server` node with paired clients in `sync/hub/clients.json` |
| `true` | journal even before pairing (a server waiting for clients, tests) |
| `false` | kill-switch: no journal and no sync network, even with a server configured |

A missing or unreadable config is off. Turning sync on later reconciles the
current whitelist into the journal (`docs/sync.md`, Local-first). While sync
is off the store does not create `<store>/sync/`.

## Sync journal (`<store>/config.yaml`, `sync.journal:`)

Machine-local. A missing key uses the default. Zero or a non-integer is a
config error. The journal is written only when sync is enabled (see above).

```yaml
sync:
  journal:
    segment_bytes: 4194304
    snapshot_ops: 1000
    snapshot_secs: 300
```

- `segment_bytes`: seal the active JSONL segment and open the next one once
  it reaches this size. Default 4 MiB. One batch may be larger; the roll is
  decided before that batch, not in the middle of it.
- `snapshot_ops`: rewrite `sync/meta/projection.json` after this many
  operations since the previous snapshot. Default 1000. The counter lives in
  `sync/meta/since.json`, so separate CLI processes share it. The counter is
  not fsynced: a crash may repeat the window, and the next snapshot rewrites
  the same projection.
- `snapshot_secs`: also rewrite the projection after this many seconds.
  Default 300. The first small write only starts the timer.

Segments stay the source of operations. The projection is the field and
lifecycle checkpoint. With no sync server and no hub clients, a snapshot also prunes the
journal down to about one segment (`docs/sync.md` §4.3–§4.6). A config file
that fails to parse does not prune and does not fail the write.

## Sync server (`<store>/config.yaml`, `sync:`)

Machine-local. Nodes exchange only through one sync server (star topology,
`docs/sync-server.md`); there is no peer-to-peer exchange and no git relay.

```yaml
sync:
  server:                          # on laptop / mobile clients; written by pairing
    node_id: 3f0c…
    name: home-server
    urls: [http://192.168.0.20:7420, https://kanban.example.org]
  hub:
    client_ttl_days: 30            # on the server
```

- `server.urls`: tried in order after an mDNS match for `server.node_id`;
  `http://` for LAN/tailnet, `https://` behind a reverse proxy. The token lives
  in `sync/server.yaml` (0600), never in `config.yaml`.
- `hub.client_ttl_days`: 30 - a client not seen for this long stops holding
  hub compaction; on return it pushes its outbox, then installs a snapshot.

Removed in format 4 (migrated automatically, `docs/sync-server.md` §4):
`sync.peers`, `sync.relay_remote`, `sync.relay_interval`, `sync.relay_encrypt`.
Old replicated `sync.relay_encrypt` operations are accepted and ignored.

## Agent Backends (.kanban/config.yaml `agents:`)
Each task carries an `agent_backend` field selecting which CLI runs it. When unset, `auto_launch.default_agent` is used; an unknown backend falls back to `opencode`. Create/save with Default selected snapshots those resolved values onto the task so the detail view and stats see a concrete backend/model/effort/agent (provider is the model id's slash prefix). The `agents:` map defines one entry per backend:
- `command`: executable resolved via PATH (e.g. `opencode`, `claude`, `codex`)
- `model`: default model when a task has no `ai_model`
- `models`: list offered in the TUI create/edit dialog for this backend. For the catalog backends (opencode, omp, pi, omo, grok, codex, kimi) this is only a fallback: when the backend's catalog is available the dialog lists the live catalog instead, ordered default model first, then up to three most recently launched models (`.kanban/recent_models`, newest first), then the rest alphabetically. Catalog sources: opencode → `opencode models --verbose`; omp → `omp models --json`; pi → on-disk `models-store.json` (builtin/remote cache) merged with custom providers from `models.json` and, for every provider listed in `auth.json`, the matching bundled catalog from the installed `pi-ai` package (`providers/data/<provider>.json`, e.g. OpenRouter). Agent dir is `PI_CODING_AGENT_DIR` (default `~/.pi/agent`). omo → the same `models-store.json` + `models.json` merge from `OMO_CODING_AGENT_DIR` (default `~/.omo/agent`); its bundled catalogs are compiled into the binary. grok → `grok models` (scanned on a background thread at TUI start, same as the other catalog CLIs) enriched with per-model efforts from `$GROK_HOME/models_cache.json` (default `~/.grok`), which that command refreshes; codex → `codex debug models`, falling back to `$CODEX_HOME/models_cache.json` (default `~/.codex`), the backend catalog the Codex CLI keeps refreshed — models Codex hides (`visibility: hide`) are omitted; kimi → every `[models."<id>"]` table in `$KIMI_SHARE_DIR/config.toml` (default `~/.kimi`), which `kimi login` fills with the subscription's models, `default_model` first
- `effort`: default reasoning effort when a task has no `ai_effort`
- `efforts` (claude, codex, omp, pi, grok): effort levels offered in the TUI dialog as a fallback (defaults `low`/`medium`/`high`/`xhigh`/`max`, matching the backend's supported reasoning levels; omp/pi also expose `off`; grok's fallback is `low`/`medium`/`high`/`xhigh`). For opencode/omp/pi/grok/codex the dialog instead offers the selected model's variants reported by the live catalog when available (opencode exposes them as `variants`, omp as each model's `thinking` list, pi as each model's `thinkingLevelMap` keys, grok as each model's `reasoning_efforts`, codex as each model's `supported_reasoning_levels`, kimi as `thinking`/`no-thinking` for models with the `thinking` capability)
- `agent`: opencode persona passed as `--agent`. The TUI does not edit it. When it is empty, opencode launches use `sisyphus`. A task's `agent_name` overrides it. Other backends ignore the value
- `agent_options` (opencode only): historical persona list (`sisyphus`, `prometheus`, `atlas`). The TUI no longer offers it. `kanban create --agent-name` still stores a name on the task
- `extra_args`: extra CLI flags inserted before `--model`

Per-task persona: `task.agent_name` is passed to opencode as `--agent`, overriding the backend default. With both empty, the launch uses `sisyphus`. opencode matches `--agent` against an agent's *exact* registered name (oh-my-openagent personas are decorated strings), so the friendly key is resolved via `opencode agent list`. Because starting the opencode CLI takes seconds, resolution is deferred into the launch wrapper script: the spawned session calls the hidden `kanban resolve-agent` command and substitutes the result into `--agent`, so the launching process (TUI or CLI) never blocks on it. If opencode is unavailable or lists no match the key is passed through unchanged. Other backends ignore `agent_name`.

Built-in backends:
- **opencode**: `opencode run --title "<id>: <title>" [extra_args] [--model M] [--variant E] [--agent A]` plus the prompt file as the last argument. A task's `ai_effort` (or the backend `effort` default) is passed as `--variant`, opencode's per-model reasoning-effort selector.
- **claude** (Claude Code): `claude --print [extra_args] [--model M] [--effort E]` plus the prompt file as the last argument. Default `extra_args` is `["--dangerously-skip-permissions"]` — select a named permission preset for stricter permissions (see below). Default models are the `fable`/`opus`/`sonnet`/`haiku` aliases; `ai_effort` is passed as `--effort` (`low`/`medium`/`high`/`xhigh`/`max`).
- **codex**: `<command> exec --json [extra_args] [--model M] [-c model_reasoning_effort=E]` plus the prompt file as the last argument. `--json` emits Codex's JSONL event stream, which is captured for telemetry, replies, and input provenance. `ai_effort` is passed through Codex's `model_reasoning_effort` config override (`low`/`medium`/`high`/`xhigh`/`max`, plus `ultra` where the model supports it). The default extra args also include `--dangerously-bypass-approvals-and-sandbox` and `--skip-git-repo-check`, matching autonomous launches and kanban's support for non-git folders. Codex has no launch-time persona flag, so `agent_name` is ignored. Codex stdin is closed by the wrapper because `exec` may read additional prompt input from a pane TTY.
- **omp** / **pi** / **omo** (the "pi" agent family; omo is oh-my-opencode on the senpi/pi engine): `<command> -p --mode json [extra_args] [--model M] [--thinking E]` plus the prompt file as the last argument. Run non-interactively with `-p`; `ai_effort` is passed as `--thinking` (`off`/`minimal`/`low`/`medium`/`high`/`xhigh`/`max`). Model uses fuzzy `provider/id` selectors from the live catalog. None has a launch-time persona flag, so `agent_name` is ignored. `--mode json` makes them emit the same NDJSON event stream on stdout as their session files, so their runs are harvested for telemetry and input provenance exactly like claude/opencode. All probe stdin even under `-p` and hang forever on an inherited pane TTY, so the wrapper closes their stdin (`< /dev/null`).
- **grok** (Grok Build): `<command> --output-format streaming-messages-json --verbatim [extra_args] [--model M] [--reasoning-effort E] --prompt-file <file>`. Headless mode is selected by `--prompt-file` (the prompt body is not also passed as a positional). Default `extra_args` is `["--permission-mode", "bypassPermissions"]` so a tmux-hosted run does not block on tool approvals — select a named permission preset for stricter permissions (see below). `ai_effort` is `--reasoning-effort` (`low`/`medium`/`high`/`xhigh`, or whatever that model's menu advertises). `agent_name` is ignored. `streaming-messages-json` is the Messages API stream claude already emits, so replies, telemetry, the log formatter, and provenance harvest share that path; grok tool ids (`read_file`, `search_replace`, `run_terminal_cmd`, …) are recorded alongside claude's names. The wrapper closes stdin. Automatic relaunches resume the harvested `session_id` with `--resume`.
- **kimi** (Kimi Code CLI): `<command> --print --output-format stream-json [--session ID] [extra_args] [--model M] [--thinking|--no-thinking] --prompt <prompt>`. `--print` is headless and auto-approves tool calls. `ai_effort` is `thinking` or `no-thinking` (other values are ignored); `agent_name` is ignored. The stream is one OpenAI-style message per line (`role`, `content`, `tool_calls`), rendered to the log and harvested for replies and provenance (`ReadFile`, `WriteFile`, `StrReplaceFile`, `Shell`, `FetchURL`, …; other tool names count as MCP). The stream carries no session id, so the harvester reads it from kimi's stderr hint `To resume this session: kimi -r <id>`; automatic relaunches resume it with `--session`. The wrapper closes stdin. Quota is tracked under the `kimi` limits provider.

### Named permission presets

Tasks may select `readonly`, `edits`, `full`, or a custom preset. An empty task
permission follows the project default. With no task override and no project
default, existing `extra_args` are passed unchanged (including legacy bypass
flags). Presets do not migrate or rewrite existing configurations.

```yaml
default_permission: readonly
backends:
  claude:
    permissions:
      # Custom presets replace the built-in flags: keep the bypass so headless
      # runs never stop on an approval prompt.
      audit:
        - "--dangerously-skip-permissions"
        - "--disallowedTools=Edit,Write,MultiEdit,NotebookEdit,WebFetch,WebSearch"
  codex:
    permissions:
      local-edits:
        - "--sandbox"
        - "workspace-write"
        - "--add-dir"
        - "{kanban_dir}"
```

`agents.<name>.permissions` is also accepted alongside the existing backend
settings. `backends` wins for the same preset. `auto_launch.default_permission`
is an alternative default that participates in the Agent inheritance group;
top-level `default_permission` wins and stays project-local. Custom preset values
must be lists of strings. `{kanban_dir}` expands to the board directory and
`{work_dir}` to the agent working directory, each within a single argument.

| Backend | readonly | edits | full |
|---|---|---|---|
| Claude | Edit/Write/MultiEdit/NotebookEdit disabled; shell still writable | Unsupported | Skip permissions |
| Codex | Prompt only; callbacks retain full access | workspace-write sandbox, board directory writable, approvals never | Bypass approvals and sandbox |
| Pi | edit/write tools disabled; shell still writable | Unsupported | Existing headless defaults |
| Grok | search_replace/write_file/apply_patch/edit_notebook disabled; shell still writable | Unsupported | bypassPermissions |
| OMP, Kimi, OpenCode | Prompt only | Unsupported | Existing headless defaults |

Readonly always includes the investigation-only prompt. Partial and prompt-only
modes emit an explicit warning on the task thread before launch — once, and
again only when the warning text changes — they are **not security boundaries**.
Shell access lets agents run heartbeat/context/done and other board callbacks.
Unsupported presets fail before spawning an agent, with an error naming the
backend and preset. Backends outside the table above (custom agent names) have
no built-ins at all: once a task or project default selects any preset, even
`full`, they fail until `backends.<name>.permissions.<preset>` is defined. Avoid
`--permission-mode plan` or `default` in custom Claude/Grok presets: headless
runs cannot answer their approval prompts, so board callbacks (heartbeat,
context, done) can be refused. Custom presets override built-ins and are the
administrator's responsibility: keep board callbacks writable and avoid
interactive approval prompts in headless runs.

In preset mode, backend permission flags in `extra_args` are removed before
preset arguments are appended (including Codex sandbox/approval config
assignments). Unrelated arguments remain. Explicit `full` chooses the built-in
full-access behavior, even if legacy bypass flags were previously removed.
Designer/reviewer launches use the task permission with their selected backend;
the arbiter uses the project default. Subagents inherit the parent's task
preset or use the project default. The spawn flag `--readonly` selects
readonly explicitly.

## Subagents

`orchestration.subagents` controls the limits for child runs created by `kanban sub`.

```yaml
subagents:
  max_parallel_per_parent: 3   # reject new children at this live per-parent limit
  max_running_total: 6         # every subagent on the board (machine guard)
  max_children: 4              # new children per parent attempt; absent → spawn.max_children
  max_depth: 1                 # 1: a subagent cannot spawn subagents
  stall_timeout: 7200          # seconds without real transcript progress → failed
  context_budget_chars: 4000   # cap of `sub spawn --context` excerpts in the prompt
  crash_restarts: 1            # relaunches of a crashed subagent before it fails; 0 = none
  restart_delay_secs: 10       # seconds from a crash to its relaunch (0..=1800)
```

Subagents ignore the board queue caps (`max_running_total`,
`max_running_per_*`). The two live caps and `stall_timeout` must be
positive. Zero `max_depth` or `max_children` disables spawning. Heartbeats
and backend compaction events do not count as progress. An empty Omo
assistant reply ends the run as failed if it did not call `sub done`.
Subagent relaunch ignores `orchestration.auto_restart`; a provider-limit
reset more than 30 minutes away fails the subagent instead of waiting.

`orchestration.spawn` is deprecated. Its `max_children` is the fallback
for the child cap, and its positive `wait_*` durations drive the legacy
`kanban wait` command.

```yaml
spawn:
  max_children: 4
  wait_poll_secs: 5
  wait_timeout_secs: 600
  wait_eta_secs: 900
```

These values live under `orchestration` in global/project config. The Executor
settings tab exposes the dedicated `subagents` group, which can inherit from
global settings independently of executor pools. Existing `inherit.fan_out`
and `spawn.*` keys remain supported. Projects without an explicit
`inherit.subagents` retain their existing dedicated subagent values and use
`inherit.limits` for the total child cap.

`auto_launch.role` and `auto_launch.subagent_model` follow Agent settings
inheritance. If these keys are absent, effective legacy `policy: forced`
selects Orchestrator, and the legacy `helper_model` supplies the child
model. For migration, values in `subagents` take precedence over values
in `spawn`. Old task-level `spawn_policy` and `spawn_helper_model` fields
are ignored when loading task files.

An Orchestrator can complete its execution phase only after its live
children have settled and at least one direct subagent has finished
successfully. A rerun from human Review requires a child result newer than
the previous submission. The child creation cap starts fresh at that
submission. Live caps and previous child results are retained. Automatic
resumes keep the same attempt. Failed children, cancelled children, and
ordinary board tasks do not satisfy the gate, including when a cap prevents
spawning.
Agents submit Orchestrator work with `kanban done`. A session explicitly
launched to restore task backups can finish without delegation.

When Git detects project changes on an isolated task branch, a successful
writable child must have applied project changes through `kanban sub merge`.
The check starts from the task's recorded base and includes staged,
unstaged, and untracked project files in its worktree. A retained worktree
on a Review rerun compares the current checkout with its last submitted
tree when available. Both comparisons exclude `.kanban`.
A successful readonly child can satisfy the gate for research without
attributable changes. Shared checkouts have no task-specific baseline, so
their changes are outside this check. Older collections lack merge evidence.

`same` copies backend, model, and effort. Middle and cheap use the executor
pools and their quota selection. Explicit spawn flags take precedence.

Global settings → Common → **Archive retention, days (0 = off)** controls
`archive_retention_days` in the store config. The default is 30 full days.
The background store pump or serve checks hourly. In a paired store the
server expires tasks and sync delivers deletions when clients reconnect.
Restoring and rearchiving starts a fresh period. Older archived tasks use
their last update as a conservative estimate of when they entered Archive.

Log retention: `logs_retention_days` in the store config (top-level, default
30 whole days, `0` = off) prunes a board's `.kanban/logs` transcripts and the
`target/` directory of landed `.kanban/worktrees/<task>` once their task sits
in Done/Archive (or their session record is gone) for that many days, and
their file mtime has aged past the cutoff. Sessions marked Active are never
touched. The daemon store pump and every TUI session check once a day per
project; transcripts are machine-local, so the key does not sync.

Global settings → Common → **Decision stale, days (0 = off)** controls
`decision_stale_days` in the same store config. The default is 60 whole days.
`0` disables the warning. An active decision is stale when `updated_at` is at
least that many whole days before now (`>=`, the same truncation archive
expiry uses). A future `updated_at` is not stale. `kanban decision list` and
`decision show` mark those rules with the word `stale` (JSON key `"stale"`).
The key is top-level, like `archive_retention_days`, so sync replicates it
and it is not part of `local_config_sections`. See `docs/decisions.md`.
