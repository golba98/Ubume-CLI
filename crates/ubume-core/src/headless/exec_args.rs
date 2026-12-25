//! The argument parser of `ubume exec` and `ubume --headless-benchmark`.
//!
//! The parser is pure: it never reads stdin, the environment or the filesystem, and reports
//! problems as values, so the dispatcher can turn them into a `USAGE` error (exit 2).
//!
//! Options may appear before or after the prompt. Value options accept `--flag value` and,
//! except for `-m`, `--flag=value`. The `=` form is the documented escape hatch for values
//! that start with `-`. Options that also mean something to the provider tool (`--profile`,
//! `--model`, `--reasoning`, `-c/--config`, `--skip-git-repo-check`) are recorded in
//! `launch_args.passthrough_args` exactly as the caller spelled them.

use serde::Serialize;
use ubume_json::Value;
use ubume_text::js;

use crate::config::launch_args::LaunchArgs;

crate::string_enum! {
    /// How the prompt is handed to the provider: as typed, or inside Ubume's wrapper.
    pub enum PromptPolicy {
        Raw = "raw",
        Wrapped = "wrapped",
    }
}

/// A parsed `ubume exec` invocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HeadlessExecArgs {
    /// `--help` or `-h` was given.
    pub help: bool,
    /// `--json`: print one JSON envelope instead of streaming text.
    pub json: bool,
    /// Read the prompt from stdin (exclusive with a positional prompt and `--prompt`).
    pub stdin: bool,
    /// `--no-save`: do not save the run as a conversation.
    pub no_save: bool,
    /// `--resume ID`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_id: Option<String>,
    /// `--provider ID`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    /// `--cwd DIRECTORY`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// `--file` attachments, in order.
    pub files: Vec<String>,
    /// `--benchmark-diagnostics`, which implies `timing`.
    pub benchmark_diagnostics: bool,
    /// `--timing`: print phase timings on stderr.
    pub timing: bool,
    /// `--ubume-prompt-policy`; `raw` by default.
    pub prompt_policy: PromptPolicy,
    /// The prompt text, or `""` for `--stdin` and `--help`.
    pub prompt: String,
    /// The options as the interactive launcher would have parsed them.
    pub launch_args: LaunchArgs,
}

/// Value options that also accept the `--flag=value` spelling.
const INLINE_VALUE_FLAGS: [&str; 11] = [
    "--prompt",
    "--profile",
    "--model",
    "--reasoning",
    "-c",
    "--config",
    "--resume",
    "--provider",
    "--cwd",
    "--file",
    "--ubume-prompt-policy",
];

