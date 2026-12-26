//! Which addresses the browser tools may open, as `bin/ubume-browser-url.js` decides:
//! only absolute HTTP(S) addresses without embedded credentials, and without network access
//! only the loopback host.

use std::sync::LazyLock;

use regex::Regex;

use super::tools::BrowserToolError;

static LOOPBACK_IPV4: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^127\.(?:[0-9]{1,3}\.){2}[0-9]{1,3}$").expect("a valid pattern"));

/// Whether `value` is an HTTP(S) or WS(S) address without embedded credentials on this
/// machine: `localhost`, `[::1]` or `127.x.x.x`. Anything that cannot be read as such is not.
pub fn is_loopback_url(value: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(value) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https" | "ws" | "wss")
        || !url.username().is_empty()
        || url.password().is_some_and(|password| !password.is_empty())
    {
        return false;
    }
    let host = url.host_str().unwrap_or("").to_lowercase();
    host == "localhost" || host == "[::1]" || LOOPBACK_IPV4.is_match(&host)
}

/// The normalized address a model may visit, or why it may not: an address that is not
/// absolute HTTP(S) or carries credentials is `BROWSER_INVALID_URL`, and without network
/// access anything but the loopback host is `BROWSER_NETWORK_DENIED`.
pub fn browser_url(value: &str, network_access: bool) -> Result<String, BrowserToolError> {
    let Ok(url) = reqwest::Url::parse(value) else {
        return Err(BrowserToolError {
            code: "BROWSER_INVALID_URL",
            message: "Provide an absolute HTTP(S) URL, for example http://localhost:3000."
                .to_string(),
        });
    };
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some_and(|password| !password.is_empty())
    {
        return Err(BrowserToolError {
            code: "BROWSER_INVALID_URL",
            message: "Only HTTP(S) URLs without embedded credentials are accepted.".to_string(),
        });
    }
    if !network_access && !is_loopback_url(url.as_str()) {
        return Err(BrowserToolError {
            code: "BROWSER_NETWORK_DENIED",
            message: "External browser access is disabled. Enable Ubume network access; localhost remains available.".to_string(),
        });
    }
    Ok(url.as_str().to_string())
}
