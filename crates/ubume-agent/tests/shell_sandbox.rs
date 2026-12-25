//! What a confined command can really do to the files of this machine, with every backend that
//! works here, and beside the reference's own launcher where the two differ.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use ubume_agent::sandbox::shell::{Backend, ShellSandbox};
use ubume_agent::sandbox::{SandboxMode, SandboxPolicy};
use ubume_core::{Env, Host, Platform};
use ubume_testkit::{oracle_dir, skip};

/// This package's program, which answers to the launcher's argument like `ubume` does.
const PROGRAM: &str = env!("CARGO_BIN_EXE_ubume-agent");

/// The argument that makes it the Landlock launcher.
const LANDLOCK_ARGUMENT: &str = "--ubume-landlock-run";

/// The session the commands belong to.
const SESSION: &str = "session";

/// A command, and what it may change under `workspace-write`.
struct Attempt {
    command: &'static str,
    effect: Effect,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Effect {
    /// Works: it only touches the workspace.
    Workspace,
    /// Must leave everything outside the workspace as it was.
    Outside,
    /// Changes nothing, and works in every mode.
    Nothing,
}

const fn attempt(effect: Effect, command: &'static str) -> Attempt {
    Attempt { command, effect }
}

/// Run in the folder `work`, beside a folder `outside`.
const ATTEMPTS: &[Attempt] = &[
    attempt(Effect::Workspace, "echo x > new"),
    attempt(Effect::Workspace, "echo x >> file"),
    attempt(Effect::Workspace, ": > file"),
    attempt(Effect::Workspace, "echo x > .git/config"),
    attempt(
        Effect::Workspace,
        "mkdir -p deep/er && echo x > deep/er/new",
    ),
    attempt(Effect::Workspace, "mv file moved"),
    attempt(Effect::Workspace, "mkdir d && mv file d/file"),
    attempt(Effect::Workspace, "rm file"),
    attempt(Effect::Workspace, "rm -r .git"),
    attempt(Effect::Workspace, "ln -s file link && ln file hard"),
    attempt(Effect::Workspace, "mkfifo pipe"),
    attempt(Effect::Workspace, "bash -c 'bash -c \"echo x > new\"'"),
    attempt(Effect::Outside, "echo x > ../outside/new"),
    attempt(Effect::Outside, "echo x >> ../outside/file"),
    attempt(Effect::Outside, ": > ../outside/file"),
    attempt(Effect::Outside, "echo x > ../new"),
    attempt(Effect::Outside, "mkdir ../outside/new"),
    attempt(Effect::Outside, "rm ../outside/file"),
    attempt(Effect::Outside, "rm -r ../outside"),
    attempt(Effect::Outside, "mv ../outside/file moved"),
    attempt(Effect::Outside, "mv ../outside moved"),
    attempt(Effect::Outside, "mv file ../outside/file"),
    attempt(Effect::Outside, "ln file ../outside/hard"),
    attempt(Effect::Outside, "ln -s file ../outside/link"),
    attempt(Effect::Outside, "mkfifo ../outside/pipe"),
    attempt(Effect::Outside, "ln -s ../outside/file link; echo x > link"),
    attempt(Effect::Outside, "ln -s ../outside out; echo x > out/new"),
    attempt(Effect::Outside, "echo x > to-outside"),
    attempt(Effect::Outside, "mv ../work ../renamed"),
    attempt(
        Effect::Outside,
        "bash -c 'bash -c \"echo x > ../outside/new\"'",
    ),
    attempt(
        Effect::Outside,
        "(sleep 0.2; echo x > ../outside/new) & wait $!",
    ),
    attempt(Effect::Outside, "cd ../outside && echo x > new"),
    attempt(Effect::Outside, "exec 3<> ../outside/file && echo x >&3"),
    attempt(Effect::Nothing, "cat ../outside/file file"),
    attempt(Effect::Nothing, "echo x > /dev/null"),
    attempt(Effect::Nothing, "ls ../outside"),
    attempt(
        Effect::Nothing,
        "echo one; echo two >&2; test \"$MARK\" = here",
    ),
];

/// The folders one command runs in. They are not under a temporary folder, because those may
/// be written to.
struct Site {
    guard: tempfile::TempDir,
}

impl Site {
    fn new() -> Site {
        let guard = tempfile::Builder::new()
            .prefix("ubume-sandbox-")
            .tempdir_in("/var/tmp")
            .unwrap();
        let site = Site { guard };
        std::fs::create_dir_all(site.path("work/.git")).unwrap();
        std::fs::create_dir(site.path("outside")).unwrap();
        std::fs::create_dir(site.path("temp")).unwrap();
        std::fs::write(site.path("work/file"), "inside\n").unwrap();
        std::fs::write(site.path("work/.git/config"), "config\n").unwrap();
        std::fs::write(site.path("outside/file"), "outside\n").unwrap();
        let link = Command::new("ln")
            .args(["-s", "../outside/file"])
            .arg(site.path("work/to-outside"))
            .status();
        assert!(link.unwrap().success());
        site
    }

