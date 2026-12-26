//! Replays the redaction goldens dumped from the reference by
//! `parity/core/headless_base_redact.ts`, ports the reference's tests
//! (`src/headless/redact.test.ts`) and checks, over many generated cases, that no secret
//! value given to redaction survives in its output.

use serde::Deserialize;
use ubume_core::headless::redact::{Redactor, provider_secrets, redact, redact_text};
use ubume_core::provider_launcher::types::ProviderWorkspaceConfig;
use ubume_core::{Env, Platform};
use ubume_json::{Value, json};
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
struct TextCase {
    env: Vec<(String, String)>,
    extra: Vec<String>,
    text: String,
    output: String,
}

#[derive(Deserialize)]
struct ValueCase {
    env: Vec<(String, String)>,
    extra: Vec<String>,
    value: String,
    output: String,
}

#[derive(Deserialize)]
struct ProviderCase {
    config: String,
    secrets: Vec<String>,
}

#[derive(Deserialize)]
struct Golden {
    texts: Vec<TextCase>,
    values: Vec<ValueCase>,
    providers: Vec<ProviderCase>,
}

fn env(pairs: &[(String, String)]) -> Env {
    Env::from_pairs(Platform::Linux, pairs.iter().cloned())
}

#[test]
fn redacts_as_the_reference_does() {
    let golden: Golden = load_golden("core", "headless_base_redact.json");
    let mut report = Report::default();
    for case in &golden.texts {
        report.check(
            || {
                format!(
                    "text {:?} with {:?} and {:?}",
                    case.text, case.env, case.extra
                )
            },
            redact_text(&case.text, &case.extra, &env(&case.env)),
            case.output.clone(),
        );
    }
    for case in &golden.values {
        let value = ubume_json::parse(&case.value).unwrap();
        report.check(
            || {
                format!(
                    "value {} with {:?} and {:?}",
                    case.value, case.env, case.extra
                )
            },
            ubume_json::stringify(&redact(&value, &case.extra, &env(&case.env))),
            case.output.clone(),
        );
    }
    for case in &golden.providers {
        let config: ProviderWorkspaceConfig = ubume_json::from_str(&case.config).unwrap();
        report.check(
            || format!("provider secrets of {}", case.config),
            provider_secrets(&config),
            case.secrets.clone(),
        );
    }
    report.finish("headless_base_redact");
}

const NONE: [&str; 0] = [];

#[test]
fn redacts_secret_looking_field_names_at_any_depth_without_mutating_the_input() {
    let input = json!({
        "nested": [{ "authorization": "Bearer abc", "refresh_token": "r", "token": "t", "name": "kept" }],
        "tokens": 5,
    });
    let before = input.clone();
    let output = redact(&input, &NONE, &Env::new(Platform::Linux));
    assert_eq!(
        ubume_json::stringify(&output),
        ubume_json::stringify(&json!({
            "nested": [{
                "authorization": "[redacted]",
                "refresh_token": "[redacted]",
                "token": "[redacted]",
                "name": "kept",
            }],
            "tokens": 5,
        }))
    );
    assert_eq!(input, before);
}

#[test]
fn redacts_values_of_secret_named_environment_variables_ignoring_very_short_ones() {
    let env = Env::from_pairs(
        Platform::Linux,
        [
            ("UBUME_TEST_API_KEY", "sk-live-value"),
            ("UBUME_TEST_TOKEN", "abc"),
        ],
    );
    assert_eq!(
        redact_text("key sk-live-value and abc", &NONE, &env),
        "key [redacted] and abc"
    );
}

#[test]
fn masks_url_credentials_and_secret_query_parameters_and_strips_terminal_escapes() {
    let env = Env::new(Platform::Linux);
    assert_eq!(
        redact_text(
            "\x1b[31mhttp://u:p@host/x?api_key=1&other=2\x1b[0m",
            &NONE,
            &env
        ),
        "http://[redacted]@host/x?api_key=[redacted]&other=2"
    );
    assert_eq!(redact(&json!(42), &NONE, &env), json!(42));
    assert_eq!(redact(&Value::Null, &NONE, &env), Value::Null);
}

