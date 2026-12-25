//! Local setup diagnostics behind `ubume providers` and `ubume doctor`.
//!
//! Nothing here submits a model prompt. Without `--probe`, the checks only inspect the file
//! system and run `--version` and `git rev-parse`. With `--probe`, they also run each provider
//! tool's own sign-in status command, request the Local endpoint's `/models`, and call
//! `git ls-remote`. Every subprocess and network call has an 8-second limit and runs with
//! Git's credential prompts disabled, so diagnostics cannot hang waiting for a person.

use std::path::Path;
use std::time::Duration;

use serde::Serialize;
use ubume_json::{Value, json};
use ubume_text::js;

use crate::cancel::CancelToken;
use crate::env::Env;
use crate::executables::executable_resolver::{build_spawn_spec, find_executable};
use crate::headless::command_result::CommandFailure;
use crate::host::Host;
use crate::http::{HttpClient, Request};
use crate::process::command_runner::{CommandResult, CommandSpec, run_command_to_completion};
use crate::process::process_validation::RealFiles;
use crate::provider_launcher::registry::get_provider_order;
use crate::provider_launcher::types::{
    LocalBackendId, ProviderCommandOverride, ProviderId, ProviderWorkspaceConfig,
};
use crate::provider_runtime::feature_capabilities::provider_feature_capabilities;
use crate::provider_runtime::local::resolve_local_provider_config;
use crate::provider_runtime::registry::ProviderRegistry;
use crate::provider_runtime::types::ProviderBackendKind;
use crate::shared::github_diagnostics::SAFE_GIT_FLAGS;
use crate::workspace::app_data::resolve_ubume_workspace_data_dir;

const DIAGNOSTIC_TIMEOUT_MS: f64 = 8000.0;

crate::string_enum! {
    /// How one `doctor` check came out.
    pub enum CheckStatus {
        Pass = "pass",
        Fail = "fail",
        Warn = "warn",
        Skipped = "skipped",
    }
}

/// One `doctor` result row. A `fail` anywhere makes `doctor` exit 1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiagnosticCheck {
    /// What was checked, such as `provider:openai`.
    pub name: String,
    /// How it came out.
    pub status: CheckStatus,
    /// What was found.
    pub message: String,
}

impl DiagnosticCheck {
    /// A check with the given name, status and message.
    pub fn new(name: impl Into<String>, status: CheckStatus, message: impl Into<String>) -> Self {
        DiagnosticCheck {
            name: name.into(),
            status,
            message: message.into(),
        }
    }
}

/// One `ubume providers` row. The field names and their order are part of the `--json`
/// contract.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderStatus {
    /// What the adapter declares for each feature.
    pub capabilities: Value,
    /// The provider's id.
    pub id: ProviderId,
    /// The provider's name as shown.
    pub label: String,
    /// How the provider is reached.
    pub backend_kind: ProviderBackendKind,
    /// Whether prompts can be routed to it.
    pub routable: bool,
    /// The resolved executable path, or nothing when it is not found.
    pub executable: Option<String>,
    /// Whether it is set up.
    pub configured: bool,
    /// Which credentials are present locally; they are never verified here.
    pub auth: String,
}

impl ProviderStatus {
    /// The row as `ubume providers --json` prints it.
    pub fn to_value(&self) -> Value {
        json!({
            "id": self.id.id(),
            "capabilities": self.capabilities.clone(),
            "label": self.label.clone(),
            "backendKind": self.backend_kind.id(),
            "routable": self.routable,
            "executable": self.executable.clone(),
            "configured": self.configured,
            "auth": self.auth.clone(),
        })
    }
}

