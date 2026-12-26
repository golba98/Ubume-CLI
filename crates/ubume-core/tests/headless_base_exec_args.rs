//! Replays the `ubume exec` argument goldens dumped from the reference by
//! `parity/core/headless_base_exec_args.ts`, and ports the reference's own tests
//! (`src/headless/execArgs.test.ts`).

use serde::Deserialize;
use ubume_core::headless::exec_args::{HeadlessExecArgs, PromptPolicy, parse_headless_exec_args};
use ubume_json::{Value, json};
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
struct Case {
    argv: Vec<String>,
    result: String,
}

#[derive(Deserialize)]
struct Golden {
    cases: Vec<Case>,
}

/// The parse result as the reference's `JSON.stringify` writes it.
fn written(result: &Result<HeadlessExecArgs, String>) -> String {
    let value = match result {
        Ok(args) => json!({ "ok": true, "value": ubume_json::to_value(args).unwrap() }),
        Err(error) => json!({ "ok": false, "error": error }),
    };
    ubume_json::stringify(&value)
}

#[test]
fn parses_every_argument_vector_as_the_reference_does() {
    let golden: Golden = load_golden("core", "headless_base_exec_args.json");
    let mut report = Report::default();
    for case in &golden.cases {
        report.check(
            || format!("argv {:?}", case.argv),
            written(&parse_headless_exec_args(&case.argv)),
            case.result.clone(),
        );
    }
    report.finish("headless_base_exec_args");
}

fn ok(argv: &[&str]) -> HeadlessExecArgs {
    parse_headless_exec_args(argv).unwrap_or_else(|error| panic!("{argv:?}: {error}"))
}

fn err(argv: &[&str]) -> String {
    parse_headless_exec_args(argv).expect_err("a usage error")
}

#[test]
fn parses_ubume_exec_positional_prompt() {
    let parsed = ok(&["Print", "the", "directory"]);
    assert_eq!(parsed.prompt, "Print the directory");
    assert_eq!(parsed.prompt_policy, PromptPolicy::Raw);
    assert_eq!(
        parsed.launch_args.initial_prompt.as_deref(),
        Some("Print the directory")
    );
}

#[test]
fn parses_ubume_exec_prompt_value() {
    assert_eq!(
        ok(&["--prompt", "Print the directory"]).prompt,
        "Print the directory"
    );
}

#[test]
fn parses_ubume_exec_prompt_inline_value() {
    assert_eq!(
        ok(&["--prompt=Print the directory"]).prompt,
        "Print the directory"
    );
}

#[test]
fn rejects_missing_and_empty_prompts() {
    assert!(err(&[]).to_lowercase().contains("missing prompt"));
    assert!(err(&["--prompt", "   "]).contains("--prompt"));
}

#[test]
fn parses_ubume_exec_reasoning_value() {
    let parsed = ok(&["--reasoning", "medium", "Print files"]);
    assert_eq!(parsed.prompt, "Print files");
    assert_eq!(
        parsed.launch_args.config_overrides,
        ["model_reasoning_effort=\"medium\""]
    );
    assert_eq!(
        parsed.launch_args.passthrough_args,
        ["--reasoning", "medium"]
    );
}

#[test]
fn rejects_reasoning_values_that_are_not_plain_words() {
    assert_eq!(
        err(&["--reasoning=a b", "hi"]),
        "Invalid value for --reasoning: a b"
    );
    assert_eq!(
        err(&["--reasoning", "high\"\nmodel=\"x", "hi"]),
        "Invalid value for --reasoning: high\"\nmodel=\"x"
    );
    assert!(err(&["--reasoning=low;rm", "hi"]).starts_with("Invalid value for --reasoning:"));
    assert_eq!(
        ok(&["--reasoning", "x-high_2", "hi"])
            .launch_args
            .config_overrides,
        ["model_reasoning_effort=\"x-high_2\""]
    );
}

#[test]
fn parses_ubume_exec_reasoning_inline_value() {
    let parsed = ok(&["--reasoning=high", "Print files"]);
    assert_eq!(parsed.prompt, "Print files");
    assert_eq!(
        parsed.launch_args.config_overrides,
        ["model_reasoning_effort=\"high\""]
    );
    assert_eq!(parsed.launch_args.passthrough_args, ["--reasoning=high"]);
}

