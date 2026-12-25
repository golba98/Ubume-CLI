//! Support for the end-to-end tests of the non-interactive commands: a throwaway home, fake
//! provider tools, and a runner for the built `ubume` binary (or the reference's launcher).
#![allow(dead_code, reason = "each test file uses some of these")]

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use ubume_core::workspace::app_data::workspace_storage_key;
use ubume_json::Value;
use ubume_testkit::IsolatedEnv;

/// The fake AGY tool of the reference's tests (`antigravityProvider.mjs`), unchanged.
pub const AGY_FIXTURE: &str = include_str!("antigravity_provider.mjs");
/// The fake Claude/Codex tool of the reference's tests (`headlessProvider.mjs`), unchanged.
pub const HEADLESS_FIXTURE: &str = include_str!("headless_provider.mjs");

/// The fake Codex of the side-by-side tests.
pub const DIFFERENTIAL_CODEX: &str = include_str!("differential_codex.mjs");

/// Longest a command may run before the test gives up on it.
pub const LIMIT: Duration = Duration::from_secs(90);

/// What a finished command left.
#[derive(Debug, Clone)]
pub struct Finished {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Finished {
    /// Both streams, for failure messages.
    pub fn streams(&self) -> String {
        format!("stdout: {}\nstderr: {}", self.stdout, self.stderr)
    }

    /// The standard output parsed as one JSON document.
    pub fn json(&self) -> Value {
        ubume_json::from_str(&self.stdout)
            .unwrap_or_else(|error| panic!("stdout is not JSON ({error}): {}", self.streams()))
    }
}

/// Which application a command runs.
#[derive(Clone, Copy)]
pub enum Program<'a> {
    /// The binary of this repository.
    Port,
    /// The reference, through its own launcher, given the checkout.
    Reference(&'a Path),
}

/// A throwaway home with a workspace folder, fake tools and a runner.
pub struct Sandbox {
    pub env: IsolatedEnv,
    /// The binary to run instead of the one cargo built, such as an installed copy.
    pub binary: Option<PathBuf>,
}

impl Default for Sandbox {
    fn default() -> Self {
        Self::new()
    }
}

impl Sandbox {
    pub fn new() -> Sandbox {
        Sandbox {
            env: IsolatedEnv::new(),
            binary: None,
        }
    }

    pub fn root(&self) -> &Path {
        self.env.root()
    }

    /// The folder commands run in.
    pub fn workspace(&self) -> PathBuf {
        self.env.project()
    }

    pub fn data(&self) -> PathBuf {
        self.root().join("data")
    }

    /// The id the application derives from the workspace path.
    pub fn key(&self) -> String {
        workspace_storage_key(&self.workspace().display().to_string())
    }

    /// The workspace's provider settings file (its folder is created).
    pub fn providers_file(&self) -> PathBuf {
        let file = self
            .data()
            .join("workspaces")
            .join(self.key())
            .join("providers.json");
        fs::create_dir_all(file.parent().expect("a parent folder")).expect("folder is created");
        file
    }

    /// `snapshot.json` of a saved conversation.
    pub fn snapshot_file(&self, id: &str) -> PathBuf {
        self.data()
            .join("chats")
            .join(self.key())
            .join("conversations")
            .join(id)
            .join("snapshot.json")
    }

    /// Writes an executable file under the sandbox and returns its path.
    pub fn write_executable(&self, relative: &str, contents: &str) -> PathBuf {
        let path = self.root().join(relative);
        fs::create_dir_all(path.parent().expect("a parent folder")).expect("folder is created");
        fs::write(&path, contents).expect("the file is written");
        ubume_testkit::make_executable(&path);
        path
    }

