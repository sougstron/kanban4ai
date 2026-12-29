//! Subscription usage limits for the AI providers kanban launches.
//!
//! Each provider reports how much of a rate-limit window is already spent; the
//! board shows what is left. Every source is read-only and best effort — a
//! provider that is not installed, not signed in, or unreachable degrades to a
//! note instead of an error:
//!
//! - **claude**: two sources that top each other up window by window. The
//!   statusline bridge — Claude Code (>= 2.1.80) pipes `rate_limits` to its
//!   statusLine command on every turn, so a small shim (installed by
//!   `kanban limits bridge install`) records them to
//!   `<store>/claude-rate-limits.json` without spending any API budget. While
//!   *every* bridge window is still open the usage endpoint is not polled at
//!   all; once any of them has rolled over the bridge can no longer say what
//!   the new window holds, so `GET /api/oauth/usage` on the Anthropic API is
//!   polled on its own interval (see [`CLAUDE_USAGE_MIN_INTERVAL_SECS`]) and
//!   merged per window with whatever the bridge still knows. The OAuth access
//!   token comes from `~/.claude/.credentials.json`; when it has expired the
//!   stored refresh token is traded for a new one and the rotated pair is
//!   written back, so the board keeps working while Claude Code is idle.
//!   Headless agent runs render no statusline, so the wrapper's
//!   `format-stream` feeds each `rate_limit_event` in the claude stream-json
//!   transcript into the same bridge file (see
//!   [`record_claude_stream_event`]): delegated sessions keep the row live.
//! - **codex**: the OpenAI subscription, which backs both the codex CLI and
//!   opencode's `openai/*` models. Three sources, newest observation wins.
//!   The codex app-server JSON-RPC (`account/rateLimits/read`) answers with
//!   live server-side numbers and costs no usage, so it is polled on its own
//!   interval ([`CODEX_RPC_MIN_INTERVAL_SECS`]) rather than the board's. When
//!   codex is not installed the newest `rollout-*.jsonl` under
//!   `~/.codex/sessions/` still carries the `rate_limits` payload the server
//!   last sent, so the numbers are as fresh as the last codex run — the age is
//!   shown by `kanban limits`. Finally, an agent run that dies on a 429
//!   `usage_limit_reached` hands its `x-codex-*` response headers to
//!   [`record_codex_usage`], which is how a machine that only ever drives
//!   OpenAI through opencode gets numbers at all.
//! - **grok**: `GET /v1/billing?format=credits` on the grok CLI proxy with the
//!   OIDC key from `~/.grok/auth.json`. Reports credit usage for the current
//!   billing period. `creditUsagePercent` is omitted on some 200s (a fresh
//!   window, or before the credits view is populated); the parser then takes
//!   `productUsage` (`GrokBuild` first) and treats a live `currentPeriod` with
//!   no percent as 0% used. An expired OIDC token is renewed via `grok models`
//!   on the background fetch, not only on a click.
//! - **zai**: `GET /api/monitor/usage/quota/limit` on `api.z.ai` with the API
//!   key opencode stores for the GLM Coding Plan
//!   (`~/.local/share/opencode/auth.json`, `zai-coding-plan.key`). Reports a
//!   5-hour and a weekly credit window; percentages come from
//!   `currentValue`/`usage` with the integer `percentage` as fallback.
//! - **synthetic**: `GET /v2/quotas` on api.synthetic.new (documented as free —
//!   it never counts against the subscription). The key is `$SYNTHETIC_API_KEY`
//!   or the `synthetic.key` entry opencode's connect flow stores. Reports the
//!   rolling five-hour request window (`rollingFiveHourLimit` remaining/max,
//!   falling back to `subscription` requests/limit, rolling over at
//!   `subscription.renewsAt`) and the weekly credit window
//!   (`weeklyTokenLimit.percentRemaining`); both regenerate in small ticks, so
//!   the reset time is the next capacity gain, not a hard rollover.
//! - **kimi**: the Kimi Code subscription. `GET /coding/v1/usages` on
//!   api.kimi.com with the OAuth access token omp keeps in
//!   `~/.omp/agent/agent.db` (`auth_credentials`, provider `kimi-code`, read
//!   through the `sqlite3` CLI) or kimi-cli in
//!   `~/.kimi/credentials/kimi-code.json`. The detailed `limits[]` row is
//!   authoritative for the 5-hour window; `usages` supplies the monthly
//!   `mon` (total) quota — its `month_code` entry only splits the spend by
//!   channel (code vs web), so it is not a limit and is ignored. An expired
//!   omp token is renewed with its refresh token and written back to omp's
//!   store (omp only renews while it runs); when no live read succeeds, the
//!   windows omp itself last polled (`usage_history`) are used.
//! - **qwen**: the Alibaba Token Plan subscription (Qwen models). omp's
//!   `alibaba-token-plan` credential holds the API token plus the console
//!   cookies pasted from the token plan usage page; the cookies alone answer
//!   the console data gateway the page itself calls — a session `secToken`
//!   from `home.qwencloud.com/tool/user/info.json` (or the 百炼 console page
//!   when the credential pins the China region), then a form POST for the
//!   `per5Hour*`/`per1Week*`/`per1Month*` windows. Expired cookies read as
//!   signed out: they cannot be renewed here, the user pastes fresh ones
//!   into omp.
//! - **yolo**: the Yolo-Auto plan, set up as pi's `yolo-auto` custom provider
//!   (key from `$YOLO_AUTO_API_KEY` or `~/.pi/agent/models.json`). The quota
//!   is only reported in the `x-yolo-pressure-*` headers of a completion, so
//!   a one-token completion probes it — at most every
//!   [`YOLO_PROBE_MIN_INTERVAL_SECS`] in the background. Reports a 1-hour and
//!   a 24-hour window. Unticking yolo in Global Settings → Limits stops the
//!   probe as well as hiding the row.
//!
//! HTTPS is done by piping a config file into `curl -K -` rather than by
//! linking a TLS stack: it keeps the dependency set unchanged, and it keeps
//! bearer tokens out of the process command line where `ps` would show them.
//!
//! Results are cached in memory and in `<store>/limits.json` so restarts and
//! repeated CLI calls do not re-poll the providers — the claude endpoint is
//! documented to rate-limit polling callers. A 429 keeps the last good Claude
//! windows (so the row does not flip to n/a) and doubles the interval before
//! the next claude usage-endpoint poll, capped at 64× — the backoff is
//! claude's own and never delays the other providers. A transient fetch
//! failure likewise keeps the cached numbers instead of flipping a provider
//! to n/a; only a real state change (signed out, credentials removed)
//! replaces them. Saving a snapshot never replaces a newer claude
//! observation with an older file source: the background refresh rereads the
//! statusline bridge, which lags the usage endpoint a click just stored.
//!
//! Clicking any provider segment in the TUI limits row also refreshes that
//! provider (see [`refresh_provider_async`]): claude force-polls the usage
//! endpoint (skipping the current-bridge short-circuit and the 15-minute
//! interval the background refresh honors), running the grok CLI renews
//! the short-lived token in `~/.grok/auth.json` that the billing fetch uses
//! (the background fetch does the same when `expires_at` has passed or the
//! endpoint answers 401), and zai / synthetic / kimi / qwen simply re-fetch
//! over HTTPS (their credentials are long-lived, so no renewal step is
//! needed). Each runs on a background thread and merges into the same cache,
//! so the row updates on the next tick. Codex re-asks its app-server for the
//! live numbers (see `refresh_provider_now`), skipping the poll interval the
//! background refresh honors.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::core::http::{
    HttpError, http_get_json, http_get_text, http_request_headers, http_request_json,
};
use crate::core::limit_share;
use crate::core::project::store_root;
use crate::core::storage::atomic_write_text;

/// Providers rendered on the board and listed by `kanban limits`, in display
/// order. `codex` is the OpenAI subscription: it covers the codex CLI and
/// opencode's `openai/*` models alike, since both spend the same quota.
pub const PROVIDERS: [&str; 8] = [
    "claude",
    "codex",
    "grok",
    "zai",
    "synthetic",
    "kimi",
    "qwen",
    "yolo",
];

/// Fallback refresh interval when no board config is available (the projects
/// screen has no project, so no `.kanban/config.yaml` to read).
pub const DEFAULT_REFRESH_INTERVAL: i64 = 120;

