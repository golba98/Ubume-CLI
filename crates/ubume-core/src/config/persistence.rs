//! The user's preferences and where they are kept.
//!
//! - Interface, sign-in, header and update-check preferences live in `~/.ubume-settings.json`
//!   (JSON indented by two spaces, no trailing newline). A pre-rename
//!   `~/.codexa-settings.json` is copied to the new name the first time it is read, and
//!   runtime fields an old version kept there move to `~/.codex/config.toml`.
//! - The execution mode lives in the `[ubume]` table of `~/.codex/config.toml`, seeded once
//!   from a pre-rename `[codexa]` table, which is left in place.
//!
//! Several copies of the app (and the TypeScript app) share the settings file, so a save
//! writes only what this copy changed since it last loaded or saved, on top of what is on
//! disk now, and keeps keys it does not know. Every write replaces the file in one step, and
//! every failure is ignored: preferences are best effort.

use serde::{Deserialize, Deserializer, Serialize};
use ubume_json::{Number, Object, Value};

use super::atomic_file::{
    write_json_file_atomic, write_text_file_atomic, write_text_file_if_absent,
};
use super::layered_config::{merge_runtime_into_toml_config, parse_toml_document};
use super::runtime_config::{
    ApprovalPolicy, NetworkAccess, PartialRuntimeConfig, PartialRuntimePolicy, Personality,
    RuntimeConfig, SandboxMode, ServiceTier, normalize_runtime_config,
};
use super::settings::{
    AuthPreference, DEFAULT_LAYOUT_STYLE, DEFAULT_SHOW_BUSY_LOADER, DEFAULT_THEME, HeaderConfig,
    LegacyDirectoryDisplayMode, Mode, StartupHeaderMiddleLine, StartupLogoRendering,
    StartupLogoStyle, TerminalTitleMode, WorkspaceDisplayMode, get_codex_config_file,
    get_legacy_settings_file, get_settings_file, normalize_legacy_directory_display_mode,
    normalize_startup_animation, normalize_startup_header_middle_line,
    normalize_startup_logo_rendering, normalize_startup_logo_style,
};
use super::toml_serialize::serialize_toml_document;
use super::trust_store::{disk_path, path_exists, read_text_file};
use crate::env::Platform;
use crate::host::Host;

// ─── Types ───────────────────────────────────────────────────────────────────

static NULL: Value = Value::Null;

/// Reads a field that may be `null` as present: only a missing field is `None`.
fn present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

/// How the interface looks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiSettings {
    /// The layout name; only `gemini-shell` exists, other text is kept as written.
    pub layout_style: String,
    /// The theme id; an unknown id is kept as written.
    pub theme: String,
    /// How the startup branding is drawn.
    pub startup_logo_style: StartupLogoStyle,
    /// Whether the startup branding animates.
    pub startup_animation: bool,
    /// What the middle line of the compact startup header shows.
    pub startup_header_middle_line: StartupHeaderMiddleLine,
    /// How the startup logo image is sent to the terminal.
    pub startup_logo_rendering: StartupLogoRendering,
    /// How the workspace is named in the header.
    pub workspace_display_mode: WorkspaceDisplayMode,
    /// How the workspace is named in the terminal title.
    pub terminal_title_mode: TerminalTitleMode,
    /// Whether the busy animation is shown while a run works.
    pub show_busy_loader: bool,
    /// The custom theme exactly as stored, whatever its shape. `None` when there is none;
    /// `Some(Value::Null)` when the file says `null`, which is written back.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub custom_theme: Option<Value>,
}

/// How the user prefers to sign in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthSettings {
    /// The preferred way to sign in.
    pub preference: AuthPreference,
}

/// Whether and how often to look for a newer version.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheckSettings {
    /// Whether to look for updates at all.
    pub enabled: bool,
    /// Hours between checks; always above zero once read.
    pub interval_hours: f64,
    /// A version the user chose to skip.
    #[serde(default)]
    pub skipped_update_version: Option<String>,
}

/// The update-check defaults: enabled, every six hours.
pub const DEFAULT_UPDATE_CHECK_SETTINGS: UpdateCheckSettings = UpdateCheckSettings {
    enabled: true,
    interval_hours: 6.0,
    skipped_update_version: None,
};

