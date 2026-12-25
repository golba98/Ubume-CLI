//! `ubume browser install`: downloads the Chromium the browser tools drive into Playwright's
//! browser folder, as `playwright install chromium` does, without Node or Playwright. The
//! folder, the lock, the marker files and the messages are Playwright's, so that each sees the
//! other's download as installed.
//!
//! Unlike Playwright's command this downloads Chromium alone (no headless shell, no ffmpeg),
//! and it never removes a browser it did not download. The archive is not trusted.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use ubume_text::js;
use zip::ZipArchive;

use super::capability::{
    chromium_executable_tokens, playwright_env, registry_directory, to_short_platform,
};
use crate::cancel::CancelToken;
use crate::env::{Env, Platform};
use crate::host::Host;
use crate::http::{HttpClient, HttpError, HttpErrorKind, Request, Response};

/// Playwright 1.63.0's Chromium, from its `browsers.json`.
pub const CHROMIUM_REVISION: &str = "1243";
pub const CHROMIUM_VERSION: &str = "153.0.8010.12";
const PLAYWRIGHT_VERSION: &str = "1.63.0";
const CDN: &str = "https://cdn.playwright.dev";
const ATTEMPTS: usize = 5;
const IDLE_TIMEOUT_MS: f64 = 30_000.0;
const MAX_ENTRIES: usize = 20_000;
const MAX_BYTES: u64 = 4 << 30;
const LOCK_RETRIES: i32 = 20;
const LOCK_FACTOR: f64 = 1.27579;
/// A lock whose folder has not been touched for this long was left by a dead process.
const LOCK_STALE: Duration = Duration::from_secs(10);
const LOCK_BEAT: Duration = Duration::from_secs(5);
const STAGING_PREFIX: &str = ".ubume-download-";

/// Playwright's `hostPlatform`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostPlatform {
    pub name: String,
    pub official: bool,
}

/// The host as Playwright names it. `darwin_major` is the Darwin kernel's major version and
/// `os_release` the text of `/etc/os-release`.
pub fn host_platform(
    env: &Env,
    platform: Platform,
    arch: &str,
    darwin_major: u32,
    os_release: Option<&str>,
) -> HostPlatform {
    let named = |name: String, official: bool| HostPlatform { name, official };
    if let Some(given) = env
        .get("PLAYWRIGHT_HOST_PLATFORM_OVERRIDE")
        .filter(|value| !value.is_empty())
    {
        return named(given.to_string(), false);
    }
    match platform {
        Platform::Darwin => {
            let (version, major) = match darwin_major {
                0..=17 => ("10.13".to_string(), 10),
                18 => ("10.14".to_string(), 10),
                19 => ("10.15".to_string(), 10),
                _ => {
                    let major = if darwin_major < 25 {
                        darwin_major - 9
                    } else {
                        (darwin_major + 1).min(26)
                    };
                    (major.to_string(), major)
                }
            };
            let suffix = if major >= 11 && arch == "aarch64" {
                "-arm64"
            } else {
                ""
            };
            named(format!("mac{version}{suffix}"), major >= 14)
        }
        Platform::Linux => {
            let arch = match arch {
                "x86_64" => "x64",
                "aarch64" => "arm64",
                _ => return named("<unknown>".to_string(), false),
            };
            let (name, official) = linux_distribution(os_release);
            named(format!("{name}-{arch}"), official)
        }
        Platform::Win32 => named("win64".to_string(), true),
        Platform::Other => named("<unknown>".to_string(), false),
    }
}

fn linux_distribution(os_release: Option<&str>) -> (String, bool) {
    let mut fields = HashMap::new();
    for line in os_release.unwrap_or_default().split('\n') {
        let (name, value) = line.split_once('=').unwrap_or((line, ""));
        let value = js::trim(value);
        let value = value
            .strip_prefix('"')
            .and_then(|rest| rest.strip_suffix('"'))
            .unwrap_or(value);
        if !name.is_empty() {
            fields.insert(name.to_lowercase(), value);
        }
    }
    let id = fields.get("id").copied().unwrap_or_default();
    let version = fields.get("version_id").copied().unwrap_or_default();
    // JavaScript's `parseInt`: the leading digits, and nothing compares true without any.
    let major: Option<u32> = version
        .split(|c: char| !c.is_ascii_digit())
        .next()
        .and_then(|digits| digits.parse().ok());
    let below = |limit: u32| major.is_some_and(|major| major < limit);
    let other = |name: &str, official: bool| (name.to_string(), official);
    match id {
        "ubuntu" | "pop" | "neon" | "tuxedo" => {
            let ubuntu = |release: &str| id == "ubuntu" && version == release;
            if below(20) {
                other("ubuntu18.04", false)
            } else if below(22) {
                other("ubuntu20.04", false)
            } else if below(24) {
                other("ubuntu22.04", ubuntu("22.04"))
            } else if below(26) {
                other("ubuntu24.04", ubuntu("24.04"))
            } else if below(28) {
                other("ubuntu26.04", ubuntu("26.04"))
            } else {
                (format!("ubuntu{version}"), false)
            }
        }
        "linuxmint" if major.is_some_and(|major| major <= 20) => other("ubuntu20.04", false),
        "linuxmint" if major == Some(21) => other("ubuntu22.04", false),
        "linuxmint" => other("ubuntu24.04", false),
        "debian" | "raspbian" => match version {
            "11" => other("debian11", false),
            "12" => other("debian12", id == "debian"),
            "13" | "" => other("debian13", id == "debian"),
            _ => other("ubuntu24.04", false),
        },
        _ => other("ubuntu24.04", false),
    }
}

/// The Darwin kernel major version behind a macOS product version such as `15.4`, so that no
/// system call is needed to learn it.
fn darwin_major(product_version: &str) -> u32 {
    let mut parts = product_version
        .split('.')
        .map(|part| part.parse::<u32>().unwrap_or(0));
    match (parts.next().unwrap_or(0), parts.next().unwrap_or(0)) {
        // 10.16 is what macOS 11 calls itself to programs built for older systems.
        (10, 16) => 20,
        (10, 15) => 19,
        (10, 14) => 18,
        (major @ 11..=15, _) => major + 9,
        (major @ 26.., _) => major - 1,
        _ => 17,
    }
}