/// Which tracked provider a backend/model pair spends quota on. `claude`,
/// `codex`, `grok`, and `kimi` are their own subscriptions; catalog backends
/// (`opencode`, `omp`, `pi`) resolve by model-id prefix — the OpenAI
/// subscription backs both the codex CLI and `openai/*` models, `anthropic/*`
/// spends Claude's, and so on. `None` = unknown, which the executor-pool gate
/// treats as "passes" (a candidate with no observable quota must not be
/// permanently blocked).
pub fn provider_for(backend: &str, model: Option<&str>) -> Option<&'static str> {
    match backend {
        "claude" => Some("claude"),
        "codex" => Some("codex"),
        "grok" => Some("grok"),
        "kimi" => Some("kimi"),
        "opencode" | "omp" | "pi" | "omo" => {
            let model = model?;
            if model.starts_with("openai") {
                Some("codex")
            } else if model.starts_with("anthropic") {
                Some("claude")
            } else if model.starts_with("zai") || model.starts_with("glm") {
                Some("zai")
            } else if model.starts_with("synthetic") {
                Some("synthetic")
            } else if model.starts_with("kimi-code") {
                Some("kimi")
            } else if model.starts_with("alibaba-token-plan") {
                Some("qwen")
            } else if model.starts_with("xai") || model.starts_with("grok") {
                Some("grok")
            } else if model.starts_with("yolo-auto") {
                Some("yolo")
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Whether every live window of `provider` is at or above the configured
/// floors. Inclusive boundary: exactly the floor passes. Windows with an
/// unknown reset time, rolling windows, and providers without usable numbers
/// all pass — "unknown is not exhausted", or a board whose limits cannot be
/// read would stall every task.
pub fn has_headroom(
    provider_limits: &ProviderLimits,
    thresholds: &crate::core::config::PoolThresholds,
    now: i64,
) -> bool {
    provider_limits
        .live_windows(now)
        .iter()
        .all(|window| window.remaining_percent >= window_floor(&window.label, thresholds))
}

/// The configured floor for one window: the burst windows (`5h`, yolo's `1h`)
/// floor at `five_hour_percent`; weekly windows and any other label (24h,
/// mon, …) at the weekly threshold.
pub fn window_floor(label: &str, thresholds: &crate::core::config::PoolThresholds) -> f64 {
    match label {
        "5h" | "1h" => thresholds.five_hour_percent,
        _ => thresholds.week_percent,
    }
}

/// Convenience over [`has_headroom`]: look the provider up in `snapshot`.
/// `true` when the backend does not map to a provider or the snapshot has no
/// usable entry for it — unknown is not exhausted.
pub fn pool_candidate_has_headroom(
    snapshot: Option<&LimitsSnapshot>,
    backend: &str,
    model: Option<&str>,
    thresholds: &crate::core::config::PoolThresholds,
    now: i64,
) -> bool {
    let Some(provider) = provider_for(backend, model) else {
        return true;
    };
    match snapshot.and_then(|snapshot| snapshot.get(provider)) {
        Some(provider_limits) if provider_limits.is_ready() => {
            has_headroom(provider_limits, thresholds, now)
        }
        _ => true,
    }
}

/// One rate-limit window of one provider.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LimitWindow {
    /// Short window name: `5h`, `7d`, `mon`.
    pub label: String,
    /// Percentage of the window still available (100 − used).
    pub remaining_percent: f64,
    /// When the window rolls over, as a Unix timestamp.
    #[serde(default)]
    pub resets_at: Option<i64>,
    /// The quota regenerates in small ticks (synthetic credits): the reported
    /// reset time is the next capacity gain, not the end of the window, so the
    /// percentage stays current past it and the window is never dropped as
    /// expired. Defaults false: every other window reads as a period that
    /// ends at its reset time.
    #[serde(default)]
    pub rolling: bool,
}

impl LimitWindow {
    fn new(label: impl Into<String>, used_percent: f64, resets_at: Option<i64>) -> Self {
        Self {
            label: label.into(),
            remaining_percent: (100.0 - used_percent).clamp(0.0, 100.0),
            resets_at,
            rolling: false,
        }
    }

    /// Mark the window as tick-regenerating (see [`LimitWindow::rolling`]).
    fn rolling(mut self) -> Self {
        self.rolling = true;
        self
    }

    /// Seconds until the window resets, or `None` when unknown or already past.
    pub fn resets_in(&self, now: i64) -> Option<i64> {
        self.resets_at
            .map(|at| at.saturating_sub(now))
            .filter(|remaining| *remaining > 0)
    }

    /// Whether the window has rolled over since it was observed, which makes
    /// its percentage a reading of a window that no longer exists. A window
    /// without a known reset time is never treated as expired, and neither is
    /// a tick-regenerating window (its percentage ages to the next poll, not
    /// to nothing).
    pub fn is_expired(&self, now: i64) -> bool {
        !self.rolling && self.resets_at.is_some_and(|at| at <= now)
    }
}

/// Why a provider has no usable numbers, if it has none.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", content = "detail", rename_all = "snake_case")]
pub enum ProviderState {
    /// Windows were read successfully.
    Ready,
    /// No credentials/session data on this machine — the provider is simply not
    /// used here, so the board hides it instead of reporting a problem.
    NotConfigured,
    /// Credentials exist but the provider rejected them.
    SignedOut,
    /// Everything else: no `curl`, network failure, unparseable payload.
    Unavailable(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderLimits {
    pub provider: String,
    #[serde(flatten)]
    pub state: ProviderState,
    #[serde(default)]
    pub windows: Vec<LimitWindow>,
    /// When the underlying numbers were produced, when that differs from the
    /// fetch time (codex reads a past session's payload).
    #[serde(default)]
    pub observed_at: Option<i64>,
}

impl ProviderLimits {
    fn new(provider: &str, state: ProviderState) -> Self {
        Self {
            provider: provider.to_string(),
            state,
            windows: Vec::new(),
            observed_at: None,
        }
    }

    pub fn is_ready(&self) -> bool {
        self.state == ProviderState::Ready && !self.windows.is_empty()
    }

    /// The windows still worth showing. A window whose reset time has passed
    /// describes a period that has since rolled over, so its percentage is
    /// stale by definition — callers drop it rather than freeze yesterday's
    /// number on the row until a fresh observation arrives.
    pub fn live_windows(&self, now: i64) -> Vec<&LimitWindow> {
        self.windows
            .iter()
            .filter(|window| !window.is_expired(now))
            .collect()
    }

    /// Age of the underlying data in seconds, when it predates the fetch.
    pub fn data_age(&self, now: i64) -> Option<i64> {
        self.observed_at
            .map(|at| now.saturating_sub(at))
            .filter(|age| *age > 0)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LimitsSnapshot {
    pub fetched_at: i64,
    pub providers: Vec<ProviderLimits>,
}

impl LimitsSnapshot {
    pub fn get(&self, provider: &str) -> Option<&ProviderLimits> {
        self.providers
            .iter()
            .find(|entry| entry.provider == provider)
    }

    pub fn age(&self, now: i64) -> i64 {
        now.saturating_sub(self.fetched_at)
    }

    /// Due for a full fetch: older than `ttl`, or missing a provider this
    /// build knows (a cache written before that provider was added).
    pub fn is_stale(&self, now: i64, ttl: i64) -> bool {
        self.age(now) >= ttl
            || PROVIDERS
                .iter()
                .any(|provider| self.get(provider).is_none())
    }
}

fn now_secs() -> i64 {
    Utc::now().timestamp()
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

impl HttpError {
    fn into_state(self) -> ProviderState {
        match self {
            HttpError::Status(401 | 403) => ProviderState::SignedOut,
            HttpError::Status(code) => ProviderState::Unavailable(format!("HTTP {code}")),
            HttpError::Transport(message) => ProviderState::Unavailable(message),
        }
    }
}

// ---------------------------------------------------------------------------
// claude
// ---------------------------------------------------------------------------

const CLAUDE_USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";

/// Where a Claude Code access token is renewed from its refresh token.
const CLAUDE_TOKEN_URL: &str = "https://platform.claude.com/v1/oauth/token";

/// Claude Code's public OAuth client id — the same one its own login flow
/// sends; the refresh grant is rejected without it.
const CLAUDE_CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";

/// Renew the access token this long before its stated expiry, so a poll never
/// races the boundary.
const CLAUDE_TOKEN_SKEW_SECS: i64 = 300;

fn claude_credentials_path() -> Option<PathBuf> {
    Some(home_dir()?.join(".claude").join(".credentials.json"))
}

/// The OAuth material Claude Code keeps in `~/.claude/.credentials.json`.
#[derive(Debug, Clone, PartialEq)]
struct ClaudeCredentials {
    access_token: String,
    refresh_token: Option<String>,
    /// `expiresAt`, converted from the file's milliseconds to Unix seconds.
    expires_at: Option<i64>,
}

/// Read the `claudeAiOauth` block of the Claude Code credential store.
fn read_claude_credentials(path: &Path) -> Option<ClaudeCredentials> {
    let text = fs::read_to_string(path).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    let oauth = value.get("claudeAiOauth")?;
    let access_token = oauth
        .get("accessToken")?
        .as_str()
        .map(str::to_string)
        .filter(|token| !token.is_empty())?;
    Some(ClaudeCredentials {
        access_token,
        refresh_token: oauth
            .get("refreshToken")
            .and_then(Value::as_str)
            .filter(|token| !token.is_empty())
            .map(str::to_string),
        expires_at: oauth
            .get("expiresAt")
            .and_then(Value::as_i64)
            .filter(|at| *at > 0)
            .map(|millis| millis / 1000),
    })
}

/// Whether the stored access token is spent (or about to be). Credentials
/// without a stated expiry are taken at face value — a 401 still triggers the
/// refresh below.
fn claude_token_expired(credentials: &ClaudeCredentials, now: i64) -> bool {
    credentials
        .expires_at
        .is_some_and(|at| at.saturating_sub(CLAUDE_TOKEN_SKEW_SECS) <= now)
}

/// Read an OAuth token response onto the current credentials. `refresh_token`
/// is only present when the server rotated it, so it falls back to the token
/// that was just spent; `expires_in` is seconds from now.
fn parse_claude_token_response(
    value: &Value,
    current: &ClaudeCredentials,
    now: i64,
) -> Option<ClaudeCredentials> {
    let access_token = value
        .get("access_token")?
        .as_str()
        .map(str::to_string)
        .filter(|token| !token.is_empty())?;
    Some(ClaudeCredentials {
        access_token,
        refresh_token: value
            .get("refresh_token")
            .and_then(Value::as_str)
            .filter(|token| !token.is_empty())
            .map(str::to_string)
            .or_else(|| current.refresh_token.clone()),
        expires_at: value
            .get("expires_in")
            .and_then(Value::as_i64)
            .filter(|seconds| *seconds > 0)
            .map(|seconds| now.saturating_add(seconds)),
    })
}

/// Trade the stored refresh token for a fresh access token.
///
/// The new pair is written back to Claude Code's own credential store rather
/// than kept private here: the grant rotates the refresh token, so a copy that
/// only this process knows about would leave Claude Code holding one the
/// server has already retired.
fn refresh_claude_token(
    path: &Path,
    credentials: &ClaudeCredentials,
) -> std::result::Result<ClaudeCredentials, HttpError> {
    let Some(refresh_token) = credentials.refresh_token.clone() else {
        // Nothing to renew with — the user has to sign in to Claude Code again.
        return Err(HttpError::Status(401));
    };
    let body = json!({
        "grant_type": "refresh_token",
        "refresh_token": refresh_token,
        "client_id": CLAUDE_CLIENT_ID,
    })
    .to_string();
    let headers = [
        ("Content-Type", "application/json".to_string()),
        ("Accept", "application/json".to_string()),
    ];
    let value = http_request_json(CLAUDE_TOKEN_URL, &headers, Some(&body))?;
    let refreshed = parse_claude_token_response(&value, credentials, now_secs())
        .ok_or_else(|| HttpError::Transport("no access token in refresh reply".to_string()))?;
    write_claude_credentials(path, &refreshed);
    Ok(refreshed)
}

/// Store renewed tokens, leaving every other field of the credential file — and
/// its owner-only permissions — as they were. Best effort: a store this process
/// cannot write still yields a usable token for this run.
fn write_claude_credentials(path: &Path, credentials: &ClaudeCredentials) {
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    let Ok(mut value) = serde_json::from_str::<Value>(&text) else {
        return;
    };
    let Some(oauth) = value
        .get_mut("claudeAiOauth")
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    oauth.insert(
        "accessToken".to_string(),
        Value::String(credentials.access_token.clone()),
    );
    if let Some(refresh_token) = credentials.refresh_token.clone() {
        oauth.insert("refreshToken".to_string(), Value::String(refresh_token));
    }
    if let Some(expires_at) = credentials.expires_at {
        oauth.insert(
            "expiresAt".to_string(),
            Value::from(expires_at.saturating_mul(1000)),
        );
    }
    let Ok(text) = serde_json::to_string(&value) else {
        return;
    };
    if atomic_write_text(path, &text).is_ok() {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
}

/// The usage windows the OAuth endpoint reports for one access token.
fn fetch_claude_usage(token: &str) -> std::result::Result<Vec<LimitWindow>, HttpError> {
    let headers = [
        ("Authorization", format!("Bearer {token}")),
        ("anthropic-beta", "oauth-2025-04-20".to_string()),
        ("Accept", "application/json".to_string()),
    ];
    let value = http_get_json(CLAUDE_USAGE_URL, &headers)?;
    let windows = parse_claude_usage(&value);
    if windows.is_empty() {
        return Err(HttpError::Transport("no usage windows".to_string()));
    }
    Ok(windows)
}

fn fetch_claude() -> ProviderLimits {
    let Some(path) = claude_credentials_path().filter(|path| path.exists()) else {
        return ProviderLimits::new("claude", ProviderState::NotConfigured);
    };
    let Some(credentials) = read_claude_credentials(&path) else {
        return ProviderLimits::new("claude", ProviderState::SignedOut);
    };
    // Claude Code renews the token on its next run, but the board is asking
    // precisely because Claude Code has been idle, so it renews the token too.
    let credentials = if claude_token_expired(&credentials, now_secs()) {
        match refresh_claude_token(&path, &credentials) {
            Ok(refreshed) => refreshed,
            Err(err) => return ProviderLimits::new("claude", err.into_state()),
        }
    } else {
        credentials
    };
    let windows = match fetch_claude_usage(&credentials.access_token) {
        // The stored expiry disagreed with the server: renew once and retry.
        Err(HttpError::Status(401)) => refresh_claude_token(&path, &credentials)
            .and_then(|refreshed| fetch_claude_usage(&refreshed.access_token)),
        other => other,
    };
    match windows {
        Ok(windows) => ProviderLimits {
            windows,
            observed_at: Some(now_secs()),
            ..ProviderLimits::new("claude", ProviderState::Ready)
        },
        Err(err) => ProviderLimits::new("claude", err.into_state()),
    }
}

/// Consecutive Claude usage-endpoint 429s. Each one doubles the wait before
/// the next background poll; a successful / signed-out / unconfigured fetch
/// resets it. Not persisted — a restart is allowed one extra probe.
static CLAUDE_429_STREAK: AtomicU32 = AtomicU32::new(0);

/// Cap on TTL doublings after 429s (120s × 64 ≈ 2.1h).
const CLAUDE_429_BACKOFF_CAP: u32 = 6;

/// How long the TUI should wait before the next background poll after
/// `consecutive_429s` Claude usage-endpoint 429s.
const fn next_backoff_ttl(base_ttl: i64, consecutive_429s: u32) -> i64 {
    let base = if base_ttl < 1 { 1 } else { base_ttl };
    let shift = if consecutive_429s > CLAUDE_429_BACKOFF_CAP {
        CLAUDE_429_BACKOFF_CAP
    } else {
        consecutive_429s
    };
    base.saturating_mul(1_i64 << shift)
}

fn is_http_429(state: &ProviderState) -> bool {
    matches!(state, ProviderState::Unavailable(message) if message == "HTTP 429")
}

/// Keep the last good Claude windows when the usage endpoint 429s, so the
/// row does not flip to n/a. The bool is whether this response was a 429
/// (the caller doubles the poll TTL).
fn apply_claude_429_policy(
    previous: Option<&ProviderLimits>,
    fresh: ProviderLimits,
) -> (ProviderLimits, bool) {
    if !is_http_429(&fresh.state) {
        return (fresh, false);
    }
    match previous {
        Some(previous) if previous.is_ready() => (previous.clone(), true),
        _ => (fresh, true),
    }
}

/// How often the usage endpoint may be polled once the bridge has stopped
/// covering every window. Its per-access-token budget is a handful of requests
/// — polling it on the board's refresh tick is what made this row 429 — while
/// the shortest window it reports is five hours, so a quarter hour of lag costs
/// nothing that is visible on the row.
pub const CLAUDE_USAGE_MIN_INTERVAL_SECS: i64 = 900;

/// When the usage endpoint was last polled. Cached in memory and on disk,
/// because a run of `kanban limits` calls is a run of fresh processes and the
/// interval has to hold across all of them.
static CLAUDE_USAGE_POLLED_AT: AtomicI64 = AtomicI64::new(0);

fn claude_usage_poll_path() -> Option<PathBuf> {
    store_root().ok().map(|root| root.join("claude-usage-poll"))
}

fn claude_usage_polled_at() -> i64 {
    let cached = CLAUDE_USAGE_POLLED_AT.load(Ordering::SeqCst);
    if cached > 0 {
        return cached;
    }
    let stored = claude_usage_poll_path()
        .and_then(|path| fs::read_to_string(path).ok())
        .and_then(|text| text.trim().parse::<i64>().ok())
        .unwrap_or(0);
    CLAUDE_USAGE_POLLED_AT.store(stored, Ordering::SeqCst);
    stored
}

fn record_claude_usage_poll(now: i64) {
    CLAUDE_USAGE_POLLED_AT.store(now, Ordering::SeqCst);
    if let Some(path) = claude_usage_poll_path() {
        let _ = fs::create_dir_all(path.parent().unwrap_or(Path::new("/")));
        let _ = atomic_write_text(&path, &now.to_string());
    }
}

/// Whether the usage endpoint may be polled now. Claude's own 429 backoff
/// stretches this interval — and only this one: it must not delay the other
/// providers' polls (see [`refresh_if_stale`]).
fn claude_usage_poll_due(now: i64) -> bool {
    let interval = next_backoff_ttl(
        CLAUDE_USAGE_MIN_INTERVAL_SECS,
        CLAUDE_429_STREAK.load(Ordering::SeqCst),
    );
    now.saturating_sub(claude_usage_polled_at()) >= interval
}

/// Claude's windows from the bridge, the usage endpoint, or both.
///
/// `force` is a user asking for the numbers now (`kanban limits --refresh`,
/// or a tap on the claude segment): it skips both the current-bridge
/// short-circuit and the poll interval. The background refresh never does.
fn resolve_claude(previous: Option<&LimitsSnapshot>, force: bool) -> ProviderLimits {
    let previous_entry = previous.and_then(|snapshot| snapshot.get("claude"));
    let now = now_secs();
    let bridge = read_claude_bridge();
    // A bridge that still covers every window answers on its own — except
    // when the user asked for a refresh. "Current" only means no window has
    // reset yet, so a tap hours after the last Claude Code turn would
    // otherwise replay the same stale file. Background polls never force:
    // the usage endpoint's budget is a handful of requests per token.
    if !force
        && let Some(bridge) = bridge
            .clone()
            .filter(|bridge| claude_bridge_current(bridge, now))
    {
        CLAUDE_429_STREAK.store(0, Ordering::SeqCst);
        // Still merged with what is cached: a statusline payload that carried
        // only `five_hour` would otherwise drop the 7-day window off the row.
        return merge_claude_sources(
            Some(bridge),
            previous_entry
                .cloned()
                .unwrap_or_else(|| ProviderLimits::new("claude", ProviderState::Ready)),
            now,
        );
    }
    // Some window has rolled over since the last statusline tick and only the
    // endpoint can say what replaced it — but on its own interval, not the
    // board's. Until then the row keeps the windows that are still running and
    // drops the reset one (see [`ProviderLimits::live_windows`]).
    if let Some(previous_entry) = previous_entry
        && !force
        && !claude_usage_poll_due(now)
    {
        return merge_claude_sources(bridge, previous_entry.clone(), now);
    }
    record_claude_usage_poll(now);
    let (resolved, hit_429) = apply_claude_429_policy(previous_entry, fetch_claude());
    if hit_429 {
        CLAUDE_429_STREAK.fetch_add(1, Ordering::SeqCst);
    } else if matches!(
        resolved.state,
        ProviderState::Ready | ProviderState::SignedOut | ProviderState::NotConfigured
    ) {
        CLAUDE_429_STREAK.store(0, Ordering::SeqCst);
    }
    merge_claude_sources(bridge, resolved, now)
}

/// Combine the two Claude sources window by window, because neither is
/// complete on its own: the bridge only learns a window when Claude Code takes
/// a turn, and the endpoint may only be polled every so often. For each label
/// the fresher observation wins, except that a window which has already reset
/// never displaces one that is still running. Stale bridge windows still beat
/// an endpoint that refuses to answer at all.
///
/// `observed_at` becomes the oldest observation that survived the merge.
fn merge_claude_sources(
    bridge: Option<ProviderLimits>,
    http: ProviderLimits,
    now: i64,
) -> ProviderLimits {
    let Some(bridge) = bridge.filter(ProviderLimits::is_ready) else {
        return http;
    };
    if !http.is_ready() {
        return bridge;
    }
    let http_at = http.observed_at.unwrap_or(0);
    let bridge_at = bridge.observed_at.unwrap_or(0);
    let mut merged: Vec<(LimitWindow, i64)> = Vec::new();
    for (window, observed_at) in http
        .windows
        .iter()
        .map(|window| (window, http_at))
        .chain(bridge.windows.iter().map(|window| (window, bridge_at)))
    {
        match merged
            .iter_mut()
            .find(|(existing, _)| existing.label == window.label)
        {
            Some(entry) if prefers_window(window, observed_at, &entry.0, entry.1, now) => {
                *entry = (window.clone(), observed_at);
            }
            Some(_) => {}
            None => merged.push((window.clone(), observed_at)),
        }
    }
    merged.sort_by_key(|(window, _)| claude_window_rank(&window.label));
    let observed_at = merged.iter().map(|(_, at)| *at).min().filter(|at| *at > 0);
    ProviderLimits {
        windows: merged.into_iter().map(|(window, _)| window).collect(),
        observed_at,
        ..ProviderLimits::new("claude", ProviderState::Ready)
    }
}

/// Whether `candidate` describes a window's current state better than
/// `current` does: a running window beats a reset one whatever their ages,
/// otherwise the later observation wins.
fn prefers_window(
    candidate: &LimitWindow,
    candidate_at: i64,
    current: &LimitWindow,
    current_at: i64,
    now: i64,
) -> bool {
    if candidate.is_expired(now) != current.is_expired(now) {
        return !candidate.is_expired(now);
    }
    candidate_at > current_at
}

/// Display order of the claude windows, so a merge cannot reorder the row.
fn claude_window_rank(label: &str) -> u8 {
    match label {
        "5h" => 0,
        "7d" => 1,
        _ => 2,
    }
}

// ---------------------------------------------------------------------------
// claude statusline bridge
// ---------------------------------------------------------------------------

/// How long bridge windows stay trusted after their last statusline tick when
/// no window still has a future reset time.
const CLAUDE_BRIDGE_GRACE_SECS: i64 = 1800;

/// Shape of `<store>/claude-rate-limits.json`, written by the hidden
/// `kanban statusline-bridge` command and read by [`read_claude_bridge`].
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ClaudeBridgeFile {
    updated_at: i64,
    windows: Vec<LimitWindow>,
}

/// The machine-wide bridge file, next to the snapshot cache.
fn claude_bridge_path() -> Option<PathBuf> {
    store_root()
        .ok()
        .map(|root| root.join("claude-rate-limits.json"))
}

/// Read the `rate_limits` object Claude Code (>= 2.1.80) pipes to statusline
/// commands on every turn: `five_hour` / `seven_day` carry `used_percentage`
/// (0-100) and `resets_at` as Unix seconds. The OAuth usage response's
/// spellings (`utilization`, RFC 3339 `resets_at`) are tolerated so a field
/// rename degrades instead of going dark. Per-model `seven_day_*` buckets are
/// ignored — the row lists the account-level windows only.
pub fn parse_claude_statusline(value: &Value) -> Vec<LimitWindow> {
    let Some(limits) = value.get("rate_limits") else {
        return Vec::new();
    };
    [("five_hour", "5h"), ("seven_day", "7d")]
        .into_iter()
        .filter_map(|(key, label)| {
            let window = limits.get(key)?;
            let used = window
                .get("used_percentage")
                .and_then(Value::as_f64)
                .or_else(|| window.get("utilization").and_then(Value::as_f64))?;
            let resets_at = window
                .get("resets_at")
                .and_then(|at| match at {
                    Value::Number(_) => at.as_i64(),
                    Value::String(text) => parse_rfc3339(text),
                    _ => None,
                })
                .filter(|at| *at > 0);
            Some(LimitWindow::new(label, used, resets_at))
        })
        .collect()
}

/// Record fresh windows from the statusline shim. Best effort by design: a
/// failure here must never break the statusline that called in.
pub fn store_claude_bridge(windows: &[LimitWindow]) -> bool {
    let Some(path) = claude_bridge_path() else {
        return false;
    };
    if windows.is_empty() {
        return false;
    }
    if fs::create_dir_all(path.parent().unwrap_or(Path::new("/"))).is_err() {
        return false;
    }
    let file = ClaudeBridgeFile {
        updated_at: now_secs(),
        windows: windows.to_vec(),
    };
    let Ok(text) = serde_json::to_string(&file) else {
        return false;
    };
    limit_share::record_readings("claude", windows, file.updated_at);
    atomic_write_text(&path, &text).is_ok()
}

/// Read the `rate_limit_event` headless Claude Code (`-p --output-format
/// stream-json`) emits after each API call: `rate_limit_info.unifiedWindows`
/// carries `five_hour` / `seven_day` with `utilization` as a 0-1 fraction and
/// `resetsAt` as Unix seconds. Any other event yields nothing.
pub fn parse_claude_rate_limit_event(value: &Value) -> Vec<LimitWindow> {
    if value.get("type").and_then(Value::as_str) != Some("rate_limit_event") {
        return Vec::new();
    }
    let Some(windows) = value
        .get("rate_limit_info")
        .and_then(|info| info.get("unifiedWindows"))
    else {
        return Vec::new();
    };
    [("five_hour", "5h"), ("seven_day", "7d")]
        .into_iter()
        .filter_map(|(key, label)| {
            let window = windows.get(key)?;
            let used = window.get("utilization").and_then(Value::as_f64)? * 100.0;
            let resets_at = window
                .get("resetsAt")
                .and_then(Value::as_i64)
                .filter(|at| *at > 0);
            Some(LimitWindow::new(label, used, resets_at))
        })
        .collect()
}

/// Record the windows of a headless agent run's `rate_limit_event` into the
/// bridge file. Agent runs never render a statusline, so without this a board
/// driven only by delegated claude sessions would keep the numbers from the
/// last interactive turn — or the last usage-endpoint poll that was not
/// 429'd — while the five-hour window quietly drains. Windows the event does
/// not carry keep their previous bridge reading.
pub fn record_claude_stream_event(value: &Value) -> bool {
    let fresh = parse_claude_rate_limit_event(value);
    if fresh.is_empty() {
        return false;
    }
    let mut windows = read_claude_bridge()
        .map(|bridge| bridge.windows)
        .unwrap_or_default();
    windows.retain(|kept| fresh.iter().all(|window| window.label != kept.label));
    windows.extend(fresh);
    windows.sort_by_key(|window| claude_window_rank(&window.label));
    store_claude_bridge(&windows)
}

/// The recorded statusline bridge windows, when any exist. `observed_at`
/// carries the last statusline tick.
fn read_claude_bridge() -> Option<ProviderLimits> {
    let text = fs::read_to_string(claude_bridge_path()?).ok()?;
    let file: ClaudeBridgeFile = serde_json::from_str(&text).ok()?;
    if file.updated_at <= 0 || file.windows.is_empty() {
        return None;
    }
    Some(ProviderLimits {
        observed_at: Some(file.updated_at),
        windows: file.windows,
        ..ProviderLimits::new("claude", ProviderState::Ready)
    })
}

/// Bridge windows are current while *every* window has yet to reset; unknown
/// or already-past resets get a grace period after the last statusline tick.
///
/// One window still running is not enough: the 7-day window resets days out, so
/// an `any` test would keep a bridge file whose 5-hour window rolled over hours
/// ago on the row, and the usage endpoint would never be asked what the new
/// five-hour window holds.
fn claude_bridge_current(bridge: &ProviderLimits, now: i64) -> bool {
    bridge
        .windows
        .iter()
        .all(|window| window.resets_in(now).is_some())
        || now.saturating_sub(bridge.observed_at.unwrap_or(0)) < CLAUDE_BRIDGE_GRACE_SECS
}

/// Read the `five_hour` / `seven_day` objects of the OAuth usage response.
/// Each carries `utilization` (percent used) and an RFC 3339 `resets_at`.
pub fn parse_claude_usage(value: &Value) -> Vec<LimitWindow> {
    [("five_hour", "5h"), ("seven_day", "7d")]
        .into_iter()
        .filter_map(|(key, label)| {
            let window = value.get(key)?;
            let used = window.get("utilization")?.as_f64()?;
            let resets_at = window
                .get("resets_at")
                .and_then(Value::as_str)
                .and_then(parse_rfc3339);
            Some(LimitWindow::new(label, used, resets_at))
        })
        .collect()
}

fn parse_rfc3339(text: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|at| at.timestamp())
}

// ---------------------------------------------------------------------------
// codex — the OpenAI subscription behind the codex CLI *and* opencode's
// `openai/*` models: app-server RPC first, rollout files as the offline
// fallback, plus whatever a 429'd agent run last observed.
// ---------------------------------------------------------------------------

/// How often the codex app-server may be started for a background refresh.
/// The exchange costs no subscription usage but does spawn a process and take
/// a second or two, and the shortest window codex reports is five hours, so a
/// few minutes of lag costs nothing visible on the row.
pub const CODEX_RPC_MIN_INTERVAL_SECS: i64 = 300;

/// When the app-server was last asked. In memory and on disk, because a run of
/// `kanban` calls is a run of fresh processes (see `claude_usage_polled_at`).
static CODEX_RPC_POLLED_AT: AtomicI64 = AtomicI64::new(0);

fn codex_rpc_poll_path() -> Option<PathBuf> {
    store_root().ok().map(|root| root.join("codex-rpc-poll"))
}

fn codex_rpc_polled_at() -> i64 {
    let cached = CODEX_RPC_POLLED_AT.load(Ordering::SeqCst);
    if cached > 0 {
        return cached;
    }
    let stored = codex_rpc_poll_path()
        .and_then(|path| fs::read_to_string(path).ok())
        .and_then(|text| text.trim().parse::<i64>().ok())
        .unwrap_or(0);
    CODEX_RPC_POLLED_AT.store(stored, Ordering::SeqCst);
    stored
}

fn record_codex_rpc_poll(now: i64) {
    CODEX_RPC_POLLED_AT.store(now, Ordering::SeqCst);
    if let Some(path) = codex_rpc_poll_path() {
        let _ = fs::create_dir_all(path.parent().unwrap_or(Path::new("/")));
        let _ = atomic_write_text(&path, &now.to_string());
    }
}

/// Codex windows for a board refresh: the live app-server numbers when its
/// poll interval is due (or the user forced a refresh), the rollout files
/// otherwise. Whichever source answers, an observation the cache already holds
/// that is *newer* keeps the row — a 429'd run may have recorded the current
/// numbers seconds ago (see [`record_codex_usage`]).
fn resolve_codex(previous: Option<&LimitsSnapshot>, force: bool) -> ProviderLimits {
    let previous_entry = previous.and_then(|snapshot| snapshot.get("codex"));
    let now = now_secs();
    // Unit tests must never spawn the codex CLI.
    let rpc_due = !cfg!(test)
        && (force || now.saturating_sub(codex_rpc_polled_at()) >= CODEX_RPC_MIN_INTERVAL_SECS);
    if rpc_due {
        record_codex_rpc_poll(now);
        if let Ok(fresh) = fetch_codex_rpc() {
            return prefer_newer_observation(previous_entry, fresh);
        }
    }
    let rollout = fetch_codex();
    // A revoked login leaves the last rollout's numbers behind, and nothing
    // newer will ever arrive. Only a rollout written after the poll that saw
    // the sign-out (a codex run that worked, so the user signed back in) may
    // replace it before the next poll.
    if let Some(signed_out) = previous_entry.filter(|entry| entry.state == ProviderState::SignedOut)
        && observation_time(&rollout) <= codex_rpc_polled_at()
    {
        return signed_out.clone();
    }
    prefer_newer_observation(previous_entry, rollout)
}

/// Merge a codex reading observed elsewhere — the `x-codex-*` headers on the
/// 429 that killed an agent run — into the cached snapshot, so the row reports
/// the exhausted quota immediately instead of at the next poll. A machine that
/// drives OpenAI only through opencode has no other live source.
pub fn record_codex_usage(windows: Vec<LimitWindow>, observed_at: i64) {
    if windows.is_empty() {
        return;
    }
    let fresh = ProviderLimits {
        windows,
        observed_at: Some(observed_at),
        ..ProviderLimits::new("codex", ProviderState::Ready)
    };
    store_provider("codex", |previous| {
        prefer_newer_observation(previous, fresh)
    });
}

/// Replace one provider's entry in the cache, persisting it. `fetched_at`
/// stays put: it dates the last full fetch, and bumping it on a one-provider
/// update would keep the others (and any provider missing from the cache)
/// from ever being fetched again.
fn store_provider(provider: &str, update: impl FnOnce(Option<&ProviderLimits>) -> ProviderLimits) {
    let base = cached();
    let mut providers = base
        .as_ref()
        .map(|snapshot| snapshot.providers.clone())
        .unwrap_or_default();
    let fetched_at = base.map_or(0, |snapshot| snapshot.fetched_at);
    match providers
        .iter_mut()
        .find(|entry| entry.provider == provider)
    {
        Some(entry) => *entry = update(Some(entry)),
        None => providers.push(update(None)),
    }
    store(
        Arc::new(LimitsSnapshot {
            fetched_at,
            providers,
        }),
        true,
    );
}

/// Read codex rate-limit windows off the `x-codex-*` response headers OpenAI
/// sends with every `/v1/responses` call. opencode records them verbatim in
/// the transcript's error event, which is the only place a run driven through
/// opencode ever sees them. Header values are strings; both windows are
/// optional.
pub fn parse_codex_usage_headers(headers: &Value) -> Vec<LimitWindow> {
    let number = |key: &str| -> Option<f64> {
        let value = headers.get(key)?;
        value
            .as_f64()
            .or_else(|| value.as_str()?.trim().parse::<f64>().ok())
    };
    ["primary", "secondary"]
        .into_iter()
        .filter_map(|window| {
            let used = number(&format!("x-codex-{window}-used-percent"))?;
            let minutes = number(&format!("x-codex-{window}-window-minutes")).unwrap_or(0.0) as i64;
            let resets_at = number(&format!("x-codex-{window}-reset-at"))
                .map(|at| at as i64)
                .or_else(|| {
                    number(&format!("x-codex-{window}-reset-after-seconds"))
                        .map(|after| now_secs() + after as i64)
                });
            Some(LimitWindow::new(window_label(minutes), used, resets_at))
        })
        .collect()
}

fn codex_sessions_dir() -> Option<PathBuf> {
    let home = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(home_dir()?.join(".codex")))?;
    Some(home.join("sessions"))
}

fn fetch_codex() -> ProviderLimits {
    let Some(dir) = codex_sessions_dir().filter(|dir| dir.is_dir()) else {
        return ProviderLimits::new("codex", ProviderState::NotConfigured);
    };
    let Some(rollout) = newest_rollout(&dir) else {
        return ProviderLimits::new("codex", ProviderState::NotConfigured);
    };
    let Some(line) = last_rate_limit_line(&rollout) else {
        return ProviderLimits::new(
            "codex",
            ProviderState::Unavailable("no rate limits recorded yet".to_string()),
        );
    };
    let windows = parse_codex_rate_limits(&line);
    if windows.is_empty() {
        return ProviderLimits::new(
            "codex",
            ProviderState::Unavailable("no rate limits recorded yet".to_string()),
        );
    }
    ProviderLimits {
        windows,
        observed_at: file_modified_secs(&rollout),
        ..ProviderLimits::new("codex", ProviderState::Ready)
    }
}

/// Newest `rollout-*.jsonl` under `sessions/YYYY/MM/DD/`. Both the day
/// directories and the file names are ISO-ordered, so lexicographic ordering is
/// chronological; the newest day that actually holds a rollout wins.
fn newest_rollout(sessions_dir: &Path) -> Option<PathBuf> {
    let mut days = Vec::new();
    for year in sorted_dirs(sessions_dir) {
        for month in sorted_dirs(&year) {
            days.extend(sorted_dirs(&month));
        }
    }
    days.sort();
    for day in days.into_iter().rev() {
        let mut rollouts = fs::read_dir(&day)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("rollout-") && name.ends_with(".jsonl"))
            })
            .collect::<Vec<_>>();
        rollouts.sort();
        if let Some(newest) = rollouts.pop() {
            return Some(newest);
        }
    }
    None
}

fn sorted_dirs(parent: &Path) -> Vec<PathBuf> {
    let mut dirs = fs::read_dir(parent)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect::<Vec<_>>();
    dirs.sort();
    dirs
}

/// Last line of a rollout that carries a `rate_limits` payload. Rollouts grow
/// to megabytes, so the file is streamed and only the matching line kept.
fn last_rate_limit_line(path: &Path) -> Option<String> {
    let file = fs::File::open(path).ok()?;
    let mut latest = None;
    for line in BufReader::new(file)
        .lines()
        .map_while(std::result::Result::ok)
    {
        if line.contains("\"rate_limits\"") {
            latest = Some(line);
        }
    }
    latest
}

fn file_modified_secs(path: &Path) -> Option<i64> {
    let modified = fs::metadata(path).ok()?.modified().ok()?;
    Some(DateTime::<Utc>::from(modified).timestamp())
}

/// Read the `rate_limits` object codex records in its rollout transcript:
/// `primary`/`secondary` windows with `used_percent`, `window_minutes`, and a
/// Unix `resets_at`.
pub fn parse_codex_rate_limits(line: &str) -> Vec<LimitWindow> {
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    let Some(limits) = find_key(&value, "rate_limits") else {
        return Vec::new();
    };
    ["primary", "secondary"]
        .into_iter()
        .filter_map(|key| {
            let window = limits.get(key)?;
            let used = window.get("used_percent")?.as_f64()?;
            let minutes = window
                .get("window_minutes")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let resets_at = window.get("resets_at").and_then(Value::as_i64);
            Some(LimitWindow::new(window_label(minutes), used, resets_at))
        })
        .collect()
}

/// Depth-first search for an object key, used to locate `rate_limits` without
/// depending on where codex nests it inside the rollout event.
fn find_key<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    match value {
        Value::Object(map) => {
            if let Some(found) = map.get(key).filter(|found| found.is_object()) {
                return Some(found);
            }
            map.values().find_map(|nested| find_key(nested, key))
        }
        Value::Array(items) => items.iter().find_map(|nested| find_key(nested, key)),
        _ => None,
    }
}

/// Window length in minutes as the board's short label.
pub fn window_label(minutes: i64) -> String {
    match minutes {
        m if m <= 0 => "window".to_string(),
        m if m < 60 => format!("{m}m"),
        m if m < 1440 => format!("{}h", m / 60),
        43200 => "mon".to_string(),
        m if m % 1440 == 0 => format!("{}d", m / 1440),
        m => format!("{}h", m / 60),
    }
}

/// Compact time span for the board and the CLI: `<1m`, `48m`, `3h12m`,
/// `6d4h`, `23d`.
pub fn format_span(seconds: i64) -> String {
    match seconds {
        s if s < 60 => "<1m".to_string(),
        s if s < 3600 => format!("{}m", s / 60),
        s if s < 86_400 => format!("{}h{:02}m", s / 3600, (s % 3600) / 60),
        s if s < 7 * 86_400 => format!("{}d{}h", s / 86_400, (s % 86_400) / 3600),
        s => format!("{}d", s / 86_400),
    }
}

// ---------------------------------------------------------------------------
// grok
// ---------------------------------------------------------------------------

const GROK_BILLING_URL: &str = "https://cli-chat-proxy.grok.com/v1/billing?format=credits";

fn grok_auth_path() -> Option<PathBuf> {
    Some(home_dir()?.join(".grok").join("auth.json"))
}

/// The stored grok CLI session: bearer key and user id. `auth.json` is keyed by
/// `<issuer>::<client id>`, so the single entry is taken as-is.
fn grok_auth_entry(path: &Path) -> Option<Value> {
    let text = fs::read_to_string(path).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    value.as_object()?.values().next().cloned()
}

fn grok_session(path: &Path) -> Option<(String, String)> {
    let entry = grok_auth_entry(path)?;
    let key = entry.get("key")?.as_str()?.to_string();
    let user_id = entry
        .get("user_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    (!key.is_empty()).then_some((key, user_id))
}

/// Renew the access token this long before its stated expiry, so a poll never
/// races the boundary. Same skew as Claude: grok's OIDC key lasts ~6h.
const GROK_TOKEN_SKEW_SECS: i64 = 300;

fn grok_token_needs_refresh(path: &Path, now: i64) -> bool {
    grok_auth_entry(path)
        .as_ref()
        .and_then(|entry| entry.get("expires_at"))
        .and_then(Value::as_str)
        .and_then(parse_rfc3339)
        .is_some_and(|expires_at| expires_at <= now + GROK_TOKEN_SKEW_SECS)
}

fn fetch_grok() -> ProviderLimits {
    fetch_grok_inner(true)
}

fn fetch_grok_inner(allow_refresh: bool) -> ProviderLimits {
    let Some(path) = grok_auth_path().filter(|path| path.exists()) else {
        return ProviderLimits::new("grok", ProviderState::NotConfigured);
    };
    if allow_refresh && grok_token_needs_refresh(&path, now_secs()) {
        let _ = refresh_grok_cli();
        return fetch_grok_inner(false);
    }
    let Some((key, user_id)) = grok_session(&path) else {
        return ProviderLimits::new("grok", ProviderState::SignedOut);
    };
    let headers = [
        ("Authorization", format!("Bearer {key}")),
        ("X-XAI-Token-Auth", "xai-grok-cli".to_string()),
        ("x-userid", user_id),
        ("Accept", "application/json".to_string()),
    ];
    match http_get_json(GROK_BILLING_URL, &headers) {
        Ok(value) => match parse_grok_billing(&value) {
            Some(window) => ProviderLimits {
                windows: vec![window],
                ..ProviderLimits::new("grok", ProviderState::Ready)
            },
            None => ProviderLimits::new(
                "grok",
                ProviderState::Unavailable("no billing period".to_string()),
            ),
        },
        Err(err) => {
            let state = err.into_state();
            if allow_refresh && matches!(state, ProviderState::SignedOut) {
                let _ = refresh_grok_cli();
                return fetch_grok_inner(false);
            }
            ProviderLimits::new("grok", state)
        }
    }
}

/// Read the grok billing response: one window for the current billing period,
/// labelled by its period type and reset at the period end.
///
/// `creditUsagePercent` is not always present: a freshly rolled window, and
/// some 200s before the credits view is populated, omit it. `productUsage`
/// (preferring `GrokBuild`, the coding quota) is the fallback; a live
/// `currentPeriod` with no percent at all is 0% used rather than n/a.
pub fn parse_grok_billing(value: &Value) -> Option<LimitWindow> {
    let config = value.get("config")?;
    let used = grok_used_percent(config)?;
    let period = config.get("currentPeriod");
    let label = period
        .and_then(|period| period.get("type"))
        .and_then(Value::as_str)
        .map(grok_period_label)
        .unwrap_or("period");
    let resets_at = period
        .and_then(|period| period.get("end"))
        .and_then(Value::as_str)
        .and_then(parse_rfc3339)
        .or_else(|| {
            config
                .get("billingPeriodEnd")
                .and_then(Value::as_str)
                .and_then(parse_rfc3339)
        });
    Some(LimitWindow::new(label, used, resets_at))
}

fn grok_used_percent(config: &Value) -> Option<f64> {
    grok_json_f64(config.get("creditUsagePercent"))
        .or_else(|| grok_product_used_percent(config))
        .or_else(|| config.get("currentPeriod").is_some().then_some(0.0))
}

fn grok_product_used_percent(config: &Value) -> Option<f64> {
    let products = config.get("productUsage")?.as_array()?;
    let mut fallback = None;
    for product in products {
        let Some(percent) = grok_json_f64(product.get("usagePercent")) else {
            continue;
        };
        let name = product
            .get("product")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if name.eq_ignore_ascii_case("GrokBuild") {
            return Some(percent);
        }
        fallback = Some(fallback.map_or(percent, |current: f64| current.max(percent)));
    }
    fallback
}

fn grok_json_f64(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse().ok(),
        Value::Object(map) => map.get("val").and_then(Value::as_f64),
        _ => None,
    }
}

fn grok_period_label(period_type: &str) -> &'static str {
    match period_type {
        "USAGE_PERIOD_TYPE_DAILY" => "24h",
        "USAGE_PERIOD_TYPE_WEEKLY" => "7d",
        "USAGE_PERIOD_TYPE_MONTHLY" => "mon",
        _ => "period",
    }
}

// ---------------------------------------------------------------------------
// zai
// ---------------------------------------------------------------------------

const ZAI_QUOTA_URL: &str = "https://api.z.ai/api/monitor/usage/quota/limit";

/// opencode's credential store, shared by the providers connected through it.
fn opencode_auth_path() -> Option<PathBuf> {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| home_dir().map(|home| home.join(".local").join("share")))?;
    Some(data.join("opencode").join("auth.json"))
}