#[test]
fn parses_timing_and_prompt_policy_flags_without_forwarding_them_to_codex() {
    let parsed = ok(&[
        "--timing",
        "--ubume-prompt-policy",
        "wrapped",
        "Print files",
    ]);
    assert!(parsed.timing);
    assert_eq!(parsed.prompt_policy, PromptPolicy::Wrapped);
    assert_eq!(parsed.prompt, "Print files");
    assert!(parsed.launch_args.passthrough_args.is_empty());
}

#[test]
fn rejects_invalid_prompt_policy_values() {
    assert!(err(&["--ubume-prompt-policy", "verbose", "Prompt"]).contains("ubume-prompt-policy"));
}

#[test]
fn rejects_the_retired_codexa_prompt_policy_spelling() {
    for argv in [
        &["--codexa-prompt-policy", "wrapped", "Prompt"][..],
        &["--codexa-prompt-policy=wrapped", "Prompt"][..],
    ] {
        assert!(parse_headless_exec_args(argv).is_err());
    }
}

#[test]
fn parses_ubume_exec_model_and_reasoning_together() {
    let parsed = ok(&[
        "--model",
        "gpt-5.4-mini",
        "--reasoning",
        "medium",
        "Reply with exactly: UBUME_READY",
    ]);
    assert_eq!(parsed.prompt, "Reply with exactly: UBUME_READY");
    assert_eq!(
        parsed.launch_args.config_overrides,
        [
            "model=\"gpt-5.4-mini\"",
            "model_reasoning_effort=\"medium\""
        ]
    );
}

#[test]
fn preserves_profile_and_repeated_config_overrides() {
    let parsed = ok(&[
        "--benchmark-diagnostics",
        "--skip-git-repo-check",
        "--profile",
        "bench",
        "--model",
        "gpt-5.4-mini",
        "-c",
        "model_reasoning_effort=\"medium\"",
        "--config",
        "sandbox_mode=\"workspace-write\"",
        "--config=approval_policy=\"never\"",
        "Print",
        "files",
    ]);
    assert!(parsed.benchmark_diagnostics);
    assert!(parsed.timing);
    assert_eq!(parsed.prompt, "Print files");
    assert_eq!(parsed.launch_args.profile.as_deref(), Some("bench"));
    assert_eq!(
        parsed.launch_args.config_overrides,
        [
            "model=\"gpt-5.4-mini\"",
            "model_reasoning_effort=\"medium\"",
            "sandbox_mode=\"workspace-write\"",
            "approval_policy=\"never\"",
        ]
    );
    assert_eq!(
        parsed.launch_args.passthrough_args,
        [
            "--skip-git-repo-check",
            "--profile",
            "bench",
            "--model",
            "gpt-5.4-mini",
            "-c",
            "model_reasoning_effort=\"medium\"",
            "--config",
            "sandbox_mode=\"workspace-write\"",
            "--config=approval_policy=\"never\"",
        ]
    );
}

#[test]
fn missing_option_values_do_not_consume_following_flags() {
    for flag in ["--model", "-m", "--reasoning", "--profile", "--prompt"] {
        assert!(err(&[flag, "--json", "hello"]).contains("Missing value"));
    }
    assert!(parse_headless_exec_args(&["--prompt=--json"]).is_ok());
}

