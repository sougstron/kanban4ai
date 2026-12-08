//! Project decisions: numbered rules agents read before they work.
//!
//! On disk, under `<data_root>/.kanban/decisions/` (created on the first write,
//! not by `init_board`):
//!
//! - `D-NNN.md` — YAML frontmatter + markdown body (the long description)
//! - `tags.yaml` — tag → purpose; empty purpose is allowed; replicated as
//!   `decision_tag` ops (per-tag fields), not as a file
//! - `INDEX.md` — derived tag navigator; not a sync entity, rebuilt locally
//!
//! Display ids are `D-001`, `D-002`, … (`max(live, historical) + 1`, width 3).
//! The counter is not the task counter. Allocation calls
//! [`crate::core::sync::decision_historical_max`]; a retired id resolves through
//! [`crate::core::sync::resolve_decision_alias`]. Both match the task
//! signatures (`historical_max(&Storage)`, `renamed(&Path, &str) -> Option`).
//!
//! Sync apply must not call [`DecisionStore::save`]: that stamps `updated_at`.
//! Write the file (or [`render`]) and call [`rebuild_index`].

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};

use crate::core::error::{KanbanError, Result};
use crate::core::storage::{self, BoardGuard, Storage};
use crate::core::timefmt;

/// Directory name under `.kanban/`. Backup must allowlist this whole directory
/// (`BOARD_DIRS` and the snapshot walk); omitting it makes a restore look like
/// every decision was deleted.
pub const DIR_NAME: &str = "decisions";
pub const TAGS_FILE: &str = "tags.yaml";
/// Sync entity id for [`TAGS_FILE`]: the file stem.
pub const TAGS_STEM: &str = "tags";
pub const INDEX_FILE: &str = "INDEX.md";
/// Sync field for the markdown body. It is not a frontmatter key.
pub const BODY_FIELD: &str = "body";

const ID_PREFIX: &str = "D-";

/// Start of the refusal [`DecisionStore::update`] and
/// [`DecisionStore::delete_if_unchanged`] return when the live record is no
/// longer the caller's snapshot. A UI that shows it appends how to reload.
pub const CHANGED_ELSEWHERE: &str = "decision changed elsewhere since it was loaded";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DecisionStatus {
    Draft,
    Active,
    Superseded,
}

impl DecisionStatus {
    pub const ALL: [DecisionStatus; 3] = [
        DecisionStatus::Draft,
        DecisionStatus::Active,
        DecisionStatus::Superseded,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Active => "active",
            Self::Superseded => "superseded",
        }
    }

    /// Next status for the settings popup cycle.
    pub fn cycle(self) -> Self {
        match self {
            Self::Draft => Self::Active,
            Self::Active => Self::Superseded,
            Self::Superseded => Self::Draft,
        }
    }

    /// Agents follow active decisions only.
    pub fn is_binding(self) -> bool {
        matches!(self, Self::Active)
    }
}

impl Default for DecisionStatus {
    fn default() -> Self {
        Self::Active
    }
}

impl std::fmt::Display for DecisionStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for DecisionStatus {
    type Err = KanbanError;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "draft" => Ok(Self::Draft),
            "active" => Ok(Self::Active),
            "superseded" => Ok(Self::Superseded),
            other => Err(KanbanError::Invalid(format!(
                "invalid decision status: {other}"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Decision {
    pub id: String,
    pub title: String,
    pub summary: String,
    pub reason: String,
    pub status: DecisionStatus,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(with = "timefmt::serde_naive")]
    pub created_at: NaiveDateTime,
    #[serde(with = "timefmt::serde_naive")]
    pub updated_at: NaiveDateTime,
    /// Long description. Markdown body, not a frontmatter field.
    #[serde(default, skip_serializing)]
    pub body: String,
}

#[derive(Debug, Clone)]
pub struct NewDecision {
    pub title: String,
    pub summary: String,
    pub body: String,
    pub reason: String,
    pub status: DecisionStatus,
    pub tags: Vec<String>,
}

impl NewDecision {
    pub fn titled(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            summary: String::new(),
            body: String::new(),
            reason: String::new(),
            status: DecisionStatus::Active,
            tags: Vec::new(),
        }
    }
}

/// Which decisions [`DecisionStore::list`] returns.
///
/// `Default` is every status and every tag (the settings browser: cancelling
/// every tag means show all). CLI list defaults to [`DecisionFilter::active`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionFilter {
    /// Empty matches every tag, including untagged decisions.
    /// Several tags match a decision that has any of them.
    pub tags: Vec<String>,
    /// `None` keeps every status. `Some` keeps only those.
    pub statuses: Option<Vec<DecisionStatus>>,
}

impl Default for DecisionFilter {
    fn default() -> Self {
        Self::all()
    }
}

impl DecisionFilter {
    pub fn all() -> Self {
        Self {
            tags: Vec::new(),
            statuses: None,
        }
    }