/// The GLM Coding Plan API key from opencode's credential store. An auth.json
/// without a `zai-coding-plan` entry simply has no plan here.
fn zai_api_key(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    let key = value
        .get("zai-coding-plan")?
        .get("key")?
        .as_str()?
        .to_string();
    (!key.is_empty()).then_some(key)
}

fn fetch_zai() -> ProviderLimits {
    let Some(path) = opencode_auth_path().filter(|path| path.exists()) else {
        return ProviderLimits::new("zai", ProviderState::NotConfigured);
    };
    let Some(key) = zai_api_key(&path) else {
        return ProviderLimits::new("zai", ProviderState::NotConfigured);
    };
    let headers = [
        ("Authorization", format!("Bearer {key}")),
        ("Accept", "application/json".to_string()),
    ];
    match http_get_json(ZAI_QUOTA_URL, &headers) {
        Ok(value) => {
            let windows = parse_zai_quota(&value);
            if windows.is_empty() {
                ProviderLimits::new("zai", ProviderState::Unavailable("no quota".to_string()))
            } else {
                ProviderLimits {
                    windows,
                    ..ProviderLimits::new("zai", ProviderState::Ready)
                }
            }
        }
        Err(err) => ProviderLimits::new("zai", err.into_state()),
    }
}

/// Window length of one z.ai limit entry in minutes. `unit` is the API's time
/// unit enum (day/hour/minute/week); the `TIME_LIMIT` pair `(unit 5, number 1)`
/// is a sentinel meaning the monthly MCP allowance, not a real 1-minute window.
fn zai_window_minutes(limit: &Value) -> i64 {
    let number = limit
        .get("number")
        .and_then(Value::as_i64)
        .unwrap_or(0)
        .max(0);
    let unit = limit.get("unit").and_then(Value::as_i64).unwrap_or(0);
    if limit.get("type").and_then(Value::as_str) == Some("TIME_LIMIT") && unit == 5 && number == 1 {
        return 43_200;
    }
    let per_unit = match unit {
        1 => 1_440,
        3 => 60,
        5 => 1,
        6 => 10_080,
        _ => 0,
    };
    number.saturating_mul(per_unit)
}

/// Used percentage of one z.ai limit entry: `currentValue / usage` is exact,
/// the integer `percentage` is the rounded fallback.
fn zai_used_percent(limit: &Value) -> Option<f64> {
    if let Some(total) = limit
        .get("usage")
        .and_then(Value::as_f64)
        .filter(|t| *t > 0.0)
    {
        let used = limit
            .get("currentValue")
            .and_then(Value::as_f64)
            .or_else(|| {
                limit
                    .get("remaining")
                    .and_then(Value::as_f64)
                    .map(|remaining| (total - remaining).max(0.0))
            });
        if let Some(used) = used {
            return Some(used / total * 100.0);
        }
    }
    limit.get("percentage").and_then(Value::as_f64)
}

/// Read the z.ai quota response: one window per `data.limits[]` entry that
/// carries a usage percentage, labelled by its window length. `nextResetTime`
/// is Unix milliseconds.
pub fn parse_zai_quota(value: &Value) -> Vec<LimitWindow> {
    let Some(limits) = value.get("data").and_then(|data| data.get("limits")) else {
        return Vec::new();
    };
    limits
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|limit| {
            let used = zai_used_percent(limit)?;
            let resets_at = limit
                .get("nextResetTime")
                .and_then(Value::as_i64)
                .filter(|millis| *millis > 0)
                .map(|millis| millis / 1000);
            Some(LimitWindow::new(
                window_label(zai_window_minutes(limit)),
                used,
                resets_at,
            ))
        })
        .collect()
}

// ---------------------------------------------------------------------------
// synthetic
// ---------------------------------------------------------------------------

const SYNTHETIC_QUOTAS_URL: &str = "https://api.synthetic.new/v2/quotas";

/// The synthetic API key from opencode's credential store, written by its
/// connect flow. An auth.json without the entry simply has no synthetic
/// subscription here; `$SYNTHETIC_API_KEY` is honored first in
/// `fetch_synthetic`.
fn synthetic_key_from_store(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    let key = value.get("synthetic")?.get("key")?.as_str()?.to_string();
    (!key.is_empty()).then_some(key)
}

fn fetch_synthetic() -> ProviderLimits {
    let Some(key) = std::env::var_os("SYNTHETIC_API_KEY")
        .filter(|key| !key.is_empty())
        .map(|key| key.to_string_lossy().to_string())
        .or_else(|| {
            opencode_auth_path()
                .filter(|path| path.exists())
                .and_then(|path| synthetic_key_from_store(&path))
        })
    else {
        return ProviderLimits::new("synthetic", ProviderState::NotConfigured);
    };
    let headers = [
        ("Authorization", format!("Bearer {key}")),
        ("Accept", "application/json".to_string()),
    ];
    match http_get_json(SYNTHETIC_QUOTAS_URL, &headers) {
        Ok(value) => {
            let windows = parse_synthetic_quotas(&value);
            if windows.is_empty() {
                ProviderLimits::new(
                    "synthetic",
                    ProviderState::Unavailable("no quota".to_string()),
                )
            } else {
                ProviderLimits {
                    windows,
                    ..ProviderLimits::new("synthetic", ProviderState::Ready)
                }
            }
        }
        Err(err) => ProviderLimits::new("synthetic", err.into_state()),
    }
}

/// Read the quotas response: the five-hour request window — the rolling
/// regeneration state is the live number, `subscription` requests/limit the
/// fallback, its `renewsAt` the window rollover — and the weekly credit
/// window from `percentRemaining`, regenerating at `nextRegenAt`.
pub fn parse_synthetic_quotas(value: &Value) -> Vec<LimitWindow> {
    let mut windows = Vec::new();
    let subscription = value.get("subscription");
    let used = value
        .get("rollingFiveHourLimit")
        .and_then(|rolling| {
            let max = rolling.get("max")?.as_f64()?;
            let remaining = rolling.get("remaining")?.as_f64()?;
            (max > 0.0).then(|| 100.0 - remaining / max * 100.0)
        })
        .or_else(|| {
            let limit = subscription?.get("limit")?.as_f64()?;
            let requests = subscription?
                .get("requests")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            (limit > 0.0).then(|| requests / limit * 100.0)
        });
    if let Some(used) = used {
        let resets_at = subscription
            .and_then(|subscription| subscription.get("renewsAt"))
            .and_then(Value::as_str)
            .and_then(parse_rfc3339);
        windows.push(LimitWindow::new("5h", used, resets_at).rolling());
    }
    let weekly = value.get("weeklyTokenLimit");
    if let Some(remaining) = weekly
        .and_then(|weekly| weekly.get("percentRemaining"))
        .and_then(Value::as_f64)
    {
        let resets_at = weekly
            .and_then(|weekly| weekly.get("nextRegenAt"))
            .and_then(Value::as_str)
            .and_then(parse_rfc3339);
        windows.push(LimitWindow::new("7d", 100.0 - remaining, resets_at).rolling());
    }
    windows
}

// ---------------------------------------------------------------------------
// kimi — the Kimi Code subscription, signed in through omp or kimi-cli.
// ---------------------------------------------------------------------------

const KIMI_USAGE_URL: &str = "https://api.kimi.com/coding/v1/usages";

/// Where a Kimi Code access token is renewed from its refresh token.
const KIMI_TOKEN_URL: &str = "https://auth.kimi.com/api/oauth/token";

/// Kimi Code's public OAuth client id — the one kimi-cli and omp log in with.
const KIMI_CLIENT_ID: &str = "17e5f671-d194-4dfb-9706-5516cb48c098";

/// omp stores `expires` this much ahead of the real expiry; kanban matches it
/// so both agree on when the token is due.
const KIMI_EXPIRY_SKEW_SECS: i64 = 300;

/// How long `sqlite3` may take to read omp's credential store.
const SQLITE_TIMEOUT: Duration = Duration::from_secs(5);

/// omp's agent directory, whose `agent.db` holds its OAuth logins and the
/// usage it last polled.
fn omp_agent_db() -> Option<PathBuf> {
    Some(home_dir()?.join(".omp").join("agent").join("agent.db"))
}

/// kimi-cli's stored OAuth login (`$KIMI_SHARE_DIR` respected).
fn kimi_cli_credentials_path() -> Option<PathBuf> {
    let share = std::env::var_os("KIMI_SHARE_DIR")
        .map(PathBuf::from)
        .or_else(|| Some(home_dir()?.join(".kimi")))?;
    Some(share.join("credentials").join("kimi-code.json"))
}

/// Run one read-only query against an SQLite file through the `sqlite3` CLI
/// (no SQLite is linked into the crate) and return its `-json` rows. `None`
/// when `sqlite3` is missing, fails, or the query matches nothing.
fn sqlite_json_rows(db: &Path, query: &str) -> Option<Vec<Value>> {
    let mut child = Command::new("sqlite3")
        .arg("-readonly")
        .arg("-json")
        .arg(db)
        .arg(query)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = thread::spawn(move || {
        let mut text = String::new();
        let _ = std::io::Read::read_to_string(&mut stdout, &mut text);
        text
    });
    let status = wait_with_timeout(&mut child, SQLITE_TIMEOUT).ok()??;
    let text = reader.join().ok()?;
    if !status.success() || text.trim().is_empty() {
        return None;
    }
    serde_json::from_str::<Vec<Value>>(&text)
        .ok()
        .filter(|rows| !rows.is_empty())
}

/// A Kimi Code OAuth access token and its expiry (Unix seconds).
#[derive(Debug, Clone, PartialEq)]
struct KimiToken {
    access: String,
    expires_at: Option<i64>,
}

impl KimiToken {
    fn is_expired(&self, now: i64) -> bool {
        self.expires_at.is_some_and(|at| at <= now + 30)
    }
}

/// The `kimi-code` login omp stores in `auth_credentials.data` (`access`,
/// `expires` in Unix milliseconds).
fn parse_omp_kimi_credential(data: &Value) -> Option<KimiToken> {
    let access = data.get("access")?.as_str()?.to_string();
    (!access.is_empty()).then(|| KimiToken {
        access,
        expires_at: data
            .get("expires")
            .and_then(Value::as_i64)
            .map(|millis| millis / 1000),
    })
}

/// kimi-cli's `kimi-code.json` (`access_token`, `expires_at` in Unix seconds,
/// possibly fractional).
fn parse_kimi_cli_credential(value: &Value) -> Option<KimiToken> {
    let access = value.get("access_token")?.as_str()?.to_string();
    (!access.is_empty()).then(|| KimiToken {
        access,
        expires_at: value
            .get("expires_at")
            .and_then(Value::as_f64)
            .map(|secs| secs as i64),
    })
}

/// omp's active kimi login: its `auth_credentials` row id and `data` blob.
fn omp_kimi_login(db: &Path) -> Option<(i64, Value)> {
    let rows = sqlite_json_rows(
        db,
        "SELECT id, data FROM auth_credentials WHERE provider = 'kimi-code' \
         AND credential_type = 'oauth' AND disabled_cause IS NULL \
         ORDER BY updated_at DESC LIMIT 1",
    )?;
    let row = rows.first()?;
    let id = row.get("id")?.as_i64()?;
    let data: Value = serde_json::from_str(row.get("data")?.as_str()?).ok()?;
    Some((id, data))
}

