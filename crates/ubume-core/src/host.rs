//! Where the app is running: the one value that replaces the process globals the reference
//! reads (platform, environment, home and working directory).

use crate::env::{Env, Platform};
use crate::path::Flavor;

/// The platform, environment, home directory and working directory of a run. Built once at
/// the entry point, and by hand in tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Host {
    pub platform: Platform,
    pub env: Env,
    /// The user's home directory; empty when it cannot be found.
    pub home: String,
    /// The working directory, absolute.
    pub cwd: String,
}

impl Host {
    /// The host this process runs on.
    pub fn current() -> Host {
        let env = Env::from_process();
        let home = home_dir(&env);
        let cwd = std::env::current_dir()
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default();
        Host {
            platform: Platform::current(),
            env,
            home,
            cwd,
        }
    }

    /// A host for tests: the given platform, environment and directories.
    pub fn new(platform: Platform, env: Env, home: &str, cwd: &str) -> Host {
        Host {
            platform,
            env,
            home: home.to_string(),
            cwd: cwd.to_string(),
        }
    }

    /// The path rules of this platform.
    pub fn flavor(&self) -> Flavor {
        if self.platform.is_windows() {
            Flavor::Win32
        } else {
            Flavor::Posix
        }
    }

    /// Joins path segments by this platform's rules.
    pub fn join(&self, parts: &[&str]) -> String {
        self.flavor().join(parts)
    }
}

/// The home directory for `env`: `USERPROFILE`, else `HOME`, else what the system reports.
/// A variable set to an empty value still wins, as in the reference.
pub fn home_dir(env: &Env) -> String {
    env.get("USERPROFILE")
        .or_else(|| env.get("HOME"))
        .map(str::to_string)
        .unwrap_or_else(|| {
            std::env::home_dir()
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_profile_variable_wins_over_home_even_when_empty() {
        let both = Env::from_pairs(
            Platform::Linux,
            [("USERPROFILE", "C:\\Users\\me"), ("HOME", "/home/me")],
        );
        let empty = Env::from_pairs(Platform::Linux, [("USERPROFILE", ""), ("HOME", "/home/me")]);
        let home = Env::from_pairs(Platform::Linux, [("HOME", "/home/me")]);
        assert_eq!(home_dir(&both), "C:\\Users\\me");
        assert_eq!(home_dir(&empty), "");
        assert_eq!(home_dir(&home), "/home/me");
        assert!(!home_dir(&Env::new(Platform::current())).is_empty());
    }

    #[test]
    fn paths_join_by_the_platform_rules() {
        let windows = Host::new(
            Platform::Win32,
            Env::new(Platform::Win32),
            "C:\\Users\\me",
            "C:\\work",
        );
        let linux = Host::new(
            Platform::Linux,
            Env::new(Platform::Linux),
            "/home/me",
            "/work",
        );
        assert_eq!(
            windows.join(&["C:\\Users\\me", ".codex"]),
            "C:\\Users\\me\\.codex"
        );
        assert_eq!(linux.join(&["/home/me", ".codex"]), "/home/me/.codex");
    }
}
