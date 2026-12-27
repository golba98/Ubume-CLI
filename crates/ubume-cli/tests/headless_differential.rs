//! Side by side: the reference's `bin/ubume.js` and the built `ubume` binary run the same
//! non-interactive command lines, each in its own identical throwaway home, and are compared on
//! exit code, standard output, standard error and the files left behind.
//!
//! Needs the reference: runs only when `UBUME_TS_ORACLE` names it. Neither app can reach a real
//! provider: executables are fakes inside the home, or missing; the network is loopback only.
//! Values that differ on every run are normalised by name in `patterns` and `Names` and nowhere else.
#![cfg(unix)]

mod e2e_headless;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::Duration;

use e2e_headless::{AGY_FIXTURE, DIFFERENTIAL_CODEX, Finished, HEADLESS_FIXTURE, Program, Sandbox};
use regex::Regex;
use ubume_json::{Value, json};
use ubume_testkit::{LoopbackRequest, LoopbackResponse, LoopbackServer, oracle_dir};

type Setup = fn(&mut Sandbox, &str);
/// Runs the commands of one scenario with `run(args, stdin)` and returns what each printed.
type Script = fn(&mut dyn FnMut(&[&str], Option<&[u8]>) -> Finished) -> Vec<Finished>;

struct Scenario {
    name: String,
    setup: Setup,
    script: Script,
    /// Start a loopback model server and pass its URL to `setup`.
    server: bool,
}

#[derive(Debug, PartialEq)]
struct Outcome {
    runs: Vec<(Option<i32>, String, String)>,
    files: BTreeMap<String, String>,
    requests: Vec<String>,
}

fn nothing(_: &mut Sandbox, _: &str) {}

fn chat_server() -> LoopbackServer {
    LoopbackServer::start(|request: &LoopbackRequest| {
        let path = request.path.split('?').next().unwrap_or("");
        if path.ends_with("/models") {
            return if path.starts_with("/api/v1/") {
                LoopbackResponse::json(
                    200,
                    &json!({ "models": [{
                        "type": "llm", "key": "chat-fixture",
                        "capabilities": { "trained_for_tool_use": false },
                        "loaded_instances": [{ "id": "chat-fixture", "config": { "context_length": 32768 } }]
                    }] }),
                )
            } else {
                LoopbackResponse::json(
                    200,
                    &json!({ "data": [{
                        "id": "chat-fixture", "type": "model", "display_name": "Chat Fixture",
                        "name": "chat-fixture", "max_context_length": 32768,
                        "capabilities": {
                            "completion_chat": true, "function_calling": true,
                            "vision": false, "reasoning": true
                        }
                    }] }),
                )
            };
        }
        LoopbackResponse::stream(
            "text/event-stream",
            [
                "data: {\"choices\":[{\"delta\":{\"content\":\"Hi there!\"},\"finish_reason\":null}]}\n\n",
                "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                "data: [DONE]\n\n",
            ],
            Duration::ZERO,
        )
    })
}

