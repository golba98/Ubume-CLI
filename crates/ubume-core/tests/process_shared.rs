//! Replays the clipboard, GitHub diagnostics and editor-command helpers against the
//! reference (`parity/core/process_shared.ts`). Clipboard commands are fakes; the macOS
//! image bridge goes through a real temporary folder, checked to be removed afterwards.

use std::collections::BTreeMap;
use std::sync::Mutex;

use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use ubume_core::shared::clipboard::{
    ClipboardCopyResult, CopyToClipboardOptions, MAX_OSC52_TEXT_BYTES, ReadClipboardImageOptions,
    build_osc52_sequence, copy_to_clipboard, read_clipboard_image,
};
use ubume_core::shared::github_diagnostics::{
    DiagnosticResult, DiagnosticStatus, RepoIdentity, RepoProvider, classify_diagnostics,
    parse_repo_identity,
};
use ubume_core::terminal::external_editor::editor_command;
use ubume_core::{Env, Host, Platform};
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
struct Osc52 {
    text: String,
    tmux: bool,
    sequence: String,
}

#[derive(Deserialize)]
struct Copy {
    platform: String,
    env: BTreeMap<String, String>,
    succeeds: Vec<String>,
    terminal: bool,
    size: String,
    text: Option<String>,
    result: Value,
    calls: Vec<Value>,
    writes: Vec<String>,
}

#[derive(Deserialize)]
struct Answer {
    fail: bool,
    bytes: Vec<u8>,
    text: Option<String>,
}

#[derive(Deserialize)]
struct Read {
    platform: String,
    env: BTreeMap<String, String>,
    answers: BTreeMap<String, Answer>,
    calls: Vec<Value>,
    result: Value,
    cleaned: bool,
}

