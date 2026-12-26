//! What the tests of the routing overlays share: the machine a scenario describes, and the
//! keys of its script.
#![allow(dead_code, reason = "each test file uses some of these")]

use serde::Deserialize;
use ubume_cli::app::overlays::use_overlay_routing::{
    open_auth_panel, open_model_picker, open_reasoning_picker,
};
use ubume_cli::app::providers::use_provider_route::{handle_provider_action, open_provider_picker};
use ubume_core::Host;
use ubume_core::provider_launcher::types::{ProviderId, ProviderPickerAction};
use ubume_core::provider_launcher::workspace_config::get_provider_workspace_config_file;
use ubume_core::workspace::workspace_root::resolve_workspace_root;
use ubume_json::{Value, json};
use ubume_testkit::{IsolatedEnv, LoopbackResponse, LoopbackServer};

use crate::app_overlays::{Step, call, press};
use crate::app_support;

/// What a scenario puts on the machine before the application starts.
#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Setup {
    /// The workspace's `providers.json`; `PORT` stands for the scenario's own server.
    pub providers: Value,
    /// Codex's own `models_cache.json`.
    pub codex_models: Option<Value>,
    /// Ubume's `.ubume-model-cache.json`.
    pub model_cache: Option<Value>,
    /// The model ids the scenario's server lists.
    pub served: Option<Vec<String>>,
}

/// One screen of the reference, with what it took to get there.
#[derive(Deserialize)]
pub struct Frame {
    pub name: String,
    pub columns: u16,
    pub rows: u16,
    pub setup: Setup,
    pub open: String,
    pub keys: Vec<String>,
    pub action: Option<(String, String)>,
    pub ansi: String,
}

impl Frame {
    /// The picture part, in the shape the shared helper wants.
    pub fn picture(&self) -> crate::app_overlays::Frame {
        crate::app_overlays::Frame {
            name: self.name.clone(),
            columns: self.columns,
            rows: self.rows,
            ansi: self.ansi.clone(),
        }
    }
}

/// The server a scenario lists models on: LM Studio's and Unsloth's list endpoint.
pub fn serve(ids: &[String]) -> LoopbackServer {
    let body = json!({
        "data": ids.iter().map(|id| json!({"id": id, "object": "model"})).collect::<Vec<_>>()
    });
    LoopbackServer::start(move |request| {
        if request.path.split('?').next() == Some("/v1/models") {
            LoopbackResponse::json(200, &body)
        } else {
            LoopbackResponse::text(404, "not found")
        }
    })
}

/// The machine the parity script describes: nothing on the path, no tool anywhere, the saved
/// files of the scenario. The server, if any, is returned so it lives as long as the test.
pub fn machine(setup: &Setup) -> (IsolatedEnv, Host, Option<LoopbackServer>) {
    let sandbox = IsolatedEnv::new();
    let plain = crate::app_overlays::screen_host(&sandbox);
    let variables: Vec<(String, String)> = plain
        .env
        .iter()
        .map(|(name, value)| {
            let value = match name {
                "CODEX_EXECUTABLE" => "/nonexistent/codex".to_string(),
                "CLAUDE_EXECUTABLE" => "/nonexistent/claude".to_string(),
                _ => value.to_string(),
            };
            (name.to_string(), value)
        })
        .collect();
    let host = Host::new(
        plain.platform,
        ubume_core::Env::from_pairs(plain.platform, variables),
        &plain.home,
        &plain.cwd,
    );
    app_support::write(
        &format!("{}/.ubume-settings.json", host.home),
        r##"{"ui":{"theme":"custom","customTheme":{"accent":"#112233"}}}"##,
    );
    let server = setup.served.as_deref().map(serve);
    let port = server
        .as_ref()
        .map_or("1".to_string(), |server| port_of(server.url()));
    let workspace = resolve_workspace_root(&host);
    app_support::write(
        &get_provider_workspace_config_file(&host, &workspace, false),
        &setup.providers.to_string().replace("PORT", &port),
    );
    if let Some(models) = &setup.codex_models {
        let codex = host
            .env
            .get("CODEX_HOME")
            .expect("a codex home")
            .to_string();
        app_support::write(&format!("{codex}/models_cache.json"), &models.to_string());
    }
    if let Some(cache) = &setup.model_cache {
        app_support::write(
            &format!("{}/.ubume-model-cache.json", host.home),
            &cache.to_string(),
        );
    }
    (sandbox, host, server)
}