    pub fn active() -> Self {
        Self {
            tags: Vec::new(),
            statuses: Some(vec![DecisionStatus::Active]),
        }
    }

    pub fn with_tags(mut self, tags: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.tags = tags.into_iter().map(Into::into).collect();
        self
    }

    /// Whether `decision` passes this filter: any listed tag (an empty list
    /// matches every tag, untagged included) and, when restricted, a listed
    /// status. Tags must already be normalized; [`DecisionStore::list`]
    /// normalizes before matching.
    pub fn matches(&self, decision: &Decision) -> bool {
        let status_ok = self
            .statuses
            .as_ref()
            .is_none_or(|statuses| statuses.contains(&decision.status));
        let tag_ok =
            self.tags.is_empty() || decision.tags.iter().any(|tag| self.tags.contains(tag));
        status_ok && tag_ok
    }
}

#[derive(Debug, Clone)]
pub struct DecisionStore {
    board: PathBuf,
    dir: PathBuf,
}

impl DecisionStore {
    /// `board` is the data root: the directory that contains `.kanban/`.
    pub fn new(board: impl AsRef<Path>) -> Self {
        let board = board.as_ref().to_path_buf();
        let dir = board.join(".kanban").join(DIR_NAME);
        Self { board, dir }
    }

    pub fn board(&self) -> &Path {
        &self.board
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Board lock (`.kanban/.lock`). Reentrant. Mutations hold it through the
    /// file write and the index rebuild.
    pub fn lock(&self) -> Result<BoardGuard> {
        Storage::new(&self.board).lock()
    }

    /// Next display id. Only reserved while the caller holds [`Self::lock`]
    /// through the write; [`Self::create`] does that.
    pub fn allocate_id(&self) -> Result<String> {
        let _guard = self.lock()?;
        self.allocate_id_locked()
    }

    pub fn create(&self, new: NewDecision) -> Result<Decision> {
        let _guard = self.lock()?;
        let id = self.allocate_id_locked()?;
        self.insert_locked(new, id)
    }

    /// Local create of a caller-chosen id. Stamps `created_at`/`updated_at`.
    /// Not for sync apply — that must preserve replicated timestamps.
    pub fn create_with_id(&self, new: NewDecision, id: impl Into<String>) -> Result<Decision> {
        let _guard = self.lock()?;
        self.insert_locked(new, id.into())
    }

    /// Load by display id. A retired id that no longer has a file resolves
    /// through [`crate::core::sync::resolve_decision_alias`].
    pub fn get(&self, id: &str) -> Result<Option<Decision>> {
        require_id(id)?;
        if let Some(decision) = self.load_id(id)? {
            return Ok(Some(decision));
        }
        match crate::core::sync::resolve_decision_alias(&self.board, id)? {
            Some(current) if current != id => {
                require_id(&current)?;
                self.load_id(&current)
            }
            _ => Ok(None),
        }
    }

    /// Live file wins. Otherwise a sync alias. Otherwise `id` unchanged.
    pub fn resolve_alias(&self, id: &str) -> Result<String> {
        require_id(id)?;
        let Some(current) = crate::core::sync::resolve_decision_alias(&self.board, id)? else {
            return Ok(id.to_owned());
        };
        require_id(&current)?;
        if current != id && !self.exists(id) {
            Ok(current)
        } else {
            Ok(id.to_owned())
        }
    }

    /// Numeric id order, not directory order.
    pub fn list(&self, filter: &DecisionFilter) -> Result<Vec<Decision>> {
        let tags = normalize_tags(&filter.tags)?;
        let filter = DecisionFilter {
            tags,
            ..filter.clone()
        };
        let mut decisions = self.load_all()?;
        decisions.retain(|decision| filter.matches(decision));
        Ok(decisions)
    }

    /// Local edit of a caller-supplied whole record. Preserves `created_at`,
    /// stamps `updated_at`, replaces tags, rebuilds the index. Does not create
    /// a missing decision. Every caller-supplied field overwrites whatever is
    /// on disk, so call it only over a record that was verified fresh under
    /// the same lock — [`Self::update`] for anything read earlier.
    pub fn save(&self, decision: &Decision) -> Result<Decision> {
        let _guard = self.lock()?;
        self.save_locked(decision)
    }

    /// Partial edit of the latest record. Loads what is on disk and applies
    /// `apply` to it, all under one board lock, so two writers editing
    /// disjoint fields cannot lose each other's changes. With `expected`, the
    /// caller's snapshot of the record as last read must still match the live
    /// record exactly: an intervening write, a sync rename, or a deletion is
    /// refused and nothing is written.
    pub fn update<F>(&self, id: &str, expected: Option<&Decision>, apply: F) -> Result<Decision>
    where
        F: FnOnce(&mut Decision) -> Result<()>,
    {
        let _guard = self.lock()?;
        let id = self.canonical_locked(id)?;
        let mut latest = self
            .load_id(&id)?
            .ok_or_else(|| KanbanError::Invalid(format!("decision not found: {id}")))?;
        if let Some(expected) = expected
            && !same_record(&latest, expected)
        {
            return Err(KanbanError::Invalid(format!(
                "{CHANGED_ELSEWHERE}; edit refused to keep the newer changes"
            )));
        }
        apply(&mut latest)?;
        self.save_locked(&latest)
    }

    fn save_locked(&self, decision: &Decision) -> Result<Decision> {
        let id = self.canonical_locked(&decision.id)?;
        let existing = self
            .load_id(&id)?
            .ok_or_else(|| KanbanError::Invalid(format!("decision not found: {id}")))?;
        let mut next = decision.clone();
        next.id = id;
        next.created_at = existing.created_at;
        next.updated_at = timefmt::now();
        prepare(&mut next)?;
        self.write_file(&next)?;
        self.write_index_locked()?;
        Ok(next)
    }

    /// Remove the file. `capture(None)` runs first so a synced board tombstones
    /// the decision instead of only unlinking it. Confirmation is the caller's.
    pub fn delete(&self, id: &str) -> Result<bool> {
        let _guard = self.lock()?;
        let id = self.canonical_locked(id)?;
        self.remove_locked(&id)
    }

    /// [`Self::delete`] for a record the user is looking at: `expected` is the
    /// snapshot as last read, and under the lock the live record must still
    /// be that record. A sync collision that moved the rule to another id is
    /// followed (the id is ignored in the comparison), but a different record
    /// now under the id — the winner of such a collision, a delete and
    /// recreate — or an edit landed since is not deleted: nothing is written
    /// and the refusal is [`CHANGED_ELSEWHERE`]. A missing record is
    /// `Ok(false)`.
    pub fn delete_if_unchanged(&self, id: &str, expected: &Decision) -> Result<bool> {
        let _guard = self.lock()?;
        let id = self.canonical_locked(id)?;
        if !self.file_path(&id).is_file() {
            return Ok(false);
        }
        let latest = self
            .load_id(&id)?
            .ok_or_else(|| KanbanError::Invalid(format!("decision not found: {id}")))?;
        if !same_record(&latest, expected) {
            return Err(KanbanError::Invalid(format!(
                "{CHANGED_ELSEWHERE}; delete refused to keep the newer changes"
            )));
        }
        self.remove_locked(&id)
    }

    fn remove_locked(&self, id: &str) -> Result<bool> {
        let path = self.file_path(id);
        if !path.is_file() {
            return Ok(false);
        }
        if !crate::core::sync::capture(&path, None)? {
            fs::remove_file(&path)?;
        }
        self.write_index_locked()?;
        Ok(true)
    }

    pub fn exists(&self, id: &str) -> bool {
        is_id(id) && self.file_path(id).is_file()
    }

    pub fn tags(&self) -> Result<BTreeMap<String, String>> {
        self.read_tags()
    }

    /// Record what a tag is for. Empty `purpose` is stored. Does not touch
    /// decision timestamps.
    pub fn set_tag_purpose(&self, tag: &str, purpose: &str) -> Result<()> {
        let _guard = self.lock()?;
        let tag = require_tag(tag)?;
        let mut tags = self.read_tags()?;
        tags.insert(tag, purpose.trim().to_string());
        self.ensure_dir()?;
        self.write_tags(&tags)?;
        self.write_index_locked()?;
        Ok(())
    }

    /// Forget a tag's purpose. Missing tag is a no-op (`false`). Does not
    /// touch decision timestamps.
    pub fn remove_tag_purpose(&self, tag: &str) -> Result<bool> {
        let _guard = self.lock()?;
        let tag = require_tag(tag)?;
        let mut tags = self.read_tags()?;
        if tags.remove(&tag).is_none() {
            return Ok(false);
        }
        self.write_tags(&tags)?;
        self.write_index_locked()?;
        Ok(true)
    }

    /// Navigator text. Does not create the directory; an empty board is readable.
    pub fn index_text(&self) -> Result<String> {
        let (decisions, unreadable) = self.scan()?;
        Ok(render_index(&self.read_tags()?, &decisions, &unreadable))
    }

    /// Rewrite `INDEX.md` when the decisions directory already exists.
    /// A missing directory is left missing, and the board lock is not taken,
    /// so a board that has never stored a decision does not grow a `.kanban/`.
    pub fn rebuild(&self) -> Result<()> {
        if !self.dir.is_dir() {
            return Ok(());
        }
        let _guard = self.lock()?;
        self.write_index_locked()
    }

    fn allocate_id_locked(&self) -> Result<String> {
        // Separate counter from tasks. Unsynced / unrecognized boards return 0.
        let historical = crate::core::sync::decision_historical_max(&Storage::new(&self.board))?;
        let next = self
            .max_live()?
            .max(historical)
            .checked_add(1)
            .ok_or_else(|| KanbanError::Invalid("decision IDs exhausted".into()))?;
        Ok(format_id(next))
    }

    fn insert_locked(&self, new: NewDecision, id: String) -> Result<Decision> {
        require_id(&id)?;
        if self.file_path(&id).is_file() {
            return Err(KanbanError::Invalid(format!(
                "decision id already exists: {id}"
            )));
        }
        let now = timefmt::now();
        let mut decision = Decision {
            id,
            title: new.title,
            summary: new.summary,
            reason: new.reason,
            status: new.status,
            tags: new.tags,
            created_at: now,
            updated_at: now,
            body: new.body,
        };
        prepare(&mut decision)?;
        self.ensure_dir()?;
        self.write_file(&decision)?;
        self.write_index_locked()?;
        Ok(decision)
    }

    fn canonical_locked(&self, id: &str) -> Result<String> {
        // Same rule as `resolve_alias`, but the caller already holds the lock.
        self.resolve_alias(id)
    }

    fn max_live(&self) -> Result<u64> {
        let mut max = 0;
        for path in self.decision_files()? {
            if let Some(n) = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .and_then(number)
            {
                max = max.max(n);
            }
        }
        Ok(max)
    }

    fn load_all(&self) -> Result<Vec<Decision>> {
        self.scan().map(|(decisions, _)| decisions)
    }

    /// Every readable decision in numeric id order, plus the files that are
    /// not (file name, reason). Like task enumeration, one malformed file is
    /// isolated instead of failing the whole board: the valid rules, the
    /// navigator and sync stay usable. Only a parse failure is isolated; an
    /// I/O error still propagates. Nothing here rewrites the bad file, and a
    /// create never takes its number (`max_live` counts file names).
    fn scan(&self) -> Result<(Vec<Decision>, Unreadable)> {
        let mut decisions = Vec::new();
        let mut unreadable = Vec::new();
        for path in self.decision_files()? {
            match self.read_decision(&path) {
                Ok(decision) => decisions.push(decision),
                Err(err @ (KanbanError::Invalid(_) | KanbanError::Yaml(_))) => {
                    let name = path.file_name().map_or_else(
                        || path.display().to_string(),
                        |name| name.to_string_lossy().into_owned(),
                    );
                    unreadable.push((name, err.to_string()));
                }
                Err(err) => return Err(err),
            }
        }
        decisions.sort_by_key(|decision| number(&decision.id).unwrap_or(0));
        Ok((decisions, unreadable))
    }

    fn load_id(&self, id: &str) -> Result<Option<Decision>> {
        let path = self.file_path(id);
        if !path.is_file() {
            return Ok(None);
        }
        self.read_decision(&path).map(Some)
    }

    fn read_decision(&self, path: &Path) -> Result<Decision> {
        let text = fs::read_to_string(path)?;
        let decision = parse(&text)?;
        let stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("");
        if decision.id != stem {
            return Err(KanbanError::Invalid(format!(
                "decision id {} does not match filename {}",
                decision.id, stem
            )));
        }
        Ok(decision)
    }

    fn decision_files(&self) -> Result<Vec<PathBuf>> {
        if !self.dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut paths = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let path = entry?.path();
            if is_decision_file(&path) {
                paths.push(path);
            }
        }
        paths.sort();
        Ok(paths)
    }

