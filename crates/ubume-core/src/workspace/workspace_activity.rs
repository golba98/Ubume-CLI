//! Which files a run changed, for display: snapshots of the workspace's files, the changes
//! between two snapshots with short line excerpts, totals for a finished run, and a tracker
//! that polls while a run is going.
//!
//! This is display only. Restoring files never relies on it; checkpoints hash exact bytes.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use indexmap::IndexMap;

use crate::clock::{Clock, Millis};
use crate::path::Flavor;
use crate::workspace::checkpoints::sys::{self, FileIdentity};
use crate::workspace::scratch_dir::SCRATCH_RELATIVE_DIR;
use crate::workspace::types::{
    RunActivitySummary, RunDiffLine, RunDiffLineKind, RunFileActivity, RunFileOperation,
};

/// How often the tracker looks, unless told otherwise.
pub const DEFAULT_POLL_INTERVAL_MS: f64 = 400.0;
/// The longest pause a slow scan backs off to.
const MAX_ADAPTIVE_POLL_INTERVAL_MS: f64 = 2000.0;
/// Files larger than this are tracked without their text.
const MAX_TRACKED_TEXT_BYTES: u64 = 128 * 1024;
/// Excerpts are only computed when both sides together have at most this many lines.
const MAX_DIFFABLE_LINE_COUNT: usize = 240;
/// Changed lines kept in an excerpt.
const MAX_DIFF_PREVIEW_LINES: usize = 6;
/// Changes kept as the most recent in a run summary.
const MAX_SUMMARY_ACTIVITY_ITEMS: usize = 6;

const IGNORED_DIRECTORY_NAMES: [&str; 14] = [
    ".cache",
    ".git",
    ".next",
    ".parcel-cache",
    ".turbo",
    ".vercel",
    ".yarn",
    "build",
    "coverage",
    "dist",
    "node_modules",
    "out",
    "temp",
    "tmp",
];

const BINARY_EXTENSIONS: [&str; 24] = [
    ".bmp", ".class", ".dll", ".dylib", ".exe", ".gif", ".ico", ".jar", ".jpeg", ".jpg", ".lockb",
    ".mp3", ".mp4", ".o", ".otf", ".pdf", ".png", ".so", ".ttf", ".wasm", ".webp", ".woff",
    ".woff2", ".zip",
];

/// One file as a display snapshot remembers it.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkspaceFileSnapshot {
    /// The path within the workspace, written with `/`.
    pub path: String,
    /// The modification time in milliseconds.
    pub mtime_ms: f64,
    /// The size in bytes.
    pub size: u64,
    /// The text with line breaks normalized, for text files of at most 128 KiB.
    pub content: Option<String>,
}

/// A display snapshot: every tracked file by its path, in the order the walk found them.
pub type WorkspaceSnapshot = IndexMap<String, WorkspaceFileSnapshot>;

#[derive(Debug, Clone)]
struct CachedFileContent {
    identity: FileIdentity,
    content: Option<String>,
}

/// File text remembered by absolute path and checked against the file's modification and
/// change times, size and inode, so a scan reads only files that changed. A change time is
/// part of the check because every write moves it, which catches a same-size rewrite within
/// one modification-time tick.
#[derive(Debug, Clone, Default)]
pub struct WorkspaceContentCache {
    entries: HashMap<String, CachedFileContent>,
}

impl WorkspaceContentCache {
    /// An empty cache.
    pub fn new() -> WorkspaceContentCache {
        WorkspaceContentCache::default()
    }

    /// How many files it remembers.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether it remembers nothing.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// The added and removed line counts of a change, with up to six changed lines.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextDiffExcerpt {
    /// Lines added.
    pub added_lines: u64,
    /// Lines removed.
    pub removed_lines: u64,
    /// The first changed lines; absent when the texts were too long to compare.
    pub diff_lines: Option<Vec<RunDiffLine>>,
}

