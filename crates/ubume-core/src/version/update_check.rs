//! Asks the npm registry which Ubume version is current, compares versions by SemVer
//! precedence, formats the update messages, and keeps the update-check cache file that the
//! TypeScript and Rust apps share.

use std::cmp::Ordering;
use std::path::Path;
use std::sync::LazyLock;
use std::sync::mpsc;
use std::time::Duration;

use regex::Regex;
use serde::{Deserialize, Serialize};
use ubume_json::Value;
use ubume_text::js;
use ubume_text::sanitize::sanitize_terminal_output;

use crate::cancel::CancelToken;
use crate::clock::{Clock, Millis};
use crate::config::atomic_file::write_text_file_atomic;
use crate::config::settings::APP_VERSION;
use crate::env::Env;
use crate::host::Host;
use crate::http::{HttpClient, HttpError, HttpErrorKind, Request};
use crate::version::channel::is_local_dev_channel;

/// The npm package Ubume is published as.
pub const UBUME_NPM_PACKAGE: &str = "ubume";
/// The registry document listing the package's tags. It is small and served uncached, and
/// `latest` is what `npm install ubume@latest` installs.
pub const UBUME_NPM_DIST_TAGS_URL: &str = "https://registry.npmjs.org/-/package/ubume/dist-tags";
/// The variable that points update checks at another dist-tags endpoint (a mirror, or an
/// offline benchmark server).
pub const UBUME_UPDATE_DIST_TAGS_URL_ENV: &str = "UBUME_UPDATE_DIST_TAGS_URL";
/// The update command shown when the package manager is not known.
pub const UBUME_UPDATE_COMMAND: &str =
    "npm install -g ubume@latest --prefer-online --legacy-peer-deps";
/// How long a registry request may take, body included, in milliseconds.
pub const FETCH_TIMEOUT_MS: f64 = 5000.0;

/// The message of a request that was cancelled or ran out of time.
const ABORTED_MESSAGE: &str = "The operation was aborted.";

crate::string_enum! {
    /// What an update check found.
    pub enum UpdateStatus {
        UpToDate = "up-to-date",
        UpdateAvailable = "update-available",
        Unknown = "unknown",
        Error = "error",
    }
}

crate::string_enum! {
    /// Where an update result came from.
    pub enum UpdateSource {
        Npm = "npm",
        Cache = "cache",
    }
}

/// The outcome of one update check.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheckResult {
    pub status: UpdateStatus,
    /// The running version, without a leading `v`.
    pub current_version: String,
    /// The registry's `latest`, when one was read.
    pub latest_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    /// When the check finished, in milliseconds since the epoch.
    pub checked_at: Millis,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<UpdateSource>,
}

/// The contents of the update-check cache file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheckCache {
    /// When the cached check ran, in milliseconds since the epoch.
    pub last_checked: Millis,
    /// The version that was running when the check ran.
    pub current_version: String,
    pub latest_version: Option<String>,
    pub update_available: bool,
}

/// `version` without one leading `v`, so `v1.0.2` and `1.0.2` compare equal.
pub fn normalize_version(version: &str) -> &str {
    version.strip_prefix('v').unwrap_or(version)
}

/// A version for display, with exactly one `v` in front. A blank version is returned as given.
pub fn format_version_label(version: &str) -> String {
    let normalized = normalize_version(js::trim(version));
    if normalized.is_empty() {
        version.to_string()
    } else {
        format!("v{normalized}")
    }
}

static SEMVER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[0-9]+\.[0-9]+\.[0-9]+(?:-[A-Za-z0-9_.]+)?$")
        .unwrap_or_else(|error| panic!("invalid SemVer pattern: {error}"))
});

/// Whether `version` is `major.minor.patch` with an optional prerelease, with or without a
/// leading `v`.
pub fn is_valid_semver(version: &str) -> bool {
    SEMVER.is_match(normalize_version(version))
}

/// Hosts a plain `http` dist-tags override may name.
const LOOPBACK_HOSTS: [&str; 4] = ["127.0.0.1", "localhost", "::1", "[::1]"];

