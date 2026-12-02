# kanban4ai 0.8.31

Notes are from the reviewed diff since 0.8.30. There were no `.changes/` logs.

- **Dialogs stay inside the TUI stack budget.** Modal state is moved by value through the TUI. Its text fields and agent pickers are now heap-allocated, and a test refuses a `ModalState` larger than 4096 bytes. Inline fields of that size overflowed the 2 MiB debug-test stack (TASK-605/606).

Board files stay loadable by 0.8.30. No new task fields, config keys, or command output changes. Store format is still 5. Sync protocol is still 3. Journal records are unchanged.

# kanban4ai 0.8.30

Notes are from the reviewed diff since 0.8.29. There were no `.changes/` logs.

- **The projects list opens on the project just exited.** Leaving a board with `P`, `←` from To Do, or `Esc` (when `tui.escape_to_projects` is on) puts the list cursor on that project, so `Enter` reopens it. A project hidden from the list, and a fresh entry with no board behind the list, starts on the first row. The background scan keeps the cursor pinned by project id.

- **The per-parent subagent cap is a setting, and the default is 4.** Global and project Common settings include **Maximum subagents per parent** (`subagents.max_children`). **Inherit limits from global** copies that value with the other limit keys. A project file that sets only `spawn.max_children` keeps that number when `subagents.max_children` is absent. New and omitted configs use 4; a file that already sets the key keeps its value (the previous default was 5).

- **Unseen review clears when the completion has been read.** Opening a task still drops the yellow card border and `●`. Reaching the bottom of a completed task's thread — Review or Done, with a completion stamp — does the same, including a completion that arrives while the thread is already open. Arrows, PgUp/PgDn, the wheel, or End count; the Diff tab does not. A question parked in Review is not a completion, so scrolling its thread leaves the marker.

- **The limits row no longer prints a data age.** Stale provider numbers stay on the row without a suffix such as `(7d old)`. `kanban limits` still shows observation age. How windows are fetched and merged is unchanged.

Board files stay loadable by 0.8.29. No new task fields. `review_unseen` is still omitted while false. `max_children` already existed; 0.8.29 reads an explicit value, and a file that omits it is filled with 4 here and with 5 there. Store format is still 5. Sync protocol is still 3. Journal records are unchanged.

# kanban4ai 0.8.29

Notes are from the reviewed diff since 0.8.28. There were no `.changes/` logs.

- **Plain `←` in the To Do column opens the projects list.** On the board, pressing the unmodified left arrow while the To Do column is focused switches to the projects screen, the same as `P`. Every other column keeps moving column focus, and `BackTab` and `Alt+←` never leave the board. The To Do column is matched by its id, not by position, so a custom column layout keeps the behavior.

- **`→` on the projects list opens the selected project's board.** The same as `Enter`: the highlighted project's board opens. On the pinned `Create project for <cwd>` row it does nothing — only `Enter` or `n` create a project.

Board files stay loadable by 0.8.28. This is a TUI key-handling change only: no new task fields, no config keys, no command output changes. Store format is still 5. Sync protocol is still 3. Journal records are unchanged.

# kanban4ai 0.8.28

Notes are from the reviewed diff since 0.8.27. There were no `.changes/` logs.

- **Archived tasks expire after a retention period.** Global settings → Common → **Archive retention, days (0 = off)** sets `archive_retention_days` in the store config. The default is 30 full days. The store pump and `serve` check once an hour. A task in Archive is deleted, with its thread, context, backups, logs, and sessions, once `archived_at` is at least that many days old. A task archived before this version has no `archived_at`, so the check uses `updated_at`. Restoring a task and archiving it again starts a new period. `0` turns expiry off. A paired client does not expire tasks itself (`sync/server.yaml` is present): the server does, and sync delivers the deletions, including the thread file, when the client reconnects. The retention value replicates with the store config.
- **`kanban fail` parks a run that must not be worked around.** `kanban fail <id> <reason> [--session <id>]` records `run_failure: AGENT_FAILED` and the reason on the thread. When that session exits, the task is crashed instead of auto-resumed: a board task gets a stranded alert, and a subagent is marked failed. The next launch clears the code. Interactive prompts tell the agent to ask when a required tool, access, or service fails. Silence mode tells it to run `fail` and then end the reply. A regular file at the resolved store path is a retired-store marker: commands fail with the note in that file instead of an I/O error.

Board files stay loadable by 0.8.27. `archived_at` is omitted while unset. 0.8.27 ignores that unknown task field and drops it if it rewrites the file, so a task it archives is dated from `updated_at` once this version runs. `archive_retention_days` is a new store-config key; 0.8.27 keeps unknown config keys and does not expire tasks. Store format is still 5. Sync protocol is still 3. Journal records are unchanged. Expiry is an ordinary task deletion, and this version also removes a thread file whose sync record is marked deleted.

# kanban4ai 0.8.27

Notes are from the reviewed diff since 0.8.26. There were no `.changes/` logs.

- **omo is a backend.** oh-my-opencode on the senpi/pi engine joins the pi family. `kanban create --backend omo` launches `omo -p --mode json`, passes effort as `--thinking`, and resumes a captured conversation with `omo --session <id>`. Stdin is closed, the same as pi and omp. Readonly adds `--exclude-tools edit,write`, the same partial file-edit gate as pi. The model list is `models-store.json` merged with `models.json` under `OMO_CODING_AGENT_DIR` (default `~/.omo/agent`); bundled catalogs are compiled into the `omo` binary. Telemetry, replies, provenance, and subscription limits reuse the pi-family parsers. The default config adds an `omo` agent and a per-backend cap of 2.

Board files stay loadable by 0.8.26. No new task fields. Loading a board fills in `agents.omo` and `orchestration.max_running_per_backend.omo` when they are missing. 0.8.26 keeps an extra agent entry and reports an unknown backend cap as a warning rather than refusing the file. A task whose backend is `omo` does not get the pi-family launch flags on 0.8.26. Store format is still 5. Sync protocol is still 3. Journal records are unchanged.

# kanban4ai 0.8.26

Notes are from the reviewed diff since 0.8.25. There were no `.changes/` logs.

- **Task diffs include files and git checkouts outside the project.** `kanban track <id> <path>...` records an outside file's original under `.kanban/external/<id>/` (a missing path counts as a new file) or a git checkout's `HEAD`. Tracking a path again keeps that first record. A folder that is not inside a git checkout is refused; track its files one by one. The live Diff tab and the review snapshot written by `kanban done` append those changes under absolute paths. When the project itself has no changes, the source label is **tracked outside files**. A checkout's diff includes later commits, uncommitted edits, and untracked files. Executor prompts tell the agent to track a path before changing it.

Board files stay loadable by 0.8.25. The records are new local files under `.kanban/external/`; 0.8.25 does not read them. A review snapshot written by this version can include those absolute-path hunks, and 0.8.25 still shows that saved patch. No new task fields. Project `config.yaml`, the store format (5), the sync protocol (3), and journal records are unchanged.

# kanban4ai 0.8.25

Notes are from the reviewed diff since 0.8.24. There were no `.changes/` logs.

- **The Diff tab keeps the patch the executor submitted.** When an agent finishes with `kanban done`, the board writes that patch to `.kanban/diffs/<id>-<created>.patch`. Review, Done, Archive, and a bot-review phase read this review snapshot, so later edits and worktree cleanup do not change what the review shows. Submitting again replaces that file. A worktree capture includes untracked files and does not stage them. A task already in review before this version, or one with no saved file, still uses the first live source: the worktree against its base, the branch against its base, the landing commit, or backups against the current files.

Board files stay loadable by 0.8.24. The snapshot is a new local file under `.kanban/diffs/`; 0.8.24 does not read it. No new task fields. Project `config.yaml`, the store format (5), the sync protocol (3), and journal records are unchanged.

# kanban4ai 0.8.24

Notes are from the reviewed diff since 0.8.23. There were no `.changes/` logs.

- **`kanban edit` can change bot opt-ins.** `kanban edit <id> [--permission PRESET] [--designer on|off] [--promptmax on|off] [--reviewer on|off]` changes an existing task's permission preset or its designer, promptmaxer, and reviewer opt-ins. At least one option is required. `off` drops that opt-in so the board setting decides; it cannot turn a board-wide bot off for one task.
- **A plan node can opt into the promptmaxer.** `promptmax: true` on a plan node sets `use_promptmax` on the task `kanban plan` creates, the same way `designer` and `reviewer` already do. The orchestrator prompt documents the key.

Board files stay loadable by 0.8.23. No new task fields: `use_promptmax` already exists. A plan file may include `promptmax`; 0.8.23 ignores that unknown key and does not opt the node in. Project `config.yaml`, the store format (5), the sync protocol (3), and journal records are unchanged.

# kanban4ai 0.8.23

Notes are from the reviewed diff since 0.8.22. There were no `.changes/` logs.

- **The Diff tab is a file list plus the selected file.** The list takes 25–55% of the panel, sized to the longest `path +a −r` row and at least 18 columns; long paths are cut from the left. The right pane shows that file's hunks. Left/Right, Enter, or a click moves between the panes. Up/Down selects a file or scrolls lines (Shift ×3, Ctrl ×10). The wheel follows the pane under the pointer, and PgUp/PgDn/Home/End act on the focused pane. Ctrl+O still opens the selected file's folder.
- **A task can open on the Diff tab.** `tui.detail_tab` is `thread` (default) or `diff` (Settings → Common, **Task screen**). The `detail_tab` inherit group follows the global value unless the project unticks it. With `diff`, the detail switches to Diff once that task's diff arrives and has changes; a task with no changes stays on the thread.
- **An optional promptmaxer runs before the designer and the executor.** It runs when `orchestration.designer.promptmax.enabled` is on, or when the task has `use_promptmax` (`kanban create --promptmax`, the task form's Promptmax checkbox, or `use_promptmax` on the HTTP task API). The phase is `promptmax`. The promptmaxer writes an English brief to `.kanban/prompts/<id>.md`, and `kanban done` is refused while that file is empty. The designer or the executor then receives the brief. Style is `expanded` (default) or `mega`. Model `same` uses the task's own backend and model. The Designer settings tab holds the toggle, the Mega checkbox, and the launcher. A card shows `✍ brief` while a promptmax pass is pending or running.

Board files that are not in the `promptmax` phase stay loadable by 0.8.22. `use_promptmax` and `promptmaxed` are omitted while false; 0.8.22 ignores those unknown fields and drops them if it rewrites the file. `run_phase: promptmax` does not parse on 0.8.22, and a journal run whose phase is `promptmaxer` is rejected there as an invalid run descriptor, which can stall sync until that peer is updated. Project `config.yaml` may gain `tui.detail_tab` and `orchestration.designer.promptmax`; 0.8.22 keeps unknown keys and does not apply them. Store format is still 5. Sync protocol is still 3.

# kanban4ai 0.8.22

Notes are from the reviewed diff since 0.8.21. There were no `.changes/` logs.

- **Ctrl+O on the Diff tab opens the selected file's folder.** It uses the same file-manager opener as the projects list and a task's pinned result. A worktree diff opens the worktree's copy; any other diff opens the work folder's copy. A deleted file, or a file that is not on disk yet, opens the nearest folder that still exists. The Diff status line includes `Ctrl+O folder`.

Board files stay loadable by 0.8.21. Project `config.yaml`, the store format (5), the sync protocol (3), and journal records are unchanged.

# kanban4ai 0.8.21

Notes are from the reviewed diff since 0.8.20. There were no `.changes/` logs.

- **Alt+←/→ switch the detail's Thread │ Diff tabs.** From any panel, Alt+→ opens the Diff tab and focuses the lower panel; Alt+← returns to Thread. The same arrow again does not toggle. Clicking a tab label still switches. The `g` binding is gone. The tab-strip hint is `M-←→`, and the compact header's file count ends in `M-→`.
- **Those chords no longer delete a word in the detail.** The detail always owns Alt+←/→ for the tabs, so word deletion in its text panels stays on Alt+Backspace and Alt+Delete. Dialog text fields still delete a word with Alt+←/→ where no tabs own the chord.

Board files stay loadable by 0.8.20. Project `config.yaml`, the store format (5), the sync protocol (3), and journal records are unchanged.

# kanban4ai 0.8.20

Notes are from the reviewed diff since 0.8.19. There were no `.changes/` logs.

- **The task detail header collapses.** It starts as two rows — `TASK-N title │ status · phase │ badges` and `▶ time · runs │ tokens · cache · ≈eq │ Δ +a −r · n files │ backend/model` — with the Analytics panel folded into the second row. Alarm lines (blocked, waiting, crash, integration conflict) always show. `z` (`Alt+z` while a text panel takes letters) or a click on the header expands the full Task block plus Analytics. The choice is saved per board as `tui.detail_header_expanded`. A detail area under 24 rows stays collapsed.
- **Detail has a Thread | Diff tab.** `g`, or a click on a tab label in the border title, switches the lower panel. The Diff tab lists every changed file with its `+/−` counts; `↑/↓` select a file, `Enter` or a click expands or collapses its hunks, and PgUp/PgDn/wheel/Home/End scroll. The source is the first that applies: the worktree against its base commit (uncommitted edits included), the branch against its base, the `kanban: land TASK-N` commit, or a non-isolated run's backups against the current files. The tick worker recomputes the diff while that detail is open, at most every 5 seconds, off the render path.

Board files stay loadable by 0.8.19. Project `config.yaml` may gain `tui.detail_header_expanded`; 0.8.19 keeps unknown `tui` keys and does not apply them. Store format is still 5. Sync protocol is still 3. Journal records are unchanged.

# kanban4ai 0.8.19

Notes are from the reviewed diff since 0.8.18. There were no `.changes/` logs.

- **Subagents run inside the parent.** `kanban sub spawn` starts a child of the current executor (`kanban spawn` stays a deprecated alias). The child is a task file with `kind: subagent` and `sub_state` (`queued`, `running`, `done`, `failed`, `cancelled`), and it is not a board card: it stays out of columns, `kanban list` (unless `--all`, which nests it under the parent), bulk moves, Review, bot review, and landing. It never takes a board-queue slot. Caps are `orchestration.subagents` (`max_parallel_per_parent` 3, `max_running_total` 6, `max_children`, `max_depth` 1, `stall_timeout` 7200s, `context_budget_chars` 4000); further children wait FIFO on that parent. Unless `--readonly`, the worktree is seeded from the parent's tree, uncommitted edits included. `sub done --summary` is required and leaves the branch in place. The parent reads `sub output` (summary, diffstat, changed files), then `sub merge` into its own worktree or `sub discard`. `sub send` reruns a finished child; `sub cancel` kills it. `sub wait` declares a deadline-less wait (`wait_trigger: subagents`, exit 3) and the parent is relaunched once when every target is terminal, without spending `auto_resumes`. Leaving In Progress cancels live children; `kanban done` is refused while any are live unless `--cancel-subagents`. The child prompt is short and does not include the project instructions: only `instructions/subagent.md` (Project Settings → Prompt) and excerpts passed with `sub spawn --context`. The parent's card shows a subagent badge, its detail view has a Subagents section (thread, cancel, merge, discard), and Sessions nests child sessions under the parent. Stats fold the children's time and tokens into the parent.
- **Yolo's 24h window stacks under its 1h window.** The limits row draws each provider's shortest window on the upper line and longer windows below, so yolo reads as a column the way claude's 5h/7d does.

Board files stay loadable by 0.8.18. New task keys (`kind`, `sub_state`, `sub_reason`, `seed_commit`, `sub_summary`, `sub_context`, `sub_collected`) and session `wait_trigger` are omitted while unset; 0.8.18 ignores unknown task and session fields. A subagent file still carries `status: in_progress` or `done`, so an older reader can show it as an ordinary card. Project `config.yaml` may gain `orchestration.subagents`; 0.8.18 leaves unknown config keys in place and does not apply them. Store format is still 5. Sync protocol is still 3. Journal records are unchanged. A trigger wait (no `wait_until`) is classified as waiting in this version's sync run projection; 0.8.18 classified a session as waiting only when `wait_until` was set.

# kanban4ai 0.8.18

Notes are from the reviewed diff since 0.8.17. There were no `.changes/` logs.

- **Named permission presets.** A task can select `readonly`, `edits`, `full`, or a custom preset (`kanban create` / `kanban edit --permission`; `--readonly` remains an alias of `--permission readonly`). An empty task permission follows the project `default_permission`. Presets replace the backend's permission flags at launch (Claude, Codex, Pi, Grok, and prompt-only modes for OMP, Kimi, and OpenCode). Custom presets live under `backends.<name>.permissions` or `agents.<name>.permissions`. The task form's Permission selector replaces the Readonly checkbox. Readonly still serializes as `readonly: true`. Partial and prompt-only modes warn on the task thread and are not a security boundary: shell access can still run board commands. An unsupported preset fails before the agent is spawned.
- **Agents can fan out helpers.** `kanban spawn` creates a helper task from the parent's active executor session, `kanban wait` polls until those tasks are terminal (exit 0/2/3/4; a timeout or a full queue declares waiting and releases the parent's slot), and `kanban output` returns the same bounded digest dependency prompts use. `orchestration.spawn` sets policy (`allowed`, `forbidden`, `forced`), helper model (`same`, `executor_middle`, `executor_cheap`), depth, child cap, and wait timings, with task overrides and a `fan_out` inheritance group. `forced` requires a helper only when one can actually be spawned, and spawned helpers stay `allowed`, so a forced policy cannot deadlock `kanban done` or chain forever. With the queue off, helpers start directly instead of staying queued. Spawn notes are board notes, not agent context.
- **Yolo-Auto limits.** The limits row and `kanban limits` add a `yolo` provider (1h and 24h windows) for pi's `yolo-auto` plan. Quota is read from `x-yolo-pressure-*` headers of a one-token probe, at most every 15 minutes unless a window has rolled over, or immediately on a click or `--refresh`. The key is `$YOLO_AUTO_API_KEY` or pi's `models.json`. Unticking yolo on the Global Settings Limits tab stops the probe. The 1h window uses the five-hour executor threshold.

