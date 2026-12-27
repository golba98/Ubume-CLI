//! Replays `parity/core/config_layers_launch_args.ts` and ports the cases of
//! `src/config/launchArgs.test.ts`.

use serde::Deserialize;
use ubume_core::config::launch_args::{LaunchArgs, parse_launch_args};
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
struct Case {
    argv: Vec<String>,
    ok: bool,
    value: Option<String>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct Golden {
    cases: Vec<Case>,
}

#[test]
fn launch_arguments_parse_as_in_the_reference() {
    let golden: Golden = load_golden("core", "config_layers_launch_args.json");
    let mut report = Report::default();
    for case in &golden.cases {
        let got = parse_launch_args(&case.argv);
        let what = || format!("argv {:?}", case.argv);
        report.check(what, got.is_ok(), case.ok);
        match got {
            Ok(value) => report.check(
                || format!("value of {:?}", case.argv),
                Some(ubume_json::to_string(&value).unwrap()),
                case.value.clone(),
            ),
            Err(error) => report.check(
                || format!("error of {:?}", case.argv),
                Some(error),
                case.error.clone(),
            ),
        }
    }
    report.finish("launch arguments");
}

fn parse(argv: &[&str]) -> Result<LaunchArgs, String> {
    parse_launch_args(argv)
}

#[test]
fn parses_profile_and_repeated_config_overrides() {
    let parsed = parse(&[
        "--profile",
        "review",
        "--config",
        "model=\"gpt-5.4\"",
        "-c",
        "ubume.mode=\"suggest\"",
    ])
    .unwrap();
    assert!(!parsed.help);
    assert!(!parsed.version);
    assert_eq!(parsed.initial_prompt, None);
    assert_eq!(parsed.profile.as_deref(), Some("review"));
    assert_eq!(
        parsed.config_overrides,
        ["model=\"gpt-5.4\"", "ubume.mode=\"suggest\""]
    );
    assert_eq!(
        parsed.passthrough_args,
        [
            "--profile",
            "review",
            "--config",
            "model=\"gpt-5.4\"",
            "-c",
            "ubume.mode=\"suggest\""
        ]
    );
}

#[test]
fn rejects_missing_profile_values() {
    let error = parse(&["--profile"]).unwrap_err();
    assert!(error.to_lowercase().contains("--profile"));
}

#[test]
fn rejects_malformed_config_payloads() {
    let error = parse(&["--config", "model"]).unwrap_err();
    assert!(error.to_lowercase().contains("key=value"));
}

#[test]
fn parses_inline_profile_and_config_assignments() {
    let parsed = parse(&[
        "--profile=review",
        "--config=model=\"gpt-5.4-mini\"",
        "-c=ubume.mode=\"auto-edit\"",
    ])
    .unwrap();
    assert_eq!(parsed.profile.as_deref(), Some("review"));
    assert_eq!(
        parsed.config_overrides,
        ["model=\"gpt-5.4-mini\"", "ubume.mode=\"auto-edit\""]
    );
    assert_eq!(
        parsed.passthrough_args,
        [
            "--profile=review",
            "--config=model=\"gpt-5.4-mini\"",
            "-c=ubume.mode=\"auto-edit\""
        ]
    );
}

#[test]
fn parses_model_flags_as_runtime_config_overrides() {
    let parsed = parse(&[
        "--model",
        "gpt-5.3-codex",
        "-m",
        "gpt-5.4-mini",
        "Say",
        "READY",
        "only.",
    ])
    .unwrap();
    assert_eq!(parsed.initial_prompt.as_deref(), Some("Say READY only."));
    assert_eq!(
        parsed.config_overrides,
        ["model=\"gpt-5.3-codex\"", "model=\"gpt-5.4-mini\""]
    );
    assert_eq!(
        parsed.passthrough_args,
        ["--model", "gpt-5.3-codex", "-m", "gpt-5.4-mini"]
    );
    // The last model flag wins, in the same order as the layered configuration.
    assert_eq!(parsed.model_override.as_deref(), Some("gpt-5.4-mini"));
}

#[test]
fn parses_inline_model_flag_assignment() {
    let parsed = parse(&["--model=gpt-5.5", "compare", "this"]).unwrap();
    assert_eq!(parsed.initial_prompt.as_deref(), Some("compare this"));
    assert_eq!(parsed.config_overrides, ["model=\"gpt-5.5\""]);
    assert_eq!(parsed.passthrough_args, ["--model=gpt-5.5"]);
    assert_eq!(parsed.model_override.as_deref(), Some("gpt-5.5"));

    let short = parse(&["-m=gpt-5.4", "task"]).unwrap();
    assert_eq!(short.initial_prompt.as_deref(), Some("task"));
    assert_eq!(short.config_overrides, ["model=\"gpt-5.4\""]);
    assert_eq!(short.passthrough_args, ["-m=gpt-5.4"]);
    assert_eq!(short.model_override.as_deref(), Some("gpt-5.4"));
}

#[test]
fn model_override_is_none_when_no_model_flag_is_given() {
    let parsed = parse(&["--profile", "review", "some", "prompt"]).unwrap();
    assert_eq!(parsed.model_override, None);
}

#[test]
fn rejects_missing_model_flag_values() {
    assert!(parse(&["--model"]).unwrap_err().contains("--model"));
    assert!(parse(&["-m"]).unwrap_err().contains("-m"));
    assert!(parse(&["-m="]).unwrap_err().contains("-m"));
}

#[test]
fn parses_help_and_version_flags_without_passthrough() {
    let parsed = parse(&["--help", "-v"]).unwrap();
    assert!(parsed.help);
    assert!(parsed.version);
    assert_eq!(parsed.initial_prompt, None);
    assert!(parsed.passthrough_args.is_empty());
}

#[test]
fn parses_positional_arguments_as_an_initial_prompt() {
    let parsed = parse(&["--profile", "review", "explain", "this", "repo"]).unwrap();
    assert_eq!(parsed.profile.as_deref(), Some("review"));
    assert_eq!(parsed.initial_prompt.as_deref(), Some("explain this repo"));
    assert_eq!(parsed.passthrough_args, ["--profile", "review"]);
}

#[test]
fn parses_arguments_after_the_delimiter_as_an_initial_prompt() {
    let parsed = parse(&["--", "--help", "as", "text"]).unwrap();
    assert!(!parsed.help);
    assert_eq!(parsed.initial_prompt.as_deref(), Some("--help as text"));
    assert!(parsed.passthrough_args.is_empty());
}

#[test]
fn no_clear_sets_no_clear() {
    assert!(parse(&["--no-clear"]).unwrap().no_clear);
}

#[test]
fn no_clear_defaults_to_false() {
    assert!(!parse(&["--profile", "review"]).unwrap().no_clear);
}

#[test]
fn no_clear_does_not_consume_the_next_argument() {
    let parsed = parse(&["--no-clear", "my prompt here"]).unwrap();
    assert!(parsed.no_clear);
    assert_eq!(parsed.initial_prompt.as_deref(), Some("my prompt here"));
}

#[test]
fn no_clear_combines_with_other_flags() {
    let parsed = parse(&["--no-clear", "--profile", "fast", "do something"]).unwrap();
    assert!(parsed.no_clear);
    assert_eq!(parsed.profile.as_deref(), Some("fast"));
    assert_eq!(parsed.initial_prompt.as_deref(), Some("do something"));
}

#[test]
fn resume_and_import_targets_are_exclusive_and_never_replay() {
    for argv in [
        &["--resume", "chat_abc"][..],
        &["--import-session=vibe:native_1"][..],
    ] {
        let parsed = parse(argv).unwrap();
        assert_eq!(parsed.initial_prompt, None);
        assert!(parsed.passthrough_args.is_empty());
    }
    assert!(parse(&["--resume", "chat_abc", "--import-session", "codex:native"]).is_err());
    assert!(parse(&["--resume=../escape"]).is_err());
    assert!(parse(&["--import-session=gemini:native"]).is_err());
    assert!(parse(&["--resume", "chat_abc", "execute this"]).is_err());
}

#[test]
fn interactive_provider_flag_cannot_become_a_prompt() {
    let error = parse(&["--provider", "google", "--model", "gemini-3.8-flash-low"]).unwrap_err();
    assert!(error.contains("ubume exec"));
}

#[test]
fn handles_empty_argv_and_whitespace_only_flags() {
    let empty = parse(&[]).unwrap();
    assert!(!empty.help);
    assert_eq!(empty.initial_prompt, None);
    assert!(empty.config_overrides.is_empty());
    assert!(parse(&["--profile", "   "]).is_err());
    assert!(parse(&["--model", "   "]).is_err());
    assert!(parse(&["--config", "=value"]).is_err());
    assert!(parse(&["--config", "key="]).is_err());
}

#[test]
fn an_override_is_about_the_whole_key_before_its_equals_sign() {
    for (item, key, sets) in [
        ("model=x", "model", true),
        ("model \u{a0}= x", "model", true),
        (
            "model_reasoning_effort=high",
            "model_reasoning_effort",
            true,
        ),
        ("model_reasoning_effort=high", "model", false),
        ("xmodel=1", "model", false),
    ] {
        let parsed = parse(&["-c", item]).unwrap();
        assert_eq!(parsed.overrides(key), sets, "{item} {key}");
    }
    assert!(!parse(&[]).unwrap().overrides("model"));
}
