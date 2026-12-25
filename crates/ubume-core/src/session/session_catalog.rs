//! The resume catalog: every conversation Ubume can offer for `/resume`.
//!
//! Owned Ubume conversations live under the data dir, keyed by workspace (see
//! `workspace::app_data`), and external CLIs (Codex, Claude Code, Google, Mistral Vibe) expose
//! their own session stores. [`list_session_catalog`] merges both into one sorted list, with
//! native sessions already linked to an owned conversation hidden, and reports per-source
//! errors instead of hiding the chats that did load.
//!
//! Beyond listing, this module decides whether a saved conversation's provider route can be
//! restored as-is ([`assess_saved_route`]), imports native transcripts into the owned store
//! ([`import_native_conversation`]), and builds the relaunch plan for resuming a chat in a
//! different workspace ([`create_session_workspace_relaunch`]).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::sync::{Arc, Mutex};

use indexmap::IndexSet;
use serde::Serialize;
use ubume_text::js;

use crate::clock::Clock;
use crate::config::launch_args::parse_launch_args;
use crate::external_sessions::index::{
    ConversionOptions, external_provider_id, external_transcript_to_conversation_messages,
    list_external_sessions,
};
use crate::external_sessions::store_io::ExternalSessionContext;
use crate::external_sessions::types::{
    EXTERNAL_SESSION_SOURCES, ExternalSessionOptions, ExternalSessionScope, ExternalSessionSource,
    ExternalSessionSummary, ExternalTranscript,
};
use crate::host::Host;
use crate::models::model_selection::is_catalog_model_unavailable;
use crate::provider_launcher::provider_identity::{
    LEGACY_GOOGLE_MESSAGE, resolve_provider_identity,
};
use crate::provider_launcher::registry::is_known_provider_id;
use crate::provider_launcher::types::{LocalBackendId, ProviderId};
use crate::provider_runtime::registry::{is_provider_routable_in_ubume, provider_backend_kind};
use crate::provider_runtime::types::{ProviderModelDiscoveryResult, ProviderRoute, RouteReadiness};
use crate::session::conversation::{
    ResumeRouteMetadata, build_resumed_provider_route, conversation_messages_to_timeline,
};
use crate::session::event_ids::EventIds;
use crate::session::plan_flow::create_initial_plan_flow_state;
use crate::session::types::UiState;
use crate::session::workbench::WorkbenchSnapshot;
use crate::workspace::app_data::{
    resolve_legacy_codexa_data_dir, resolve_ubume_data_dir, workspace_storage_key,
};
use crate::workspace::conversation_store::{
    ConversationListEntry, ConversationMetadata, ConversationRecord, ConversationRoute,
    ConversationStore, ConversationStoreOptions,
};
use crate::workspace::launch_context::{
    LaunchContext, LaunchKind, WorkspaceRelaunchPlan, create_workspace_relaunch_plan,
};
use crate::workspace::workspace_root::{canonical_workspace_root, same_folder};

/// Which chats a catalog covers: those of one workspace, or every workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionScope {
    /// Only the active workspace's chats.
    Workspace,
    /// Every workspace's chats.
    All,
}

/// An owned Ubume conversation, named by where it is saved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UbumeSessionRef {
    /// The conversation's id.
    pub conversation_id: String,
    /// The workspace folder it belongs to, when known.
    pub workspace_root: Option<String>,
    /// The storage key of its workspace: 16 lowercase hexadecimal digits.
    pub workspace_key: String,
}

/// A session of a native tool, named by the tool and its own id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeSessionRef {
    /// The tool that holds the session.
    pub source: ExternalSessionSource,
    /// The tool's own name for the session.
    pub session_id: String,
    /// The folder the session ran in, when known.
    pub workspace_root: Option<String>,
}

/// Which session a catalog entry stands for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind")]
pub enum SessionRef {
    /// A conversation saved by Ubume.
    #[serde(rename = "ubume")]
    Ubume(UbumeSessionRef),
    /// A session kept by a native tool.
    #[serde(rename = "native")]
    Native(NativeSessionRef),
}

/// Where a catalog entry comes from: Ubume's own store or a native tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionSource {
    /// Saved by Ubume.
    Ubume,
    /// Kept by a native tool.
    External(ExternalSessionSource),
}

