//! The lines a run's edits changed, found by comparing each edited file with what it held
//! before: at the start of the run, or after the edit of it that was compared last. Providers
//! say which files they changed but not always how.

use std::collections::HashMap;
use std::fs;
use std::io::{self, Read as _};
use std::sync::Arc;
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

/// The files one run has edited, as they were when last compared.
#[derive(Debug)]
pub struct FileVersions {
    store: Arc<CheckpointStore>,
    /// The workspace's files at the start of the run.
    before: FileBoundary,
    flavor: Flavor,
    seen: HashMap<String, Content>,
    held: usize,
}

impl FileVersions {
    /// The versions of a run that started at `before`, a boundary of `store`.
    pub fn new(store: Arc<CheckpointStore>, before: FileBoundary, flavor: Flavor) -> FileVersions {
        FileVersions {
            store,
            before,
            flavor,
            seen: HashMap::new(),
            held: 0,
        }
    }

    /// The changes of one tool call that has ended, with the true lines wherever a file's
    /// content before and now is known and differs. The provider's change is kept elsewhere.
    pub fn compare(&mut self, changes: &[ToolChange]) -> Vec<ToolChange> {
        let started = Instant::now();
        let mut compared = Vec::new();
        let mut result = Vec::new();
        for (index, change) in changes.iter().enumerate() {
            let path = (index < CALL_FILES && started.elapsed() < CALL_TIME)
                .then(|| self.relative(&change.path))
                .flatten();
            let Some(path) = path else {
                result.push(change.clone());
                continue;
            };
            // A second entry for the same file would count its lines twice.
            if compared.contains(&path) {
                continue;
            }
            match self.compare_file(&path, &change.path) {
                Some(better) => {
                    result.push(better);
                    compared.push(path);
                }
                None => result.push(change.clone()),
            }
        }
        result
    }

    /// The change of the file at `path` since it was last seen, under the name the provider
    /// gives it.
    fn compare_file(&mut self, path: &str, name: &str) -> Option<ToolChange> {
        if !self.seen.contains_key(path) && self.seen.len() >= RUN_FILES {
            return None;
        }
        let now = self.current(path);
        let before = match self.seen.remove(path) {
            Some(seen) => {
                self.held -= size(&seen);
                seen
            }
            None => self.store.content_at(&self.before, path),
        };
        let change = match (&before, &now) {
            (Some(before), Some(now)) if before != now => {
                Some(ToolChange::between(name, before.as_deref(), now.as_deref()))
            }
            _ => None,
        };
        // What is not remembered is unknown from here on: the start of the run would show
        // the earlier edits again.
        let kept = if self.held + size(&now) > RUN_BYTES {
            None
        } else {
            now
        };
        self.held += size(&kept);
        self.seen.insert(path.to_string(), kept);
        // Counts are missing where the comparison ran out of time.
        change.filter(|change| change.added.is_some())
    }

    /// `path`, as a provider names it, within the workspace and written with `/`.
    fn relative(&self, path: &str) -> Option<String> {
        let root = &self.store.workspace;
        let absolute = self.flavor.resolve(root, &[root, path]);
        // A provider may name the folder the workspace's links lead to.
        let real = fs::canonicalize(root)
            .ok()
            .map(|real| strip_verbatim_prefix(&real.to_string_lossy()));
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

fn size(content: &Content) -> usize {
    content.iter().flatten().map(String::len).sum()
}
