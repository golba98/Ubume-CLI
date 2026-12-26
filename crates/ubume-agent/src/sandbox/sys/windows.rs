//! Permissions for made-up identities and restricted tokens. Reference: `dsh-sandbox-windows-acl`
//! and the part of `dsh-win32-process` it uses. Every call is checked, and a command is never
//! started without the restricted token.

use std::ffi::{OsStr, OsString, c_void};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::ptr::{null, null_mut};

use sha2::{Digest, Sha256};
use windows_sys::Win32::Foundation::{
    CloseHandle, HANDLE, HANDLE_FLAG_INHERIT, HLOCAL, LocalFree, SetHandleInformation, WAIT_FAILED,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSidToSidW, EXPLICIT_ACCESS_W, GRANT_ACCESS, GetNamedSecurityInfoW,
    NO_MULTIPLE_TRUSTEE, REVOKE_ACCESS, SE_FILE_OBJECT, SetEntriesInAclW, SetNamedSecurityInfoW,
    TRUSTEE_IS_SID, TRUSTEE_IS_UNKNOWN, TRUSTEE_W,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACL, CONTAINER_INHERIT_ACE, CreateRestrictedToken, CreateWellKnownSid,
    DACL_SECURITY_INFORMATION, DISABLE_MAX_PRIVILEGE, EqualSid, GetAce, GetTokenInformation,
    LUA_TOKEN, OBJECT_INHERIT_ACE, PSECURITY_DESCRIPTOR, PSID, SID_AND_ATTRIBUTES,
    SetTokenInformation, TOKEN_ADJUST_DEFAULT, TOKEN_ASSIGN_PRIMARY, TOKEN_DEFAULT_DACL,
    TOKEN_DUPLICATE, TOKEN_GROUPS, TOKEN_INFORMATION_CLASS, TOKEN_QUERY, TokenDefaultDacl,
    TokenGroups, WRITE_RESTRICTED, WinWorldSid,
};
use windows_sys::Win32::System::Console::{
    GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetConsoleCtrlHandler,
};
use windows_sys::Win32::System::Environment::SetEnvironmentVariableW;
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_SUSPENDED, CreateProcessAsUserW, GetCurrentProcess, GetExitCodeProcess, INFINITE,
    OpenProcessToken, PROCESS_INFORMATION, ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOW,
    TerminateProcess, WaitForSingleObject,
};

use super::NOT_ENFORCED;

/// Writing, adding, changing attributes, deleting and deleting what is inside. Changing
/// permissions or the owner is not part of it, so a command cannot give itself more.
const WRITE_ACCESS: u32 = 0x0011_0156;

/// Every access to a file (`FILE_ALL_ACCESS`).
const ALL_ACCESS: u32 = 0x001F_01FF;

/// Marks the identity of the current logon among a token's groups (`SE_GROUP_LOGON_ID`).
const LOGON_GROUP: u32 = 0xC000_0000;

/// The most bytes an identity has (`SECURITY_MAX_SID_SIZE`).
const MAX_SID_BYTES: u32 = 68;

/// Lets others read and write the file while it is open, but not delete it.
const SHARE_READ_AND_WRITE: u32 = 3;

/// Only Linux can confine a running process like this.
pub(crate) fn restrict_files(
    _read_only: &[OsString],
    _read_write: &[OsString],
) -> Result<bool, String> {
    Err(NOT_ENFORCED.to_string())
}

/// Whether `path` is a folder a program can be started in.
pub(crate) fn can_enter(path: &str) -> bool {
    std::path::Path::new(path).is_dir()
}

/// Windows cannot turn a process into another program.
pub(crate) fn replace_process(_program: &OsStr, _arguments: &[OsString]) -> io::Error {
    io::Error::from(io::ErrorKind::Unsupported)
}

fn wide(text: &str) -> Vec<u16> {
    OsStr::new(text).encode_wide().chain([0]).collect()
}

/// The failure `code` of the call `name`.
fn failure(name: &str, code: u32, detail: &str) -> String {
    format!("{name} failed (Win32 {code}): {detail}")
}