/// The command a provider is launched with: the configured override, else the provider's
/// `*_EXECUTABLE` environment variable, else the conventional name. Local needs no executable.
pub fn provider_executable(
    id: ProviderId,
    config: &ProviderWorkspaceConfig,
    env: &Env,
) -> Option<String> {
    let provider = config
        .providers
        .as_ref()
        .and_then(|providers| providers.get(&id));
    let fallback = |variable: &str, name: &str| {
        env.get(variable)
            .map_or_else(|| name.to_string(), str::to_string)
    };
    match id {
        ProviderId::Openai => Some(
            provider
                .and_then(|provider| provider.codex_command_path.clone())
                .unwrap_or_else(|| fallback("CODEX_EXECUTABLE", "codex")),
        ),
        ProviderId::Anthropic => Some(
            provider
                .and_then(|provider| provider.claude_command_path.clone())
                .unwrap_or_else(|| fallback("CLAUDE_EXECUTABLE", "claude")),
        ),
        ProviderId::Google => Some(
            provider
                .and_then(|provider| provider.antigravity_command_path.clone())
                .unwrap_or_else(|| fallback("AGY_EXECUTABLE", "agy")),
        ),
        ProviderId::Mistral => Some(
            match provider.map(|provider| &provider.command) {
                Some(ubume_json::Tri::Value(ProviderCommandOverride::Executable(command))) => {
                    Some(command.clone())
                }
                Some(ubume_json::Tri::Value(ProviderCommandOverride::Command(command))) => {
                    Some(command.executable.clone())
                }
                _ => None,
            }
            .unwrap_or_else(|| fallback("VIBE_EXECUTABLE", "vibe")),
        ),
        _ => None,
    }
}

/// Runs a short, non-interactive diagnostic subprocess and waits for it to be torn down.
fn diagnostic_command(
    host: &Host,
    executable: &str,
    args: &[&str],
    cwd: &str,
) -> Result<CommandResult, CommandFailure> {
    let args: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
    let spawn = build_spawn_spec(executable, &args, host.platform, host)?;
    let mut env = host.env.clone();
    env.set("GIT_TERMINAL_PROMPT", "0");
    env.set("GCM_INTERACTIVE", "never");
    Ok(run_command_to_completion(
        CommandSpec {
            executable: spawn.executable,
            args: spawn.args,
            cwd: cwd.to_string(),
            env: Some(env),
            timeout_ms: Some(DIAGNOSTIC_TIMEOUT_MS),
            ..CommandSpec::default()
        },
        host,
    )?)
}

fn truthy(value: Option<&str>) -> bool {
    value.is_some_and(|value| !value.is_empty())
}

fn is_provider_configured(
    registry: &ProviderRegistry,
    id: ProviderId,
    config: &ProviderWorkspaceConfig,
    command: Option<&str>,
    executable: Option<&str>,
) -> bool {
    let env = &registry.host().env;
    if id == ProviderId::Local {
        let local = config
            .providers
            .as_ref()
            .and_then(|providers| providers.get(&ProviderId::Local));
        let backend = local
            .and_then(|local| local.local_backend)
            .unwrap_or(LocalBackendId::LmStudio);
        return truthy(local.and_then(|local| local.base_url.as_deref()))
            || truthy(
                local
                    .and_then(|local| local.backends.as_ref())
                    .and_then(|backends| backends.get(&backend))
                    .and_then(|settings| settings.base_url.as_deref()),
            )
            || truthy(env.get("UBUME_LOCAL_BASE_URL"))
            || truthy(env.get("UNSLOTH_STUDIO_URL"));
    }
    // Claude Code can run from an API key alone, without a local executable.
    if id == ProviderId::Anthropic {
        return executable.is_some() || truthy(env.get("ANTHROPIC_API_KEY"));
    }
    if command.is_some() {
        return executable.is_some();
    }
    registry
        .get_provider_runtime(id)
        .is_route_configured()
        .unwrap_or(false)
}

fn describe_local_auth(host: &Host, id: ProviderId) -> String {
    if id == ProviderId::Anthropic && truthy(host.env.get("ANTHROPIC_API_KEY")) {
        return "API key present (unverified)".to_string();
    }
    if id == ProviderId::Openai {
        let codex_home = host
            .env
            .get("CODEX_HOME")
            .map_or_else(|| host.join(&[&host.home, ".codex"]), str::to_string);
        if Path::new(&host.join(&[&codex_home, "auth.json"])).exists() {
            return "Auth file present (unverified)".to_string();
        }
    }
    "Not checked; use doctor --probe".to_string()
}

