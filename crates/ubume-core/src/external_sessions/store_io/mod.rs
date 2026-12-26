//! Read-only access to other tools' session stores: SQLite opened without write access,
//! bounded JSON-lines reads from the head or tail of a file, streamed JSON lines, schemaless
//! protobuf text extraction and bounded parallel mapping. Nothing here creates, changes or
//! deletes a file.

mod file_url;
mod js_value;
mod protobuf;

use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::types::{Value as SqlValue, ValueRef};
use rusqlite::{Connection, OpenFlags};
use ubume_json::{Object, Value};
use ubume_text::js;

use crate::clock::Millis;
use crate::host::Host;
use crate::time::Zone;

use super::types::ExternalSessionOptions;

pub use file_url::{encode_uri, file_url_to_path};
pub use js_value::{js_join_value, js_string_of, js_string_to_number, sql_value_to_number};
pub use protobuf::extract_protobuf_strings;

/// A JSON object read from a store.
pub type JsonRecord = Object;

/// The depth [`extract_protobuf_strings`] descends to when the caller does not choose one.
pub const DEFAULT_PROTOBUF_DEPTH: i64 = 6;

/// Where the native stores are looked for, and how local times in them are read.
#[derive(Debug, Clone, Copy)]
pub struct ExternalSessionContext<'a> {
    /// The platform, environment, home and working folder of this run.
    pub host: &'a Host,
    /// Overrides for the home folder and the environment; tests point these at fixtures.
    pub options: &'a ExternalSessionOptions,
    /// The zone a stored time without an offset is read in.
    pub zone: Zone,
}

impl<'a> ExternalSessionContext<'a> {
    /// A context reading local times in the system time zone.
    pub fn new(host: &'a Host, options: &'a ExternalSessionOptions) -> Self {
        Self {
            host,
            options,
            zone: Zone::Local,
        }
    }

    /// The value of an environment variable: from the options' environment when one is
    /// given, otherwise from the host's.
    pub fn env(&self, key: &str) -> Option<&'a str> {
        match &self.options.env {
            Some(env) => env.get(key).map(String::as_str),
            None => self.host.env.get(key),
        }
    }

    /// Joins path segments by the host platform's rules.
    pub fn join(&self, parts: &[&str]) -> String {
        self.host.join(parts)
    }
}

/// The native-session home folder: the options' home when given, otherwise `USERPROFILE`,
/// then `HOME`, then the host's home folder.
pub fn resolve_home(context: &ExternalSessionContext<'_>) -> String {
    if let Some(home) = &context.options.home {
        return home.clone();
    }
    context
        .env("USERPROFILE")
        .or_else(|| context.env("HOME"))
        .map_or_else(|| context.host.home.clone(), str::to_string)
}

/// An environment override with surrounding whitespace removed; `None` when unset or blank.
pub fn env_value(context: &ExternalSessionContext<'_>, key: &str) -> Option<String> {
    context
        .env(key)
        .map(js::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// A string field that is not blank, exactly as stored (not trimmed).
pub fn string_field<'r>(record: &'r JsonRecord, key: &str) -> Option<&'r str> {
    match record.get(key) {
        Some(Value::String(text)) if !js::trim(text).is_empty() => Some(text),
        _ => None,
    }
}

/// The path a file call should use for `path`: relative paths are taken from the host's
/// working folder, as the reference's runtime takes them from its own.
pub fn fs_path(host: &Host, path: &str) -> PathBuf {
    let flavor = host.flavor();
    if flavor.is_absolute(path) {
        PathBuf::from(path)
    } else {
        PathBuf::from(flavor.join(&[&host.cwd, path]))
    }
}

/// Whether something exists at `path`, following links.
pub fn path_exists(host: &Host, path: &str) -> bool {
    !path.contains('\0') && std::fs::metadata(fs_path(host, path)).is_ok()
}

