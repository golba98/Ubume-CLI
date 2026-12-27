//! The system clipboard: copying text through the platform's clipboard tool, falling back
//! to asking the terminal itself (OSC 52), and reading a PNG image through the platform's
//! bridges with its size and format checked.

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ubume_text::js;

use crate::env::{Env, Platform};
use crate::host::Host;
use crate::process::command_runner::child_environment;
use crate::process::start;
use crate::terminal::external_editor::{make_temp_dir, remove_temp_dir, temp_dir};

crate::string_enum! {
    /// How text reached the clipboard.
    pub enum ClipboardCopyMethod {
        WlCopy = "wl-copy",
        Xclip = "xclip",
        Xsel = "xsel",
        Pbcopy = "pbcopy",
        Clip = "clip",
        Osc52 = "osc52",
    }
}

/// The outcome of [`copy_to_clipboard`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardCopyResult {
    /// The text was handed to the clipboard this way. For OSC 52 that means the request was
    /// sent; terminals do not acknowledge it.
    Copied(ClipboardCopyMethod),
    /// Nothing worked; the reason says what was tried.
    Failed(String),
}

/// Runs a clipboard command with text on its standard input; true when it exited with 0.
pub type SpawnTextFn<'a> = &'a dyn Fn(&str, &[&str], &str) -> bool;

/// How [`copy_to_clipboard`] reaches the clipboard.
#[derive(Default)]
pub struct CopyToClipboardOptions<'a> {
    /// The platform whose tools are used; the host's when absent.
    pub platform: Option<Platform>,
    /// The environment that says which display server runs; the host's when absent.
    pub env: Option<&'a Env>,
    /// Runs a clipboard command; the real one when absent.
    pub spawn_text: Option<SpawnTextFn<'a>>,
    /// Writes a control sequence to the terminal; absent when no terminal is attached.
    pub write_terminal: Option<&'a mut dyn FnMut(&str)>,
}

/// The largest text sent through OSC 52, in UTF-8 bytes; terminals cap or refuse bigger
/// clipboard writes.
pub const MAX_OSC52_TEXT_BYTES: usize = 8 * 1024 * 1024;

/// The OSC 52 "set clipboard" request for the terminal to perform. The payload is the
/// text's exact UTF-8 bytes in base64; inside tmux it is wrapped in a passthrough.
pub fn build_osc52_sequence(text: &str, tmux: bool) -> String {
    let sequence = format!("\x1b]52;c;{}\x07", STANDARD.encode(text.as_bytes()));
    if tmux {
        format!("\x1bPtmux;{}\x1b\\", sequence.replace('\x1b', "\x1b\x1b"))
    } else {
        sequence
    }
}

/// Runs `command` with `text` on its standard input and nothing else attached; true when
/// it exited with 0.
pub fn spawn_text(command: &str, args: &[&str], text: &str, host: &Host) -> bool {
    let mut command = Command::new(command);
    command
        .args(args)
        .current_dir(&host.cwd)
        .env_clear()
        .envs(child_environment(None, host).iter())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let Ok(mut child) = start::spawn(&mut command) else {
        return false;
    };
    if let Some(mut stdin) = child.stdin.take() {
        // A tool that exits without reading closes the pipe; its exit code decides.
        let _ = stdin.write_all(text.as_bytes());
    }
    child.wait().is_ok_and(|status| status.success())
}

