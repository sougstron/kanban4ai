//! Periodic projection of field state and commutative per-entity lifecycle,
//! sharded by task under `meta/projection/`. Deleting the directory rebuilds
//! both by replaying the segments.
use std::collections::{BTreeSet, HashMap};
use std::fs::{self, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use super::format::{JournalLimits, STORE_FORMAT};
use super::*;
use crate::core::storage::{durable_now, sync_dir, sync_file};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claim {
    pub hlc: Hlc,
    pub id: String,
}

/// Creation, display-id claim and tombstone/restore clocks. Every field is a
/// min or a max, so delivery order does not matter.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lifecycle {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<Hlc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim: Option<Claim>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted: Option<Hlc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restored: Option<Hlc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Through {
    seq: u64,
    #[serde(default)]
    segment: String,
    #[serde(default)]
    offset: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct PruneMeta {
    #[serde(default)]
    pub stable: VersionVector,
    #[serde(default)]
    pub candidate: VersionVector,
    #[serde(default)]
    pub required: BTreeMap<String, u64>,
    #[serde(default)]
    pub frontier: BTreeMap<String, Hlc>,
}

/// Format 2 single-file projection, read once and then split into shards.
#[derive(Debug, Clone, Default, Deserialize)]
struct LegacyProjection {
    #[serde(default)]
    through: BTreeMap<String, Through>,
    #[serde(default)]
    fields: BTreeMap<String, FieldState>,
    #[serde(default)]
    lifecycle: BTreeMap<String, Lifecycle>,
    #[serde(default)]
    compacted: VersionVector,
    #[serde(default)]
    prune: PruneMeta,
}

/// Commit point of a checkpoint. Every shard holds all operations on its
/// keys up to `through`; a shard may be newer after a crash, and replaying
/// later operations onto it is idempotent.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Head {
    #[serde(default = "super::format::snapshot_format_v1")]
    format: u32,
    #[serde(default)]
    through: BTreeMap<String, Through>,
    #[serde(default)]
    compacted: VersionVector,
    #[serde(default)]
    prune: PruneMeta,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Shard {
    #[serde(default)]
    fields: BTreeMap<String, FieldState>,
    #[serde(default)]
    lifecycle: BTreeMap<String, Lifecycle>,
}

/// Where a key is checkpointed: one file per task (its fields, run, thread
/// and messages), everything else in `misc.json`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum ShardId {
    Misc,
    Task(String, String),
}

fn task_scoped(entity: &str) -> bool {
    matches!(entity, "task" | "run" | "thread")
}

/// Shard of a stored key. A message follows its `task_id`; a message whose
/// creation has not arrived yet stays in `misc` until it does.
fn shard_of(state: &JournalState, k: &str) -> ShardId {
    let Ok((project, entity, id)) = serde_json::from_str::<(String, String, String)>(k) else {
        return ShardId::Misc;
    };
    let entity = if matches!(entity.as_str(), "tombstone" | "restore") {
        match state
            .fields
            .get(k)
            .and_then(|f| f.values.get("entity"))
            .and_then(Value::as_str)
        {
            Some(real) => real.to_owned(),
            None => return ShardId::Misc,
        }
    } else {
        entity
    };
    if task_scoped(&entity) {
        return ShardId::Task(project, id);
    }
    if entity == "message"
        && let Some(task) = state
            .fields
            .get(&key(&project, "message", &id))
            .and_then(|f| f.values.get("task_id"))
            .and_then(Value::as_str)
    {
        return ShardId::Task(project, task.to_owned());
    }
    ShardId::Misc
}