/// Lists every provider in display order with its local availability. Only the file system
/// and the environment are inspected; nothing is spawned or contacted.
pub fn list_provider_status(
    registry: &ProviderRegistry,
    config: &ProviderWorkspaceConfig,
    cwd: &str,
) -> Vec<ProviderStatus> {
    let host = registry.host();
    get_provider_order(&host.env)
        .into_iter()
        .map(|id| {
            let runtime = registry.get_provider_runtime(id);
            let command = provider_executable(id, config, &host.env);
            let executable = command
                .as_deref()
                .and_then(|command| find_executable(command, cwd, host, &RealFiles));
            let provider = config
                .providers
                .as_ref()
                .and_then(|providers| providers.get(&id));
            let capabilities = provider_feature_capabilities(
                id,
                runtime.backend_kind(),
                None,
                provider.and_then(|provider| provider.interaction_mode),
            );
            ProviderStatus {
                id,
                capabilities: ubume_json::to_value(&capabilities).unwrap_or(Value::Null),
                label: runtime.label(),
                backend_kind: runtime.backend_kind(),
                routable: registry.is_provider_routable_in_ubume(id, &host.env)
                    && provider.and_then(|provider| provider.enabled) != Some(false),
                configured: is_provider_configured(
                    registry,
                    id,
                    config,
                    command.as_deref(),
                    executable.as_deref(),
                ),
                executable,
                auth: describe_local_auth(host, id),
            }
        })
        .collect()
}

/// Whether the current user may read the folder or file at `path`.
fn can_read(path: &Path) -> bool {
    if path.is_dir() {
        std::fs::read_dir(path).is_ok()
    } else {
        std::fs::File::open(path).is_ok()
    }
}

fn storage_check(host: &Host, workspace: &str) -> DiagnosticCheck {
    let storage = resolve_ubume_workspace_data_dir(host, workspace, true);
    // The data folder may not exist yet. Check that the nearest existing ancestor is
    // writable, without creating anything.
    let flavor = host.flavor();
    let mut parent = storage.clone();
    while !Path::new(&parent).exists() && flavor.dirname(&parent) != parent {
        parent = flavor.dirname(&parent).to_string();
    }
    let path = Path::new(&parent);
    if can_read(path) && crate::process::command_runner::sys::check_write_access(path).is_ok() {
        DiagnosticCheck::new(
            "storage",
            CheckStatus::Pass,
            format!("{storage} (nearest existing directory is accessible)"),
        )
    } else {
        DiagnosticCheck::new(
            "storage",
            CheckStatus::Fail,
            format!("Session storage is unavailable: {storage}"),
        )
    }
}

/// Runs the sign-in or connectivity probe for the selected provider (only with `--probe`).
/// Returns zero or more checks.
fn probe_provider_auth(
    host: &Host,
    http: &dyn HttpClient,
    provider: &ProviderStatus,
    config: &ProviderWorkspaceConfig,
    workspace: &str,
) -> Result<Vec<DiagnosticCheck>, CommandFailure> {
    if provider.id == ProviderId::Openai || provider.id == ProviderId::Anthropic {
        if provider.id == ProviderId::Anthropic
            && truthy(host.env.get("ANTHROPIC_API_KEY"))
            && provider.executable.is_none()
        {
            return Ok(vec![DiagnosticCheck::new(
                "auth:anthropic",
                CheckStatus::Skipped,
                "API key present; no non-inference auth endpoint available.",
            )]);
        }
        let Some(executable) = &provider.executable else {
            return Ok(Vec::new());
        };
        let auth = diagnostic_command(
            host,
            executable,
            if provider.id == ProviderId::Openai {
                &["login", "status"]
            } else {
                &["auth", "status", "--json"]
            },
            workspace,
        )?;
        let mut logged_in = auth.exit_code == Some(0);
        if provider.id == ProviderId::Anthropic {
            // An older tool prints plain text, which is not an answer either way.
            if let Ok(parsed) = ubume_json::parse(&auth.stdout) {
                logged_in = logged_in && !is_logged_in_false(&parsed);
            }
        }
        return Ok(vec![DiagnosticCheck::new(
            format!("auth:{}", provider.id.id()),
            if logged_in {
                CheckStatus::Pass
            } else {
                CheckStatus::Fail
            },
            if logged_in {
                "Authentication status command succeeded."
            } else {
                "Authentication unavailable; use the provider CLI to sign in."
            },
        )]);
    }

    if provider.id == ProviderId::Local {
        let local = resolve_local_provider_config(
            config
                .providers
                .as_ref()
                .and_then(|providers| providers.get(&ProviderId::Local)),
            host,
            None,
        );
        let base = local.base_url.strip_suffix('/').unwrap_or(&local.base_url);
        let request = Request::get(&format!("{base}/models"))
            .header("Authorization", &format!("Bearer {}", local.api_key))
            .timeout(Duration::from_millis(DIAGNOSTIC_TIMEOUT_MS as u64));
        let check = match http.send(request, &CancelToken::new()) {
            // Dropping the response releases the connection; only the status code matters.
            Ok(response) => DiagnosticCheck::new(
                "connectivity:local",
                if response.ok() {
                    CheckStatus::Pass
                } else {
                    CheckStatus::Fail
                },
                format!("Models endpoint returned HTTP {}.", response.status),
            ),
            Err(_) => DiagnosticCheck::new(
                "connectivity:local",
                CheckStatus::Fail,
                "Models endpoint could not be reached within 8 seconds.",
            ),
        };
        return Ok(vec![check]);
    }

    Ok(vec![DiagnosticCheck::new(
        format!("auth:{}", provider.id.id()),
        CheckStatus::Skipped,
        "No non-inference auth probe supported.",
    )])
}