fn should_track_text_content(path: &str, size: u64) -> bool {
    let lower = path.to_lowercase();
    let extension = lower.rfind('.').map_or("", |index| &lower[index..]);
    size <= MAX_TRACKED_TEXT_BYTES && !BINARY_EXTENSIONS.contains(&extension)
}

fn decode_tracked_content(bytes: &[u8]) -> Option<String> {
    if bytes.contains(&0) {
        return None;
    }
    Some(ubume_text::normalize_line_breaks(&String::from_utf8_lossy(bytes)).into_owned())
}

fn read_tracked_file_content(
    path: &str,
    identity: FileIdentity,
    cache: Option<&mut WorkspaceContentCache>,
) -> Result<Option<String>, std::io::Error> {
    if !should_track_text_content(path, identity.size) {
        return Ok(None);
    }
    if let Some(cached) = cache
        .as_ref()
        .and_then(|cache| cache.entries.get(path))
        .filter(|cached| cached.identity == identity)
    {
        return Ok(cached.content.clone());
    }
    let content = decode_tracked_content(&fs::read(path)?);
    if let Some(cache) = cache {
        cache.entries.insert(
            path.to_string(),
            CachedFileContent {
                identity,
                content: content.clone(),
            },
        );
    }
    Ok(content)
}

fn relative_path(flavor: Flavor, root: &str, path: &str) -> String {
    flavor
        .relative(root, root, path)
        .split(flavor.sep())
        .collect::<Vec<_>>()
        .join("/")
}

/// Whether a folder is left out of display tracking, by its name or as the scratch folder.
fn is_excluded_directory(flavor: Flavor, root: &str, child: &str, name: &str) -> bool {
    IGNORED_DIRECTORY_NAMES.contains(&name)
        || relative_path(flavor, root, child) == SCRATCH_RELATIVE_DIR
}

/// Captures the workspace's files for display, skipping excluded folders and never following
/// links. With a cache, files whose identity is unchanged since they were last read are not
/// read again, and files no longer seen are forgotten.
pub fn capture_workspace_snapshot(
    root: &str,
    flavor: Flavor,
    mut cache: Option<&mut WorkspaceContentCache>,
) -> WorkspaceSnapshot {
    let mut snapshot = WorkspaceSnapshot::new();
    let mut seen: HashSet<String> = HashSet::new();
    // A depth-first walk in listing order, as the reference's recursive walk visits folders.
    fn walk(
        root: &str,
        dir: &str,
        flavor: Flavor,
        snapshot: &mut WorkspaceSnapshot,
        seen: &mut HashSet<String>,
        cache: &mut Option<&mut WorkspaceContentCache>,
    ) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            let full = flavor.join(&[dir, &name]);
            if kind.is_dir() {
                if !is_excluded_directory(flavor, root, &full, &name) {
                    walk(root, &full, flavor, snapshot, seen, cache);
                }
                continue;
            }
            if !kind.is_file() {
                continue;
            }
            let Ok(metadata) = fs::metadata(&full) else {
                continue;
            };
            let identity = sys::file_identity(&metadata);
            let path = relative_path(flavor, root, &full);
            let Ok(content) = read_tracked_file_content(&full, identity, cache.as_deref_mut())
            else {
                continue;
            };
            snapshot.insert(
                path.clone(),
                WorkspaceFileSnapshot {
                    path,
                    mtime_ms: identity.mtime_ms,
                    size: identity.size,
                    content,
                },
            );
            seen.insert(full);
        }
    }
    walk(root, root, flavor, &mut snapshot, &mut seen, &mut cache);
    if let Some(cache) = cache {
        cache.entries.retain(|path, _| seen.contains(path));
    }
    snapshot
}

fn split_text_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<&str> = text.split('\n').collect();
    if lines.last() == Some(&"") {
        lines.pop();
    }
    lines
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiffKind {
    Equal,
    Added,
    Removed,
}