#[test]
fn provider_secrets_collects_configured_api_keys_only() {
    let config: ProviderWorkspaceConfig = ubume_json::from_str(
        r#"{"providers":{"local":{"apiKey":"local-key"},"mistral":{},"anthropic":{"apiKey":""}}}"#,
    )
    .unwrap();
    assert_eq!(provider_secrets(&config), ["local-key"]);
    assert!(provider_secrets(&ProviderWorkspaceConfig::default()).is_empty());
}

#[test]
fn provider_secrets_includes_private_keys_for_both_saved_local_backends() {
    let config: ProviderWorkspaceConfig = ubume_json::from_str(
        r#"{"providers":{"local":{"backends":{"lm-studio":{"apiKey":"lm-private"},"unsloth":{"apiKey":"unsloth-private"}}}}}"#,
    )
    .unwrap();
    assert_eq!(provider_secrets(&config), ["lm-private", "unsloth-private"]);
}

/// A small seeded generator, so the property cases are the same on every run.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

/// Characters a secret is made of. None of them appears in `[redacted]` and none is changed by
/// terminal sanitizing, so a replacement can neither create nor hide an occurrence.
const SECRET_CHARS: &[&str] = &[
    "A", "B", "K", "Z", "0", "7", "9", "-", "_", ".", ":", "/", "@", "+", "😀", "é", "宽",
    "\u{A0}", "?", "&", "=",
];
/// Everything else the surrounding text is made of, hostile pieces included.
const FILLER: &[&str] = &[
    " ",
    "\n",
    "\r\n",
    "\t",
    "x",
    "red",
    "acted",
    "[",
    "]",
    "http://",
    "https://u:p@",
    "?token=",
    "&api_key=",
    "\x1b[31m",
    "\x1b]0;t\x07",
    "\u{2028}",
    "\u{FEFF}",
    "😀",
    "",
];

fn secret(random: &mut Random) -> String {
    let length = 4 + random.below(12);
    (0..length).map(|_| *random.pick(SECRET_CHARS)).collect()
}

#[test]
fn no_given_secret_survives_in_text() {
    let mut random = Random(0x5ec2_e7a1_2026_1209);
    for case in 0..3000 {
        let env_secrets: Vec<String> = (0..random.below(3)).map(|_| secret(&mut random)).collect();
        let extra: Vec<String> = (0..random.below(3)).map(|_| secret(&mut random)).collect();
        let env = Env::from_pairs(
            Platform::Linux,
            env_secrets
                .iter()
                .enumerate()
                .map(|(index, value)| (format!("PROP_{index}_TOKEN"), value.clone())),
        );
        let all: Vec<&String> = env_secrets.iter().chain(&extra).collect();
        let mut text = String::new();
        for _ in 0..random.below(16) {
            if !all.is_empty() && random.below(3) == 0 {
                text.push_str(random.pick(&all));
            } else {
                text.push_str(random.pick(FILLER));
            }
        }
        let output = redact_text(&text, &extra, &env);
        for secret in &all {
            assert!(
                !output.contains(secret.as_str()),
                "case {case}: {secret:?} survived in {output:?} (from {text:?})"
            );
        }
    }
}

#[test]
fn no_given_secret_survives_in_values() {
    let mut random = Random(0x0b1e_c7ed_2026_1209);
    for case in 0..1000 {
        let extra: Vec<String> = (0..1 + random.below(3))
            .map(|_| secret(&mut random))
            .collect();
        let redactor = Redactor::new(&extra, &Env::new(Platform::Linux));
        let mut object = ubume_json::Object::new();
        for index in 0..random.below(6) {
            let mut text = String::new();
            for _ in 0..random.below(6) {
                if random.below(2) == 0 {
                    text.push_str(random.pick(&extra));
                } else {
                    text.push_str(random.pick(FILLER));
                }
            }
            let key = random.pick(&["name", "detail", "apiKey", "token", "url", "1"]);
            object.insert(
                format!("{key}{index}"),
                json!([text.clone(), { "inner": text }]),
            );
        }
        let output = ubume_json::stringify(&redactor.value(&Value::Object(object)));
        for secret in &extra {
            let written = ubume_json::stringify(&Value::String(secret.clone()));
            let inner = &written[1..written.len() - 1];
            assert!(
                !output.contains(inner),
                "case {case}: {secret:?} survived in {output}"
            );
        }
    }
}

