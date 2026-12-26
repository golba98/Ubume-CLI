//! Long tool results. References: `dsh-spill-policy`, `dsh-spill-local` and the `TextRetainer`
//! of `dsh-output-retention`. Lengths are bytes of UTF-8.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::UNIX_EPOCH;

use sha2::{Digest, Sha256};
use ubume_core::Host;
use ubume_core::clock::Millis;
use ubume_core::config::atomic_file::write_text_file_if_absent;
use ubume_core::terminal::external_editor::temp_dir;

use super::sys;
use crate::message::ContentBlock;
use crate::tool::{SPILL_HINT, SpillStore};

/// The longest result a model gets whole.
const MAX_INLINE_BYTES: usize = 50_000;

/// How long a saved result is kept.
const KEPT_MILLIS: f64 = 30.0 * 86_400_000.0;

const ROOT_PREFIX: &str = "dsh-spill-";

/// Saved results, in a folder of this process's own under the temporary folder.
pub struct SpillFiles {
    host: Host,
    root: OnceLock<String>,
}

impl SpillFiles {
    pub fn new(host: &Host) -> SpillFiles {
        SpillFiles {
            host: host.clone(),
            root: OnceLock::new(),
        }
    }

    fn root(&self) -> Result<&str, String> {
        if let Some(root) = self.root.get() {
            return Ok(root);
        }
        let random = uuid::Uuid::new_v4().simple().to_string();
        let root = self.host.join(&[
            &temp_dir(&self.host),
            &format!("dsh-spill-{}", &random[..6]),
        ]);
        sys::create_private_dir(root.as_ref()).map_err(|error| error.to_string())?;
        Ok(self.root.get_or_init(|| root))
    }
}

impl SpillFiles {
    /// The harness's sweep at startup: deletes results saved more than 30 days before `now`, in
    /// every folder of this user's under the temporary folder that a run made for them, and the
    /// folders this leaves empty. It never follows a link, leaves alone what it did not make, and
    /// gives up silently on what it cannot read or delete.
    pub fn sweep(&self, now: Millis) {
        let own = self.root.get().and_then(|root| fs::canonicalize(root).ok());
        let Ok(entries) = fs::read_dir(temp_dir(&self.host)) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let random = name
                .to_str()
                .and_then(|name| name.strip_prefix(ROOT_PREFIX));
            let made = random.is_some_and(|random| {
                random.len() == 6 && random.bytes().all(|byte| byte.is_ascii_alphanumeric())
            });
            if let Some(root) = made.then(|| trusted_root(&entry.path())).flatten() {
                // This run goes on writing into its own.
                let ours = own.as_ref() == Some(&root);
                sweep_root(&root, now - KEPT_MILLIS, !ours);
            }
        }
    }
}

/// `resolveRoot`: the real path of a folder that nobody else can put something else in.
fn trusted_root(path: &Path) -> Option<PathBuf> {
    let found = fs::symlink_metadata(path).ok()?;
    if !found.is_dir() || !sys::is_private(&found) {
        return None;
    }
    let real = fs::canonicalize(path).ok()?;
    let found = fs::symlink_metadata(&real).ok()?;
    let safe = found.is_dir() && sys::is_private(&found) && sys::has_protected_ancestors(&real);
    safe.then_some(real)
}

fn sweep_root(root: &Path, cutoff: Millis, prune: bool) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let mut empty = true;
    for entry in entries {
        let emptied = entry.is_ok_and(|entry| {
            let name = entry.file_name();
            let digits = name.to_str().and_then(|name| name.strip_prefix("session-"));
            let session = digits.is_some_and(|digits| {
                digits.len() == 12
                    && digits
                        .bytes()
                        .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            });
            let folder = entry.path();
            // Not followed: a link is no folder.
            session
                && fs::symlink_metadata(&folder)
                    .is_ok_and(|found| found.is_dir() && sys::is_private(&found))
                && sweep_session(&folder, cutoff)
                && fs::remove_dir(&folder).is_ok()
        });
        empty &= emptied;
    }
    if prune && empty {
        let _ = fs::remove_dir(root);
    }
}