/// The size and modification time (milliseconds since the epoch) of the file at `path`,
/// following links.
pub fn file_stat(host: &Host, path: &str) -> io::Result<(u64, Millis)> {
    if path.contains('\0') {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    let metadata = std::fs::metadata(fs_path(host, path))?;
    Ok((metadata.len(), system_time_millis(metadata.modified()?)))
}

fn system_time_millis(time: SystemTime) -> Millis {
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => after.as_secs() as f64 * 1000.0 + f64::from(after.subsec_nanos()) / 1e6,
        Err(error) => {
            let before = error.duration();
            -(before.as_secs() as f64 * 1000.0 + f64::from(before.subsec_nanos()) / 1e6)
        }
    }
}

/// One entry of a folder listing: its name and whether it is a folder or a plain file
/// (links are neither).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderEntry {
    /// The entry's file name.
    pub name: String,
    /// Whether it is a folder (not a link to one).
    pub is_dir: bool,
    /// Whether it is a plain file (not a link to one).
    pub is_file: bool,
}

/// The entries of a folder in the order the system returns them.
pub fn read_folder(host: &Host, path: &str) -> io::Result<Vec<FolderEntry>> {
    if path.contains('\0') {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(fs_path(host, path))? {
        let entry = entry?;
        let kind = entry.file_type()?;
        entries.push(FolderEntry {
            name: entry.file_name().to_string_lossy().into_owned(),
            is_dir: kind.is_dir(),
            is_file: kind.is_file(),
        });
    }
    Ok(entries)
}

/// Decodes bytes as UTF-8, replacing invalid sequences, as the reference's runtime decodes a
/// whole file it reads as text. A byte-order mark is kept.
pub fn decode_lossy(bytes: Vec<u8>) -> String {
    match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => String::from_utf8_lossy(error.as_bytes()).into_owned(),
    }
}

/// The text Node gives a failed read of an open file: `CODE: description, read`.
pub fn read_error_message(error: &io::Error) -> String {
    match crate::node_error::code_and_description(error) {
        Some((code, description)) => format!("{code}: {description}, read"),
        None => error.to_string(),
    }
}

/// Reads a whole file as text. A failure carries the message the reference's runtime gives.
pub fn read_text_file(host: &Host, path: &str) -> Result<String, (io::ErrorKind, String)> {
    let mut file = File::open(fs_path(host, path)).map_err(|error| {
        (
            error.kind(),
            crate::node_error::path_error_message(&error, "open", path),
        )
    })?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|error| (error.kind(), read_error_message(&error)))?;
    Ok(decode_lossy(bytes))
}

fn read_range(host: &Host, path: &str, start: u64, length: u64) -> io::Result<String> {
    let mut file = File::open(fs_path(host, path))?;
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::with_capacity(usize::try_from(length).unwrap_or(0));
    file.take(length).read_to_end(&mut bytes)?;
    let text = decode_lossy(bytes);
    // The reference decodes with a `TextDecoder`, which drops a leading byte-order mark.
    Ok(match text.strip_prefix('\u{FEFF}') {
        Some(rest) => rest.to_string(),
        None => text,
    })
}

/// The complete JSON-object lines among the first `bytes` bytes of a file of `size` bytes.
pub fn read_head_json_lines(
    host: &Host,
    path: &str,
    size: u64,
    bytes: u64,
) -> io::Result<Vec<JsonRecord>> {
    let text = read_range(host, path, 0, size.min(bytes))?;
    Ok(parse_json_lines(&text, false, size > bytes))
}

/// The complete JSON-object lines among the last `bytes` bytes of a file of `size` bytes.
pub fn read_tail_json_lines(
    host: &Host,
    path: &str,
    size: u64,
    bytes: u64,
) -> io::Result<Vec<JsonRecord>> {
    let start = size.saturating_sub(bytes);
    let text = read_range(host, path, start, size - start)?;
    Ok(parse_json_lines(&text, start > 0, false))
}

