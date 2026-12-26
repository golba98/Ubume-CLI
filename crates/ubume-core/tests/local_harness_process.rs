//! The harness runtime against a stand-in harness child: whole runs over the JSON-RPC pipes,
//! bridge requests from the child, restarts when the route changes, cancelling a stalled
//! startup, a child that dies during `session/open`, and importing prompt images through
//! the attachment store.
#![cfg(unix)]

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use ubume_core::cancel::CancelToken;
use ubume_core::config::runtime_config::{default_runtime_config, resolve_runtime_config};
use ubume_core::env::{Env, Platform};
use ubume_core::host::Host;
use ubume_core::provider_runtime::local_harness::runtime::{
    LocalHarnessProcess, LocalHarnessRunner, build_local_harness_prompt_content_blocks,
};
use ubume_core::provider_runtime::types::{ProviderChatRequest, ProviderImageAttachment};
use ubume_core::providers::types::{ProviderEvent, RecordingHandlers};
use ubume_json::json;
use ubume_testkit::{FAKE_STDIO_READER, FakeExecutable};

/// A stand-in for this program as the local runtime. It counts its starts, logs each start and
/// each request, answers the protocol, and plays a short turn for each prompt. The scenario
/// can stall one method in the first start, crash on one method, delay `initialize`, delay
/// the exit after `shutdown`, and ask Ubume for a tool policy during the turn.
const FAKE_HARNESS: &str = r#"
const fs = require("node:fs");
const startsPath = logPath + ".starts";
const generation = fs.existsSync(startsPath) ? Number(fs.readFileSync(startsPath, "utf8")) + 1 : 1;
fs.writeFileSync(startsPath, String(generation));
log({
  start: generation,
  argv: process.argv.slice(2),
  cwd: process.cwd(),
  dshHome: process.env.DSH_HOME,
  model: process.env.UBUME_DSH_MODEL,
  apiKey: process.env.UBUME_DSH_API_KEY,
  permission: process.env.DSH_PERMISSION_MODE,
  protocol: process.env.UBUME_DSH_PROTOCOL ?? null,
});
let nextId = 0;
const waiting = new Map();
const ask = (method, params) =>
  new Promise((resolve) => {
    const id = `fake_${++nextId}`;
    waiting.set(id, resolve);
    send({ jsonrpc: "2.0", id, method, params });
  });
const reply = (id, result) => send({ jsonrpc: "2.0", id, result });
const notify = (method, params) => send({ jsonrpc: "2.0", method, params });
onLine(async (message) => {
  if (message.method === undefined) {
    const resolve = waiting.get(message.id);
    waiting.delete(message.id);
    if (resolve) resolve(message.result ?? message.error);
    return;
  }
  log({ generation, method: message.method, params: message.params });
  if (generation === 1 && scenario.stall === message.method) return;
  if (scenario.crashOn === message.method) {
    process.stderr.write("backend crashed " + scenario.secret, () => process.exit(7));
    return;
  }
  switch (message.method) {
    case "initialize":
      setTimeout(() => reply(message.id, { ok: true }), scenario.initializeDelay ?? 0);
      return;
    case "shutdown":
      reply(message.id, { ok: true });
      setTimeout(() => process.exit(0), scenario.shutdownExitDelay ?? 0);
      return;
    case "session/flush":
      reply(message.id, { durable: true });
      return;
    case "session/prompt": {
      reply(message.id, {});
      const sessionId = message.params.sessionId;
      notify("session.status", { sessionId, status: "running" });
      if (scenario.askPolicy) {
        const decision = await ask("tool/policy", {
          sessionId,
          callId: "call-1",
          tool: "read",
          arguments: { path: "README.md" },
        });
        log({ policy: decision });
      }
      const event = (seq, type, data) => notify("session.event", { sessionId, event: { seq, type, data } });
      event(1, "assistant/chunk", { chunk: { type: "text-delta", text: "hello from the harness" } });
      event(2, "turn/end", { reason: { kind: "completed" } });
      notify("session.status", { sessionId, status: "idle" });
      return;
    }
    default:
      reply(message.id, {});
  }
});
"#;

