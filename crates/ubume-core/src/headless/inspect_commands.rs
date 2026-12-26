//! Read-only inspection commands: `config`, `providers`, `status`, `doctor`, `models` and (via
//! [`super::session_commands`]) `sessions`.
//!
//! These commands never submit a model prompt and never write to the workspace or the data
//! folder (stores are opened read-only), so they are safe in CI and alongside a running
//! terminal UI. The one write is `models --refresh`, which persists a verified inventory to the
//! shared model cache exactly as an interactive refresh does. Provider route resolution runs in
//! inspect mode, so a broken setup can still be inspected.
//!
//! Every inspection command accepts `--json`, `--cwd DIR` and `--help`. Command-specific
//! options are listed in [`command_options`]. Unknown commands go through the same pipeline and
//! fail last with `Unknown command`, after their options, workspace and arguments have been
//! validated.

use std::collections::{HashMap, HashSet};

use ubume_json::{Value, json};

use crate::config::launch_args::LaunchArgs;
use crate::config::layered_config::ConfigLayerStatus;
use crate::headless::command_result::{
    CommandEnv, CommandFailure, CommandOutcome, EnvelopeError, command_workspace, exit_code,
    usage_error,
};
use crate::headless::commands::CommandServices;
use crate::headless::context::{
    HeadlessExecutionContext, ResolveExecutionContextOptions, resolve_execution_context,
};
use crate::headless::diagnostics::{CheckStatus, DiagnosticCheck, doctor, list_provider_status};
use crate::headless::redact::{provider_secrets, redact_text};
use crate::headless::session_commands::{
    SessionsArgs, SessionsCommandScope, has_pending_restore, run_sessions_command,
};
use crate::models::model_catalog::CatalogContext;
use crate::provider_launcher::local_backend::resolve_local_backend;
use crate::provider_launcher::types::{
    ProviderId, ProviderWorkspaceConfig, ProviderWorkspaceOverride,
};
use crate::provider_runtime::registry::ProviderRegistry;
use crate::provider_runtime::types::ProviderModelDiscoveryResult;
use crate::version::channel::app_version;
use crate::workspace::app_data::{
    resolve_ubume_conversation_dir, resolve_ubume_workspace_data_dir,
};
use crate::workspace::checkpoints::pending_file_recoveries;
use crate::workspace::conversation_store::{ConversationStore, ConversationStoreOptions};
use crate::workspace::ownership::{OwnershipInspection, inspect_ownership};
use ubume_json::Tri;

/// Options accepted by every inspection command.
const COMMON_OPTIONS: [&str; 4] = ["--json", "--cwd", "--help", "-h"];
/// Options that take a value (`--name value` or `--name=value`); every other option is a flag.
const VALUE_OPTIONS: [&str; 4] = ["--cwd", "--provider", "--turn", "--file"];

/// The options only `command` accepts.
fn command_options(command: &str) -> &'static [&'static str] {
    match command {
        "doctor" => &["--probe"],
        "models" => &["--provider", "--refresh"],
        "sessions" => &["--turn", "--file"],
        _ => &[],
    }
}

/// Parsed inspection arguments.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InspectionArgs {
    /// The words that are not options, in order.
    pub positional: Vec<String>,
    /// Value options, such as `--cwd`; the last occurrence wins.
    pub values: HashMap<String, String>,
    /// Flags that were given.
    pub flags: HashSet<String>,
}

/// Parses the arguments after an inspection command name.
///
/// # Errors
/// A `USAGE` error for an option the command does not accept, a value option without a value
/// (or whose value looks like `--…`), or `--flag=value` on a flag.
pub fn parse_inspection_args<S: AsRef<str>>(
    command: &str,
    argv: &[S],
) -> Result<InspectionArgs, CommandFailure> {
    let mut parsed = InspectionArgs::default();
    let mut index = 0;
    while index < argv.len() {
        let arg = argv[index].as_ref();
        index += 1;
        if !arg.starts_with('-') {
            parsed.positional.push(arg.to_string());
            continue;
        }

        let name = arg.split('=').next().unwrap_or(arg);
        if !COMMON_OPTIONS.contains(&name) && !command_options(command).contains(&name) {
            return Err(usage_error(format!("Unknown option: {name}")).into());
        }

        if VALUE_OPTIONS.contains(&name) {
            let value = match arg.find('=') {
                Some(at) => Some(arg[at + 1..].to_string()),
                None => {
                    let next = argv.get(index).map(|value| value.as_ref().to_string());
                    index += 1;
                    next
                }
            };
            match value {
                Some(value) if !value.is_empty() && !value.starts_with("--") => {
                    parsed.values.insert(name.to_string(), value);
                }
                _ => return Err(usage_error(format!("Missing value for {name}.")).into()),
            }
        } else {
            if arg.contains('=') {
                return Err(usage_error(format!("Unexpected value for {name}.")).into());
            }
            parsed.flags.insert(name.to_string());
        }
    }
    Ok(parsed)
}