Board files stay loadable by 0.8.17. New task keys (`permission` for any preset other than readonly, `spawned`, `spawn_policy`, `spawn_helper_model`) and session `wait_for` are omitted while unset; 0.8.17 ignores them and drops them if it rewrites the file. A non-readonly preset is therefore invisible to 0.8.17, which still honors `readonly: true`. Project `config.yaml` may gain `default_permission`, backend `permissions`, and `orchestration.spawn` / `inherit.fan_out`; 0.8.17 leaves unknown config keys in place and does not apply them. Store format is still 5. Sync protocol is still 3. Journal records are unchanged.

# kanban4ai 0.8.17

Notes are from the reviewed diff since 0.8.16. There were no `.changes/` logs.

- **Backends can be hidden from every picker.** Global Settings gains a
  checkbox per backend on its Backends tab (`Space` toggles the focused
  row). Unticked names are stored in `tui.hidden_backends`; ticking every
  row and saving drops the key. Backend pickers in the task form, settings,
  and executor-pool slots leave hidden names out, but a picker still lists a
  hidden backend its current value already names (a task, role, default
  agent, or pool picked it before it was hidden), and launch resolution
  ignores the list. This is display only.
- **The maintainer update and release skills are one.**
  `.agents/skills/update-app` now covers the whole release-everywhere
  pipeline — canonical Git/GitHub, both stable AUR packages, this laptop,
  and the kanban-server sync node — and picks the next version itself
  (patch bump by default, correcting same-or-skipped patch requests).
  `.agents/skills/release-app` and its `.claude/skills` link are removed;
  `docs/releasing.md` describes the merged flow.

Board files, project `config.yaml`, journal records, and the sync protocol
(3) stay readable by 0.8.16. Store format is still 5. Global `tui` is
machine-local and a free-form map, so `hidden_backends` is not replicated
and an older install ignores it. Nothing new is written that an older peer
has to understand.

# kanban4ai 0.8.16

Notes are from the reviewed diff since 0.8.15. There were no `.changes/` logs.

- **Providers can be hidden from the limits row.** Global Settings gains a
  Limits tab: one checkbox per provider (`claude`, `codex`, `grok`, `zai`,
  `synthetic`, `kimi`), ticked means shown. Unticked names are stored in
  `tui.hidden_limits`. The limits row above the status bar leaves them out,
  and hiding every configured provider removes the row. Ticking every row
  and saving drops the key. This is display only: limits are still fetched,
  `kanban limits` prints every provider, and executor threshold routing is
  unchanged.

Board files, project `config.yaml`, journal records, and the sync protocol
(3) stay readable by 0.8.15. Store format is still 5. Global `tui` is
machine-local and a free-form map, so `hidden_limits` is not replicated and
an older install ignores it. Nothing new is written that an older peer has
to understand.

# kanban4ai 0.8.15

Notes are from the reviewed diff since 0.8.14. There were no `.changes/` logs.

- **The Projects screen has its own theme.** Global Settings gains Theme and
  Hyprland fields (`tui.projects_theme`, default `dark`, and
  `tui.projects_follow_hyprland_theme`, default false). They color the
  projects list and everything opened from it (Global Settings, trash, stats,
  dialogs). `Ctrl+T` on the Projects screen cycles and saves that theme; while
  Hyprland follow is on it does nothing and says to untick the checkbox in
  global settings. Boards keep their own per-project theme and Hyprland follow.

Board files, `config.yaml`, journal records, and the sync protocol (3) stay
readable by 0.8.14. Store format is still 5. Global `tui` is machine-local
and a free-form map, so these keys are not replicated and an older install
ignores them. Nothing new is written that an older peer has to understand.

# kanban4ai 0.8.14

Notes are from the reviewed diff since 0.8.13. There were no `.changes/` logs.

- **Project settings can follow the Hyprland theme.** A Common-tab checkbox,
  `tui.follow_hyprland_theme` (default false), takes board colors from the
  Hyprland theme picker palette (`$XDG_CONFIG_HOME/hypr/themes/current` looked
  up in `themes.json`, the same palette Konsole's `Hypr` scheme uses) and
  re-applies them while the board is open when that palette changes. The named
  `theme` stays the fallback when those files are missing or unusable.
  `Ctrl+T` does nothing while following and says to untick the checkbox.

Board files, `config.yaml`, journal records, and the sync protocol (3) stay
readable by 0.8.13. Store format is still 5. `tui` is a free-form map, so an
older peer ignores `follow_hyprland_theme` if 0.8.14 writes it when project
settings are saved. Nothing new is written that an older peer has to
understand.

# kanban4ai 0.8.13

Notes are from the reviewed diff since 0.8.12. There were no `.changes/` logs.

- **Opening a folder no longer launches a terminal.** On a window manager
  without a desktop, `xdg-open` and `gio` follow whatever is registered for
  `inode/directory`. When that desktop entry is a terminal (`Terminal=true`
  or category `TerminalEmulator`, such as kitty), the TUI folder opener
  (`o` on the board, the projects list, and a pinned result) skips those
  generic openers and uses the first file manager on PATH: `nautilus`,
  `dolphin`, `thunar`, `nemo`, `pcmanfm`, `pcmanfm-qt`, or `caja`. If none
  of those is installed, it still falls back to `xdg-open` or `gio`. A
  configured `tui.file_manager` is used as written. macOS still uses `open`.

Board files, `config.yaml`, journal records, and the sync protocol (3) stay
readable by 0.8.12. Store format is still 5. Nothing new is written that an
older peer has to understand.

# kanban4ai 0.8.12

Notes are from the reviewed diff since 0.8.11. There were no `.changes/` logs.

- **Board writes no longer stall the TUI.** Approve (`y`), the move dialog,
  archive/restore, bulk Archive Done / Review Done, a card drop, and Run
  (`r`/`F`) move the card on screen at once and write on a launch worker.
  Until that worker reports, reloads keep the pending move; a failed write
  puts the card back and shows the error. A launch shows the card In Progress
  as `⏸ queued` until its report lands. The remote-runner check of a launch
  moved onto the worker too.
- **Local writes skip fsync again**, as 0.7.6 did. Temp file + rename and
  ordered appends keep crash consistency; a power loss can drop the last
  moments of local work. fsync is paid where data is acknowledged to another
  node: remote apply and its redo, snapshot install, and format migrations
  run durably after one `syncfs` barrier taken outside the board and sync
  locks (repeated under the locks only if a capture slipped in). A client
  flushes before `push`, and the hub flushes before it serves this node's
  own operations, so a sent sequence is not reused after a crash. Crash
  recovery (segment and drift-tail trim) still fsyncs. A board refresh reads
  remote runs only when the sync lock is free; otherwise it keeps the runs
  it already showed and retries on the next tick.
- **The task form shows what a task runs after.** Below Runner, a read-only
  `Runs after` row lists the chain target (`chain: TASK-…`) and the
  orchestrator's `depends_on` edges (`plan: TASK-…`, `✓` once finished,
  `(gone)` when deleted), or `none`. Enter, Space, or a click clears the
  chain and every dependency; Save writes the clear.
- **Test-VM disk hygiene.** `scripts/vm-workspace-gc.sh` removes idle debug
  `target/` directories, idle workspace copies, and old `/tmp/kanban-*`
  leftovers. `docs/sync.md` documents the hourly timer on the shared test VM.

Board files, `config.yaml`, journal records, and the sync protocol (3) stay
readable by 0.8.11. Store format is still 5. Nothing new is written that an
older peer has to understand: durability is when bytes hit disk, not a new
record field.

# kanban4ai 0.8.11

Notes are from the reviewed diff since 0.8.10. There were no `.changes/` logs.

- **Removed projects land in a 7-day trash.** `kanban project remove
  --purge` renames the whole project directory to
  `<store>/trash/<id>~<YYYYMMDD-HHMMSS>/` with a `trash.yaml` (original
  `id`, `deleted_at`) instead of deleting it outright; the trash sits
  outside `projects/`, so sync sees the removal as a plain delete.
  `kanban project trash list [--format table|json]`,
  `restore <entry|id|name>`, `purge <entry|id|name> [--yes]`, and
  `empty [--yes]` manage it: restore puts the board back under its old id
  (`<id>-N` when that is taken; refused while its folder is registered
  again) and reconciles sync so the board wins over its tombstones,
  purge/empty delete for good, and every trash command prunes expired
  entries — the daemon and TUI tick prune hourly.
  `trash.retention_days` (store config, default 7, machine-local under
  sync) sets the clock. The TUI Projects screen gains `t`: the trash
  table, newest first with the time left; `Enter`/`u` restores, `d`
  deletes one for good, `D` empties the trash (both confirm).
- **Pin a task's result path and open it from the detail.** An agent whose
  result is a folder worth looking at (a report, generated images) pins it
  with `kanban result TASK-N <path>`; pinning again replaces it, and
  `--clear` unpins. The task detail shows a `Result:` line and `o` hands
  the path to the file manager — the one plain letter that works on a
  Review detail's thread instead of starting to type (`Alt+o` from a text
  panel). A path inside the task's worktree or the work folder is stored
  checkout-relative, so it still resolves in the work folder after landing
  removes the worktree; `kanban show` prints the resolved
  `Result path:`, and the agent prompt mentions the command.
- **Opening an unread task no longer waits on the read-marker write.**
  Clearing `review_unseen` went through the synced atomic writer (journal
  lock, drift reconcile, fsyncs) on the UI thread, so opening an unread
  task lagged behind a noticeable beat. The card now drops its notifier in
  memory at once and the write runs on a launch worker.
- **`o` on the board opens the board's own work folder** in the desktop
  file manager, matching the projects-list behavior.

Board files, `config.yaml`, journal records, and the sync protocol (3)
stay readable by 0.8.10. The changes are additive: the new `result_path`
task field is optional and omitted while unset, `trash.retention_days` is
a new machine-local store-config key, and the trash directory itself is
node-local — an older peer ignores the unknown keys and never reads
`<store>/trash/`.

# kanban4ai 0.8.10

Notes are from the reviewed diff since 0.8.9. There were no `.changes/` logs.

- **Task creation and background sync readers stop loading the whole store.**
  Creating a task minted its id through `sync::historical_max`, which loaded
  the whole-store projection (every shard of every project, ~5.6k files) under
  the sync lock; it now reads the board-scoped uid tables, and a cold create
  drops from ~575 ms to ~28 ms. Two background readers that rebuilt the same
  whole-store state under the sync lock after every journal change no longer
  stall a foreground save: the pump's runner-control scan runs only when a
  remote node's journal grew (plus a 5-minute rescan), and the TUI conflict
  poller skips the load when the board has no stored conflicts.
- **Terminal-move WIP ref cleanup moves off the UI thread.** Bulk Archive/Done
  ran a git push per task to delete remote WIP refs; moves now drop a
  `.kanban/wip/<task>.cleanup` marker that serve's sync timer drains, and a
  task restored before then keeps its refs. Auto-launched chained tasks also
  no longer push `kanban/*` and the integration ref inline: a managed-clone
  launch drops `.kanban/wip/code.publish` for the same timer. Quitting while a
  sync is in flight opens a confirmation with remaining/total counts.
- **The task detail closes as soon as Run/Re-run is pressed.** The launch runs
  on a worker and can take seconds; the detail used to stay open until the
  report landed, looking frozen. Now the detail closes on the press, the board
  focuses the card, and queued/running progress shows on the board.
  In-Progress re-runs keep the detail open as before.
- **Task-failure desktop notifications name the project.** Crash and stranded
  alerts read `Kanban task failed: TASK-7 (api-server)` so failures from
  several boards are tellable apart; unregistered boards keep the old title.
- **Kimi K3.1 Pro models join the kimi fallback list**
  (`kimi-code/k3.1-pro`, `kimi-code/k3.1-pro-highspeed`).

Board files, `config.yaml`, journal records, and the sync protocol (3) stay
readable by 0.8.9. The new model entries extend the built-in kimi fallback
list; the sync-side changes are internal (vector-vector caching, board-scoped
reads), and the `.kanban/wip/` markers are node-local work queues that older
peers never read.

# kanban4ai 0.8.9

Notes are from the reviewed diff since 0.8.8. There were no `.changes/` logs.