/// The failure of the call `name` that was made last.
fn last_failure(name: &str, detail: &str) -> String {
    let code = io::Error::last_os_error().raw_os_error().unwrap_or(0);
    failure(name, code.cast_unsigned(), detail)
}

/// Memory the system allocated with `LocalAlloc`.
struct Local(*mut c_void);

impl Drop for Local {
    fn drop(&mut self) {
        // SAFETY: the pointer came from a call that hands out `LocalAlloc` memory, or is null,
        // which the call accepts, and nothing uses it after this.
        unsafe { LocalFree(self.0 as HLOCAL) };
    }
}

/// An open handle that belongs to its holder.
struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle is open and belongs to this value alone.
        unsafe { CloseHandle(self.0) };
    }
}

/// The identity a text such as `S-1-4-7-9` names.
fn parse_sid(sid: &str) -> Result<Local, String> {
    let mut parsed: PSID = null_mut();
    let text = wide(sid);
    // SAFETY: `text` ends with a zero and both pointers are valid for the call.
    if unsafe { ConvertStringSidToSidW(text.as_ptr(), &raw mut parsed) } == 0 {
        return Err(last_failure("ConvertStringSidToSidW", sid));
    }
    if parsed.is_null() {
        return Err(failure("ConvertStringSidToSidW", 0, sid));
    }
    Ok(Local(parsed))
}

/// Holds the lock for changing the permissions of `folder` until the file is closed. The
/// harness uses the same files, so the two do not undo each other's changes.
fn lock_permissions(folder: &str) -> Result<File, String> {
    let digest = Sha256::digest(folder.to_lowercase().as_bytes());
    let name: String = digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let locks = std::env::temp_dir().join("dsh-acl-locks");
    let path = locks.join(format!("{name}.lock"));
    let locked = || {
        std::fs::create_dir_all(&locks)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(SHARE_READ_AND_WRITE)
            .open(&path)?;
        file.lock()?;
        Ok(file)
    };
    locked().map_err(|error: io::Error| format!("{}: {error}", path.display()))
}

/// The permissions of a folder, and the memory they lie in.
struct Permissions {
    list: *mut ACL,
    _memory: Local,
}

fn read_permissions(folder: &str) -> Result<Permissions, String> {
    let path = wide(folder);
    let mut list: *mut ACL = null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: `path` ends with a zero, the two result pointers are valid, and the parts that are
    // not asked for may be null.
    let code = unsafe {
        GetNamedSecurityInfoW(
            path.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &raw mut list,
            null_mut(),
            &raw mut descriptor,
        )
    };
    if code != 0 {
        return Err(failure("GetNamedSecurityInfoW", code, folder));
    }
    Ok(Permissions {
        list,
        _memory: Local(descriptor),
    })
}

/// An entry for `sid` that files and folders inside take over.
fn entry(sid: PSID, mode: i32, access: u32) -> EXPLICIT_ACCESS_W {
    EXPLICIT_ACCESS_W {
        grfAccessPermissions: access,
        grfAccessMode: mode,
        grfInheritance: CONTAINER_INHERIT_ACE | OBJECT_INHERIT_ACE,
        Trustee: TRUSTEE_W {
            pMultipleTrustee: null_mut(),
            MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_UNKNOWN,
            ptstrName: sid.cast(),
        },
    }
}

/// `list` with `change` made to it.
fn merged(list: *const ACL, change: &EXPLICIT_ACCESS_W, detail: &str) -> Result<Local, String> {
    let mut result: *mut ACL = null_mut();
    // SAFETY: `change` is one entry whose identity is alive, `list` is a valid list or null,
    // and the call returns new memory.
    let code = unsafe { SetEntriesInAclW(1, change, list, &raw mut result) };
    if code != 0 || result.is_null() {
        return Err(failure("SetEntriesInAclW", code, detail));
    }
    Ok(Local(result.cast()))
}

