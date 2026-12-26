//! `ubume browser install` against a loopback server: a whole installation, everything that
//! can go wrong on the way, and archives that try to leave their folder.

use std::fs;
use std::io::{Cursor, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use ubume_core::computer_use::capability::{
    CapabilityStatus, playwright_chromium_path, resolve_browser_capability,
};
use ubume_core::computer_use::install::{Ended, Install, install_chromium};
use ubume_core::http::{HttpClient, HttpError, Request, Response, SystemHttp};
use ubume_core::{CancelToken, Env, Host, Platform};
use ubume_testkit::{IsolatedEnv, LoopbackResponse, LoopbackServer};
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

const TITLE: &str = "Chrome for Testing 153.0.8010.12 (playwright chromium v1243)";

/// A sandbox whose browser folder is empty and whose download host is `download_host`.
struct Sandbox {
    env: IsolatedEnv,
    variables: Vec<(String, String)>,
}

impl Sandbox {
    fn new(download_host: &str) -> Sandbox {
        let env = IsolatedEnv::new();
        let registry = env.root().join("browsers").display().to_string();
        let mut sandbox = Sandbox {
            env,
            variables: Vec::new(),
        };
        sandbox.set("PLAYWRIGHT_BROWSERS_PATH", &registry);
        sandbox.set("PLAYWRIGHT_DOWNLOAD_HOST", download_host);
        sandbox
    }

    fn set(&mut self, name: &str, value: &str) {
        self.variables.retain(|(existing, _)| existing != name);
        self.variables.push((name.to_string(), value.to_string()));
    }

    fn host(&self) -> Host {
        let platform = Platform::current();
        let env = Env::from_pairs(
            platform,
            self.variables.iter().map(|(name, value)| (name, value)),
        );
        let home = self.env.home().display().to_string();
        let project = self.env.project().display().to_string();
        Host::new(platform, env, &home, &project)
    }

    fn registry(&self) -> PathBuf {
        self.env.root().join("browsers")
    }

    fn browser(&self) -> PathBuf {
        self.registry().join("chromium-1243")
    }

    /// The program's path inside `chromium-1243`, with `/`, as an archive names it.
    fn program_name(&self) -> String {
        let program = playwright_chromium_path(&self.host(), std::env::consts::ARCH)
            .expect("Chromium runs on the machine that tests");
        Path::new(&program)
            .strip_prefix(self.browser())
            .expect("the program is inside the browser's folder")
            .components()
            .map(|part| part.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/")
    }

    fn program(&self) -> PathBuf {
        self.browser().join(self.program_name())
    }

    /// A small Chromium: the program and a resource beside it.
    fn archive(&self) -> Vec<u8> {
        self.archive_with(&[])
    }

    fn archive_with(&self, more: &[Item]) -> Vec<u8> {
        let program = self.program_name();
        let folder = program.split('/').next().expect("a folder").to_string();
        let resource = format!("{folder}/resources/data.pak");
        let mut items = vec![
            Item::Program(&program, b"#!/bin/sh\nexit 0\n"),
            Item::File(&resource, b"resource"),
        ];
        items.extend_from_slice(more);
        zip(&items)
    }

    fn run_with(&self, http: &dyn HttpClient, cancel: &CancelToken, tty: bool) -> Run {
        let host = self.host();
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let ended = install_chromium(Install {
            host: &host,
            arch: std::env::consts::ARCH,
            http,
            cancel,
            stdout: &mut stdout,
            stderr: &mut stderr,
            stdout_is_tty: tty,
            stderr_columns: tty.then_some(80),
            lock_wait: Duration::from_millis(5),
        });
        Run {
            ended,
            stdout: String::from_utf8(stdout).expect("text"),
            stderr: String::from_utf8(stderr).expect("text"),
        }
    }

    fn run(&self) -> Run {
        self.run_with(&SystemHttp, &CancelToken::new(), false)
    }

    /// Nothing that looks installed, no half download and no lock left.
    fn assert_nothing_installed(&self) {
        assert!(!self.browser().exists(), "a browser folder was left");
        self.assert_tidy();
    }

    fn assert_tidy(&self) {
        let names = names(&self.registry());
        assert!(
            !names
                .iter()
                .any(|name| name == "__dirlock" || name.starts_with(".ubume-download-")),
            "left behind: {names:?}"
        );
    }
}

struct Run {
    ended: Ended,
    stdout: String,
    stderr: String,
}

fn names(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(folder)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

#[derive(Clone, Copy)]
enum Item<'a> {
    Folder(&'a str),
    File(&'a str, &'a [u8]),
    Program(&'a str, &'a [u8]),
    #[cfg(unix)]
    Link(&'a str, &'a str),
}

fn zip(items: &[Item]) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default();
    for item in items {
        match *item {
            Item::Folder(name) => writer.add_directory(name, options).expect("a folder"),
            Item::File(name, content) | Item::Program(name, content) => {
                let mode = if matches!(item, Item::Program(..)) {
                    0o755
                } else {
                    0o644
                };
                writer
                    .start_file(name, options.unix_permissions(mode))
                    .expect("a file");
                writer.write_all(content).expect("content");
            }
            #[cfg(unix)]
            Item::Link(name, target) => writer.add_symlink(name, target, options).expect("a link"),
        }
    }
    writer.finish().expect("an archive").into_inner()
}

/// The archive with every occurrence of `from` in its names replaced by `to`, of the same
/// length, for names the writer refuses to write.
fn renamed(mut archive: Vec<u8>, from: &str, to: &str) -> Vec<u8> {
    assert_eq!(from.len(), to.len());
    let mut at = 0;
    while at + from.len() <= archive.len() {
        if archive[at..].starts_with(from.as_bytes()) {
            archive[at..at + to.len()].copy_from_slice(to.as_bytes());
        }
        at += 1;
    }
    archive
}

fn serve(archive: Vec<u8>) -> LoopbackServer {
    LoopbackServer::start(move |_| LoopbackResponse::status(200).body(&archive))
}

/// A server whose address is known before the sandbox that needs it, so that the archive can
/// be made for that sandbox's host.
fn served(archive: impl FnOnce(&Sandbox) -> Vec<u8>) -> (Sandbox, LoopbackServer) {
    let probe = Sandbox::new("http://127.0.0.1:9");
    let server = serve(archive(&probe));
    let mut sandbox = probe;
    sandbox.set("PLAYWRIGHT_DOWNLOAD_HOST", server.url());
    (sandbox, server)
}

/// The same installation on every machine: Playwright's name for a Mac, which also makes it
/// warn that the host is not one it supports.
fn as_a_mac(sandbox: &mut Sandbox) -> &'static str {
    sandbox.set("PLAYWRIGHT_HOST_PLATFORM_OVERRIDE", "mac15-arm64");
    "BEWARE: your OS is not officially supported by Playwright; downloading fallback build for mac15-arm64.\n"
}

fn address(server: &LoopbackServer) -> String {
    format!(
        "{}/builds/cft/153.0.8010.12/mac-arm64/chrome-mac-arm64.zip",
        server.url()
    )
}

#[test]
fn a_whole_installation_is_one_playwright_sees_as_its_own() {
    let mut sandbox = Sandbox::new("http://127.0.0.1:9");
    let beware = as_a_mac(&mut sandbox);
    let archive = sandbox.archive_with(&[
        Item::Folder("chrome-mac-arm64/empty/"),
        Item::File("__MACOSX/ignored", b"x"),
    ]);
    let size = archive.len();
    let server = serve(archive);
    sandbox.set("PLAYWRIGHT_DOWNLOAD_HOST", server.url());
    sandbox.set("TERM", "xterm");

    let run = sandbox.run();
    assert_eq!(
        (run.ended, run.stderr.as_str()),
        (Ended::Installed, ""),
        "{}",
        run.stdout
    );
    let browser = sandbox.browser();
    let head = format!(
        "{beware}Downloading {TITLE}\u{1b}[2m from {}\u{1b}[22m\n",
        address(&server)
    );
    let tail = format!("{TITLE} downloaded to {}\n", browser.display());
    assert!(run.stdout.starts_with(&head), "{}", run.stdout);
    assert!(run.stdout.ends_with(&tail), "{}", run.stdout);
    let rows = &run.stdout[head.len()..run.stdout.len() - tail.len()];
    let last = rows.lines().last().expect("progress");
    assert!(last.ends_with("| 100% of 0 MiB"), "{last}");
    assert!(size < 50_000);

    assert!(sandbox.program().is_file());
    assert!(browser.join("chrome-mac-arm64/empty").is_dir());
    assert!(!browser.join("__MACOSX").exists());
    assert_eq!(
        fs::read(browser.join("INSTALLATION_COMPLETE")).expect("a marker"),
        b""
    );
    assert_eq!(
        browser.join("DEPENDENCIES_VALIDATED").is_file(),
        Platform::current() == Platform::Darwin
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(sandbox.program())
            .expect("metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o111, 0o111);
    }
    // Without the Playwright package a folder stands in for it, so that Playwright's own
    // command does not take the browser for one nobody uses.
    let links = names(&sandbox.registry().join(".links"));
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].len(), 40);
    let stand_in =
        fs::read_to_string(sandbox.registry().join(".links").join(&links[0])).expect("a link file");
    assert_eq!(Path::new(&stand_in), sandbox.registry().join(".ubume"));
    let listed = fs::read_to_string(Path::new(&stand_in).join("browsers.json")).expect("a list");
    assert!(listed.contains("\"revision\":\"1243\""), "{listed}");
    sandbox.assert_tidy();

    // Again: nothing is downloaded and nothing more is said.
    let again = sandbox.run();
    assert_eq!(again.ended, Ended::Installed);
    assert_eq!((again.stdout.as_str(), again.stderr.as_str()), (beware, ""));
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn a_terminal_gets_the_bar_on_standard_error() {
    let (mut sandbox, server) = served(Sandbox::archive);
    sandbox.set("TERM", "dumb");
    let run = sandbox.run_with(&SystemHttp, &CancelToken::new(), true);
    assert_eq!(run.ended, Ended::Installed, "{}", run.stdout);
    assert!(!run.stdout.contains('|'), "{}", run.stdout);
    assert!(!run.stdout.contains('\u{1b}'), "{}", run.stdout);
    assert!(
        run.stderr.starts_with("\u{1b}[1G0 MiB ["),
        "{:?}",
        run.stderr
    );
    assert!(
        run.stderr.ends_with("] 100% 0.0s\u{1b}[0K\n"),
        "{:?}",
        run.stderr
    );
    drop(server);
}

#[test]
fn the_log_level_and_the_progress_switch_silence_it() {
    let (mut sandbox, server) = served(Sandbox::archive);
    sandbox.set("npm_config_loglevel", "silent");
    sandbox.set("PLAYWRIGHT_DOWNLOAD_NO_PROGRESS", "1");
    let run = sandbox.run();
    assert_eq!(run.ended, Ended::Installed);
    assert_eq!((run.stdout.as_str(), run.stderr.as_str()), ("", ""));
    drop(server);
}

/// The five attempts and the two messages of a download that never works.
fn assert_five_failures(run: &Run, error: &str) {
    assert_eq!(run.ended, Ended::Failed, "{}", run.stdout);
    assert_eq!(run.stderr, format!("Error: {error}\n").repeat(5));
    assert_eq!(
        run.stdout.matches("Downloading ").count(),
        5,
        "{}",
        run.stdout
    );
    let end = format!(
        "Failed to install browsers\nError: Failed to download {TITLE}, caused by\nError: Download failure, code=1\n"
    );
    assert!(run.stdout.ends_with(&end), "{}", run.stdout);
}

#[test]
fn a_wrong_status_is_tried_five_times_and_nothing_is_installed() {
    let server = LoopbackServer::start(|_| LoopbackResponse::text(404, "no such build"));
    let mut sandbox = Sandbox::new(server.url());
    as_a_mac(&mut sandbox);
    let run = sandbox.run();
    let url = address(&server);
    assert_five_failures(
        &run,
        &format!("Download failed: server returned code 404 body 'no such build'. URL: {url}"),
    );
    assert_eq!(server.requests().len(), 5);
    sandbox.assert_nothing_installed();
}

#[test]
fn a_later_attempt_may_succeed() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&attempts);
    let probe = Sandbox::new("http://127.0.0.1:9");
    let archive = probe.archive();
    let server = LoopbackServer::start(move |_| {
        if seen.fetch_add(1, Ordering::SeqCst) < 2 {
            LoopbackResponse::status(503)
        } else {
            LoopbackResponse::status(200).body(&archive)
        }
    });
    let mut sandbox = probe;
    sandbox.set("PLAYWRIGHT_DOWNLOAD_HOST", server.url());
    let run = sandbox.run();
    assert_eq!(run.ended, Ended::Installed, "{}", run.stdout);
    assert_eq!(run.stderr.matches("returned code 503").count(), 2);
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
    assert!(sandbox.program().is_file());
}

