//! The layered runtime configuration: built-in defaults, then the user's
//! `~/.codex/config.toml`, then each `.codex/config.toml` from the project root down to the
//! workspace (only when the project is trusted), then the selected `[profiles.<name>]`
//! tables, then `--config key=value` overrides. Every field remembers which layer set it,
//! and every entry that was ignored is reported.

use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};
use ubume_json::{Object, Tri, Value};
use ubume_text::js;

use super::launch_args::LaunchArgs;
use super::runtime_config::{
    ApprovalPolicy, NetworkAccess, PartialRuntimeConfig, PartialRuntimePolicy, Personality,
    RuntimeConfig, SandboxMode, ServiceTier, default_runtime_config, merge_runtime_config,
    starts_with_drive_and_separator,
};
use super::settings::{
    AVAILABLE_BACKENDS, Mode, format_backend_label, format_mode_label, format_reasoning_label,
    get_codex_config_file,
};
use super::trust_store::{self, path_exists, read_text_file, real_path};
use crate::host::Host;
use crate::workspace::workspace_root::normalize_workspace_root;

crate::string_enum! {
    /// A runtime field whose source is tracked, named by its path in the configuration.
    pub enum RuntimeFieldPath {
        Provider = "provider",
        Model = "model",
        ReasoningLevel = "reasoningLevel",
        Mode = "mode",
        PlanMode = "planMode",
        AntigravityCommandPath = "antigravityCommandPath",
        CodexCommandPath = "codexCommandPath",
        ApprovalPolicy = "policy.approvalPolicy",
        SandboxMode = "policy.sandboxMode",
        NetworkAccess = "policy.networkAccess",
        WritableRoots = "policy.writableRoots",
        ServiceTier = "policy.serviceTier",
        Personality = "policy.personality",
    }
}

/// Every tracked field, in the order the status text lists them.
pub const RUNTIME_FIELD_PATHS: &[RuntimeFieldPath] = RuntimeFieldPath::ALL;

crate::string_enum! {
    /// What happened to one configuration layer.
    pub enum ConfigLayerStatus {
        Loaded = "loaded",
        Missing = "missing",
        Blocked = "blocked",
        Error = "error",
    }
}

/// One line of the layer report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConfigLayerReport {
    pub label: String,
    pub status: ConfigLayerStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl ConfigLayerReport {
    fn new(label: &str, status: ConfigLayerStatus) -> ConfigLayerReport {
        ConfigLayerReport {
            label: label.to_string(),
            status,
            path: None,
            reason: None,
        }
    }

    fn with_path(mut self, path: &str) -> ConfigLayerReport {
        self.path = Some(path.to_string());
        self
    }

    fn with_reason(mut self, reason: &str) -> ConfigLayerReport {
        self.reason = Some(reason.to_string());
        self
    }
}

/// The layer that last set each tracked field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldSources {
    sources: Vec<String>,
}

impl FieldSources {
    /// Every field set by `label`.
    pub fn new(label: &str) -> FieldSources {
        FieldSources {
            sources: vec![label.to_string(); RUNTIME_FIELD_PATHS.len()],
        }
    }

    fn index(field: RuntimeFieldPath) -> usize {
        RUNTIME_FIELD_PATHS
            .iter()
            .position(|candidate| *candidate == field)
            .unwrap_or_default()
    }

    /// The layer that set `field`.
    pub fn get(&self, field: RuntimeFieldPath) -> &str {
        &self.sources[Self::index(field)]
    }

    /// Records that `label` set `field`.
    pub fn set(&mut self, field: RuntimeFieldPath, label: &str) {
        self.sources[Self::index(field)] = label.to_string();
    }
}

impl Serialize for FieldSources {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.sources.len()))?;
        for (field, source) in RUNTIME_FIELD_PATHS.iter().zip(&self.sources) {
            map.serialize_entry(field.id(), source)?;
        }
        map.end()
    }
}

/// Where the configuration came from and what was ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LayeredConfigDiagnostics {
    pub project_root: String,
    pub project_trusted: bool,
    pub selected_profile: Option<String>,
    pub selected_profile_source: Option<String>,
    pub cli_overrides: Vec<String>,
    pub layers: Vec<ConfigLayerReport>,
    pub ignored_entries: Vec<String>,
    pub field_sources: FieldSources,
}

/// The merged runtime configuration and how it was put together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayeredConfigResult {
    pub runtime: RuntimeConfig,
    pub diagnostics: LayeredConfigDiagnostics,
}

/// The files the layered configuration reads, and the trust decision. The real ones are
/// [`DiskConfigFiles`]; tests may supply others.
pub trait ConfigFiles {
    /// Whether a file or folder exists at `path`.
    fn exists(&self, path: &str) -> bool;
    /// The text of the file at `path`, or the message Node would give for failing to read it.
    fn read_text(&self, path: &str) -> Result<String, String>;
    /// Whether the project at `project_root` is trusted.
    fn is_project_trusted(&self, project_root: &str) -> bool;
    /// `lstatSync(path).isSymbolicLink()`: whether `path` itself is a link, or why it could
    /// not be looked at.
    fn is_symlink(&self, path: &str) -> Result<bool, String>;
    /// `realpathSync(path)`: the path with every link resolved, or why that failed.
    fn real_path(&self, path: &str) -> Result<String, String>;
}

/// The configuration files on disk and the trust store of `host`.
pub struct DiskConfigFiles<'a> {
    pub host: &'a Host,
}

