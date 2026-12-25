//! The shell tools, background jobs and the job tools: what the reference says in the same
//! places, and what real commands do.

mod support;

use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use ubume_agent::event::NewEvent;
use ubume_agent::fs::Observations;
use ubume_agent::jobs::{
    JobEnd, JobOutcome, JobRegistry, JobSnapshot, JobSpec, JobStatus, JobWork, completion_notice,
    completion_summary,
};
use ubume_agent::message::ContentBlock;
use ubume_agent::sandbox::shell::ShellSandbox;
use ubume_agent::sandbox::{ApprovalOutcome, Approver, SandboxMode, SandboxPolicy};
use ubume_agent::tool::schema::violations;
use ubume_agent::tool::{EventLog, SessionContext, SpillStore, Tool, ToolCall, ToolError};
use ubume_agent::tools::jobs::{JOBS_PROMPT, job_tools};
use ubume_agent::tools::shell::render::{
    ProcessRead, RunResult, SandboxFacts, StreamOutput, process_outcome, render_process_read,
    render_result,
};
use ubume_agent::tools::shell::{
    BASH_PROMPT, PWSH_PROMPT, ShellLimits, ShellServices, command_env, shell_tool, shell_tool_with,
};
use ubume_core::clock::SystemClock;
use ubume_core::{CancelToken, Env, Host, Platform};
use ubume_json::{Object, Value, json};
use ubume_testkit::{Report, skip};

/// This package's program, which answers to the launcher's argument like `ubume` does.
const PROGRAM: &str = env!("CARGO_BIN_EXE_ubume-agent");

const SESSION: &str = "session";

/// Long enough for anything here to happen on a busy machine.
const PATIENCE: Duration = Duration::from_secs(10);

struct Answers {
    outcome: Mutex<ApprovalOutcome>,
    asked: Mutex<Vec<String>>,
}

impl Approver for Answers {
    fn request(
        &self,
        _session_id: &str,
        tool: &str,
        _call_id: &str,
        reason: Option<&str>,
        _cancel: &CancelToken,
    ) -> ApprovalOutcome {
        let asked = format!("{tool}: {}", reason.unwrap_or(""));
        self.asked.lock().unwrap().push(asked);
        *self.outcome.lock().unwrap()
    }
}

struct Nothing;

impl EventLog for Nothing {
    fn append(&self, _event: NewEvent) -> Result<u64, String> {
        Ok(0)
    }
}

impl SpillStore for Nothing {
    fn save(&self, _: &str, _: &str, _: &str) -> Result<String, String> {
        Err("not kept".to_string())
    }
}

/// A workspace beside a folder outside it, and everything a shell tool needs. They are not
/// under a temporary folder, because those may be written to.
struct Site {
    jobs: Arc<JobRegistry>,
    tool: Arc<dyn Tool>,
    session: SessionContext,
    answers: Arc<Answers>,
    services: Arc<ShellServices>,
    root: PathBuf,
    _guard: tempfile::TempDir,
}

/// The limits tests run under: the reference's, with a short grace.
fn limits() -> ShellLimits {
    ShellLimits {
        grace: Duration::from_millis(300),
        ..ShellLimits::new(Platform::current())
    }
}

impl Site {
    /// None where there is no bash to run.
    fn new(mode: SandboxMode, limits: ShellLimits) -> Option<Site> {
        Site::with(mode, limits, |_| {}, Platform::current())
    }