/// The login omp stores after a refresh grant: the new access token, the
/// rotated refresh token (or the old one when the server keeps it), and the
/// skewed expiry in Unix milliseconds. Other fields (`accountId`, …) carry
/// over. `None` when the response holds no usable token.
pub fn renewed_omp_kimi_login(previous: &Value, response: &Value, now: i64) -> Option<Value> {
    let access = response.get("access_token")?.as_str()?;
    let lifetime = response.get("expires_in")?.as_i64()?;
    if access.is_empty() {
        return None;
    }
    let mut data = previous.clone();
    let object = data.as_object_mut()?;
    object.insert("access".to_string(), json!(access));
    if let Some(refresh) = response
        .get("refresh_token")
        .and_then(Value::as_str)
        .filter(|refresh| !refresh.is_empty())
    {
        object.insert("refresh".to_string(), json!(refresh));
    }
    object.insert(
        "expires".to_string(),
        json!((now + lifetime - KIMI_EXPIRY_SKEW_SECS) * 1000),
    );
    Some(data)
}

/// Headers kimi-cli identifies itself with; omp sends the same set and the
/// token endpoint ties a login to its device id.
fn kimi_client_headers() -> Vec<(&'static str, String)> {
    let device_id = home_dir()
        .and_then(|home| fs::read_to_string(home.join(".omp/agent/kimi-device-id")).ok())
        .map(|text| text.trim().to_string())
        .filter(|id| !id.is_empty());
    let mut headers = vec![
        ("User-Agent", "KimiCLI/kanban4ai".to_string()),
        ("X-Msh-Platform", "kimi_cli".to_string()),
    ];
    if let Some(device_id) = device_id {
        headers.push(("X-Msh-Device-Id", device_id));
    }
    headers
}

/// Renew omp's expired kimi login with its refresh token and write the result
/// back into omp's store, so omp keeps working with the token the server now
/// expects (the refresh token may rotate). omp only renews while it runs; a
/// board left open for hours would otherwise read days-old usage history.
fn refresh_omp_kimi_token(db: &Path, now: i64) -> std::result::Result<KimiToken, HttpError> {
    let (id, data) = omp_kimi_login(db).ok_or(HttpError::Status(401))?;
    let refresh = data
        .get("refresh")
        .and_then(Value::as_str)
        .filter(|refresh| !refresh.is_empty())
        .ok_or(HttpError::Status(401))?
        .to_string();
    let form = format!(
        "grant_type=refresh_token&refresh_token={}&client_id={}",
        form_encode(&refresh),
        form_encode(KIMI_CLIENT_ID)
    );
    let mut headers = kimi_client_headers();
    headers.push((
        "Content-Type",
        "application/x-www-form-urlencoded".to_string(),
    ));
    headers.push(("Accept", "application/json".to_string()));
    let response = http_request_json(KIMI_TOKEN_URL, &headers, Some(&form)).map_err(|err| {
        // A revoked refresh token answers 400/401 invalid_grant: signed out.
        match err {
            HttpError::Status(400) => HttpError::Status(401),
            other => other,
        }
    })?;
    let renewed = renewed_omp_kimi_login(&data, &response, now)
        .ok_or_else(|| HttpError::Transport("no kimi access token".to_string()))?;
    // Compare-and-swap on the old refresh token: if omp renewed meanwhile,
    // its own write wins and this fetch still uses the token it got.
    let quote = |text: &str| text.replace('\'', "''");
    let _ = sqlite_exec(
        db,
        &format!(
            "UPDATE auth_credentials SET data = '{}', updated_at = {now} \
             WHERE id = {id} AND json_extract(data, '$.refresh') = '{}'",
            quote(&renewed.to_string()),
            quote(&refresh)
        ),
    );
    parse_omp_kimi_credential(&renewed)
        .ok_or_else(|| HttpError::Transport("no kimi access token".to_string()))
}

/// Run one write statement against an SQLite file through the `sqlite3` CLI,
/// waiting briefly for a lock held by a running omp.
fn sqlite_exec(db: &Path, statement: &str) -> bool {
    let Ok(mut child) = Command::new("sqlite3")
        .arg("-cmd")
        .arg(".timeout 3000")
        .arg(db)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    // The statement goes over stdin: it holds tokens that must stay out of
    // `ps` output.
    if let Some(mut stdin) = child.stdin.take()
        && stdin.write_all(statement.as_bytes()).is_err()
    {
        let _ = child.kill();
        return false;
    }
    matches!(
        wait_with_timeout(&mut child, SQLITE_TIMEOUT),
        Ok(Some(status)) if status.success()
    )
}

fn kimi_cli_token() -> Option<KimiToken> {
    let text = fs::read_to_string(kimi_cli_credentials_path()?).ok()?;
    parse_kimi_cli_credential(&serde_json::from_str(&text).ok()?)
}

/// The windows omp last polled for its kimi login (`usage_history`, newest
/// row per limit), and when it polled them. Used only when no live read
/// succeeds (offline, refresh rejected); the board marks its age.
fn omp_kimi_history(db: &Path) -> Option<(Vec<LimitWindow>, i64)> {
    let rows = sqlite_json_rows(
        db,
        "SELECT label, used_fraction, resets_at, recorded_at FROM usage_history \
         WHERE id IN (SELECT MAX(id) FROM usage_history \
         WHERE provider = 'kimi-code' GROUP BY limit_id) ORDER BY limit_id",
    )?;
    let windows = parse_omp_kimi_history(&rows);
    let observed = rows
        .iter()
        .filter_map(|row| row.get("recorded_at").and_then(Value::as_i64))
        .max()?
        / 1000;
    (!windows.is_empty()).then_some((windows, observed))
}

/// omp's `usage_history` rows for kimi: `used_fraction` 0..1, `resets_at`
/// Unix milliseconds, labelled `5h limit` / `Monthly total` / `Monthly code`
/// (the code row only splits the spend by channel, so it is dropped).
pub fn parse_omp_kimi_history(rows: &[Value]) -> Vec<LimitWindow> {
    rows.iter()
        .filter_map(|row| {
            let used = row.get("used_fraction")?.as_f64()? * 100.0;
            let label = row.get("label")?.as_str()?.to_ascii_lowercase();
            if label.contains("code") {
                return None;
            }
            let label = if label.contains("month") || label.contains("total") {
                "mon".to_string()
            } else {
                label
                    .split_whitespace()
                    .next()
                    .unwrap_or("window")
                    .to_string()
            };
            let resets_at = row
                .get("resets_at")
                .and_then(Value::as_i64)
                .map(|millis| millis / 1000);
            Some(LimitWindow::new(label, used, resets_at))
        })
        .collect()
}

fn fetch_kimi() -> ProviderLimits {
    let now = now_secs();
    let omp_db = omp_agent_db().filter(|path| path.exists());
    let mut refresh_error = None;
    let omp_token = omp_db.as_deref().and_then(|db| {
        let (_, data) = omp_kimi_login(db)?;
        let token = parse_omp_kimi_credential(&data)?;
        if !token.is_expired(now) {
            return Some(token);
        }
        refresh_omp_kimi_token(db, now)
            .map_err(|err| refresh_error = Some(err))
            .ok()
    });
    let token = omp_token.or_else(|| kimi_cli_token().filter(|token| !token.is_expired(now)));
    let live = token.map(|token| {
        let headers = [
            ("Authorization", format!("Bearer {}", token.access)),
            ("Accept", "application/json".to_string()),
        ];
        http_get_json(KIMI_USAGE_URL, &headers).map(|value| parse_kimi_usage(&value))
    });
    let live_error = match live {
        Some(Ok(windows)) if !windows.is_empty() => {
            return ProviderLimits {
                windows,
                ..ProviderLimits::new("kimi", ProviderState::Ready)
            };
        }
        Some(Err(err)) => Some(err),
        _ => refresh_error,
    };
    // No live read: what omp polled last still beats nothing.
    if let Some(entry) = omp_db.as_deref().and_then(kimi_from_history) {
        return entry;
    }
    if let Some(err) = live_error {
        return ProviderLimits::new("kimi", err.into_state());
    }
    let signed_in = omp_db.as_deref().is_some_and(|db| {
        sqlite_json_rows(
            db,
            "SELECT 1 AS x FROM auth_credentials WHERE provider = 'kimi-code' LIMIT 1",
        )
        .is_some()
    }) || kimi_cli_credentials_path().is_some_and(|path| path.exists());
    if signed_in {
        ProviderLimits::new("kimi", ProviderState::Unavailable("no quota".to_string()))
    } else {
        ProviderLimits::new("kimi", ProviderState::NotConfigured)
    }
}

fn kimi_from_history(db: &Path) -> Option<ProviderLimits> {
    let (windows, observed_at) = omp_kimi_history(db)?;
    Some(ProviderLimits {
        windows,
        observed_at: Some(observed_at),
        ..ProviderLimits::new("kimi", ProviderState::Ready)
    })
}

/// Read the Kimi Code usage response. `limits[]` carries the authoritative
/// five-hour burst window as `window.duration`/`timeUnit` plus
/// `detail.limit`/`used`/`remaining`/`resetTime` (string numbers). The
/// duplicate `usages.limit_5h` aggregate can report the subscription window
/// separately, so it is used only when `limits[]` has no five-hour entry.
/// Other `usages` entries provide the monthly quotas, and older payloads use
/// the `usage` summary as `7d`.
pub fn parse_kimi_usage(value: &Value) -> Vec<LimitWindow> {
    fn number(value: Option<&Value>) -> Option<f64> {
        let value = value?;
        value
            .as_f64()
            .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
    }
    fn reset(entry: &Value) -> Option<i64> {
        ["reset_time", "resetTime", "reset_at", "resetAt"]
            .iter()
            .find_map(|key| entry.get(*key)?.as_str().and_then(parse_rfc3339))
    }
    fn detail_used(detail: &Value) -> Option<f64> {
        let limit = number(detail.get("limit")).filter(|limit| *limit > 0.0)?;
        let used = number(detail.get("used"))
            .or_else(|| number(detail.get("remaining")).map(|left| limit - left))?;
        Some(used / limit * 100.0)
    }

    let mut windows = Vec::new();
    for item in value
        .get("limits")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let detail = item.get("detail").unwrap_or(item);
        let Some(used) = detail_used(detail) else {
            continue;
        };
        let window = item.get("window");
        let duration = number(window.and_then(|w| w.get("duration"))).unwrap_or(0.0) as i64;
        let unit = window
            .and_then(|w| w.get("timeUnit"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_uppercase();
        let minutes = if unit.contains("MINUTE") {
            duration
        } else if unit.contains("HOUR") {
            duration * 60
        } else if unit.contains("DAY") {
            duration * 1_440
        } else if unit.contains("WEEK") {
            duration * 10_080
        } else {
            0
        };
        windows.push(LimitWindow::new(window_label(minutes), used, reset(detail)));
    }

    let has_five_hour_limit = windows.iter().any(|window| window.label == "5h");
    if let Some(usages) = value.get("usages").and_then(Value::as_object) {
        for (key, entry) in usages {
            if key == "limit_5h" && has_five_hour_limit {
                continue;
            }
            let Some(used) = number(entry.get("used_ratio")).map(|ratio| ratio * 100.0) else {
                continue;
            };
            // `month_code` only splits the monthly spend by channel (code vs
            // web); it is not a separate quota, so it never becomes a window.
            if key.trim_start_matches("limit_") == "month_code" {
                continue;
            }
            let label = match key.trim_start_matches("limit_") {
                "month_total" => "mon".to_string(),
                other => other.to_string(),
            };
            windows.push(LimitWindow::new(label, used, reset(entry)));
        }
    }

    if let Some(summary) = value.get("usage")
        && let Some(used) = detail_used(summary)
    {
        windows.push(LimitWindow::new("7d", used, reset(summary)));
    }
    windows
}

// ---------------------------------------------------------------------------
// qwen — the Alibaba Token Plan subscription (Qwen models), signed in
// through omp: the `alibaba-token-plan` credential pairs the API token with
// the console cookies pasted from the token plan usage page.
// ---------------------------------------------------------------------------

/// The China (Beijing) Token Plan endpoint; a credential whose `baseUrl`
/// matches it is read through the 百炼 console instead of QwenCloud (keys are
/// region-locked, and so are the consoles).
const QWEN_CN_BASE_URL: &str = "https://token-plan.cn-beijing.maas.aliyuncs.com/compatible-mode/v1";

/// The console data-gateway API that reports Token Plan usage — the same one
/// the usage page calls.
const QWEN_USAGE_API: &str = "zeldaHttp.apikeyMgr./tokenplan/personal/api/v2/usage";

/// The console endpoints answer a browser; the pasted cookies are rejected
/// without one.
const QWEN_USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) \
AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36";

/// One console's endpoints and the gateway constants its usage call expects.
struct QwenConsole {
    origin: &'static str,
    dashboard_url: &'static str,
    session_url: &'static str,
    usage_host: &'static str,
    gateway_action: &'static str,
    region: &'static str,
    cornerstone: Value,
    china: bool,
}

impl QwenConsole {
    fn usage_url(&self) -> String {
        format!(
            "{}/data/api.json?product=sfm_bailian&action={}&api={}",
            self.usage_host,
            self.gateway_action,
            form_encode(QWEN_USAGE_API)
        )
    }
}

fn qwen_console(china: bool) -> QwenConsole {
    if china {
        QwenConsole {
            origin: "https://bailian.console.aliyun.com",
            dashboard_url: "https://bailian.console.aliyun.com/cn-beijing?tab=plan",
            session_url: "https://bailian.console.aliyun.com/cn-beijing?tab=plan",
            usage_host: "https://bailian-cs.console.aliyun.com",
            gateway_action: "BroadScopeAspnGateway",
            region: "cn-beijing",
            cornerstone: json!({
                "feURL": "https://bailian.console.aliyun.com/cn-beijing?tab=plan#/efm/subscription/token-plan/personal",
                "protocol": "V2",
                "console": "ONE_CONSOLE",
                "productCode": "p_efm",
                "switchAgent": 12608464,
                "switchUserType": 3,
                "domain": "bailian.console.aliyun.com",
                "consoleSite": "BAILIAN_ALIYUN",
                "userNickName": "",
                "userPrincipalName": "",
                "xsp_lang": "zh-CN",
            }),
            china: true,
        }
    } else {
        QwenConsole {
            origin: "https://home.qwencloud.com",
            dashboard_url: "https://home.qwencloud.com/billing/subscription/token-plan-individual",
            session_url: "https://home.qwencloud.com/tool/user/info.json",
            usage_host: "https://cs-data.qwencloud.com",
            gateway_action: "IntlBroadScopeAspnGateway",
            region: "ap-southeast-1",
            cornerstone: json!({
                "domain": "home.qwencloud.com",
                "consoleSite": "QWENCLOUD",
                "console": "ONE_CONSOLE",
                "xsp_lang": "en-US",
                "protocol": "V2",
                "productCode": "p_efm",
            }),
            china: false,
        }
    }
}

/// What the usage read needs from omp's `alibaba-token-plan` credential: the
/// console cookie and the region. The API token itself is never sent — the
/// console answers the cookie.
#[derive(Debug, Clone, PartialEq)]
pub struct QwenCredential {
    cookie: String,
    china: bool,
}

/// omp stores the Token Plan key as `data.key`: either a bare `sk-…` token
/// (which cannot read usage) or a stringified JSON object
/// `{token, cookie, baseUrl?}` — the cookie pasted from the usage page, the
/// optional `baseUrl` pinning the China region. `None` when there is no
/// usable cookie.
pub fn parse_qwen_credential(data: &Value) -> Option<QwenCredential> {
    let key = data.get("key")?.as_str()?.trim();
    if !key.starts_with('{') {
        return None;
    }
    let inner: Value = serde_json::from_str(key).ok()?;
    let cookie = inner.get("cookie")?.as_str()?.trim();
    if cookie.is_empty() {
        return None;
    }
    let china = inner
        .get("baseUrl")
        .and_then(Value::as_str)
        .is_some_and(|url| url.trim_end_matches('/') == QWEN_CN_BASE_URL.trim_end_matches('/'));
    Some(QwenCredential {
        cookie: cookie.to_string(),
        china,
    })
}

/// The CSRF cookie the console wants echoed back as headers, when the pasted
/// set carries one.
fn qwen_csrf_token(cookie: &str) -> Option<String> {
    for name in ["login_aliyunid_csrf", "csrf"] {
        for pair in cookie.split(';') {
            if let Some((key, value)) = pair.split_once('=')
                && key.trim() == name
                && !value.trim().is_empty()
            {
                return Some(value.trim().to_string());
            }
        }
    }
    None
}

/// The session token (`secToken`) the usage call is signed with. QwenCloud
/// answers JSON (`data.secToken`); the 百炼 console embeds `SEC_TOKEN: "…"`
/// in the dashboard page. A redirect or a payload without the token means
/// the pasted cookies no longer sign in.
fn fetch_qwen_sec_token(console: &QwenConsole, cookie: &str) -> Result<String, HttpError> {
    let accept = if console.china {
        "text/html,application/xhtml+xml,application/json;q=0.9,*/*;q=0.8"
    } else {
        "application/json, text/plain, */*"
    };
    let headers = [
        ("Accept", accept.to_string()),
        ("Cookie", cookie.to_string()),
        ("Referer", format!("{}/", console.origin)),
        ("User-Agent", QWEN_USER_AGENT.to_string()),
    ];
    let body = http_get_text(console.session_url, &headers).map_err(|err| match err {
        // A bounced login is a redirect to the sign-in page.
        HttpError::Status(300..=399) => HttpError::Status(401),
        other => other,
    })?;
    parse_qwen_sec_token(&body, console.china).ok_or(HttpError::Status(401))
}