impl SessionSource {
    /// The source as saved and shown: `ubume` or the tool's id.
    pub fn id(self) -> &'static str {
        match self {
            SessionSource::Ubume => "ubume",
            SessionSource::External(source) => source.id(),
        }
    }
}

impl Serialize for SessionSource {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.id())
    }
}

crate::string_enum! {
    /// What the picker can do with a catalog entry.
    pub enum SessionAction {
        View = "view",
        Resume = "resume",
        Native = "native",
        Continue = "continue",
    }
}

/// One line of the resume picker.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSummary {
    /// A key unique in the catalog: `ubume:<workspace key>:<id>` or `native:<tool>:<id>:<folder>`.
    pub key: String,
    /// Which session the entry stands for.
    #[serde(rename = "ref")]
    pub session_ref: SessionRef,
    /// Whether Ubume or a native tool holds it.
    pub source: SessionSource,
    /// The provider it belongs to, as an id.
    pub provider_id: Option<String>,
    /// The workspace folder, when known.
    pub workspace_root: Option<String>,
    /// The model it last used.
    pub model_id: Option<String>,
    /// The local server it last used.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_backend: Option<LocalBackendId>,
    /// The title shown in the picker.
    pub title: String,
    /// An ISO timestamp; the picker sorts on it.
    pub updated_at: String,
    /// How many messages it holds, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_count: Option<u64>,
    /// What the picker offers for it.
    pub actions: Vec<SessionAction>,
    /// The saved conversation, for an owned entry.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conversation: Option<ConversationListEntry>,
    /// The native session, for a native entry.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<ExternalSessionSummary>,
}

/// The catalog and what went wrong while building it.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionCatalogResult {
    /// Newest first.
    pub sessions: Vec<SessionSummary>,
    /// One message per source that could not be read, without repeats.
    pub errors: Vec<String>,
}

/// Lists one native tool's sessions; the real listing, or a stand-in for tests. It runs on a
/// worker thread, one per source.
pub type ExternalLoader<'a> = &'a (
        dyn Fn(
    ExternalSessionSource,
    &ExternalSessionScope,
) -> Result<Vec<ExternalSessionSummary>, String>
            + Sync
    );

/// What [`list_session_catalog`] reads from, when not the usual places.
#[derive(Default)]
pub struct SessionCatalogOptions<'a> {
    /// The app's data folder; by default the host's.
    pub data_dir: Option<String>,
    /// The previous app name's data folder; by default the host's.
    pub legacy_data_dir: Option<String>,
    /// Lists a native tool's sessions; by default the real listing.
    pub load_external: Option<ExternalLoader<'a>>,
    /// Which native tools to list, in order; by default every offered tool.
    pub sources: Option<Vec<ExternalSessionSource>>,
}

fn is_absolute(host: &Host, path: &str) -> bool {
    host.flavor().is_absolute(path)
}

/// The catalog entry for a saved conversation of the workspace stored under `key`.
pub fn conversation_summary(
    entry: &ConversationListEntry,
    workspace: Option<&str>,
    key: &str,
    host: &Host,
) -> SessionSummary {
    let metadata = &entry.metadata;
    let has_folder =
        workspace.is_some_and(|folder| !folder.is_empty() && is_absolute(host, folder));
    SessionSummary {
        key: format!("ubume:{key}:{}", metadata.id),
        session_ref: SessionRef::Ubume(UbumeSessionRef {
            conversation_id: metadata.id.clone(),
            workspace_root: workspace.map(str::to_string),
            workspace_key: key.to_string(),
        }),
        source: SessionSource::Ubume,
        provider_id: match metadata.provider_id.as_deref() {
            Some("antigravity") => Some("google".to_string()),
            other => other.map(str::to_string),
        },
        workspace_root: workspace.map(str::to_string),
        model_id: Some(metadata.model_id.clone()),
        local_backend: metadata.local_backend,
        title: metadata.title.clone(),
        updated_at: metadata
            .last_activity_at
            .clone()
            .unwrap_or_else(|| metadata.updated_at.clone()),
        message_count: Some(metadata.message_count),
        actions: if has_folder {
            vec![SessionAction::View, SessionAction::Resume]
        } else {
            vec![SessionAction::View]
        },
        conversation: Some(entry.clone()),
        native: None,
    }
}

