//! Replays `golden/core/headless_run_commands.json` (`parity/core/headless_run_commands.ts`):
//! the headless terminal commands through `run_terminal_command`, in a throwaway home, against
//! the reference's fake provider executables (Node scripts started for real) and a fake `git`.
//!
//! Each scenario is a list of steps over one workspace, data folder and home. A run step is
//! compared on stdout, stderr, exit code and the files it created, changed or removed (data
//! folder, home, workspace and the fakes' logs). Both sides normalise what differs between runs
//! with the same patterns: the root path, chat ids, uuids, hex keys, dates, durations, process
//! ids, host names and the doctor's runtime row.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use regex::{Captures, Regex};
use serde::Deserialize;
use ubume_core::cancel::CancelToken;
use ubume_core::clock::{Clock, SystemClock};
use ubume_core::env::{Env, Platform};
use ubume_core::headless::command_result::{CommandIo, OutputStream};
use ubume_core::headless::commands::{
    CommandServices, TerminalCommandOptions, run_terminal_command,
};
use ubume_core::host::Host;
use ubume_core::http::SystemHttp;
use ubume_core::time::Zone;
use ubume_core::workspace::app_data::resolve_ubume_workspace_data_dir;
use ubume_core::workspace::ownership::{OwnershipLease, acquire_ownership};
use ubume_json::Value;
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
struct Golden {
    fakes: BTreeMap<String, String>,
    scenarios: Vec<Scenario>,
}

#[derive(Deserialize)]
struct Scenario {
    name: String,
    env: Option<BTreeMap<String, Option<String>>>,
    steps: Vec<Value>,
    outcomes: Vec<Outcome>,
}

#[derive(Deserialize, Default)]
struct Outcome {
    kind: String,
    stdout: Option<String>,
    stderr: Option<String>,
    exit: Option<i32>,
    changed: Option<BTreeMap<String, String>>,
    removed: Option<Vec<String>>,
    note: Option<String>,
}

// ─── Normalization ───────────────────────────────────────────────────────────────────────

struct Patterns {
    chat: Regex,
    uuid: Regex,
    hex: Regex,
    time: Regex,
    millis: Regex,
    numbers: Regex,
    revision: Regex,
    clock: Regex,
    timing: Regex,
    wrapped: Regex,
    browser: Regex,
    host: Regex,
    process: Regex,
    runtime_line: Regex,
    runtime_json: Regex,
}