pub fn parse_qwen_sec_token(body: &str, china: bool) -> Option<String> {
    if china {
        let pattern = regex::Regex::new(r#"\bSEC_TOKEN\s*:\s*"([^"]+)""#).ok()?;
        return pattern
            .captures(body)?
            .get(1)
            .map(|token| token.as_str().to_string());
    }
    let value: Value = serde_json::from_str(body).ok()?;
    value
        .get("data")?
        .get("secToken")?
        .as_str()
        .filter(|token| !token.is_empty())
        .map(str::to_string)
}

/// The Token Plan usage windows, from the console data gateway the usage
/// page itself calls: a session `secToken` first, then a form POST whose
/// `params` JSON names the usage API.
fn fetch_qwen_usage(credential: &QwenCredential) -> Result<Vec<LimitWindow>, HttpError> {
    let console = qwen_console(credential.china);
    let sec_token = fetch_qwen_sec_token(&console, &credential.cookie)?;
    let params = json!({
        "Api": QWEN_USAGE_API,
        "Data": { "cornerstoneParam": console.cornerstone },
        "V": "1.0",
    });
    let form = [
        ("product", "sfm_bailian".to_string()),
        ("action", console.gateway_action.to_string()),
        ("region", console.region.to_string()),
        ("sec_token", sec_token),
        ("params", params.to_string()),
    ]
    .iter()
    .map(|(name, value)| format!("{name}={}", form_encode(value)))
    .collect::<Vec<_>>()
    .join("&");
    let mut headers = vec![
        ("Accept", "application/json, text/plain, */*".to_string()),
        (
            "Content-Type",
            "application/x-www-form-urlencoded".to_string(),
        ),
        ("Cookie", credential.cookie.clone()),
        ("Origin", console.origin.to_string()),
        ("Referer", console.dashboard_url.to_string()),
        ("User-Agent", QWEN_USER_AGENT.to_string()),
        ("X-Requested-With", "XMLHttpRequest".to_string()),
    ];
    if let Some(csrf) = qwen_csrf_token(&credential.cookie) {
        headers.push(("x-xsrf-token", csrf.clone()));
        headers.push(("x-csrf-token", csrf));
    }
    let payload = http_request_json(&console.usage_url(), &headers, Some(&form))?;
    if payload.get("successResponse") == Some(&Value::Bool(false)) {
        return Err(HttpError::Transport(
            "gateway rejected the usage call".to_string(),
        ));
    }
    let Some(data) = payload.get("data") else {
        return Err(HttpError::Transport("no data in usage reply".to_string()));
    };
    let windows = parse_qwen_usage(&unwrap_qwen_gateway_data(data));
    if windows.is_empty() {
        return Err(HttpError::Transport("no usage windows".to_string()));
    }
    Ok(windows)
}

/// The gateway wraps the real payload: a stringified JSON `Data`, a
/// `DataV2.data`, or a plain `data` object.
fn unwrap_qwen_gateway_data(value: &Value) -> Value {
    let mut current = value.clone();
    if let Some(text) = current.get("Data").and_then(Value::as_str)
        && let Ok(parsed) = serde_json::from_str::<Value>(text)
    {
        current = parsed;
    }
    if let Some(inner) = current.get("DataV2").and_then(|outer| outer.get("data")) {
        current = inner.clone();
    }
    if let Some(inner) = current.get("data") {
        current = inner.clone();
    }
    current
}

/// The gateway's `per5Hour*` / `per1Week*` / `per1Month*` fields: the
/// percentage as a 0-1 fraction (a value above 1 is already a percent), the
/// reset time in Unix milliseconds. A plan reports only the windows it has
/// (a monthly-credit plan omits the burst fields).
pub fn parse_qwen_usage(value: &Value) -> Vec<LimitWindow> {
    fn number(value: Option<&Value>) -> Option<f64> {
        let value = value?;
        value
            .as_f64()
            .or_else(|| value.as_str()?.trim().parse().ok())
    }
    [("5h", "per5Hour"), ("7d", "per1Week"), ("mon", "per1Month")]
        .into_iter()
        .filter_map(|(label, prefix)| {
            let fraction = number(value.get(format!("{prefix}Percentage")))?;
            if fraction < 0.0 {
                return None;
            }
            let fraction = if fraction > 1.0 {
                fraction / 100.0
            } else {
                fraction
            };
            let resets_at = number(value.get(format!("{prefix}ResetTime")))
                .filter(|millis| *millis > 0.0)
                .map(|millis| millis as i64 / 1000);
            Some(LimitWindow::new(
                label,
                (fraction * 100.0).min(100.0),
                resets_at,
            ))
        })
        .collect()
}

fn fetch_qwen() -> ProviderLimits {
    let Some(db) = omp_agent_db().filter(|path| path.exists()) else {
        return ProviderLimits::new("qwen", ProviderState::NotConfigured);
    };
    let Some(rows) = sqlite_json_rows(
        &db,
        "SELECT data FROM auth_credentials WHERE provider = 'alibaba-token-plan' \
         AND credential_type = 'api_key' AND disabled_cause IS NULL \
         ORDER BY updated_at DESC LIMIT 1",
    ) else {
        return ProviderLimits::new("qwen", ProviderState::NotConfigured);
    };
    let data = rows
        .first()
        .and_then(|row| row.get("data"))
        .and_then(Value::as_str)
        .and_then(|text| serde_json::from_str::<Value>(text).ok());
    let Some(data) = data else {
        return ProviderLimits::new(
            "qwen",
            ProviderState::Unavailable("unreadable omp credential".to_string()),
        );
    };
    let Some(credential) = parse_qwen_credential(&data) else {
        // A bare token authenticates API calls but cannot read usage; the
        // console cookie from the usage page has to be pasted into omp.
        return ProviderLimits::new(
            "qwen",
            ProviderState::Unavailable("no console cookie in omp credential".to_string()),
        );
    };
    match fetch_qwen_usage(&credential) {
        Ok(windows) => ProviderLimits {
            windows,
            observed_at: Some(now_secs()),
            ..ProviderLimits::new("qwen", ProviderState::Ready)
        },
        Err(err) => ProviderLimits::new("qwen", err.into_state()),
    }
}

// ---------------------------------------------------------------------------
// yolo — the Yolo-Auto flat-rate plan, configured as a pi custom provider.
// ---------------------------------------------------------------------------

/// Answers every completion with the `x-yolo-pressure-*` quota headers.
/// `GET /v1/usage` only counts requests and tokens, so it cannot say how
/// much of the plan is left.
const YOLO_CHAT_URL: &str = "https://yolo-auto.com/v1/chat/completions";

/// The cheapest model on every paid plan; the probe asks it for one token.
const YOLO_PROBE_MODEL: &str = "qwen3.8-flash";

/// The pi `models.json` provider entry that holds the key.
const YOLO_PI_PROVIDER: &str = "yolo-auto";

/// Minimum spacing of background probes. Each one is a real (if one-token)
/// completion, so the board reads the quota at most this often; a window that
/// has rolled over is re-read sooner (see [`yolo_probe_due`]), and a click or
/// `kanban limits --refresh` probes at once.
pub const YOLO_PROBE_MIN_INTERVAL_SECS: i64 = 900;

/// Even a rolled-over window waits this long between probes, so a server that
/// answers a zero reset cannot turn the board into a request loop.
const YOLO_PROBE_FLOOR_SECS: i64 = 60;

static YOLO_PROBED_AT: AtomicI64 = AtomicI64::new(0);

fn yolo_probe_path() -> Option<PathBuf> {
    store_root().ok().map(|root| root.join("yolo-usage-poll"))
}

fn yolo_probed_at() -> i64 {
    let cached = YOLO_PROBED_AT.load(Ordering::SeqCst);
    if cached > 0 {
        return cached;
    }
    let stored = yolo_probe_path()
        .and_then(|path| fs::read_to_string(path).ok())
        .and_then(|text| text.trim().parse::<i64>().ok())
        .unwrap_or(0);
    YOLO_PROBED_AT.store(stored, Ordering::SeqCst);
    stored
}

fn record_yolo_probe(now: i64) {
    YOLO_PROBED_AT.store(now, Ordering::SeqCst);
    if let Some(path) = yolo_probe_path() {
        let _ = fs::create_dir_all(path.parent().unwrap_or(Path::new("/")));
        let _ = atomic_write_text(&path, &now.to_string());
    }
}

/// Whether a background refresh may probe now: the interval has passed, or a
/// cached window has rolled over (its number describes a period that is gone)
/// and the floor has passed.
fn yolo_probe_due(cached: Option<&ProviderLimits>, probed_at: i64, now: i64) -> bool {
    let elapsed = now.saturating_sub(probed_at);
    let rolled_over = cached.is_some_and(|entry| entry.windows.iter().any(|w| w.is_expired(now)));
    elapsed >= YOLO_PROBE_MIN_INTERVAL_SECS || (rolled_over && elapsed >= YOLO_PROBE_FLOOR_SECS)
}

/// Unticking yolo in Global Settings → Limits (`tui.hidden_limits`) also stops
/// the probe: unlike the other providers' reads, it spends a request.
fn yolo_disabled() -> bool {
    store_root()
        .ok()
        .and_then(|root| {
            crate::core::project::ProjectStore::at(root)
                .load_global_config()
                .ok()
        })
        .is_some_and(|config| config.hidden_limits().iter().any(|name| name == "yolo"))
}

/// The key: `$YOLO_AUTO_API_KEY`, else the `yolo-auto` provider of pi's
/// `models.json`. pi reads `apiKey` as an environment variable name when one
/// is set under it, and as the literal key otherwise; a `!command` key is not
/// run here.
fn yolo_api_key() -> Option<String> {
    if let Some(key) = std::env::var_os("YOLO_AUTO_API_KEY").filter(|key| !key.is_empty()) {
        return Some(key.to_string_lossy().to_string());
    }
    let text = fs::read_to_string(crate::agent::pi_agent_dir().join("models.json")).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    yolo_key_from_pi_models(&value, |name| std::env::var(name).ok())
}

pub fn yolo_key_from_pi_models(
    value: &Value,
    env: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    let raw = value
        .get("providers")?
        .get(YOLO_PI_PROVIDER)?
        .get("apiKey")?
        .as_str()?
        .trim();
    if raw.is_empty() || raw.starts_with('!') {
        return None;
    }
    env(raw)
        .filter(|key| !key.is_empty())
        .or_else(|| Some(raw.to_string()))
}

/// Yolo's windows, probing only when due (see [`YOLO_PROBE_MIN_INTERVAL_SECS`]);
/// between probes the cached entry stands. `force` is a click or
/// `kanban limits --refresh`.
fn resolve_yolo(previous: Option<&LimitsSnapshot>, force: bool) -> ProviderLimits {
    if yolo_disabled() {
        return ProviderLimits::new("yolo", ProviderState::NotConfigured);
    }
    let Some(key) = yolo_api_key() else {
        return ProviderLimits::new("yolo", ProviderState::NotConfigured);
    };
    let now = now_secs();
    let cached = previous
        .and_then(|snapshot| snapshot.get("yolo"))
        .filter(|entry| entry.state != ProviderState::NotConfigured);
    if !force
        && let Some(cached) = cached
        && !yolo_probe_due(Some(cached), yolo_probed_at(), now)
    {
        return cached.clone();
    }
    record_yolo_probe(now);
    fetch_yolo(&key, now)
}

fn fetch_yolo(key: &str, now: i64) -> ProviderLimits {
    let headers = [
        ("Authorization", format!("Bearer {key}")),
        ("Content-Type", "application/json".to_string()),
    ];
    let body = json!({
        "model": YOLO_PROBE_MODEL,
        "messages": [{"role": "user", "content": "hi"}],
        "max_tokens": 1,
    })
    .to_string();
    match http_request_headers(YOLO_CHAT_URL, &headers, Some(&body)) {
        Ok(response) => {
            let windows = parse_yolo_pressure(&response, now);
            if windows.is_empty() {
                ProviderLimits::new("yolo", ProviderState::Unavailable("no quota".to_string()))
            } else {
                ProviderLimits {
                    windows,
                    ..ProviderLimits::new("yolo", ProviderState::Ready)
                }
            }
        }
        Err(err) => ProviderLimits::new("yolo", err.into_state()),
    }
}

/// The `x-yolo-pressure-used-pct-{1h,24h}` headers (integer percent used) and
/// their `x-yolo-pressure-reset-*` partners (seconds until the window resets).
pub fn parse_yolo_pressure(headers: &[(String, String)], now: i64) -> Vec<LimitWindow> {
    let header = |name: String| {
        headers
            .iter()
            .find(|(key, _)| *key == name)
            .and_then(|(_, value)| value.trim().parse::<f64>().ok())
    };
    ["1h", "24h"]
        .into_iter()
        .filter_map(|label| {
            let used = header(format!("x-yolo-pressure-used-pct-{label}"))?;
            let resets_at = header(format!("x-yolo-pressure-reset-{label}"))
                .filter(|seconds| *seconds >= 0.0)
                .map(|seconds| now + seconds as i64);
            Some(LimitWindow::new(label, used, resets_at))
        })
        .collect()
}

/// `application/x-www-form-urlencoded` for one value.
fn form_encode(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (byte as char).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

// ---------------------------------------------------------------------------
// CLI-driven refresh (TUI limits-row click)
// ---------------------------------------------------------------------------

const CODEX_RPC_TIMEOUT: Duration = Duration::from_secs(15);
const GROK_CLI_TIMEOUT: Duration = Duration::from_secs(30);

/// Scratch cwd for the provider CLIs, which otherwise treat the current
/// directory as a project; machine-wide, next to the cache file.
fn cli_scratch_dir() -> Option<PathBuf> {
    let dir = store_root().ok()?.join("limits-refresh-cwd");
    fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

/// Wait for a child, killing it past the deadline. Returns `None` on timeout.
fn wait_with_timeout(
    child: &mut Child,
    timeout: Duration,
) -> std::io::Result<Option<std::process::ExitStatus>> {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait()? {
            Some(status) => return Ok(Some(status)),
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Ok(None);
            }
            None => thread::sleep(Duration::from_millis(50)),
        }
    }
}

/// Ask codex itself for fresh rate limits over the app-server JSON-RPC the
/// Codex IDE extension speaks (`account/rateLimits/read` after `initialize`).
/// The exchange costs no usage and answers inside a second; the caller falls
/// back to the rollout files when codex is missing or never replies.
fn fetch_codex_rpc() -> std::result::Result<ProviderLimits, String> {
    let cwd = cli_scratch_dir().ok_or_else(|| "no scratch directory".to_string())?;
    let mut child = Command::new("codex")
        .args(["-s", "read-only", "-a", "never", "app-server"])
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| format!("codex unavailable: {err}"))?;
    let result = codex_rpc_exchange(&mut child);
    let _ = child.kill();
    let _ = child.wait();
    result
}

fn codex_rpc_exchange(child: &mut Child) -> std::result::Result<ProviderLimits, String> {
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "codex without stdout".to_string())?;
    let lines = spawn_line_reader(stdout);
    write_rpc(
        child,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": {"clientInfo": {"name": "kanban4ai",
                                          "version": env!("CARGO_PKG_VERSION")}}}),
    )?;
    let deadline = Instant::now() + CODEX_RPC_TIMEOUT;
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(|| "codex RPC timeout".to_string())?;
        let line = lines
            .recv_timeout(remaining)
            .map_err(|_| "codex RPC timeout".to_string())?;
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        // Notifications (no id) interleave freely with responses.
        let Some(id) = message.get("id").and_then(Value::as_u64) else {
            continue;
        };
        if id == 1 {
            write_rpc(
                child,
                &json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}),
            )?;
            write_rpc(
                child,
                &json!({"jsonrpc": "2.0", "id": 2, "method": "account/rateLimits/read"}),
            )?;
            continue;
        }
        if id == 2 {
            if let Some(error) = message.get("error") {
                if codex_rpc_auth_failed(error) {
                    return Ok(ProviderLimits::new("codex", ProviderState::SignedOut));
                }
                return Err(format!("rateLimits: {error}"));
            }
            let windows = message
                .get("result")
                .map(parse_codex_rpc_rate_limits)
                .unwrap_or_default();
            if windows.is_empty() {
                return Err("no rate limits in reply".to_string());
            }
            return Ok(ProviderLimits {
                windows,
                observed_at: Some(now_secs()),
                ..ProviderLimits::new("codex", ProviderState::Ready)
            });
        }
    }
}

/// The app-server reports a rejected ChatGPT login only inside the error
/// text (`... wham/usage failed: 401 Unauthorized ... token_revoked`), with the
/// generic internal-error code, so the status is read from the message.
fn codex_rpc_auth_failed(error: &Value) -> bool {
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default();
    [
        "401 Unauthorized",
        "403 Forbidden",
        "token_revoked",
        "token_invalidated",
    ]
    .iter()
    .any(|marker| message.contains(marker))
}

fn spawn_line_reader(stdout: std::process::ChildStdout) -> Receiver<String> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stdout)
            .lines()
            .map_while(std::result::Result::ok)
        {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    rx
}

fn write_rpc(child: &mut Child, message: &Value) -> std::result::Result<(), String> {
    let stdin = child
        .stdin
        .as_mut()
        .ok_or_else(|| "codex without stdin".to_string())?;
    let mut text = serde_json::to_string(message).map_err(|err| err.to_string())?;
    text.push('\n');
    stdin
        .write_all(text.as_bytes())
        .and_then(|()| stdin.flush())
        .map_err(|err| err.to_string())
}

/// Map the app-server `account/rateLimits/read` result onto windows. Field
/// names are camelCase here, unlike the rollout payload.
pub fn parse_codex_rpc_rate_limits(result: &Value) -> Vec<LimitWindow> {
    let Some(limits) = result.get("rateLimits") else {
        return Vec::new();
    };
    ["primary", "secondary"]
        .into_iter()
        .filter_map(|key| {
            let window = limits.get(key)?;
            let used = window.get("usedPercent")?.as_f64()?;
            let minutes = window
                .get("windowDurationMins")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let resets_at = window.get("resetsAt").and_then(Value::as_i64);
            Some(LimitWindow::new(window_label(minutes), used, resets_at))
        })
        .collect()
}

/// Running the grok CLI renews the short-lived OIDC token in
/// `~/.grok/auth.json` when it is near expiry; `models` is its cheapest
/// non-interactive command. The exit status does not matter — the billing
/// fetch afterwards reports whatever state the token is in.
fn refresh_grok_cli() -> std::result::Result<(), String> {
    let cwd = cli_scratch_dir().ok_or_else(|| "no scratch directory".to_string())?;
    let mut child = Command::new("grok")
        .arg("models")
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| format!("grok unavailable: {err}"))?;
    wait_with_timeout(&mut child, GROK_CLI_TIMEOUT).map_err(|err| err.to_string())?;
    Ok(())
}

/// Fetch one provider now, through its CLI where that improves freshness, and
/// merge the result into the cached snapshot (the other providers keep their
/// numbers). Runs on the calling thread; the TUI uses
/// [`refresh_provider_async`].
pub fn refresh_provider_now(provider: &str) {
    let fresh = match provider {
        // A tap skips the app-server poll interval: the user is asking for
        // the numbers now.
        "codex" => {
            record_codex_rpc_poll(now_secs());
            fetch_codex_rpc().unwrap_or_else(|_| fetch_codex())
        }
        "grok" => {
            let _ = refresh_grok_cli();
            fetch_grok()
        }
        "claude" => resolve_claude(cached().as_deref(), true),
        "zai" => fetch_zai(),
        "synthetic" => fetch_synthetic(),
        "kimi" => fetch_kimi(),
        "qwen" => fetch_qwen(),
        "yolo" => resolve_yolo(cached().as_deref(), true),
        _ => return,
    };
    store_provider(provider, |_| fresh);
}

static CLI_REFRESHING: AtomicBool = AtomicBool::new(false);

/// Kick the CLI-driven refresh for one provider off the calling thread.
/// Returns false when one is already running, so the caller can say so.
pub fn refresh_provider_async(provider: &'static str) -> bool {
    // Unit tests must never spawn the provider CLIs: a click under cargo test
    // would otherwise launch codex/grok on the developer's machine.
    if cfg!(test) {
        return true;
    }
    if CLI_REFRESHING.swap(true, Ordering::SeqCst) {
        return false;
    }
    thread::spawn(move || {
        refresh_provider_now(provider);
        CLI_REFRESHING.store(false, Ordering::SeqCst);
    });
    true
}

/// Whether a click-driven provider refresh is still running.
pub fn provider_refresh_in_flight() -> bool {
    CLI_REFRESHING.load(Ordering::SeqCst)
}

#[cfg(test)]
pub fn force_provider_refresh_in_flight(in_flight: bool) {
    CLI_REFRESHING.store(in_flight, Ordering::SeqCst);
}

// ---------------------------------------------------------------------------
// fetch + cache
// ---------------------------------------------------------------------------
/// Poll every provider. Blocking: callers on a UI path use [`refresh_if_stale`].
/// `force` marks a refresh the user asked for, which skips the claude usage
/// endpoint's poll interval.
pub fn fetch_all(force: bool) -> LimitsSnapshot {
    let previous = cached();
    let now = now_secs();
    LimitsSnapshot {
        fetched_at: now,
        providers: retain_fresher_providers(
            previous.as_deref(),
            vec![
                resolve_claude(previous.as_deref(), force),
                resolve_codex(previous.as_deref(), force),
                fetch_grok(),
                fetch_zai(),
                fetch_synthetic(),
                fetch_kimi(),
                fetch_qwen(),
                resolve_yolo(previous.as_deref(), force),
            ],
            now,
        ),
    }
}

/// Keep a newer claude/codex observation when a later fetch only has the older
/// file source, and keep any ready cache when the fresh fetch went Unavailable
/// (a network blip or a transient HTTP failure): the row must not flip to n/a
/// over numbers it already holds. A real state change — signed out, or
/// credentials removed — always replaces the cache.
fn retain_fresher_providers(
    previous: Option<&LimitsSnapshot>,
    providers: Vec<ProviderLimits>,
    now: i64,
) -> Vec<ProviderLimits> {
    providers
        .into_iter()
        .map(|incoming| {
            let previous = previous.and_then(|snapshot| snapshot.get(&incoming.provider));
            match incoming.provider.as_str() {
                "claude" => merge_claude_sources(previous.cloned(), incoming, now),
                "codex" => prefer_newer_observation(previous, incoming),
                _ => match (previous, &incoming.state) {
                    (Some(ready), ProviderState::Unavailable(_)) if ready.is_ready() => {
                        ready.clone()
                    }
                    _ => incoming,
                },
            }
        })
        .collect()
}

fn observation_time(entry: &ProviderLimits) -> i64 {
    entry.observed_at.unwrap_or(0)
}

/// Ready numbers with a later `observed_at` win; a failed fetch never displaces
/// a ready cache, but a sign-out does — the cached numbers will never refresh
/// again. Equal timestamps take the incoming row (the source just read).
fn prefer_newer_observation(
    previous: Option<&ProviderLimits>,
    incoming: ProviderLimits,
) -> ProviderLimits {
    match previous {
        Some(previous)
            if previous.is_ready()
                && !incoming.is_ready()
                && incoming.state != ProviderState::SignedOut =>
        {
            previous.clone()
        }
        Some(previous)
            if previous.is_ready()
                && incoming.is_ready()
                && observation_time(previous) > observation_time(&incoming) =>
        {
            previous.clone()
        }
        _ => incoming,
    }
}

static CACHE: OnceLock<Mutex<Option<Arc<LimitsSnapshot>>>> = OnceLock::new();
/// mtime of `limits.json` at the last disk load; a newer file (another
/// process refreshed) invalidates the in-memory snapshot. Outer `None` =
/// first load not done yet, inner `None` = checked and absent.
static DISK_STAMP: LazyLock<Mutex<Option<Option<SystemTime>>>> = LazyLock::new(|| Mutex::new(None));
/// Guards a disk reload so concurrent callers do not all re-read the file.
static DISK_LOADING: AtomicBool = AtomicBool::new(false);
static REFRESHING: AtomicBool = AtomicBool::new(false);

fn cache() -> &'static Mutex<Option<Arc<LimitsSnapshot>>> {
    CACHE.get_or_init(|| Mutex::new(None))
}

fn cache_file() -> Option<PathBuf> {
    store_root().ok().map(|root| root.join("limits.json"))
}

/// The most recent snapshot: the in-memory one, or the one persisted by an
/// earlier run so the board has numbers to draw before the first fetch returns.
/// Current Unix time in seconds, exported for the integration tests that
/// build their own [`LimitsSnapshot`] fixtures.
#[doc(hidden)]
pub fn now_secs_for_tests() -> i64 {
    now_secs()
}

#[cfg(debug_assertions)]
thread_local! {
    static TEST_SNAPSHOT: std::cell::RefCell<Option<Arc<LimitsSnapshot>>> = const { std::cell::RefCell::new(None) };
}

/// Override the snapshot for the current test thread, independent of disk
/// refreshes and fixtures installed by parallel tests.
///
/// `#[doc(hidden)]`, debug builds only: this exists so tests can drive the
/// executor-pool gate deterministically instead of reading the developer
/// machine's real `limits.json`. A merge (rather than a replace) would let a
/// concurrent test process — or a stale file — overwrite the fixtures
/// through `retain_fresher_providers`, and persisting would write fake quota
/// numbers into the real store.
#[doc(hidden)]
#[cfg(debug_assertions)]
pub fn set_cached_snapshot_for_tests(snapshot: LimitsSnapshot) {
    TEST_SNAPSHOT.set(Some(Arc::new(snapshot)));
}

fn file_stamp() -> Option<SystemTime> {
    cache_file()
        .and_then(|path| fs::metadata(path).ok())
        .and_then(|metadata| metadata.modified().ok())
}

/// The freshest snapshot: in-memory, or re-read from `limits.json` whenever
/// the file is newer than the last load — so a refresh another process
/// landed shows up here without each process fetching providers itself.
pub fn cached() -> Option<Arc<LimitsSnapshot>> {
    #[cfg(debug_assertions)]
    if let Some(snapshot) = TEST_SNAPSHOT.with_borrow(Clone::clone) {
        return Some(snapshot);
    }
    let stamp = file_stamp();
    let seen = DISK_STAMP.lock().ok().and_then(|seen| *seen);
    let in_memory = cache().lock().ok().and_then(|value| value.clone());
    if seen.is_none() && in_memory.is_none() {
        // First call. Load the file once (absent file -> None) and remember it.
        let snapshot = read_cache_file().map(Arc::new);
        if let Some(snapshot) = snapshot.as_ref() {
            store(Arc::clone(snapshot), false);
        }
        if let Ok(mut seen) = DISK_STAMP.lock() {
            *seen = Some(stamp);
        }
        return snapshot;
    }
    if seen == Some(stamp) {
        // Disk state unchanged since the last load.
        return in_memory;
    }
    // A later snapshot landed on disk (another process refreshed). Skip the
    // reload while one is already in flight; the next call picks it up.
    if DISK_LOADING.swap(true, Ordering::SeqCst) {
        return in_memory;
    }
    let snapshot = read_cache_file().map(Arc::new);
    if let Some(snapshot) = snapshot.as_ref() {
        store(Arc::clone(snapshot), false);
    }
    if let Ok(mut seen) = DISK_STAMP.lock() {
        *seen = Some(stamp);
    }
    DISK_LOADING.store(false, Ordering::SeqCst);
    snapshot
}

