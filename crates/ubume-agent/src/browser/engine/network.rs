//! Every request of a page: asked about before it is sent, the proxy's login, and what the
//! waits for a load state and for a failed navigation need to know.

use ubume_json::{Value, json};

use super::connection::{Effect, Kind, State};

impl State {
    pub fn network_event(
        &mut self,
        session: &str,
        method: &str,
        params: &Value,
        effects: &mut Vec<Effect>,
    ) {
        match method {
            "Fetch.requestPaused" => self.paused(session, params, effects),
            "Fetch.authRequired" => self.login(session, params),
            _ => self.traffic(session, method, params),
        }
    }

    fn paused(&mut self, session: &str, params: &Value, effects: &mut Vec<Effect>) {
        let request = &params["requestId"];
        let url = params["request"]["url"].as_str().unwrap_or("");
        let continued = json!({ "requestId": request });
        // As Playwright, which never lets a page fetch a site's icon.
        if url.ends_with("/favicon.ico") {
            self.tell(
                session,
                "Fetch.failRequest",
                json!({ "requestId": request, "errorReason": "Aborted" }),
            );
            return;
        }
        if url.starts_with("data:") {
            self.tell(session, "Fetch.continueRequest", continued);
            return;
        }
        let network = params["networkId"].as_str();
        // A redirect of an allowed request goes on; the proxy still judges where to.
        let id = request.as_str().unwrap_or("").to_string();
        if let Some(ids) = network.and_then(|network| self.allowed.get_mut(network))
            && params["redirectedRequestId"].is_string()
        {
            ids.push(id);
            self.tell(session, "Fetch.continueRequest", continued);
            return;
        }
        if let Some(network) = network {
            self.allowed
                .entry(network.to_string())
                .or_default()
                .push(id);
        }
        let allowed = self
            .sessions
            .get(session)
            .and_then(|found| self.contexts.get(&found.context))
            .map(|context| context.options.allowed.clone());
        let Some(allowed) = allowed else {
            self.tell(
                session,
                "Fetch.failRequest",
                json!({ "requestId": request, "errorReason": "BlockedByClient" }),
            );
            return;
        };
        effects.push(Effect::Decide {
            allowed,
            url: url.to_string(),
            session: session.to_string(),
            permit: Box::new(permit(request, &params["request"])),
        });
    }

    fn login(&mut self, session: &str, params: &Value) {
        let request = params["requestId"].as_str().unwrap_or("").to_string();
        let challenge = &params["authChallenge"];
        let proxy = self
            .sessions
            .get(session)
            .and_then(|found| self.contexts.get(&found.context))
            .map(|context| context.options.proxy.clone());
        // Only the proxy's own challenge: a site never gets the proxy's password.
        let ours = proxy.filter(|proxy| {
            challenge["source"] == json!("Proxy")
                && challenge["origin"].as_str().map(origin_host) == Some(origin_host(&proxy.url))
        });
        // Anyone else's challenge is cancelled, so the page shows the site's refusal.
        let answer = match ours {
            Some(proxy) if self.logged_in.insert(request.clone()) => json!({
                "response": "ProvideCredentials",
                "username": proxy.username,
                "password": proxy.password,
            }),
            _ => json!({ "response": "CancelAuth" }),
        };
        self.tell(
            session,
            "Fetch.continueWithAuth",
            json!({ "requestId": request, "authChallengeResponse": answer }),
        );
    }

