//! Whether the browser tools can run on this host, from the runtime configuration: the
//! browser mode, the on/off switch and Playwright's Chromium. Nothing here starts Chromium or
//! installs anything.

use ubume_json::{Object, Value};

use super::install::CHROMIUM_REVISION;
use crate::env::{Env, Platform};
use crate::host::Host;

crate::string_enum! {
    /// Whether the browser opens a window.
    pub enum BrowserMode {
        Auto = "auto",
        Headed = "headed",
        Headless = "headless",
    }
}

crate::string_enum! {
    /// Whether the browser tools can be used.
    pub enum CapabilityStatus {
        Available = "available",
        Unavailable = "unavailable",
    }
}

/// What the browser tools can do on this host, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComputerUseCapability {
    pub status: CapabilityStatus,
    pub reason: String,
    /// The Chromium to launch; present only when it was found.
    pub executable_path: Option<String>,
    pub mode: BrowserMode,
    /// Whether a desktop is likely present, so a window could be shown.
    pub headed_supported: bool,
}

impl ComputerUseCapability {
    /// The capability as the reference writes it: `kind`, `mode`, `headedSupported`,
    /// `status`, then `executablePath` when present, then `reason`. This text is part of the
    /// harness process fingerprint and is sent to the harness and the browser worker.
    pub fn to_value(&self) -> Value {
        let mut object = Object::new();
        object.insert("kind".into(), Value::from("browser"));
        object.insert("mode".into(), Value::from(self.mode.id()));
        object.insert("headedSupported".into(), Value::from(self.headed_supported));
        object.insert("status".into(), Value::from(self.status.id()));
        if let Some(path) = &self.executable_path {
            object.insert("executablePath".into(), Value::from(path.as_str()));
        }
        object.insert("reason".into(), Value::from(self.reason.as_str()));
        Value::Object(object)
    }

    /// `JSON.stringify` of [`ComputerUseCapability::to_value`].
    pub fn to_json(&self) -> String {
        ubume_json::stringify(&self.to_value())
    }
}

/// Whether a local desktop session is likely: never under CI or SSH, even with a display
/// variable set; on Linux only with a Wayland or X display; always on macOS and Windows.
pub fn has_desktop_display(env: &Env, platform: Platform) -> bool {
    if env.is_truthy("CI") || env.is_truthy("SSH_CONNECTION") || env.is_truthy("SSH_TTY") {
        return false;
    }
    match platform {
        Platform::Linux => env.is_truthy("WAYLAND_DISPLAY") || env.is_truthy("DISPLAY"),
        Platform::Darwin | Platform::Win32 => true,
        Platform::Other => false,
    }
}

/// Playwright's name for the host, as its registry derives the browser folder from it:
/// `mac-arm64`, `mac-x64`, `linux-x64`, `linux-arm64`, `win-x64` or `<unknown>`.
/// `PLAYWRIGHT_HOST_PLATFORM_OVERRIDE` is honoured as Playwright honours it.
pub fn playwright_short_platform(env: &Env, platform: Platform, arch: &str) -> &'static str {
    if let Some(host_platform) = env.get("PLAYWRIGHT_HOST_PLATFORM_OVERRIDE")
        && !host_platform.is_empty()
    {
        return to_short_platform(host_platform);
    }
    match platform {
        Platform::Win32 => "win-x64",
        Platform::Darwin => {
            if arch == "aarch64" {
                "mac-arm64"
            } else {
                "mac-x64"
            }
        }
        Platform::Linux => match arch {
            "x86_64" => "linux-x64",
            "aarch64" => "linux-arm64",
            _ => "<unknown>",
        },
        Platform::Other => "<unknown>",
    }
}

/// Playwright's `toShortPlatform`: the program folder's platform for a full host name.
pub(super) fn to_short_platform(host_platform: &str) -> &'static str {
    let arm = host_platform.ends_with("arm64");
    match host_platform {
        "<unknown>" => "<unknown>",
        "win64" => "win-x64",
        _ if host_platform.starts_with("mac") && arm => "mac-arm64",
        _ if host_platform.starts_with("mac") => "mac-x64",
        _ if arm => "linux-arm64",
        _ => "linux-x64",
    }
}

/// Playwright's `getFromENV`: the variable, else its npm configuration spellings.
pub(super) fn playwright_env<'a>(env: &'a Env, name: &str) -> Option<&'a str> {
    let lower = name.to_lowercase();
    env.get(name)
        .or_else(|| env.get(&format!("npm_config_{lower}")))
        .or_else(|| env.get(&format!("npm_package_config_{lower}")))
}