impl Patterns {
    fn new() -> Patterns {
        let re = |pattern: &str| Regex::new(pattern).expect("a valid pattern");
        Patterns {
            chat: re(r"chat_[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}"),
            uuid: re(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}"),
            hex: re(r"(?-u:\b)[0-9a-f]{16,}(?-u:\b)"),
            time: re(r"[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]+)?Z"),
            millis: re(r"(?-u:\b)1[67][0-9]{11}(?:\.[0-9]+)?(?-u:\b)"),
            numbers: re(
                r#"("(?:durationMs|elapsedMs|pid|startTime|updatedAtMs)":[ \t\r\n]*)"?[0-9.]+"?"#,
            ),
            revision: re(r#"("revision":[ \t\r\n]*)"[^"]*""#),
            clock: re(r"(?-u:\b)[0-9]{1,2}:[0-9]{2}:[0-9]{2} [AP]M(?-u:\b)"),
            timing: re(r"(?-u:\b)(elapsed_ms|delta_ms|provider_elapsed_ms)=-?[0-9.]+"),
            wrapped: re(r"(?-u:\b)(prompt_character_count_after_wrapping)=[0-9]+"),
            browser: re(r#"("browserReason": ?)"[^"]*""#),
            host: re(r#""host":"[^"]*""#),
            process: re(r"process [0-9]+ on [^ \t\r\n)]+"),
            runtime_line: re(r"(runtime: )(?:Bun [^ \t\r\n]+|Ubume [^ \t\r\n]+ \(native\))"),
            runtime_json: re(r#"("name":"runtime","status":"pass","message":")[^"]*""#),
        }
    }
}

struct Normalizer<'a> {
    patterns: &'a Patterns,
    root: String,
    root_dash: String,
    chats: Vec<String>,
}

impl Normalizer<'_> {
    fn apply(&mut self, text: &str) -> String {
        let patterns = self.patterns;
        let mut out = text.replace(&self.root, "<ROOT>");
        out = out.replace(&self.root_dash, "<ROOTDASH>");
        let chats = &mut self.chats;
        out = patterns
            .chat
            .replace_all(&out, |found: &Captures| {
                let id = found[0].to_string();
                let index = match chats.iter().position(|known| *known == id) {
                    Some(index) => index,
                    None => {
                        chats.push(id);
                        chats.len() - 1
                    }
                };
                format!("<CHAT{}>", index + 1)
            })
            .into_owned();
        out = patterns.uuid.replace_all(&out, "<UUID>").into_owned();
        out = patterns.hex.replace_all(&out, "<HEX>").into_owned();
        out = patterns.time.replace_all(&out, "<TIME>").into_owned();
        out = patterns.millis.replace_all(&out, "<MS>").into_owned();
        out = patterns
            .numbers
            .replace_all(&out, |found: &Captures| format!("{}<N>", &found[1]))
            .into_owned();
        out = patterns
            .revision
            .replace_all(&out, |found: &Captures| format!("{}\"<REV>\"", &found[1]))
            .into_owned();
        out = patterns.clock.replace_all(&out, "<CLOCK>").into_owned();
        out = patterns
            .timing
            .replace_all(&out, |found: &Captures| format!("{}=<N>", &found[1]))
            .into_owned();
        out = patterns
            .wrapped
            .replace_all(&out, |found: &Captures| format!("{}=<N>", &found[1]))
            .into_owned();
        out = patterns
            .browser
            .replace_all(&out, |found: &Captures| {
                format!("{}\"<BROWSER>\"", &found[1])
            })
            .into_owned();
        out = patterns
            .host
            .replace_all(&out, "\"host\":\"<HOST>\"")
            .into_owned();
        out = patterns
            .process
            .replace_all(&out, "process <N> on <HOST>")
            .into_owned();
        out = patterns
            .runtime_line
            .replace_all(&out, |found: &Captures| format!("{}<RUNTIME>", &found[1]))
            .into_owned();
        out = patterns
            .runtime_json
            .replace_all(&out, |found: &Captures| format!("{}<RUNTIME>\"", &found[1]))
            .into_owned();
        out
    }
}

// ─── The world of one scenario ───────────────────────────────────────────────────────────

struct World {
    name: String,
    ws: PathBuf,
    data: PathBuf,
    home: PathBuf,
    log: PathBuf,
    env: Vec<(String, String)>,
    held: Vec<(String, OwnershipLease)>,
}

fn set(env: &mut Vec<(String, String)>, key: &str, value: Option<String>) {
    env.retain(|(name, _)| name != key);
    if let Some(value) = value {
        env.push((key.to_string(), value));
    }
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn base_env(root: &Path, bin: &Path, world: &World) -> Vec<(String, String)> {
    let missing = text(&root.join("missing"));
    let home = text(&world.home);
    let join = |dir: &Path, name: &str| text(&dir.join(name));
    [
        ("PATH", text(bin)),
        ("HOME", home.clone()),
        ("USERPROFILE", home),
        ("TZ", "UTC".to_string()),
        ("CODEX_HOME", join(&world.home, "codex")),
        ("CLAUDE_CONFIG_DIR", join(&world.home, "claude")),
        ("VIBE_HOME", join(&world.home, "vibe")),
        ("XDG_DATA_HOME", join(&world.home, "xdg-data")),
        ("XDG_CONFIG_HOME", join(&world.home, "xdg-config")),
        ("UBUME_DATA_DIR", text(&world.data)),
        (
            "CODEXA_DATA_DIR",
            join(root, &format!("legacy-{}", world.name)),
        ),
        ("UBUME_UPDATE_CHECK", "0".to_string()),
        ("CODEX_EXECUTABLE", missing.clone()),
        ("CLAUDE_EXECUTABLE", missing.clone()),
        ("AGY_EXECUTABLE", missing.clone()),
        ("VIBE_EXECUTABLE", missing),
        ("UBUME_TEST_PROMPT_LOG", join(&world.log, "prompts.jsonl")),
        ("UBUME_TEST_ARGV_LOG", join(&world.log, "argv.jsonl")),
        ("UBUME_TEST_PID_FILE", join(&world.log, "pid")),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_string(), value))
    .collect()
}

/// Puts the keys of the objects the store writes in the interactive app's order into one
/// order on both sides: the user and assistant events and the progress entries of a run.
///
/// The reference's headless run builds these objects with its own key order (a user event is
/// `id, type, createdAt, turnId, prompt`, an assistant event has `turnId` before `content`, a
/// progress entry puts `sequence` after `updatedAt`), while the store writes new objects of
/// these kinds in the interactive app's order. These are the only comparisons loosened, and
/// only in key order: every key and value is still compared.
///
/// The model cache file (`.ubume-model-cache.json`) is written by the provider runtime, whose
/// model entries serialize in a different key order than the reference's (`providerId` and
/// `verifiedAt` first instead of `id`, `modelId`, `label`); every key of that file is sorted on
/// both sides.
fn loosen(path: &str, content: &str) -> String {
    fn walk(value: &mut Value, in_progress: bool, everything: bool) {
        match value {
            Value::Array(items) => {
                for item in items {
                    walk(item, in_progress, everything);
                }
            }
            Value::Object(object) => {
                // The reference saves no row details with a tool's activity.
                if object.contains_key("command") && object.contains_key("startedAt") {
                    object.retain(|key, _| key != "details");
                }
                let kind = object.get("type").and_then(Value::as_str);
                if everything || in_progress || matches!(kind, Some("user" | "assistant")) {
                    object.sort_keys();
                }
                for (key, child) in object.iter_mut() {
                    walk(child, key == "progressEntries", everything);
                }
            }
            _ => {}
        }
    }
    let everything = path.ends_with(".ubume-model-cache.json");
    // The masks stand where numbers were, which is not JSON until they are quoted.
    let masked = Regex::new(r"(: )(<[A-Z0-9]+>)")
        .expect("a valid pattern")
        .replace_all(content, "$1\"$2\"")
        .into_owned();
    match ubume_json::from_str::<Value>(&masked) {
        Ok(mut value) => {
            walk(&mut value, false, everything);
            ubume_json::stringify_pretty(&value)
        }
        Err(_) => content.to_string(),
    }
}

/// The reference saves the level of Codex's `config.toml`, here `high`, with a chat; Ubume saves
/// only a level somebody picked, and no Codex chat of these scenarios had one. Takes that one key
/// out of what the reference recorded, in a saved chat's metadata only: a route is followed by no
/// message count.
fn without_inherited_level(want: &str) -> String {
    Regex::new(
        r#"("providerId":\s*"openai",\s*"modelId":\s*"[^"]*",\s*"backendKind":\s*"codex-cli-auth",)\s*"reasoning":\s*"high",(\s*"messageCount")"#,
    )
    .expect("a valid pattern")
    .replace_all(want, "$1$2")
    .into_owned()
}

struct Context<'a> {
    root: &'a Path,
    bin: &'a Path,
}

impl Context<'_> {
    fn templated(&self, world: &World, chats: &[String], input: &str) -> String {
        let mut out = input
            .replace("{ROOT}", &text(self.root))
            .replace("{WS}", &text(&world.ws))
            .replace("{DATA}", &text(&world.data))
            .replace("{HOME}", &text(&world.home))
            .replace("{BIN}", &text(self.bin))
            .replace("{LOG}", &text(&world.log));
        let token = Regex::new(r"\{CHAT([0-9]+)\}").expect("a valid pattern");
        out = token
            .replace_all(&out, |found: &Captures| {
                let number: usize = found[1].parse().unwrap_or(0);
                chats
                    .get(number.wrapping_sub(1))
                    .cloned()
                    .unwrap_or_else(|| format!("chat_unknown-{}", &found[1]))
            })
            .into_owned();
        out
    }

