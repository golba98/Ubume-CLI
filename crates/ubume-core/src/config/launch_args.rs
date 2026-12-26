//! The arguments of an interactive `ubume` start: profile, configuration overrides, model,
//! a conversation to resume or import, help and version flags, and the startup prompt.

use serde::{Deserialize, Serialize};
use ubume_text::js;

use crate::external_sessions::types::{EXTERNAL_SESSION_SOURCES, ExternalSessionSource};

const FLAG_HELP: &str = "--help";
const FLAG_HELP_SHORT: &str = "-h";
const FLAG_VERSION: &str = "--version";
const FLAG_VERSION_SHORT: &str = "-v";
const FLAG_PROFILE: &str = "--profile";
const FLAG_CONFIG: &str = "--config";
const FLAG_CONFIG_SHORT: &str = "-c";
const FLAG_MODEL: &str = "--model";
const FLAG_MODEL_SHORT: &str = "-m";
const FLAG_NO_CLEAR: &str = "--no-clear";

/// A provider's own session to import at startup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportSessionTarget {
    pub source: ExternalSessionSource,
    pub session_id: String,
}

/// The parsed arguments of an interactive start.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LaunchArgs {
    pub help: bool,
    pub version: bool,
    /// The words after the flags, joined by single spaces; `None` when there are none.
    pub initial_prompt: Option<String>,
    pub profile: Option<String>,
    /// Every `key=value` override in order, `--model` ones included.
    pub config_overrides: Vec<String>,
    /// The flags to pass on when the app relaunches itself.
    pub passthrough_args: Vec<String>,
    /// Set when `--model` / `-m` was given; the last one wins.
    pub model_override: Option<String>,
    /// Set by `--no-clear`, which keeps the terminal from being cleared at startup.
    pub no_clear: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub import_session: Option<ImportSessionTarget>,
}

impl LaunchArgs {
    /// Whether a `-c key=value` override sets `key`.
    pub fn overrides(&self, key: &str) -> bool {
        self.config_overrides.iter().any(|item| {
            item.strip_prefix(key)
                .is_some_and(|rest| rest.trim_start_matches(js::is_whitespace).starts_with('='))
        })
    }
}

/// The trimmed value, or `None` when it is missing or blank.
fn normalize_profile_value(value: Option<&str>) -> Option<String> {
    value
        .map(js::trim)
        .filter(|trimmed| !trimmed.is_empty())
        .map(str::to_string)
}

/// A `key=value` payload with something on both sides of the first `=`.
fn parse_config_flag_value(raw: Option<&str>) -> Option<String> {
    let trimmed = js::trim(raw?);
    if trimmed.is_empty() {
        return None;
    }
    let separator = trimmed.find('=')?;
    if separator == 0 || separator == trimmed.len() - 1 {
        return None;
    }
    Some(trimmed.to_string())
}

/// A flag found in an argument, with its value from the same argument or the next one.
struct FlagExtraction<'a> {
    name: &'static str,
    value: Option<&'a str>,
    consumed_next: bool,
}

fn extract_flag_value<'a>(
    arg: &'a str,
    prefix: &'static str,
    next_arg: Option<&'a str>,
) -> Option<FlagExtraction<'a>> {
    if arg == prefix {
        return Some(FlagExtraction {
            name: prefix,
            value: next_arg,
            consumed_next: true,
        });
    }
    let value = arg.strip_prefix(prefix)?.strip_prefix('=')?;
    Some(FlagExtraction {
        name: prefix,
        value: Some(value),
        consumed_next: false,
    })
}

/// Whether `value` is non-empty and made only of the ASCII characters `allowed` accepts.
fn all_ascii(value: &str, allowed: impl Fn(u8) -> bool) -> bool {
    !value.is_empty() && value.bytes().all(allowed)
}

fn validate_resume_target(value: Option<&str>) -> Result<String, String> {
    let value = match value {
        Some(value) if !value.is_empty() && !value.starts_with("--") => value,
        _ => return Err("Missing value for --resume.".to_string()),
    };
    let valid = value
        .strip_prefix("chat_")
        .is_some_and(|id| all_ascii(id, |byte| byte.is_ascii_alphanumeric() || byte == b'-'));
    if !valid {
        return Err("Invalid conversation ID for --resume.".to_string());
    }
    Ok(value.to_string())
}

fn validate_import_session_target(value: Option<&str>) -> Result<ImportSessionTarget, String> {
    let value = match value {
        Some(value) if !value.is_empty() && !value.starts_with("--") => value,
        _ => return Err("Missing value for --import-session.".to_string()),
    };
    let invalid =
        || "Use --import-session source:session-id (claude, codex, google, vibe).".to_string();
    let (source, session_id) = value.split_once(':').ok_or_else(invalid)?;
    let source = if source == "antigravity" {
        "google"
    } else {
        source
    };
    let source = EXTERNAL_SESSION_SOURCES
        .iter()
        .copied()
        .find(|known| known.id() == source)
        .ok_or_else(invalid)?;
    if !all_ascii(session_id, |byte| {
        byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
    }) {
        return Err(invalid());
    }
    Ok(ImportSessionTarget {
        source,
        session_id: session_id.to_string(),
    })
}

