//! Plain-text formatters for the app's diagnostic outputs.
//!
//! Each function turns raw diagnostics (provider validation results, GitHub connectivity
//! probes, route metadata) into the multi-line text shown in the transcript and the status
//! views. They are pure: no I/O and no state.

use ubume_core::provider_runtime::context_metadata::format_context_length;
use ubume_core::provider_runtime::types::{DiagnosticValue, Diagnostics};
use ubume_core::shared::github_diagnostics::{DiagnosticResult, RepoIdentity};
use ubume_text::js;

/// The providers `/diagnose providers` reports, in display order: id and label.
const DIAGNOSED_PROVIDERS: [(&str, &str); 5] = [
    ("openai", "OpenAI/Codex"),
    ("anthropic", "Anthropic/Claude"),
    ("google", "Google"),
    ("codexa-native", "Codexa Native"),
    ("local", "Local OpenAI-compatible"),
];

/// The fields printed for every provider with diagnostic data: key and label.
const PROVIDER_DIAGNOSTIC_FIELDS: [(&str, &str); 7] = [
    ("resolvedCommand", "Resolved command"),
    ("executablePath", "Executable path"),
    ("loggedIn", "Logged in"),
    ("authMethod", "Auth method"),
    ("subscriptionType", "Subscription"),
    ("apiProvider", "API provider"),
    ("modelSource", "Model source"),
];

/// `String(value)`: how JavaScript writes a diagnostic value into text.
fn js_text(value: &DiagnosticValue) -> String {
    match value {
        DiagnosticValue::Null => "null".to_string(),
        DiagnosticValue::Bool(flag) => flag.to_string(),
        DiagnosticValue::Number(number) => js::number_to_string(*number),
        DiagnosticValue::Text(text) => text.clone(),
    }
}

/// Whether JavaScript treats the value as true in a condition.
fn is_truthy(value: Option<&DiagnosticValue>) -> bool {
    match value {
        None | Some(DiagnosticValue::Null) => false,
        Some(DiagnosticValue::Bool(flag)) => *flag,
        Some(DiagnosticValue::Number(number)) => *number != 0.0 && !number.is_nan(),
        Some(DiagnosticValue::Text(text)) => !text.is_empty(),
    }
}

/// The value when JavaScript treats it as true: `value && ...`.
fn truthy(value: Option<&DiagnosticValue>) -> Option<&DiagnosticValue> {
    value.filter(|value| is_truthy(Some(value)))
}

/// The value unless it is absent or null: the left side of JavaScript's `??`.
fn present(value: Option<&DiagnosticValue>) -> Option<&DiagnosticValue> {
    value.filter(|value| !matches!(value, DiagnosticValue::Null))
}

/// The value as text, or `fallback` when it is absent or null (`value ?? fallback`).
fn text_or(value: Option<&DiagnosticValue>, fallback: &str) -> String {
    present(value).map_or_else(|| fallback.to_string(), js_text)
}

/// The per-provider validation diagnostics of `/diagnose providers`.
///
/// `diagnostics` looks up the record of a provider id. Every known provider gets a section,
/// in display order, so the text shows which providers have not been validated yet.
pub fn format_provider_diagnostics<'a>(
    diagnostics: impl Fn(&str) -> Option<&'a Diagnostics>,
) -> String {
    let mut lines = vec!["Provider CLI diagnostics:".to_string()];
    for (id, label) in DIAGNOSED_PROVIDERS {
        lines.push(format!("\n  {label}:"));
        let Some(diag) = diagnostics(id) else {
            lines.push("    No diagnostic data (provider not yet validated).".to_string());
            continue;
        };
        for (key, field_label) in PROVIDER_DIAGNOSTIC_FIELDS {
            if let Some(value) = present(diag.get(key)) {
                lines.push(format!("    {field_label}: {}", js_text(value)));
            }
        }
    }
    lines.join("\n")
}

/// `text.padEnd(width)`: spaces up to `width` UTF-16 units.
fn pad_end(text: &str, width: usize) -> String {
    let length = js::utf16_len(text);
    let mut padded = text.to_string();
    padded.extend(std::iter::repeat_n(' ', width.saturating_sub(length)));
    padded
}

/// `text.substring(0, units)`. A character cut in half by the limit becomes U+FFFD, the
/// replacement character a terminal shows for half of a surrogate pair.
fn leading_units(text: &str, units: usize) -> String {
    let mut out = String::new();
    let mut seen = 0;
    for character in text.chars() {
        let width = character.len_utf16();
        if seen + width > units {
            if seen < units {
                out.push('\u{FFFD}');
            }
            break;
        }
        out.push(character);
        seen += width;
    }
    out
}