    /// Runs a copy of the binary with nothing of the package beside
    /// it, and leaves only a shell and the system's sandbox on the search path: neither Node nor
    /// Bun can be found.
    #[cfg(unix)]
    pub fn install_without_node(&mut self) {
        let only = self.root().join("only");
        let alone = self.root().join("alone");
        for folder in [&only, &alone] {
            fs::create_dir_all(folder).expect("folder is created");
        }
        // A shell, and what the system confines commands with.
        for tool in ["sh", "bash", "sandbox-exec", "bwrap"] {
            let places = ["/bin", "/usr/bin"].map(|folder| Path::new(folder).join(tool));
            if let Some(found) = places.iter().find(|path| path.is_file()) {
                std::os::unix::fs::symlink(found, only.join(tool)).expect("the tool is linked");
            }
        }
        let copy = alone.join("ubume");
        let built = Path::new(env!("CARGO_BIN_EXE_ubume"));
        if fs::hard_link(built, &copy).is_err() {
            fs::copy(built, &copy).expect("the binary is copied");
        }
        self.binary = Some(copy);
        self.env.set("PATH", &only.display().to_string());
    }

    /// Puts a folder first on the search path.
    pub fn prepend_path(&mut self, dir: &Path) {
        let path = self.env.get("PATH").unwrap_or_default().to_string();
        self.env.set("PATH", &format!("{}:{path}", dir.display()));
    }

    /// The command line for `program` with the sandbox's environment, working folder and no
    /// standard input.
    pub fn command(&self, program: Program, args: &[&str]) -> Command {
        let mut command = match program {
            Program::Port => match &self.binary {
                Some(path) => Command::new(path),
                None => Command::new(env!("CARGO_BIN_EXE_ubume")),
            },
            Program::Reference(oracle) => {
                let mut node = Command::new(self.root().join("bin").join("node"));
                node.arg(oracle.join("bin/ubume.js"));
                node
            }
        };
        command
            .args(args)
            .env_clear()
            .envs(self.env.vars())
            .current_dir(self.workspace());
        command
    }

    /// Runs the binary of this repository to its end.
    pub fn run(&self, args: &[&str]) -> Finished {
        self.run_program(Program::Port, args, None)
    }

    pub fn run_program(&self, program: Program, args: &[&str], stdin: Option<&[u8]>) -> Finished {
        run_command(self.command(program, args), stdin)
    }
}

/// Runs `command` to its end, feeding `stdin` (or nothing) and killing it after [`LIMIT`].
pub fn run_command(mut command: Command, stdin: Option<&[u8]>) -> Finished {
    command
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().expect("the program starts");
    if let Some(bytes) = stdin {
        use std::io::Write;
        let mut pipe = child.stdin.take().expect("a stdin pipe");
        let _ = pipe.write_all(bytes);
    }
    let out = drain(child.stdout.take().expect("stdout"));
    let err = drain(child.stderr.take().expect("stderr"));
    let started = Instant::now();
    let code = loop {
        if let Some(status) = child.try_wait().expect("the child can be polled") {
            break status.code();
        }
        if started.elapsed() > LIMIT {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the command did not finish within {LIMIT:?}");
        }
        thread::sleep(Duration::from_millis(10));
    };
    Finished {
        code,
        stdout: out.join().expect("stdout is read"),
        stderr: err.join().expect("stderr is read"),
    }
}

fn drain(mut stream: impl Read + Send + 'static) -> thread::JoinHandle<String> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stream.read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).into_owned()
    })
}

/// Waits (up to a generous limit) until `condition` holds.
pub fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let started = Instant::now();
    while !condition() {
        assert!(started.elapsed() < LIMIT, "gave up waiting for {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

/// Sends a signal to a process we started, by id.
#[cfg(unix)]
pub fn signal(name: &str, pid: u32) -> bool {
    Command::new("kill")
        .arg(format!("-{name}"))
        .arg(pid.to_string())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// The JSON lines of a log file the fake tools append to.
pub fn log_entries(path: &Path) -> Vec<Value> {
    match fs::read_to_string(path) {
        Ok(text) => text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| ubume_json::from_str(line).expect("a log line is JSON"))
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// `value[a][b]…` with a string for each step, or `Null` when a step is missing.
pub fn at<'a>(value: &'a Value, path: &[&str]) -> &'a Value {
    path.iter().fold(value, |current, key| {
        current.get(*key).unwrap_or(&Value::Null)
    })
}
