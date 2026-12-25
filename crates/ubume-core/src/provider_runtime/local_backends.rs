//! Requests to the local servers the Local runtime talks to, and their answers: LM Studio's
//! management API (its model list in either of its two shapes, and one model's details), and
//! Unsloth Studio (its address, the API key it accepts, its live inference status, the
//! loopback identity proof and the agent keys Studio caches on disk).
//!
//! Every request goes through an [`HttpClient`] and honours [`RequestLimits`]: the caller's
//! cancel token and an optional time limit shared by all of an operation's requests.
//!
//! None of these requests is meant to follow a redirect: a redirect answer is a non-success
//! status and fails like one. A client that follows redirects on its own, as
//! [`SystemHttp`](crate::http::SystemHttp) does, answers with the redirect's target instead.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use hmac::{Hmac, KeyInit, Mac};
use reqwest::Url;
use sha2::Sha256;
use ubume_json::{Object, Tri, Value};
use ubume_text::js;

use crate::cancel::CancelToken;
use crate::computer_use::browser::tools::js_string;
use crate::env::{Env, Platform};
use crate::host::home_dir;
use crate::http::{HttpClient, HttpError, Request, Response};
use crate::path::Flavor;

/// Where Unsloth Studio listens when nothing else is configured.
pub const DEFAULT_UNSLOTH_ROOT_URL: &str = "http://127.0.0.1:8888";

// ─── Request limits ─────────────────────────────────────────────────────────────────────────

/// What cuts an operation's requests short: the caller's cancel token, and a moment after
/// which every request fails as timed out.
#[derive(Debug, Clone, Copy)]
pub struct RequestLimits<'a> {
    /// Cancelling it aborts the request in flight and every later one.
    pub cancel: &'a CancelToken,
    /// Requests still running at this moment fail with a timeout; later ones are not sent.
    pub deadline: Option<Instant>,
}

