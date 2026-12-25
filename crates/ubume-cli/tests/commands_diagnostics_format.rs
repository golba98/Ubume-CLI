//! The diagnostic report formatters: `golden/cli/commands_diagnostics_format.json` replayed,
//! and the reference's own tests.

use std::collections::BTreeMap;

use serde::Deserialize;
use ubume_cli::commands::diagnostics_format::{
    format_github_diagnostics, format_provider_diagnostics, format_provider_route_diagnostics,
};
use ubume_core::provider_runtime::types::{DiagnosticValue, Diagnostics};
use ubume_core::shared::github_diagnostics::{
    DiagnosticResult, DiagnosticStatus, RepoIdentity, RepoProvider,
};
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
struct ProvidersCase {
    diags: BTreeMap<String, Diagnostics>,
    output: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RepoJson {
    owner: String,
    repo: String,
    provider: String,
    remote_url: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResultJson {
    path: String,
    status: String,
    evidence: String,
    blocker: Option<String>,
    recommended_use: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GithubCase {
    repo: Option<RepoJson>,
    results: Vec<ResultJson>,
    flow: String,
    output: String,
    half_cut: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RouteCase {
    line: String,
    provider_id: String,
    diagnostics: Option<Diagnostics>,
    output: String,
}

#[derive(Deserialize)]
struct Golden {
    providers: Vec<ProvidersCase>,
    github: Vec<GithubCase>,
    routes: Vec<RouteCase>,
}

fn repo(json: &RepoJson) -> RepoIdentity {
    RepoIdentity {
        owner: json.owner.clone(),
        repo: json.repo.clone(),
        provider: RepoProvider::from_id(&json.provider).unwrap(),
        remote_url: json.remote_url.clone(),
    }
}

fn result(json: &ResultJson) -> DiagnosticResult {
    DiagnosticResult {
        path: json.path.clone(),
        status: DiagnosticStatus::from_id(&json.status).unwrap(),
        evidence: json.evidence.clone(),
        blocker: json.blocker.clone(),
        recommended_use: json.recommended_use,
    }
}

#[test]
fn diagnostics_are_formatted_as_in_the_reference() {
    let golden: Golden = load_golden("cli", "commands_diagnostics_format.json");
    let mut report = Report::default();
    for (number, case) in golden.providers.iter().enumerate() {
        report.check(
            || format!("providers case {number}"),
            format_provider_diagnostics(|id| case.diags.get(id)),
            case.output.clone(),
        );
    }
    let mut half_cuts = 0;
    for (number, case) in golden.github.iter().enumerate() {
        let results: Vec<DiagnosticResult> = case.results.iter().map(result).collect();
        let identity = case.repo.as_ref().map(repo);
        let got = format_github_diagnostics(
            identity.as_ref(),
            &results[0],
            &results[1],
            &results[2],
            &results[3],
            &case.flow,
        );
        half_cuts += usize::from(case.half_cut);
        report.check(|| format!("github case {number}"), got, case.output.clone());
    }
    assert!(half_cuts > 0, "the corpus cuts an emoji in half somewhere");
    for (number, case) in golden.routes.iter().enumerate() {
        report.check(
            || format!("route case {number}: {:?}", case.provider_id),
            format_provider_route_diagnostics(
                &case.line,
                &case.provider_id,
                case.diagnostics.as_ref(),
            ),
            case.output.clone(),
        );
    }
    report.finish("commands_diagnostics_format");
}

// ─── Reference tests ─────────────────────────────────────────────────────────

fn record(entries: &[(&str, DiagnosticValue)]) -> Diagnostics {
    entries
        .iter()
        .map(|(key, value)| ((*key).to_string(), value.clone()))
        .collect()
}

fn text(value: &str) -> DiagnosticValue {
    DiagnosticValue::Text(value.to_string())
}

fn diagnostic_result() -> DiagnosticResult {
    DiagnosticResult {
        path: "gh --version".to_string(),
        status: DiagnosticStatus::Pass,
        evidence: "gh 2.40.0".to_string(),
        blocker: None,
        recommended_use: true,
    }
}

fn diagnostic(
    path: &str,
    status: DiagnosticStatus,
    evidence: &str,
    blocker: Option<&str>,
) -> DiagnosticResult {
    DiagnosticResult {
        path: path.to_string(),
        status,
        evidence: evidence.to_string(),
        blocker: blocker.map(str::to_string),
        recommended_use: true,
    }
}

#[test]
fn format_provider_diagnostics_lists_every_known_provider_in_order() {
    let openai = record(&[
        ("resolvedCommand", text("codex")),
        ("loggedIn", DiagnosticValue::Bool(true)),
    ]);
    let output = format_provider_diagnostics(|id| (id == "openai").then_some(&openai));
    let sections: Vec<&str> = output
        .lines()
        .filter(|line| line.starts_with("  ") && !line.starts_with("   ") && line.ends_with(':'))
        .collect();
    assert_eq!(
        sections,
        [
            "  OpenAI/Codex:",
            "  Anthropic/Claude:",
            "  Google:",
            "  Codexa Native:",
            "  Local OpenAI-compatible:",
        ]
    );
}

#[test]
fn format_provider_diagnostics_shows_fields_that_have_data_and_skips_nulls() {
    let openai = record(&[
        ("resolvedCommand", text("codex")),
        ("executablePath", DiagnosticValue::Null),
        ("loggedIn", DiagnosticValue::Bool(true)),
        ("authMethod", text("chatgpt")),
    ]);
    let output = format_provider_diagnostics(|id| (id == "openai").then_some(&openai));
    assert!(output.contains("Resolved command: codex"));
    assert!(output.contains("Logged in: true"));
    assert!(output.contains("Auth method: chatgpt"));
    assert!(!output.contains("Executable path"));
}

#[test]
fn format_provider_diagnostics_reports_providers_without_diagnostic_data() {
    let output = format_provider_diagnostics(|_| None);
    assert!(output.contains("No diagnostic data (provider not yet validated)."));
}

#[test]
fn format_github_diagnostics_renders_the_probe_table_and_summary() {
    let identity = RepoIdentity {
        owner: "example".to_string(),
        repo: "ubume".to_string(),
        provider: RepoProvider::Github,
        remote_url: "https://github.com/example/ubume".to_string(),
    };
    let output = format_github_diagnostics(
        Some(&identity),
        &diagnostic_result(),
        &diagnostic("git", DiagnosticStatus::Pass, "git 2.43", None),
        &diagnostic(
            "git commit",
            DiagnosticStatus::Fail,
            "no user.name",
            Some("Configure git identity"),
        ),
        &diagnostic(
            "mcp connector",
            DiagnosticStatus::Partial,
            "not installed",
            None,
        ),
        "gh pr create",
    );
    let lines: Vec<&str> = output.lines().collect();
    assert_eq!(
        lines[0],
        "Path                | Status  | Evidence                      | Blocker"
    );
    assert!(lines[2].starts_with("gh --version        | PASS"));
    assert!(output.contains("Resolved repo: example/ubume"));
    assert!(output.contains("Recommended PR flow: gh pr create"));
    assert!(output.contains(
        "git commit          | FAIL    | no user.name                  | Configure git identity"
    ));
}

#[test]
fn format_github_diagnostics_truncates_long_evidence_to_keep_the_table_aligned() {
    let long = DiagnosticResult {
        evidence: "a".repeat(50),
        ..diagnostic_result()
    };
    let output = format_github_diagnostics(
        None,
        &long,
        &diagnostic_result(),
        &diagnostic_result(),
        &diagnostic_result(),
        "flow",
    );
    assert!(output.contains(&format!("{}| ", "a".repeat(30))));
    assert!(!output.contains(&"a".repeat(31)));
}

#[test]
fn format_github_diagnostics_reports_an_unknown_repo_when_none_resolved() {
    let output = format_github_diagnostics(
        None,
        &diagnostic_result(),
        &diagnostic_result(),
        &diagnostic_result(),
        &diagnostic_result(),
        "flow",
    );
    assert!(output.contains("Resolved repo: Unknown"));
}

#[test]
fn an_emoji_cut_by_the_evidence_column_shows_as_the_replacement_character() {
    let cut = DiagnosticResult {
        evidence: format!("{}😀tail", "a".repeat(29)),
        ..diagnostic_result()
    };
    let output = format_github_diagnostics(
        None,
        &cut,
        &diagnostic_result(),
        &diagnostic_result(),
        &diagnostic_result(),
        "flow",
    );
    assert!(output.contains(&format!("| {}\u{FFFD}| ", "a".repeat(29))));
}

#[test]
fn format_provider_route_diagnostics_leaves_the_line_unchanged_without_diagnostics() {
    assert_eq!(
        format_provider_route_diagnostics("Route status.", "google", None),
        "Route status."
    );
}

#[test]
fn format_provider_route_diagnostics_appends_google_route_details() {
    let diagnostics = record(&[
        ("executablePath", text("/usr/local/bin/gemini")),
        ("modelSource", text("registry")),
        ("discoveredModelCount", DiagnosticValue::Number(12.0)),
    ]);
    assert_eq!(
        format_provider_route_diagnostics("Route status.", "google", Some(&diagnostics)),
        [
            "Route status.",
            "    Resolved command: /usr/local/bin/gemini",
            "    Model source: registry",
            "    Discovered models: 12",
        ]
        .join("\n")
    );
}

#[test]
fn format_provider_route_diagnostics_appends_local_backend_details_with_fallbacks() {
    let diagnostics = record(&[("endpointCheckResult", text("ok"))]);
    assert_eq!(
        format_provider_route_diagnostics("Route status.", "local", Some(&diagnostics)),
        [
            "Route status.",
            "    Base URL: unknown",
            "    Selected model: none",
            "    Models: none",
            "    Endpoint check: ok",
        ]
        .join("\n")
    );
}

#[test]
fn format_provider_route_diagnostics_includes_the_local_error_when_present() {
    let diagnostics = record(&[
        ("endpointCheckResult", text("no-model")),
        ("errorMessage", text("No model is loaded")),
    ]);
    let output = format_provider_route_diagnostics("Route status.", "local", Some(&diagnostics));
    assert!(output.contains("Error: No model is loaded"));
}

#[test]
fn format_provider_route_diagnostics_appends_context_metadata_below_earlier_sections() {
    let diagnostics = record(&[
        ("endpointCheckResult", text("ok")),
        ("contextLength", DiagnosticValue::Number(128_000.0)),
        ("contextSource", text("known-registry")),
        ("contextConfidence", text("verified")),
        ("contextRawField", text("context_window")),
        ("contextError", DiagnosticValue::Null),
    ]);
    let output = format_provider_route_diagnostics("Route status.", "local", Some(&diagnostics));
    let lines: Vec<&str> = output.split('\n').collect();
    assert_eq!(lines[0], "Route status.");
    let endpoint = lines
        .iter()
        .position(|line| line.contains("Endpoint check"));
    let context = lines.iter().position(|line| line.contains("Context:"));
    assert!(endpoint < context);
    assert!(output.contains("Context: 128,000"));
    assert!(output.contains("Context source: known-registry"));
    assert!(output.contains("Context confidence: verified"));
    assert!(output.contains("Context field: context_window"));
    assert!(!output.contains("Context reason"));
}

#[test]
fn format_provider_route_diagnostics_reports_context_errors_and_unknown_lengths() {
    let diagnostics = record(&[
        ("contextSource", DiagnosticValue::Null),
        ("contextError", text("lookup failed")),
    ]);
    let output = format_provider_route_diagnostics("Route status.", "openai", Some(&diagnostics));
    assert!(output.contains("Context: Unknown"));
    assert!(output.contains("Context source: unknown"));
    assert!(output.contains("Context confidence: unknown"));
    assert!(output.contains("Context reason: lookup failed"));
}

#[test]
fn negative_zero_is_shown_as_the_reference_shows_it() {
    // `toLocaleString` keeps the sign of `-0`; `String` drops it.
    let context = record(&[
        ("contextLength", DiagnosticValue::Number(-0.0)),
        ("contextSource", text("x")),
    ]);
    assert_eq!(
        format_provider_route_diagnostics("L", "openai", Some(&context)),
        "L\n    Context: -0\n    Context source: x\n    Context confidence: unknown"
    );
    let google = record(&[
        ("discoveredModelCount", DiagnosticValue::Number(-0.0)),
        ("resolvedCommand", DiagnosticValue::Number(0.0)),
        ("executablePath", text("x")),
    ]);
    assert_eq!(
        format_provider_route_diagnostics("L", "google", Some(&google)),
        "L\n    Discovered models: 0"
    );
}
