//! Checks the shared provider, workspace and usage data types against hand-written samples
//! spelled as the reference declares them: each sample must be read, and written back with
//! the same keys, the same values and the same key order. Every sample named "full" uses every
//! field of its type; the others cover the absent and `null` states.

use serde::Serialize;
use serde::de::DeserializeOwned;
use ubume_core::codex::codex_capabilities::*;
use ubume_core::computer_use::types::*;
use ubume_core::external_sessions::types::*;
use ubume_core::models::codex_model_capabilities::*;
use ubume_core::provider_launcher::types::*;
use ubume_core::provider_runtime::capability_profile::*;
use ubume_core::provider_runtime::codexa_native_config::*;
use ubume_core::provider_runtime::context_metadata::*;
use ubume_core::provider_runtime::execution::*;
use ubume_core::provider_runtime::failures::*;
use ubume_core::provider_runtime::types::*;
use ubume_core::providers::types::*;
use ubume_core::session::plan_flow::*;
use ubume_core::session::prompt_queue::QueuedPrompt;
use ubume_core::session::workbench::{FileAttachment, WorkbenchSnapshot};
use ubume_core::usage::types::*;
use ubume_core::workspace::checkpoints::*;
use ubume_core::workspace::conversation_store::*;
use ubume_core::workspace::project_instructions::*;
use ubume_json::{Tri, Value};
use ubume_testkit::Report;

/// The value as text with keys sorted and numbers written as JavaScript writes them, so that
/// `1` and `1.0` compare equal and key order does not matter.
fn canonical(value: &Value) -> String {
    fn sorted(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let mut entries: Vec<_> = map.iter().collect();
                entries.sort_by(|left, right| left.0.cmp(right.0));
                Value::Object(
                    entries
                        .into_iter()
                        .map(|(key, value)| (key.clone(), sorted(value)))
                        .collect(),
                )
            }
            Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
            other => other.clone(),
        }
    }
    ubume_json::stringify(&sorted(value))
}

fn parse(what: &str, text: &str) -> Value {
    ubume_json::parse(text)
        .unwrap_or_else(|error| panic!("{what}: the sample is not JSON: {error}"))
}

/// Reads `text` as `T` and writes it back. The two must be equal as JSON values, and the
/// fields must come out in the order the sample has them, which is the declared order.
fn round_trip<T: DeserializeOwned + Serialize>(report: &mut Report, what: &str, text: &str) {
    let value = parse(what, text);
    match serde_json::from_value::<T>(value.clone()) {
        Ok(typed) => {
            let written = ubume_json::to_value(&typed).expect("the model serializes");
            report.check(
                || format!("{what}: {value}"),
                canonical(&written),
                canonical(&value),
            );
            report.check(
                || format!("{what}: key order"),
                ubume_json::to_string(&typed).expect("the model serializes"),
                ubume_json::stringify(&value),
            );
        }
        Err(error) => report.check(
            || format!("{what} is readable ({error}): {value}"),
            false,
            true,
        ),
    }
}

/// Reads `text` as `T` for a closer look at what it became.
fn read<T: DeserializeOwned>(what: &str, text: &str) -> T {
    serde_json::from_value(parse(what, text))
        .unwrap_or_else(|error| panic!("{what} is readable: {error}"))
}

/// `text` must not be accepted as a `T`.
fn rejected<T: DeserializeOwned>(report: &mut Report, what: &str, text: &str) {
    let value = parse(what, text);
    report.check(
        || format!("{what} is refused: {value}"),
        serde_json::from_value::<T>(value.clone()).is_err(),
        true,
    );
}

/// Replaces each `<<NAME>>` in a sample with the JSON text it stands for.
fn fill(template: &str, parts: &[(&str, &str)]) -> String {
    let mut text = template.to_string();
    for (name, json) in parts {
        let marker = format!("<<{name}>>");
        assert!(text.contains(&marker), "{marker} is not in {template}");
        text = text.replace(&marker, json);
    }
    assert!(!text.contains("<<"), "an unfilled marker is left in {text}");
    text
}

/// The ids of a string enum must be the literal list of the reference's union, in order, and
/// each must be written and read as that plain string.
macro_rules! ids {
    ($report:expr, $enum:ty, [$($id:literal),+ $(,)?]) => {{
        let ids: Vec<&str> = <$enum>::ALL.iter().map(|value| value.id()).collect();
        $report.check(|| format!("{} ids", stringify!($enum)), ids, vec![$($id),+]);
        for value in <$enum>::ALL {
            let written = ubume_json::to_value(value).expect("an id serializes");
            $report.check(
                || format!("{} writes {}", stringify!($enum), value.id()),
                written.clone(),
                Value::String(value.id().to_string()),
            );
            $report.check(
                || format!("{} reads {}", stringify!($enum), value.id()),
                serde_json::from_value::<$enum>(written).ok(),
                Some(*value),
            );
        }
        $report.check(
            || format!("{} refuses an unknown id", stringify!($enum)),
            serde_json::from_value::<$enum>(Value::String("no-such-id".into())).is_err(),
            true,
        );
    }};
}

const HASH_A: &str = r#""9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08""#;
const HASH_B: &str = r#""60303ae22b998861bce3b28f33eec1be758a213c86c93c076dbe9f558c11c752""#;
const ISO: &str = r#""2026-01-02T03:04:05.000Z""#;

const ROUTE_FULL: &str = r#"{"providerId":"local","modelId":"qwen3-coder","backendKind":"local-openai-compatible","reasoning":"high","localBackend":"lm-studio"}"#;
const ROUTE_MIN: &str =
    r#"{"providerId":"openai","modelId":"gpt-5.4","backendKind":"codex-cli-auth"}"#;

const MODEL_OVERRIDE_FULL: &str = r#"{"reasoningPreference":"high","contextLength":131072,"maxOutputTokens":8192,"supportsStreaming":true,"supportsToolCalls":false,"supportsSystemPrompt":true,"supportsVision":false,"supportsReasoningEffort":true}"#;

const CODEXA_GENERATION_FULL: &str = r#"{"preset":"custom","max_new_tokens":256,"do_sample":true,"temperature":0.7,"top_p":0.9,"top_k":40,"repetition_penalty":1.1,"seed":42}"#;
const CODEXA_GENERATION_NULL: &str = r#"{"preset":"evaluation","max_new_tokens":128,"do_sample":false,"temperature":0.7,"top_p":0.9,"top_k":null,"repetition_penalty":1,"seed":0}"#;

const LEVELS: &str = r#"[{"id":"low","label":"Low","description":null},{"id":"high","label":"High","description":"Thinks for longer."}]"#;

const DIAGNOSTICS: &str =
    r#"{"command":"vibe","exitCode":0,"elapsedMs":12.5,"authenticated":true,"version":null}"#;

const CAPABILITY_PROFILE_FULL: &str = r#"{"providerId":"local","modelId":"deepseek-coder","family":"deepseek","maxOutputTokens":8192,"supportsStreaming":true,"supportsToolCalls":true,"supportsSystemPrompt":false,"supportsVision":false,"source":"detected-family","confidence":"detected","raw":{"id":"deepseek-coder","max_tokens":8192,"tags":["code",null]},"error":"The metadata endpoint timed out."}"#;
const CAPABILITY_PROFILE_MIN: &str = r#"{"providerId":"openai","modelId":"gpt-5.4","family":null,"maxOutputTokens":null,"supportsStreaming":null,"supportsToolCalls":null,"supportsSystemPrompt":null,"supportsVision":null,"source":"unknown","confidence":"unknown"}"#;

const FAILURE_FULL: &str = r#"{"kind":"timeout","message":"The task ran out of time.","retryable":true,"retryAfterMs":1500,"elapsedMs":600000,"timeoutPhase":"task"}"#;
const FAILURE_MIN: &str =
    r#"{"kind":"model-unavailable","message":"No such model.","retryable":false}"#;

const RUNTIME: &str = r#"{"provider":"codex-subprocess","model":"gpt-5.4","mode":"full-auto","planMode":false,"antigravityCommandPath":"/usr/local/bin/agy","codexCommandPath":"/usr/local/bin/codex","reasoningLevel":"high","policy":{"approvalPolicy":"on-request","sandboxMode":"workspace-write","networkAccess":false,"writableRoots":["/tmp/out"],"serviceTier":"flex","personality":"none","allowExternalFileImport":true,"attachmentDir":"attachments"}}"#;

const GENERATION_METADATA_FULL: &str = r#"{"providerId":"codexa-native","modelId":"codexa-934m-base","checkpointSha256":"808afec9923e3f00d91bcbef47643265ae5dbe6c5aeb4bd112c4e97be3d0a3a7","preset":"evaluation","finishReason":"eos","terminationCause":"end_token","generatedTokens":64,"elapsedSeconds":1.25,"firstTokenSeconds":0.125,"tokensPerSecond":51.2,"rawOutput":"hello","generation":{"max_new_tokens":128,"do_sample":false,"top_k":null},"loadingSeconds":3.5,"gpuPeakAllocatedBytes":1073741824,"gpuPeakReservedBytes":2147483648,"hostPeakBytes":524288}"#;
const GENERATION_METADATA_MIN: &str = r#"{"providerId":"codexa-cupy","modelId":"codexa-tiny","checkpointSha256":"","preset":"custom","finishReason":"length","terminationCause":"max_new_tokens","generatedTokens":0,"elapsedSeconds":0,"firstTokenSeconds":null,"tokensPerSecond":0,"rawOutput":"","generation":{}}"#;

