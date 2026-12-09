# Provider subscription limits

Reference detail split out of [AGENTS.md](../AGENTS.md) so it is not
auto-loaded into every agent session. Read it when you are touching `core/limits.rs` or `tui/limits.rs`.

## Provider Subscription Limits (`core/limits.rs`, `tui/limits.rs`)

How much of each AI subscription window is left, drawn as one row directly
above the status bar on the Board and Projects screens (`✳ claude 5h 66% ↻3h30m
· 7d 95% ↻6d11h │ ✕ grok 7d 93% ↻4d22h │ ◆ zai
5h 85% ↻4h48m · 7d 97% ↻6d23h │ ✦ synthetic 5h 91% ↻3h59m · 7d 12% ↻3h22m │
◈ qwen mon 100% ↻31d`), and
printed by `kanban limits`. Percentages are what remains (100 − used), not what
is spent.

Sources, all read-only and best effort:

- **claude**: the statusline bridge first. Claude Code (>= 2.1.80) pipes
  `rate_limits` to its statusLine command on every turn, so
  `kanban limits bridge install` wraps the configured statusline command
  (default `~/.claude/settings.json`, `$CLAUDE_CONFIG_DIR` respected) with a
  generated shim at `<store>/claude-statusline-bridge.sh` that tees each
  payload into `<store>/claude-rate-limits.json` while the original command
  keeps rendering the status line; `kanban limits bridge remove` restores it
  (a one-time `settings.json.kanban4ai-bak` is left next to the settings, the
  pre-bridge command in `claude-statusline-bridge.original`). Yields the
  `five_hour` (`5h`) and `seven_day` (`7d`) windows with `used_percentage` and
  epoch-seconds `resets_at` (the OAuth spellings `utilization`/RFC 3339 are
  tolerated). While *every* bridge window has yet to reset the usage endpoint
  is not polled at all; the moment one of them has rolled over the bridge can
  no longer say what the window that replaced it holds (an `any` test kept the
  spent `5h` reading on the row indefinitely, because `7d` resets days out).
  Second source: `GET https://api.anthropic.com/api/oauth/usage` with the OAuth
  access token from `~/.claude/.credentials.json` (`claudeAiOauth.accessToken`)
  and `anthropic-beta: oauth-2025-04-20`. The endpoint allows only a handful of
  requests per access token and then answers 429 for hours, so it is polled at
  most once every 15 minutes (`CLAUDE_USAGE_MIN_INTERVAL_SECS`, remembered in
  `<store>/claude-usage-poll` so a run of CLI processes shares one interval);
  `kanban limits --refresh` and a tap on the claude segment are a user asking
  now: both skip the interval *and* the current-bridge short-circuit, so a
  tap hours after the last Claude Code turn still hits the endpoint. The
  two sources are then merged window by window: for each label the fresher
  observation wins, except that a window which has already reset never
  displaces one that is still running, and `observed_at` becomes the oldest
  observation that survived. When the stored access token has expired (`expiresAt`,
  5-minute skew) or the endpoint answers 401, the stored refresh token is
  traded for a new one at `POST https://platform.claude.com/v1/oauth/token`
  (`grant_type=refresh_token`, Claude Code's public `client_id`) and the
  rotated pair is written back into `claudeAiOauth`, preserving every other
  field and the file's `0600` mode — the grant rotates the refresh token, so
  keeping the new one private would strand Claude Code with a retired one.
  The statusline only fires for interactive Claude Code sessions, but
  delegated `--print` agent runs spend the same windows, so the wrapper's
  `kanban format-stream` also records every `rate_limit_event` in the claude
  stream-json transcript (`rate_limit_info.unifiedWindows.five_hour` /
  `seven_day`, `utilization` as a 0-1 fraction, `resetsAt` in Unix seconds)
  into the same bridge file, merged per window. A board driven only by agents
  therefore stays live without polling the endpoint, which covers the hours
  when nothing claude runs at all.
- **codex**: the OpenAI subscription, which backs the codex CLI *and*
  opencode's `openai/*` models — both spend the same quota, so the row covers
  both. Three sources, newest `observed_at` winning. (1) The codex app-server
  JSON-RPC (`codex -s read-only -a never app-server`, `initialize` then
  `account/rateLimits/read`) answers with live server-side numbers and costs no
  usage; `fetch_all` uses it on its own `CODEX_RPC_MIN_INTERVAL_SECS` (300s)
  poll interval — persisted in `<store>/codex-rpc-poll` so a run of CLI
  processes shares it — and a click on the segment skips that interval.
  (2) Without codex installed, the newest `rollout-*.jsonl` under
  `$CODEX_HOME/sessions/YYYY/MM/DD/` (default `~/.codex`) is streamed for its
  last `rate_limits` payload (`primary`/`secondary` with `used_percent`,
  `window_minutes`, epoch `resets_at`), with the time they were observed.
  (3) An agent run
  that dies on a 429 hands the `x-codex-*` response headers to
  `record_codex_usage`, which is the only live source on a machine that drives
  OpenAI exclusively through opencode.
- **grok**: `GET https://cli-chat-proxy.grok.com/v1/billing?format=credits`
  with the key and user id from `~/.grok/auth.json` plus
  `X-XAI-Token-Auth: xai-grok-cli`. Yields one window for the current billing
  period (`currentPeriod.type`/`.end`). Used percent is `creditUsagePercent`
  when present, otherwise `productUsage` (`GrokBuild` first); a live period
  that has not yet published a percent is 0% used rather than `n/a`. An
  expired OIDC token (`expires_at`, 5-minute skew) is renewed with `grok models`
  on the background fetch as well as on a click — a 401 retries the same way.
- **zai**: `GET https://api.z.ai/api/monitor/usage/quota/limit` with the GLM
  Coding Plan API key opencode stores in `~/.local/share/opencode/auth.json`
  (`zai-coding-plan.key`, `$XDG_DATA_HOME` respected). Yields the 5-hour and
  weekly credit windows of the coding plan: one entry per `data.limits[]`
  (`unit`×`number` encode the window length; `nextResetTime` is Unix
  milliseconds), with the exact used percent from `currentValue`/`usage` and
  the integer `percentage` as fallback. The zai key never expires, so its
  segment needs no CLI-driven click refresh.
- **synthetic**: `GET https://api.synthetic.new/v2/quotas` (documented as free —
  the call never counts against the subscription) with `$SYNTHETIC_API_KEY` or
  the `synthetic.key` entry opencode's connect flow stores in the same
  `~/.local/share/opencode/auth.json`. Yields the rolling 5-hour request window
  (`rollingFiveHourLimit.remaining/max`, falling back to
  `subscription.requests/limit`, rolling over at `subscription.renewsAt`) and
  the weekly credit window (`weeklyTokenLimit.percentRemaining`, regenerating
  at `nextRegenAt`). Both quotas regenerate in small ticks rather than resetting
  on a timer, so the reset time is the next capacity gain. The key never
  expires, so the segment needs no CLI-driven click refresh.
- **kimi**: the Kimi Code subscription. `GET https://api.kimi.com/coding/v1/usages`
  with the OAuth access token omp stores in `~/.omp/agent/agent.db`
  (`auth_credentials`, provider `kimi-code`, read with the `sqlite3` CLI in
  `-readonly` mode) or kimi-cli in `~/.kimi/credentials/kimi-code.json`
  (`$KIMI_SHARE_DIR` respected). `limits[]` is authoritative for the `5h`
  burst window (`window.duration`/`timeUnit` plus `detail.limit`/`used` or
  `remaining`/`resetTime`); `usages.limit_5h` is a duplicate aggregate that is
  ignored when that detailed row exists. Monthly `mon` (total) comes from the
  other `usages` entries' `used_ratio`/`reset_time`; the `month_code` entry only
  splits the monthly spend by channel (code vs web) — it is not a separate
  quota, so it is never shown. Older payloads fall back to the `usage` summary
  as `7d`. The token is
  never refreshed here — rotating it would race omp's own refresh — so while
  it has expired (or the live call fails) the row shows the windows omp last
  polled itself (`usage_history`). `kimi-code/*` models
  resolve to this provider; `opencode-go/kimi-*` do not (that is opencode's
  plan).
- **qwen**: the Alibaba Token Plan subscription (Qwen models). omp's
  `alibaba-token-plan` credential (`auth_credentials`, read with the
  `sqlite3` CLI in `-readonly` mode) holds the API token plus, in the same
  `data.key` JSON, the console `cookie` the user pastes from the token plan
  usage page; a bare token without a cookie cannot read usage. The cookie
  alone drives the console data gateway the page itself calls: `GET
  https://home.qwencloud.com/tool/user/info.json` yields the session
  `secToken` (the 百炼 console at `bailian.console.aliyun.com` — picked when
  the credential's `baseUrl` pins the China region — embeds `SEC_TOKEN` in
  the dashboard page instead), then a form POST to the `cs-data` gateway
  (`IntlBroadScopeAspnGateway`, api
  `zeldaHttp.apikeyMgr./tokenplan/personal/api/v2/usage`, the `sec_token`
  and a `cornerstoneParam` block) returns the `per5Hour*` / `per1Week*` /
  `per1Month*` windows under `data.DataV2.data.data` — percentages as 0-1
  fractions (a value above 1 is already a percent), reset times in Unix
  milliseconds, and only the windows the plan has. A
  `login_aliyunid_csrf`/`csrf` cookie is echoed back as `x-xsrf-token`/
  `x-csrf-token` when present. The cookies cannot be renewed here: a bounce
  to the login page or a missing `secToken` reads as `signed out`, and the
  user pastes fresh ones into omp. `alibaba-token-plan/*` models resolve to
  this provider.
- **yolo**: the Yolo-Auto flat-rate plan, normally set up as pi's `yolo-auto`
  custom provider. The key is `$YOLO_AUTO_API_KEY` or
  `providers.yolo-auto.apiKey` in pi's `models.json`
  (`$PI_CODING_AGENT_DIR`, default `~/.pi/agent`); like pi, an `apiKey` that
  names a set environment variable is read through it, and a `!command` key
  is not run. `GET /v1/usage` only counts requests and tokens (its limits are
  `null` on the flat plans), so the quota comes from the
  `x-yolo-pressure-used-pct-{1h,24h}` / `x-yolo-pressure-reset-{1h,24h}`
  headers (integer percent used, seconds to reset) of a one-token
  `POST /v1/chat/completions` to `qwen3.8-flash`. Because that probe is a real
  request, the background refresh sends it at most every 15 minutes
  (`YOLO_PROBE_MIN_INTERVAL_SECS`, stamped in `<store>/yolo-usage-poll`), or
  sooner (60 s floor) once a cached window has rolled over; a click or
  `kanban limits --refresh` probes at once. Between probes the cached entry
  stands. Unticking yolo on the Global Settings Display tab
  (`tui.hidden_limits`) stops the probe too, not only the row: the provider
  then reads `not_configured`. `yolo-auto/*` models resolve to this provider.

HTTPS goes through `curl -K -`, with the request config (URL and headers) piped
on stdin: no TLS dependency is linked into the crate, and bearer tokens never
appear in a command line where `ps` would expose them. `curl` is an optional
dependency — without it claude, grok, zai, synthetic, kimi, qwen, and yolo
degrade to `n/a`.

A provider with no credentials on the machine reports `not_configured` and is
omitted from the row entirely; `401`/`403` becomes `signed out`. Fetches run on
a background thread started from the event loop (never `App::new`, so no test
or non-TUI caller polls a provider), and results are cached in memory and in
`<store>/limits.json` with a `limits_refresh_interval` TTL, because the claude
usage endpoint rate-limits frequent polling. Saving that snapshot never
replaces a newer claude observation with an older file source — the
background refresh rereads the statusline bridge, which
lags the usage endpoint a click just stored. Claude windows
carry their true observation time (`observed_at`: the last statusline tick, or
the fetch time for an HTTP 200), so `kanban limits` can show their age.
A window whose `resets_at` has passed is dropped from the row and
from `kanban limits` (its percentage describes a period that is over), unless
it is a tick-regenerating quota (`LimitWindow.rolling`, synthetic's windows):
there the reset time is the next capacity gain, not the end of the window, so
the percentage stays until the next poll refreshes it. A provider whose
windows have all rolled over reads `stale` rather than freezing yesterday's
number. The renderer only ever draws
`App::limits`, the snapshot the event loop last pulled from that cache, and
degrades with width: reset times drop first, then window labels and provider
names, then whole providers from the right.

Every persisted reading whose used percent changed is also appended to
`<store>/limits-history.jsonl` for the per-task limit shares
(`docs/stats.md`).

**Click refresh**: every provider segment of the row is a hitbox
(`UiAction::RefreshLimits`); a click refreshes that provider on a background
thread (`refresh_provider_async`, guarded against overlapping runs) and merges
the result into the same caches, so the row updates on the next tick. A click
on claude force-polls `GET /api/oauth/usage` (skipping the 15-minute interval
and the current-bridge short-circuit the background refresh honors) and merges
the result with whatever the statusline bridge still holds, and running
`grok models` renews the short-lived
OIDC token in `~/.grok/auth.json` before the billing fetch — the background
refresh does the same once `expires_at` has passed, so grok does not sit on
`n/a` between clicks — while zai / synthetic / kimi / qwen re-fetch over HTTPS
(their credentials are long-lived, so no renewal step is needed). The CLIs run in
the scratch cwd `<store>/limits-refresh-cwd` so stray session state never
lands in a project. A 429 from the
usage endpoint keeps the last good Claude windows (the row does not flip to
`n/a`) and doubles the claude usage-endpoint poll interval before the next
poll, capped at 64×; the backoff is claude's own and never delays the other
providers. A transient fetch failure likewise keeps the cached numbers rather
than flipping a provider to `n/a`; only a real state change (signed out,
credentials removed) replaces them.

## Executor-pool gate (`provider_for`, `has_headroom`)

`core/executors.rs` decides a launch before it happens (see **Executor
Pools** in `docs/orchestration.md`); the limits side exposes two pure helpers.

`provider_for(backend, model)` maps a launch pair onto one of the row's
providers: `claude` → `claude`, `codex` → `codex`, `grok` → `grok` (the Grok
Build CLI spends that subscription directly); the catalog backends
(`opencode`/`omp`/`pi`) resolve by model-id prefix — `openai/*` → `codex`
(the OpenAI subscription backs those runs), `anthropic/*` → `claude`,
`zai*`/`glm*` → `zai`, `synthetic/*` → `synthetic`, `kimi-code/*` → `kimi`,
`alibaba-token-plan/*` → `qwen`, `xai/*`/`grok*` → `grok`,
`yolo-auto/*` → `yolo`. Anything else returns `None` — a pair no
subscription covers, such as a purely local model.

`has_headroom` checks every **live** window of the resolved provider against
the `orchestration.executors.thresholds` floors (`window_floor`): a `5h` or
`1h` label needs `five_hour_percent` remaining, a `7d`/weekly label needs `week_percent`, any
other label uses `week_percent`. The boundary is inclusive (exactly 5%
passes). `None` (no provider), `not_configured`, `signed out`, `unavailable`,
or a provider with no live window all **pass** the gate: unknown is not
exhausted, and a board whose limits cannot be read must keep running rather
than silently stall every task.

The gate reads `limits::cached()` only — never a blocking fetch. Dispatch
runs on the TUI tick and in the daemon, where an HTTP call would freeze the
event loop; the daemon's tick calls `refresh_if_stale` so the numbers the
gate sees stay fresh without ever blocking on them.