struct InspectionScope<'a> {
    services: &'a CommandServices,
    registry: &'a ProviderRegistry,
    workspace: &'a str,
    data_root: &'a str,
    store: &'a mut ConversationStore,
    context: &'a HeadlessExecutionContext,
    args: &'a InspectionArgs,
}

fn value_of<T: serde::Serialize>(value: &T) -> Value {
    ubume_json::to_value(value).unwrap_or(Value::Null)
}

/// Puts the keys of `value` named in `order` first, in that order; the rest keep their order.
fn reorder(value: &mut Value, order: &[&str]) {
    let Value::Object(object) = value else {
        return;
    };
    let mut rebuilt = ubume_json::Object::new();
    for key in order {
        if let Some((key, entry)) = object.shift_remove_entry(*key) {
            rebuilt.insert(key, entry);
        }
    }
    rebuilt.extend(std::mem::take(object));
    *object = rebuilt;
}

/// The saved provider choices with the keys in the order the reference's parser builds them. The
/// typed config serializes in its own field order, which is not that order.
fn provider_config_value(config: &ProviderWorkspaceConfig) -> Value {
    let mut value = value_of(config);
    reorder(
        &mut value,
        &[
            "providers",
            "workspaceDefaultProviderId",
            "googleMigrationRequired",
            "activeRoute",
            "legacyProviderData",
            "migrationNotice",
        ],
    );
    value
}

/// A model discovery result with the keys in the order the reference builds them.
fn discovery_value(result: &ProviderModelDiscoveryResult) -> Value {
    result.to_listing_value()
}

/// `{ locked, owner }` as the reference reports a lock.
fn ownership_value(inspection: OwnershipInspection) -> Value {
    json!({
        "locked": inspection.locked,
        "owner": inspection.owner_record.map_or(Value::Null, Value::Object),
    })
}

fn status_command(scope: &mut InspectionScope<'_>) -> Result<CommandOutcome, CommandFailure> {
    let host = &scope.services.host;
    let execution = inspect_ownership(host, scope.workspace, "execution")?;
    let pending = pending_file_recoveries(host, scope.workspace)?;
    let mut sessions = Vec::new();
    for entry in scope.store.list() {
        let id = entry.metadata.id;
        let ownership = inspect_ownership(host, scope.workspace, &id)?;
        sessions.push(json!({
            "id": id,
            "ownership": ownership_value(ownership),
            "pendingRecovery": has_pending_restore(host, scope.data_root, &id),
        }));
    }
    Ok(CommandOutcome::result(json!({
        "version": app_version(),
        "workspace": scope.workspace,
        "route": value_of(&scope.context.route),
        "storage": scope.data_root,
        "chatStorage": resolve_ubume_conversation_dir(host, scope.workspace),
        "execution": ownership_value(execution),
        "pendingRecoverySessions": pending,
        "sessions": sessions,
    })))
}