/// Everything kept in the settings file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    /// How the interface looks.
    pub ui: UiSettings,
    /// How the user signs in.
    pub auth: AuthSettings,
    /// Which parts of the header are shown.
    pub header: HeaderConfig,
    /// Whether and how often to look for updates.
    pub update_check: UpdateCheckSettings,
}

/// The settings every value falls back to.
pub fn get_default_settings() -> AppSettings {
    AppSettings {
        ui: UiSettings {
            layout_style: DEFAULT_LAYOUT_STYLE.to_string(),
            theme: DEFAULT_THEME.to_string(),
            startup_logo_style: StartupLogoStyle::DEFAULT,
            startup_animation: normalize_startup_animation(&Value::Null),
            startup_header_middle_line: normalize_startup_header_middle_line(&Value::Null),
            startup_logo_rendering: normalize_startup_logo_rendering(&Value::Null),
            workspace_display_mode: WorkspaceDisplayMode::Dir,
            terminal_title_mode: WorkspaceDisplayMode::Dir,
            show_busy_loader: DEFAULT_SHOW_BUSY_LOADER,
            custom_theme: None,
        },
        auth: AuthSettings {
            preference: AuthPreference::DEFAULT,
        },
        header: HeaderConfig::default(),
        update_check: DEFAULT_UPDATE_CHECK_SETTINGS,
    }
}

// ─── Reading ─────────────────────────────────────────────────────────────────

/// An object the reference reads properties from. A JSON array counts as one with nothing
/// readable (`None`), as JavaScript sees none of the names asked for on an array.
type Source<'a> = Option<&'a Object>;

fn get<'a>(source: Source<'a>, key: &str) -> Option<&'a Value> {
    source.and_then(|object| object.get(key))
}

/// `a ?? b`: the first value unless it is missing or `null`.
fn coalesce<'a>(first: Option<&'a Value>, second: Option<&'a Value>) -> Option<&'a Value> {
    match first {
        Some(value) if !value.is_null() => Some(value),
        _ => second,
    }
}

/// The value as a JavaScript `typeof === "object"` test sees it: an object is readable, an
/// array is an object with nothing readable, anything else is not an object.
fn as_source(value: Option<&Value>) -> Option<Source<'_>> {
    match value {
        Some(Value::Object(object)) => Some(Some(object)),
        Some(Value::Array(_)) => Some(None),
        _ => None,
    }
}

/// The first text under the camelCase or the snake_case name.
fn pick_str(source: Source<'_>, camel: &str, snake: &str) -> Option<String> {
    [camel, snake]
        .iter()
        .find_map(|key| get(source, key).and_then(Value::as_str))
        .map(str::to_string)
}

/// The first flag under the camelCase or the snake_case name.
fn pick_bool(source: Source<'_>, camel: &str, snake: &str) -> Option<bool> {
    [camel, snake]
        .iter()
        .find_map(|key| get(source, key).and_then(Value::as_bool))
}

/// The value, or `null` for a missing one: the normalizers treat both alike.
fn value_or_null(value: Option<&Value>) -> &Value {
    value.unwrap_or(&NULL)
}

fn parse_terminal_title_mode(source: Source<'_>, fallback: TerminalTitleMode) -> TerminalTitleMode {
    coalesce(
        get(source, "terminalTitleMode"),
        get(source, "terminal_title_mode"),
    )
    .and_then(Value::as_str)
    .and_then(WorkspaceDisplayMode::from_id)
    .unwrap_or(fallback)
}

fn parse_workspace_display_mode(
    source: Source<'_>,
    fallback: WorkspaceDisplayMode,
) -> WorkspaceDisplayMode {
    let direct = coalesce(
        get(source, "workspaceDisplayMode"),
        get(source, "workspace_display_mode"),
    );
    if let Some(mode) = direct
        .and_then(Value::as_str)
        .and_then(WorkspaceDisplayMode::from_id)
    {
        return mode;
    }
    let legacy = coalesce(
        get(source, "directoryDisplayMode"),
        get(source, "directory_display_mode"),
    )
    .and_then(Value::as_str);
    if let Some(legacy) = legacy {
        if let Some(mode) = WorkspaceDisplayMode::from_id(legacy) {
            return mode;
        }
        if let Some(mode) = LegacyDirectoryDisplayMode::from_id(legacy) {
            return normalize_legacy_directory_display_mode(mode);
        }
    }
    fallback
}