    fn apply_env(
        &self,
        world: &World,
        chats: &[String],
        env: &BTreeMap<String, Option<String>>,
        target: &mut Vec<(String, String)>,
    ) {
        for (key, value) in env {
            set(
                target,
                key,
                value
                    .as_deref()
                    .map(|value| self.templated(world, chats, value)),
            );
        }
    }
}

fn walk(dir: &Path, base: &Path, files: &mut Vec<(String, String)>, prefix: &str) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            walk(&path, base, files, prefix);
        } else if kind.is_file()
            && let Ok(bytes) = fs::read(&path)
        {
            let relative = text(path.strip_prefix(base).unwrap_or(&path));
            let content = match String::from_utf8(bytes) {
                Ok(content) => content,
                Err(_) => "<binary>".to_string(),
            };
            let content = if prefix == "log" && relative == "pid" {
                "<PID>".to_string()
            } else {
                content
            };
            files.push((format!("{prefix}/{relative}"), content));
        }
    }
}

/// The files of a world in the order the reference lists them: data, home, workspace, logs.
fn snapshot(world: &World) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (label, dir) in [
        ("data", &world.data),
        ("home", &world.home),
        ("ws", &world.ws),
        ("log", &world.log),
    ] {
        // Each folder's entries are sorted by name and walked depth first, as the reference does.
        walk(dir, dir, &mut out, label);
    }
    out
}