impl ConfigFiles for DiskConfigFiles<'_> {
    fn exists(&self, path: &str) -> bool {
        path_exists(self.host, path)
    }

    fn read_text(&self, path: &str) -> Result<String, String> {
        read_text_file(self.host, path)
    }

    fn is_project_trusted(&self, project_root: &str) -> bool {
        trust_store::is_project_trusted(self.host, project_root)
    }

    fn is_symlink(&self, path: &str) -> Result<bool, String> {
        std::fs::symlink_metadata(trust_store::disk_path(self.host, path))
            .map(|metadata| metadata.file_type().is_symlink())
            .map_err(|error| trust_store::node_fs_error_message(&error, "lstat", path))
    }

    fn real_path(&self, path: &str) -> Result<String, String> {
        let real = real_path(self.host, path)?;
        // A file that cannot even be opened cannot be vouched for: the reference's runtime
        // resolves a file by opening it, so an unreadable one fails to resolve.
        let target = trust_store::disk_path(self.host, &real);
        if target.is_file() {
            std::fs::File::open(&target)
                .map_err(|error| trust_store::node_fs_error_message(&error, "lstat", path))?;
        }
        Ok(real)
    }
}

// ─── Reading one table ───────────────────────────────────────────────────────

/// What one table of a configuration file sets, and what it got wrong.
#[derive(Debug, Clone, Default)]
struct RuntimeLayerPatch {
    patch: PartialRuntimeConfig,
    touched_fields: Vec<RuntimeFieldPath>,
    ignored_entries: Vec<String>,
}

/// Collects one table's settings.
struct PatchBuilder<'a> {
    patch: PartialRuntimeConfig,
    touched: Vec<RuntimeFieldPath>,
    ignored: Vec<String>,
    host: &'a Host,
    config_file_path: &'a str,
}

/// A non-blank string, trimmed.
fn trimmed_string(value: &Value) -> Option<String> {
    match value {
        Value::String(text) if !js::trim(text).is_empty() => Some(js::trim(text).to_string()),
        _ => None,
    }
}

impl PatchBuilder<'_> {
    fn touch(&mut self, field: RuntimeFieldPath) {
        if !self.touched.contains(&field) {
            self.touched.push(field);
        }
    }

    fn ignore(&mut self, entry: impl Into<String>) {
        self.ignored.push(entry.into());
    }

    fn policy(&mut self) -> &mut PartialRuntimePolicy {
        self.patch.policy.get_or_insert_with(Default::default)
    }

    /// Reads every supported key, in the order the reference checks them.
    fn apply(&mut self, data: &Object) {
        self.apply_model(data);
        self.apply_reasoning(data);
        self.apply_antigravity(data);
        self.apply_codex(data);
        self.apply_approval(data);
        self.apply_sandbox_mode(data);
        self.apply_service_tier(data);
        self.apply_personality(data);
        self.apply_sandbox_table(data);
        self.apply_ubume_table(data);
    }

    fn apply_model(&mut self, data: &Object) {
        if let Some(value) = data.get("model") {
            match trimmed_string(value) {
                Some(model) => {
                    self.patch.model = Some(model);
                    self.touch(RuntimeFieldPath::Model);
                }
                None => self.ignore("model"),
            }
        }
    }

    fn apply_reasoning(&mut self, data: &Object) {
        if let Some(value) = data.get("model_reasoning_effort") {
            match trimmed_string(value) {
                Some(level) => {
                    self.patch.reasoning_level = Some(level);
                    self.touch(RuntimeFieldPath::ReasoningLevel);
                }
                None => self.ignore("model_reasoning_effort"),
            }
        }
    }

    fn apply_antigravity(&mut self, data: &Object) {
        if data.contains_key("geminiCommandPath") || data.contains_key("gemini_command_path") {
            self.ignore("gemini_command_path (removed; not an Antigravity executable)");
        }
        let value = data
            .get("antigravityCommandPath")
            .or_else(|| data.get("antigravity_command_path"));
        if let Some(value) = value {
            match trimmed_string(value) {
                Some(path) => {
                    self.patch.antigravity_command_path = Tri::Value(path);
                    self.touch(RuntimeFieldPath::AntigravityCommandPath);
                }
                None => self.ignore("antigravity_command_path"),
            }
        }
    }

    fn apply_codex(&mut self, data: &Object) {
        let value = data
            .get("codexCommandPath")
            .or_else(|| data.get("codex_command_path"));
        if let Some(value) = value {
            match trimmed_string(value) {
                Some(path) => {
                    self.patch.codex_command_path = Tri::Value(path);
                    self.touch(RuntimeFieldPath::CodexCommandPath);
                }
                None => self.ignore("codex_command_path"),
            }
        }
    }

    fn apply_approval(&mut self, data: &Object) {
        if let Some(value) = data.get("approval_policy") {
            let policy = value
                .as_str()
                .and_then(ApprovalPolicy::from_id)
                .filter(|policy| *policy != ApprovalPolicy::Inherit);
            match policy {
                Some(policy) => {
                    self.policy().approval_policy = Some(policy);
                    self.touch(RuntimeFieldPath::ApprovalPolicy);
                }
                None => self.ignore("approval_policy"),
            }
        }
    }

    fn apply_sandbox_mode(&mut self, data: &Object) {
        if let Some(value) = data.get("sandbox_mode") {
            let mode = value
                .as_str()
                .and_then(SandboxMode::from_id)
                .filter(|mode| *mode != SandboxMode::Inherit);
            match mode {
                Some(mode) => {
                    self.policy().sandbox_mode = Some(mode);
                    self.touch(RuntimeFieldPath::SandboxMode);
                }
                None => self.ignore("sandbox_mode"),
            }
        }
    }

    fn apply_service_tier(&mut self, data: &Object) {
        if let Some(value) = data.get("service_tier") {
            match value.as_str().and_then(ServiceTier::from_id) {
                Some(tier) => {
                    self.policy().service_tier = Some(tier);
                    self.touch(RuntimeFieldPath::ServiceTier);
                }
                None => self.ignore("service_tier"),
            }
        }
    }

    fn apply_personality(&mut self, data: &Object) {
        if let Some(value) = data.get("personality") {
            match value.as_str().and_then(Personality::from_id) {
                Some(personality) => {
                    self.policy().personality = Some(personality);
                    self.touch(RuntimeFieldPath::Personality);
                }
                None => self.ignore("personality"),
            }
        }
    }

    fn apply_sandbox_table(&mut self, data: &Object) {
        let Some(table) = data.get("sandbox_workspace_write") else {
            return;
        };
        let Value::Object(table) = table else {
            self.ignore("sandbox_workspace_write");
            return;
        };
        if let Some(value) = table.get("network_access") {
            match value {
                Value::Bool(enabled) => {
                    self.policy().network_access = Some(if *enabled {
                        NetworkAccess::Enabled
                    } else {
                        NetworkAccess::Disabled
                    });
                    self.touch(RuntimeFieldPath::NetworkAccess);
                }
                _ => self.ignore("sandbox_workspace_write.network_access"),
            }
        }
        if let Some(value) = table.get("writable_roots") {
            let roots = match value {
                Value::Array(items) => items
                    .iter()
                    .map(|item| item.as_str().map(|raw| self.resolve_config_path(raw)))
                    .collect::<Option<Vec<_>>>(),
                _ => None,
            };
            match roots {
                Some(roots) => {
                    self.policy().writable_roots = Some(roots);
                    self.touch(RuntimeFieldPath::WritableRoots);
                }
                None => self.ignore("sandbox_workspace_write.writable_roots"),
            }
        }
    }

    fn apply_ubume_table(&mut self, data: &Object) {
        // A pre-rename `[codexa]` table is still read until an `[ubume]` table exists; only
        // `[ubume]` is ever written.
        let (table_key, table) = match (data.get("ubume"), data.get("codexa")) {
            (Some(table), _) => ("ubume", table),
            (None, Some(table)) => ("codexa", table),
            (None, None) => return,
        };
        let Value::Object(table) = table else {
            self.ignore(table_key);
            return;
        };
        if let Some(value) = table.get("backend") {
            match value
                .as_str()
                .filter(|id| AVAILABLE_BACKENDS.iter().any(|item| item.id == *id))
            {
                Some(backend) => {
                    self.patch.provider = Some(backend.to_string());
                    self.touch(RuntimeFieldPath::Provider);
                }
                None => self.ignore(format!("{table_key}.backend")),
            }
        }
        if let Some(value) = table.get("mode") {
            match value.as_str().and_then(Mode::from_id) {
                Some(mode) => {
                    self.patch.mode = Some(mode);
                    self.touch(RuntimeFieldPath::Mode);
                }
                None => self.ignore(format!("{table_key}.mode")),
            }
        }
        if let Some(value) = table.get("plan_mode") {
            match value {
                Value::Bool(plan_mode) => {
                    self.patch.plan_mode = Some(*plan_mode);
                    self.touch(RuntimeFieldPath::PlanMode);
                }
                _ => self.ignore(format!("{table_key}.plan_mode")),
            }
        }
    }

    /// A writable root from a configuration file: a relative path is taken from the folder
    /// the file is in.
    fn resolve_config_path(&self, raw_path: &str) -> String {
        let absolute = if is_absolute_path(raw_path) {
            raw_path.to_string()
        } else {
            let flavor = self.host.flavor();
            flavor.resolve(
                &self.host.cwd,
                &[flavor.dirname(self.config_file_path), raw_path],
            )
        };
        normalize_workspace_root(&absolute, self.host)
    }
}

