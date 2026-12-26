//! The lines a run's edits changed, found by comparing each edited file with what it held
//! before: at the start of the run, or after the edit of it that was compared last. Providers
//! say which files they changed but not always how.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Read as _};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use super::tool_details::ToolChange;
use crate::path::Flavor;
use crate::workspace::checkpoints::{CheckpointStore, FileBoundary};
use crate::workspace::workspace_files::{FILE_TEXT_LIMIT, contained_file};
use crate::workspace::workspace_root::strip_verbatim_prefix;

/// The most files compared for one tool call.
const CALL_FILES: usize = 20;
/// Once this long has passed, the remaining files of a call are not compared.
const CALL_TIME: Duration = Duration::from_secs(2);
/// The most files one run remembers.
const RUN_FILES: usize = 1000;
/// The most bytes of their text it remembers.
const RUN_BYTES: usize = 32 * FILE_TEXT_LIMIT;

/// What a file holds: `Some(None)` when it is not there, `None` when that is not known.
type Content = Option<Option<String>>;

/// The entries of a call's changes that comparing replaces, by the name the provider gave:
/// with the true change, or with nothing for another name of a file replaced already.
pub type Found = Vec<(String, Option<ToolChange>)>;

/// The files of one call as they were read, before anything is made of them.
#[derive(Debug)]
pub struct Reading(Vec<FileRead>);

#[derive(Debug)]
struct FileRead {
    path: String,
    /// The provider's names for the file in this call.
    names: Vec<String>,
    /// Whether the provider said anything about its lines.
    said: bool,
    /// Whether what it said is exact: both counts, and a number on every line.
    exact: bool,
    change: Option<ToolChange>,
    now: Content,
}

/// The files one run has edited, as they were when last compared.
#[derive(Debug)]
pub struct FileVersions {
    store: Arc<CheckpointStore>,
    /// The workspace's files at the start of the run.
    before: FileBoundary,
    flavor: Flavor,
    /// The folder the workspace's links lead to.
    real_root: OnceLock<Option<String>>,
    seen: HashMap<String, Content>,
    held: usize,
    /// Files of calls left as the provider had them because a later call edited them too,
    /// with whether one of those said anything about its lines.
    left: HashMap<String, bool>,
}

impl FileVersions {
    /// The versions of a run that started at `before`, a boundary of `store`.
    pub fn new(store: Arc<CheckpointStore>, before: FileBoundary, flavor: Flavor) -> FileVersions {
        FileVersions {
            store,
            before,
            flavor,
            real_root: OnceLock::new(),
            seen: HashMap::new(),
            held: 0,
            left: HashMap::new(),
        }
    }

    /// Reads and compares the files of one tool call that has ended. It takes time, so it
    /// is for a thread of its own; [`FileVersions::settle`] says what comes of it.
    pub fn read(&self, changes: &[ToolChange]) -> Reading {
        let started = Instant::now();
        let mut reads: Vec<FileRead> = Vec::new();
        // The folder without Git is listed once for the call.
        let mut walked = None;
        for change in changes.iter().take(CALL_FILES) {
            if started.elapsed() >= CALL_TIME {
                break;
            }
            let Some(path) = self.relative(&change.path) else {
                continue;
            };
            let counted = [change.added, change.removed];
            let said = counted.iter().any(Option::is_some) || !change.lines.is_empty();
            let exact = counted.iter().all(Option::is_some)
                && change.lines.iter().all(|line| line.number.is_some());
            if let Some(read) = reads.iter_mut().find(|read| read.path == path) {
                read.names.push(change.path.clone());
                read.said |= said;
                read.exact &= exact;
                continue;
            }
            if !self.seen.contains_key(&path) && self.seen.len() + reads.len() >= RUN_FILES {
                continue;
            }
            let now = self.current(&path);
            // Nothing is made of an exact change but that its file has been seen.
            let better = (!exact)
                .then(|| self.compare(&path, &change.path, &now, &mut walked))
                .flatten();
            reads.push(FileRead {
                path,
                names: vec![change.path.clone()],
                said,
                exact,
                change: better,
                now,
            });
        }
        Reading(reads)
    }

