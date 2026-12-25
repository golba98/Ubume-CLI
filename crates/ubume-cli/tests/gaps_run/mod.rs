//! Helpers of the gaps-run tests: a scripted provider, and ways to drive the application from
//! the composer.
#![allow(dead_code, reason = "each test file uses some of these")]

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ubume_cli::app::App;
use ubume_cli::app::input::use_app_input::handle_submit;
use ubume_cli::runtime::event_loop::Cx;
use ubume_core::Host;
use ubume_core::cancel::CancelToken;
use ubume_core::providers::types::{
    BackendAuthState, BackendProvider, BackendRunOptions, ProviderEvent, SharedRunHandlers,
};
use ubume_core::session::app_session::SessionAction;
use ubume_core::session::types::TimelineEvent;

/// What a scripted provider does on a run: it gets the prompt, the options, the handlers and
/// the token that cancels the run, and runs on a thread of its own.
pub type Script =
    Arc<dyn Fn(&str, &BackendRunOptions, &SharedRunHandlers, &CancelToken) + Send + Sync>;

/// What a scripted provider was asked.
#[derive(Debug, Clone)]
pub struct Call {
    pub prompt: String,
    pub options: BackendRunOptions,
}

/// A provider that runs a script for every prompt and remembers what it was asked.
pub struct Scripted {
    script: Script,
    pub calls: Arc<Mutex<Vec<Call>>>,
    pub cancels: Arc<Mutex<u32>>,
}

impl Scripted {
    pub fn new(
        script: impl Fn(&str, &BackendRunOptions, &SharedRunHandlers, &CancelToken)
        + Send
        + Sync
        + 'static,
    ) -> Arc<Scripted> {
        Arc::new(Scripted {
            script: Arc::new(script),
            calls: Arc::default(),
            cancels: Arc::default(),
        })
    }

    /// A provider that answers every prompt with `text`.
    pub fn answering(text: &'static str) -> Arc<Scripted> {
        Scripted::new(move |_, _, handlers, _| {
            handlers.event(ProviderEvent::AssistantDelta(text.to_string()));
            handlers.event(ProviderEvent::Response(text.to_string()));
        })
    }

    pub fn prompts(&self) -> Vec<String> {
        self.calls
            .lock()
            .expect("calls")
            .iter()
            .map(|call| call.prompt.clone())
            .collect()
    }
}

impl BackendProvider for Scripted {
    fn id(&self) -> &'static str {
        "codex-subprocess"
    }
    fn label(&self) -> String {
        "Scripted".to_string()
    }
    fn description(&self) -> String {
        String::new()
    }
    fn auth_state(&self) -> BackendAuthState {
        BackendAuthState::Delegated
    }
    fn auth_label(&self) -> String {
        String::new()
    }
    fn status_message(&self) -> String {
        String::new()
    }
    fn supports_models(&self, _model: &str) -> bool {
        true
    }
    fn run(
        &self,
        prompt: &str,
        options: BackendRunOptions,
        handlers: SharedRunHandlers,
    ) -> Option<CancelToken> {
        self.calls.lock().expect("calls").push(Call {
            prompt: prompt.to_string(),
            options: options.clone(),
        });
        let token = CancelToken::new();
        let cancels = Arc::clone(&self.cancels);
        token.on_cancel(move || *cancels.lock().expect("cancels") += 1);
        let (script, prompt, inner) = (Arc::clone(&self.script), prompt.to_string(), token.clone());
        std::thread::spawn(move || script(&prompt, &options, &handlers, &inner));
        Some(token)
    }
}

/// The project folder of the host, made.
pub fn project(host: &Host) -> String {
    std::fs::create_dir_all(&host.cwd).expect("project");
    host.cwd.clone()
}

/// Types `text` into the composer and presses Enter.
pub fn submit(app: &mut App, cx: &mut Cx<App>, text: &str) {
    app.dispatch(SessionAction::SetInput {
        value: text.to_string(),
        cursor: None,
    });
    handle_submit(app, cx);
}

/// Runs `task` after `ms` milliseconds of the test clock.
pub fn after(ms: u64, cx: &mut Cx<App>, task: impl FnOnce(&mut App, &mut Cx<App>) + 'static) {
    cx.set_timeout(Duration::from_millis(ms), task);
}

/// The notices of the transcript as `(title, content)`, errors marked.
pub fn notices(app: &App) -> Vec<(String, String)> {
    let session = app.session.latest();
    session
        .static_events
        .iter()
        .chain(&session.active_events)
        .filter_map(|event| match event {
            TimelineEvent::System(event) => Some((event.title.clone(), event.content.clone())),
            TimelineEvent::Error(event) => {
                Some((format!("error: {}", event.title), event.content.clone()))
            }
            _ => None,
        })
        .collect()
}

