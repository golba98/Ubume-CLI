//! Keeps development builds away from real data.
//!
//! Starting the application migrates old data, writes settings and reads the stores of other
//! tools. A build made while the port is being developed must never do that to the folders of
//! the person developing it, so a debug build starts only inside a sandbox: a folder that
//! holds a marker file and contains every folder the application would touch. Release builds
//! are not restricted.

use std::path::{Path, PathBuf};

use ubume_core::env::Env;

/// The variable naming the sandbox folder.
pub const SANDBOX_ENV: &str = "UBUME_DEV_SANDBOX";
/// The file a sandbox folder must hold.
pub const SANDBOX_MARKER: &str = ".ubume-dev-sandbox";
/// The folders the application reads and writes, each of which must lie inside the sandbox.
pub const ISOLATED_FOLDERS: [&str; 7] = [
    "HOME",
    "USERPROFILE",
    "CODEX_HOME",
    "UBUME_DATA_DIR",
    "UBUME_PLAN_DIR",
    "CLAUDE_CONFIG_DIR",
    "VIBE_HOME",
];

/// Why this environment is not a sandbox, or `None` when it is one.
pub fn isolation_problem(env: &Env) -> Option<String> {
    let Some(root) = env.get(SANDBOX_ENV).filter(|root| !root.is_empty()) else {
        return Some(format!(
            "{SANDBOX_ENV} is not set. A development build runs only inside a test sandbox."
        ));
    };
    let root = PathBuf::from(root);
    if !root.join(SANDBOX_MARKER).is_file() {
        return Some(format!(
            "{} does not hold a {SANDBOX_MARKER} file, so it is not a test sandbox.",
            root.display()
        ));
    }
    let real_root = root.canonicalize().unwrap_or_else(|_| root.clone());
    for name in ISOLATED_FOLDERS {
        let Some(value) = env.get(name).filter(|value| !value.is_empty()) else {
            return Some(format!(
                "{name} is not set, so it would fall back to a real folder."
            ));
        };
        let folder = Path::new(value);
        if !(folder.starts_with(&root) || folder.starts_with(&real_root)) {
            return Some(format!(
                "{name} is {value}, which is outside the sandbox {}.",
                root.display()
            ));
        }
    }
    None
}

/// The refusal a debug build prints, or `None` when it may start. Release builds always may.
pub fn refusal(env: &Env) -> Option<String> {
    if !cfg!(debug_assertions) {
        return None;
    }
    isolation_problem(env).map(|problem| {
        format!("ubume: this is a development build and will not touch real data.\n{problem}\n")
    })
}

#[cfg(test)]
mod tests {
    use ubume_core::Platform;

    use super::*;

    fn sandbox() -> (tempfile::TempDir, Env) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_string_lossy().into_owned();
        std::fs::write(dir.path().join(SANDBOX_MARKER), "").unwrap();
        let mut env = Env::new(Platform::current());
        env.set(SANDBOX_ENV, &root);
        for name in ISOLATED_FOLDERS {
            env.set(name, &format!("{root}/{}", name.to_lowercase()));
        }
        (dir, env)
    }

    #[test]
    fn a_complete_sandbox_is_accepted() {
        let (_dir, env) = sandbox();
        assert_eq!(isolation_problem(&env), None);
    }

    #[test]
    fn anything_less_is_refused() {
        let (dir, complete) = sandbox();

        let mut unnamed = complete.clone();
        unnamed.remove(SANDBOX_ENV);
        assert!(isolation_problem(&unnamed).unwrap().contains("is not set"));

        for name in ISOLATED_FOLDERS {
            let mut missing = complete.clone();
            missing.remove(name);
            assert!(
                isolation_problem(&missing).unwrap().starts_with(name),
                "{name}"
            );

            let mut outside = complete.clone();
            outside.set(name, "/somewhere/real");
            let problem = isolation_problem(&outside).unwrap();
            assert!(problem.contains("outside the sandbox"), "{problem}");
        }

        // A folder that merely shares the sandbox's name as a prefix is outside it.
        let mut sibling = complete.clone();
        sibling.set("HOME", &format!("{}-other/home", dir.path().display()));
        assert!(isolation_problem(&sibling).is_some());

        std::fs::remove_file(dir.path().join(SANDBOX_MARKER)).unwrap();
        assert!(
            isolation_problem(&complete)
                .unwrap()
                .contains("not a test sandbox")
        );
    }
}