fn port_of(url: &str) -> String {
    url.rsplit(':').next().unwrap_or("1").to_string()
}

/// The key a script of the parity file names, as a step.
pub fn key_step(key: &str) -> Step {
    match key {
        "\r" => press("", |key| key.return_key = true),
        "\x1b" => press("", |key| key.escape = true),
        "\x1b[A" => press("", |key| key.up_arrow = true),
        "\x1b[B" => press("", |key| key.down_arrow = true),
        "\x1b[C" => press("", |key| key.right_arrow = true),
        "\x1b[D" => press("", |key| key.left_arrow = true),
        text => press(text, |_| {}),
    }
}

/// The step that does what typing `command` and Enter does.
pub fn open_step(command: &str) -> Step {
    match command {
        "/providers" => call(open_provider_picker),
        "/models" => call(open_model_picker),
        "/reasoning" => call(open_reasoning_picker),
        "/auth" => call(open_auth_panel),
        other => panic!("no command {other}"),
    }
}

/// A step that lets what the application started with finish.
pub fn settle(count: usize) -> Vec<Step> {
    (0..count).map(|_| call(|_, _| {})).collect()
}

/// The steps of a frame's scenario, ending in a picture.
pub fn script(frame: &Frame) -> Vec<Step> {
    let mut steps = settle(10);
    steps.push(open_step(&frame.open));
    steps.extend(settle(3));
    for key in &frame.keys {
        steps.push(key_step(key));
        steps.extend(settle(2));
    }
    if let Some((provider, action)) = &frame.action {
        let provider = ProviderId::from_id(provider).expect("a provider");
        let action = ProviderPickerAction::from_id(action).expect("an action");
        steps.push(call(move |app, cx| {
            handle_provider_action(app, cx, provider, action, None)
        }));
        steps.extend(settle(6));
    }
    steps.push(Step::Snap);
    steps
}

// ─── Machines and runs for the tests of keys and effects ─────────────────────────────────

fn no_servers() -> Value {
    json!({"local": {"backends": {
        "lm-studio": {"baseUrl": "http://127.0.0.1:1/v1"},
        "unsloth": {"baseUrl": "http://127.0.0.1:1/v1"}
    }}})
}

impl Setup {
    /// A saved Claude Code route; the local servers are not running.
    pub fn claude() -> Setup {
        Setup {
            providers: json!({
                "activeRoute": {"providerId": "anthropic", "modelId": "opus",
                    "backendKind": "claude-code-auth", "reasoning": "high"},
                "providers": no_servers()
            }),
            codex_models: None,
            model_cache: None,
            served: None,
        }
    }

    /// The default Codex route, with Codex's own cache of three models.
    pub fn codex() -> Setup {
        Setup {
            providers: json!({
                "activeRoute": {"providerId": "openai", "modelId": "gpt-5.1-codex",
                    "backendKind": "codex-cli-auth", "reasoning": "medium"},
                "providers": no_servers()
            }),
            codex_models: Some(json!({
                "fetched_at": "2025-11-30T00:00:00.000Z",
                "models": [
                    {"slug": "gpt-5.1-codex", "display_name": "GPT-5.1 Codex",
                     "description": "Coding model", "default_reasoning_level": "medium",
                     "supported_reasoning_levels": [
                        {"effort": "low", "description": "Fast"},
                        {"effort": "medium", "description": "Balanced"},
                        {"effort": "high", "description": "Deep"}]},
                    {"slug": "gpt-5.1", "display_name": "GPT-5.1", "description": "General model",
                     "default_reasoning_level": "low",
                     "supported_reasoning_levels": [
                        {"effort": "minimal", "description": "Minimal"},
                        {"effort": "low", "description": "Fast"},
                        {"effort": "high", "description": "Deep"}]},
                    {"slug": "gpt-5-mini", "display_name": "GPT-5 Mini", "description": "Small model"}
                ]
            })),
            model_cache: None,
            served: None,
        }
    }

