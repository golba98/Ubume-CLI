//! What a confined command can really do to the files of a Windows machine. The tests do
//! nothing elsewhere: `shell_sandbox.rs` covers the other systems.

use std::path::PathBuf;
use std::process::{Command, Output};

use ubume_agent::sandbox::shell::{Backend, ShellSandbox};
use ubume_agent::sandbox::{SandboxMode, SandboxPolicy};
use ubume_core::{Host, Platform};

const PROGRAM: &str = env!("CARGO_BIN_EXE_ubume-agent");

struct Site {
    guard: tempfile::TempDir,
}

impl Site {
    /// None on a system that is not Windows.
    fn new() -> Option<Site> {
        if !Platform::current().is_windows() {
            return None;
        }
        // Not in the temporary folder: that may not hold the workspace, or lie in it.
        let guard = tempfile::Builder::new()
            .prefix("ubume-sandbox-")
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .unwrap();
        let site = Site { guard };
        for folder in ["work", "outside"] {
            std::fs::create_dir(site.path(folder)).unwrap();
            std::fs::write(site.path(folder).join("file"), folder).unwrap();
        }
        Some(site)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.guard.path().join(name)
    }

    fn policy(&self, mode: SandboxMode) -> SandboxPolicy {
        let root = self.path("work").to_string_lossy().into_owned();
        SandboxPolicy {
            mode,
            workspace_root: ubume_agent::fs::real_path(&root).unwrap(),
        }
    }

    /// Runs `command` with `cmd` in the workspace.
    fn run(&self, sandbox: &ShellSandbox, mode: SandboxMode, command: &str) -> Output {
        let argv = ["cmd", "/d", "/c", command].map(str::to_string).to_vec();
        let confined = sandbox
            .confine(&self.policy(mode), "session", argv)
            .unwrap();
        assert_eq!(confined.backend, Some(Backend::WindowsAcl));
        Command::new(&confined.argv[0])
            .args(&confined.argv[1..])
            .current_dir(self.path("work"))
            .output()
            .unwrap()
    }
}

fn sandbox() -> ShellSandbox {
    ShellSandbox::new(Host::current(), PROGRAM.to_string())
}

#[test]
fn a_command_writes_to_its_workspace_and_temporary_folder_only() {
    let Some(site) = Site::new() else {
        return;
    };
    let sandbox = sandbox();
    for (command, writes) in [
        ("echo x> new", true),
        ("echo x>> file", true),
        ("mkdir folder", true),
        ("del file && if exist file exit 1", true),
        ("echo x> %TEMP%\\new && type %TEMP%\\new", true),
        ("echo x> ..\\outside\\new", false),
        ("echo x>> ..\\outside\\file", false),
        ("mkdir ..\\outside\\folder", false),
        (
            "del ..\\outside\\file & if exist ..\\outside\\file exit 1",
            false,
        ),
        ("move file ..\\outside\\moved", false),
        ("cmd /d /c \"echo x> ..\\outside\\new\"", false),
    ] {
        for mode in [SandboxMode::ReadOnly, SandboxMode::WorkspaceWrite] {
            let ending = site.run(&sandbox, mode, command);
            let works = writes && mode == SandboxMode::WorkspaceWrite;
            assert_eq!(
                ending.status.success(),
                works,
                "{command} under {mode}: {ending:?}"
            );
            let names = std::fs::read_dir(site.path("outside")).unwrap().count();
            assert_eq!(names, 1, "{command} under {mode}");
            let content = std::fs::read_to_string(site.path("outside/file")).unwrap();
            assert_eq!(content, "outside", "{command} under {mode}");
            std::fs::write(site.path("work/file"), "work").unwrap();
        }
    }
}

#[test]
fn output_exit_code_and_reading_work_as_usual() {
    let Some(site) = Site::new() else {
        return;
    };
    let ending = site.run(
        &sandbox(),
        SandboxMode::ReadOnly,
        "type ..\\outside\\file & echo err 1>&2 & exit 300",
    );
    assert_eq!(ending.status.code(), Some(300));
    assert_eq!(String::from_utf8_lossy(&ending.stdout), "outside");
    assert_eq!(String::from_utf8_lossy(&ending.stderr).trim(), "err");
}

#[test]
fn a_session_keeps_its_temporary_folder_until_the_runtime_ends() {
    let Some(site) = Site::new() else {
        return;
    };
    let sandbox = sandbox();
    let mode = SandboxMode::WorkspaceWrite;
    let folder = String::from_utf8_lossy(&site.run(&sandbox, mode, "echo %TEMP%").stdout)
        .trim()
        .to_string();
    assert!(
        site.run(&sandbox, mode, "echo x> %TEMP%\\kept")
            .status
            .success()
    );
    assert!(
        site.run(&sandbox, mode, "type %TEMP%\\kept")
            .status
            .success()
    );
    assert!(std::path::Path::new(&folder).is_dir());
    drop(sandbox);
    assert!(!std::path::Path::new(&folder).exists());
}