- **Stats show the token split and a cost equivalent.** Usage records keep `input` as the whole prompt and add optional `input_fresh`. `kanban stats` and the TUI Stats window show fresh input, cache read, cache write, output, a mixed bucket for tokens-only events, and a fresh-input-equivalent cost. Weights come from store `token_costs` (built-in `default`/`anthropic` and `openai` rows; optional `usd_per_mtok_input` adds an `≈ $` column). Task detail Analytics uses the same split. A record written before `input_fresh` recovers fresh as `input - cache_read - cache_write`.
- **Incomplete stats stay visible.** Malformed event lines and unreadable events files are named in a DATA QUALITY section in the CLI, compact mode, the saved full report, and the TUI Stats window. Readable totals are still printed and `kanban stats` exits 0. `thresholds.stats_issue_samples` caps the samples (default 3). `kanban stats` reads thresholds from an unregistered `<cwd>/.kanban` in place and does not adopt that board into the store. Sample reasons keep the column and drop serde's per-line "at line 1".
- **Codex usage that arrives after `kanban done` is recorded.** Codex writes its only usage event when the turn ends, after the session is already closed. The close keeps the run's tags on the session as optional `pending_usage`, and the agent-exit reconcile records the tokens from the final transcript.
- **Service Git refs stay off project origin.** WIP and completed run refs publish to optional `sync.code_remote`. Pairing can pass that URL; protocol 3 is unchanged and an older peer ignores the field. With no code remote, refs stay local and go out on a later heartbeat or reconcile. `sync.wip_push: true` restores publication to the project `origin`; the default is false, so a public GitHub remote does not receive unfinished code. Reconcile takes the store lock only for the journal and project snapshot, skips refs already marked published for that remote, and rechecks a mark older than one hour. `kanban serve --migrate-code-refs` and `kanban serve --purge-origin-code-refs` (each accepts `--dry-run`) copy or delete the old origin refs. Done or Archive drops local and remote `wip` / `wip-runs` refs; `sync.cleanup_runs: true` also drops completed `runs` refs, which are kept by default.
- **Interrupted journal recovery compares file content.** A torn append no longer trusts a matching size and mtime. The journal record schema is unchanged.

Board files, `config.yaml`, and journal records stay readable by 0.8.8. The new session field, stats field, and config keys are optional. Sync protocol stays at 3.

# kanban4ai 0.8.8

First published release since 0.8.4: it also carries the unpublished 0.8.5,
0.8.6 and 0.8.7 changes below, including the one-way store migration to
format 5. Back up the store before the first start.

- **Fewer UI freezes behind task starts and project creation.** The TUI
  thread was parked in flock waits (19.6 s in one `tui.log`) while
  background work held store and board locks. `wip::publish` no longer keeps
  the board lock across its git pushes; a per-task push lock (taken after the
  board lock) stops a slow periodic push from overwriting a newer
  continuation checkpoint. `backup::create` pre-copies files unlocked,
  re-copies only changed ones under the locks and hashes after releasing
  them (locked copy on a copy of the live store: 3.0 s → 0.15 s). TUI `r`
  queues on the launch worker, and project creation registers on a worker.