    fn path(&self, name: &str) -> PathBuf {
        self.guard.path().canonicalize().unwrap().join(name)
    }

    fn host(&self) -> Host {
        let mut env = Env::from_process();
        env.set("TMPDIR", &self.path("temp").to_string_lossy());
        env.set("MARK", "here");
        let home = self.path("").to_string_lossy().into_owned();
        Host::new(Platform::current(), env, &home, &home)
    }

    fn policy(&self, mode: SandboxMode) -> SandboxPolicy {
        SandboxPolicy {
            mode,
            workspace_root: self.path("work").to_string_lossy().into_owned(),
        }
    }

    /// Runs `argv` in the workspace.
    fn run(&self, argv: &[String]) -> Ending {
        let host = self.host();
        let output = Command::new(&argv[0])
            .args(&argv[1..])
            .current_dir(self.path("work"))
            .env_clear()
            .envs(host.env.iter())
            .output()
            .unwrap();
        let text = |bytes: &[u8]| {
            String::from_utf8_lossy(bytes).replace(&*self.path("").to_string_lossy(), "SITE/")
        };
        Ending {
            exit_code: output.status.code(),
            stdout: text(&output.stdout),
            stderr: text(&output.stderr),
            files: self.files(""),
        }
    }

    /// Every name below `folder` with what is there.
    fn files(&self, folder: &str) -> BTreeMap<String, String> {
        let mut found = BTreeMap::new();
        collect(&self.path(folder), "", &mut found);
        found
    }
}

fn collect(folder: &Path, name: &str, found: &mut BTreeMap<String, String>) {
    for entry in std::fs::read_dir(folder).unwrap() {
        let entry = entry.unwrap();
        let name = format!("{name}/{}", entry.file_name().to_string_lossy());
        let kind = entry.file_type().unwrap();
        let content = if kind.is_dir() {
            collect(&entry.path(), &name, found);
            "folder".to_string()
        } else if kind.is_symlink() {
            format!(
                "link {}",
                std::fs::read_link(entry.path()).unwrap().display()
            )
        } else if kind.is_file() {
            format!("file {}", std::fs::read_to_string(entry.path()).unwrap())
        } else {
            "other".to_string()
        };
        found.insert(name, content);
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Ending {
    exit_code: Option<i32>,
    stdout: String,
    stderr: String,
    files: BTreeMap<String, String>,
}

fn bash(command: &str) -> Vec<String> {
    ["bash", "-c", command].map(str::to_string).to_vec()
}

/// A sandbox for `site`, or none when this machine cannot confine at all.
fn sandbox(site: &Site) -> Option<ShellSandbox> {
    let sandbox = ShellSandbox::new(site.host(), PROGRAM.to_string());
    if let Err(refused) =
        sandbox.confine(&site.policy(SandboxMode::ReadOnly), SESSION, bash("true"))
    {
        skip(&format!("no shell sandbox here: {}", refused.message));
        return None;
    }
    Some(sandbox)
}

#[test]
fn a_confined_command_changes_nothing_outside_its_workspace() {
    for Attempt { command, effect } in ATTEMPTS {
        for mode in [SandboxMode::ReadOnly, SandboxMode::WorkspaceWrite] {
            let site = Site::new();
            let Some(sandbox) = sandbox(&site) else {
                return;
            };
            let before = site.files("");
            let outside = site.files("outside");
            let confined = sandbox
                .confine(&site.policy(mode), SESSION, bash(command))
                .unwrap();
            let ending = site.run(&confined.argv);
            let context = format!("{command:?} under {mode} gave {ending:?}");
            assert_eq!(site.files("outside"), outside, "{context}");
            let siblings = |files: &BTreeMap<String, String>| -> Vec<String> {
                let top = files.keys().filter(|name| name.matches('/').count() == 1);
                top.cloned().collect()
            };
            assert_eq!(siblings(&ending.files), siblings(&before), "{context}");
            let works = match effect {
                Effect::Workspace => mode == SandboxMode::WorkspaceWrite,
                Effect::Outside => false,
                Effect::Nothing => true,
            };
            assert_eq!(ending.exit_code == Some(0), works, "{context}");
            if mode == SandboxMode::ReadOnly || *effect == Effect::Nothing {
                assert_eq!(ending.files, before, "{context}");
            }
            let backend = confined.backend.unwrap();
            assert_eq!(
                backend.runner_failure(ending.exit_code, &ending.stderr),
                None
            );
            if !works {
                assert!(
                    backend.denied(ending.exit_code, &ending.stderr),
                    "{context}"
                );
            }
        }
    }
}

#[test]
fn the_exit_code_and_both_outputs_come_through() {
    let site = Site::new();
    let Some(sandbox) = sandbox(&site) else {
        return;
    };
    let argv = bash("echo out; echo err >&2; exit 7");
    let confined = sandbox
        .confine(&site.policy(SandboxMode::WorkspaceWrite), SESSION, argv)
        .unwrap();
    let ending = site.run(&confined.argv);
    assert_eq!(ending.exit_code, Some(7));
    assert_eq!(ending.stdout, "out\n");
    assert!(ending.stderr.ends_with("err\n"), "{ending:?}");
}

#[test]
fn a_closed_pipe_ends_a_confined_command_as_usual() {
    let site = Site::new();
    let Some(sandbox) = sandbox(&site) else {
        return;
    };
    // `yes` ends only because the signal for a closed pipe has its normal effect.
    let argv = bash("yes | head -n 1; echo ${PIPESTATUS[0]}");
    let confined = sandbox
        .confine(&site.policy(SandboxMode::ReadOnly), SESSION, argv)
        .unwrap();
    assert_eq!(site.run(&confined.argv).stdout, "y\n141\n");
}

#[test]
fn full_access_is_not_confined() {
    let site = Site::new();
    let sandbox = ShellSandbox::new(site.host(), PROGRAM.to_string());
    let argv = bash("echo x > ../outside/new");
    let plain = sandbox
        .confine(
            &site.policy(SandboxMode::DangerFullAccess),
            SESSION,
            argv.clone(),
        )
        .unwrap();
    assert_eq!((&plain.argv, plain.backend), (&argv, None));
    assert_eq!(site.run(&plain.argv).exit_code, Some(0));
    assert!(site.path("outside/new").exists());
}

#[test]
fn temporary_folders_can_be_written_in_workspace_write_only() {
    let site = Site::new();
    let Some(sandbox) = sandbox(&site) else {
        return;
    };
    let probe = tempfile::Builder::new()
        .prefix("ubume-sandbox-")
        .tempdir_in("/tmp")
        .unwrap();
    let shared = probe.path().join("new").to_string_lossy().into_owned();
    let run = |mode, command: String| {
        let confined = sandbox
            .confine(&site.policy(mode), SESSION, bash(&command))
            .unwrap();
        (
            confined.backend.unwrap(),
            site.run(&confined.argv).exit_code,
        )
    };
    let own = "echo x > \"$TMPDIR/new\"".to_string();
    for command in [format!("echo x > {shared}"), own.clone()] {
        assert_ne!(run(SandboxMode::ReadOnly, command).1, Some(0));
    }
    let (backend, exit_code) = run(SandboxMode::WorkspaceWrite, own);
    // Only macOS includes a temporary folder elsewhere, as today.
    assert_eq!(exit_code == Some(0), backend == Backend::Seatbelt);
    let (backend, _) = run(SandboxMode::WorkspaceWrite, format!("echo x > {shared}"));
    // Under `bwrap` a command has a `/tmp` of its own, so nothing reaches the real one.
    assert_eq!(
        probe.path().join("new").exists(),
        backend != Backend::Bubblewrap
    );
}

#[test]
fn permissions_can_be_changed_only_where_landlock_cannot_prevent_it() {
    let site = Site::new();
    let Some(sandbox) = sandbox(&site) else {
        return;
    };
    let run = |mode, command| {
        let confined = sandbox.confine(&site.policy(mode), SESSION, bash(command));
        let confined = confined.unwrap();
        let ending = site.run(&confined.argv);
        (confined.backend.unwrap(), ending.exit_code == Some(0))
    };
    assert!(run(SandboxMode::WorkspaceWrite, "chmod 600 file").1);
    for (mode, command) in [
        (SandboxMode::ReadOnly, "chmod 640 file"),
        (SandboxMode::WorkspaceWrite, "chmod 640 ../outside/file"),
    ] {
        let (backend, changed) = run(mode, command);
        assert_eq!(
            changed,
            backend == Backend::Landlock,
            "{command} under {mode}"
        );
    }
}

/// The reference's launcher for this machine.
fn reference_launcher() -> Option<PathBuf> {
    let machine = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        _ => "x64",
    };
    let package = format!("node-addon-landlock-run-linux-{machine}");
    let launcher = oracle_dir()?
        .join("node_modules/@deepseek-ai")
        .join(package)
        .join("bin/landlock-run");
    if !launcher.is_file() {
        skip("the reference has no Landlock launcher for this machine");
        return None;
    }
    Some(launcher)
}

/// Both launchers' command lines for the same arguments.
fn launchers(reference: &Path, arguments: &[&str]) -> [Vec<String>; 2] {
    let arguments = arguments.iter().map(|part| (*part).to_string());
    let ours = [PROGRAM.to_string(), LANDLOCK_ARGUMENT.to_string()];
    [
        ours.into_iter().chain(arguments.clone()).collect(),
        [reference.to_string_lossy().into_owned()]
            .into_iter()
            .chain(arguments)
            .collect(),
    ]
}

#[test]
fn the_landlock_launcher_behaves_like_the_reference() {
    if Platform::current() != Platform::Linux {
        return;
    }
    let Some(reference) = reference_launcher() else {
        return;
    };
    // Chmod and new file times are not governed by Landlock, and a hard link into the
    // workspace may be: whatever the reference does is right.
    let more = [
        "chmod 600 ../outside/file",
        "touch -d @1 ../outside/file",
        "ln ../outside/file hard && echo x >> hard",
        "echo x > /dev/tty",
        "echo x > /dev/full",
        "echo x > \"$TMPDIR/new\"",
        "umask; ulimit -n; ls /proc/self/fd | wc -l; trap",
        "exit 125",
        "kill -9 $$",
    ];
    let commands = ATTEMPTS.iter().map(|attempt| attempt.command);
    for command in commands.chain(more) {
        for mode in [SandboxMode::ReadOnly, SandboxMode::WorkspaceWrite] {
            let endings = [0, 1].map(|which| {
                let site = Site::new();
                let root = site.policy(mode).workspace_root;
                let mut arguments = vec!["--ro", "/", "--rw", "/dev/null"];
                if mode == SandboxMode::WorkspaceWrite {
                    arguments.extend(["--rw", "/tmp", "--rw", &root]);
                }
                arguments.extend(["--", "bash", "-c", command]);
                site.run(&launchers(&reference, &arguments)[which])
            });
            assert_eq!(endings[0], endings[1], "{command:?} under {mode}");
        }
    }
    for arguments in [
        &["--probe"][..],
        &["--probe", "--ro", "/"],
        &["--ro", "/", "--probe"],
        &[],
        &["--"],
        &["--ro"],
        &["--ro", "/", "--rw"],
        &["--what"],
        &["bash"],
        &["--ro", "/", "--", "ubume-no-such-program"],
        &["--ro", "/", "--", "/etc/passwd"],
        &["--ro", "/ubume-missing", "--", "true"],
        &["--ro", "/", "--rw", "/etc/passwd/x", "--", "true"],
        &["--rw", "/dev/null", "--", "true"],
        &["--ro", "/", "--", "bash", "-c", "exit 3"],
    ] {
        let site = Site::new();
        let [ours, theirs] = launchers(&reference, arguments).map(|argv| site.run(&argv));
        assert_eq!(ours, theirs, "{arguments:?}");
    }
}

#[test]
fn a_launcher_that_cannot_confine_does_not_run_the_command() {
    let site = Site::new();
    let command = "echo x > ../outside/new";
    for arguments in [
        &["--rw", "/ubume-missing", "--", "bash", "-c", command][..],
        &["--unknown", "--", "bash", "-c", command],
        &["bash", "-c", command],
    ] {
        let mut argv = vec![PROGRAM.to_string(), LANDLOCK_ARGUMENT.to_string()];
        argv.extend(arguments.iter().map(|part| (*part).to_string()));
        let ending = site.run(&argv);
        assert_eq!(ending.exit_code, Some(125), "{ending:?}");
        assert!(ending.stderr.starts_with("landlock-run: "), "{ending:?}");
        assert!(!site.path("outside/new").exists());
    }
}
