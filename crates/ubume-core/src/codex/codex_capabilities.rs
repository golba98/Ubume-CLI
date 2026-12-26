//! Which options the installed Codex command-line tool accepts, read from its help output.
//! Successful probes are remembered per executable for the life of the process; a failed
//! probe is forgotten so a later call can try again.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, LazyLock, Mutex, PoisonError};
use std::thread;

use regex::Regex;
use serde::{Deserialize, Serialize};
use ubume_text::normalize_line_breaks;

use crate::executables::codex_executable::{
    CapturedProcessOutput, LaunchError, capture_codex_process_output,
};
use crate::host::Host;
use crate::providers::codex_transcript::{strip_ansi, strip_non_printable_controls};

crate::string_enum! {
    /// The option that makes `codex exec resume` write its events as JSON.
    pub enum CodexJsonFlag {
        Json = "--json",
        ExperimentalJson = "--experimental-json",
    }
}

/// What `codex exec resume` accepts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexResumeCapabilities {
    pub json_flag: CodexJsonFlag,
    /// Whether images can be attached.
    pub image: bool,
    /// Whether the check for a Git repository can be skipped.
    pub skip_git: bool,
}

/// The options `codex exec` accepts. Each flag is true when the option appears in the help
/// output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexCliCapabilities {
    pub ask_for_approval: bool,
    pub sandbox: bool,
    pub config: bool,
    pub full_auto: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<bool>,
    /// Present only when a session can be resumed with JSON output, a model and
    /// configuration overrides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume: Option<CodexResumeCapabilities>,
}

/// How long one help command may run, in milliseconds.
const HELP_TIMEOUT_MS: f64 = 5000.0;

const NO_CAPABILITIES: &str = "Unable to determine Codex CLI capabilities from help output.";

fn normalize_help_text(text: &str) -> String {
    normalize_line_breaks(&strip_non_printable_controls(&strip_ansi(text))).to_lowercase()
}

/// A character that may continue an option name: a lower-case ASCII letter, a digit or `-`.
fn is_token_char(scalar: char) -> bool {
    scalar.is_ascii_lowercase() || scalar.is_ascii_digit() || scalar == '-'
}

/// Whether `token` appears in the lower-cased help text as a whole option: not preceded or
/// followed by a letter, digit or hyphen, so hyphenated names such as `--ask-for-approval`
/// are matched whole.
fn has_cli_token(help_text: &str, token: &str) -> bool {
    let token = token.to_lowercase();
    let mut from = 0;
    while let Some(offset) = help_text[from..].find(&token) {
        let start = from + offset;
        let end = start + token.len();
        let before_ok = help_text[..start]
            .chars()
            .next_back()
            .is_none_or(|scalar| !is_token_char(scalar));
        let after_ok = help_text[end..]
            .chars()
            .next()
            .is_none_or(|scalar| !is_token_char(scalar));
        if before_ok && after_ok {
            return true;
        }
        // Try the overlapping occurrences too.
        from = start + help_text[start..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

/// Reads the options from `codex exec --help` and, when given, `codex exec resume --help`.
/// The top-level help is accepted for compatibility but never consulted: an option that
/// only the top level lists does not work with `exec`.
pub fn parse_codex_cli_capabilities(
    exec_help_text: &str,
    _top_level_help_text: &str,
    resume_help_text: &str,
) -> CodexCliCapabilities {
    let exec_help = normalize_help_text(exec_help_text);
    let resume_help = normalize_help_text(resume_help_text);
    let json_flag = if has_cli_token(&resume_help, "--json") {
        Some(CodexJsonFlag::Json)
    } else if has_cli_token(&resume_help, "--experimental-json") {
        Some(CodexJsonFlag::ExperimentalJson)
    } else {
        None
    };
    let resume = json_flag
        .filter(|_| {
            has_cli_token(&resume_help, "--config") && has_cli_token(&resume_help, "--model")
        })
        .map(|json_flag| CodexResumeCapabilities {
            json_flag,
            image: has_cli_token(&resume_help, "--image"),
            skip_git: has_cli_token(&resume_help, "--skip-git-repo-check"),
        });
    CodexCliCapabilities {
        ask_for_approval: has_cli_token(&exec_help, "--ask-for-approval"),
        sandbox: has_cli_token(&exec_help, "--sandbox"),
        config: has_cli_token(&exec_help, "--config") || has_cli_token(&exec_help, "-c"),
        full_auto: has_cli_token(&exec_help, "--full-auto"),
        image: Some(has_cli_token(&exec_help, "--image") || has_cli_token(&exec_help, "-i")),
        resume,
    }
}

/// `/\bresume\b/`: the word `resume` between ASCII word boundaries.
static RESUME_WORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?-u:\b)resume(?-u:\b)").unwrap_or_else(|error| panic!("{error}"))
});

/// A way to run one help command: the arguments after the executable, and its output.
pub type HelpCapture<'a> =
    &'a (dyn Fn(&[String]) -> Result<CapturedProcessOutput, LaunchError> + Sync);

fn to_args(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| (*part).to_string()).collect()
}