/// A server that promises more than it sends.
fn short_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
    let url = format!("http://{}", listener.local_addr().expect("an address"));
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut buffer = [0u8; 4096];
            let _ = stream.read(&mut buffer);
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 1000\r\n\r\nshort",
            );
        }
    });
    url
}

#[test]
fn a_short_body_is_an_error() {
    let server = short_server();
    let mut sandbox = Sandbox::new(&server);
    as_a_mac(&mut sandbox);
    let run = sandbox.run();
    assert_five_failures(
        &run,
        &format!(
            "Download failed: server closed connection. URL: {server}/builds/cft/153.0.8010.12/mac-arm64/chrome-mac-arm64.zip"
        ),
    );
    sandbox.assert_nothing_installed();
}

#[test]
fn a_server_that_falls_silent_is_given_up_on() {
    let server = LoopbackServer::start(|_| {
        LoopbackResponse::stream("application/zip", ["PK"], Duration::ZERO).then_stall()
    });
    let mut sandbox = Sandbox::new(server.url());
    as_a_mac(&mut sandbox);
    sandbox.set("PLAYWRIGHT_DOWNLOAD_CONNECTION_TIMEOUT", "100");
    let run = sandbox.run();
    let url = address(&server);
    assert_five_failures(&run, &format!("Request to {url} timed out after 100ms"));
    sandbox.assert_nothing_installed();
}

