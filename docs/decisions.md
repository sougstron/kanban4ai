# Project decisions — stale age

Project decision files are a separate slice. This page is the contract for the
store setting that marks an active rule stale, and for how agents are told to
read those rules. It does not define the decision file format.

## Config API

The threshold is a top-level key in `<store>/config.yaml` (`GlobalConfig`),
next to `archive_retention_days`. It is not a local-config section
(`core::sync::local_config_sections` does not list it), so sync replicates it
the same way it replicates archive retention. A core store backup already
includes `config.yaml`, so the threshold is preserved and restored with the
store. Decision files themselves are not covered here.

|Piece|Value|
|---|---|
|YAML key|`decision_stale_days`|
|Rust field|`GlobalConfig.decision_stale_days: Option<u32>`|
|Missing key|`GlobalConfig::decision_stale_days()` returns `DEFAULT_DECISION_STALE_DAYS` (`60`)|
|`0`|warning off; `decision_age_is_stale` is always false|
|Save|`ProjectStore::save_global_config`; TUI writes `Some(parsed)`|
|Predicate|`core::global::decision_age_is_stale(updated_at, now, stale_days)`|
|List/show mark|`DECISION_STALE_MARK` (`"stale"`)|

Load the threshold with `ProjectStore::load_global_config()?.decision_stale_days()`.
Do not read it from a project's `.kanban/config.yaml`.

`decision_age_is_stale` is stale when `stale_days > 0` and
`(now - updated_at).num_days() >= stale_days`. That is whole UTC days, the
same truncation archive expiry uses. An age equal to the threshold is stale.
A future `updated_at` is not. Callers pass the decision's `updated_at` and
the current time; this setting does not scan decision files itself.

## TUI

Global Settings → Common, directly under **Archive retention, days (0 = off)**:

- Field: `DialogField::DecisionStaleDays`
- Label: **Decision stale, days (0 = off)**
- Default text on open: the stored value, or `60` when the key is missing
- Save rejects a non-integer with `Decision stale days must be a non-negative number of days` and leaves the dialog open
- Project Settings does not show this field

Project Settings → Decisions paints the last-change date of every rule red
once it is stale, **whatever its status** (an explicit requirement: a draft or
a superseded rule untouched that long is worth a look too). Only the
agent-facing `stale` mark below is limited to active rules. The editor's
refused save or delete (the record changed elsewhere while it was open)
keeps the form and its input and tells the user to close and reopen the
record.

## CLI contract for `decision list` / `decision show`

`decision list` and `decision show` must:

- read the threshold from the store global config, not from the project config
- print text `decision list` rows as `ID  Status  title — summary  [tags]`, so the summary is read with the title (the index does the same for untagged rules)
- mark an **active** rule stale when `decision_age_is_stale(updated_at, now, threshold)` is true
- append the word `stale` on text `decision list` rows, and set JSON `"stale": true` or `false`
- include the same mark on `decision show` text and JSON
- not mark draft, superseded, or other non-active rules stale
- treat `0` as never stale

`kanban guide` names `decision` in the command list for agent, subagent,
orchestrator, and planner because that subcommand exists. The prose also tells
the role to run `decision list --all --tag` and `decision show` when the
index is not empty. An empty index is one line in the prompt: do not run
`decision index`.

## Agent contract

Every role, including a resumed session and a subagent, sees the decision
index in the prompt before other work. Prompts do not embed rule bodies.
They do not ask for `decision index` when the index was readable.

1. If the prompt says there are no decisions, do not run `"$KANBAN_CMD" decision index`.
2. Otherwise the index text is already in the prompt. Run `"$KANBAN_CMD" decision list --all --tag <tag>` for each relevant tag.
3. Read the untagged rule summaries in the index even when no tag matches
4. `"$KANBAN_CMD" decision show <D-ID>` for each rule that applies
5. Follow active rules only
6. A stale active rule is not used until a human confirms it

Board roles (executor, designer, promptmaxer, reviewer, orchestrator) ask
with `"$KANBAN_CMD" ask <id> <question> --agent`. In silence mode they do not
ask; they record the skip with `"$KANBAN_CMD" suggest <id> <what you skipped>`.
A subagent has its own question path through the parent: it names the stale
rule in the summary and does not run `kanban ask`.