/// Settings from the parsed contents of a settings file, in any of the shapes versions have
/// written: nested or flat, camelCase or snake_case. Anything missing, of the wrong type or
/// unknown takes its default; anything that is not an object gives the defaults.
pub fn parse_settings_data(data: &Value) -> AppSettings {
    let defaults = get_default_settings();
    let Value::Object(record) = data else {
        return defaults;
    };
    let record = Some(record);
    let ui = as_source(get(record, "ui")).unwrap_or(record);
    let auth = as_source(get(record, "auth")).unwrap_or(record);
    let header = as_source(get(record, "header")).unwrap_or(None);
    let update_check = as_source(get(record, "updateCheck"))
        .or_else(|| as_source(get(record, "update_check")))
        .unwrap_or(None);

    let custom_theme = coalesce(get(ui, "customTheme"), get(ui, "custom_theme")).cloned();
    let interval_hours = get(update_check, "intervalHours")
        .and_then(Value::as_f64)
        .or_else(|| get(update_check, "interval_hours").and_then(Value::as_f64))
        .filter(|hours| *hours > 0.0)
        .unwrap_or(DEFAULT_UPDATE_CHECK_SETTINGS.interval_hours);
    let header_flag = |camel: &str, snake: &str, fallback: bool| {
        pick_bool(header, camel, snake).unwrap_or(fallback)
    };
    let header_defaults = HeaderConfig::default();

    AppSettings {
        ui: UiSettings {
            layout_style: pick_str(ui, "layoutStyle", "layout_style")
                .unwrap_or(defaults.ui.layout_style),
            theme: pick_str(ui, "theme", "theme").unwrap_or(defaults.ui.theme),
            startup_logo_style: normalize_startup_logo_style(value_or_null(coalesce(
                get(ui, "startupLogoStyle"),
                get(ui, "startup_logo_style"),
            ))),
            startup_animation: normalize_startup_animation(value_or_null(coalesce(
                get(ui, "startupAnimation"),
                get(ui, "startup_animation"),
            ))),
            startup_header_middle_line: normalize_startup_header_middle_line(value_or_null(
                coalesce(
                    get(ui, "startupHeaderMiddleLine"),
                    get(ui, "startup_header_middle_line"),
                ),
            )),
            startup_logo_rendering: normalize_startup_logo_rendering(value_or_null(coalesce(
                get(ui, "startupLogoRendering"),
                get(ui, "startup_logo_rendering"),
            ))),
            workspace_display_mode: parse_workspace_display_mode(
                ui,
                defaults.ui.workspace_display_mode,
            ),
            terminal_title_mode: parse_terminal_title_mode(ui, defaults.ui.terminal_title_mode),
            show_busy_loader: pick_bool(ui, "showBusyLoader", "show_busy_loader")
                .unwrap_or(defaults.ui.show_busy_loader),
            custom_theme,
        },
        auth: AuthSettings {
            preference: coalesce(get(auth, "preference"), get(auth, "auth_preference"))
                .and_then(Value::as_str)
                .and_then(AuthPreference::from_id)
                .unwrap_or(AuthPreference::DEFAULT),
        },
        header: HeaderConfig {
            show_brand: header_flag("showBrand", "show_brand", header_defaults.show_brand),
            show_workspace: header_flag(
                "showWorkspace",
                "show_workspace",
                header_defaults.show_workspace,
            ),
            show_provider: header_flag(
                "showProvider",
                "show_provider",
                header_defaults.show_provider,
            ),
            show_model: header_flag("showModel", "show_model", header_defaults.show_model),
            show_reasoning: header_flag(
                "showReasoning",
                "show_reasoning",
                header_defaults.show_reasoning,
            ),
            show_context: header_flag("showContext", "show_context", header_defaults.show_context),
            show_auth_status: header_flag(
                "showAuthStatus",
                "show_auth_status",
                header_defaults.show_auth_status,
            ),
        },
        update_check: UpdateCheckSettings {
            enabled: pick_bool(update_check, "enabled", "enabled")
                .unwrap_or(DEFAULT_UPDATE_CHECK_SETTINGS.enabled),
            interval_hours,
            skipped_update_version: pick_str(
                update_check,
                "skippedUpdateVersion",
                "skipped_update_version",
            ),
        },
    }
}