impl<'a> RequestLimits<'a> {
    /// Limits that only the cancel token sets.
    pub fn new(cancel: &'a CancelToken) -> RequestLimits<'a> {
        RequestLimits {
            cancel,
            deadline: None,
        }
    }

    /// Limits that end `limit` from now, or when `cancel` is cancelled.
    pub fn with_timeout(cancel: &'a CancelToken, limit: Duration) -> RequestLimits<'a> {
        RequestLimits {
            cancel,
            deadline: Instant::now().checked_add(limit),
        }
    }

    /// Whether the time limit has passed.
    pub fn expired(&self) -> bool {
        self.deadline.is_some_and(|at| Instant::now() >= at)
    }

    /// Sends `request` with what is left of the time limit. A cancelled token fails it as
    /// aborted and a passed limit as timed out, without sending anything.
    pub fn send(&self, http: &dyn HttpClient, request: Request) -> Result<Response, HttpError> {
        if self.cancel.is_cancelled() {
            return Err(HttpError::aborted());
        }
        let request = match self.deadline {
            Some(at) => {
                let left = at.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(HttpError::timeout());
                }
                request.timeout(left)
            }
            None => request,
        };
        http.send(request, self.cancel)
    }
}

// ─── Small JavaScript helpers ───────────────────────────────────────────────────────────────

/// `encodeURIComponent`: everything but ASCII letters, digits and `-_.!~*'()` is
/// percent-encoded as UTF-8.
pub fn encode_uri_component(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// JavaScript's `Number(text)` for text: blank is 0; decimals with an optional sign and
/// exponent, `Infinity`, and unsigned `0x`, `0o` and `0b` integers are read; anything else is
/// NaN.
pub(crate) fn js_number_from_text(text: &str) -> f64 {
    let trimmed = js::trim(text);
    if trimmed.is_empty() {
        return 0.0;
    }
    match trimmed {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    for (prefix, radix) in [("0x", 16), ("0o", 8), ("0b", 2)] {
        let lower = trimmed.get(..2).map(str::to_ascii_lowercase);
        if lower.as_deref() == Some(prefix) {
            let digits = &trimmed[2..];
            if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
                return f64::NAN;
            }
            return digits.chars().fold(0.0, |total, c| {
                total * f64::from(radix) + f64::from(c.to_digit(radix).unwrap_or(0))
            });
        }
    }
    let unsigned = trimmed.strip_prefix(['+', '-']).unwrap_or(trimmed);
    let (mantissa, exponent) = match unsigned.find(['e', 'E']) {
        Some(at) => (&unsigned[..at], Some(&unsigned[at + 1..])),
        None => (unsigned, None),
    };
    let mantissa_ok = {
        let mut parts = mantissa.splitn(2, '.');
        let whole = parts.next().unwrap_or("");
        let fraction = parts.next().unwrap_or("");
        (!whole.is_empty() || !fraction.is_empty())
            && whole.bytes().all(|byte| byte.is_ascii_digit())
            && fraction.bytes().all(|byte| byte.is_ascii_digit())
    };
    let exponent_ok = exponent.is_none_or(|exponent| {
        let digits = exponent.strip_prefix(['+', '-']).unwrap_or(exponent);
        !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
    });
    if mantissa_ok && exponent_ok {
        trimmed.parse::<f64>().unwrap_or(f64::NAN)
    } else {
        f64::NAN
    }
}

/// Puts integer-like keys first, in numeric order, as JavaScript lists an object's keys.
pub(crate) fn js_ordered(mut object: Object) -> Object {
    ubume_json::js_key_order(&mut object);
    object
}

/// Inserts `source`'s entries into `target` in order, as an object spread does: a key that is
/// already there keeps its place and takes the new value.
pub(crate) fn spread(target: &mut Object, source: &Object) {
    for (key, value) in source {
        target.insert(key.clone(), value.clone());
    }
}

/// Whether `text` is 64 hexadecimal digits, either case.
fn is_hex_64(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// The bytes of a string of hexadecimal digit pairs.
fn hex_bytes(text: &str) -> Vec<u8> {
    text.as_bytes()
        .chunks(2)
        .filter_map(|pair| std::str::from_utf8(pair).ok())
        .filter_map(|pair| u8::from_str_radix(pair, 16).ok())
        .collect()
}

/// The `Authorization` value carrying `key` as a bearer token, without the leading and
/// trailing spaces, tabs and line breaks a request header loses on the way out: an empty or
/// blank key leaves `Bearer` alone.
pub(crate) fn bearer_value(key: &str) -> String {
    format!("Bearer {key}")
        .trim_matches(['\t', '\n', '\r', ' '])
        .to_string()
}

/// `request` with a bearer token, when there is a non-empty key.
fn bearer(request: Request, api_key: Option<&str>) -> Request {
    match api_key.filter(|key| !key.is_empty()) {
        Some(key) => request.header("Authorization", &bearer_value(key)),
        None => request,
    }
}

// ─── LM Studio ──────────────────────────────────────────────────────────────────────────────

/// One model as LM Studio describes it. The record keeps its keys in the order the server or
/// the parser gave them; its `id` is always a string.
#[derive(Debug, Clone, PartialEq)]
pub struct LmStudioModelInfo {
    record: Object,
}

impl LmStudioModelInfo {
    /// A model from a record whose `id` is a string; `None` otherwise.
    pub fn from_record(record: Object) -> Option<LmStudioModelInfo> {
        matches!(record.get("id"), Some(Value::String(_))).then_some(LmStudioModelInfo { record })
    }

    /// The name requests use for this model.
    pub fn id(&self) -> &str {
        self.text("id").unwrap_or("")
    }

    /// `loaded` or `not-loaded`, when the server says.
    pub fn state(&self) -> Option<&str> {
        self.text("state")
    }

    /// A string field, when the record has one.
    pub fn text(&self, key: &str) -> Option<&str> {
        self.record.get(key).and_then(Value::as_str)
    }

    /// A number field, when the record has one.
    pub fn number(&self, key: &str) -> Option<f64> {
        self.record.get(key).and_then(Value::as_f64)
    }

    /// A field of any kind.
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.record.get(key)
    }

    /// The whole record.
    pub fn record(&self) -> &Object {
        &self.record
    }

    /// The whole record, taken.
    pub fn into_record(self) -> Object {
        self.record
    }
}

/// LM Studio's model list, in its normalized shape.
#[derive(Debug, Clone, PartialEq)]
pub struct LmStudioModelList {
    /// The models listed, in the server's order.
    pub data: Vec<LmStudioModelInfo>,
    /// The list's `object` field, when the server gave a string.
    pub object: Option<String>,
}

/// The LM Studio management API root for an OpenAI-compatible base address: its origin
/// followed by `/api/v0`. `None` when the address is not a URL.
pub fn derive_lm_studio_api_root(base_url: &str) -> Option<String> {
    let url = Url::parse(base_url).ok()?;
    Some(format!("{}/api/v0", url.origin().ascii_serialization()))
}

/// Asks LM Studio for one model's details. Any failure, a non-success status, or an answer
/// that is not an object with a string `id` gives `None`, and so does a redirect.
pub fn fetch_lm_studio_model_info(
    http: &dyn HttpClient,
    api_root: &str,
    model_id: &str,
    api_key: Option<&str>,
    limits: RequestLimits<'_>,
) -> Option<LmStudioModelInfo> {
    let url = format!("{api_root}/models/{}", encode_uri_component(model_id));
    let response = limits
        .send(http, bearer(Request::get(&url).manual_redirect(), api_key))
        .ok()?;
    if !response.ok() {
        return None;
    }
    match response.json().ok()? {
        Value::Object(record) => LmStudioModelInfo::from_record(record),
        _ => None,
    }
}

/// One entry of the older `data` shape, or `None` when it is not a usable chat model.
fn parse_model_info(value: &Value) -> Option<LmStudioModelInfo> {
    let record = value.as_object()?;
    let id = record.get("id").and_then(Value::as_str)?;
    if js::trim(id).is_empty() {
        return None;
    }
    let kind = record
        .get("type")
        .map_or_else(|| "undefined".to_string(), js_string);
    if ["embedding", "embeddings", "decision", "drafter"].contains(&kind.as_str()) {
        return None;
    }
    let mut info = Object::new();
    info.insert("id".into(), Value::String(id.to_string()));
    for key in [
        "object",
        "type",
        "publisher",
        "arch",
        "compatibility_type",
        "quantization",
        "state",
    ] {
        if let Some(Value::String(text)) = record.get(key) {
            info.insert(key.into(), Value::String(text.clone()));
        }
    }
    for key in ["max_context_length", "loaded_context_length"] {
        if let Some(number @ Value::Number(_)) = record.get(key) {
            info.insert(key.into(), number.clone());
        }
    }
    if let Some(Value::Array(items)) = record.get("capabilities") {
        let strings = items.iter().filter(|item| item.is_string()).cloned();
        info.insert("capabilities".into(), Value::Array(strings.collect()));
    }
    LmStudioModelInfo::from_record(info)
}

/// The entries of one model of the management API's `models` shape: one per loaded instance,
/// or a single not-loaded entry when nothing of it is loaded.
fn management_entries(model: &Object, data: &mut Vec<LmStudioModelInfo>) {
    let Some(Value::String(key)) = model.get("key") else {
        return;
    };
    if model.get("type").and_then(Value::as_str) != Some("llm") {
        return;
    }
    let capabilities = model.get("capabilities").and_then(Value::as_object);
    let flag = |name: &str| match capabilities.and_then(|record| record.get(name)) {
        Some(Value::Bool(flag)) => Some(*flag),
        _ => None,
    };
    let mut base = Object::new();
    base.insert("id".into(), Value::String(key.clone()));
    base.insert("model_key".into(), Value::String(key.clone()));
    base.insert("type".into(), Value::String("llm".into()));
    base.insert("state".into(), Value::String("not-loaded".into()));
    if let Some(number @ Value::Number(_)) = model.get("max_context_length") {
        base.insert("max_context_length".into(), number.clone());
    }
    if let Some(flag) = flag("trained_for_tool_use") {
        base.insert("supports_tool_calls".into(), Value::Bool(flag));
    }
    if let Some(flag) = flag("vision") {
        base.insert("supports_vision".into(), Value::Bool(flag));
    }
    let instances = match model.get("loaded_instances") {
        Some(Value::Array(instances)) => instances.as_slice(),
        _ => &[],
    };
    if instances.is_empty() {
        data.extend(LmStudioModelInfo::from_record(base.clone()));
    }
    for instance in instances.iter().filter_map(Value::as_object) {
        let Some(Value::String(id)) = instance.get("id") else {
            continue;
        };
        let mut entry = base.clone();
        entry.insert("id".into(), Value::String(id.clone()));
        entry.insert("state".into(), Value::String("loaded".into()));
        let config = instance.get("config").and_then(Value::as_object);
        if let Some(number @ Value::Number(_)) =
            config.and_then(|config| config.get("context_length"))
        {
            entry.insert("loaded_context_length".into(), number.clone());
        }
        data.extend(LmStudioModelInfo::from_record(entry));
    }
}

/// Normalizes LM Studio's two model-list shapes: the management API's `models`, one entry per
/// loaded instance (or one not-loaded entry per downloaded model), and the older `data`
/// list. Embedding and helper models are left out; any other body gives `None`.
pub fn parse_lm_studio_models_response(body: &Value) -> Option<LmStudioModelList> {
    let record = body.as_object()?;
    if let Some(Value::Array(models)) = record.get("models") {
        let mut data = Vec::new();
        for model in models.iter().filter_map(Value::as_object) {
            management_entries(model, &mut data);
        }
        return Some(LmStudioModelList {
            data,
            object: Some("list".into()),
        });
    }
    let Some(Value::Array(items)) = record.get("data") else {
        return None;
    };
    Some(LmStudioModelList {
        object: record
            .get("object")
            .and_then(Value::as_str)
            .map(str::to_string),
        data: items.iter().filter_map(parse_model_info).collect(),
    })
}

/// Reads LM Studio's model inventory from its management API, apart from the
/// OpenAI-compatible model list. With `prefer_v1` the newer `/api/v1` root is asked first, and
/// `api_root` only when that is missing or answers with something that is not LM Studio's
/// own list. A refused token is an error, and the next root is not tried with it; any other
/// failure, a redirect included, gives `None`.
pub fn fetch_lm_studio_models(
    http: &dyn HttpClient,
    api_root: &str,
    api_key: Option<&str>,
    prefer_v1: bool,
    limits: RequestLimits<'_>,
) -> Result<Option<LmStudioModelList>, String> {
    let mut roots = Vec::new();
    if prefer_v1 {
        roots.push(match api_root.strip_suffix("/api/v0") {
            Some(origin) => format!("{origin}/api/v1"),
            None => api_root.to_string(),
        });
    }
    roots.push(api_root.to_string());
    let mut seen = HashSet::new();
    roots.retain(|root| seen.insert(root.clone()));
    for root in roots {
        let request = Request::get(&format!("{root}/models")).manual_redirect();
        let request = bearer(request, api_key);
        let Ok(response) = limits.send(http, request) else {
            return Ok(None);
        };
        match response.status {
            401 | 403 => {
                return Err(format!(
                    "LM Studio management API authentication failed (HTTP {}). Check the configured API token.",
                    response.status
                ));
            }
            404 | 405 | 501 => continue,
            _ if !response.ok() => return Ok(None),
            _ => {}
        }
        let Ok(parsed) = response.json() else {
            return Ok(None);
        };
        // A generic OpenAI /models answer is not evidence of LM Studio's own inventory.
        let management_list = parsed
            .as_object()
            .is_some_and(|record| matches!(record.get("models"), Some(Value::Array(_))));
        if prefer_v1 && root != api_root && !management_list {
            continue;
        }
        return Ok(parse_lm_studio_models_response(&parsed));
    }
    Ok(None)
}

// ─── Unsloth Studio ─────────────────────────────────────────────────────────────────────────

crate::string_enum! {
    /// Where the API key of an Unsloth connection came from.
    pub enum UnslothAuthSource {
        Environment = "environment",
        Config = "config",
        AgentCache = "agent-cache",
    }
}

/// A checked Unsloth Studio connection: where it is, the key it accepted, and the models it
/// serves.
#[derive(Debug, Clone, PartialEq)]
pub struct UnslothConnection {
    /// Studio's address without `/v1`.
    pub root_url: String,
    /// The OpenAI-compatible address: `root_url` followed by `/v1`.
    pub base_url: String,
    /// The key Studio accepted.
    pub api_key: String,
    /// Where that key came from.
    pub auth_source: UnslothAuthSource,
    /// The loaded models. Each record has a string `id` and a boolean `loaded`; the model the
    /// status names as active carries the whole status besides.
    pub models: Vec<Object>,
    /// The live engine status read with the key, when Studio has the status API.
    pub status: Option<Object>,
}

impl UnslothConnection {
    /// The connection in the reference's shape: `rootUrl`, `baseUrl`, `apiKey`, `authSource`,
    /// `models` and, when known, `status`.
    pub fn to_value(&self) -> Value {
        let mut value = Object::new();
        value.insert("rootUrl".into(), Value::String(self.root_url.clone()));
        value.insert("baseUrl".into(), Value::String(self.base_url.clone()));
        value.insert("apiKey".into(), Value::String(self.api_key.clone()));
        value.insert(
            "authSource".into(),
            Value::String(self.auth_source.id().into()),
        );
        value.insert(
            "models".into(),
            Value::Array(self.models.iter().cloned().map(Value::Object).collect()),
        );
        if let Some(status) = &self.status {
            value.insert("status".into(), Value::Object(status.clone()));
        }
        Value::Object(value)
    }
}

/// The `id` of an Unsloth model record.
pub fn unsloth_model_id(model: &Object) -> &str {
    model.get("id").and_then(Value::as_str).unwrap_or("")
}

/// The address of Unsloth Studio in one spelling: `localhost` becomes `127.0.0.1`; trailing
/// slashes, a final `/v1`, the query and the fragment are dropped. A blank value is Studio's
/// default address; anything that is not a URL fails with `Invalid URL`.
pub fn normalize_unsloth_root_url(value: &str) -> Result<String, String> {
    let trimmed = js::trim(value);
    let input = if trimmed.is_empty() {
        DEFAULT_UNSLOTH_ROOT_URL
    } else {
        trimmed
    };
    let mut url = Url::parse(input).map_err(|_| "Invalid URL".to_string())?;
    if url
        .host_str()
        .is_some_and(|host| host.eq_ignore_ascii_case("localhost"))
    {
        let _ = url.set_host(Some("127.0.0.1"));
    }
    if !url.cannot_be_a_base() {
        let path = url.path().trim_end_matches('/');
        let without_v1 = match path.len().checked_sub(3) {
            Some(at)
                if path
                    .get(at..)
                    .is_some_and(|tail| tail.eq_ignore_ascii_case("/v1")) =>
            {
                &path[..at]
            }
            _ => path,
        };
        let path = if without_v1.is_empty() {
            "/".to_string()
        } else {
            without_v1.to_string()
        };
        url.set_path(&path);
    }
    url.set_query(None);
    url.set_fragment(None);
    let text = url.to_string();
    Ok(text.strip_suffix('/').unwrap_or(&text).to_string())
}

/// Whether Studio's address is this machine: `localhost`, `::1`, or a host whose dotted parts
/// read as four integers, the first 127.
fn is_loopback_unsloth_url(value: &str) -> bool {
    let Ok(url) = Url::parse(value) else {
        return false;
    };
    let hostname = url.host_str().unwrap_or("").to_lowercase();
    if hostname == "localhost" || hostname == "::1" {
        return true;
    }
    let parts: Vec<f64> = hostname.split('.').map(js_number_from_text).collect();
    parts.len() == 4
        && parts
            .iter()
            .all(|part| part.is_finite() && part.trunc() == *part)
        && parts[0] == 127.0
}

/// The path rules of `platform`.
fn flavor(platform: Platform) -> Flavor {
    if platform.is_windows() {
        Flavor::Win32
    } else {
        Flavor::Posix
    }
}

/// The folder Studio keeps its credentials in, under `USERPROFILE`, else `HOME` (each only
/// when not blank), else the home the system reports.
fn unsloth_auth_dir(env: &Env, platform: Platform) -> String {
    let home = env
        .get_trimmed("USERPROFILE")
        .or_else(|| env.get_trimmed("HOME"))
        .map_or_else(|| home_dir(&Env::new(platform)), str::to_string);
    flavor(platform).join(&[&home, ".unsloth", "studio", "auth"])
}

/// Studio's identity secret from its credential database: 32 bytes written as 64 hexadecimal
/// digits. `None` when the database or the secret is missing or unreadable.
fn read_identity_secret(env: &Env, platform: Platform) -> Option<Vec<u8>> {
    use rusqlite::types::Value as SqlValue;
    use rusqlite::{Connection, OpenFlags};
    let path = flavor(platform).join(&[&unsloth_auth_dir(env, platform), "auth.db"]);
    std::fs::metadata(&path).ok()?;
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let database = Connection::open_with_flags(&path, flags).ok()?;
    let mut statement = database
        .prepare("SELECT value FROM app_secrets WHERE key = ?")
        .ok()?;
    let mut rows = statement.query(["studio_identity_secret"]).ok()?;
    let value: SqlValue = rows.next().ok()??.get(0).ok()?;
    match value {
        SqlValue::Text(text) if is_hex_64(&text) => Some(hex_bytes(&text)),
        _ => None,
    }
}

/// What Studio signs to prove its identity: the nonce, then `|host|port`.
fn proof_message(nonce: &[u8], hostname: &str, port: u16) -> Vec<u8> {
    let lower = hostname.to_lowercase();
    let host = if lower == "localhost" {
        "127.0.0.1"
    } else {
        &lower
    };
    let mut message = nonce.to_vec();
    message.extend_from_slice(format!("|{host}|{port}").as_bytes());
    message
}

/// A fresh random nonce.
fn random_nonce() -> [u8; 32] {
    let mut bytes = [0u8; 32];
    if getrandom::fill(&mut bytes).is_err() {
        bytes[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
        bytes[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    }
    bytes
}

/// Proves that the server at `root_url` is the local Studio that owns the identity secret: it
/// must answer a fresh nonce with the secret's HMAC. Only loopback addresses are tried, and a
/// redirect is no proof. A server that cannot be reached is an error, not a failed proof.
fn verify_unsloth_identity(
    http: &dyn HttpClient,
    root_url: &str,
    options: &UnslothConnectionOptions,
    nonce: [u8; 32],
    limits: RequestLimits<'_>,
) -> Result<bool, String> {
    if !is_loopback_unsloth_url(root_url) {
        return Ok(false);
    }
    let secret = match &options.identity_secret {
        Tri::Absent => read_identity_secret(&options.env, options.platform),
        Tri::Null => None,
        Tri::Value(secret) => Some(secret.clone()),
    };
    let Some(secret) = secret.filter(|secret| secret.len() == 32) else {
        return Ok(false);
    };
    let Ok(url) = Url::parse(root_url) else {
        return Ok(false);
    };
    let port = url
        .port()
        .unwrap_or(if url.scheme() == "https" { 443 } else { 80 });
    let encoded = STANDARD.encode(nonce).replace('+', "-").replace('/', "_");
    let Ok(mut identity) = url.join("/api/auth/identity") else {
        return Ok(false);
    };
    identity
        .query_pairs_mut()
        .clear()
        .append_pair("nonce", &encoded);
    let response = limits
        .send(http, Request::get(identity.as_str()).manual_redirect())
        .map_err(|_| "Could not connect to the Unsloth server.".to_string())?;
    if !response.ok() {
        return Ok(false);
    }
    let Ok(body) = response.json() else {
        return Ok(false);
    };
    let Some(Value::String(proof)) = body.as_object().and_then(|body| body.get("proof")) else {
        return Ok(false);
    };
    if !is_hex_64(proof) {
        return Ok(false);
    }
    let Ok(mut mac) = <Hmac<Sha256> as KeyInit>::new_from_slice(&secret) else {
        return Ok(false);
    };
    mac.update(&proof_message(&nonce, url.host_str().unwrap_or(""), port));
    Ok(mac.verify_slice(&hex_bytes(proof)).is_ok())
}

/// The agent keys Studio cached for the server at `root_url`: its `saved` and `minted`
/// lists, strings starting with `sk-unsloth-` only, each once. Empty when the file is missing
/// or unreadable.
fn cached_keys_for_server(root_url: &str, env: &Env, platform: Platform) -> Vec<String> {
    let path = flavor(platform).join(&[&unsloth_auth_dir(env, platform), "agent_api_key.json"]);
    let Ok(bytes) = std::fs::read(&path) else {
        return Vec::new();
    };
    let Ok(parsed) = ubume_json::parse(&String::from_utf8_lossy(&bytes)) else {
        return Vec::new();
    };
    let Some(entry) = parsed
        .get("servers")
        .and_then(|servers| servers.get(root_url))
    else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    ["saved", "minted"]
        .iter()
        .filter_map(|name| entry.get(*name).and_then(Value::as_array))
        .flatten()
        .filter_map(Value::as_str)
        .filter(|key| key.starts_with("sk-unsloth-"))
        .filter(|key| seen.insert(key.to_string()))
        .map(str::to_string)
        .collect()
}

/// The models and status a key was accepted with.
struct Snapshot {
    models: Vec<Object>,
    status: Option<Object>,
}

const INVALID_STATUS: &str =
    "Unsloth returned an invalid inference status; loaded-model state is unknown.";

/// Whether an id list in the status is malformed: present, not null, and not a list of
/// non-blank strings.
fn malformed_list(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Array(items)) => items.iter().any(|item| match item {
            Value::String(id) => js::trim(id).is_empty(),
            _ => true,
        }),
        Some(_) => true,
    }
}

/// The loaded models of a live status: the `loaded` and `serving` lists, or the active model
/// alone when the status has neither list (older Studio versions).
fn models_from_status(status: &Object) -> Vec<Object> {
    let lists: Vec<&Vec<Value>> = ["loaded", "serving"]
        .iter()
        .filter_map(|name| status.get(*name).and_then(Value::as_array))
        .collect();
    let mut ids: Vec<String> = lists
        .iter()
        .flat_map(|list| list.iter())
        .filter_map(Value::as_str)
        .filter(|id| !js::trim(id).is_empty())
        .map(str::to_string)
        .collect();
    // An explicit empty list is authoritative: a stale active model is not loaded.
    if lists.is_empty()
        && let Some(Value::String(active)) = status.get("active_model")
        && !js::trim(active).is_empty()
    {
        ids.push(active.clone());
    }
    let mut seen = HashSet::new();
    ids.retain(|id| seen.insert(id.clone()));
    let active = status.get("active_model").and_then(Value::as_str);
    ids.into_iter()
        .map(|id| {
            let mut model = Object::new();
            if active == Some(id.as_str()) {
                spread(&mut model, status);
            }
            model.insert("id".into(), Value::String(id));
            model.insert("loaded".into(), Value::Bool(true));
            js_ordered(model)
        })
        .collect()
}

/// Checks `api_key` against Studio; `None` when Studio refuses it. Studio's live inference
/// status answers with the loaded models; a server without that API is asked for its
/// `/v1/models` list instead. A malformed status and other failures are errors, never an
/// empty success.
fn key_accepted(
    http: &dyn HttpClient,
    root_url: &str,
    api_key: &str,
    limits: RequestLimits<'_>,
) -> Result<Option<Snapshot>, String> {
    let authorized = |path: &str| {
        Request::get(&format!("{root_url}{path}"))
            .manual_redirect()
            .header("Authorization", &bearer_value(api_key))
    };
    let response = limits
        .send(http, authorized("/api/inference/status"))
        .map_err(|error| error.message)?;
    match response.status {
        401 | 403 => return Ok(None),
        _ if response.ok() => {
            let body = response.json().map_err(|error| error.message)?;
            let status = body
                .as_object()
                .filter(|status| {
                    ["active_model", "loaded", "serving", "loading"]
                        .iter()
                        .any(|field| status.contains_key(*field))
                })
                .ok_or_else(|| INVALID_STATUS.to_string())?;
            let active_malformed = !matches!(
                status.get("active_model"),
                None | Some(Value::Null | Value::String(_))
            );
            let lists_malformed = ["loaded", "serving", "loading"]
                .iter()
                .any(|name| malformed_list(status.get(*name)));
            if active_malformed || lists_malformed {
                return Err(INVALID_STATUS.into());
            }
            return Ok(Some(Snapshot {
                models: models_from_status(status),
                status: Some(status.clone()),
            }));
        }
        404 | 405 | 501 => {}
        code => return Err(format!("Unsloth inference status returned HTTP {code}.")),
    }
    // Older servers have no authenticated status API. Studio's full catalogue scans model
    // folders, so it is deliberately not part of the readiness check.
    let response = limits
        .send(http, authorized("/v1/models"))
        .map_err(|error| error.message)?;
    if matches!(response.status, 401 | 403) {
        return Ok(None);
    }
    if !response.ok() {
        return Err(format!(
            "Unsloth returned HTTP {} while checking its API key.",
            response.status
        ));
    }
    let body = response.json().map_err(|error| error.message)?;
    Ok(Some(Snapshot {
        models: parse_unsloth_models(&body),
        status: None,
    }))
}

/// The models of a `/v1/models` answer: records with a non-blank string id, the id trimmed,
/// each id once ignoring case, `loaded` true only when the server says exactly `true`.
fn parse_unsloth_models(value: &Value) -> Vec<Object> {
    let Some(Value::Array(data)) = value.as_object().and_then(|record| record.get("data")) else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut models = Vec::new();
    for record in data.iter().filter_map(Value::as_object) {
        let Some(Value::String(id)) = record.get("id") else {
            continue;
        };
        let id = js::trim(id);
        if id.is_empty() || !seen.insert(id.to_lowercase()) {
            continue;
        }
        let mut model = record.clone();
        model.insert("id".into(), Value::String(id.to_string()));
        let loaded = record.get("loaded") == Some(&Value::Bool(true));
        model.insert("loaded".into(), Value::Bool(loaded));
        models.push(model);
    }
    models
}

/// What [`resolve_unsloth_connection`] connects with.
#[derive(Debug, Clone)]
pub struct UnslothConnectionOptions {
    /// The environment read for `HOME`, `USERPROFILE`, `UNSLOTH_STUDIO_URL` and
    /// `UNSLOTH_API_KEY`.
    pub env: Env,
    /// The platform whose path rules locate Studio's files.
    pub platform: Platform,
    /// Studio's identity secret: absent reads it from Studio's database, null means none.
    pub identity_secret: Tri<Vec<u8>>,
    /// The saved address; empty or absent uses `UNSLOTH_STUDIO_URL`, then Studio's default.
    pub base_url: Option<String>,
    /// The saved key; empty or absent uses `UNSLOTH_API_KEY`, then Studio's cached agent keys.
    pub api_key: Option<String>,
    /// The identity nonce; absent draws a random one.
    pub nonce: Option<[u8; 32]>,
}

impl UnslothConnectionOptions {
    /// Options reading `env` on `platform`, with nothing saved, the identity secret read from
    /// Studio's database and a random nonce.
    pub fn new(env: Env, platform: Platform) -> UnslothConnectionOptions {
        UnslothConnectionOptions {
            env,
            platform,
            identity_secret: Tri::Absent,
            base_url: None,
            api_key: None,
            nonce: None,
        }
    }
}

/// Connects to a local Unsloth Studio: resolves its address, then checks the saved or
/// environment key, or else proves Studio's identity over loopback and tries the agent keys
/// Studio cached for it. Returns the accepted key with the loaded models, before the Harness
/// starts. Failures carry the text shown to the user.
pub fn resolve_unsloth_connection(
    http: &dyn HttpClient,
    options: &UnslothConnectionOptions,
    limits: RequestLimits<'_>,
) -> Result<UnslothConnection, String> {
    let env = &options.env;
    let root_url = match options.base_url.as_deref().filter(|url| !url.is_empty()) {
        Some(base_url) => normalize_unsloth_root_url(base_url)?,
        None => normalize_unsloth_root_url(
            env.get_trimmed("UNSLOTH_STUDIO_URL")
                .unwrap_or(DEFAULT_UNSLOTH_ROOT_URL),
        )?,
    };
    let configured = options.api_key.as_deref().filter(|key| !key.is_empty());
    let explicit = configured
        .map(js::trim)
        .filter(|key| !key.is_empty())
        .or_else(|| env.get_trimmed("UNSLOTH_API_KEY"));
    let connection =
        |api_key: &str, auth_source: UnslothAuthSource, snapshot: Snapshot| UnslothConnection {
            root_url: root_url.clone(),
            base_url: format!("{root_url}/v1"),
            api_key: api_key.to_string(),
            auth_source,
            models: snapshot.models,
            status: snapshot.status,
        };
    if let Some(key) = explicit {
        let source = if configured.is_some() {
            UnslothAuthSource::Config
        } else {
            UnslothAuthSource::Environment
        };
        return match key_accepted(http, &root_url, key, limits)? {
            Some(snapshot) => Ok(connection(key, source, snapshot)),
            None => Err(format!(
                "Unsloth authentication failed: the API key from {} was rejected by {root_url}.",
                if configured.is_some() {
                    "workspace configuration"
                } else {
                    "UNSLOTH_API_KEY"
                }
            )),
        };
    }
    let nonce = options.nonce.unwrap_or_else(random_nonce);
    if !verify_unsloth_identity(http, &root_url, options, nonce, limits)? {
        return Err("Could not securely verify the local Unsloth server. Set UNSLOTH_API_KEY or create an API key in Unsloth Settings > API.".into());
    }
    for key in cached_keys_for_server(&root_url, env, options.platform) {
        if let Some(snapshot) = key_accepted(http, &root_url, &key, limits)? {
            return Ok(connection(&key, UnslothAuthSource::AgentCache, snapshot));
        }
    }
    Err("No valid Unsloth agent API key was found. Set UNSLOTH_API_KEY or create an API key in Unsloth Settings > API.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_components_are_encoded_like_the_reference() {
        assert_eq!(
            encode_uri_component("google/gemma 4?x=1&y=#z"),
            "google%2Fgemma%204%3Fx%3D1%26y%3D%23z"
        );
        assert_eq!(encode_uri_component("-_.!~*'()"), "-_.!~*'()");
        assert_eq!(encode_uri_component("ü🦙"), "%C3%BC%F0%9F%A6%99");
    }

    #[test]
    fn host_parts_are_read_as_javascript_numbers() {
        assert_eq!(js_number_from_text(""), 0.0);
        assert_eq!(js_number_from_text("0x7f"), 127.0);
        assert_eq!(js_number_from_text("0X7F"), 127.0);
        assert_eq!(js_number_from_text("1e2"), 100.0);
        assert_eq!(js_number_from_text(".5"), 0.5);
        assert_eq!(js_number_from_text("5."), 5.0);
        assert_eq!(js_number_from_text(" 12 "), 12.0);
        assert!(js_number_from_text("12a").is_nan());
        assert!(js_number_from_text("e2").is_nan());
        assert!(js_number_from_text("1e").is_nan());
        assert!(js_number_from_text(".").is_nan());
        assert!(js_number_from_text("0x").is_nan());
        assert!(js_number_from_text("-0x1").is_nan());
        assert!(js_number_from_text("inf").is_nan());
        assert_eq!(js_number_from_text("Infinity"), f64::INFINITY);
    }

    #[test]
    fn loopback_studio_addresses_are_recognized_by_their_parts() {
        assert!(is_loopback_unsloth_url("http://127.0.0.1:8888"));
        assert!(is_loopback_unsloth_url("http://localhost:8888"));
        assert!(is_loopback_unsloth_url("foo://0x7f.0.0.1"));
        assert!(is_loopback_unsloth_url("foo://127..1."));
        assert!(!is_loopback_unsloth_url("http://[::1]:8888"));
        assert!(!is_loopback_unsloth_url("http://192.168.1.2:8888"));
        assert!(!is_loopback_unsloth_url("not a url"));
    }

    #[test]
    fn studio_addresses_are_normalized() {
        assert_eq!(
            normalize_unsloth_root_url("  ").unwrap(),
            DEFAULT_UNSLOTH_ROOT_URL
        );
        assert_eq!(
            normalize_unsloth_root_url("http://LOCALHOST:9999//V1//?x=1#y").unwrap(),
            "http://127.0.0.1:9999"
        );
        assert_eq!(
            normalize_unsloth_root_url("http://h/a/v1/b/").unwrap(),
            "http://h/a/v1/b"
        );
        assert_eq!(
            normalize_unsloth_root_url("nope").unwrap_err(),
            "Invalid URL"
        );
    }

    #[test]
    fn the_identity_proof_signs_the_nonce_with_the_normalized_host_and_port() {
        assert_eq!(
            proof_message(b"n", "LOCALHOST", 80),
            b"n|127.0.0.1|80".to_vec()
        );
        assert_eq!(proof_message(b"", "127.0.0.2", 9), b"|127.0.0.2|9".to_vec());
    }

    #[test]
    fn a_status_without_lists_falls_back_to_the_active_model() {
        let status = ubume_json::parse(r#"{"active_model":"m","context_length":8}"#)
            .unwrap()
            .as_object()
            .cloned()
            .unwrap();
        let models = models_from_status(&status);
        assert_eq!(
            ubume_json::stringify(&Value::Object(models[0].clone())),
            r#"{"active_model":"m","context_length":8,"id":"m","loaded":true}"#
        );
        let empty = ubume_json::parse(r#"{"active_model":"m","loaded":[]}"#)
            .unwrap()
            .as_object()
            .cloned()
            .unwrap();
        assert!(models_from_status(&empty).is_empty());
    }
}