/// A longest-common-subsequence line diff, or `None` when the texts are too long to compare.
fn build_line_diff<'a>(before: &[&'a str], after: &[&'a str]) -> Option<Vec<(DiffKind, &'a str)>> {
    if before.len() + after.len() > MAX_DIFFABLE_LINE_COUNT {
        return None;
    }
    let columns = after.len() + 1;
    let mut matrix = vec![0u32; (before.len() + 1) * columns];
    let at = |row: usize, column: usize| row * columns + column;
    for row in (0..before.len()).rev() {
        for column in (0..after.len()).rev() {
            matrix[at(row, column)] = if before[row] == after[column] {
                1 + matrix[at(row + 1, column + 1)]
            } else {
                matrix[at(row + 1, column)].max(matrix[at(row, column + 1)])
            };
        }
    }
    let mut operations = Vec::new();
    let (mut row, mut column) = (0, 0);
    while row < before.len() && column < after.len() {
        if before[row] == after[column] {
            operations.push((DiffKind::Equal, before[row]));
            row += 1;
            column += 1;
        } else if matrix[at(row + 1, column)] >= matrix[at(row, column + 1)] {
            operations.push((DiffKind::Removed, before[row]));
            row += 1;
        } else {
            operations.push((DiffKind::Added, after[column]));
            column += 1;
        }
    }
    operations.extend(before[row..].iter().map(|line| (DiffKind::Removed, *line)));
    operations.extend(after[column..].iter().map(|line| (DiffKind::Added, *line)));
    Some(operations)
}

/// A short display diff of two texts: counts and up to six changed lines. Texts too long to
/// compare get counts of all their lines and no excerpt; identical texts give `None`.
pub fn create_text_diff_excerpt(before: &str, after: &str) -> Option<TextDiffExcerpt> {
    let before_lines = split_text_lines(before);
    let after_lines = split_text_lines(after);
    let Some(operations) = build_line_diff(&before_lines, &after_lines) else {
        return Some(TextDiffExcerpt {
            added_lines: after_lines.len() as u64,
            removed_lines: before_lines.len() as u64,
            diff_lines: None,
        });
    };
    let changed: Vec<RunDiffLine> = operations
        .iter()
        .filter_map(|(kind, text)| {
            let kind = match kind {
                DiffKind::Added => RunDiffLineKind::Added,
                DiffKind::Removed => RunDiffLineKind::Removed,
                DiffKind::Equal => return None,
            };
            Some(RunDiffLine {
                kind,
                text: (*text).to_string(),
            })
        })
        .collect();
    let added = changed
        .iter()
        .filter(|line| line.kind == RunDiffLineKind::Added)
        .count() as u64;
    let removed = changed.len() as u64 - added;
    if added == 0 && removed == 0 {
        return None;
    }
    Some(TextDiffExcerpt {
        added_lines: added,
        removed_lines: removed,
        diff_lines: Some(changed.into_iter().take(MAX_DIFF_PREVIEW_LINES).collect()),
    })
}

fn activity(
    path: &str,
    operation: RunFileOperation,
    detected_at: Millis,
    diff: Option<TextDiffExcerpt>,
) -> RunFileActivity {
    RunFileActivity {
        path: path.to_string(),
        operation,
        detected_at,
        added_lines: diff.as_ref().map(|diff| diff.added_lines),
        removed_lines: diff.as_ref().map(|diff| diff.removed_lines),
        diff_lines: diff.and_then(|diff| diff.diff_lines),
    }
}