/// `canonicalWorkspaceRoot`, asked once per distinct folder in one pass.
struct CanonicalRoots<'a> {
    host: &'a Host,
    known: HashMap<String, String>,
}

impl<'a> CanonicalRoots<'a> {
    fn new(host: &'a Host) -> Self {
        CanonicalRoots {
            host,
            known: HashMap::new(),
        }
    }

    fn of(&mut self, folder: &str) -> String {
        if let Some(root) = self.known.get(folder) {
            return root.clone();
        }
        let root = canonical_workspace_root(folder, self.host);
        self.known.insert(folder.to_string(), root.clone());
        root
    }
}

/// The key a native session is linked by: its tool (the old Antigravity name counts as
/// Google), its id and its canonical folder.
fn native_key(
    roots: &mut CanonicalRoots<'_>,
    source: &str,
    id: &str,
    folder: Option<&str>,
) -> String {
    let source = if source == "antigravity" {
        "google"
    } else {
        source
    };
    let folder = match folder {
        Some(folder) if !folder.is_empty() => roots.of(folder),
        _ => String::new(),
    };
    format!("{source}:{id}:{folder}")
}

/// Merges owned conversations and native sessions into one newest-first list.
///
/// A native session already linked to an owned conversation of the same folder (as an import
/// source or a continuing session) is hidden, as is a repeat of an owned conversation or of a
/// native session. Entries with equal times are ordered by key.
pub fn merge_session_summaries(
    conversations: &[SessionSummary],
    native: &[ExternalSessionSummary],
    host: &Host,
) -> Vec<SessionSummary> {
    let mut roots = CanonicalRoots::new(host);
    let mut linked: HashSet<String> = HashSet::new();
    for summary in conversations {
        let Some(entry) = &summary.conversation else {
            continue;
        };
        let metadata = &entry.metadata;
        let folder = summary.workspace_root.as_deref();
        for link in metadata.native_sessions.iter().flatten() {
            linked.insert(native_key(
                &mut roots,
                link.source.id(),
                &link.session_id,
                folder,
            ));
        }
        if let Some(imported) = &metadata.imported_from {
            linked.insert(native_key(
                &mut roots,
                &imported.source,
                &imported.session_id,
                folder,
            ));
        }
    }
    let mut identities: HashSet<String> = HashSet::new();
    let mut result: Vec<SessionSummary> = Vec::new();
    for session in conversations {
        let identity = match (&session.session_ref, session.workspace_root.as_deref()) {
            (SessionRef::Ubume(reference), Some(folder)) if !folder.is_empty() => {
                format!("{}:{}", roots.of(folder), reference.conversation_id)
            }
            _ => session.key.clone(),
        };
        if identities.insert(identity) {
            result.push(session.clone());
        }
    }
    for entry in native {
        let key = native_key(
            &mut roots,
            entry.source.id(),
            &entry.id,
            entry.cwd.as_deref(),
        );
        if !linked.insert(key) {
            continue;
        }
        let folder = entry.cwd.as_deref();
        let has_folder =
            folder.is_some_and(|folder| !folder.is_empty() && is_absolute(host, folder));
        result.push(SessionSummary {
            key: format!(
                "native:{}:{}:{}",
                entry.source.id(),
                entry.id,
                folder.unwrap_or("")
            ),
            session_ref: SessionRef::Native(NativeSessionRef {
                source: entry.source,
                session_id: entry.id.clone(),
                workspace_root: entry.cwd.clone(),
            }),
            source: SessionSource::External(entry.source),
            provider_id: Some(external_provider_id(entry.source).id().to_string()),
            workspace_root: entry.cwd.clone(),
            model_id: entry.model.clone(),
            local_backend: None,
            title: entry.title.clone(),
            updated_at: entry.updated_at.clone(),
            message_count: entry.message_count,
            actions: if has_folder {
                vec![
                    SessionAction::View,
                    SessionAction::Native,
                    SessionAction::Continue,
                ]
            } else {
                vec![SessionAction::View]
            },
            conversation: None,
            native: Some(entry.clone()),
        });
    }
    result.sort_by(|a, b| {
        js::locale_compare(&b.updated_at, &a.updated_at)
            .then_with(|| js::locale_compare(&a.key, &b.key))
    });
    result
}

