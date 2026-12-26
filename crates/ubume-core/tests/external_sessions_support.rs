//! Fixture code shared by the `external_sessions_*` replay tests (each includes this file as a
//! module): rebuilding a synthetic store from its description in the goldens
//! (`parity/core/external_sessions_lib.ts`), placing it in a temporary folder, and writing
//! results with that folder as `<base>` so they compare with the reference's.
//!
//! The self-test at the end exercises every helper, so the file also builds on its own.

use std::fs;
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

use base64::Engine;
use serde::Deserialize;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use ubume_core::env::{Env, Platform};
use ubume_core::external_sessions::claude_sessions::encode_claude_project_dir;
use ubume_core::external_sessions::store_io::ExternalSessionContext;
use ubume_core::external_sessions::types::ExternalSessionOptions;
use ubume_core::host::Host;
use ubume_core::time::Zone;
use ubume_testkit::Report;

/// The zone the parity scripts ran in (`TZ=Asia/Kolkata`).
pub const KOLKATA: Zone = Zone::Fixed {
    offset_seconds: 19_800,
};

/// Bytes of a file: text or base64, each repeated.
#[derive(Deserialize, Clone, Debug)]
#[serde(untagged)]
pub enum Part {
    Text {
        text: String,
        repeat: Option<usize>,
    },
    Base64 {
        base64: String,
        repeat: Option<usize>,
    },
}

/// One entry of a store description, its path relative to `<base>/store`.
#[derive(Deserialize, Clone, Debug)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Entry {
    Dir {
        path: String,
    },
    File {
        path: String,
        parts: Vec<Part>,
        mtime: Option<f64>,
    },
    Link {
        path: String,
        target: String,
    },
    Sqlite {
        path: String,
        statements: Vec<Vec<Value>>,
        wal: Option<bool>,
    },
}

/// The bytes of a list of parts.
pub fn part_bytes(parts: &[Part]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for part in parts {
        let (one, repeat) = match part {
            Part::Text { text, repeat } => (text.as_bytes().to_vec(), repeat),
            Part::Base64 { base64, repeat } => (
                base64::engine::general_purpose::STANDARD
                    .decode(base64)
                    .unwrap(),
                repeat,
            ),
        };
        for _ in 0..repeat.unwrap_or(1) {
            bytes.extend_from_slice(&one);
        }
    }
    bytes
}

/// A temporary folder laid out like the parity scripts' isolated one.
pub struct Fixture {
    _dir: tempfile::TempDir,
    pub base: String,
    pub encbase: String,
}