#[test]
fn a_slow_server_that_keeps_sending_is_not_given_up_on() {
    let probe = Sandbox::new("http://127.0.0.1:9");
    let archive = probe.archive();
    let server = LoopbackServer::start(move |_| {
        let pieces = archive.chunks(archive.len() / 8 + 1).map(<[u8]>::to_vec);
        LoopbackResponse::stream("application/zip", pieces, Duration::from_millis(400))
    });
    let mut sandbox = probe;
    sandbox.set("PLAYWRIGHT_DOWNLOAD_HOST", server.url());
    sandbox.set("PLAYWRIGHT_DOWNLOAD_CONNECTION_TIMEOUT", "2200");
    let started = Instant::now();
    let run = sandbox.run();
    assert_eq!(run.ended, Ended::Installed, "{}{}", run.stdout, run.stderr);
    assert!(started.elapsed() > Duration::from_millis(2200));
}

#[test]
fn cancelling_in_the_middle_leaves_nothing() {
    let server = LoopbackServer::start(|_| {
        LoopbackResponse::stream("application/zip", ["PK"], Duration::ZERO).then_stall()
    });
    let sandbox = Sandbox::new(server.url());
    let cancel = CancelToken::new();
    let run = thread::scope(|scope| {
        let running = scope.spawn(|| sandbox.run_with(&SystemHttp, &cancel, false));
        let deadline = Instant::now() + Duration::from_secs(20);
        while server.requests().is_empty() {
            assert!(Instant::now() < deadline, "no request came");
            thread::sleep(Duration::from_millis(5));
        }
        cancel.cancel();
        running.join().expect("the installation ends")
    });
    assert_eq!(run.ended, Ended::Cancelled);
    assert_eq!(run.stderr, "");
    assert!(!run.stdout.contains("Failed"), "{}", run.stdout);
    assert_eq!(server.requests().len(), 1);
    sandbox.assert_nothing_installed();
}