/// The JSON-object lines of `text` (split on line feeds), skipping malformed lines and,
/// when asked, the possibly partial first or last line.
pub fn parse_json_lines(text: &str, drop_first: bool, drop_last: bool) -> Vec<JsonRecord> {
    let mut lines: Vec<&str> = text.split('\n').collect();
    if drop_first && !lines.is_empty() {
        lines.remove(0);
    }
    if drop_last {
        lines.pop();
    }
    lines.into_iter().filter_map(parse_json_line).collect()
}

fn parse_json_line(line: &str) -> Option<JsonRecord> {
    if js::trim(line).is_empty() {
        return None;
    }
    match ubume_json::parse(line) {
        Ok(Value::Object(record)) => Some(record),
        _ => None,
    }
}

/// Splits decoded text into lines the way Node's `readline` does with an unlimited CRLF
/// delay: on `\n`, `\r\n`, a lone `\r`, U+2028 and U+2029.
struct LineSplitter {
    pending: String,
    after_return: bool,
}

impl LineSplitter {
    fn push(&mut self, text: &str, emit: &mut dyn FnMut(&str)) {
        for character in text.chars() {
            if self.after_return {
                self.after_return = false;
                if character == '\n' {
                    continue;
                }
            }
            match character {
                '\n' | '\u{2028}' | '\u{2029}' => {
                    emit(&self.pending);
                    self.pending.clear();
                }
                '\r' => {
                    emit(&self.pending);
                    self.pending.clear();
                    self.after_return = true;
                }
                _ => self.pending.push(character),
            }
        }
    }

    fn finish(&mut self, emit: &mut dyn FnMut(&str)) {
        if !self.pending.is_empty() {
            emit(&self.pending);
            self.pending.clear();
        }
    }
}

/// Streams a JSON-lines file without loading it whole, calling `visit` with each object line;
/// malformed lines are skipped. A file that cannot be opened or read is an error carrying the
/// reference runtime's message.
pub fn for_each_json_line(
    host: &Host,
    path: &str,
    visit: &mut dyn FnMut(JsonRecord),
) -> Result<(), String> {
    let mut file = File::open(fs_path(host, path))
        .map_err(|error| crate::node_error::path_error_message(&error, "open", path))?;
    let mut splitter = LineSplitter {
        pending: String::new(),
        after_return: false,
    };
    let mut emit = |line: &str| {
        if let Some(record) = parse_json_line(line) {
            visit(record);
        }
    };
    let mut carry: Vec<u8> = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let read = match file.read(&mut chunk) {
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(read_error_message(&error)),
        };
        if read == 0 {
            break;
        }
        carry.extend_from_slice(&chunk[..read]);
        let mut decoded = String::new();
        let mut rest: &[u8] = &carry;
        loop {
            match std::str::from_utf8(rest) {
                Ok(valid) => {
                    decoded.push_str(valid);
                    rest = &[];
                    break;
                }
                Err(error) => {
                    let (valid, after) = rest.split_at(error.valid_up_to());
                    // `valid_up_to` marks the end of valid UTF-8.
                    decoded.push_str(std::str::from_utf8(valid).unwrap_or_default());
                    match error.error_len() {
                        Some(length) => {
                            decoded.push('\u{FFFD}');
                            rest = &after[length..];
                        }
                        None => {
                            rest = after;
                            break;
                        }
                    }
                }
            }
        }
        carry = rest.to_vec();
        splitter.push(&decoded, &mut emit);
    }
    if !carry.is_empty() {
        splitter.push(&String::from_utf8_lossy(&carry), &mut emit);
    }
    splitter.finish(&mut emit);
    Ok(())
}

/// Maps `items` with at most `limit` running at once (at least one), keeping their order, so
/// scanning hundreds of session files keeps few files open.
pub fn map_with_concurrency<T, R, F>(items: &[T], limit: usize, map: F) -> Vec<R>
where
    T: Sync,
    R: Send,
    F: Fn(&T) -> R + Sync,
{
    let workers = limit.max(1).min(items.len());
    if workers <= 1 {
        return items.iter().map(&map).collect();
    }
    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<Option<R>>> = Mutex::new((0..items.len()).map(|_| None).collect());
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = items.get(index) else { break };
                    let value = map(item);
                    if let Ok(mut slots) = results.lock() {
                        slots[index] = Some(value);
                    }
                }
            });
        }
    });
    results
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .into_iter()
        .flatten()
        .collect()
}