fn change_permissions(
    folder: &str,
    current: &Permissions,
    change: &EXPLICIT_ACCESS_W,
) -> Result<(), String> {
    let list = merged(current.list, change, folder)?;
    let path = wide(folder);
    // SAFETY: `path` ends with a zero, `list` is a valid list, and the parts that do not change
    // may be null.
    let code = unsafe {
        SetNamedSecurityInfoW(
            path.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            list.0.cast(),
            null(),
        )
    };
    if code != 0 {
        return Err(failure("SetNamedSecurityInfoW", code, folder));
    }
    Ok(())
}

/// Whether `current` already has exactly the entry [`allow_writes`] adds.
fn already_allowed(current: &Permissions, sid: PSID) -> bool {
    if current.list.is_null() {
        return false;
    }
    // SAFETY: the list is valid while `current` lives.
    let count = unsafe { (*current.list).AceCount };
    (0..u32::from(count)).any(|index| {
        let mut found: *mut c_void = null_mut();
        // SAFETY: the list is valid and `index` is below its number of entries.
        if unsafe { GetAce(current.list, index, &raw mut found) } == 0 || found.is_null() {
            return false;
        }
        let allowed: *const ACCESS_ALLOWED_ACE = found.cast();
        // SAFETY: every entry starts with a header.
        let header = unsafe { (*allowed).Header };
        // Type 0 allows. Only then does the entry have a mask and an identity after the header.
        header.AceType == 0
            && u32::from(header.AceFlags) == CONTAINER_INHERIT_ACE | OBJECT_INHERIT_ACE
            // SAFETY: an entry of this type has a mask.
            && unsafe { (*allowed).Mask } == WRITE_ACCESS
            // SAFETY: the identity of an entry of this type starts at `SidStart`, and `sid` is
            // a valid identity.
            && unsafe { EqualSid((&raw const (*allowed).SidStart).cast_mut().cast(), sid) } != 0
    })
}

/// Lets the identity `sid` write to `folder` and everything in it. Does nothing when it already
/// may: putting the permission on every file again would take long.
pub(crate) fn allow_writes(folder: &str, sid: &str) -> Result<(), String> {
    let sid = parse_sid(sid)?;
    let _lock = lock_permissions(folder)?;
    let current = read_permissions(folder)?;
    if already_allowed(&current, sid.0) {
        return Ok(());
    }
    change_permissions(folder, &current, &entry(sid.0, GRANT_ACCESS, WRITE_ACCESS))
}

/// Takes every permission of the identity `sid` for `folder` away.
pub(crate) fn revoke_writes(folder: &str, sid: &str) -> Result<(), String> {
    let sid = parse_sid(sid)?;
    let _lock = lock_permissions(folder)?;
    let current = read_permissions(folder)?;
    if current.list.is_null() {
        return Ok(());
    }
    change_permissions(folder, &current, &entry(sid.0, REVOKE_ACCESS, 0))
}

/// The token this process runs with.
fn own_token() -> Result<Handle, String> {
    let access = TOKEN_ASSIGN_PRIMARY | TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ADJUST_DEFAULT;
    let mut token: HANDLE = null_mut();
    // SAFETY: the first call returns a constant for this process, and `token` is valid for the
    // result.
    if unsafe { OpenProcessToken(GetCurrentProcess(), access, &raw mut token) } == 0 {
        return Err(last_failure("OpenProcessToken", "this process"));
    }
    Ok(Handle(token))
}

/// Something the system knows about `token`, in memory aligned for its structures.
fn token_information(
    token: &Handle,
    class: TOKEN_INFORMATION_CLASS,
    detail: &str,
) -> Result<Vec<u64>, String> {
    let mut needed = 0u32;
    // SAFETY: with no memory given, the call only writes the size it needs.
    unsafe { GetTokenInformation(token.0, class, null_mut(), 0, &raw mut needed) };
    if needed == 0 {
        return Err(last_failure("GetTokenInformation", detail));
    }
    let mut memory = vec![0u64; (needed as usize).div_ceil(size_of::<u64>())];
    // SAFETY: `memory` has at least `needed` bytes.
    let read = unsafe {
        GetTokenInformation(
            token.0,
            class,
            memory.as_mut_ptr().cast(),
            needed,
            &raw mut needed,
        )
    };
    if read == 0 {
        return Err(last_failure("GetTokenInformation", detail));
    }
    Ok(memory)
}