/// The dist-tags URL to ask: an `https` URL (or an `http` one on a loopback host) without
/// credentials in `UBUME_UPDATE_DIST_TAGS_URL`, in its normalized form, else npm's registry.
pub fn resolve_dist_tags_url(env: &Env) -> String {
    let default = || UBUME_NPM_DIST_TAGS_URL.to_string();
    let Some(value) = env
        .get(UBUME_UPDATE_DIST_TAGS_URL_ENV)
        .map(js::trim)
        .filter(|value| !value.is_empty())
    else {
        return default();
    };
    let Ok(parsed) = reqwest::Url::parse(value) else {
        return default();
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return default();
    }
    match parsed.scheme() {
        "https" => parsed.to_string(),
        "http"
            if parsed
                .host_str()
                .is_some_and(|host| LOOPBACK_HOSTS.contains(&host.to_lowercase().as_str())) =>
        {
            parsed.to_string()
        }
        _ => default(),
    }
}

/// Whether the automatic check at startup runs: only when enabled, and never on the
/// development channel.
pub fn should_run_startup_update_check(env: &Env, enabled: bool) -> bool {
    enabled && !is_local_dev_channel(env)
}

/// JavaScript's `parseInt(text, 10) || 0`.
fn parse_int_or_zero(text: &str) -> f64 {
    let text = js::trim_start(text);
    let (negative, rest) = match text.as_bytes().first() {
        Some(b'-') => (true, &text[1..]),
        Some(b'+') => (false, &text[1..]),
        _ => (false, text),
    };
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return 0.0;
    }
    let magnitude: f64 = rest[..digits].parse().unwrap_or(0.0);
    let value = if negative { -magnitude } else { magnitude };
    if value == 0.0 { 0.0 } else { value }
}

fn is_numeric_identifier(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

/// JavaScript's `<` on strings: UTF-16 code units compared in order.
fn compare_utf16(left: &str, right: &str) -> Ordering {
    left.encode_utf16().cmp(right.encode_utf16())
}

/// One prerelease identifier against another, by SemVer rule 11: numeric identifiers compare
/// as numbers and sort below alphanumeric ones.
fn compare_prerelease_identifier(left: &str, right: &str) -> f64 {
    match (is_numeric_identifier(left), is_numeric_identifier(right)) {
        (true, true) => {
            left.parse::<f64>().unwrap_or(f64::NAN) - right.parse::<f64>().unwrap_or(f64::NAN)
        }
        (true, false) => -1.0,
        (false, true) => 1.0,
        (false, false) => match compare_utf16(left, right) {
            Ordering::Less => -1.0,
            Ordering::Greater => 1.0,
            Ordering::Equal => 0.0,
        },
    }
}

struct VersionParts<'a> {
    numeric: Vec<f64>,
    prerelease: Option<Vec<&'a str>>,
}

fn version_parts(version: &str) -> VersionParts<'_> {
    let normalized = normalize_version(version);
    let (base, prerelease) = match normalized.find('-') {
        Some(index) => (
            &normalized[..index],
            Some(normalized[index + 1..].split('.').collect()),
        ),
        None => (normalized, None),
    };
    VersionParts {
        numeric: base.split('.').map(parse_int_or_zero).collect(),
        prerelease,
    }
}

/// Compares two versions: negative when `a` is older, zero when equal, positive when newer.
/// Numeric parts compare as numbers (`1.0.10` is newer than `1.0.9`), a release is newer than
/// its prereleases, and prerelease identifiers follow SemVer precedence (`rc.9` before
/// `rc.10`, `alpha` before `alpha.1` before `beta`). A leading `v` is ignored. The magnitude
/// is the reference's (a difference of parts), and is `NaN` for parts too large to compare.
pub fn compare_semver(a: &str, b: &str) -> f64 {
    let left = version_parts(a);
    let right = version_parts(b);
    let length = left.numeric.len().max(right.numeric.len());
    for index in 0..length {
        let diff = left.numeric.get(index).copied().unwrap_or(0.0)
            - right.numeric.get(index).copied().unwrap_or(0.0);
        if diff != 0.0 {
            return diff;
        }
    }
    match (&left.prerelease, &right.prerelease) {
        (None, Some(_)) => 1.0,
        (Some(_), None) => -1.0,
        (Some(left), Some(right)) => {
            let count = left.len().max(right.len());
            for index in 0..count {
                let (Some(left_id), Some(right_id)) = (left.get(index), right.get(index)) else {
                    // The shorter list sorts first when every earlier identifier is equal.
                    return if left.get(index).is_none() { -1.0 } else { 1.0 };
                };
                let diff = compare_prerelease_identifier(left_id, right_id);
                if diff != 0.0 {
                    return diff;
                }
            }
            0.0
        }
        (None, None) => 0.0,
    }
}

