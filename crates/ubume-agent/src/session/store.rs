//! Sessions on disk. References: `dsh-session-persistence-jsonl` (files) and
//! `dsh-session-persistence` (what a load checks and repairs).
//!
//! `<DSH_HOME>/sessions/<project>/<id>/session.jsonl.zstd`. A new log appears whole, with the
//! first entries, by linking a synced temporary file into place; afterwards it is only added
//! to.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read as _, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::SystemTime;

use ubume_core::Host;
use ubume_core::node_error::path_error_message;
use ubume_core::path::Flavor;
use ubume_json::{Object, Value};

use super::codec::{self, Scanner, display, safe_count};
use super::paths::{encode_segment, project_key};
use super::restore;
use super::surface::Surface;
use super::{Saved, SessionError, SessionStore, StoredSession, sys};
use crate::event::{Event, SESSION_FORMAT_VERSION, SessionHeader};

const LOG: &str = "session.jsonl.zstd";
/// What every frame of a log starts with.
const MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];
const NOT_JSON: &str = "corrupt session log: header line is not valid JSON";
const NOT_HEADER: &str = "corrupt session log: first line is not a session header";
/// The uncompressed form, which the same root must not hold.
const PLAIN: &str = "session.jsonl";

/// The sessions of one harness home, in the harness's files.
pub struct JsonlStore {
    root: String,
    flavor: Flavor,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// Sessions created but not yet written: their file comes with their first entries.
    pending: HashMap<String, SessionHeader>,
    /// Logs with the start of a failed write at their end, and where it begins.
    unfinished: HashMap<PathBuf, u64>,
    root_checked: bool,
}

impl State {
    /// Cuts off what a failed write left at the end of a log, if that is still to be done.
    fn finish_undoing(&mut self, path: &Path) -> Result<(), SessionError> {
        if let Some(&length) = self.unfinished.get(path) {
            truncate(path, length).map_err(|error| failed(&error, "ftruncate", path))?;
            self.unfinished.remove(path);
        }
        Ok(())
    }

    /// Adds `content` to the end of the log at `path`, or leaves it as it was.
    fn add(&mut self, path: &Path, content: &[u8]) -> Result<(), SessionError> {
        self.finish_undoing(path)?;
        // Opened for appending, so that no byte already there can be written over.
        let mut file = OpenOptions::new()
            .append(true)
            .open(path)
            .map_err(|error| failed(&error, "open", path))?;
        let before = file
            .metadata()
            .map_err(|error| failed(&error, "fstat", path))?
            .len();
        let written = file.write_all(content).and_then(|()| file.sync_all());
        written.map_err(|error| {
            // A part of a batch would be read as damage, or its numbers twice.
            drop(file);
            if truncate(path, before).is_err() {
                self.unfinished.insert(path.to_path_buf(), before);
            }
            failed(&error, "write", path)
        })
    }

    /// Cuts off a torn frame and adds what has to follow.
    fn repair(&mut self, path: &Path, torn: Option<u64>, lines: &[u8]) -> Result<(), SessionError> {
        // The new frame is ready before anything is removed.
        let added = match lines {
            [] => None,
            lines => Some(frame(lines, path)?),
        };
        if let Some(torn) = torn {
            truncate(path, torn).map_err(|error| failed(&error, "ftruncate", path))?;
        }
        added.map_or(Ok(()), |added| self.add(path, &added))
    }
}

/// What a log holds and what opening it has to write.
struct Read {
    stored: StoredSession,
    /// Where a cut-off last frame starts.
    torn: Option<u64>,
    /// The lines to add: those read from the cut-off frame, then the ends of an open turn.
    repair: Vec<u8>,
}

/// What tells whether a file changed between two looks.
#[derive(PartialEq, Eq)]
struct Revision {
    length: u64,
    modified: Option<SystemTime>,
}

fn revision(path: &Path) -> Result<Revision, SessionError> {
    let metadata = fs::metadata(path).map_err(|error| failed(&error, "stat", path))?;
    Ok(Revision {
        length: metadata.len(),
        modified: metadata.modified().ok(),
    })
}

