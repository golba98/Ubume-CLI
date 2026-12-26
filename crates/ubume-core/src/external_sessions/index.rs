//! The entry points for native sessions: listing and reading each source's store, turning a
//! native transcript into Ubume conversation messages ("continue in Ubume"), and building the
//! `claude --resume` / `codex resume` / `agy --conversation` / `vibe --resume` launch in the
//! session's own folder.

use indexmap::IndexMap;
use ubume_text::js;

use crate::executables::antigravity_executable::{VerifyAgyOptions, verify_agy_executable};
use crate::executables::codex_executable::resolve_codex_executable;
use crate::executables::executable_resolver::{
    AgyResolveOptions, CachedExecutableOptions, VibeResolveOptions, resolve_agy_executable,
    resolve_claude_executable, resolve_vibe_executable,
};
use crate::host::Host;
use crate::process::process_validation::RealFiles;
use crate::provider_launcher::types::ProviderId;
use crate::workspace::conversation_store::{ConversationMessage, ConversationMessageRole};

use super::antigravity_sessions::{list_antigravity_sessions, read_antigravity_transcript};
use super::claude_sessions::{list_claude_sessions, read_claude_transcript};
use super::codex_sessions::{list_codex_sessions, read_codex_transcript};
use super::store_io::{ExternalSessionContext, fs_path};
use super::types::{
    ExternalSessionScope, ExternalSessionSource, ExternalSessionSummary, ExternalTranscript,
    ExternalTranscriptEntryKind, ExternalTranscriptEntryStatus, external_source_label,
    is_safe_native_session_id,
};
use super::vibe_sessions::{list_vibe_sessions, read_vibe_transcript};

/// Native sessions for one tool, newest first. The stores are only read; a missing store
/// gives no sessions. Only an unreadable Mistral Vibe configuration or session folder is an
/// error.
pub fn list_external_sessions(
    source: ExternalSessionSource,
    scope: &ExternalSessionScope,
    context: &ExternalSessionContext<'_>,
) -> Result<Vec<ExternalSessionSummary>, String> {
    Ok(match source {
        ExternalSessionSource::Claude => list_claude_sessions(scope, context),
        ExternalSessionSource::Codex => list_codex_sessions(scope, context),
        ExternalSessionSource::Google | ExternalSessionSource::Antigravity => {
            list_antigravity_sessions(scope, context)
        }
        ExternalSessionSource::Vibe => return list_vibe_sessions(scope, context),
    })
}

/// Reads a native session's transcript for display. The entries describe what happened; they
/// are not live tool state.
pub fn read_external_transcript(
    summary: &ExternalSessionSummary,
    context: &ExternalSessionContext<'_>,
) -> Result<ExternalTranscript, String> {
    match summary.source {
        ExternalSessionSource::Claude => read_claude_transcript(summary, context.host),
        ExternalSessionSource::Codex => read_codex_transcript(summary, context.host),
        ExternalSessionSource::Google | ExternalSessionSource::Antigravity => {
            Ok(read_antigravity_transcript(summary, context))
        }
        ExternalSessionSource::Vibe => read_vibe_transcript(summary, context.host),
    }
}

/// A native tool started to resume a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalResumeLaunch {
    /// The tool's name as the user knows it.
    pub display_name: String,
    /// The executable to start.
    pub executable: String,
    /// The arguments that resume the session.
    pub args: Vec<String>,
    /// The folder the session was started in, where the tool looks it up.
    pub cwd: String,
}

/// A resume launch, or the reason none can be built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternalResumeLaunchResult {
    /// The launch to start.
    Launch(ExternalResumeLaunch),
    /// No launch: `message` tells the user why.
    Refused { message: String },
}

/// Provider executables configured in `providers.json`, used before the environment
/// overrides and `PATH`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExternalSessionExecutablePaths {
    /// The configured Claude Code executable.
    pub claude: Option<String>,
    /// The configured Codex executable.
    pub codex: Option<String>,
    /// The configured Antigravity (`agy`) executable.
    pub antigravity: Option<String>,
}

/// Finds a native tool's executable; an error stops the launch.
pub type ResolveExecutableFn<'a> = &'a dyn Fn(ExternalSessionSource) -> Result<String, String>;

/// The options of [`build_external_resume_launch`].
#[derive(Clone, Default)]
pub struct ResumeLaunchOptions<'a> {
    /// The current folder. Kept for callers; a session's unknown original folder is never
    /// guessed from it.
    pub fallback_cwd: String,
    /// Executables configured in `providers.json`.
    pub configured_paths: ExternalSessionExecutablePaths,
    /// Finds the executable; the provider runtimes' lookup when absent.
    pub resolve_executable: Option<ResolveExecutableFn<'a>>,
    /// Whether a folder exists; the file system is asked when absent.
    pub folder_exists: Option<&'a dyn Fn(&str) -> bool>,
}