// ─── SQLite ──────────────────────────────────────────────────────────────────

/// Whether the file at `path` is an SQLite database in write-ahead-log mode (its header's
/// read and write versions are 2).
fn is_wal_database(path: &str) -> bool {
    let mut header = [0u8; 20];
    File::open(path)
        .and_then(|mut file| file.read_exact(&mut header))
        .is_ok_and(|()| {
            header.starts_with(b"SQLite format 3\0") && (header[18] == 2 || header[19] == 2)
        })
}

/// The URI that opens `path` as an immutable snapshot. Backslashes become slashes, then `%`, `?`
/// and `#` are escaped so a file name cannot inject query or fragment parameters.
fn sqlite_file_uri(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    let encoded = encode_uri(&normalized)
        .replace('?', "%3F")
        .replace('#', "%23");
    format!("file:{encoded}?immutable=1")
}

/// Opens another tool's SQLite store without write access. `None` when it cannot be read.
///
/// A rollback-journal database is opened read-only, falling back to an immutable snapshot when
/// that fails. A write-ahead-log database is never opened in a way that lets SQLite create a
/// `-wal` or `-shm` file beside it:
///
/// - with both files present (the tool is running, or left them behind) it is opened read-only
///   and read through the log, as the reference does, so sessions the tool has not yet
///   checkpointed into the main file are seen;
/// - without a `-wal` file the reference's read fails, so this is `None`;
/// - with a `-wal` file alone, the reference reads through the log and lets SQLite create the
///   `-shm` file. Here the main file is read as an immutable snapshot instead, so nothing is
///   created in another tool's store.
pub fn open_readonly_database(host: &Host, path: &str) -> Option<Connection> {
    if path.contains('\0') {
        return None;
    }
    let path = fs_path(host, path).to_string_lossy().into_owned();
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let immutable =
        || Connection::open_with_flags(sqlite_file_uri(&path), flags | OpenFlags::SQLITE_OPEN_URI);
    if is_wal_database(&path) {
        let side_file = |suffix: &str| std::fs::symlink_metadata(format!("{path}{suffix}")).is_ok();
        return match (side_file("-wal"), side_file("-shm")) {
            (false, _) => None,
            (true, true) => Connection::open_with_flags(&path, flags)
                .or_else(|_| immutable())
                .ok(),
            (true, false) => immutable().ok(),
        };
    }
    Connection::open_with_flags(&path, flags)
        .or_else(|_| immutable())
        .ok()
}