/// `JSON.parse(text).loggedIn === false`, with a parsed value that has no such member (or is
/// `null`, which would throw in the reference and be ignored there) counting as not false.
fn is_logged_in_false(parsed: &Value) -> bool {
    matches!(parsed.get("loggedIn"), Some(Value::Bool(false)))
}

/// Availability, version and (when probing) sign-in checks for every provider. Problems with
/// the selected provider are failures; problems with any other provider are only warnings.
fn provider_checks(
    registry: &ProviderRegistry,
    http: &dyn HttpClient,
    workspace: &str,
    config: &ProviderWorkspaceConfig,
    selected: ProviderId,
    probe: bool,
) -> Result<Vec<DiagnosticCheck>, CommandFailure> {
    let host = registry.host();
    let mut checks = Vec::new();
    for provider in list_provider_status(registry, config, workspace) {
        let required = provider.id == selected;
        let usable = provider.routable && (provider.configured || provider.id == ProviderId::Local);
        let target = provider.executable.clone().unwrap_or_else(|| {
            if provider.id == ProviderId::Local {
                "OpenAI-compatible endpoint".to_string()
            } else {
                "executable/configuration unavailable".to_string()
            }
        });
        let unmet = if required {
            CheckStatus::Fail
        } else {
            CheckStatus::Warn
        };
        checks.push(DiagnosticCheck::new(
            format!("provider:{}", provider.id.id()),
            if usable { CheckStatus::Pass } else { unmet },
            format!("{}: {target}; {}", provider.label, provider.auth),
        ));

        if let Some(executable) = &provider.executable {
            let version = diagnostic_command(host, executable, &["--version"], workspace)?;
            let ok = version.exit_code == Some(0);
            checks.push(DiagnosticCheck::new(
                format!("version:{}", provider.id.id()),
                if ok { CheckStatus::Pass } else { unmet },
                if ok {
                    // `split("\n")[0]` of the trimmed text: the first line, which is the whole
                    // text when it has no line break.
                    js::trim(&version.stdout)
                        .split('\n')
                        .next()
                        .unwrap_or("Available")
                        .to_string()
                } else {
                    version.user_message
                },
            ));
        }

        if !probe || !required {
            continue;
        }
        checks.extend(probe_provider_auth(
            host, http, &provider, config, workspace,
        )?);
    }
    Ok(checks)
}

/// The fixed safe flags, then `args`.
fn safe_git_args<'a>(args: &[&'a str]) -> Vec<&'a str> {
    SAFE_GIT_FLAGS.iter().chain(args).copied().collect()
}