/// The identity of this logon, which the window system needs. It points into `groups`.
fn logon_sid(groups: &[u64]) -> Result<PSID, String> {
    let start: *const TOKEN_GROUPS = groups.as_ptr().cast();
    // SAFETY: `groups` holds what the system returned for `TokenGroups`, which starts with the
    // count and has that many entries.
    let entries: &[SID_AND_ATTRIBUTES] = unsafe {
        let count = (*start).GroupCount as usize;
        std::slice::from_raw_parts((&raw const (*start).Groups).cast(), count)
    };
    entries
        .iter()
        .find(|group| !group.Sid.is_null() && group.Attributes & LOGON_GROUP == LOGON_GROUP)
        .map(|group| group.Sid)
        .ok_or_else(|| {
            let count = entries.len();
            format!("no logon SID found among {count} token groups")
        })
}

/// The identity that stands for everyone.
fn everyone() -> Result<Vec<u32>, String> {
    let mut size = MAX_SID_BYTES;
    let mut memory = vec![0u32; MAX_SID_BYTES.div_ceil(4) as usize];
    // SAFETY: `memory` has `size` bytes, the most an identity can have.
    let made = unsafe {
        CreateWellKnownSid(
            WinWorldSid,
            null_mut(),
            memory.as_mut_ptr().cast(),
            &raw mut size,
        )
    };
    if made == 0 {
        return Err(last_failure("CreateWellKnownSid", "everyone"));
    }
    Ok(memory)
}

/// A token that may only write where this logon, everyone or one of `writable` may.
fn restricted_token(writable: &[Local]) -> Result<Handle, String> {
    let own = own_token()?;
    let groups = token_information(&own, TokenGroups, "TokenGroups")?;
    let mut world = everyone()?;
    let world: PSID = world.as_mut_ptr().cast();
    let sids: Vec<SID_AND_ATTRIBUTES> = [logon_sid(&groups)?, world]
        .into_iter()
        .chain(writable.iter().map(|sid| sid.0))
        .map(|sid| SID_AND_ATTRIBUTES {
            Sid: sid,
            Attributes: 0,
        })
        .collect();
    let mut token: HANDLE = null_mut();
    // SAFETY: `sids` holds as many entries as the call is told, each with a living identity.
    let made = unsafe {
        CreateRestrictedToken(
            own.0,
            DISABLE_MAX_PRIVILEGE | LUA_TOKEN | WRITE_RESTRICTED,
            0,
            null(),
            0,
            null(),
            u32::try_from(sids.len()).unwrap_or(0),
            sids.as_ptr(),
            &raw mut token,
        )
    };
    if made == 0 || token.is_null() {
        let detail = format!("restricting SIDs: {}", sids.len());
        return Err(last_failure("CreateRestrictedToken", &detail));
    }
    let token = Handle(token);
    // What the command creates without permissions of its own, such as a pipe for a program it
    // starts, has to be writable for it again.
    let own_objects = writable.last().map_or(world, |sid| sid.0);
    let memory = token_information(&token, TokenDefaultDacl, "TokenDefaultDacl")?;
    // SAFETY: `memory` holds what the system returned for `TokenDefaultDacl`.
    let current = unsafe { (*memory.as_ptr().cast::<TOKEN_DEFAULT_DACL>()).DefaultDacl };
    if current.is_null() {
        return Err("the token carries no default DACL to extend".to_string());
    }
    let change = entry(own_objects, GRANT_ACCESS, ALL_ACCESS);
    let list = merged(current, &change, "default DACL merge")?;
    let information = TOKEN_DEFAULT_DACL {
        DefaultDacl: list.0.cast(),
    };
    // SAFETY: the pointer and the size describe `information`, whose list is alive.
    let set = unsafe {
        SetTokenInformation(
            token.0,
            TokenDefaultDacl,
            (&raw const information).cast(),
            size_of::<TOKEN_DEFAULT_DACL>() as u32,
        )
    };
    if set == 0 {
        return Err(last_failure("SetTokenInformation", "TokenDefaultDacl"));
    }
    Ok(token)
}