    fn traffic(&mut self, session: &str, method: &str, params: &Value) {
        // The request is over, whichever session says so.
        if matches!(method, "Network.loadingFinished" | "Network.loadingFailed")
            && let Some(ids) = params["requestId"]
                .as_str()
                .and_then(|request| self.allowed.remove(request))
        {
            for id in ids {
                self.logged_in.remove(&id);
            }
        }
        let Some(found) = self.sessions.get(session) else {
            return;
        };
        let worker = found.kind == Kind::Worker;
        let Some(page) = found
            .page
            .clone()
            .and_then(|page| self.pages.get_mut(&page))
        else {
            return;
        };
        let Some(request) = params["requestId"].as_str() else {
            return;
        };
        match method {
            "Network.requestWillBeSent" => {
                let url = params["request"]["url"].as_str().unwrap_or("");
                if url.starts_with("data:")
                    || url.ends_with("/favicon.ico")
                    || params["type"] == json!("EventSource")
                {
                    return;
                }
                let frame = params["frameId"]
                    .as_str()
                    .filter(|frame| page.frames.contains_key(*frame))
                    .map(str::to_string);
                let frame = match frame {
                    Some(frame) => frame,
                    None if worker => page.main.clone(),
                    None => return,
                };
                page.request_started(request, &frame);
                if params["loaderId"] == params["requestId"] && params["type"] == json!("Document")
                {
                    page.documents.insert(request.to_string(), frame.clone());
                    if let Some(found) = page.frames.get_mut(&frame) {
                        found.pending = Some(Some(request.to_string()));
                    }
                }
            }
            "Network.loadingFinished" => {
                page.request_ended(request);
                page.documents.remove(request);
            }
            "Network.loadingFailed" => {
                page.request_ended(request);
                if let Some(frame) = page.documents.remove(request) {
                    let mut error = params["errorText"].as_str().unwrap_or("").to_string();
                    if params["canceled"] == json!(true) {
                        error.push_str("; maybe frame was detached?");
                    }
                    page.abort_navigation(&frame, &error, Some(request));
                }
            }
            _ => {}
        }
    }
}

/// What lets a paused request go. A preflight is answered here, as Playwright answers it
/// while it intercepts requests, and never reaches the site.
fn permit(id: &Value, request: &Value) -> (&'static str, Value) {
    let header = |name: &str| {
        request["headers"]
            .as_object()
            .into_iter()
            .flatten()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .and_then(|(_, value)| value.as_str())
    };
    let preflight = request["method"] == json!("OPTIONS");
    let Some(wanted) = header("Access-Control-Request-Method").filter(|_| preflight) else {
        return ("Fetch.continueRequest", json!({ "requestId": id }));
    };
    let mut headers = vec![
        json!({ "name": "Access-Control-Allow-Origin", "value": header("Origin").unwrap_or("*") }),
        json!({ "name": "Access-Control-Allow-Methods", "value": wanted }),
        json!({ "name": "Access-Control-Allow-Credentials", "value": "true" }),
    ];
    if let Some(asked) = header("Access-Control-Request-Headers") {
        headers.push(json!({ "name": "Access-Control-Allow-Headers", "value": asked }));
    }
    (
        "Fetch.fulfillRequest",
        json!({
            "requestId": id,
            "responseCode": 204,
            "responsePhrase": "No Content",
            "responseHeaders": headers,
            "body": ""
        }),
    )
}

/// The host and port of a URL or origin.
fn origin_host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split('/').next().unwrap_or(rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_preflight_is_answered_and_other_requests_go_on() {
        let (method, params) = permit(
            &json!("1"),
            &json!({ "method": "OPTIONS", "headers": {
                "Origin": "http://a.test", "Access-Control-Request-Method": "PUT",
                "Access-Control-Request-Headers": "x-y" } }),
        );
        assert_eq!(method, "Fetch.fulfillRequest");
        assert_eq!(params["responseHeaders"][1]["value"], json!("PUT"));
        assert_eq!(params["responseHeaders"][3]["value"], json!("x-y"));
        // An OPTIONS a page sends itself has no such header.
        for method in ["OPTIONS", "GET"] {
            let (method, _) = permit(&json!("1"), &json!({ "method": method, "headers": {} }));
            assert_eq!(method, "Fetch.continueRequest");
        }
    }

    #[test]
    fn the_host_of_an_origin_ignores_scheme_and_path() {
        assert_eq!(origin_host("http://127.0.0.1:80/"), "127.0.0.1:80");
        assert_eq!(origin_host("127.0.0.1:80"), "127.0.0.1:80");
    }
}