    fn file_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.md"))
    }

    fn tags_path(&self) -> PathBuf {
        self.dir.join(TAGS_FILE)
    }

    fn ensure_dir(&self) -> Result<()> {
        fs::create_dir_all(&self.dir)?;
        Ok(())
    }

    fn write_file(&self, decision: &Decision) -> Result<()> {
        self.ensure_dir()?;
        storage::atomic_write_text(&self.file_path(&decision.id), &render(decision)?)
    }

    fn read_tags(&self) -> Result<BTreeMap<String, String>> {
        let path = self.tags_path();
        if !path.is_file() {
            return Ok(BTreeMap::new());
        }
        let text = fs::read_to_string(path)?;
        if text.trim().is_empty() {
            return Ok(BTreeMap::new());
        }
        let map: Option<BTreeMap<String, String>> = serde_yaml_ng::from_str(&text)?;
        Ok(map.unwrap_or_default())
    }

    fn write_tags(&self, tags: &BTreeMap<String, String>) -> Result<()> {
        let mut text = serde_yaml_ng::to_string(tags)?;
        if !text.ends_with('\n') {
            text.push('\n');
        }
        storage::atomic_write_text(&self.tags_path(), &text)
    }

    fn write_index_locked(&self) -> Result<()> {
        if !self.dir.is_dir() {
            return Ok(());
        }
        let (decisions, unreadable) = self.scan()?;
        let text = render_index(&self.read_tags()?, &decisions, &unreadable);
        // Raw write: INDEX.md is derived. `target()` must not capture it, and
        // a raw write keeps a mistaken match from journaling the navigator.
        storage::atomic_write_text_raw(&self.dir.join(INDEX_FILE), &text)
    }
}