#[derive(Deserialize)]
struct Identity {
    url: Option<String>,
    identity: Option<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct State {
    path: String,
    status: String,
    evidence: String,
    blocker: Option<String>,
    recommended_use: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repo {
    owner: String,
    repo: String,
    provider: String,
    remote_url: String,
}

#[derive(Deserialize)]
struct Editor {
    value: String,
    result: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    max_osc52: usize,
    osc52: Vec<Osc52>,
    copies: Vec<Copy>,
    reads: Vec<Read>,
    identities: Vec<Identity>,
    states: Vec<State>,
    repos: Vec<Option<Repo>>,
    flows: Vec<(usize, usize, usize, usize, usize, String)>,
    editors: Vec<Editor>,
}

fn platform(id: &str) -> Platform {
    match id {
        "win32" => Platform::Win32,
        "darwin" => Platform::Darwin,
        "linux" => Platform::Linux,
        _ => Platform::Other,
    }
}

fn copy_result(result: &ClipboardCopyResult) -> Value {
    match result {
        ClipboardCopyResult::Copied(method) => json!({ "ok": true, "method": method.id() }),
        ClipboardCopyResult::Failed(reason) => json!({ "ok": false, "reason": reason }),
    }
}

#[test]
fn shared_helpers_match_the_reference() {
    let golden: Golden = load_golden("core", "process_shared.json");
    let mut report = Report::default();
    report.check(
        || "osc52 limit".to_string(),
        MAX_OSC52_TEXT_BYTES,
        golden.max_osc52,
    );

    for case in &golden.osc52 {
        report.check(
            || format!("osc52 {:?} {}", case.text, case.tmux),
            build_osc52_sequence(&case.text, case.tmux),
            case.sequence.clone(),
        );
    }

    let base = Host::new(
        Platform::Linux,
        Env::new(Platform::Linux),
        "/home/u",
        "/work",
    );
    for case in &golden.copies {
        let text = match case.size.as_str() {
            "small" => case.text.clone().expect("small text"),
            "limit" => "a".repeat(MAX_OSC52_TEXT_BYTES),
            _ => "é".repeat(MAX_OSC52_TEXT_BYTES / 2 + 1),
        };
        let env = Env::from_pairs(Platform::Linux, &case.env);
        let calls = Mutex::new(Vec::new());
        let spawn = |command: &str, args: &[&str], input: &str| {
            calls
                .lock()
                .unwrap()
                .push(json!({ "cmd": command, "args": args, "same": input == text }));
            case.succeeds.iter().any(|tool| tool == command)
        };
        let mut writes = Vec::new();
        let mut write = |sequence: &str| writes.push(sequence.to_string());
        let result = copy_to_clipboard(
            &text,
            CopyToClipboardOptions {
                platform: Some(platform(&case.platform)),
                env: Some(&env),
                spawn_text: Some(&spawn),
                write_terminal: if case.terminal {
                    Some(&mut write)
                } else {
                    None
                },
            },
            &base,
        );
        let shown: Vec<String> = if case.size == "small" {
            writes
        } else {
            writes
                .iter()
                .map(|write| format!("<{}>", ubume_text::js::utf16_len(write)))
                .collect()
        };
        report.check(
            || format!("copy on {} with {:?}", case.platform, case.env),
            (copy_result(&result), calls.into_inner().unwrap(), shown),
            (case.result.clone(), case.calls.clone(), case.writes.clone()),
        );
    }

    let temp = tempfile::tempdir().unwrap();
    let tmp = temp.path().join("tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    // The folder as the code under test spells it: joined, so doubled separators collapse.
    let tmp_text = ubume_core::path::Flavor::Posix.join(&[&tmp.to_string_lossy()]);
    let random_name = Regex::new("ubume-clipboard-[A-Za-z0-9]{6}").unwrap();
    for case in &golden.reads {
        let platform = platform(&case.platform);
        let mut env_pairs = case.env.clone();
        env_pairs.insert("TMPDIR".to_string(), tmp_text.clone());
        let host = Host::new(
            platform,
            Env::from_pairs(platform, &env_pairs),
            "/home/u",
            "/work",
        );
        let env = Env::from_pairs(platform, &case.env);
        let calls = Mutex::new(Vec::new());
        let directory = Mutex::new(None::<String>);
        let run = |file: &str, args: &[String]| -> Result<Vec<u8>, String> {
            let shown: Vec<String> = args
                .iter()
                .map(|arg| {
                    random_name
                        .replace(&arg.replace(&tmp_text, "<tmp>"), "ubume-clipboard-XXXXXX")
                        .into_owned()
                })
                .collect();
            calls
                .lock()
                .unwrap()
                .push(json!({ "file": file, "args": shown }));
            let answer = &case.answers[file];
            if answer.fail {
                return Err(format!("{file} failed"));
            }
            if file == "osascript" {
                let pattern = Regex::new(r#"POSIX file "(.*)" with write permission"#).unwrap();
                let path = pattern.captures(&args[3]).unwrap()[1].to_string();
                *directory.lock().unwrap() = Some(path[..path.rfind('/').unwrap()].to_string());
                std::fs::write(&path, &answer.bytes).unwrap();
                return Ok(Vec::new());
            }
            Ok(answer
                .text
                .as_ref()
                .map_or_else(|| answer.bytes.clone(), |text| text.as_bytes().to_vec()))
        };
        let result = match read_clipboard_image(
            ReadClipboardImageOptions {
                platform: Some(platform),
                env: Some(&env),
                run: Some(&run),
            },
            &host,
        ) {
            Ok(image) => json!({ "ok": { "data": image.data, "mediaType": image.media_type } }),
            Err(message) => json!({ "error": message }),
        };
        let cleaned = directory
            .lock()
            .unwrap()
            .as_ref()
            .is_none_or(|directory| !std::path::Path::new(directory).exists());
        report.check(
            || format!("read on {} with {:?}", case.platform, case.env),
            (result, calls.into_inner().unwrap(), cleaned),
            (case.result.clone(), case.calls.clone(), case.cleaned),
        );
    }

    for case in &golden.identities {
        let got = parse_repo_identity(case.url.as_deref())
            .map(|identity| serde_json::to_value(identity).expect("an identity serializes"));
        report.check(
            || format!("identity {:?}", case.url),
            got,
            case.identity.clone(),
        );
    }

    let states: Vec<DiagnosticResult> = golden
        .states
        .iter()
        .map(|state| DiagnosticResult {
            path: state.path.clone(),
            status: DiagnosticStatus::from_id(&state.status).expect("a status"),
            evidence: state.evidence.clone(),
            blocker: state.blocker.clone(),
            recommended_use: state.recommended_use,
        })
        .collect();
    let repos: Vec<Option<RepoIdentity>> = golden
        .repos
        .iter()
        .map(|repo| {
            repo.as_ref().map(|repo| RepoIdentity {
                owner: repo.owner.clone(),
                repo: repo.repo.clone(),
                provider: RepoProvider::from_id(&repo.provider).expect("a provider"),
                remote_url: repo.remote_url.clone(),
            })
        })
        .collect();
    for (repo, a, b, c, d, flow) in &golden.flows {
        report.check(
            || format!("flow {repo} {a} {b} {c} {d}"),
            classify_diagnostics(
                repos[*repo].as_ref(),
                &states[*a],
                &states[*b],
                &states[*c],
                &states[*d],
            )
            .id(),
            flow.as_str(),
        );
    }

    for case in &golden.editors {
        let got = match editor_command(&case.value) {
            Ok(args) => json!({ "ok": args }),
            Err(message) => json!({ "error": message }),
        };
        report.check(
            || format!("editor {:?}", case.value),
            got,
            case.result.clone(),
        );
    }

    report.finish("process_shared");
}

// ─── Ported from `core/shared/clipboard.test.ts` ────────────────────────────────

mod clipboard_cases {
    use std::cell::RefCell;

    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use ubume_core::shared::clipboard::{
        ClipboardCopyMethod, ClipboardCopyResult, CopyToClipboardOptions, MAX_OSC52_TEXT_BYTES,
        build_osc52_sequence, copy_to_clipboard,
    };
    use ubume_core::{Env, Host, Platform};

    const KITTY_LOGO_CELLS: &str = "\u{10eeee}\u{305}\u{305}\u{10eeee}\u{305}\u{30d}";

    /// Decodes an OSC 52 sequence back to the bytes the terminal would place on the
    /// clipboard.
    fn osc52_bytes(sequence: &str) -> Vec<u8> {
        let payload = sequence
            .strip_prefix("\x1b]52;c;")
            .and_then(|rest| rest.strip_suffix('\x07'))
            .unwrap_or_else(|| panic!("not an OSC 52 sequence: {sequence:?}"));
        assert!(
            payload
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"+/=".contains(&byte))
        );
        STANDARD.decode(payload).unwrap()
    }

    fn host() -> Host {
        Host::new(
            Platform::Linux,
            Env::new(Platform::Linux),
            "/home/u",
            "/work",
        )
    }

    fn env(pairs: &[(&str, &str)]) -> Env {
        Env::from_pairs(Platform::Linux, pairs.iter().copied())
    }

    /// Copies `text` with fake clipboard commands that succeed when `succeeds` says so,
    /// returning the result, the commands tried and the terminal writes.
    fn copy(
        text: &str,
        platform: Platform,
        env: &Env,
        terminal: bool,
        succeeds: impl Fn(&str) -> bool,
    ) -> (ClipboardCopyResult, Vec<String>, Vec<String>) {
        let calls = RefCell::new(Vec::new());
        let spawn = |command: &str, _: &[&str], _: &str| {
            calls.borrow_mut().push(command.to_string());
            succeeds(command)
        };
        let mut writes = Vec::new();
        let mut write = |sequence: &str| writes.push(sequence.to_string());
        let result = copy_to_clipboard(
            text,
            CopyToClipboardOptions {
                platform: Some(platform),
                env: Some(env),
                spawn_text: Some(&spawn),
                write_terminal: if terminal { Some(&mut write) } else { None },
            },
            &host(),
        );
        (result, calls.into_inner(), writes)
    }

    #[test]
    fn wayland_copies_through_wl_copy_first_and_never_reaches_x11_tools_or_osc_52() {
        let env = env(&[("WAYLAND_DISPLAY", "wayland-0"), ("DISPLAY", ":0")]);
        let (result, calls, writes) =
            copy("hello", Platform::Linux, &env, true, |cmd| cmd == "wl-copy");
        assert_eq!(
            result,
            ClipboardCopyResult::Copied(ClipboardCopyMethod::WlCopy)
        );
        assert_eq!(calls, ["wl-copy"]);
        assert!(writes.is_empty());
    }

    #[test]
    fn wayland_without_wl_clipboard_falls_through_x11_tools_to_osc_52() {
        let env = env(&[("WAYLAND_DISPLAY", "wayland-0"), ("DISPLAY", ":0")]);
        let (result, calls, writes) = copy("hello", Platform::Linux, &env, true, |_| false);
        assert_eq!(
            result,
            ClipboardCopyResult::Copied(ClipboardCopyMethod::Osc52)
        );
        assert_eq!(calls, ["wl-copy", "xclip", "xsel"]);
        assert_eq!(osc52_bytes(&writes[0]), b"hello");
    }

    #[test]
    fn x11_sessions_use_xclip_then_xsel_without_wayland_tools() {
        let env = env(&[("DISPLAY", ":0")]);
        let (result, calls, _) = copy("x", Platform::Linux, &env, true, |cmd| cmd == "xsel");
        assert_eq!(
            result,
            ClipboardCopyResult::Copied(ClipboardCopyMethod::Xsel)
        );
        assert_eq!(calls, ["xclip", "xsel"]);
    }

    #[test]
    fn osc_52_carries_exact_utf8_bytes_for_every_kind_of_text() {
        let samples = [
            "plain ASCII 123",
            "Ünïcödé — ελληνικά — 日本語",
            "e\u{301} combining + a\u{308}\u{323} stacked marks",
            KITTY_LOGO_CELLS,
            "👩🏽\u{200d}💻 ZWJ + 🇿🇦 flag + 1\u{fe0f}⃣ keycap",
            "\x1b[31mANSI stays literal\x1b[0m",
            "line one\r\n  indented\n\ttabbed\n\n",
        ];
        for text in samples {
            let bytes = osc52_bytes(&build_osc52_sequence(text, false));
            assert_eq!(bytes, text.as_bytes(), "byte mismatch for {text:?}");
            assert_eq!(String::from_utf8(bytes).unwrap(), text);
        }
    }

    #[test]
    fn inside_tmux_the_osc_52_request_is_wrapped_in_a_passthrough() {
        assert_eq!(
            build_osc52_sequence("hi", true),
            "\x1bPtmux;\x1b\x1b]52;c;aGk=\x07\x1b\\"
        );
    }

    #[test]
    fn no_display_tools_and_no_terminal_reports_an_accurate_reason() {
        let (result, calls, _) = copy("x", Platform::Linux, &env(&[]), false, |_| false);
        assert_eq!(
            result,
            ClipboardCopyResult::Failed(
                "no Wayland or X11 display; no terminal attached for OSC 52".to_string()
            )
        );
        assert!(calls.is_empty());

        let big = "a".repeat(MAX_OSC52_TEXT_BYTES + 1);
        let wayland = env(&[("WAYLAND_DISPLAY", "wayland-0")]);
        let (oversized, _, writes) = copy(&big, Platform::Linux, &wayland, true, |_| false);
        assert_eq!(
            oversized,
            ClipboardCopyResult::Failed(
                "wl-copy unavailable or failed; text too large for OSC 52".to_string()
            )
        );
        assert!(writes.is_empty());
    }

    #[test]
    fn macos_and_windows_keep_their_native_clipboard_commands() {
        let (mac, mac_calls, _) = copy("x", Platform::Darwin, &env(&[]), true, |_| true);
        let (windows, windows_calls, _) = copy("x", Platform::Win32, &env(&[]), true, |_| true);
        assert_eq!(
            mac,
            ClipboardCopyResult::Copied(ClipboardCopyMethod::Pbcopy)
        );
        assert_eq!(
            windows,
            ClipboardCopyResult::Copied(ClipboardCopyMethod::Clip)
        );
        assert_eq!([mac_calls, windows_calls].concat(), ["pbcopy", "clip"]);
    }
}

// ─── Ported from `core/shared/githubDiagnostics.test.ts` ────────────────────────

mod github_cases {
    use ubume_core::shared::github_diagnostics::{
        DiagnosticResult, DiagnosticStatus, RecommendedFlow, RepoIdentity, RepoProvider,
        classify_diagnostics, parse_repo_identity,
    };

    #[test]
    fn parse_repo_identity_handles_various_github_url_formats() {
        for url in [
            "https://github.com/owner/repo.git",
            "git@github.com:owner/repo.git",
            "https://github.com/owner/repo",
            "ssh://git@github.com/owner/repo.git",
        ] {
            let result = parse_repo_identity(Some(url)).unwrap();
            assert_eq!(result.owner, "owner");
            assert_eq!(result.repo, "repo");
            assert_eq!(result.provider, RepoProvider::Github);
        }
    }

    #[test]
    fn parse_repo_identity_masks_credentials_in_the_remote_url() {
        let secret = parse_repo_identity(Some(
            "https://user:ghp_secretToken123@github.com/owner/repo.git",
        ))
        .unwrap();
        assert_eq!(secret.owner, "owner");
        assert_eq!(secret.repo, "repo");
        assert_eq!(secret.provider, RepoProvider::Github);
        assert_eq!(secret.remote_url, "https://***@github.com/owner/repo.git");
        // SSH remotes keep `git@`, which is the user and not a secret.
        let ssh = parse_repo_identity(Some("ssh://git@github.com/owner/repo.git")).unwrap();
        assert_eq!(ssh.remote_url, "ssh://git@github.com/owner/repo.git");
        let other = parse_repo_identity(Some("https://u:p@gitlab.com/o/r.git")).unwrap();
        assert_eq!(other.provider, RepoProvider::Other);
        assert_eq!(other.remote_url, "https://***@gitlab.com/o/r.git");
    }

    #[test]
    fn parse_repo_identity_handles_missing_or_non_github_origins() {
        assert_eq!(parse_repo_identity(None), None);
        assert_eq!(parse_repo_identity(Some("")), None);
        let other = parse_repo_identity(Some("https://gitlab.com/owner/repo.git")).unwrap();
        assert_eq!(other.provider, RepoProvider::Other);
    }

    fn result(status: DiagnosticStatus, blocker: Option<&str>) -> DiagnosticResult {
        DiagnosticResult {
            path: "p".to_string(),
            status,
            evidence: "e".to_string(),
            blocker: blocker.map(str::to_string),
            recommended_use: false,
        }
    }

    #[test]
    fn classify_diagnostics_handles_all_status_combinations() {
        let repo = RepoIdentity {
            owner: "o".to_string(),
            repo: "r".to_string(),
            provider: RepoProvider::Github,
            remote_url: "...".to_string(),
        };
        let pass = result(DiagnosticStatus::Pass, None);
        let fail = result(DiagnosticStatus::Fail, Some("b"));
        let repo = Some(&repo);

        assert_eq!(
            classify_diagnostics(repo, &pass, &pass, &pass, &fail),
            RecommendedFlow::LocalGitAndGhCli
        );
        assert_eq!(
            classify_diagnostics(repo, &fail, &pass, &pass, &pass),
            RecommendedFlow::LocalGitAndConnector
        );
        assert_eq!(
            classify_diagnostics(repo, &pass, &pass, &fail, &pass),
            RecommendedFlow::ConnectorOnly
        );
        assert_eq!(
            classify_diagnostics(repo, &fail, &fail, &fail, &pass),
            RecommendedFlow::ConnectorOnly
        );
        let rejected = result(DiagnosticStatus::Partial, Some("auth error"));
        assert_eq!(
            classify_diagnostics(repo, &fail, &fail, &fail, &rejected),
            RecommendedFlow::CannotPublish
        );
        let other = RepoIdentity {
            owner: String::new(),
            repo: String::new(),
            provider: RepoProvider::Other,
            remote_url: "...".to_string(),
        };
        assert_eq!(
            classify_diagnostics(Some(&other), &pass, &pass, &pass, &pass),
            RecommendedFlow::CannotPublish
        );
    }
}

// ─── Real launches of fake tools ────────────────────────────────────────────────

/// The clipboard bridges, the GitHub checks and the external editor run against shell
/// scripts in a temporary folder that is the whole `PATH`; no real tool can be reached.
#[cfg(unix)]
mod fake_tools {

    use ubume_core::shared::clipboard::{
        ClipboardCopyMethod, ClipboardCopyResult, CopyToClipboardOptions,
        ReadClipboardImageOptions, copy_to_clipboard, read_clipboard_image, run_buffer,
    };
    use ubume_core::shared::github_diagnostics::{
        DiagnosticStatus, check_gh_cli, check_local_git_remote, check_local_git_write,
        get_local_git_remote_url,
    };
    use ubume_core::terminal::external_editor::edit_external_prompt;
    use ubume_core::{Env, Host, Platform};

    struct Sandbox {
        _dir: tempfile::TempDir,
        root: String,
        bin: String,
    }

    impl Sandbox {
        fn new() -> Sandbox {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().to_string_lossy().into_owned();
            let bin = format!("{root}/bin");
            std::fs::create_dir(&bin).unwrap();
            std::fs::create_dir(format!("{root}/tmp")).unwrap();
            Sandbox {
                _dir: dir,
                root,
                bin,
            }
        }

        /// Writes an executable shell script named `name` into the fake `PATH`.
        fn tool(&self, name: &str, body: &str) {
            let path = format!("{}/{name}", self.bin);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            ubume_testkit::make_executable(&path);
        }

        fn host(&self, platform: Platform, extra: &[(&str, &str)]) -> Host {
            let tmp = format!("{}/tmp", self.root);
            let mut pairs = vec![("PATH", self.bin.as_str()), ("TMPDIR", tmp.as_str())];
            pairs.extend_from_slice(extra);
            Host::new(
                platform,
                Env::from_pairs(platform, pairs),
                "/nonexistent-home",
                &self.root,
            )
        }

        fn temp_entries(&self) -> usize {
            std::fs::read_dir(format!("{}/tmp", self.root))
                .unwrap()
                .count()
        }
    }

    #[test]
    fn copying_on_x11_reaches_the_xclip_tool_with_the_text_on_standard_input() {
        let sandbox = Sandbox::new();
        let out = format!("{}/copied", sandbox.root);
        sandbox.tool(
            "xclip",
            &format!("IFS= read -r line; printf '%s|%s' \"$*\" \"$line\" > '{out}'"),
        );
        let host = sandbox.host(Platform::Linux, &[("DISPLAY", ":0")]);
        let result = copy_to_clipboard("héllo", CopyToClipboardOptions::default(), &host);
        assert_eq!(
            result,
            ClipboardCopyResult::Copied(ClipboardCopyMethod::Xclip)
        );
        assert_eq!(
            std::fs::read_to_string(&out).unwrap(),
            "-selection clipboard|héllo"
        );
    }

    #[test]
    fn a_failing_clipboard_tool_falls_through_to_the_next_one() {
        let sandbox = Sandbox::new();
        sandbox.tool("xclip", "exit 1");
        sandbox.tool("xsel", "exit 0");
        let host = sandbox.host(Platform::Linux, &[("DISPLAY", ":0")]);
        let result = copy_to_clipboard("x", CopyToClipboardOptions::default(), &host);
        assert_eq!(
            result,
            ClipboardCopyResult::Copied(ClipboardCopyMethod::Xsel)
        );
    }

    #[test]
    fn reading_an_image_runs_the_wayland_bridge_and_checks_the_png_signature() {
        let sandbox = Sandbox::new();
        sandbox.tool("wl-paste", "printf '\\211PNG\\r\\n\\032\\nBODY'");
        let host = sandbox.host(Platform::Linux, &[]);
        let image = read_clipboard_image(ReadClipboardImageOptions::default(), &host).unwrap();
        assert_eq!(image.data, b"\x89PNG\r\n\x1a\nBODY");
        assert_eq!(image.media_type, "image/png");

        sandbox.tool("wl-paste", "printf 'GIF89a'");
        let error = read_clipboard_image(ReadClipboardImageOptions::default(), &host).unwrap_err();
        assert_eq!(
            error,
            "The clipboard does not contain a supported PNG image."
        );
    }

    #[test]
    fn reading_an_image_with_no_bridge_reports_no_image() {
        let sandbox = Sandbox::new();
        sandbox.tool("wl-paste", "exit 1");
        let host = sandbox.host(Platform::Linux, &[]);
        let error = read_clipboard_image(ReadClipboardImageOptions::default(), &host).unwrap_err();
        assert_eq!(error, "No PNG image is available on the system clipboard.");
    }

    #[test]
    fn the_macos_fallback_reads_the_file_osascript_wrote_and_removes_its_folder() {
        let sandbox = Sandbox::new();
        sandbox.tool("pngpaste", "exit 1");
        sandbox.tool(
            "osascript",
            "rest=${4#*POSIX file \\\"}; path=${rest%%\\\" with write permission}\nprintf '\\211PNG\\r\\n\\032\\nMAC' > \"$path\"",
        );
        let host = sandbox.host(Platform::Darwin, &[]);
        let image = read_clipboard_image(ReadClipboardImageOptions::default(), &host).unwrap();
        assert_eq!(image.data, b"\x89PNG\r\n\x1a\nMAC");
        assert_eq!(sandbox.temp_entries(), 0, "the clipboard folder is removed");
    }

    #[test]
    fn run_buffer_reports_the_failed_command_with_its_stderr() {
        let sandbox = Sandbox::new();
        sandbox.tool("tool", "printf 'broken' >&2; exit 3");
        let host = sandbox.host(Platform::Linux, &[]);
        let error = run_buffer("tool", &["-o".to_string()], &host).unwrap_err();
        assert_eq!(error, "Command failed: tool -o\nbroken");
    }

    /// A fake `git` exits 97 unless the four fixed safe flags lead its arguments, then drops them.
    const SAFE_GIT_PREFIX: &str = "for want in core.fsmonitor=false core.sshCommand=false protocol.ext.allow=never credential.helper=; do [ \"$1\" = -c ] && [ \"$2\" = \"$want\" ] || exit 97; shift 2; done\n";

    #[test]
    fn github_checks_never_show_credentials_or_terminal_escapes() {
        let sandbox = Sandbox::new();
        sandbox.tool("gh", "printf 'gh version \\033[31m1.2.3\\033[0m\\n'");
        sandbox.tool(
            "git",
            &format!(
                "{SAFE_GIT_PREFIX}case \"$1\" in\nremote) if [ \"$2\" = get-url ]; then printf 'https://user:tok3n@github.com/o/r.git\\n'; else printf 'origin\\thttps://user:tok3n@example.com/o/r.git (fetch)\\n'; fi;;\nls-remote) exit 0;;\nesac"
            ),
        );
        let host = sandbox.host(Platform::current(), &[]);
        assert_eq!(
            get_local_git_remote_url(&host).as_deref(),
            Some("https://***@github.com/o/r.git")
        );
        assert_eq!(
            check_gh_cli(&host).evidence,
            "gh version 1.2.3 | Authenticated"
        );
        let remote = check_local_git_remote(&host);
        assert_eq!(remote.status, DiagnosticStatus::Pass);
        // The terminal sanitizer turns the tab into spaces.
        assert_eq!(
            remote.evidence,
            "origin  https://***@example.com/o/r.git (fetch)"
        );
    }

    #[test]
    fn github_checks_read_the_fake_gh_and_git_tools() {
        let sandbox = Sandbox::new();
        sandbox.tool(
            "gh",
            "case \"$1\" in\n--version) printf 'gh version 9.9.9 (fake)\\nhttps://example.invalid\\n';;\nauth) printf 'Logged in\\n  - Token scopes: gist, read:org\\n';;\nesac",
        );
        let git_dir = format!("{}/repo/.git", sandbox.root);
        std::fs::create_dir_all(&git_dir).unwrap();
        sandbox.tool(
            "git",
            &format!(
                "{SAFE_GIT_PREFIX}case \"$1 $2\" in\n'remote get-url') printf '  git@github.com:o/r.git\\n';;\n'remote -v') printf 'origin\\tgit@github.com:o/r.git (fetch)\\norigin\\tgit@github.com:o/r.git (push)\\n';;\n'ls-remote origin') exit 2;;\n'rev-parse --absolute-git-dir') printf '%s\\n' '{git_dir}';;\nesac"
            ),
        );
        let host = sandbox.host(Platform::current(), &[]);

        assert_eq!(
            get_local_git_remote_url(&host).as_deref(),
            Some("git@github.com:o/r.git")
        );

        let gh = check_gh_cli(&host);
        assert_eq!(gh.status, DiagnosticStatus::Partial);
        assert_eq!(gh.evidence, "gh version 9.9.9 (fake) | Authenticated");
        assert_eq!(gh.blocker.as_deref(), Some("Token missing 'repo' scope"));

        let remote = check_local_git_remote(&host);
        assert_eq!(remote.status, DiagnosticStatus::Fail);
        assert_eq!(remote.evidence, "origin  git@github.com:o/r.git (fetch)");
        assert_eq!(
            remote.blocker.as_deref(),
            Some("Cannot reach origin remote (check connectivity or remote URL)")
        );

        let write = check_local_git_write(&host);
        assert_eq!(write.status, DiagnosticStatus::Partial);
        assert_eq!(write.blocker, None);

        std::fs::write(format!("{git_dir}/index.lock"), "").unwrap();
        let locked = check_local_git_write(&host);
        assert_eq!(locked.status, DiagnosticStatus::Fail);
        assert_eq!(
            locked.blocker.as_deref(),
            Some("Git index.lock exists (git process might be running)")
        );
    }

    #[test]
    fn github_checks_report_missing_tools() {
        let sandbox = Sandbox::new();
        let host = sandbox.host(Platform::current(), &[]);
        assert_eq!(get_local_git_remote_url(&host), None);
        let gh = check_gh_cli(&host);
        assert_eq!(gh.status, DiagnosticStatus::Fail);
        assert_eq!(
            gh.blocker.as_deref(),
            Some("gh CLI not installed or not in PATH")
        );
        let write = check_local_git_write(&host);
        assert_eq!(write.status, DiagnosticStatus::Fail);
        assert_eq!(write.evidence, "Executable not found in $PATH: \"git\"");
        assert_eq!(
            write.blocker.as_deref(),
            Some("Git directory is unavailable or not writable.")
        );
    }

    #[test]
    fn github_checks_pass_with_a_logged_in_gh_and_a_reachable_remote() {
        let sandbox = Sandbox::new();
        sandbox.tool(
            "gh",
            "case \"$1\" in\n--version) printf 'gh version 1\\n';;\nauth) printf 'Token scopes: repo, gist\\n';;\nesac",
        );
        sandbox.tool(
            "git",
            &format!("{SAFE_GIT_PREFIX}printf 'origin\\tx (fetch)\\n'"),
        );
        let host = sandbox.host(Platform::current(), &[]);
        assert_eq!(check_gh_cli(&host).status, DiagnosticStatus::Pass);
        assert_eq!(check_local_git_remote(&host).status, DiagnosticStatus::Pass);
    }

    // ─── Ported from `core/terminal/externalEditor.test.ts` ─────────────────────

    #[test]
    fn external_editing_suspends_terminal_and_reads_saved_multiline_content() {
        let sandbox = Sandbox::new();
        let script = format!("{}/edit.sh", sandbox.root);
        std::fs::write(&script, "printf 'edited\\nsecond line' > \"$1\"\n").unwrap();
        let host = sandbox.host(Platform::current(), &[]);
        let editor = format!("\"/bin/sh\" \"{script}\"");

        let mut suspended = false;
        let mut suspend = |action: &mut dyn FnMut() -> Result<(), String>| {
            suspended = true;
            action()
        };
        let env = Env::from_pairs(Platform::current(), [("VISUAL", editor.as_str())]);
        let result = edit_external_prompt("original", &mut suspend, &env, &host).unwrap();
        assert!(suspended);
        assert_eq!(result, "edited\nsecond line");
        assert_eq!(sandbox.temp_entries(), 0, "the prompt folder is removed");

        std::fs::write(&script, "exit 1\n").unwrap();
        let env = Env::from_pairs(Platform::current(), [("EDITOR", editor.as_str())]);
        let mut pass_through = |action: &mut dyn FnMut() -> Result<(), String>| action();
        let error = edit_external_prompt("original", &mut pass_through, &env, &host).unwrap_err();
        assert!(error.contains("draft retained"), "{error}");
        assert_eq!(sandbox.temp_entries(), 0, "the prompt folder is removed");
    }

    #[test]
    fn the_editor_sees_the_draft_in_a_private_prompt_file() {
        let sandbox = Sandbox::new();
        let seen = format!("{}/seen", sandbox.root);
        let script = format!("{}/edit.sh", sandbox.root);
        std::fs::write(
            &script,
            format!(
                "IFS= read -r line < \"$1\"; printf '%s|%s' \"${{1##*/}}\" \"$line\" > '{seen}'; printf 'new' > \"$1\"\n"
            ),
        )
        .unwrap();
        let host = sandbox.host(Platform::current(), &[]);
        let env = Env::from_pairs(
            Platform::current(),
            [("VISUAL", format!("/bin/sh {script}"))],
        );
        let mut pass_through = |action: &mut dyn FnMut() -> Result<(), String>| action();
        assert_eq!(
            edit_external_prompt("draft text", &mut pass_through, &env, &host).unwrap(),
            "new"
        );
        let seen = std::fs::read_to_string(&seen).unwrap();
        assert_eq!(seen, "prompt.txt|draft text");
    }
}