/// The files created, modified and deleted between two display snapshots, sorted by path.
pub fn diff_workspace_snapshots(
    previous: &WorkspaceSnapshot,
    next: &WorkspaceSnapshot,
    detected_at: Millis,
) -> Vec<RunFileActivity> {
    let mut paths: Vec<&String> = previous.keys().chain(next.keys()).collect();
    paths.sort_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
    paths.dedup();
    let mut changes = Vec::new();
    for path in paths {
        match (previous.get(path), next.get(path)) {
            (None, Some(after)) => {
                let diff = create_text_diff_excerpt("", after.content.as_deref().unwrap_or(""));
                changes.push(activity(path, RunFileOperation::Created, detected_at, diff));
            }
            (Some(before), None) => {
                let diff = create_text_diff_excerpt(before.content.as_deref().unwrap_or(""), "");
                changes.push(activity(path, RunFileOperation::Deleted, detected_at, diff));
            }
            (Some(before), Some(after)) => {
                let metadata_changed =
                    before.mtime_ms != after.mtime_ms || before.size != after.size;
                if !metadata_changed && before.content == after.content {
                    continue;
                }
                let diff = match (&before.content, &after.content) {
                    (Some(left), Some(right)) => create_text_diff_excerpt(left, right),
                    _ => None,
                };
                changes.push(activity(
                    path,
                    RunFileOperation::Modified,
                    detected_at,
                    diff,
                ));
            }
            (None, None) => {}
        }
    }
    changes
}

/// Totals for a finished run's file changes with the six most recent; `None` when nothing
/// changed.
pub fn summarize_run_activity(activity: &[RunFileActivity]) -> Option<RunActivitySummary> {
    if activity.is_empty() {
        return None;
    }
    let count = |operation: RunFileOperation| {
        activity
            .iter()
            .filter(|item| item.operation == operation)
            .count() as u64
    };
    Some(RunActivitySummary {
        created: count(RunFileOperation::Created),
        modified: count(RunFileOperation::Modified),
        deleted: count(RunFileOperation::Deleted),
        total_activity_count: activity.len() as u64,
        recent: activity[activity.len().saturating_sub(MAX_SUMMARY_ACTIVITY_ITEMS)..].to_vec(),
    })
}

/// How a [`WorkspaceActivityTracker`] is set up.
#[derive(Debug, Clone)]
pub struct WorkspaceActivityTrackerOptions {
    /// The workspace to watch.
    pub root_dir: String,
    /// Its path rules.
    pub flavor: Flavor,
    /// Milliseconds between scans; slow scans back off further.
    pub poll_interval_ms: f64,
    /// The baseline; captured when the tracker starts if absent.
    pub initial_snapshot: Option<WorkspaceSnapshot>,
    /// A cache shared with the caller's own snapshots of the same run.
    pub content_cache: Option<Arc<Mutex<WorkspaceContentCache>>>,
}

impl WorkspaceActivityTrackerOptions {
    /// Watching `root_dir` every 400 ms from a baseline captured at start.
    pub fn new(root_dir: &str, flavor: Flavor) -> WorkspaceActivityTrackerOptions {
        WorkspaceActivityTrackerOptions {
            root_dir: root_dir.to_string(),
            flavor,
            poll_interval_ms: DEFAULT_POLL_INTERVAL_MS,
            initial_snapshot: None,
            content_cache: None,
        }
    }
}

/// A run's baseline and polling schedule for display activity. It does nothing by itself:
/// the owner calls [`WorkspaceActivityTracker::poll`] at [`WorkspaceActivityTracker::next_deadline`].
/// Scans never overlap; the next one is due one interval after the previous finished, or
/// twice the scan's duration for slow scans, at most two seconds.
#[derive(Debug)]
pub struct WorkspaceActivityTracker {
    root_dir: String,
    flavor: Flavor,
    poll_interval_ms: f64,
    previous: WorkspaceSnapshot,
    cache: Arc<Mutex<WorkspaceContentCache>>,
    next_poll: Option<Instant>,
}

fn after(instant: Instant, milliseconds: f64) -> Instant {
    instant + Duration::from_secs_f64(milliseconds.max(0.0) / 1000.0)
}