/// Whether `candidate` is newer than `current` by SemVer precedence.
pub fn is_newer_version(candidate: &str, current: &str) -> bool {
    compare_semver(candidate, current) > 0.0
}

/// Fetches the registry's tags: `(url, cancel)` to the parsed JSON body, or the error message.
pub type FetchNpmMetadataFn<'a> = dyn Fn(&str, Option<&CancelToken>) -> Result<Value, String> + 'a;

/// The options of [`check_for_updates`].
#[derive(Debug, Clone, Copy, Default)]
pub struct UpdateCheckOptions {
    /// `Some(false)` skips the check and reports an unknown status.
    pub enabled: Option<bool>,
}

/// What a caller may replace in [`check_for_updates`].
#[derive(Clone, Copy, Default)]
pub struct UpdateCheckOverrides<'a> {
    /// The running version; the compiled-in version when absent.
    pub current_version: Option<&'a str>,
    /// Cancels the registry request, for example when the app shuts down mid-check.
    pub signal: Option<&'a CancelToken>,
    /// Replaces the registry request.
    pub fetch_npm_metadata: Option<&'a FetchNpmMetadataFn<'a>>,
}

/// The options of [`fetch_npm_dist_tags`].
#[derive(Debug, Clone, Copy, Default)]
pub struct FetchDistTagsOptions<'a> {
    pub signal: Option<&'a CancelToken>,
    /// The time limit in milliseconds, body included; [`FETCH_TIMEOUT_MS`] when absent.
    pub timeout_ms: Option<f64>,
}

fn request_error_message(error: &HttpError) -> String {
    match error.kind {
        HttpErrorKind::Aborted | HttpErrorKind::Timeout => ABORTED_MESSAGE.to_string(),
        _ => error.message.clone(),
    }
}

/// Fetches npm dist-tags from `url` with a hard time limit that also covers reading the body.
/// A cancelled or timed-out request, an HTTP error status and a body that is not JSON are
/// errors carrying the message the user sees.
pub fn fetch_npm_dist_tags(
    url: &str,
    options: &FetchDistTagsOptions<'_>,
    http: &dyn HttpClient,
) -> Result<Value, String> {
    if options.signal.is_some_and(CancelToken::is_cancelled) {
        return Err(ABORTED_MESSAGE.to_string());
    }
    let timeout_ms = options.timeout_ms.unwrap_or(FETCH_TIMEOUT_MS);
    let controller = CancelToken::new();
    if let Some(signal) = options.signal {
        let linked = controller.clone();
        signal.on_cancel(move || linked.cancel());
    }
    // The time limit cancels the request itself, so it holds for any client.
    let (finished, wait_for_finish) = mpsc::channel::<()>();
    let timer = {
        let controller = controller.clone();
        let limit =
            Duration::try_from_secs_f64(timeout_ms.max(0.0) / 1000.0).unwrap_or(Duration::MAX);
        std::thread::Builder::new()
            .name("ubume-update-timeout".to_string())
            .spawn(move || {
                if let Err(mpsc::RecvTimeoutError::Timeout) = wait_for_finish.recv_timeout(limit) {
                    controller.cancel();
                }
            })
            .ok()
    };
    let request = Request::get(url)
        .header("Accept", "application/json")
        .header(
            "User-Agent",
            &format!("{UBUME_NPM_PACKAGE}-update-checker/1.0"),
        );
    let outcome = (|| {
        let response = http
            .send(request, &controller)
            .map_err(|error| request_error_message(&error))?;
        if !response.ok() {
            return Err(format!("npm registry returned HTTP {}", response.status));
        }
        response
            .json()
            .map_err(|error| request_error_message(&error))
    })();
    drop(finished);
    if let Some(timer) = timer {
        let _ = timer.join();
    }
    outcome
}