/// `^(?:[A-Za-z]:[\\/]|\\\\|\/)`.
fn is_absolute_path(path: &str) -> bool {
    starts_with_drive_and_separator(path) || path.starts_with("\\\\") || path.starts_with('/')
}

/// What one table sets, with ignored entries labelled by `source_label`.
fn extract_runtime_patch(
    data: &Object,
    source_label: &str,
    config_file_path: &str,
    host: &Host,
) -> RuntimeLayerPatch {
    let mut builder = PatchBuilder {
        patch: PartialRuntimeConfig::default(),
        touched: Vec::new(),
        ignored: Vec::new(),
        host,
        config_file_path,
    };
    builder.apply(data);
    RuntimeLayerPatch {
        patch: builder.patch,
        touched_fields: builder.touched,
        ignored_entries: builder
            .ignored
            .into_iter()
            .map(|entry| format!("{source_label}: {entry}"))
            .collect(),
    }
}

/// The keys a `--config` override may name.
const OVERRIDE_KEYS: [&str; 16] = [
    "model",
    "model_reasoning_effort",
    "antigravity_command_path",
    "antigravityCommandPath",
    "gemini_command_path",
    "geminiCommandPath",
    "codex_command_path",
    "codexCommandPath",
    "approval_policy",
    "sandbox_mode",
    "service_tier",
    "personality",
    "sandbox_workspace_write.network_access",
    "sandbox_workspace_write.writable_roots",
    "ubume.backend",
    "ubume.mode",
];

/// Parses a TOML document as `Bun.TOML.parse` does. A failure carries Bun's message, such
/// as `TOML Parse error: Missing value after '='`.
pub fn parse_toml_document(text: &str) -> Result<Object, String> {
    ubume_json::parse_toml_table(text)
}

// ─── Loading layers ──────────────────────────────────────────────────────────

/// A configuration file that was read and parsed.
struct ParsedConfigLayer {
    label: String,
    path: String,
    is_project_layer: bool,
    data: Object,
    top_level_patch: RuntimeLayerPatch,
    top_level_profile: Option<String>,
}

/// Property names a table must never be read or written under.
const UNSAFE_CONFIG_KEYS: [&str; 3] = ["__proto__", "constructor", "prototype"];

fn is_safe_config_key(key: &str) -> bool {
    !UNSAFE_CONFIG_KEYS.contains(&key)
}

