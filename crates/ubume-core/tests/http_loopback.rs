//! The HTTP client against the test kit's loopback server: the pair provider tests use.

use std::time::Duration;

use ubume_core::CancelToken;
use ubume_core::http::{HttpClient, HttpErrorKind, Request, SystemHttp};
use ubume_json::json;
use ubume_testkit::{LoopbackResponse, LoopbackServer};

#[test]
fn json_streams_stalls_and_drops_behave_as_a_provider_would_see_them() {
    let server = LoopbackServer::start(|request| match request.path.as_str() {
        "/v1/models" => LoopbackResponse::json(200, &json!({ "data": [{ "id": "model-a" }] })),
        "/v1/messages" => LoopbackResponse::stream(
            "text/event-stream",
            [
                "event: delta\ndata: {\"text\":\"Hel\"}\n\n",
                "event: delta\ndata: {\"text\":\"lo\"}\n\n",
            ],
            Duration::from_millis(40),
        ),
        "/stall" => LoopbackResponse::status(200).body("begin").then_stall(),
        "/drop" => LoopbackResponse::status(200).body("half").then_drop(),
        _ => LoopbackResponse::text(404, "not found"),
    });
    let cancel = CancelToken::new();
    let url = |path: &str| format!("{}{path}", server.url());

    let models = SystemHttp
        .send(
            Request::get(&url("/v1/models")).header("x-api-key", "k"),
            &cancel,
        )
        .unwrap();
    assert_eq!(
        models.header("content-type").as_deref(),
        Some("application/json")
    );
    assert_eq!(
        ubume_json::stringify(&models.json().unwrap()),
        r#"{"data":[{"id":"model-a"}]}"#
    );
    assert_eq!(server.requests()[0].header("x-api-key"), Some("k"));

    let request = Request::post(&url("/v1/messages"))
        .header("content-type", "application/json")
        .body("{\"stream\":true}");
    let mut stream = SystemHttp.send(request, &cancel).unwrap();
    let mut pieces = Vec::new();
    while let Some(piece) = stream.chunk().unwrap() {
        pieces.push(String::from_utf8(piece).unwrap());
    }
    assert_eq!(pieces.len(), 2, "each event arrives on its own: {pieces:?}");
    assert_eq!(server.requests()[1].body_text(), "{\"stream\":true}");

    let mut stalled = SystemHttp
        .send(
            Request::get(&url("/stall")).timeout(Duration::from_millis(250)),
            &cancel,
        )
        .unwrap();
    assert_eq!(stalled.chunk().unwrap().as_deref(), Some(&b"begin"[..]));
    assert_eq!(stalled.chunk().unwrap_err().kind, HttpErrorKind::Timeout);

    let dropped = SystemHttp
        .send(Request::get(&url("/drop")), &cancel)
        .unwrap()
        .text()
        .unwrap_err();
    assert_eq!(dropped.kind, HttpErrorKind::Closed);

    let missing = SystemHttp
        .send(Request::get(&url("/nothing")), &cancel)
        .unwrap();
    assert_eq!((missing.status, missing.ok()), (404, false));
    assert_eq!(missing.text().unwrap(), "not found");
}