    fn with(
        mode: SandboxMode,
        limits: ShellLimits,
        change: impl FnOnce(&mut Env),
        confines_as: Platform,
    ) -> Option<Site> {
        if Platform::current().is_windows() {
            skip("these commands are for bash");
            return None;
        }
        let guard = tempfile::Builder::new()
            .prefix("ubume-shell-")
            .tempdir_in("/var/tmp")
            .unwrap();
        let root = guard.path().canonicalize().unwrap();
        for folder in ["work/sub", "outside", "temp"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        let text = |path: PathBuf| path.to_string_lossy().into_owned();
        let mut env = Env::from_process();
        env.set("TMPDIR", &text(root.join("temp")));
        change(&mut env);
        let work = text(root.join("work"));
        let host = Host::new(Platform::current(), env.clone(), &text(root.clone()), &work);
        let confining = Host::new(confines_as, env, &text(root.clone()), &work);
        let sandbox = Arc::new(ShellSandbox::new(confining, PROGRAM.to_string()));
        let jobs = Arc::new(JobRegistry::new(Arc::new(SystemClock)));
        let services = Arc::new(ShellServices {
            sandbox,
            jobs: Arc::clone(&jobs),
            dsh_home: "/dsh".to_string(),
            session_file: Arc::new(|id| Some(format!("/dsh/{id}.jsonl"))),
        });
        let answers = Arc::new(Answers {
            outcome: Mutex::new(ApprovalOutcome::Rejected),
            asked: Mutex::default(),
        });
        let session = SessionContext {
            id: SESSION.to_string(),
            host: host.clone(),
            cwd: work.clone(),
            policy: SandboxPolicy {
                mode,
                workspace_root: work,
            },
            observations: Observations::default(),
            vision: false,
            approver: Arc::clone(&answers) as Arc<dyn Approver>,
            log: Arc::new(Nothing),
            spill: Arc::new(Nothing),
        };
        Some(Site {
            tool: shell_tool_with(&host, Arc::clone(&services), limits),
            jobs,
            session,
            answers,
            services,
            root,
            _guard: guard,
        })
    }

    /// Full access, so that nothing about the machine's sandbox matters.
    fn open(limits: ShellLimits) -> Option<Site> {
        Site::new(SandboxMode::DangerFullAccess, limits)
    }

    fn call(&self, tool: &dyn Tool, arguments: Value, cancel: &CancelToken) -> Ran {
        let call = ToolCall {
            id: "call",
            session: &self.session,
            cancel,
        };
        let output = tool.execute(arguments.as_object().unwrap(), &call)?;
        assert_eq!(output.meta, None);
        match output.content.as_slice() {
            [ContentBlock::Text { text }] => Ok(support::without_launcher_note(text)),
            other => panic!("not one text: {other:?}"),
        }
    }

    /// Calls the shell tool with `command` and whatever else is given.
    fn shell(&self, command: &str, more: Value) -> Ran {
        let mut arguments = json!({ "command": command, "description": "Test" });
        let extra = more.as_object().cloned().unwrap_or_default();
        arguments.as_object_mut().unwrap().extend(extra);
        self.call(self.tool.as_ref(), arguments, &CancelToken::new())
    }

    fn run(&self, command: &str) -> String {
        self.shell(command, json!({})).unwrap()
    }

    fn job(&self, name: &str, arguments: Value) -> Ran {
        let tools = job_tools(Arc::clone(&self.jobs));
        let tool = tools.iter().find(|tool| tool.schema().name == name);
        self.call(tool.unwrap().as_ref(), arguments, &CancelToken::new())
    }

    fn can_confine(&self) -> bool {
        let policy = self.session.policy.with_mode(SandboxMode::ReadOnly);
        let argv = vec!["true".to_string()];
        match self.services.sandbox.confine(&policy, SESSION, argv) {
            Ok(_) => true,
            Err(refused) => {
                skip(&format!("no shell sandbox here: {}", refused.message));
                false
            }
        }
    }

    /// The process number a command wrote to the file `name` in the workspace.
    fn pid(&self, name: &str) -> String {
        let file = self.root.join("work").join(name);
        let mut pid = String::new();
        until("a process number", || {
            pid = std::fs::read_to_string(&file).unwrap_or_default();
            pid.ends_with('\n')
        });
        pid.trim().to_string()
    }

    fn files(&self, folder: &str) -> Vec<String> {
        let entries = std::fs::read_dir(self.root.join(folder)).unwrap();
        let mut names: Vec<String> = entries
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

type Ran = Result<String, ToolError>;

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !done() {
        assert!(Instant::now() < deadline, "waited too long for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Whether the process still runs. One that only waits to be collected does not.
fn running(pid: &str) -> bool {
    let found = Command::new("ps")
        .args(["-o", "stat=", "-p", pid])
        .output()
        .unwrap();
    let state = String::from_utf8_lossy(&found.stdout);
    !state.trim().is_empty() && !state.trim().starts_with('Z')
}

/// Waits for the process to be gone. It was signalled; the system may still be at it.
fn ends(pid: &str) {
    until(&format!("process {pid} to end"), || !running(pid));
}

/// What `ls` shows of who may do what.
fn mode_of(path: &str) -> String {
    let listed = Command::new("ls").args(["-ld", path]).output().unwrap();
    String::from_utf8_lossy(&listed.stdout)[..10].to_string()
}

/// The path after `full output: ` in a result.
fn spill_paths(text: &str) -> Vec<&str> {
    let found = text.split("full output: ").skip(1);
    found.map(|rest| rest.split(']').next().unwrap()).collect()
}

#[test]
fn the_exit_code_and_both_outputs_come_back() {
    let Some(site) = Site::open(limits()) else {
        return;
    };
    assert_eq!(
        site.run("echo hi; echo err >&2; exit 3"),
        "hi\n[stderr]\nerr\n[exit code: 3]"
    );
    assert_eq!(site.run("printf out; printf err >&2"), "out\n[stderr]\nerr");
    assert_eq!(site.run("true"), "(no output)");
    assert_eq!(site.run("exit 1"), "(no output)\n[exit code: 1]");
    assert_eq!(
        site.run("kill -KILL $$"),
        "(no output)\n[killed by signal: SIGKILL]"
    );
    // Its input is empty.
    assert_eq!(site.run("cat; echo end"), "end\n");
}

#[test]
fn bytes_that_are_no_utf_8_are_replaced() {
    let Some(site) = Site::open(limits()) else {
        return;
    };
    assert_eq!(
        site.run("printf '\\377ok\\200\\342\\202'"),
        "\u{fffd}ok\u{fffd}\u{fffd}"
    );
}

#[test]
fn a_long_output_keeps_its_end_and_is_saved_whole_for_this_user_only() {
    let Some(site) = Site::open(limits()) else {
        return;
    };
    let text = site.run("printf start; head -c 100000 /dev/zero | tr '\\0' a; printf end");
    let path = spill_paths(&text)[0].to_string();
    let kept = format!("{}end", "a".repeat(64_000 - 3));
    assert_eq!(
        text,
        format!("{kept}\n[output truncated; full output: {path}]")
    );
    let saved = std::fs::read_to_string(&path).unwrap();
    assert_eq!(saved, format!("start{}end", "a".repeat(100_000)));
    assert_eq!(mode_of(&path), "-rw-------");
    let (folder, name) = path.rsplit_once('/').unwrap();
    assert_eq!(mode_of(folder), "drwx------");
    let temp = site.root.join("temp").to_string_lossy().into_owned();
    assert!(
        folder.starts_with(&format!("{temp}/dsh-subprocess-")),
        "{folder}"
    );
    assert!(name.starts_with(&format!("dsh-subprocess-{}-", std::process::id())));
    assert!(name.ends_with("-stdout.log"), "{name}");
}

#[test]
fn an_output_longer_than_its_file_may_be_is_not_saved() {
    let small = ShellLimits {
        max_output_bytes: 100,
        max_spill_bytes: 1000,
        ..limits()
    };
    let Some(site) = Site::open(small) else {
        return;
    };
    // The file is there after the first piece and has to go with the second.
    let text = site
        .run("head -c 500 /dev/zero | tr '\\0' a; sleep 0.1; head -c 600 /dev/zero | tr '\\0' b");
    assert_eq!(
        text,
        format!(
            "{}\n[output truncated; full output: (unavailable)]",
            "b".repeat(100)
        )
    );
    for folder in site.files("temp") {
        assert_eq!(site.files(&format!("temp/{folder}")), Vec::<String>::new());
    }
}

#[test]
fn an_output_that_cannot_be_saved_still_comes_back() {
    let small = ShellLimits {
        max_output_bytes: 100,
        ..limits()
    };
    let Some(site) = Site::open(small) else {
        return;
    };
    // The folder for long outputs is gone, so no file can be made for this one.
    std::fs::remove_dir(site.root.join("temp")).unwrap();
    assert_eq!(
        site.run("head -c 500 /dev/zero | tr '\\0' a; printf end"),
        format!(
            "{}end\n[output truncated; full output: (unavailable)]",
            "a".repeat(97)
        )
    );
}

#[test]
fn a_command_with_a_nul_byte_does_not_run() {
    let Some(site) = Site::open(limits()) else {
        return;
    };
    let refused = site.shell("touch ran\0", json!({})).unwrap_err();
    assert!(refused.message.contains("nul byte"), "{refused:?}");
    assert!(!site.root.join("work/ran").exists());
}

#[test]
fn a_command_past_its_time_is_ended() {
    let Some(site) = Site::open(limits()) else {
        return;
    };
    let ran = site.shell(
        "echo $$ > pid; echo one; sleep 30",
        json!({ "timeoutMs": 3000 }),
    );
    assert_eq!(
        ran.unwrap(),
        "one\n[timed out after 3000ms]\n[killed by signal: SIGTERM]"
    );
    ends(&site.pid("pid"));
}

#[test]
fn the_time_a_model_names_is_capped() {
    let short = ShellLimits {
        default_timeout_ms: 400.0,
        max_timeout_ms: 500.0,
        ..limits()
    };
    let Some(site) = Site::open(short) else {
        return;
    };
    let ran = site
        .shell("sleep 30", json!({ "timeoutMs": 1e12 }))
        .unwrap();
    assert!(ran.contains("[timed out after 500ms]"), "{ran}");
    let ran = site.run("sleep 30");
    assert!(ran.contains("[timed out after 400ms]"), "{ran}");
}

#[test]
fn a_cancelled_command_is_ended_and_the_call_fails() {
    let Some(site) = Site::open(limits()) else {
        return;
    };
    let cancel = CancelToken::new();
    let ran = std::thread::scope(|scope| {
        scope.spawn(|| {
            site.pid("pid");
            cancel.cancel();
        });
        let arguments = json!({ "command": "echo $$ > pid; sleep 30", "description": "d" });
        site.call(site.tool.as_ref(), arguments, &cancel)
    });
    let error = ran.unwrap_err();
    assert_eq!(error.message, "tool call aborted");
    assert_eq!(error.info, Some(("AbortError", "ABORTED")));
    assert_eq!(cancel.callback_count(), 0);
    ends(&site.pid("pid"));

    // A call cancelled before its command starts starts nothing.
    let arguments = json!({ "command": "touch ran", "description": "d" });
    let error = site
        .call(site.tool.as_ref(), arguments, &cancel)
        .unwrap_err();
    assert_eq!(error.message, "tool call aborted");
    assert!(!site.root.join("work/ran").exists());
}

#[test]
fn a_command_that_ignores_the_request_to_end_is_made_to() {
    let Some(site) = Site::open(limits()) else {
        return;
    };
    let ran = site.shell(
        "trap '' TERM; echo $$ > pid; sleep 30",
        json!({ "timeoutMs": 3000 }),
    );
    assert_eq!(
        ran.unwrap(),
        "(no output)\n[timed out after 3000ms]\n[killed by signal: SIGKILL]"
    );
    ends(&site.pid("pid"));
}

#[test]
fn a_program_left_behind_does_not_hold_the_call_and_ends_with_the_tool() {
    let Some(mut site) = Site::open(limits()) else {
        return;
    };
    let started = Instant::now();
    assert_eq!(site.run("sleep 30 & echo $! > pid; echo done"), "done\n");
    assert!(started.elapsed() < PATIENCE);
    let pid = site.pid("pid");
    // The reference leaves it running until its process service is disposed of.
    assert!(running(&pid));
    site.tool = shell_tool(&site.session.host, Arc::clone(&site.services));
    ends(&pid);
}

#[test]
fn what_a_command_started_ends_with_it() {
    let Some(site) = Site::open(limits()) else {
        return;
    };
    let ran = site.shell(
        "sleep 30 & echo $! > pid; sleep 30",
        json!({ "timeoutMs": 500 }),
    );
    assert!(ran.unwrap().contains("[timed out after 500ms]"));
    ends(&site.pid("pid"));
}

#[test]
fn nothing_is_left_running_once_the_jobs_and_the_tool_are_closed() {
    let Some(site) = Site::open(limits()) else {
        return;
    };
    for (name, command) in [
        ("plain", "echo $$ > plain; sleep 30"),
        ("deaf", "trap '' TERM; echo $$ > deaf; sleep 30"),
        // Ends politely but leaves a program that does not, and that holds no output.
        (
            "left",
            "(trap '' TERM; exec sleep 30) >/dev/null 2>&1 & echo $! > left; sleep 30",
        ),
    ] {
        let started = site.shell(command, json!({ "run_in_background": true }));
        assert!(
            started.unwrap().starts_with("started background job bash-"),
            "{name}"
        );
    }
    let pids = ["plain", "deaf", "left"].map(|name| site.pid(name));
    site.jobs.close();
    assert_eq!(site.jobs.list(SESSION), Vec::new());
    let Site {
        tool, root, _guard, ..
    } = site;
    drop(tool);
    drop(root);
    for pid in pids {
        ends(&pid);
    }
}

#[test]
fn a_command_does_not_see_secrets_or_another_harness() {
    let change = |env: &mut Env| {
        for name in ["MY_API_KEY", "db_password", "Secret", "A_TOKEN", "DSH_OLD"] {
            env.set(name, "hidden");
        }
        env.set("PLAIN", "seen");
        env.set("TERM", "xterm");
    };
    let mode = SandboxMode::DangerFullAccess;
    let Some(site) = Site::with(mode, limits(), change, Platform::current()) else {
        return;
    };
    let text = site.run(
        "echo \"$MY_API_KEY$db_password$Secret$A_TOKEN$DSH_OLD|$PLAIN|$TERM|$NO_COLOR|$PAGER|\
         $GIT_PAGER|$DSH_HOME|$DSH_SHELL|$DSH_SESSION_ID|$DSH_SESSION_JSONL\"",
    );
    assert_eq!(
        text,
        "|seen|dumb|1|cat|cat|/dsh|1|session|/dsh/session.jsonl\n"
    );
}

#[test]
fn a_working_folder_may_be_relative_or_absolute_and_has_to_exist() {
    let Some(site) = Site::open(limits()) else {
        return;
    };
    let work = site.session.cwd.clone();
    let pwd = |workdir: &str| site.shell("pwd -P", json!({ "workdir": workdir }));
    assert_eq!(site.run("pwd -P"), format!("{work}\n"));
    assert_eq!(pwd("sub").unwrap(), format!("{work}/sub\n"));
    assert_eq!(pwd("").unwrap(), format!("{work}\n"));
    let outside = site.root.join("outside").to_string_lossy().into_owned();
    assert_eq!(pwd(&outside).unwrap(), format!("{outside}\n"));
    assert_eq!(
        pwd("missing").unwrap_err(),
        ToolError::new("spawn bash ENOENT")
    );
    std::fs::write(site.root.join("work/file"), "").unwrap();
    assert_eq!(pwd("file").unwrap_err(), ToolError::new("spawn ENOTDIR"));
}

#[test]
fn a_confined_command_is_refused_a_file_outside_and_told_so() {
    let Some(site) = Site::new(SandboxMode::WorkspaceWrite, limits()) else {
        return;
    };
    if !site.can_confine() {
        return;
    }
    assert_eq!(site.run("echo ok > inside; echo rc=$?"), "rc=0\n");
    let text = site.run("echo x > ../outside/new");
    let marker = "[sandbox: file access denied under workspace-write mode]\n\
                  [sandbox: escalation available — retry this exact command once with \
                  sandbox_permissions (the narrowest wider mode that suffices) + justification; \
                  the approval prompt asks the user]\n[exit code: 1]";
    assert!(text.ends_with(marker), "{text}");
    assert_eq!(site.files("outside"), Vec::<String>::new());
    // A missing folder is not the sandbox's fault.
    let error = site
        .shell("true", json!({ "workdir": "missing" }))
        .unwrap_err();
    assert!(error.message.ends_with("ENOENT"), "{error:?}");
    assert_eq!(error.info, None);
}

#[test]
fn a_wider_mode_needs_the_person_and_lasts_one_call() {
    let Some(site) = Site::new(SandboxMode::ReadOnly, limits()) else {
        return;
    };
    if !site.can_confine() {
        return;
    }
    let ask = json!({ "sandbox_permissions": "workspace-write", "justification": "need it" });
    let error = site
        .shell("echo a > in; echo rc=$?", ask.clone())
        .unwrap_err();
    assert_eq!(
        error,
        ToolError::new("the user rejected escalating this command to \"workspace-write\"")
    );
    assert!(!site.root.join("work/in").exists());
    // Nothing is started for a background command either.
    let mut background = ask.clone();
    background["run_in_background"] = json!(true);
    site.shell("echo a > in", background).unwrap_err();
    assert_eq!(site.jobs.list(SESSION), Vec::new());

    *site.answers.outcome.lock().unwrap() = ApprovalOutcome::AllowedOnce;
    assert_eq!(
        site.shell("echo a > in; echo rc=$?", ask).unwrap(),
        "rc=0\n"
    );
    let asked = site.answers.asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 3);
    assert_eq!(
        asked[2],
        "bash: escalate sandbox to workspace-write: need it"
    );
    let after = site.run("echo b > in");
    assert!(
        after.contains("[sandbox: file access denied under read-only mode]"),
        "{after}"
    );
}

#[test]
fn a_command_that_cannot_be_confined_does_not_run() {
    let mode = SandboxMode::WorkspaceWrite;
    let Some(site) = Site::with(mode, limits(), |_| {}, Platform::Other) else {
        return;
    };
    for background in [false, true] {
        let ran = site.shell("touch ran", json!({ "run_in_background": background }));
        let error = ran.unwrap_err();
        assert_eq!(
            error.info,
            Some(("SandboxUnavailableError", "SANDBOX_UNAVAILABLE"))
        );
    }
    assert!(!site.root.join("work/ran").exists());
    assert_eq!(site.jobs.list(SESSION), Vec::new());
}

#[test]
fn a_missing_sandbox_program_is_reported_as_the_sandbox_being_unavailable() {
    if Platform::current() != Platform::Darwin {
        return;
    }
    let mode = SandboxMode::WorkspaceWrite;
    // `sandbox-exec` is in `/usr/bin`.
    let change = |env: &mut Env| env.set("PATH", "/bin");
    let Some(site) = Site::with(mode, limits(), change, Platform::Darwin) else {
        return;
    };
    let error = site.shell("touch ran", json!({})).unwrap_err();
    assert!(
        error
            .message
            .ends_with(" Runner failure: Error: spawn sandbox-exec ENOENT"),
        "{error:?}"
    );
    // In the background the job exists and says it.
    let started = site.shell("touch ran", json!({ "run_in_background": true }));
    assert_eq!(started.unwrap(), "started background job bash-1");
    let read = site
        .job("job_output", json!({ "job_id": "bash-1" }))
        .unwrap();
    assert_eq!(
        read,
        "[stderr]\nspawn failed: Error: spawn sandbox-exec ENOENT\n[sandbox: the sandbox runner \
         itself failed under workspace-write mode — the command did not run; this is a sandbox \
         problem, not a command failure]\n[status: killed, killed before exit]"
    );
    assert!(!site.root.join("work/ran").exists());
}

#[test]
fn a_background_command_is_read_in_pieces_and_waited_for() {
    let Some(site) = Site::open(limits()) else {
        return;
    };
    let command = "echo one; until [ -e go ]; do sleep 0.02; done; echo two >&2; exit 4";
    let started = site.shell(
        command,
        json!({ "run_in_background": true, "timeoutMs": 1 }),
    );
    assert_eq!(started.unwrap(), "started background job bash-1");
    let id = json!({ "job_id": "bash-1" });
    let mut read = String::new();
    until("the first line", || {
        read = site.job("job_output", id.clone()).unwrap();
        read.starts_with("one")
    });
    assert_eq!(read, "one\n[status: running]");
    assert_eq!(
        site.job("job_output", id.clone()).unwrap(),
        "(no new output)\n[status: running]"
    );
    let wait = json!({ "job_id": "bash-1", "wait": true, "timeout_ms": 50 });
    assert_eq!(
        site.job("job_output", wait).unwrap(),
        "(no new output)\n[status: running]"
    );
    assert_eq!(
        site.job("job_list", json!({})).unwrap(),
        format!("bash-1 [bash] running — {command}")
    );
    std::fs::write(site.root.join("work/go"), "").unwrap();
    assert_eq!(
        site.job("job_output", json!({ "job_id": "bash-1", "wait": true }))
            .unwrap(),
        "[stderr]\ntwo\n[status: completed, exit code: 4]"
    );
    assert!(site.jobs.get("bash-1", SESSION).unwrap().reported);
    assert_eq!(
        site.job("job_kill", id).unwrap(),
        "job bash-1 had already finished [status: completed, exit code: 4]"
    );
}

#[test]
fn a_background_command_can_be_killed() {
    let Some(site) = Site::open(limits()) else {
        return;
    };
    for command in [
        "echo $$ > a; sleep 30",
        "trap 'exit 0' TERM; echo $$ > b; sleep 30 & wait",
    ] {
        site.shell(command, json!({ "run_in_background": true }))
            .unwrap();
    }
    for (file, id, ending) in [
        ("a", "bash-1", "signal: SIGTERM"),
        // It ended of its own accord, so no signal is named.
        ("b", "bash-2", "killed before exit"),
    ] {
        let pid = site.pid(file);
        assert_eq!(
            site.job("job_kill", json!({ "job_id": id, "reason": "enough" }))
                .unwrap(),
            format!("requested cancellation of job {id}")
        );
        assert_eq!(
            site.job("job_output", json!({ "job_id": id, "wait": true }))
                .unwrap(),
            format!("(no new output)\n[status: killed, {ending}]")
        );
        ends(&pid);
    }
}

#[test]
fn a_background_command_outlives_the_thread_that_started_it() {
    for mode in [SandboxMode::DangerFullAccess, SandboxMode::WorkspaceWrite] {
        let Some(site) = Site::new(mode, limits()) else {
            return;
        };
        if !site.can_confine() {
            return;
        }
        let command = "until [ -e go ]; do sleep 0.02; done; echo alive";
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let background = json!({ "run_in_background": true });
                site.shell(command, background).unwrap();
            });
        });
        std::fs::write(site.root.join("work/go"), "").unwrap();
        assert_eq!(
            site.job("job_output", json!({ "job_id": "bash-1", "wait": true }))
                .unwrap(),
            "alive\n[status: completed, exit code: 0]",
            "{mode}"
        );
    }
}