/// A group of processes that ends when its handle is closed, so also when this process ends.
fn job() -> Result<Handle, String> {
    // SAFETY: both arguments may be null.
    let job = unsafe { CreateJobObjectW(null(), null()) };
    if job.is_null() {
        return Err(last_failure("CreateJobObjectW", ""));
    }
    let job = Handle(job);
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: the pointer and the size describe `limits`.
    let set = unsafe {
        SetInformationJobObject(
            job.0,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    };
    if set == 0 {
        return Err(last_failure("SetInformationJobObject", ""));
    }
    Ok(job)
}

/// This process's standard streams, which a program started now takes over. Dropping it makes
/// them private again.
struct SharedStreams([HANDLE; 3]);

impl SharedStreams {
    fn new() -> Result<SharedStreams, String> {
        let mut shared = SharedStreams([null_mut(); 3]);
        let streams = [
            (STD_INPUT_HANDLE, "stdin"),
            (STD_OUTPUT_HANDLE, "stdout"),
            (STD_ERROR_HANDLE, "stderr"),
        ];
        for (index, (which, name)) in streams.into_iter().enumerate() {
            // SAFETY: the call takes a constant and returns a handle this process keeps.
            let handle = unsafe { GetStdHandle(which) };
            if handle.is_null() {
                return Err(last_failure("GetStdHandle", name));
            }
            // SAFETY: `handle` is this process's own stream.
            if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) }
                == 0
            {
                return Err(last_failure("SetHandleInformation", name));
            }
            shared.0[index] = handle;
        }
        Ok(shared)
    }
}

impl Drop for SharedStreams {
    fn drop(&mut self) {
        for handle in self.0.iter().filter(|handle| !handle.is_null()) {
            // SAFETY: `handle` is this process's own stream, which is still open.
            unsafe { SetHandleInformation(*handle, HANDLE_FLAG_INHERIT, 0) };
        }
    }
}

/// Starts `command_line` with `token`, in a job of its own, and returns the process and the job.
fn start(token: &Handle, program: &str, command_line: &str) -> Result<(Handle, Handle), String> {
    let folder = std::env::current_dir().map_err(|error| error.to_string())?;
    let folder = folder.to_string_lossy();
    let job = job()?;
    let mut line = wide(command_line);
    let directory = wide(&folder);
    let mut process = PROCESS_INFORMATION::default();
    let created = {
        let streams = SharedStreams::new()?;
        let [input, output, error] = streams.0;
        let startup = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            dwFlags: STARTF_USESTDHANDLES,
            hStdInput: input,
            hStdOutput: output,
            hStdError: error,
            ..STARTUPINFOW::default()
        };
        // SAFETY: the texts end with a zero, `line` may be changed by the call, `startup` and
        // `process` are valid, and the parts left out may be null.
        let created = unsafe {
            CreateProcessAsUserW(
                token.0,
                null(),
                line.as_mut_ptr(),
                null(),
                null(),
                1,
                CREATE_SUSPENDED,
                null(),
                directory.as_ptr(),
                &raw const startup,
                &raw mut process,
            )
        };
        // Before the streams are made private again, which would replace the error.
        if created == 0 {
            Err(last_failure(
                "CreateProcessAsUserW",
                &format!("command: {program}, cwd: {folder}"),
            ))
        } else {
            Ok(())
        }
    };
    created?;
    if process.hProcess.is_null() || process.hThread.is_null() {
        return Err("CreateProcessAsUserW returned no process".to_string());
    }
    let (child, thread) = (Handle(process.hProcess), Handle(process.hThread));
    let detail = format!("pid {}", process.dwProcessId);
    // The command is still waiting to start: it only runs once it belongs to the job.
    // SAFETY: both handles are open.
    if unsafe { AssignProcessToJobObject(job.0, child.0) } == 0 {
        let problem = last_failure("AssignProcessToJobObject", &detail);
        // SAFETY: `child` is the process that was just created.
        unsafe { TerminateProcess(child.0, 1) };
        return Err(problem);
    }
    // SAFETY: `thread` is the waiting thread of the new process.
    if unsafe { ResumeThread(thread.0) } == u32::MAX {
        // Closing the job ends the process.
        return Err(last_failure("ResumeThread", &detail));
    }
    Ok((child, job))
}