const CONTEXT_CHECKPOINT_FULL: &str = r#"{"version":1,"modelId":"qwen3-coder","contextLength":32768,"throughMessageCount":8,"transcriptHash":"abc123","summary":"Earlier: the project was set up.","activeWindowChars":12000,"responseCharsCovered":3400,"updatedAt":"2026-01-02T03:04:05.000Z"}"#;
const CONTEXT_CHECKPOINT_MIN: &str = r#"{"version":1,"modelId":"qwen3-coder","contextLength":null,"throughMessageCount":0,"transcriptHash":"abc123","summary":"Nothing yet.","updatedAt":"2026-01-02T03:04:05.000Z"}"#;

const HARNESS_SESSION: &str = r#"{"version":1,"sessionId":"h-1","harnessVersion":"1.4.0","routeFingerprint":"local|lm-studio|qwen3-coder","throughMessageCount":8,"transcriptHash":"abc123","updatedAt":"2026-01-02T03:04:05.000Z"}"#;

const NATIVE_SESSION_FULL: &str = r#"{"source":"codex","sessionId":"019a-7f3e","modelId":"gpt-5.4","throughMessageCount":4,"transcriptHash":"def456"}"#;
const NATIVE_SESSION_MIN: &str = r#"{"source":"antigravity","sessionId":"x"}"#;

const PROJECT_INSTRUCTIONS: &str = r#"{"path":"/work/app/AGENTS.md","content":"Use tabs."}"#;

const IMAGE: &str =
    r#"{"path":"/tmp/shot.png","mediaType":"image/png","name":"shot.png","bytes":2048}"#;

const LOCAL_AGENT_CONFIG_FULL: &str = r#"{"localBackend":"lm-studio","baseUrl":"http://127.0.0.1:1234/v1","apiKey":"secret","modelId":"qwen3-coder","contextWindow":32768,"maxTokens":4096,"supportsStreaming":true,"supportsToolCalls":false,"supportsSystemPrompt":true,"supportsVision":false}"#;
const LOCAL_AGENT_CONFIG_NULLS: &str = r#"{"localBackend":"unsloth","baseUrl":"http://127.0.0.1:8080/v1","apiKey":"","modelId":"gemma","contextWindow":8192,"maxTokens":1024,"supportsStreaming":null,"supportsToolCalls":null,"supportsSystemPrompt":null,"supportsVision":true}"#;

const USER_EVENT: &str =
    r#"{"type":"user","id":1,"createdAt":1700000000000,"prompt":"hi","turnId":1}"#;
const ASSISTANT_EVENT: &str = r#"{"type":"assistant","id":2,"createdAt":1700000000500,"content":"Hello.","contentChunks":[],"turnId":1}"#;

const PLAN_AWAITING: &str = r#"{"kind":"awaiting_action","originalPrompt":"Add a cache","executionMode":"auto-edit","constraints":["no new dependencies"],"planFilePath":"/data/plans/cache.md","currentPlan":"1. Add the cache."}"#;

fn codexa_options_full() -> String {
    fill(
        r#"{"modelRoot":"/models/codexa","python":"/models/codexa/.venv/bin/python","registry":"/models/codexa/registry.json","device":"cpu","systemPrompt":"Be brief.","startupTimeoutMs":60000,"generationTimeoutMs":120000,"generation":<<GENERATION>>}"#,
        &[("GENERATION", CODEXA_GENERATION_FULL)],
    )
}

fn local_backend_settings_full() -> String {
    fill(
        r#"{"baseUrl":"http://127.0.0.1:1234/v1","apiKey":"lm-studio","currentModel":"qwen3-coder","currentReasoning":"","pinnedModel":"qwen3-coder","defaultModel":"qwen3","models":{"qwen3-coder":<<MODEL>>,"gemma":{}}}"#,
        &[("MODEL", MODEL_OVERRIDE_FULL)],
    )
}

/// A provider override with every field, the launch command written as `command`.
fn override_with_command(command: &str) -> String {
    fill(
        r#"{"backends":{"lm-studio":<<BACKEND>>,"unsloth":{}},"interactionMode":"agent","codexaNative":<<CODEXA>>,"backendKind":"antigravity-cli-auth","currentModel":"qwen3-coder","currentReasoning":"high","enabled":true,"type":"openai-compatible","baseUrl":"http://127.0.0.1:1234/v1","deployment":"local","apiKey":"secret","pinnedModel":"qwen3-coder","defaultModel":"qwen3","localBackend":"lm-studio","models":{"qwen3-coder":<<MODEL>>,"gemma":{}},"command":<<COMMAND>>,"claudeCommandPath":"/usr/local/bin/claude","codexCommandPath":"/usr/local/bin/codex","antigravityCommandPath":"/usr/local/bin/agy","apiTimeoutMs":600000,"executionTimeoutMs":0}"#,
        &[
            ("BACKEND", &local_backend_settings_full()),
            ("CODEXA", &codexa_options_full()),
            ("MODEL", MODEL_OVERRIDE_FULL),
            ("COMMAND", command),
        ],
    )
}