/// The storage-key folders of `root` that are folders: names of 16 lowercase hexadecimal
/// digits. A missing root has none; any other failure to read it is an error.
fn directories(root: &str) -> Result<Vec<String>, String> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(crate::node_error::path_error_message(
                &error, "scandir", root,
            ));
        }
    };
    let mut names: Vec<String> = Vec::new();
    for entry in entries {
        let entry = entry
            .map_err(|error| crate::node_error::path_error_message(&error, "scandir", root))?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let is_key = name.len() == 16
            && name
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
        if is_key && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            names.push(name);
        }
    }
    // The reference's directory listing arrives sorted by name.
    names.sort();
    Ok(names)
}

/// The messages collected while building a catalog; shared with the stores' diagnostics.
type ErrorLog = Arc<Mutex<Vec<String>>>;

fn log_error(errors: &ErrorLog, message: String) {
    errors
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .push(message);
}

/// Resolves which folder a storage key's workspace lives in. The active workspace is known
/// without a manifest; older workspaces are resolved through their saved `workspace.json`.
fn resolve_workspace_folder(
    host: &Host,
    data_dir: &str,
    key: &str,
    workspace_root: &str,
) -> Option<String> {
    let mut folder =
        (key == workspace_storage_key(workspace_root)).then(|| workspace_root.to_string());
    let path = host.join(&[data_dir, "chats", key, "workspace.json"]);
    // Legacy manifests may not exist; the current workspace is still known.
    if let Ok(bytes) = fs::read(&path)
        && let Ok(manifest) = ubume_json::parse(&String::from_utf8_lossy(&bytes))
        && manifest.get("version").and_then(ubume_json::Value::as_f64) == Some(1.0)
        && let Some(root) = manifest
            .get("workspaceRoot")
            .and_then(ubume_json::Value::as_str)
        && is_absolute(host, root)
        && workspace_storage_key(root) == key
    {
        folder = Some(root.to_string());
    }
    folder
}

/// The workspace storage keys to scan. The active workspace is always included; an all-scope
/// catalog adds every key found in the chat and legacy workspace directories.
fn collect_workspace_keys(
    host: &Host,
    workspace_root: &str,
    scope: SessionScope,
    data_dir: &str,
    legacy_data_dir: &str,
    errors: &ErrorLog,
) -> IndexSet<String> {
    let mut keys: IndexSet<String> = IndexSet::new();
    keys.insert(workspace_storage_key(workspace_root));
    for root in [
        host.join(&[data_dir, "chats"]),
        host.join(&[data_dir, "workspaces"]),
        host.join(&[legacy_data_dir, "workspaces"]),
    ] {
        match directories(&root) {
            Ok(found) => {
                for key in found {
                    let folder = resolve_workspace_folder(host, data_dir, &key, workspace_root);
                    if scope == SessionScope::All
                        || folder
                            .as_deref()
                            .is_some_and(|folder| same_folder(folder, workspace_root, host))
                    {
                        keys.insert(key);
                    }
                }
            }
            Err(message) => log_error(errors, format!("Ubume: {message}")),
        }
    }
    keys
}