impl Fixture {
    pub fn temporary() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(dir.path())
            .unwrap()
            .to_string_lossy()
            .into_owned();
        for folder in [
            "home", "data", "plans", "project", "codex", "claude", "vibe", "xdg",
        ] {
            fs::create_dir_all(Path::new(&base).join(folder)).unwrap();
        }
        let encbase = encode_claude_project_dir(&base);
        Fixture {
            _dir: dir,
            base,
            encbase,
        }
    }

    fn at(&self, relative: &str) -> String {
        format!("{}/{relative}", self.base)
    }

    /// The host the reference ran with: its environment, home and working folder.
    pub fn host(&self) -> Host {
        let missing = self.at("missing-executable");
        let env = Env::from_pairs(
            Platform::Darwin,
            [
                ("HOME", self.at("home")),
                ("USERPROFILE", self.at("home")),
                ("CODEX_HOME", self.at("codex")),
                ("UBUME_DATA_DIR", self.at("data")),
                ("UBUME_PLAN_DIR", self.at("plans")),
                ("CLAUDE_CONFIG_DIR", self.at("claude")),
                ("VIBE_HOME", self.at("vibe")),
                ("XDG_DATA_HOME", self.at("xdg")),
                ("XDG_CONFIG_HOME", self.at("xdg")),
                ("CODEX_EXECUTABLE", missing.clone()),
                ("CLAUDE_EXECUTABLE", missing),
            ],
        );
        Host::new(Platform::Darwin, env, &self.at("home"), &self.at("project"))
    }

    /// A golden value with `<base>` and `<encbase>` replaced by this fixture's folder.
    pub fn materialize<T: DeserializeOwned>(&self, value: &Value) -> T {
        let text = serde_json::to_string(value)
            .unwrap()
            .replace("<base>", &self.base)
            .replace("<encbase>", &self.encbase);
        serde_json::from_str(&text).unwrap()
    }

    /// A result with this fixture's folder written as `<encbase>` and `<base>`.
    pub fn portable<T: Serialize>(&self, value: &T) -> Value {
        fn scrub(value: Value, fixture: &Fixture) -> Value {
            match value {
                Value::String(text) => Value::String(
                    text.replace(&fixture.encbase, "<encbase>")
                        .replace(&fixture.base, "<base>"),
                ),
                Value::Array(items) => {
                    Value::Array(items.into_iter().map(|item| scrub(item, fixture)).collect())
                }
                Value::Object(map) => Value::Object(
                    map.into_iter()
                        .map(|(key, item)| (key, scrub(item, fixture)))
                        .collect(),
                ),
                other => other,
            }
        }
        scrub(serde_json::to_value(value).unwrap(), self)
    }

    /// `{ ok }` or `{ error }`, as the parity scripts record an outcome.
    pub fn outcome<T: Serialize>(&self, result: Result<T, String>) -> Value {
        match result {
            Ok(value) => json!({ "ok": self.portable(&value) }),
            Err(message) => json!({ "error": self.portable(&message) }),
        }
    }

    /// Rebuilds `<base>/store` from a golden tree (still holding placeholders) and empties
    /// `<base>/project`.
    pub fn build(&self, tree: &Value) {
        let entries: Vec<Entry> = self.materialize(tree);
        let store = Path::new(&self.base).join("store");
        if store.exists() {
            fs::remove_dir_all(&store).unwrap();
        }
        fs::create_dir_all(&store).unwrap();
        let project = Path::new(&self.base).join("project");
        fs::create_dir_all(&project).unwrap();
        for entry in fs::read_dir(&project).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() && !path.is_symlink() {
                fs::remove_dir_all(path).unwrap();
            } else {
                fs::remove_file(path).unwrap();
            }
        }
        for entry in &entries {
            let path = match entry {
                Entry::Dir { path }
                | Entry::File { path, .. }
                | Entry::Link { path, .. }
                | Entry::Sqlite { path, .. } => store.join(path),
            };
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            match entry {
                Entry::Dir { .. } => fs::create_dir_all(&path).unwrap(),
                Entry::File { parts, .. } => fs::write(&path, part_bytes(parts)).unwrap(),
                Entry::Link { target, .. } => link(target, &path),
                Entry::Sqlite {
                    statements, wal, ..
                } => write_sqlite(&path, statements, wal.unwrap_or(false)),
            }
        }
        // Times last, so writing a file never disturbs another's.
        for entry in &entries {
            if let Entry::File {
                path,
                mtime: Some(mtime),
                ..
            } = entry
            {
                let offset = Duration::from_secs_f64(mtime.abs() / 1000.0);
                let time = if *mtime < 0.0 {
                    UNIX_EPOCH - offset
                } else {
                    UNIX_EPOCH + offset
                };
                fs::File::open(store.join(path))
                    .unwrap()
                    .set_modified(time)
                    .unwrap();
            }
        }
    }

    /// Every path under the store with its bytes and time, to show readers change nothing.
    pub fn snapshot(&self) -> Vec<String> {
        fn walk(dir: &Path, relative: &str, out: &mut Vec<String>) {
            let mut names: Vec<String> = fs::read_dir(dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            for name in names {
                let path = dir.join(&name);
                let relative = if relative.is_empty() {
                    name
                } else {
                    format!("{relative}/{name}")
                };
                let info = fs::symlink_metadata(&path).unwrap();
                if info.is_symlink() {
                    out.push(format!("{relative} -> link"));
                } else if info.is_dir() {
                    out.push(format!("{relative}/"));
                    walk(&path, &relative, out);
                } else {
                    let digest: String = Sha256::digest(fs::read(&path).unwrap())
                        .iter()
                        .map(|byte| format!("{byte:02x}"))
                        .collect();
                    let modified = info
                        .modified()
                        .unwrap()
                        .duration_since(UNIX_EPOCH)
                        .map_or(0, |time| time.as_nanos());
                    out.push(format!("{relative} {digest} {modified}"));
                }
            }
        }
        let mut out = Vec::new();
        walk(&Path::new(&self.base).join("store"), "", &mut out);
        out
    }
}

/// Session options read from a golden call.
pub fn options(fixture: &Fixture, value: &Value) -> ExternalSessionOptions {
    fixture.materialize(value)
}

/// A context in the parity scripts' zone.
pub fn context<'a>(
    host: &'a Host,
    options: &'a ExternalSessionOptions,
) -> ExternalSessionContext<'a> {
    ExternalSessionContext {
        host,
        options,
        zone: KOLKATA,
    }
}

/// Replays every case of a store golden: rebuilds the store, compares each call's outcome
/// and each listed session's transcript with the reference's, and checks the store is
/// unchanged afterwards. Returns the report for the caller to finish.
pub fn replay_store_cases(
    golden: &Value,
    call: impl Fn(&Fixture, &Host, &Value) -> Value,
    transcript: impl Fn(&Fixture, &Host, &Value) -> Value,
) -> Report {
    let fixture = Fixture::temporary();
    let host = fixture.host();
    let mut report = Report::default();
    for case in golden["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        fixture.build(&case["tree"]);
        let before = fixture.snapshot();
        let calls = case["calls"].as_array().unwrap();
        let results = case["results"].as_array().unwrap();
        assert_eq!(calls.len(), results.len(), "{name}");
        for (index, (request, want)) in calls.iter().zip(results).enumerate() {
            report.check(
                || format!("{name}: call {index} {request}"),
                call(&fixture, &host, request),
                want.clone(),
            );
        }
        for (index, read) in case["transcripts"]
            .as_array()
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .enumerate()
        {
            report.check(
                || format!("{name}: transcript {index} of {}", read["summary"]),
                transcript(&fixture, &host, &read["summary"]),
                read["result"].clone(),
            );
        }
        let touched = case["touched"].as_array().unwrap();
        assert!(
            touched.is_empty(),
            "{name}: the reference changed the store"
        );
        report.check(
            || format!("{name}: the store is unchanged"),
            fixture.snapshot(),
            before,
        );
    }
    report
}