fn current_host_platform(host: &Host, arch: &str) -> HostPlatform {
    let read = |path: &str| fs::read_to_string(path).ok();
    let product = (host.platform == Platform::Darwin)
        .then(|| read("/System/Library/CoreServices/SystemVersion.plist"))
        .flatten()
        .and_then(|plist| {
            let after = plist.split_once("<key>ProductVersion</key>")?.1;
            let after = after.split_once("<string>")?.1;
            Some(after.split_once("</string>")?.0.to_string())
        });
    let os_release = (host.platform == Platform::Linux)
        .then(|| read("/etc/os-release"))
        .flatten();
    host_platform(
        &host.env,
        host.platform,
        arch,
        darwin_major(product.as_deref().unwrap_or_default()),
        os_release.as_deref(),
    )
}

/// The download host the environment names instead of Playwright's own.
fn download_host(env: &Env) -> Option<&str> {
    [
        "PLAYWRIGHT_CHROMIUM_DOWNLOAD_HOST",
        "PLAYWRIGHT_DOWNLOAD_HOST",
    ]
    .into_iter()
    .find_map(|name| playwright_env(env, name).filter(|value| !value.is_empty()))
}

/// The addresses Chromium is downloaded from, tried in turn; none when Playwright has no
/// Chromium for this host.
pub fn download_urls(env: &Env, host_platform: &str) -> Vec<String> {
    let file = match host_platform {
        "ubuntu22.04-x64" | "ubuntu24.04-x64" | "ubuntu26.04-x64" | "debian12-x64"
        | "debian13-x64" => "linux64/chrome-linux64.zip",
        "ubuntu22.04-arm64" | "ubuntu24.04-arm64" | "ubuntu26.04-arm64" | "debian12-arm64"
        | "debian13-arm64" => "linux-arm64/chrome-linux-arm64.zip",
        "mac14" | "mac15" | "mac26" => "mac-x64/chrome-mac-x64.zip",
        "mac14-arm64" | "mac15-arm64" | "mac26-arm64" => "mac-arm64/chrome-mac-arm64.zip",
        "win64" => "win64/chrome-win64.zip",
        _ => return Vec::new(),
    };
    let mirror = download_host(env).unwrap_or(CDN);
    vec![format!("{mirror}/builds/cft/{CHROMIUM_VERSION}/{file}")]
}

/// Whether Playwright's colour library would colour its output. It does not look at whether
/// the output is a terminal.
pub fn colors_enabled(env: &Env, platform: Platform) -> bool {
    let force = env.get("FORCE_COLOR").map(|value| {
        // `parseInt(value, 10) !== 0`, which also holds for text that is no number.
        let digits = js::trim(value);
        let digits = digits.strip_prefix(['+', '-']).unwrap_or(digits);
        let number = digits
            .split(|c: char| !c.is_ascii_digit())
            .next()
            .unwrap_or_default();
        value.is_empty() || number.is_empty() || number.bytes().any(|digit| digit != b'0')
    });
    if force == Some(false) {
        return false;
    }
    let forced = force == Some(true);
    if platform == Platform::Win32 {
        return true;
    }
    if env.get("CI").is_some() {
        let known = ["TRAVIS", "CIRCLECI", "APPVEYOR", "GITLAB_CI"];
        return known.iter().any(|name| env.get(name).is_some())
            || env.get("CI_NAME") == Some("codeship")
            || forced;
    }
    if let Some(version) = env.get("TEAMCITY_VERSION") {
        // `^(9\.(0*[1-9]\d*)\.|\d{2,}\.)`
        let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
        let Some((major, rest)) = version.split_once('.') else {
            return false;
        };
        let nine = major == "9"
            && rest.split_once('.').is_some_and(|(minor, _)| {
                digits(minor) && !minor.trim_start_matches('0').is_empty()
            });
        return nine || (digits(major) && major.len() >= 2);
    }
    if matches!(
        env.get("TERM_PROGRAM"),
        Some("iTerm.app" | "Hyper" | "Apple_Terminal")
    ) {
        return true;
    }
    let term = env.get("TERM").unwrap_or_default().to_lowercase();
    term.ends_with("-256")
        || ["screen", "xterm", "vt100", "rxvt"]
            .iter()
            .any(|start| term.starts_with(start))
        || ["color", "ansi", "cygwin", "linux"]
            .iter()
            .any(|part| term.contains(part))
        || env.get("COLORTERM").is_some()
        || forced
}

fn mebibytes(bytes: u64) -> String {
    let tenths = js::round(bytes as f64 / 1024.0 / 1024.0 * 10.0);
    format!("{} MiB", js::number_to_string(tenths / 10.0))
}

/// The line printed for a download in output that is not a terminal, when it reaches a tenth
/// it had not reached. `last_row` starts at `None` for each attempt.
pub fn progress_row(last_row: &mut Option<u64>, done: u64, total: u64) -> Option<String> {
    let fraction = done as f64 / total as f64;
    let row = ((10.0 * fraction).floor() as u64).min(10);
    if last_row.is_some_and(|last| row <= last) {
        return None;
    }
    *last_row = Some(row);
    Some(format!(
        "|{}{}| {:>3}% of {}",
        "\u{25a0}".repeat(row as usize * 8),
        " ".repeat((10 - row as usize) * 8),
        (fraction * 100.0) as u64,
        mebibytes(total)
    ))
}

/// The bar drawn on a terminal: the `progress` package as Playwright uses it.
#[derive(Debug)]
pub struct ProgressBar {
    total: u64,
    done: u64,
    started_ms: f64,
    last_render_ms: f64,
    drawn: String,
}

impl ProgressBar {
    pub fn new(total: u64) -> ProgressBar {
        ProgressBar {
            total,
            done: 0,
            started_ms: 0.0,
            last_render_ms: f64::NEG_INFINITY,
            drawn: String::new(),
        }
    }

    /// The text to write after `delta` more bytes. `columns` is the width of the stream, or
    /// `None` when it is not a terminal and only the closing newline is written.
    pub fn tick(
        &mut self,
        delta: u64,
        now_ms: f64,
        columns: Option<usize>,
        platform: Platform,
    ) -> String {
        if self.done == 0 {
            self.started_ms = now_ms;
        }
        self.done += delta;
        let mut out = String::new();
        self.render(&mut out, false, now_ms, columns, platform);
        if self.done >= self.total {
            self.render(&mut out, true, now_ms, columns, platform);
            out.push('\n');
        }
        out
    }