#[test]
fn two_installations_at_once_download_once() {
    let probe = Sandbox::new("http://127.0.0.1:9");
    let archive = probe.archive();
    let server = LoopbackServer::start(move |_| {
        let pieces = archive.chunks(archive.len() / 4 + 1).map(<[u8]>::to_vec);
        LoopbackResponse::stream("application/zip", pieces, Duration::from_millis(50))
    });
    let mut sandbox = probe;
    sandbox.set("PLAYWRIGHT_DOWNLOAD_HOST", server.url());
    let runs = thread::scope(|scope| {
        let both = [(); 2].map(|()| scope.spawn(|| sandbox.run()));
        both.map(|run| run.join().expect("the installation ends"))
    });
    for run in &runs {
        assert_eq!(run.ended, Ended::Installed, "{}{}", run.stdout, run.stderr);
    }
    assert_eq!(server.requests().len(), 1);
    assert!(sandbox.program().is_file());
    sandbox.assert_tidy();
}

#[test]
fn other_browsers_stay_and_an_incomplete_one_is_replaced() {
    let (sandbox, server) = served(Sandbox::archive);
    let registry = sandbox.registry();
    for folder in ["chromium-1000", "ffmpeg-1011", "chromium-1243/half"] {
        fs::create_dir_all(registry.join(folder)).expect("a folder");
    }
    // What a killed run of this command left.
    fs::create_dir_all(registry.join(".ubume-download-1-2/tree")).expect("a folder");
    let run = sandbox.run();
    assert_eq!(run.ended, Ended::Installed, "{}", run.stdout);
    assert!(sandbox.program().is_file());
    assert!(!sandbox.browser().join("half").exists());
    assert!(registry.join("chromium-1000").is_dir());
    assert!(registry.join("ffmpeg-1011").is_dir());
    sandbox.assert_tidy();
    drop(server);
}