/// `path` with its links resolved, for comparing where two paths lead. The part that does not
/// exist yet is kept as written: the nearest ancestor that exists is resolved, and the rest
/// is put back. A path nothing of which can be resolved is returned normalized.
fn canonicalize_path_for_containment(
    path_value: &str,
    files: &dyn ConfigFiles,
    host: &Host,
) -> String {
    let flavor = host.flavor();
    let mut current = normalize_workspace_root(path_value, host);
    let mut tail: Vec<String> = Vec::new();
    loop {
        if let Ok(real) = files.real_path(&current) {
            let real = normalize_workspace_root(&real, host);
            if tail.is_empty() {
                return normalize_workspace_root(&real, host);
            }
            let mut parts: Vec<&str> = vec![&real];
            parts.extend(tail.iter().map(String::as_str));
            return normalize_workspace_root(&flavor.join(&parts), host);
        }
        let parent = flavor.dirname(&current).to_string();
        if parent == current {
            return normalize_workspace_root(path_value, host);
        }
        let leaf = flavor.basename(&current, None).to_string();
        if !leaf.is_empty() {
            tail.insert(0, leaf);
        }
        current = parent;
    }
}

/// Whether `candidate_path` is `root_path` or lies below it, once links are resolved.
fn is_path_within_root(
    candidate_path: &str,
    root_path: &str,
    files: &dyn ConfigFiles,
    host: &Host,
) -> bool {
    let flavor = host.flavor();
    let root = canonicalize_path_for_containment(root_path, files, host);
    let target = canonicalize_path_for_containment(candidate_path, files, host);
    let relative = flavor.relative(&host.cwd, &root, &target);
    relative.is_empty()
        || (!relative.starts_with(&format!("..{}", flavor.sep()))
            && relative != ".."
            && !flavor.is_absolute(&relative))
}

/// A project configuration's patch with every setting that would hand the repository power
/// over the machine removed, each reported under `source_label`: the Codex and Antigravity
/// command paths, `danger-full-access`, `approval_policy = "never"`, network access, and
/// writable roots outside the workspace.
fn sanitize_project_layer_patch(
    layer_patch: RuntimeLayerPatch,
    workspace_root: &str,
    source_label: &str,
    files: &dyn ConfigFiles,
    host: &Host,
) -> RuntimeLayerPatch {
    let RuntimeLayerPatch {
        mut patch,
        mut touched_fields,
        mut ignored_entries,
    } = layer_patch;
    let drop_field = |touched: &mut Vec<RuntimeFieldPath>, field: RuntimeFieldPath| {
        touched.retain(|candidate| *candidate != field);
    };

    if !matches!(patch.antigravity_command_path, Tri::Absent) {
        patch.antigravity_command_path = Tri::Absent;
        drop_field(
            &mut touched_fields,
            RuntimeFieldPath::AntigravityCommandPath,
        );
        ignored_entries.push(format!(
            "{source_label}: antigravity_command_path (disallowed in project config)"
        ));
    }
    if !matches!(patch.codex_command_path, Tri::Absent) {
        patch.codex_command_path = Tri::Absent;
        drop_field(&mut touched_fields, RuntimeFieldPath::CodexCommandPath);
        ignored_entries.push(format!(
            "{source_label}: codex_command_path (disallowed in project config)"
        ));
    }
    if let Some(policy) = patch.policy.as_mut() {
        if policy.sandbox_mode == Some(SandboxMode::DangerFullAccess) {
            policy.sandbox_mode = None;
            drop_field(&mut touched_fields, RuntimeFieldPath::SandboxMode);
            ignored_entries.push(format!(
                "{source_label}: sandbox_mode=danger-full-access (disallowed in project config)"
            ));
        }
        if policy.approval_policy == Some(ApprovalPolicy::Never) {
            policy.approval_policy = None;
            drop_field(&mut touched_fields, RuntimeFieldPath::ApprovalPolicy);
            ignored_entries.push(format!(
                "{source_label}: approval_policy=never (disallowed in project config)"
            ));
        }
        if policy.network_access == Some(NetworkAccess::Enabled) {
            policy.network_access = None;
            drop_field(&mut touched_fields, RuntimeFieldPath::NetworkAccess);
            ignored_entries.push(format!(
                "{source_label}: sandbox_workspace_write.network_access=true (disallowed in project config)"
            ));
        }
        if let Some(roots) = policy.writable_roots.take() {
            let inside: Vec<String> = roots
                .iter()
                .filter(|root| is_path_within_root(root, workspace_root, files, host))
                .cloned()
                .collect();
            if inside.len() != roots.len() {
                ignored_entries.push(format!(
                    "{source_label}: sandbox_workspace_write.writable_roots outside workspace (disallowed in project config)"
                ));
            }
            if inside.is_empty() {
                drop_field(&mut touched_fields, RuntimeFieldPath::WritableRoots);
            } else {
                policy.writable_roots = Some(inside);
            }
        }
    }
    if patch.policy.as_ref() == Some(&PartialRuntimePolicy::default()) {
        patch.policy = None;
    }

    RuntimeLayerPatch {
        patch,
        touched_fields,
        ignored_entries,
    }
}

/// What a project configuration file must pass before it is read: it and its `.codex` folder
/// are not links, and it really lies inside the project. `Err` carries the report reason.
fn verify_project_config_file(
    file_path: &str,
    project_root: &str,
    files: &dyn ConfigFiles,
    host: &Host,
) -> Result<(), &'static str> {
    let codex_dir = host.flavor().dirname(file_path).to_string();
    let linked = match files.is_symlink(&codex_dir) {
        Ok(true) => Ok(true),
        Ok(false) => files.is_symlink(file_path),
        Err(error) => Err(error),
    };
    match linked {
        Ok(true) => return Err("project config symlink is disallowed"),
        Ok(false) => {}
        Err(_) => return Err("project config could not be verified"),
    }
    match files.real_path(file_path) {
        Ok(real_file) => {
            if is_path_within_root(&real_file, project_root, files, host) {
                Ok(())
            } else {
                Err("project config escapes project root")
            }
        }
        Err(_) => Err("project config could not be verified"),
    }
}