/// Rewrite `INDEX.md` for `board` (the data root). Missing decisions directory
/// is a no-op so a board that has never stored a decision stays untouched.
/// Sync apply calls this after projecting decision files; it does not stamp
/// `updated_at`.
pub fn rebuild_index(board: &Path) -> Result<()> {
    DecisionStore::new(board).rebuild()
}

pub fn number(id: &str) -> Option<u64> {
    let digits = id.strip_prefix(ID_PREFIX)?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

pub fn is_id(id: &str) -> bool {
    number(id).is_some()
}

pub fn format_id(n: u64) -> String {
    format!("{ID_PREFIX}{n:03}")
}

pub fn parse(content: &str) -> Result<Decision> {
    let (front, body) = storage::split_task_file(content)
        .ok_or_else(|| KanbanError::Invalid("invalid decision file".into()))?;
    let mut decision: Decision = serde_yaml_ng::from_str(front)?;
    if !is_id(&decision.id) {
        return Err(KanbanError::Invalid(format!(
            "invalid decision id: {}",
            decision.id
        )));
    }
    decision.body = body.trim().to_string();
    Ok(decision)
}

/// Whether `DecisionStore::read_decision` would accept `content` for a file
/// whose stem is `file_id`: the rule parses and its id is the file's own.
/// Sync capture mirrors the store, so a rule file this rejects is invisible
/// to the journal, as it is to `decision list` and the navigator.
pub fn readable(content: &str, file_id: &str) -> bool {
    matches!(parse(content), Ok(decision) if decision.id == file_id)
}

pub fn render(decision: &Decision) -> Result<String> {
    let front = timefmt::quote_yaml_timestamp_fields(
        &serde_yaml_ng::to_string(decision)?,
        &["created_at", "updated_at"],
    );
    Ok(format!("---\n{front}---\n{}\n", decision.body.trim()))
}

fn require_id(id: &str) -> Result<()> {
    if is_id(id) {
        Ok(())
    } else {
        Err(KanbanError::Invalid(format!("invalid decision id: {id}")))
    }
}

fn require_tag(tag: &str) -> Result<String> {
    match normalize_one(tag)? {
        Some(tag) => Ok(tag),
        None => Err(KanbanError::Invalid("decision tag is empty".into())),
    }
}

/// Strict check for the sync boundary: an incoming tag field must already be
/// normalized (trimming it must not change it), non-empty, and free of control
/// characters and path separators. [`normalize_one`] is the lenient writer
/// side; this is the refuse-at-the-door reader side.
pub fn is_normalized_tag(tag: &str) -> bool {
    !tag.is_empty()
        && tag.trim() == tag
        && !tag.chars().any(|c| c.is_control() || c == '/' || c == '\\')
}

fn prepare(decision: &mut Decision) -> Result<()> {
    decision.title = decision.title.trim().to_string();
    decision.summary = decision.summary.trim().to_string();
    decision.reason = decision.reason.trim().to_string();
    decision.body = decision.body.trim().to_string();
    if decision.title.is_empty() || decision.title.chars().any(|c| c == '\n' || c == '\r') {
        return Err(KanbanError::Invalid(
            "decision title must be a single non-empty line".into(),
        ));
    }
    decision.tags = normalize_tags(&decision.tags)?;
    Ok(())
}

fn normalize_tags(tags: &[String]) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for tag in tags {
        let Some(tag) = normalize_one(tag)? else {
            continue;
        };
        if seen.insert(tag.clone()) {
            out.push(tag);
        }
    }
    Ok(out)
}