    fn render(
        &mut self,
        out: &mut String,
        force: bool,
        now_ms: f64,
        columns: Option<usize>,
        platform: Platform,
    ) {
        let Some(columns) = columns else { return };
        if !force && now_ms - self.last_render_ms < 16.0 {
            return;
        }
        self.last_render_ms = now_ms;
        let ratio = (self.done as f64 / self.total as f64).clamp(0.0, 1.0);
        let percent = (ratio * 100.0).floor();
        let elapsed = now_ms - self.started_ms;
        let eta = if percent == 100.0 {
            0.0
        } else {
            elapsed * (self.total as f64 / self.done as f64 - 1.0)
        };
        let eta = if eta.is_finite() {
            js::to_fixed(eta / 1000.0, 1)
        } else {
            "0.0".to_string()
        };
        let head = format!("{} [", mebibytes(self.total));
        let tail = format!("] {}% {eta}s", js::number_to_string(percent));
        let mut space = columns.saturating_sub(head.len() + tail.len());
        if space > 0 && platform == Platform::Win32 {
            space -= 1;
        }
        let width = space.min(20);
        let complete = js::round(width as f64 * ratio) as usize;
        let text = format!(
            "{head}{}{}{tail}",
            "=".repeat(complete),
            " ".repeat(width - complete)
        );
        if text != self.drawn {
            out.push_str("\u{1b}[1G");
            out.push_str(&text);
            out.push_str("\u{1b}[0K");
            self.drawn = text;
        }
    }
}

/// What [`install_chromium`] works with.
pub struct Install<'a> {
    pub host: &'a Host,
    pub arch: &'a str,
    pub http: &'a dyn HttpClient,
    pub cancel: &'a CancelToken,
    pub stdout: &'a mut dyn Write,
    pub stderr: &'a mut dyn Write,
    pub stdout_is_tty: bool,
    /// The width of standard error when it is a terminal.
    pub stderr_columns: Option<usize>,
    /// The wait before the first new try at another installer's lock; each later one is
    /// longer, twenty in all. Playwright's is one second.
    pub lock_wait: Duration,
}

/// How an installation ended. What there was to say has been written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    Installed,
    Failed,
    Cancelled,
}

/// Downloads Chromium unless it is installed already.
pub fn install_chromium(mut run: Install) -> Ended {
    let cancel = CancelToken::new();
    let linked = cancel.clone();
    let link = run.cancel.on_cancel(move || linked.cancel());
    let result = install(&mut run, &cancel);
    run.cancel.remove(link);
    match result {
        _ if run.cancel.is_cancelled() => Ended::Cancelled,
        Ok(()) => Ended::Installed,
        Err(message) => {
            say(
                run.stdout,
                &format!("Failed to install browsers\nError: {message}"),
            );
            Ended::Failed
        }
    }
}

/// `console.log`: a failure to write is not a failure to install.
fn say(stream: &mut dyn Write, line: &str) {
    let _ = writeln!(stream, "{line}");
    let _ = stream.flush();
}

/// Playwright's `logPolitely`, which npm's log level silences.
fn say_politely(env: &Env, stream: &mut dyn Write, line: &str) {
    if !matches!(
        env.get("npm_config_loglevel"),
        Some("silent" | "error" | "warn")
    ) {
        say(stream, line);
    }
}

fn io_failure(what: &str, path: &Path, error: &std::io::Error) -> String {
    format!("{error}, {what} '{}'", path.display())
}

fn install(run: &mut Install, cancel: &CancelToken) -> Result<(), String> {
    let host = run.host;
    let registry = PathBuf::from(registry_directory(host));
    fs::create_dir_all(&registry).map_err(|error| io_failure("mkdir", &registry, &error))?;
    let lock_path = registry.join("__dirlock");
    let Some(lock) = Lock::acquire(&lock_path, run.lock_wait, cancel)? else {
        return Ok(());
    };
    let result = install_locked(run, cancel, &registry);
    if lock.release() {
        result
    } else {
        Err(format!(
            "Unable to update lock within the stale threshold Path: {}",
            lock_path.display()
        ))
    }
}

fn install_locked(run: &mut Install, cancel: &CancelToken, registry: &Path) -> Result<(), String> {
    link_project(registry)?;
    remove_leftovers(registry);
    let host = run.host;
    let platform = current_host_platform(host, run.arch);
    let urls = download_urls(&host.env, &platform.name);
    let short = to_short_platform(&platform.name);
    let (false, Some(tokens)) = (urls.is_empty(), chromium_executable_tokens(short)) else {
        return Err(format!(
            "ERROR: Playwright does not support chromium on {}",
            platform.name
        ));
    };
    if !platform.official {
        say_politely(
            &host.env,
            run.stdout,
            &format!(
                "BEWARE: your OS is not officially supported by Playwright; downloading fallback build for {}.",
                platform.name
            ),
        );
    }
    let target = registry.join(format!("chromium-{CHROMIUM_REVISION}"));
    if !target.join("INSTALLATION_COMPLETE").exists() {
        download_browser(run, cancel, registry, &target, &urls, tokens)?;
        if cancel.is_cancelled() {
            return Ok(());
        }
    }
    // What Playwright writes once it has checked the host's libraries, which it can only do
    // on Linux and Windows. There Ubume has not checked, so Playwright still will.
    if host.platform == Platform::Darwin {
        let marker = target.join("DEPENDENCIES_VALIDATED");
        let fresh = modified(&marker).is_some_and(|time| {
            SystemTime::now()
                .duration_since(time)
                .map_or(true, |age| age < Duration::from_secs(30 * 24 * 60 * 60))
        });
        if !fresh {
            let _ = fs::write(marker, "");
        }
    }
    Ok(())
}

/// Records in `.links` who uses the browser, so that Playwright's own command, which removes
/// browsers that no project uses, leaves this one. A folder that names the revision stands in
/// for the project.
fn link_project(registry: &Path) -> Result<(), String> {
    let write = |path: &Path, text: &str| {
        fs::write(path, text).map_err(|error| io_failure("open", path, &error))
    };
    let create =
        |path: &Path| fs::create_dir_all(path).map_err(|error| io_failure("mkdir", path, &error));
    let stand_in = registry.join(".ubume");
    create(&stand_in)?;
    write(
        &stand_in.join("browsers.json"),
        &format!(
            "{{\"browsers\":[{{\"name\":\"chromium\",\"revision\":\"{CHROMIUM_REVISION}\",\"browserVersion\":\"{CHROMIUM_VERSION}\"}}]}}"
        ),
    )?;
    write(
        &stand_in.join("package.json"),
        &format!("{{\"version\":\"{PLAYWRIGHT_VERSION}\"}}"),
    )?;
    let project = stand_in.display().to_string();
    let links = registry.join(".links");
    create(&links)?;
    write(&links.join(sha1_hex(project.as_bytes())), &project)
}