/// The trimmed value, or `None` when it is missing or blank.
fn normalize_non_empty(value: Option<&str>) -> Option<String> {
    let trimmed = js::trim(value?);
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// A trimmed `key=value` pair with a non-empty key and value, else `None`.
fn parse_config_flag_value(raw: Option<&str>) -> Option<String> {
    let trimmed = normalize_non_empty(raw)?;
    let separator = trimmed.find('=')?;
    if separator == 0 || separator == trimmed.len() - 1 {
        return None;
    }
    Some(trimmed)
}

/// Splits `--flag=value` for flags that accept it. Any other argument is returned whole as
/// the flag, so an unknown spelling such as `--json=1` is reported verbatim.
fn split_option(arg: &str) -> (&str, Option<&str>) {
    match arg.find('=') {
        Some(separator) if INLINE_VALUE_FLAGS.contains(&&arg[..separator]) => {
            (&arg[..separator], Some(&arg[separator + 1..]))
        }
        _ => (arg, None),
    }
}

/// Parses the arguments that follow `exec` (or `--headless-benchmark`).
///
/// Validation, in order: unknown options and missing option values; a positional prompt
/// combined with `--prompt`; `--stdin` combined with another prompt source; `--no-save`
/// combined with `--resume`; and finally a missing prompt (skipped when `--help` or
/// `--stdin` is present). The error is the first usage message met.
pub fn parse_headless_exec_args<S: AsRef<str>>(argv: &[S]) -> Result<HeadlessExecArgs, String> {
    let argv: Vec<&str> = argv.iter().map(AsRef::as_ref).collect();
    let mut config_overrides: Vec<String> = Vec::new();
    let mut passthrough_args: Vec<String> = Vec::new();
    let mut positional_prompt_parts: Vec<&str> = Vec::new();
    let mut files: Vec<String> = Vec::new();
    let mut explicit_prompt: Option<String> = None;
    let mut profile: Option<String> = None;
    let mut model_override: Option<String> = None;
    let mut help = false;
    let mut json = false;
    let mut stdin = false;
    let mut no_save = false;
    let mut resume_id: Option<String> = None;
    let mut provider_id: Option<String> = None;
    let mut cwd: Option<String> = None;
    let mut benchmark_diagnostics = false;
    let mut timing = false;
    let mut prompt_policy = PromptPolicy::Raw;

    let mut index = 0;
    while index < argv.len() {
        let arg = argv[index];
        if arg.is_empty() {
            index += 1;
            continue;
        }
        if arg == "--" {
            positional_prompt_parts.extend_from_slice(&argv[index + 1..]);
            break;
        }
        if !arg.starts_with('-') {
            positional_prompt_parts.push(arg);
            index += 1;
            continue;
        }

        let (flag, inline_value) = split_option(arg);
        let inline = inline_value.is_some();
        // Records a provider-visible option in the same spelling the caller used.
        let pass_through = |passthrough_args: &mut Vec<String>, value: &str| {
            if inline {
                passthrough_args.push(format!("{flag}={value}"));
            } else {
                passthrough_args.push(flag.to_string());
                passthrough_args.push(value.to_string());
            }
        };

        match flag {
            "--json" => json = true,
            "--stdin" => stdin = true,
            "--no-save" => no_save = true,
            "--help" | "-h" => help = true,
            "--benchmark-diagnostics" => {
                benchmark_diagnostics = true;
                timing = true;
            }
            "--timing" => timing = true,
            "--skip-git-repo-check" => passthrough_args.push(arg.to_string()),

            "--prompt" | "--profile" | "--model" | "-m" | "--reasoning" => {
                let value = if inline {
                    match normalize_non_empty(inline_value) {
                        Some(value) => value,
                        None => return Err(format!("Missing value for {flag}.")),
                    }
                } else {
                    // Never consume a following option as the value; `--flag=-x` is the
                    // escape hatch.
                    match argv.get(index + 1) {
                        Some(next) if !js::trim(next).is_empty() && !next.starts_with('-') => {
                            index += 1;
                            js::trim(next).to_string()
                        }
                        _ => {
                            return Err(format!(
                                "Missing value for {flag}. Use {flag}=VALUE for an option-like value."
                            ));
                        }
                    }
                };

                match flag {
                    "--prompt" => explicit_prompt = Some(value),
                    "--profile" => {
                        pass_through(&mut passthrough_args, &value);
                        profile = Some(value);
                    }
                    "--reasoning" => {
                        // The value ends up in a TOML override, so only plain words pass.
                        if value.is_empty()
                            || !value.bytes().all(|byte| {
                                byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
                            })
                        {
                            return Err(format!("Invalid value for {flag}: {value}"));
                        }
                        config_overrides.push(format!(
                            "model_reasoning_effort={}",
                            ubume_json::stringify(&Value::String(value.clone()))
                        ));
                        pass_through(&mut passthrough_args, &value);
                    }
                    _ => {
                        // A JSON string literal is also a valid TOML basic string.
                        config_overrides.push(format!(
                            "model={}",
                            ubume_json::stringify(&Value::String(value.clone()))
                        ));
                        pass_through(&mut passthrough_args, &value);
                        model_override = Some(value);
                    }
                }
            }

            "-c" | "--config" => {
                let raw = if inline {
                    inline_value
                } else {
                    index += 1;
                    argv.get(index).copied()
                };
                let Some(value) = parse_config_flag_value(raw) else {
                    return Err(format!("Missing key=value payload for {flag}."));
                };
                pass_through(&mut passthrough_args, &value);
                config_overrides.push(value);
            }

            "--resume" | "--provider" | "--cwd" | "--file" => {
                let raw = if inline {
                    inline_value
                } else {
                    index += 1;
                    argv.get(index).copied()
                };
                let value = match normalize_non_empty(raw) {
                    Some(value) if inline || !value.starts_with("--") => value,
                    _ => return Err(format!("Missing value for {flag}.")),
                };
                match flag {
                    "--resume" => resume_id = Some(value),
                    "--provider" => provider_id = Some(value),
                    "--cwd" => cwd = Some(value),
                    _ => files.push(value),
                }
            }

            "--ubume-prompt-policy" => {
                let raw = if inline {
                    inline_value
                } else {
                    index += 1;
                    argv.get(index).copied()
                };
                match normalize_non_empty(raw).as_deref() {
                    Some("raw") => prompt_policy = PromptPolicy::Raw,
                    Some("wrapped") => prompt_policy = PromptPolicy::Wrapped,
                    _ => {
                        return Err(if inline {
                            "Invalid value for --ubume-prompt-policy. Use raw or wrapped."
                        } else {
                            "Missing or invalid value for --ubume-prompt-policy. Use raw or wrapped."
                        }
                        .to_string());
                    }
                }
            }

            _ => return Err(format!("Unknown option for ubume exec: {arg}")),
        }
        index += 1;
    }

    let joined = positional_prompt_parts
        .iter()
        .map(|part| js::trim(part))
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let positional_prompt = Some(js::trim(&joined).to_string()).filter(|text| !text.is_empty());

    if explicit_prompt.is_some() && positional_prompt.is_some() {
        return Err("Provide a prompt either positionally or with --prompt, not both.".to_string());
    }
    if stdin && (explicit_prompt.is_some() || positional_prompt.is_some()) {
        return Err("--stdin cannot be combined with another prompt source.".to_string());
    }
    if no_save && resume_id.is_some() {
        return Err("--no-save cannot be combined with --resume.".to_string());
    }

    let prompt = explicit_prompt.or(positional_prompt);
    if !help && prompt.is_none() && !stdin {
        return Err(
            "Missing prompt. Use ubume exec \"prompt\" or ubume exec --prompt \"prompt\"."
                .to_string(),
        );
    }

    Ok(HeadlessExecArgs {
        help,
        json,
        stdin,
        no_save,
        resume_id,
        provider_id,
        cwd,
        files,
        benchmark_diagnostics,
        timing,
        prompt_policy,
        prompt: prompt.clone().unwrap_or_default(),
        launch_args: LaunchArgs {
            help: false,
            version: false,
            initial_prompt: prompt,
            profile,
            config_overrides,
            passthrough_args,
            model_override,
            no_clear: false,
            resume_id: None,
            import_session: None,
        },
    })
}