/// Where a project configuration file sits, for the checks only it needs.
#[derive(Clone, Copy)]
struct ProjectLayer<'a> {
    project_root: &'a str,
    workspace_root: &'a str,
}

fn try_load_config_layer(
    label: &str,
    file_path: &str,
    project: Option<ProjectLayer<'_>>,
    files: &dyn ConfigFiles,
    host: &Host,
) -> Result<ParsedConfigLayer, ConfigLayerReport> {
    if !files.exists(file_path) {
        return Err(ConfigLayerReport::new(label, ConfigLayerStatus::Missing).with_path(file_path));
    }
    if let Some(project) = project {
        verify_project_config_file(file_path, project.project_root, files, host).map_err(
            |reason| {
                ConfigLayerReport::new(label, ConfigLayerStatus::Blocked)
                    .with_path(file_path)
                    .with_reason(reason)
            },
        )?;
    }
    let data = files
        .read_text(file_path)
        .and_then(|text| parse_toml_document(&text))
        .map_err(|message| {
            ConfigLayerReport::new(label, ConfigLayerStatus::Error)
                .with_path(file_path)
                .with_reason(&message)
        })?;
    let raw_patch = extract_runtime_patch(&data, label, file_path, host);
    let top_level_patch = match project {
        Some(project) => {
            sanitize_project_layer_patch(raw_patch, project.workspace_root, label, files, host)
        }
        None => raw_patch,
    };
    let top_level_profile = match data.get("profile") {
        Some(Value::String(name)) if !js::trim(name).is_empty() => Some(js::trim(name).to_string()),
        _ => None,
    };
    Ok(ParsedConfigLayer {
        label: label.to_string(),
        path: file_path.to_string(),
        is_project_layer: project.is_some(),
        data,
        top_level_patch,
        top_level_profile,
    })
}

fn apply_runtime_layer(
    runtime: &RuntimeConfig,
    field_sources: &mut FieldSources,
    layer: &RuntimeLayerPatch,
    source_label: &str,
    host: &Host,
) -> RuntimeConfig {
    let next = merge_runtime_config(runtime, &layer.patch, host.platform);
    for field in &layer.touched_fields {
        field_sources.set(*field, source_label);
    }
    next
}

/// The `[profiles.<name>]` table of a layer as a patch; `None` when there is no such table,
/// or the name is one a table must not be read under. A project layer's profile is held to
/// the same limits as the layer itself.
fn get_profile_patch(
    layer: &ParsedConfigLayer,
    profile_name: &str,
    workspace_root: &str,
    files: &dyn ConfigFiles,
    host: &Host,
) -> Option<RuntimeLayerPatch> {
    if !is_safe_config_key(profile_name) {
        return None;
    }
    let Some(Value::Object(profiles)) = layer.data.get("profiles") else {
        return None;
    };
    let Some(Value::Object(profile)) = profiles.get(profile_name) else {
        return None;
    };
    let label = format!("Profile {profile_name} from {}", layer.label);
    let raw_patch = extract_runtime_patch(profile, &label, &layer.path, host);
    Some(if layer.is_project_layer {
        sanitize_project_layer_patch(raw_patch, workspace_root, &label, files, host)
    } else {
        raw_patch
    })
}

/// A `--config` value as TOML, or the raw text when it is not valid TOML.
fn parse_toml_scalar(raw_value: &str) -> Value {
    match parse_toml_document(&format!("value = {raw_value}")) {
        // A document that starts with `value = ` and parses always defines `value`.
        Ok(mut document) => document
            .shift_remove("value")
            .unwrap_or_else(|| Value::String(raw_value.to_string())),
        Err(_) => Value::String(raw_value.to_string()),
    }
}

fn extract_runtime_patch_from_override(
    workspace_root: &str,
    raw_override: &str,
    host: &Host,
) -> RuntimeLayerPatch {
    let (key, raw_value) = match raw_override.split_once('=') {
        Some((key, value)) => (js::trim(key), js::trim(value)),
        None => (js::trim(raw_override), ""),
    };
    let value = parse_toml_scalar(raw_value);
    let source_label = format!("CLI override ({key})");
    let config_path = host.join(&[workspace_root, ".codex", "config.toml"]);

    if !OVERRIDE_KEYS.contains(&key) {
        return RuntimeLayerPatch {
            ignored_entries: vec![format!("{source_label}: unsupported key")],
            ..RuntimeLayerPatch::default()
        };
    }
    let mut data = Object::new();
    let path: Vec<&str> = key.split('.').collect();
    set_nested_value(&mut data, &path, value);
    extract_runtime_patch(&data, &source_label, &config_path, host)
}

/// The nearest folder at or above the workspace holding `.git`, or the workspace itself. The
/// home folder never counts: a stray `.git` there must not make everything below it one
/// project.
fn find_project_root(workspace_root: &str, files: &dyn ConfigFiles, host: &Host) -> String {
    let flavor = host.flavor();
    let normalized_start = normalize_workspace_root(workspace_root, host);
    let canonical_home = canonicalize_path_for_containment(&host.home, files, host);
    let mut current = normalized_start.clone();
    let mut canonical_current = canonicalize_path_for_containment(&normalized_start, files, host);
    loop {
        if canonical_current != canonical_home && files.exists(&flavor.join(&[&current, ".git"])) {
            return current;
        }
        let parent = flavor.dirname(&current).to_string();
        if parent == current {
            return normalized_start;
        }
        current = parent;
        canonical_current = canonicalize_path_for_containment(&current, files, host);
    }
}