/// Deletes the old files of one session; true when nothing is left.
fn sweep_session(folder: &Path, cutoff: Millis) -> bool {
    let Ok(entries) = fs::read_dir(folder) else {
        return false;
    };
    let mut empty = true;
    for entry in entries {
        let Ok(path) = entry.map(|entry| entry.path()) else {
            empty = false;
            continue;
        };
        let Ok(found) = fs::symlink_metadata(&path) else {
            empty = false;
            continue;
        };
        let modified = found.modified().ok().and_then(|time| {
            let since = time.duration_since(UNIX_EPOCH).ok()?;
            Some(since.as_secs_f64() * 1000.0)
        });
        if found.is_file() && modified.is_some_and(|modified| modified < cutoff) {
            let _ = fs::remove_file(&path);
        } else {
            empty = false;
        }
    }
    empty
}

/// `encodeSegment`: one safe file name, whatever the text.
fn encode_segment(raw: &str) -> String {
    match raw {
        "" => return "~".to_string(),
        "." => return "~002E".to_string(),
        ".." => return "~002E~002E".to_string(),
        _ => {}
    }
    raw.encode_utf16()
        .map(|unit| match u8::try_from(unit) {
            Ok(byte) if byte.is_ascii_alphanumeric() || b"._-".contains(&byte) => {
                char::from(byte).to_string()
            }
            _ => format!("~{unit:04X}"),
        })
        .collect()
}

impl SpillStore for SpillFiles {
    fn save(
        &self,
        session_id: &str,
        suggested_name: &str,
        content: &str,
    ) -> Result<String, String> {
        let session: String = Sha256::digest(session_id.as_bytes())
            .iter()
            .take(6)
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let random = uuid::Uuid::new_v4().simple().to_string();
        let path = self.host.join(&[
            self.root()?,
            &format!("session-{session}"),
            &format!("{}-{}", &random[..12], encode_segment(suggested_name)),
        ]);
        match write_text_file_if_absent(path.as_ref(), content) {
            Ok(true) => Ok(path),
            Ok(false) => Err(format!("{path} exists")),
            Err(error) => Err(error.to_string()),
        }
    }
}

/// `TextDecoder` takes a byte order mark off the start of what it decodes.
fn decoded(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

/// The two ends of `text`, at most `budget` bytes together and cut between characters, and how
/// many bytes are left out. Each end is decoded on its own.
fn ends(text: &str, budget: usize) -> (String, usize) {
    if text.len() <= budget {
        return (decoded(text).to_string(), 0);
    }
    let mut head = budget.div_ceil(2);
    while !text.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = text.len() - budget / 2;
    while !text.is_char_boundary(tail) {
        tail += 1;
    }
    let kept = [decoded(&text[..head]), decoded(&text[tail..])].concat();
    (kept, tail - head)
}

fn notice(omitted: usize, path: &str) -> String {
    let omitted = match omitted {
        0 => String::new(),
        count => format!("Omitted {count} bytes."),
    };
    format!("({omitted} Full formatted result stored at: {path}. {SPILL_HINT})")
}

/// The result as the model gets it: whole, or its two ends and where the rest is. A result that
/// is not all text, one of `read`, and one that cannot be saved stay whole.
pub fn fit(
    content: Vec<ContentBlock>,
    tool: &str,
    session_id: &str,
    store: &dyn SpillStore,
) -> Vec<ContentBlock> {
    if tool == "read" {
        return content;
    }
    let mut text = String::new();
    for block in &content {
        match block {
            ContentBlock::Text { text: part } => text.push_str(part),
            _ => return content,
        }
    }
    if text.len() <= MAX_INLINE_BYTES {
        return content;
    }
    let Ok(path) = store.save(session_id, &format!("{tool}.txt"), &text) else {
        return content;
    };
    let reserve = notice(text.len(), &path).len() + 2;
    let (preview, omitted) = ends(&text, MAX_INLINE_BYTES.saturating_sub(reserve));
    let notice = notice(omitted, &path);
    let replaced = if preview.is_empty() {
        notice
    } else {
        format!("{preview}\n\n{notice}")
    };
    if replaced.len() > MAX_INLINE_BYTES {
        return content;
    }
    vec![ContentBlock::text(replaced)]
}
