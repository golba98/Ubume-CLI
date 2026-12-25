use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};

/// The path as the system calls take it, in the form that allows long paths.
fn wide(path: &Path) -> io::Result<Vec<u16>> {
    let absolute = std::path::absolute(path)?;
    let text: Vec<u16> = absolute.as_os_str().encode_wide().collect();
    let prefix = |ascii: &str| ascii.encode_utf16().collect::<Vec<u16>>();
    let mut long = if text.starts_with(&prefix(r"\\?\")) {
        Vec::new()
    } else if text.starts_with(&prefix(r"\\")) {
        prefix(r"\\?\UNC")
    } else {
        prefix(r"\\?\")
    };
    let skip = usize::from(long.len() == 7);
    long.extend_from_slice(&text[skip..]);
    long.push(0);
    Ok(long)
}

/// Gives the synced file `staged` the name `target`, which must be free.
pub(in crate::session) fn publish(staged: &Path, target: &Path) -> io::Result<()> {
    let (staged, target) = (wide(staged)?, wide(target)?);
    // SAFETY: both are NUL-terminated UTF-16 strings that live through the call.
    let moved = unsafe { MoveFileExW(staged.as_ptr(), target.as_ptr(), MOVEFILE_WRITE_THROUGH) };
    if moved == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Windows has no folder sync; the write-through move is the durable step.
pub(in crate::session) fn sync_dir(_folder: &Path) -> io::Result<()> {
    Ok(())
}