#[test]
fn every_kind_of_secret_is_masked_at_every_position() {
    let env = Env::from_pairs(Platform::Linux, [("SERVICE_PASSWORD", "hunter2-pass")]);
    let extra = ["extra-secret-value"];
    let pieces = [
        "hunter2-pass",
        "extra-secret-value",
        "http://user:pw@host",
        "?token=abc123",
    ];
    let surroundings = ["", " ", "x", "\n", "😀", "/", "@"];
    for piece in pieces {
        for before in surroundings {
            for after in surroundings {
                let text = format!("{before}{piece}{after}");
                let output = redact_text(&text, &extra, &env);
                assert!(output.contains("[redacted]"), "{text:?} -> {output:?}");
                for hidden in ["hunter2-pass", "extra-secret-value", "user:pw", "abc123"] {
                    assert!(!output.contains(hidden), "{text:?} -> {output:?}");
                }
            }
        }
    }
}

/// Longer secrets are hidden first, so a secret that is the start of another cannot leave
/// the rest of the longer one showing, whatever order the secrets were given in.
#[test]
fn longer_secrets_are_hidden_first() {
    assert_eq!(
        redact_text(
            "prefix-only and prefix-only-longer-suffix",
            &["prefix-only", "prefix-only-longer-suffix"],
            &Env::new(Platform::Linux)
        ),
        "[redacted] and [redacted]"
    );
    for (first, second) in [("B_TOKEN", "A_TOKEN"), ("A_TOKEN", "B_TOKEN")] {
        let env = Env::from_pairs(Platform::Linux, [(first, "abcd"), (second, "abcdefgh")]);
        assert_eq!(redact_text("abcdefgh", &NONE, &env), "[redacted]");
    }
    assert_eq!(
        redact_text(
            "abcdefgh",
            &["abcd"],
            &Env::from_pairs(Platform::Linux, [("A_TOKEN", "abcdefgh")])
        ),
        "[redacted]"
    );
}

#[test]
fn redacts_bearer_headers_pem_blocks_and_api_key_prefixes() {
    let env = Env::new(Platform::Linux);
    assert_eq!(
        redact_text(
            "Authorization: Bearer abcdef123456\n-----BEGIN PRIVATE KEY-----\nSECRET\n-----END PRIVATE KEY-----",
            &NONE,
            &env
        ),
        "Authorization: Bearer [redacted]\n[redacted]"
    );
    assert_eq!(
        redact_text("token sk-ant-abcdefghijklmnop", &NONE, &env),
        "token [redacted]"
    );
    for key in [
        "ghp_0123456789abcdefABCD",
        "github_pat_0123456789abcdefghijk",
        "AIzaSyA0123456789abcdefghij",
        "AKIAABCDEFGHIJKLMNOP",
        "xoxb-0123456789-abc",
    ] {
        assert_eq!(
            redact_text(&format!("use {key} now"), &NONE, &env),
            "use [redacted] now",
            "{key}"
        );
    }
    // `Basic` and `Token` credentials are masked too, whatever the case.
    assert_eq!(
        redact_text("basic   dXNlcjpwYXNz and TOKEN abc", &NONE, &env),
        "basic   [redacted] and TOKEN abc"
    );
    // A short or unterminated block shows nothing it should hide.
    assert_eq!(
        redact_text("-----BEGIN RSA PRIVATE KEY-----\nabc", &NONE, &env),
        "-----BEGIN RSA PRIVATE KEY-----\nabc"
    );
}