#[test]
fn a_complete_installation_by_playwright_is_left_alone() {
    let sandbox = Sandbox::new("http://127.0.0.1:9");
    fs::create_dir_all(sandbox.browser()).expect("a folder");
    fs::write(sandbox.browser().join("INSTALLATION_COMPLETE"), "").expect("a marker");
    let none = |_: Request, _: &CancelToken| -> Result<Response, HttpError> {
        panic!("nothing is to be downloaded")
    };
    let run = sandbox.run_with(&none, &CancelToken::new(), false);
    assert_eq!(run.ended, Ended::Installed);
    assert_eq!(run.stderr, "");
    assert!(!run.stdout.contains("Downloading"), "{}", run.stdout);
}

#[test]
fn a_lock_held_by_another_installer_is_reported_after_twenty_retries() {
    let mut sandbox = Sandbox::new("http://127.0.0.1:9");
    fs::create_dir_all(sandbox.registry().join("__dirlock")).expect("a lock");
    sandbox.set("TERM", "dumb");
    // The waits add up to far less than the ten seconds after which a lock counts as left.
    let run = {
        let host = sandbox.host();
        let mut stdout = Vec::new();
        let ended = install_chromium(Install {
            host: &host,
            arch: std::env::consts::ARCH,
            http: &SystemHttp,
            cancel: &CancelToken::new(),
            stdout: &mut stdout,
            stderr: &mut Vec::new(),
            stdout_is_tty: false,
            stderr_columns: None,
            lock_wait: Duration::from_micros(100),
        });
        (ended, String::from_utf8(stdout).expect("text"))
    };
    assert_eq!(run.0, Ended::Failed);
    let lock = sandbox.registry().join("__dirlock").display().to_string();
    assert!(
        run.1
            .starts_with("Failed to install browsers\nError: \n\u{2554}"),
        "{}",
        run.1
    );
    assert!(
        run.1.contains("An active lockfile is found at:"),
        "{}",
        run.1
    );
    assert!(run.1.contains(&lock), "{}", run.1);
    assert!(
        sandbox.registry().join("__dirlock").is_dir(),
        "another's lock stays"
    );
}

#[cfg(unix)]
#[test]
fn a_lock_nobody_has_touched_for_ten_seconds_is_taken_over() {
    let (sandbox, server) = served(Sandbox::archive);
    let lock = sandbox.registry().join("__dirlock");
    fs::create_dir_all(&lock).expect("a lock");
    fs::File::open(&lock)
        .expect("the folder opens")
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(11))
        .expect("its time is set");
    let run = sandbox.run();
    assert_eq!(run.ended, Ended::Installed, "{}", run.stdout);
    sandbox.assert_tidy();
    drop(server);
}