fn normalize_one(tag: &str) -> Result<Option<String>> {
    let tag = tag.trim();
    if tag.is_empty() {
        return Ok(None);
    }
    if tag.chars().any(|c| c.is_control() || c == '/' || c == '\\') {
        return Err(KanbanError::Invalid(format!("invalid decision tag: {tag}")));
    }
    Ok(Some(tag.to_string()))
}

/// A decision file that does not parse: its name and the reason.
type Unreadable = Vec<(String, String)>;

/// Whether two records are the same rule as last read. The display id is
/// not compared: a sync collision renumbering moves a rule to another id
/// without changing anything else, and that is still the record the caller
/// saw.
fn same_record(a: &Decision, b: &Decision) -> bool {
    a.title == b.title
        && a.summary == b.summary
        && a.body == b.body
        && a.reason == b.reason
        && a.status == b.status
        && a.tags == b.tags
        && a.created_at == b.created_at
        && a.updated_at == b.updated_at
}

fn is_decision_file(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    path.file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_suffix(".md"))
        .is_some_and(is_id)
}

fn render_index(
    purposes: &BTreeMap<String, String>,
    decisions: &[Decision],
    unreadable: &[(String, String)],
) -> String {
    let mut tags = BTreeSet::new();
    let mut untagged: Vec<&Decision> = decisions
        .iter()
        .filter(|decision| decision.tags.is_empty())
        .collect();
    for tag in purposes.keys() {
        tags.insert(tag.clone());
    }
    for decision in decisions {
        for tag in &decision.tags {
            tags.insert(tag.clone());
        }
    }
    untagged.sort_by_key(|decision| number(&decision.id).unwrap_or(0));

    let mut out = String::from("# Decisions\n\nFollow active decisions only.\n");
    if tags.is_empty() {
        out.push_str("\nNo decision tags yet.\n");
    } else {
        out.push('\n');
        for tag in &tags {
            let purpose = purposes
                .get(tag)
                .map(|text| text.split_whitespace().collect::<Vec<_>>().join(" "))
                .unwrap_or_default();
            if purpose.is_empty() {
                out.push_str(&format!("- {tag} —\n"));
            } else {
                out.push_str(&format!("- {tag} — {purpose}\n"));
            }
        }
    }
    if !untagged.is_empty() {
        out.push('\n');
        out.push_str("Untagged (inspect these even when no tag matches):\n");
        for decision in &untagged {
            let summary = decision
                .summary
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            if summary.is_empty() {
                out.push_str(&format!("- {} — {}\n", decision.id, decision.title));
            } else {
                out.push_str(&format!(
                    "- {} — {} — {summary}\n",
                    decision.id, decision.title
                ));
            }
        }
    }
    if !unreadable.is_empty() {
        out.push('\n');
        out.push_str("Unreadable (skipped everywhere; fix or remove by hand):\n");
        for (name, reason) in unreadable {
            out.push_str(&format!("- {name} — {reason}\n"));
        }
    }
    out
}
