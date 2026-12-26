//! What the runtime is started with. Ubume passes it in the environment, under the names the
//! harness profile reads (`localHarness/config.ts` `buildHarnessEnv`), so a child of either kind
//! is started the same way.

use ubume_core::Env;
use ubume_core::provider_runtime::local_harness::config::{
    HARNESS_MAX_RSS_BYTES, HarnessProtocol, HarnessReasoningEffort,
};
use ubume_core::provider_runtime::local_harness::runtime::PROTOCOL_ENV;

use crate::sandbox::SandboxMode;

ubume_core::string_enum! {
    /// Whether the person may be asked to approve an operation.
    pub enum ApprovalPolicy {
        Ask = "ask",
        /// Whatever would need approval is refused without asking.
        Never = "never",
    }
}

/// The model server and what the model can do.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelConfig {
    pub protocol: HarnessProtocol,
    /// Without a trailing slash.
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub context_window: u64,
    pub max_tokens: u64,
    pub streaming: bool,
    pub tools: bool,
    pub vision: bool,
    pub reasoning_effort: Option<HarnessReasoningEffort>,
}

/// Everything the runtime is started with.
#[derive(Debug, Clone, PartialEq)]
pub struct RuntimeConfig {
    /// The folder this runtime keeps its files in: `DSH_HOME`.
    pub home: String,
    pub sandbox: SandboxMode,
    pub approvals: ApprovalPolicy,
    pub model: ModelConfig,
    /// The resident memory at which the process ends itself.
    pub max_rss_bytes: u64,
}

impl RuntimeConfig {
    /// Reads the configuration. A missing or malformed value is an error: starting with a guess
    /// could mean the wrong server, or more access than was chosen.
    pub fn from_env(env: &Env) -> Result<RuntimeConfig, String> {
        let text = |name: &str| {
            env.get(name)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
                .ok_or_else(|| format!("{name} is not set"))
        };
        let number = |name: &str| {
            text(name)?
                .parse::<u64>()
                .ok()
                .filter(|value| *value > 0)
                .ok_or_else(|| format!("{name} must be a positive whole number"))
        };
        let mode = text("DSH_PERMISSION_MODE")?;
        let approvals = text("UBUME_DSH_APPROVAL_POLICY")?;
        let protocol = match env.get(PROTOCOL_ENV) {
            None | Some("openai-completions") => HarnessProtocol::OpenaiCompletions,
            Some("anthropic-messages") => HarnessProtocol::AnthropicMessages,
            Some(other) => return Err(format!("{PROTOCOL_ENV} names no protocol: {other}")),
        };
        Ok(RuntimeConfig {
            home: text("DSH_HOME")?,
            sandbox: SandboxMode::from_id(&mode)
                .ok_or_else(|| format!("DSH_PERMISSION_MODE names no mode: {mode}"))?,
            approvals: ApprovalPolicy::from_id(&approvals)
                .ok_or_else(|| format!("UBUME_DSH_APPROVAL_POLICY names no policy: {approvals}"))?,
            model: ModelConfig {
                protocol,
                base_url: text("UBUME_DSH_BASE_URL")?,
                api_key: env.get("UBUME_DSH_API_KEY").unwrap_or("").to_string(),
                model: text("UBUME_DSH_MODEL")?,
                context_window: number("UBUME_DSH_CONTEXT_WINDOW")?,
                max_tokens: number("UBUME_DSH_MAX_TOKENS")?,
                streaming: env.get("UBUME_DSH_STREAMING") != Some("0"),
                tools: env.get("UBUME_DSH_TOOLS") != Some("0"),
                vision: env.get("UBUME_DSH_VISION") == Some("1"),
                reasoning_effort: env
                    .get("UBUME_DSH_REASONING_EFFORT")
                    .and_then(HarnessReasoningEffort::from_id),
            },
            max_rss_bytes: number("UBUME_DSH_MAX_RSS_BYTES").unwrap_or(HARNESS_MAX_RSS_BYTES),
        })
    }
}

#[cfg(test)]
mod tests {
    use ubume_core::Platform;

    use super::*;

    fn complete() -> Env {
        Env::from_pairs(
            Platform::Linux,
            [
                ("DSH_HOME", "/home"),
                ("DSH_PERMISSION_MODE", "workspace-write"),
                ("UBUME_DSH_APPROVAL_POLICY", "ask"),
                ("UBUME_DSH_BASE_URL", "http://127.0.0.1:1234/v1"),
                ("UBUME_DSH_MODEL", "model"),
                ("UBUME_DSH_CONTEXT_WINDOW", "32768"),
                ("UBUME_DSH_MAX_TOKENS", "8192"),
            ],
        )
    }

    #[test]
    fn a_complete_environment_is_read() {
        let config = RuntimeConfig::from_env(&complete()).unwrap();
        assert_eq!(config.sandbox, SandboxMode::WorkspaceWrite);
        assert_eq!(config.approvals, ApprovalPolicy::Ask);
        assert_eq!(config.model.protocol, HarnessProtocol::OpenaiCompletions);
        assert!(config.model.streaming && config.model.tools && !config.model.vision);
        assert_eq!(config.max_rss_bytes, HARNESS_MAX_RSS_BYTES);
    }

    #[test]
    fn missing_or_unknown_access_settings_stop_the_start() {
        for (name, value) in [
            ("DSH_PERMISSION_MODE", ""),
            ("DSH_PERMISSION_MODE", "everything"),
            ("UBUME_DSH_APPROVAL_POLICY", ""),
            ("UBUME_DSH_APPROVAL_POLICY", "always"),
            ("UBUME_DSH_PROTOCOL", "other"),
            ("DSH_HOME", ""),
        ] {
            let mut env = complete();
            env.set(name, value);
            let error = RuntimeConfig::from_env(&env).unwrap_err();
            assert!(error.contains(name), "{name}={value}: {error}");
        }
    }
}