#[test]
fn a_browser_folder_that_cannot_be_made_is_an_error() {
    let mut sandbox = Sandbox::new("http://127.0.0.1:9");
    let file = sandbox.env.root().join("file");
    fs::write(&file, "").expect("a file");
    sandbox.set(
        "PLAYWRIGHT_BROWSERS_PATH",
        &file.join("browsers").display().to_string(),
    );
    let run = sandbox.run();
    assert_eq!(run.ended, Ended::Failed);
    assert!(
        run.stdout
            .starts_with("Failed to install browsers\nError: ")
            && run.stdout.contains("mkdir"),
        "{}",
        run.stdout
    );
}

#[cfg(unix)]
#[test]
fn a_folder_that_cannot_be_written_is_an_error() {
    use std::os::unix::fs::PermissionsExt;
    let sandbox = Sandbox::new("http://127.0.0.1:9");
    let registry = sandbox.registry();
    fs::create_dir_all(&registry).expect("a folder");
    fs::set_permissions(&registry, fs::Permissions::from_mode(0o500)).expect("read only");
    let probe = fs::write(registry.join("probe"), "");
    let run = sandbox.run();
    fs::set_permissions(&registry, fs::Permissions::from_mode(0o700)).expect("writable again");
    if probe.is_ok() {
        ubume_testkit::skip("this user writes into read-only folders");
        return;
    }
    assert_eq!(run.ended, Ended::Failed);
    assert!(run.stdout.contains("ermission denied"), "{}", run.stdout);
    sandbox.assert_nothing_installed();
}

/// Installs an archive that must be refused and returns why, after checking that nothing was
/// installed and nothing was written outside.
fn refused(make: impl FnOnce(&Sandbox) -> Vec<u8>) -> String {
    let (sandbox, server) = served(make);
    let run = sandbox.run();
    assert_eq!(run.ended, Ended::Failed, "{}", run.stdout);
    assert_eq!(server.requests().len(), 5);
    sandbox.assert_nothing_installed();
    for folder in [sandbox.env.root().to_path_buf(), sandbox.registry()] {
        assert!(!folder.join("escaped").exists(), "written outside");
    }
    run.stderr.lines().next().expect("a reason").to_string()
}

fn refused_entry(item: Item) -> String {
    refused(|sandbox| sandbox.archive_with(&[item]))
}

#[test]
fn a_name_that_climbs_out_is_refused() {
    let why = refused_entry(Item::File("a/../../../escaped", b"x"));
    assert!(
        why.starts_with("Error: Refusing the archive entry"),
        "{why}"
    );
}

#[test]
fn an_absolute_name_is_refused() {
    let why = refused(|sandbox| {
        renamed(
            sandbox.archive_with(&[Item::File("Xescaped", b"x")]),
            "Xescaped",
            "/escaped",
        )
    });
    assert!(why.contains("\"/escaped\""), "{why}");
}

#[test]
fn a_drive_letter_is_refused() {
    let why = refused_entry(Item::File("C:/escaped", b"x"));
    assert!(why.contains("\"C:/escaped\""), "{why}");
}

#[test]
fn a_backslash_is_refused() {
    let why = refused(|sandbox| {
        renamed(
            sandbox.archive_with(&[Item::File("a|escaped", b"x")]),
            "a|escaped",
            "a\\escaped",
        )
    });
    assert!(
        why.starts_with("Error: Refusing the archive entry"),
        "{why}"
    );
}

#[test]
fn an_entry_twice_is_refused() {
    let why = refused(|sandbox| {
        let archive =
            sandbox.archive_with(&[Item::File("twice-a", b"1"), Item::File("twice-b", b"2")]);
        renamed(archive, "twice-b", "twice-a")
    });
    assert_eq!(why, "Error: Refusing an archive that has an entry twice");
}

#[cfg(target_os = "macos")]
#[test]
fn two_names_the_disk_takes_for_one_are_refused() {
    let why = refused(|sandbox| {
        sandbox.archive_with(&[Item::File("same", b"1"), Item::File("SAME", b"2")])
    });
    assert!(why.ends_with("which is there twice"), "{why}");
}

#[cfg(unix)]
#[test]
fn a_link_to_an_absolute_path_is_refused() {
    let why = refused_entry(Item::Link("link", "/etc"));
    assert_eq!(why, "Error: Refusing the archive link \"link\"");
}

#[cfg(unix)]
#[test]
fn a_link_that_leads_outside_is_refused() {
    let why = refused_entry(Item::Link("folder/link", "../../escaped"));
    assert!(why.ends_with("which leads outside"), "{why}");
}

