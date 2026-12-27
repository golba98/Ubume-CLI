//! A throwaway home for running the app (ours or the reference) without touching the real one.

use std::fs;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

/// Host tools the app's own launcher and shell commands may need.
const TOOLS: [&str; 5] = ["node", "bun", "git", "python3", "sh"];
/// Provider command names that must never resolve inside the sandbox.
const PROVIDERS: [&str; 6] = ["codex", "claude", "gemini", "agy", "antigravity", "vibe"];
/// The file that marks a folder as a test sandbox; the binary's debug builds look for it.
const SANDBOX_MARKER: &str = ".ubume-dev-sandbox";
/// A port nothing listens on, so any network attempt fails at once.
const REFUSING_PROXY: &str = "http://127.0.0.1:9";

fn find_on_path(name: &str, path: &str) -> Option<PathBuf> {
    path.split(':')
        .map(|dir| Path::new(dir).join(name))
        .find(|candidate| candidate.is_file())
}

/// A temporary root holding a home, app data, provider homes and a project directory, with
/// the environment that points a process at them. Removed when dropped.
pub struct IsolatedEnv {
    root: PathBuf,
    env: Vec<(String, String)>,
    _guard: TempDir,
}

impl Default for IsolatedEnv {
    fn default() -> Self {
        Self::new()
    }
}

impl IsolatedEnv {
    /// Creates the directories and a settings file that turns the update check off. No
    /// provider is reachable: provider executables point at missing files, the search path
    /// holds only trusted tools and system directories, and proxies refuse connections.
    pub fn new() -> Self {
        let guard = tempfile::Builder::new()
            .prefix("ubume-test-")
            .tempdir()
            .expect("a temporary directory");
        let root = guard
            .path()
            .canonicalize()
            .expect("the temporary directory resolves");
        let home = root.join("home");
        // Development builds of the binary start only inside a folder holding this marker.
        fs::write(root.join(SANDBOX_MARKER), "").expect("the sandbox marker is written");
        for dir in ["home", "data", "plans", "project", "bin"] {
            fs::create_dir_all(root.join(dir)).expect("sandbox directories are created");
        }
        fs::write(
            home.join(".ubume-settings.json"),
            r#"{"updateCheck":{"enabled":false}}"#,
        )
        .expect("settings are written");

        let host_path = std::env::var("PATH").unwrap_or_default();
        for tool in TOOLS {
            if let Some(found) = find_on_path(tool, &host_path) {
                let target = found.canonicalize().unwrap_or(found);
                #[cfg(unix)]
                std::os::unix::fs::symlink(&target, root.join("bin").join(tool))
                    .expect("a tool is linked");
                #[cfg(not(unix))]
                let _ = target;
            }
        }
        let path = format!("{}:/usr/bin:/bin", root.join("bin").display());
        for provider in PROVIDERS {
            assert!(
                find_on_path(provider, &path).is_none(),
                "{provider} resolves on the sandbox path"
            );
        }

        let dir = |name: &str| root.join(name).display().to_string();
        let home_dir = |name: &str| home.join(name).display().to_string();
        let mut env: Vec<(String, String)> = [
            ("PATH", path.clone()),
            ("TERM", "xterm-256color".into()),
            ("LANG", "C.UTF-8".into()),
            ("TZ", "UTC".into()),
            ("HOME", dir("home")),
            ("USERPROFILE", dir("home")),
            ("XDG_CONFIG_HOME", home_dir(".config")),
            ("XDG_DATA_HOME", home_dir(".local/share")),
            ("XDG_CACHE_HOME", home_dir(".cache")),
            ("XDG_STATE_HOME", home_dir(".local/state")),
            ("UBUME_DATA_DIR", dir("data")),
            ("UBUME_PLAN_DIR", dir("plans")),
            ("CODEX_HOME", dir("codex")),
            ("CLAUDE_CONFIG_DIR", dir("claude")),
            ("GEMINI_CLI_HOME", dir("gemini")),
            ("VIBE_HOME", dir("vibe")),
            ("UBUME_DEV_SANDBOX", root.display().to_string()),
            ("UBUME_DEV_MODE", "0".into()),
            ("BUN_RUNTIME_TRANSPILER_CACHE_PATH", "0".into()),
            ("NO_PROXY", "127.0.0.1,localhost,::1".into()),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_string(), value))
        .collect();
        for name in [
            "HTTPS_PROXY",
            "https_proxy",
            "HTTP_PROXY",
            "http_proxy",
            "ALL_PROXY",
        ] {
            env.push((name.into(), REFUSING_PROXY.into()));
        }
        for provider in ["CODEX", "CLAUDE", "AGY", "GEMINI", "VIBE"] {
            env.push((
                format!("{provider}_EXECUTABLE"),
                dir(&format!("missing-{}", provider.to_lowercase())),
            ));
        }
        Self {
            root,
            env,
            _guard: guard,
        }
    }

    /// Picks the level `high` in Codex's `config.toml`, as a person does, for the tests
    /// beside the reference: it always sends that level, and Ubume sends one only once it is
    /// picked. A `config.toml` that is there is kept below the new line.
    pub fn pick_high_level(&self) {
        let folder = self.root.join("codex");
        fs::create_dir_all(&folder).expect("Codex's folder is created");
        let file = folder.join("config.toml");
        let kept = fs::read_to_string(&file).unwrap_or_default();
        if !kept.contains("model_reasoning_effort") {
            fs::write(&file, format!("model_reasoning_effort = \"high\"\n{kept}"))
                .expect("config.toml is written");
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    /// The directory the app is started in.
    pub fn project(&self) -> PathBuf {
        self.root.join("project")
    }

    /// Sets or replaces a variable.
    pub fn set(&mut self, name: &str, value: &str) {
        self.env.retain(|(existing, _)| existing != name);
        self.env.push((name.to_string(), value.to_string()));
    }

    /// Removes a variable.
    pub fn unset(&mut self, name: &str) {
        self.env.retain(|(existing, _)| existing != name);
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.env
            .iter()
            .find(|(existing, _)| existing == name)
            .map(|(_, value)| value.as_str())
    }

    /// The whole environment, for a process started with nothing inherited.
    pub fn vars(&self) -> Vec<(&str, &str)> {
        self.env
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect()
    }
}