/// SHA-1, which Playwright names its link files by.
fn sha1_hex(data: &[u8]) -> String {
    let mut state: [u32; 5] = [
        0x6745_2301,
        0xefcd_ab89,
        0x98ba_dcfe,
        0x1032_5476,
        0xc3d2_e1f0,
    ];
    let mut message = data.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&(data.len() as u64 * 8).to_be_bytes());
    for block in message.as_chunks::<64>().0 {
        let mut words = [0u32; 80];
        for (word, bytes) in words.iter_mut().zip(block.as_chunks::<4>().0) {
            *word = u32::from_be_bytes(*bytes);
        }
        for i in 16..80 {
            words[i] = (words[i - 3] ^ words[i - 8] ^ words[i - 14] ^ words[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = state;
        for (i, word) in words.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5a82_7999),
                20..=39 => (b ^ c ^ d, 0x6ed9_eba1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc),
                _ => (b ^ c ^ d, 0xca62_c1d6),
            };
            let next = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*word);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, next);
        }
        for (total, part) in state.iter_mut().zip([a, b, c, d, e]) {
            *total = total.wrapping_add(part);
        }
    }
    state.iter().map(|word| format!("{word:08x}")).collect()
}

/// Removes what killed runs of this command left. Only called under the lock, so no other run
/// is using them.
fn remove_leftovers(registry: &Path) {
    let Ok(entries) = fs::read_dir(registry) else {
        return;
    };
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with(STAGING_PREFIX)
        {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// Playwright's lock: a folder, touched while held, taken over when nobody has touched it
/// for ten seconds.
struct Lock {
    path: PathBuf,
    stop: mpsc::Sender<()>,
    beat: thread::JoinHandle<bool>,
}

impl Lock {
    /// `None` when cancelled while waiting. `cancel` is also cancelled when another process
    /// takes the lock over.
    fn acquire(
        path: &Path,
        first_wait: Duration,
        cancel: &CancelToken,
    ) -> Result<Option<Lock>, String> {
        for attempt in 0..=LOCK_RETRIES {
            if try_lock(path).map_err(|error| io_failure("mkdir", path, &error))? {
                return Ok(Some(Lock::hold(path, cancel.clone())));
            }
            if attempt == LOCK_RETRIES {
                break;
            }
            let until = Instant::now() + first_wait.mul_f64(LOCK_FACTOR.powi(attempt));
            loop {
                if cancel.is_cancelled() {
                    return Ok(None);
                }
                let left = until.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                thread::sleep(left.min(Duration::from_millis(20)));
            }
        }
        Err(locked_message(path))
    }

    fn hold(path: &Path, cancel: CancelToken) -> Lock {
        let (stop, stopped) = mpsc::channel();
        let folder = path.to_path_buf();
        let mut ours = touch(&folder);
        let beat = thread::spawn(move || {
            while stopped.recv_timeout(LOCK_BEAT) == Err(RecvTimeoutError::Timeout) {
                if modified(&folder) != ours {
                    cancel.cancel();
                    return false;
                }
                ours = touch(&folder);
            }
            true
        });
        Lock {
            path: path.to_path_buf(),
            stop,
            beat,
        }
    }

    /// Removes the lock; false when another process had taken it over.
    fn release(self) -> bool {
        drop(self.stop);
        let kept = self.beat.join().unwrap_or(false);
        if kept {
            let _ = fs::remove_dir(&self.path);
        }
        kept
    }
}

fn try_lock(path: &Path) -> std::io::Result<bool> {
    use std::io::ErrorKind::{AlreadyExists, NotFound};
    let make = || match fs::create_dir(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == AlreadyExists => Ok(false),
        Err(error) => Err(error),
    };
    if make()? {
        return Ok(true);
    }
    match fs::metadata(path).and_then(|data| data.modified()) {
        Ok(time) => {
            let age = SystemTime::now().duration_since(time);
            if !age.is_ok_and(|age| age > LOCK_STALE) {
                return Ok(false);
            }
        }
        Err(error) if error.kind() == NotFound => return make(),
        Err(error) => return Err(error),
    }
    match fs::remove_dir(path) {
        Err(error) if error.kind() != NotFound => Err(error),
        _ => make(),
    }
}

fn modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|data| data.modified()).ok()
}

fn touch(path: &Path) -> Option<SystemTime> {
    let set = fs::File::open(path).and_then(|folder| folder.set_modified(SystemTime::now()));
    if set.is_err() {
        // Windows does not open a folder this way; a file made and removed inside it moves
        // its time as well.
        let probe = path.join("beat");
        let _ = fs::write(&probe, "");
        let _ = fs::remove_file(&probe);
    }
    modified(path)
}

fn locked_message(path: &Path) -> String {
    let path = path.display().to_string();
    let remove = if path.contains('\\') {
        "rm -R"
    } else {
        "rm -rf"
    };
    let lines = [
        "An active lockfile is found at:".to_string(),
        String::new(),
        format!("  {path}"),
        String::new(),
        "Either:".to_string(),
        "- wait a few minutes if other Playwright is installing browsers in parallel".to_string(),
        "- remove lock manually with:".to_string(),
        String::new(),
        format!("    {remove} {path}"),
        String::new(),
        "<3 Playwright Team".to_string(),
    ];
    let width = lines
        .iter()
        .map(|line| js::utf16_len(line))
        .max()
        .unwrap_or(0);
    let edge = "\u{2550}".repeat(width + 2);
    let mut boxed = format!("\n\u{2554}{edge}\u{2557}\n");
    for line in &lines {
        let pad = " ".repeat(width - js::utf16_len(line));
        boxed.push_str(&format!("\u{2551} {line}{pad} \u{2551}\n"));
    }
    boxed.push_str(&format!("\u{255a}{edge}\u{255d}"));
    boxed
}