/// The column names of `table`; an empty set when the table is missing or the query fails.
pub fn table_columns(database: &Connection, table: &str) -> HashSet<String> {
    query_rows(database, &format!("PRAGMA table_info({table})"))
        .map(|rows| {
            rows.iter()
                .filter_map(|row| match row.get("name") {
                    Some(SqlValue::Text(name)) => Some(name.clone()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

/// One result row, by column name.
pub type SqlRow = indexmap::IndexMap<String, SqlValue>;

/// Runs a query and returns every row by column name.
pub fn query_rows(database: &Connection, sql: &str) -> rusqlite::Result<Vec<SqlRow>> {
    let mut statement = database.prepare(sql)?;
    let names: Vec<String> = statement.column_names().map(str::to_string).collect();
    let mut rows = statement.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let mut record = SqlRow::new();
        for (index, name) in names.iter().enumerate() {
            let value = match row.get_ref(index)? {
                ValueRef::Null => SqlValue::Null,
                ValueRef::Integer(integer) => SqlValue::Integer(integer),
                ValueRef::Real(real) => SqlValue::Real(real),
                ValueRef::Text(text) => SqlValue::Text(String::from_utf8_lossy(text).into_owned()),
                ValueRef::Blob(blob) => SqlValue::Blob(blob.to_vec()),
            };
            record.insert(name.clone(), value);
        }
        out.push(record);
    }
    Ok(out)
}

/// A text column that is not blank, exactly as stored.
pub fn sql_text<'r>(row: &'r SqlRow, column: &str) -> Option<&'r str> {
    match row.get(column) {
        Some(SqlValue::Text(text)) if !js::trim(text).is_empty() => Some(text),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::{Env, Platform};

    fn host(cwd: &str) -> Host {
        Host::new(Platform::Linux, Env::new(Platform::Linux), "/home/me", cwd)
    }

    #[test]
    fn lines_split_like_readline() {
        let mut lines = Vec::new();
        let mut splitter = LineSplitter {
            pending: String::new(),
            after_return: false,
        };
        let mut emit = |line: &str| lines.push(line.to_string());
        splitter.push("a\rb\r", &mut emit);
        splitter.push("\nc\n\nd\u{2028}e\u{2029}f", &mut emit);
        splitter.finish(&mut emit);
        assert_eq!(lines, ["a", "b", "c", "", "d", "e", "f"]);
    }

    #[test]
    fn concurrent_mapping_keeps_order() {
        let items: Vec<usize> = (0..100).collect();
        assert_eq!(
            map_with_concurrency(&items, 7, |item| item * 2),
            items.iter().map(|item| item * 2).collect::<Vec<_>>()
        );
        assert_eq!(map_with_concurrency(&items, 0, |item| *item).len(), 100);
        assert!(map_with_concurrency(&[] as &[u8], 4, |item| *item).is_empty());
    }

    #[test]
    fn relative_paths_are_taken_from_the_working_folder() {
        assert_eq!(fs_path(&host("/work"), "a/b"), PathBuf::from("/work/a/b"));
        assert_eq!(fs_path(&host("/work"), "/abs"), PathBuf::from("/abs"));
        assert!(!path_exists(&host("/"), "a\0b"));
    }

    #[test]
    fn home_and_environment_overrides() {
        let mut env = Env::new(Platform::Linux);
        env.set("HOME", "/host-home");
        env.set("KEY", "  host  ");
        let host = Host::new(Platform::Linux, env, "/system-home", "/");
        let none = ExternalSessionOptions::default();
        let context = ExternalSessionContext::new(&host, &none);
        assert_eq!(resolve_home(&context), "/host-home");
        assert_eq!(env_value(&context, "KEY").as_deref(), Some("host"));
        let empty = ExternalSessionOptions {
            home: None,
            env: Some(indexmap::IndexMap::new()),
        };
        let context = ExternalSessionContext::new(&host, &empty);
        assert_eq!(resolve_home(&context), "/system-home");
        assert_eq!(env_value(&context, "KEY"), None);
        let profile = ExternalSessionOptions {
            home: None,
            env: Some(indexmap::IndexMap::from([(
                "USERPROFILE".to_string(),
                "C:\\Users\\tester".to_string(),
            )])),
        };
        assert_eq!(
            resolve_home(&ExternalSessionContext::new(&host, &profile)),
            "C:\\Users\\tester"
        );
        let both = ExternalSessionOptions {
            home: Some("/fixtures".to_string()),
            ..profile
        };
        assert_eq!(
            resolve_home(&ExternalSessionContext::new(&host, &both)),
            "/fixtures"
        );
    }

    #[test]
    fn a_file_uri_escapes_percent_question_mark_and_hash_and_turns_backslashes_into_slashes() {
        assert_eq!(
            sqlite_file_uri("/a b/sub?dir#1/x%20y?#.db"),
            "file:/a%20b/sub%3Fdir%231/x%2520y%3F%23.db?immutable=1"
        );
        assert_eq!(
            sqlite_file_uri("C:\\Users\\me\\é.db"),
            "file:C:/Users/me/%C3%A9.db?immutable=1"
        );
    }
}