// ─── Writing ─────────────────────────────────────────────────────────────────

/// A number as JavaScript holds it: whole numbers are stored as integers.
fn number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_992.0 {
        return Value::Number(Number::from(value as i64));
    }
    Number::from_f64(value).map_or(Value::Null, Value::Number)
}

/// `value` with every object's keys in JavaScript's order, as any JavaScript object holds them.
fn js_ordered(value: &Value) -> Value {
    match value {
        Value::Object(object) => {
            let mut ordered: Object = object
                .iter()
                .map(|(key, item)| (key.clone(), js_ordered(item)))
                .collect();
            ubume_json::js_key_order(&mut ordered);
            Value::Object(ordered)
        }
        Value::Array(items) => Value::Array(items.iter().map(js_ordered).collect()),
        other => other.clone(),
    }
}

/// The settings as the file stores them: nested, snake_case, in a fixed order. A missing
/// custom theme and a missing skipped version are left out.
pub fn serialize_settings(settings: &AppSettings) -> Object {
    let text = |value: &str| Value::String(value.to_string());
    let ui = &settings.ui;
    let mut ui_object = Object::new();
    ui_object.insert("layout_style".into(), text(&ui.layout_style));
    ui_object.insert("theme".into(), text(&ui.theme));
    ui_object.insert(
        "startup_logo_style".into(),
        text(ui.startup_logo_style.id()),
    );
    ui_object.insert(
        "startup_animation".into(),
        Value::Bool(ui.startup_animation),
    );
    ui_object.insert(
        "startup_header_middle_line".into(),
        text(ui.startup_header_middle_line.id()),
    );
    ui_object.insert(
        "startup_logo_rendering".into(),
        text(ui.startup_logo_rendering.id()),
    );
    ui_object.insert(
        "workspace_display_mode".into(),
        text(ui.workspace_display_mode.id()),
    );
    ui_object.insert(
        "terminal_title_mode".into(),
        text(ui.terminal_title_mode.id()),
    );
    ui_object.insert("show_busy_loader".into(), Value::Bool(ui.show_busy_loader));
    if let Some(theme) = &ui.custom_theme {
        ui_object.insert("custom_theme".into(), js_ordered(theme));
    }

    let mut auth = Object::new();
    auth.insert("preference".into(), text(settings.auth.preference.id()));

    let flags = &settings.header;
    let mut header = Object::new();
    for (key, flag) in [
        ("show_brand", flags.show_brand),
        ("show_workspace", flags.show_workspace),
        ("show_provider", flags.show_provider),
        ("show_model", flags.show_model),
        ("show_reasoning", flags.show_reasoning),
        ("show_context", flags.show_context),
        ("show_auth_status", flags.show_auth_status),
    ] {
        header.insert(key.into(), Value::Bool(flag));
    }

    let check = &settings.update_check;
    let mut update_check = Object::new();
    update_check.insert("enabled".into(), Value::Bool(check.enabled));
    update_check.insert("interval_hours".into(), number(check.interval_hours));
    if let Some(version) = &check.skipped_update_version {
        update_check.insert("skipped_update_version".into(), text(version));
    }

    let mut out = Object::new();
    out.insert("ui".into(), Value::Object(ui_object));
    out.insert("auth".into(), Value::Object(auth));
    out.insert("header".into(), Value::Object(header));
    out.insert("update_check".into(), Value::Object(update_check));
    out
}

// ─── Legacy runtime fields ───────────────────────────────────────────────────