/// Downloads and unpacks into a new folder beside `target`, and renames it there once it is
/// complete. Cancelling returns `Ok` with `target` as it was.
fn download_browser(
    run: &mut Install,
    cancel: &CancelToken,
    registry: &Path,
    target: &Path,
    urls: &[String],
    tokens: &[&str],
) -> Result<(), String> {
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |time| time.as_nanos());
    let staging = registry.join(format!("{STAGING_PREFIX}{}-{nanos}", std::process::id()));
    fs::create_dir(&staging).map_err(|error| io_failure("mkdtemp", &staging, &error))?;
    let result = download_into(run, cancel, &staging, target, urls, tokens);
    let _ = fs::remove_dir_all(&staging);
    result
}

fn download_into(
    run: &mut Install,
    cancel: &CancelToken,
    staging: &Path,
    target: &Path,
    urls: &[String],
    tokens: &[&str],
) -> Result<(), String> {
    let host = run.host;
    let title =
        format!("Chrome for Testing {CHROMIUM_VERSION} (playwright chromium v{CHROMIUM_REVISION})");
    let archive = staging.join("archive.zip");
    let tree = staging.join("tree");
    for url in urls.iter().cycle().take(ATTEMPTS) {
        let mut from = format!(" from {url}");
        if colors_enabled(&host.env, host.platform) {
            from = format!("\u{1b}[2m{from}\u{1b}[22m");
        }
        say_politely(&host.env, run.stdout, &format!("Downloading {title}{from}"));
        let outcome = download_file(run, cancel, url, &archive)
            .and_then(|()| unpack(&archive, &tree, host.platform, cancel))
            .and_then(|()| finish_tree(&tree, tokens));
        if cancel.is_cancelled() {
            return Ok(());
        }
        match outcome {
            Ok(()) => {
                replace(&tree, target, staging)?;
                say_politely(
                    &host.env,
                    run.stdout,
                    &format!("{title} downloaded to {}", target.display()),
                );
                return Ok(());
            }
            Err(message) => say(run.stderr, &format!("Error: {message}")),
        }
        let _ = fs::remove_file(&archive);
        let _ = fs::remove_dir_all(&tree);
    }
    Err(format!(
        "Failed to download {title}, caused by\nError: Download failure, code=1"
    ))
}

/// Makes the program runnable and marks the tree as a whole installation.
fn finish_tree(tree: &Path, tokens: &[&str]) -> Result<(), String> {
    let mut program = tree.to_path_buf();
    program.extend(tokens);
    if !program.is_file() {
        return Err(format!(
            "ENOENT: no such file or directory, chmod '{}'",
            program.display()
        ));
    }
    set_mode(&program, 0o755).map_err(|error| io_failure("chmod", &program, &error))?;
    let marker = tree.join("INSTALLATION_COMPLETE");
    fs::write(&marker, "").map_err(|error| io_failure("open", &marker, &error))
}

/// Renames the finished tree into place. An incomplete folder of this revision (one without
/// the marker) is moved aside first and put back if the rename fails.
fn replace(tree: &Path, target: &Path, staging: &Path) -> Result<(), String> {
    let aside = staging.join("replaced");
    let had = fs::symlink_metadata(target).is_ok();
    if had {
        fs::rename(target, &aside).map_err(|error| io_failure("rename", target, &error))?;
    }
    fs::rename(tree, target).map_err(|error| {
        if had {
            let _ = fs::rename(&aside, target);
        }
        io_failure("rename", target, &error)
    })
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) -> std::io::Result<()> {
    Ok(())
}

/// The connection's `socketTimeout`: how long it may go without a byte.
fn idle_timeout(env: &Env) -> Duration {
    let given = playwright_env(env, "PLAYWRIGHT_DOWNLOAD_CONNECTION_TIMEOUT")
        .and_then(|text| js::trim(text).parse::<f64>().ok())
        .filter(|ms| ms.is_finite() && *ms >= 1.0);
    let ms = given.unwrap_or(IDLE_TIMEOUT_MS).min(f64::from(i32::MAX));
    Duration::from_millis(ms as u64)
}

/// Sends a request, following redirects itself so that every step stays on HTTPS unless the
/// environment named a download host that is not.
fn get(run: &Install, cancel: &CancelToken, url: &str) -> Result<Response, HttpError> {
    let https_only = !download_host(&run.host.env)
        .is_some_and(|host| host.to_ascii_lowercase().starts_with("http://"));
    let invalid = |error: &dyn std::fmt::Display| HttpError::other(format!("Invalid URL: {error}"));
    let mut url = url.to_string();
    for _ in 0..20 {
        let parsed = reqwest::Url::parse(&url).map_err(|error| invalid(&error))?;
        if parsed.scheme() != "https" && (https_only || parsed.scheme() != "http") {
            return Err(HttpError::other(format!(
                "Refusing to download without HTTPS from {url}"
            )));
        }
        let response = run
            .http
            .send(Request::get(&url).manual_redirect(), cancel)?;
        match response.header("location") {
            Some(location) if (300..400).contains(&response.status) => {
                url = parsed
                    .join(&location)
                    .map_err(|error| invalid(&error))?
                    .to_string();
            }
            _ => return Ok(response),
        }
    }
    Err(HttpError::other("Too many redirects"))
}

/// One download of the archive, ended when the connection is silent for too long.
fn download_file(
    run: &mut Install,
    cancel: &CancelToken,
    url: &str,
    archive: &Path,
) -> Result<(), String> {
    let limit = idle_timeout(&run.host.env);
    let attempt = CancelToken::new();
    let linked = attempt.clone();
    let link = cancel.on_cancel(move || linked.cancel());
    let timed_out = Arc::new(AtomicBool::new(false));
    let (alive, heard) = mpsc::channel::<()>();
    let watchdog = {
        let (timed_out, attempt) = (Arc::clone(&timed_out), attempt.clone());
        thread::spawn(move || {
            loop {
                match heard.recv_timeout(limit) {
                    Ok(()) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => {
                        timed_out.store(true, Ordering::SeqCst);
                        attempt.cancel();
                        break;
                    }
                }
            }
        })
    };
    let result = receive(run, &attempt, url, archive, &alive);
    drop(alive);
    let _ = watchdog.join();
    cancel.remove(link);
    if result.is_err() && timed_out.load(Ordering::SeqCst) {
        return Err(format!(
            "Request to {url} timed out after {}ms",
            limit.as_millis()
        ));
    }
    result
}