/// The project configuration files from the project root down to the workspace.
fn list_project_layer_paths(project_root: &str, workspace_root: &str, host: &Host) -> Vec<String> {
    let flavor = host.flavor();
    let project_root = normalize_workspace_root(project_root, host);
    let mut current = normalize_workspace_root(workspace_root, host);
    let mut paths = Vec::new();
    loop {
        paths.push(flavor.join(&[&current, ".codex", "config.toml"]));
        if current == project_root {
            break;
        }
        let parent = flavor.dirname(&current).to_string();
        if parent == current {
            break;
        }
        current = parent;
    }
    paths.reverse();
    paths
}

/// What to resolve: the workspace and the parsed launch arguments.
#[derive(Debug, Clone, Copy)]
pub struct ResolveLayeredConfigOptions<'a> {
    pub workspace_root: &'a str,
    pub launch_args: &'a LaunchArgs,
}

/// The effective runtime configuration for a workspace, read from disk, with where each
/// field came from.
pub fn resolve_layered_config(
    host: &Host,
    options: ResolveLayeredConfigOptions<'_>,
) -> LayeredConfigResult {
    resolve_layered_config_with(host, &DiskConfigFiles { host }, options)
}

/// Collects the layers while they are applied.
struct Resolution<'a> {
    host: &'a Host,
    files: &'a dyn ConfigFiles,
    runtime: RuntimeConfig,
    diagnostics: LayeredConfigDiagnostics,
    loaded_layers: Vec<ParsedConfigLayer>,
    config_file_profile: Option<(String, String)>,
}

impl Resolution<'_> {
    fn apply(&mut self, patch: &RuntimeLayerPatch, label: &str) {
        self.runtime = apply_runtime_layer(
            &self.runtime,
            &mut self.diagnostics.field_sources,
            patch,
            label,
            self.host,
        );
    }

    /// Loads one configuration file and applies its top-level settings.
    fn load_file(&mut self, label: &str, path: &str, project: Option<ProjectLayer<'_>>) {
        match try_load_config_layer(label, path, project, self.files, self.host) {
            Ok(layer) => {
                self.apply(&layer.top_level_patch, &layer.label);
                self.diagnostics.layers.push(
                    ConfigLayerReport::new(&layer.label, ConfigLayerStatus::Loaded)
                        .with_path(&layer.path),
                );
                self.diagnostics
                    .ignored_entries
                    .extend(layer.top_level_patch.ignored_entries.iter().cloned());
                if let Some(profile) = &layer.top_level_profile {
                    self.config_file_profile = Some((profile.clone(), layer.label.clone()));
                }
                self.loaded_layers.push(layer);
            }
            Err(report) => self.diagnostics.layers.push(report),
        }
    }
}

/// [`resolve_layered_config`] reading files and trust through `files`.
pub fn resolve_layered_config_with(
    host: &Host,
    files: &dyn ConfigFiles,
    options: ResolveLayeredConfigOptions<'_>,
) -> LayeredConfigResult {
    const DEFAULTS: &str = "Built-in defaults";
    let flavor = host.flavor();
    let workspace_root = normalize_workspace_root(options.workspace_root, host);
    let project_root = find_project_root(&workspace_root, files, host);
    let project_trusted = files.is_project_trusted(&project_root);
    let mut state = Resolution {
        host,
        files,
        runtime: default_runtime_config(),
        diagnostics: LayeredConfigDiagnostics {
            project_root: project_root.clone(),
            project_trusted,
            selected_profile: None,
            selected_profile_source: None,
            cli_overrides: options.launch_args.config_overrides.clone(),
            layers: vec![ConfigLayerReport::new(DEFAULTS, ConfigLayerStatus::Loaded)],
            ignored_entries: Vec::new(),
            field_sources: FieldSources::new(DEFAULTS),
        },
        loaded_layers: Vec::new(),
        config_file_profile: None,
    };

    // The user's configuration.
    state.load_file("User config", &get_codex_config_file(host), None);

    // The project's configuration files, outermost first.
    let project_config_file = flavor.join(&[&project_root, ".codex", "config.toml"]);
    let project_layer_paths: Vec<String> =
        list_project_layer_paths(&project_root, &workspace_root, host)
            .into_iter()
            .filter(|path| files.exists(path))
            .collect();
    if project_layer_paths.is_empty() {
        state.diagnostics.layers.push(
            ConfigLayerReport::new("Project config", ConfigLayerStatus::Missing)
                .with_path(&project_config_file),
        );
    } else if !project_trusted {
        for path in &project_layer_paths {
            state.diagnostics.layers.push(
                ConfigLayerReport::new("Project config", ConfigLayerStatus::Blocked)
                    .with_path(path)
                    .with_reason("project is untrusted"),
            );
        }
    } else {
        let root_units = js::utf16_len(&project_root) as i64;
        for path in &project_layer_paths {
            let label = if *path == project_config_file {
                "Project config".to_string()
            } else {
                let folder = flavor.dirname(flavor.dirname(path));
                let relative = js::slice(folder, root_units + 1, i64::MAX);
                format!(
                    "Project config ({})",
                    if relative.is_empty() { "." } else { relative }
                )
            };
            let project = ProjectLayer {
                project_root: &project_root,
                workspace_root: &workspace_root,
            };
            state.load_file(&label, path, Some(project));
        }
    }

    // The profile: `--profile` wins over a `profile = ` line in a file.
    match options.launch_args.profile.as_deref() {
        Some(profile) if !profile.is_empty() => {
            state.diagnostics.selected_profile = Some(profile.to_string());
            state.diagnostics.selected_profile_source = Some("CLI --profile".to_string());
        }
        _ => {
            if let Some((name, source)) = state.config_file_profile.take() {
                state.diagnostics.selected_profile = Some(name);
                state.diagnostics.selected_profile_source = Some(source);
            }
        }
    }

    if let Some(profile) = state.diagnostics.selected_profile.clone() {
        let patches: Vec<(RuntimeLayerPatch, String, String)> = state
            .loaded_layers
            .iter()
            .filter_map(|layer| {
                get_profile_patch(layer, &profile, &workspace_root, files, host)
                    .map(|patch| (patch, layer.label.clone(), layer.path.clone()))
            })
            .collect();
        if patches.is_empty() {
            state
                .diagnostics
                .ignored_entries
                .push(format!("Selected profile not found: {profile}"));
        }
        for (patch, layer_label, layer_path) in patches {
            let label = format!("Profile {profile} from {layer_label}");
            state.apply(&patch, &label);
            state.diagnostics.layers.push(
                ConfigLayerReport::new(&label, ConfigLayerStatus::Loaded).with_path(&layer_path),
            );
            state
                .diagnostics
                .ignored_entries
                .extend(patch.ignored_entries);
        }
    }

    // Command-line overrides, in order.
    for raw_override in &options.launch_args.config_overrides {
        let patch = extract_runtime_patch_from_override(&workspace_root, raw_override, host);
        state
            .diagnostics
            .ignored_entries
            .extend(patch.ignored_entries.iter().cloned());
        if patch.touched_fields.is_empty() {
            continue;
        }
        state.apply(&patch, &format!("CLI override ({raw_override})"));
        state.diagnostics.layers.push(
            ConfigLayerReport::new("CLI override", ConfigLayerStatus::Loaded)
                .with_reason(raw_override),
        );
    }

    LayeredConfigResult {
        runtime: state.runtime,
        diagnostics: state.diagnostics,
    }
}

