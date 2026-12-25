//! The `ubume browser install` command as a person runs it: in a pipe, on a terminal and
//! stopped with Ctrl+C, with no Node on the search path and a loopback download host.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use ubume_testkit::{IsolatedEnv, LoopbackResponse, LoopbackServer, PtySession};

const BIN: &str = env!("CARGO_BIN_EXE_ubume");
const PROGRAM: &str =
    "chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing";
const TITLE: &str = "Chrome for Testing 153.0.8010.12 (playwright chromium v1243)";

fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(u32::MAX, |crc, byte| {
        (0..8).fold(crc ^ u32::from(*byte), |crc, _| {
            (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg())
        })
    })
}

/// An uncompressed archive of one file.
fn archive(name: &str, content: &[u8]) -> Vec<u8> {
    let size = content.len() as u32;
    // Version, flags, method, time, date, checksum, both sizes, name length, extra length.
    let mut header = Vec::new();
    for short in [20u16, 0, 0, 0, 0x21] {
        header.extend(short.to_le_bytes());
    }
    for long in [crc32(content), size, size] {
        header.extend(long.to_le_bytes());
    }
    header.extend((name.len() as u16).to_le_bytes());
    header.extend(0u16.to_le_bytes());

    let mut zip = b"PK\x03\x04".to_vec();
    zip.extend(&header);
    zip.extend(name.as_bytes());
    zip.extend(content);
    let directory = zip.len() as u32;
    zip.extend(b"PK\x01\x02");
    zip.extend(20u16.to_le_bytes());
    zip.extend(&header);
    // Comment length, disk, both attributes and the offset of the file.
    zip.extend([0; 14]);
    zip.extend(name.as_bytes());
    let length = zip.len() as u32 - directory;
    zip.extend(b"PK\x05\x06\0\0\0\0\x01\0\x01\0");
    zip.extend(length.to_le_bytes());
    zip.extend(directory.to_le_bytes());
    zip.extend(0u16.to_le_bytes());
    zip
}

fn sandbox(server: &LoopbackServer) -> (IsolatedEnv, PathBuf) {
    let mut env = IsolatedEnv::new();
    let registry = env.root().join("browsers");
    env.set("PLAYWRIGHT_BROWSERS_PATH", &registry.display().to_string());
    env.set("PLAYWRIGHT_DOWNLOAD_HOST", server.url());
    env.set("PLAYWRIGHT_HOST_PLATFORM_OVERRIDE", "mac15-arm64");
    env.set("TERM", "dumb");
    // Nothing to run: neither Node nor anything else.
    env.set("PATH", &env.root().join("nothing").display().to_string());
    (env, registry)
}

fn server() -> LoopbackServer {
    let zip = archive(PROGRAM, b"not really a browser");
    LoopbackServer::start(move |_| LoopbackResponse::status(200).body(&zip))
}

fn run(env: &IsolatedEnv) -> (i32, String, String) {
    let output = Command::new(BIN)
        .args(["browser", "install"])
        .env_clear()
        .envs(env.vars())
        .current_dir(env.project())
        .output()
        .expect("binary runs");
    (
        output.status.code().expect("an exit code"),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn installed(registry: &Path) -> bool {
    registry
        .join("chromium-1243/INSTALLATION_COMPLETE")
        .is_file()
        && registry.join("chromium-1243").join(PROGRAM).is_file()
}

#[test]
fn in_a_pipe_it_prints_playwrights_lines_and_starts_no_node() {
    let server = server();
    let (env, registry) = sandbox(&server);
    let url = format!(
        "{}/builds/cft/153.0.8010.12/mac-arm64/chrome-mac-arm64.zip",
        server.url()
    );
    let (code, stdout, stderr) = run(&env);
    assert_eq!((code, stderr.as_str()), (0, ""), "{stdout}");
    let target = registry.join("chromium-1243");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        lines[..2],
        [
            "BEWARE: your OS is not officially supported by Playwright; downloading fallback build for mac15-arm64.",
            format!("Downloading {TITLE} from {url}").as_str(),
        ]
    );
    assert!(
        lines[lines.len() - 2].ends_with("| 100% of 0 MiB"),
        "{stdout}"
    );
    assert_eq!(
        lines[lines.len() - 1],
        format!("{TITLE} downloaded to {}", target.display())
    );
    assert!(installed(&registry));
}

#[test]
fn a_download_that_fails_ends_with_1() {
    let server = LoopbackServer::start(|_| LoopbackResponse::status(500));
    let (env, registry) = sandbox(&server);
    let (code, stdout, stderr) = run(&env);
    assert_eq!(code, 1);
    assert_eq!(stderr.matches("returned code 500").count(), 5, "{stderr}");
    assert!(
        stdout.ends_with("Error: Download failure, code=1\n"),
        "{stdout}"
    );
    assert!(!registry.join("chromium-1243").exists());
}

fn on_a_terminal(env: &IsolatedEnv) -> PtySession {
    PtySession::spawn_in(
        Path::new(BIN),
        &["browser", "install"],
        &env.vars(),
        Some(&env.project()),
        200,
        40,
    )
}

#[test]
fn on_a_terminal_it_draws_the_bar() {
    let server = server();
    let (env, registry) = sandbox(&server);
    let mut terminal = on_a_terminal(&env);
    assert_eq!(terminal.wait_exit(Duration::from_secs(60)), 0);
    let written = String::from_utf8_lossy(&terminal.take_output()).into_owned();
    assert!(
        written.contains("0 MiB [====================] 100% 0.0s"),
        "{written:?}"
    );
    assert!(!written.contains('|'), "{written:?}");
    assert!(installed(&registry));
}

#[test]
fn ctrl_c_ends_it_with_130_and_leaves_nothing_half_done() {
    let server = LoopbackServer::start(|_| {
        LoopbackResponse::stream("application/zip", ["PK"], Duration::ZERO).then_stall()
    });
    let (env, registry) = sandbox(&server);
    let mut terminal = on_a_terminal(&env);
    let deadline = Instant::now() + Duration::from_secs(60);
    while server.requests().is_empty() {
        assert!(Instant::now() < deadline, "no request came");
        terminal.settle(Duration::from_millis(20));
    }
    terminal.send(b"\x03");
    assert_eq!(terminal.wait_exit(Duration::from_secs(30)), 130);
    let left: Vec<String> = std::fs::read_dir(&registry)
        .expect("the browser folder")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        left.iter().all(|name| name == ".links" || name == ".ubume"),
        "{left:?}"
    );
}