fn read_cache_file() -> Option<LimitsSnapshot> {
    let text = fs::read_to_string(cache_file()?).ok()?;
    let mut snapshot: LimitsSnapshot = serde_json::from_str(&text).ok()?;
    snapshot
        .providers
        .retain(|entry| PROVIDERS.contains(&entry.provider.as_str()));
    Some(snapshot)
}

fn store(snapshot: Arc<LimitsSnapshot>, persist: bool) -> Arc<LimitsSnapshot> {
    let now = now_secs();
    let merged = if let Ok(mut value) = cache().lock() {
        let merged = match value.as_ref() {
            Some(existing) => Arc::new(LimitsSnapshot {
                fetched_at: snapshot.fetched_at.max(existing.fetched_at),
                providers: retain_fresher_providers(
                    Some(existing.as_ref()),
                    snapshot.providers.clone(),
                    now,
                ),
            }),
            None => snapshot,
        };
        *value = Some(Arc::clone(&merged));
        merged
    } else {
        snapshot
    };
    if persist {
        for provider in merged.providers.iter().filter(|entry| entry.is_ready()) {
            limit_share::record_readings(
                &provider.provider,
                &provider.windows,
                provider.observed_at.unwrap_or(now),
            );
        }
    }
    if persist
        && let Some(path) = cache_file()
        && let Ok(text) = serde_json::to_string(merged.as_ref())
    {
        let _ = atomic_write_text(&path, &text);
    }
    merged
}

/// Fetch now, updating both caches. Used by the CLI, where blocking is fine.
/// `force` is `kanban limits --refresh`, as opposed to a snapshot that merely
/// aged out.
pub fn refresh_blocking(force: bool) -> Arc<LimitsSnapshot> {
    store(Arc::new(fetch_all(force)), true)
}