#[test]
fn parse_errors_keep_their_exact_wording() {
    let cases: &[(&[&str], &str)] = &[
        (
            &["--prompt"],
            "Missing value for --prompt. Use --prompt=VALUE for an option-like value.",
        ),
        (
            &["--prompt", "  "],
            "Missing value for --prompt. Use --prompt=VALUE for an option-like value.",
        ),
        (&["--prompt=  "], "Missing value for --prompt."),
        (
            &["--profile"],
            "Missing value for --profile. Use --profile=VALUE for an option-like value.",
        ),
        (&["--profile=", "hi"], "Missing value for --profile."),
        (&["--model= ", "hi"], "Missing value for --model."),
        (&["--reasoning=", "hi"], "Missing value for --reasoning."),
        (&["-c", "ab", "hi"], "Missing key=value payload for -c."),
        (
            &["--config", "=b", "hi"],
            "Missing key=value payload for --config.",
        ),
        (&["-c=ab", "hi"], "Missing key=value payload for -c."),
        (
            &["--config=a=", "hi"],
            "Missing key=value payload for --config.",
        ),
        (
            &["--ubume-prompt-policy", "bad", "hi"],
            "Missing or invalid value for --ubume-prompt-policy. Use raw or wrapped.",
        ),
        (
            &["--ubume-prompt-policy=bad", "hi"],
            "Invalid value for --ubume-prompt-policy. Use raw or wrapped.",
        ),
        (&["--resume"], "Missing value for --resume."),
        (&["--resume=", "hi"], "Missing value for --resume."),
        (&["--cwd", "--json"], "Missing value for --cwd."),
        (&["--file"], "Missing value for --file."),
        (&["--provider=  ", "hi"], "Missing value for --provider."),
        (&["--bogus"], "Unknown option for ubume exec: --bogus"),
        (
            &[],
            "Missing prompt. Use ubume exec \"prompt\" or ubume exec --prompt \"prompt\".",
        ),
        (
            &["a", "--prompt", "b"],
            "Provide a prompt either positionally or with --prompt, not both.",
        ),
        (
            &["--prompt", "p", "--stdin"],
            "--stdin cannot be combined with another prompt source.",
        ),
        (
            &["--resume", "chat_1", "--no-save", "hi"],
            "--no-save cannot be combined with --resume.",
        ),
    ];
    for (argv, error) in cases {
        assert_eq!(
            parse_headless_exec_args(argv),
            Err(error.to_string()),
            "{}",
            argv.join(" ")
        );
    }
}

#[test]
fn passthrough_args_keep_the_spelling_the_caller_used() {
    let separate = ok(&["--profile", "p", "-m", "m", "--reasoning", "high", "hi"]);
    let inline = ok(&[
        "--profile=p",
        "--model=m",
        "--reasoning=high",
        "-c=a=b",
        "hi",
    ]);
    assert_eq!(
        separate.launch_args.passthrough_args,
        ["--profile", "p", "-m", "m", "--reasoning", "high"]
    );
    assert_eq!(
        inline.launch_args.passthrough_args,
        ["--profile=p", "--model=m", "--reasoning=high", "-c=a=b"]
    );
    assert_eq!(
        inline.launch_args.config_overrides,
        ["model=\"m\"", "model_reasoning_effort=\"high\"", "a=b"]
    );
    assert_eq!(inline.launch_args.model_override.as_deref(), Some("m"));
    assert_eq!(inline.launch_args.initial_prompt.as_deref(), Some("hi"));
}

#[test]
fn ordering_terminator_repeated_files_help_and_stdin_edge_cases() {
    let terminated = ok(&["--json", "--", "--json", " x "]);
    assert!(terminated.json);
    assert_eq!(terminated.prompt, "--json x");

    let files = ok(&["--file=a", "--file", "b", "hi", "--provider", "local"]);
    assert_eq!(files.files, ["a", "b"]);
    assert_eq!(files.provider_id.as_deref(), Some("local"));

    let help = ok(&["--help"]);
    assert!(help.help);
    assert_eq!(help.prompt, "");
    assert_eq!(help.launch_args.initial_prompt, None);

    let stdin = ok(&["--stdin", "--no-save"]);
    assert!(stdin.stdin);
    assert!(stdin.no_save);
    assert_eq!(stdin.prompt, "");

    // -c reads the next argument even when it looks like an option.
    let option_like = ok(&["-c", "--x=y", "hi"]);
    assert_eq!(option_like.launch_args.config_overrides, ["--x=y"]);
}

#[test]
fn absent_options_are_left_out_of_the_written_form() {
    let value = ubume_json::to_value(&ok(&["hi"])).unwrap();
    let Value::Object(object) = value else {
        panic!("an object")
    };
    assert!(!object.contains_key("resumeId"));
    assert!(!object.contains_key("providerId"));
    assert!(!object.contains_key("cwd"));
}
