//! Decides whether a file tool may write a file. Reference: `dsh-fs-sandbox`.
//!
//! The path comes from a model, the code around it is ours: resolving the path and requiring
//! the result to lie in a writable folder is the whole check. It is made again right before each
//! write, on the target that is then written, so a link changed in between is seen. What this
//! cannot stop is a link swapped between the check and the system call; code a model runs is
//! held by the shell sandbox, not by this.

use std::path::Path;

use ubume_core::Host;

use super::{FsError, FsErrorCode, FsTarget, is_missing, resolve, sys};
use crate::sandbox::{SandboxMode, SandboxPolicy};

/// The target a write must use, or the refusal. The answer is resolved afresh, so it may differ
/// from `target` when a link has changed since.
pub fn writable_target(
    host: &Host,
    target: &FsTarget,
    policy: &SandboxPolicy,
) -> Result<FsTarget, FsError> {
    let refusal = || {
        FsError::new(
            FsErrorCode::SandboxDenied,
            format!(
                "cannot write \"{}\": file access denied under {} mode",
                target.display_path, policy.mode
            ),
        )
    };
    match policy.mode {
        SandboxMode::DangerFullAccess => Ok(target.clone()),
        SandboxMode::ReadOnly => Err(refusal()),
        SandboxMode::WorkspaceWrite => {
            let fresh = resolve(host, &host.cwd, &target.display_path)?;
            for root in policy.writable_roots(host) {
                if is_under(host, &fresh.key, &root)? {
                    return Ok(fresh);
                }
            }
            Err(refusal())
        }
    }
}

