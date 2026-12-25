//! Windows: the two pipes are handed over as the C runtime's descriptors 3 and 4, which is how
//! Node passes `stdio` to Playwright's Chromium; only those handles are inherited, and the
//! process lives in a job that ends everything with it.

use std::fs::File;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT,
    CreateProcessW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
    InitializeProcThreadAttributeList, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION,
    ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOEXW, TerminateProcess,
    UpdateProcThreadAttribute, WaitForSingleObject,
};

use super::{Spawn, Spawned};

/// The C runtime's marks for an open descriptor and for a pipe.
const FOPEN: u8 = 0x01;
const FPIPE: u8 = 0x08;
const FDEV: u8 = 0x40;

/// The folder's access comes from the temporary folder, which belongs to the user.
pub(in crate::browser::engine) fn create_private_dir(path: &Path) -> io::Result<()> {
    std::fs::create_dir(path)
}

/// A pipe whose end for the child may be inherited.
fn pipe(child_reads: bool) -> io::Result<(OwnedHandle, OwnedHandle)> {
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: null_mut(),
        bInheritHandle: 1,
    };
    let (mut read, mut write): (HANDLE, HANDLE) = (null_mut(), null_mut());
    // SAFETY: both handles are valid places to write to and `attributes` outlives the call.
    if unsafe { CreatePipe(&raw mut read, &raw mut write, &raw const attributes, 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the system has just returned both handles and nothing else owns them.
    let (read, write) = unsafe {
        (
            OwnedHandle::from_raw_handle(read),
            OwnedHandle::from_raw_handle(write),
        )
    };
    let (child, parent) = if child_reads {
        (read, write)
    } else {
        (write, read)
    };
    // SAFETY: the handle is open and owned here.
    if unsafe { SetHandleInformation(parent.as_raw_handle(), HANDLE_FLAG_INHERIT, 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((child, parent))
}

pub(in crate::browser::engine) fn spawn(what: &Spawn<'_>) -> io::Result<Spawned> {
    let (child_reads, parent_writes) = pipe(true)?;
    let (child_writes, parent_reads) = pipe(false)?;
    let (child_errors, parent_errors) = pipe(false)?;
    let nul = File::options().read(true).write(true).open("NUL")?;
    let nul = OwnedHandle::from(nul);
    // SAFETY: the handle is open and owned here.
    if unsafe { SetHandleInformation(nul.as_raw_handle(), HANDLE_FLAG_INHERIT, 1) } == 0 {
        return Err(io::Error::last_os_error());
    }

    let descriptors: [(u8, HANDLE); 5] = [
        (FOPEN | FDEV, nul.as_raw_handle()),
        (FOPEN | FDEV, nul.as_raw_handle()),
        (FOPEN | FPIPE, child_errors.as_raw_handle()),
        (FOPEN | FPIPE, child_reads.as_raw_handle()),
        (FOPEN | FPIPE, child_writes.as_raw_handle()),
    ];
    // The C runtime's block: the count, a byte of marks for each, then the handles.
    let mut block = Vec::new();
    block.extend_from_slice(&(descriptors.len() as u32).to_le_bytes());
    block.extend(descriptors.iter().map(|(mark, _)| *mark));
    for (_, handle) in descriptors {
        block.extend_from_slice(&(handle as usize).to_le_bytes());
    }

    let inherited: [HANDLE; 4] = [
        nul.as_raw_handle(),
        child_errors.as_raw_handle(),
        child_reads.as_raw_handle(),
        child_writes.as_raw_handle(),
    ];
    let attributes = Attributes::new(&inherited)?;

    // SAFETY: an all-zero start-up record is valid; the fields that matter are set below.
    let mut startup: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = nul.as_raw_handle();
    startup.StartupInfo.hStdOutput = nul.as_raw_handle();
    startup.StartupInfo.hStdError = child_errors.as_raw_handle();
    startup.StartupInfo.cbReserved2 = block.len() as u16;
    startup.StartupInfo.lpReserved2 = block.as_mut_ptr();
    startup.lpAttributeList = attributes.pointer();

    let program = wide(what.program);
    let mut line = wide(&command_line(what.program, what.args));
    let environment = environment_block(what.env);
    // SAFETY: an all-zero record is a valid place for the call to write to.
    let mut information: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: every string ends in a zero and outlives the call, the environment block ends in
    // two, `line` may be written to, and `startup` and what it points to are alive.
    let started = unsafe {
        CreateProcessW(
            program.as_ptr(),
            line.as_mut_ptr(),
            null(),
            null(),
            1,
            CREATE_SUSPENDED
                | CREATE_NEW_PROCESS_GROUP
                | CREATE_NO_WINDOW
                | CREATE_UNICODE_ENVIRONMENT
                | EXTENDED_STARTUPINFO_PRESENT,
            environment.as_ptr().cast(),
            null(),
            (&raw const startup).cast(),
            &raw mut information,
        )
    };
    if started == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the system has just returned both handles and nothing else owns them.
    let (process, thread) = unsafe {
        (
            OwnedHandle::from_raw_handle(information.hProcess),
            OwnedHandle::from_raw_handle(information.hThread),
        )
    };
    // The process starts suspended so that it is in the job before it can start another.
    let job = match job_for(&process) {
        Ok(job) => job,
        Err(error) => {
            // SAFETY: the handle is the process that was just started.
            unsafe { TerminateProcess(process.as_raw_handle(), 1) };
            return Err(error);
        }
    };
    // SAFETY: the handle is the first thread of that process.
    if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
        let error = io::Error::last_os_error();
        // SAFETY: the handle is the job made above.
        unsafe { TerminateJobObject(job.as_raw_handle(), 1) };
        return Err(error);
    }
    Ok(Spawned {
        process: Process {
            id: information.dwProcessId,
            process,
            job,
            ended: false,
        },
        to_child: Box::new(File::from(parent_writes)),
        from_child: Box::new(File::from(parent_reads)),
        errors: Box::new(File::from(parent_errors)),
    })
}

fn job_for(process: &OwnedHandle) -> io::Result<OwnedHandle> {
    // SAFETY: no attributes and no name; the call returns a new handle or null.
    let job = unsafe { CreateJobObjectW(null(), null()) };
    if job.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the system has just returned this handle and nothing else owns it.
    let job = unsafe { OwnedHandle::from_raw_handle(job) };
    // SAFETY: an all-zero record sets no limit; one is set below.
    let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: the record is valid and its size is given.
    let set = unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    };
    // SAFETY: both handles are open.
    if set == 0
        || unsafe { AssignProcessToJobObject(job.as_raw_handle(), process.as_raw_handle()) } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(job)
}

/// The list that names the only handles the child inherits.
struct Attributes {
    // Whole words, for the alignment the list needs.
    memory: Vec<usize>,
}

impl Attributes {
    fn new(handles: &[HANDLE]) -> io::Result<Attributes> {
        let mut size = 0;
        // SAFETY: the first call only reports the size the list needs.
        unsafe { InitializeProcThreadAttributeList(null_mut(), 1, 0, &raw mut size) };
        let mut memory = vec![0usize; size.div_ceil(size_of::<usize>())];
        // SAFETY: the memory is at least as large as the call asked for.
        if unsafe {
            InitializeProcThreadAttributeList(memory.as_mut_ptr().cast(), 1, 0, &raw mut size)
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let attributes = Attributes { memory };
        // SAFETY: the list is initialised and `handles` outlives the start of the process.
        let added = unsafe {
            UpdateProcThreadAttribute(
                attributes.pointer(),
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                handles.as_ptr().cast(),
                size_of_val(handles),
                null_mut(),
                null(),
            )
        };
        if added == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(attributes)
    }

    fn pointer(&self) -> *mut core::ffi::c_void {
        self.memory.as_ptr().cast_mut().cast()
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: the list was initialised in `new` and is deleted once.
        unsafe { DeleteProcThreadAttributeList(self.pointer()) };
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// The arguments as one line, quoted so that the C runtime reads them back as they were.
fn command_line(program: &str, args: &[String]) -> String {
    let mut line = String::new();
    for argument in std::iter::once(program).chain(args.iter().map(String::as_str)) {
        if !line.is_empty() {
            line.push(' ');
        }
        if !argument.is_empty() && !argument.contains([' ', '\t', '"']) {
            line.push_str(argument);
            continue;
        }
        line.push('"');
        let mut slashes = 0;
        for character in argument.chars() {
            if character == '\\' {
                slashes += 1;
            } else {
                // Backslashes before a quote are doubled, and the quote gets one of its own.
                if character == '"' {
                    line.extend(std::iter::repeat_n('\\', slashes + 1));
                }
                slashes = 0;
            }
            line.push(character);
        }
        line.extend(std::iter::repeat_n('\\', slashes));
        line.push('"');
    }
    line
}

/// `NAME=value` pairs, each ended by a zero, in the order Windows wants, ended by another.
fn environment_block(env: &[(String, String)]) -> Vec<u16> {
    let mut pairs: Vec<&(String, String)> = env.iter().collect();
    pairs.sort_by_key(|(name, _)| name.to_uppercase());
    let mut block = Vec::new();
    for (name, value) in pairs {
        block.extend(format!("{name}={value}").encode_utf16());
        block.push(0);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    block
}

pub(in crate::browser::engine) struct Process {
    id: u32,
    process: OwnedHandle,
    job: OwnedHandle,
    ended: bool,
}

impl Process {
    pub fn id(&self) -> u32 {
        self.id
    }

    /// Whether the process ends within `time`.
    pub fn wait(&mut self, time: Duration) -> bool {
        let milliseconds = u32::try_from(time.as_millis()).unwrap_or(u32::MAX - 1);
        // SAFETY: the handle is open and owned here.
        self.ended
            || unsafe { WaitForSingleObject(self.process.as_raw_handle(), milliseconds) }
                == WAIT_OBJECT_0
    }

    /// Ends the whole job and waits for the process.
    pub fn end(&mut self) {
        if self.ended {
            return;
        }
        // SAFETY: the handle is the job made at the start.
        unsafe { TerminateJobObject(self.job.as_raw_handle(), 1) };
        self.wait(Duration::from_secs(10));
        self.ended = true;
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader};

    use super::*;

    #[test]
    fn a_line_quotes_what_needs_it() {
        let args = [
            "a b".to_string(),
            "c\\\"d".to_string(),
            "e\\".to_string(),
            String::new(),
        ];
        assert_eq!(command_line("x y", &args), r#""x y" "a b" "c\\\"d" e\ """#);
    }

    #[test]
    fn a_started_program_is_ended_with_its_job() {
        let args = [
            "/c".to_string(),
            "echo ready 1>&2 & ping -n 30 127.0.0.1 >nul".to_string(),
        ];
        let env: Vec<(String, String)> = std::env::vars().collect();
        let program = std::env::var("ComSpec").expect("the command interpreter");
        let mut child = spawn(&Spawn {
            program: &program,
            args: &args,
            env: &env,
        })
        .expect("cmd starts");
        let mut line = String::new();
        BufReader::new(&mut child.errors)
            .read_line(&mut line)
            .expect("a line");
        assert_eq!(line.trim(), "ready");
        assert!(!child.process.wait(Duration::from_millis(20)));
        child.process.end();
        assert!(child.process.wait(Duration::ZERO));
    }
}