/// The replies of the assistant in the transcript.
pub fn replies(app: &App) -> Vec<String> {
    let session = app.session.latest();
    session
        .static_events
        .iter()
        .chain(&session.active_events)
        .filter_map(|event| match event {
            TimelineEvent::Assistant(reply) => Some(reply.full_content()),
            _ => None,
        })
        .collect()
}

/// A home whose saved route is Codex (a route whose runs track the workspace), with the
/// project folder made.
pub fn prepared_openai() -> (ubume_testkit::IsolatedEnv, Host) {
    use ubume_core::provider_launcher::workspace_config::get_provider_workspace_config_file;
    use ubume_core::workspace::workspace_root::resolve_workspace_root;
    let sandbox = ubume_testkit::IsolatedEnv::new();
    let host = crate::app_support::host(&sandbox);
    project(&host);
    crate::app_support::write(
        &format!("{}/.ubume-settings.json", host.home),
        r##"{"ui":{"theme":"custom","customTheme":{"accent":"#112233"}}}"##,
    );
    let workspace = resolve_workspace_root(&host);
    crate::app_support::write(
        &get_provider_workspace_config_file(&host, &workspace, false),
        r#"{"activeRoute":{"providerId":"openai","modelId":"gpt-5.4","backendKind":"codex-cli-auth","reasoning":"high"}}"#,
    );
    (sandbox, host)
}

/// Runs `then` once `ready` holds, looking again every millisecond of the test clock.
pub fn until(
    cx: &mut Cx<App>,
    ready: impl Fn(&App) -> bool + 'static,
    then: impl FnOnce(&mut App, &mut Cx<App>) + 'static,
) {
    fn look(cx: &mut Cx<App>, ready: Rc<dyn Fn(&App) -> bool>, then: Step, tries: u32) {
        cx.set_timeout(Duration::from_millis(1), move |app, cx| {
            if ready(app) {
                if let Some(then) = then.borrow_mut().take() {
                    then(app, cx);
                }
            } else {
                assert!(tries < 20_000, "the condition never came true");
                if tries % 50 == 49 {
                    std::thread::sleep(Duration::from_millis(1));
                }
                look(cx, ready, then, tries + 1);
            }
        });
    }
    look(
        cx,
        Rc::new(ready),
        Rc::new(RefCell::new(Some(Box::new(then)))),
        0,
    );
}

/// Blocks the provider's thread until `token` is cancelled, for at most five seconds.
pub fn wait_for_cancel(token: &CancelToken) {
    for _ in 0..1000 {
        if token.is_cancelled() {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Runs `then` as soon as `ready` holds, looking between the messages the application gets: a
/// look comes after everything posted before it, so it sees the state a step of a run leaves
/// before the result of the work that step started on another thread is handled.
pub fn watch(
    cx: &mut Cx<App>,
    ready: impl Fn(&App) -> bool + Send + Sync + 'static,
    then: impl FnOnce(&mut App, &mut Cx<App>) + Send + 'static,
) {
    fn look(
        poster: ubume_cli::runtime::event_loop::Poster<App>,
        ready: Arc<dyn Fn(&App) -> bool + Send + Sync>,
        then: SendStep,
        tries: u32,
    ) {
        let again = poster.clone();
        poster.post(move |app, cx| {
            if ready(app) {
                if let Some(then) = then.lock().expect("then").take() {
                    then(app, cx);
                }
                return;
            }
            assert!(tries < 2_000_000, "the condition never came true");
            std::thread::yield_now();
            look(again, ready, then, tries + 1);
        });
    }
    look(
        cx.poster(),
        Arc::new(ready),
        Arc::new(Mutex::new(Some(Box::new(then)))),
        0,
    );
}

/// Whether the workspace's execution lease is held on disk.
pub fn lease_on_disk(app: &App) -> bool {
    ubume_core::workspace::ownership::inspect_ownership(
        &app.services.host,
        &app.services.workspace_root,
        "execution",
    )
    .map(|inspection| inspection.locked)
    .unwrap_or(false)
}

/// A file of `megabytes` of text in the project, so that reading the project takes a while.
pub fn big_file(host: &Host, megabytes: usize) {
    let line = "x".repeat(1023) + "\n";
    std::fs::write(
        format!("{}/big.txt", host.cwd),
        line.repeat(megabytes * 1024),
    )
    .expect("a big file");
}

/// A step that runs once, shared between the places that might run it.
type Step = Rc<RefCell<Option<Box<dyn FnOnce(&mut App, &mut Cx<App>)>>>>;

/// [`Step`] for code that is posted from another thread.
type SendStep = Arc<Mutex<Option<Box<dyn FnOnce(&mut App, &mut Cx<App>) + Send>>>>;
