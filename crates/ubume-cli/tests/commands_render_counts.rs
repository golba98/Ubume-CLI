//! `/debug renders`: `golden/cli/commands_render_counts.json` replayed, first through the
//! formatter and then end to end through the process's installed render diagnostics. One
//! test, because the installed diagnostics are shared by the whole test binary.

use serde::Deserialize;
use ubume_cli::commands::handler::{
    CommandAction, CommandContext, format_render_counts, handle_command,
};
use ubume_core::config::layered_config::{
    FieldSources, LayeredConfigDiagnostics, LayeredConfigResult,
};
use ubume_core::config::runtime_config::{RuntimeConfig, resolve_runtime_config};
use ubume_core::config::settings::{UserSettingValues, WorkspaceDisplayMode};
use ubume_core::perf::{self, render_debug};
use ubume_core::workspace::launch_context::WorkspaceCommandContext;
use ubume_core::{Env, Host, Platform};
use ubume_json::{Object, Value};
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
struct Result {
    action: String,
    message: String,
}

#[derive(Deserialize)]
struct Message {
    input: String,
    result: Result,
}

#[derive(Deserialize)]
struct Scenario {
    counts: Object,
    messages: Vec<Message>,
}

#[derive(Deserialize)]
struct Golden {
    scenarios: Vec<Scenario>,
}

#[test]
fn render_counts_are_reported_as_in_the_reference() {
    let golden: Golden = load_golden("cli", "commands_render_counts.json");
    let mut report = Report::default();

    // The formatter alone, from the counts the reference recorded.
    for (number, scenario) in golden.scenarios.iter().enumerate() {
        for message in &scenario.messages {
            report.check(
                || format!("scenario {number}: formatted counts"),
                format_render_counts(&scenario.counts),
                message.result.message.clone(),
            );
        }
    }

    // End to end: count renders through the installed diagnostics, then ask for them.
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().to_string_lossy().into_owned();
    let log = temp
        .path()
        .join("render.jsonl")
        .to_string_lossy()
        .into_owned();
    let env = Env::from_pairs(
        Platform::Linux,
        [
            ("UBUME_RENDER_DEBUG", "1"),
            ("UBUME_RENDER_DEBUG_FILE", log.as_str()),
        ],
    );
    let host = Host::new(Platform::Linux, env, &home, &home);
    perf::uninstall();
    perf::install_from_host(&host);

    let runtime = RuntimeConfig::default();
    let resolved = resolve_runtime_config(&runtime, Platform::Linux);
    let config = LayeredConfigResult {
        runtime: runtime.clone(),
        diagnostics: LayeredConfigDiagnostics {
            project_root: home.clone(),
            project_trusted: false,
            selected_profile: None,
            selected_profile_source: None,
            cli_overrides: Vec::new(),
            layers: Vec::new(),
            ignored_entries: Vec::new(),
            field_sources: FieldSources::new("Built-in defaults"),
        },
    };
    let workspace = WorkspaceCommandContext {
        root: home.clone(),
        summary_message: String::new(),
    };
    let context = CommandContext {
        config: &config,
        runtime: &runtime,
        resolved_runtime: &resolved,
        settings: UserSettingValues {
            workspace_display_mode: WorkspaceDisplayMode::Dir,
            terminal_title_mode: WorkspaceDisplayMode::Dir,
            show_busy_loader: true,
        },
        workspace: &workspace,
        tokens_used: None,
        route_model_id: &runtime.model,
        model_capabilities: None,
        route_status_message: None,
        active_route_provider_label: None,
        project_instructions: None,
    };

    for (number, scenario) in golden.scenarios.iter().enumerate() {
        render_debug::configure(&host);
        for (component, count) in &scenario.counts {
            let times = count.as_u64().unwrap_or_default();
            for _ in 0..times {
                render_debug::trace_render(component, Some("parity"), Object::new);
            }
        }
        report.check(
            || format!("scenario {number}: recorded counts"),
            render_debug::dump_render_counts(),
            scenario.counts.clone(),
        );
        for message in &scenario.messages {
            let got = handle_command(&message.input, &context)
                .map(|result| (result.action.id().to_string(), result.message));
            report.check(
                || format!("scenario {number}: {:?}", message.input),
                got,
                Some((
                    message.result.action.clone(),
                    Some(message.result.message.clone()),
                )),
            );
        }
    }
    perf::uninstall();

    // Without diagnostics there is nothing to count.
    let bare = handle_command("/debug renders", &context).unwrap();
    assert_eq!(bare.action, CommandAction::VerboseToggle);
    assert_eq!(
        bare.message.as_deref(),
        Some("No render counts recorded. Set UBUME_RENDER_DEBUG=1 to enable.")
    );

    // Equal counts keep their order; higher counts come first.
    let mut counts = Object::new();
    for (name, count) in [("b", 1), ("a", 3), ("c", 1), ("d", 3)] {
        counts.insert(name.to_string(), Value::from(count));
    }
    assert_eq!(
        format_render_counts(&counts),
        "Render counts:\n  a: 3\n  d: 3\n  b: 1\n  c: 1"
    );

    report.finish("commands_render_counts");
}