/// The folder Playwright keeps its browsers in, as its registry computes it. Only
/// `PLAYWRIGHT_BROWSERS_PATH=0` means the usual folder here: Playwright then keeps them inside
/// its own package, and there is none.
pub(super) fn registry_directory(host: &Host) -> String {
    let flavor = host.flavor();
    let env = &host.env;
    let result = match playwright_env(env, "PLAYWRIGHT_BROWSERS_PATH") {
        Some(defined) if !defined.is_empty() && defined != "0" => defined.to_string(),
        _ => {
            let cache = match host.platform {
                Platform::Linux => env
                    .get("XDG_CACHE_HOME")
                    .filter(|value| !value.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| flavor.join(&[&host.home, ".cache"])),
                Platform::Darwin => flavor.join(&[&host.home, "Library", "Caches"]),
                Platform::Win32 => env
                    .get("LOCALAPPDATA")
                    .filter(|value| !value.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| flavor.join(&[&host.home, "AppData", "Local"])),
                Platform::Other => String::new(),
            };
            flavor.join(&[&cache, "ms-playwright"])
        }
    };
    if flavor.is_absolute(&result) {
        return result;
    }
    let base = env
        .get("INIT_CWD")
        .filter(|value| !value.is_empty())
        .unwrap_or(&host.cwd);
    flavor.resolve(&host.cwd, &[base, &result])
}

/// The path of the Chromium executable inside Chromium's install folder, per platform.
pub(super) fn chromium_executable_tokens(short_platform: &str) -> Option<&'static [&'static str]> {
    Some(match short_platform {
        "linux-x64" => &["chrome-linux64", "chrome"],
        "linux-arm64" => &["chrome-linux-arm64", "chrome"],
        "mac-x64" => &[
            "chrome-mac-x64",
            "Google Chrome for Testing.app",
            "Contents",
            "MacOS",
            "Google Chrome for Testing",
        ],
        "mac-arm64" => &[
            "chrome-mac-arm64",
            "Google Chrome for Testing.app",
            "Contents",
            "MacOS",
            "Google Chrome for Testing",
        ],
        "win-x64" => &["chrome-win64", "chrome.exe"],
        _ => return None,
    })
}

/// Playwright's `chromium.executablePath()` for the revision that `ubume browser install`
/// downloads, whether or not it is there. Fails on a platform Playwright does not support.
pub fn playwright_chromium_path(host: &Host, arch: &str) -> Result<String, String> {
    let flavor = host.flavor();
    let short_platform = playwright_short_platform(&host.env, host.platform, arch);
    let Some(tokens) = chromium_executable_tokens(short_platform) else {
        return Err("Browser is not supported on current platform".to_string());
    };
    let dir = flavor.join(&[
        &registry_directory(host),
        &format!("chromium-{CHROMIUM_REVISION}"),
    ]);
    let mut parts: Vec<&str> = vec![dir.as_str()];
    parts.extend_from_slice(tokens);
    Ok(flavor.join(&parts))
}

/// The browser capability for `env` (Ubume's browser settings) on `host`. Checks the
/// configuration and that the Chromium executable exists, without starting Chromium or
/// installing anything.
pub fn resolve_browser_capability(env: &Env, host: &Host) -> ComputerUseCapability {
    let mode_text = env.get("UBUME_BROWSER_MODE").unwrap_or("auto");
    let mode = BrowserMode::from_id(mode_text);
    let headed_supported = has_desktop_display(env, host.platform);
    let base = |status: CapabilityStatus, reason: &str, executable_path: Option<String>| {
        ComputerUseCapability {
            status,
            reason: reason.to_string(),
            executable_path,
            mode: mode.unwrap_or(BrowserMode::Auto),
            headed_supported,
        }
    };
    if mode.is_none() {
        return base(
            CapabilityStatus::Unavailable,
            "UBUME_BROWSER_MODE must be auto, headed, or headless.",
            None,
        );
    }
    if matches!(env.get("UBUME_BROWSER_ENABLED"), Some("0" | "false")) {
        return base(
            CapabilityStatus::Unavailable,
            "Browser tools disabled by UBUME_BROWSER_ENABLED.",
            None,
        );
    }
    let located = match env.get_trimmed("UBUME_BROWSER_EXECUTABLE_PATH") {
        Some(path) => Ok(path.to_string()),
        None => playwright_chromium_path(host, std::env::consts::ARCH),
    };
    let Ok(executable_path) = located else {
        return base(
            CapabilityStatus::Unavailable,
            "Playwright unavailable. Reinstall Ubume, then run ubume browser install.",
            None,
        );
    };
    let exists = !executable_path.is_empty() && std::fs::metadata(&executable_path).is_ok();
    if exists {
        base(
            CapabilityStatus::Available,
            "Chromium executable found; launch verifies host dependencies and sandbox support.",
            Some(executable_path),
        )
    } else {
        base(
            CapabilityStatus::Unavailable,
            "Chromium executable missing. Run ubume browser install, or set UBUME_BROWSER_EXECUTABLE_PATH.",
            None,
        )
    }
}