/// Git repository state; when probing, also whether `origin` is reachable. Skipped if Git is
/// absent.
fn git_checks(
    host: &Host,
    workspace: &str,
    probe: bool,
) -> Result<Vec<DiagnosticCheck>, CommandFailure> {
    let Some(git) = find_executable("git", workspace, host, &RealFiles) else {
        return Ok(Vec::new());
    };
    let result = diagnostic_command(
        host,
        &git,
        &safe_git_args(&["rev-parse", "--absolute-git-dir"]),
        workspace,
    )?;
    if result.exit_code != Some(0) {
        return Ok(vec![DiagnosticCheck::new(
            "git",
            CheckStatus::Warn,
            "Workspace is not a Git repository.",
        )]);
    }
    let git_dir = js::trim(&result.stdout).to_string();
    let locked = Path::new(&host.join(&[&git_dir, "index.lock"])).exists();
    let mut checks = vec![DiagnosticCheck::new(
        "git",
        if locked {
            CheckStatus::Warn
        } else {
            CheckStatus::Pass
        },
        if locked {
            "Git index lock exists.".to_string()
        } else {
            format!("Repository: {git_dir}; no write test performed.")
        },
    )];
    if probe {
        let remote = diagnostic_command(
            host,
            &git,
            &safe_git_args(&["ls-remote", "origin", "HEAD"]),
            workspace,
        )?;
        let ok = remote.exit_code == Some(0);
        checks.push(DiagnosticCheck::new(
            "git:remote",
            if ok {
                CheckStatus::Pass
            } else {
                CheckStatus::Warn
            },
            if ok {
                "Origin is reachable."
            } else {
                "Origin unavailable or absent."
            },
        ));
    }
    Ok(checks)
}

