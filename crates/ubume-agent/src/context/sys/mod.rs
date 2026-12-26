//! A folder only the user can open, which must not exist yet (the reference's `mkdtemp`), and
//! whether a folder is one that nobody else can change.

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub(super) use unix::{create_private_dir, has_protected_ancestors, is_private};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(super) use windows::{create_private_dir, has_protected_ancestors, is_private};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_folder_nobody_else_can_write_to_is_private() {
        let folder = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            // Where the group may write by default, as on many Linux systems, it could swap
            // what lies in here.
            use std::os::unix::fs::PermissionsExt;
            let own = std::fs::Permissions::from_mode(0o700);
            std::fs::set_permissions(folder.path(), own).unwrap();
        }
        let new = folder.path().join("new");
        create_private_dir(&new).unwrap();
        let real = std::fs::canonicalize(&new).unwrap();
        assert!(is_private(&std::fs::metadata(&new).unwrap()));
        assert!(has_protected_ancestors(&real));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let open = std::fs::Permissions::from_mode(0o777);
            std::fs::set_permissions(&new, open.clone()).unwrap();
            assert!(!is_private(&std::fs::metadata(&new).unwrap()));
            // A child of it could be swapped by anyone.
            let child = new.join("child");
            create_private_dir(&child).unwrap();
            assert!(!has_protected_ancestors(
                &std::fs::canonicalize(&child).unwrap()
            ));
        }
    }

    #[test]
    fn a_folder_that_is_already_there_is_refused() {
        let folder = tempfile::tempdir().unwrap();
        let new = folder.path().join("new");
        create_private_dir(&new).unwrap();
        let again = create_private_dir(&new).unwrap_err();
        assert_eq!(again.kind(), std::io::ErrorKind::AlreadyExists);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&new).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0);
        }
    }
}
