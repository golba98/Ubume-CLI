//! Fixture code shared by the `local_*` replay tests (each includes this file as a module):
//! the scripted server of `parity/core/local_lib.ts` as an in-process HTTP client, and the
//! port placeholders the goldens use.
//!
//! The server answers each path from a per-step script, records every request with its
//! method, URL and Authorization header, refuses the `{CLOSED}` port and rejects text that is
//! not a URL, as the reference's runtime does. It never follows redirects.
//!
//! The self-test at the end exercises every helper, so the file also builds on its own.

use std::collections::HashMap;
use std::sync::Mutex;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use ubume_core::cancel::CancelToken;
use ubume_core::http::{HttpClient, HttpError, HttpErrorKind, Request, Response};
use ubume_json::{Object, Value};

/// The port the scripted server stands for in these tests (`{PORT}` in the goldens).
pub const PORT: u16 = 41234;
/// The port nothing listens on (`{CLOSED}` in the goldens).
pub const CLOSED: u16 = 41235;

/// Puts the test ports in place of `{PORT}` and `{CLOSED}` in every string of `value`.
pub fn report(value: &Value) -> Value {
    match value {
        Value::String(text) => Value::String(report_text(text)),
        Value::Array(items) => Value::Array(items.iter().map(report).collect()),
        Value::Object(record) => Value::Object(
            record
                .iter()
                .map(|(key, value)| (report_text(key), report(value)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// [`report`] for one string.
pub fn report_text(text: &str) -> String {
    text.replace("{PORT}", &PORT.to_string())
        .replace("{CLOSED}", &CLOSED.to_string())
}

/// Every number as JavaScript holds it and every object's keys in JavaScript's order, so a
/// golden value and a value built here compare as the reference's JSON text would.
pub fn js_json(value: &Value) -> String {
    let mut value = value.clone();
    ubume_json::normalize(&mut value);
    ubume_json::stringify(&value)
}

fn reason_invalid_url() -> HttpError {
    HttpError {
        kind: HttpErrorKind::InvalidUrl,
        code: Some("ERR_INVALID_URL".to_string()),
        message: "fetch() URL is invalid".to_string(),
    }
}

/// Decodes the identity nonce as the reference sends it: padded base64 with `-` and `_`.
fn decode_nonce(value: &str) -> Option<Vec<u8>> {
    let standard = value.replace('-', "+").replace('_', "/");
    let shape = standard.len() == 44
        && standard.ends_with('=')
        && standard[..43]
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'+' || byte == b'/');
    if !shape {
        return None;
    }
    STANDARD
        .decode(&standard)
        .ok()
        .filter(|bytes| bytes.len() == 32)
}

fn identity_body(kind: &str, secret_hex: &str, nonce: &[u8]) -> String {
    let secret: Vec<u8> = (0..secret_hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&secret_hex[at..at + 2], 16).expect("hex secret"))
        .collect();
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(&secret).expect("any key length");
    mac.update(nonce);
    mac.update(format!("|127.0.0.1|{PORT}").as_bytes());
    let proof: String = mac
        .finalize()
        .into_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    match kind {
        "valid" => format!(r#"{{"proof":"{proof}"}}"#),
        "upper" => format!(r#"{{"proof":"{}"}}"#, proof.to_uppercase()),
        "wrong" => format!(r#"{{"proof":"{}"}}"#, "ab".repeat(32)),
        "short" => format!(r#"{{"proof":"{}"}}"#, &proof[..62]),
        "missing" => format!(r#"{{"other":"{proof}"}}"#),
        "number" => r#"{"proof":7}"#.to_string(),
        other => panic!("unknown identity reply {other}"),
    }
}

#[derive(Default)]
struct ServerState {
    routes: Object,
    served: HashMap<String, usize>,
    recorded: Vec<Value>,
    unexpected: Vec<String>,
}

/// The scripted server of the parity scripts, answering in process.
#[derive(Default)]
pub struct ScriptedServer {
    state: Mutex<ServerState>,
}

impl ScriptedServer {
    pub fn new() -> ScriptedServer {
        ScriptedServer::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ServerState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Replaces the script (placeholders still in it) and restarts every route's count.
    pub fn set_routes(&self, routes: &Value) {
        let mut state = self.lock();
        state.routes = report(routes).as_object().cloned().unwrap_or_default();
        state.served.clear();
    }

    /// The requests recorded since the last call, with the placeholders put back.
    pub fn take(&self) -> Vec<Value> {
        let recorded = std::mem::take(&mut self.lock().recorded);
        recorded.iter().map(unreport).collect()
    }

    /// Requests to ports the scripts never use; a correct port sends none.
    pub fn unexpected(&self) -> Vec<String> {
        self.lock().unexpected.clone()
    }

    fn answer(&self, request: &Request) -> Result<Response, HttpError> {
        let url = reqwest::Url::parse(&request.url).map_err(|_| reason_invalid_url())?;
        let port = url.port_or_known_default().unwrap_or(0);
        if port == CLOSED {
            return Err(HttpError::connection_refused());
        }
        let host = url.host_str().unwrap_or("").to_string();
        // The backends' own default addresses, which a refused address now falls back to. The
        // reference's script sends them to the closed port; nothing listens there either.
        let default_address = matches!(
            (host.as_str(), port),
            ("localhost", 1234) | ("127.0.0.1", 8888)
        );
        if default_address {
            return Err(HttpError::connection_refused());
        }
        if port != PORT || !["127.0.0.1", "localhost", "[::1]"].contains(&host.as_str()) {
            self.lock().unexpected.push(request.url.clone());
            return Err(HttpError::connection_refused());
        }
        let path = url.path().to_string();
        let target = match url.query() {
            Some(query) => format!("{path}?{query}"),
            None => path.clone(),
        };
        let nonce_text = url
            .query_pairs()
            .find(|(name, _)| name == "nonce")
            .map(|(_, value)| value.into_owned());
        let nonce = nonce_text.as_deref().and_then(decode_nonce);
        let shown = if nonce_text.is_some() && nonce.is_some() {
            format!("{path}?nonce=<NONCE>")
        } else {
            target
        };
        let authorization = request
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
            .map(|(_, value)| Value::String(ubume_text::js::trim(value).to_string()))
            .unwrap_or(Value::Null);
        let mut state = self.lock();
        let mut record = Object::new();
        record.insert("method".into(), Value::String(request.method.clone()));
        record.insert(
            "url".into(),
            Value::String(format!("http://{host}:{port}{shown}")),
        );
        record.insert("authorization".into(), authorization);
        state.recorded.push(Value::Object(record));
        let count = state.served.get(&path).copied().unwrap_or(0);
        state.served.insert(path.clone(), count + 1);
        let chosen = match state.routes.get(&path) {
            Some(Value::Array(replies)) => replies
                .get(count.min(replies.len().saturating_sub(1)))
                .cloned(),
            Some(reply) => Some(reply.clone()),
            None => None,
        };
        drop(state);
        let Some(Value::Object(reply)) = chosen else {
            return Ok(Response::new(404));
        };
        let status = reply
            .get("status")
            .and_then(Value::as_u64)
            .map_or(200, |status| status as u16);
        let (body, drop_body) = match reply.get("identity").and_then(Value::as_str) {
            Some(kind) => {
                let secret = reply["secretHex"].as_str().unwrap_or("");
                let body = match &nonce {
                    Some(nonce) => identity_body(kind, secret, nonce),
                    None => "{}".to_string(),
                };
                (body, false)
            }
            None => (
                reply
                    .get("body")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                reply.get("mode").and_then(Value::as_str) == Some("drop"),
            ),
        };
        let mut response = Response::new(status);
        if let Some(location) = reply.get("location").and_then(Value::as_str) {
            response = response.with_header("location", location);
        }
        // These statuses never carry a body, whatever the server writes after the head.
        if matches!(status, 204 | 304) {
            return Ok(response);
        }
        response = response.with_body(body.into_bytes());
        if drop_body {
            response = response.with_body_error(HttpError::connection_closed());
        }
        Ok(response)
    }
}

impl HttpClient for ScriptedServer {
    fn send(&self, request: Request, cancel: &CancelToken) -> Result<Response, HttpError> {
        if cancel.is_cancelled() {
            return Err(HttpError::aborted());
        }
        self.answer(&request)
    }
}

/// Puts `{PORT}` and `{CLOSED}` back in place of the test ports.
pub fn unreport(value: &Value) -> Value {
    match value {
        Value::String(text) => Value::String(unreport_text(text)),
        Value::Array(items) => Value::Array(items.iter().map(unreport).collect()),
        Value::Object(record) => Value::Object(
            record
                .iter()
                .map(|(key, value)| (unreport_text(key), unreport(value)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// [`unreport`] for one string.
pub fn unreport_text(text: &str) -> String {
    text.replace(&format!(":{PORT}"), ":{PORT}")
        .replace(&format!(":{CLOSED}"), ":{CLOSED}")
        .replace(&format!("|{PORT}"), "|{PORT}")
}

#[test]
fn the_scripted_server_answers_records_and_refuses_like_the_parity_server() {
    let server = ScriptedServer::new();
    let routes = ubume_json::parse(
        r#"{"/v1/models":[{"status":200,"body":"{\"data\":[]}"},{"status":503,"body":"busy","mode":"drop"}],
            "/api/auth/identity":{"identity":"valid","secretHex":"0707070707070707070707070707070707070707070707070707070707070707"}}"#,
    )
    .unwrap();
    server.set_routes(&routes);
    let cancel = CancelToken::new();
    let first = server
        .send(
            Request::get(&report_text("http://127.0.0.1:{PORT}/v1/models"))
                .header("Authorization", "Bearer key "),
            &cancel,
        )
        .unwrap();
    assert_eq!(first.text().unwrap(), r#"{"data":[]}"#);
    let second = server
        .send(
            Request::get(&report_text("http://localhost:{PORT}/v1/models")),
            &cancel,
        )
        .unwrap();
    assert_eq!(second.status, 503);
    assert_eq!(second.text().unwrap_err(), HttpError::connection_closed());
    let nonce = STANDARD
        .encode([7u8; 32])
        .replace('+', "-")
        .replace('/', "_");
    let identity = server
        .send(
            Request::get(&report_text(&format!(
                "http://127.0.0.1:{{PORT}}/api/auth/identity?nonce={}",
                nonce.replace('=', "%3D")
            ))),
            &cancel,
        )
        .unwrap();
    assert!(identity.text().unwrap().starts_with(r#"{"proof":""#));
    assert_eq!(
        server
            .send(
                Request::get(&report_text("http://127.0.0.1:{CLOSED}/x")),
                &cancel
            )
            .unwrap_err(),
        HttpError::connection_refused()
    );
    assert_eq!(
        server
            .send(Request::get("not a url/models"), &cancel)
            .unwrap_err()
            .message,
        "fetch() URL is invalid"
    );
    let recorded = ubume_json::stringify(&Value::Array(server.take()));
    assert_eq!(
        recorded,
        r#"[{"method":"GET","url":"http://127.0.0.1:{PORT}/v1/models","authorization":"Bearer key"},{"method":"GET","url":"http://localhost:{PORT}/v1/models","authorization":null},{"method":"GET","url":"http://127.0.0.1:{PORT}/api/auth/identity?nonce=<NONCE>","authorization":null}]"#
    );
    assert!(server.unexpected().is_empty());
    assert_eq!(
        js_json(&ubume_json::parse(r#"{"b":1.0,"2":[3]}"#).unwrap()),
        r#"{"2":[3],"b":1}"#
    );
}