/// A JavaScript `for…of` over a stored writable-roots value: an array gives its strings, a
/// string gives its characters, and anything else cannot be iterated.
fn writable_roots(value: &Value) -> Result<Vec<String>, String> {
    match value {
        Value::Array(items) => Ok(items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect()),
        Value::String(text) => Ok(text.chars().map(String::from).collect()),
        _ => Err("writableRoots is not iterable".to_string()),
    }
}

/// A stored policy object as the reference's normalizer reads it.
fn policy_from_raw(policy: &Object) -> Result<PartialRuntimePolicy, String> {
    let text = |key: &str| policy.get(key).and_then(Value::as_str);
    Ok(PartialRuntimePolicy {
        approval_policy: text("approvalPolicy").and_then(ApprovalPolicy::from_id),
        sandbox_mode: text("sandboxMode").and_then(SandboxMode::from_id),
        network_access: text("networkAccess").and_then(NetworkAccess::from_id),
        writable_roots: match policy.get("writableRoots") {
            None | Some(Value::Null) => None,
            Some(value) => Some(writable_roots(value)?),
        },
        service_tier: text("serviceTier").and_then(ServiceTier::from_id),
        personality: text("personality").and_then(Personality::from_id),
        allow_external_file_import: policy
            .get("allowExternalFileImport")
            .and_then(Value::as_bool),
        attachment_dir: text("attachmentDir").map(str::to_string),
    })
}

/// A stored runtime object as the reference's normalizer reads it: values of the wrong type
/// count as missing.
fn runtime_from_raw(runtime: Source<'_>) -> Result<PartialRuntimeConfig, String> {
    let text = |key: &str| get(runtime, key).and_then(Value::as_str);
    let path = |key: &str| {
        text(key).map_or(ubume_json::Tri::Absent, |path| {
            ubume_json::Tri::Value(path.to_string())
        })
    };
    Ok(PartialRuntimeConfig {
        provider: text("provider").map(str::to_string),
        model: text("model").map(str::to_string),
        reasoning_level: text("reasoningLevel").map(str::to_string),
        mode: text("mode").and_then(Mode::from_id),
        plan_mode: get(runtime, "planMode").and_then(Value::as_bool),
        antigravity_command_path: path("antigravityCommandPath"),
        codex_command_path: path("codexCommandPath"),
        policy: match get(runtime, "policy") {
            Some(Value::Object(policy)) => Some(policy_from_raw(policy)?),
            _ => None,
        },
    })
}

/// The runtime settings an older version kept in the settings file, for moving them to
/// `config.toml`: a `runtime` object, or the flat `backend`, `model`, `mode` and
/// `reasoning_level` fields. `Ok(None)` when there are none. An error is a stored value the
/// reference fails on (writable roots that are neither a list nor text).
pub fn extract_legacy_runtime(
    data: &Value,
    platform: Platform,
) -> Result<Option<RuntimeConfig>, String> {
    let Value::Object(record) = data else {
        return Ok(None);
    };
    if let Some(runtime) = as_source(record.get("runtime")) {
        return Ok(Some(normalize_runtime_config(
            &runtime_from_raw(runtime)?,
            platform,
        )));
    }
    let flat = ["backend", "model", "mode", "reasoning_level"];
    if !flat.iter().any(|key| record.contains_key(*key)) {
        return Ok(None);
    }
    let text = |key: &str| record.get(key).and_then(Value::as_str).map(str::to_string);
    let legacy = PartialRuntimeConfig {
        provider: text("backend"),
        model: text("model"),
        mode: text("mode").as_deref().and_then(Mode::from_id),
        reasoning_level: text("reasoning_level"),
        ..PartialRuntimeConfig::default()
    };
    Ok(Some(normalize_runtime_config(&legacy, platform)))
}

/// The settings record without the legacy runtime fields.
fn strip_legacy_runtime(record: &Object) -> Object {
    let mut stripped = record.clone();
    for key in ["runtime", "backend", "model", "mode", "reasoning_level"] {
        stripped.shift_remove(key);
    }
    stripped
}

