//! What a task changed, as parsed unified-diff files: the detail's Diff tab
//! and its `Δ +a −r · n files` summary. Pure parsing lives here; the git
//! calls that pick the right base are in [`Operations::task_diff`].
//!
//! [`Operations::task_diff`]: crate::core::operations::Operations::task_diff

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::Command;

use sha2::{Digest, Sha256};

use super::vcs::review_diff;

/// Each file gets its own limit so one generated file cannot hide the rest.
pub const MAX_PATCH_LINES: usize = 20_000;

/// Where a [`TaskDiff`] was read from, shown in the Diff tab's header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffSource {
    /// Patch captured at executor handoff.
    Snapshot,
    /// `git diff <base>` inside the task's worktree, uncommitted work included.
    Worktree,
    /// `git diff <base> <branch>` in the project folder.
    Branch,
    /// The `kanban: land TASK-N` integration commit.
    Landed,
    /// The task's file backups against the current files (non-isolated runs).
    Backups,
    /// Only files and checkouts outside the project, recorded with
    /// `kanban track`.
    External,
}

impl DiffSource {
    pub fn label(&self) -> &'static str {
        match self {
            DiffSource::Snapshot => "review snapshot",
            DiffSource::Worktree => "worktree vs base",
            DiffSource::Branch => "branch vs base",
            DiffSource::Landed => "landed commit",
            DiffSource::Backups => "backups vs current files",
            DiffSource::External => "tracked outside files",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FileChangeKind {
    Added,
    Modified,
    Deleted,
    Renamed,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileDiff {
    pub path: String,
    pub kind: FileChangeKind,
    pub old_path: Option<String>,
    pub fingerprint: Option<String>,
    pub viewed: bool,
    pub added: usize,
    pub removed: usize,
    pub binary: bool,
    pub truncated: bool,
    /// Hunk lines from the first `@@` on, without the file headers.
    pub lines: Vec<String>,
}

impl FileDiff {
    pub fn viewable_fingerprint(&self) -> Option<&str> {
        self.fingerprint.as_deref().filter(|_| !self.truncated)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskDiff {
    pub source: DiffSource,
    pub files: Vec<FileDiff>,
    /// Patch lines past [`MAX_PATCH_LINES`] were dropped.
    pub truncated: bool,
}

impl TaskDiff {
    pub fn added(&self) -> usize {
        self.files.iter().map(|file| file.added).sum()
    }

    pub fn removed(&self) -> usize {
        self.files.iter().map(|file| file.removed).sum()
    }

    pub fn viewed_count(&self) -> usize {
        self.files.iter().filter(|file| file.viewed).count()
    }

    /// `+120 −34 · 5 files`.
    pub fn summary(&self) -> String {
        let count = self.files.len();
        format!(
            "+{} −{} · {count} file{}",
            self.added(),
            self.removed(),
            if count == 1 { "" } else { "s" }
        )
    }
}

/// Parse `git diff` output into files. Counts cover every line even past the
/// line cap; only the kept text is cut.
pub fn parse(source: DiffSource, patch: &str) -> TaskDiff {
    let mut files = Vec::new();
    let mut blobs = HashMap::new();
    let mut current = None::<FilePatch>;
    for raw in patch.split_inclusive('\n') {
        let line = raw.lines().next().unwrap_or_default();
        if let Some((meta, paths)) = raw_header(line) {
            if let Some(file) = current.take() {
                file.finish(&blobs, &mut files);
                blobs.clear();
            }
            let old = meta.split_ascii_whitespace().nth(2).unwrap_or_default();
            if let Some(oid) = full_oid(old).filter(|oid| !oid.bytes().all(|b| b == b'0')) {
                let path = paths.rsplit('\t').next().unwrap_or_default();
                blobs.insert(git_path(path), oid);
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("diff --git ") {
            if let Some(file) = current.take() {
                file.finish(&blobs, &mut files);
            }
            let mut file = FilePatch::default();
            file.file.path = git_header_path(rest);
            file.hash.update(raw);
            current = Some(file);
            continue;
        }
        if let Some(file) = &mut current {
            file.hash.update(raw);
            if !file.in_hunk {
                if !line.starts_with("@@") {
                    file.header(line);
                    continue;
                }
                file.in_hunk = true;
                file.modified();
            }
            if line.starts_with('+') {
                file.file.added += 1;
            } else if line.starts_with('-') {
                file.file.removed += 1;
            }
            if file.file.lines.len() < MAX_PATCH_LINES {
                file.file.lines.push(line.to_string());
            } else {
                file.file.truncated = true;
            }
        }
    }
    if let Some(file) = current {
        file.finish(&blobs, &mut files);
    }
    // Overlapping external tracking entries use the first recorded baseline.
    let mut seen = HashSet::new();
    files.retain(|file| seen.insert(file.path.clone()));
    TaskDiff {
        source,
        truncated: files.iter().any(|file| file.truncated),
        files,
    }
}

#[derive(Default)]
struct FilePatch {
    file: FileDiff,
    hash: Sha256,
    in_hunk: bool,
    full_index: bool,
    binary_patch: bool,
    mode_change: bool,
}

impl FilePatch {
    fn modified(&mut self) {
        if self.file.kind == FileChangeKind::Unknown {
            self.file.kind = FileChangeKind::Modified;
        }
    }

    fn header(&mut self, line: &str) {
        use FileChangeKind::*;
        if let Some(path) = line.strip_prefix("+++ ") {
            if path.trim_end_matches('\t') == "/dev/null" {
                self.file.kind = Deleted;
            } else {
                self.file.path = side_path(path);
            }
        } else if let Some(path) = line.strip_prefix("--- ") {
            if path.trim_end_matches('\t') == "/dev/null" {
                self.file.kind = Added;
            }
        } else if let Some(path) = line.strip_prefix("rename from ") {
            self.file.old_path = Some(git_path(path));
            self.file.kind = Renamed;
        } else if let Some(path) = line.strip_prefix("rename to ") {
            self.file.path = git_path(path);
            self.file.kind = Renamed;
        } else if line.starts_with("new file mode ") {
            self.file.kind = Added;
        } else if line.starts_with("deleted file mode ") {
            self.file.kind = Deleted;
        } else if let Some(index) = line.strip_prefix("index ") {
            self.full_index = index
                .split_ascii_whitespace()
                .next()
                .and_then(|pair| pair.split_once(".."))
                .is_some_and(|(old, new)| full_oid(old).is_some() && full_oid(new).is_some());
            self.modified();
        } else if line.starts_with("Binary files ") || line == "GIT binary patch" {
            self.file.binary = true;
            self.binary_patch = line == "GIT binary patch";
            if self.file.kind == Unknown && line.starts_with("Binary files /dev/null and ") {
                self.file.kind = Added;
            } else if self.file.kind == Unknown && line.ends_with(" and /dev/null differ") {
                self.file.kind = Deleted;
            } else {
                self.modified();
            }
        } else if line.starts_with("old mode ") || line.starts_with("new mode ") {
            self.mode_change = true;
            self.modified();
        }
    }

    fn finish(mut self, blobs: &HashMap<String, &str>, files: &mut Vec<FileDiff>) {
        use FileChangeKind::*;
        // A legacy text patch identifies what was shown even with short
        // index hashes. Header-only legacy entries need a complete object ID.
        let identified = self.full_index || self.in_hunk || self.binary_patch;
        let old_blob = (self.mode_change || self.file.kind == Renamed)
            .then(|| blobs.get(&self.file.path))
            .flatten();
        if identified || old_blob.is_some() {
            if !identified && let Some(oid) = old_blob {
                self.hash.update(oid);
            }
            self.file.fingerprint = Some(format!("{:x}", self.hash.finalize()));
        }
        // Git emits a deletion and an addition for a type change. Keep one
        // row and one Viewed mark for that path.
        if self.file.kind == Added
            && let Some(old) = files.last_mut()
            && old.kind == Deleted
            && old.path == self.file.path
        {
            old.kind = Modified;
            old.added += self.file.added;
            old.removed += self.file.removed;
            old.binary |= self.file.binary;
            old.lines.append(&mut self.file.lines);
            old.truncated |= self.file.truncated || old.lines.len() > MAX_PATCH_LINES;
            old.lines.truncate(MAX_PATCH_LINES);
            old.fingerprint =
                old.fingerprint
                    .take()
                    .zip(self.file.fingerprint)
                    .map(|(old, new)| {
                        let mut hash = Sha256::new();
                        hash.update(old);
                        hash.update(new);
                        format!("{:x}", hash.finalize())
                    });
        } else {
            files.push(self.file);
        }
    }
}

fn full_oid(oid: &str) -> Option<&str> {
    (matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit())).then_some(oid)
}

fn raw_header(line: &str) -> Option<(&str, &str)> {
    let (meta, paths) = line.strip_prefix(':')?.split_once('\t')?;
    // A Git binary patch may also contain colons, but raw records start
    // with an old and new octal mode and have tab-separated paths.
    let mut fields = meta.split_ascii_whitespace();
    let is_mode = |mode: &str| mode.len() == 6 && mode.bytes().all(|b| matches!(b, b'0'..=b'7'));
    (fields.next().is_some_and(is_mode) && fields.next().is_some_and(is_mode))
        .then_some((meta, paths))
}

/// Text hunks refine this name from the +++ line and renames from rename to.
fn git_header_path(rest: &str) -> String {
    if let Some(at) = rest.rfind(" \"b/") {
        return side_path(&rest[at + 1..]);
    }
    if let Some(at) = rest
        .match_indices(" b/")
        .map(|(at, _)| at)
        .find(|at| rest[..*at].strip_prefix("a/") == Some(&rest[*at + 3..]))
        .or_else(|| rest.rfind(" b/"))
    {
        return side_path(&rest[at + 1..]);
    }
    side_path(rest)
}

fn side_path(path: &str) -> String {
    let path = git_path(path.trim_end_matches('\t'));
    match path.strip_prefix("b/").or_else(|| path.strip_prefix("a/")) {
        Some(name) => name.to_owned(),
        None => path,
    }
}

/// Decode the C-style quoting Git uses for paths containing special bytes.
fn git_path(text: &str) -> String {
    let Some(quoted) = text.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return text.to_owned();
    };
    let mut bytes = quoted.bytes();
    let mut decoded = Vec::with_capacity(quoted.len());
    while let Some(byte) = bytes.next() {
        let byte = if byte == b'\\' {
            match bytes.next() {
                Some(b'a') => 7,
                Some(b'b') => 8,
                Some(b't') => b'\t',
                Some(b'n') => b'\n',
                Some(b'v') => 11,
                Some(b'f') => 12,
                Some(b'r') => b'\r',
                Some(byte @ (b'\\' | b'"')) => byte,
                Some(first @ b'0'..=b'3') => match (bytes.next(), bytes.next()) {
                    (Some(mid @ b'0'..=b'7'), Some(last @ b'0'..=b'7')) => {
                        (first - b'0') * 64 + (mid - b'0') * 8 + last - b'0'
                    }
                    _ => return text.to_owned(),
                },
                _ => return text.to_owned(),
            }
        } else {
            byte
        };
        decoded.push(byte);
    }
    String::from_utf8(decoded).unwrap_or_else(|_| text.to_owned())
}

fn quoted_path(path: &str) -> String {
    use std::fmt::Write;
    let mut quoted = String::from("\"");
    for ch in path.chars() {
        match ch {
            '"' | '\\' => {
                quoted.push('\\');
                quoted.push(ch);
            }
            '\0'..='\u{1f}' | '\u{7f}' => write!(quoted, "\\{:03o}", ch as u32).unwrap(),
            _ => quoted.push(ch),
        }
    }
    quoted.push('"');
    quoted
}

/// Diff of every backed-up original under `backup_dir` against the file at
/// the same relative path under `work`. A file the agent deleted diffs
/// against `/dev/null`.
pub fn backups_patch(backup_dir: &Path, work: &Path) -> String {
    let mut relative = Vec::new();
    collect_files(backup_dir, backup_dir, &mut relative);
    relative.sort();
    let mut patch = String::new();
    for rel in relative {
        let current = work.join(&rel);
        file_patch(
            work,
            &backup_dir.join(&rel),
            &current,
            &rel.display().to_string(),
            &mut patch,
        );
    }
    patch
}

/// Append the `--no-index` diff of `original` → `current` under the header
/// name `name`; a missing side diffs against `/dev/null`.
fn file_patch(cwd: &Path, original: &Path, current: &Path, name: &str, patch: &mut String) {
    let side = |path: &Path| {
        if path.is_file() {
            path.display().to_string()
        } else {
            "/dev/null".to_string()
        }
    };
    let Some(text) = review_diff(cwd, &["--no-index", "--", &side(original), &side(current)])
    else {
        return;
    };
    let mut lines = text
        .split_inclusive('\n')
        .skip_while(|line| !line.starts_with("diff --git "));
    if lines.next().is_none() {
        return;
    }
    let old_name = quoted_path(&format!("a/{name}"));
    let new_name = quoted_path(&format!("b/{name}"));
    patch.push_str(&format!("diff --git {old_name} {new_name}\n"));
    // Git's no-index raw record has zero object IDs for a mode-only change.
    if text.lines().any(|line| line.starts_with("old mode "))
        && !text.lines().any(|line| line.starts_with("index "))
        && let Ok(mut original) = std::fs::File::open(original)
    {
        let mut hash = Sha256::new();
        if std::io::copy(&mut original, &mut hash).is_ok() {
            let hash = format!("{:x}", hash.finalize());
            patch.push_str(&format!("index {hash}..{hash}\n"));
        }
    }
    let mut in_hunk = false;
    for line in lines {
        if line.starts_with("@@") {
            in_hunk = true;
        }
        let line = if in_hunk {
            line
        } else if line.starts_with("--- ") || line.starts_with("+++ ") {
            // The synthetic name above and the new/deleted mode identify it.
            continue;
        } else if line.starts_with("Binary files ") {
            "Binary files differ\n"
        } else {
            line
        };
        patch.push_str(line);
    }
}

/// Manifest of what `kanban track` recorded for one task, one entry a line:
/// `file\t<path>` (original kept under `files/`), `new\t<path>` (did not
/// exist yet) or `git\t<checkout>\t<commit>`.
const MANIFEST: &str = "manifest";

/// The tree of an empty repository, the base for a checkout without commits.
const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// Record the current state of `path`, a file or git checkout outside the
/// project, under `store` so later diffs show what the task changed there.
/// The first record of a path wins, so tracking again keeps the original.
/// Returns a one-line description of what was recorded.
pub fn track_external(store: &Path, path: &Path) -> Result<String, String> {
    let path = absolute(path)?;
    let manifest_path = store.join(MANIFEST);
    let manifest = std::fs::read_to_string(&manifest_path).unwrap_or_default();
    let (entry, done) = if path.is_dir() {
        let Some(top) = git_line(&path, &["rev-parse", "--show-toplevel"]) else {
            return Err(format!(
                "{} is a folder outside git; track its files one by one",
                path.display()
            ));
        };
        let base = git_line(Path::new(&top), &["rev-parse", "--verify", "-q", "HEAD"])
            .unwrap_or_else(|| EMPTY_TREE.to_string());
        let short = &base[..base.len().min(12)];
        (
            format!("git\t{top}\t{base}"),
            format!("{top} (git checkout at {short})"),
        )
    } else if path.is_file() {
        let copy = store
            .join("files")
            .join(path.strip_prefix("/").unwrap_or(&path));
        if !manifest_entries(&manifest).any(|(_, tracked, _)| Path::new(tracked) == path) {
            std::fs::create_dir_all(copy.parent().expect("copy folder"))
                .and_then(|_| std::fs::copy(&path, &copy))
                .map_err(|err| format!("{}: {err}", path.display()))?;
        }
        (
            format!("file\t{}", path.display()),
            path.display().to_string(),
        )
    } else {
        (
            format!("new\t{}", path.display()),
            format!("{} (new file)", path.display()),
        )
    };
    let key = entry.split('\t').nth(1).unwrap_or_default().to_string();
    if manifest_entries(&manifest).any(|(_, tracked, _)| tracked == key) {
        return Ok(format!("{key} (already tracked)"));
    }
    std::fs::create_dir_all(store).map_err(|err| format!("{}: {err}", store.display()))?;
    let mut text = manifest;
    text.push_str(&entry);
    text.push('\n');
    crate::core::storage::atomic_write_text(&manifest_path, &text)
        .map_err(|err| format!("{}: {err}", manifest_path.display()))?;
    Ok(done)
}

/// Everything recorded by [`track_external`] against the current state, as
/// one patch named by absolute paths. Empty when nothing was tracked.
pub fn external_patch(store: &Path) -> String {
    let Ok(manifest) = std::fs::read_to_string(store.join(MANIFEST)) else {
        return String::new();
    };
    let mut patch = String::new();
    for (kind, path, base) in manifest_entries(&manifest) {
        let target = Path::new(path);
        let cwd = target
            .ancestors()
            .find(|dir| dir.is_dir())
            .unwrap_or(Path::new("/"));
        match kind {
            "file" => {
                let original = store.join("files").join(path.trim_start_matches('/'));
                file_patch(cwd, &original, target, path, &mut patch);
            }
            "new" => file_patch(cwd, Path::new("/dev/null"), target, path, &mut patch),
            "git" if target.is_dir() => patch.push_str(&checkout_patch(target, base)),
            _ => {}
        }
    }
    patch
}

fn manifest_entries(manifest: &str) -> impl Iterator<Item = (&str, &str, &str)> {
    manifest.lines().filter_map(|line| {
        let mut parts = line.split('\t');
        let kind = parts.next()?;
        let path = parts.next()?;
        Some((kind, path, parts.next().unwrap_or_default()))
    })
}

/// Commits, uncommitted edits and untracked files of a checkout since `base`,
/// with paths made absolute.
fn checkout_patch(top: &Path, base: &str) -> String {
    let patch = review_diff(top, &[base, "--"]).unwrap_or_default();
    let mut patch = rebase_paths(&patch, &top.display().to_string());
    let untracked = Command::new("git")
        .current_dir(top)
        .args(["ls-files", "--others", "--exclude-standard", "-z"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
        .unwrap_or_default();
    for rel in untracked.split('\0').filter(|rel| !rel.is_empty()) {
        let path = top.join(rel);
        file_patch(
            top,
            Path::new("/dev/null"),
            &path,
            &path.display().to_string(),
            &mut patch,
        );
    }
    patch
}

/// Prefix every file header of `patch` with `root`, leaving hunk text alone.
fn rebase_paths(patch: &str, root: &str) -> String {
    let mut out = String::with_capacity(patch.len());
    let mut in_hunk = false;
    let absolute = |name| quoted_path(&format!("{root}/{}", git_path(name)));
    for raw in patch.split_inclusive('\n') {
        let line = raw.lines().next().unwrap_or_default();
        let rebased = if let Some((meta, paths)) = raw_header(line) {
            in_hunk = false;
            let paths = paths
                .split('\t')
                .map(absolute)
                .collect::<Vec<_>>()
                .join("\t");
            format!(":{meta}\t{paths}")
        } else if let Some(rest) = line.strip_prefix("diff --git ") {
            in_hunk = false;
            let name = git_header_path(rest);
            let old = quoted_path(&format!("a/{root}/{name}"));
            let new = quoted_path(&format!("b/{root}/{name}"));
            format!("diff --git {old} {new}")
        } else if in_hunk || line.starts_with("@@") {
            in_hunk = true;
            out.push_str(raw);
            continue;
        } else if let Some((prefix, path)) = line.split_once(' ') {
            match prefix {
                "---" | "+++" if path != "/dev/null" => {
                    let side = if prefix == "---" { 'a' } else { 'b' };
                    let path = quoted_path(&format!("{side}/{root}/{}", side_path(path)));
                    format!("{prefix} {path}")
                }
                "rename" => {
                    let (direction, path) = path.split_once(' ').unwrap_or_default();
                    format!("rename {direction} {}", absolute(path))
                }
                _ => line.to_string(),
            }
        } else {
            line.to_string()
        };
        out.push_str(&rebased);
        out.push('\n');
    }
    out
}

fn absolute(path: &Path) -> Result<std::path::PathBuf, String> {
    if let Ok(resolved) = std::fs::canonicalize(path) {
        return Ok(resolved);
    }
    // A file that does not exist yet: resolve its folder instead.
    let absolute = std::path::absolute(path).map_err(|err| format!("{}: {err}", path.display()))?;
    match (absolute.parent(), absolute.file_name()) {
        (Some(parent), Some(name)) => std::fs::canonicalize(parent)
            .map(|parent| parent.join(name))
            .map_err(|err| format!("{}: {err}", parent.display())),
        _ => Err(format!("{}: not a file path", path.display())),
    }
}

fn git_line(dir: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .ok()?;
    let line = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (output.status.success() && !line.is_empty()).then_some(line)
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(root, &path, out);
        } else if let Ok(rel) = path.strip_prefix(root) {
            out.push(rel.to_path_buf());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PATCH: &str = "\
diff --git a/src/a.rs b/src/a.rs
index 111..222 100644
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,3 +1,4 @@
 fn a() {
-    old();
+    new();
+    more();
 }
diff --git a/new.txt b/new.txt
new file mode 100644
--- /dev/null
+++ b/new.txt
@@ -0,0 +1 @@
+hello
diff --git a/img.png b/img.png
Binary files a/img.png and b/img.png differ
";

    #[test]
    fn parses_files_counts_and_hunks() {
        let diff = parse(DiffSource::Worktree, PATCH);
        assert_eq!(diff.files.len(), 3);
        assert_eq!(diff.files[0].path, "src/a.rs");
        assert_eq!(diff.files[0].kind, FileChangeKind::Modified);
        assert!(diff.files[0].fingerprint.is_some(), "legacy text hunk");
        assert_eq!((diff.files[0].added, diff.files[0].removed), (2, 1));
        assert_eq!(diff.files[0].lines[0], "@@ -1,3 +1,4 @@");
        assert_eq!(diff.files[0].lines.len(), 6);
        assert_eq!(diff.files[1].path, "new.txt");
        assert_eq!(diff.files[1].kind, FileChangeKind::Added);
        assert_eq!(diff.files[1].added, 1);
        assert!(diff.files[2].binary);
        assert!(diff.files[2].fingerprint.is_none(), "legacy binary summary");
        assert_eq!(diff.viewed_count(), 0);
        assert_eq!(diff.summary(), "+3 −1 · 3 files");
        assert!(!diff.truncated);
    }

    #[test]
    fn caps_kept_lines_but_counts_all() {
        let mut patch = String::from("diff --git a/x b/x\n+++ b/x\n@@ -0,0 +1 @@\n");
        for _ in 0..MAX_PATCH_LINES + 10 {
            patch.push_str("+line\n");
        }
        let diff = parse(DiffSource::Branch, &patch);
        assert!(diff.truncated);
        assert_eq!(diff.files[0].added, MAX_PATCH_LINES + 10);
        assert_eq!(diff.files[0].lines.len(), MAX_PATCH_LINES);
        patch.push_str("+changed below the cap\n");
        patch.push_str("diff --git a/later b/later\n@@ -1 +1 @@\n-old\n+new\n");
        let changed = parse(DiffSource::Branch, &patch);
        assert_ne!(diff.files[0].fingerprint, changed.files[0].fingerprint);
        assert_eq!(diff.files[0].lines, changed.files[0].lines);
        assert_eq!(changed.files.len(), 2);
        assert!(changed.files[0].truncated);
        assert!(!changed.files[1].truncated);
        assert_eq!(changed.files[1].lines, ["@@ -1 +1 @@", "-old", "+new"]);
        assert_eq!((changed.files[1].added, changed.files[1].removed), (1, 1));
        assert!(changed.files[1].fingerprint.is_some());
    }

    #[test]
    fn overlapping_paths_use_the_first_baseline() {
        let diff = parse(
            DiffSource::External,
            concat!(
                "diff --git a//outside/x b//outside/x\n@@ -1 +1 @@\n-first\n+new\n",
                "diff --git a//outside/x b//outside/x\n@@ -1 +1 @@\n-second\n+new\n",
            ),
        );
        assert_eq!(diff.files.len(), 1);
        assert_eq!(diff.files[0].path, "/outside/x");
        assert_eq!(diff.files[0].lines[1], "-first");
    }

    #[test]
    fn backups_diff_against_current_files() {
        let root = tempfile::tempdir().unwrap();
        let backups = root.path().join("backups");
        let work = root.path().join("work");
        std::fs::create_dir_all(backups.join("src")).unwrap();
        std::fs::create_dir_all(work.join("src")).unwrap();
        std::fs::write(backups.join("src/a.txt"), "one\ntwo\n").unwrap();
        std::fs::write(work.join("src/a.txt"), "one\nthree\n").unwrap();
        std::fs::write(backups.join("gone.txt"), "bye\n").unwrap();
        std::fs::write(backups.join("same.txt"), "x\n").unwrap();
        std::fs::write(work.join("same.txt"), "x\n").unwrap();
        let diff = parse(DiffSource::Backups, &backups_patch(&backups, &work));
        let paths: Vec<_> = diff.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["gone.txt", "src/a.txt"]);
        assert_eq!((diff.files[0].added, diff.files[0].removed), (0, 1));
        assert_eq!(diff.files[0].kind, FileChangeKind::Deleted);
        assert_eq!((diff.files[1].added, diff.files[1].removed), (1, 1));
        assert!(diff.files.iter().all(|file| file.fingerprint.is_some()));
    }

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .current_dir(dir)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    #[cfg(unix)]
    #[test]
    fn git_review_diff_reports_full_metadata_even_without_hunks() {
        use FileChangeKind::*;
        use std::fs;
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let repo = root.path();
        let old = "résumé old\tname";
        let new = "résumé new\tname";
        let binary = "looks and /dev/null";
        git(repo, &["init", "-q"]);
        fs::write(repo.join(old), "rename me\n").unwrap();
        fs::write(repo.join("remove"), "delete me\n").unwrap();
        fs::write(repo.join("chmod"), "executable\n").unwrap();
        fs::create_dir_all(repo.join("looks and /dev")).unwrap();
        fs::write(repo.join(binary), b"\0old").unwrap();
        fs::create_dir(repo.join("x b")).unwrap();
        fs::write(repo.join("x b/deleted"), b"\0deleted").unwrap();
        fs::write(repo.join("type"), "plain file\n").unwrap();
        git(repo, &["add", "."]);
        git(repo, &["commit", "-qm", "base"]);

        git(repo, &["mv", old, new]);
        fs::remove_file(repo.join("remove")).unwrap();
        fs::remove_file(repo.join("x b/deleted")).unwrap();
        fs::set_permissions(repo.join("chmod"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(repo.join(binary), b"\0new").unwrap();
        fs::write(repo.join("add"), "add me\n").unwrap();
        fs::remove_file(repo.join("type")).unwrap();
        std::os::unix::fs::symlink("target", repo.join("type")).unwrap();
        git(repo, &["add", "."]);

        let read = || {
            parse(
                DiffSource::Worktree,
                &review_diff(repo, &["HEAD", "--"]).unwrap(),
            )
        };
        let diff = read();
        let file = |path| diff.files.iter().find(|f| f.path == path).unwrap();
        assert_eq!(diff.files.len(), 7);
        assert_eq!(file("add").kind, Added);
        assert_eq!(file("remove").kind, Deleted);
        assert_eq!(file("x b/deleted").kind, Deleted);
        assert!(file("x b/deleted").binary);
        assert_eq!(file("chmod").kind, Modified);
        assert!(file("chmod").lines.is_empty());
        assert_eq!(file("type").kind, Modified);
        assert_eq!((file("type").added, file("type").removed), (1, 1));
        assert_eq!(file(new).kind, Renamed);
        assert_eq!(file(new).old_path.as_deref(), Some(old));
        assert_eq!((file(new).added, file(new).removed), (0, 0));
        assert_eq!(file(binary).kind, Modified);
        assert!(file(binary).binary);
        assert!(diff.files.iter().all(|file| file.fingerprint.is_some()));

        fs::write(repo.join(binary), b"\0fix").unwrap();
        let revised = read();
        for file in &revised.files {
            let original = diff.files.iter().find(|old| old.path == file.path).unwrap();
            assert_eq!(
                file.fingerprint == original.fingerprint,
                file.path != binary
            );
        }
    }

    #[test]
    fn partial_legacy_binary_ids_and_unknown_changes_are_unmarkable() {
        let patch = "\
diff --git \"a/a\\tb\" \"b/a\\tb\"
index 12ab..34cd 100644
Binary files \"a/a\\tb\" and \"b/a\\tb\" differ
diff --git a/unknown b/unknown
";
        let diff = parse(DiffSource::Snapshot, patch);
        assert_eq!(diff.files[0].path, "a\tb");
        assert_eq!(diff.files[0].kind, FileChangeKind::Modified);
        assert_eq!(diff.files[1].kind, FileChangeKind::Unknown);
        assert!(diff.files.iter().all(|file| file.fingerprint.is_none()));
    }

    #[test]
    fn tracked_outside_files_and_checkouts_diff_by_absolute_path() {
        let root = tempfile::tempdir().unwrap();
        let root_path = std::fs::canonicalize(root.path()).unwrap();
        let store = root_path.join("store");
        let outside = root_path.join("outside");
        let repo = root_path.join("repo");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(outside.join("conf.txt"), "a\nb\n").unwrap();
        git(&repo, &["init", "-q"]);
        std::fs::write(repo.join("main.go"), "x\ny\n").unwrap();
        std::fs::write(repo.join("old.txt"), "file for rename\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "base"]);

        assert!(track_external(&store, &outside).is_err(), "plain folder");
        track_external(&store, &outside.join("conf.txt")).unwrap();
        track_external(&store, &outside.join("new.txt")).unwrap();
        track_external(&store, &repo).unwrap();
        // The agent edits the file, then tracking again must keep the original.
        std::fs::write(outside.join("conf.txt"), "a\nc\n").unwrap();
        let again = track_external(&store, &outside.join("conf.txt")).unwrap();
        assert!(again.ends_with("(already tracked)"), "{again}");
        std::fs::write(outside.join("new.txt"), "fresh\n").unwrap();
        std::fs::write(repo.join("main.go"), "x\n").unwrap();
        git(&repo, &["commit", "-qam", "drop y"]);
        git(&repo, &["mv", "old.txt", "renamed é.txt"]);
        std::fs::write(repo.join("extra.go"), "z\n").unwrap();

        let diff = parse(DiffSource::External, &external_patch(&store));
        let counts: Vec<_> = diff
            .files
            .iter()
            .map(|f| (f.path.clone(), f.added, f.removed))
            .collect();
        let abs = |path: &Path| path.display().to_string();
        assert_eq!(
            counts,
            [
                (abs(&outside.join("conf.txt")), 1, 1),
                (abs(&outside.join("new.txt")), 1, 0),
                (abs(&repo.join("main.go")), 0, 1),
                (abs(&repo.join("renamed é.txt")), 0, 0),
                (abs(&repo.join("extra.go")), 1, 0),
            ]
        );
        let renamed = &diff.files[3];
        assert_eq!(renamed.kind, FileChangeKind::Renamed);
        assert_eq!(renamed.old_path, Some(abs(&repo.join("old.txt"))));
        assert!(diff.files.iter().all(|file| file.fingerprint.is_some()));
    }
}