/// Runs the help commands through `capture` and reads the options from what they print.
/// `exec --help` and `--help` run side by side; the probe fails only when neither could be
/// run, with the exec command's error. `exec resume --help` is asked only when the exec
/// help mentions `resume`, and its failure just leaves resuming unsupported.
pub fn probe_codex_cli_capabilities(
    capture: HelpCapture<'_>,
) -> Result<CodexCliCapabilities, LaunchError> {
    let exec_args = to_args(&["exec", "--help"]);
    let top_args = to_args(&["--help"]);
    let (exec_help, top_level_help) = thread::scope(|scope| {
        let exec = scope.spawn(|| capture(&exec_args));
        let top = capture(&top_args);
        let exec = exec.join().unwrap_or_else(|_| {
            Err(LaunchError {
                code: None,
                message: NO_CAPABILITIES.to_string(),
            })
        });
        (exec, top)
    });

    if let (Err(error), Err(_)) = (&exec_help, &top_level_help) {
        return Err(error.clone());
    }

    let mut resume_help = String::new();
    if let Ok(exec) = &exec_help
        && RESUME_WORD.is_match(&exec.stdout)
        && let Ok(result) = capture(&to_args(&["exec", "resume", "--help"]))
    {
        resume_help = format!("{}\n{}", result.stdout, result.stderr);
    }
    let joined = |output: &Result<CapturedProcessOutput, LaunchError>| match output {
        Ok(output) => format!("{}\n{}", output.stdout, output.stderr),
        Err(_) => String::new(),
    };
    Ok(parse_codex_cli_capabilities(
        &joined(&exec_help),
        &joined(&top_level_help),
        &resume_help,
    ))
}

type ProbeOutcome = Option<Result<CodexCliCapabilities, LaunchError>>;

/// One probe in flight or finished, shared by every caller asking about the same executable.
#[derive(Default)]
struct ProbeSlot {
    outcome: Mutex<ProbeOutcome>,
    ready: Condvar,
}

impl ProbeSlot {
    fn wait(&self) -> Result<CodexCliCapabilities, LaunchError> {
        let mut outcome = self.outcome.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(result) = outcome.as_ref() {
                return result.clone();
            }
            outcome = self
                .ready
                .wait(outcome)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn settle(&self, result: Result<CodexCliCapabilities, LaunchError>) {
        *self.outcome.lock().unwrap_or_else(PoisonError::into_inner) = Some(result);
        self.ready.notify_all();
    }
}

/// Probe results per executable. Callers asking while a probe runs wait for it; a success
/// stays for the life of the cache, a failure is removed once it is reported.
#[derive(Default)]
pub struct CodexCliCapabilityCache {
    entries: Mutex<HashMap<String, Arc<ProbeSlot>>>,
}

impl CodexCliCapabilityCache {
    /// An empty cache.
    pub fn new() -> CodexCliCapabilityCache {
        CodexCliCapabilityCache::default()
    }

    /// The options `executable` accepts, found with `probe` unless a probe for it has
    /// succeeded or is running.
    pub fn get_with(
        &self,
        executable: &str,
        probe: impl FnOnce() -> Result<CodexCliCapabilities, LaunchError>,
    ) -> Result<CodexCliCapabilities, LaunchError> {
        let (slot, owner) = {
            let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
            match entries.get(executable) {
                Some(slot) => (Arc::clone(slot), false),
                None => {
                    let slot = Arc::new(ProbeSlot::default());
                    entries.insert(executable.to_string(), Arc::clone(&slot));
                    (slot, true)
                }
            }
        };
        if !owner {
            return slot.wait();
        }
        let result = probe();
        if result.is_err() {
            let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
            if entries
                .get(executable)
                .is_some_and(|current| Arc::ptr_eq(current, &slot))
            {
                entries.remove(executable);
            }
        }
        slot.settle(result.clone());
        result
    }