/// Moves legacy runtime fields into `config.toml` (keys it already has win) and rewrites the
/// settings file without them. Nothing is written if `config.toml` cannot be read or parsed.
/// An error is a stored value the reference fails on before trying.
fn maybe_migrate_legacy_runtime(host: &Host, raw: &Value) -> Result<(), String> {
    let Some(runtime) = extract_legacy_runtime(raw, host.platform)? else {
        return Ok(());
    };
    let config_file = get_codex_config_file(host);
    let existing = if path_exists(host, &config_file) {
        let Ok(text) = read_text_file(host, &config_file) else {
            return Ok(());
        };
        let Ok(parsed) = parse_toml_document(&text) else {
            return Ok(());
        };
        parsed
    } else {
        Object::new()
    };
    let merged = merge_runtime_into_toml_config(&existing, &runtime);
    if write_text_file_atomic(
        &disk_path(host, &config_file),
        &serialize_toml_document(&merged),
    )
    .is_err()
    {
        return Ok(());
    }
    if let Value::Object(record) = raw {
        let _ = write_json_file_atomic(
            &disk_path(host, &get_settings_file(host)),
            &Value::Object(strip_legacy_runtime(record)),
        );
    }
    Ok(())
}

// ─── The three-way merge ─────────────────────────────────────────────────────

/// The methods every JavaScript object inherits. A settings object answers yes to `in` for
/// these names and gives a function for them, which JSON leaves out.
const INHERITED_METHODS: [&str; 11] = [
    "toString",
    "toLocaleString",
    "valueOf",
    "hasOwnProperty",
    "propertyIsEnumerable",
    "isPrototypeOf",
    "__defineGetter__",
    "__defineSetter__",
    "__lookupGetter__",
    "__lookupSetter__",
    "constructor",
];

const PROTO: &str = "__proto__";

/// An object the merge reads: a parsed one, or the object every JavaScript object inherits
/// from, which `obj.__proto__` gives when `obj` has no key of that name.
#[derive(Clone, Copy)]
enum Record<'a> {
    Parsed(&'a Object),
    Inherited,
}

/// What reading a property gives.
#[derive(Clone, Copy)]
enum Slot<'a> {
    Undefined,
    /// An inherited method: not undefined, but JSON leaves it out.
    Function,
    Json(&'a Value),
    /// The inherited base object: an object with no keys of its own.
    Inherited,
}

impl<'a> Record<'a> {
    fn keys(self) -> Vec<&'a String> {
        match self {
            Record::Parsed(object) => object.keys().collect(),
            Record::Inherited => Vec::new(),
        }
    }

    fn get(self, key: &str) -> Slot<'a> {
        let own = match self {
            Record::Parsed(object) => object.get(key),
            Record::Inherited => None,
        };
        match (own, self) {
            (Some(value), _) => Slot::Json(value),
            (None, _) if INHERITED_METHODS.contains(&key) => Slot::Function,
            (None, Record::Parsed(_)) if key == PROTO => Slot::Inherited,
            (None, Record::Inherited) if key == PROTO => Slot::Json(&NULL),
            (None, _) => Slot::Undefined,
        }
    }

    /// JavaScript's `key in object`, which also sees inherited names.
    fn has(self, key: &str) -> bool {
        key == PROTO
            || INHERITED_METHODS.contains(&key)
            || matches!(self, Record::Parsed(object) if object.contains_key(key))
    }
}

impl<'a> Slot<'a> {
    /// `JSON.stringify` of the value; `None` where it gives `undefined`.
    fn json(self) -> Option<String> {
        match self {
            Slot::Undefined | Slot::Function => None,
            Slot::Json(value) => Some(ubume_json::stringify(value)),
            Slot::Inherited => Some("{}".to_string()),
        }
    }

    fn as_record(self) -> Option<Record<'a>> {
        match self {
            Slot::Json(Value::Object(object)) => Some(Record::Parsed(object)),
            Slot::Inherited => Some(Record::Inherited),
            _ => None,
        }
    }
}

/// `merged[key] = value` as JavaScript does it, seen through JSON: a value without a JSON
/// form drops the key, and assigning `__proto__` without an own key of that name changes
/// only the object's prototype, which JSON does not show.
fn assign(merged: &mut Object, key: &str, value: Slot<'_>) {
    if key == PROTO && !merged.contains_key(PROTO) {
        return;
    }
    match value {
        Slot::Undefined | Slot::Function => {
            merged.shift_remove(key);
        }
        Slot::Json(value) => {
            merged.insert(key.to_string(), value.clone());
        }
        Slot::Inherited => {
            merged.insert(key.to_string(), Value::Object(Object::new()));
        }
    }
}