/// Loads the Ubume-owned conversations for every workspace key.
///
/// Each key's conversations live in `chats/<key>/conversations`, with the legacy workspace
/// directories as fallbacks. Store diagnostics are collected as user-visible errors instead
/// of failing the whole catalog.
fn list_owned_conversations(
    host: &Host,
    keys: &IndexSet<String>,
    workspace_root: &str,
    data_dir: &str,
    legacy_data_dir: &str,
    errors: &ErrorLog,
) -> Vec<SessionSummary> {
    let mut owned: Vec<SessionSummary> = Vec::new();
    for key in keys {
        let folder = resolve_workspace_folder(host, data_dir, key, workspace_root);
        let root_dir = host.join(&[data_dir, "chats", key, "conversations"]);
        let legacy_root_dirs: Vec<String> = [data_dir, legacy_data_dir]
            .iter()
            .map(|root| host.join(&[root, "workspaces", key, "conversations"]))
            .collect();
        let sink = Arc::clone(errors);
        let mut store = ConversationStore::new(
            host,
            folder.as_deref().unwrap_or(""),
            ConversationStoreOptions {
                root_dir: Some(root_dir),
                legacy_root_dirs: Some(legacy_root_dirs),
                on_diagnostic: Some(Box::new(move |message: &str| {
                    log_error(&sink, format!("Ubume: {message}"));
                })),
                ..ConversationStoreOptions::default()
            },
        );
        for entry in store.list() {
            let saved_folder = folder.clone().or_else(|| {
                entry
                    .metadata
                    .workspace_root
                    .as_deref()
                    .filter(|root| !root.is_empty() && workspace_storage_key(root) == *key)
                    .map(str::to_string)
            });
            owned.push(conversation_summary(
                &entry,
                saved_folder.as_deref(),
                key,
                host,
            ));
        }
    }
    owned
}

/// Lists native sessions from every external CLI in parallel, one worker thread per source.
///
/// Provider discovery is isolated: a broken native store reports an error but never hides the
/// owned chats. Errors and sessions come in the order of `sources`.
fn discover_native_sessions(
    sources: &[ExternalSessionSource],
    load_external: ExternalLoader<'_>,
    workspace_root: &str,
    scope: SessionScope,
    errors: &ErrorLog,
) -> Vec<ExternalSessionSummary> {
    let external_scope = match scope {
        SessionScope::Workspace => ExternalSessionScope::Workspace {
            root: workspace_root.to_string(),
        },
        SessionScope::All => ExternalSessionScope::All,
    };
    let external_scope = &external_scope;
    let results: Vec<Result<Vec<ExternalSessionSummary>, String>> = std::thread::scope(|workers| {
        let handles: Vec<_> = sources
            .iter()
            .map(|source| workers.spawn(move || load_external(*source, external_scope)))
            .collect();
        handles
            .into_iter()
            .map(|handle| {
                handle.join().unwrap_or_else(|payload| {
                    Err(payload
                        .downcast_ref::<String>()
                        .cloned()
                        .or_else(|| payload.downcast_ref::<&str>().map(|text| text.to_string()))
                        .unwrap_or_else(|| "The listing stopped unexpectedly".to_string()))
                })
            })
            .collect()
    });
    let mut native: Vec<ExternalSessionSummary> = Vec::new();
    for (source, result) in sources.iter().zip(results) {
        match result {
            Ok(sessions) => native.extend(sessions),
            Err(message) => log_error(errors, format!("{}: {message}", source.id())),
        }
    }
    native
}

/// Lists every conversation available for `/resume`: owned Ubume chats for the requested
/// scope, merged with native external-CLI sessions.
///
/// The call blocks while the stores are read. Returns the merged, newest-first catalog plus
/// one deduplicated message per source that could not be read.
pub fn list_session_catalog(
    host: &Host,
    workspace_root: &str,
    scope: SessionScope,
    options: &SessionCatalogOptions<'_>,
) -> SessionCatalogResult {
    let data_dir = options
        .data_dir
        .clone()
        .unwrap_or_else(|| resolve_ubume_data_dir(host));
    let legacy_data_dir = options
        .legacy_data_dir
        .clone()
        .unwrap_or_else(|| resolve_legacy_codexa_data_dir(host));
    let errors: ErrorLog = Arc::new(Mutex::new(Vec::new()));

    let keys = collect_workspace_keys(
        host,
        workspace_root,
        scope,
        &data_dir,
        &legacy_data_dir,
        &errors,
    );
    let owned = list_owned_conversations(
        host,
        &keys,
        workspace_root,
        &data_dir,
        &legacy_data_dir,
        &errors,
    );

    let sources = options
        .sources
        .clone()
        .unwrap_or_else(|| EXTERNAL_SESSION_SOURCES.to_vec());
    let external_options = ExternalSessionOptions::default();
    let real = |source: ExternalSessionSource, scope: &ExternalSessionScope| {
        list_external_sessions(
            source,
            scope,
            &ExternalSessionContext::new(host, &external_options),
        )
    };
    let load_external: ExternalLoader<'_> = options.load_external.unwrap_or(&real);
    let native = discover_native_sessions(&sources, load_external, workspace_root, scope, &errors);

    let messages = errors
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    let unique: IndexSet<String> = messages.into_iter().collect();
    SessionCatalogResult {
        sessions: merge_session_summaries(&owned, &native, host),
        errors: unique.into_iter().collect(),
    }
}