fn resume_args(summary: &ExternalSessionSummary) -> Vec<String> {
    let flag = match summary.source {
        ExternalSessionSource::Claude | ExternalSessionSource::Vibe => "--resume",
        ExternalSessionSource::Codex => "resume",
        ExternalSessionSource::Google | ExternalSessionSource::Antigravity => "--conversation",
    };
    vec![flag.to_string(), summary.id.clone()]
}

/// Finds a native tool the way the provider runtimes do: a configured path first, then
/// `CLAUDE_EXECUTABLE` / `CODEX_EXECUTABLE` / `AGY_EXECUTABLE` / `VIBE_EXECUTABLE`, then
/// `PATH`. An Antigravity executable is checked to be `agy`.
fn resolve_source_executable(
    source: ExternalSessionSource,
    cwd: &str,
    configured: &ExternalSessionExecutablePaths,
    host: &Host,
) -> Result<String, String> {
    match source {
        ExternalSessionSource::Claude => resolve_claude_executable(
            CachedExecutableOptions {
                configured_path: configured.claude.as_deref(),
                ..CachedExecutableOptions::default()
            },
            host,
            &RealFiles,
        ),
        ExternalSessionSource::Codex => resolve_codex_executable(
            CachedExecutableOptions {
                configured_path: configured.codex.as_deref(),
                ..CachedExecutableOptions::default()
            },
            host,
            &RealFiles,
        ),
        ExternalSessionSource::Google | ExternalSessionSource::Antigravity => {
            let executable = resolve_agy_executable(
                AgyResolveOptions {
                    cwd: Some(cwd),
                    configured_path: configured.antigravity.as_deref(),
                    run_command: None,
                },
                host,
                &RealFiles,
            )?;
            verify_agy_executable(
                &executable,
                &VerifyAgyOptions {
                    cwd: cwd.to_string(),
                    ..VerifyAgyOptions::default()
                },
                host,
            )?;
            Ok(executable)
        }
        ExternalSessionSource::Vibe => {
            resolve_vibe_executable(VibeResolveOptions::default(), host, &RealFiles)?
                .ok_or_else(|| "Mistral Vibe executable is unavailable.".to_string())
        }
    }
}

fn is_directory(path: &str, host: &Host) -> bool {
    !path.contains('\0')
        && std::fs::metadata(fs_path(host, path)).is_ok_and(|metadata| metadata.is_dir())
}

/// Builds the native resume launch in the session's recorded folder. An unsafe identifier, an
/// unrecorded or relative folder, or a folder that no longer exists is refused with a
/// message; a failure to find the executable is an error.
pub fn build_external_resume_launch(
    summary: &ExternalSessionSummary,
    options: &ResumeLaunchOptions<'_>,
    host: &Host,
) -> Result<ExternalResumeLaunchResult, String> {
    let display_name = external_source_label(summary.source);
    if !is_safe_native_session_id(&summary.id) {
        return Ok(ExternalResumeLaunchResult::Refused {
            message: "The native session identifier is invalid. Open its transcript for viewing."
                .to_string(),
        });
    }
    // Claude Code looks sessions up by the project folder they were started in.
    let cwd = match summary.cwd.as_deref() {
        Some(cwd) if !cwd.is_empty() && host.flavor().is_absolute(cwd) => cwd,
        _ => {
            return Ok(ExternalResumeLaunchResult::Refused {
                message: format!(
                    "{display_name} resumes a session from its original folder, which this session does not record."
                ),
            });
        }
    };
    let exists = match options.folder_exists {
        Some(folder_exists) => folder_exists(cwd),
        None => is_directory(cwd, host),
    };
    if !exists {
        return Ok(ExternalResumeLaunchResult::Refused {
            message: format!("The session's folder no longer exists: {cwd}"),
        });
    }
    let executable = match options.resolve_executable {
        Some(resolve) => resolve(summary.source)?,
        None => resolve_source_executable(summary.source, cwd, &options.configured_paths, host)?,
    };
    Ok(ExternalResumeLaunchResult::Launch(ExternalResumeLaunch {
        display_name: display_name.to_string(),
        executable,
        args: resume_args(summary),
        cwd: cwd.to_string(),
    }))
}

/// Imported history is replayed to the provider on every turn, so it is kept bounded.
pub const DEFAULT_MAX_CHARS: usize = 200_000;

/// The Ubume provider that talks to each native tool, including the Antigravity alias.
pub fn external_provider_id(source: ExternalSessionSource) -> ProviderId {
    match source {
        ExternalSessionSource::Claude => ProviderId::Anthropic,
        ExternalSessionSource::Codex => ProviderId::Openai,
        ExternalSessionSource::Google | ExternalSessionSource::Antigravity => ProviderId::Google,
        ExternalSessionSource::Vibe => ProviderId::Mistral,
    }
}

/// The options of [`external_transcript_to_conversation_messages`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConversionOptions {
    /// The most UTF-16 units of history kept; [`DEFAULT_MAX_CHARS`] when absent.
    pub max_chars: Option<usize>,
    /// Whether each tool call's text is kept in the reply as a fenced block.
    pub include_tool_details: bool,
}