#[test]
fn a_waiter_is_told_how_a_job_ended_even_when_its_session_is_closed() {
    let jobs = registry();
    let obedient = Fake {
        obedient: true,
        ..Fake::default()
    };
    let (id, _fake) = start(&jobs, "bash", "a", "x", obedient);
    let token = CancelToken::new();
    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| jobs.wait(&id, 1e12, "a", &token));
        until("the wait", || token.callback_count() == 1);
        jobs.close_owner("a");
        assert_eq!(waiting.join().unwrap().unwrap().status, JobStatus::Killed);
    });
}

#[test]
fn what_a_background_command_loses_from_memory_is_announced() {
    let small = ShellLimits {
        max_output_bytes: 10,
        ..limits()
    };
    let Some(site) = Site::open(small) else {
        return;
    };
    let command = "printf abcdefghijklmnop";
    site.shell(command, json!({ "run_in_background": true }))
        .unwrap();
    site.jobs
        .wait("bash-1", 10_000.0, SESSION, &CancelToken::new())
        .unwrap();
    let read = site
        .job("job_output", json!({ "job_id": "bash-1" }))
        .unwrap();
    let path = spill_paths(&read)[0].to_string();
    assert_eq!(
        read,
        format!(
            "ghijklmnop\n[some output was dropped from memory; full output: {path}]\n\
             [status: completed, exit code: 0]"
        )
    );
    assert_eq!(std::fs::read_to_string(path).unwrap(), "abcdefghijklmnop");
}