/// Runs `command_line` so that it may only write where one of the identities `writable` may,
/// the last of which also owns what it creates, and waits for it. Its temporary files go to
/// `temp`. `program` is only named in messages. Returns the exit code.
pub(crate) fn run_restricted(
    program: &str,
    command_line: &str,
    writable: &[String],
    temp: Option<&str>,
) -> Result<i32, String> {
    // Ctrl+C is for the command. This process has to stay to pass its exit code on.
    // SAFETY: without a handler function the call only sets a flag of this process.
    if unsafe { SetConsoleCtrlHandler(None, 1) } == 0 {
        return Err(last_failure("SetConsoleCtrlHandler", ""));
    }
    let writable: Vec<Local> = writable
        .iter()
        .map(|sid| parse_sid(sid))
        .collect::<Result<_, _>>()?;
    let token = restricted_token(&writable)?;
    if let Some(temp) = temp {
        let value = wide(temp);
        for name in ["TMP", "TEMP"] {
            let name_text = wide(name);
            // SAFETY: both texts end with a zero. This process has only one thread.
            if unsafe { SetEnvironmentVariableW(name_text.as_ptr(), value.as_ptr()) } == 0 {
                return Err(last_failure("SetEnvironmentVariableW", name));
            }
        }
    }
    let (child, _job) = start(&token, program, command_line)?;
    // SAFETY: `child` is an open process handle.
    if unsafe { WaitForSingleObject(child.0, INFINITE) } == WAIT_FAILED {
        return Err(last_failure("WaitForSingleObject", program));
    }
    let mut code = 0u32;
    // SAFETY: `child` is an open process handle and `code` is valid for the result.
    if unsafe { GetExitCodeProcess(child.0, &raw mut code) } == 0 {
        return Err(last_failure("GetExitCodeProcess", program));
    }
    Ok(code.cast_signed())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SID: &str = "S-1-4-7-9";

    #[test]
    fn a_permission_is_added_once_and_taken_back() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().to_string_lossy().into_owned();
        let sid = parse_sid(SID).unwrap();
        let allowed = || already_allowed(&read_permissions(&path).unwrap(), sid.0);
        assert!(!allowed());
        allow_writes(&path, SID).unwrap();
        assert!(allowed());
        allow_writes(&path, SID).unwrap();
        assert!(allowed());
        revoke_writes(&path, SID).unwrap();
        assert!(!allowed());
    }

    #[test]
    fn a_text_that_is_no_identity_is_an_error() {
        assert!(parse_sid("nobody").is_err());
        assert!(allow_writes("C:\\ubume-missing", SID).is_err());
    }

    #[test]
    fn a_restricted_token_can_be_made_for_both_modes() {
        assert!(restricted_token(&[]).is_ok());
        let sids = [parse_sid(SID).unwrap(), parse_sid("S-1-4-7-9-1").unwrap()];
        assert!(restricted_token(&sids).is_ok());
    }

    #[test]
    fn a_missing_folder_cannot_be_entered() {
        assert!(can_enter("C:\\"));
        assert!(!can_enter("C:\\ubume-missing"));
        let error = replace_process(OsStr::new("cmd"), &[]);
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        assert!(restrict_files(&[], &[]).is_err());
    }
}