/// Compares the running version with the registry's `latest`. A disabled check reports an
/// unknown status without asking; a failed request or a response without a usable `latest`
/// is an error result, never a failure of the call.
pub fn check_for_updates(
    options: UpdateCheckOptions,
    overrides: &UpdateCheckOverrides<'_>,
    env: &Env,
    http: &dyn HttpClient,
    clock: &dyn Clock,
) -> UpdateCheckResult {
    let current_version =
        normalize_version(overrides.current_version.unwrap_or(APP_VERSION)).to_string();
    let result = |status, latest_version, error_message| UpdateCheckResult {
        status,
        current_version: current_version.clone(),
        latest_version,
        error_message,
        checked_at: clock.now_ms(),
        source: Some(UpdateSource::Npm),
    };

    if options.enabled == Some(false) {
        return result(UpdateStatus::Unknown, None, None);
    }

    let url = resolve_dist_tags_url(env);
    let metadata = match overrides.fetch_npm_metadata {
        Some(fetch) => fetch(&url, overrides.signal),
        None => fetch_npm_dist_tags(
            &url,
            &FetchDistTagsOptions {
                signal: overrides.signal,
                timeout_ms: None,
            },
            http,
        ),
    };
    let metadata = match metadata {
        Ok(metadata) => metadata,
        Err(message) => {
            return result(
                UpdateStatus::Error,
                None,
                Some(sanitize_terminal_output(&message)),
            );
        }
    };

    let raw_latest = match metadata.as_object().and_then(|object| object.get("latest")) {
        Some(Value::String(latest)) if !js::trim(latest).is_empty() => latest.clone(),
        _ => {
            return result(
                UpdateStatus::Error,
                None,
                Some("npm registry response did not include dist-tags.latest".to_string()),
            );
        }
    };

    let latest_version = normalize_version(js::trim(&raw_latest)).to_string();
    if !is_valid_semver(&latest_version) || !is_valid_semver(&current_version) {
        let safe_raw_latest = sanitize_terminal_output(&raw_latest);
        let safe_raw_latest = js::slice(&safe_raw_latest, 0, 80);
        let message = format!(
            "Invalid semver — current: \"{current_version}\", latest: \"{safe_raw_latest}\""
        );
        return result(UpdateStatus::Unknown, None, Some(message));
    }

    let status = if is_newer_version(&latest_version, &current_version) {
        UpdateStatus::UpdateAvailable
    } else {
        UpdateStatus::UpToDate
    };
    result(status, Some(latest_version), None)
}

/// The text `/update` shows: the installed and latest versions, the outcome, and for an
/// available or unknown update the command to run (`update_command`, or
/// [`UBUME_UPDATE_COMMAND`] when absent). Nothing is installed.
pub fn format_update_instructions(
    result: Option<&UpdateCheckResult>,
    update_command: Option<&str>,
) -> String {
    let update_command = update_command.unwrap_or(UBUME_UPDATE_COMMAND);
    let current = result.map_or(APP_VERSION, |result| result.current_version.as_str());
    let latest = result
        .and_then(|result| result.latest_version.as_deref())
        .unwrap_or("unknown");
    let status = result.map(|result| result.status);

    if status == Some(UpdateStatus::Error) {
        let error = result
            .and_then(|result| result.error_message.as_deref())
            .unwrap_or("unknown error");
        return [
            format!("Current installed version: {current}"),
            format!("npm latest version:        {latest}"),
            format!("Error checking npm update status: {error}"),
        ]
        .join("\n");
    }

    if status == Some(UpdateStatus::UpToDate) {
        return [
            "Ubume is up to date.".to_string(),
            format!("Current installed version: {current}"),
            format!("npm latest version:        {latest}"),
        ]
        .join("\n");
    }

    let available = result
        .filter(|result| result.status == UpdateStatus::UpdateAvailable)
        .and_then(|result| result.latest_version.as_deref())
        .filter(|latest| !latest.is_empty());
    let status_line = match available {
        Some(latest) => format!("Update available: Ubume {}", format_version_label(latest)),
        None => "Status unknown — could not reach npm registry.".to_string(),
    };

    [
        format!("Current installed version: {current}"),
        format!("npm latest version:        {latest}"),
        format!("Status:          {status_line}"),
        String::new(),
        format!("Run: {update_command}"),
    ]
    .join("\n")
}

/// Explains that the development channel never prompts for published updates, and how to
/// check by hand.
pub fn format_local_dev_update_status() -> String {
    [
        "Running local-dev Ubume.",
        "Automatic published npm update prompts are disabled for this channel.",
        "Run /update check to explicitly check the published npm package.",
    ]
    .join("\n")
}

/// The update-check cache file in the home directory, resolved on every call so a changed
/// home is honored.
pub fn get_update_check_cache_file_path(host: &Host) -> String {
    host.join(&[&host.home, ".ubume-update-check.json"])
}

/// The cache file written by releases from before the rename, read only as a fallback.
fn get_legacy_update_check_cache_file_path(host: &Host) -> String {
    host.join(&[&host.home, ".codexa-update-check.json"])
}

fn exists(path: &str) -> bool {
    !path.contains('\0') && std::fs::metadata(path).is_ok()
}