/// Work that ends when a test says so.
#[derive(Default)]
struct Fake {
    end: Mutex<Option<JobEnd>>,
    /// The reasons it was cancelled for.
    cancelled: Mutex<Vec<String>>,
    /// Whether it ends as soon as it is cancelled.
    obedient: bool,
    text: Option<String>,
}

impl JobWork for Fake {
    fn cancel(&self, reason: Option<&str>) {
        self.cancelled
            .lock()
            .unwrap()
            .push(reason.unwrap_or("").to_string());
        if self.obedient {
            self.end(JobStatus::Killed, None);
        }
    }

    fn read_output(&self) -> Option<String> {
        self.text.clone()
    }
}

impl Fake {
    fn end(&self, status: JobStatus, detail: Option<String>) {
        let end = self.end.lock().unwrap().clone().unwrap();
        end.settle(JobOutcome {
            status,
            detail,
            output: Some("final".to_string()),
        });
    }
}

fn start(
    jobs: &JobRegistry,
    kind: &str,
    owner: &str,
    label: &str,
    fake: Fake,
) -> (String, Arc<Fake>) {
    let fake = Arc::new(fake);
    let work = Arc::clone(&fake);
    let spec = JobSpec {
        kind,
        label: label.to_string(),
        owner: owner.to_string(),
        output_limit_bytes: None,
    };
    let id = jobs.start(spec, move |end| {
        *work.end.lock().unwrap() = Some(end);
        Ok(work as Arc<dyn JobWork>)
    });
    (id.unwrap(), fake)
}