/// What differs on every run, replaced by name. Compiled once: building these is slow in a
/// development build and the file trees hold many files.
fn patterns() -> &'static [(Regex, &'static str)] {
    static PATTERNS: std::sync::OnceLock<Vec<(Regex, &'static str)>> = std::sync::OnceLock::new();
    PATTERNS.get_or_init(|| {
        [
            (
                r"chat_[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}",
                "<chat-id>",
            ),
            (
                r"[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(\.[0-9]+)?Z",
                "<time>",
            ),
            (r"(elapsed_ms|delta_ms)=[0-9]+", "$1=<n>"),
            (r#""pid":[0-9]+"#, "\"pid\":<n>"),
            (r#""([A-Za-z]+At)":\s*[0-9]{13}"#, "\"$1\":0"),
            (r#""durationMs":\s*[0-9]+"#, "\"durationMs\":0"),
            (r#""revision":\s*"[^"]*""#, "\"revision\":\"<revision>\""),
            (r"[0-9]{1,2}:[0-9]{2}:[0-9]{2} [AP]M", "<clock>"),
            // Harness sessions are named by random ids; the route fingerprint hashes the
            // workspace folder and the server's port, which differ between two sandboxes.
            (
                r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}",
                "<uuid>",
            ),
            (
                r#""routeFingerprint":\s*"[0-9a-f]{64}""#,
                "\"routeFingerprint\":\"<fingerprint>\"",
            ),
            // The one known difference: `doctor` names its runtime ("Bun 1.5.0" there, this
            // program itself here). Proposed DIVERGENCES entry; the check's status is still
            // compared.
            (
                r#"(runtime: |"message":")(Bun [0-9]+\.[0-9]+\.[0-9]+|Ubume [0-9.]+ \(native\))"#,
                "$1<runtime>",
            ),
        ]
        .into_iter()
        .map(|(pattern, with)| (Regex::new(pattern).expect("a pattern"), with))
        .collect()
    })
}

/// Rewrites a sandbox's own names: its folder, workspace id, server address and saved chats.
struct Names {
    root: String,
    /// The folder as the Harness writes it into a file name, with its slashes as dashes.
    root_dashed: String,
    package: String,
    key: String,
    server: String,
    chats: Vec<String>,
}

impl Names {
    fn of(sandbox: &Sandbox, server: &str) -> Names {
        Names {
            root: sandbox.root().display().to_string(),
            root_dashed: sandbox.root().display().to_string().replace('/', "-"),
            package: oracle_dir()
                .map(|dir| dir.display().to_string())
                .unwrap_or_default(),
            key: sandbox.key(),
            server: server.trim_start_matches("http://").to_string(),
            chats: chat_ids(sandbox),
        }
    }

    fn apply(&self, text: &str) -> String {
        let mut text = text
            .replace(&format!("{}/bin/", self.package), "<package>/bin/")
            .replace(&self.root_dashed, "<root-dashed>")
            .replace(&self.root, "<root>")
            .replace(&self.key, "<workspace>");
        if !self.server.is_empty() {
            text = text.replace(&self.server, "<server>");
        }
        // Saved chats, named by the order they were created in.
        for (index, id) in self.chats.iter().enumerate() {
            text = text.replace(id.as_str(), &format!("<chat-{}>", index + 1));
        }
        for (pattern, with) in patterns() {
            text = pattern.replace_all(&text, *with).into_owned();
        }
        text
    }
}

/// The ids of the chats saved in the sandbox, oldest first.
fn chat_ids(sandbox: &Sandbox) -> Vec<String> {
    let dir = sandbox
        .data()
        .join("chats")
        .join(sandbox.key())
        .join("conversations");
    let mut found: Vec<(f64, String)> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let id = entry.file_name().to_string_lossy().into_owned();
            let text = fs::read_to_string(entry.path().join("snapshot.json")).ok()?;
            let value: Value = ubume_json::from_str(&text).ok()?;
            let created = value["messages"][0]["createdAt"].as_f64().unwrap_or(0.0);
            Some((created, id))
        })
        .collect();
    found.sort_by(|a, b| a.0.total_cmp(&b.0));
    found.into_iter().map(|(_, id)| id).collect()
}

/// The reference saves the level of Codex's `config.toml` with a chat, and lists it; Ubume saves only a level
/// somebody picked, and no Codex chat here has one. Takes that one key out of what the
/// reference wrote.
fn without_inherited_level(saved: &str) -> String {
    Regex::new(
        r#"("providerId":\s*"openai",\s*"modelId":\s*"[^"]*",\s*"backendKind":\s*"codex-cli-auth",)\s*"reasoning":\s*"high",(\s*"messageCount")"#,
    )
    .expect("a pattern")
    .replace_all(saved, "$1$2")
    .into_owned()
}

/// The scenario whose model has no level anyone could pick.
const NO_LEVELS: &str = "agy provider failure";

fn tree(
    sandbox: &Sandbox,
    names: &Names,
    no_levels: bool,
    reference: bool,
) -> BTreeMap<String, String> {
    fn walk(dir: &Path, root: &Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let relative = path.strip_prefix(root).unwrap_or(&path);
            if relative.starts_with("bin") {
                continue;
            }
            if path.is_dir() {
                walk(&path, root, out);
            } else {
                out.push(path);
            }
        }
    }
    let mut files = Vec::new();
    walk(sandbox.root(), sandbox.root(), &mut files);
    let mut tree = BTreeMap::new();
    for path in files {
        let relative = path
            .strip_prefix(sandbox.root())
            .unwrap_or(&path)
            .display()
            .to_string();
        let relative = names.apply(&relative);
        // The Harness's own stores are named and keyed by random session ids, so which file is
        // which cannot be told apart between two runs: their names are counted, not their
        // contents. (Ubume's own session files, which name the Harness session, are compared.)
        let internal = relative.contains("/local-harness/");
        let content = if internal
            || path
                .extension()
                .is_some_and(|extension| extension == "zstd")
        {
            "<harness-internal>".to_string()
        } else {
            let bytes = fs::read(&path).unwrap_or_default();
            let mut text = names.apply(&String::from_utf8_lossy(&bytes));
            if no_levels {
                // The reference records its built-in level where this application has none.
                let level = ubume_testkit::reference_reasoning("");
                text = text.replace(
                    r#""reasoningLevel": """#,
                    &format!(r#""reasoningLevel": "{level}""#),
                );
            }
            if reference {
                text = without_inherited_level(&text);
            }
            settle_events(text)
        };
        tree.entry(relative)
            .and_modify(|existing: &mut String| {
                existing.push('|');
                existing.push_str(&content);
            })
            .or_insert(content);
    }
    tree
}

fn execute(program: Program, scenario: &Scenario) -> Outcome {
    let mut sandbox = Sandbox::new();
    sandbox.env.set("UBUME_EXEC_TIMING", "0");
    sandbox.env.pick_high_level();
    let server = scenario.server.then(chat_server);
    let url = server
        .as_ref()
        .map(|server| server.url().to_string())
        .unwrap_or_default();
    (scenario.setup)(&mut sandbox, &url);
    let mut raw = Vec::new();
    let finished = {
        // Codex's `config.toml` sets Codex's level only. For another provider a person says
        // it on the command line.
        // The model of `agy provider failure` offers no levels, so the reference refuses a
        // flag there; `tree` settles that scenario's record instead.
        let by_flag = ["agy", "local"]
            .iter()
            .any(|kind| scenario.name.starts_with(kind))
            && scenario.name != NO_LEVELS;
        let mut run = |args: &[&str], stdin: Option<&[u8]>| {
            let mut args = args.to_vec();
            if by_flag && args.first() == Some(&"exec") {
                args.splice(1..1, ["-c", "model_reasoning_effort=high"]);
            }
            let finished = sandbox.run_program(program, &args, stdin);
            raw.push(finished.clone());
            finished
        };
        (scenario.script)(&mut run)
    };
    let names = Names::of(&sandbox, &url);
    let reference = matches!(program, Program::Reference(_));
    let runs = finished
        .iter()
        .map(|run| {
            let mut stdout = names.apply(&run.stdout);
            if reference {
                stdout = without_inherited_level(&stdout);
            }
            (run.code, stdout, names.apply(&run.stderr))
        })
        .collect();
    let requests = server
        .iter()
        .flat_map(|server| server.requests())
        .map(|request| {
            names.apply(&format!(
                "{} {} {}",
                request.method,
                request.path,
                request.body_text()
            ))
        })
        .collect();
    Outcome {
        runs,
        files: tree(&sandbox, &names, scenario.name == NO_LEVELS, reference),
        requests,
    }
}

/// `value` with its own keys sorted; what it holds is left alone.
fn sort_own_keys(value: &mut Value) {
    if let Value::Object(map) = value {
        let mut entries: Vec<_> = std::mem::take(map).into_iter().collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        *map = entries.into_iter().collect();
    }
}

/// Takes out the row details of tools' activities, which the reference does not save.
fn drop_tool_details(value: &mut Value) {
    match value {
        Value::Object(map) => {
            if map.contains_key("command") && map.contains_key("startedAt") {
                map.retain(|key, _| key != "details");
            }
            map.values_mut().for_each(drop_tool_details);
        }
        Value::Array(items) => items.iter_mut().for_each(drop_tool_details),
        _ => {}
    }
}

/// A saved conversation with the keys of its events and of their progress entries sorted, the
/// one order that differs (`DIVERGENCES.md` 46). Everything else keeps its order, and the size
/// of the text as it was written is kept beside it, so that its layout is compared too. Any
/// other text is returned as it is.
fn settle_events(text: String) -> String {
    let Ok(mut value) = ubume_json::from_str::<Value>(&text) else {
        return text;
    };
    // The size and line count are those of the text without the details.
    let written = ubume_json::stringify_pretty(&value);
    drop_tool_details(&mut value);
    let kept = ubume_json::stringify_pretty(&value);
    let size = text.len() - (written.len() - kept.len());
    let lines = text.lines().count() - (written.lines().count() - kept.lines().count());
    let Some(Value::Array(events)) = value
        .get_mut("session")
        .and_then(|session| session.get_mut("events"))
    else {
        return text;
    };
    for event in events {
        if let Some(Value::Array(entries)) = event.get_mut("progressEntries") {
            entries.iter_mut().for_each(sort_own_keys);
        }
        sort_own_keys(event);
    }
    format!(
        "{}\n{size} bytes, {lines} lines",
        ubume_json::stringify_pretty(&value)
    )
}

fn clip(text: &str) -> String {
    text.chars().take(200000).collect()
}

/// What the reference's harness keeps for itself and this program has no use for: its profile
/// with the packages it starts from, and a cache it makes again when it is gone
/// (DIVERGENCES.md, 81).
fn is_the_harnesss_own(file: &str) -> bool {
    file.split_once("/local-harness/v-0.1.2-rc.1/")
        .is_some_and(|(_, inside)| {
            inside.starts_with("profiles/") || inside.starts_with("storages/session_projcache/")
        })
}

/// Runs every scenario through both apps and fails with every difference found.
fn compare(scenarios: Vec<Scenario>) {
    let Some(oracle) = oracle_dir() else { return };
    let mut problems = Vec::new();
    for scenario in &scenarios {
        if std::env::var("UBUME_DIFF_ONLY").is_ok_and(|only| !scenario.name.contains(&only)) {
            continue;
        }
        let mut want = execute(Program::Reference(&oracle), scenario);
        // Only the reference's: the port may not write any of it.
        want.files.retain(|file, _| !is_the_harnesss_own(file));
        let got = execute(Program::Port, scenario);
        if want == got {
            continue;
        }
        let mut report = format!("== {}\n", scenario.name);
        for (index, (a, b)) in want.runs.iter().zip(&got.runs).enumerate() {
            if a != b {
                report += &format!(
                    "run {index}\n reference: code {:?}\n{}\n--- stderr\n{}\n port: code {:?}\n{}\n--- stderr\n{}\n",
                    a.0,
                    clip(&a.1),
                    clip(&a.2),
                    b.0,
                    clip(&b.1),
                    clip(&b.2)
                );
            }
        }
        for key in want
            .files
            .keys()
            .chain(got.files.keys())
            .collect::<std::collections::BTreeSet<_>>()
        {
            if want.files.get(key) != got.files.get(key) {
                report += &format!(
                    "file {key}\n reference: {:?}\n port: {:?}\n",
                    want.files.get(key).map(|text| clip(text)),
                    got.files.get(key).map(|text| clip(text))
                );
            }
        }
        if want.requests != got.requests {
            report += &format!(
                "server requests\n reference: {:?}\n port: {:?}\n",
                want.requests, got.requests
            );
        }
        problems.push(report);
    }
    assert!(
        problems.is_empty(),
        "{} scenario(s) differ:\n{}",
        problems.len(),
        problems.join("\n")
    );
}

/// A scenario that runs these command lines in order.
macro_rules! lines {
    ($name:expr, $setup:expr, $server:expr, [$([$($arg:expr),*]),+]) => {
        Scenario {
            name: $name.to_string(),
            setup: $setup,
            server: $server,
            script: |run| vec![$(run(&[$($arg),*], None)),+],
        }
    };
}

fn fake_codex(sandbox: &mut Sandbox, _: &str) {
    let path = sandbox.write_executable("fakes/codex", DIFFERENTIAL_CODEX);
    sandbox
        .env
        .set("CODEX_EXECUTABLE", &path.display().to_string());
    sandbox.env.set(
        "UBUME_TEST_CODEX_LOG",
        &sandbox.root().join("codex.jsonl").display().to_string(),
    );
    sandbox
        .env
        .set("UBUME_TEST_SECRET_TOKEN", "fixture-secret-value-9981");
}

fn fake_agy(sandbox: &mut Sandbox, _: &str) {
    let path = sandbox.write_executable("fakes/agy", AGY_FIXTURE);
    sandbox
        .env
        .set("AGY_EXECUTABLE", &path.display().to_string());
    sandbox.env.set(
        "UBUME_TEST_AGY_LOG",
        &sandbox.root().join("agy.jsonl").display().to_string(),
    );
    sandbox.env.set(
        "UBUME_TEST_PID_FILE",
        &sandbox.root().join("pid").display().to_string(),
    );
}

fn local_model(sandbox: &mut Sandbox, url: &str) {
    sandbox.env.set("UBUME_BROWSER_ENABLED", "0");
    fs::write(
        sandbox.providers_file(),
        ubume_json::stringify(&json!({
            "activeRoute": { "providerId": "local", "modelId": "chat-fixture", "localBackend": "lm-studio" },
            "providers": { "local": { "baseUrl": format!("{url}/v1") } }
        })),
    )
    .expect("settings are written");
}

fn outside_file(sandbox: &mut Sandbox, url: &str) {
    fake_codex(sandbox, url);
    fs::write(sandbox.root().join("outside.txt"), "outside\n").expect("a file outside");
}

#[test]
fn help_version_unknown_and_per_command_help_print_the_same() {
    let mut scenarios = vec![
        lines!("--help", nothing, false, [["--help"]]),
        lines!("-h", nothing, false, [["-h"]]),
        lines!("--version", nothing, false, [["--version"]]),
        lines!("-v", nothing, false, [["-v"]]),
        lines!("unknown command", nothing, false, [["bogus"]]),
        lines!("unknown flag", nothing, false, [["--bogus"]]),
        lines!(
            "unknown exec flag",
            nothing,
            false,
            [["exec", "--bogus", "x"]]
        ),
        lines!(
            "unknown sessions action",
            nothing,
            false,
            [["sessions", "bogus"]]
        ),
        lines!(
            "unknown status flag",
            nothing,
            false,
            [["status", "--bogus"]]
        ),
    ];
    macro_rules! helps {
        ($($command:expr),*) => {$(
            scenarios.push(lines!(concat!("help ", $command), nothing, false, [["help", $command]]));
            scenarios.push(lines!(concat!($command, " --help"), nothing, false, [[$command, "--help"]]));
        )*};
    }
    helps!(
        "exec",
        "browser",
        "doctor",
        "status",
        "config",
        "providers",
        "models",
        "sessions"
    );
    compare(scenarios);
}

#[test]
fn inspection_commands_print_the_same_plain_and_as_json() {
    compare(vec![
        lines!("doctor", nothing, false, [["doctor"], ["doctor", "--json"]]),
        lines!("status", nothing, false, [["status"], ["status", "--json"]]),
        lines!("config", nothing, false, [["config"], ["config", "--json"]]),
        lines!(
            "providers",
            nothing,
            false,
            [["providers"], ["providers", "--json"]]
        ),
        lines!(
            "models",
            nothing,
            false,
            [
                ["models"],
                ["models", "--json"],
                ["models", "--provider", "anthropic"],
                ["models", "--provider", "anthropic", "--json"]
            ]
        ),
        lines!(
            "sessions",
            nothing,
            false,
            [
                ["sessions", "list"],
                ["sessions", "list", "--json"],
                ["sessions", "show"],
                ["sessions", "show", "chat_missing"],
                ["sessions", "show", "chat_missing", "--json"],
                ["sessions", "transcript", "chat_missing"],
                ["sessions", "transcript", "chat_missing", "--json"],
                ["sessions", "diff", "chat_missing"],
                ["sessions", "diff", "chat_missing", "--json"]
            ]
        ),
        lines!(
            "headless benchmark without a provider",
            nothing,
            false,
            [["--headless-benchmark", "print"]]
        ),
        lines!(
            "exec without a prompt",
            nothing,
            false,
            [["exec"], ["exec", "--json"]]
        ),
    ]);
}

#[test]
fn inspection_commands_with_fake_providers_print_the_same() {
    compare(vec![
        lines!(
            "doctor with codex",
            fake_codex,
            false,
            [
                ["doctor"],
                ["doctor", "--json"],
                ["doctor", "--probe"],
                ["doctor", "--probe", "--json"]
            ]
        ),
        lines!(
            "status and config with codex",
            fake_codex,
            false,
            [
                ["status", "--json"],
                ["config", "--json"],
                ["providers", "--json"]
            ]
        ),
    ]);
}

fn fake_claude(sandbox: &mut Sandbox, _: &str) {
    let path = sandbox.write_executable("fakes/claude", HEADLESS_FIXTURE);
    sandbox
        .env
        .set("CLAUDE_EXECUTABLE", &path.display().to_string());
}

fn anthropic_api(sandbox: &mut Sandbox, url: &str) {
    fs::write(
        sandbox.providers_file(),
        ubume_json::stringify(&json!({ "providers": { "anthropic": {
            "api_key": "fixture-private-key",
            "base_url": format!("{url}/v1")
        } } })),
    )
    .expect("settings are written");
}

/// Each listing run the way a person meets it: first, refreshed, then again from the cache.
macro_rules! listing {
    ($name:expr, $setup:expr, $server:expr, $provider:expr) => {
        lines!(
            $name,
            $setup,
            $server,
            [
                ["models", "--provider", $provider],
                ["models", "--provider", $provider, "--refresh"],
                ["models", "--provider", $provider],
                ["models", "--provider", $provider, "--json"],
                ["models", "--provider", $provider, "--refresh", "--json"]
            ]
        )
    };
}

fn model_listings() -> Vec<Scenario> {
    vec![
        listing!("models with codex", fake_codex, false, "openai"),
        listing!("models with agy", fake_agy, false, "google"),
        listing!("models with local", local_model, true, "local"),
        listing!("models with claude code", fake_claude, false, "anthropic"),
        listing!(
            "models with the anthropic api",
            anthropic_api,
            true,
            "anthropic"
        ),
        listing!("models of codex, unavailable", nothing, false, "openai"),
        listing!("models of google, unavailable", nothing, false, "google"),
        listing!(
            "models of anthropic, unavailable",
            nothing,
            false,
            "anthropic"
        ),
        listing!("models of mistral, unavailable", nothing, false, "mistral"),
        listing!("models of local, unavailable", nothing, false, "local"),
    ]
}

/// The model listings and the model cache byte for byte, for every provider that can be listed
/// with fakes, and for the ones that are not available.
#[test]
fn model_listings_print_the_same_byte_for_byte() {
    compare(model_listings());
}

fn codex_exec_scenarios() -> Vec<Scenario> {
    let mut scenarios = vec![
        lines!(
            "codex success",
            fake_codex,
            false,
            [["exec", "--provider", "openai", "hello there"]]
        ),
        lines!(
            "codex success json",
            fake_codex,
            false,
            [["exec", "--provider", "openai", "--json", "hello there"]]
        ),
        lines!(
            "codex no-save",
            fake_codex,
            false,
            [[
                "exec",
                "--provider",
                "openai",
                "--no-save",
                "--json",
                "hello"
            ]]
        ),
        lines!(
            "codex provider failure",
            fake_codex,
            false,
            [
                ["exec", "--provider", "openai", "FAIL_PROVIDER"],
                ["exec", "--provider", "openai", "--json", "FAIL_PROVIDER"]
            ]
        ),
        lines!(
            "codex missing executable",
            nothing,
            false,
            [
                ["exec", "--provider", "openai", "hello"],
                ["exec", "--provider", "openai", "--json", "hello"]
            ]
        ),
        lines!(
            "codex changes a file",
            fake_codex,
            false,
            [["exec", "--provider", "openai", "--json", "CHANGE_FILE"]]
        ),
        lines!(
            "codex prompt outside the workspace",
            outside_file,
            false,
            [
                [
                    "exec",
                    "--provider",
                    "openai",
                    "--json",
                    "read /etc/hosts and summarise"
                ],
                [
                    "exec",
                    "--provider",
                    "openai",
                    "--json",
                    "show ../outside.txt"
                ],
                [
                    "exec",
                    "--provider",
                    "openai",
                    "--json",
                    "--file",
                    "../outside.txt",
                    "review"
                ]
            ]
        ),
        lines!(
            "codex secrets are hidden",
            fake_codex,
            false,
            [
                ["exec", "--provider", "openai", "SHOW_SECRETS"],
                ["exec", "--provider", "openai", "--json", "SHOW_SECRETS"]
            ]
        ),
    ];
    scenarios.push(Scenario {
        name: "codex piped standard input".into(),
        setup: fake_codex,
        server: false,
        script: |run| {
            vec![
                run(
                    &["exec", "--provider", "openai", "--stdin"],
                    Some(b"prompt from a pipe\n"),
                ),
                run(
                    &["exec", "--provider", "openai", "--stdin", "--json"],
                    Some(b""),
                ),
                run(
                    &["exec", "--provider", "openai", "--json", "--stdin"],
                    Some("héllo \u{1F600} piped\r\nsecond line\n".as_bytes()),
                ),
            ]
        },
    });
    scenarios.push(Scenario {
        name: "codex resume of a saved session".into(),
        setup: fake_codex,
        server: false,
        script: |run| {
            let first = run(
                &["exec", "--provider", "openai", "--json", "first turn"],
                None,
            );
            let id = first.json()["data"]["sessionId"]
                .as_str()
                .unwrap_or("none")
                .to_string();
            let second = run(
                &[
                    "exec",
                    "--provider",
                    "openai",
                    "--json",
                    "--resume",
                    &id,
                    "second turn",
                ],
                None,
            );
            let listed = run(&["sessions", "list", "--json"], None);
            let shown = run(&["sessions", "show", &id, "--json"], None);
            let transcript = run(&["sessions", "transcript", &id], None);
            vec![first, second, listed, shown, transcript]
        },
    });
    scenarios
}

fn other_exec_scenarios() -> Vec<Scenario> {
    let mut scenarios = vec![
        lines!(
            "agy success",
            fake_agy,
            false,
            [
                [
                    "exec",
                    "--provider",
                    "google",
                    "--model",
                    "gemini-fixture-high",
                    "hello"
                ],
                [
                    "exec",
                    "--provider",
                    "google",
                    "--model",
                    "gemini-fixture-high",
                    "--json",
                    "hello"
                ]
            ]
        ),
        lines!(
            "agy provider failure",
            fake_agy,
            false,
            [[
                "exec",
                "--provider",
                "google",
                "--model",
                "claude-fixture",
                "--json",
                "AUTH_FAILURE"
            ]]
        ),
        lines!(
            "agy missing executable",
            nothing,
            false,
            [["exec", "--provider", "google", "--json", "hello"]]
        ),
        lines!(
            "agy unknown model",
            fake_agy,
            false,
            [[
                "exec",
                "--provider",
                "google",
                "--model",
                "unknown",
                "--json",
                "hello"
            ]]
        ),
        lines!(
            "local success",
            local_model,
            true,
            [
                [
                    "exec",
                    "--provider",
                    "local",
                    "--model",
                    "chat-fixture",
                    "Hi"
                ],
                [
                    "exec",
                    "--provider",
                    "local",
                    "--model",
                    "chat-fixture",
                    "--json",
                    "Hi"
                ]
            ]
        ),
        lines!(
            "local no server",
            local_model,
            false,
            [[
                "exec",
                "--provider",
                "local",
                "--model",
                "chat-fixture",
                "--json",
                "Hi"
            ]]
        ),
    ];
    scenarios.push(Scenario {
        name: "agy resume".into(),
        setup: fake_agy,
        server: false,
        script: |run| {
            let first = run(
                &[
                    "exec",
                    "--provider",
                    "google",
                    "--model",
                    "gemini-fixture-high",
                    "--json",
                    "first turn",
                ],
                None,
            );
            let id = first.json()["data"]["sessionId"]
                .as_str()
                .unwrap_or("none")
                .to_string();
            let second = run(
                &[
                    "exec",
                    "--resume",
                    &id,
                    "--model",
                    "gemini-fixture-low",
                    "--json",
                    "second turn",
                ],
                None,
            );
            vec![first, second]
        },
    });
    scenarios.push(Scenario {
        name: "local resume and stdin".into(),
        setup: local_model,
        server: true,
        script: |run| {
            let first = run(
                &[
                    "exec",
                    "--provider",
                    "local",
                    "--model",
                    "chat-fixture",
                    "--json",
                    "Hi",
                ],
                None,
            );
            let id = first.json()["data"]["sessionId"]
                .as_str()
                .unwrap_or("none")
                .to_string();
            let second = run(&["exec", "--resume", &id, "--json", "again"], None);
            let piped = run(&["exec", "--stdin", "--json"], Some(b"from a pipe"));
            vec![first, second, piped]
        },
    });
    scenarios
}

#[test]
fn exec_with_a_fake_codex_behaves_the_same() {
    compare(codex_exec_scenarios());
}

#[test]
fn exec_with_a_fake_antigravity_and_a_local_model_behaves_the_same() {
    compare(other_exec_scenarios());
}

#[test]
fn with_no_level_picked_only_the_reference_sends_one() {
    let Some(oracle) = oracle_dir() else { return };
    // The command lines the fake Codex was started with, when nobody picked a level.
    let started = |program: Program| {
        let mut sandbox = Sandbox::new();
        fake_codex(&mut sandbox, "");
        sandbox.run_program(program, &["exec", "--provider", "openai", "hello"], None);
        fs::read_to_string(sandbox.root().join("codex.jsonl")).expect("Codex was started")
    };
    let theirs = started(Program::Reference(&oracle));
    assert!(
        theirs.contains(r#"model_reasoning_effort=\"high\""#),
        "{theirs}"
    );
    let ours = started(Program::Port);
    assert!(ours.contains("\"exec\""), "{ours}");
    assert!(!ours.contains("model_reasoning_effort"), "{ours}");
}