fn receive(
    run: &mut Install,
    cancel: &CancelToken,
    url: &str,
    archive: &Path,
    alive: &mpsc::Sender<()>,
) -> Result<(), String> {
    let mut response = get(run, cancel, url).map_err(|error| error.message)?;
    let _ = alive.send(());
    if response.status != 200 {
        let mut body = Vec::new();
        while body.len() < 4096
            && let Ok(Some(piece)) = response.chunk()
        {
            body.extend(piece);
        }
        body.truncate(4096);
        return Err(format!(
            "Download failed: server returned code {} body '{}'. URL: {url}",
            response.status,
            String::from_utf8_lossy(&body)
        ));
    }
    let chunked = response
        .header("transfer-encoding")
        .is_some_and(|value| value == "chunked");
    let total: Option<u64> = response
        .header("content-length")
        .and_then(|value| value.parse().ok());
    let env = &run.host.env;
    let quiet = playwright_env(env, "PLAYWRIGHT_DOWNLOAD_NO_PROGRESS")
        .is_some_and(|value| !matches!(value, "" | "0" | "false"));
    // A body of unknown length (HTTP/2 allows it) is not measured.
    let measured = total.filter(|total| !chunked && !quiet && *total > 0);
    let mut file =
        fs::File::create(archive).map_err(|error| io_failure("open", archive, &error))?;
    let mut done = 0u64;
    let mut row = None;
    let mut bar = measured.map(ProgressBar::new);
    let clock = Instant::now();
    loop {
        let piece = match response.chunk() {
            Ok(Some(piece)) => piece,
            Ok(None) => break,
            Err(error) if error.kind == HttpErrorKind::Closed => {
                return Err(format!(
                    "Download failed: server closed connection. URL: {url}"
                ));
            }
            Err(error) => return Err(format!("Download failed: {}. URL: {url}", error.message)),
        };
        let _ = alive.send(());
        let before = done;
        done += piece.len() as u64;
        if done > MAX_BYTES {
            return Err(format!("Download failed: more than 4 GB. URL: {url}"));
        }
        file.write_all(&piece)
            .map_err(|error| io_failure("write", archive, &error))?;
        let (Some(total), Some(bar)) = (measured, bar.as_mut()) else {
            continue;
        };
        if !run.stdout_is_tty {
            if let Some(line) = progress_row(&mut row, done, total) {
                say(run.stdout, &line);
            }
        } else if before < total {
            let now = clock.elapsed().as_secs_f64() * 1000.0;
            let text = bar.tick(done - before, now, run.stderr_columns, run.host.platform);
            let _ = run.stderr.write_all(text.as_bytes());
            let _ = run.stderr.flush();
        }
    }
    match total {
        Some(total) if !chunked && done != total => Err(format!(
            "Download failed: size mismatch, file size: {done}, expected size: {total} URL: {url}"
        )),
        _ => Ok(()),
    }
}

/// What an archive entry becomes on disk.
enum Kind {
    Folder,
    File,
    Link(String),
}

struct Entry {
    index: usize,
    parts: Vec<String>,
    kind: Kind,
    /// The permission bits, which only Unix has.
    #[cfg_attr(not(unix), allow(dead_code))]
    mode: u32,
}

/// The components of an entry's name, refusing any that could name something outside the
/// folder it is unpacked into.
fn components(name: &str, windows: bool) -> Result<Vec<String>, String> {
    let bad = || format!("Refusing the archive entry {name:?}");
    let body = name.strip_suffix('/').unwrap_or(name);
    if body.contains(['\\', '\0']) || (windows && body.contains(':')) {
        return Err(bad());
    }
    let parts: Vec<String> = body.split('/').map(str::to_string).collect();
    let drive = matches!(body.as_bytes(), [letter, b':', ..] if letter.is_ascii_alphabetic());
    // Windows drops trailing dots and spaces, which would turn one name into another. This
    // also refuses `.`, `..` and empty components.
    if drive
        || parts
            .iter()
            .any(|part| part.is_empty() || part.ends_with(['.', ' ']))
    {
        return Err(bad());
    }
    Ok(parts)
}

/// The key a path is looked up by among the archive's links, which are all ASCII.
fn link_key(parts: &[String]) -> String {
    parts.join("/").to_ascii_lowercase()
}

/// Whether a link at `parts` stays inside the folder when followed, through any other links
/// of the archive.
fn link_stays_inside(parts: &[String], target: &str, links: &HashMap<String, String>) -> bool {
    let mut at: Vec<String> = parts[..parts.len() - 1].to_vec();
    let mut pending: Vec<&str> = target.split('/').rev().collect();
    let mut hops = 0;
    while let Some(part) = pending.pop() {
        match part {
            "" | "." => {}
            ".." => {
                if at.pop().is_none() {
                    return false;
                }
            }
            _ => {
                at.push(part.to_string());
                if let Some(next) = links.get(&link_key(&at)) {
                    hops += 1;
                    if hops > 40 {
                        return false;
                    }
                    at.pop();
                    pending.extend(next.split('/').rev());
                }
            }
        }
    }
    true
}

fn unreadable(error: impl std::fmt::Display) -> String {
    format!("The archive cannot be read: {error}")
}