- **Local queue routing on a paired store.** An unpinned queued task whose
  effective runner is `here` (or this node's name/role) now uses the local
  dispatcher and its caps instead of remote runner selection, and an existing
  non-Git work folder no longer waits for clone preparation or the store lock
  held by code publication. Completion triggers, chained starts, completion
  notifications and reviewer verdict routing now run before finished code is
  published to the sync remote, so a slow publication cannot delay the chain.
- **Review detail closes after a runner re-run.** On a sync-enabled board
  Ctrl+R on a Review task took the remote-runner route and left the detail
  open; it now closes as on the local route. In-Progress re-runs keep the
  window open on both routes.
- **`kanban stats --compact`.** Caps breakdown rows at the new
  `thresholds.compact_report_top_n` (default 5) and saves the full report to
  a printed file path. Agent prompts gain short context-economy guidance that
  points at it.
- **Codex limits report a revoked login.** When the ChatGPT session behind
  codex is revoked, the app-server answers `account/rateLimits/read` with a
  401. kanban4ai dropped that error and kept showing the last rollout's
  numbers, days old, as if they were current. The codex row now reads
  `signed out` until `codex login` (or a codex run that works) brings fresh
  numbers back.

# kanban4ai 0.8.7

- **Per-project uid tables.** `sync/meta/uids.json` (5 MB on the live store:
  27k message uids) was parsed on every scoped write and rewritten whole, with
  fsync, whenever a write minted a uid. The store keeps
  `sync/meta/uids/projects.json` (board alias → project UID) plus one file per
  project with its `message_uids`, `task_uids` and `task_aliases`; a write
  loads the index and its own project's file and applies only that project's
  uid delta, so only the touched file is rewritten. A CLI context write on a
  copy of the live store: median 124 ms → 69 ms.
- **Store format 5.** The first start of a 0.8.7 binary migrates the store
  from format 4 by splitting `meta/uids.json` per project; the migration is
  one-way, and 0.8.6 binaries cannot write a migrated store. The sync
  protocol (3) and the snapshot format (4) are unchanged — snapshots still
  carry a single format-4 uids file, split again on install — so 0.8.6 and
  0.8.7 peers keep syncing with each other and either side can be updated
  first. Back up the store before the first start.
- **Fewer store-wide loads on the write, open and sync paths.** Renaming a
  task (`ids::renamed`) read every task shard of the store although it needs
  only the uid tables; it now uses an empty task scope. A write parsed
  `drift.jsonl` once per checked path (up to three times per write); it now
  parses it once. A periodic checkpoint from a task-scoped writer reloaded
  the whole store; it now loads misc plus the dirty shards. That checkpoint
  also rewrote `misc.json` empty whenever no misc op fell in the window;
  misc is now always collected. A stale warm whole-store state (TUI/serve
  after another process's write) is caught up by replaying the new operations
  instead of a full reload. TUI detail analytics and limit shares run on a
  worker, cached per task event-log stamp. Result transfers the remote
  refuses back off (30 s doubling to 30 min) and post one board note, with a
  hint for a token lacking the GitHub workflow scope.
- **Code run results leave the board lock.** The embedded serve loop runs
  `code::reconcile` every ~30 s and held each task's board lock across git
  push/fetch to the remote — 12–17 s against GitHub when a push was rejected
  and retried, freezing every TUI save and task open in the meantime.
  Transfers now run unlocked; the task is re-read afterwards and only the
  reconcile-owned fields are applied, and `mark_review_seen` skips the lock
  when the task is not flagged.

# kanban4ai 0.8.6

- **Sync status light.** The board shows sync state as a coloured dot and a
  short label on the right of the status bar: grey Offline, red Connection
  error or Sync error, yellow Syncing with the pending count, green Synced.
  A narrow terminal keeps only the dot. The top sync header is gone.
- **TUI diagnostics.** While the TUI runs, stderr goes to
  `<store>/logs/tui.log` (rotated to `tui.log.1` past 2 MiB), so the embedded
  sync worker and background-thread panics no longer paint over the board. A
  main-loop step stuck for 5 s is written to that log with each thread's
  wait channel and the `/proc/locks` holders of the lock files the process
  has open, then again at 20 s, 80 s, and so on. Ctrl+C after the loop has
  been stuck for 2 s restores the terminal and exits 130. A panic off the
  TUI thread is logged and leaves the terminal up.
- **Sync server stays small.** `serve` on the production store kept
  restarting after out-of-memory kills at 6 GB. Every hello, push, pull and
  file-change ingest cloned the whole sync projection (about 370 MB in memory
  for that store) only to read its vector or compacted frontier. The cached
  projection is now shared, and those reads use the checkpoint head and
  journal segments. A maintenance tick that frees nothing no longer re-reads
  the retained history to re-derive conflicts and blobs, and the prune
  frontier is computed in linear time (36 s → 0.4 s on 90k operations). A
  paired client that never pulled (cursor 0) stops holding the whole history
  an hour after it was last seen. It needs a snapshot anyway. Serve also
  caps glibc arenas and returns freed memory after each maintenance tick. On
  a copy of that store the server now idles at about 400 MB and peaks under
  750 MB while a client writes once a second; the same copy needed more than
  6 GB before.
- **TUI tick work leaves the main loop.** Board stamps, snapshot reloads and
  live-session progress run on one background worker per open board, so a
  slow store delays card updates and not key handling. Watcher, pump and
  stale-generation refreshes compare stamps first: an unchanged board does
  not replace the status line, and a heartbeat does not re-read the open
  detail on the UI thread. Only a global config change forces a full reload.
- **No format or protocol change.** The store format, sync journal records
  and the sync protocol are the same as 0.8.5. A local crash-recovery intent
  may include an optional `batch` field; older binaries ignore it. 0.8.5 and
  0.8.6 peers interoperate, so either side can be updated first.

# kanban4ai 0.8.5

- **Star sync topology.** Pairing and replication go through a hub: only a
  `node.role: server` node accepts pairing and serves `/sync/v3/*`; clients
  never pair with each other. Client tokens are registered server-side in
  `sync/hub/clients.json`; a client stores the server and its token in
  `sync/server.yaml` (0600). Running a sync server, reverse proxy/TLS, and the
  migration from the old peers/relay setup are documented in the new
  `docs/sync-server.md`.
- **Store format 4.** The first start of the new binary migrates the store
  one-way from format 2/3: the legacy peers/relay state is preserved under
  `sync/legacy-v3/`, the sync projection is sharded by task, and the journal
  schema changes. A stale `sync/meta/index.json` seek cache left by an
  earlier mismatched binary is dropped on migration. Old 0.8.x peers cannot
  sync with a format-4 server until they are upgraded, and the migration
  cannot be undone — back up the store first.
- **Git relay removed.** The relay transport and its encryption are gone; the
  server (direct LAN/tailnet or via HTTPS reverse proxy) is the only sync
  path. `kanban serve --purge-relay-refs [--dry-run]` deletes this node's old
  `refs/kanban/sync/<node_id>` and `refs/kanban/logs/<node_id>/*` from each
  project's origin; the migration only prints a hint and never pushes
  deletions itself.
- **Conflicts are recorded on every replica.** A client pruning server state
  is bounded by a hub-wide stable vector, so a losing write is recorded as a
  conflict on every replica instead of being silently dropped on some of them.
- **Cheaper drift handling.** The CLI folds drift per written path instead of
  rescanning the whole board at every start, and an unchanged drift scan
  answers without taking the board locks. A full scan now commits every
  drifted file in one transaction, so the first import after the format-4
  migration takes seconds instead of holding every board lock for minutes
  (about 8 minutes for ~20k operations on a real store, which hung other
  writers).
- **Sync server ingest fixed.** Applying a pushed batch no longer reloads the
  whole projection per operation, keeps one copy of an operation instead of
  one per field in the conflict-group cache, finds known operations by hash,
  loads the state once for all boards' runner controls, and writes the hub
  log with one fsync per page. On a copy of the production server store a
  1000-operation push went from 227 s and 4.7 GB to about 12 s and 1.7 GB.
- **Conflict notes no longer stall a push.** A conflict note's message id
  embeds the conflict, so a value with a URL put a `/` in it and the server
  refused the whole batch for ever. Message ids are only required to be
  non-empty and free of NUL; task, thread and project ids stay path-safe.
  Update the server before clients so it accepts these operations.
- **Copied stores refuse to sync.** If the server already holds operations of
  this node id that the local journal never wrote, another store (a copy with
  the same `sync/node.yaml`) syncs under that id. The cycle now stops with
  `SYNC_NODE_ID_IN_USE` instead of having its operations dropped as
  duplicates or mixing two histories; stop the copy or re-pair with
  `join --fresh`.
- **`kanban backup`.** New command to snapshot, list, verify, restore, and
  prune store backups with retention buckets; snapshots lock boards in the
  same order the daemon does and verify streamed hashes (see
  `docs/backup.md`).
- **`join --fresh`.** `kanban4ai join --fresh CODE@HOST:PORT` moves a store
  that already holds another board to `<store>.pre-join-<timestamp>` (nothing
  is deleted) and adopts the server's board; without `--fresh` such a store
  fails with `SYNC_STORE_MISMATCH` and a hint.
- **Local-first stores.** A new store stays local until sync is turned on; a
  `sync/` directory is no longer created for a plain local board.

# kanban4ai 0.8.4

- **One-step phone pairing.** `kanban4ai join CODE@HOST:PORT [--name NAME]`
  sets a device up from a single invite: it switches the node to the `mobile`
  role, brings up managed Tailscale when the host is a tailnet address, pairs,
  and runs the first sync. The TUI Sync → Pair form accepts the same invite.
- **Phone QR without typing an address.** `serve --phone-qr` now detects this
  node's address (default-route LAN IPv4 first, links that are down last, else
  MagicDNS) and prints the `kanban4ai join` command plus its QR.
- Net unit tests no longer pick up a system-wide `tailscale` from PATH instead
  of their stub binaries.

# kanban4ai 0.8.3

- **Two-level dialog navigation.** New/Edit task, Project Settings, Global
  Settings and their Agent settings / Options popups open in block-selection
  mode. Up/Down select blocks; Enter steps inside; Esc returns to block
  selection. Inside a block, arrows and Enter stay local, including at edges.
- **Predictable settings tabs and editing.** Left/Right switch settings tabs
  while selecting blocks. Tab/Shift+Tab preserve the current navigation level;
  typing, pasting and clicking enter editable blocks without losing input.
  Space toggles flags or cycles the runner directly; Ctrl+S saves at either level.
- **Visible editing focus.** Thick borders, text carets and coloured selection
  highlights identify the block being edited. The Sync page follows the same
  navigation model and closes an open input form before leaving its block.
- Small flat dialogs retain their existing field navigation.

# kanban4ai 0.8.2

- **Responsive project switching.** Opening a project or returning to the
  projects list transfers in-flight launch and sync workers instead of waiting
  for them. Background work still finishes safely when the TUI exits.
- **Faster board loading.** Suggestion badge counts load concurrently with
  session and sync information, reuse unchanged thread counts, and split cold
  thread reads across CPU cores. Project-open timestamps are saved off the UI
  thread.
- **Cheaper runner-failure sweeps.** Each sweep reads the replicated run state
  once instead of parsing the sync journal separately for every task.
- **Complete release deployment.** The maintainer release workflow now checks
  and updates both the laptop's serve binary and the kanban-server sync node.

# kanban4ai 0.8.1

- **Continue work on another node.** `kanban continue TASK-N --node <name>`
  and TUI `Ctrl+W` publish the source worktree's WIP, release its runner,
  and start a fresh session on a paired node with thread context. Live
  agent sessions are not transferred.
- **WIP checkpoints.** Periodic and exit/bye publication preserves dirty
  tracked and untracked files without changing HEAD or the index. Checkpoints
  retain source node/generation refs; continuation keeps the stopped source
  checkout and seeds a separate worktree from the published commit.
- **Offline and mobile continuation.** An unavailable source requires explicit
  confirmation to use its last published WIP; unpublished edits are omitted
  and the old session cannot be stopped. Partitioned duplicate results remain
  available for human Review. Outbound-only runners honor durable explicit
  launch requests even when automatic queue dispatch is disabled.
- **Final TUI checkpoint.** Exiting a TUI also publishes WIP when a separate
  daemon owns sync, without announcing that the still-running node went offline.

# kanban4ai 0.8.0

Multi-node release: a laptop, a home server and a phone can now share one
replicated board store. Sync is opt-in — without paired peers boards behave as
in 0.7.x and existing on-disk boards are read unchanged. The full design is in
`docs/sync.md`; phone setup is in `docs/android.md`.

- **Replicated board store.** Each node has an identity, a hybrid logical
  clock and an append-only operation journal. Remote operations are merged
  per field (last writer wins) with recorded conflicts; task IDs come from
  leased blocks so offline nodes never collide, with a reserve kept for phones.
  Local session state is separated from replicated run descriptors.

- **Runner placement and remote runs.** A `runner:` setting (global → project →
  task; `auto`, `server`, `here`, `laptop`, `mobile`) decides which node runs an
  agent. Launches are routed to the chosen node together with the task, thread
  and a code snapshot; finished branches replicate back and land on either node.
  When the runner is unavailable a dialog offers another node, waiting for it,
  or cancel. Replicated failure codes (`RUN_NODE_POWERED_OFF`,
  `RUN_NODE_UNREACHABLE`, `RUNNER_BACKEND_MISSING`, `RUNNER_REPO_MISSING`)
  explain node-caused failures. Stop, answer and rerun work on a foreign run,
  and `L` streams its log over LAN/tailnet or shows the latest relay snapshot.

- **Sync header and conflict badges.** With paired peers the board and task
  detail show a sync status row (last confirmed exchange, offline time, pending
  operations, reason code). Cards with replicated field conflicts show
  `⚠ sync`; task detail lists winning/losing values and **Взять другую
  версию** restores the other value as a new operation.

- **Removed Gemini limits.** Gemini no longer appears in the status row or
  `kanban limits`, including when loading an older cache. Removed Code Assist
  quota/OAuth requests, pi spend and exhaustion tracking, and Gemini quota
  gating for executor pools. Gemini models remain available to agent backends.

- **Continue work on another node.** Periodic and exit/bye checkpoints publish
  dirty worktree files under `refs/kanban/wip/TASK-N` without changing HEAD or
  index. `kanban continue --node` and TUI `Ctrl+W` release the source runner and
  create a fresh session from WIP with thread context, including outbound-only
  mobile targets with automatic queue disabled. The UI explicitly warns that
  live sessions are not transferred; offline continuation requires confirmation
  and retains partitioned duplicate results for Review. TUI exit also publishes
  its final checkpoint when a separate daemon owns the sync worker, without
  announcing that the still-running node went offline.
- **Completed code replication and per-node landing.** Finished isolated runs
  retain immutable per-node/generation refs and publish results through the
  project remote; delivery retries independently of HTTP connectivity.
  Received Review branches use the existing race-guarded landing without
  moving the user's HEAD or index. Replicated node-owned acknowledgements
  drive “awaiting landing on laptop” badges. Offline duplicate runs preserve
  both `kanban/TASK-N` and `kanban/TASK-N@<node>`; select a result in Review
  with `integrate --branch`, without discarding the other branch.
  A concurrent executor can finish after a peer has already entered Review;
  active-session ownership remains enforced and duplicates stay in human review.

- **Global Settings → Sync.** Node name/role, opt-in API user-unit switch,
  one-time code/phone QR pairing, phone peer priority, live status explanations
  and routes, confirmed exchange times, pending operations, conflicts and
  local/remote Git clone status. Buttons work by keyboard and mouse; long
  details wrap and PgUp/PgDn reaches the bottom of short dialogs.

- **Git relay sync.** Paired laptop/server/mobile nodes can exchange operations
  through a bare git remote when LAN/tailnet is unavailable. Each node pushes
  only its append-only `refs/kanban/sync/<node_id>`; JSONL batches use the same
  HLC/LWW/dedup path as HTTP. Configurable 60-second heartbeat/fetch cadence,
  early push on local writes, fresh relay availability in probe, dedicated
  store remote or project origins, and optional age encryption with paired
  public keys. Machine-local credentials and Tailscale state are excluded.

- **Settings → Sync → Network.** Immediate Off/System/Managed mode selection,
  live account/IP/online-peer/direct/DERP status, managed Connect/Disconnect/Logout,
  full-screen login URL/QR and masked, non-persisted one-time auth keys. Narrow
  40–60-column terminals use the available screen; saved sidecar identity is reused.

- **Outbound mobile sync.** Mobile identities are non-unique, never dialed by
  peers and appear neutrally offline after departure. TUI and daemon own sync
  workers when serve is absent, send hello/bye and yield to a later serve.
  Phone QR pairing issues a mobile node through a one-time code; retired client
  credentials are removed without invalidating paired node tokens.

- **Managed Tailscale.** Machine-local `net.tailscale` selects off/system/managed.
  TUI, daemon and serve supervise a private userspace `tailscaled`, restart it
  after a crash and stop it on exit. `net up/down/logout/status/install` provides
  URL/terminal-QR login, one-time key-file cleanup and SHA-256-verified static
  amd64/arm64 installation. Sync tries LAN before tailnet, using loopback
  SOCKS5h for managed HTTP and SSE, including MagicDNS. Android/VPN operation
  still requires the manual TASK-431 spike; relay is a separate transport.

- **LAN HTTP server.** `kanban4ai serve` runs in the existing binary, binds
  individual LAN/loopback addresses, and exposes public `/health` and `/version`
  probes (protocol 1). Other paths require hashed node Bearer tokens.
  SIGINT/SIGTERM handlers are installed before listeners become ready and drain
  requests with a configurable deadline, including unfinished HTTP headers.
  AUR packages and `install.sh --with-serve` install the opt-in
  `kanban4ai-serve.service` user unit.

- **Phone portrait layout.** Below 70 columns the board shows one column at a
  time with one-row cards, `←`/`→` (or tapping the `‹ 1/4 ›` pager) to switch
  columns, tap-to-open cards and full-width dialogs.

- **Auto mode.** Store-wide `auto_mode:` (Global Settings → Auto tab,
  `kanban auto-mode on|off`): agent questions are either decided by the agent
  itself or answered by a detached arbiter agent with its own backend/model and
  timeout, falling back to “decide”. Conflicted landings go back to the same
  model, capped by `max_resolver_runs`.

- **Merge-conflict hold.** A merge conflict on a board latches a board-level
  conflict mode: new queue entries are held (`⏸ conflict hold`) until no
  conflicts remain and no agent is running, then released FIFO ahead of the
  board order.

- **TUI keys.** `Ctrl+C` in an open task's thread copies the task and its
  thread to a fresh To Do task from any column, including Archive; everywhere
  else `Ctrl+C` exits (twice within three seconds). Board columns and the
  thread scroll faster with `Shift+↑/↓` (3 rows) and `Ctrl+↑/↓` (10 rows). The
  growing description field now stops at 15 visible rows instead of 20.

- **Lower idle CPU on long uptimes.** Peer probes, Tailscale supervision and the
  Sync network status are rate-limited; token-log scraping is incremental; the
  log pager reads only the shown tail; idle transcript/token caches are evicted.

- **Documentation.** New `docs/sync.md` (design, pairing and server/laptop
  setup) and `docs/android.md` (kanban4ai on a phone in proot Arch).

# kanban4ai 0.7.6

Task threads render Markdown, and the task description field keeps its
visible text inside the 5–20 row limit.

## Changed

- **Markdown thread view.** Basic headings, emphasis, code, lists, checkboxes,
  quotes and horizontal rules render alongside tables. Links show their label,
  underline on hover and open in the desktop handler on click; formulas and
  embedded HTML are not interpreted.
- **Description field height.** New-task and edit dialogs count the description
  box borders separately from its text. The field shows 5 to 20 text rows and
  scrolls the rest, including on a short terminal.

# kanban4ai 0.7.5

A task can forbid questions, Analytics shows that task's share of each
provider limit, and a running card's token counts match the same panel.

## Changed

- **Silence mode** (`kanban create --silence`, the Options popup, task field
  `silence`). `kanban ask` and `kanban ask-form` are refused, and this wins
  over interactive. The agent decides ambiguous points itself and records
  each dispute with `kanban suggest`. `kanban show` prints `Silence: on`.
  Planned subtasks inherit it. The card shows a `🔇 silence` badge.
- **Per-task limit shares.** The Analytics panel adds a Limits row: percentage
  points of each provider window the task consumed, split by role (designer,
  executor, reviewer). Each window increase is split across concurrent
  sessions on that provider, in every project, by cost-weighted tokens
  sampled at start, heartbeat, and close.
- **Card tokens match Analytics.** A running card shows the task's cumulative
  input and output (closed runs plus the live transcript) instead of a
  per-session context estimate.
- **Review detail opens on the thread.** `Esc` closes the detail at once.
  `Tab` or a click focuses the review editor; plain letters still jump into
  a text panel and type there.
- **Dialog arrows leave a selector from its edge.** Chain-to, backend, model,
  effort, agent, executor pool slots, and the other dialog selectors move
  the selection with Up/Down and step to the next field only from the first
  or last option.

# kanban4ai 0.7.4

Open boards do less repeated work, a project can give every task the same
instructions, and suggestion counts sit on the card border.

## Changed

- **Project instructions** (Project Settings Prompt tab,
  `.kanban/config.yaml` `instructions:`). A non-blank value is injected into
  every role's prompt, ahead of `.kanban/instructions/<role>.md`. It is
  project-only. Native resumes reread the current text, including when
  returning to a backend that already has a conversation.
- **Suggestion counts on cards.** Each card shows how many suggestion
  messages its thread holds, in the top-right border, on every column. The
  count is cached by the thread file's mtime and size.
- **Cursor-line underline follows focus.** Only the focused text field draws
  the reversed cursor and the underlined cursor line.

## Performance

- **Shared store pump.** Every open TUI and the daemon take `<store>/pump.lock`
  for one tick and skip while a more recent tick is still inside their own
  gap, so several TUIs plus a daemon pump the store once. Unchanged projects
  with no due deadline are skipped, with a one-minute backstop.
  `kanban daemon --project` still always pumps that project.
- Projects summaries scan in the background and cache task counts, sessions
  and display names independently. Initial paint no longer parses every task;
  refresh preserves the selected project and ignores pre-action scan results.
- Board reload separates tasks from session/thread sidecars. Heartbeats do not
  reparse task files; changed task files reuse a per-file cache, and Archive
  comes from the same snapshot.
- `compact-threads [TASK-ID] [--all-projects]` collapses repeated kanban notes
  without dropping agent/user context or reply parents. Thread writes avoid
  redundant YAML parsing and message reloads, and merge uses indexed lookup.
- Deferred cleanup retry timestamps persist on tasks across process restarts.
  `thresholds.deferred_cleanup_retry_interval` controls the delay (600 seconds
  by default); repeated failure notes are deduplicated on disk.
- Thread save, board-note dedupe and compaction hold the board lock. A stale
  writer no longer resurrects unchanged compacted notes; a new reply still
  keeps its referenced parent.

# kanban4ai 0.7.3

Hand-made tasks keep the assignment they were given, and a text field draws
its cursor only while that field is focused.

## Changed

- **Executor pools stay on orchestrator plan nodes**
  (`src/core/operations.rs`). The cheap and middle pools, and role-roster
  failover after a limit crash, apply only to a plan node (`parent_task`
  set) whose `role_profile` is `cheap` or `middle`. A hand-made task runs
  its explicit pick or the board Default, and a failure stays on that model
  through the crash restarts instead of walking the pool onto another
  model. A hand-made task that an earlier build already swapped onto a pool
  drops that profile on its next launch and, unless the assignment was
  pinned, returns to the board default.

- **Text cursors only in the focused field** (`src/tui/dialogs.rs`,
  `src/tui/detail.rs`). Unfocused text areas in dialogs and the review-edits
  editor no longer draw the reversed cursor cell, including while the
  pointer is only hovering. Hover still highlights the field border.

# kanban4ai 0.7.2

Agent settings blocks are always rendered again: the task form and the
settings tabs show the Agent, Designer, and Reviewer launchers on every
setup, including default ones.

## Changed

- **Always render agent settings blocks** (`src/tui/dialogs.rs`). 0.7.0
  hid an agent settings block whenever the selected backend's agent list
  was placeholder-only (no real personas beyond the Default entry), which
  blanked it entirely for default setups — the block vanished from both
  the task dialog and the settings tabs. The gating is dropped and the
  blocks always render; picking Default remains valid and explicit
  per-role assignments stay pinned.

# kanban4ai 0.7.1

Stuck post-landing worktree cleanups no longer spin on every pump tick or flood
task threads with repeated failure notes.

## Fixed

- **Stuck deferred cleanups back off.** A Landed task whose worktree cleanup
  fails is retried by the deferred-cleanup sweep at most every 10 minutes per
  process instead of on every store pump in every open TUI and the daemon.
  An identical failure note is posted only once, so threads no longer grow to
  tens of thousands of duplicate notes and boards with such tasks load without
  the constant rewrite load.
- **Leftover worktree residue is swept.** A worktree directory without `.git`
  (a tool cache recreated after git removed the checkout) is deleted and the
  worktree list pruned, instead of failing forever with "not a working tree".

# kanban4ai 0.7.0

Text editing and task forms become more predictable, explicit agent assignments
survive executor-pool selection, and live transcript parsing is incremental.

## Changed

- **Mouse editing in text fields.** Click to place the caret, drag to select
  and copy, and use the wheel to scroll dialog fields and review edits.
  Shift+drag keeps screen-text selection. The detail's custom-answer row also
  supports caret placement and selection; its wheel steps answer variants.
- **Answer editing and image paste.** The detail answer panel and answer
  dialog support word-navigation/deletion keys and clipboard image attachments.
  Ctrl+Left/Right jumps by word; Alt+Left/Right deletes a word where no settings
  tab owns the chord.
- **Content-sized task descriptions.** New/edit task forms size the description
  from its soft-wrapped text, between 5 and 20 rows, instead of stretching it
  into spare terminal space. Form scrolling moves only as far as needed to
  keep the focused block visible.
- **Less noise in agent settings.** Agent settings launchers are hidden when
  the selected backend offers no persona beyond the Default entry.
- **Useful chain targets.** The task form offers only To Do and In Progress
  tasks as chain targets, excluding the task being edited.
- **Incremental live telemetry.** Live agent transcripts are parsed from the
  last complete line instead of rereading the whole transcript each tick.
  Streaming deltas are skipped before JSON decoding; partial lines and
  detected rewrites are handled without counting completed lines twice.

## Fixed

- **Explicit assignments win over the cheap executor pool.** A human-selected
  backend, model, effort, or agent remains pinned even when it matches the
  board defaults. Default assignments remain eligible for pool selection.
- **Queued launch accounting follows the resolved assignment.** Session IDs
  and slot accounting use the backend/model selected after the pool walk and
  the run phase being launched, rather than stale pre-claim settings.

# kanban4ai 0.6.26

Limits fix: the kimi provider row no longer shows a monthly `code` window.
Kimi's `month_code` usage entry only splits the monthly spend by channel
(code vs web) — it is not a separate quota — so it no longer renders as a
limit.

## Fixed

- **Drop the code window from the kimi limits row** (`src/core/limits.rs`,
  `docs/limits.md`). `parse_kimi_usage` skips the `limit_month_code` entry
  instead of mapping it to a `code` window, and `parse_omp_kimi_history`
  drops the "Monthly code" history row. The `5h` burst window and the
  monthly total window are unchanged.

# kanban4ai 0.6.25

Three TUI refinements: Alt+Up/Down walk the detail's panel stack without
stopping at edges, the settings view shows current default model and effort
values, and the agent settings block hides when no agents are configured.

## Changed

- **Alt+arrows block navigation** (`src/tui/app.rs`). When in the task detail
  with an open question or review editor, `Alt+Up` and `Alt+Down` now jump
  directly between panels (thread → answer → review editor) from any caret
  position, without first walking to a panel edge. This complements the global
  `Alt+letter` hotkey set and makes block navigation more predictable.

- **Display default model and effort in settings** (`src/tui/app.rs`,
  `docs/tui.md`). The settings tab now displays the active default model and
  effort values when they are inherited from configuration (e.g.,
  `Default model (claude-3-5-sonnet)`), and shows "No default model" only
  when no default is set at all. This makes configuration state visible
  without opening separate config files.

- **Hide agent settings when no agents available** (`src/tui/app.rs`). The
  agent settings block no longer appears in the settings view if no agents are
  configured, reducing noise and clarifying that the field is optional.

## Fixed

- **Tests: deflake limits row tests** (`src/tui/tests.rs`). Removed timing
  dependencies and race conditions from snapshot tests for the task limits row
  rendering.

# kanban4ai 0.6.24

The task detail becomes type-to-edit, and tmux attach is gone: a Review task
opens straight into the review editor, plain letters always type instead of
firing hotkeys, and every action moves to `Alt+letter`.

## Changed

- **Detail type-to-edit** (`src/tui/app.rs`, `src/tui/detail.rs`,
  `src/tui/board.rs`, `docs/tui.md`). A Review task now opens with the review
  editor focused, so the first keystrokes type feedback instead of firing
  hotkeys. While the detail has a text panel (the review editor, or the
  answer box of an open question), a plain printable key never fires an
  action: from the thread it first moves focus into that panel (review editor
  first) and is typed there. Actions live on `Alt+letter` from every panel
  (`Alt+y` approve, `Alt+r` run, `Alt+Shift+f` run now, `Alt+x` reject,
  `Alt+q` close, …), shown as `M-y` on the action buttons, board status
  hints, and help; buttons stay clickable. `Esc` leaves a text panel, then
  closes the detail; `[`/`]`, arrows, PgUp/PgDn and the wheel still drive the
  thread. Because every `Alt+letter` is a hotkey in the detail, the
  textarea's own Alt bindings (`Alt+b/f/d/v`) are unavailable there — use
  `Ctrl+←/→`, `Ctrl+Delete` and PgUp instead. A detail with no text panel
  keeps the plain-letter hotkeys.

## Removed

- **`kanban attach` and the TUI attach action** (`src/cli/mod.rs`,
  `src/agent/tmux.rs`, `src/tui/`). The `kanban attach <id>` CLI command, the
  detail `t` key and Attach button, and the underlying terminal
  suspend/restore machinery (`TerminalAction`, tmux `attach-session`,
  foreground `--resume` runs, and the input-gate mutex that guarded them)
  are removed — tmux now only hosts agent sessions, and the sessions view's
  `Enter` or `v` opens the scrollable session log pager instead. Running
  agents were always watched through the board's log/telemetry; the attach
  path duplicated that with a second input thread and is no longer worth its
  complexity.

# kanban4ai 0.6.23

Three TUI quality-of-life fixes: thread messages show when they were written,
dialog fields and detail panels walk with the arrow keys, and dictation tools
can paste transcripts with Ctrl+V.

## Added

- **Thread message timestamps** (`src/core/timefmt.rs`,
  `src/tui/detail.rs`, `docs/`). Thread messages in the task detail render
  their creation time as `DD.MM.YYYY - HH:MM` in the message header, next to
  the author, instead of a bare time.

- **Arrow-key navigation** (`src/tui/app.rs`, `src/tui/dialogs.rs`,
  `docs/tui.md`). Up/Down walk the dialog fields (no wrapping; Confirm/Cancel
  count as one row). In a text field Down first moves the caret down and then
  to the very end, Up to the very top; only from that edge (or in an empty
  field) does the arrow leave for the next/previous field. Selectors and
  lists keep Up/Down for their selection. In the task detail, Up from the top
  of the review editor climbs to the answer panel (or thread), and the answer
  panel's variant list hands off to the thread above and the review editor
  below.

- **Ctrl+V text paste** (`src/tui/app.rs`, `src/tui/image.rs`,
  `src/tui/event.rs`, `docs/tui.md`, `docs/agent-io.md`). `Ctrl+V`,
  `Ctrl+Shift+V`, and `Shift+Insert` reach the board as keys when the
  terminal does not turn them into a paste — notably the synthetic `Ctrl+V`
  that dictation tools such as Handy send after placing a transcript on the
  clipboard. With a text field focused the board reads the clipboard itself
  (`pbpaste`, `wl-paste`, `xclip`/`xsel`) on the input thread the instant the
  key arrives, because those tools restore the old clipboard moments later,
  and inserts the text like a bracketed paste. Description and Review edits
  attach a clipboard image instead when there is no text (or the text is an
  image file path). With no text field focused the keys keep their normal
  meaning.

# kanban4ai 0.6.22

The Kimi Code CLI becomes a first-class agent backend, and the Global
Settings Backends tab can reorder every project's backend pickers.

## Added

- **Kimi Code CLI backend** (`src/agent/backends.rs`, `src/core/limits.rs`,
  `src/core/provenance.rs`, `src/core/reply.rs`, `docs/config.md`). Delegate
  to the `kimi` CLI with `--print --output-format stream-json`: one
  OpenAI-style message per line, rendered to the log and harvested for
  replies and provenance (`ReadFile`, `WriteFile`, `StrReplaceFile`,
  `Shell`, `FetchURL`, …; other tool names count as MCP). The stream
  carries no session id, so the harvester reads it from kimi's stderr hint
  (`To resume this session: kimi -r <id>`) and automatic relaunches resume
  with `--session`. `ai_effort` maps to `--thinking`/`--no-thinking`, the
  effort picker offers those two values for models with the `thinking`
  capability, and the per-backend slot cap covers `kimi` like the other
  catalog backends.

- **Backend picker ordering** (`src/core/global.rs`, `src/tui/app.rs`,
  `src/tui/dialogs.rs`, `docs/config.md`). New global `tui.backend_order`
  key: the order backend names appear in every project's backend pickers
  (task form, settings, executor-pool slots). Backends it does not name
  follow in config order. Display only — launch resolution and defaults
  ignore it. Edited on the Global Settings Backends tab with Shift+↑/↓ or
  K/J moving the focused backend.

# kanban4ai 0.6.21

Kimi limits renew an expired omp token instead of replaying old usage, a
human model pick is kept, and the Projects screen can hide projects.

## Added

- **Hidden projects** (`src/core/global.rs`, `src/tui/app.rs`,
  `src/tui/dialogs.rs`, `src/tui/projects.rs`, `docs/config.md`). Global
  Settings gains a Projects tab: one checkbox per registered project
  (ticked = shown), stored as `tui.hidden_projects` in the store config.
  The filter is display-only. Projects, their boards, and `kanban`
  commands stay available, and the list footer counts hidden projects.
  Saving with every project shown drops the key.

## Fixed

- **Kimi token refresh** (`src/core/limits.rs`, `src/tui/app.rs`). omp only
  renews its kimi-code OAuth token while it runs, so a board left open
  fell back to omp's usage history and still reported "kimi limits
  updated". A refresh now renews an expired login with its refresh token
  and writes the rotated credentials back to omp's `agent.db`, using a
  compare-and-swap on the previous refresh token. The click-refresh status
  says "updated" only for live numbers. Otherwise it reports signed out,
  not configured, unavailable, no data, or the age of the data on screen.

- **Stale executor-pool profile** (`src/core/operations.rs`). Editing a
  task's backend, model, effort, or agent clears a materialized
  `role_profile` and resets `roster_index`, unless that edit set the
  profile itself. The next dispatch keeps the human pick.

# kanban4ai 0.6.20

Codex joins the live-catalog backends, and TUI text copies now respect pane
boundaries and paragraph wraps.

## Added

- **Codex live model catalog** (`src/agent/backends.rs`, `src/agent/mod.rs`,
  `src/core/config.rs`, `docs/config.md`, `docs/data-model.md`). The codex
  backend now polls `codex debug models`, falling back to the
  `$CODEX_HOME/models_cache.json` the CLI keeps fresh, so the TUI model and
  effort selectors list the live catalog: models Codex hides from its own
  picker are skipped, Codex's priority order is kept, and each model's
  `supported_reasoning_levels` become the effort menu (including `max` and,
  where a model supports it, `ultra`). Codex models are tracked in
  `.kanban/recent_models` like the other catalog backends, and the shipped
  default codex model list was refreshed (gpt-6-astra, gpt-5.6-sol,
  gpt-5.6-terra, gpt-5.6-luna, gpt-5.5).

## Fixed

- **Pane-scoped text copy** (`src/tui/app.rs`, `src/tui/detail.rs`,
  `src/tui/board.rs`). Drag selections are clamped to the bordered pane they
  start in, so frames, right-hand scrollbars, and neighbouring panes no
  longer leak into a copy; copying the task thread rejoins soft-wrapped rows
  into the paragraphs they came from.
- **Move-task dialog status list** (`src/tui/dialogs.rs`). The target-status
  list sizes itself to every status option, so boards with custom columns no
  longer bury choices behind a scroll.

# kanban4ai 0.6.19

Per-task analytics now expose cumulative agent runtime and token usage in the
task detail view, and deferred isolated-worktree cleanup is completed safely
after an agent exits.

## Added

- **Per-task analytics** (`src/core/stats.rs`, `src/core/telemetry.rs`,
  `src/tui/detail.rs`, `src/tui/app.rs`, `docs/stats.md`, `docs/tui.md`).
  Task details now show cumulative run time, run count, wait time, and
  input/output token totals with cache hit rate across agent sessions.
  Transcript parsing normalizes token breakdowns for Claude/Grok, opencode,
  Codex, and pi/omp sessions.

## Fixed

- **Deferred isolated-worktree cleanup** (`src/core/operations.rs`,
  `src/core/daemon.rs`, `docs/worktrees.md`). Completion from inside an agent
  worktree no longer removes the current working directory before the agent
  exits; deferred cleanup is finalized on agent exit or by a daemon sweep.

# kanban4ai 0.6.18

Project settings can now inherit selected groups from the machine-wide
configuration, while global settings provide shared defaults for agent,
limits, task sorting, restart, designer, reviewer, and executor behavior.

## Added

- **Per-group global configuration inheritance** (`src/core/config.rs`,
  `src/core/global.rs`, `src/core/project.rs`, `src/tui/app.rs`,
  `src/tui/dialogs.rs`, `docs/config.md`, `docs/tui.md`). Store-backed
  projects can follow global values independently for each supported group,
  preserve project overrides when inheritance is disabled, and fall back
  safely when global settings are invalid.
- **Global settings editors** (`src/tui/app.rs`, `src/tui/dialogs.rs`,
  `src/core/global.rs`). The Projects screen exposes the shared agent,
  limits, task sorting, restart, role, and update settings without copying
  global values into project files.

## Verification coverage

- Configuration inheritance, legacy-board defaults, invalid-global fallback,
  and persistence behavior.
- TUI settings and inheritance controls, including inherited designer,
  reviewer, and executor groups.

# kanban4ai 0.6.17

The Kimi limits row now uses the detailed five-hour burst quota when Kimi's
usage response includes both a detailed `limits[]` entry and the duplicate
`usages.limit_5h` aggregate.

## Fixed

- **Kimi five-hour quota precedence** (`src/core/limits.rs`, `docs/limits.md`).
  The detailed `limits[]` row is authoritative for the `5h` window; the
  duplicate aggregate is used only when no detailed five-hour row exists.
  Monthly total/code quotas and the legacy summary fallback remain available.
  Regression coverage verifies the detailed row's usage and reset time win.

# kanban4ai 0.6.16

The new/edit task form is regrouped: the parent dialog keeps Title,
Description, Agent settings, Readonly and Chain to, while Orchestrator,
Designer, Reviewer and the planned launch move into a dedicated Options
popup.

## Changed

- **New/edit task form layout** (`src/tui/dialogs.rs`, `src/tui/app.rs`,
  `docs/tui.md`, `README.md`). The parent form now shows Title,
  Description, an Agent settings launcher, Readonly, Chain to, and an
  Options launcher. The new Options sub-popup follows the same
  staging/cancel contract as the Agent settings popup and holds the
  Orchestrator, Designer and Reviewer toggles plus the planned launch
  time. `SubPopup` generalizes the nested-popup machinery shared by both
  popups, and invalid launch-time validation now reopens the popup on the
  time field instead of losing the staged values.

# kanban4ai 0.6.15

Chain-aware board sorting, a reworked limits row with Kimi support and
correct cache freshness, image paste into review edits, and drafts that
survive closing the task detail.

## Added

- **Chain-aware task sort** (`updated_at_desc_chains`,
  `core/operations.rs`, `core/scheduler.rs`, `tui/app.rs`,
  `docs/config.md`, `docs/orchestration.md`). New `task_sort` mode —
  **Updated (newest chains first)** in Project Settings. Other columns stay
  newest-first; in To Do, connected chains (`chained_to`,
  `depends_on` / `parent_task`) come before standalone tasks, each group
  ordered by its most recently modified member (including members in other
  columns). Within a group, ready tasks lead, then successive dependency
  layers; ties fall back to newest-first with numeric task IDs. Invalid
  cyclic dependencies remain visible after runnable nodes. The dispatcher
  keeps its own newest-first queue order — the mode groups only To Do cards.
- **Kimi limits** (`core/limits.rs`, `tui/limits.rs`,
  `docs/limits.md`). The limits row reads Kimi Code subscription usage from
  omp/kimi-cli logins alongside the existing providers.
- **Image paste into review edits** (`src/agent/prompt.rs`,
  `src/core/operations.rs`, `src/core/thread.rs`, `docs/agent-io.md`).
  Ctrl+V pastes a screenshot into the review editor. Agent prompts point
  `.kanban/assets` links at absolute board paths so worktree agents can open
  pasted images, and task cleanup removes images referenced from review
  edits and the thread.

## Changed

- **Two-line limits row** (`tui/limits.rs`). Each provider is a block: name
  and short (5h-style) windows on the upper line, weekly/monthly windows
  stacked below. Single-kind providers stay level with their name; the row
  collapses to one line when nobody has both.
- **Draft persistence on detail close** (`tui/app.rs`,
  `src/core/models.rs`). Closing the task detail (or switching questions)
  flushes in-progress text: unsaved review-editor text is written to the
  task's review_edits buffer under the same Review-only gate as Ctrl+S, and
  the typed answer is stashed as a `draft` on the open question message
  (new `Message` field, skipped when empty so Python-format round-trip
  stays lossless) and restored into the answer panel on reopen.

## Fixed

- **Limits cache freshness** (`core/limits.rs`). Per-provider taps used to
  stamp `fetched_at = now` while updating a single provider, so frequent
  codex runs kept the cached snapshot looking fresh and the full fetch never
  ran — a cache written before gemini existed never gained the gemini row.
  Partial updates now keep `fetched_at`, and a snapshot missing a known
  provider counts as stale.

## Verification coverage

- `updated_at_desc_chains_groups_connected_tasks_newest_group_first`
- `chain_sort_ready_layers_and_cycles`
- `partial_provider_update_keeps_snapshot_freshness`
- `snapshot_missing_a_known_provider_counts_as_stale`
- limits row two-line snapshot tests
- draft persistence across close_detail, question switching, and the
  double-Ctrl+C quit path
- pasted-image prompt links and task cleanup of referenced assets



The limits row grows a Gemini segment: Code Assist quota when gemini-cli is
signed in, and the spend pi logged for a Gemini API key.

## Added

- **Gemini limits** (`core/limits.rs`, `tui/limits.rs`, `cli/mod.rs`,
  `docs/limits.md`). `gemini` joins the provider list. When
  `~/.gemini/oauth_creds.json` exists, the row reads Code Assist
  `retrieveUserQuota` (after `loadCodeAssist` names the companion project)
  and keeps the tightest bucket per family as `pro` / `flash` / `lite`. An
  expired access token is refreshed with gemini-cli's public OAuth client
  and cached in memory only; `oauth_creds.json` is never rewritten. A Gemini
  API key has no quota endpoint, so when pi stores `google` in `auth.json`
  (`$PI_CODING_AGENT_DIR`, else `~/.pi/agent`) the row also tallies
  `usage.cost.total` of `provider: "google"` assistant messages in pi
  session logs over the trailing `24h` and `30d`. Those windows print as
  dollars and stay at 100% left, so they do not trip a pool floor. When the
  newest Gemini response is a 429 `RESOURCE_EXHAUSTED`, a `quota` window at
  0% lasts until `RetryInfo.retryDelay` passes — or the next 08:00 UTC for
  a per-day quota — and holds pi's `google/*` pool candidates back until
  then. Without `curl`, the quota side degrades to `n/a` like the other
  HTTPS providers. `kanban limits` widens the name column so `gemini` fits
  and prints spend as dollars instead of a percent.

## Verification coverage

- `gemini_quota_keeps_the_tightest_bucket_per_family`
- `gemini_exhaustion_reads_retry_delay_and_daily_quotas`
- `gemini_local_usage_tallies_pi_spend_and_the_last_429`
- `limits_row_shows_gemini_quota_and_spend`
- release quality gates listed below

# kanban4ai 0.6.13

Starting an isolated task no longer freezes the TUI, and a board that only
runs headless Claude agents keeps the Claude limits row current.

## Fixed

- **Isolated launch no longer blocks the board** (`core/vcs.rs`,
  `agent/backends.rs`, `agent/tmux.rs`, `cli/mod.rs`, `tui/app.rs`,
  `tui/event.rs`, `core/operations.rs`). `git worktree add` is created with
  `--no-checkout`, so a large checkout is not done under the board lock. The
  session wrapper runs hidden `kanban checkout-worktree` after the heartbeat
  loop starts and before the agent; a failed checkout exits without running
  the agent on an empty tree. `populate_worktree` is a no-op once files are
  present, including agent edits. Live snapshots seed the throwaway index
  from the user's index and load it with `read-tree --reset`, so `add -A`
  does not re-hash every unchanged file; a seeding failure falls back to an
  empty index. The snapshot still matches the live working tree.
- **TUI stays responsive while a launch or pump runs** (`tui/app.rs`,
  `tui/event.rs`, `core/operations.rs`, `agent/launcher.rs`). Task launches,
  queue pumps, and store orchestration ticks run on worker threads via
  `AgentLauncher::detach` / `OperationsSeed`. The event loop is woken with
  `LaunchDone` and applies the report on the UI thread. A second launch of a
  task that is already in flight is refused. Launchers that cannot detach
  stay on the inline path.

## Changed

- **Headless Claude runs feed the limits bridge** (`core/limits.rs`,
  `cli/mod.rs`, `docs/limits.md`). `kanban format-stream` records each
  `rate_limit_event` in a Claude stream-json transcript
  (`rate_limit_info.unifiedWindows.five_hour` / `seven_day`, `utilization`
  as a 0–1 fraction, `resetsAt` in Unix seconds) into the same bridge file
  the statusline uses, merged per window. Windows the event does not carry
  keep their previous reading. A board driven only by delegated `--print`
  sessions stays live without waiting for an interactive statusline or the
  usage endpoint.

## Verification coverage

- `wrapper_script_checks_out_the_worktree_before_the_agent`
- `add_worktree_is_unpopulated_until_populate_which_is_idempotent`,
  `snapshot_from_seeded_index_matches_working_tree`
- `claude_rate_limit_event_maps_unified_windows`,
  `claude_rate_limit_event_ignores_other_events`
- release quality gates listed below

# kanban4ai 0.6.12

Grok Build is a first-class agent backend. Delegated tasks can run `grok`
headlessly, and replies, telemetry, logs, and provenance reuse the Claude
Messages API path.

## Added

- **Grok Build backend** (`agent/backends.rs`, `agent/tmux.rs`,
  `core/config.rs`, `docs/config.md`). Built-in `agents.grok` launches
  `grok --output-format streaming-messages-json --verbatim [extra_args]
  [--model M] [--reasoning-effort E] --prompt-file <file>`. Headless mode is
  `--prompt-file`, not a trailing positional. Default `extra_args` is
  `--permission-mode bypassPermissions`. Default model is `grok-4.7`; the
  fallback list is `grok-4.7`, `grok-4.7-build-fast`, `grok-4.6`, and
  `grok-4.5`. Effort fallback is `low`/`medium`/`high`/`xhigh`. `agent_name`
  is ignored. Stdin is closed so a tmux pane is not extra prompt context.
  A missing `agents.grok` entry and `max_running_per_backend.grok: 2` are
  filled in by the usual default merge.
- **Live model catalog** (`agent/backends.rs`, `docs/config.md`,
  `docs/data-model.md`). The create/edit dialog treats grok like the other
  catalog backends. `grok models` supplies launchable ids (`*`, `-`, and `+`
  bullets; a trailing `(default)` is not part of the id), and
  `~/.grok/models_cache.json` (`GROK_HOME` when set) supplies each model's
  `reasoning_efforts`. A failed CLI still falls back to that cache. Hidden
  cache models are omitted. Recent launches are recorded in
  `.kanban/recent_models`.
- **Shared Messages API capture** (`core/reply.rs`, `core/telemetry.rs`,
  `core/provenance.rs`, `core/operations.rs`, `docs/agent-io.md`).
  `streaming-messages-json` is harvested with the claude stream parser, and
  the wrapper reformats it through `kanban format-stream`. Provenance records
  grok tool ids `read_file`, `search_replace`, `grep`, `list_dir`,
  `web_search`, `web_fetch`, and `run_terminal_cmd`. Live telemetry also
  accepts `todo_write`. The manifest backend stays `grok`.
- **Resume** (`agent/backends.rs`, `tui/app.rs`). Automatic relaunches pass
  `grok --resume <uuid>` only for a `session_id` harvested from the
  transcript. Opening a stopped grok session in the TUI uses the same
  `--resume` flag.
- **Limits mapping** (`core/limits.rs`, `docs/limits.md`). The grok backend
  spends the grok subscription directly, so executor-pool headroom applies
  to it the same way it already did for catalog `xai/*` and `grok*` models.

## Verification coverage

- `grok_launch_plan_uses_prompt_file_and_reasoning_effort`,
  `grok_auto_relaunch_resumes_native_session`,
  `grok_models_text_lists_ids_and_ignores_prose`,
  `grok_models_cache_skips_hidden_and_sorts_efforts`
- `grok_tool_ids_are_harvested_like_claude_tools`,
  `claude_gathers_every_assistant_message_and_ignores_result` (grok path)
- `provider_for("grok", …)` and default `max_running_per_backend.grok` is 2
- release quality gates listed below

# kanban4ai 0.6.11

Grok remaining no longer goes n/a on a live billing period that omits
`creditUsagePercent`, and the limits row drops the unused yolo provider.

## Fixed

- **Grok billing without `creditUsagePercent` stays Ready**
  (`core/limits.rs`, `docs/limits.md`). The credits endpoint often
  returns a live `currentPeriod` without `creditUsagePercent`; requiring
  that field made grok Unavailable. Used percent now falls back to
  `productUsage` (`GrokBuild` first), and a live period with no percent
  is 0% used rather than n/a. An expired OIDC token (`expires_at`,
  5-minute skew) is renewed with `grok models` on the background fetch
  as well as on a click; a 401 retries the same way.

## Changed

- **Yolo is no longer a limits provider** (`core/limits.rs`,
  `tui/limits.rs`, `tui/board.rs`, `cli/mod.rs`, `docs/limits.md`,
  AUR `optdepends`). The row and `kanban limits` cover claude, codex,
  grok, zai, and synthetic. `yolo*` models no longer map to a
  subscription segment.

## Verification coverage

- `grok_billing_without_percent_uses_the_live_period`,
  `grok_billing_falls_back_to_grok_build_product_usage`,
  `grok_billing_reads_wrapped_and_string_percents`,
  `grok_token_needs_refresh_reads_expires_at`
- release quality gates listed below

# kanban4ai 0.6.10

Two release fixes: safer Codex subscription probing and corrected
drag-and-drop chaining direction.

## Fixed

- **Codex subscription probing uses `-a never`** (`core/limits.rs`,
  `docs/limits.md`) so the read-only app-server probe never requests command
  approval.
- **Drag-and-drop chaining follows the drop target** (`tui/app.rs`,
  `tui/board.rs`, `tui/tests.rs`, `docs/tui.md`). Dropping a card onto another
  card now makes the dragged card wait for the card under the pointer, with
  status text, help, documentation, and regression coverage matching that
  direction.

## Verification coverage

- `dropping_a_card_onto_another_card_chains_the_two_tasks`
- release quality gates listed below

# kanban4ai 0.6.9

Per-task readonly mode for delegated agents, and a drag&drop overhaul
that turns a mouse drop into a full run action instead of a bare move.

## Added

- **Readonly tasks** (`core/models.rs`, `core/operations.rs`,
  `cli/mod.rs`, `agent/prompt.rs`, `docs/cli.md`,
  `docs/data-model.md`). `kanban create --readonly` and the task
  dialog's Readonly checkbox mark a task so its delegated agents
  investigate and report through kanban4ai only: the agent prompt
  forbids creating, editing, deleting, or moving any project file —
  including plans, generated files, and build artifacts — and any
  command that writes into the project, while board operations
  (context, suggest, ask, done) remain fully available. `kanban show`
  prints `Readonly: on` and the task JSON exposes the `readonly`
  field. The frontmatter key is omitted while false, so legacy task
  files round-trip unchanged.
- **Drag&drop runs the column** (`tui/app.rs`, `tui/board.rs`,
  `tui/card.rs`, `docs/tui.md`). The lifted card now rides the cursor
  at its grab offset while its slot keeps a dash-dot placeholder, so
  no other card shifts during a drag, and every column the pointer
  crosses lights up as a drop zone. Drops carry the run semantics of
  the landing column: empty space in In Progress moves and queues the
  task for the dispatcher, To Do/Done move it and stop its agent,
  Review stops it and starts every task chained to it, and a drop
  onto another card chains that card after the dragged one (the chain
  start ignores the `auto_launch_chained` rule — the drop is an
  explicit human request).
- **`S` opens the usage-stats report in the Russian layout too**
  (`tui/app.rs`, `docs/tui.md`). The board shortcut now also accepts
  `Ы`, matching the rest of the keyboard bindings.

## Verification coverage

- `create_can_mark_a_task_readonly`,
  `readonly_task_prompt_forbids_project_writes_but_allows_board_output`,
  `new_task_mode_toggles_save_on_the_task`
- `board_mid_drag_snapshot`,
  `every_column_under_the_pointer_lights_up_during_a_drag`,
  `dropping_a_card_into_in_progress_queues_it`,
  `dropping_a_card_into_review_starts_every_chained_task`,
  `dropping_a_running_card_back_into_todo_stops_its_agent`,
  `dropping_a_card_onto_another_card_chains_the_two_tasks`,
  `projects_russian_uppercase_yeru_opens_stats`
- `cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`,
  `cargo test --locked`, `cargo build --release --locked`, and
  `sh scripts/test-packaging.sh`

# kanban4ai 0.6.8

Six popular color themes join the built-in TUI palette.

## Added

- **New TUI themes** (`tui/theme.rs`, `tui/tests.rs`,
  `docs/config.md`). Project Settings and the `Ctrl+T` quick-toggle now
  also offer `catppuccin-mocha`, `tokyo-night`, `rose-pine`, `kanagawa`,
  `one-dark`, and `github-dark`. The quick-toggle cycle wraps from
  `github-dark` back to `dark`.

# kanban4ai 0.6.7

Project Settings now offers every built-in theme, and two agent-facing
regressions are fixed: upstream digests no longer spend their budget on the
harvested chat reply, and agents never run a superseded binary after an
in-place update.

## Added

- **Popular TUI themes** (`tui/theme.rs`, `tui/app.rs`,
  `docs/config.md`). Project Settings and the `Ctrl+T` quick-toggle now
  list all built-in themes: `dark`, `light`, `nord`, `green`,
  `solarized` (Solarized Light), `solarized-dark`, `dracula`, and
  `gruvbox-dark`. Legacy aliases `textual-dark`, `textual-light`,
  `nordic`, and `solarized-light` keep working through
  `Theme::normalize_name`.

## Fixed

- **Upstream digests carry context notes, not the chat reply**
  (`agent/prompt.rs`). When a run also recorded explicit
  `kanban context` entries, the harvested whole-session reply
  (`author: agent-reply`) is now skipped: being the newest message, it
  spent the whole budget and evicted exactly the compact notes the
  digest exists to hand downstream. A reply with no recorded context is
  still forwarded.
- **Agents never run a superseded binary** (`core/update.rs`,
  `agent/tmux.rs`). Once an install or self-update replaces the binary in
  place, `/proc/self/exe` reads `… (deleted)`. Both the updater and the
  agent wrapper now resolve the stripped path first, so agent callbacks
  (`context`, `done`, `agent-exit`, …) run the fresh build instead of a
  stale `… (deleted)` file left beside it.

## Verification coverage

- `project_settings_offers_all_builtin_themes`,
  `normalizes_legacy_and_friendly_theme_names`,
  `every_builtin_theme_has_a_distinct_background`,
  `quick_toggle_visits_all_builtin_themes`
- `the_upstream_digest_skips_the_harvested_reply_when_context_was_recorded`,
  `the_upstream_digest_keeps_the_reply_when_it_is_the_only_result`
- `resolve_callback_binary_prefers_the_fresh_path_over_a_literal_deleted_file`,
  `resolve_callback_binary_falls_back_to_a_literal_deleted_file`
- `cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`,
  `cargo test --locked`, `cargo build --release --locked`, and
  `sh scripts/test-packaging.sh`

# kanban4ai 0.6.6

Orchestrated plan nodes no longer inherit the planner's large model. A
role-less node lands on the cheap executor pool, so subtasks can fail over
instead of every child running opus/high because the planner did.

## Changed

- **Plan nodes default to the cheap executor pool** (`core/config.rs`,
  `core/operations.rs`, `core/graph.rs`, `agent/prompt.rs`, `docs/config.md`,
  `docs/orchestration.md`; `tests/graph_test.rs`). An orchestrated node with
  no `role:` used to copy the planner's own backend/model/effort. The planner
  runs on a large model because planning is hard, so every subtask inherited
  that assignment — and because the copy looked like an explicit per-task
  pick, `apply_executor_pool` refused to touch it. New
  `orchestration.orchestrator.default_role` (`cheap` | `middle` | `inherit`,
  default `cheap`) picks what a role-less node is assigned. The non-empty
  executor pools are addressable as role profiles: plan validation accepts
  them, the orchestrator prompt lists their contents and names the default,
  and `apply_plan` materializes candidate #0. A candidate is the node's whole
  assignment; an unset field is the backend's default, not the planner's
  value. `inherit` keeps the pre-0.6.6 copy. A `cheap`/`middle` value with no
  candidates behind it falls back to inherit.

## Verification coverage

- role-less nodes land on cheap candidate #0 and do not glue the planner's
  effort onto it; `role: middle` is accepted as a pool name
  (`tests/graph_test.rs`:
  `planned_nodes_default_to_the_cheap_pool_instead_of_the_planners_model`)
- `default_role: inherit` still copies the planner
  (`tests/graph_test.rs`: `default_role_inherit_keeps_the_planners_assignment`)
- the orchestrator prompt lists pool contents and the unset-role default
  (`tests/graph_test.rs`:
  `the_orchestrator_prompt_lists_the_executor_pools_and_the_default_role`)

# kanban4ai 0.6.5

The board starts work on a provider that still has quota, and can wait until
a clock time: limit-aware executor pools pick a live candidate before launch
instead of dying on a 429, a planned `launch_at` enqueues a To Do card when
that local time comes due, and Project Settings split into four tabs so the
executor roster is its own page.

## Added

- **Limit-aware executor pools** (`core/executors.rs`, `core/operations.rs`,
  `core/scheduler.rs`, `core/limits.rs`, `core/config.rs`, `core/daemon.rs`,
  `docs/config.md`, `docs/orchestration.md`, `docs/limits.md`;
  `tests/config_test.rs`, `tests/operations_test.rs`). New
  `orchestration.executors` holds two ordered candidate lists — `cheap` (the
  executor default for tasks whose launch settings still match the board
  defaults) and `middle` (opt-in via `role_profile: middle`) — each at most
  three entries, in either `roles` spelling. Before a launch the dispatcher
  walks the pool against the *cached* limits snapshot only: the first
  candidate whose provider is at or above the floors
  (`thresholds.week_percent` 5, `thresholds.five_hour_percent` 15, inclusive)
  is materialized onto the task the same way `advance_role_roster` is. An
  explicit per-task assignment always wins. When every candidate is blocked
  the task parks at the earliest reset plus `ask_grace_secs` (no crash-
  restart cost, no crash notification) and the board posts one
  `kanban:executor-pool` question whose variants are the other providers that
  still pass; an answer or the deadline, whichever comes first, runs the
  task. The daemon tick now warms the limits cache so a headless pump has
  numbers to read. The post-mortem 429 ladder is unchanged.
- **Planned launches** (`core/models.rs`, `core/scheduler.rs`, `core/timefmt.rs`,
  `core/storage.rs`, `cli/mod.rs`, `tui/dialogs.rs`, `docs/orchestration.md`,
  `docs/cli.md`, `docs/tui.md`; `tests/operations_test.rs`, `tests/cli_test.rs`,
  `tests/storage_test.rs`). A To Do task may carry `launch_at` — the next
  local occurrence of an HH:MM — set from the task form's "Planned launch"
  checkbox or `kanban create --launch-at HH:MM`. Every pump, before the queue
  walk, `due_launches()` enqueues schedules that have come due through the
  normal `queue_run` path (same caps, claiming, crash-restart) and consumes
  the field, so a task launches at most once per schedule. With the queue off
  the scan is a no-op and the time stays on the task. The card shows
  `🕐 HH:MM` while pending; `kanban check-sessions` reports the step.

## Changed

- **Tabbed Project Settings** (`tui/dialogs.rs`, `tui/app.rs`, `docs/tui.md`).
  `s` on Board/Detail is four tabs — Common, Designer, Reviewer, Executor —
  with Left/Right switching (wrapping; skipped inside text inputs and
  filtered selectors), clickable labels, and one Save for the whole dialog.
  A validation error flips to the tab that owns the field. The Executor tab
  holds the six ordered pool slots (filterable `backend/model` selectors
  annotated with live quota numbers and `(out of quota)`), the resolved
  `next:` line, and the two quota floors.
- **Answer panel and form sizing** (`tui/detail.rs`, `tui/dialogs.rs`,
  `tui/app.rs`). Left/Right in the detail answer panel edit the custom
  answer; question switching is explicit previous/next buttons under the
  variants. Multiline textareas jump to line start/end at wrap boundaries.
  The task-form description cap is 15 lines and the chain selector is pinned
  to 4..=8 rows so a long chain list cannot crowd out the description.
- **Role-colored live cards** (`tui/card.rs`, `docs/tui.md`). A live design
  or review session gets a bold `▶ running` row under the badges — blue for
  designer, purple for reviewer — and the token/cost stats line uses the
  same color; executor cards keep the green badge-only look.
- **Text-pager scroll speedups** (`tui/app.rs`, `tui/board.rs`, `docs/tui.md`).
  Shift+Up/Down moves the stats report and every other text pager by 3 rows,
  Ctrl+Up/Down by 10; plain arrows stay at 1.

## Verification coverage

- executor-pool parse, size cap, unknown-backend warning, threshold bounds
  (`tests/config_test.rs`: `executor_pools_parse_both_candidate_spellings`,
  `executor_pools_reject_more_than_three_entries`,
  `executor_pools_warn_on_unknown_backend`,
  `executor_pool_thresholds_must_be_percentages`)
- pool walk materializes the next candidate, never overrides an explicit
  assignment, parks with a question and no crash cost, and lets answer or
  deadline win (`tests/operations_test.rs`:
  `executor_pool_skips_blocked_candidate_and_materializes_next`,
  `executor_pool_never_overrides_an_explicit_assignment`,
  `executor_pool_parks_blocked_task_with_question_and_no_crash_cost`,
  `executor_pool_answer_materializes_provider_and_clears_the_park`,
  `executor_pool_deadline_wins_and_withdraws_the_question`)
- planned launch queues a due To Do, leaves the future alone, stays inert
  when the queue cannot dispatch, and round-trips off the frontmatter while
  unset (`tests/operations_test.rs`:
  `due_launches_queues_a_due_todo_task_and_consumes_the_schedule`;
  `tests/storage_test.rs`:
  `launch_at_round_trips_and_stays_off_the_frontmatter_while_unset`)
- inclusive quota floors (`src/core/limits.rs`:
  `has_headroom_boundaries_are_inclusive`)
- full `cargo test --locked`, `cargo clippy --all-targets -- -D warnings`,
  `cargo build --release --locked`, `sh scripts/test-packaging.sh`,
  `sh scripts/token-budget.sh`

# kanban4ai 0.6.4

The board learns to plan in graphs: a task can wait on its dependencies (an
AND-join over Review-or-Done), an orchestrator mode decomposes one task into a
planned DAG of subtasks, nodes fail over across a named model roster when a
provider caps out, and a crashed run raises a desktop alarm instead of failing
silently.

## Added

- **Task dependencies — the DAG** (`core/graph.rs`, `core/operations.rs`,
  `core/scheduler.rs`, `core/models.rs`, `core/storage.rs`,
  `docs/orchestration.md`, `docs/cli.md`; `tests/graph_test.rs`).
  `kanban depends TASK-310 [--on TASK-NNN ...] [--clear]` and the repeatable
  `kanban create --depends-on TASK-NNN` maintain `Task.depends_on`. A
  dependency is an AND-join: the node cannot start until every listed task has
  reached Review or Done. The edge is pulled, not pushed —
  `dispatch_ready_dependents()` runs in every daemon / TUI / `check-sessions`
  pump before the queue dispatch and hands ready To Do tasks to the normal
  cap-checked queue, so a wide fan-out cannot bypass the concurrency caps. A
  dependency whose task no longer exists counts as satisfied and is reported
  in the thread note (`missing: TASK-nnn`). Cycles are refused at write time
  by a DFS over the whole board plus the proposed edges, naming the path —
  acyclicity is the termination guarantee. The edge also carries context: the
  node's prompt opens with an *Upstream results* section built from each
  dependency's recorded context and harvested final reply, compacted by the
  existing rule-based compaction and capped by
  `orchestration.orchestrator.upstream_budget_chars` (split across the
  dependencies), with the task's `needs` contract printed above it. Legacy
  boards load untouched — the new task fields default and the golden fixtures
  still round-trip (`tests/golden_compat.rs`).
- **Orchestrator mode** (`agent/prompt.rs`, `core/operations.rs`,
  `docs/orchestration.md`). A per-task opt-in (`use_orchestrator` — the
  Orchestrator checkbox in the task form, `kanban create --orchestrator`);
  there is deliberately no board-wide switch. The task's first run enters a
  new `orchestrate` phase before any design pass, with a role-scoped
  orchestrator prompt carrying the DAG rules, the plan schema, the configured
  model rosters and the `max_subtasks` cap. The plan is submitted with
  `kanban plan <task> --file <plan.yaml>` and validated whole — unknown
  references, duplicate or colliding keys, cycles, unknown role profiles,
  size — before anything is created. Accepted, each node becomes a To Do task
  with its `depends_on` wired, its `needs` contract, its role profile and
  `parent_task`; the planner itself becomes the join node (`orchestrated:
  true`, `depends_on` every node it created), returns to To Do, and the
  graph's root nodes are queued immediately. Finishing without an accepted
  plan is refused; moving an orchestrated task back to To Do by hand drops the
  join so the next run plans again (subtask edges are never cleared this way).
  New config: `orchestration.orchestrator {max_subtasks: 12,
  upstream_budget_chars: 4000}`, and `orchestration.max_running_per_role`
  gains `orchestrator: 1`.
- **Role model rosters** (`orchestration.roles`, `docs/config.md`). Named,
  ordered backend/model candidates — plain `claude/haiku` strings or
  `{backend, model, effort}` maps — the orchestrator may assign to a node with
  `role:`. A node starts on the first candidate, materialized onto its own
  backend/model/effort/agent fields; when a run dies on a provider limit,
  `advance_role_roster` moves it to the next candidate and re-queues it
  immediately instead of parking it until the quota window rolls over. A
  failover spends no crash-restart step and `roster_index` is never reset
  automatically; with no candidate left, the normal crash-restart backoff
  takes over.
- **Role-scoped instructions** (`agent/prompt.rs`, `docs/orchestration.md`).
  `<board>/.kanban/instructions/<role>.md` (`orchestrator`, `designer`,
  `reviewer`, `executor`) is appended to that role's prompt only, when that
  role is actually launched — the opposite of AGENTS.md/CLAUDE.md, which every
  session pays for. Missing or empty files are skipped.
- **Crash notifications** (`core/notifier.rs`, `core/scheduler.rs`,
  `core/daemon.rs`, `docs/config.md`; `tests/scheduler_test.rs`). New
  `notifications.crash` (default true, urgency critical): every failure on the
  auto-restart path — non-zero exit, heartbeat timeout, failed launch — fires
  a desktop alert that names the scheduled retry and attempt, or says plainly
  that no automatic retry is configured, so a crashed task is never silent. A
  spent schedule keeps the stronger stranded notification.

## Changed

- **TUI** (`tui/card.rs`, `tui/detail.rs`, `tui/dialogs.rs`, `tui/app.rs`).
  To Do cards wearing `depends_on` show a graph-node badge, the detail view
  renders `Depends: …`, `Orchestrator: on` / `Orchestrator: planned` and the
  `needs` contract, the task form gains the Orchestrator checkbox, and the new
  phase shows as `◧ plan`.
- **Docs**: `docs/orchestration.md` documents the `orchestrate` phase, Task
  Dependencies, Orchestrator Mode and role rosters; `docs/cli.md`,
  `docs/config.md`, `docs/data-model.md` follow; `docs/research/dag-orchestration.md`
  records the design investigation.
- **Housekeeping**: the `update-app` maintainer skill lands under
  `.agents/skills/` with `docs/releasing.md` aligned, AGENTS.md/CLAUDE.md are
  trimmed, and the tracked AUR packaging metadata catches up to the published
  0.6.3-1.

# kanban4ai 0.6.3

Codex CLI joins the board as a first-class agent backend — non-interactive
launch, reply capture, token telemetry, and native conversation resume — and
the board gets sharper about what it remembers: usage stats split by model
provider, tasks saved as "Default" pin the launch settings they resolved to,
and the TUI keeps every registered board moving, not just the one on screen.

## Added

- **Codex CLI agent backend** (`agent/backends.rs`, `agent/prompt.rs`,
  `agent/tmux.rs`, `core/provenance.rs`, `core/reply.rs`, `core/telemetry.rs`,
  `core/operations.rs`, `docs/agent-io.md`, `docs/config.md`). Codex runs
  non-interactively as `codex exec --json` with the prompt file as the last
  argument, `-c model_reasoning_effort=E` carrying the task's reasoning
  effort and `--model` its model. Replies are captured from completed
  `agent_message` items (`item.completed` events; streamed `item.updated`
  partials are skipped), and token telemetry reads the cumulative
  `input_tokens`/`output_tokens`/`total_tokens` of `turn.completed`, with
  completed command executions providing last activity. Provenance
  harvesting records the Codex thread id, so automatic relaunches reopen the
  native conversation with `codex exec resume <thread-id> --json` instead of
  re-briefing a fresh one. `auto_launch.max_running_per_backend` gains a
  `codex` slot, the launch wrapper closes stdin for it (Codex may read extra
  prompt text from stdin even with a positional prompt), and the limits row,
  CLI docs, and README name the backend everywhere.
- **Provider breakdown in usage stats** (`core/stats.rs`, `docs/stats.md`).
  The Tokens, Time, and Tasks sections aggregate by provider next to
  backend, model, and project. Providers are derived at report time from the
  model id — the segment before its first slash (`openai/gpt-5.5` →
  `openai`, `zai/glm-4.7` → `zai`); a bare model id has no provider and
  lands in `unknown`. Nothing new is stored in the events file — existing
  logs report providers without re-recording.

## Changed

- **Saving "Default" pins the resolved launch settings** (`agent/mod.rs`,
  `core/operations.rs`, `docs/config.md`, `docs/tui.md`). Creating or saving
  a task with Default backend/model/effort/agent selected snapshots the
  board's current defaults onto the task — including the selected backend's
  configured model, effort, and agent — so a later change to the board
  defaults never silently rewrites an existing task's launch.
- **The TUI pumps every registered board** (`tui/app.rs`,
  `docs/orchestration.md`). `App::tick` now drives the daemon's store-wide
  tick — queue dispatch, crash-restart deadlines — across all registered
  projects from any screen, not only the board in view; an unregistered
  in-place board keeps the local throttled dispatch fallback. With no TUI
  open, the `kanban daemon` looping form remains the headless clock.

## Verification coverage

- codex launch plan, reasoning-effort wiring, and native-thread relaunch
  (`tests/agent_test.rs`: `codex_launch_plan_uses_exec_json_and_reasoning_effort`,
  `codex_auto_relaunch_resumes_native_thread`)
- default snapshot on create and update, including the selected backend's
  configured model/effort/agent (`tests/operations_test.rs`:
  `create_and_update_snapshot_default_launch_settings`,
  `default_snapshot_uses_the_selected_backend_config`,
  `default_snapshot_picks_up_configured_effort_and_agent`)
- store-wide tick advances retry deadlines on registered boards from the
  Projects screen (`src/tui/tests.rs`:
  `projects_screen_ticks_retry_deadlines_on_registered_boards`)
- provider derivation from model ids (`src/core/stats.rs`:
  `model_provider_is_the_first_slash_segment`)
- full `cargo test --locked`, `cargo clippy --all-targets -- -D warnings`,
  `cargo build --release --locked`, `sh scripts/test-packaging.sh`,
  `sh scripts/token-budget.sh`

# kanban4ai 0.6.2

The board starts counting what the agents cost — tokens and time — and the
Projects list gets sharper about what its rows mean: paused work is visible,
the smart ordering follows what you see, and the status bar stops pretending
to be buttons.

## Added

- **Usage statistics** (`core/stats.rs`, `core/session.rs`, `core/scheduler.rs`,
  `core/operations.rs`, `cli/mod.rs`, `tui/projects.rs`, new `docs/stats.md`).
  The board appends one small JSON line per project to
  `.kanban/stats/events.jsonl` at state transitions it already drives — a
  session starting or closing (which also tallies the session's final tokens
  from its transcript), a declared wait, a queue entry, a crash-restart
  backoff. No agent ever writes to it. The report — `kanban stats`, or `S` on
  the Projects screen — shows tokens and running time by backend, model, and
  project for all time, this month, and this week. The grand running-time
  total is a wall-clock union of concurrent spans, so two agents running at
  once don't double the clock; the per-backend/model/project breakdowns are
  honest plain sums. An all-time Tasks section adds task counts and per-task
  averages by backend/model.
- **`smart_name` project sort** (`core/global.rs`, `tui/projects.rs`,
  `docs/config.md`). The smart tiers — unread work first, then projects with
  live agents — now support alphabetical order by display name within each
  tier. `smart` itself changed slightly: its final tier follows most recently
  opened (the visible "Last opened" column) instead of creation date.
- **Paused-agent indicator** (`tui/projects.rs`, `docs/tui.md`). The Projects
  list's Agents column shows `⏸N` for tasks that hold no running slot —
  queued, retrying after a crash, or parked in a declared wait — while `▶N`
  counts only agents actually running.

## Changed

- **The status bar is no longer clickable** (`tui/board.rs`, `tui/app.rs`,
  `docs/tui.md`). It is an informational hotkey panel: nothing in it reads as
  a button, and it registers no hitboxes. Global Settings remains on `s`.

## Verification coverage

- stats: a closed running span tagged with the backend, a closed queued span
  across dispatch, a waiting span that closes the running one, and a closed
  retry span after crash backoff (`tests/scheduler_test.rs`:
  `dispatch_and_stop_record_a_closed_running_span_tagged_with_the_backend`,
  `queue_run_then_dispatch_records_a_closed_queued_span`,
  `declare_waiting_then_stop_records_a_waiting_span_and_closes_the_running_one`,
  `crash_restart_backoff_records_a_closed_retry_span`)
- status bar renders as plain info with no hitboxes
  (`src/tui/tests.rs`: `wide_board_status_bar_is_not_clickable`,
  `phase_seven_status_bar_is_contextual_and_not_clickable`)
- Projects rows show paused agents beside running ones, and both smart
  orderings sort their tiers correctly (`src/tui/tests.rs`:
  `project_row_shows_paused_tasks_next_to_running_agents`,
  `projects_screen_smart_sort_orders_tiers_by_last_opened`,
  `projects_screen_smart_name_sort_orders_tiers_by_display_name`)
- `smart_name` survives a config round-trip (`src/core/global.rs` tests)
- full `cargo test --locked`, `cargo clippy --all-targets -- -D warnings`,
  `cargo build --release --locked`, `sh scripts/test-packaging.sh`,
  `sh scripts/token-budget.sh`

# kanban4ai 0.6.1

Relaunches stop paying twice: automatic relaunches of pi/omp agents now reopen
the backend's own conversation instead of re-briefing a fresh one, and the
fixed prompt text that every delegated session carries got smaller.

## Added

- **Native conversation resume for pi/omp relaunches** (`agent/backends.rs`,
  `agent/prompt.rs`, `core/operations.rs`). Crash restarts, queue resumes, and
  wake-after-answer relaunches look up the task's most recent completed
  session with a recorded backend conversation id (provenance manifest, same
  backend) and reopen it — pi via `--session <id>`, omp via `--resume <id>`
  — instead of starting a fresh conversation. The relaunch sends a small
  follow-up prompt (`build_resume_prompt`) that carries only the new board
  session identity, the finish command for the role, and the thread delta
  since the previous session; the backend already holds the original task,
  rules, and tool history. Provenance is harvested before exit
  reconciliation, so the just-finished conversation id is available when the
  successor launch is built. Human-started resets are never resumed.
- **`kanban ask-form --help` documents the schema**
  (`cli/mod.rs`). The strict YAML form schema moved into the command's help
  text, so agents are pointed at it instead of carrying the example in every
  prompt.

## Changed

- **Slimmer delegated-agent prompts** (`agent/prompt.rs`). The detach/waiting
  guidance and the ask-form example were condensed to a couple of lines that
  reference `--help`; every session prompt (executor, designer, reviewer)
  shrinks accordingly.
- **No double replay of a run's reply** (`agent/prompt.rs`). When a captured
  whole-session reply repeats context that the same run already posted
  explicitly, the reply is skipped and only the concise context record is
  replayed into the next prompt.

## Docs and tooling

- **`AGENTS.md` cut from ~1.6k lines to a project shape**
  (`AGENTS.md`, `docs/*`, `scripts/token-budget.sh`). Long-form reference
  moved into `docs/` (data model, CLI, config, orchestration, worktrees, TUI,
  limits, agent I/O, releasing, token profile), loaded on demand; the
  auto-loaded file keeps only architecture, rules, and a doc map.
  `scripts/token-budget.sh` keeps the auto-loaded files small.
- **Token profiler** (`scripts/profile-tokens.py`,
  `docs/token-profile.md`). Measures what the board and `AGENTS.md` actually
  cost an agent from the run history in `.kanban/logs/`, per stage and
  cross-project.

## Verification coverage

- relaunch reopens the native conversation with the delta prompt
  (`tests/agent_test.rs`: `pi_family_auto_relaunch_resumes_native_conversation_with_delta_prompt`)
- captured reply not replayed when the run posted explicit context
  (`tests/agent_test.rs`: `full_prompt_does_not_replay_agent_reply_when_same_run_posted_context`)
- full `cargo test --locked`, `cargo clippy --all-targets -- -D warnings`,
  `cargo build --release --locked`, `sh scripts/test-packaging.sh`,
  `sh scripts/token-budget.sh`

# kanban4ai 0.6.0

Three board-workflow features: duplicate a task with a keystroke, reach
backend/model/effort/persona settings through one nested popup, and a tighter
default persona list.

## Added

- **Copy task** (`core/operations.rs`, `tui/app.rs`). `Ctrl+C` on a selected
  board or detail task duplicates it under a fresh ID in the same column —
  title, description, assignment, and the sidecar thread come along; run
  bookkeeping does not (`session`, run phase, restart counters, and
  worktree/branch/integration state are cleared, so a copy never inherits a
  live agent or an isolated checkout). `Ctrl+C` twice within 3 seconds still
  quits when no task is selected, and the help overlay says which of the two
  the key does.

## Changed

- **Nested `Agent settings` popup** (`tui/dialogs.rs`). The flat
  Backend/Model/Effort/Agent rows in the task create/edit dialogs and Project
  Settings became one launcher row that opens a nested popup (per slot: the
  task's own executor settings, the designer bot, the reviewer bot). The popup
  opens on Enter or a click on the row, saves or restores the exact opening
  state, and the parent form keeps Designer, Reviewer, and Chain-to controls.
  The legacy `Interactive` checkbox left the TUI dialogs — TUI-created tasks
  are non-interactive and edits leave an existing value untouched; the CLI
  `--interactive` option and the stored YAML field remain supported.
- **Agent prompts ask sooner** (`agent/prompt.rs`). Delegated agents are now
  told to ask whenever clarification is needed instead of only "if blocked",
  and an `interactive` task's prompt states the `kanban ask --wait` guidance
  explicitly.

## Removed

- **`hephaestus` persona** (`core/config.rs`): dropped from the default
  opencode `agent_options`.

## Verification coverage

- `copy_task` round-trip, run-state stripping, and thread copy
  (`tests/operations_test.rs`)
- agent-popup open/save/cancel, launcher click, snapshot updates for the
  create/edit/settings dialogs (`src/tui/tests.rs` and snapshots)
- interactive prompt paragraph in `tests/agent_test.rs`
- full `cargo test --locked` and `cargo clippy --all-targets -- -D warnings`

# kanban4ai 0.5.9

opencode's `openai/*` models spend the same ChatGPT subscription as the codex
CLI, but the board had no visibility into that quota and no way to react to it
being spent. This release makes codex a visible provider again and teaches
crash-restart to wait for the quota window instead of retrying blind.

## Added

- **codex is a visible provider again** (`core/limits.rs`). It reports the
  OpenAI subscription behind both the codex CLI and opencode's `openai/*`
  models, since they spend the same quota. Live numbers come from the codex
  app-server JSON-RPC (`account/rateLimits/read`), polled on its own 300s
  interval since the exchange costs no usage; the newest `rollout-*.jsonl`
  under `~/.codex/sessions/` is the offline fallback. A run that 429s with a
  `usage_limit_reached` error hands its `x-codex-*` response headers to the
  cache directly, so a machine that only ever drives OpenAI through opencode
  still gets numbers on the row.

## Changed

- **Crash-restart waits for a spent quota instead of retrying blind**
  (`core/operations.rs`, `core/scheduler.rs`). A crash whose transcript names
  a `retry_at` — decoded from the 429 body, codex reset headers, or
  `retry-after` — is rescheduled for that moment (floored a minute out, capped
  at 24h) instead of stepping through the usual backoff ladder, so an openai
  task no longer relaunches every minute into the same exhausted window.

## Verification coverage

- `codex_usage_headers_read_both_windows` and related `parse_codex_usage_headers`
  cases (both windows, string-typed header values, absolute vs. relative reset)
- `crash_restart_plan` returning `Backoff`/`Skip`/`After` for the corresponding
  transcript error shapes
- `schedule_crash_restart_at` honoring a named retry time, floor, and 24h cap

# kanban4ai 0.5.8

The yolo subscription is back on the limits row, a captured agent reply keeps
its conclusion instead of its opening, and the thread no longer pre-highlights
its last message.

## Added

- **yolo returns to the limits row** (`core/limits.rs`). The endpoint publishes
  counters but no quota — `limits.requests` and `remaining.requests` are `null`
  on the current plans — so the ceiling comes from the plan itself: the
  40,000,000-token rolling day of Standard pressure (`YOLO_DAILY_TOKEN_LIMIT`).
  Only that single `24h` window is drawn; spend is the larger of the key's own
  rolling-24h total and the project's UTC-day total, each a lower bound on the
  real rolling day, so the row never promises capacity that is already gone.
  The window is `rolling` with no reset countdown, and the key never expires,
  so the segment needs no click refresh.

## Changed

- **Agent replies keep their ending.** The thread budget for a run's captured
  answer is now spent from the *last* message backwards instead of clamping the
  head: a long run loses its opening planning chatter rather than the answer it
  finished on. Earlier messages are additionally capped by the new
  `agent_reply_message_max_chars` threshold (default 8192) so one mid-run wall
  of text cannot crowd out the rest, cuts land on a line boundary where there is
  one, and both truncation markers name `.kanban/logs/<session>.log` where the
  full text still lives.
- **The thread no longer pre-highlights its last message.** Opening a task still
  pins the first line of the last visible message as high as possible without
  blank rows under the thread, but that message is no longer painted in the
  selection colour, so the conversation reads as history instead of a fresh
  selection.

## Verification coverage

- `parse_yolo_usage`, `find_yolo_key`, `is_yolo_provider` (yolo limits row)
- `budget_is_spent_from_the_last_message_backwards`,
  `agent_reply_budget_keeps_the_last_message_and_drops_early_chatter`
- TUI detail test asserting `thread_selected.is_none()` on open
- `cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`,
  `cargo test --locked`, `cargo build --release --locked`, and
  `sh scripts/test-packaging.sh`

---

# kanban4ai 0.5.7

A quieter status line and a cleaner thread: codex/yolo leave the limits row,
kanban's own audit notes can be hidden, and two `.kanban`-directory bugs are
fixed.

## Added

- **Hide kanban's own thread messages** (`tui.hide_kanban_messages`, default
  `false`). A Project Settings checkbox (and the config key) filters the
  task-detail thread's kanban-authored audit notes from the display — they
  stay on the sidecar thread, so nothing is deleted. Opening a task now pins
  the first line of the last visible message as high as possible without
  blank rows under the thread; a thread that already fits stays at scroll 0.

## Changed

- **codex and yolo are gone from the limits row** and from `kanban limits`.
  The codex subscription is paused, so its readers and app-server RPC client
  stay compiled and tested but it is neither fetched nor displayed; yolo is
  removed from the board's provider set entirely. Remaining providers:
  claude, grok, zai, synthetic.

## Fixed

- **Agent launches could litter the work folder with `.kanban/logs`.** The
  tmux wrapper's log directory fell back to a relative `.kanban/logs` path,
  so the `mkdir -p` in the wrapper ran after `cd` into the work folder.
  The wrapper now always creates the absolute log directory under the data
  root.
- **Read-only kanban commands created `.kanban/threads`.** `ThreadManager`
  created the threads directory as a constructor side effect, so merely
  resolving or reading a project could create board directories (and, for
  operations on other folders, a local `.kanban`). The directory is now
  created only when a thread is actually saved.

## Verification coverage

- `hide_kanban_messages_filters_thread_but_keeps_sidecar`
- `settings_save_persists_hide_kanban_messages`
- `opening_long_thread_pins_last_message_without_blank_tail`
- `opening_short_thread_does_not_scroll`
- `opening_tall_last_message_puts_header_at_top`
- `opening_with_filter_pins_last_visible_message`
- `new_does_not_create_kanban_directories`
- `create_context_and_heartbeat_do_not_create_local_kanban`
- `for_project_ops_do_not_create_a_local_kanban`
- `cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`,
  `cargo test --locked`, `cargo build --release --locked`, and
  `sh scripts/test-packaging.sh`

---

# kanban4ai 0.5.6

Unread Review work is yellow again; reading a card clears it.

## Fixed

- **Review cards were always yellow after 0.5.5.** Completed-by-agent work
  should only highlight while it is unread. A new Review task
  (`review_unseen`) gets a yellow border, a `●` on the card, and a `●` on
  the projects list. Opening the card is the human-read signal: both the
  yellow and the projects notifier go out. Focus and hover on an unread
  card stay yellow so selection does not hide the notifier.

## Verification coverage

- `unseen_review_cards_use_the_yellow_notifier_border`
- `seen_review_cards_drop_the_yellow_notifier_border`
- `focused_unseen_review_card_stays_yellow`
- `opening_review_detail_clears_the_unseen_notifier`
- `appending_agent_reply_context_keeps_review_unseen`
- `cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`,
  `cargo test --locked`, `cargo build --release --locked`, and
  `sh scripts/test-packaging.sh`