/// Applies the changes from `base` to `next` onto `disk`, keeping keys only `disk` has.
/// Objects changed on both sides are merged key by key.
fn merge_changed_settings(base: Record<'_>, next: Record<'_>, disk: Record<'_>) -> Object {
    let mut merged = match disk {
        Record::Parsed(object) => object.clone(),
        Record::Inherited => Object::new(),
    };
    let mut keys: Vec<&String> = base.keys();
    for key in next.keys() {
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    for key in keys {
        let before = base.get(key);
        let after = next.get(key);
        if before.json() == after.json() {
            if !disk.has(key) && !matches!(after, Slot::Undefined) {
                assign(&mut merged, key, after);
            }
            continue;
        }
        match (
            before.as_record(),
            after.as_record(),
            disk.get(key).as_record(),
        ) {
            (Some(before), Some(after), Some(on_disk)) => {
                let nested = Value::Object(merge_changed_settings(before, after, on_disk));
                assign(&mut merged, key, Slot::Json(&nested));
            }
            _ => assign(&mut merged, key, after),
        }
    }
    ubume_json::js_key_order(&mut merged);
    merged
}

// ─── Loading and saving ──────────────────────────────────────────────────────

/// The settings file's contents when it holds a JSON object.
fn read_settings_file_object(host: &Host) -> Option<Object> {
    let text = read_text_file(host, &get_settings_file(host)).ok()?;
    match ubume_json::parse(&text) {
        Ok(Value::Object(object)) => Some(object),
        _ => None,
    }
}

/// Loads and saves the settings file for one copy of the app. It remembers what it last
/// loaded or saved, so a save writes only the fields changed since then and keeps newer
/// values another copy saved for the rest. Make one per app and use it for every load and
/// save.
#[derive(Debug, Clone, Default)]
pub struct SettingsStore {
    baseline: Option<Object>,
}

impl SettingsStore {
    /// A store that has neither loaded nor saved yet.
    pub fn new() -> SettingsStore {
        SettingsStore::default()
    }

    /// Reads `~/.ubume-settings.json`, first copying `~/.codexa-settings.json` to it when
    /// only the old file exists, and moves legacy runtime fields to `config.toml`. A missing,
    /// unreadable or corrupt file gives the defaults.
    pub fn load_settings(&mut self, host: &Host) -> AppSettings {
        self.try_load(host)
            .unwrap_or_else(|_| get_default_settings())
    }

    fn try_load(&mut self, host: &Host) -> Result<AppSettings, String> {
        let settings_file = get_settings_file(host);
        let legacy_file = get_legacy_settings_file(host);
        let text = if path_exists(host, &settings_file) {
            read_text_file(host, &settings_file)?
        } else if path_exists(host, &legacy_file) {
            let mut text = read_text_file(host, &legacy_file)?;
            if let Ok(parsed) = ubume_json::parse(&text) {
                if !parsed.is_object() {
                    return Ok(get_default_settings());
                }
                let copied = write_text_file_if_absent(
                    &disk_path(host, &settings_file),
                    &ubume_json::stringify_pretty(&parsed),
                );
                if let Ok(false) = copied {
                    // Another copy migrated first: read what it wrote.
                    if let Ok(current) = read_text_file(host, &settings_file) {
                        text = current;
                    }
                }
            }
            text
        } else {
            return Ok(get_default_settings());
        };
        let raw = ubume_json::parse(&text)?;
        maybe_migrate_legacy_runtime(host, &raw)?;
        let settings = parse_settings_data(&raw);
        self.baseline = Some(serialize_settings(&settings));
        Ok(settings)
    }

    /// Writes `settings` to `~/.ubume-settings.json` in one step. After a load or save, only
    /// fields changed since then are written over the file's current contents; keys this
    /// version does not know are kept.
    pub fn save_settings(&mut self, host: &Host, settings: &AppSettings) {
        let next = serialize_settings(settings);
        let disk = self
            .baseline
            .as_ref()
            .and_then(|_| read_settings_file_object(host));
        let payload = match (&self.baseline, &disk) {
            (Some(base), Some(disk)) => merge_changed_settings(
                Record::Parsed(base),
                Record::Parsed(&next),
                Record::Parsed(disk),
            ),
            _ => next.clone(),
        };
        let path = disk_path(host, &get_settings_file(host));
        if write_json_file_atomic(&path, &Value::Object(payload)).is_ok() {
            self.baseline = Some(next);
        }
    }
}

/// Stores the execution mode and plan flag in the `[ubume]` table of `~/.codex/config.toml`,
/// keeping every other key. The first time, a pre-rename `[codexa]` table seeds `[ubume]`;
/// it is left as it is. Failures are ignored.
pub fn save_runtime_mode_preference(host: &Host, mode: Mode, plan_mode: bool) {
    let config_file = get_codex_config_file(host);
    let mut current = if path_exists(host, &config_file) {
        let Ok(text) = read_text_file(host, &config_file) else {
            return;
        };
        let Ok(parsed) = parse_toml_document(&text) else {
            return;
        };
        parsed
    } else {
        Object::new()
    };
    // TOML has no null, so a present key always wins here.
    let source = current.get("ubume").or_else(|| current.get("codexa"));
    let mut table = match source {
        Some(Value::Object(existing)) => existing.clone(),
        _ => Object::new(),
    };
    table.insert("mode".into(), Value::String(mode.id().to_string()));
    table.insert("plan_mode".into(), Value::Bool(plan_mode));
    current.insert("ubume".into(), Value::Object(table));
    let _ = write_text_file_atomic(
        &disk_path(host, &config_file),
        &serialize_toml_document(&current),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use ubume_json::json;

    fn object(value: Value) -> Object {
        match value {
            Value::Object(object) => object,
            _ => panic!("expected an object"),
        }
    }

    /// The merge as JSON text, so key order counts.
    fn merge(base: Value, next: Value, disk: Value) -> String {
        let (base, next, disk) = (object(base), object(next), object(disk));
        ubume_json::stringify(&Value::Object(merge_changed_settings(
            Record::Parsed(&base),
            Record::Parsed(&next),
            Record::Parsed(&disk),
        )))
    }

    #[test]
    fn unchanged_fields_keep_what_another_copy_saved() {
        assert_eq!(
            merge(
                json!({"a": {"x": 1, "y": 1}}),
                json!({"a": {"x": 2, "y": 1}}),
                json!({"z": true, "a": {"y": 5, "w": 0}}),
            ),
            ubume_json::stringify(&json!({"z": true, "a": {"y": 5, "w": 0, "x": 2}}))
        );
    }

    #[test]
    fn inherited_names_behave_as_in_javascript() {
        // `toString` is "in" every object, so an unchanged value is not added back.
        assert_eq!(
            merge(json!({"toString": 1}), json!({"toString": 1}), json!({})),
            ubume_json::stringify(&json!({}))
        );
        // A key the new value lacks reads as the inherited method, which JSON drops.
        assert_eq!(
            merge(
                json!({"valueOf": 1}),
                json!({}),
                json!({"valueOf": 2, "k": 0})
            ),
            ubume_json::stringify(&json!({"k": 0}))
        );
        // Assigning `__proto__` without an own key of that name is invisible in JSON.
        assert_eq!(
            merge(json!({}), json!({"__proto__": {"a": 1}}), json!({"k": 0})),
            ubume_json::stringify(&json!({"k": 0}))
        );
        assert_eq!(
            merge(
                json!({}),
                json!({"__proto__": 3}),
                json!({"__proto__": 1, "k": 0})
            ),
            ubume_json::stringify(&json!({"__proto__": 3, "k": 0}))
        );
    }

    #[test]
    fn new_array_index_keys_take_their_javascript_place() {
        assert_eq!(
            merge(json!({}), json!({"5": 1}), json!({"b": 0, "9": 2})),
            ubume_json::stringify(&json!({"5": 1, "9": 2, "b": 0}))
        );
    }
}