/// Reads and checks every entry before anything is written.
fn entries(zip: &mut ZipArchive<fs::File>, platform: Platform) -> Result<Vec<Entry>, String> {
    if zip.len() > MAX_ENTRIES {
        return Err("Refusing an archive of more than 20000 entries".to_string());
    }
    if zip.has_duplicate_names() {
        return Err("Refusing an archive that has an entry twice".to_string());
    }
    let windows = platform == Platform::Win32;
    // macOS and Windows do not tell names apart by case.
    let fold = matches!(platform, Platform::Darwin | Platform::Win32);
    let mut size = 0u64;
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    for index in 0..zip.len() {
        let (name, mode, declared, folder) = {
            let entry = zip.by_index_raw(index).map_err(unreadable)?;
            let name = entry.name().map_err(unreadable)?.into_owned();
            let folder = entry.is_dir();
            (name, entry.unix_mode().unwrap_or(0), entry.size(), folder)
        };
        size = size.saturating_add(declared);
        if size > MAX_BYTES {
            return Err("Refusing an archive of more than 4 GB".to_string());
        }
        let parts = components(&name, windows)?;
        let mut key = parts.join("/");
        if fold {
            key = key.to_lowercase();
        }
        if !seen.insert(key) {
            return Err(format!(
                "Refusing the archive entry {name:?}, which is there twice"
            ));
        }
        if parts[0] == "__MACOSX" {
            continue;
        }
        let kind = if mode & 0o170_000 == 0o120_000 {
            let mut target = String::new();
            zip.by_index(index)
                .map_err(unreadable)?
                .take(4097)
                .read_to_string(&mut target)
                .map_err(unreadable)?;
            // ASCII only, so that the file system cannot read a name in a way the check of
            // where links lead does not.
            let safe = !windows
                && !target.is_empty()
                && target.len() <= 4096
                && name.is_ascii()
                && target.is_ascii()
                && !target.starts_with('/')
                && !target.contains(['\\', '\0']);
            if !safe {
                return Err(format!("Refusing the archive link {name:?}"));
            }
            Kind::Link(target)
        } else if folder || mode & 0o170_000 == 0o040_000 {
            Kind::Folder
        } else {
            Kind::File
        };
        found.push(Entry {
            index,
            parts,
            kind,
            mode: mode & 0o777,
        });
    }
    let links: HashMap<String, String> = found
        .iter()
        .filter_map(|entry| match &entry.kind {
            Kind::Link(target) => Some((link_key(&entry.parts), target.clone())),
            _ => None,
        })
        .collect();
    for entry in &found {
        let name = || entry.parts.join("/");
        if (1..entry.parts.len()).any(|end| links.contains_key(&link_key(&entry.parts[..end]))) {
            return Err(format!(
                "Refusing the archive entry {:?}, which goes through a link",
                name()
            ));
        }
        if let Kind::Link(target) = &entry.kind
            && !link_stays_inside(&entry.parts, target, &links)
        {
            return Err(format!(
                "Refusing the archive link {:?}, which leads outside",
                name()
            ));
        }
    }
    Ok(found)
}