    /// A saved LM Studio route on a server of the test's own that lists `served`.
    pub fn local(served: &[&str]) -> Setup {
        Setup {
            providers: json!({
                "activeRoute": {"providerId": "local", "modelId": "alpha",
                    "backendKind": "local-openai-compatible", "localBackend": "lm-studio"},
                "providers": {"local": {"localBackend": "lm-studio",
                    "baseUrl": "http://127.0.0.1:PORT/v1",
                    "backends": {"unsloth": {"baseUrl": "http://127.0.0.1:1/v1"}}}}
            }),
            codex_models: None,
            model_cache: None,
            served: Some(served.iter().map(|id| (*id).to_string()).collect()),
        }
    }

    /// A saved LM Studio route whose server is not running.
    pub fn local_down() -> Setup {
        Setup {
            providers: json!({
                "activeRoute": {"providerId": "local", "modelId": "alpha",
                    "backendKind": "local-openai-compatible", "localBackend": "lm-studio"},
                "providers": no_servers()
            }),
            codex_models: None,
            model_cache: None,
            served: None,
        }
    }
}

/// What keeps a run's machine alive while its application is looked at.
pub struct Held {
    pub sandbox: IsolatedEnv,
    pub host: Host,
    pub server: Option<LoopbackServer>,
}

/// Runs `steps` after the application has settled, on a 100 by 30 terminal.
pub fn run(setup: &Setup, steps: Vec<Step>) -> (crate::app_overlays::Ran, Held) {
    run_at(setup, 100, 30, steps)
}

/// [`run`] at another size.
pub fn run_at(
    setup: &Setup,
    columns: u16,
    rows: u16,
    steps: Vec<Step>,
) -> (crate::app_overlays::Ran, Held) {
    let (sandbox, host, server) = machine(setup);
    let mut all = settle(10);
    all.extend(steps);
    let ran = crate::app_overlays::run_script(&host, columns, rows, all);
    (
        ran,
        Held {
            sandbox,
            host,
            server,
        },
    )
}

/// The text of a picture, one row to a line.
pub fn shown(grid: &ubume_testkit::Grid) -> String {
    grid.text().join("\n")
}

/// A step that checks the application at that point.
pub fn check(check: impl FnOnce(&mut ubume_cli::app::App) + 'static) -> Step {
    call(move |app, _| check(app))
}

/// Keys, one step each.
pub fn keys(keys: &[&str]) -> Vec<Step> {
    keys.iter()
        .flat_map(|key| {
            let mut steps = vec![key_step(key)];
            steps.extend(settle(2));
            steps
        })
        .collect()
}

pub const DOWN: &str = "\x1b[B";
pub const UP: &str = "\x1b[A";
pub const RIGHT: &str = "\x1b[C";
pub const LEFT: &str = "\x1b[D";
pub const ENTER: &str = "\r";
pub const ESC: &str = "\x1b";

/// The provider choices as saved on disk.
pub fn saved(host: &Host) -> ubume_core::provider_launcher::types::ProviderWorkspaceConfig {
    app_support::saved_config(host)
}

/// Puts the saved files of `setup` into the home of `env`, for a program that is started in
/// a terminal. No tool is on the path and the local servers are not running.
pub fn prepare(env: &mut IsolatedEnv, setup: &Setup) {
    let root = env.root().display().to_string();
    env.set("CODEX_EXECUTABLE", &format!("{root}/missing-executable"));
    env.set("CLAUDE_EXECUTABLE", &format!("{root}/missing-executable"));
    let host = crate::app_overlays::screen_host(env);
    let workspace = resolve_workspace_root(&host);
    app_support::write(
        &get_provider_workspace_config_file(&host, &workspace, false),
        &setup.providers.to_string().replace("PORT", "1"),
    );
    if let Some(models) = &setup.codex_models {
        let codex = host
            .env
            .get("CODEX_HOME")
            .expect("a codex home")
            .to_string();
        app_support::write(&format!("{codex}/models_cache.json"), &models.to_string());
    }
}