struct Repeat {
    text: Vec<u8>,
    left: usize,
    at: usize,
}

impl Read for Repeat {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let mut written = 0;
        while written < buffer.len() && self.left > 0 {
            buffer[written] = self.text[self.at % self.text.len()];
            self.at += 1;
            self.left -= 1;
            written += 1;
        }
        Ok(written)
    }
}

fn find_node() -> PathBuf {
    let path = std::env::var("PATH").unwrap_or_default();
    path.split(':')
        .map(|dir| Path::new(dir).join("node"))
        .find(|candidate| candidate.is_file())
        .expect("node is needed for the fake providers")
}

fn host_for(world: &World) -> Host {
    Host::new(
        Platform::current(),
        Env::from_pairs(Platform::current(), world.env.clone()),
        &text(&world.home),
        &text(&world.ws),
    )
}

fn services_for(world: &World) -> CommandServices {
    CommandServices {
        host: host_for(world),
        http: Arc::new(SystemHttp),
        clock: Arc::new(SystemClock),
        zone: Zone::UTC,
        stdin_is_tty: false,
    }
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn env_overrides(value: Option<&Value>) -> BTreeMap<String, Option<String>> {
    value
        .and_then(Value::as_object)
        .map(|object| {
            object
                .iter()
                .map(|(key, value)| (key.clone(), value.as_str().map(str::to_string)))
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn terminal_commands_match_the_reference() {
    let golden: Golden = load_golden("core", "headless_run_commands.json");
    let temp = tempfile::Builder::new()
        .prefix("ubume-run-")
        .tempdir()
        .expect("a temporary directory");
    let root = temp.path().canonicalize().expect("the root resolves");
    let bin = root.join("bin");
    fs::create_dir_all(&bin).expect("bin is created");
    std::os::unix::fs::symlink(find_node(), bin.join("node")).expect("node is linked");
    for (name, source) in &golden.fakes {
        let target = bin.join(name);
        fs::write(&target, source.replace("{BIN}", &text(&bin))).expect("a fake is written");
        ubume_testkit::make_executable(&target);
    }

    let patterns = Patterns::new();
    let context = Context {
        root: &root,
        bin: &bin,
    };
    let mut report = Report::default();
    for scenario in &golden.scenarios {
        run_scenario(&context, &patterns, scenario, &mut report);
    }
    println!("{} comparisons", report.checked());
    report.finish("headless_run_commands");
}

fn run_scenario(
    context: &Context<'_>,
    patterns: &Patterns,
    scenario: &Scenario,
    report: &mut Report,
) {
    let root = context.root;
    let name = scenario.name.clone();
    let mut world = World {
        name: name.clone(),
        ws: root.join("ws").join(&name),
        data: root.join("data").join(&name),
        home: root.join("homes").join(&name),
        log: root.join("logs").join(&name),
        env: Vec::new(),
        held: Vec::new(),
    };
    for dir in [&world.ws, &world.data, &world.home, &world.log] {
        fs::create_dir_all(dir).expect("a world folder is created");
    }
    fs::write(world.ws.join("demo.ts"), "export const result = 0;\n").expect("demo.ts is written");
    world.env = base_env(root, context.bin, &world);
    let mut normalizer = Normalizer {
        patterns,
        root: text(root),
        root_dash: text(root).replace(['/', '\\', ':'], "-"),
        chats: Vec::new(),
    };
    let scenario_env = scenario.env.clone().unwrap_or_default();
    {
        let mut env = std::mem::take(&mut world.env);
        context.apply_env(&world, &normalizer.chats, &scenario_env, &mut env);
        world.env = env;
    }
    let mut before = snapshot(&world);

    for (index, (step, expected)) in scenario.steps.iter().zip(&scenario.outcomes).enumerate() {
        let label = |what: &str| format!("{name} step {index} ({what})");
        let chats = normalizer.chats.clone();
        if let Some(argv) = step.get("run") {
            let mut env = world.env.clone();
            context.apply_env(&world, &chats, &env_overrides(step.get("env")), &mut env);
            let argv: Vec<String> = strings(argv)
                .iter()
                .map(|arg| context.templated(&world, &chats, arg))
                .collect();
            let mut world_for_run = World {
                name: world.name.clone(),
                ws: world.ws.clone(),
                data: world.data.clone(),
                home: world.home.clone(),
                log: world.log.clone(),
                env,
                held: Vec::new(),
            };
            let _ = &mut world_for_run;
            // A pid file left by an earlier step must not count as this run having started.
            let _ = fs::remove_file(world.log.join("pid"));
            let (stdout, stderr, exit) = run_step(context, &world_for_run, &chats, step, &argv);
            let after = snapshot(&world);
            let mut changed = BTreeMap::new();
            let previous: BTreeMap<&String, &String> = before
                .iter()
                .map(|(path, content)| (path, content))
                .collect();
            for (path, content) in &after {
                if previous.get(path) != Some(&content) {
                    let key = normalizer.apply(path);
                    let value = normalizer.apply(content);
                    changed.insert(key, value);
                }
            }
            let present: std::collections::BTreeSet<&String> =
                after.iter().map(|(path, _)| path).collect();
            let removed: Vec<String> = before
                .iter()
                .filter(|(path, _)| !present.contains(path))
                .map(|(path, _)| normalizer.apply(path))
                .collect();
            before = after;
            let stdout = normalizer.apply(&stdout);
            let stderr = normalizer.apply(&stderr);

            report.check(|| label("kind"), "run", expected.kind.as_str());
            report.check(
                || label(&format!("stdout of {argv:?}")),
                stdout,
                without_inherited_level(&owners_of_this_system(
                    &expected.stdout.clone().unwrap_or_default(),
                )),
            );
            report.check(
                || label(&format!("stderr of {argv:?}")),
                stderr,
                expected.stderr.clone().unwrap_or_default(),
            );
            report.check(
                || label(&format!("exit of {argv:?}")),
                Some(exit),
                expected.exit,
            );
            let want_changed = expected.changed.clone().unwrap_or_default();
            report.check(
                || label(&format!("changed files of {argv:?}")),
                changed.keys().cloned().collect::<Vec<_>>(),
                want_changed.keys().cloned().collect::<Vec<_>>(),
            );
            for (path, content) in &changed {
                if let Some(want) = want_changed.get(path) {
                    report.check(
                        || label(&format!("content of {path}")),
                        loosen(path, content),
                        loosen(path, &without_inherited_level(want)),
                    );
                }
            }
            let mut removed = removed;
            removed.sort();
            let mut want_removed = expected.removed.clone().unwrap_or_default();
            want_removed.sort();
            report.check(|| label("removed files"), removed, want_removed);
        } else if let Some(files) = step.get("write").and_then(Value::as_object) {
            for (path, content) in files {
                let target = PathBuf::from(context.templated(&world, &chats, path));
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent).expect("a folder is created");
                }
                fs::write(
                    &target,
                    context.templated(&world, &chats, content.as_str().unwrap_or_default()),
                )
                .expect("a file is written");
            }
            before = snapshot(&world);
            report.check(|| label("kind"), "write", expected.kind.as_str());
        } else if let Some(body) = step.get("providers") {
            let services = services_for(&world);
            let dir = resolve_ubume_workspace_data_dir(&services.host, &text(&world.ws), false);
            let file = services.host.join(&[&dir, "providers.json"]);
            if let Some(parent) = Path::new(&file).parent() {
                fs::create_dir_all(parent).expect("a folder is created");
            }
            let body = match body.as_str() {
                Some(raw) => raw.to_string(),
                None => ubume_json::stringify_pretty(body),
            };
            fs::write(&file, context.templated(&world, &chats, &body))
                .expect("providers.json is written");
            let relative = text(
                Path::new(&file)
                    .strip_prefix(&world.data)
                    .unwrap_or(Path::new(&file)),
            );
            let note = normalizer.apply(&relative);
            before = snapshot(&world);
            report.check(|| label("kind"), "providers", expected.kind.as_str());
            report.check(
                || label("providers path"),
                Some(note),
                expected.note.clone(),
            );
        } else if let Some(paths) = step.get("remove") {
            for path in strings(paths) {
                let target = context.templated(&world, &chats, &path);
                let _ = fs::remove_dir_all(&target).or_else(|_| fs::remove_file(&target));
            }
            before = snapshot(&world);
            report.check(|| label("kind"), "remove", expected.kind.as_str());
        } else if let Some(resource) = step.get("hold").and_then(Value::as_str) {
            let resource = context.templated(&world, &chats, resource);
            let services = services_for(&world);
            match acquire_ownership(
                &services.host,
                &text(&world.ws),
                &resource,
                &SystemClock as &dyn Clock,
            ) {
                Ok(lease) => world.held.push((resource, lease)),
                Err(error) => report.check(|| label("hold"), format!("{error:?}"), String::new()),
            }
            before = snapshot(&world);
            report.check(|| label("kind"), "hold", expected.kind.as_str());
        } else if let Some(resource) = step.get("release").and_then(Value::as_str) {
            let resource = context.templated(&world, &chats, resource);
            if let Some(at) = world.held.iter().position(|(held, _)| *held == resource) {
                let (_, mut lease) = world.held.remove(at);
                let _ = lease.release();
            }
            before = snapshot(&world);
            report.check(|| label("kind"), "release", expected.kind.as_str());
        }
    }
    for (_, mut lease) in world.held.drain(..) {
        let _ = lease.release();
    }
}

/// What the reference prints here when a lock has an owner. The golden comes from macOS; on
/// Linux both apps also record when the owner started, after the time the lock was made.
fn owners_of_this_system(stdout: &str) -> String {
    let owner = r#""token":"[redacted]","createdAt":"<TIME>""#;
    if Platform::current() == Platform::Linux {
        stdout.replace(owner, &format!(r#"{owner},"startTime":<N>"#))
    } else {
        stdout.to_string()
    }
}

fn run_step(
    context: &Context<'_>,
    world: &World,
    chats: &[String],
    step: &Value,
    argv: &[String],
) -> (String, String, i32) {
    let services = services_for(world);
    let (stdout, out) = OutputStream::capture();
    let (stderr, err) = OutputStream::capture();
    let cancel = CancelToken::new();
    let mut stdin: Option<Box<dyn Read + Send>> = None;
    if let Some(input) = step.get("stdin").and_then(Value::as_str) {
        let input = context.templated(world, chats, input);
        stdin = Some(Box::new(std::io::Cursor::new(input.into_bytes())));
    } else if let Some(encoded) = step.get("stdinBase64").and_then(Value::as_str) {
        use base64::Engine;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .expect("valid base64");
        stdin = Some(Box::new(std::io::Cursor::new(bytes)));
    } else if let Some(repeat) = step.get("stdinRepeat").and_then(Value::as_object) {
        let text = repeat.get("text").and_then(Value::as_str).unwrap_or("a");
        let count = repeat.get("count").and_then(Value::as_u64).unwrap_or(0) as usize;
        stdin = Some(Box::new(Repeat {
            text: text.as_bytes().to_vec(),
            left: count * text.len(),
            at: 0,
        }));
    }
    match step.get("interrupt").and_then(Value::as_str) {
        Some("immediately") => cancel.cancel(),
        Some("pid-file") => {
            let pid_file = world.log.join("pid");
            let token = cancel.clone();
            std::thread::spawn(move || {
                let started = Instant::now();
                while !pid_file.exists() && started.elapsed() < Duration::from_secs(30) {
                    std::thread::sleep(Duration::from_millis(20));
                }
                std::thread::sleep(Duration::from_millis(100));
                token.cancel();
            });
        }
        _ => {}
    }
    let exit = run_terminal_command(
        argv,
        &services,
        CommandIo { stdout, stderr },
        TerminalCommandOptions {
            cancel: Some(cancel),
            stdin,
        },
    );
    (out.text(), err.text(), exit)
}