/// A temporary install: a workspace, an isolated home and data folder,
/// and the host that sees them.
struct Install {
    root: PathBuf,
    _guard: tempfile::TempDir,
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

impl Install {
    fn new() -> Install {
        let guard = tempfile::tempdir().unwrap();
        let root = guard.path().canonicalize().unwrap();
        for dir in ["home", "data", "workspace"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        Install {
            root,
            _guard: guard,
        }
    }

    fn workspace(&self) -> String {
        text(&self.root.join("workspace"))
    }

    fn host(&self, program: &Path) -> Host {
        let mut pairs = vec![
            (
                "PATH".to_string(),
                std::env::var("PATH").unwrap_or_default(),
            ),
            ("HOME".to_string(), text(&self.root.join("home"))),
            ("USERPROFILE".to_string(), text(&self.root.join("home"))),
            ("UBUME_DATA_DIR".to_string(), text(&self.root.join("data"))),
            (
                "CODEXA_DATA_DIR".to_string(),
                text(&self.root.join("legacy-data")),
            ),
        ];
        pairs.push(("UBUME_RELAUNCH_EXECUTABLE".to_string(), text(program)));
        let env = Env::from_pairs(Platform::current(), pairs);
        Host::new(
            Platform::current(),
            env,
            &text(&self.root.join("home")),
            &self.workspace(),
        )
    }

    fn process(&self, harness: &FakeExecutable) -> LocalHarnessProcess {
        self.process_on(self.host(harness.path()))
    }

    fn process_on(&self, host: Host) -> LocalHarnessProcess {
        LocalHarnessProcess::new(host)
    }
}

fn request(model: &str, workspace: &str, api_key: &str) -> ProviderChatRequest {
    let mut value = json!({
        "prompt": "inspect the workspace",
        "route": { "providerId": "local", "modelId": model, "backendKind": "local-openai-compatible" },
        "workspaceRoot": workspace,
        "runtime": ubume_json::to_value(&resolve_runtime_config(&default_runtime_config(), Platform::Linux)).unwrap(),
        "localConfig": {
            "enabled": true,
            "type": "openai-compatible",
            "baseUrl": "http://127.0.0.1:8080/v1",
            "apiKey": api_key,
            "models": { model: {
                "contextLength": 32_768,
                "maxOutputTokens": 4_096,
                "supportsStreaming": true,
                "supportsToolCalls": true,
            } },
        },
    });
    value["runtime"]["policy"]["sandboxMode"] = json!("workspace-write");
    value["runtime"]["policy"]["approvalPolicy"] = json!("on-request");
    value["runtime"]["policy"]["writableRoots"] = json!([]);
    serde_json::from_value(value).unwrap()
}

fn harness(scenario: Value) -> FakeExecutable {
    FakeExecutable::new(
        "harness",
        &format!("{FAKE_STDIO_READER}\n{FAKE_HARNESS}"),
        &scenario,
    )
}

/// The methods the stand-in was asked, by start.
fn methods(harness: &FakeExecutable) -> Vec<(u64, String)> {
    harness
        .read_log()
        .into_iter()
        .filter_map(|entry| {
            Some((
                entry["generation"].as_u64()?,
                entry["method"].as_str()?.to_string(),
            ))
        })
        .collect()
}

fn starts(harness: &FakeExecutable) -> Vec<Value> {
    harness
        .read_log()
        .into_iter()
        .filter(|entry| entry.get("start").is_some())
        .collect()
}

/// Waits up to ten seconds for `condition`.
fn wait_until(condition: impl Fn() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !condition() {
        assert!(std::time::Instant::now() < deadline, "timed out waiting");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_run_goes_through_this_program_as_the_runtime_and_is_saved_before_it_answers() {
    let install = Install::new();
    let fake = harness(json!({ "askPolicy": true }));
    let process = install.process(&fake);
    let handlers = RecordingHandlers::new();
    let answer = process
        .run(
            request("Qwen", &install.workspace(), "test-key"),
            handlers.clone(),
            &CancelToken::new(),
        )
        .unwrap();
    assert_eq!(answer, "hello from the harness");
    let start = &starts(&fake)[0];
    assert_eq!(start["argv"], json!(["--ubume-local-runtime"]));
    assert_eq!(start["cwd"], install.workspace());
    assert_eq!(start["model"], "Qwen");
    assert_eq!(start["apiKey"], "test-key");
    assert_eq!(start["permission"], "workspace-write");
    assert_eq!(start["protocol"], "openai-completions");
    let dsh_home = start["dshHome"].as_str().unwrap();
    assert!(
        dsh_home.starts_with(&text(&install.root.join("data"))),
        "{dsh_home}"
    );
    assert!(Path::new(dsh_home).is_dir(), "{dsh_home}");
    let log = fake.read_log();
    let policy = log.iter().find_map(|entry| entry.get("policy")).unwrap();
    assert_eq!(policy, &json!({ "kind": "allow" }));
    let asked: Vec<String> = methods(&fake)
        .into_iter()
        .map(|(_, method)| method)
        .collect();
    assert_eq!(
        asked,
        [
            "initialize",
            "session/open",
            "session/prompt",
            "session/flush"
        ]
    );
    let initialize = log
        .iter()
        .find(|entry| entry["method"] == "initialize")
        .unwrap();
    assert_eq!(initialize["params"]["cwd"], install.workspace());
    assert_eq!(initialize["params"]["model"], "Qwen");
    assert_eq!(initialize["params"]["maxTokens"], 4_096);
    assert_eq!(
        initialize["params"]["capabilities"],
        json!(["tool-details"])
    );
    let open = log
        .iter()
        .find(|entry| entry["method"] == "session/open")
        .unwrap();
    assert_eq!(open["params"]["resume"], false);
    let prompt = log
        .iter()
        .find(|entry| entry["method"] == "session/prompt")
        .unwrap();
    assert_eq!(prompt["params"]["sessionId"], open["params"]["sessionId"]);
    assert_eq!(prompt["params"]["contentBlocks"][0]["type"], "text");
    let saved: Vec<_> = handlers
        .events()
        .into_iter()
        .filter_map(|event| match event {
            ProviderEvent::LocalHarnessSession { session, .. } => Some(session),
            _ => None,
        })
        .collect();
    assert_eq!(saved.len(), 2);
    assert_eq!(saved[1].as_ref().unwrap().through_message_count, 2);
    process.shutdown();
    assert_eq!(methods(&fake).last().unwrap().1, "shutdown");
}

#[test]
fn a_changed_route_restarts_the_harness_without_the_old_child_clobbering_the_new_one() {
    let install = Install::new();
    let fake = harness(json!({ "initializeDelay": 500, "shutdownExitDelay": 300 }));
    let process = install.process(&fake);
    for key in ["first-key", "second-key"] {
        let answer = process.run(
            request("Qwen", &install.workspace(), key),
            RecordingHandlers::new(),
            &CancelToken::new(),
        );
        assert_eq!(answer.unwrap(), "hello from the harness", "{key}");
    }
    let keys: Vec<Value> = starts(&fake)
        .into_iter()
        .map(|start| start["apiKey"].clone())
        .collect();
    assert_eq!(keys, [json!("first-key"), json!("second-key")]);
    let asked = methods(&fake);
    assert!(asked.contains(&(1, "shutdown".to_string())), "{asked:?}");
    assert_eq!(
        asked
            .iter()
            .filter(|(generation, _)| *generation == 2)
            .count(),
        4,
        "{asked:?}"
    );
    process.shutdown();
}

#[test]
fn cancelling_a_stalled_startup_tears_the_child_down_and_allows_a_fresh_run() {
    for phase in ["initialize", "session/open"] {
        let install = Install::new();
        let fake = harness(json!({ "stall": phase }));
        let process = install.process(&fake);
        let cancel = CancelToken::new();
        let work = {
            let process = process.clone();
            let cancel = cancel.clone();
            let request = request("fixture", &install.workspace(), "test-key");
            std::thread::spawn(move || process.run(request, RecordingHandlers::new(), &cancel))
        };
        wait_until(|| methods(&fake).contains(&(1, phase.to_string())));
        cancel.cancel();
        let error = work.join().unwrap().unwrap_err();
        assert!(error.aborted, "{phase}: {}", error.message);
        let asked = methods(&fake);
        assert_eq!(
            asked.last(),
            Some(&(1, "shutdown".to_string())),
            "{phase}: {asked:?}"
        );
        let answer = process.run(
            request("fixture", &install.workspace(), "test-key"),
            RecordingHandlers::new(),
            &CancelToken::new(),
        );
        assert_eq!(answer.unwrap(), "hello from the harness", "{phase}");
        assert_eq!(starts(&fake).len(), 2, "{phase}");
        process.shutdown();
    }
}

#[test]
fn a_disconnect_during_session_open_reports_redacted_stderr_and_sends_no_prompt() {
    let install = Install::new();
    let fake = harness(json!({ "crashOn": "session/open", "secret": "test-key" }));
    let process = install.process(&fake);
    let error = process
        .run(
            request("fixture", &install.workspace(), "test-key"),
            RecordingHandlers::new(),
            &CancelToken::new(),
        )
        .unwrap_err();
    assert!(
        error.message.contains("session/open failed"),
        "{}",
        error.message
    );
    assert!(
        error.message.contains("backend crashed"),
        "{}",
        error.message
    );
    assert!(error.message.contains("[redacted]"), "{}", error.message);
    assert!(!error.message.contains("test-key"), "{}", error.message);
    let asked: Vec<String> = methods(&fake)
        .into_iter()
        .map(|(_, method)| method)
        .collect();
    assert_eq!(asked, ["initialize", "session/open"]);
    process.shutdown();
}

#[test]
fn prompt_images_become_harness_content_blocks() {
    let install = Install::new();
    let images = install.root.join("images");
    std::fs::create_dir_all(&images).unwrap();
    let image = images.join("clipboard.png");
    image::RgbImage::from_pixel(3, 2, image::Rgb([9, 8, 7]))
        .save(&image)
        .unwrap();
    let data = std::fs::read(&image).unwrap();
    let hash: String = Sha256::digest(&data)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let broken = images.join("broken.png");
    std::fs::write(&broken, b"not a picture").unwrap();
    let host = install.host(Path::new("not-started"));
    let dsh_home = text(&install.root.join("dsh-home"));
    let attachment = |path: &Path, name: &str| -> ProviderImageAttachment {
        serde_json::from_value(json!({
            "path": text(path),
            "mediaType": "image/png",
            "name": name,
            "bytes": 8,
        }))
        .unwrap()
    };
    let blocks = build_local_harness_prompt_content_blocks(
        &dsh_home,
        "describe this",
        &[attachment(&image, "clipboard.png")],
        &host,
    )
    .unwrap();
    assert_eq!(
        blocks,
        [
            json!({ "type": "text", "text": "describe this" }),
            json!({ "type": "image", "attachment": {
                "attachmentId": format!("sha256:{hash}"),
                "mediaType": "image/png",
                "width": 3,
                "height": 2,
                "bytes": data.len(),
                "name": "clipboard.png",
            } }),
        ]
    );
    let stored = install
        .root
        .join("dsh-home/attachments/v1/objects")
        .join(&hash[..2])
        .join(&hash);
    assert_eq!(std::fs::read(stored).unwrap(), data);

    let rejected = build_local_harness_prompt_content_blocks(
        &dsh_home,
        "describe this",
        &[attachment(&broken, "broken.png")],
        &host,
    )
    .unwrap_err();
    assert_eq!(rejected.message, "Unsupported or malformed image data.");
    let missing = build_local_harness_prompt_content_blocks(
        "",
        "describe this",
        &[attachment(&image, "clipboard.png")],
        &host,
    )
    .unwrap_err();
    assert_eq!(
        missing.message,
        "Local Harness image storage is unavailable."
    );
    let text_only = build_local_harness_prompt_content_blocks("", "just text", &[], &host).unwrap();
    assert_eq!(text_only, [json!({ "type": "text", "text": "just text" })]);
}

#[test]
fn a_runner_reports_its_process_for_disconnect_handling() {
    let install = Install::new();
    let fake = harness(json!({}));
    let process = install.process(&fake);
    let runner: Arc<dyn LocalHarnessRunner> = Arc::new(process.clone());
    assert!(runner.harness_process().is_some());
}
