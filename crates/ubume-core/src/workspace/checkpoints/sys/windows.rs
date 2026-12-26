//! Windows permission bits and file identity, following libuv: a file is read-only or
//! read-write, shown as `0o444` or `0o666`, and the change time comes from the file's basic
//! information.

use std::fs::{File, Metadata, OpenOptions};
use std::io;
use std::os::windows::io::AsRawHandle;
use std::path::Path;

use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO, FileBasicInfo, GetFileInformationByHandle,
    GetFileInformationByHandleEx,
};

/// Opens `path` for writing, creating it read-only when `mode` lacks the owner's write bit.
/// With `exclusive` an existing file is an error; otherwise it is truncated.
pub(crate) fn create_file(path: &Path, mode: u32, exclusive: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true);
    if exclusive {
        options.create_new(true);
    } else {
        options.create(true).truncate(true);
    }
    let file = options.open(path)?;
    if mode & 0o200 == 0 {
        let mut permissions = file.metadata()?.permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(path, permissions)?;
    }
    Ok(file)
}

/// Makes `path` read-only when `mode` lacks the owner's write bit, writable otherwise.
pub(crate) fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    let mut permissions = std::fs::metadata(path)?.permissions();
    permissions.set_readonly(mode & 0o200 == 0);
    std::fs::set_permissions(path, permissions)
}

/// The permission bits libuv reports: `0o444` for a read-only file, else `0o666`.
pub(crate) fn mode_bits(metadata: &Metadata) -> u32 {
    if metadata.permissions().readonly() {
        0o444
    } else {
        0o666
    }
}

/// Nanoseconds since 1970 of a FILETIME count of 100-nanosecond ticks since 1601.
fn filetime_nanos(ticks: i64) -> i128 {
    (i128::from(ticks) - 116_444_736_000_000_000) * 100
}

/// `ino:size:mtimeNs:ctimeNs` of `path`: the file index, size, last write time and change
/// time.
pub(crate) fn stat_revision(path: &Path) -> io::Result<String> {
    let file = File::open(path)?;
    let handle = file.as_raw_handle();
    // SAFETY: an all-zero BY_HANDLE_FILE_INFORMATION is a valid value of that plain-data
    // structure.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: `handle` is an open file handle owned by `file`, which outlives the call, and
    // `info` is a writable structure of the type the call fills.
    if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: an all-zero FILE_BASIC_INFO is a valid value of that plain-data structure.
    let mut basic: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: as above; the size passed is the size of `basic`, which the call fills.
    let read = unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileBasicInfo,
            (&mut basic as *mut FILE_BASIC_INFO).cast(),
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    if read == 0 {
        return Err(io::Error::last_os_error());
    }
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    let size = (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow);
    Ok(format!(
        "{index}:{size}:{}:{}",
        filetime_nanos(basic.LastWriteTime),
        filetime_nanos(basic.ChangeTime),
    ))
}

/// The modification time and size of a file. Windows metadata carries no change time or
/// inode without opening the file, so the modification time stands in for the change time.
pub(crate) fn file_identity(metadata: &Metadata) -> super::FileIdentity {
    use std::os::windows::fs::MetadataExt;
    let mtime_ms = (metadata.last_write_time() as f64 - 116_444_736_000_000_000.0) / 10_000.0;
    super::FileIdentity {
        mtime_ms,
        ctime_ms: mtime_ms,
        size: metadata.file_size(),
        ino: 0,
    }
}