fn failed(error: &io::Error, syscall: &str, path: &Path) -> SessionError {
    SessionError::Failed(path_error_message(error, syscall, &path.to_string_lossy()))
}

/// Whether there is something at `path` that opens.
fn exists(path: &Path) -> Result<bool, SessionError> {
    match File::open(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(failed(&error, "open", path)),
    }
}

/// The folders (or files) directly in `folder`, links not followed. A missing folder has none.
fn entries(folder: &Path) -> Result<Vec<(PathBuf, fs::FileType)>, SessionError> {
    let read = match fs::read_dir(folder) {
        Ok(read) => read,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(failed(&error, "scandir", folder)),
    };
    let mut entries = Vec::new();
    for entry in read {
        let entry = entry.map_err(|error| failed(&error, "scandir", folder))?;
        let kind = entry
            .file_type()
            .map_err(|error| failed(&error, "scandir", folder))?;
        entries.push((entry.path(), kind));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(entries)
}

fn quoted(path: &Path) -> String {
    ubume_json::stringify(&path.to_string_lossy().into_owned().into())
}

fn encoding_mismatch(path: &Path) -> SessionError {
    SessionError::Failed(format!(
        "session artifact {} uses .jsonl, but this backend is configured for compression \"zstd\"; use a separate root or select the matching compression mode",
        quoted(path)
    ))
}

fn flat_layout(path: &Path) -> SessionError {
    SessionError::Failed(format!(
        "session artifact {} uses the unsupported flat-file layout; use a separate root or move it into a project/session directory before loading",
        quoted(path)
    ))
}

fn private_dir(folder: &Path) -> Result<(), SessionError> {
    ubume_core::config::atomic_file::create_private_dir_all(folder)
        .map_err(|error| failed(&error, "mkdir", folder))
}

fn sync_dir(folder: &Path) -> Result<(), SessionError> {
    sys::sync_dir(folder).map_err(|error| failed(&error, "fsync", folder))
}

/// One frame of the lines of `events`.
fn frame(text: &[u8], path: &Path) -> Result<Vec<u8>, SessionError> {
    codec::encode_frame(text).map_err(|error| failed(&error, "write", path))
}

fn lines(events: &[Event]) -> String {
    events
        .iter()
        .map(|event| codec::event_line(event) + "\n")
        .collect()
}

fn truncate(path: &Path, length: u64) -> io::Result<()> {
    let file = OpenOptions::new().write(true).open(path)?;
    if file.metadata()?.len() > length {
        file.set_len(length)?;
    }
    file.sync_all()
}

impl JsonlStore {
    /// The store in the harness home `dsh_home`.
    pub fn new(host: &Host, dsh_home: &str) -> JsonlStore {
        let flavor = host.flavor();
        JsonlStore {
            root: flavor.resolve(&host.cwd, &[dsh_home, "sessions"]),
            flavor,
            state: Mutex::default(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn project_dir(&self, cwd: Option<&str>) -> Option<String> {
        let name = match cwd {
            Some(cwd) => project_key(cwd)?,
            None => "_no-cwd".into(),
        };
        Some(self.flavor.join(&[&self.root, &name]))
    }

    /// Where the log of a session with this header belongs; `None` when it cannot name one.
    fn log_path(&self, cwd: Option<&str>, id: &str) -> Option<String> {
        let dir = self.project_dir(cwd)?;
        Some(self.flavor.join(&[&dir, &encode_segment(id)?, LOG]))
    }

    /// The file of the session with this header, whether or not it has been written yet.
    pub fn path_of(&self, header: &SessionHeader) -> Option<String> {
        self.log_path(header.cwd.as_deref(), &header.id)
    }

    /// Refuses a root that holds another layout or encoding, once.
    fn check_root(&self, state: &mut State) -> Result<(), SessionError> {
        if state.root_checked {
            return Ok(());
        }
        for (project, kind) in entries(Path::new(&self.root))? {
            if !kind.is_dir() {
                continue;
            }
            let found = entries(&project)?;
            let flat = found.iter().find(|(path, kind)| {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                kind.is_file() && (name.ends_with(".jsonl") || name.ends_with(".jsonl.zstd"))
            });
            if let Some((path, _)) = flat {
                return Err(flat_layout(path));
            }
            for (dir, kind) in found {
                if kind.is_dir() && exists(&dir.join(PLAIN))? {
                    return Err(encoding_mismatch(&dir.join(PLAIN)));
                }
            }
        }
        state.root_checked = true;
        Ok(())
    }

    /// The one log of `id`, whatever project it is in.
    fn find_log(&self, id: &str) -> Result<Option<PathBuf>, SessionError> {
        let encoded = encode_segment(id)
            .ok_or_else(|| SessionError::Failed("cannot encode an empty path segment".into()))?;
        let mut matches = Vec::new();
        for (project, kind) in entries(Path::new(&self.root))? {
            if !kind.is_dir() {
                continue;
            }
            for suffix in [".jsonl.zstd", ".jsonl"] {
                let flat = project.join(format!("{encoded}{suffix}"));
                if exists(&flat)? {
                    return Err(flat_layout(&flat));
                }
            }
            let dir = project.join(&encoded);
            if exists(&dir.join(PLAIN))? {
                return Err(encoding_mismatch(&dir.join(PLAIN)));
            }
            if exists(&dir.join(LOG))? {
                matches.push(dir.join(LOG));
            }
        }
        if matches.len() > 1 {
            return Err(SessionError::Failed(format!(
                "duplicate JSONL session id \"{id}\" appears in multiple project directories"
            )));
        }
        Ok(matches.pop())
    }

    /// Reads and checks a whole log without changing anything.
    fn read(&self, id: &str, path: &Path, bytes: &[u8]) -> Result<Read, SessionError> {
        let shown = path.to_string_lossy();
        let frames = codec::scan_frames(bytes).map_err(SessionError::Failed)?;
        let Some((&(start, end), rest)) = frames.complete.split_first() else {
            return Err(SessionError::Failed(
                "empty or header-less Zstandard session log".into(),
            ));
        };
        let decode = |start: usize, end: usize| {
            codec::decode_frame(&bytes[start..end]).map_err(|_| {
                SessionError::Failed(format!(
                    "corrupt Zstandard session log: frame at byte {start} failed validation"
                ))
            })
        };
        let header = decode(start, end)?;
        if header.iter().position(|&byte| byte == b'\n') != header.len().checked_sub(1) {
            return Err(SessionError::Failed(
                "corrupt Zstandard session log: first frame is not exactly one header line".into(),
            ));
        }
        let header = parse_header(&header[..header.len() - 1]).map_err(|error| match error {
            SessionError::Unsupported(message) => {
                SessionError::Unsupported(format!("{message} (raw log: {shown})"))
            }
            other => other,
        })?;

        let mut scanner = Scanner::default();
        for &(start, end) in rest {
            scanner
                .write(&decode(start, end)?)
                .map_err(SessionError::Failed)?;
        }
        if !scanner.is_clean() {
            return Err(SessionError::Failed(
                "corrupt Zstandard session log: complete frame contains a torn JSONL record".into(),
            ));
        }
        let committed = scanner.lines.len();
        if let Some(torn) = frames.torn {
            scanner
                .write(&codec::decode_prefix(&bytes[torn..]))
                .map_err(SessionError::Failed)?;
        }

        self.check_identity(id, path, &header)?;

        let invalid = |message: String| {
            SessionError::Failed(format!(
                "stored session \"{id}\" failed validation: Error: {message}"
            ))
        };
        let mut events = restore::upgrade(scanner.events, id).map_err(invalid)?;
        for event in &events {
            let kind = event
                .get("type")
                .map_or_else(|| "undefined".into(), display);
            let known = event
                .get("type")
                .and_then(Value::as_str)
                .is_some_and(restore::is_known);
            if !known && event.get("ignorable") != Some(&Value::Bool(true)) {
                let seq = event.get("seq").map_or_else(String::new, display);
                return Err(SessionError::Unsupported(format!(
                    "session \"{id}\" contains event type \"{kind}\" (seq {seq}) unknown to this harness and not marked ignorable; refusing to interpret the log — it was likely written by a newer harness (raw log: {shown})"
                )));
            }
        }
        if safe_count(header.get("seedLength")).unwrap_or(0) > events.len() as u64 {
            return Err(invalid(format!(
                "session \"{id}\" inherited event count exceeds its stored event count"
            )));
        }
        let closers = restore::closers(&events).map_err(|error| {
            SessionError::Failed(format!(
                "stored session \"{id}\" failed validation: {error}"
            ))
        })?;
        for closer in &closers {
            let seq = closer.get("seq").map_or_else(String::new, display);
            restore::check_message(closer, &format!("session event at seq {seq}"))
                .map_err(invalid)?;
        }

        let header = self.checked_header(&header).map_err(invalid)?;
        let mut repair = Vec::new();
        for line in &scanner.lines[committed..] {
            repair.extend_from_slice(line);
            repair.push(b'\n');
        }
        for closer in &closers {
            repair.extend_from_slice(ubume_json::stringify(closer).as_bytes());
            repair.push(b'\n');
        }
        events.extend(closers);
        let mut surface = Surface::default();
        let mut restored = Vec::with_capacity(events.len());
        for (index, value) in events.iter().enumerate() {
            let event = restore::to_event(value, index).map_err(invalid)?;
            surface.apply(&event, &restored).map_err(|message| {
                invalid(format!("invalid seed event at index {index}: {message}"))
            })?;
            restored.push(event);
        }
        Ok(Read {
            stored: StoredSession {
                header,
                events: restored,
            },
            torn: frames.torn.map(|torn| torn as u64),
            repair,
        })
    }

    /// The log must be the one its header names.
    fn check_identity(&self, id: &str, path: &Path, header: &Object) -> Result<(), SessionError> {
        let shown = path.to_string_lossy();
        let stored = header.get("id").and_then(Value::as_str).unwrap_or("");
        if stored != id {
            return Err(SessionError::Failed(format!(
                "corrupt session log \"{shown}\": requested id \"{id}\" does not match header id \"{stored}\""
            )));
        }
        let cwd = header.get("cwd");
        let expected = match cwd {
            None => self.log_path(None, id),
            Some(cwd) => cwd.as_str().and_then(|cwd| self.log_path(Some(cwd), id)),
        };
        let Some(expected) = expected else {
            return Err(SessionError::Failed(format!(
                "corrupt session log \"{shown}\": header id cannot name a storage path"
            )));
        };
        // Two spellings of one file on a filesystem that ignores case are the same log.
        let same = Path::new(&expected) == path
            || matches!(
                (fs::canonicalize(path), fs::canonicalize(&expected)),
                (Ok(a), Ok(b)) if a == b
            );
        if same {
            return Ok(());
        }
        Err(SessionError::Failed(format!(
            "corrupt session log \"{shown}\": header id \"{id}\" and cwd identify \"{expected}\""
        )))
    }

    /// The header of a restored session, checked as the reference's `Session` checks it.
    fn checked_header(&self, header: &Object) -> Result<SessionHeader, String> {
        let text = |key: &str| match header.get(key) {
            None => Ok(None),
            Some(Value::String(text)) => Ok(Some(text.clone())),
            Some(_) => Err(format!("session header {key} must be a string")),
        };
        let cwd = text("cwd")?;
        if let Some(cwd) = cwd.as_deref().filter(|cwd| !self.flavor.is_absolute(cwd)) {
            return Err(format!(
                "session header cwd must be an absolute path, got \"{cwd}\""
            ));
        }
        Ok(SessionHeader {
            version: SESSION_FORMAT_VERSION,
            id: text("id")?.unwrap_or_default(),
            created_at: header
                .get("createdAt")
                .and_then(Value::as_f64)
                .unwrap_or(0.0),
            cwd,
            parent_session: text("parentSession")?,
            seed_length: safe_count(header.get("seedLength")),
            origin: text("origin")?,
            delegation_depth: safe_count(header.get("delegationDepth")),
            agent_preset: text("agentPreset")?,
        })
    }

    /// Every log with its header, as the reference lists them (`listArtifacts`): a log without
    /// a header is passed over, and one that is damaged or out of place fails the listing.
    fn logs(&self) -> Result<Vec<(SessionHeader, PathBuf)>, SessionError> {
        let mut logs = Vec::new();
        let mut ids = HashSet::new();
        for (project, kind) in entries(Path::new(&self.root))? {
            if !kind.is_dir() {
                continue;
            }
            let found = entries(&project)?;
            let flat = found.iter().find(|(path, kind)| {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                kind.is_file() && (name.ends_with(".jsonl") || name.ends_with(".jsonl.zstd"))
            });
            if let Some((path, _)) = flat {
                return Err(flat_layout(path));
            }
            for (dir, _) in found.iter().filter(|(_, kind)| kind.is_dir()) {
                if exists(&dir.join(PLAIN))? {
                    return Err(encoding_mismatch(&dir.join(PLAIN)));
                }
                let path = dir.join(LOG);
                if !exists(&path)? {
                    continue;
                }
                let Some(line) = first_frame(&path)? else {
                    continue;
                };
                if line.iter().position(|&byte| byte == b'\n') != line.len().checked_sub(1) {
                    return Err(SessionError::Failed(
                        "corrupt Zstandard session log: first frame is not exactly one header line"
                            .into(),
                    ));
                }
                let header = match parse_header(&line[..line.len() - 1]) {
                    Err(SessionError::Failed(why)) if why == NOT_JSON || why == NOT_HEADER => {
                        continue;
                    }
                    parsed => parsed?,
                };
                let id = header.get("id").and_then(Value::as_str).unwrap_or("");
                self.check_identity(id, &path, &header)?;
                let header = self.checked_header(&header).map_err(SessionError::Failed)?;
                if !ids.insert(header.id.clone()) {
                    return Err(SessionError::Failed(format!(
                        "duplicate JSONL session id \"{}\" appears in multiple project directories",
                        header.id
                    )));
                }
                logs.push((header, path));
            }
        }
        Ok(logs)
    }

    /// Publishes a new log: the header in one frame and the first entries in the next.
    fn materialize(&self, header: &SessionHeader, events: &[Event]) -> Result<(), SessionError> {
        let id = header.id.as_str();
        let unnamed = || SessionError::Failed(format!("session \"{id}\" cannot name a log"));
        let project = PathBuf::from(
            self.project_dir(header.cwd.as_deref())
                .ok_or_else(unnamed)?,
        );
        let path = PathBuf::from(
            self.log_path(header.cwd.as_deref(), id)
                .ok_or_else(unnamed)?,
        );
        let dir = path.parent().ok_or_else(unnamed)?;
        let plain = dir.join(PLAIN);
        if exists(&plain)? {
            return Err(encoding_mismatch(&plain));
        }
        let mut content = frame((codec::header_line(header) + "\n").as_bytes(), &path)?;
        content.extend(frame(lines(events).as_bytes(), &path)?);

        let root = Path::new(&self.root);
        private_dir(root)?;
        sync_dir(root.parent().unwrap_or(root))?;
        private_dir(&project)?;
        sync_dir(root)?;
        private_dir(dir)?;
        sync_dir(&project)?;
        if exists(&path)? {
            return Err(SessionError::Failed(format!(
                "refusing to materialize \"{id}\": a log already exists on disk (load/resume it instead)"
            )));
        }
        let random = uuid::Uuid::new_v4().simple().to_string();
        let mut staged = path.clone().into_os_string();
        staged.push(format!(".{}.tmp", &random[..12]));
        let staged = PathBuf::from(staged);
        let written = write_new(&staged, &content)
            .map_err(|error| failed(&error, "write", &staged))
            .and_then(|()| {
                sys::publish(&staged, &path).map_err(|error| failed(&error, "link", &path))
            });
        if let Err(error) = written {
            let _ = fs::remove_file(&staged);
            return Err(error);
        }
        sync_dir(dir)?;
        let _ = fs::remove_file(&staged);
        Ok(())
    }
}

fn write_new(path: &Path, content: &[u8]) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(content)?;
    file.sync_all()
}

/// The first frame of the log at `path`, which holds its header; None when it has no whole
/// one yet. Nothing after it is read into memory.
fn first_frame(path: &Path) -> Result<Option<Vec<u8>>, SessionError> {
    let read = |error: io::Error| failed(&error, "open", path);
    let mut file = File::open(path).map_err(read)?;
    let mut magic = Vec::new();
    (&mut file).take(4).read_to_end(&mut magic).map_err(read)?;
    if magic.len() < MAGIC.len() {
        return Ok(None);
    }
    if magic != MAGIC {
        return Err(SessionError::Failed(
            "corrupt Zstandard session log: invalid frame magic at byte 0".into(),
        ));
    }
    file.rewind().map_err(read)?;
    let mut line = Vec::new();
    let decoded = zstd::stream::read::Decoder::new(file)
        .and_then(|decoder| decoder.single_frame().read_to_end(&mut line));
    match decoded {
        Ok(_) => Ok(Some(line)),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(None),
        Err(_) => Err(SessionError::Failed(
            "corrupt Zstandard session log: header frame failed validation".into(),
        )),
    }
}

/// The first line of a log, as far as the reference checks it when it reads it.
fn parse_header(line: &[u8]) -> Result<Object, SessionError> {
    let parsed = ubume_json::parse(&String::from_utf8_lossy(line))
        .map_err(|_| SessionError::Failed(NOT_JSON.into()))?;
    let not_header = || SessionError::Failed(NOT_HEADER.into());
    let header = parsed.as_object().ok_or_else(not_header)?;
    // A newer format need not have this one's shape, so its version is judged first.
    if let Some(version) = header.get("version").and_then(Value::as_f64)
        && version != SESSION_FORMAT_VERSION as f64
    {
        let id = header.get("id").map_or_else(|| "undefined".into(), display);
        let written = display(&header["version"]);
        return Err(SessionError::Unsupported(
            if version > SESSION_FORMAT_VERSION as f64 {
                format!(
                    "session \"{id}\" uses log format v{written}, but this harness reads only v{SESSION_FORMAT_VERSION}: the log was written by a newer harness — upgrade the harness to open it"
                )
            } else {
                format!(
                    "session \"{id}\" uses log format v{written}, older than the supported v{SESSION_FORMAT_VERSION}, and this build ships no upgrade path for it"
                )
            },
        ));
    }
    let count = |key: &str| safe_count(header.get(key)).is_some();
    let valid = header.get("type").and_then(Value::as_str) == Some("session")
        && header.get("version").is_some_and(Value::is_number)
        && header.get("id").is_some_and(Value::is_string)
        && count("createdAt")
        && count("delegationDepth")
        && (!header.contains_key("seedLength") || count("seedLength"))
        && header
            .get("origin")
            .is_none_or(|origin| origin.as_str() == Some("subagent"))
        && header.get("agentPreset").is_none_or(Value::is_string);
    if !valid {
        return Err(not_header());
    }
    if header.contains_key("sandboxMode") || header.contains_key("approvalPolicy") {
        return Err(SessionError::Failed(
            "session header uses retired policy baseline fields".into(),
        ));
    }
    Ok(parsed.as_object().cloned().unwrap_or_default())
}

impl SessionStore for JsonlStore {
    fn create(&self, header: &SessionHeader) -> Result<(), SessionError> {
        let mut state = self.lock();
        self.check_root(&mut state)?;
        let id = header.id.as_str();
        let absolute = header
            .cwd
            .as_deref()
            .is_none_or(|cwd| self.flavor.is_absolute(cwd));
        if header.version != SESSION_FORMAT_VERSION || !absolute {
            return Err(SessionError::Failed(format!(
                "session \"{id}\" has a header the harness would refuse"
            )));
        }
        if state.pending.contains_key(id) {
            return Err(SessionError::Failed(format!(
                "session \"{id}\" already exists in this backend"
            )));
        }
        if self.find_log(id)?.is_some() {
            return Err(SessionError::Failed(format!(
                "session \"{id}\" already has a persisted log on disk; load/resume it instead of creating"
            )));
        }
        state.pending.insert(id.to_string(), header.clone());
        Ok(())
    }

    fn append(&self, header: &SessionHeader, events: &[Event]) -> Result<(), SessionError> {
        if events.is_empty() {
            return Ok(());
        }
        let mut state = self.lock();
        self.check_root(&mut state)?;
        let id = header.id.as_str();
        if let Some(created) = state.pending.get(id) {
            if created.seed_length.unwrap_or(0) > events.len() as u64 {
                return Err(SessionError::Failed(format!(
                    "session \"{id}\" cannot materialize before its inherited prefix is complete"
                )));
            }
            // Until its file is there the session stays a new one, so it can be tried again.
            self.materialize(created, events)?;
            state.pending.remove(id);
            return Ok(());
        }
        let path = self
            .log_path(header.cwd.as_deref(), id)
            .ok_or_else(|| SessionError::NotFound(id.to_string()))?;
        let path = Path::new(&path);
        state.add(path, &frame(lines(events).as_bytes(), path)?)
    }

    fn load(&self, id: &str) -> Result<StoredSession, SessionError> {
        let mut state = self.lock();
        self.check_root(&mut state)?;
        let Some(path) = self.find_log(id)? else {
            return Err(SessionError::NotFound(id.to_string()));
        };
        state.finish_undoing(&path)?;
        loop {
            let before = revision(&path)?;
            let bytes = fs::read(&path).map_err(|error| failed(&error, "open", &path))?;
            if revision(&path)? != before {
                continue;
            }
            let read = self.read(id, &path, &bytes)?;
            if read.torn.is_some() || !read.repair.is_empty() {
                // Never cut a file that has changed since it was judged.
                if revision(&path)? != before {
                    continue;
                }
                state.repair(&path, read.torn, &read.repair)?;
            }
            return Ok(read.stored);
        }
    }

    fn saved(
        &self,
        wanted: &dyn Fn(&[SessionHeader]) -> Vec<String>,
    ) -> Result<Saved, SessionError> {
        // Held throughout, so that no log is read while this process adds to it.
        let state = self.lock();
        let logs = self.logs()?;
        let mut headers: Vec<_> = logs.iter().map(|(header, _)| header.clone()).collect();
        headers.extend(state.pending.values().cloned());
        let paths: HashMap<_, _> = logs
            .into_iter()
            .map(|(header, path)| (header.id, path))
            .collect();
        let read = wanted(&headers)
            .into_iter()
            .filter_map(|id| {
                let path = paths.get(&id)?;
                let read = fs::read(path)
                    .map_err(|error| failed(&error, "open", path))
                    .and_then(|bytes| self.read(&id, path, &bytes));
                Some((id, read.map(|read| read.stored)))
            })
            .collect();
        Ok(Saved { headers, read })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ubume_json::json;

    fn event(seq: u64) -> Event {
        Event {
            kind: "todo/write".into(),
            seq,
            time: 1.0,
            data: json!({"todos": []}),
            source_event_seqs: None,
            surface_op: None,
            ignorable: false,
        }
    }

    #[test]
    fn the_start_of_a_failed_write_is_cut_off_before_anything_else() {
        let home = tempfile::tempdir().unwrap();
        let store = JsonlStore::new(&Host::current(), home.path().to_str().unwrap());
        let header = SessionHeader {
            version: SESSION_FORMAT_VERSION,
            id: "s1".into(),
            created_at: 1.0,
            cwd: None,
            parent_session: None,
            seed_length: None,
            origin: None,
            delegation_depth: None,
            agent_preset: None,
        };
        store.create(&header).unwrap();
        store.append(&header, &[event(0)]).unwrap();
        let path = store.find_log("s1").unwrap().unwrap();
        // What a write that failed, and could not be undone at once, leaves behind.
        let leave_a_part = || {
            let whole = fs::read(&path).unwrap();
            let next = frame(lines(&[event(1)]).as_bytes(), &path).unwrap();
            let mut file = OpenOptions::new().append(true).open(&path).unwrap();
            file.write_all(&next[..next.len() - 3]).unwrap();
            let mut state = store.lock();
            state.unfinished.insert(path.clone(), whole.len() as u64);
        };
        leave_a_part();
        store.append(&header, &[event(1)]).unwrap();
        leave_a_part();
        let whole = store.load("s1").unwrap().events;
        assert_eq!(whole, [event(0), event(1)]);
        assert!(store.lock().unfinished.is_empty());
    }
}