/// Runs the `doctor` checks, in this order: runtime, workspace, storage, providers,
/// network and sign-in note, git.
///
/// `selected` is the routed provider: its failures are `fail`, other providers' are `warn`.
/// `probe` also runs the sign-in, connectivity and git-remote probes. Callers may append more
/// rows (the command adds recovery and configuration rows).
///
/// The runtime row names this program; the reference names the JavaScript runtime there.
pub fn doctor(
    registry: &ProviderRegistry,
    http: &dyn HttpClient,
    workspace: &str,
    config: &ProviderWorkspaceConfig,
    selected: ProviderId,
    probe: bool,
) -> Result<Vec<DiagnosticCheck>, CommandFailure> {
    let host = registry.host();
    let mut checks = vec![DiagnosticCheck::new(
        "runtime",
        CheckStatus::Pass,
        format!("Ubume {} (native)", crate::version::channel::app_version()),
    )];
    checks.push(if can_read(Path::new(workspace)) {
        DiagnosticCheck::new("workspace", CheckStatus::Pass, workspace)
    } else {
        DiagnosticCheck::new("workspace", CheckStatus::Fail, "Workspace cannot be read.")
    });
    checks.push(storage_check(host, workspace));
    checks.extend(provider_checks(
        registry, http, workspace, config, selected, probe,
    )?);
    if !probe {
        checks.push(DiagnosticCheck::new(
            "network/auth",
            CheckStatus::Skipped,
            "Use --probe for connectivity/auth checks. No model prompt is submitted.",
        ));
    }
    checks.extend(git_checks(host, workspace, probe)?);
    Ok(checks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cancel::CancelToken as Cancel;
    use crate::clock::SystemClock;
    use crate::env::Platform;
    use crate::http::{HttpError, Response};
    use std::sync::Arc;

    fn registry(env: &[(&str, &str)]) -> ProviderRegistry {
        let host = Host::new(
            Platform::Linux,
            Env::from_pairs(Platform::Linux, env.iter().copied()),
            "/home/test",
            "/work",
        );
        let http: Arc<dyn HttpClient> =
            Arc::new(|_: Request, _: &Cancel| -> Result<Response, HttpError> {
                Err(HttpError::other("offline"))
            });
        ProviderRegistry::new(host, http, Arc::new(SystemClock))
    }

    fn config(text: &str) -> ProviderWorkspaceConfig {
        ubume_json::from_str(text).unwrap()
    }

    #[test]
    fn the_runtime_check_names_this_program() {
        let offline = |_: Request, _: &Cancel| -> Result<Response, HttpError> {
            Err(HttpError::other("offline"))
        };
        // With this PATH no provider tool and no Git can be found, let alone started.
        let checks = doctor(
            &registry(&[("PATH", "/nonexistent")]),
            &offline,
            "/work",
            &ProviderWorkspaceConfig::default(),
            ProviderId::Openai,
            false,
        )
        .unwrap();
        let version = crate::config::settings::APP_VERSION;
        assert_eq!(checks[0].name, "runtime");
        assert_eq!(checks[0].message, format!("Ubume {version} (native)"));
    }

    #[test]
    fn executables_come_from_the_saved_path_then_the_variable_then_the_name() {
        let env = Env::from_pairs(Platform::Linux, [("CODEX_EXECUTABLE", "/opt/codex")]);
        let saved = config(r#"{"providers":{"anthropic":{"claudeCommandPath":"/saved/claude"}}}"#);
        let none = ProviderWorkspaceConfig::default();
        assert_eq!(
            provider_executable(ProviderId::Openai, &none, &env).as_deref(),
            Some("/opt/codex")
        );
        assert_eq!(
            provider_executable(ProviderId::Anthropic, &saved, &env).as_deref(),
            Some("/saved/claude")
        );
        assert_eq!(
            provider_executable(ProviderId::Google, &none, &env).as_deref(),
            Some("agy")
        );
        assert_eq!(
            provider_executable(ProviderId::Mistral, &none, &env).as_deref(),
            Some("vibe")
        );
        let command = config(r#"{"providers":{"mistral":{"command":"/m/vibe"}}}"#);
        assert_eq!(
            provider_executable(ProviderId::Mistral, &command, &env).as_deref(),
            Some("/m/vibe")
        );
        assert_eq!(provider_executable(ProviderId::Local, &none, &env), None);
    }

    #[cfg(unix)]
    #[test]
    fn provider_diagnostics_honor_a_configured_executable_and_the_disabled_state() {
        let registry = registry(&[]);
        let saved = config(r#"{"providers":{"anthropic":{"claudeCommandPath":"/bin/sh"}}}"#);
        let status = list_provider_status(&registry, &saved, "/work");
        let anthropic = status
            .iter()
            .find(|status| status.id == ProviderId::Anthropic)
            .unwrap();
        assert!(anthropic.routable);
        assert!(anthropic.configured);
        assert_eq!(anthropic.executable.as_deref(), Some("/bin/sh"));
        let disabled = config(
            r#"{"providers":{"anthropic":{"claudeCommandPath":"/bin/sh","enabled":false}}}"#,
        );
        let status = list_provider_status(&registry, &disabled, "/work");
        assert!(
            !status
                .iter()
                .find(|status| status.id == ProviderId::Anthropic)
                .unwrap()
                .routable
        );
    }

    #[test]
    fn provider_diagnostics_list_google_without_a_standalone_antigravity_entry() {
        let registry = registry(&[]);
        let status = list_provider_status(&registry, &ProviderWorkspaceConfig::default(), "/work");
        assert!(status.iter().all(|status| status.id.id() != "antigravity"));
        assert!(status.iter().any(|status| status.label == "Google"));
    }

    #[cfg(unix)]
    #[test]
    fn provider_diagnostics_list_google_backed_by_the_antigravity_executable() {
        let registry = registry(&[]);
        let saved = config(r#"{"providers":{"google":{"antigravityCommandPath":"/bin/sh"}}}"#);
        let status = list_provider_status(&registry, &saved, "/work");
        let google = status
            .iter()
            .find(|status| status.id == ProviderId::Google)
            .unwrap();
        assert_eq!(google.label, "Google");
        assert_eq!(google.executable.as_deref(), Some("/bin/sh"));
    }

    #[test]
    fn logged_in_false_is_the_only_refusal() {
        assert!(is_logged_in_false(
            &ubume_json::parse(r#"{"loggedIn":false}"#).unwrap()
        ));
        assert!(!is_logged_in_false(
            &ubume_json::parse(r#"{"loggedIn":true}"#).unwrap()
        ));
        assert!(!is_logged_in_false(&ubume_json::parse("null").unwrap()));
        assert!(!is_logged_in_false(
            &ubume_json::parse(r#"{"loggedIn":"no"}"#).unwrap()
        ));
    }
}