impl WorkspaceActivityTracker {
    /// Starts tracking: captures the baseline unless one is given, and schedules the first
    /// scan one interval after `clock`'s now.
    pub fn new(
        options: WorkspaceActivityTrackerOptions,
        clock: &dyn Clock,
    ) -> WorkspaceActivityTracker {
        let cache = options
            .content_cache
            .unwrap_or_else(|| Arc::new(Mutex::new(WorkspaceContentCache::new())));
        let previous = options.initial_snapshot.unwrap_or_else(|| {
            let mut cache = cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            capture_workspace_snapshot(&options.root_dir, options.flavor, Some(&mut cache))
        });
        WorkspaceActivityTracker {
            root_dir: options.root_dir,
            flavor: options.flavor,
            poll_interval_ms: options.poll_interval_ms,
            previous,
            cache,
            next_poll: Some(after(clock.instant(), options.poll_interval_ms)),
        }
    }

    /// When the next scan is due; `None` once stopped.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.next_poll
    }

    /// Scans if a scan is due and returns the changes since the previous scan, stamped with
    /// `clock`'s time, then schedules the next scan.
    pub fn poll(&mut self, clock: &dyn Clock) -> Vec<RunFileActivity> {
        let Some(due) = self.next_poll else {
            return Vec::new();
        };
        let started = clock.instant();
        if started < due {
            return Vec::new();
        }
        let next = {
            let mut cache = self
                .cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            capture_workspace_snapshot(&self.root_dir, self.flavor, Some(&mut cache))
        };
        let finished = clock.instant();
        let scan_ms = finished.saturating_duration_since(started).as_secs_f64() * 1000.0;
        let changes = diff_workspace_snapshots(&self.previous, &next, clock.now_ms());
        self.previous = next;
        let backoff = MAX_ADAPTIVE_POLL_INTERVAL_MS.min(scan_ms * 2.0);
        self.next_poll = Some(after(finished, self.poll_interval_ms.max(backoff)));
        changes
    }

    /// Stops tracking; no scan is due afterwards.
    pub fn stop(&mut self) {
        self.next_poll = None;
    }
}

/// A tracker polling on its own thread, reporting changes to a callback.
#[derive(Debug)]
pub struct WorkspaceActivityWatcher {
    stopped: Arc<AtomicBool>,
    wake: mpsc::Sender<()>,
    thread: Option<JoinHandle<()>>,
}

impl WorkspaceActivityWatcher {
    /// Starts a tracker on a thread that sleeps until each scan is due and calls
    /// `on_activity` with every non-empty set of changes. A callback that panics does not stop
    /// the polling.
    pub fn start(
        options: WorkspaceActivityTrackerOptions,
        clock: Arc<dyn Clock>,
        mut on_activity: impl FnMut(Vec<RunFileActivity>) + Send + 'static,
    ) -> WorkspaceActivityWatcher {
        let stopped = Arc::new(AtomicBool::new(false));
        let (wake, sleep) = mpsc::channel::<()>();
        let mut tracker = WorkspaceActivityTracker::new(options, clock.as_ref());
        let flag = Arc::clone(&stopped);
        let thread = std::thread::spawn(move || {
            while let Some(due) = tracker.next_deadline() {
                let wait = due.saturating_duration_since(clock.instant());
                match sleep.recv_timeout(wait) {
                    Err(RecvTimeoutError::Timeout) => {}
                    Ok(()) | Err(RecvTimeoutError::Disconnected) => {
                        if flag.load(Ordering::SeqCst) {
                            break;
                        }
                    }
                }
                if flag.load(Ordering::SeqCst) {
                    break;
                }
                let changes = tracker.poll(clock.as_ref());
                if flag.load(Ordering::SeqCst) {
                    break;
                }
                if !changes.is_empty() {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        on_activity(changes);
                    }));
                }
            }
        });
        WorkspaceActivityWatcher {
            stopped,
            wake,
            thread: Some(thread),
        }
    }

    /// Stops polling. A scan in progress reports nothing; returns once the thread ended.
    pub fn stop(&mut self) {
        self.stopped.store(true, Ordering::SeqCst);
        let _ = self.wake.send(());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for WorkspaceActivityWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}
