//! File identity and access lists on Windows.

use std::fs::{self, File, Metadata, OpenOptions, Permissions};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path, Prefix};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Security::{
    DACL_SECURITY_INFORMATION, GetFileSecurityW, PROTECTED_DACL_SECURITY_INFORMATION,
    SetFileSecurityW,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, GetFileInformationByHandle,
    ReplaceFileW,
};

/// The disk and the file number of what `path` names, following links.
pub(crate) fn identity(path: &Path) -> io::Result<(u64, u64)> {
    // No access is needed to ask, and the flag allows opening a folder.
    let file = OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    // SAFETY: the structure holds plain integers, for all of which zero is valid.
    let mut information: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: the handle belongs to `file`, which is open for the whole call, and
    // `information` is a valid structure the call fills in.
    let found = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &raw mut information) };
    if found == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((
        u64::from(information.dwVolumeSerialNumber),
        u64::from(information.nFileIndexHigh) << 32 | u64::from(information.nFileIndexLow),
    ))
}

/// A text that changes whenever the file is replaced or written.
pub(crate) fn version(path: &Path, metadata: &Metadata) -> io::Result<String> {
    let (disk, file) = identity(path)?;
    Ok(format!(
        "{disk}:{file}:{}:{}:{}",
        metadata.file_size(),
        metadata.last_write_time(),
        metadata.creation_time(),
    ))
}

/// Makes a folder. Who may enter it is up to the folder it is in.
pub(crate) fn create_private_dir(path: &Path) -> io::Result<()> {
    fs::create_dir(path)
}

/// Makes a file where there is none. Who may read it is up to the folder it is in, until
/// [`copy_access`] says otherwise.
pub(crate) fn create_private_file(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

/// The permissions of a file that the file replacing it gets.
pub(crate) fn kept_permissions(metadata: &Metadata) -> Permissions {
    metadata.permissions()
}

/// `path`, which is absolute and has no `.` or `..`, as the system takes it: in the form that
/// has no limit on its length. No link is followed for it.
fn wide(path: &Path) -> Vec<u16> {
    let text = path.as_os_str();
    let prefix = match path.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(_) => r"\\?\",
            Prefix::UNC(..) => r"\\?\UNC",
            _ => "",
        },
        _ => "",
    };
    // `\\server\share` becomes `\\?\UNC\server\share`.
    let skipped = usize::from(prefix.ends_with('C'));
    prefix
        .encode_utf16()
        .chain(text.encode_wide().skip(skipped))
        .chain([0])
        .collect()
}

/// Gives the empty file `to` the access list of `from`, and keeps it from getting entries of
/// the folder it is in. This comes before the content, so nobody reads what they could not.
pub(crate) fn copy_access(from: &Path, to: &Path) -> io::Result<()> {
    let (from, to) = (wide(from), wide(to));
    let mut needed = 0;
    // SAFETY: `from` ends with a zero. No bytes are offered, so the call only sets `needed`.
    unsafe {
        GetFileSecurityW(
            from.as_ptr(),
            DACL_SECURITY_INFORMATION,
            null_mut(),
            0,
            &raw mut needed,
        );
    }
    if needed == 0 {
        return Err(io::Error::last_os_error());
    }
    // A descriptor starts with integers of 32 bits, so it needs their alignment.
    let mut descriptor = vec![0_u32; (needed as usize).div_ceil(4)];
    // SAFETY: `descriptor` has room for the `needed` bytes the call may write.
    let read = unsafe {
        GetFileSecurityW(
            from.as_ptr(),
            DACL_SECURITY_INFORMATION,
            descriptor.as_mut_ptr().cast(),
            needed,
            &raw mut needed,
        )
    };
    if read == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `to` ends with a zero, and `descriptor` was filled in by the call above.
    let set = unsafe {
        SetFileSecurityW(
            to.as_ptr(),
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            descriptor.as_mut_ptr().cast(),
        )
    };
    if set == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Puts `replacement` in the place of the file `replaced`, which keeps its access list and its
/// other attributes.
pub(crate) fn replace(replacement: &Path, replaced: &Path) -> io::Result<()> {
    let (from, to) = (wide(replacement), wide(replaced));
    // SAFETY: both paths end with a zero; the other pointers may be null.
    let done = unsafe { ReplaceFileW(to.as_ptr(), from.as_ptr(), null(), 0, null(), null()) };
    if done != 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if error.kind() == io::ErrorKind::NotFound {
        // The file was removed in the meantime.
        return fs::rename(replacement, replaced);
    }
    Err(error)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The access list of `path` as bytes.
    fn access(path: &Path) -> Vec<u8> {
        let path = wide(path);
        let mut bytes = vec![0_u8; 4096];
        let mut needed = 0;
        // SAFETY: `path` ends with a zero and `bytes` has the length given.
        let read = unsafe {
            GetFileSecurityW(
                path.as_ptr(),
                DACL_SECURITY_INFORMATION,
                bytes.as_mut_ptr().cast(),
                4096,
                &raw mut needed,
            )
        };
        assert_ne!(read, 0, "{}", io::Error::last_os_error());
        bytes.truncate(needed as usize);
        // The first bytes hold flags that say how the list came about.
        bytes.split_off(4)
    }

    #[test]
    fn a_path_is_given_without_a_limit_on_its_length() {
        for (path, want) in [
            (r"C:\a\b", r"\\?\C:\a\b"),
            (r"\\server\share\b", r"\\?\UNC\server\share\b"),
            (r"\\?\C:\a", r"\\?\C:\a"),
        ] {
            let got = wide(Path::new(path));
            assert_eq!(String::from_utf16_lossy(&got), format!("{want}\0"));
        }
    }

    #[test]
    fn a_replaced_file_keeps_its_access_list() {
        let folder = tempfile::tempdir().unwrap();
        let (old, new) = (folder.path().join("old"), folder.path().join("new"));
        fs::write(&old, "old").unwrap();
        // Only the owner may read it, and the folder has no say.
        let user = std::env::var("USERNAME").unwrap();
        let status = std::process::Command::new("icacls")
            .arg(&old)
            .args(["/inheritance:r", "/grant:r", &format!("{user}:F")])
            .status()
            .unwrap();
        assert!(status.success());
        let wanted = access(&old);
        fs::write(&new, "").unwrap();
        assert_ne!(access(&new), wanted);
        copy_access(&old, &new).unwrap();
        assert_eq!(access(&new), wanted);
        fs::write(&new, "new").unwrap();
        replace(&new, &old).unwrap();
        assert_eq!(fs::read(&old).unwrap(), b"new");
        assert_eq!(access(&old), wanted);
        assert!(!new.exists());
    }
}