/// What the picker's filters ask for. An empty value filters nothing, as does `all`.
#[derive(Debug, Clone, Copy, Default)]
pub struct SessionFilter<'a> {
    /// Only this provider's chats, as an id or `all`.
    pub provider: Option<&'a str>,
    /// Only chats on this local server, as an id or `all`.
    pub backend: Option<&'a str>,
    /// Only chats on this model.
    pub model: Option<&'a str>,
    /// Text some field of the chat must hold, in any letter case.
    pub query: Option<&'a str>,
}

/// The sessions that pass `filter`, in their order. It reads nothing from disk, so it can run
/// on every keystroke.
pub fn filter_session_catalog<'a>(
    sessions: &'a [SessionSummary],
    filter: &SessionFilter<'_>,
) -> Vec<&'a SessionSummary> {
    let needle = filter.query.map(str::to_lowercase).unwrap_or_default();
    let provider = filter.provider.filter(|id| !id.is_empty() && *id != "all");
    let backend = filter.backend.filter(|id| !id.is_empty() && *id != "all");
    let model = filter.model.filter(|id| !id.is_empty());
    sessions
        .iter()
        .filter(|session| {
            provider.is_none_or(|id| session.provider_id.as_deref() == Some(id))
                && backend
                    .is_none_or(|id| session.local_backend.map(LocalBackendId::id) == Some(id))
                && model.is_none_or(|id| session.model_id.as_deref() == Some(id))
                && (needle.is_empty()
                    || [
                        Some(session.title.as_str()),
                        session.model_id.as_deref(),
                        session.provider_id.as_deref(),
                        session.local_backend.map(LocalBackendId::id),
                        session.workspace_root.as_deref(),
                        Some(session.key.as_str()),
                    ]
                    .into_iter()
                    .flatten()
                    .any(|field| field.to_lowercase().contains(&needle)))
        })
        .collect()
}

/// Whether the session belongs to the workspace folder.
pub fn session_is_in_workspace(
    session: &SessionSummary,
    workspace_root: &str,
    host: &Host,
) -> bool {
    session
        .workspace_root
        .as_deref()
        .is_some_and(|root| same_folder(root, workspace_root, host))
}

/// Loads the saved conversation a catalog entry names.
pub fn read_owned_conversation(
    host: &Host,
    reference: &UbumeSessionRef,
) -> Result<ConversationRecord, String> {
    let key = &reference.workspace_key;
    let is_key = key.len() == 16
        && key
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    if !is_key {
        return Err("Invalid saved workspace identity.".to_string());
    }
    let data_dir = resolve_ubume_data_dir(host);
    let legacy_root_dirs: Vec<String> = [data_dir.clone(), resolve_legacy_codexa_data_dir(host)]
        .iter()
        .map(|root| host.join(&[root, "workspaces", key, "conversations"]))
        .collect();
    let mut store = ConversationStore::new(
        host,
        reference.workspace_root.as_deref().unwrap_or(""),
        ConversationStoreOptions {
            root_dir: Some(host.join(&[&data_dir, "chats", key, "conversations"])),
            legacy_root_dirs: Some(legacy_root_dirs),
            ..ConversationStoreOptions::default()
        },
    );
    store
        .load(&reference.conversation_id)
        .ok_or_else(|| "Saved conversation could not be loaded.".to_string())
}

/// Whether a saved conversation's route can be used again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SavedRouteAssessment {
    /// The route can be used as saved.
    Ready {
        /// The route to resume on.
        route: ProviderRoute,
    },
    /// The user has to choose a route before sending.
    Unavailable {
        /// What to tell the user.
        message: String,
        /// The saved route, when it could be rebuilt.
        route: Option<ProviderRoute>,
    },
}