fn registry() -> JobRegistry {
    JobRegistry::new(Arc::new(SystemClock))
}

#[test]
fn a_session_sees_only_its_own_jobs_and_has_at_most_ten_at_once() {
    let jobs = registry();
    let fakes: Vec<_> = (0..10)
        .map(|_| start(&jobs, "bash", "a", "x", Fake::default()))
        .collect();
    assert_eq!(fakes[9].0, "bash-10");
    let spec = |owner: &str| JobSpec {
        kind: "bash",
        label: "x".to_string(),
        owner: owner.to_string(),
        output_limit_bytes: None,
    };
    let mut ran = false;
    let refused = jobs.start(spec("a"), |_| {
        ran = true;
        Err("ran".to_string())
    });
    assert_eq!(
        refused.unwrap_err(),
        "background job limit reached for this owner (limit: 10); use job_kill to stop an \
         unneeded job, wait for it to finish, then retry"
    );
    assert!(!ran);
    // Work that cannot be started takes no number and no place.
    assert_eq!(
        jobs.start(spec("b"), |_| Err("no".to_string()))
            .unwrap_err(),
        "no"
    );
    assert_eq!(start(&jobs, "bash", "b", "x", Fake::default()).0, "bash-11");
    // A job that is stopping still counts.
    assert_eq!(jobs.kill("bash-1", "a", None), Ok(false));
    jobs.start(spec("a"), |_| Err("ran".to_string()))
        .unwrap_err();
    fakes[0].1.end(JobStatus::Killed, None);
    assert_eq!(
        start(&jobs, "subagent", "a", "x", Fake::default()).0,
        "subagent-1"
    );

    assert_eq!(jobs.list("b").len(), 1);
    assert_eq!(
        jobs.get("bash-2", "b").unwrap_err(),
        "job bash-2 belongs to another session"
    );
    assert_eq!(
        jobs.read("bash-2", "b").unwrap_err(),
        "job bash-2 belongs to another session"
    );
    assert_eq!(
        jobs.kill("bash-2", "b", None).unwrap_err(),
        "job bash-2 belongs to another session"
    );
    let token = CancelToken::new();
    assert_eq!(
        jobs.wait("bash-2", 1.0, "b", &token).unwrap_err(),
        "job bash-2 belongs to another session"
    );
    assert_eq!(jobs.get("bash-99", "a").unwrap_err(), "unknown job bash-99");
    assert_eq!(*fakes[1].1.cancelled.lock().unwrap(), Vec::<String>::new());
}