    /// Forgets every remembered result.
    pub fn clear(&self) {
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

/// The process-wide cache behind [`get_codex_cli_capabilities`]: it only spares repeated help
/// commands for the same executable.
static CAPABILITY_CACHE: LazyLock<CodexCliCapabilityCache> =
    LazyLock::new(CodexCliCapabilityCache::new);

/// The options the Codex at `executable` accepts, from its help output. Probes are shared
/// per executable for the life of the process; a failed probe is not remembered.
pub fn get_codex_cli_capabilities(
    executable: &str,
    host: &Host,
) -> Result<CodexCliCapabilities, LaunchError> {
    CAPABILITY_CACHE.get_with(executable, || {
        probe_codex_cli_capabilities(&|args: &[String]| {
            capture_codex_process_output(executable, args, HELP_TIMEOUT_MS, host)
        })
    })
}

/// Forgets every probe result [`get_codex_cli_capabilities`] remembered.
pub fn reset_codex_cli_capability_cache_for_tests() {
    CAPABILITY_CACHE.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps(
        ask: bool,
        sandbox: bool,
        config: bool,
        full_auto: bool,
        image: bool,
    ) -> CodexCliCapabilities {
        CodexCliCapabilities {
            ask_for_approval: ask,
            sandbox,
            config,
            full_auto,
            image: Some(image),
            resume: None,
        }
    }

    #[test]
    fn detects_exec_help_flags_and_strips_ansi_noise() {
        let capabilities = parse_codex_cli_capabilities(
            "\u{1B}[32mOptions:\u{1B}[0m\n  --ask-for-approval <policy>\n  --sandbox <mode>\n  -c, --config <key=value>\n  -i, --image <file>\n",
            "Global options:\n  --ask-for-approval <policy>\n",
            "",
        );
        assert_eq!(capabilities, caps(true, true, true, false, true));
    }

    #[test]
    fn does_not_promote_top_level_approval_flags_into_exec_capabilities() {
        let capabilities = parse_codex_cli_capabilities(
            "Usage: codex exec [OPTIONS]\n  --sandbox <mode>\n  --full-auto\n",
            "Global options:\n  --ask-for-approval <policy>\n  --sandbox <mode>\n  --full-auto\n",
            "",
        );
        assert_eq!(capabilities, caps(false, true, false, true, false));
    }

    #[test]
    fn requires_exact_option_tokens_instead_of_prose_guesses() {
        let capabilities = parse_codex_cli_capabilities(
            "This build documents ask-for-approval compatibility in prose only.\nIt also mentions sandbox_mode in config docs.\n",
            "Use full auto mode for trusted environments.\n",
            "",
        );
        assert_eq!(capabilities, caps(false, false, false, false, false));
    }

    #[test]
    fn serializes_as_the_reference_object() {
        let capabilities = caps(true, false, true, false, true);
        assert_eq!(
            ubume_json::to_string(&capabilities).unwrap(),
            r#"{"askForApproval":true,"sandbox":false,"config":true,"fullAuto":false,"image":true}"#
        );
    }

    #[test]
    fn a_failed_probe_is_forgotten_and_a_success_is_kept() {
        let cache = CodexCliCapabilityCache::new();
        let failure = LaunchError {
            code: Some("ENOENT".into()),
            message: "missing".into(),
        };
        assert_eq!(
            cache.get_with("codex", || Err(failure.clone())),
            Err(failure)
        );
        let found = caps(false, false, true, false, true);
        assert_eq!(
            cache.get_with("codex", || Ok(found.clone())),
            Ok(found.clone())
        );
        assert_eq!(
            cache.get_with("codex", || panic!(
                "a remembered success is not probed again"
            )),
            Ok(found)
        );
    }

    #[test]
    fn concurrent_callers_share_one_probe() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let cache = Arc::new(CodexCliCapabilityCache::new());
        let calls = Arc::new(AtomicUsize::new(0));
        let found = caps(true, true, true, true, true);
        let workers: Vec<_> = (0..4)
            .map(|_| {
                let cache = Arc::clone(&cache);
                let calls = Arc::clone(&calls);
                let found = found.clone();
                thread::spawn(move || {
                    cache.get_with("codex", || {
                        calls.fetch_add(1, Ordering::SeqCst);
                        thread::sleep(std::time::Duration::from_millis(50));
                        Ok(found)
                    })
                })
            })
            .collect();
        for worker in workers {
            assert_eq!(worker.join().unwrap(), Ok(found.clone()));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn the_probe_fails_only_when_neither_help_command_runs() {
        let missing = LaunchError {
            code: Some("ENOENT".into()),
            message: "spawn codex ENOENT".into(),
        };
        let failing = |_: &[String]| Err(missing.clone());
        assert_eq!(probe_codex_cli_capabilities(&failing), Err(missing.clone()));

        let only_top = |args: &[String]| {
            if args.len() == 1 {
                Ok(CapturedProcessOutput {
                    exit_code: Some(0),
                    stdout: "--sandbox".into(),
                    stderr: String::new(),
                })
            } else {
                Err(missing.clone())
            }
        };
        assert_eq!(
            probe_codex_cli_capabilities(&only_top),
            Ok(caps(false, false, false, false, false))
        );
    }

    #[test]
    fn resume_help_is_read_only_when_exec_help_mentions_resume() {
        use std::sync::Mutex;
        let asked = Mutex::new(Vec::new());
        let capture = |args: &[String]| {
            asked.lock().unwrap().push(args.join(" "));
            let stdout = match args.join(" ").as_str() {
                "exec --help" => "Commands:\n  resume  Resume a session\n  -c, --config\n",
                "exec resume --help" => {
                    "  --json\n  -c, --config <k=v>\n  -m, --model <M>\n  --skip-git-repo-check\n"
                }
                _ => "",
            };
            Ok(CapturedProcessOutput {
                exit_code: Some(0),
                stdout: stdout.into(),
                stderr: String::new(),
            })
        };
        let found = probe_codex_cli_capabilities(&capture).unwrap();
        assert_eq!(
            found.resume,
            Some(CodexResumeCapabilities {
                json_flag: CodexJsonFlag::Json,
                image: false,
                skip_git: true,
            })
        );
        let mut asked = asked.into_inner().unwrap();
        asked.sort();
        assert_eq!(asked, ["--help", "exec --help", "exec resume --help"]);
    }
}