/// Whether the resolved `path` is `root` or lies below it. When the spellings differ, the
/// folders above `path` are compared with `root` by identity: Windows has short names, and names
/// that differ only in case.
fn is_under(host: &Host, path: &str, root: &str) -> Result<bool, FsError> {
    let flavor = host.flavor();
    let separator = if host.platform.is_windows() {
        '\\'
    } else {
        '/'
    };
    let comparable = |path: &str| {
        if host.platform.is_windows() {
            path.to_lowercase()
        } else {
            path.to_string()
        }
    };
    let (below, above) = (comparable(path), comparable(root));
    let prefix = if above.ends_with(separator) {
        above.clone()
    } else {
        format!("{above}{separator}")
    };
    if below == above || below.starts_with(&prefix) {
        return Ok(true);
    }
    let identity = |path: &str| match sys::identity(Path::new(path)) {
        Ok(identity) => Ok(Some(identity)),
        Err(error) if is_missing(&error) => Ok(None),
        Err(error) => Err(FsError::io(&error, "stat", path)),
    };
    let Some(wanted) = identity(root)? else {
        return Ok(false);
    };
    let mut folder = path.to_string();
    loop {
        if identity(&folder)? == Some(wanted) {
            return Ok(true);
        }
        let parent = flavor.dirname(&folder).to_string();
        if parent == folder {
            return Ok(false);
        }
        folder = parent;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::real_path;

    /// A workspace beside a folder that is not writable. The host's temporary folder is a third
    /// one, so that the folder the test runs in is not writable by itself.
    struct Place {
        _keep: tempfile::TempDir,
        host: Host,
        workspace: String,
        outside: String,
    }

    fn place() -> Option<Place> {
        // Everything below `/tmp` is writable by the policy, so the test needs another folder.
        let base = std::env::current_dir().unwrap().join("../../target");
        std::fs::create_dir_all(&base).unwrap();
        let keep = tempfile::tempdir_in(&base).unwrap();
        let root = real_path(&keep.path().to_string_lossy()).unwrap();
        if real_path("/tmp").is_ok_and(|tmp| root.starts_with(&format!("{tmp}/"))) {
            ubume_testkit::skip("the build folder lies below /tmp, which every session may write");
            return None;
        }
        let mut host = Host::current();
        for name in ["workspace", "outside", "temporary"] {
            std::fs::create_dir(Path::new(&root).join(name)).unwrap();
        }
        let temporary = host.join(&[&root, "temporary"]);
        for name in ["TMPDIR", "TEMP", "TMP"] {
            host.env.set(name, &temporary);
        }
        Some(Place {
            workspace: host.join(&[&root, "workspace"]),
            outside: host.join(&[&root, "outside"]),
            host,
            _keep: keep,
        })
    }

    impl Place {
        fn check(&self, mode: SandboxMode, path: &str) -> Result<FsTarget, FsError> {
            let policy = SandboxPolicy {
                mode,
                workspace_root: self.workspace.clone(),
            };
            let target = resolve(&self.host, &self.workspace, path)?;
            writable_target(&self.host, &target, &policy)
        }
    }

    #[test]
    fn read_only_refuses_every_write() {
        let Some(place) = place() else { return };
        for path in ["file", "/tmp/file", &place.outside] {
            let error = place.check(SandboxMode::ReadOnly, path).unwrap_err();
            assert_eq!(error.code, FsErrorCode::SandboxDenied);
            assert!(
                error
                    .message
                    .ends_with("file access denied under read-only mode")
            );
        }
    }

    #[test]
    fn workspace_write_allows_the_workspace_and_the_temporary_folder_only() {
        let Some(place) = place() else { return };
        let mode = SandboxMode::WorkspaceWrite;
        let temporary = place.host.env.get("TMPDIR").unwrap().to_string();
        let temporary = place.host.join(&[&temporary, "file"]);
        for path in ["file", "new/deep/file", ".git/config", temporary.as_str()] {
            assert!(place.check(mode, path).is_ok(), "{path}");
        }
        let sibling = format!("{}-other/file", place.workspace);
        let outside = place.host.join(&[&place.outside, "file"]);
        for path in [
            "../outside/file",
            "../file",
            "new/../../file",
            sibling.as_str(),
            outside.as_str(),
        ] {
            let error = place.check(mode, path).unwrap_err();
            assert_eq!(error.code, FsErrorCode::SandboxDenied, "{path}");
        }
    }

    #[test]
    fn full_access_is_not_fenced() {
        let Some(place) = place() else { return };
        assert!(
            place
                .check(SandboxMode::DangerFullAccess, "../outside/file")
                .is_ok()
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_workspace_is_refused_even_when_it_appears_later() {
        use std::os::unix::fs::symlink;

        let Some(place) = place() else { return };
        let link = Path::new(&place.workspace).join("link");
        let policy = SandboxPolicy {
            mode: SandboxMode::WorkspaceWrite,
            workspace_root: place.workspace.clone(),
        };
        // Resolved while it was an ordinary folder, then replaced by a link.
        std::fs::create_dir(&link).unwrap();
        let target = resolve(&place.host, &place.workspace, "link/file").unwrap();
        assert!(writable_target(&place.host, &target, &policy).is_ok());
        std::fs::remove_dir(&link).unwrap();
        symlink(&place.outside, &link).unwrap();
        let error = writable_target(&place.host, &target, &policy).unwrap_err();
        assert_eq!(error.code, FsErrorCode::SandboxDenied);
    }

    /// A link to a file that does not exist cannot be resolved, so the target is the link itself.
    /// That is inside the workspace, and safe only because a write replaces what stands at the
    /// key and never follows it.
    #[cfg(unix)]
    #[test]
    fn a_link_to_a_missing_file_outside_names_the_link_itself() {
        use std::os::unix::fs::symlink;

        let Some(place) = place() else { return };
        let link = Path::new(&place.workspace).join("link");
        symlink(Path::new(&place.outside).join("new"), &link).unwrap();
        let target = place.check(SandboxMode::WorkspaceWrite, "link").unwrap();
        assert_eq!(target.key, link.to_string_lossy());
    }

    #[cfg(unix)]
    #[test]
    fn a_workspace_reached_through_a_link_is_the_same_folder() {
        use std::os::unix::fs::symlink;

        let Some(place) = place() else { return };
        let alias = format!("{}/alias", place.outside);
        symlink(&place.workspace, &alias).unwrap();
        let policy = SandboxPolicy {
            mode: SandboxMode::WorkspaceWrite,
            workspace_root: alias.clone(),
        };
        let target = resolve(&place.host, &alias, "file").unwrap();
        assert_eq!(target.key, format!("{}/file", place.workspace));
        assert!(writable_target(&place.host, &target, &policy).is_ok());
    }
}