#[cfg(unix)]
#[test]
fn a_link_that_leads_outside_through_another_link_is_refused() {
    let why = refused(|sandbox| {
        sandbox.archive_with(&[
            Item::Link("deep/er/up", "../.."),
            Item::Link("out", "deep/er/up/.."),
        ])
    });
    assert_eq!(
        why,
        "Error: Refusing the archive link \"out\", which leads outside"
    );
}

#[cfg(unix)]
#[test]
fn an_entry_that_goes_through_a_link_is_refused() {
    let why = refused(|sandbox| {
        sandbox.archive_with(&[Item::Link("link", "."), Item::File("link/inside", b"x")])
    });
    assert!(why.ends_with("which goes through a link"), "{why}");
}

#[test]
fn too_many_entries_are_refused() {
    let why = refused(|_| {
        let names: Vec<String> = (0..20_001).map(|index| format!("e{index}")).collect();
        let items: Vec<Item> = names.iter().map(|name| Item::File(name, b"")).collect();
        zip(&items)
    });
    assert_eq!(why, "Error: Refusing an archive of more than 20000 entries");
}

#[test]
fn too_large_a_total_is_refused() {
    let why = refused(|sandbox| {
        let mut archive = sandbox.archive_with(&[]);
        // Declare in the central directory that each file unpacks to almost 4 GB.
        for at in 0..archive.len() - 4 {
            if archive[at..].starts_with(b"PK\x01\x02") {
                archive[at + 24..at + 28].copy_from_slice(&0xf000_0000u32.to_le_bytes());
            }
        }
        archive
    });
    assert_eq!(why, "Error: Refusing an archive of more than 4 GB");
}

#[test]
fn an_archive_without_the_program_is_not_an_installation() {
    let why = refused(|_| zip(&[Item::File("readme", b"x")]));
    assert!(why.contains("no such file or directory, chmod"), "{why}");
}

#[test]
fn something_that_is_no_archive_is_refused() {
    let why = refused(|_| b"<html>sign in</html>".to_vec());
    assert!(
        why.starts_with("Error: The archive cannot be read: "),
        "{why}"
    );
}

/// Links that stay inside are made: macOS needs them inside the app.
#[cfg(unix)]
#[test]
fn links_that_stay_inside_are_made() {
    let (sandbox, server) = served(|sandbox| {
        sandbox.archive_with(&[
            Item::File("f.framework/Versions/1.0/lib", b"code"),
            Item::Link("f.framework/lib", "Versions/Current/lib"),
            Item::Link("f.framework/Versions/Current", "1.0"),
        ])
    });
    let run = sandbox.run();
    assert_eq!(run.ended, Ended::Installed, "{}{}", run.stdout, run.stderr);
    let framework = sandbox.browser().join("f.framework");
    assert_eq!(fs::read(framework.join("lib")).expect("followed"), b"code");
    assert_eq!(
        fs::read_link(framework.join("Versions/Current")).expect("a link"),
        Path::new("1.0")
    );
    drop(server);
}

#[test]
fn a_redirect_is_followed_and_never_away_from_https_by_default() {
    let probe = Sandbox::new("http://127.0.0.1:9");
    let archive = probe.archive();
    let server = LoopbackServer::start(move |request| {
        if request.path == "/elsewhere" {
            LoopbackResponse::status(200).body(&archive)
        } else {
            LoopbackResponse::status(302).header("location", "/elsewhere")
        }
    });
    let mut sandbox = probe;
    sandbox.set("PLAYWRIGHT_DOWNLOAD_HOST", server.url());
    assert_eq!(sandbox.run().ended, Ended::Installed);

    // Playwright's own host, answered by a fake: nothing goes on the network.
    let mut sandbox = Sandbox::new("");
    as_a_mac(&mut sandbox);
    let asked = AtomicUsize::new(0);
    let downgrade = |request: Request, _: &CancelToken| -> Result<Response, HttpError> {
        assert!(
            request.url.starts_with("https://cdn.playwright.dev/"),
            "{}",
            request.url
        );
        asked.fetch_add(1, Ordering::SeqCst);
        Ok(Response::new(302).with_header("location", "http://elsewhere.invalid/a.zip"))
    };
    let run = sandbox.run_with(&downgrade, &CancelToken::new(), false);
    assert_five_failures(
        &run,
        "Refusing to download without HTTPS from http://elsewhere.invalid/a.zip",
    );
    assert_eq!(asked.load(Ordering::SeqCst), 5);
    sandbox.assert_nothing_installed();
}

