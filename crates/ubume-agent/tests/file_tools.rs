//! The file and search tools against what the harness's own did: `golden/agent/file_tools.json`,
//! and the file tools' results in the recorded conversations of `golden/agent/replay`.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use base64::Engine;
use sha2::{Digest, Sha256};
use ubume_agent::event::NewEvent;
use ubume_agent::fs::Observations;
use ubume_agent::message::ContentBlock;
use ubume_agent::sandbox::{ApprovalOutcome, Approver, SandboxMode, SandboxPolicy};
use ubume_agent::tool::{
    EventLog, SPILL_HINT, SessionContext, SpillStore, ToolCall, ToolError, ToolSet, schema,
};
use ubume_agent::tools::files;
use ubume_core::env::{Env, Platform};
use ubume_core::{CancelToken, Host};
use ubume_json::{Map, Value, json, stringify};
use ubume_testkit::{Report, golden_dir, load_golden, repo_root};

/// The length of the folder the golden was recorded in: long results are cut with paths in
/// them, so every machine gets paths of one length.
const BASE_LENGTH: usize = 35;

/// The person, the log and the store of long results.
#[derive(Default)]
struct World {
    answer: Mutex<String>,
    asked: Mutex<Vec<String>>,
    spilled: Mutex<Vec<Value>>,
    spill_fails: Mutex<bool>,
}

struct Shared(Arc<World>);

impl Approver for Shared {
    fn request(
        &self,
        _session_id: &str,
        tool: &str,
        _call_id: &str,
        reason: Option<&str>,
        _cancel: &CancelToken,
    ) -> ApprovalOutcome {
        let asked = format!("{tool}: {}", reason.unwrap_or_default());
        self.0.asked.lock().unwrap().push(asked);
        match self.0.answer.lock().unwrap().as_str() {
            "rejected" => ApprovalOutcome::Rejected,
            "cancelled" => ApprovalOutcome::Cancelled,
            "unavailable" => ApprovalOutcome::Unavailable,
            _ => ApprovalOutcome::AllowedOnce,
        }
    }
}

impl EventLog for Shared {
    fn append(&self, _event: NewEvent) -> Result<u64, String> {
        Ok(0)
    }
}

impl SpillStore for Shared {
    fn save(&self, _session: &str, name: &str, content: &str) -> Result<String, String> {
        if *self.0.spill_fails.lock().unwrap() {
            return Err("full".into());
        }
        let saved = json!({ "name": name, "content": content });
        self.0.spilled.lock().unwrap().push(saved);
        Ok(format!("/spill/{name}"))
    }
}

/// The folders of one case and the session in them.
struct Place {
    session: SessionContext,
    world: Arc<World>,
    /// What stands for which folder in the golden.
    marks: Vec<(&'static str, String)>,
    root: String,
}

impl Place {
    fn new(base: &Path, slashtmp: String, name: &str, mode: &str) -> Place {
        let text = |path: PathBuf| path.to_string_lossy().into_owned();
        let root = base.join(name);
        let (ws, outside) = (text(root.join("ws")), text(root.join("outside")));
        let (temporary, home) = (text(base.join("temporary")), text(base.join("home")));
        for folder in [&temporary, &home] {
            let _ = fs::remove_dir_all(folder);
        }
        for folder in [&ws, &outside, &slashtmp, &temporary, &home] {
            fs::create_dir_all(folder).unwrap();
        }
        let env = Env::from_pairs(
            Platform::current(),
            [
                ("HOME", home.as_str()),
                ("TMPDIR", temporary.as_str()),
                // The machine's own git settings stay out of it.
                ("GIT_CONFIG_SYSTEM", "/dev/null"),
            ]
            .map(|(name, value)| (name.to_string(), value.to_string())),
        );
        let world = Arc::new(World::default());
        let session = SessionContext {
            id: "s".into(),
            host: Host::new(Platform::current(), env, &home, &ws),
            cwd: ws.clone(),
            policy: SandboxPolicy {
                mode: SandboxMode::from_id(mode).unwrap(),
                workspace_root: ws.clone(),
            },
            observations: Observations::default(),
            vision: false,
            approver: Arc::new(Shared(world.clone())),
            log: Arc::new(Shared(world.clone())),
            spill: Arc::new(Shared(world.clone())),
        };
        Place {
            session,
            world,
            marks: vec![
                ("${ws}", ws),
                ("${outside}", outside),
                ("${tmp}", temporary),
                ("${slashtmp}", slashtmp),
                ("${home}", home),
            ],
            root: text(root),
        }
    }