fn tool_name(title: &str) -> String {
    let first = title.split(" · ").next().unwrap_or("");
    let trimmed = js::trim(first);
    if trimmed.is_empty() {
        "Tool".to_string()
    } else {
        trimmed.to_string()
    }
}

fn format_tool_counts(counts: &IndexMap<String, usize>) -> String {
    let names: Vec<String> = counts
        .iter()
        .map(|(name, count)| {
            if *count > 1 {
                format!("{name} ×{count}")
            } else {
                name.clone()
            }
        })
        .collect();
    format!("Tools used: {}", names.join(", "))
}

fn message(role: ConversationMessageRole, content: String) -> ConversationMessage {
    ConversationMessage {
        generation_metadata: None,
        role,
        content,
        activity_summary: None,
        submitted_content: None,
        turn_id: None,
        created_at: None,
    }
}

fn longest_backtick_run(text: &str) -> usize {
    let mut longest = 0;
    let mut run = 0;
    for character in text.chars() {
        if character == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    longest
}

/// Turns a native transcript into Ubume conversation messages: prompts and replies alternate
/// as user and assistant messages, tool calls are folded into the reply's activity summary
/// (and, when asked, kept as fenced text), and notes are dropped. The oldest turns are
/// dropped whole to fit the size limit, so the kept history still starts with a prompt.
pub fn external_transcript_to_conversation_messages(
    transcript: &ExternalTranscript,
    options: ConversionOptions,
) -> Vec<ConversationMessage> {
    use ConversationMessageRole::{Assistant, User};
    let mut messages: Vec<ConversationMessage> = Vec::new();
    let mut tools: IndexMap<String, usize> = IndexMap::new();
    let flush_tools = |messages: &mut Vec<ConversationMessage>,
                       tools: &mut IndexMap<String, usize>| {
        if tools.is_empty() {
            return;
        }
        let summary = format_tool_counts(tools);
        match messages.last_mut() {
            Some(last) if last.role == Assistant => last.activity_summary = Some(summary),
            _ => {
                let mut reply =
                    message(Assistant, "[No reply text; tool activity only]".to_string());
                reply.activity_summary = Some(summary);
                messages.push(reply);
            }
        }
        tools.clear();
    };

    for entry in &transcript.entries {
        match entry.kind {
            ExternalTranscriptEntryKind::User => {
                flush_tools(&mut messages, &mut tools);
                match messages.last_mut() {
                    Some(last) if last.role == User => {
                        last.content = format!("{}\n\n{}", last.content, entry.text);
                    }
                    _ => messages.push(message(User, entry.text.clone())),
                }
            }
            ExternalTranscriptEntryKind::Assistant => match messages.last_mut() {
                Some(last) if last.role == Assistant => {
                    last.content = format!("{}\n\n{}", last.content, entry.text);
                }
                _ => messages.push(message(Assistant, entry.text.clone())),
            },
            ExternalTranscriptEntryKind::Tool => {
                let suffix = match entry.status {
                    Some(ExternalTranscriptEntryStatus::Failed) => " (failed)",
                    Some(ExternalTranscriptEntryStatus::Interrupted) => " (interrupted)",
                    _ => "",
                };
                *tools
                    .entry(format!("{}{suffix}", tool_name(&entry.title)))
                    .or_default() += 1;
                if options.include_tool_details {
                    let fence = "`".repeat(3.max(longest_backtick_run(&entry.text) + 1));
                    let status = entry.status.map_or("outcome unknown", |status| status.id());
                    let detail = format!(
                        "Historical tool · {} · {status}\n\n{fence}text\n{}\n{fence}",
                        entry.title, entry.text
                    );
                    match messages.last_mut() {
                        Some(last) if last.role == Assistant => {
                            last.content.push_str("\n\n");
                            last.content.push_str(&detail);
                        }
                        _ => messages.push(message(Assistant, detail)),
                    }
                }
            }
            ExternalTranscriptEntryKind::Note => {}
        }
    }
    flush_tools(&mut messages, &mut tools);

    let max_chars = options.max_chars.unwrap_or(DEFAULT_MAX_CHARS);
    let length = |message: &ConversationMessage| js::utf16_len(&message.content);
    let mut total: usize = messages.iter().map(length).sum();
    let mut omitted = 0;
    // Whole turns are dropped from the front so the kept history still starts with a prompt.
    while total > max_chars && messages.len() > 2 {
        total -= length(&messages.remove(0));
        omitted += 1;
        while messages.len() > 1 && messages[0].role != User {
            total -= length(&messages.remove(0));
            omitted += 1;
        }
    }
    if omitted > 0
        && let Some(first) = messages.first_mut()
    {
        first.content = format!(
            "[Imported from {} session {}; {omitted} earlier messages omitted]\n\n{}",
            external_source_label(transcript.summary.source),
            transcript.summary.id,
            first.content
        );
    }
    messages
}