/// One row of the GitHub diagnostics table. The evidence is cut to keep the table aligned.
fn github_diagnostic_row(result: &DiagnosticResult) -> String {
    format!(
        "{}| {}| {}| {}",
        pad_end(&result.path, 20),
        pad_end(result.status.id(), 8),
        pad_end(&leading_units(&result.evidence, 30), 30),
        result.blocker.as_deref().unwrap_or("")
    )
}

/// The `/diagnose github` report: a table of the four connectivity probes (GitHub CLI, local
/// Git, Git write access, connector), the resolved repository, and the recommended pull
/// request flow.
pub fn format_github_diagnostics(
    repo: Option<&RepoIdentity>,
    gh_cli: &DiagnosticResult,
    local_git: &DiagnosticResult,
    local_git_write: &DiagnosticResult,
    connector: &DiagnosticResult,
    recommended_flow: &str,
) -> String {
    let resolved = repo.map_or_else(
        || "Unknown".to_string(),
        |repo| format!("{}/{}", repo.owner, repo.repo),
    );
    [
        "Path                | Status  | Evidence                      | Blocker".to_string(),
        "--------------------|---------|-------------------------------|---------------------------"
            .to_string(),
        github_diagnostic_row(gh_cli),
        github_diagnostic_row(local_git),
        github_diagnostic_row(local_git_write),
        github_diagnostic_row(connector),
        String::new(),
        format!("Resolved repo: {resolved}"),
        format!("Recommended PR flow: {recommended_flow}"),
    ]
    .join("\n")
}

/// Adds the Google route details: the resolved command, the model source and the number of
/// models found.
fn append_google_route_diagnostics(line: &str, diagnostics: &Diagnostics) -> String {
    let mut lines = vec![line.to_string()];
    let command = present(diagnostics.get("resolvedCommand")).or(diagnostics.get("executablePath"));
    if let Some(command) = truthy(command) {
        lines.push(format!("    Resolved command: {}", js_text(command)));
    }
    if let Some(source) = truthy(diagnostics.get("modelSource")) {
        lines.push(format!("    Model source: {}", js_text(source)));
    }
    if let Some(count) = diagnostics.get("discoveredModelCount") {
        lines.push(format!("    Discovered models: {}", js_text(count)));
    }
    lines.join("\n")
}

/// Adds the Local backend route details: the endpoint and the loaded model.
fn append_local_route_diagnostics(line: &str, diagnostics: &Diagnostics) -> String {
    let models =
        truthy(diagnostics.get("discoveredModels")).map_or_else(|| "none".to_string(), js_text);
    let mut lines = vec![
        line.to_string(),
        format!(
            "    Base URL: {}",
            text_or(diagnostics.get("baseUrl"), "unknown")
        ),
        format!(
            "    Selected model: {}",
            text_or(diagnostics.get("selectedModel"), "none")
        ),
        format!("    Models: {models}"),
        format!(
            "    Endpoint check: {}",
            text_or(diagnostics.get("endpointCheckResult"), "unknown")
        ),
    ];
    if let Some(error) = truthy(diagnostics.get("errorMessage")) {
        lines.push(format!("    Error: {}", js_text(error)));
    }
    lines.join("\n")
}

/// Adds the context-window metadata the provider reported.
fn append_context_metadata_diagnostics(line: &str, diagnostics: &Diagnostics) -> String {
    let context_length = match diagnostics.get("contextLength") {
        Some(DiagnosticValue::Number(number)) => Some(*number),
        _ => None,
    };
    let mut lines = vec![
        line.to_string(),
        format!("    Context: {}", format_context_length(context_length)),
        format!(
            "    Context source: {}",
            text_or(diagnostics.get("contextSource"), "unknown")
        ),
        format!(
            "    Context confidence: {}",
            text_or(diagnostics.get("contextConfidence"), "unknown")
        ),
    ];
    if let Some(field) = truthy(diagnostics.get("contextRawField")) {
        lines.push(format!("    Context field: {}", js_text(field)));
    }
    if let Some(error) = truthy(diagnostics.get("contextError")) {
        lines.push(format!("    Context reason: {}", js_text(error)));
    }
    lines.join("\n")
}

/// A route status line extended with the provider's own diagnostics.
///
/// Google routes add their resolved command and model source, Local routes their endpoint
/// and loaded model, and any route with context-window metadata adds that too. `line` comes
/// back unchanged without diagnostics.
pub fn format_provider_route_diagnostics(
    line: &str,
    provider_id: &str,
    diagnostics: Option<&Diagnostics>,
) -> String {
    let Some(diagnostics) = diagnostics else {
        return line.to_string();
    };
    let mut line = line.to_string();
    if provider_id == "google" {
        line = append_google_route_diagnostics(&line, diagnostics);
    }
    if provider_id == "local" {
        line = append_local_route_diagnostics(&line, diagnostics);
    }
    if is_truthy(diagnostics.get("contextSource")) || is_truthy(diagnostics.get("contextError")) {
        line = append_context_metadata_diagnostics(&line, diagnostics);
    }
    line
}