#[test]
fn a_job_ends_once_and_listeners_hear_whether_its_ending_is_known() {
    let jobs = Arc::new(registry());
    let heard: Arc<Mutex<Vec<JobSnapshot>>> = Arc::default();
    let (told, registry) = (Arc::clone(&heard), Arc::clone(&jobs));
    jobs.on_done(Arc::new(move |job| {
        // The registry is not locked while a listener runs.
        registry.list(&job.owner);
        told.lock().unwrap().push(job.clone());
    }));
    let (id, unwatched) = start(&jobs, "bash", "a", "x", Fake::default());
    unwatched.end(JobStatus::Completed, Some("exit code: 0".to_string()));
    unwatched.end(JobStatus::Failed, None);
    assert_eq!(jobs.get(&id, "a").unwrap().status, JobStatus::Completed);
    // Its final output is given once it has one, and then its ending is known.
    assert_eq!(jobs.read(&id, "a").unwrap().0, "final");

    let (id, awaited) = start(&jobs, "bash", "a", "x", Fake::default());
    assert_eq!(jobs.read(&id, "a").unwrap().0, "");
    let token = CancelToken::new();
    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| jobs.wait(&id, 1e12, "a", &token).unwrap());
        // It is waited for once the waiter has asked to hear of a cancellation.
        until("the wait", || token.callback_count() == 1);
        awaited.end(JobStatus::Completed, None);
        assert!(waiting.join().unwrap().reported);
    });
    let (id, _killed) = start(
        &jobs,
        "bash",
        "a",
        "x",
        Fake {
            obedient: true,
            ..Fake::default()
        },
    );
    jobs.kill(&id, "a", None).unwrap();

    let heard = heard.lock().unwrap();
    let reported: Vec<bool> = heard.iter().map(|job| job.reported).collect();
    assert_eq!(reported, [false, true, true]);
}

#[test]
fn a_wait_can_be_given_up_and_needs_a_positive_time() {
    let jobs = registry();
    let (id, _fake) = start(&jobs, "bash", "a", "x", Fake::default());
    let token = CancelToken::new();
    for (timeout, got) in [(0.0, "0"), (-1.5, "-1.5"), (f64::NAN, "null")] {
        assert_eq!(
            jobs.wait(&id, timeout, "a", &token).unwrap_err(),
            format!("invalid wait timeout: expected a positive number of milliseconds, got {got}")
        );
    }
    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| jobs.wait(&id, 1e12, "a", &token));
        until("the wait", || token.callback_count() == 1);
        token.cancel();
        assert_eq!(waiting.join().unwrap().unwrap_err(), "wait aborted");
    });
    assert_eq!(
        jobs.wait(&id, 1.0, "a", &token).unwrap_err(),
        "wait aborted"
    );
    assert!(!jobs.get(&id, "a").unwrap().reported);
}

#[test]
fn an_ending_that_comes_before_the_id_is_kept() {
    let jobs = registry();
    let spec = JobSpec {
        kind: "bash",
        label: "x".to_string(),
        owner: "a".to_string(),
        output_limit_bytes: None,
    };
    let id = jobs.start(spec, |end| {
        for status in [JobStatus::Failed, JobStatus::Completed] {
            end.settle(JobOutcome {
                status,
                detail: None,
                output: None,
            });
        }
        Ok(Arc::new(Fake::default()) as Arc<dyn JobWork>)
    });
    assert_eq!(
        jobs.get(&id.unwrap(), "a").unwrap().status,
        JobStatus::Failed
    );
}

#[test]
fn closing_cancels_waits_and_forgets() {
    let jobs = registry();
    let heard: Arc<Mutex<usize>> = Arc::default();
    let told = Arc::clone(&heard);
    jobs.on_done(Arc::new(move |_| *told.lock().unwrap() += 1));
    let obedient = || Fake {
        obedient: true,
        ..Fake::default()
    };
    let (_, first) = start(&jobs, "bash", "a", "x", obedient());
    let (_, slow) = start(&jobs, "bash", "b", "x", Fake::default());
    jobs.close_owner("a");
    assert_eq!(*first.cancelled.lock().unwrap(), ["owner disposed"]);
    assert_eq!(jobs.list("a"), Vec::new());
    assert_eq!(jobs.list("b").len(), 1);
    assert_eq!(*heard.lock().unwrap(), 1);
    std::thread::scope(|scope| {
        let closing = scope.spawn(|| jobs.close());
        until("the cancel", || !slow.cancelled.lock().unwrap().is_empty());
        assert!(!closing.is_finished());
        slow.end(JobStatus::Killed, None);
    });
    assert_eq!(*slow.cancelled.lock().unwrap(), ["jobs service disposed"]);
    assert_eq!(jobs.list("b"), Vec::new());
    // Nothing is told after a close, and nothing is started.
    assert_eq!(*heard.lock().unwrap(), 1);
    let spec = JobSpec {
        kind: "bash",
        label: "late".into(),
        owner: "b".into(),
        output_limit_bytes: None,
    };
    let refused = jobs.start(spec, |_| panic!("it was started"));
    assert_eq!(refused, Err("background jobs are closed".to_string()));
}