    /// What `reading` changes in its call. `later` holds the changes of the calls that have
    /// ended since and are still to be compared: their edits may be on disk already, so a
    /// file they name is left to the last of them.
    ///
    /// An edit that is on disk but not reported yet shows in the lines of the call before it.
    pub fn settle<'a>(
        &mut self,
        reading: Reading,
        later: impl IntoIterator<Item = &'a ToolChange>,
    ) -> Found {
        let later: HashSet<String> = later
            .into_iter()
            .filter_map(|change| self.relative(&change.path))
            .collect();
        let mut found = Found::new();
        for read in reading.0 {
            if later.contains(&read.path) {
                *self.left.entry(read.path).or_default() |= read.said;
                continue;
            }
            // The lines since calls that were left out are theirs too: they are only this
            // call's to show when none of them said its own.
            let wanted = match self.left.remove(&read.path) {
                Some(earlier) => !earlier && !read.said,
                None => !read.exact,
            };
            self.remember(read.path, read.now);
            if let Some(change) = read.change.filter(|_| wanted) {
                let first = &read.names[0];
                for name in read.names.iter().filter(|name| *name != first) {
                    found.push((name.clone(), None));
                }
                found.push((first.clone(), Some(change)));
            }
        }
        found
    }

    /// The change of the file at `path` since it was last seen, under the name the provider
    /// gives it.
    fn compare(
        &self,
        path: &str,
        name: &str,
        now: &Content,
        walked: &mut Option<Vec<String>>,
    ) -> Option<ToolChange> {
        let start;
        let before = match self.seen.get(path) {
            Some(seen) => seen,
            None => {
                start = self.store.content_at(&self.before, path, walked);
                &start
            }
        };
        let change = match (before, now) {
            (Some(before), Some(now)) if before != now => {
                ToolChange::between(name, before.as_deref(), now.as_deref())
            }
            _ => return None,
        };
        // Counts are missing where the comparison ran out of time.
        change.added.is_some().then_some(change)
    }

    fn remember(&mut self, path: String, now: Content) {
        self.held -= self.seen.get(&path).map_or(0, size);
        // What is not remembered is unknown from here on: the start of the run would show
        // the earlier edits again.
        let kept = if self.held + size(&now) > RUN_BYTES {
            None
        } else {
            now
        };
        self.held += size(&kept);
        self.seen.insert(path, kept);
    }

    /// `path`, as a provider names it, within the workspace and written with `/`.
    fn relative(&self, path: &str) -> Option<String> {
        let root = &self.store.workspace;
        let absolute = self.flavor.resolve(root, &[root, path]);
        // A provider may name the folder the workspace's links lead to.
        let real = self.real_root.get_or_init(|| {
            fs::canonicalize(root)
                .ok()
                .map(|real| strip_verbatim_prefix(&real.to_string_lossy()))
        });
        std::iter::once(root.as_str())
            .chain(real.as_deref())
            .map(|base| self.flavor.relative(root, base, &absolute))
            .find(|relative| {
                !relative.is_empty()
                    && relative != ".."
                    && !relative.starts_with(&format!("..{}", self.flavor.sep()))
                    && !self.flavor.is_absolute(relative)
            })
            .map(|relative| {
                relative
                    .split(self.flavor.sep())
                    .collect::<Vec<_>>()
                    .join("/")
            })
    }

    /// What the file holds now. Links are not followed, and the paths a prompt cannot attach
    /// (`.env` files among them) are not read.
    fn current(&self, path: &str) -> Content {
        let absolute = contained_file(&self.store.workspace, path, self.flavor).ok()?;
        match fs::symlink_metadata(&absolute) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Some(None),
            // Only a plain file is opened: a pipe would block.
            Ok(metadata) if metadata.is_file() => {}
            _ => return None,
        }
        let mut bytes = Vec::new();
        fs::File::open(&absolute)
            .ok()?
            .take(FILE_TEXT_LIMIT as u64 + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() > FILE_TEXT_LIMIT || bytes.contains(&0) {
            return None;
        }
        String::from_utf8(bytes).ok().map(Some)
    }
}

/// Puts what comparing found in place of what the provider said.
pub fn apply(found: &Found, changes: &mut Vec<ToolChange>) {
    let mut placed: HashSet<String> = HashSet::new();
    changes.retain_mut(|change| {
        match found.iter().find(|(name, _)| *name == change.path) {
            None => true,
            Some((_, None)) => false,
            // A name said twice stands for its file once.
            Some((_, Some(better))) => {
                let first = placed.insert(change.path.clone());
                if first {
                    change.clone_from(better);
                }
                first
            }
        }
    });
}

fn size(content: &Content) -> usize {
    content.iter().flatten().map(String::len).sum()
}