/// Start a background refresh when the cached snapshot is older than `ttl`
/// seconds. At most one fetch is in flight; the caller never blocks and keeps
/// drawing the previous snapshot until the new one lands.
pub fn refresh_if_stale(ttl: i64) {
    let ttl = ttl.max(1);
    if cached().is_some_and(|snapshot| !snapshot.is_stale(now_secs(), ttl)) {
        return;
    }
    if REFRESHING.swap(true, Ordering::SeqCst) {
        return;
    }
    thread::spawn(|| {
        let snapshot = Arc::new(fetch_all(false));
        store(snapshot, true);
        REFRESHING.store(false, Ordering::SeqCst);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::config::PoolThresholds;

    #[test]
    fn claude_usage_maps_utilization_to_remaining_percent() {
        let value: Value = serde_json::from_str(
            r#"{"five_hour":{"utilization":34.0,"resets_at":"2026-08-14T11:49:59.994269+00:00"},
                "seven_day":{"utilization":3.0,"resets_at":"2026-08-20T19:59:59.994300+00:00"}}"#,
        )
        .unwrap();

        let windows = parse_claude_usage(&value);

        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].label, "5h");
        assert_eq!(windows[0].remaining_percent, 66.0);
        assert_eq!(windows[0].resets_at, Some(1786708199));
        assert_eq!(windows[1].label, "7d");
        assert_eq!(windows[1].remaining_percent, 97.0);
    }

    #[test]
    fn claude_usage_without_windows_is_empty() {
        let value: Value = serde_json::from_str(r#"{"five_hour":null}"#).unwrap();

        assert!(parse_claude_usage(&value).is_empty());
    }

    #[test]
    fn codex_rate_limits_read_both_windows_from_a_nested_event() {
        let line = r#"{"timestamp":"2026-08-06T13:48:20","type":"event_msg","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":25.0,"window_minutes":43200,"resets_at":1788287121},"secondary":{"used_percent":10.0,"window_minutes":300,"resets_at":1788280000},"plan_type":"free"}}}"#;

        let windows = parse_codex_rate_limits(line);

        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].label, "mon");
        assert_eq!(windows[0].remaining_percent, 75.0);
        assert_eq!(windows[0].resets_at, Some(1788287121));
        assert_eq!(windows[1].label, "5h");
        assert_eq!(windows[1].remaining_percent, 90.0);
    }

    #[test]
    fn codex_rate_limits_skip_null_and_unparseable_payloads() {
        let line = r#"{"payload":{"rate_limits":{"primary":{"used_percent":7.5,"window_minutes":10080,"resets_at":null},"secondary":null}}}"#;

        let windows = parse_codex_rate_limits(line);

        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].label, "7d");
        assert_eq!(windows[0].remaining_percent, 92.5);
        assert_eq!(windows[0].resets_at, None);
        assert!(parse_codex_rate_limits("not json").is_empty());
    }

    /// The headers OpenAI attaches to an opencode `openai/*` run — the only
    /// live source of these numbers on a machine that never runs the codex
    /// CLI. String values, both windows, absolute reset times.
    #[test]
    fn codex_usage_headers_read_both_windows() {
        let headers: Value = serde_json::from_str(
            r#"{"x-codex-plan-type":"plus","x-codex-primary-used-percent":"100",
                "x-codex-primary-window-minutes":"300","x-codex-primary-reset-at":"1788294397",
                "x-codex-secondary-used-percent":"16","x-codex-secondary-window-minutes":"10080",
                "x-codex-secondary-reset-at":"1788881197"}"#,
        )
        .unwrap();

        let windows = parse_codex_usage_headers(&headers);

        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].label, "5h");
        assert_eq!(windows[0].remaining_percent, 0.0);
        assert_eq!(windows[0].resets_at, Some(1788294397));
        assert_eq!(windows[1].label, "7d");
        assert_eq!(windows[1].remaining_percent, 84.0);
        assert_eq!(windows[1].resets_at, Some(1788881197));
    }

    /// Only a relative reset (and only one window): the absolute time is
    /// derived, and a header set with no usage at all yields nothing.
    #[test]
    fn codex_usage_headers_derive_a_relative_reset() {
        let headers: Value = serde_json::from_str(
            r#"{"x-codex-primary-used-percent":"42","x-codex-primary-window-minutes":"300",
                "x-codex-primary-reset-after-seconds":"7336"}"#,
        )
        .unwrap();

        let windows = parse_codex_usage_headers(&headers);

        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].remaining_percent, 58.0);
        let expected = now_secs() + 7336;
        let resets_at = windows[0].resets_at.expect("derived reset");
        assert!((resets_at - expected).abs() <= 2, "{resets_at}");

        let unrelated: Value =
            serde_json::from_str(r#"{"content-type":"application/json"}"#).unwrap();
        assert!(parse_codex_usage_headers(&unrelated).is_empty());
    }

    #[test]
    fn codex_rpc_rate_limits_read_camel_case_windows() {
        let result: Value = serde_json::from_str(
            r#"{"rateLimits":{"limitId":"codex","primary":{"usedPercent":39,"windowDurationMins":43200,"resetsAt":1789045089},"secondary":{"usedPercent":3.0,"windowDurationMins":300,"resetsAt":1786698694},"planType":"free"},"rateLimitsByLimitId":{},"rateLimitResetCredits":{"availableCount":0}}"#,
        )
        .unwrap();

        let windows = parse_codex_rpc_rate_limits(&result);

        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].label, "mon");
        assert_eq!(windows[0].remaining_percent, 61.0);
        assert_eq!(windows[0].resets_at, Some(1789045089));
        assert_eq!(windows[1].label, "5h");
        assert_eq!(windows[1].remaining_percent, 97.0);

        let without_limits: Value = serde_json::from_str(r#"{"other":true}"#).unwrap();
        assert!(parse_codex_rpc_rate_limits(&without_limits).is_empty());
        let null_window: Value =
            serde_json::from_str(r#"{"rateLimits":{"primary":null,"secondary":null}}"#).unwrap();
        assert!(parse_codex_rpc_rate_limits(&null_window).is_empty());
    }

    #[test]
    fn grok_billing_uses_the_current_period() {
        let value: Value = serde_json::from_str(
            r#"{"config":{"currentPeriod":{"type":"USAGE_PERIOD_TYPE_WEEKLY","start":"2026-08-12T07:11:32.007632+00:00","end":"2026-08-19T07:11:32.007632+00:00"},"creditUsagePercent":7.0}}"#,
        )
        .unwrap();

        let window = parse_grok_billing(&value).expect("window");

        assert_eq!(window.label, "7d");
        assert_eq!(window.remaining_percent, 93.0);
        assert_eq!(window.resets_at, Some(1787123492));
    }

    #[test]
    fn grok_billing_without_usage_is_none() {
        let value: Value = serde_json::from_str(r#"{"config":{}}"#).unwrap();

        assert!(parse_grok_billing(&value).is_none());
    }

    #[test]
    fn grok_billing_without_percent_uses_the_live_period() {
        let value: Value = serde_json::from_str(
            r#"{"config":{"currentPeriod":{"type":"USAGE_PERIOD_TYPE_WEEKLY","start":"2026-09-16T07:11:32.007632+00:00","end":"2026-09-23T07:11:32.007632+00:00"},"onDemandCap":{"val":0}}}"#,
        )
        .unwrap();

        let window = parse_grok_billing(&value).expect("window");

        assert_eq!(window.label, "7d");
        assert_eq!(window.remaining_percent, 100.0);
        assert_eq!(window.resets_at, Some(1790147492));
    }

    #[test]
    fn grok_billing_falls_back_to_grok_build_product_usage() {
        let value: Value = serde_json::from_str(
            r#"{"config":{"currentPeriod":{"type":"USAGE_PERIOD_TYPE_WEEKLY","end":"2026-09-23T07:11:32.007632+00:00"},"productUsage":[{"product":"GrokChat"},{"product":"GrokBuild","usagePercent":12.5}]}}"#,
        )
        .unwrap();

        let window = parse_grok_billing(&value).expect("window");

        assert_eq!(window.remaining_percent, 87.5);
        assert_eq!(window.label, "7d");
    }

    #[test]
    fn grok_billing_reads_wrapped_and_string_percents() {
        let wrapped: Value = serde_json::from_str(
            r#"{"config":{"currentPeriod":{"type":"USAGE_PERIOD_TYPE_DAILY","end":"2026-09-21T00:00:00Z"},"creditUsagePercent":{"val":25}}}"#,
        )
        .unwrap();
        let as_string: Value = serde_json::from_str(
            r#"{"config":{"currentPeriod":{"type":"USAGE_PERIOD_TYPE_MONTHLY","end":"2026-10-01T00:00:00Z"},"creditUsagePercent":"8"}}"#,
        )
        .unwrap();

        assert_eq!(
            parse_grok_billing(&wrapped)
                .expect("wrapped")
                .remaining_percent,
            75.0
        );
        assert_eq!(
            parse_grok_billing(&as_string)
                .expect("string")
                .remaining_percent,
            92.0
        );
    }

    #[test]
    fn zai_quota_maps_credit_windows() {
        let value: Value = serde_json::from_str(
            r#"{"code":200,"msg":"Operation successful","data":{"limits":[
                {"type":"CREDIT_LIMIT","unit":3,"number":5,"usage":2000,"currentValue":115,"remaining":1884,"percentage":5,"nextResetTime":1786725207626},
                {"type":"CREDIT_LIMIT","unit":6,"number":1,"usage":10000,"currentValue":115,"remaining":9884,"percentage":1,"nextResetTime":1787311039997}],"level":"lite"},"success":true}"#,
        )
        .unwrap();

        let windows = parse_zai_quota(&value);

        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].label, "5h");
        assert_eq!(windows[0].remaining_percent, 94.25);
        assert_eq!(windows[0].resets_at, Some(1_786_725_207));
        assert_eq!(windows[1].label, "7d");
        assert_eq!(windows[1].remaining_percent, 98.85);
        assert_eq!(windows[1].resets_at, Some(1_787_311_039));
    }

    #[test]
    fn zai_quota_falls_back_to_percentage_and_remaining() {
        let value: Value = serde_json::from_str(
            r#"{"data":{"limits":[
                {"type":"TOKENS_LIMIT","unit":3,"number":5,"percentage":34,"nextResetTime":0},
                {"type":"CREDIT_LIMIT","unit":6,"number":1,"usage":10000,"remaining":2500}]}}"#,
        )
        .unwrap();

        let windows = parse_zai_quota(&value);

        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].remaining_percent, 66.0);
        assert_eq!(windows[0].resets_at, None);
        assert_eq!(windows[1].remaining_percent, 25.0);
    }

    #[test]
    fn zai_quota_marks_the_monthly_mcp_sentinel_and_skips_empty_entries() {
        let value: Value = serde_json::from_str(
            r#"{"data":{"limits":[
                {"type":"TIME_LIMIT","unit":5,"number":1,"usage":1000,"currentValue":50,"percentage":5},
                {"type":"TIME_LIMIT","unit":2,"number":1,"percentage":10},
                {"type":"CREDIT_LIMIT","unit":3,"number":5}]}}"#,
        )
        .unwrap();

        let windows = parse_zai_quota(&value);

        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].label, "mon");
        assert_eq!(windows[0].remaining_percent, 95.0);
        assert_eq!(windows[1].label, "window");
        assert_eq!(windows[1].remaining_percent, 90.0);
    }

    #[test]
    fn zai_quota_without_limits_is_empty() {
        let value: Value =
            serde_json::from_str(r#"{"code":200,"success":true,"data":{}}"#).unwrap();

        assert!(parse_zai_quota(&value).is_empty());
        let error: Value =
            serde_json::from_str(r#"{"code":1001,"msg":"unauthorized","success":false}"#).unwrap();
        assert!(parse_zai_quota(&error).is_empty());
    }

    #[test]
    fn zai_key_is_read_from_the_opencode_auth_store() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        fs::write(
            &path,
            r#"{"openai":{"type":"oauth"},"zai-coding-plan":{"type":"api","key":"e21665353cfd"}}"#,
        )
        .unwrap();

        assert_eq!(zai_api_key(&path), Some("e21665353cfd".to_string()));

        fs::write(&path, r#"{"openai":{"type":"oauth"}}"#).unwrap();
        assert_eq!(zai_api_key(&path), None);
        assert!(zai_api_key(&dir.path().join("nope.json")).is_none());
    }

    #[test]
    fn synthetic_quota_maps_both_windows() {
        let value: Value = serde_json::from_str(
            r#"{"subscription":{"limit":500,"requests":0,"renewsAt":"2026-08-14T16:51:44.399Z"},
                "search":{"hourly":{"limit":250,"requests":0,"renewsAt":"2026-08-14T12:51:44.400Z"}},
                "freeToolCalls":{"limit":0,"requests":0,"renewsAt":"2026-08-15T11:51:44.402Z"},
                "weeklyTokenLimit":{"nextRegenAt":"2026-08-14T12:10:54.000Z","percentRemaining":0,"maxCredits":"$24.00","remainingCredits":"$0.00","nextRegenCredits":"$0.48"},
                "rollingFiveHourLimit":{"nextTickAt":"2026-08-14T12:06:36.000Z","tickPercent":0.05,"remaining":455,"max":500,"limited":false}}"#,
        )
        .unwrap();

        let windows = parse_synthetic_quotas(&value);

        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].label, "5h");
        assert_eq!(windows[0].remaining_percent, 91.0);
        assert_eq!(windows[0].resets_at, Some(1_786_726_304));
        assert_eq!(windows[1].label, "7d");
        assert_eq!(windows[1].remaining_percent, 0.0);
        assert_eq!(windows[1].resets_at, Some(1_786_709_454));
        // Regenerating quotas survive their regen ticks (see LimitWindow::rolling).
        assert!(windows[0].rolling && windows[1].rolling);
    }

    #[test]
    fn synthetic_quota_falls_back_to_the_subscription_block() {
        let value: Value = serde_json::from_str(
            r#"{"subscription":{"limit":135,"requests":27,"renewsAt":"2025-09-21T14:36:14.288Z"}}"#,
        )
        .unwrap();

        let windows = parse_synthetic_quotas(&value);

        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].label, "5h");
        assert_eq!(windows[0].remaining_percent, 80.0);
        assert_eq!(windows[0].resets_at, Some(1_758_465_374));
    }

    #[test]
    fn synthetic_quota_reports_the_weekly_window_alone() {
        let value: Value = serde_json::from_str(
            r#"{"weeklyTokenLimit":{"percentRemaining":52.5,"nextRegenAt":"2026-08-20T00:00:00Z"},
                "rollingFiveHourLimit":{"remaining":500,"max":0}}"#,
        )
        .unwrap();

        let windows = parse_synthetic_quotas(&value);

        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].label, "7d");
        assert_eq!(windows[0].remaining_percent, 52.5);
        assert_eq!(windows[0].resets_at, Some(1_787_184_000));
    }

    #[test]
    fn synthetic_quota_without_usable_windows_is_empty() {
        let empty: Value = serde_json::from_str(r#"{}"#).unwrap();
        assert!(parse_synthetic_quotas(&empty).is_empty());

        let zero_limits: Value = serde_json::from_str(
            r#"{"subscription":{"limit":0,"requests":0,"renewsAt":"2026-08-14T16:51:44.399Z"},
                "rollingFiveHourLimit":{"remaining":0,"max":0}}"#,
        )
        .unwrap();
        assert!(parse_synthetic_quotas(&zero_limits).is_empty());
    }

    #[test]
    fn synthetic_key_is_read_from_the_opencode_auth_store() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        fs::write(
            &path,
            r#"{"openai":{"type":"oauth"},"synthetic":{"type":"api","key":"sk-syn-9d1"}}"#,
        )
        .unwrap();

        assert_eq!(
            synthetic_key_from_store(&path),
            Some("sk-syn-9d1".to_string())
        );

        fs::write(&path, r#"{"synthetic":{"type":"api","key":""}}"#).unwrap();
        assert_eq!(synthetic_key_from_store(&path), None);
        fs::write(&path, r#"{"openai":{"type":"oauth"}}"#).unwrap();
        assert_eq!(synthetic_key_from_store(&path), None);
        assert!(synthetic_key_from_store(&dir.path().join("nope.json")).is_none());
    }

    #[test]
    fn qwen_credential_reads_omp_key_with_cookie() {
        let data: Value = serde_json::from_str(
            r#"{"key":"{\"token\":\"sk-sp-abc\",\"cookie\":\"tfstk=x; isg=y\"}"}"#,
        )
        .unwrap();

        assert_eq!(
            parse_qwen_credential(&data),
            Some(QwenCredential {
                cookie: "tfstk=x; isg=y".to_string(),
                china: false,
            })
        );
    }

    #[test]
    fn qwen_credential_detects_the_china_region() {
        let data: Value = serde_json::from_str(
            r#"{"key":"{\"token\":\"sk-sp-abc\",\"cookie\":\"c=1\",\"baseUrl\":\"https://token-plan.cn-beijing.maas.aliyuncs.com/compatible-mode/v1\"}"}"#,
        )
        .unwrap();

        assert!(parse_qwen_credential(&data).unwrap().china);
    }

    #[test]
    fn qwen_credential_without_cookie_cannot_read_usage() {
        let bare: Value = serde_json::from_str(r#"{"key":"sk-sp-abc"}"#).unwrap();
        assert_eq!(parse_qwen_credential(&bare), None);
        let no_cookie: Value =
            serde_json::from_str(r#"{"key":"{\"token\":\"sk-sp-abc\"}"}"#).unwrap();
        assert_eq!(parse_qwen_credential(&no_cookie), None);
    }

    #[test]
    fn qwen_sec_token_parses_json_and_console_page() {
        assert_eq!(
            parse_qwen_sec_token(r#"{"data":{"secToken":"abc123"}}"#, false),
            Some("abc123".to_string())
        );
        assert_eq!(parse_qwen_sec_token(r#"{"data":null}"#, false), None);
        assert_eq!(
            parse_qwen_sec_token(r#"var config = { SEC_TOKEN : "tok-42" };"#, true),
            Some("tok-42".to_string())
        );
        assert_eq!(parse_qwen_sec_token("<html>login</html>", true), None);
    }

    #[test]
    fn qwen_csrf_token_is_echoed_from_the_cookie() {
        assert_eq!(
            qwen_csrf_token("a=1; login_aliyunid_csrf=tok; b=2"),
            Some("tok".to_string())
        );
        assert_eq!(qwen_csrf_token("csrf=t2"), Some("t2".to_string()));
        assert_eq!(qwen_csrf_token("a=1"), None);
    }

    #[test]
    fn qwen_usage_reads_all_windows_through_the_gateway_wrapper() {
        let payload: Value = serde_json::from_str(
            r#"{"DataV2":{"ret":["SUCCESS::ok"],"data":{"msg":"Success.","code":"SUCCESS",
                "data":{"per5HourPercentage":0.25,"per5HourResetTime":1799510400000,
                        "per1WeekPercentage":"40","per1WeekResetTime":"1799600400000",
                        "per1MonthPercentage":0.5,"per1MonthResetTime":1799510400000},
                "success":true}},"success":true}"#,
        )
        .unwrap();

        let windows = parse_qwen_usage(&unwrap_qwen_gateway_data(&payload));

        assert_eq!(windows.len(), 3);
        assert_eq!(windows[0].label, "5h");
        assert_eq!(windows[0].remaining_percent, 75.0);
        assert_eq!(windows[0].resets_at, Some(1_799_510_400));
        // A value above 1 is already a percent, not a fraction.
        assert_eq!(windows[1].label, "7d");
        assert_eq!(windows[1].remaining_percent, 60.0);
        assert_eq!(windows[1].resets_at, Some(1_799_600_400));
        assert_eq!(windows[2].label, "mon");
        assert_eq!(windows[2].remaining_percent, 50.0);
    }

    #[test]
    fn qwen_usage_reports_only_the_windows_the_plan_has() {
        // The monthly-credit plan omits the burst fields entirely.
        let payload: Value = serde_json::from_str(
            r#"{"DataV2":{"data":{"data":{"per1MonthPercentage":0.0015246262728888888,
                "per1MonthResetTime":1799510400000}}}}"#,
        )
        .unwrap();

        let windows = parse_qwen_usage(&unwrap_qwen_gateway_data(&payload));

        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].label, "mon");
        assert!((windows[0].remaining_percent - 99.847_537_372_711_12).abs() < 1e-9);
        assert_eq!(windows[0].resets_at, Some(1_799_510_400));
    }

    #[test]
    fn qwen_usage_unwraps_a_stringified_data_payload() {
        let payload: Value =
            serde_json::from_str(r#"{"Data":"{\"per1MonthPercentage\":0.5}"}"#).unwrap();

        let windows = parse_qwen_usage(&unwrap_qwen_gateway_data(&payload));

        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].remaining_percent, 50.0);
        assert_eq!(windows[0].resets_at, None);
    }

    #[test]
    fn qwen_usage_without_windows_is_empty() {
        assert!(parse_qwen_usage(&json!({})).is_empty());
        assert!(parse_qwen_usage(&json!({"per5HourPercentage": -1})).is_empty());
    }

    #[test]
    fn yolo_pressure_headers_become_hour_and_day_windows() {
        let headers: Vec<(String, String)> = [
            ("x-yolo-pressure-used-pct-1h", "30"),
            ("x-yolo-pressure-reset-1h", "3523"),
            ("x-yolo-pressure-used-pct-24h", "1"),
            ("x-yolo-pressure-reset-24h", "53923"),
            ("x-yolo-auto-model", "qwen3.8-flash"),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
        let windows = parse_yolo_pressure(&headers, 1_000);
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].label, "1h");
        assert_eq!(windows[0].remaining_percent, 70.0);
        assert_eq!(windows[0].resets_at, Some(4_523));
        assert_eq!(windows[1].label, "24h");
        assert_eq!(windows[1].remaining_percent, 99.0);
        assert_eq!(windows[1].resets_at, Some(54_923));
        assert!(!windows[0].rolling);

        // A used percent without its reset still counts; no headers, no windows.
        let partial = vec![(
            "x-yolo-pressure-used-pct-24h".to_string(),
            "120".to_string(),
        )];
        let windows = parse_yolo_pressure(&partial, 0);
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].remaining_percent, 0.0);
        assert_eq!(windows[0].resets_at, None);
        assert!(parse_yolo_pressure(&[], 0).is_empty());
    }

    #[test]
    fn yolo_key_resolves_like_pi_models_json() {
        let models = |key: &str| json!({"providers": {"yolo-auto": {"apiKey": key}}});
        let no_env = |_: &str| None;
        assert_eq!(
            yolo_key_from_pi_models(&models("yolo_abc"), no_env),
            Some("yolo_abc".to_string())
        );
        // An apiKey naming a set environment variable is read through it.
        let env = |name: &str| (name == "YOLO_KEY").then(|| "yolo_env".to_string());
        assert_eq!(
            yolo_key_from_pi_models(&models("YOLO_KEY"), env),
            Some("yolo_env".to_string())
        );
        // Shell-command keys are not run; empty or missing entries mean none.
        assert_eq!(yolo_key_from_pi_models(&models("!pass yolo"), no_env), None);
        assert_eq!(yolo_key_from_pi_models(&models(" "), no_env), None);
        assert_eq!(
            yolo_key_from_pi_models(&json!({"providers": {"zai": {"apiKey": "k"}}}), no_env),
            None
        );
    }

    #[test]
    fn yolo_probe_waits_out_its_interval_unless_a_window_rolled_over() {
        let now = 10_000;
        let entry = |resets_at| ProviderLimits {
            windows: vec![LimitWindow::new("1h", 10.0, Some(resets_at))],
            ..ProviderLimits::new("yolo", ProviderState::Ready)
        };
        let live = entry(now + 600);
        let rolled = entry(now - 1);
        // Fresh numbers inside the interval: no probe.
        assert!(!yolo_probe_due(Some(&live), now - 300, now));
        assert!(yolo_probe_due(
            Some(&live),
            now - YOLO_PROBE_MIN_INTERVAL_SECS,
            now
        ));
        // A rolled-over window re-probes early, but never inside the floor.
        assert!(yolo_probe_due(Some(&rolled), now - 300, now));
        assert!(!yolo_probe_due(Some(&rolled), now - 10, now));
        assert!(yolo_probe_due(None, 0, now));
    }

    #[test]
    fn hour_windows_floor_at_the_five_hour_threshold() {
        let thresholds = crate::core::config::PoolThresholds {
            five_hour_percent: 20.0,
            week_percent: 5.0,
        };
        assert_eq!(window_floor("1h", &thresholds), 20.0);
        assert_eq!(window_floor("5h", &thresholds), 20.0);
        assert_eq!(window_floor("24h", &thresholds), 5.0);
        assert_eq!(window_floor("7d", &thresholds), 5.0);
    }

    #[test]
    fn kimi_usage_prefers_authoritative_five_hour_limit() {
        let value = json!({
            "limits": [{
                "window": {"duration": 300, "timeUnit": "TIME_UNIT_MINUTE"},
                "detail": {
                    "limit": "100",
                    "used": "100",
                    "resetTime": "2026-09-22T12:22:15.593402Z"
                }
            }],
            "usages": {
                "limit_5h": {"used_ratio": 0, "reset_time": "2026-09-22T12:22:15Z"},
                "limit_month_total": {"used_ratio": 0.0795, "reset_time": "2026-10-22T00:00:00Z"},
                "limit_month_code": {"used_ratio": 0, "reset_time": "2026-10-22T00:00:00Z"}
            }
        });
        let windows = parse_kimi_usage(&value);
        // `limit_month_code` only splits the spend by channel, so no window.
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].label, "5h");
        assert_eq!(windows[0].remaining_percent, 0.0);
        assert_eq!(
            windows[0].resets_at,
            parse_rfc3339("2026-09-22T12:22:15.593402Z")
        );
        assert_eq!(windows[1].label, "mon");
        assert!((windows[1].remaining_percent - 92.05).abs() < 1e-9);
    }

    #[test]
    fn kimi_usage_falls_back_to_the_limits_array() {
        let value = json!({
            "usage": {"limit": "1000", "used": "250", "resetTime": "2026-10-05T00:00:00Z"},
            "limits": [{"window": {"duration": 300, "timeUnit": "TIME_UNIT_MINUTE"},
                        "detail": {"limit": "100", "remaining": "80",
                                   "resetTime": "2026-10-01T08:51:23.700Z"}}]
        });
        let windows = parse_kimi_usage(&value);
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].label, "5h");
        assert!((windows[0].remaining_percent - 80.0).abs() < 1e-9);
        assert_eq!(windows[1].label, "7d");
        assert_eq!(windows[1].remaining_percent, 75.0);
        assert!(parse_kimi_usage(&json!({"error": "unauthorized"})).is_empty());
    }

    #[test]
    fn kimi_credentials_read_omp_and_kimi_cli_shapes() {
        let omp = json!({"access": "tok", "refresh": "r", "expires": 1_790_836_230_591_i64});
        let token = parse_omp_kimi_credential(&omp).unwrap();
        assert_eq!(token.access, "tok");
        assert_eq!(token.expires_at, Some(1_790_836_230));
        assert!(token.is_expired(1_790_836_230));
        assert!(!token.is_expired(1_790_836_000));
        let cli = json!({"access_token": "abc", "expires_at": 1_790_836_230.5});
        assert_eq!(
            parse_kimi_cli_credential(&cli).unwrap().expires_at,
            Some(1_790_836_230)
        );
        assert!(parse_omp_kimi_credential(&json!({"access": ""})).is_none());
    }

    #[test]
    fn kimi_refresh_keeps_omp_login_shape() {
        let previous = json!({"access": "old", "refresh": "r1", "expires": 1, "accountId": "u"});
        let response = json!({"access_token": "new", "refresh_token": "r2", "expires_in": 900});
        let renewed = renewed_omp_kimi_login(&previous, &response, 1_000).unwrap();
        assert_eq!(
            renewed,
            json!({"access": "new", "refresh": "r2", "expires": 1_600_000, "accountId": "u"})
        );
        let token = parse_omp_kimi_credential(&renewed).unwrap();
        assert!(!token.is_expired(1_000));
        // A server that keeps the refresh token leaves the stored one.
        let kept = renewed_omp_kimi_login(
            &previous,
            &json!({"access_token": "new", "expires_in": 900}),
            1_000,
        )
        .unwrap();
        assert_eq!(kept["refresh"], "r1");
        assert!(
            renewed_omp_kimi_login(&previous, &json!({"error": "invalid_grant"}), 1_000).is_none()
        );
    }

    #[test]
    fn kimi_history_rows_map_to_board_labels() {
        let rows = vec![
            json!({"label": "5h limit", "used_fraction": 0.4, "resets_at": 1_790_844_683_700_i64, "recorded_at": 1}),
            json!({"label": "Monthly total", "used_fraction": 0.0, "resets_at": 1_793_577_600_000_i64, "recorded_at": 2}),
            json!({"label": "Monthly code", "used_fraction": 0.5, "resets_at": 1_793_577_600_000_i64, "recorded_at": 2}),
        ];
        let windows = parse_omp_kimi_history(&rows);
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].label, "5h");
        assert!((windows[0].remaining_percent - 60.0).abs() < 1e-9);
        assert_eq!(windows[0].resets_at, Some(1_790_844_683));
        assert_eq!(windows[1].label, "mon");
    }

    #[test]
    fn window_labels_cover_the_documented_windows() {
        assert_eq!(window_label(300), "5h");
        assert_eq!(window_label(10080), "7d");
        assert_eq!(window_label(43200), "mon");
        assert_eq!(window_label(30), "30m");
        assert_eq!(window_label(0), "window");
    }

    #[test]
    fn remaining_percent_is_clamped_and_reset_is_relative() {
        let window = LimitWindow::new("5h", 140.0, Some(1_000));
        assert_eq!(window.remaining_percent, 0.0);
        assert_eq!(window.resets_in(900), Some(100));
        assert_eq!(window.resets_in(1_000), None);
    }

    #[test]
    fn spans_are_compact_at_every_magnitude() {
        assert_eq!(format_span(30), "<1m");
        assert_eq!(format_span(2_880), "48m");
        assert_eq!(format_span(11_520), "3h12m");
        assert_eq!(format_span(536_400), "6d5h");
        assert_eq!(format_span(2_000_000), "23d");
    }

    #[test]
    fn http_status_codes_map_to_provider_states() {
        assert_eq!(
            HttpError::Status(401).into_state(),
            ProviderState::SignedOut
        );
        assert_eq!(
            HttpError::Status(429).into_state(),
            ProviderState::Unavailable("HTTP 429".to_string())
        );
        assert_eq!(
            HttpError::Status(500).into_state(),
            ProviderState::Unavailable("HTTP 500".to_string())
        );
    }

    #[test]
    fn claude_backoff_ttl_doubles_per_429_then_caps() {
        assert_eq!(next_backoff_ttl(120, 0), 120);
        assert_eq!(next_backoff_ttl(120, 1), 240);
        assert_eq!(next_backoff_ttl(120, 2), 480);
        assert_eq!(next_backoff_ttl(120, 6), 7680);
        assert_eq!(next_backoff_ttl(120, 10), 7680);
        assert_eq!(next_backoff_ttl(0, 1), 2);
    }

    #[test]
    fn claude_429_keeps_the_last_ready_windows() {
        let previous = ProviderLimits {
            windows: vec![LimitWindow::new("5h", 34.0, Some(1_700_001_000))],
            ..ProviderLimits::new("claude", ProviderState::Ready)
        };
        let fresh = ProviderLimits::new("claude", ProviderState::Unavailable("HTTP 429".into()));

        let (resolved, hit_429) = apply_claude_429_policy(Some(&previous), fresh);

        assert!(hit_429);
        assert_eq!(resolved, previous);
    }

    #[test]
    fn claude_429_without_prior_windows_stays_unavailable() {
        let fresh = ProviderLimits::new("claude", ProviderState::Unavailable("HTTP 429".into()));

        let (resolved, hit_429) = apply_claude_429_policy(None, fresh.clone());

        assert!(hit_429);
        assert_eq!(resolved, fresh);
    }

    #[test]
    fn claude_success_after_429_uses_the_fresh_windows() {
        let previous = ProviderLimits::new("claude", ProviderState::Unavailable("HTTP 429".into()));
        let fresh = ProviderLimits {
            windows: vec![LimitWindow::new("5h", 10.0, None)],
            ..ProviderLimits::new("claude", ProviderState::Ready)
        };

        let (resolved, hit_429) = apply_claude_429_policy(Some(&previous), fresh.clone());

        assert!(!hit_429);
        assert_eq!(resolved, fresh);
    }

    #[test]
    fn claude_statusline_payload_maps_both_windows() {
        let value: Value = serde_json::from_str(
            r#"{"session_id":"ses","model":{"id":"claude-opus-5"},
                "rate_limits":{
                    "five_hour":{"used_percentage":34.5,"resets_at":1786708199},
                    "seven_day":{"used_percentage":3.0,"resets_at":1787312399},
                    "seven_day_sonnet":{"used_percentage":9.0,"resets_at":1787312399}}}"#,
        )
        .unwrap();

        let windows = parse_claude_statusline(&value);

        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].label, "5h");
        assert_eq!(windows[0].remaining_percent, 65.5);
        assert_eq!(windows[0].resets_at, Some(1_786_708_199));
        assert_eq!(windows[1].label, "7d");
        assert_eq!(windows[1].remaining_percent, 97.0);
    }

    #[test]
    fn claude_statusline_payload_tolerates_the_oauth_spellings() {
        let value: Value = serde_json::from_str(
            r#"{"rate_limits":{
                    "five_hour":{"utilization":50.0,"resets_at":"2026-08-14T11:49:59+00:00"},
                    "seven_day":null}}"#,
        )
        .unwrap();

        let windows = parse_claude_statusline(&value);

        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].label, "5h");
        assert_eq!(windows[0].remaining_percent, 50.0);
        assert_eq!(windows[0].resets_at, Some(1_786_708_199));
    }

    #[test]
    fn claude_rate_limit_event_maps_unified_windows() {
        let value: Value = serde_json::from_str(
            r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed",
                "resetsAt":1790161200,"rateLimitType":"five_hour",
                "unifiedWindows":{"five_hour":{"utilization":0.31,"resetsAt":1790161200},
                                  "seven_day":{"utilization":0.25,"resetsAt":1790280000}}}}"#,
        )
        .unwrap();

        let windows = parse_claude_rate_limit_event(&value);

        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].label, "5h");
        assert!((windows[0].remaining_percent - 69.0).abs() < 1e-9);
        assert_eq!(windows[0].resets_at, Some(1_790_161_200));
        assert_eq!(windows[1].label, "7d");
        assert!((windows[1].remaining_percent - 75.0).abs() < 1e-9);
    }

    #[test]
    fn claude_rate_limit_event_ignores_other_events() {
        let assistant: Value =
            serde_json::from_str(r#"{"type":"assistant","message":{"content":[]}}"#).unwrap();
        assert!(parse_claude_rate_limit_event(&assistant).is_empty());

        let bare: Value = serde_json::from_str(
            r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed"}}"#,
        )
        .unwrap();
        assert!(parse_claude_rate_limit_event(&bare).is_empty());
    }

    #[test]
    fn claude_statusline_payload_without_limits_is_empty() {
        let value: Value = serde_json::from_str(r#"{"session_id":"ses"}"#).unwrap();
        assert!(parse_claude_statusline(&value).is_empty());

        let nulls: Value =
            serde_json::from_str(r#"{"rate_limits":{"five_hour":null,"seven_day":null}}"#).unwrap();
        assert!(parse_claude_statusline(&nulls).is_empty());
    }

    #[test]
    fn claude_bridge_is_current_only_while_every_window_runs() {
        let fresh = ProviderLimits {
            windows: vec![LimitWindow::new("5h", 10.0, Some(2_000_000_000))],
            observed_at: Some(1_000_000_000),
            ..ProviderLimits::new("claude", ProviderState::Ready)
        };
        let past_reset_in_grace = ProviderLimits {
            windows: vec![LimitWindow::new("5h", 10.0, Some(1_000_000_100))],
            observed_at: Some(1_000_000_000),
            ..ProviderLimits::new("claude", ProviderState::Ready)
        };
        let past_reset_past_grace = ProviderLimits {
            observed_at: Some(1_000_000_000),
            ..past_reset_in_grace.clone()
        };
        // The regression this row shipped with: a spent 5h window next to a 7d
        // window that resets days out kept the whole file "current" forever.
        let spent_five_hour = ProviderLimits {
            windows: vec![
                LimitWindow::new("5h", 99.0, Some(1_000_010_000)),
                LimitWindow::new("7d", 5.0, Some(1_000_500_000)),
            ],
            observed_at: Some(1_000_000_000),
            ..ProviderLimits::new("claude", ProviderState::Ready)
        };

        assert!(claude_bridge_current(&fresh, 1_000_050_000));
        assert!(claude_bridge_current(&past_reset_in_grace, 1_000_001_000));
        assert!(!claude_bridge_current(
            &past_reset_past_grace,
            1_000_050_000
        ));
        assert!(claude_bridge_current(&spent_five_hour, 1_000_001_000));
        assert!(!claude_bridge_current(&spent_five_hour, 1_000_050_000));
    }

    #[test]
    fn claude_bridge_wins_over_unavailable_and_older_http() {
        let bridge = ProviderLimits {
            windows: vec![LimitWindow::new("5h", 30.0, Some(2_000_000_000))],
            observed_at: Some(1_500_000_000),
            ..ProviderLimits::new("claude", ProviderState::Ready)
        };
        let unavailable =
            ProviderLimits::new("claude", ProviderState::Unavailable("HTTP 429".into()));
        let older_http = ProviderLimits {
            windows: vec![LimitWindow::new("5h", 20.0, Some(2_000_000_000))],
            observed_at: Some(1_000_000_000),
            ..ProviderLimits::new("claude", ProviderState::Ready)
        };
        let newer_http = ProviderLimits {
            observed_at: Some(1_600_000_000),
            ..older_http.clone()
        };
        let now = 1_700_000_000;

        assert_eq!(
            merge_claude_sources(None, unavailable.clone(), now),
            unavailable
        );
        assert_eq!(
            merge_claude_sources(Some(bridge.clone()), unavailable, now),
            bridge
        );
        assert_eq!(
            merge_claude_sources(Some(bridge.clone()), older_http, now),
            bridge
        );
        assert_eq!(
            merge_claude_sources(Some(bridge), newer_http.clone(), now),
            newer_http
        );
    }

    #[test]
    fn claude_sources_merge_window_by_window() {
        let now = 1_700_000_000;
        // The bridge saw both windows 13 hours ago; its 5h window has since
        // rolled over, its 7d window is the only 7d reading anyone has.
        let bridge = ProviderLimits {
            windows: vec![
                LimitWindow::new("5h", 99.0, Some(now - 3_600)),
                LimitWindow::new("7d", 40.0, Some(now + 400_000)),
            ],
            observed_at: Some(now - 46_800),
            ..ProviderLimits::new("claude", ProviderState::Ready)
        };
        let http = ProviderLimits {
            windows: vec![LimitWindow::new("5h", 17.0, Some(now + 9_000))],
            observed_at: Some(now),
            ..ProviderLimits::new("claude", ProviderState::Ready)
        };

        let merged = merge_claude_sources(Some(bridge), http, now);

        assert_eq!(merged.windows.len(), 2);
        assert_eq!(merged.windows[0].label, "5h");
        assert_eq!(merged.windows[0].remaining_percent, 83.0);
        assert_eq!(merged.windows[1].label, "7d");
        assert_eq!(merged.windows[1].remaining_percent, 60.0);
        // The row is only as fresh as the 7d number it is still borrowing.
        assert_eq!(merged.observed_at, Some(now - 46_800));
    }

    #[test]
    fn a_bridge_window_supplements_rather_than_replaces_the_cached_ones() {
        let now = 1_700_000_000;
        // A statusline payload that only carried `five_hour`.
        let bridge = ProviderLimits {
            windows: vec![LimitWindow::new("5h", 12.0, Some(now + 9_000))],
            observed_at: Some(now - 60),
            ..ProviderLimits::new("claude", ProviderState::Ready)
        };
        let cached = ProviderLimits {
            windows: vec![
                LimitWindow::new("5h", 30.0, Some(now + 3_000)),
                LimitWindow::new("7d", 18.0, Some(now + 400_000)),
            ],
            observed_at: Some(now - 3_600),
            ..ProviderLimits::new("claude", ProviderState::Ready)
        };

        let merged = merge_claude_sources(Some(bridge), cached, now);

        assert_eq!(merged.windows.len(), 2);
        assert_eq!(merged.windows[0].label, "5h");
        assert_eq!(merged.windows[0].remaining_percent, 88.0);
        assert_eq!(merged.windows[1].label, "7d");
        assert_eq!(merged.windows[1].remaining_percent, 82.0);
        assert_eq!(merged.observed_at, Some(now - 3_600));
    }

    #[test]
    fn a_running_window_beats_a_newer_reading_of_a_reset_one() {
        let now = 1_700_000_000;
        let running = LimitWindow::new("5h", 20.0, Some(now + 600));
        let reset = LimitWindow::new("5h", 90.0, Some(now - 600));

        assert!(prefers_window(&running, now - 9_000, &reset, now, now));
        assert!(!prefers_window(&reset, now, &running, now - 9_000, now));
        assert!(prefers_window(&running, now, &running, now - 60, now));
        assert!(!prefers_window(&running, now - 60, &running, now, now));
    }

    #[test]
    fn rolling_windows_keep_their_seat_after_a_regen_tick() {
        let now = 1_700_000_000;
        let window = LimitWindow::new("7d", 32.0, Some(now - 60)).rolling();
        assert!(!window.is_expired(now));
        let entry = ProviderLimits {
            windows: vec![window],
            ..ProviderLimits::new("synthetic", ProviderState::Ready)
        };
        assert_eq!(entry.live_windows(now).len(), 1);
    }

    #[test]
    fn a_failed_live_provider_fetch_keeps_the_cached_windows() {
        let now = 1_700_000_000;
        let cached = ProviderLimits {
            windows: vec![LimitWindow::new("5h", 17.0, Some(now + 9_000))],
            observed_at: Some(now - 60),
            ..ProviderLimits::new("zai", ProviderState::Ready)
        };
        let previous = LimitsSnapshot {
            fetched_at: now - 60,
            providers: vec![cached.clone()],
        };
        let failed = ProviderLimits::new("zai", ProviderState::Unavailable("HTTP 500".into()));
        let kept = retain_fresher_providers(Some(&previous), vec![failed], now);
        assert_eq!(kept[0], cached);
        let signed_out = ProviderLimits::new("zai", ProviderState::SignedOut);
        let kept = retain_fresher_providers(Some(&previous), vec![signed_out.clone()], now);
        assert_eq!(kept[0], signed_out);
    }

    #[test]
    fn reset_windows_are_dropped_from_the_row() {
        let now = 1_700_000_000;
        let entry = ProviderLimits {
            windows: vec![
                LimitWindow::new("5h", 99.0, Some(now - 1)),
                LimitWindow::new("7d", 5.0, Some(now + 400_000)),
                LimitWindow::new("mon", 10.0, None),
            ],
            ..ProviderLimits::new("claude", ProviderState::Ready)
        };

        let live = entry.live_windows(now);

        assert_eq!(live.len(), 2);
        assert_eq!(live[0].label, "7d");
        // A window with no known reset time is not evidence of being stale.
        assert_eq!(live[1].label, "mon");
        assert!(entry.windows[0].is_expired(now));
        assert!(!entry.windows[2].is_expired(now));
    }

    #[test]
    fn claude_credentials_carry_the_refresh_token_and_expiry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".credentials.json");
        fs::write(
            &path,
            r#"{"claudeAiOauth":{"accessToken":"tok-1","refreshToken":"ref-1",
                "expiresAt":1700000000000,"subscriptionType":"pro"}}"#,
        )
        .unwrap();

        let credentials = read_claude_credentials(&path).expect("credentials");

        assert_eq!(credentials.access_token, "tok-1");
        assert_eq!(credentials.refresh_token.as_deref(), Some("ref-1"));
        assert_eq!(credentials.expires_at, Some(1_700_000_000));
        assert!(claude_token_expired(&credentials, 1_700_000_000));
        assert!(claude_token_expired(&credentials, 1_699_999_800));
        assert!(!claude_token_expired(&credentials, 1_699_999_000));

        fs::write(&path, r#"{"claudeAiOauth":{"accessToken":""}}"#).unwrap();
        assert!(read_claude_credentials(&path).is_none());
        assert!(read_claude_credentials(&dir.path().join("nope.json")).is_none());
    }

    #[test]
    fn a_token_without_an_expiry_is_only_expired_when_the_server_says_so() {
        let credentials = ClaudeCredentials {
            access_token: "tok-1".to_string(),
            refresh_token: None,
            expires_at: None,
        };

        assert!(!claude_token_expired(&credentials, 1_700_000_000));
    }

    #[test]
    fn refresh_reply_keeps_the_refresh_token_the_server_left_out() {
        let current = ClaudeCredentials {
            access_token: "old".to_string(),
            refresh_token: Some("ref-1".to_string()),
            expires_at: Some(1_700_000_000),
        };
        let rotated: Value = serde_json::from_str(
            r#"{"access_token":"new","refresh_token":"ref-2","expires_in":28800}"#,
        )
        .unwrap();
        let kept: Value =
            serde_json::from_str(r#"{"access_token":"new","expires_in":28800}"#).unwrap();

        let rotated = parse_claude_token_response(&rotated, &current, 1_700_000_000).unwrap();
        assert_eq!(rotated.access_token, "new");
        assert_eq!(rotated.refresh_token.as_deref(), Some("ref-2"));
        assert_eq!(rotated.expires_at, Some(1_700_028_800));

        let kept = parse_claude_token_response(&kept, &current, 1_700_000_000).unwrap();
        assert_eq!(kept.refresh_token.as_deref(), Some("ref-1"));

        let refused: Value = serde_json::from_str(r#"{"error":"invalid_grant"}"#).unwrap();
        assert!(parse_claude_token_response(&refused, &current, 1_700_000_000).is_none());
    }

    #[test]
    fn renewed_tokens_are_written_back_without_losing_the_other_fields() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".credentials.json");
        fs::write(
            &path,
            r#"{"claudeAiOauth":{"accessToken":"old","refreshToken":"ref-1","expiresAt":1700000000000,
                "scopes":["user:inference"],"subscriptionType":"pro"},"other":{"keep":true}}"#,
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

        write_claude_credentials(
            &path,
            &ClaudeCredentials {
                access_token: "new".to_string(),
                refresh_token: Some("ref-2".to_string()),
                expires_at: Some(1_700_028_800),
            },
        );

        let value: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let oauth = value.get("claudeAiOauth").unwrap();
        assert_eq!(oauth.get("accessToken").unwrap(), "new");
        assert_eq!(oauth.get("refreshToken").unwrap(), "ref-2");
        assert_eq!(oauth.get("expiresAt").unwrap(), 1_700_028_800_000_i64);
        assert_eq!(oauth.get("subscriptionType").unwrap(), "pro");
        assert_eq!(oauth.get("scopes").unwrap().as_array().unwrap().len(), 1);
        assert_eq!(value.get("other").unwrap().get("keep").unwrap(), true);
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(read_claude_credentials(&path).unwrap().access_token, "new");
    }

    #[test]
    fn newest_rollout_picks_the_latest_day_holding_a_rollout() {
        let dir = tempfile::tempdir().unwrap();
        let sessions = dir.path().join("sessions");
        let older = sessions.join("2026/08/06");
        let newer = sessions.join("2026/08/13");
        let empty = sessions.join("2026/08/14");
        for path in [&older, &newer, &empty] {
            fs::create_dir_all(path).unwrap();
        }
        fs::write(older.join("rollout-2026-08-06T13-48-20-a.jsonl"), "").unwrap();
        fs::write(newer.join("rollout-2026-08-13T09-00-00-b.jsonl"), "").unwrap();
        fs::write(newer.join("rollout-2026-08-13T21-00-00-c.jsonl"), "").unwrap();
        fs::write(empty.join("notes.txt"), "").unwrap();

        let newest = newest_rollout(&sessions).expect("rollout");

        assert!(newest.ends_with("rollout-2026-08-13T21-00-00-c.jsonl"));
        assert!(newest_rollout(&dir.path().join("missing")).is_none());
    }

    #[test]
    fn last_rate_limit_line_wins_over_earlier_ones() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollout.jsonl");
        fs::write(
            &path,
            "{\"payload\":{\"rate_limits\":{\"primary\":{\"used_percent\":10.0,\"window_minutes\":300}}}}\n\
             {\"other\":true}\n\
             {\"payload\":{\"rate_limits\":{\"primary\":{\"used_percent\":40.0,\"window_minutes\":300}}}}\n",
        )
        .unwrap();

        let line = last_rate_limit_line(&path).expect("line");

        assert_eq!(parse_codex_rate_limits(&line)[0].remaining_percent, 60.0);
    }

    #[test]
    fn missing_credentials_report_not_configured() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_claude_credentials(&dir.path().join("nope.json")).is_none());
        assert!(grok_session(&dir.path().join("nope.json")).is_none());
    }

    #[test]
    fn grok_session_reads_the_single_issuer_entry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        fs::write(
            &path,
            r#"{"https://auth.x.ai::client":{"key":"abc","user_id":"user-1"}}"#,
        )
        .unwrap();

        assert_eq!(
            grok_session(&path),
            Some(("abc".to_string(), "user-1".to_string()))
        );
    }

    #[test]
    fn grok_token_needs_refresh_reads_expires_at() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        fs::write(
            &path,
            r#"{"https://auth.x.ai::client":{"key":"abc","user_id":"u","expires_at":"2026-01-01T00:00:00Z"}}"#,
        )
        .unwrap();
        assert!(grok_token_needs_refresh(&path, 1_800_000_000));

        fs::write(
            &path,
            r#"{"https://auth.x.ai::client":{"key":"abc","user_id":"u","expires_at":"2099-01-01T00:00:00Z"}}"#,
        )
        .unwrap();
        assert!(!grok_token_needs_refresh(&path, 1_800_000_000));

        fs::write(
            &path,
            r#"{"https://auth.x.ai::client":{"key":"abc","user_id":"u"}}"#,
        )
        .unwrap();
        assert!(!grok_token_needs_refresh(&path, 1_800_000_000));
    }

    #[test]
    fn claude_token_is_read_from_the_oauth_block() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".credentials.json");
        fs::write(&path, r#"{"claudeAiOauth":{"accessToken":"tok-1"}}"#).unwrap();

        let credentials = read_claude_credentials(&path).expect("credentials");

        assert_eq!(credentials.access_token, "tok-1");
        assert_eq!(credentials.refresh_token, None);
        assert_eq!(credentials.expires_at, None);
    }

    #[test]
    fn snapshot_round_trips_through_json() {
        let snapshot = LimitsSnapshot {
            fetched_at: 1_700_000_000,
            providers: vec![
                ProviderLimits {
                    windows: vec![LimitWindow::new("5h", 34.0, Some(1_700_001_000))],
                    ..ProviderLimits::new("claude", ProviderState::Ready)
                },
                ProviderLimits::new("codex", ProviderState::NotConfigured),
                ProviderLimits::new("grok", ProviderState::Unavailable("HTTP 500".to_string())),
            ],
        };

        let text = serde_json::to_string(&snapshot).unwrap();
        let parsed: LimitsSnapshot = serde_json::from_str(&text).unwrap();

        assert_eq!(parsed, snapshot);
        assert!(parsed.get("claude").unwrap().is_ready());
        assert!(!parsed.get("codex").unwrap().is_ready());
        assert_eq!(parsed.age(1_700_000_060), 60);
    }

    #[test]
    fn a_snapshot_missing_a_known_provider_is_stale() {
        let now = 1_700_000_000;
        let mut snapshot = LimitsSnapshot {
            fetched_at: now - 10,
            providers: PROVIDERS
                .iter()
                .map(|provider| ProviderLimits::new(provider, ProviderState::NotConfigured))
                .collect(),
        };
        assert!(!snapshot.is_stale(now, 60));
        assert!(snapshot.is_stale(now, 10));

        snapshot.providers.retain(|entry| entry.provider != "kimi");
        assert!(snapshot.is_stale(now, 60));
    }

    #[test]
    fn data_age_reports_only_past_observations() {
        let stale = ProviderLimits {
            observed_at: Some(1_000),
            ..ProviderLimits::new("codex", ProviderState::Ready)
        };

        assert_eq!(stale.data_age(1_600), Some(600));
        assert_eq!(stale.data_age(900), None);
    }

    #[test]
    fn a_newer_cached_codex_observation_survives_an_older_rollout() {
        let now = 1_700_000_000;
        let cached = ProviderLimits {
            windows: vec![LimitWindow::new("5h", 10.0, Some(now + 3_000))],
            observed_at: Some(now - 60),
            ..ProviderLimits::new("codex", ProviderState::Ready)
        };
        let rollout = ProviderLimits {
            windows: vec![LimitWindow::new("5h", 80.0, Some(now + 3_000))],
            observed_at: Some(now - 86_400),
            ..ProviderLimits::new("codex", ProviderState::Ready)
        };
        let previous = LimitsSnapshot {
            fetched_at: now - 60,
            providers: vec![cached.clone()],
        };

        let kept = retain_fresher_providers(Some(&previous), vec![rollout], now);

        assert_eq!(kept[0].windows[0].remaining_percent, 90.0);
        assert_eq!(kept[0].observed_at, Some(now - 60));
    }

    #[test]
    fn a_newer_codex_rollout_replaces_the_cached_observation() {
        let now = 1_700_000_000;
        let cached = ProviderLimits {
            windows: vec![LimitWindow::new("5h", 10.0, Some(now + 3_000))],
            observed_at: Some(now - 86_400),
            ..ProviderLimits::new("codex", ProviderState::Ready)
        };
        let rollout = ProviderLimits {
            windows: vec![LimitWindow::new("5h", 40.0, Some(now + 3_000))],
            observed_at: Some(now - 30),
            ..ProviderLimits::new("codex", ProviderState::Ready)
        };
        let previous = LimitsSnapshot {
            fetched_at: now - 86_400,
            providers: vec![cached],
        };

        let kept = retain_fresher_providers(Some(&previous), vec![rollout.clone()], now);

        assert_eq!(kept[0], rollout);
    }

    #[test]
    fn a_failed_codex_fetch_keeps_the_cached_windows() {
        let now = 1_700_000_000;
        let cached = ProviderLimits {
            windows: vec![LimitWindow::new("5h", 10.0, Some(now + 3_000))],
            observed_at: Some(now - 60),
            ..ProviderLimits::new("codex", ProviderState::Ready)
        };
        let previous = LimitsSnapshot {
            fetched_at: now - 60,
            providers: vec![cached.clone()],
        };
        let failed = ProviderLimits::new(
            "codex",
            ProviderState::Unavailable("no rate limits recorded yet".into()),
        );

        let kept = retain_fresher_providers(Some(&previous), vec![failed], now);

        assert_eq!(kept[0], cached);
    }

    #[test]
    fn a_codex_sign_out_replaces_the_cached_windows() {
        let now = 1_700_000_000;
        let cached = ProviderLimits {
            windows: vec![LimitWindow::new("7d", 0.0, Some(now + 200_000))],
            observed_at: Some(now - 400_000),
            ..ProviderLimits::new("codex", ProviderState::Ready)
        };
        let previous = LimitsSnapshot {
            fetched_at: now - 60,
            providers: vec![cached],
        };
        let signed_out = ProviderLimits::new("codex", ProviderState::SignedOut);

        let kept = retain_fresher_providers(Some(&previous), vec![signed_out.clone()], now);

        assert_eq!(kept[0], signed_out);
    }

    #[test]
    fn codex_rpc_auth_errors_read_as_signed_out() {
        let revoked = json!({"code": -32603, "message": "failed to fetch codex rate limits: \
            GET https://chatgpt.com/backend-api/wham/usage failed: 401 Unauthorized; \
            body={\"error\": {\"code\": \"token_revoked\"}}"});
        let other =
            json!({"code": -32603, "message": "failed to fetch codex rate limits: timeout"});

        assert!(codex_rpc_auth_failed(&revoked));
        assert!(!codex_rpc_auth_failed(&other));
    }

    #[test]
    fn a_newer_cached_claude_observation_survives_an_older_bridge() {
        let now = 1_700_000_000;
        let cached = ProviderLimits {
            windows: vec![
                LimitWindow::new("5h", 17.0, Some(now + 9_000)),
                LimitWindow::new("7d", 16.0, Some(now + 400_000)),
            ],
            observed_at: Some(now - 60),
            ..ProviderLimits::new("claude", ProviderState::Ready)
        };
        let bridge = ProviderLimits {
            windows: vec![
                LimitWindow::new("5h", 99.0, Some(now + 9_000)),
                LimitWindow::new("7d", 20.0, Some(now + 400_000)),
            ],
            observed_at: Some(now - 46_800),
            ..ProviderLimits::new("claude", ProviderState::Ready)
        };
        let previous = LimitsSnapshot {
            fetched_at: now - 60,
            providers: vec![cached.clone()],
        };

        let kept = retain_fresher_providers(Some(&previous), vec![bridge], now);

        assert_eq!(kept[0].windows[0].remaining_percent, 83.0);
        assert_eq!(kept[0].windows[1].remaining_percent, 84.0);
        assert_eq!(kept[0].observed_at, Some(now - 60));
    }

    #[test]
    fn a_failed_claude_fetch_keeps_the_cached_windows() {
        let now = 1_700_000_000;
        let cached = ProviderLimits {
            windows: vec![LimitWindow::new("5h", 17.0, Some(now + 9_000))],
            observed_at: Some(now - 60),
            ..ProviderLimits::new("claude", ProviderState::Ready)
        };
        let previous = LimitsSnapshot {
            fetched_at: now - 60,
            providers: vec![cached.clone()],
        };
        let failed = ProviderLimits::new("claude", ProviderState::Unavailable("HTTP 500".into()));

        let kept = retain_fresher_providers(Some(&previous), vec![failed], now);

        assert_eq!(kept[0], cached);
    }

    #[test]
    fn live_providers_are_not_held_back_by_the_cache() {
        let now = 1_700_000_000;
        let cached = ProviderLimits {
            windows: vec![LimitWindow::new("7d", 10.0, Some(now + 9_000))],
            observed_at: Some(now - 60),
            ..ProviderLimits::new("grok", ProviderState::Ready)
        };
        let incoming = ProviderLimits {
            windows: vec![LimitWindow::new("7d", 40.0, Some(now + 9_000))],
            observed_at: Some(now),
            ..ProviderLimits::new("grok", ProviderState::Ready)
        };
        let previous = LimitsSnapshot {
            fetched_at: now - 60,
            providers: vec![cached],
        };

        let kept = retain_fresher_providers(Some(&previous), vec![incoming.clone()], now);

        assert_eq!(kept[0], incoming);
    }

    #[test]
    fn provider_for_maps_backends_and_model_prefixes() {
        assert_eq!(provider_for("claude", None), Some("claude"));
        assert_eq!(provider_for("codex", Some("gpt-5.5")), Some("codex"));
        assert_eq!(provider_for("claude", Some("opus")), Some("claude"));
        assert_eq!(provider_for("grok", Some("grok-4.7")), Some("grok"));
        assert_eq!(provider_for("grok", None), Some("grok"));
        // Catalog backends resolve by model-id prefix.
        assert_eq!(
            provider_for("opencode", Some("openai/gpt-5.5")),
            Some("codex")
        );
        assert_eq!(
            provider_for("omp", Some("anthropic/claude-sonnet-5")),
            Some("claude")
        );
        assert_eq!(provider_for("pi", Some("zai/glm-4.7")), Some("zai"));
        assert_eq!(provider_for("opencode", Some("glm-4.7")), Some("zai"));
        assert_eq!(
            provider_for("opencode", Some("synthetic/foo")),
            Some("synthetic")
        );
        assert_eq!(
            provider_for("omp", Some("kimi-code/kimi-for-coding")),
            Some("kimi")
        );
        assert_eq!(
            provider_for("omp", Some("alibaba-token-plan/qwen3.8-max")),
            Some("qwen")
        );
        // opencode-go's kimi models spend opencode's plan, not Kimi Code's.
        assert_eq!(
            provider_for("opencode", Some("opencode-go/kimi-k2.7-code")),
            None
        );
        assert_eq!(
            provider_for("opencode", Some("xai-oauth/grok-4.5")),
            Some("grok")
        );
        assert_eq!(provider_for("pi", Some("google/gemini-3.7-flash")), None);
        assert_eq!(
            provider_for("pi", Some("yolo-auto/qwen3.8-27b")),
            Some("yolo")
        );
        // Unknown model ids and unknown backends map to nothing.
        assert_eq!(provider_for("opencode", Some("yolo/bar")), None);
        assert_eq!(provider_for("opencode", Some("some/local")), None);
        assert_eq!(provider_for("opencode", None), None);
        assert_eq!(provider_for("custom-shim", Some("claude/opus")), None);
    }

    fn window(label: &str, remaining: f64, resets_at: Option<i64>) -> LimitWindow {
        LimitWindow {
            label: label.to_string(),
            remaining_percent: remaining,
            resets_at,
            rolling: false,
        }
    }

    fn ready(provider: &str, windows: Vec<LimitWindow>) -> ProviderLimits {
        ProviderLimits {
            provider: provider.to_string(),
            state: ProviderState::Ready,
            windows,
            observed_at: None,
        }
    }

    #[test]
    fn has_headroom_boundaries_are_inclusive() {
        let thresholds = PoolThresholds {
            week_percent: 5.0,
            five_hour_percent: 15.0,
        };
        // Exactly the floors: pass.
        let limits = ready(
            "claude",
            vec![
                window("5h", 15.0, Some(2_000)),
                window("7d", 5.0, Some(9_000)),
            ],
        );
        assert!(has_headroom(&limits, &thresholds, 1_500));
        // Just below either floor: blocked.
        let limits = ready(
            "claude",
            vec![
                window("5h", 14.9, Some(2_000)),
                window("7d", 5.0, Some(9_000)),
            ],
        );
        assert!(!has_headroom(&limits, &thresholds, 1_500));
        let limits = ready(
            "claude",
            vec![
                window("5h", 15.0, Some(2_000)),
                window("7d", 4.9, Some(9_000)),
            ],
        );
        assert!(!has_headroom(&limits, &thresholds, 1_500));
    }

    #[test]
    fn has_headroom_ignores_expired_windows_and_unknown_states() {
        let thresholds = PoolThresholds {
            week_percent: 5.0,
            five_hour_percent: 15.0,
        };
        // An expired 5h window is dropped, so only the healthy 7d counts.
        let limits = ready(
            "claude",
            vec![
                window("5h", 0.0, Some(1_000)),
                window("7d", 50.0, Some(9_000)),
            ],
        );
        assert!(has_headroom(&limits, &thresholds, 1_500));
        // A rolling window keeps counting past its reset time.
        let mut rolling = window("5h", 20.0, Some(1_000));
        rolling.rolling = true;
        let limits = ready("claude", vec![rolling]);
        assert!(has_headroom(&limits, &thresholds, 1_500));
        // NotConfigured (or SignedOut/Unavailable): nothing to check.
        let limits = ProviderLimits {
            provider: "claude".to_string(),
            state: ProviderState::NotConfigured,
            windows: Vec::new(),
            observed_at: None,
        };
        assert!(has_headroom(&limits, &thresholds, 1_500));
    }
}