fn override_full() -> String {
    override_with_command(r#"{"executable":"lms","args":["server","start"]}"#)
}

fn model_full() -> String {
    fill(
        r#"{"mistralExecutionClass":"native-vibe","executionVerified":true,"providerId":"mistral","deployment":"remote","verifiedAt":1700000000000,"available":true,"capabilities":{"chat":true,"tools":false,"vision":null,"reasoning":true},"contextWindow":200000,"reasoningControl":{"kind":"levels","levels":<<LEVELS>>,"default":"high","transport":"parameter"},"id":"devstral","modelId":"devstral-medium","label":"Devstral","description":"A coding model.","defaultReasoningLevel":"high","supportedReasoningLevels":<<LEVELS>>,"source":"discovered","canonicalId":"devstral-medium-2507","family":"devstral","version":"2507","isFallback":false,"discoveryKind":"models","effortSource":"settings","effortVerified":true,"raw":{"id":"devstral-medium","aliases":["devstral"]}}"#,
        &[("LEVELS", LEVELS)],
    )
}

const MODEL_MIN: &str = r#"{"id":"m","modelId":"m","label":"M","description":null,"defaultReasoningLevel":null,"supportedReasoningLevels":null}"#;
const MODEL_NULLS: &str = r#"{"available":null,"contextWindow":null,"id":"m","modelId":"m","label":"M","description":null,"defaultReasoningLevel":null,"supportedReasoningLevels":null,"raw":null}"#;

fn discovery_full() -> String {
    fill(
        r#"{"complete":true,"status":"ready","providerId":"mistral","backendKind":"mistral-vibe-cli-auth","models":[<<MODEL>>,<<MODEL_MIN>>],"message":"Two models.","diagnostics":<<DIAGNOSTICS>>,"localBackend":"unsloth","freshness":"verified","refreshState":"refreshed","verifiedAt":1700000000000}"#,
        &[
            ("MODEL", &model_full()),
            ("MODEL_MIN", MODEL_MIN),
            ("DIAGNOSTICS", DIAGNOSTICS),
        ],
    )
}

fn message_full() -> String {
    fill(
        r#"{"generationMetadata":<<GENERATION>>,"role":"assistant","content":"Done.","activitySummary":"Modified src/main.rs","submittedContent":"Done, with the file attached.","turnId":3,"createdAt":1700000000000}"#,
        &[("GENERATION", GENERATION_METADATA_FULL)],
    )
}

const MESSAGE_MIN: &str = r#"{"role":"user","content":"hi"}"#;

fn file_boundary() -> String {
    fill(
        r#"{"files":{"src/main.rs":{"hash":<<A>>,"mode":420},"run.sh":{"hash":<<B>>,"mode":493}},"complete":true,"skipped":["big.bin"]}"#,
        &[("A", HASH_A), ("B", HASH_B)],
    )
}

fn file_checkpoint_full() -> String {
    fill(
        r#"{"id":"cp-1","turnId":2,"messageCount":3,"prompt":"Refactor the parser","before":<<BEFORE>>,"after":{"files":{},"complete":false,"skipped":[]},"recoveryInvalidated":true}"#,
        &[("BEFORE", &file_boundary())],
    )
}

fn queued_prompt() -> String {
    fill(
        r#"{"id":"q-1","display":"next [Image: shot.png]","submitted":"next","images":[<<IMAGE>>],"createdAt":1700000000000}"#,
        &[("IMAGE", IMAGE)],
    )
}

fn snapshot_full() -> String {
    fill(
        r#"{"version":1,"events":[<<USER>>,<<ASSISTANT>>],"uiState":{"kind":"AWAITING_USER_ACTION","turnId":1,"question":"Continue?"},"plan":<<PLAN>>,"draft":"next","cursor":4,"history":["hi"],"pastes":[["[Pasted Content 1,234 chars]",["first paste","second paste"]]],"images":[["[Image: shot.png]",<<IMAGE>>]],"files":[["[File: main.rs]",{"path":"src/main.rs","content":"fn main() {}","hash":<<A>>}]],"queue":[<<QUEUED>>],"checkpoints":[<<CHECKPOINT>>],"restoredFileBoundary":<<BOUNDARY>>}"#,
        &[
            ("USER", USER_EVENT),
            ("ASSISTANT", ASSISTANT_EVENT),
            ("PLAN", PLAN_AWAITING),
            ("IMAGE", IMAGE),
            ("A", HASH_A),
            ("QUEUED", &queued_prompt()),
            ("CHECKPOINT", &file_checkpoint_full()),
            ("BOUNDARY", &file_boundary()),
        ],
    )
}

const SNAPSHOT_MIN: &str = r#"{"version":1,"events":[],"uiState":{"kind":"IDLE"},"plan":{"kind":"idle"},"draft":"","cursor":0,"history":[],"pastes":[],"images":[],"files":[],"queue":[],"checkpoints":[]}"#;

fn metadata_full() -> String {
    fill(
        r#"{"version":1,"id":"c-1","title":"Fix the build","createdAt":<<ISO>>,"updatedAt":<<ISO>>,"providerId":"local","modelId":"qwen3-coder","backendKind":"local-openai-compatible","reasoning":"high","localBackend":"lm-studio","localContextCheckpoint":<<CHECKPOINT>>,"localHarnessSession":<<HARNESS>>,"messageCount":8,"parentConversationId":"c-0","parentCheckpointId":"cp-1","importedFrom":{"source":"claude","sessionId":"s-1"},"workspaceRoot":"/work/app","originalWorkspaceRoot":"/work/old-app","relocatedFrom":{"workspaceKey":"0123456789abcdef","conversationId":"c-9"},"lastActivityAt":<<ISO>>,"nativeSessions":[<<NATIVE>>,<<NATIVE_MIN>>]}"#,
        &[
            ("ISO", ISO),
            ("CHECKPOINT", CONTEXT_CHECKPOINT_FULL),
            ("HARNESS", HARNESS_SESSION),
            ("NATIVE", NATIVE_SESSION_FULL),
            ("NATIVE_MIN", NATIVE_SESSION_MIN),
        ],
    )
}

fn metadata_min() -> String {
    fill(
        r#"{"version":1,"id":"c-2","title":"Untitled conversation","createdAt":<<ISO>>,"updatedAt":<<ISO>>,"providerId":null,"modelId":"unknown","backendKind":null,"messageCount":0}"#,
        &[("ISO", ISO)],
    )
}

/// The last `}` of an object replaced by `extra`, to add fields after the ones it has.
fn extended(object: &str, extra: &str) -> String {
    let body = object.strip_suffix('}').expect("the sample is an object");
    format!("{body},{extra}}}")
}

#[test]
fn external_session_values_keep_their_shape() {
    let mut report = Report::default();
    let r = &mut report;

    round_trip::<ExternalSessionScope>(
        r,
        "scope workspace",
        r#"{"kind":"workspace","root":"/work/app"}"#,
    );
    round_trip::<ExternalSessionScope>(r, "scope all", r#"{"kind":"all"}"#);
    rejected::<ExternalSessionScope>(r, "scope without a root", r#"{"kind":"workspace"}"#);

    let summary_full = r#"{"source":"claude","id":"s-1","title":"Fix the build","cwd":"/work/app","updatedAt":"2026-01-02T03:04:05.000Z","model":"claude-sonnet-4","messageCount":12,"filePath":"/home/u/.claude/projects/app/s-1.jsonl"}"#;
    let summary_min = r#"{"source":"vibe","id":"s-2","title":"","cwd":null,"updatedAt":"2026-01-02T03:04:05.000Z"}"#;
    round_trip::<ExternalSessionSummary>(r, "ExternalSessionSummary full", summary_full);
    round_trip::<ExternalSessionSummary>(r, "ExternalSessionSummary minimal", summary_min);

    let entry_full = r#"{"status":"interrupted","id":"e-1","kind":"tool","title":"Bash","text":"ls -la","timestamp":"2026-01-02T03:04:05.000Z"}"#;
    let entry_min = r#"{"id":"e-2","kind":"user","title":"You","text":"hi"}"#;
    round_trip::<ExternalTranscriptEntry>(r, "ExternalTranscriptEntry full", entry_full);
    round_trip::<ExternalTranscriptEntry>(r, "ExternalTranscriptEntry minimal", entry_min);

    round_trip::<ExternalTranscript>(
        r,
        "ExternalTranscript full",
        &fill(
            r#"{"summary":<<SUMMARY>>,"entries":[<<FULL>>,<<MIN>>],"notice":"Tool output was shortened."}"#,
            &[
                ("SUMMARY", summary_full),
                ("FULL", entry_full),
                ("MIN", entry_min),
            ],
        ),
    );
    round_trip::<ExternalTranscript>(
        r,
        "ExternalTranscript minimal",
        &fill(
            r#"{"summary":<<SUMMARY>>,"entries":[]}"#,
            &[("SUMMARY", summary_min)],
        ),
    );

    round_trip::<ExternalSessionOptions>(
        r,
        "ExternalSessionOptions full",
        r#"{"home":"/tmp/home","env":{"HOME":"/tmp/home","CODEX_HOME":"/tmp/codex"}}"#,
    );
    round_trip::<ExternalSessionOptions>(r, "ExternalSessionOptions minimal", "{}");
    r.check(
        || "ExternalSessionOptions default".into(),
        read::<ExternalSessionOptions>("options", "{}"),
        ExternalSessionOptions::default(),
    );

    ids!(
        r,
        ExternalSessionSource,
        ["claude", "codex", "google", "vibe", "antigravity"]
    );
    ids!(
        r,
        ExternalTranscriptEntryKind,
        ["user", "assistant", "tool", "note"]
    );
    ids!(
        r,
        ExternalTranscriptEntryStatus,
        ["completed", "failed", "interrupted", "unknown"]
    );
    report.finish("external session types");
}

#[test]
fn provider_launcher_values_keep_their_shape() {
    let mut report = Report::default();
    let r = &mut report;

    round_trip::<ProviderLaunchCommand>(
        r,
        "ProviderLaunchCommand full",
        r#"{"executable":"claude","args":["--model","opus"]}"#,
    );

    round_trip::<ProviderConfig>(
        r,
        "ProviderConfig full",
        &fill(
            r#"{"id":"local","displayName":"Local","currentModel":"deepseek-coder","contextLengthLabel":"32K","contextLengthSource":"config","capabilityProfile":<<PROFILE>>,"backendType":"local-openai-compatible","routeMode":"in-ubume","enabled":true,"statusLabel":"Ready","launchCommand":{"executable":"lms","args":[]},"isDefault":true,"isActiveRoute":false,"routeUnavailableReason":"The server is not running.","routeDiagnostics":<<DIAGNOSTICS>>}"#,
            &[
                ("PROFILE", CAPABILITY_PROFILE_FULL),
                ("DIAGNOSTICS", DIAGNOSTICS),
            ],
        ),
    );
    round_trip::<ProviderConfig>(
        r,
        "ProviderConfig minimal",
        r#"{"id":"codexa-cupy","displayName":"Codexa CuPy","currentModel":"codexa-tiny","backendType":"codexa-cupy","routeMode":"launch-only","enabled":false,"statusLabel":"Unavailable","launchCommand":null,"isDefault":false,"isActiveRoute":false,"routeUnavailableReason":null}"#,
    );

    round_trip::<ProviderWorkspaceConfig>(
        r,
        "ProviderWorkspaceConfig full",
        &fill(
            r#"{"workspaceDefaultProviderId":"anthropic","activeRoute":{"providerId":"local","modelId":"qwen3-coder","backendKind":"local-openai-compatible","reasoning":"high","localBackend":"unsloth"},"providers":{"local":<<OVERRIDE>>,"anthropic":{},"codexa-native":{"enabled":false}},"migrationNotice":{"deprecatedProviderId":"gemini","revertedProviderId":"openai"},"legacyProviderData":{"gemini":{"model":"gemini-2.5-pro","flags":[1,"a",null,true]}},"googleMigrationRequired":true}"#,
            &[("OVERRIDE", &override_full())],
        ),
    );
    round_trip::<ProviderWorkspaceConfig>(r, "ProviderWorkspaceConfig minimal", "{}");
    r.check(
        || "ProviderWorkspaceConfig default".into(),
        read::<ProviderWorkspaceConfig>("config", "{}"),
        ProviderWorkspaceConfig::default(),
    );
    rejected::<ProviderWorkspaceConfig>(
        r,
        "a provider id that does not exist",
        r#"{"providers":{"gemini":{}}}"#,
    );

    round_trip::<ProviderWorkspaceMigrationNotice>(
        r,
        "ProviderWorkspaceMigrationNotice full",
        r#"{"deprecatedProviderId":"gemini","revertedProviderId":"openai"}"#,
    );
    round_trip::<ProviderActiveRoute>(
        r,
        "ProviderActiveRoute full",
        r#"{"providerId":"local","modelId":"qwen3-coder","backendKind":"local-openai-compatible","reasoning":"high","localBackend":"lm-studio"}"#,
    );
    round_trip::<ProviderActiveRoute>(
        r,
        "ProviderActiveRoute minimal",
        r#"{"providerId":"google","modelId":"gemini-3-pro"}"#,
    );

    round_trip::<LocalBackendSettings>(
        r,
        "LocalBackendSettings full",
        &local_backend_settings_full(),
    );
    round_trip::<LocalBackendSettings>(r, "LocalBackendSettings minimal", "{}");

    round_trip::<ProviderWorkspaceOverride>(r, "ProviderWorkspaceOverride full", &override_full());
    round_trip::<ProviderWorkspaceOverride>(
        r,
        "ProviderWorkspaceOverride with a bare executable",
        &override_with_command(r#""agy""#),
    );
    round_trip::<ProviderWorkspaceOverride>(
        r,
        "ProviderWorkspaceOverride with no launch command",
        &override_with_command("null"),
    );
    round_trip::<ProviderWorkspaceOverride>(r, "ProviderWorkspaceOverride minimal", "{}");
    let no_command: ProviderWorkspaceOverride = read("override", r#"{"command":null}"#);
    r.check(|| "command null".into(), no_command.command, Tri::Null);
    let bare: ProviderWorkspaceOverride = read("override", r#"{"command":"agy"}"#);
    r.check(
        || "command text".into(),
        bare.command,
        Tri::Value(ProviderCommandOverride::Executable("agy".into())),
    );
    r.check(
        || "ProviderWorkspaceOverride default".into(),
        read::<ProviderWorkspaceOverride>("override", "{}"),
        ProviderWorkspaceOverride::default(),
    );

    round_trip::<ProviderModelWorkspaceOverride>(
        r,
        "ProviderModelWorkspaceOverride full",
        MODEL_OVERRIDE_FULL,
    );
    round_trip::<ProviderModelWorkspaceOverride>(r, "ProviderModelWorkspaceOverride minimal", "{}");

    ids!(
        r,
        ProviderId,
        [
            "openai",
            "anthropic",
            "google",
            "mistral",
            "local",
            "codexa-native",
            "codexa-cupy"
        ]
    );
    ids!(r, LocalBackendId, ["lm-studio", "unsloth"]);
    ids!(
        r,
        ProviderBackendType,
        [
            "codex-cli-auth",
            "claude-code-auth",
            "mistral-vibe-cli-auth",
            "antigravity-cli-auth",
            "openai-api-key",
            "anthropic-api-key",
            "local-openai-compatible",
            "codexa-native-pytorch",
            "codexa-cupy",
            "unavailable",
        ]
    );
    ids!(r, ProviderLaunchAction, ["launch", "set-default", "cancel"]);
    ids!(
        r,
        ProviderRouteAction,
        [
            "use-in-ubume",
            "select-model",
            "refresh-models",
            "run-diagnostics"
        ]
    );
    ids!(
        r,
        ProviderPickerAction,
        [
            "launch",
            "set-default",
            "cancel",
            "use-in-ubume",
            "select-model",
            "refresh-models",
            "run-diagnostics",
        ]
    );
    ids!(r, ProviderRouteMode, ["in-ubume", "launch-only"]);
    ids!(r, ProviderInteractionMode, ["agent", "chat"]);
    ids!(r, ProviderOverrideBackendKind, ["antigravity-cli-auth"]);
    ids!(r, ProviderEndpointType, ["openai-compatible"]);
    ids!(r, ProviderDeployment, ["local", "remote"]);

    // A picker action is a launch action or a route action, under the same id.
    for action in ProviderLaunchAction::ALL {
        r.check(
            || format!("picker action from {action}"),
            ProviderPickerAction::from(*action).id(),
            action.id(),
        );
    }
    for action in ProviderRouteAction::ALL {
        r.check(
            || format!("picker action from {action}"),
            ProviderPickerAction::from(*action).id(),
            action.id(),
        );
    }
    report.finish("provider launcher types");
}

#[test]
fn provider_runtime_values_keep_their_shape() {
    let mut report = Report::default();
    let r = &mut report;

    round_trip::<ProviderModel>(r, "ProviderModel full", &model_full());
    round_trip::<ProviderModel>(r, "ProviderModel minimal", MODEL_MIN);
    round_trip::<ProviderModel>(r, "ProviderModel with nulls", MODEL_NULLS);
    let nulls: ProviderModel = read("model", MODEL_NULLS);
    r.check(|| "available null".into(), nulls.available, Tri::Null);
    r.check(
        || "contextWindow null".into(),
        nulls.context_window,
        Tri::Null,
    );
    r.check(|| "raw null".into(), nulls.raw, Tri::Null);
    let minimal: ProviderModel = read("model", MODEL_MIN);
    r.check(|| "available absent".into(), minimal.available, Tri::Absent);
    r.check(|| "raw absent".into(), minimal.raw, Tri::Absent);

    round_trip::<ProviderModelCapabilities>(
        r,
        "ProviderModelCapabilities full",
        r#"{"chat":true,"tools":false,"vision":true,"reasoning":false}"#,
    );
    round_trip::<ProviderModelCapabilities>(
        r,
        "ProviderModelCapabilities nulls",
        r#"{"chat":null,"tools":null,"vision":null,"reasoning":null}"#,
    );

    round_trip::<ReasoningControl>(r, "ReasoningControl unknown", r#"{"kind":"unknown"}"#);
    round_trip::<ReasoningControl>(
        r,
        "ReasoningControl unsupported",
        r#"{"kind":"unsupported"}"#,
    );
    round_trip::<ReasoningControl>(
        r,
        "ReasoningControl fixed",
        r#"{"kind":"fixed","label":"Thinking (provider-managed)"}"#,
    );
    round_trip::<ReasoningControl>(
        r,
        "ReasoningControl levels",
        &fill(
            r#"{"kind":"levels","levels":<<LEVELS>>,"default":"low","transport":"variant"}"#,
            &[("LEVELS", LEVELS)],
        ),
    );
    round_trip::<ReasoningControl>(
        r,
        "ReasoningControl budget",
        r#"{"kind":"budget","min":0,"max":32768,"default":-1,"auto":true,"canDisable":false}"#,
    );
    rejected::<ReasoningControl>(r, "a control of no known kind", r#"{"kind":"slider"}"#);

    round_trip::<ProviderModelDiscoveryResult>(
        r,
        "ProviderModelDiscoveryResult full",
        &discovery_full(),
    );
    round_trip::<ProviderModelDiscoveryResult>(
        r,
        "ProviderModelDiscoveryResult minimal",
        r#"{"status":"not-configured","providerId":"anthropic","backendKind":"unavailable","models":[]}"#,
    );
    let discovery: ProviderModelDiscoveryResult = read("discovery", &discovery_full());
    let diagnostics = discovery.diagnostics.expect("diagnostics are present");
    r.check(
        || "diagnostic values".into(),
        diagnostics.into_iter().collect::<Vec<_>>(),
        vec![
            ("command".to_string(), DiagnosticValue::Text("vibe".into())),
            ("exitCode".to_string(), DiagnosticValue::Number(0.0)),
            ("elapsedMs".to_string(), DiagnosticValue::Number(12.5)),
            ("authenticated".to_string(), DiagnosticValue::Bool(true)),
            ("version".to_string(), DiagnosticValue::Null),
        ],
    );

    round_trip::<ProviderRoute>(r, "ProviderRoute full", ROUTE_FULL);
    round_trip::<ProviderRoute>(r, "ProviderRoute minimal", ROUTE_MIN);
    round_trip::<ActiveProviderRoute>(r, "ActiveProviderRoute full", ROUTE_FULL);

    round_trip::<ResolvedLocalAgentConfig>(
        r,
        "ResolvedLocalAgentConfig full",
        LOCAL_AGENT_CONFIG_FULL,
    );
    round_trip::<ResolvedLocalAgentConfig>(
        r,
        "ResolvedLocalAgentConfig nulls",
        LOCAL_AGENT_CONFIG_NULLS,
    );

    // The cancellation signal of a validation request is not part of the data.
    round_trip::<ProviderRouteValidationRequest>(
        r,
        "ProviderRouteValidationRequest full",
        &fill(
            r#"{"forceRefresh":true,"providerConfig":<<OVERRIDE>>,"route":<<ROUTE>>,"workspaceRoot":"/work/app","claudeCommandPath":"/usr/local/bin/claude","antigravityCommandPath":"/usr/local/bin/agy","localConfig":<<OVERRIDE>>,"localBackend":"lm-studio"}"#,
            &[("OVERRIDE", &override_full()), ("ROUTE", ROUTE_FULL)],
        ),
    );
    round_trip::<ProviderRouteValidationRequest>(
        r,
        "ProviderRouteValidationRequest minimal",
        &fill(
            r#"{"route":<<ROUTE>>,"workspaceRoot":"/work/app"}"#,
            &[("ROUTE", ROUTE_MIN)],
        ),
    );
    round_trip::<ProviderRouteValidationRequest>(
        r,
        "ProviderRouteValidationRequest with nulls",
        &fill(
            r#"{"route":<<ROUTE>>,"workspaceRoot":"/work/app","claudeCommandPath":null,"antigravityCommandPath":null,"localConfig":null}"#,
            &[("ROUTE", ROUTE_MIN)],
        ),
    );

    round_trip::<ProviderRouteValidationResult>(
        r,
        "ProviderRouteValidationResult full",
        &fill(
            r#"{"discovery":<<DISCOVERY>>,"failure":<<FAILURE>>,"status":"ready","providerId":"mistral","backendKind":"mistral-vibe-cli-auth","message":"Ready.","diagnostics":<<DIAGNOSTICS>>}"#,
            &[
                ("DISCOVERY", &discovery_full()),
                ("FAILURE", FAILURE_FULL),
                ("DIAGNOSTICS", DIAGNOSTICS),
            ],
        ),
    );
    round_trip::<ProviderRouteValidationResult>(
        r,
        "ProviderRouteValidationResult minimal",
        r#"{"status":"not-configured","providerId":"google","backendKind":"antigravity-cli-auth"}"#,
    );

    round_trip::<ProviderChatRequest>(
        r,
        "ProviderChatRequest full",
        &fill(
            r#"{"modelDescriptor":<<MODEL>>,"prompt":"Fix the build","promptPolicy":"wrapped","claudeCommandPath":"/usr/local/bin/claude","antigravityCommandPath":"/usr/local/bin/agy","imageAttachments":[<<IMAGE>>],"route":<<ROUTE>>,"runtime":<<RUNTIME>>,"workspaceRoot":"/work/app","projectInstructions":<<INSTRUCTIONS>>,"localConfig":<<OVERRIDE>>,"resolvedLocalAgentConfig":<<AGENT>>,"runIntent":"approved-execution","approvalSurface":"interactive","conversationHistory":[<<MESSAGE_MIN>>,<<MESSAGE>>],"localContextCheckpoint":<<CHECKPOINT>>,"localHarnessSession":<<HARNESS>>,"nativeSessions":[<<NATIVE>>],"providerConfig":<<OVERRIDE>>}"#,
            &[
                ("MODEL", &model_full()),
                ("IMAGE", IMAGE),
                ("ROUTE", ROUTE_FULL),
                ("RUNTIME", RUNTIME),
                ("INSTRUCTIONS", PROJECT_INSTRUCTIONS),
                ("OVERRIDE", &override_full()),
                ("AGENT", LOCAL_AGENT_CONFIG_FULL),
                ("MESSAGE_MIN", MESSAGE_MIN),
                ("MESSAGE", &message_full()),
                ("CHECKPOINT", CONTEXT_CHECKPOINT_FULL),
                ("HARNESS", HARNESS_SESSION),
                ("NATIVE", NATIVE_SESSION_FULL),
            ],
        ),
    );
    round_trip::<ProviderChatRequest>(
        r,
        "ProviderChatRequest minimal",
        &fill(
            r#"{"prompt":"hi","route":<<ROUTE>>,"runtime":<<RUNTIME>>,"workspaceRoot":"/work/app"}"#,
            &[("ROUTE", ROUTE_MIN), ("RUNTIME", RUNTIME)],
        ),
    );
    round_trip::<ProviderChatRequest>(
        r,
        "ProviderChatRequest with nulls",
        &fill(
            r#"{"prompt":"hi","route":<<ROUTE>>,"runtime":<<RUNTIME>>,"workspaceRoot":"/work/app","projectInstructions":null,"localConfig":null}"#,
            &[("ROUTE", ROUTE_MIN), ("RUNTIME", RUNTIME)],
        ),
    );

    round_trip::<ProviderImageAttachment>(r, "ProviderImageAttachment full", IMAGE);

    ids!(
        r,
        RuntimeAvailability,
        [
            "available",
            "checking",
            "reconnecting",
            "unavailable",
            "unknown"
        ]
    );
    ids!(
        r,
        ProviderBackendKind,
        [
            "codex-cli-auth",
            "claude-code-auth",
            "mistral-vibe-cli-auth",
            "antigravity-cli-auth",
            "openai-api-key",
            "anthropic-api-key",
            "local-openai-compatible",
            "codexa-native-pytorch",
            "codexa-cupy",
            "unavailable",
        ]
    );
    ids!(
        r,
        MistralExecutionClass,
        [
            "native-vibe",
            "custom-vibe",
            "local-vibe",
            "direct-mistral-api",
            "unsupported"
        ]
    );
    ids!(r, ModelDeployment, ["local", "remote", "unknown"]);
    ids!(
        r,
        ProviderModelSource,
        [
            "discovered",
            "claude-code",
            "claude-code-command",
            "claude-code-package",
            "claude-code-cache",
            "claude-code-config",
            "settings",
            "config",
            "fallback",
        ]
    );
    ids!(r, ModelDiscoveryKind, ["models", "aliases"]);
    ids!(
        r,
        ReasoningEffortSource,
        [
            "claude-code",
            "claude-code-command",
            "claude-code-package",
            "claude-code-cache",
            "claude-code-config",
            "settings",
            "config",
            "fallback",
        ]
    );
    ids!(r, ReasoningTransport, ["parameter", "variant"]);
    ids!(r, RouteReadiness, ["ready", "not-configured"]);
    ids!(r, InventoryFreshness, ["verified", "unverified"]);
    ids!(
        r,
        ModelRefreshState,
        [
            "loading",
            "refreshed",
            "empty",
            "auth-required",
            "unavailable",
            "failed",
            "cached"
        ]
    );
    ids!(r, PromptPolicy, ["raw", "wrapped"]);
    ids!(r, RunIntent, ["normal", "plan", "approved-execution"]);
    ids!(r, ApprovalSurface, ["interactive", "none"]);
    ids!(
        r,
        ImageMediaType,
        ["image/png", "image/jpeg", "image/webp", "image/gif"]
    );
    report.finish("provider runtime types");
}

#[test]
fn provider_metadata_values_keep_their_shape() {
    let mut report = Report::default();
    let r = &mut report;

    round_trip::<ProviderFailure>(r, "ProviderFailure full", FAILURE_FULL);
    round_trip::<ProviderFailure>(r, "ProviderFailure minimal", FAILURE_MIN);

    round_trip::<ExecutionDiagnostic>(
        r,
        "ExecutionDiagnostic full",
        r#"{"runId":"0b9d7c1e","providerId":"anthropic","phase":"spawned","elapsedMs":42,"pid":4242,"workspaceKey":"0123456789abcdef"}"#,
    );

    round_trip::<ModelCapabilityProfile>(r, "ModelCapabilityProfile full", CAPABILITY_PROFILE_FULL);
    round_trip::<ModelCapabilityProfile>(
        r,
        "ModelCapabilityProfile minimal",
        CAPABILITY_PROFILE_MIN,
    );
    round_trip::<ModelCapabilityProfile>(
        r,
        "ModelCapabilityProfile with a null record",
        &extended(CAPABILITY_PROFILE_MIN, r#""raw":null"#),
    );

    let verified_full = r#"{"status":"verified","contextWindow":200000,"maxOutputTokens":64000,"sourceUrl":"https://example.com/models","verifiedAt":1700000000000,"isEstimated":true}"#;
    let verified_min = r#"{"status":"verified","contextWindow":8192,"maxOutputTokens":8192,"sourceUrl":"config","verifiedAt":1700000000000}"#;
    let loading = r#"{"status":"loading","contextWindow":null,"maxOutputTokens":null,"sourceUrl":"","verifiedAt":null,"error":null}"#;
    let unknown = r#"{"status":"unknown","contextWindow":null,"maxOutputTokens":null,"sourceUrl":"","verifiedAt":null,"error":"The context length is not known."}"#;
    round_trip::<VerifiedModelSpec>(r, "VerifiedModelSpec full", verified_full);
    round_trip::<VerifiedModelSpec>(r, "VerifiedModelSpec minimal", verified_min);
    round_trip::<PendingModelSpec>(r, "PendingModelSpec full", unknown);
    round_trip::<PendingModelSpec>(r, "PendingModelSpec loading", loading);
    for (what, text, verified) in [
        ("ModelSpec verified", verified_full, true),
        ("ModelSpec verified, minimal", verified_min, true),
        ("ModelSpec loading", loading, false),
        ("ModelSpec unknown", unknown, false),
    ] {
        round_trip::<ModelSpec>(r, what, text);
        r.check(
            || format!("{what} is read as the right kind"),
            matches!(read::<ModelSpec>(what, text), ModelSpec::Verified(_)),
            verified,
        );
    }
    rejected::<ModelSpec>(
        r,
        "a pending model with a context window",
        r#"{"status":"unknown","contextWindow":8192,"maxOutputTokens":null,"sourceUrl":"","verifiedAt":null,"error":null}"#,
    );
    rejected::<ModelSpec>(
        r,
        "a verified model without a context window",
        r#"{"status":"verified","contextWindow":null,"maxOutputTokens":null,"sourceUrl":"","verifiedAt":null,"error":null}"#,
    );
    rejected::<PendingModelSpec>(
        r,
        "a pending model without its null fields",
        r#"{"status":"loading","sourceUrl":"","error":null}"#,
    );

    round_trip::<ModelContextMetadata>(
        r,
        "ModelContextMetadata full",
        r#"{"providerId":"local","modelId":"qwen3-coder","connectionKey":"http://127.0.0.1:1234/v1","contextLength":32768,"source":"lmstudio-api","confidence":"verified","raw":{"max_context_length":32768},"rawField":"max_context_length","error":"The loaded context is smaller than the model's limit."}"#,
    );
    round_trip::<ModelContextMetadata>(
        r,
        "ModelContextMetadata minimal",
        r#"{"providerId":"openai","modelId":"gpt-5.4","contextLength":null,"source":"unknown","confidence":"unknown"}"#,
    );
    round_trip::<ModelContextMetadata>(
        r,
        "ModelContextMetadata with a null record",
        r#"{"providerId":"openai","modelId":"gpt-5.4","contextLength":null,"source":"unknown","confidence":"unknown","raw":null}"#,
    );

    round_trip::<CodexaGeneration>(r, "CodexaGeneration full", CODEXA_GENERATION_FULL);
    round_trip::<CodexaGeneration>(r, "CodexaGeneration with no top_k", CODEXA_GENERATION_NULL);
    round_trip::<PartialCodexaGeneration>(
        r,
        "PartialCodexaGeneration full",
        CODEXA_GENERATION_FULL,
    );
    round_trip::<PartialCodexaGeneration>(
        r,
        "PartialCodexaGeneration null",
        CODEXA_GENERATION_NULL,
    );
    round_trip::<PartialCodexaGeneration>(r, "PartialCodexaGeneration minimal", "{}");
    round_trip::<PartialCodexaGeneration>(
        r,
        "PartialCodexaGeneration with one field",
        r#"{"temperature":0.2}"#,
    );
    round_trip::<CodexaNativeOptions>(r, "CodexaNativeOptions full", &codexa_options_full());
    round_trip::<CodexaNativeOptions>(r, "CodexaNativeOptions minimal", "{}");
    round_trip::<CodexaNativeConfig>(
        r,
        "CodexaNativeConfig full",
        r#"{"modelRoot":"/models/codexa","python":"/models/codexa/.venv/bin/python","bridgeScript":"/models/codexa/scripts/native_chat_bridge.py","registry":"/models/codexa/registry.json","tokenizer":"/models/codexa/tokenizer.json","device":"cuda","checkpoints":{"codexa-934m-base":"/models/codexa/base.pt","codexa-934m-repair":"/models/codexa/repair.pt"},"configurationError":"The model registry is missing."}"#,
    );
    round_trip::<CodexaNativeConfig>(
        r,
        "CodexaNativeConfig minimal",
        r#"{"modelRoot":"/m","python":"/m/python","bridgeScript":"/m/bridge.py","registry":"/m/registry.json","tokenizer":"","device":"cpu","checkpoints":{}}"#,
    );

    ids!(
        r,
        ProviderFailureKind,
        [
            "timeout",
            "permission",
            "protocol",
            "model-unavailable",
            "model-configuration",
            "authentication",
            "rate-limit",
            "quota",
            "network",
            "temporary",
            "setup",
            "unknown",
        ]
    );
    ids!(r, TimeoutPhase, ["task"]);
    ids!(
        r,
        CapabilitySource,
        [
            "api",
            "cli",
            "config",
            "detected-family",
            "known-registry",
            "unknown"
        ]
    );
    ids!(
        r,
        CapabilityConfidence,
        ["verified", "configured", "detected", "known", "unknown"]
    );
    ids!(r, LocalModelFamily, ["deepseek"]);
    ids!(r, VerifiedModelSpecStatus, ["verified"]);
    ids!(r, PendingModelSpecStatus, ["loading", "unknown"]);
    ids!(
        r,
        ContextLengthSource,
        [
            "api",
            "cli",
            "config",
            "known-registry",
            "lmstudio-api",
            "unknown"
        ]
    );
    ids!(
        r,
        ContextConfidence,
        ["verified", "configured", "known", "estimated", "unknown"]
    );
    ids!(r, CodexaPreset, ["evaluation", "conversation", "custom"]);
    ids!(r, CodexaDevice, ["cuda", "cpu"]);
    report.finish("provider metadata types");
}

#[test]
fn provider_callback_values_keep_their_shape() {
    let mut report = Report::default();
    let r = &mut report;

    round_trip::<ProviderContextUsage>(
        r,
        "ProviderContextUsage full",
        r#"{"inputTokens":1200,"outputTokens":300,"contextTokens":1500,"contextWindow":32768,"exact":true,"compacted":true}"#,
    );
    round_trip::<ProviderContextUsage>(
        r,
        "ProviderContextUsage minimal",
        r#"{"inputTokens":0,"outputTokens":0,"contextTokens":0,"contextWindow":null,"exact":false}"#,
    );

    round_trip::<BackendProgressUpdate>(
        r,
        "BackendProgressUpdate full",
        r#"{"id":"p-1","source":"reasoning","text":"Reading the file."}"#,
    );

    let action = r#"{"id":"allow_always","label":"Always allow","decision":"allow-for-run"}"#;
    round_trip::<ToolApprovalAction>(r, "ToolApprovalAction full", action);
    let selection = r#"{"requestId":"req-1","actionId":"allow_always"}"#;
    let cancellation = r#"{"requestId":"req-1","actionId":null}"#;
    round_trip::<ToolApprovalSelection>(r, "ToolApprovalSelection full", selection);
    round_trip::<ToolApprovalSelection>(r, "ToolApprovalSelection null", cancellation);
    round_trip::<ToolApprovalResult>(r, "ToolApprovalResult decision", r#""allow-once""#);
    round_trip::<ToolApprovalResult>(r, "ToolApprovalResult selection", selection);
    round_trip::<ToolApprovalResult>(r, "ToolApprovalResult cancellation", cancellation);
    r.check(
        || "a plain decision is read as one".into(),
        read::<ToolApprovalResult>("result", r#""deny""#),
        ToolApprovalResult::Decision(ToolApprovalDecision::Deny),
    );
    rejected::<ToolApprovalResult>(r, "an unknown decision", r#""maybe""#);

    round_trip::<ToolApprovalRequest>(
        r,
        "ToolApprovalRequest full",
        &fill(
            r#"{"requestId":"req-1","toolUseId":"toolu_1","actions":[<<ACTION>>],"restriction":"Only inside the workspace.","details":"{\"timeout\":5}","tool":"Bash","signature":"Bash:{\"command\":\"rm -rf build\"}","command":"rm -rf build","paths":["/work/app/build"],"description":"Remove the build folder","allowForRun":true,"provider":"Claude Code","workspace":"/work/app","kind":"command","outsideWorkspace":false,"reason":"The command deletes files."}"#,
            &[("ACTION", action)],
        ),
    );
    round_trip::<ToolApprovalRequest>(
        r,
        "ToolApprovalRequest minimal",
        r#"{"tool":"Write","signature":"Write:{}","paths":[]}"#,
    );

    round_trip::<GenerationMetadata>(r, "GenerationMetadata full", GENERATION_METADATA_FULL);
    round_trip::<GenerationMetadata>(r, "GenerationMetadata minimal", GENERATION_METADATA_MIN);

    ids!(
        r,
        ToolApprovalDecision,
        ["allow-once", "allow-for-run", "deny"]
    );
    ids!(r, ToolApprovalKind, ["command", "file", "tool"]);
    ids!(
        r,
        BackendAuthState,
        ["delegated", "api-key-required", "coming-soon"]
    );
    report.finish("provider callback types");
}

#[test]
fn usage_values_keep_their_shape() {
    let mut report = Report::default();
    let r = &mut report;

    let limit_full = r#"{"id":"codex.default.primary","label":"5-hour limit","group":"gpt-5","windowMinutes":299.5,"unit":"percent","used":42.5,"remaining":57.5,"total":100,"usedPercent":42.5,"remainingPercent":57.5,"resetsAt":1700000000000,"state":"ok","note":"Shared with the cloud agent."}"#;
    let limit_min = r#"{"id":"anthropic-api.requests","label":"Requests","unit":"requests"}"#;
    round_trip::<UsageLimit>(r, "UsageLimit full", limit_full);
    round_trip::<UsageLimit>(r, "UsageLimit minimal", limit_min);

    let fact_full = r#"{"id":"local.quota","label":"Account quota","value":"N/A","tone":"muted"}"#;
    let fact_min = r#"{"id":"local.model","label":"Model","value":"qwen3-coder"}"#;
    round_trip::<UsageFact>(r, "UsageFact full", fact_full);
    round_trip::<UsageFact>(r, "UsageFact minimal", fact_min);

    let link = r#"{"label":"Console","url":"https://example.com/console"}"#;
    round_trip::<UsageLink>(r, "UsageLink full", link);

    round_trip::<UsageAccount>(
        r,
        "UsageAccount full",
        r#"{"label":"dev@example.com","plan":"Pro","authMethod":"ChatGPT"}"#,
    );
    round_trip::<UsageAccount>(r, "UsageAccount minimal", "{}");

    round_trip::<ProviderUsageSnapshot>(
        r,
        "ProviderUsageSnapshot full",
        &fill(
            r#"{"providerId":"openai","providerLabel":"OpenAI","scopeKey":"openai|codex-cli-auth|","account":{"label":"dev@example.com","plan":"Pro","authMethod":"ChatGPT"},"billingMode":"subscription","status":"available","retrievedAt":1700000000000,"freshness":"live","source":"codex app-server","limits":[<<LIMIT>>,<<LIMIT_MIN>>],"facts":[<<FACT>>,<<FACT_MIN>>],"message":"Sign in again to see credits.","description":"Limits reset on a rolling window.","links":[<<LINK>>]}"#,
            &[
                ("LIMIT", limit_full),
                ("LIMIT_MIN", limit_min),
                ("FACT", fact_full),
                ("FACT_MIN", fact_min),
                ("LINK", link),
            ],
        ),
    );
    round_trip::<ProviderUsageSnapshot>(
        r,
        "ProviderUsageSnapshot minimal",
        r#"{"providerId":"mistral","providerLabel":"Mistral","scopeKey":"mistral|mistral-vibe-cli-auth","billingMode":"unknown","status":"unsupported","freshness":"observed","source":"none","limits":[],"facts":[]}"#,
    );

    let facts_full = r#"{"modelId":"qwen3-coder","localBackend":"lm-studio","isLocalInference":true,"contextWindow":32768,"contextConfidence":"configured"}"#;
    round_trip::<LocalUsageFacts>(r, "LocalUsageFacts full", facts_full);
    round_trip::<LocalUsageFacts>(
        r,
        "LocalUsageFacts minimal",
        r#"{"modelId":"gemma","isLocalInference":false,"contextWindow":null,"contextConfidence":null}"#,
    );

    // The cancellation signal and the clock of a usage request are not part of the data.
    round_trip::<UsageRequestContext>(
        r,
        "UsageRequestContext full",
        &fill(
            r#"{"route":<<ROUTE>>,"providerConfig":<<OVERRIDE>>,"workspaceRoot":"/work/app","scopeKey":"local|local-openai-compatible|lm-studio","localFacts":<<FACTS>>,"googleMigrationRequired":false}"#,
            &[
                ("ROUTE", ROUTE_FULL),
                ("OVERRIDE", &override_full()),
                ("FACTS", facts_full),
            ],
        ),
    );
    round_trip::<UsageRequestContext>(
        r,
        "UsageRequestContext minimal",
        &fill(
            r#"{"route":<<ROUTE>>,"workspaceRoot":"/work/app","scopeKey":"openai|codex-cli-auth|"}"#,
            &[("ROUTE", ROUTE_MIN)],
        ),
    );

    ids!(
        r,
        UsageStatus,
        [
            "available",
            "partial",
            "unsupported",
            "authentication_required",
            "temporarily_unavailable",
        ]
    );
    ids!(
        r,
        UsageBillingMode,
        ["subscription", "api", "local", "unknown"]
    );
    ids!(r, UsageUnit, ["percent", "tokens", "requests"]);
    ids!(r, UsageLimitState, ["ok", "exhausted", "disabled"]);
    ids!(r, UsageFactTone, ["muted", "warning", "error", "success"]);
    ids!(r, UsageFreshness, ["live", "observed"]);
    report.finish("usage types");
}

#[test]
fn computer_use_values_keep_their_shape() {
    let mut report = Report::default();
    let r = &mut report;

    round_trip::<ComputerUseRequest>(
        r,
        "ComputerUseRequest full",
        r#"{"sessionId":"h-1","callId":"call-7","tool":"browser_click","arguments":{"element":"e7","timeoutMs":5000,"modifiers":["Shift"]}}"#,
    );
    // The cancellation signal of a policy is not part of the data.
    round_trip::<ComputerUsePolicy>(
        r,
        "ComputerUsePolicy full",
        r#"{"networkAccess":true,"dshHome":"/data/dsh"}"#,
    );

    let page = r#"{"url":"https://example.com/","title":"Example","loadState":"complete"}"#;
    round_trip::<BrowserPageInfo>(r, "BrowserPageInfo full", page);

    let element_full = r#"{"element":"e7","role":"checkbox","name":"Remember me","text":"Remember me","checked":"mixed","disabled":false,"expanded":true,"selected":false,"level":2,"url":"https://example.com/login"}"#;
    let element_min = r#"{"role":"heading"}"#;
    round_trip::<BrowserElement>(r, "BrowserElement full", element_full);
    round_trip::<BrowserElement>(r, "BrowserElement minimal", element_min);
    for (text, checked) in [
        (
            r#"{"role":"checkbox","checked":true}"#,
            BrowserChecked::Flag(true),
        ),
        (
            r#"{"role":"checkbox","checked":false}"#,
            BrowserChecked::Flag(false),
        ),
        (
            r#"{"role":"checkbox","checked":"mixed"}"#,
            BrowserChecked::Mixed,
        ),
    ] {
        round_trip::<BrowserElement>(r, "BrowserElement checked", text);
        r.check(
            || format!("checked is read from {text}"),
            read::<BrowserElement>("element", text).checked,
            Some(checked),
        );
    }
    rejected::<BrowserElement>(
        r,
        "an unknown checked state",
        r#"{"role":"checkbox","checked":"partly"}"#,
    );

    let image_full = r#"{"attachmentId":"sha256:9f86d081884c7d65","mediaType":"image/png","bytes":20480,"width":1280,"height":720,"name":"screenshot.png","originalDimensions":{"width":2560,"height":1440}}"#;
    let image_min = r#"{"attachmentId":"sha256:60303ae22b998861","mediaType":"image/jpeg","bytes":1024,"width":64,"height":64}"#;
    round_trip::<ImageAttachmentRef>(r, "ImageAttachmentRef full", image_full);
    round_trip::<ImageAttachmentRef>(r, "ImageAttachmentRef minimal", image_min);
    round_trip::<ImageDimensions>(r, "ImageDimensions full", r#"{"width":2560,"height":1440}"#);

    let value_full = fill(
        r#"{"summary":"Page inspected: 2 elements.","page":<<PAGE>>,"elements":[<<ELEMENT>>,<<ELEMENT_MIN>>],"visibleText":"Example Domain","truncated":true,"image":<<IMAGE>>,"artifactPath":"/data/dsh/attachments/v1/objects/9f/9f86d081884c7d65"}"#,
        &[
            ("PAGE", page),
            ("ELEMENT", element_full),
            ("ELEMENT_MIN", element_min),
            ("IMAGE", image_full),
        ],
    );
    let value_min = r#"{"summary":"Browser closed."}"#;
    round_trip::<ComputerUseValue>(r, "ComputerUseValue full", &value_full);
    round_trip::<ComputerUseValue>(r, "ComputerUseValue minimal", value_min);

    let error = r#"{"code":"navigation_blocked","message":"Network access is off."}"#;
    round_trip::<ComputerUseError>(r, "ComputerUseError full", error);
    let success = fill(
        r#"{"ok":true,"value":<<VALUE>>}"#,
        &[("VALUE", &value_full)],
    );
    let failure = fill(r#"{"ok":false,"error":<<ERROR>>}"#, &[("ERROR", error)]);
    round_trip::<ComputerUseResult>(r, "ComputerUseResult success", &success);
    round_trip::<ComputerUseResult>(
        r,
        "ComputerUseResult success, minimal",
        &fill(r#"{"ok":true,"value":<<VALUE>>}"#, &[("VALUE", value_min)]),
    );
    round_trip::<ComputerUseResult>(r, "ComputerUseResult failure", &failure);
    r.check(
        || "a success is read as one".into(),
        matches!(
            read::<ComputerUseResult>("result", &success),
            ComputerUseResult::Success { .. }
        ),
        true,
    );
    r.check(
        || "a failure is read as one".into(),
        matches!(
            read::<ComputerUseResult>("result", &failure),
            ComputerUseResult::Failure { .. }
        ),
        true,
    );
    rejected::<ComputerUseResult>(r, "a success without a value", r#"{"ok":true}"#);
    rejected::<ComputerUseResult>(r, "a failure without an error", r#"{"ok":false}"#);
    rejected::<ComputerUseResult>(
        r,
        "a success holding only an error",
        &fill(r#"{"ok":true,"error":<<ERROR>>}"#, &[("ERROR", error)]),
    );
    rejected::<ComputerUseResult>(
        r,
        "a result without the flag",
        r#"{"value":{"summary":"x"}}"#,
    );

    ids!(
        r,
        BrowserToolName,
        [
            "browser_open",
            "browser_navigate",
            "browser_inspect",
            "browser_click",
            "browser_type",
            "browser_press",
            "browser_select",
            "browser_scroll",
            "browser_back",
            "browser_forward",
            "browser_reload",
            "browser_screenshot",
            "browser_wait",
            "browser_close",
        ]
    );
    report.finish("computer use types");
}

#[test]
fn workspace_values_keep_their_shape() {
    let mut report = Report::default();
    let r = &mut report;

    round_trip::<ConversationMessage>(r, "ConversationMessage full", &message_full());
    round_trip::<ConversationMessage>(r, "ConversationMessage minimal", MESSAGE_MIN);

    round_trip::<ConversationContextCheckpoint>(
        r,
        "ConversationContextCheckpoint full",
        CONTEXT_CHECKPOINT_FULL,
    );
    round_trip::<ConversationContextCheckpoint>(
        r,
        "ConversationContextCheckpoint minimal",
        CONTEXT_CHECKPOINT_MIN,
    );
    round_trip::<LocalHarnessSessionMetadata>(
        r,
        "LocalHarnessSessionMetadata full",
        HARNESS_SESSION,
    );
    round_trip::<NativeSessionReference>(r, "NativeSessionReference full", NATIVE_SESSION_FULL);
    round_trip::<NativeSessionReference>(r, "NativeSessionReference minimal", NATIVE_SESSION_MIN);
    round_trip::<ConversationImportSource>(
        r,
        "ConversationImportSource full",
        r#"{"source":"claude","sessionId":"s-1"}"#,
    );
    round_trip::<ConversationRelocation>(
        r,
        "ConversationRelocation full",
        r#"{"workspaceKey":"0123456789abcdef","conversationId":"c-9"}"#,
    );

    round_trip::<ConversationMetadata>(r, "ConversationMetadata full", &metadata_full());
    round_trip::<ConversationMetadata>(r, "ConversationMetadata minimal", &metadata_min());
    // A provider that no longer exists is still readable: the id is kept as text.
    round_trip::<ConversationMetadata>(
        r,
        "ConversationMetadata with an old provider",
        &metadata_min().replace(r#""providerId":null"#, r#""providerId":"gemini""#),
    );

    round_trip::<ConversationRecord>(
        r,
        "ConversationRecord full",
        &fill(
            r#"{"metadata":<<METADATA>>,"messages":[<<MESSAGE_MIN>>,<<MESSAGE>>],"session":<<SESSION>>}"#,
            &[
                ("METADATA", &metadata_full()),
                ("MESSAGE_MIN", MESSAGE_MIN),
                ("MESSAGE", &message_full()),
                ("SESSION", &snapshot_full()),
            ],
        ),
    );
    round_trip::<ConversationRecord>(
        r,
        "ConversationRecord minimal",
        &fill(
            r#"{"metadata":<<METADATA>>,"messages":[]}"#,
            &[("METADATA", &metadata_min())],
        ),
    );

    let entry_full = extended(
        &metadata_full(),
        r#""storageWorkspaceKey":"fedcba9876543210""#,
    );
    round_trip::<ConversationListEntry>(r, "ConversationListEntry full", &entry_full);
    round_trip::<ConversationListEntry>(r, "ConversationListEntry minimal", &metadata_min());
    let entry: ConversationListEntry = read("entry", &entry_full);
    r.check(
        || "a list entry holds the metadata it extends".into(),
        entry.metadata,
        read::<ConversationMetadata>("metadata", &metadata_full()),
    );
    r.check(
        || "a list entry holds its storage key".into(),
        entry.storage_workspace_key.as_deref(),
        Some("fedcba9876543210"),
    );

    round_trip::<CheckpointFile>(
        r,
        "CheckpointFile full",
        &fill(r#"{"hash":<<A>>,"mode":420}"#, &[("A", HASH_A)]),
    );
    round_trip::<FileBoundary>(r, "FileBoundary full", &file_boundary());
    round_trip::<FileBoundary>(
        r,
        "FileBoundary empty",
        r#"{"files":{},"complete":true,"skipped":[]}"#,
    );
    let boundary: FileBoundary = read("boundary", &file_boundary());
    r.check(
        || "files keep their order".into(),
        boundary
            .files
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        vec!["src/main.rs", "run.sh"],
    );
    round_trip::<FileCheckpoint>(r, "FileCheckpoint full", &file_checkpoint_full());
    round_trip::<FileCheckpoint>(
        r,
        "FileCheckpoint minimal",
        r#"{"id":"cp-2","turnId":1,"messageCount":0,"prompt":"","before":{"files":{},"complete":true,"skipped":[]}}"#,
    );
    round_trip::<RestoreOperation>(
        r,
        "RestoreOperation full",
        &fill(
            r#"{"path":"src/main.rs","target":{"hash":<<B>>,"mode":493},"current":{"hash":<<A>>,"mode":420}}"#,
            &[("A", HASH_A), ("B", HASH_B)],
        ),
    );
    round_trip::<RestoreOperation>(r, "RestoreOperation minimal", r#"{"path":"new.txt"}"#);

    round_trip::<ProjectInstructions>(r, "ProjectInstructions full", PROJECT_INSTRUCTIONS);
    round_trip::<ProjectInstructionsLoadResult>(
        r,
        "ProjectInstructionsLoadResult loaded",
        &fill(
            r#"{"status":"loaded","instructions":<<INSTRUCTIONS>>}"#,
            &[("INSTRUCTIONS", PROJECT_INSTRUCTIONS)],
        ),
    );
    round_trip::<ProjectInstructionsLoadResult>(
        r,
        "ProjectInstructionsLoadResult missing",
        r#"{"status":"missing"}"#,
    );
    round_trip::<ProjectInstructionsLoadResult>(
        r,
        "ProjectInstructionsLoadResult error",
        r#"{"status":"error","path":"/work/app/AGENTS.md","message":"Permission denied."}"#,
    );

    ids!(r, ConversationMessageRole, ["user", "assistant"]);
    report.finish("workspace types");
}

#[test]
fn workbench_values_keep_their_shape() {
    let mut report = Report::default();
    let r = &mut report;

    round_trip::<FileAttachment>(
        r,
        "FileAttachment full",
        &fill(
            r#"{"path":"src/main.rs","content":"fn main() {}","hash":<<A>>}"#,
            &[("A", HASH_A)],
        ),
    );
    round_trip::<FileAttachment>(r, "FileAttachment minimal", r#"{"path":"src/main.rs"}"#);

    round_trip::<QueuedPrompt>(r, "QueuedPrompt full", &queued_prompt());

    round_trip::<PlanFeedbackRequest>(
        r,
        "PlanFeedbackRequest full",
        r#"{"mode":"revise","text":"Use the existing cache."}"#,
    );
    round_trip::<PlanFlowState>(r, "PlanFlowState idle", r#"{"kind":"idle"}"#);
    round_trip::<PlanFlowState>(
        r,
        "PlanFlowState generating",
        r#"{"kind":"generating","originalPrompt":"Add a cache","executionMode":"full-auto","constraints":["no new dependencies"],"planFilePath":"/data/plans/cache.md","currentPlan":"1. Add the cache.","pendingFeedback":{"mode":"constraints","text":"Keep it small."}}"#,
    );
    round_trip::<PlanFlowState>(
        r,
        "PlanFlowState generating, first pass",
        r#"{"kind":"generating","originalPrompt":"Add a cache","executionMode":"suggest","constraints":[],"planFilePath":null,"currentPlan":null,"pendingFeedback":null}"#,
    );
    round_trip::<PlanFlowState>(r, "PlanFlowState awaiting_action", PLAN_AWAITING);
    round_trip::<PlanFlowState>(
        r,
        "PlanFlowState collecting_feedback",
        r#"{"kind":"collecting_feedback","originalPrompt":"Add a cache","executionMode":"auto-edit","constraints":[],"planFilePath":null,"currentPlan":"1. Add the cache.","mode":"revise"}"#,
    );
    round_trip::<PlanFlowState>(
        r,
        "PlanFlowState executing",
        r#"{"kind":"executing","originalPrompt":"Add a cache","executionMode":"auto-edit","constraints":["no new dependencies"],"planFilePath":"/data/plans/cache.md","currentPlan":"1. Add the cache."}"#,
    );
    rejected::<PlanFlowState>(
        r,
        "a plan awaiting action without a plan",
        r#"{"kind":"awaiting_action","originalPrompt":"x","executionMode":"suggest","constraints":[],"planFilePath":null}"#,
    );

    round_trip::<WorkbenchSnapshot>(r, "WorkbenchSnapshot full", &snapshot_full());
    round_trip::<WorkbenchSnapshot>(r, "WorkbenchSnapshot minimal", SNAPSHOT_MIN);
    let snapshot: WorkbenchSnapshot = read("snapshot", &snapshot_full());
    r.check(
        || "pastes are read by placeholder".into(),
        snapshot.pastes,
        vec![(
            "[Pasted Content 1,234 chars]".to_string(),
            vec!["first paste".to_string(), "second paste".to_string()],
        )],
    );
    r.check(|| "events are read".into(), snapshot.events.len(), 2);

    ids!(r, PlanFeedbackMode, ["revise", "constraints"]);
    report.finish("workbench types");
}

#[test]
fn codex_values_keep_their_shape() {
    let mut report = Report::default();
    let r = &mut report;

    let resume = r#"{"jsonFlag":"--experimental-json","image":true,"skipGit":false}"#;
    round_trip::<CodexResumeCapabilities>(r, "CodexResumeCapabilities full", resume);
    round_trip::<CodexCliCapabilities>(
        r,
        "CodexCliCapabilities full",
        &fill(
            r#"{"askForApproval":true,"sandbox":true,"config":true,"fullAuto":false,"image":true,"resume":<<RESUME>>}"#,
            &[("RESUME", resume)],
        ),
    );
    round_trip::<CodexCliCapabilities>(
        r,
        "CodexCliCapabilities minimal",
        r#"{"askForApproval":false,"sandbox":false,"config":false,"fullAuto":false}"#,
    );

    round_trip::<ReasoningEffortCapability>(
        r,
        "ReasoningEffortCapability full",
        r#"{"id":"high","label":"High","description":"Thinks for longer."}"#,
    );
    round_trip::<ReasoningEffortCapability>(
        r,
        "ReasoningEffortCapability null",
        r#"{"id":"low","label":"Low","description":null}"#,
    );

    let model_full = fill(
        r#"{"id":"gpt-5.4","model":"gpt-5.4","label":"GPT-5.4","description":"The default model.","available":true,"hidden":false,"isDefault":true,"defaultReasoningLevel":"medium","supportedReasoningLevels":<<LEVELS>>,"reasoningLevelCount":2,"reasoningControl":{"kind":"levels","levels":<<LEVELS>>,"default":"low","transport":"parameter"},"reasoningPreference":"high","source":"runtime","raw":{"id":"gpt-5.4","displayName":"GPT-5.4","supportedReasoningEfforts":["low","high"]}}"#,
        &[("LEVELS", LEVELS)],
    );
    let model_min = r#"{"id":"gpt-5.2","model":"gpt-5.2","label":"gpt-5.2","description":null,"available":false,"hidden":true,"isDefault":false,"defaultReasoningLevel":null,"supportedReasoningLevels":null,"reasoningLevelCount":null,"source":"fallback","raw":null}"#;
    round_trip::<CodexModelCapability>(r, "CodexModelCapability full", &model_full);
    round_trip::<CodexModelCapability>(r, "CodexModelCapability minimal", model_min);
    round_trip::<CodexModelCapability>(
        r,
        "CodexModelCapability with a plain record",
        &model_min.replace(r#""raw":null"#, r#""raw":"gpt-5.2""#),
    );

    round_trip::<CodexModelCapabilities>(
        r,
        "CodexModelCapabilities full",
        &fill(
            r#"{"status":"ready","source":"runtime","models":[<<MODEL>>,<<MODEL_MIN>>],"discoveredAt":1700000000000,"executable":"/usr/local/bin/codex","error":"The model list was cut short."}"#,
            &[("MODEL", &model_full), ("MODEL_MIN", model_min)],
        ),
    );
    round_trip::<CodexModelCapabilities>(
        r,
        "CodexModelCapabilities minimal",
        r#"{"status":"fallback","source":"fallback","models":[],"discoveredAt":0,"executable":null,"error":null}"#,
    );

    ids!(r, CodexJsonFlag, ["--json", "--experimental-json"]);
    ids!(r, ModelCapabilitySource, ["runtime", "fallback"]);
    ids!(r, ModelCapabilityStatus, ["ready", "fallback"]);
    report.finish("codex types");
}