/// Task shard an operation provably belongs to, from the operation alone.
/// `None` means it may touch any loaded shard and is always replayed.
fn op_task(op: &Operation) -> Option<(&str, &str)> {
    let entity = real_entity(op);
    if task_scoped(entity) {
        return Some((op.project.as_str(), op.id.as_str()));
    }
    if op.entity == "message" {
        return Some((op.project.as_str(), op.set.get("task_id")?.as_str()?));
    }
    None
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct Uids {
    #[serde(default)]
    pub project_uids: BTreeMap<String, String>,
    #[serde(default)]
    pub message_uids: BTreeMap<String, String>,
    #[serde(default)]
    pub task_uids: BTreeMap<String, String>,
    #[serde(default)]
    pub task_aliases: BTreeMap<String, String>,
    #[serde(default)]
    pub decision_uids: BTreeMap<String, String>,
    #[serde(default)]
    pub decision_aliases: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct MapDelta {
    #[serde(default)]
    pub set: BTreeMap<String, String>,
    #[serde(default)]
    pub remove: Vec<String>,
}

impl MapDelta {
    pub(super) fn is_empty(&self) -> bool {
        self.set.is_empty() && self.remove.is_empty()
    }

    pub(super) fn apply(&self, map: &mut BTreeMap<String, String>) {
        for (k, v) in &self.set {
            map.insert(k.clone(), v.clone());
        }
        for k in &self.remove {
            map.remove(k);
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct UidsDelta {
    #[serde(default)]
    pub project: MapDelta,
    #[serde(default)]
    pub message: MapDelta,
    #[serde(default)]
    pub task: MapDelta,
    #[serde(default)]
    pub alias: MapDelta,
    #[serde(default)]
    pub decision: MapDelta,
    #[serde(default)]
    pub decision_alias: MapDelta,
}

impl UidsDelta {
    pub(super) fn is_empty(&self) -> bool {
        self.project.is_empty()
            && self.message.is_empty()
            && self.task.is_empty()
            && self.alias.is_empty()
            && self.decision.is_empty()
            && self.decision_alias.is_empty()
    }

    pub(super) fn apply(&self, uids: &mut Uids) {
        self.project.apply(&mut uids.project_uids);
        self.message.apply(&mut uids.message_uids);
        self.task.apply(&mut uids.task_uids);
        self.alias.apply(&mut uids.task_aliases);
        self.decision.apply(&mut uids.decision_uids);
        self.decision_alias.apply(&mut uids.decision_aliases);
    }
}

pub(super) fn delta(
    before: &BTreeMap<String, String>,
    after: &BTreeMap<String, String>,
) -> MapDelta {
    // One merge walk over both sorted maps; this runs on every captured write.
    let mut out = MapDelta::default();
    let (mut b, mut a) = (before.iter().peekable(), after.iter().peekable());
    loop {
        match (b.peek(), a.peek()) {
            (None, None) => break,
            (Some((bk, _)), Some((ak, _))) if bk < ak => {
                out.remove.push((*bk).clone());
                b.next();
            }
            (Some((bk, bv)), Some((ak, av))) if bk == ak => {
                if bv != av {
                    out.set.insert((*ak).clone(), (*av).clone());
                }
                b.next();
                a.next();
            }
            (_, Some((ak, av))) => {
                out.set.insert((*ak).clone(), (*av).clone());
                a.next();
            }
            (Some((bk, _)), None) => {
                out.remove.push((*bk).clone());
                b.next();
            }
        }
    }
    out
}

pub(super) fn uids_of(state: &JournalState) -> Uids {
    Uids {
        project_uids: state.project_uids.clone(),
        message_uids: state.message_uids.clone(),
        task_uids: state.task_uids.clone(),
        task_aliases: state.task_aliases.clone(),
        decision_uids: state.decision_uids.clone(),
        decision_aliases: state.decision_aliases.clone(),
    }
}

pub(super) fn uids_delta(before: &Uids, after: &JournalState) -> UidsDelta {
    UidsDelta {
        project: delta(&before.project_uids, &after.project_uids),
        message: delta(&before.message_uids, &after.message_uids),
        task: delta(&before.task_uids, &after.task_uids),
        alias: delta(&before.task_aliases, &after.task_aliases),
        decision: delta(&before.decision_uids, &after.decision_uids),
        decision_alias: delta(&before.decision_aliases, &after.decision_aliases),
    }
}

/// Whether `state` still carries exactly the uid tables of `uids`.
pub(super) fn same_uids(uids: &Uids, state: &JournalState) -> bool {
    uids.project_uids == state.project_uids
        && uids.message_uids == state.message_uids
        && uids.task_uids == state.task_uids
        && uids.task_aliases == state.task_aliases
        && uids.decision_uids == state.decision_uids
        && uids.decision_aliases == state.decision_aliases
}

/// `Uids` borrowed from a state, so saving them does not clone the tables.
#[derive(Serialize)]
struct UidsRef<'a> {
    project_uids: &'a BTreeMap<String, String>,
    message_uids: &'a BTreeMap<String, String>,
    task_uids: &'a BTreeMap<String, String>,
    task_aliases: &'a BTreeMap<String, String>,
    decision_uids: &'a BTreeMap<String, String>,
    decision_aliases: &'a BTreeMap<String, String>,
}

fn apply_uids(state: &mut JournalState, uids: Uids) {
    state.project_uids = uids.project_uids;
    state.message_uids = uids.message_uids;
    state.task_uids = uids.task_uids;
    state.task_aliases = uids.task_aliases;
    state.decision_uids = uids.decision_uids;
    state.decision_aliases = uids.decision_aliases;
}

pub(super) fn real_entity(op: &Operation) -> &str {
    if matches!(op.entity.as_str(), "tombstone" | "restore") {
        op.set
            .get("entity")
            .and_then(Value::as_str)
            .unwrap_or(op.entity.as_str())
    } else {
        op.entity.as_str()
    }
}

/// Field LWW plus lifecycle. The vector advances only on the next contiguous sequence.
pub(crate) fn apply_meta(state: &mut JournalState, op: &Operation) {
    let seq = sequence(op).expect("generated operation");
    let floor = state.vector.get(&op.hlc.2).copied().unwrap_or(0);
    if seq == floor + 1 {
        state.vector.insert(op.hlc.2.clone(), seq);
    }
    let fields = state
        .fields
        .entry(key(&op.project, &op.entity, &op.id))
        .or_default();
    for (field, value) in &op.set {
        if op.entity == "config" && op.project.is_empty() && field == "sync.relay_encrypt" {
            continue;
        }
        if fields.clocks.get(field).is_none_or(|clock| clock < &op.hlc) {
            fields.values.insert(field.clone(), value.clone());
            fields.clocks.insert(field.clone(), op.hlc.clone());
        }
    }
    let life = state
        .lifecycle
        .entry(key(&op.project, real_entity(op), &op.id))
        .or_default();
    match op.entity.as_str() {
        "tombstone" => {
            if life.deleted.as_ref().is_none_or(|d| &op.hlc > d) {
                life.deleted = Some(op.hlc.clone());
            }
        }
        "restore" => {
            if life.restored.as_ref().is_none_or(|d| &op.hlc > d) {
                life.restored = Some(op.hlc.clone());
            }
        }
        _ => {
            if life.created.as_ref().is_none_or(|c| &op.hlc < c) {
                life.created = Some(op.hlc.clone());
            }
        }
    }
    if op.entity == "task"
        && let Some(id) = op.set.get("id").and_then(Value::as_str)
        && super::ids::number(id).is_some()
        && life.claim.as_ref().is_none_or(|c| op.hlc < c.hlc)
    {
        life.claim = Some(Claim {
            hlc: op.hlc.clone(),
            id: id.to_owned(),
        });
    }
    if op.entity == "decision"
        && let Some(id) = op.set.get("id").and_then(Value::as_str)
        && crate::core::decision::number(id).is_some()
        && life.claim.as_ref().is_none_or(|c| op.hlc < c.hlc)
    {
        life.claim = Some(Claim {
            hlc: op.hlc.clone(),
            id: id.to_owned(),
        });
    }
}

fn legacy_path(sync: &Path) -> PathBuf {
    sync.join("meta/projection.json")
}

fn shards_dir(sync: &Path) -> PathBuf {
    sync.join("meta/projection")
}

pub(super) fn head_path(sync: &Path) -> PathBuf {
    shards_dir(sync).join("head.json")
}

fn shard_path(sync: &Path, shard: &ShardId) -> PathBuf {
    match shard {
        ShardId::Misc => shards_dir(sync).join("misc.json"),
        ShardId::Task(project, id) => {
            let name = drift::hash(key(project, "task", id).as_bytes());
            shards_dir(sync)
                .join("tasks")
                .join(format!("{}.json", &name[..32]))
        }
    }
}

/// Format 5 keeps the uid tables per project under `meta/uids/`:
/// `projects.json` maps board aliases to project UIDs and one file per project
/// holds its message, task and alias tables. A captured write touches one
/// project, while the single format 4 `meta/uids.json` (megabytes on a busy
/// store) was parsed, cloned and rewritten whole on every write.
pub(super) fn uids_dir(sync: &Path) -> PathBuf {
    sync.join("meta/uids")
}

/// The format 4 uid file. Snapshots still carry it, and while it exists it is
/// the authority: the next save splits it (`split_uids`).
pub(super) fn legacy_uids_path(sync: &Path) -> PathBuf {
    sync.join("meta/uids.json")
}

fn uid_index_path(sync: &Path) -> PathBuf {
    uids_dir(sync).join("projects.json")
}

/// One project's table file. Hashed: a legacy board's project UID is its
/// alias, which need not make a safe file name.
fn project_uids_path(sync: &Path, project: &str) -> PathBuf {
    let name = drift::hash(project.as_bytes());
    uids_dir(sync).join(format!("{}.json", &name[..32]))
}

fn since_path(sync: &Path) -> PathBuf {
    sync.join("meta/since.json")
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match fs::read(path) {
        Ok(bytes) if bytes.iter().all(u8::is_ascii_whitespace) => Ok(None),
        Ok(bytes) => Ok(Some(
            serde_json::from_slice(&bytes).map_err(|e| invalid(&e.to_string()))?,
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// The compacted frontier without loading or cloning the whole projection:
/// the warm state when it is current, else the checkpoint head it came from.
pub(super) fn compacted(sync: &Path) -> Result<VersionVector> {
    if let Some(parent) = sync.parent()
        && let Some(token) = segments::change_token(parent)
        && let Some(slot) = state_cache().get(sync)
        && slot.token == token
    {
        return Ok(slot.state.compacted.clone());
    }
    if let Some(head) = read_head(sync)? {
        return Ok(head.compacted);
    }
    Ok(shared_state(sync)?.0.compacted.clone())
}

/// Highest contiguous sequence per node, without loading the projection.
pub(super) fn vector(sync: &Path) -> Result<VersionVector> {
    if let Some((state, _)) = warm(sync) {
        return Ok(state.vector.clone());
    }
    segments::heads(sync, &compacted(sync)?)
}

fn read_head(sync: &Path) -> Result<Option<Head>> {
    read_json(&head_path(sync))
}

fn merge_shard(state: &mut JournalState, shard: Shard) {
    for (k, incoming) in shard.fields {
        let Some(current) = state.fields.get_mut(&k) else {
            state.fields.insert(k, incoming);
            continue;
        };
        for (field, clock) in incoming.clocks {
            if current.clocks.get(&field).is_none_or(|c| c < &clock) {
                if let Some(value) = incoming.values.get(&field) {
                    current.values.insert(field.clone(), value.clone());
                }
                current.clocks.insert(field, clock);
            }
        }
    }
    for (k, incoming) in shard.lifecycle {
        let life = state.lifecycle.entry(k).or_default();
        let earlier = |a: &Option<Hlc>, b: Option<Hlc>| match (a, b) {
            (Some(a), Some(b)) => Some(a.clone().min(b)),
            (a, b) => a.clone().or(b),
        };
        let later = |a: &Option<Hlc>, b: Option<Hlc>| match (a, b) {
            (Some(a), Some(b)) => Some(a.clone().max(b)),
            (a, b) => a.clone().or(b),
        };
        life.created = earlier(&life.created, incoming.created);
        life.deleted = later(&life.deleted, incoming.deleted);
        life.restored = later(&life.restored, incoming.restored);
        if let Some(claim) = incoming.claim
            && life.claim.as_ref().is_none_or(|c| claim.hlc < c.hlc)
        {
            life.claim = Some(claim);
        }
    }
}

/// Checkpointed state, either every shard or `misc` plus the given tasks.
/// Without a sharded head, a format 2 `projection.json` is read whole.
fn read_checkpoint(sync: &Path, tasks: Option<&BTreeSet<ShardId>>) -> Result<(JournalState, Head)> {
    let mut state = JournalState::default();
    let Some(head) = read_head(sync)? else {
        let legacy: LegacyProjection = read_json(&legacy_path(sync))?.unwrap_or_default();
        state.fields = legacy.fields;
        state.lifecycle = legacy.lifecycle;
        let head = Head {
            format: STORE_FORMAT,
            through: legacy.through,
            compacted: legacy.compacted,
            prune: legacy.prune,
        };
        return Ok((state, head));
    };
    let mut files = vec![shard_path(sync, &ShardId::Misc)];
    match tasks {
        Some(tasks) => files.extend(tasks.iter().map(|shard| shard_path(sync, shard))),
        None => match fs::read_dir(shards_dir(sync).join("tasks")) {
            Ok(entries) => {
                for entry in entries {
                    let path = entry?.path();
                    if path.extension().is_some_and(|e| e == "json") {
                        files.push(path);
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        },
    }
    for path in files {
        if let Some(shard) = read_json::<Shard>(&path)? {
            merge_shard(&mut state, shard);
        }
    }
    Ok((state, head))
}

/// Operations after the checkpoint frontier, contiguous and ahead.
fn unprojected(sync: &Path, head: &Head) -> Result<Vec<Operation>> {
    let mut nodes = segments::node_names(sync)?;
    nodes.extend(head.through.keys().cloned());
    nodes.sort();
    nodes.dedup();
    let mut ops = Vec::new();
    for node in &nodes {
        let through = head.through.get(node).map(|t| t.seq).unwrap_or(0);
        ops.extend(segments::read_after(sync, node, through)?);
        ops.extend(segments::read_ahead(sync, node)?);
    }
    Ok(ops)
}

/// Picks one of the five per-project tables.
type Table = fn(&mut ProjectUids) -> &mut BTreeMap<String, String>;

/// One project's part of the message, task, alias and decision tables.
#[derive(Default, Serialize, Deserialize)]
struct ProjectUids {
    #[serde(default)]
    message_uids: BTreeMap<String, String>,
    #[serde(default)]
    task_uids: BTreeMap<String, String>,
    #[serde(default)]
    task_aliases: BTreeMap<String, String>,
    #[serde(default)]
    decision_uids: BTreeMap<String, String>,
    #[serde(default)]
    decision_aliases: BTreeMap<String, String>,
}

impl ProjectUids {
    fn is_empty(&self) -> bool {
        self.message_uids.is_empty()
            && self.task_uids.is_empty()
            && self.task_aliases.is_empty()
            && self.decision_uids.is_empty()
            && self.decision_aliases.is_empty()
    }

    fn merge_into(self, uids: &mut Uids) {
        uids.message_uids.extend(self.message_uids);
        uids.task_uids.extend(self.task_uids);
        uids.task_aliases.extend(self.task_aliases);
        uids.decision_uids.extend(self.decision_uids);
        uids.decision_aliases.extend(self.decision_aliases);
    }
}

/// The project UID a table key belongs to; every key starts with it.
fn key_project(k: &str) -> String {
    serde_json::from_str::<(String, String, String)>(k)
        .map(|(project, _, _)| project)
        .unwrap_or_default()
}

fn project_uid_files(sync: &Path) -> Result<Vec<PathBuf>> {
    let index = uid_index_path(sync);
    let mut files = Vec::new();
    match fs::read_dir(uids_dir(sync)) {
        Ok(entries) => {
            for entry in entries {
                let path = entry?.path();
                if path.extension().is_some_and(|e| e == "json") && path != index {
                    files.push(path);
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    Ok(files)
}

pub(super) fn load_uids(sync: &Path) -> Result<Uids> {
    let legacy = legacy_uids_path(sync);
    if legacy.exists() {
        return load(&legacy);
    }
    let mut uids = Uids {
        project_uids: load(&uid_index_path(sync))?,
        ..Uids::default()
    };
    for path in project_uid_files(sync)? {
        load::<ProjectUids>(&path)?.merge_into(&mut uids);
    }
    Ok(uids)
}

/// The project index plus one board's tables: all a write scoped to that
/// board reads or changes.
fn load_board_uids(sync: &Path, alias: &str) -> Result<Uids> {
    let legacy = legacy_uids_path(sync);
    if legacy.exists() {
        return load(&legacy);
    }
    let mut uids = Uids {
        project_uids: load(&uid_index_path(sync))?,
        ..Uids::default()
    };
    if let Some(project) = uids.project_uids.get(alias).cloned() {
        load::<ProjectUids>(&project_uids_path(sync, &project))?.merge_into(&mut uids);
    }
    Ok(uids)
}

/// Every table, from a caller holding the whole-store state.
pub(super) fn save_uids(sync: &Path, state: &JournalState) -> Result<()> {
    write_all_uids(
        sync,
        UidsRef {
            project_uids: &state.project_uids,
            message_uids: &state.message_uids,
            task_uids: &state.task_uids,
            task_aliases: &state.task_aliases,
            decision_uids: &state.decision_uids,
            decision_aliases: &state.decision_aliases,
        },
    )
}

pub(super) fn save_all_uids(sync: &Path, uids: &Uids) -> Result<()> {
    write_all_uids(
        sync,
        UidsRef {
            project_uids: &uids.project_uids,
            message_uids: &uids.message_uids,
            task_uids: &uids.task_uids,
            task_aliases: &uids.task_aliases,
            decision_uids: &uids.decision_uids,
            decision_aliases: &uids.decision_aliases,
        },
    )
}

/// Rewrite the files whose tables changed and drop those of vanished
/// projects. The index goes last and the format 4 file after it, so a crash
/// part way leaves the previous authority in place.
fn write_all_uids(sync: &Path, uids: UidsRef) -> Result<()> {
    let mut parts: BTreeMap<String, ProjectUids> = BTreeMap::new();
    let tables: [(_, Table); 5] = [
        (uids.message_uids, |p| &mut p.message_uids),
        (uids.task_uids, |p| &mut p.task_uids),
        (uids.task_aliases, |p| &mut p.task_aliases),
        (uids.decision_uids, |p| &mut p.decision_uids),
        (uids.decision_aliases, |p| &mut p.decision_aliases),
    ];
    for (source, table) in tables {
        for (k, v) in source {
            table(parts.entry(key_project(k)).or_default()).insert(k.clone(), v.clone());
        }
    }
    let dir = uids_dir(sync);
    fs::create_dir_all(&dir)?;
    let mut keep = BTreeSet::new();
    for (project, part) in &parts {
        let path = project_uids_path(sync, project);
        write_if_changed(&path, part)?;
        keep.insert(path);
    }
    for path in project_uid_files(sync)? {
        if !keep.contains(&path) {
            fs::remove_file(path)?;
        }
    }
    write_if_changed(&uid_index_path(sync), uids.project_uids)?;
    sync_dir(&dir)?;
    match fs::remove_file(legacy_uids_path(sync)) {
        Ok(()) => sync_dir(&sync.join("meta"))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

fn write_if_changed<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let text = serde_json::to_vec(value).map_err(|e| invalid(&e.to_string()))?;
    if fs::read(path).ok().as_deref() == Some(text.as_slice()) {
        return Ok(());
    }
    write_json_synced(path, value)
}

/// Move a format 4 `meta/uids.json` into the per-project layout.
pub(super) fn split_uids(sync: &Path) -> Result<()> {
    let legacy = legacy_uids_path(sync);
    if !legacy.exists() {
        return Ok(());
    }
    save_all_uids(sync, &load(&legacy)?)
}

/// Apply a write's uid delta to the files of the projects it touches. A
/// committed intent replays the same delta, and applying it twice is a no-op.
pub(super) fn save_uids_delta(sync: &Path, delta: &UidsDelta) -> Result<()> {
    if delta.is_empty() {
        return Ok(());
    }
    split_uids(sync)?;
    let mut parts: BTreeMap<String, ProjectUids> = BTreeMap::new();
    let tables: [(&MapDelta, Table); 5] = [
        (&delta.message, |p| &mut p.message_uids),
        (&delta.task, |p| &mut p.task_uids),
        (&delta.alias, |p| &mut p.task_aliases),
        (&delta.decision, |p| &mut p.decision_uids),
        (&delta.decision_alias, |p| &mut p.decision_aliases),
    ];
    for (changes, table) in tables {
        for (k, v) in &changes.set {
            table(project_part(&mut parts, sync, k)?).insert(k.clone(), v.clone());
        }
        for k in &changes.remove {
            table(project_part(&mut parts, sync, k)?).remove(k);
        }
    }
    let dir = uids_dir(sync);
    fs::create_dir_all(&dir)?;
    for (project, part) in &parts {
        let path = project_uids_path(sync, project);
        if !part.is_empty() {
            write_json_synced(&path, part)?;
            continue;
        }
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    if !delta.project.is_empty() {
        let mut index: BTreeMap<String, String> = load(&uid_index_path(sync))?;
        delta.project.apply(&mut index);
        write_json_synced(&uid_index_path(sync), &index)?;
    }
    sync_dir(&dir)?;
    Ok(())
}

fn project_part<'a>(
    parts: &'a mut BTreeMap<String, ProjectUids>,
    sync: &Path,
    k: &str,
) -> Result<&'a mut ProjectUids> {
    let project = key_project(k);
    if !parts.contains_key(&project) {
        let part = load(&project_uids_path(sync, &project))?;
        parts.insert(project.clone(), part);
    }
    Ok(parts.get_mut(&project).expect("loaded part"))
}

/// Stream a JSON value to a temp file in the destination directory, then rename.
pub(super) fn atomic_write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    write_json_synced(path, value)?;
    let parent = path.parent().ok_or_else(|| invalid("path has no parent"))?;
    sync_dir(parent)?;
    Ok(())
}

/// `atomic_write_json` without the directory fsync, for a batch that syncs
/// the directory once.
fn write_json_synced<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let parent = path.parent().ok_or_else(|| invalid("path has no parent"))?;
    fs::create_dir_all(parent)?;
    let mut tmp = tempfile::Builder::new()
        .prefix(".tmp_")
        .tempfile_in(parent)?;
    {
        let mut writer = BufWriter::new(tmp.as_file_mut());
        serde_json::to_writer(&mut writer, value).map_err(|e| invalid(&e.to_string()))?;
        writer.flush()?;
        sync_file(writer.get_ref())?;
    }
    tmp.persist(path).map_err(|e| KanbanError::Io(e.error))?;
    Ok(())
}

struct StateSlot {
    token: u64,
    state: Arc<JournalState>,
    prune: PruneMeta,
}

static STATE_CACHE: LazyLock<Mutex<HashMap<PathBuf, StateSlot>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn state_cache() -> std::sync::MutexGuard<'static, HashMap<PathBuf, StateSlot>> {
    STATE_CACHE.lock().unwrap_or_else(|err| err.into_inner())
}

pub(super) fn forget(sync: &Path) {
    state_cache().remove(sync);
}

pub(super) fn cached_prune(sync: &Path) -> Option<PruneMeta> {
    let parent = sync.parent()?;
    let token = segments::change_token(parent)?;
    let cache = state_cache();
    let slot = cache.get(sync)?;
    (slot.token == token).then(|| slot.prune.clone())
}

/// Bring a stale warm whole-store state up to date in place. Another
/// process's write (every agent CLI call) changes the token, and the TUI and
/// serve used to reread every task shard of the store under the sync lock
/// after each one. Replaying only the operations past the cached vector is the
/// same fold `load_state_disk` does on top of the checkpoint. Callers hold the
/// sync lock, so the files cannot move between the token and the replay.
fn catch_up(sync: &Path) {
    let Some(token) = sync.parent().and_then(segments::change_token) else {
        return;
    };
    let stale = {
        let mut cache = state_cache();
        match cache.get(sync) {
            Some(slot) if slot.token != token => cache.remove(sync),
            _ => None,
        }
    };
    let Some(slot) = stale else {
        return;
    };
    // Any failure leaves the cache empty, so the caller reads disk.
    if let Ok(Some((state, prune))) = replay_onto(sync, slot.state) {
        state_cache().insert(
            sync.to_path_buf(),
            StateSlot {
                token,
                state: Arc::new(state),
                prune,
            },
        );
    }
}

/// `state` plus the operations written after it. `None` when the store changed
/// in a way operations do not describe: a prune moved the compacted frontier,
/// or the projection is still a format 2 single file.
fn replay_onto(sync: &Path, state: Arc<JournalState>) -> Result<Option<(JournalState, PruneMeta)>> {
    let Some(head) = read_head(sync)? else {
        return Ok(None);
    };
    if head.compacted != state.compacted || legacy_path(sync).exists() {
        return Ok(None);
    }
    let mut state = Arc::unwrap_or_clone(state);
    apply_uids(&mut state, load_uids(sync)?);
    for node in segments::node_names(sync)? {
        let after = state.vector.get(&node).copied().unwrap_or(0);
        // Ahead operations are replayed again; applying one twice is a no-op.
        for op in segments::read_after(sync, &node, after)?
            .iter()
            .chain(&segments::read_ahead(sync, &node)?)
        {
            apply_meta(&mut state, op);
        }
    }
    state.vector = segments::heads(sync, &head.compacted)?;
    Ok(Some((state, head.prune)))
}

/// The warm whole-store state when it still matches the files.
fn warm(sync: &Path) -> Option<(Arc<JournalState>, PruneMeta)> {
    catch_up(sync);
    let token = segments::change_token(sync.parent()?)?;
    let cache = state_cache();
    let slot = cache.get(sync).filter(|slot| slot.token == token)?;
    Some((Arc::clone(&slot.state), slot.prune.clone()))
}

/// Remember a projection that already matches the files `change_token` watches.
/// Takes the state by value: a whole-store projection is large, and cloning it
/// on every write made a full drift scan quadratic.
pub(super) fn remember(sync: &Path, state: JournalState, prune: &PruneMeta) {
    remember_shared(sync, Arc::new(state), prune);
}

fn remember_shared(sync: &Path, state: Arc<JournalState>, prune: &PruneMeta) {
    if state.partial {
        return;
    }
    let Some(parent) = sync.parent() else {
        return;
    };
    let Some(token) = segments::change_token(parent) else {
        return;
    };
    let mut cache = state_cache();
    if cache.len() > 32 {
        cache.clear();
    }
    cache.insert(
        sync.to_path_buf(),
        StateSlot {
            token,
            state,
            prune: prune.clone(),
        },
    );
}

/// The whole-store state for reading. A warm state is shared, not copied:
/// the projection of a server store is hundreds of megabytes in memory, and
/// every request used to clone it.
pub(super) fn shared_state(sync: &Path) -> Result<(Arc<JournalState>, PruneMeta)> {
    if let Some(warm) = warm(sync) {
        return Ok(warm);
    }
    let (state, prune) = load_state_disk(sync)?;
    let state = Arc::new(state);
    remember_shared(sync, Arc::clone(&state), &prune);
    Ok((state, prune))
}

/// The whole-store state for a writer that hands it back through `remember`.
/// A warm state is moved out of the cache, and copied only while a reader
/// still holds it. A writer that bails out without remembering leaves the
/// cache empty, so the next load reads disk again.
pub(super) fn load_state(sync: &Path) -> Result<(JournalState, PruneMeta)> {
    catch_up(sync);
    if let Some(parent) = sync.parent()
        && let Some(token) = segments::change_token(parent)
    {
        let mut cache = state_cache();
        if cache.get(sync).is_some_and(|slot| slot.token == token) {
            let slot = cache.remove(sync).expect("cached slot");
            drop(cache);
            return Ok((Arc::unwrap_or_clone(slot.state), slot.prune));
        }
    }
    load_state_disk(sync)
}

/// A private copy of the whole-store state for a caller that changes it but
/// never remembers it. The warm state stays cached.
pub(super) fn owned_state(sync: &Path) -> Result<(JournalState, PruneMeta)> {
    let (state, prune) = shared_state(sync)?;
    Ok((Arc::unwrap_or_clone(state), prune))
}

fn load_state_disk(sync: &Path) -> Result<(JournalState, PruneMeta)> {
    let (mut state, head) = read_checkpoint(sync, None)?;
    apply_uids(&mut state, load_uids(sync)?);
    for op in unprojected(sync, &head)? {
        apply_meta(&mut state, &op);
    }
    state.vector = segments::heads(sync, &head.compacted)?;
    state.compacted = head.compacted;
    Ok((state, head.prune))
}

/// Checkpoint input for a writer holding a task-scoped state: `misc` plus the
/// task shards the unprojected operations touch, which is all
/// `write_checkpoint` rewrites. A periodic checkpoint used to read every task
/// shard of the store under the sync lock. `None` when an operation's shard
/// cannot be told from the operation alone (a message edit without its
/// `task_id`); the caller then loads the whole store.
fn load_dirty(sync: &Path) -> Result<Option<JournalState>> {
    let Some(head) = read_head(sync)? else {
        return Ok(None);
    };
    let ops = unprojected(sync, &head)?;
    let mut wanted = BTreeSet::new();
    for op in &ops {
        match op_task(op) {
            Some((project, task)) => {
                wanted.insert(ShardId::Task(project.to_owned(), task.to_owned()));
            }
            None if real_entity(op) == "message" => return Ok(None),
            None => {}
        }
    }
    let (mut state, head) = read_checkpoint(sync, Some(&wanted))?;
    apply_uids(&mut state, load_uids(sync)?);
    for op in &ops {
        apply_meta(&mut state, op);
    }
    state.vector = segments::heads(sync, &head.compacted)?;
    state.compacted = head.compacted;
    Ok(Some(state))
}

/// Board alias and display ids to the project UID and task UIDs `load_tasks` reads.
pub(super) fn task_scope(uids: &Uids, alias: &str, displays: &[&str]) -> (String, Vec<String>) {
    let Some(project) = uids.project_uids.get(alias) else {
        return (String::new(), Vec::new());
    };
    let tasks = displays
        .iter()
        .map(|display| {
            uids.task_uids
                .get(&key(project, "task", display))
                .cloned()
                .unwrap_or_else(|| (*display).to_owned())
        })
        .collect();
    (project.clone(), tasks)
}

/// State for writes and reads scoped to a few tasks of one project: `misc`
/// plus those task shards, and only the later operations that can touch them.
/// `alias` and the display ids name the board and tasks. A warm whole-store
/// state is reused when the process already holds one.
pub(super) fn load_tasks(sync: &Path, alias: &str, displays: &[&str]) -> Result<Arc<JournalState>> {
    catch_up(sync);
    if let Some(parent) = sync.parent()
        && let Some(token) = segments::change_token(parent)
        && let Some(slot) = state_cache().get(sync)
        && slot.token == token
    {
        return Ok(Arc::clone(&slot.state));
    }
    load_tasks_cold(sync, alias, displays).map(Arc::new)
}

/// `load_tasks` for a writer that hands the state back through `remember`
/// (`commit_local` does): a warm whole-store state is moved out of the cache
/// instead of cloned. A writer that fails or bails out without remembering
/// leaves the cache empty, so the next load reads disk again.
pub(super) fn take_tasks(sync: &Path, alias: &str, displays: &[&str]) -> Result<JournalState> {
    catch_up(sync);
    if let Some(parent) = sync.parent()
        && let Some(token) = segments::change_token(parent)
    {
        let mut cache = state_cache();
        if cache.get(sync).is_some_and(|slot| slot.token == token) {
            let slot = cache.remove(sync).expect("cached slot");
            drop(cache);
            return Ok(Arc::unwrap_or_clone(slot.state));
        }
    }
    load_tasks_cold(sync, alias, displays)
}

fn load_tasks_cold(sync: &Path, alias: &str, displays: &[&str]) -> Result<JournalState> {
    if read_head(sync)?.is_none() {
        // A format 2 projection is one file; read it whole until it is sharded.
        return Ok(load_state_disk(sync)?.0);
    }
    // Only this board's uid tables: the state is partial and never cached, and
    // its writes save a delta of the tables they touched.
    let uids = load_board_uids(sync, alias)?;
    let (project, tasks) = task_scope(&uids, alias, displays);
    let wanted: BTreeSet<ShardId> = tasks
        .iter()
        .map(|id| ShardId::Task(project.clone(), id.clone()))
        .collect();
    let (mut state, head) = read_checkpoint(sync, Some(&wanted))?;
    apply_uids(&mut state, uids);
    for op in unprojected(sync, &head)? {
        let relevant =
            op_task(&op).is_none_or(|(p, id)| p == project && tasks.iter().any(|t| t == id));
        if relevant {
            apply_meta(&mut state, &op);
        }
    }
    state.vector = segments::heads(sync, &head.compacted)?;
    state.compacted = head.compacted;
    state.partial = true;
    Ok(state)
}

#[derive(Serialize, Deserialize)]
struct Since {
    ops: u64,
    at_ms: u64,
}

fn read_since(sync: &Path) -> Result<Since> {
    match fs::read_to_string(since_path(sync)) {
        Ok(text) => Ok(serde_json::from_str(&text).unwrap_or(Since {
            ops: 0,
            at_ms: now_ms(),
        })),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Since {
            ops: 0,
            at_ms: now_ms(),
        }),
        Err(e) => Err(e.into()),
    }
}

fn write_since(sync: &Path, since: &Since) -> Result<()> {
    fs::create_dir_all(sync.join("meta"))?;
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(since_path(sync))?;
    writeln!(file, "{}", json(since)?)?;
    // The counter is a hint shared by processes. A crash may repeat or skip a
    // snapshot window; the projection itself is what recovery replays.
    Ok(())
}

pub(super) fn checkpoint(
    sync: &Path,
    state: &JournalState,
    prune: &PruneMeta,
    force: bool,
) -> Result<bool> {
    let limits = JournalLimits::load(sync.parent().unwrap_or(sync))?;
    let now = now_ms();
    let since = read_since(sync)?;
    let due = force
        || since.ops >= limits.snapshot_ops
        || now.saturating_sub(since.at_ms) >= limits.snapshot_secs.saturating_mul(1000);
    let exists = head_path(sync).is_file() || legacy_path(sync).is_file();
    if !due && exists {
        return Ok(false);
    }
    // A first small write still records `since` so the window starts now.
    if !due && !exists && since.ops < limits.snapshot_ops && !force {
        if !since_path(sync).exists() {
            write_since(
                sync,
                &Since {
                    ops: since.ops,
                    at_ms: now,
                },
            )?;
        }
        return Ok(false);
    }
    if state.partial {
        // The scoped state lacks other tasks; the journal already holds them.
        let full = match load_dirty(sync)? {
            Some(dirty) => dirty,
            None => load_state_disk(sync)?.0,
        };
        write_checkpoint(sync, &full, prune)?;
    } else {
        write_checkpoint(sync, state, prune)?;
    }
    write_since(sync, &Since { ops: 0, at_ms: now })?;
    Ok(true)
}

pub(super) fn note_ops(sync: &Path, count: u64) -> Result<()> {
    if count == 0 {
        return Ok(());
    }
    let now = now_ms();
    let mut since = read_since(sync)?;
    if !since_path(sync).exists() {
        since.at_ms = now;
    }
    since.ops = since.ops.saturating_add(count);
    write_since(sync, &since)
}

/// Rewrite the shards touched since the last head, then the head. Without a
/// sharded head (fresh store, or a format 2 `projection.json`) every shard is
/// written and the single file is removed afterwards.
pub(super) fn write_checkpoint(sync: &Path, state: &JournalState, prune: &PruneMeta) -> Result<()> {
    debug_assert!(!state.partial, "checkpoint of a task-scoped state");
    let old = read_head(sync)?;
    let dirty: Option<BTreeSet<ShardId>> = match &old {
        Some(head) => {
            // `misc` is rewritten on every checkpoint, so it is always
            // collected: a task-only window used to truncate it to nothing.
            let mut dirty = BTreeSet::from([ShardId::Misc]);
            for op in unprojected(sync, head)? {
                dirty.insert(shard_of(state, &key(&op.project, &op.entity, &op.id)));
                dirty.insert(shard_of(state, &key(&op.project, real_entity(&op), &op.id)));
            }
            Some(dirty)
        }
        None => None,
    };
    let mut shards: BTreeMap<ShardId, Shard> = BTreeMap::new();
    if let Some(dirty) = &dirty {
        for shard in dirty {
            shards.insert(shard.clone(), Shard::default());
        }
    }
    let wanted = |shard: &ShardId| dirty.as_ref().is_none_or(|d| d.contains(shard));
    for (k, fields) in &state.fields {
        let shard = shard_of(state, k);
        if wanted(&shard) {
            shards
                .entry(shard)
                .or_default()
                .fields
                .insert(k.clone(), fields.clone());
        }
    }
    for (k, life) in &state.lifecycle {
        let shard = shard_of(state, k);
        if wanted(&shard) {
            shards
                .entry(shard)
                .or_default()
                .lifecycle
                .insert(k.clone(), life.clone());
        }
    }
    shards.entry(ShardId::Misc).or_default();
    fs::create_dir_all(shards_dir(sync).join("tasks"))?;
    // A first checkpoint writes every task. Concurrent fsyncs share journal
    // commits, so a few writers turn thousands of barriers into a few seconds.
    // Writers inherit the caller's durability scope.
    let shards: Vec<_> = shards.into_iter().collect();
    let chunk = shards.len().div_ceil(8).max(1);
    let durable = durable_now();
    std::thread::scope(|scope| {
        let workers: Vec<_> = shards
            .chunks(chunk)
            .map(|part| {
                scope.spawn(move || -> Result<()> {
                    let write = || {
                        for (shard, content) in part {
                            write_json_synced(&shard_path(sync, shard), content)?;
                        }
                        Ok(())
                    };
                    if durable {
                        crate::core::storage::durable(write)
                    } else {
                        write()
                    }
                })
            })
            .collect();
        workers
            .into_iter()
            .try_for_each(|worker| worker.join().expect("shard writer"))
    })?;
    sync_dir(&shards_dir(sync).join("tasks"))?;
    let heads = segments::heads(sync, &state.compacted)?;
    let mut through = BTreeMap::new();
    for (node, seq) in &heads {
        if *seq == 0 {
            continue;
        }
        through.insert(
            node.clone(),
            Through {
                seq: *seq,
                segment: String::new(),
                offset: 0,
            },
        );
    }
    let head = Head {
        format: STORE_FORMAT,
        through,
        compacted: state.compacted.clone(),
        prune: prune.clone(),
    };
    atomic_write_json(&head_path(sync), &head)?;
    match fs::remove_file(legacy_path(sync)) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

pub(super) fn load_prune(sync: &Path) -> Result<PruneMeta> {
    if let Some(prune) = cached_prune(sync) {
        return Ok(prune);
    }
    if let Some(head) = read_head(sync)? {
        return Ok(head.prune);
    }
    Ok(read_json::<LegacyProjection>(&legacy_path(sync))?
        .map(|p| p.prune)
        .unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::storage::{Storage, atomic_write_text};

    fn task(id: &str, title: &str) -> String {
        format!("---\nid: {id}\ntitle: {title}\nstatus: todo\n---\nbody\n")
    }

    #[test]
    fn delta_walk_reports_sets_changes_and_removals() {
        let map = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect()
        };
        let before = map(&[("a", "1"), ("b", "2"), ("d", "4"), ("f", "6")]);
        let after = map(&[("b", "2"), ("c", "3"), ("d", "40"), ("g", "7")]);
        let out = delta(&before, &after);
        assert_eq!(out.set, map(&[("c", "3"), ("d", "40"), ("g", "7")]));
        assert_eq!(out.remove, vec!["a".to_owned(), "f".to_owned()]);
        let mut applied = before.clone();
        out.apply(&mut applied);
        assert_eq!(applied, after);
        assert!(delta(&after, &after).is_empty());
        assert_eq!(delta(&BTreeMap::new(), &after).set, after);
        assert_eq!(delta(&before, &BTreeMap::new()).remove.len(), before.len());
    }

    fn thread(id: &str, bodies: &[&str]) -> String {
        let mut text = format!("task_id: {id}\nmessages:\n");
        for (index, body) in bodies.iter().enumerate() {
            text.push_str(&format!(
                "- id: MSG-{:03}\n  role: human\n  kind: context\n  body: {body}\n  author: user\n  created_at: '2026-01-01T00:00:0{index}'\n",
                index + 1
            ));
        }
        text
    }

    /// Forces a full projection checkpoint, as the snapshot spool does.
    fn snapshot(journal: &Journal) {
        journal.reconcile().unwrap();
        let _sync = lock_file_reentrant(&journal.root.join(".lock")).unwrap();
        journal.recover().unwrap();
        let (state, prune_meta) = load_state(&journal.root).unwrap();
        checkpoint(&journal.root, &state, &prune_meta, true).unwrap();
    }

    fn store() -> (tempfile::TempDir, Storage) {
        let dir = tempfile::tempdir().unwrap();
        crate::core::sync::enable_sync(dir.path()).unwrap();
        let board = Storage::new(dir.path().join("projects/demo"));
        board.init_board().unwrap();
        atomic_write_text(
            &dir.path().join("projects/demo/project.yaml"),
            "id: demo\nname: Demo\ncreated_at: '2026-01-01T00:00:00'\n",
        )
        .unwrap();
        (dir, board)
    }

    fn write(board: &Storage, id: &str, title: &str, bodies: &[&str]) {
        atomic_write_text(
            &board.tasks_dir.join(format!("todo/{id}.md")),
            &task(id, title),
        )
        .unwrap();
        atomic_write_text(
            &board.threads_dir.join(format!("{id}.yaml")),
            &thread(id, bodies),
        )
        .unwrap();
    }

    fn json_of<T: Serialize>(value: &T) -> Value {
        serde_json::to_value(value).unwrap()
    }

    /// Every key of `task` in the full state, as the scoped load must see it.
    fn task_keys(state: &JournalState, project: &str, task: &str) -> Vec<String> {
        let shard = ShardId::Task(project.to_owned(), task.to_owned());
        state
            .fields
            .keys()
            .filter(|k| shard_of(state, k) == shard)
            .cloned()
            .collect()
    }

    #[test]
    fn a_stale_warm_state_catches_up_on_new_operations_only() {
        let (dir, board) = store();
        let journal = Journal::open(dir.path()).unwrap();
        write(&board, "TASK-001", "one", &["first"]);
        write(&board, "TASK-002", "two", &["second"]);
        snapshot(&journal);
        let before = journal.state().unwrap();
        let slot = state_cache().remove(&journal.root).expect("warm state");
        // Another process writes: this one never sees the commit in memory.
        write(&board, "TASK-001", "one again", &["first", "reply"]);
        write(&board, "TASK-003", "three", &["third"]);
        forget(&journal.root);
        let (disk, _) = load_state_disk(&journal.root).unwrap();
        state_cache().insert(journal.root.clone(), slot);
        // A full reload would lose this clean task: only a replay keeps it.
        let project = before.project_uids["demo"].clone();
        let uid = ids::task_uid(&before, &project, "TASK-002");
        fs::remove_file(shard_path(&journal.root, &ShardId::Task(project, uid))).unwrap();

        let caught = journal.state().unwrap();
        assert!(!Arc::ptr_eq(&caught, &before));
        assert_eq!(json_of(&caught.fields), json_of(&disk.fields));
        assert_eq!(json_of(&caught.lifecycle), json_of(&disk.lifecycle));
        assert_eq!(caught.task_uids, disk.task_uids);
        assert_eq!(caught.vector, disk.vector);
        let token = segments::change_token(dir.path()).unwrap();
        assert_eq!(state_cache()[&journal.root].token, token);
    }

    #[test]
    fn scoped_checkpoint_reads_only_dirty_shards_and_matches_a_full_one() {
        let (dir, board) = store();
        let journal = Journal::open(dir.path()).unwrap();
        write(&board, "TASK-001", "one", &["first"]);
        write(&board, "TASK-002", "two", &["second"]);
        snapshot(&journal);
        write(&board, "TASK-001", "one again", &["first", "reply"]);
        forget(&journal.root);
        let full = journal.state().unwrap();
        forget(&journal.root);

        let dirty = load_dirty(&journal.root)
            .unwrap()
            .expect("ops name their shards");
        let project = full.project_uids["demo"].clone();
        let untouched = ids::task_uid(&full, &project, "TASK-002");
        assert!(
            task_keys(&full, &project, &untouched)
                .iter()
                .all(|k| !dirty.fields.contains_key(k)),
            "a clean task shard is not read"
        );
        let _sync = lock_file_reentrant(&journal.root.join(".lock")).unwrap();
        let scoped = journal.task_state("demo", &["TASK-001"]).unwrap();
        assert!(scoped.partial);
        let prune = load_prune(&journal.root).unwrap();
        assert!(checkpoint(&journal.root, &scoped, &prune, true).unwrap());
        assert!(
            unprojected(&journal.root, &read_head(&journal.root).unwrap().unwrap())
                .unwrap()
                .is_empty()
        );
        let (after, _) = load_state_disk(&journal.root).unwrap();
        assert_eq!(json_of(&after.fields), json_of(&full.fields));
        assert_eq!(json_of(&after.lifecycle), json_of(&full.lifecycle));
    }

    #[test]
    fn task_scoped_load_matches_the_full_state_for_that_task() {
        let (dir, board) = store();
        let journal = Journal::open(dir.path()).unwrap();
        write(&board, "TASK-001", "one", &["first"]);
        write(&board, "TASK-002", "two", &["second"]);
        snapshot(&journal);
        assert!(head_path(&journal.root).is_file());
        assert!(!legacy_path(&journal.root).exists());
        // Operations after the head are replayed onto the shards.
        write(&board, "TASK-001", "one again", &["first", "reply"]);
        write(&board, "TASK-002", "two again", &["second", "more", "most"]);

        let full = journal.state().unwrap();
        let project = full.project_uids["demo"].clone();
        for display in ["TASK-001", "TASK-002"] {
            // A cold CLI process: no whole-store state in memory.
            forget(&journal.root);
            let scoped = journal.task_state("demo", &[display]).unwrap();
            assert!(scoped.partial);
            let uid = ids::task_uid(&full, &project, display);
            let keys = task_keys(&full, &project, &uid);
            assert!(keys.len() >= 4, "task, thread and messages: {keys:?}");
            for k in &keys {
                assert_eq!(json_of(&scoped.fields[k]), json_of(&full.fields[k]), "{k}");
                assert_eq!(
                    json_of(&scoped.lifecycle.get(k)),
                    json_of(&full.lifecycle.get(k)),
                    "{k}"
                );
            }
            let other = if display == "TASK-001" {
                "TASK-002"
            } else {
                "TASK-001"
            };
            let other = ids::task_uid(&full, &project, other);
            assert!(!scoped.fields.contains_key(&key(&project, "task", &other)));
            assert_eq!(scoped.vector, full.vector);
        }
    }

    #[test]
    fn format_two_projection_is_read_whole_then_sharded() {
        let (dir, board) = store();
        let journal = Journal::open(dir.path()).unwrap();
        write(&board, "TASK-001", "one", &["first"]);
        snapshot(&journal);
        let full = journal.state().unwrap();
        let head = read_head(&journal.root).unwrap().unwrap();
        let legacy = serde_json::json!({
            "format": 2,
            "through": head.through,
            "fields": full.fields,
            "lifecycle": full.lifecycle,
            "compacted": head.compacted,
            "prune": head.prune,
        });
        fs::remove_dir_all(shards_dir(&journal.root)).unwrap();
        fs::write(legacy_path(&journal.root), legacy.to_string()).unwrap();
        forget(&journal.root);

        let scoped = journal.task_state("demo", &["TASK-001"]).unwrap();
        assert!(!scoped.partial, "a format 2 file is the whole state");
        assert_eq!(json_of(&scoped.fields), json_of(&full.fields));

        snapshot(&journal);
        assert!(head_path(&journal.root).is_file());
        assert!(!legacy_path(&journal.root).exists());
        forget(&journal.root);
        assert_eq!(
            json_of(&journal.state().unwrap().fields),
            json_of(&full.fields)
        );
    }

    #[test]
    fn checkpoints_from_task_scoped_writes_keep_every_task() {
        let (dir, board) = store();
        fs::write(
            dir.path().join("config.yaml"),
            "sync:\n  enabled: true\n  journal:\n    snapshot_ops: 1\n",
        )
        .unwrap();
        let journal = Journal::open(dir.path()).unwrap();
        let ids = ["TASK-001", "TASK-002", "TASK-003"];
        for round in 0..3 {
            for id in ids {
                // Each capture starts cold, writes from a scoped state and,
                // with snapshot_ops 1, checkpoints and prunes the solo store.
                forget(&journal.root);
                let bodies: Vec<String> = (0..=round).map(|n| format!("{id} note {n}")).collect();
                let bodies: Vec<&str> = bodies.iter().map(String::as_str).collect();
                write(&board, id, &format!("{id} round {round}"), &bodies);
            }
        }
        forget(&journal.root);
        let state = journal.state().unwrap();
        let project = state.project_uids["demo"].clone();
        assert!(head_path(&journal.root).is_file());
        assert!(
            !state.compacted.is_empty(),
            "prune dropped the checkpointed prefix"
        );
        for id in ids {
            let uid = ids::task_uid(&state, &project, id);
            assert_eq!(
                state.fields[&key(&project, "task", &uid)].values["title"],
                format!("{id} round 2")
            );
            let mut bodies: Vec<String> = state
                .fields
                .values()
                .filter(|f| f.values.get("task_id").and_then(Value::as_str) == Some(uid.as_str()))
                .filter_map(|f| f.values.get("body")?.as_str().map(str::to_owned))
                .collect();
            bodies.sort();
            assert_eq!(
                bodies,
                (0..3).map(|n| format!("{id} note {n}")).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn a_stale_duplicate_in_another_shard_never_wins() {
        let mut state = JournalState::default();
        let k = key("p", "message", "m");
        let newer = Hlc(2, 0, "n".into());
        let older = Hlc(1, 0, "n".into());
        let field = |value: &str, clock: &Hlc| FieldState {
            values: BTreeMap::from([("body".into(), Value::String(value.into()))]),
            clocks: BTreeMap::from([("body".into(), clock.clone())]),
        };
        for (value, clock) in [("new", &newer), ("old", &older)] {
            merge_shard(
                &mut state,
                Shard {
                    fields: BTreeMap::from([(k.clone(), field(value, clock))]),
                    lifecycle: BTreeMap::from([(
                        k.clone(),
                        Lifecycle {
                            created: Some(clock.clone()),
                            deleted: Some(clock.clone()),
                            ..Lifecycle::default()
                        },
                    )]),
                },
            );
        }
        assert_eq!(state.fields[&k].values["body"], "new");
        assert_eq!(state.lifecycle[&k].created, Some(older));
        assert_eq!(state.lifecycle[&k].deleted, Some(newer));
    }

    /// Store-scale timing, format 2 single file vs shards. Run with
    /// `cargo test --release --lib projection_scale -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn projection_scale() {
        let tasks: usize = std::env::var("BENCH_TASKS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1800);
        let messages: usize = std::env::var("BENCH_MESSAGES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(25);
        let dir = tempfile::tempdir_in(std::env::var("TMPDIR").unwrap_or("/tmp".into())).unwrap();
        let sync = dir.path().join("sync");
        fs::create_dir_all(sync.join("meta")).unwrap();
        let mut state = JournalState::default();
        let mut seq = 0u64;
        let mut op = |state: &mut JournalState, entity: &str, id: String, set: Fields| {
            seq += 1;
            let operation = Operation {
                v: OP_FORMAT,
                op: format!("n:{seq}"),
                hlc: Hlc(seq, 0, "n".into()),
                store: "s".into(),
                project: "p".into(),
                entity: entity.into(),
                id,
                set,
                prev: BTreeMap::new(),
                extra: BTreeMap::new(),
                actor: "agent".into(),
            };
            apply_meta(state, &operation);
        };
        let text = |n: usize| Value::String("lorem ipsum dolor sit amet ".repeat(n));
        for t in 0..tasks {
            let uid = format!("task-{t}");
            op(
                &mut state,
                "task",
                uid.clone(),
                BTreeMap::from([
                    ("id".into(), Value::String(format!("TASK-{t}"))),
                    ("title".into(), Value::String(format!("task {t}"))),
                    ("status".into(), Value::String("todo".into())),
                    ("description".into(), text(20)),
                ]),
            );
            for m in 0..messages {
                op(
                    &mut state,
                    "message",
                    format!("{uid}-m{m}"),
                    BTreeMap::from([
                        ("task_id".into(), Value::String(uid.clone())),
                        ("body".into(), text(30)),
                        ("role".into(), Value::String("agent".into())),
                        ("kind".into(), Value::String("context".into())),
                        ("author".into(), Value::String("agent".into())),
                        ("status".into(), Value::String("open".into())),
                    ]),
                );
            }
        }
        state.vector.clear();
        let prune = PruneMeta::default();
        let time = |label: &str, f: &mut dyn FnMut()| {
            let mut runs: Vec<f64> = (0..5)
                .map(|_| {
                    let start = std::time::Instant::now();
                    f();
                    start.elapsed().as_secs_f64() * 1000.0
                })
                .collect();
            runs.sort_by(f64::total_cmp);
            println!("{label}: {:.1} ms", runs[2]);
        };
        let legacy = serde_json::json!({
            "format": 2, "fields": state.fields, "lifecycle": state.lifecycle,
        });
        fs::write(legacy_path(&sync), legacy.to_string()).unwrap();
        println!(
            "{tasks} tasks x {messages} messages, projection.json {:.1} MB",
            fs::metadata(legacy_path(&sync)).unwrap().len() as f64 / 1e6
        );
        time("format 2: whole-store load", &mut || {
            load_state_disk(&sync).unwrap();
        });
        time("format 2: checkpoint (whole file)", &mut || {
            atomic_write_json(&legacy_path(&sync), &legacy).unwrap();
        });
        let start = std::time::Instant::now();
        write_checkpoint(&sync, &state, &prune).unwrap();
        println!(
            "first sharding checkpoint: {:.1} ms",
            start.elapsed().as_secs_f64() * 1000.0
        );
        let shard = shard_path(&sync, &ShardId::Task("p".into(), "task-7".into()));
        println!(
            "shard files {}, one task shard {:.1} KB, misc {} B",
            fs::read_dir(shards_dir(&sync).join("tasks"))
                .unwrap()
                .count(),
            fs::metadata(&shard).unwrap().len() as f64 / 1e3,
            fs::metadata(shard_path(&sync, &ShardId::Misc))
                .unwrap()
                .len(),
        );
        time("format 3: whole-store load", &mut || {
            load_state_disk(&sync).unwrap();
        });
        let index = Uids {
            project_uids: [("p".to_owned(), "p".to_owned())].into(),
            ..Uids::default()
        };
        save_all_uids(&sync, &index).unwrap();
        time("format 3: one-task load", &mut || {
            let scoped = load_tasks(&sync, "p", &["task-7"]).unwrap();
            assert!(scoped.partial && scoped.fields.len() == messages + 1);
        });
        time("format 3: checkpoint with no new ops", &mut || {
            write_checkpoint(&sync, &state, &prune).unwrap();
        });
    }
}