/// Runs the `doctor` checks, then appends rows for pending file recovery and for config layers
/// that failed to load. Exits 1 if any check failed.
fn doctor_command(scope: &mut InspectionScope<'_>) -> Result<CommandOutcome, CommandFailure> {
    let mut checks: Vec<DiagnosticCheck> = doctor(
        scope.registry,
        scope.services.http.as_ref(),
        scope.workspace,
        &scope.context.config,
        scope.context.route.provider_id,
        scope.args.flags.contains("--probe"),
    )?;

    let pending = pending_file_recoveries(&scope.services.host, scope.workspace)?;
    if !pending.is_empty() {
        checks.push(DiagnosticCheck::new(
            "recovery",
            CheckStatus::Fail,
            format!("Pending file recovery: resume {}.", pending.join(", ")),
        ));
    }
    for layer in &scope.context.layered.diagnostics.layers {
        if matches!(
            layer.status,
            ConfigLayerStatus::Error | ConfigLayerStatus::Blocked
        ) {
            checks.push(DiagnosticCheck::new(
                format!("config:{}", layer.label),
                if layer.status == ConfigLayerStatus::Error {
                    CheckStatus::Fail
                } else {
                    CheckStatus::Warn
                },
                layer
                    .reason
                    .clone()
                    .unwrap_or_else(|| layer.status.id().to_string()),
            ));
        }
    }

    let failed = checks.iter().any(|check| check.status == CheckStatus::Fail);
    let human = checks
        .iter()
        .map(|check| {
            format!(
                "{:<7} {}: {}",
                check.status.id().to_uppercase(),
                check.name,
                check.message
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    Ok(CommandOutcome::Result {
        data: json!({ "workspace": scope.workspace, "checks": value_of(&checks) }),
        exit_code: Some(if failed {
            exit_code::FAILED
        } else {
            exit_code::OK
        }),
        error: None,
        human: Some(human),
    })
}

/// Lists models for `--provider` (default: the routed provider). `--refresh` rediscovers the
/// list through the shared catalog, with the same provider configuration (executable,
/// endpoint, key, Local backend), deadline, cancellation and cache persistence as an
/// interactive refresh. Exits 3 unless the list is ready and, when refreshed, verified.
fn models_command(
    scope: &mut InspectionScope<'_>,
    env: &CommandEnv,
) -> Result<CommandOutcome, CommandFailure> {
    let context = scope.context;
    let id_text = scope
        .args
        .values
        .get("--provider")
        .cloned()
        .unwrap_or_else(|| context.route.provider_id.id().to_string());
    let Some(id) = ProviderId::from_id(&id_text) else {
        return Err(usage_error(format!("Unknown provider: {id_text}")).into());
    };

    let providers = context.config.providers.as_ref();
    let local_config = providers.and_then(|providers| providers.get(&ProviderId::Local));
    // The routed Local backend applies only when Local is the routed provider.
    let local_backend = resolve_local_backend(
        &context.config,
        if context.route.provider_id == ProviderId::Local {
            context.route.local_backend
        } else {
            None
        },
    );
    let refresh = scope.args.flags.contains("--refresh");
    let local_tri = || match local_config {
        Some(config) => Tri::Value(config.clone()),
        None => Tri::Absent,
    };

    let result = if refresh {
        let provider_config = if id == ProviderId::Openai {
            let mut config: ProviderWorkspaceOverride = providers
                .and_then(|providers| providers.get(&ProviderId::Openai))
                .cloned()
                .unwrap_or_default();
            config.codex_command_path = config
                .codex_command_path
                .or_else(|| context.runtime.codex_command_path.clone());
            Some(config)
        } else {
            providers.and_then(|providers| providers.get(&id)).cloned()
        };
        let snapshot = scope.registry.refresh_provider_models(
            id,
            CatalogContext {
                cwd: scope.workspace.to_string(),
                provider_config,
                local_config: if id == ProviderId::Local {
                    local_tri()
                } else {
                    Tri::Absent
                },
                local_backend: (id == ProviderId::Local).then_some(local_backend),
                signal: env.cancel.clone(),
                force_refresh: Some(true),
            },
        );
        if env
            .cancel
            .as_ref()
            .is_some_and(|cancel| cancel.is_cancelled())
        {
            return Err(CommandFailure::error("This operation was aborted"));
        }
        snapshot.result().clone()
    } else if id == ProviderId::Local {
        let discovery = scope.registry.discover_provider_models(
            id,
            Some(&CatalogContext {
                cwd: scope.workspace.to_string(),
                local_config: local_tri(),
                local_backend: Some(local_backend),
                ..CatalogContext::default()
            }),
        );
        (*discovery).clone()
    } else {
        (*scope.registry.discover_provider_models(id, None)).clone()
    };

    use crate::provider_runtime::types::{InventoryFreshness, RouteReadiness};
    let ready = result.status == RouteReadiness::Ready
        && (!refresh || result.freshness == Some(InventoryFreshness::Verified));
    Ok(CommandOutcome::Result {
        data: discovery_value(&result),
        exit_code: Some(if ready {
            exit_code::OK
        } else {
            exit_code::UNAVAILABLE
        }),
        error: None::<EnvelopeError>,
        human: None,
    })
}

/// Runs an inspection command, or fails with `Unknown command` if `command` is not one.
///
/// Validation order is part of the contract, because it decides which error a script sees:
/// options, then `--help`, then the workspace, then the `sessions` dispatch, then stray
/// positional arguments, then route resolution, then the command name.
///
/// Registers the configured provider API keys in `env.secrets` before running any handler, so
/// that redaction also covers errors raised afterwards.
///
/// # Errors
/// Usage errors in the order above, and whatever the handler fails with.
pub fn run_inspection_command(
    command: &str,
    argv: &[String],
    services: &CommandServices,
    env: &mut CommandEnv,
) -> Result<CommandOutcome, CommandFailure> {
    let args = parse_inspection_args(command, argv)?;
    if args.flags.contains("--help") || args.flags.contains("-h") {
        return Ok((env.help_outcome)());
    }

    let host = &services.host;
    let workspace = command_workspace(host, args.values.get("--cwd").map(String::as_str))?;
    let data_root = resolve_ubume_workspace_data_dir(host, &workspace, true);
    let sink = env.io.stderr.clone();
    let live_secrets = std::sync::Arc::new(std::sync::Mutex::new(env.secrets.clone()));
    let diagnostic_secrets = std::sync::Arc::clone(&live_secrets);
    let diagnostic_env = host.env.clone();
    let mut store = ConversationStore::new(
        host,
        &workspace,
        ConversationStoreOptions {
            on_diagnostic: Some(Box::new(move |message| {
                let secrets = diagnostic_secrets
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone();
                sink.write(&format!(
                    "{}\n",
                    redact_text(message, &secrets, &diagnostic_env)
                ));
            })),
            clock: Some(std::sync::Arc::clone(&services.clock)),
            ..ConversationStoreOptions::default()
        },
    );
    if command == "sessions" {
        let sessions_args = SessionsArgs {
            positional: args.positional.clone(),
            values: args.values.clone(),
        };
        return run_sessions_command(SessionsCommandScope {
            host,
            workspace: &workspace,
            data_root: &data_root,
            store: &mut store,
            args: &sessions_args,
            zone: services.zone,
        });
    }

    if !args.positional.is_empty() {
        return Err(usage_error(format!("Unexpected arguments for {command}.")).into());
    }
    let registry = services.registry();
    // Inspection never applies CLI config overrides; it reports the configured state.
    let context = resolve_execution_context(
        &registry,
        &workspace,
        &LaunchArgs::default(),
        ResolveExecutionContextOptions {
            inspect: true,
            ..ResolveExecutionContextOptions::default()
        },
    )?;
    let secrets = provider_secrets(&context.config);
    live_secrets
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .extend_from_slice(&secrets);
    env.secrets.extend(secrets);
    let mut scope = InspectionScope {
        services,
        registry: &registry,
        workspace: &workspace,
        data_root: &data_root,
        store: &mut store,
        context: &context,
        args: &args,
    };

    match command {
        "config" => Ok(CommandOutcome::result(json!({
            "runtime": value_of(&context.runtime),
            "providers": provider_config_value(&context.config),
            "diagnostics": value_of(&context.layered.diagnostics),
        }))),
        "providers" => {
            let statuses: Vec<Value> = list_provider_status(&registry, &context.config, &workspace)
                .iter()
                .map(|status| status.to_value())
                .collect();
            Ok(CommandOutcome::result(Value::Array(statuses)))
        }
        "status" => status_command(&mut scope),
        "doctor" => doctor_command(&mut scope),
        "models" => models_command(&mut scope, env),
        _ => Err(CommandFailure::from(usage_error(format!(
            "Unknown command: {command}"
        )))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::headless::command_result::CommandError;

    fn parse(command: &str, argv: &[&str]) -> Result<InspectionArgs, CommandFailure> {
        parse_inspection_args(command, argv)
    }

    #[test]
    fn options_values_and_flags_are_separated() {
        let args = parse("models", &["--provider", "local", "--refresh", "--json"]).unwrap();
        assert_eq!(args.values.get("--provider").unwrap(), "local");
        assert!(args.flags.contains("--refresh") && args.flags.contains("--json"));
        let args = parse("sessions", &["diff", "chat_1", "--turn=2"]).unwrap();
        assert_eq!(args.positional, ["diff", "chat_1"]);
        assert_eq!(args.values.get("--turn").unwrap(), "2");
    }

    #[test]
    fn bad_options_are_usage_errors_with_the_reference_messages() {
        let message = |command: &str, argv: &[&str]| {
            let failure = parse(command, argv).unwrap_err();
            assert_eq!(failure.exit_code(), 2);
            failure.message().to_string()
        };
        assert_eq!(message("status", &["--probe"]), "Unknown option: --probe");
        assert_eq!(
            message("models", &["--provider"]),
            "Missing value for --provider."
        );
        assert_eq!(
            message("models", &["--provider", "--refresh"]),
            "Missing value for --provider."
        );
        assert_eq!(
            message("models", &["--provider="]),
            "Missing value for --provider."
        );
        assert_eq!(
            message("doctor", &["--probe=1"]),
            "Unexpected value for --probe."
        );
        assert_eq!(message("doctor", &["--bogus=1"]), "Unknown option: --bogus");
        assert!(parse("doctor", &["--probe"]).is_ok());
        assert!(parse("status", &["-h"]).is_ok());
    }

    #[test]
    fn a_failed_command_error_is_the_unavailable_kind_by_default() {
        let error = CommandError::new("x");
        assert_eq!(error.exit_code, 3);
    }
}