// ─── Overrides made while the app runs ───────────────────────────────────────

/// The tracked fields `patch` sets.
fn touched_fields_of(patch: &PartialRuntimeConfig) -> Vec<RuntimeFieldPath> {
    let policy = patch.policy.clone().unwrap_or_default();
    [
        (patch.provider.is_some(), RuntimeFieldPath::Provider),
        (patch.model.is_some(), RuntimeFieldPath::Model),
        (
            patch.reasoning_level.is_some(),
            RuntimeFieldPath::ReasoningLevel,
        ),
        (patch.mode.is_some(), RuntimeFieldPath::Mode),
        (patch.plan_mode.is_some(), RuntimeFieldPath::PlanMode),
        (
            patch.antigravity_command_path.value().is_some(),
            RuntimeFieldPath::AntigravityCommandPath,
        ),
        (
            patch.codex_command_path.value().is_some(),
            RuntimeFieldPath::CodexCommandPath,
        ),
        (
            policy.approval_policy.is_some(),
            RuntimeFieldPath::ApprovalPolicy,
        ),
        (policy.sandbox_mode.is_some(), RuntimeFieldPath::SandboxMode),
        (
            policy.network_access.is_some(),
            RuntimeFieldPath::NetworkAccess,
        ),
        (
            policy.writable_roots.is_some(),
            RuntimeFieldPath::WritableRoots,
        ),
        (policy.service_tier.is_some(), RuntimeFieldPath::ServiceTier),
        (policy.personality.is_some(), RuntimeFieldPath::Personality),
    ]
    .into_iter()
    .filter_map(|(set, field)| set.then_some(field))
    .collect()
}

/// `base` with an in-session or programmatic `patch` applied: the fields it sets are
/// credited to `source_label`, and a loaded layer of that name is added. A patch that sets
/// no tracked field changes nothing.
pub fn apply_layered_runtime_override(
    base: &LayeredConfigResult,
    patch: &PartialRuntimeConfig,
    source_label: &str,
    host: &Host,
) -> LayeredConfigResult {
    let touched = touched_fields_of(patch);
    if touched.is_empty() {
        return base.clone();
    }
    let runtime = merge_runtime_config(&base.runtime, patch, host.platform);
    let mut diagnostics = base.diagnostics.clone();
    for field in touched {
        diagnostics.field_sources.set(field, source_label);
    }
    diagnostics.layers.push(ConfigLayerReport::new(
        source_label,
        ConfigLayerStatus::Loaded,
    ));
    LayeredConfigResult {
        runtime,
        diagnostics,
    }
}

// ─── The status text ─────────────────────────────────────────────────────────

fn format_runtime_field_value(runtime: &RuntimeConfig, field: RuntimeFieldPath) -> String {
    let policy = &runtime.policy;
    let none = || "none".to_string();
    match field {
        RuntimeFieldPath::Provider => format_backend_label(&runtime.provider).to_string(),
        RuntimeFieldPath::Model => runtime.model.clone(),
        RuntimeFieldPath::ReasoningLevel => format_reasoning_label(&runtime.reasoning_level),
        RuntimeFieldPath::Mode => format_mode_label(runtime.mode.id()),
        RuntimeFieldPath::PlanMode if runtime.plan_mode => "Enabled".to_string(),
        RuntimeFieldPath::PlanMode => "Disabled".to_string(),
        RuntimeFieldPath::AntigravityCommandPath => runtime
            .antigravity_command_path
            .clone()
            .unwrap_or_else(none),
        RuntimeFieldPath::CodexCommandPath => {
            runtime.codex_command_path.clone().unwrap_or_else(none)
        }
        RuntimeFieldPath::ApprovalPolicy => policy.approval_policy.label().to_string(),
        RuntimeFieldPath::SandboxMode => policy.sandbox_mode.label().to_string(),
        RuntimeFieldPath::NetworkAccess => policy.network_access.label().to_string(),
        RuntimeFieldPath::WritableRoots if policy.writable_roots.is_empty() => none(),
        RuntimeFieldPath::WritableRoots => policy.writable_roots.join(", "),
        RuntimeFieldPath::ServiceTier => policy.service_tier.label().to_string(),
        RuntimeFieldPath::Personality => policy.personality.label().to_string(),
    }
}