fn golden() -> Value {
    let file = ubume_testkit::golden_dir("agent").join("shell_tools.json");
    // Half characters are dropped when the golden is read (`DIVERGENCES.md`, entry 4).
    ubume_json::parse(&std::fs::read_to_string(file).unwrap()).unwrap()
}

fn text(value: &Value) -> String {
    value.as_str().unwrap().to_string()
}

fn optional(value: &Value, name: &str) -> Option<String> {
    value.get(name).and_then(Value::as_str).map(str::to_string)
}

fn cases<'a>(golden: &'a Value, name: &str) -> &'a [Value] {
    golden[name].as_array().unwrap()
}

fn schema_of(tool: &dyn Tool) -> Value {
    serde_json::to_value(tool.schema()).unwrap()
}

/// A host of `platform` with nothing in its environment.
fn bare(platform: Platform) -> Host {
    Host::new(platform, Env::new(platform), "/home/someone", "/work")
}

#[test]
fn the_schemas_and_prompts_are_the_reference_s() {
    let golden = golden();
    let services = Arc::new(ShellServices {
        sandbox: Arc::new(ShellSandbox::new(
            bare(Platform::Linux),
            PROGRAM.to_string(),
        )),
        jobs: Arc::new(registry()),
        dsh_home: String::new(),
        session_file: Arc::new(|_| None),
    });
    let shells = [
        (Platform::Linux, BASH_PROMPT),
        (Platform::Win32, PWSH_PROMPT),
    ];
    for (want, (platform, prompt)) in cases(&golden, "shells").iter().zip(shells) {
        let tool = shell_tool(&bare(platform), Arc::clone(&services));
        assert_eq!(prompt, text(&want["prompt"]));
        let mut want = want.clone();
        want.as_object_mut().unwrap().remove("prompt");
        assert_eq!(schema_of(tool.as_ref()), want);
    }
    assert_eq!(JOBS_PROMPT, text(&golden["jobsPrompt"]));
    let tools = job_tools(Arc::new(registry()));
    let schemas: Vec<Value> = tools.iter().map(|tool| schema_of(tool.as_ref())).collect();
    assert_eq!(schemas, cases(&golden, "jobSchemas"));
}

fn stream(value: &Value) -> StreamOutput {
    StreamOutput {
        text: text(&value["text"]),
        truncated: value
            .get("truncated")
            .or_else(|| value.get("lossy"))
            .and_then(Value::as_bool)
            .unwrap(),
        spill_path: optional(value, "spillPath"),
    }
}

fn mode(value: &Value) -> SandboxMode {
    SandboxMode::from_id(value.as_str().unwrap()).unwrap()
}

#[test]
fn endings_and_reads_are_worded_as_the_reference_words_them() {
    let golden = golden();
    let mut report = Report::default();
    for (index, case) in cases(&golden, "results").iter().enumerate() {
        let value = &case["value"];
        let denied = value.get("sandbox");
        let denied = denied.filter(|facts| facts["denied"] == json!(true));
        let result = RunResult {
            exit_code: value["exitCode"].as_i64(),
            signal: optional(value, "signal"),
            timed_out: value["timedOut"].as_bool().unwrap(),
            timeout_ms: value["timeoutMs"].as_f64().unwrap(),
            stdout: stream(&value["stdout"]),
            stderr: stream(&value["stderr"]),
            denied: denied.map(|facts| mode(&facts["mode"])),
        };
        report.check(
            || format!("result {index}"),
            render_result(&result),
            text(&case["text"]),
        );
    }
    for (index, case) in cases(&golden, "reads").iter().enumerate() {
        let read = ProcessRead::new(stream(&case["out"]), stream(&case["err"]));
        let facts = &case["sandbox"];
        let facts = (!facts.is_null()).then(|| SandboxFacts {
            mode: mode(&facts["mode"]),
            denied: facts["denied"].as_bool().unwrap(),
            runner_failed: facts.get("runnerFailed") == Some(&json!(true)),
        });
        report.check(
            || format!("read {index}"),
            render_process_read(&read, facts.as_ref()),
            text(&case["text"]),
        );
    }
    for (index, case) in cases(&golden, "outcomes").iter().enumerate() {
        let outcome = process_outcome(
            case["killed"].as_bool().unwrap(),
            case["signal"].as_str(),
            case["exitCode"].as_i64(),
        );
        report.check(
            || format!("outcome {index}"),
            (outcome.status.id().to_string(), outcome.detail),
            (text(&case["status"]), optional(case, "detail")),
        );
    }
    report.finish("shell endings");
}

#[test]
fn wrong_arguments_are_refused_as_the_reference_refuses_them() {
    let Some(site) = Site::open(limits()) else {
        return;
    };
    let mut report = Report::default();
    for case in cases(&golden(), "validation") {
        let want = text(&case["error"]);
        // What does not fit the schema never reaches the tool.
        let unfit = violations(&site.tool.schema().parameters, &case["args"], "");
        let got = if unfit.is_empty() {
            let ran = site.call(
                site.tool.as_ref(),
                case["args"].clone(),
                &CancelToken::new(),
            );
            ran.map_or_else(|error| error.message, |_| String::new())
        } else {
            ToolError::invalid_arguments(&unfit).message
        };
        // Valid arguments meet services of the reference that stand for nothing.
        let invalid = |message: &str| message.starts_with("invalid ");
        if invalid(&want) {
            report.check(|| format!("{}", case["args"]), got, want);
        } else {
            report.check(
                || format!("{} gave {got}", case["args"]),
                invalid(&got),
                false,
            );
        }
    }
    report.finish("shell arguments");
}

#[test]
fn a_command_gets_the_environment_the_reference_gives_it() {
    let golden = golden();
    let platforms = [Platform::Linux, Platform::Win32];
    for (case, platform) in cases(&golden, "environment").iter().zip(platforms) {
        let pairs = case["parent"].as_object().unwrap();
        let parent = Env::from_pairs(platform, pairs.iter().map(|(k, v)| (k, text(v))));
        let host = Host::new(platform, parent, "/home/someone", "/work");
        let env = command_env(&host, "/dsh", "s", Some("/dsh/s.jsonl"));
        let got: Object = env
            .iter()
            .map(|(name, value)| (name.to_string(), json!(value)))
            .collect();
        assert_eq!(Value::Object(got), case["child"], "{platform:?}");
    }
}