#[test]
fn masks_credentials_in_any_url_scheme_but_keeps_the_ssh_git_user() {
    let env = Env::new(Platform::Linux);
    for (input, expected) in [
        ("postgres://u:p@host/db", "postgres://[redacted]@host/db"),
        (
            "https://token@github.com/a/b",
            "https://[redacted]@github.com/a/b",
        ),
        ("ssh://git@github.com/a/b", "ssh://git@github.com/a/b"),
        (
            "GIT+SSH://git@github.com/a/b",
            "GIT+SSH://git@github.com/a/b",
        ),
        ("ssh://deploy@host/a", "ssh://[redacted]@host/a"),
        ("git://git@host/a", "git://[redacted]@host/a"),
        ("ssh://gitx@host/a", "ssh://[redacted]@host/a"),
    ] {
        assert_eq!(redact_text(input, &NONE, &env), expected, "{input}");
    }
}

#[test]
fn masks_more_query_parameters() {
    let env = Env::new(Platform::Linux);
    assert_eq!(
        redact_text(
            "https://h/p?key=1&sig=2&Signature=3&access_token=4&refresh_token=5&auth=6&x-amz-credential=7&x-amz-signature=8&keep=9#frag",
            &NONE,
            &env
        ),
        "https://h/p?key=[redacted]&sig=[redacted]&Signature=[redacted]&access_token=[redacted]&refresh_token=[redacted]&auth=[redacted]&x-amz-credential=[redacted]&x-amz-signature=[redacted]&keep=9#frag"
    );
    assert_eq!(
        redact_text("?token=abc#frag", &NONE, &env),
        "?token=[redacted]#frag"
    );
}

#[test]
fn redacts_more_secret_field_names() {
    let input = json!({
        "set-cookie": "a", "bearerToken": "b", "id_token": "c", "idToken": "d",
        "private_key": "e", "privateKey": "f", "client-secret": "g", "kept": "h",
    });
    assert_eq!(
        ubume_json::stringify(&redact(&input, &NONE, &Env::new(Platform::Linux))),
        r#"{"set-cookie":"[redacted]","bearerToken":"[redacted]","id_token":"[redacted]","idToken":"[redacted]","private_key":"[redacted]","privateKey":"[redacted]","client-secret":"[redacted]","kept":"h"}"#
    );
}

#[test]
fn provider_secrets_include_secret_named_strings_of_legacy_provider_data() {
    let config: ProviderWorkspaceConfig = ubume_json::from_str(
        r#"{"providers":{"local":{"apiKey":"local-key"}},"legacyProviderData":{"oldGoogle":{"apiKey":"legacy-secret-123"},"list":[{"token":"abcd"},{"token":"abc"}],"name":"visible-name","nested":{"deeper":{"password":["pw-one","pw-two",5]}}}}"#,
    )
    .unwrap();
    assert_eq!(
        provider_secrets(&config),
        ["local-key", "legacy-secret-123", "abcd", "pw-one", "pw-two"]
    );
    let duplicated: ProviderWorkspaceConfig = ubume_json::from_str(
        r#"{"providers":{"local":{"apiKey":"same-key"}},"legacyProviderData":{"a":{"apiKey":"same-key"}}}"#,
    )
    .unwrap();
    assert_eq!(provider_secrets(&duplicated), ["same-key"]);
}

/// Redaction runs in time linear in the input, on hostile input too.
#[test]
fn very_long_hostile_input_is_redacted_in_linear_time() {
    let env = Env::new(Platform::Linux);
    let started = std::time::Instant::now();
    let inputs = [
        "a".repeat(2_000_000),
        "Bearer ".repeat(200_000),
        "sk-".repeat(300_000),
        format!("{}@", "x".repeat(2_000_000)),
        format!("-----BEGIN PRIVATE KEY-----{}", "-".repeat(2_000_000)),
        "http://".repeat(200_000),
        "?token=".repeat(200_000),
        format!("sk-{}-", "a".repeat(2_000_000)),
    ];
    for input in &inputs {
        let _ = redact_text(input, &["needle-secret"], &env);
    }
    assert!(started.elapsed() < std::time::Duration::from_secs(20));
}