    fn real(&self, text: &str) -> String {
        self.marks
            .iter()
            .fold(text.to_string(), |text, (mark, path)| {
                text.replace(mark, path)
            })
    }

    /// A path of a setup step: a relative one is in the workspace.
    fn under(&self, path: &str) -> PathBuf {
        Path::new(&self.session.cwd).join(self.real(path))
    }

    fn filled(&self, value: &Value) -> Value {
        match value {
            Value::String(text) => Value::String(self.real(text)),
            Value::Array(items) => items.iter().map(|item| self.filled(item)).collect(),
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(key, value)| (key.clone(), self.filled(value)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }

    fn marked(&self, value: &Value) -> Value {
        match value {
            Value::String(text) => {
                let mut text = text.clone();
                for (mark, path) in &self.marks {
                    text = text.replace(path, mark);
                }
                Value::String(portable(&text.replace(&self.root, "${root}")))
            }
            Value::Array(items) => items.iter().map(|item| self.marked(item)).collect(),
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(key, value)| (key.clone(), self.marked(value)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }

    /// One call as the agent makes it: the arguments are checked, then the tool runs.
    fn call(&self, tools: &ToolSet, id: &str, name: &str, arguments: &Value) -> Value {
        self.world.asked.lock().unwrap().clear();
        self.world.spilled.lock().unwrap().clear();
        let tool = tools.get(name).unwrap();
        let violations = schema::violations(&tool.schema().parameters, arguments, "");
        let result = if violations.is_empty() {
            let cancel = CancelToken::new();
            let call = ToolCall {
                id,
                session: &self.session,
                cancel: &cancel,
            };
            tool.execute(arguments.as_object().unwrap(), &call)
        } else {
            Err(ToolError::invalid_arguments(&violations))
        };
        let mut got = Map::new();
        match result {
            Ok(output) => {
                let text: String = output
                    .content
                    .iter()
                    .map(|block| match block {
                        ContentBlock::Text { text, .. } => text.as_str(),
                        _ => "",
                    })
                    .collect();
                got.insert("text".into(), text.into());
                if let Some(meta) = output.meta {
                    got.insert("meta".into(), meta);
                }
            }
            Err(error) => {
                got.insert("text".into(), format!("Error: {}", error.message).into());
                got.insert("isError".into(), true.into());
                if let Some((name, code)) = error.info {
                    got.insert("info".into(), json!({ "name": name, "code": code }));
                }
            }
        }
        let asked = self.world.asked.lock().unwrap();
        if !asked.is_empty() {
            got.insert("asked".into(), json!(*asked));
        }
        let spilled = self.world.spilled.lock().unwrap();
        if !spilled.is_empty() {
            got.insert("spilled".into(), json!(*spilled));
        }
        self.marked(&Value::Object(got))
    }

    /// Does what a step of the golden asks of the disk or the person.
    fn arrange(&self, step: &Value) {
        let field = |name: &str| step[name].as_str();
        let mode = |path: &Path, mode: u64| {
            fs::set_permissions(path, fs::Permissions::from_mode(mode as u32)).unwrap();
        };
        let changed = |path: &Path, seconds: u64| {
            let time = SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
            fs::File::open(path).unwrap().set_modified(time).unwrap();
        };
        if let Some(path) = field("write") {
            let path = self.under(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let data = match field("base64") {
                Some(data) => base64::engine::general_purpose::STANDARD
                    .decode(data)
                    .unwrap(),
                None => spell(&step["text"]).into_bytes(),
            };
            let new = !path.exists();
            fs::write(&path, data).unwrap();
            if new {
                // As the recorder's umask leaves it, whatever this one's is.
                mode(&path, 0o644);
            }
            if let Some(seconds) = step["mtime"].as_u64() {
                changed(&path, seconds);
            }
        } else if let Some(path) = field("mkdir") {
            fs::create_dir_all(self.under(path)).unwrap();
        } else if let Some(path) = field("symlink") {
            symlink(self.real(field("to").unwrap()), self.under(path)).unwrap();
        } else if let Some(path) = field("chmod") {
            mode(&self.under(path), step["mode"].as_u64().unwrap());
        } else if let Some(path) = field("remove") {
            let path = self.under(path);
            if fs::symlink_metadata(&path).unwrap().is_dir() {
                fs::remove_dir_all(path).unwrap();
            } else {
                fs::remove_file(path).unwrap();
            }
        } else if let Some(path) = field("rename") {
            fs::rename(self.under(path), self.under(field("to").unwrap())).unwrap();
        } else if let Some(path) = field("mtime") {
            changed(&self.under(path), step["seconds"].as_u64().unwrap());
        } else if let Some(answer) = field("answer") {
            *self.world.answer.lock().unwrap() = answer.into();
        } else if let Some(fails) = step["spillFails"].as_bool() {
            *self.world.spill_fails.lock().unwrap() = fails;
        } else if let Some(path) = field("fifo") {
            let status = Command::new("mkfifo").arg(self.under(path)).status();
            assert!(status.unwrap().success());
        } else {
            panic!("unknown step {step}");
        }
    }

    /// Every file, folder and link of the four folders, with what each holds.
    fn snapshot(&self) -> Value {
        let folders: Map<String, Value> = ["ws", "outside", "tmp", "slashtmp"]
            .into_iter()
            .zip(&self.marks)
            .map(|(name, (_, path))| {
                let mut found = Map::new();
                walk(Path::new(path), "", &mut found);
                (name.to_string(), Value::Object(found))
            })
            .collect();
        self.marked(&Value::Object(folders))
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        // Locked folders would keep the temporary folders from going.
        unlock(Path::new(&self.root));
        let _ = fs::remove_dir_all(&self.marks[3].1);
    }
}

fn unlock(folder: &Path) {
    let _ = fs::set_permissions(folder, fs::Permissions::from_mode(0o700));
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            unlock(&entry.path());
        }
    }
}

fn walk(folder: &Path, under: &str, found: &mut Map<String, Value>) {
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        let key = format!("{under}{}", path.file_name().unwrap().to_string_lossy());
        let info = fs::symlink_metadata(&path).unwrap();
        if info.is_symlink() {
            let link = fs::read_link(&path).unwrap();
            found.insert(key, json!({ "link": link.to_string_lossy() }));
        } else if info.is_dir() {
            walk(&path, &format!("{key}/"), found);
            found.insert(key, json!({ "folder": true }));
        } else if info.is_file() {
            let data = fs::read(&path).unwrap();
            let mode = info.permissions().mode() & 0o777;
            let value = if data.len() > 2000 {
                let sha: String = Sha256::digest(&data)
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect();
                json!({ "mode": mode, "sha256": sha, "length": data.len() })
            } else {
                let data = base64::engine::general_purpose::STANDARD.encode(data);
                json!({ "mode": mode, "base64": data })
            };
            found.insert(key, value);
        }
    }
}

/// `/tmp` is a link on macOS only.
fn portable(text: &str) -> String {
    text.replace("/private${slashtmp}", "${slashtmp}")
}

fn portable_value(value: &Value) -> Value {
    serde_json::from_str(&portable(&stringify(value))).unwrap()
}

/// A long text given as parts, each repeated a number of times.
fn spell(text: &Value) -> String {
    match text {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .map(|part| {
                let count = part[1].as_u64().unwrap() as usize;
                part[0].as_str().unwrap().repeat(count)
            })
            .collect(),
        _ => String::new(),
    }
}

/// A folder that no session may write by default, so it is not below `/tmp`.
fn base() -> tempfile::TempDir {
    let parent = Path::new("/var/tmp").canonicalize().unwrap();
    let prefix = "ubume-files-";
    let used = parent.as_os_str().len() + 1 + prefix.len();
    tempfile::Builder::new()
        .prefix(prefix)
        .rand_bytes(BASE_LENGTH.saturating_sub(used).max(6))
        .tempdir_in(parent)
        .unwrap()
}

#[test]
fn the_tools_are_offered_to_the_model_as_the_harness_offers_them() {
    let golden: Value = load_golden("agent", "file_tools.json");
    let offered: Vec<Value> = ToolSet::new(files::tools())
        .schemas()
        .into_iter()
        .map(|schema| {
            json!({
                "name": schema.name,
                "description": schema.description,
                "parameters": schema.parameters,
            })
        })
        .collect();
    let mut report = Report::default();
    for (got, want) in offered.iter().zip(golden["schemas"].as_array().unwrap()) {
        let name = || want["name"].to_string();
        report.check(name, stringify(got), stringify(want));
    }
    report.check(
        || "count".into(),
        offered.len(),
        golden["schemas"].as_array().unwrap().len(),
    );
    report.finish("file tool schemas");
}

#[test]
fn every_call_answers_and_leaves_the_disk_as_the_harness_did() {
    let golden: Value = load_golden("agent", "file_tools.json");
    let tools = ToolSet::new(files::tools());
    let base = base();
    let mut report = Report::default();
    let only = std::env::var("FILE_TOOLS_CASE").ok();
    for (number, case) in golden["cases"].as_array().unwrap().iter().enumerate() {
        let number = number + 1;
        let name = case["name"].as_str().unwrap();
        if only.as_deref().is_some_and(|only| !name.contains(only)) {
            continue;
        }
        // Root reads and writes whatever the mode bits say.
        let locks = stringify(&case["steps"]).contains("\"chmod\"");
        if locks && is_root() {
            ubume_testkit::skip(&format!("{name}: root ignores file modes"));
            continue;
        }
        let slashtmp = format!("/tmp/ubume-files-golden-{}-{number}", std::process::id());
        let mode = case["mode"].as_str().unwrap_or("workspace-write");
        let place = Place::new(base.path(), slashtmp, &format!("case-{number}"), mode);
        let mut calls = 0;
        for (index, step) in case["steps"].as_array().unwrap().iter().enumerate() {
            let Some(tool) = step["call"].as_str() else {
                place.arrange(step);
                continue;
            };
            calls += 1;
            let arguments = place.filled(&step["args"]);
            let got = place.call(&tools, &format!("c{calls}"), tool, &arguments);
            let want = portable_value(&step["got"]);
            let what = |field: &str| format!("{name}, step {index} ({tool}), {field}");
            for field in ["text", "isError", "info", "asked", "spilled"] {
                report.check(|| what(field), got.get(field), want.get(field));
            }
            // As text, so that the order of keys counts too.
            report.check(
                || what("meta"),
                got.get("meta").map(stringify),
                want.get("meta").map(stringify),
            );
        }
        let (got, want) = (place.snapshot(), portable_value(&case["after"]));
        for folder in ["ws", "outside", "tmp", "slashtmp"] {
            report.check(
                || format!("{name}, files of {folder}"),
                &got[folder],
                &want[folder],
            );
        }
    }
    report.finish("file tools");
}

fn is_root() -> bool {
    Command::new("id")
        .arg("-u")
        .output()
        .is_ok_and(|output| output.stdout.trim_ascii() == b"0")
}

/// The file tools' calls in a recorded conversation, made again in a workspace of its own.
#[test]
fn the_recorded_conversations_get_the_same_file_tool_results() {
    let tools = ToolSet::new(files::tools());
    let base = base();
    let mut report = Report::default();
    let names = [
        "files",
        "files_read_only",
        "files_full_access",
        "instructions_and_skills",
    ];
    for (number, name) in names.into_iter().enumerate() {
        let scenario: Value = serde_json::from_str(
            &fs::read_to_string(repo_root().join(format!("parity/agent/scenarios/{name}.json")))
                .unwrap(),
        )
        .unwrap();
        let recording: Value = serde_json::from_str(
            &fs::read_to_string(golden_dir("agent").join(format!("replay/{name}.json"))).unwrap(),
        )
        .unwrap();
        let slashtmp = format!("/tmp/ubume-files-replay-{}-{number}", std::process::id());
        let mode = scenario["mode"].as_str().unwrap_or("workspace-write");
        let place = Place::new(base.path(), slashtmp, name, mode);
        for (path, content) in scenario["files"].as_object().into_iter().flatten() {
            if path.ends_with('/') {
                fs::create_dir_all(place.under(path)).unwrap();
            } else {
                place.arrange(&json!({ "write": path, "text": content }));
            }
        }
        // The last request holds the whole conversation.
        let messages = recording["requests"]
            .as_array()
            .and_then(|requests| requests.last())
            .and_then(|request| request["body"]["messages"].as_array())
            .unwrap();
        let calls = messages
            .iter()
            .flat_map(|message| message["tool_calls"].as_array().into_iter().flatten());
        for call in calls {
            let id = call["id"].as_str().unwrap();
            let tool = call["function"]["name"].as_str().unwrap();
            if tools.get(tool).is_none() {
                continue;
            }
            let arguments = call["function"]["arguments"].as_str().unwrap();
            let arguments = place.filled(&serde_json::from_str(arguments).unwrap());
            let got = place.call(&tools, id, tool, &arguments);
            let want = messages
                .iter()
                .find(|message| message["tool_call_id"] == id)
                .unwrap();
            // The loop adds the hint about spilled results, the tools do not.
            let want = want["content"]
                .as_str()
                .unwrap()
                .replace("${hint}", SPILL_HINT);
            report.check(
                || format!("{name}, {id} ({tool})"),
                got["text"].as_str(),
                Some(want.as_str()),
            );
        }
    }
    report.finish("recorded conversations");
}
