//! What the runtime is started with. Ubume passes it in the environment, under the names the
//! harness profile reads (`localHarness/config.ts` `buildHarnessEnv`), so a child of either kind
//! is started the same way.

use ubume_core::Env;
use ubume_core::provider_runtime::local_harness::config::{
    HARNESS_MAX_RSS_BYTES, HarnessProtocol, HarnessThinking, is_level_name,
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
    /// `None` sends nothing, so the server's default applies.
    pub reasoning_effort: Option<String>,
    /// Only the Anthropic messages API reads it.
    pub thinking: HarnessThinking,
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
        let thinking = match env.get("UBUME_DSH_THINKING") {
            None => HarnessThinking::Adaptive,
            Some(name) => HarnessThinking::from_id(name)
                .ok_or_else(|| format!("UBUME_DSH_THINKING names no kind: {name}"))?,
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
                    .filter(|level| is_level_name(level))
                    .map(str::to_string),
                thinking,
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

    #[test]
    fn a_level_is_any_short_name_and_anything_else_is_default() {
        let read = |level: &str, thinking: &str| {
            let mut env = complete();
            env.set("UBUME_DSH_REASONING_EFFORT", level);
            if !thinking.is_empty() {
                env.set("UBUME_DSH_THINKING", thinking);
            }
            RuntimeConfig::from_env(&env).map(|config| config.model)
        };
        for level in ["low", "xhigh", "max", "ultra_2", "a-b"] {
            let model = read(level, "").unwrap();
            assert_eq!(model.reasoning_effort.as_deref(), Some(level));
            assert_eq!(model.thinking, HarnessThinking::Adaptive);
        }
        for level in ["", "High", "a b", "x\"}", &"a".repeat(33)] {
            assert_eq!(read(level, "").unwrap().reasoning_effort, None, "{level}");
        }
        let budget = read("low", "budget").unwrap();
        assert_eq!(budget.thinking, HarnessThinking::Budget);
        assert!(read("low", "some").is_err());
    }
}