/// Copies text through the first bridge that works: `clip` on Windows, `pbcopy` on macOS;
/// elsewhere `wl-copy` on Wayland, then `xclip` and `xsel` on X11, then the terminal through
/// OSC 52 when one is attached and the text is small enough.
pub fn copy_to_clipboard(
    text: &str,
    options: CopyToClipboardOptions<'_>,
    host: &Host,
) -> ClipboardCopyResult {
    let platform = options.platform.unwrap_or(host.platform);
    let env = options.env.unwrap_or(&host.env);
    let real = |command: &str, args: &[&str], text: &str| spawn_text(command, args, text, host);
    let run: SpawnTextFn<'_> = options.spawn_text.unwrap_or(&real);

    if platform.is_windows() {
        return if run("clip", &[], text) {
            ClipboardCopyResult::Copied(ClipboardCopyMethod::Clip)
        } else {
            ClipboardCopyResult::Failed("the Windows clip command failed".to_string())
        };
    }
    if platform.is_macos() {
        return if run("pbcopy", &[], text) {
            ClipboardCopyResult::Copied(ClipboardCopyMethod::Pbcopy)
        } else {
            ClipboardCopyResult::Failed("pbcopy failed".to_string())
        };
    }

    let mut tried: Vec<&str> = Vec::new();
    if env.is_truthy("WAYLAND_DISPLAY") {
        tried.push("wl-copy");
        if run("wl-copy", &[], text) {
            return ClipboardCopyResult::Copied(ClipboardCopyMethod::WlCopy);
        }
    }
    if env.is_truthy("DISPLAY") {
        tried.extend(["xclip", "xsel"]);
        if run("xclip", &["-selection", "clipboard"], text) {
            return ClipboardCopyResult::Copied(ClipboardCopyMethod::Xclip);
        }
        if run("xsel", &["--clipboard", "--input"], text) {
            return ClipboardCopyResult::Copied(ClipboardCopyMethod::Xsel);
        }
    }

    let has_terminal = options.write_terminal.is_some();
    if let Some(write) = options.write_terminal
        && text.len() <= MAX_OSC52_TEXT_BYTES
    {
        write(&build_osc52_sequence(text, env.is_truthy("TMUX")));
        return ClipboardCopyResult::Copied(ClipboardCopyMethod::Osc52);
    }

    let bridges = if tried.is_empty() {
        "no Wayland or X11 display".to_string()
    } else {
        format!("{} unavailable or failed", tried.join(", "))
    };
    let terminal = if has_terminal {
        "text too large for OSC 52"
    } else {
        "no terminal attached for OSC 52"
    };
    ClipboardCopyResult::Failed(format!("{bridges}; {terminal}"))
}

/// The largest clipboard image accepted.
pub const MAX_CLIPBOARD_IMAGE_BYTES: usize = 20 * 1024 * 1024;

/// A PNG image read from the clipboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardImage {
    pub data: Vec<u8>,
    /// Always `image/png`.
    pub media_type: &'static str,
}

/// Runs a command and returns its standard output; a launch failure, a non-zero exit or
/// too much output is an error.
pub type RunBufferFn<'a> = &'a dyn Fn(&str, &[String]) -> Result<Vec<u8>, String>;

/// Runs `file` with `args`, collecting standard output up to the image limit plus a margin.
pub fn run_buffer(file: &str, args: &[String], host: &Host) -> Result<Vec<u8>, String> {
    let limit = MAX_CLIPBOARD_IMAGE_BYTES + 1024;
    let mut command = Command::new(file);
    command
        .args(args)
        .current_dir(&host.cwd)
        .env_clear()
        .envs(child_environment(None, host).iter())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = start::spawn(&mut command).map_err(|error| {
        crate::process::command_runner::launch_failure(&error, file, file).message
    })?;
    let stderr_reader = child.stderr.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.by_ref().take(limit as u64).read_to_end(&mut bytes);
            bytes
        })
    });
    let mut stdout = Vec::new();
    if let Some(pipe) = child.stdout.take() {
        let _ = pipe.take(limit as u64 + 1).read_to_end(&mut stdout);
    }
    if stdout.len() > limit {
        let _ = child.kill();
        let _ = child.wait();
        return Err("stdout maxBuffer length exceeded".to_string());
    }
    let status = child.wait().map_err(|error| error.to_string())?;
    let stderr = stderr_reader
        .and_then(|reader| reader.join().ok())
        .unwrap_or_default();
    if !status.success() {
        let mut message = format!("Command failed: {file}");
        for arg in args {
            message.push(' ');
            message.push_str(arg);
        }
        let stderr = String::from_utf8_lossy(&stderr);
        if !stderr.is_empty() {
            message.push('\n');
            message.push_str(&stderr);
        }
        return Err(message);
    }
    Ok(stdout)
}

const PNG_SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];

fn validate_png(data: Vec<u8>) -> Result<ClipboardImage, String> {
    if data.len() < 8 || data[..8] != PNG_SIGNATURE {
        return Err("The clipboard does not contain a supported PNG image.".to_string());
    }
    if data.len() > MAX_CLIPBOARD_IMAGE_BYTES {
        return Err("The clipboard image exceeds the 20 MiB limit.".to_string());
    }
    Ok(ClipboardImage {
        data,
        media_type: "image/png",
    })
}

fn first_successful(attempts: &[&dyn Fn() -> Result<Vec<u8>, String>]) -> Result<Vec<u8>, String> {
    for attempt in attempts {
        if let Ok(data) = attempt()
            && !data.is_empty()
        {
            return Ok(data);
        }
    }
    Err("No PNG image is available on the system clipboard.".to_string())
}