/// Unpacks the archive into the new folder `into`. Links are made last, so that nothing is
/// ever written through one.
fn unpack(
    archive: &Path,
    into: &Path,
    platform: Platform,
    cancel: &CancelToken,
) -> Result<(), String> {
    let file = fs::File::open(archive).map_err(|error| io_failure("open", archive, &error))?;
    let mut zip = ZipArchive::new(file).map_err(unreadable)?;
    let found = entries(&mut zip, platform)?;
    fs::create_dir(into).map_err(|error| io_failure("mkdir", into, &error))?;
    let mut left = MAX_BYTES;
    let path = |parts: &[String]| {
        let mut path = into.to_path_buf();
        path.extend(parts);
        path
    };
    for entry in &found {
        if cancel.is_cancelled() {
            return Ok(());
        }
        let destination = path(&entry.parts);
        let folder = match entry.kind {
            Kind::Folder => destination.as_path(),
            _ => destination.parent().unwrap_or(into),
        };
        fs::create_dir_all(folder).map_err(|error| io_failure("mkdir", folder, &error))?;
        if !matches!(entry.kind, Kind::File) {
            continue;
        }
        let failed = |error: std::io::Error| io_failure("write", &destination, &error);
        // `create_new` also refuses two names the file system takes for one.
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(if entry.mode == 0 { 0o644 } else { entry.mode });
        }
        let mut output = options.open(&destination).map_err(failed)?;
        let source = zip.by_index(entry.index).map_err(unreadable)?;
        let written = std::io::copy(&mut source.take(left + 1), &mut output).map_err(failed)?;
        left = left
            .checked_sub(written)
            .ok_or("Refusing an archive of more than 4 GB")?;
    }
    for entry in &found {
        if let Kind::Link(target) = &entry.kind {
            let destination = path(&entry.parts);
            let folder = destination.parent().unwrap_or(into);
            fs::create_dir_all(folder).map_err(|error| io_failure("mkdir", folder, &error))?;
            make_link(target, &destination)
                .map_err(|error| io_failure("symlink", &destination, &error))?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn make_link(target: &str, at: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, at)
}

#[cfg(not(unix))]
fn make_link(_target: &str, _at: &Path) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_files_are_named_as_playwright_names_them() {
        assert_eq!(sha1_hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(
            sha1_hex(&[b'a'; 1000]),
            "291e9a6c66994949b57ba5e650361e98fc36b1ba"
        );
    }

    #[test]
    fn a_macos_version_gives_the_kernel_version_playwright_reads() {
        for (product, darwin) in [
            ("10.13.6", 17),
            ("10.14", 18),
            ("10.15.7", 19),
            ("10.16", 20),
            ("11.7", 20),
            ("15.4", 24),
            ("26.0", 25),
            ("27.2", 26),
        ] {
            assert_eq!(darwin_major(product), darwin, "{product}");
        }
    }

    #[test]
    fn a_link_may_not_leave_the_folder_even_through_another_link() {
        let parts = |path: &str| path.split('/').map(str::to_string).collect::<Vec<_>>();
        let links = HashMap::from([
            ("a/up".to_string(), "..".to_string()),
            ("loop".to_string(), "loop".to_string()),
            ("f/versions/current".to_string(), "1.0".to_string()),
        ]);
        let inside = |at: &str, target: &str| link_stays_inside(&parts(at), target, &links);
        assert!(inside("f/Helpers", "Versions/Current/Helpers"));
        assert!(inside("a/b/c", "../../x"));
        assert!(!inside("a/b", "../../x"));
        assert!(!inside("x", "a/up/.."));
        assert!(!inside("x", "A/UP/../y"));
        assert!(!inside("x", "loop"));
    }

    #[derive(serde::Deserialize)]
    struct Golden {
        cases: Vec<Recorded>,
        colors: Vec<Colored>,
        rows: Vec<Rows>,
        frames: Vec<Frames>,
    }

    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Recorded {
        platform: String,
        release: String,
        arch: String,
        home: String,
        os_release: Option<String>,
        env: HashMap<String, String>,
        host_platform: String,
        official: bool,
        title: String,
        directory: String,
        executable: Option<String>,
        urls: Vec<String>,
    }

    #[derive(serde::Deserialize)]
    struct Colored {
        platform: String,
        env: HashMap<String, String>,
        enabled: bool,
    }

    #[derive(serde::Deserialize)]
    struct Rows {
        total: u64,
        steps: Vec<Row>,
    }

    #[derive(serde::Deserialize)]
    struct Row {
        done: u64,
        line: Option<String>,
    }

    #[derive(serde::Deserialize)]
    struct Frames {
        total: u64,
        columns: Option<usize>,
        platform: String,
        steps: Vec<Frame>,
    }

    #[derive(serde::Deserialize)]
    struct Frame {
        delta: u64,
        now: f64,
        written: String,
    }

    fn platform(name: &str) -> Platform {
        match name {
            "darwin" => Platform::Darwin,
            "linux" => Platform::Linux,
            _ => Platform::Win32,
        }
    }

    fn env(platform: Platform, pairs: &HashMap<String, String>) -> Env {
        Env::from_pairs(
            platform,
            pairs
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_str())),
        )
    }

    /// Every platform and environment the recorder asked the reference about.
    #[test]
    fn the_folder_the_program_and_the_address_are_playwrights() {
        let golden: Golden = ubume_testkit::load_golden("core", "browser_install.json");
        let mut report = ubume_testkit::Report::default();
        let mut in_the_package = 0;
        for case in &golden.cases {
            let platform = platform(&case.platform);
            let env = env(platform, &case.env);
            let host = Host::new(platform, env.clone(), &case.home, "/");
            let arch = match case.arch.as_str() {
                "x64" => "x86_64",
                "arm64" => "aarch64",
                other => other,
            };
            let darwin = case
                .release
                .split('.')
                .next()
                .and_then(|part| part.parse().ok());
            let got = host_platform(
                &env,
                platform,
                arch,
                darwin.unwrap_or(0),
                case.os_release.as_deref(),
            );
            let what = || {
                format!(
                    "{} {} {} {:?} {:?}",
                    case.platform, case.release, case.arch, case.os_release, case.env
                )
            };
            report.check(
                || format!("host of {}", what()),
                (got.name.clone(), got.official),
                (case.host_platform.clone(), case.official),
            );
            report.check(
                || format!("addresses of {}", what()),
                download_urls(&env, &got.name),
                case.urls.clone(),
            );
            // The recorder writes `<core>` for the folder of Playwright's package. What is kept
            // there with `PLAYWRIGHT_BROWSERS_PATH=0` is in the usual folder here
            // (DIVERGENCES.md, 61); a test in `tests/browser_install.rs` shows it.
            if case.directory.contains("<core>") {
                in_the_package += 1;
                continue;
            }
            let registry = registry_directory(&host);
            let folder = host.join(&[&registry, &format!("chromium-{CHROMIUM_REVISION}")]);
            let directory = folder.clone();
            report.check(
                || format!("folder of {}", what()),
                directory.clone(),
                case.directory.clone(),
            );
            let tokens = chromium_executable_tokens(to_short_platform(&got.name));
            let executable = tokens.map(|tokens| {
                let mut parts = vec![folder.as_str()];
                parts.extend_from_slice(tokens);
                host.join(&parts)
            });
            report.check(
                || format!("program of {}", what()),
                executable,
                case.executable.clone(),
            );
            report.check(
                what,
                format!("Chrome for Testing {CHROMIUM_VERSION} (playwright chromium v{CHROMIUM_REVISION})"),
                case.title.clone(),
            );
        }
        assert!(in_the_package < golden.cases.len() / 10, "{in_the_package}");
        report.finish("browser_install cases");
    }

    #[test]
    fn colour_and_progress_are_written_as_playwright_writes_them() {
        let golden: Golden = ubume_testkit::load_golden("core", "browser_install.json");
        let mut report = ubume_testkit::Report::default();
        for case in &golden.colors {
            let platform = platform(&case.platform);
            report.check(
                || format!("colour on {} with {:?}", case.platform, case.env),
                colors_enabled(&env(platform, &case.env), platform),
                case.enabled,
            );
        }
        for download in &golden.rows {
            let mut last = None;
            for step in &download.steps {
                report.check(
                    || format!("line at {} of {}", step.done, download.total),
                    progress_row(&mut last, step.done, download.total),
                    step.line.clone(),
                );
            }
        }
        for download in &golden.frames {
            let platform = platform(&download.platform);
            let mut bar = ProgressBar::new(download.total);
            for step in &download.steps {
                report.check(
                    || {
                        format!(
                            "bar of {} in {:?} columns on {} at {}",
                            download.total, download.columns, download.platform, step.now
                        )
                    },
                    bar.tick(step.delta, step.now, download.columns, platform),
                    step.written.clone(),
                );
            }
        }
        report.finish("browser_install output");
    }

    /// Chromium has one address today; with several, as Playwright's other downloads have,
    /// they are tried in turn.
    #[test]
    fn a_first_mirror_that_is_down_gives_way_to_the_next() {
        use ubume_testkit::{LoopbackResponse, LoopbackServer};

        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        writer
            .start_file("chrome", zip::write::SimpleFileOptions::default())
            .expect("a file");
        let archive = writer.finish().expect("an archive").into_inner();
        let down = LoopbackServer::start(|_| LoopbackResponse::status(502));
        let up = LoopbackServer::start(move |_| LoopbackResponse::status(200).body(&archive));
        let folder = tempfile::tempdir().expect("a folder");
        let (staging, target) = (folder.path().join("staging"), folder.path().join("target"));
        fs::create_dir(&staging).expect("a staging folder");
        let platform = Platform::current();
        // A download host that is not on HTTPS, as these servers are not.
        let env = Env::from_pairs(platform, [("PLAYWRIGHT_DOWNLOAD_HOST", down.url())]);
        let host = Host::new(platform, env, "/", "/");
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let cancel = CancelToken::new();
        let mut run = Install {
            host: &host,
            arch: std::env::consts::ARCH,
            http: &crate::http::SystemHttp,
            cancel: &cancel,
            stdout: &mut stdout,
            stderr: &mut stderr,
            stdout_is_tty: false,
            stderr_columns: None,
            lock_wait: Duration::ZERO,
        };
        let urls = [down.url().to_string(), up.url().to_string()];
        let done = download_into(&mut run, &cancel, &staging, &target, &urls, &["chrome"]);
        assert_eq!(done, Ok(()));
        assert!(target.join("INSTALLATION_COMPLETE").is_file());
        assert_eq!((down.requests().len(), up.requests().len()), (1, 1));
    }
}