/// Parses the arguments of an interactive start (without the program name). An error is
/// the message to print before exiting.
pub fn parse_launch_args<S: AsRef<str>>(argv: &[S]) -> Result<LaunchArgs, String> {
    let argv: Vec<&str> = argv.iter().map(AsRef::as_ref).collect();
    let mut parsed = LaunchArgs::default();
    let mut prompt_args: Vec<&str> = Vec::new();

    let mut index = 0;
    while index < argv.len() {
        let arg = argv[index];
        let next = argv.get(index + 1).copied();
        if arg.is_empty() {
            index += 1;
            continue;
        }

        if arg == "--provider" || arg.starts_with("--provider=") {
            return Err("--provider is supported by ubume exec. For interactive startup, select the provider in /model or resume a saved conversation.".to_string());
        }

        if let Some(flag) = extract_flag_value(arg, "--resume", next) {
            if parsed.resume_id.is_some() || parsed.import_session.is_some() {
                return Err("Choose only one --resume or --import-session target.".to_string());
            }
            parsed.resume_id = Some(validate_resume_target(flag.value)?);
            index += if flag.consumed_next { 2 } else { 1 };
            continue;
        }

        if let Some(flag) = extract_flag_value(arg, "--import-session", next) {
            if parsed.resume_id.is_some() || parsed.import_session.is_some() {
                return Err("Choose only one --resume or --import-session target.".to_string());
            }
            parsed.import_session = Some(validate_import_session_target(flag.value)?);
            index += if flag.consumed_next { 2 } else { 1 };
            continue;
        }

        // End of flags: everything after belongs to the startup prompt.
        if arg == "--" {
            prompt_args.extend(&argv[index + 1..]);
            break;
        }

        if arg == FLAG_HELP || arg == FLAG_HELP_SHORT {
            parsed.help = true;
            index += 1;
            continue;
        }

        if arg == FLAG_VERSION || arg == FLAG_VERSION_SHORT {
            parsed.version = true;
            index += 1;
            continue;
        }

        if arg == FLAG_NO_CLEAR {
            parsed.no_clear = true;
            index += 1;
            continue;
        }

        if let Some(flag) = extract_flag_value(arg, FLAG_PROFILE, next) {
            let Some(value) = normalize_profile_value(flag.value) else {
                return Err(format!("Missing value for {FLAG_PROFILE}."));
            };
            if flag.consumed_next {
                parsed.passthrough_args.push(arg.to_string());
                parsed.passthrough_args.push(value.clone());
                index += 1;
            } else {
                parsed
                    .passthrough_args
                    .push(format!("{FLAG_PROFILE}={value}"));
            }
            parsed.profile = Some(value);
            index += 1;
            continue;
        }

        let config_flag = extract_flag_value(arg, FLAG_CONFIG, next)
            .or_else(|| extract_flag_value(arg, FLAG_CONFIG_SHORT, next));
        if let Some(flag) = config_flag {
            let Some(value) = parse_config_flag_value(flag.value) else {
                let name = if flag.consumed_next { arg } else { flag.name };
                return Err(format!("Missing key=value payload for {name}."));
            };
            parsed.config_overrides.push(value.clone());
            if flag.consumed_next {
                parsed.passthrough_args.push(arg.to_string());
                parsed.passthrough_args.push(value);
                index += 1;
            } else {
                parsed
                    .passthrough_args
                    .push(format!("{}={value}", flag.name));
            }
            index += 1;
            continue;
        }

        let model_flag = extract_flag_value(arg, FLAG_MODEL, next)
            .or_else(|| extract_flag_value(arg, FLAG_MODEL_SHORT, next));
        if let Some(flag) = model_flag {
            let Some(value) = normalize_profile_value(flag.value) else {
                let name = if flag.consumed_next { arg } else { flag.name };
                return Err(format!("Missing value for {name}."));
            };
            parsed.config_overrides.push(format!(
                "model={}",
                ubume_json::stringify(&ubume_json::Value::String(value.clone()))
            ));
            if flag.consumed_next {
                parsed.passthrough_args.push(arg.to_string());
                parsed.passthrough_args.push(value.clone());
                index += 1;
            } else {
                parsed
                    .passthrough_args
                    .push(format!("{}={value}", flag.name));
            }
            parsed.model_override = Some(value);
            index += 1;
            continue;
        }

        // The first word that is not a flag starts the startup prompt.
        if !arg.starts_with('-') {
            prompt_args.extend(&argv[index..]);
            break;
        }

        parsed.passthrough_args.push(arg.to_string());
        index += 1;
    }

    let joined = prompt_args
        .iter()
        .map(|part| js::trim(part))
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let prompt = js::trim(&joined);
    parsed.initial_prompt = (!prompt.is_empty()).then(|| prompt.to_string());

    if (parsed.resume_id.is_some() || parsed.import_session.is_some())
        && parsed.initial_prompt.is_some()
    {
        return Err(
            "Resume/import opens a conversation without running a startup prompt.".to_string(),
        );
    }

    Ok(parsed)
}