/// The text of `/config`: project trust, the selected profile, every layer and what became
/// of it, the winning source of each field, and every ignored entry.
pub fn format_layered_config_status(result: &LayeredConfigResult) -> String {
    let diagnostics = &result.diagnostics;
    let selected = match &diagnostics.selected_profile {
        Some(profile) if !profile.is_empty() => format!(
            "{profile} ({})",
            diagnostics
                .selected_profile_source
                .as_deref()
                .unwrap_or("unknown")
        ),
        _ => "none".to_string(),
    };
    let overrides = if diagnostics.cli_overrides.is_empty() {
        "none".to_string()
    } else {
        diagnostics.cli_overrides.join(", ")
    };
    let mut lines = vec![
        "Config status:".to_string(),
        format!("  Project root: {}", diagnostics.project_root),
        format!(
            "  Project trust: {}",
            if diagnostics.project_trusted {
                "Trusted"
            } else {
                "Untrusted"
            }
        ),
        format!("  Selected profile: {selected}"),
        format!("  CLI overrides: {overrides}"),
        "  Layers:".to_string(),
    ];
    for layer in &diagnostics.layers {
        let detail = [
            layer.path.as_ref().map(|path| format!("path {path}")),
            layer.reason.clone(),
        ]
        .into_iter()
        .flatten()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("; ");
        let detail = if detail.is_empty() {
            String::new()
        } else {
            format!(" ({detail})")
        };
        lines.push(format!(
            "    - {}: {}{detail}",
            layer.label,
            layer.status.id()
        ));
    }
    lines.push("  Winning sources:".to_string());
    for field in RUNTIME_FIELD_PATHS {
        lines.push(format!(
            "    - {}: {} <- {}",
            field.id(),
            format_runtime_field_value(&result.runtime, *field),
            diagnostics.field_sources.get(*field)
        ));
    }
    if !diagnostics.ignored_entries.is_empty() {
        lines.push("  Ignored entries:".to_string());
        for entry in &diagnostics.ignored_entries {
            lines.push(format!("    - {entry}"));
        }
    }
    lines.join("\n")
}

// ─── Writing a runtime into a TOML document ──────────────────────────────────

/// The value at `path` inside nested tables, if every step is a table holding the key.
fn get_nested_value<'a>(root: &'a Object, path: &[&str]) -> Option<&'a Value> {
    let (first, rest) = path.split_first()?;
    let mut current = root.get(*first)?;
    for segment in rest {
        current = current.as_object()?.get(*segment)?;
    }
    Some(current)
}

/// Sets the value at `path`, making tables on the way and replacing any value that is not a
/// table. A replaced key keeps its place.
fn set_nested_value(root: &mut Object, path: &[&str], value: Value) {
    match path {
        [] => {}
        [last] => {
            root.insert((*last).to_string(), value);
        }
        [first, rest @ ..] => {
            let entry = root
                .entry((*first).to_string())
                .or_insert_with(|| Value::Object(Object::new()));
            if !entry.is_object() {
                *entry = Value::Object(Object::new());
            }
            if let Value::Object(table) = entry {
                set_nested_value(table, rest, value);
            }
        }
    }
}

/// `current` with every setting of `runtime` that differs from the defaults added as TOML
/// keys, except where the document already has the key.
///
/// `runtime` comes from a settings file of the first versions. They wrote the level `high` for
/// everyone who had not chosen another one, so it counts as no choice.
pub fn merge_runtime_into_toml_config(current: &Object, runtime: &RuntimeConfig) -> Object {
    let mut next = current.clone();
    let defaults = default_runtime_config();
    let policy = &runtime.policy;
    let text = |value: &str| Value::String(value.to_string());
    let entries: [(&[&str], Value, bool); 11] = [
        (
            &["model"],
            text(&runtime.model),
            runtime.model != defaults.model,
        ),
        (
            &["model_reasoning_effort"],
            text(&runtime.reasoning_level),
            !["high", &defaults.reasoning_level].contains(&runtime.reasoning_level.as_str()),
        ),
        (
            &["approval_policy"],
            text(policy.approval_policy.id()),
            policy.approval_policy != defaults.policy.approval_policy,
        ),
        (
            &["sandbox_mode"],
            text(policy.sandbox_mode.id()),
            policy.sandbox_mode != defaults.policy.sandbox_mode,
        ),
        (
            &["sandbox_workspace_write", "network_access"],
            Value::Bool(policy.network_access == NetworkAccess::Enabled),
            policy.network_access != defaults.policy.network_access,
        ),
        (
            &["sandbox_workspace_write", "writable_roots"],
            Value::Array(
                policy
                    .writable_roots
                    .iter()
                    .map(|root| text(root))
                    .collect(),
            ),
            !policy.writable_roots.is_empty(),
        ),
        (
            &["service_tier"],
            text(policy.service_tier.id()),
            policy.service_tier != defaults.policy.service_tier,
        ),
        (
            &["personality"],
            text(policy.personality.id()),
            policy.personality != defaults.policy.personality,
        ),
        (
            &["ubume", "backend"],
            text(&runtime.provider),
            runtime.provider != defaults.provider,
        ),
        (
            &["ubume", "mode"],
            text(runtime.mode.id()),
            runtime.mode != defaults.mode,
        ),
        (
            &["ubume", "plan_mode"],
            Value::Bool(runtime.plan_mode),
            runtime.plan_mode != defaults.plan_mode,
        ),
    ];
    for (path, value, should_write) in entries {
        if should_write && get_nested_value(&next, path).is_none() {
            set_nested_value(&mut next, path, value);
        }
    }
    next
}
