//! The workspace root: how a folder path is spelled, compared and found.

use ubume_text::js;

use crate::host::Host;
use crate::path::{self, Flavor, is_windows_style_path};

/// The root part of `path` by the rules of `flavor`.
pub(crate) fn root_of(flavor: Flavor, path: &str) -> &str {
    match flavor {
        Flavor::Posix => path::posix::parse(path).root,
        Flavor::Win32 => path::win32::parse(path).root,
    }
}

/// Removes trailing slashes and backslashes, but never cuts into the first `root_units`
/// UTF-16 units.
pub(crate) fn strip_trailing_separators(text: &str, root_units: usize) -> &str {
    let mut stripped = text;
    while js::utf16_len(stripped) > root_units && stripped.ends_with(['/', '\\']) {
        stripped = &stripped[..stripped.len() - 1];
    }
    stripped
}

/// The plain spelling of a workspace root, without touching the filesystem: absolute, with
/// no trailing separator unless it is a filesystem root. A drive or network path is handled
/// by Windows rules on any platform. A value holding a line break or NUL is unsafe on a
/// command line, so the working directory is used in its place.
pub fn normalize_workspace_root(path_value: &str, host: &Host) -> String {
    let mut candidate = js::trim(path_value);
    if candidate.contains(['\n', '\r', '\0']) {
        candidate = &host.cwd;
    }
    let (resolved, flavor) = if is_windows_style_path(candidate) {
        (path::win32::normalize(candidate), Flavor::Win32)
    } else {
        (
            host.flavor().resolve(&host.cwd, &[candidate]),
            host.flavor(),
        )
    };
    let root_units = js::utf16_len(root_of(flavor, &resolved));
    strip_trailing_separators(&resolved, root_units).to_string()
}

/// A verbatim Windows path (`\\?\C:\x`, `\\?\UNC\server\share`) in its ordinary spelling.
/// Other paths are returned as they are.
pub fn strip_verbatim_prefix(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = path.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        path.to_string()
    }
}

/// The normalized root with symbolic links and aliases resolved when the folder exists, for
/// comparisons. Stored keys keep using [`normalize_workspace_root`].
pub fn canonical_workspace_root(value: &str, host: &Host) -> String {
    let normalized = normalize_workspace_root(value, host);
    match std::fs::canonicalize(&normalized) {
        Ok(real) => strip_verbatim_prefix(&real.to_string_lossy()),
        Err(_) => normalized,
    }
}

/// The workspace root of this run: `CODEX_WORKSPACE_ROOT` when set, else the working
/// directory.
pub fn resolve_workspace_root(host: &Host) -> String {
    for candidate in [
        host.env.get("CODEX_WORKSPACE_ROOT"),
        Some(host.cwd.as_str()),
    ]
    .into_iter()
    .flatten()
    {
        let value = js::trim(candidate);
        if !value.is_empty() {
            return canonical_workspace_root(value, host);
        }
    }
    normalize_workspace_root(&host.cwd, host)
}

/// Whether two paths name the same folder once normalized and resolved.
pub fn same_folder(left: &str, right: &str, host: &Host) -> bool {
    canonical_workspace_root(left, host) == canonical_workspace_root(right, host)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::{Env, Platform};

    fn host(cwd: &str) -> Host {
        Host::new(Platform::Linux, Env::new(Platform::Linux), "/home/me", cwd)
    }

    #[test]
    fn verbatim_windows_paths_get_their_ordinary_spelling() {
        assert_eq!(strip_verbatim_prefix(r"\\?\C:\Users\me"), r"C:\Users\me");
        assert_eq!(
            strip_verbatim_prefix(r"\\?\UNC\server\share\x"),
            r"\\server\share\x"
        );
        assert_eq!(strip_verbatim_prefix(r"C:\plain"), r"C:\plain");
        assert_eq!(strip_verbatim_prefix("/unix/path"), "/unix/path");
    }

    #[test]
    fn folders_are_compared_through_links() {
        let root = tempfile::tempdir().unwrap();
        let real = root.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let real = real.to_string_lossy().into_owned();
        let host = host(&real);
        assert!(same_folder(&real, &format!("{real}/"), &host));
        assert!(same_folder(".", &real, &host));
        assert!(!same_folder(&real, &root.path().to_string_lossy(), &host));
        #[cfg(unix)]
        {
            let link = root.path().join("link");
            std::os::unix::fs::symlink(&real, &link).unwrap();
            assert!(same_folder(&link.to_string_lossy(), &real, &host));
        }
        let mut env = Env::new(Platform::Linux);
        env.set("CODEX_WORKSPACE_ROOT", &format!("  {real}/  "));
        let configured = Host::new(Platform::Linux, env, "/home/me", "/elsewhere");
        assert_eq!(
            resolve_workspace_root(&configured),
            canonical_workspace_root(&real, &host)
        );
    }
}