#[test]
fn a_host_playwright_has_no_chromium_for_is_an_error() {
    let mut sandbox = Sandbox::new("http://127.0.0.1:9");
    sandbox.set("PLAYWRIGHT_HOST_PLATFORM_OVERRIDE", "ubuntu20.04-x64");
    let run = sandbox.run();
    assert_eq!(run.ended, Ended::Failed);
    assert_eq!(
        run.stdout,
        "Failed to install browsers\nError: ERROR: Playwright does not support chromium on ubuntu20.04-x64\n"
    );
}

/// Playwright would keep its browsers inside its own package, and Ubume has none.
#[test]
fn browsers_path_zero_means_the_usual_folder() {
    let (mut sandbox, server) = served(Sandbox::archive);
    let cache = sandbox.env.root().join("cache");
    sandbox.set("PLAYWRIGHT_BROWSERS_PATH", "0");
    for name in ["XDG_CACHE_HOME", "LOCALAPPDATA"] {
        sandbox.set(name, &cache.display().to_string());
    }
    let run = sandbox.run();
    assert_eq!(run.ended, Ended::Installed, "{}{}", run.stdout, run.stderr);
    let host = sandbox.host();
    let found = playwright_chromium_path(&host, std::env::consts::ARCH).expect("a program");
    assert!(Path::new(&found).is_file(), "{found}");
    let usual = if cfg!(target_os = "macos") {
        Path::new(&host.home).join("Library/Caches/ms-playwright")
    } else {
        cache.join("ms-playwright")
    };
    assert!(Path::new(&found).starts_with(usual), "{found}");
    drop(server);
}

#[test]
fn the_installed_browser_is_found_without_node_or_the_package() {
    let (sandbox, server) = served(Sandbox::archive);
    let host = sandbox.host();
    let find = || resolve_browser_capability(&host.env, &host);
    assert_eq!(find().status, CapabilityStatus::Unavailable);
    assert_eq!(
        find().reason,
        "Chromium executable missing. Run ubume browser install, or set UBUME_BROWSER_EXECUTABLE_PATH."
    );
    assert_eq!(sandbox.run().ended, Ended::Installed);
    let found = find();
    assert_eq!(found.status, CapabilityStatus::Available);
    assert_eq!(
        found.executable_path.map(PathBuf::from),
        Some(sandbox.program())
    );
    drop(server);
}

/// With the reference: its Playwright names the installed file, agrees on the folder and the
/// address, and lists the browser as installed.
#[test]
fn the_references_playwright_sees_the_installation() {
    let Some(reference) = ubume_testkit::oracle_dir() else {
        return;
    };
    let (sandbox, server) = served(Sandbox::archive);
    assert_eq!(sandbox.run().ended, Ended::Installed);
    let host = sandbox.host();
    let playwright = |args: &[&str]| {
        let output = std::process::Command::new("node")
            .args(args)
            .current_dir(&reference)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .envs(host.env.iter())
            .env("HOME", sandbox.env.home())
            .output()
            .expect("node is on the search path");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("text")
    };
    let named = playwright(&[
        "-e",
        "process.stdout.write(require('playwright').chromium.executablePath())",
    ]);
    assert_eq!(PathBuf::from(&named), sandbox.program());

    let cli = "node_modules/playwright/cli.js";
    let plan = playwright(&[cli, "install", "--dry-run", "chromium"]);
    let chromium: Vec<&str> = plan
        .split("\n\n")
        .next()
        .expect("a block")
        .lines()
        .collect();
    let url = server.requests()[0].path.clone();
    assert_eq!(
        chromium,
        [
            TITLE.to_string(),
            format!("  Install location:    {}", sandbox.browser().display()),
            format!("  Download url:        {}{url}", server.url()),
        ]
    );

    let listed = playwright(&[cli, "install", "--list"]);
    assert!(
        listed.contains(&sandbox.browser().display().to_string()),
        "{listed}"
    );
}