#[test]
fn the_output_kept_of_real_commands_is_the_reference_s() {
    let golden = golden();
    let mut report = Report::default();
    for case in cases(&golden, "collected") {
        let limits = ShellLimits {
            max_output_bytes: usize::try_from(case["maxOutputBytes"].as_u64().unwrap()).unwrap(),
            max_spill_bytes: case["maxSpillBytes"].as_u64().unwrap(),
            ..ShellLimits::new(Platform::current())
        };
        let Some(site) = Site::open(limits) else {
            return;
        };
        let command = text(&case["command"]);
        let mut got = site.run(&command);
        let mut spills = Object::new();
        for path in spill_paths(&got.clone()) {
            if path == "(unavailable)" {
                continue;
            }
            let name = if path.ends_with("-stdout.log") {
                "stdout"
            } else {
                "stderr"
            };
            let saved = std::fs::read(path).unwrap();
            let saved = base64::engine::general_purpose::STANDARD.encode(saved);
            spills.insert(name.to_string(), json!(saved));
            got = got.replace(path, &format!("<{name}>"));
        }
        report.check(
            || {
                let limits = (limits.max_output_bytes, limits.max_spill_bytes);
                format!("{command:?} within {limits:?}")
            },
            (got, Value::Object(spills)),
            (text(&case["text"]), case["spills"].clone()),
        );
    }
    report.finish("shell output");
}

fn snapshot(job: &Value) -> JobSnapshot {
    JobSnapshot {
        id: text(&job["id"]),
        kind: text(&job["kind"]),
        label: text(&job["label"]),
        output_limit_bytes: job
            .get("outputLimitBytes")
            .map(|bytes| usize::try_from(bytes.as_u64().unwrap()).unwrap()),
        owner: SESSION.to_string(),
        status: JobStatus::from_id(&text(&job["status"])).unwrap(),
        detail: optional(job, "detail"),
        started_at: 1.0,
        finished_at: None,
        reported: false,
    }
}

/// Puts a job like `want` in `jobs`, under its id.
fn reproduce(jobs: &JobRegistry, want: &JobSnapshot, read: Option<String>) {
    let number: u64 = want.id.rsplit_once('-').unwrap().1.parse().unwrap();
    let mine = jobs
        .list(SESSION)
        .iter()
        .filter(|job| job.kind == want.kind)
        .count() as u64;
    let others = jobs
        .list("other")
        .iter()
        .filter(|job| job.kind == want.kind)
        .count() as u64;
    // Jobs of another session take the numbers before it.
    for _ in mine + others + 1..number {
        start(jobs, &want.kind, "other", "x", Fake::default())
            .1
            .end(JobStatus::Completed, None);
    }
    let fake = Arc::new(Fake {
        text: read,
        ..Fake::default()
    });
    let work = Arc::clone(&fake);
    let spec = JobSpec {
        kind: &want.kind,
        label: want.label.clone(),
        owner: SESSION.to_string(),
        output_limit_bytes: want.output_limit_bytes,
    };
    let id = jobs.start(spec, move |end| {
        *work.end.lock().unwrap() = Some(end);
        Ok(work as Arc<dyn JobWork>)
    });
    let id = id.unwrap();
    assert_eq!(id, want.id);
    match want.status {
        JobStatus::Running => {}
        JobStatus::Stopping => {
            jobs.kill(&id, SESSION, None).unwrap();
        }
        ended => fake.end(ended, want.detail.clone()),
    }
}

#[test]
fn texts_about_jobs_are_the_reference_s() {
    let golden = golden();
    let mut report = Report::default();
    for case in cases(&golden, "notices") {
        let job = snapshot(&case["job"]);
        report.check(
            || format!("notice of {job:?}"),
            completion_notice(&job),
            text(&case["text"]),
        );
        report.check(
            || format!("summary of {job:?}"),
            completion_summary(&job),
            text(&case["summary"]),
        );
    }
    let call = |jobs: &Arc<JobRegistry>, name: &str, arguments: Value| {
        let tools = job_tools(Arc::clone(jobs));
        let tool = tools
            .iter()
            .find(|tool| tool.schema().name == name)
            .unwrap();
        let session = session();
        let call = ToolCall {
            id: "call",
            session: &session,
            cancel: &CancelToken::new(),
        };
        match tool.execute(arguments.as_object().unwrap(), &call) {
            Ok(output) => match output.content.as_slice() {
                [ContentBlock::Text { text }] => text.clone(),
                other => panic!("not one text: {other:?}"),
            },
            Err(error) => error.message,
        }
    };
    for (index, case) in cases(&golden, "rendered").iter().enumerate() {
        let jobs = Arc::new(registry());
        let job = snapshot(&case["job"]);
        reproduce(&jobs, &job, Some(text(&case["read"])));
        let name = text(&case["name"]);
        report.check(
            || format!("{index}: {name} of {job:?}"),
            call(&jobs, &name, json!({ "job_id": job.id })),
            text(&case["text"]),
        );
    }
    for case in cases(&golden, "lists") {
        let jobs = Arc::new(registry());
        for job in cases(case, "jobs") {
            reproduce(&jobs, &snapshot(job), None);
        }
        report.check(
            || format!("list of {}", case["jobs"]),
            call(&jobs, "job_list", json!({})),
            text(&case["text"]),
        );
    }
    let jobs = Arc::new(registry());
    for (name, want) in ["job_output", "job_kill"]
        .iter()
        .zip(cases(&golden, "empty"))
    {
        report.check(
            || format!("{name} without an id"),
            call(&jobs, name, json!({ "job_id": "" })),
            text(want),
        );
    }
    report.finish("job texts");
}

/// A session for the tools that run nothing.
fn session() -> SessionContext {
    let host = bare(Platform::Linux);
    SessionContext {
        id: SESSION.to_string(),
        cwd: "/work".to_string(),
        host,
        policy: SandboxPolicy {
            mode: SandboxMode::ReadOnly,
            workspace_root: "/work".to_string(),
        },
        observations: Observations::default(),
        vision: false,
        approver: Arc::new(Answers {
            outcome: Mutex::new(ApprovalOutcome::Rejected),
            asked: Mutex::default(),
        }),
        log: Arc::new(Nothing),
        spill: Arc::new(Nothing),
    }
}