fn read_mac_clipboard(run: RunBufferFn<'_>, host: &Host) -> Result<Vec<u8>, String> {
    if let Ok(data) = run("pngpaste", &["-".to_string()]) {
        return Ok(data);
    }
    let flavor = host.flavor();
    let directory = make_temp_dir(&flavor.join(&[&temp_dir(host), "ubume-clipboard-"]))?;
    let output_path = flavor.join(&[&directory, "clipboard.png"]);
    let apple_path = output_path.replace('\\', "\\\\").replace('"', "\\\"");
    let script = [
        "set imageData to the clipboard as «class PNGf»".to_string(),
        format!(
            "set imageFile to open for access POSIX file \"{apple_path}\" with write permission"
        ),
        "set eof imageFile to 0".to_string(),
        "write imageData to imageFile".to_string(),
        "close access imageFile".to_string(),
    ];
    let mut args = Vec::new();
    for line in script {
        args.push("-e".to_string());
        args.push(line);
    }
    let outcome = run("osascript", &args)
        .and_then(|_| std::fs::read(Path::new(&output_path)).map_err(|error| error.to_string()));
    remove_temp_dir(&directory);
    outcome
}

const WINDOWS_CLIPBOARD_SCRIPT: &str = concat!(
    "Add-Type -AssemblyName System.Windows.Forms;",
    "Add-Type -AssemblyName System.Drawing;",
    "$image=[System.Windows.Forms.Clipboard]::GetImage();",
    "if ($null -eq $image) { exit 2 };",
    "$stream=New-Object System.IO.MemoryStream;",
    "$image.Save($stream,[System.Drawing.Imaging.ImageFormat]::Png);",
    "[Console]::Out.Write([Convert]::ToBase64String($stream.ToArray()));",
);

/// Decodes base64 as the reference's runtime does: both the standard and URL-safe
/// alphabets, anything else skipped, decoding stopped at the first `=`, and leftover bits
/// that do not fill a byte dropped.
pub fn decode_base64_lenient(text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(text.len() * 3 / 4);
    let mut accumulator: u32 = 0;
    let mut bits = 0;
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            _ => continue,
        };
        accumulator = (accumulator << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((accumulator >> bits) as u8);
            accumulator &= (1 << bits) - 1;
        }
    }
    bytes
}

fn read_windows_clipboard(run: RunBufferFn<'_>) -> Result<Vec<u8>, String> {
    let args = [
        "-NoProfile",
        "-NonInteractive",
        "-STA",
        "-Command",
        WINDOWS_CLIPBOARD_SCRIPT,
    ]
    .map(str::to_string);
    let encoded = run("powershell.exe", &args)?;
    Ok(decode_base64_lenient(js::trim(&String::from_utf8_lossy(
        &encoded,
    ))))
}

/// How [`read_clipboard_image`] reaches the clipboard.
#[derive(Default)]
pub struct ReadClipboardImageOptions<'a> {
    /// The platform whose bridges are used; the host's when absent.
    pub platform: Option<Platform>,
    /// The environment that says whether this is WSL; the host's when absent.
    pub env: Option<&'a Env>,
    /// Runs a bridge command; the real one when absent.
    pub run: Option<RunBufferFn<'a>>,
}

/// Reads a PNG image from the clipboard: PowerShell on Windows, `pngpaste` or AppleScript
/// on macOS (through a temporary file that is always removed), and on Linux `wl-paste` then
/// `xclip` (with PowerShell first under WSL). No image, a non-PNG image or one over 20 MiB
/// is an error.
pub fn read_clipboard_image(
    options: ReadClipboardImageOptions<'_>,
    host: &Host,
) -> Result<ClipboardImage, String> {
    let platform = options.platform.unwrap_or(host.platform);
    let env = options.env.unwrap_or(&host.env);
    let real = |file: &str, args: &[String]| run_buffer(file, args, host);
    let run: RunBufferFn<'_> = options.run.unwrap_or(&real);
    let owned = |parts: &[&str]| {
        parts
            .iter()
            .map(|part| (*part).to_string())
            .collect::<Vec<_>>()
    };
    let wl_paste = || run("wl-paste", &owned(&["--no-newline", "--type", "image/png"]));
    let xclip = || {
        run(
            "xclip",
            &owned(&["-selection", "clipboard", "-t", "image/png", "-o"]),
        )
    };

    let data = if platform.is_windows() {
        read_windows_clipboard(run)?
    } else if platform.is_macos() {
        read_mac_clipboard(run, host)?
    } else if env.is_truthy("WSL_DISTRO_NAME") || env.is_truthy("WSL_INTEROP") {
        let windows = || read_windows_clipboard(run);
        first_successful(&[&windows, &wl_paste, &xclip])?
    } else {
        first_successful(&[&wl_paste, &xclip])?
    };
    validate_png(data)
}
