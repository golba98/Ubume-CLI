//! Reads Mistral Vibe's effective model configuration through Vibe's own installed Python
//! interpreter: its layered configuration and cached routing assignments, without running
//! any configuration migration.

use ubume_json::Value;

use crate::cancel::CancelToken;
use crate::env::Env;
use crate::host::Host;
use crate::node_error::path_error_message;
use crate::process::command_runner::{
    CommandResult, CommandSpec, CommandStatus, CommandStreamHandlers, run_command,
};
use crate::terminal::external_editor::temp_dir;

/// The Python program handed to Vibe's interpreter. It loads Vibe's layered configuration and
/// cached routing assignments, never runs configuration migrations, and prints the available
/// models, the active model and the default model's label as one JSON object.
pub const VIBE_MODEL_PROBE: &str = r#"
import asyncio, json
import vibe.core.config.default_orchestrator as loader
from vibe.core.config import load_dotenv_values
from vibe.core.config.harness_files import init_harness_files_manager
from vibe.core.config.layers.growthbook import GrowthbookLayer
from vibe.core.experiments.cache import load_cached_eval_response
from vibe.core.experiments.manager import config_variants_from_response
async def readonly(*args, **kwargs): pass
loader.migrate_config_layers = readonly
init_harness_files_manager("user")
load_dotenv_values()
async def main():
    orchestrator = await loader.build_default_orchestrator()
    cached = load_cached_eval_response(orchestrator.config)
    if cached is not None:
        orchestrator.get_layer(GrowthbookLayer.NAME).set_variants(config_variants_from_response(cached))
        await orchestrator.reload()
    config = orchestrator.config
    fields = {"name", "alias", "provider", "display_name", "thinking", "thinking_levels", "supports_images", "max_context_length", "temperature"}
    print(json.dumps({"models": [m.model_dump(mode="json", include=fields) for m in config.available_models().values()], "active_model": config.active_model, "default_label": (config.models[config.resolve_default_model_alias()].display_name or config.resolve_default_model_alias())}))
asyncio.run(main())
"#;

/// The host's environment for a Python run that must not load code from the workspace or the
/// user's start-up hooks: safe-path mode on, `PYTHONPATH` and `PYTHONSTARTUP` removed.
pub(crate) fn isolated_python_env(host: &Host) -> Env {
    let mut env = host.env.clone();
    env.set("PYTHONSAFEPATH", "1");
    env.remove("PYTHONPATH");
    env.remove("PYTHONSTARTUP");
    env
}

/// How long the probe may run before it is stopped.
const PROBE_TIMEOUT_MS: f64 = 10_000.0;

/// Runs a command to completion, waiting for its process tree to stop; an error means it
/// could not be started.
pub type ProbeRunner<'a> = &'a (dyn Fn(CommandSpec) -> Result<CommandResult, String> + Sync);

/// What [`probe_vibe_effective_models`] reads and how.
pub struct ProbeVibeOptions<'a> {
    /// The resolved `vibe` executable, whose first line names its Python interpreter.
    pub executable: &'a str,
    /// The workspace folder. Not used: the probe runs in the temporary folder, so nothing in
    /// the workspace can reach the interpreter.
    pub cwd: &'a str,
    /// Stops the probe when cancelled.
    pub signal: Option<&'a CancelToken>,
    /// Runs the interpreter; the real process runner when absent.
    pub run_command: Option<ProbeRunner<'a>>,
}

/// The interpreter a launcher script's first line names: `#!/absolute/path`, allowing one
/// trailing carriage return.
pub(crate) fn launcher_interpreter(first_line: &str) -> Option<&str> {
    let body = first_line.strip_prefix("#!")?;
    let body = body.strip_suffix('\r').unwrap_or(body);
    let valid = body.starts_with('/') && body.len() > 1 && !body.contains(['\r', '\n']);
    valid.then_some(body)
}

/// The first line of a file read as UTF-8 text, invalid bytes replaced.
pub(crate) fn read_first_line(path: &str) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|error| path_error_message(&error, "open", path))?;
    let text = String::from_utf8_lossy(&bytes);
    Ok(text.split('\n').next().unwrap_or("").to_string())
}

/// Reads Vibe's effective model configuration through its installed Python interpreter,
/// with a ten-second limit, cancellation and process cleanup. An installation without a
/// readable interpreter, a failed run or output that is not JSON is an error.
pub fn probe_vibe_effective_models(
    options: &ProbeVibeOptions<'_>,
    host: &Host,
) -> Result<Value, String> {
    if !host.flavor().is_absolute(options.executable) {
        return Err("Installed Vibe executable path must be absolute.".to_string());
    }
    let first_line = read_first_line(options.executable)?;
    let Some(interpreter) = launcher_interpreter(&first_line) else {
        return Err("Installed Vibe does not expose a Python configuration reader.".to_string());
    };
    let spec = CommandSpec {
        executable: interpreter.to_string(),
        args: vec![
            "-I".to_string(),
            "-c".to_string(),
            VIBE_MODEL_PROBE.to_string(),
        ],
        // A neutral folder: the workspace is untrusted and must not be on Python's path.
        cwd: temp_dir(host),
        env: Some(isolated_python_env(host)),
        signal: options.signal.cloned(),
        timeout_ms: Some(PROBE_TIMEOUT_MS),
        ..CommandSpec::default()
    };
    let result = match options.run_command {
        Some(run) => run(spec)?,
        None => {
            let runner = run_command(spec, CommandStreamHandlers::default(), host)?;
            let result = runner.wait();
            runner.stopped().wait();
            result
        }
    };
    if result.status != CommandStatus::Completed || result.exit_code != Some(0) {
        return Err("Unable to read the installed Vibe effective model configuration.".to_string());
    }
    ubume_json::parse(&result.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_absolute_interpreter_line_names_a_reader() {
        assert_eq!(
            launcher_interpreter("#!/usr/bin/python3"),
            Some("/usr/bin/python3")
        );
        assert_eq!(
            launcher_interpreter("#!/usr/bin/env python3\r"),
            Some("/usr/bin/env python3")
        );
        assert_eq!(launcher_interpreter("#!/"), None);
        assert_eq!(launcher_interpreter("#!python"), None);
        assert_eq!(launcher_interpreter("#!/x\r\r"), None);
        assert_eq!(launcher_interpreter(""), None);
        assert_eq!(launcher_interpreter("MZ\u{90}"), None);
    }
}
