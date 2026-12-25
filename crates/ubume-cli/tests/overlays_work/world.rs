//! A sandbox with a saved route, the files a test names, and a way to run a plan in it.

use ubume_testkit::{Grid, IsolatedEnv};

use super::providers::provider;
use super::{Action, Ran, run_plan, work_host};

/// A home, a project folder and a gate file, in one sandbox.
pub struct World {
    _sandbox: IsolatedEnv,
    /// The host the application runs on.
    pub host: ubume_core::Host,
    /// The sandbox folder.
    pub root: String,
    /// The file a gated provider waits for.
    pub gate: String,
}

/// A sandbox whose route is Codex, with update checks off and `files` written under the root.
pub fn world(files: &[(&str, &str)]) -> World {
    world_with(files, &[])
}

/// [`world`] with more variables in the host's environment.
pub fn world_with(files: &[(&str, &str)], extra: &[(&str, &str)]) -> World {
    let sandbox = IsolatedEnv::new();
    let root = sandbox.root().display().to_string();
    let gate = format!("{root}/gate");
    let mut variables = vec![("UBUME_FAKE_GATE", gate.as_str())];
    variables.extend_from_slice(extra);
    let host = work_host(&sandbox, &variables);
    crate::app_support::write(
        &format!("{}/.ubume-settings.json", host.home),
        r#"{"updateCheck":{"enabled":false}}"#,
    );
    super::route(&host, "openai");
    for (path, text) in files {
        crate::app_support::write(&format!("{root}/{path}"), text);
    }
    World {
        gate,
        _sandbox: sandbox,
        host,
        root,
    }
}

/// Runs the plan with the scripted provider of kind `kind` (`none` for no provider).
pub fn run(world: &World, kind: &str, plan: impl FnOnce() -> Vec<Action>) -> (Ran, Vec<String>) {
    let provider = provider(kind, world.gate.clone().into()).map(|p| p as _);
    run_plan(&world.host, 100, 30, provider, |_| plan())
}

/// The text of a screen, one row per line.
pub fn text(grid: &Grid) -> String {
    grid.text().join("\n")
}