#[cfg(unix)]
fn link(target: &str, path: &Path) {
    std::os::unix::fs::symlink(target, path).unwrap();
}

#[cfg(not(unix))]
fn link(target: &str, path: &Path) {
    panic!("cannot link {} to {target} here", path.display());
}

fn write_sqlite(path: &Path, statements: &[Vec<Value>], wal: bool) {
    use rusqlite::types::Value as Sql;
    let database = rusqlite::Connection::open(path).unwrap();
    let run = |sql: &str, parameters: Vec<Sql>| {
        let mut statement = database.prepare(sql).unwrap();
        let mut rows = statement
            .query(rusqlite::params_from_iter(parameters))
            .unwrap();
        while rows.next().unwrap().is_some() {}
    };
    if wal {
        run("PRAGMA journal_mode=WAL", Vec::new());
    }
    for statement in statements {
        let sql = statement[0].as_str().unwrap();
        let parameters = statement[1..]
            .iter()
            .map(|parameter| match parameter {
                Value::Null => Sql::Null,
                Value::String(text) => Sql::Text(text.clone()),
                Value::Number(number) => match number.as_i64() {
                    Some(integer) => Sql::Integer(integer),
                    None => {
                        let real = number.as_f64().unwrap();
                        if real.fract() == 0.0 && real.abs() < 9.2e18 {
                            Sql::Integer(real as i64)
                        } else {
                            Sql::Real(real)
                        }
                    }
                },
                Value::Object(blob) => Sql::Blob(
                    base64::engine::general_purpose::STANDARD
                        .decode(blob["base64"].as_str().unwrap())
                        .unwrap(),
                ),
                other => panic!("unexpected parameter {other}"),
            })
            .collect();
        run(sql, parameters);
    }
    if wal {
        run("PRAGMA wal_checkpoint(TRUNCATE)", Vec::new());
    }
    database.close().unwrap();
    for suffix in ["-wal", "-shm"] {
        let side = format!("{}{suffix}", path.display());
        if Path::new(&side).exists() {
            fs::remove_file(side).unwrap();
        }
    }
}

#[test]
fn the_fixture_builds_every_kind_of_entry() {
    let fixture = Fixture::temporary();
    let tree = json!([
        { "path": "a/dir", "kind": "dir" },
        { "path": "a/file", "kind": "file", "parts": [{ "text": "<base>|", "repeat": 2 }, { "base64": "/w==" }], "mtime": 1_790_769_600_000.0_f64 },
        { "path": "a/link", "kind": "link", "target": "<base>/store/a/file" },
        { "path": "a/db.sqlite", "kind": "sqlite", "wal": true, "statements": [["CREATE TABLE t (a, b, c, d)"], ["INSERT INTO t VALUES (?, ?, ?, ?)", "x", 1, 1.5, { "base64": "AQI=" }]] },
    ]);
    fixture.build(&tree);
    let store = Path::new(&fixture.base).join("store");
    let mut want = format!("{}|", fixture.base).repeat(2).into_bytes();
    want.push(0xff);
    assert_eq!(fs::read(store.join("a/file")).unwrap(), want);
    assert!(store.join("a/dir").is_dir());
    assert!(!store.join("a/db.sqlite-wal").exists());
    let snapshot = fixture.snapshot();
    assert_eq!(snapshot.len(), 5, "{snapshot:?}");
    assert!(
        snapshot[3].ends_with(" 1790769600000000000"),
        "{snapshot:?}"
    );

    let host = fixture.host();
    let options = options(&fixture, &json!({ "home": "<base>/home" }));
    let context = context(&host, &options);
    assert_eq!(
        ubume_core::external_sessions::store_io::resolve_home(&context),
        format!("{}/home", fixture.base)
    );
    assert_eq!(
        fixture.outcome::<String>(Ok(format!("{}/x {}", fixture.base, fixture.encbase))),
        json!({ "ok": "<base>/x <encbase>" })
    );
    assert_eq!(
        fixture.outcome::<String>(Err("no".to_string())),
        json!({ "error": "no" })
    );

    let golden = json!({ "cases": [{
        "name": "echo",
        "tree": [{ "path": "x", "kind": "dir" }],
        "calls": [{ "say": "<base>" }],
        "results": [{ "ok": "<base>" }],
        "transcripts": [{ "summary": "s", "result": "s" }],
        "touched": [],
    }] });
    let report = replay_store_cases(
        &golden,
        |fixture, _, call| json!({ "ok": fixture.portable(&fixture.materialize::<String>(&call["say"])) }),
        |_, _, summary| summary.clone(),
    );
    assert_eq!(report.checked(), 3);
    report.finish("the replay of a store golden");
}