/// Decides whether a saved conversation's provider route can be restored as it is, and
/// otherwise says what the user has to choose. `enabled` says whether the provider is enabled
/// in the workspace; `discovery` is the provider's model list, when one is known.
pub fn assess_saved_route(
    host: &Host,
    metadata: &ConversationMetadata,
    discovery: Option<&ProviderModelDiscoveryResult>,
    enabled: bool,
) -> SavedRouteAssessment {
    let identity = resolve_provider_identity(
        metadata.provider_id.as_deref(),
        metadata.backend_kind.as_deref(),
        false,
    );
    let provider = identity
        .as_deref()
        .filter(|id| is_known_provider_id(id))
        .and_then(ProviderId::from_id)
        .filter(|id| is_provider_routable_in_ubume(*id, &host.env));
    let Some(provider) = provider else {
        return SavedRouteAssessment::Unavailable {
            message: if metadata.provider_id.as_deref() == Some("google") {
                LEGACY_GOOGLE_MESSAGE.to_string()
            } else {
                "The saved provider is unavailable. Select a provider and model explicitly before sending."
                    .to_string()
            },
            route: None,
        };
    };
    let route = build_resumed_provider_route(
        ResumeRouteMetadata::from(metadata),
        provider,
        provider_backend_kind(provider),
    );
    let unavailable = |message: &str| SavedRouteAssessment::Unavailable {
        message: message.to_string(),
        route: Some(route.clone()),
    };
    if !enabled {
        return unavailable(
            "The saved provider is disabled in this workspace. Enable it or select a working provider explicitly before sending.",
        );
    }
    if provider == ProviderId::Local && metadata.local_backend.is_none() {
        return unavailable(
            "This older Local chat has no recorded backend. Select LM Studio or Unsloth and a model before sending.",
        );
    }
    if let Some(discovery) = discovery {
        if discovery.status == RouteReadiness::NotConfigured {
            return unavailable(discovery.message.as_deref().unwrap_or(
                "The saved route is not configured. Select a working provider and model before sending.",
            ));
        }
        if discovery.status == RouteReadiness::Ready
            && is_catalog_model_unavailable(discovery, &route.model_id)
        {
            return unavailable(&format!(
                "The saved model {} is unavailable. Select a model explicitly before sending.",
                route.model_id
            ));
        }
    }
    SavedRouteAssessment::Ready { route }
}

/// A saved snapshot of an idle workbench with the given events and history, and nothing else.
pub fn idle_snapshot(
    events: Vec<crate::session::types::TimelineEvent>,
    history: Vec<String>,
) -> WorkbenchSnapshot {
    WorkbenchSnapshot {
        version: 1,
        events,
        ui_state: UiState::Idle,
        plan: create_initial_plan_flow_state(),
        draft: String::new(),
        cursor: 0,
        history,
        pastes: Vec::new(),
        images: Vec::new(),
        files: Vec::new(),
        queue: Vec::new(),
        checkpoints: Vec::new(),
        restored_file_boundary: None,
        unknown: Default::default(),
    }
}