/// Reads the update-check cache at its usual place, falling back to the pre-rename file when
/// only that exists. Missing, unreadable or malformed data is `None`.
pub fn load_update_check_cache(host: &Host) -> Option<UpdateCheckCache> {
    load_update_check_cache_from(&get_update_check_cache_file_path(host), host)
}

/// Reads the update-check cache at `file_path`; versions that are not valid SemVer are
/// refused (the current one) or dropped (the latest). When `file_path` is the usual place and
/// nothing is there, the pre-rename file is read instead if it exists. Missing, unreadable
/// or malformed data is `None`.
pub fn load_update_check_cache_from(file_path: &str, host: &Host) -> Option<UpdateCheckCache> {
    let mut resolved = file_path.to_string();
    if !exists(&resolved) && file_path == get_update_check_cache_file_path(host) {
        let legacy = get_legacy_update_check_cache_file_path(host);
        if exists(&legacy) {
            resolved = legacy;
        }
    }
    if resolved.contains('\0') {
        return None;
    }
    let bytes = std::fs::read(&resolved).ok()?;
    let data = ubume_json::parse_slice(&bytes).ok()?;
    let data = data.as_object()?;
    let last_checked = data.get("lastChecked")?.as_f64()?;
    let current_version = data.get("currentVersion")?.as_str()?;
    if !is_valid_semver(current_version) {
        return None;
    }
    let latest_version = data
        .get("latestVersion")
        .and_then(Value::as_str)
        .filter(|latest| is_valid_semver(latest))
        .map(|latest| normalize_version(latest).to_string());
    Some(UpdateCheckCache {
        last_checked,
        current_version: normalize_version(current_version).to_string(),
        update_available: latest_version.is_some()
            && data.get("updateAvailable") == Some(&Value::Bool(true)),
        latest_version,
    })
}

/// The text a cache file holds: JSON indented by two spaces, without a final newline.
pub fn format_update_check_cache(cache: &UpdateCheckCache) -> String {
    ubume_json::to_string_pretty(cache).unwrap_or_default()
}

/// Writes the update-check cache at its usual place. See [`save_update_check_cache_to`].
pub fn save_update_check_cache(cache: &UpdateCheckCache, host: &Host) {
    save_update_check_cache_to(cache, &get_update_check_cache_file_path(host));
}

/// Writes the update-check cache to `file_path` through a temporary file and a rename, so
/// several instances starting at once never leave a torn file. A failure is ignored: the
/// cache only saves work and never fails a check.
pub fn save_update_check_cache_to(cache: &UpdateCheckCache, file_path: &str) {
    if file_path.contains('\0') {
        return;
    }
    let _ = write_text_file_atomic(Path::new(file_path), &format_update_check_cache(cache));
}

/// Whether a cache entry was written by the running version (a leading `v` is ignored).
pub fn is_cache_for_running_version(cache: &UpdateCheckCache, running_version: &str) -> bool {
    normalize_version(&cache.current_version) == normalize_version(running_version)
}

/// Whether the cache can still be used: written for `running_version` when one is given, and
/// less than `interval_hours` old.
pub fn is_cache_valid(
    cache: &UpdateCheckCache,
    interval_hours: f64,
    running_version: Option<&str>,
    clock: &dyn Clock,
) -> bool {
    if let Some(running_version) = running_version
        && !is_cache_for_running_version(cache, running_version)
    {
        return false;
    }
    let max_age_ms = interval_hours * 60.0 * 60.0 * 1000.0;
    clock.now_ms() - cache.last_checked < max_age_ms
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_int_follows_javascript() {
        assert_eq!(parse_int_or_zero(" 12abc"), 12.0);
        assert_eq!(parse_int_or_zero("-0"), 0.0);
        assert!(parse_int_or_zero("-0").is_sign_positive());
        assert_eq!(parse_int_or_zero("+7"), 7.0);
        assert_eq!(parse_int_or_zero("x"), 0.0);
        assert_eq!(parse_int_or_zero("0x10"), 0.0);
        assert_eq!(parse_int_or_zero(&"1".repeat(400)), f64::INFINITY);
    }

    #[test]
    fn strings_compare_by_utf16_units() {
        // U+FF5E sorts above a surrogate pair by code units, below it by code points.
        assert_eq!(compare_utf16("\u{ff5e}", "\u{1f600}"), Ordering::Greater);
        assert_eq!(compare_prerelease_identifier("\u{ff5e}", "\u{1f600}"), 1.0);
    }
}