/// Imports a native transcript into the owned store. Provenance is workspace-scoped; a
/// repeated import reuses the owned conversation, with whatever turns were added to it since.
pub fn import_native_conversation(
    store: &mut ConversationStore,
    transcript: &ExternalTranscript,
    model_id: &str,
    ids: &EventIds,
    clock: &dyn Clock,
) -> Result<ConversationRecord, String> {
    let summary = &transcript.summary;
    let normalized = |source: &str| {
        if source == "antigravity" {
            "google".to_string()
        } else {
            source.to_string()
        }
    };
    let previous = store.list().into_iter().find(|entry| {
        entry
            .metadata
            .imported_from
            .as_ref()
            .is_some_and(|imported| {
                normalized(&imported.source) == normalized(summary.source.id())
                    && imported.session_id == summary.id
            })
    });
    if let Some(previous) = previous {
        return store.load(&previous.metadata.id).ok_or_else(|| {
            "The previously imported conversation could not be loaded.".to_string()
        });
    }
    let messages =
        external_transcript_to_conversation_messages(transcript, ConversionOptions::default());
    if messages.is_empty() {
        return Err("This session has no readable dialogue to import.".to_string());
    }
    let provider = external_provider_id(summary.source);
    let mut record = store.create_conversation(ConversationRoute {
        provider_id: Some(provider.id().to_string()),
        model_id: summary
            .model
            .clone()
            .unwrap_or_else(|| model_id.to_string()),
        backend_kind: Some(provider_backend_kind(provider).id().to_string()),
        reasoning: None,
        local_backend: None,
    })?;
    record.metadata.title = summary.title.clone();
    record.metadata.imported_from = Some(
        crate::workspace::conversation_store::ConversationImportSource {
            source: summary.source.id().to_string(),
            session_id: summary.id.clone(),
        },
    );
    store.note_assigned(&record.metadata.id, "importedFrom");
    record.messages = messages;
    let detailed = external_transcript_to_conversation_messages(
        transcript,
        ConversionOptions {
            include_tool_details: true,
            ..ConversionOptions::default()
        },
    );
    let events = conversation_messages_to_timeline(
        &detailed,
        &mut || ids.create_event_id(),
        Some(&mut || ids.create_turn_id()),
        clock,
    );
    record.session = Some(idle_snapshot(events, Vec::new()));
    store
        .save(&record)
        .map_err(|error| error.message().to_string())?;
    Ok(record)
}

/// What to resume in the relaunched app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelaunchResume<'a> {
    /// An owned conversation, by id.
    Conversation(&'a str),
    /// A native session, imported by the new app.
    Native {
        /// The tool's id.
        source: &'a str,
        /// The tool's own name for the session.
        session_id: &'a str,
    },
}

/// Whether `override_text` sets the model or the writable roots, which belong to the target
/// workspace and are not carried over.
fn is_target_owned_override(override_text: &str) -> bool {
    let after_blanks = |text: &str| js::trim_start(text).starts_with('=');
    if let Some(rest) = override_text.strip_prefix("model")
        && after_blanks(rest)
    {
        return true;
    }
    override_text
        .match_indices("writable_roots")
        .any(|(index, matched)| after_blanks(&override_text[index + matched.len()..]))
}

/// The command that resumes a chat in `target`: the launcher that started this session, with
/// the arguments worth carrying over (profile, configuration overrides except model and
/// writable roots, `--no-clear`) and one resume target. Startup prompts and the model of this
/// session are never replayed. The new process gets the host's environment as its base.
pub fn create_session_workspace_relaunch(
    target: &str,
    context: &LaunchContext,
    resume: Option<RelaunchResume<'_>>,
    host: &Host,
) -> Result<WorkspaceRelaunchPlan, String> {
    let mut plan = create_workspace_relaunch_plan(target, context, &host.env, host)?;
    let prefix_length = if context.launch_kind == LaunchKind::InstalledBin {
        1
    } else {
        3
    };
    let forwarded: &[String] = context.relaunch_args.get(prefix_length..).unwrap_or(&[]);
    let delimiter = forwarded.first().is_some_and(|argument| argument == "--");
    let parsed = parse_launch_args(if delimiter {
        &forwarded[1..]
    } else {
        forwarded
    })?;
    // Session and model selection belong to the target. Never replay a startup prompt.
    let mut persistent: Vec<String> = Vec::new();
    if let Some(profile) = parsed
        .profile
        .as_deref()
        .filter(|profile| !profile.is_empty())
    {
        persistent.push("--profile".to_string());
        persistent.push(profile.to_string());
    }
    for override_text in &parsed.config_overrides {
        if !is_target_owned_override(override_text) {
            persistent.push("--config".to_string());
            persistent.push(override_text.clone());
        }
    }
    if parsed.no_clear {
        persistent.push("--no-clear".to_string());
    }
    let mut args: Vec<String> = plan.args.iter().take(prefix_length).cloned().collect();
    if delimiter {
        args.push("--".to_string());
    }
    args.extend(persistent);
    match resume {
        None => {}
        Some(RelaunchResume::Conversation(id)) => {
            args.push("--resume".to_string());
            args.push(id.to_string());
        }
        Some(RelaunchResume::Native { source, session_id }) => {
            args.push("--import-session".to_string());
            args.push(format!("{source}:{session_id}"));
        }
    }
    plan.args = args;
    Ok(plan)
}
