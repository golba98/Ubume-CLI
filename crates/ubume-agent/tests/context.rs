//! What the model is told and how the conversation is shortened, held against goldens of the
//! harness's own modules (`parity/agent/context*.ts`).

use std::fs;
use std::path::Path;
use std::sync::Arc;

use ubume_agent::config::ApprovalPolicy;
use ubume_agent::context::compaction::{
    At, Outcome, Summarizer, SummaryRequest, after_overflow, before_step,
};
use ubume_agent::context::instructions::{InboxChange, Instructions, Seen, same_payload};
use ubume_agent::context::prompt::{
    Section, Variables, approval_context, identity, order, persona, runtime_context,
    sandbox_context, system_prompt,
};
use ubume_agent::context::prune::prune;
use ubume_agent::context::repeat::RepeatReminder;
use ubume_agent::context::spill::{SpillFiles, fit};
use ubume_agent::context::tokens::{Measured, RequestHead, measure};
use ubume_agent::event::{Event, NewEvent, SESSION_FORMAT_VERSION, SessionHeader, SurfaceOp};
use ubume_agent::message::{ContentBlock, Message, ToolSchema};
use ubume_agent::model::Purpose;
use ubume_agent::sandbox::{SandboxMode, SandboxPolicy};
use ubume_agent::session::{LiveSession, SessionError, SessionLog, SessionStore, StoredSession};
use ubume_agent::stream::{BlockAssembler, FinishReason, StreamChunk};
use ubume_agent::tool::SpillStore;
use ubume_core::{CancelToken, Host, ManualClock};
use ubume_json::{Value, json};
use ubume_testkit::{Report, load_golden};

/// A golden with its long texts written out again.
fn golden(name: &str) -> Value {
    fn unpack(value: &mut Value) {
        match value {
            Value::Array(items) => items.iter_mut().for_each(unpack),
            Value::Object(record) => {
                if let Some(parts) = record.get("$z").and_then(Value::as_array) {
                    let text = parts
                        .iter()
                        .map(|part| match part.as_str() {
                            Some(literal) => literal.to_string(),
                            None => {
                                let unit = part[0].as_str().unwrap();
                                unit.repeat(part[1].as_u64().unwrap() as usize)
                            }
                        })
                        .collect::<String>();
                    *value = text.into();
                } else {
                    record.values_mut().for_each(unpack);
                }
            }
            _ => {}
        }
    }
    let mut value: Value = load_golden("agent", name);
    unpack(&mut value);
    value
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

/// Shortens long strings, so that a mismatch can be read.
fn short(value: &str) -> String {
    let count = value.chars().count();
    if count <= 600 {
        return value.to_string();
    }
    let head: String = value.chars().take(300).collect();
    let tail: String = value.chars().skip(count - 300).collect();
    format!("{head} …({count})… {tail}")
}

/// Compares two values as the text they are written as, key order included.
fn same(report: &mut Report, what: impl Fn() -> String, got: &Value, want: &Value) {
    let (got, want) = (ubume_json::stringify(got), ubume_json::stringify(want));
    if got == want {
        report.check(what, "", "");
    } else {
        let start = got
            .bytes()
            .zip(want.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        let from = |text: &str| {
            let mut at = start.saturating_sub(200).min(text.len());
            while !text.is_char_boundary(at) {
                at -= 1;
            }
            short(&text[at..])
        };
        report.check(what, from(&got), from(&want));
    }
}

fn without_id(message: &Message) -> Value {
    json!({
        "content": ubume_json::to_value(&message.content).unwrap(),
        "source": message.source.to_value(),
    })
}

/// A store that keeps nothing: the tests look at the log in memory.
struct Nowhere;

impl SessionStore for Nowhere {
    fn create(&self, _header: &SessionHeader) -> Result<(), SessionError> {
        Ok(())
    }

    fn append(&self, _header: &SessionHeader, _events: &[Event]) -> Result<(), SessionError> {
        Ok(())
    }

    fn load(&self, id: &str) -> Result<StoredSession, SessionError> {
        Err(SessionError::NotFound(id.to_string()))
    }
}

fn header() -> SessionHeader {
    SessionHeader {
        version: SESSION_FORMAT_VERSION,
        id: "s".into(),
        created_at: 0.0,
        cwd: None,
        parent_session: None,
        seed_length: None,
        origin: None,
        delegation_depth: Some(0),
        agent_preset: None,
    }
}

fn event(seq: u64, value: &Value) -> Event {
    let op = &value["surfaceOp"];
    Event {
        kind: text(&value["type"]).to_string(),
        seq,
        time: 0.0,
        data: value["data"].clone(),
        source_event_seqs: value
            .get("sourceEventSeqs")
            .map(|seqs| list(seqs).iter().filter_map(Value::as_u64).collect()),
        surface_op: match op.as_str() {
            Some(_) => Some(SurfaceOp::Append),
            None => op["start"].as_u64().map(|start| SurfaceOp::Replace {
                start,
                end: op["end"].as_u64().unwrap(),
            }),
        },
        ignorable: false,
    }
}

fn session(events: &[Value]) -> LiveSession {
    // Appended one by one: a session that is resumed gets an entry of its own.
    let clock = Arc::new(ManualClock::new(0.0));
    let session = LiveSession::create(Arc::new(Nowhere), header(), clock).unwrap();
    for (seq, value) in events.iter().enumerate() {
        let event = event(seq as u64, value);
        let entry = NewEvent {
            kind: event.kind.leak(),
            data: event.data,
            source_event_seqs: event.source_event_seqs,
            surface_op: event.surface_op,
        };
        session.append(entry).unwrap();
    }
    session
}

/// The entries added after the first `from`, as the recorder writes them.
fn appended(session: &LiveSession, from: usize) -> Value {
    let events: Vec<Value> = session.with_log(|log| {
        log.events()[from..]
            .iter()
            .map(|event| {
                let mut value = json!({ "type": event.kind, "data": event.data });
                if let Some(seqs) = &event.source_event_seqs {
                    value["sourceEventSeqs"] = seqs.clone().into();
                }
                match event.surface_op {
                    Some(SurfaceOp::Append) => value["surfaceOp"] = "append".into(),
                    Some(SurfaceOp::Replace { start, end }) => {
                        value["surfaceOp"] = json!({ "op": "replace", "start": start, "end": end });
                    }
                    None => {}
                }
                value
            })
            .collect()
    });
    let ids =
        regex::Regex::new(r#""[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}""#)
            .unwrap();
    let written = ubume_json::stringify(&Value::Array(events));
    ubume_json::parse(&ids.replace_all(&written, r#""<id>""#)).unwrap()
}

fn measured(value: &Measured) -> Value {
    json!({
        "total": value.total_tokens,
        "surface": value.surface_tokens,
        "baseline": value.baseline_tokens,
        "delta": value.surface_delta_tokens,
        "usage": value.from_usage,
        "nodes": value.nodes.iter().map(|(seq, tokens)| json!([seq, tokens])).collect::<Vec<_>>(),
    })
}

struct Scripted<'a> {
    reply: &'a Value,
    asked: Vec<SummaryRequest>,
}

impl Summarizer for Scripted<'_> {
    fn summarize(&mut self, request: SummaryRequest) -> Result<BlockAssembler, String> {
        self.asked.push(request);
        let mut answer = BlockAssembler::new();
        for chunk in list(self.reply) {
            answer.push(&serde_json::from_value::<StreamChunk>(chunk.clone()).unwrap());
        }
        Ok(answer)
    }
}

fn asked(request: &SummaryRequest, instruction: &Value, report: &mut Report, what: &str) -> Value {
    let (last, rest) = request.messages.split_last().unwrap();
    same(
        report,
        || format!("{what}: instruction"),
        &without_id(last),
        instruction,
    );
    assert!(matches!(request.purpose, Some(Purpose::Compaction)));
    json!({
        "provider": request.provider,
        "model": request.model,
        "system": request.system,
        "tools": ubume_json::to_value(&request.tools).unwrap(),
        "maxTokens": request.max_tokens,
        "purpose": "compaction",
        // A summary made earlier in the session has an id of its own.
        "messages": rest
            .iter()
            .map(|message| match message.id.strip_prefix('m') {
                Some(number) if number.parse::<u32>().is_ok() => message.id.clone(),
                _ => "<id>".to_string(),
            })
            .collect::<Vec<_>>(),
    })
}

#[test]
fn sessions_are_measured_pruned_and_compacted_as_the_harness_does() {
    let mut report = Report::default();
    let cancel = CancelToken::new();
    for part in 0..3 {
        let golden = golden(&format!("context_sessions_{part}.json"));
        let instruction = &golden["instruction"];
        for (number, case) in list(&golden["cases"]).iter().enumerate() {
            let what = format!("part {part} case {number}");
            let events = list(&case["events"]);
            let base = session(events);
            same(
                &mut report,
                || format!("{what}: measure"),
                &measured(&base.with_log(|log| measure(log, None))),
                &case["measured"],
            );
            if let Some(changed) = case.get("override") {
                let head = &changed["header"];
                let tools: Vec<ToolSchema> = head
                    .get("tools")
                    .map(|tools| serde_json::from_value(tools.clone()).unwrap())
                    .unwrap_or_default();
                let head = RequestHead {
                    config: &head["config"],
                    adapter_defaults: head.get("adapterDefaults"),
                    system: text(&head["system"]),
                    tools: &tools,
                };
                same(
                    &mut report,
                    || format!("{what}: measure with another header"),
                    &measured(&base.with_log(|log| measure(log, Some(&head)))),
                    &changed["measured"],
                );
            }
            for (index, op) in list(&case["ops"]).iter().enumerate() {
                let what = format!("{what} op {index} {}", text(&op["op"]));
                let live = session(events);
                if op["op"] == "prune" {
                    let changed = prune(&live, 1, 1).unwrap();
                    report.check(
                        || format!("{what}: changed"),
                        changed,
                        !list(&op["appended"]).is_empty(),
                    );
                    same(
                        &mut report,
                        || format!("{what}: measure after"),
                        &measured(&live.with_log(|log| measure(log, None))),
                        &op["after"],
                    );
                } else {
                    let at = At {
                        context_window: op["contextWindow"].as_u64().unwrap(),
                        cancel: &cancel,
                        overflow_retries: 0,
                    };
                    let mut summarizer = Scripted {
                        reply: &op["reply"],
                        asked: Vec::new(),
                    };
                    if op["op"] == "pressure" {
                        let result = match before_step(&live, at, &mut summarizer).unwrap() {
                            Outcome::Nothing => "nothing".to_string(),
                            Outcome::Compacted => "compacted".to_string(),
                            Outcome::Failed(message) => format!("failed: {message}"),
                        };
                        report.check(
                            || format!("{what}: result"),
                            result.as_str(),
                            text(&op["result"]),
                        );
                    } else {
                        let again = after_overflow(&live, at, &mut summarizer).unwrap();
                        report.check(
                            || format!("{what}: retry"),
                            again,
                            op["retry"].as_bool().unwrap(),
                        );
                    }
                    let requests: Vec<Value> = summarizer
                        .asked
                        .iter()
                        .map(|request| asked(request, instruction, &mut report, &what))
                        .collect();
                    same(
                        &mut report,
                        || format!("{what}: requests"),
                        &requests.into(),
                        &op["requests"],
                    );
                }
                same(
                    &mut report,
                    || format!("{what}: entries"),
                    &appended(&live, events.len()),
                    &op["appended"],
                );
            }
        }
    }
    report.finish("sessions");
}

fn static_name(value: &Value) -> &'static str {
    Box::leak(text(value).to_string().into_boxed_str())
}

fn outcome(result: Result<String, String>) -> Value {
    match result {
        Ok(text) => json!({ "ok": text }),
        Err(error) => json!({ "error": error }),
    }
}

#[test]
fn prompts_and_runtime_context_read_as_the_harness_writes_them() {
    let golden = golden("context_texts.json");
    let mut report = Report::default();
    for (number, case) in list(&golden["prompts"]).iter().enumerate() {
        let sections: Vec<Section> = list(&case["sections"])
            .iter()
            .map(|section| Section {
                name: static_name(&section["name"]),
                order: section["order"].as_i64().unwrap() as i32,
                text: text(&section["text"]).to_string(),
            })
            .collect();
        let variables = Variables {
            provider: text(&case["variables"]["provider"]),
            model: text(&case["variables"]["model"]),
            cwd: case["variables"]["cwd"].as_str(),
        };
        same(
            &mut report,
            || format!("prompt {number}"),
            &outcome(system_prompt(sections.clone(), variables)),
            &case["prompt"],
        );
        // The same texts as parts of the runtime context, over an empty log.
        let log = SessionLog::new(header(), Vec::new()).unwrap();
        let context = runtime_context(&log, sections, variables).map(|message| {
            message.map_or_else(String::new, |message| match &message.content[..] {
                [ContentBlock::Text { text }] => text.clone(),
                _ => unreachable!(),
            })
        });
        same(
            &mut report,
            || format!("context {number}"),
            &outcome(context),
            &case["context"],
        );
    }
    for (number, steps) in list(&golden["contexts"]).iter().enumerate() {
        let mut log = SessionLog::new(header(), Vec::new()).unwrap();
        for (index, step) in list(steps).iter().enumerate() {
            if let Some(count) = step["compact"].as_u64() {
                replace_oldest(&mut log, count as usize);
                continue;
            }
            let parts = list(&step["sections"])
                .iter()
                .map(|section| Section {
                    name: static_name(&section["name"]),
                    order: order::SANDBOX_POLICY,
                    text: text(&section["text"]).to_string(),
                })
                .collect();
            let message = runtime_context(&log, parts, Variables::default()).unwrap();
            same(
                &mut report,
                || format!("snapshot {number} step {index}"),
                &message.as_ref().map_or(Value::Null, without_id),
                &step["message"],
            );
            if let Some(message) = message {
                add(&mut log, &message);
            }
        }
    }
    for policy in list(&golden["policies"]) {
        let sandbox = SandboxPolicy {
            mode: SandboxMode::from_id(text(&policy["mode"])).unwrap(),
            workspace_root: text(&policy["root"]).to_string(),
        };
        report.check(
            || format!("policy {}", sandbox.mode),
            sandbox_context(&sandbox).as_str(),
            text(&policy["text"]),
        );
    }
    for (name, policy) in [
        ("ask", ApprovalPolicy::Ask),
        ("never", ApprovalPolicy::Never),
    ] {
        report.check(
            || format!("approval {name}"),
            approval_context(policy).as_str(),
            text(&golden["approvals"][name]),
        );
    }
    report.finish("prompts");
}

/// The fixed sections are those of the requests recorded from the whole program.
#[test]
fn identity_and_persona_open_the_recorded_prompts() {
    for (recording, tools) in [("hello", true), ("chat_only", false)] {
        let recorded: Value = load_golden("agent", &format!("replay/{recording}.json"));
        let system = text(&recorded["requests"][0]["body"]["messages"][0]["content"]);
        let ours = system_prompt(vec![persona(tools), identity()], Variables::default()).unwrap();
        assert!(system.starts_with(&ours), "{recording}: {ours}");
    }
}

fn add(log: &mut SessionLog, message: &Message) {
    log.append(NewEvent::append("user/message", message.to_value()), 0.0)
        .unwrap();
}

/// What compaction does to the oldest messages.
fn replace_oldest(log: &mut SessionLog, count: usize) {
    let shadowed = log.nodes()[..count].to_vec();
    let summary = json!({
        "content": [{ "type": "text", "text": "summary" }],
        "source": { "kind": "plugin", "plugin": "compact" },
        "role": "user",
        "id": "s",
    });
    let event = NewEvent {
        kind: "user/message",
        data: summary,
        surface_op: Some(SurfaceOp::Replace {
            start: shadowed[0],
            end: shadowed[count - 1],
        }),
        source_event_seqs: Some(shadowed),
    };
    log.append(event, 0.0).unwrap();
}

#[test]
fn repeated_calls_are_noticed_as_the_harness_does() {
    let golden = golden("context_texts.json");
    let mut report = Report::default();
    for (number, steps) in list(&golden["repeats"]).iter().enumerate() {
        let mut reminder = RepeatReminder::default();
        for (index, step) in list(steps).iter().enumerate() {
            if step["reset"] == true {
                reminder.reset();
                continue;
            }
            let arguments = ubume_json::parse(text(&step["arguments"])).unwrap();
            let message = reminder.observe(text(&step["tool"]), &arguments);
            same(
                &mut report,
                || format!("repeat {number} step {index}"),
                &message.as_ref().map_or(Value::Null, without_id),
                &step["message"],
            );
        }
    }
    report.finish("repeats");
}

struct Fixed<'a> {
    path: &'a str,
    fails: bool,
    saved: std::sync::Mutex<Value>,
}

impl SpillStore for Fixed<'_> {
    fn save(&self, session_id: &str, name: &str, content: &str) -> Result<String, String> {
        *self.saved.lock().unwrap() =
            json!({ "session": session_id, "name": name, "content": content });
        if self.fails {
            return Err("disk full".to_string());
        }
        Ok(self.path.to_string())
    }
}

#[test]
fn long_results_are_cut_and_saved_as_the_harness_does() {
    let golden = golden("context_texts.json");
    let mut report = Report::default();
    for (number, case) in list(&golden["spills"]).iter().enumerate() {
        let content: Vec<ContentBlock> = serde_json::from_value(case["content"].clone()).unwrap();
        let store = Fixed {
            path: text(&case["path"]),
            fails: case["fails"] == true,
            saved: Default::default(),
        };
        let result = fit(content, text(&case["tool"]), "session-1", &store);
        same(
            &mut report,
            || format!("spill {number}: result"),
            &ubume_json::to_value(&result).unwrap(),
            &case["result"],
        );
        same(
            &mut report,
            || format!("spill {number}: saved"),
            &store.saved.into_inner().unwrap(),
            &case["saved"],
        );
    }
    report.finish("spills");
}

#[test]
fn saved_results_get_the_reference_file_names_in_a_private_folder() {
    let golden = golden("context_texts.json");
    let temporary = tempfile::tempdir().unwrap();
    let mut host = Host::current();
    let folder = temporary.path().to_str().unwrap();
    for name in ["TMPDIR", "TEMP", "TMP"] {
        host.env.set(name, folder);
    }
    let store = SpillFiles::new(&host);
    let mut roots = std::collections::HashSet::new();
    for session in list(&golden["store"]["sessions"]) {
        let (id, want) = (text(&session[0]), text(&session[1]));
        for name in list(&golden["store"]["names"]) {
            let path = store.save(id, text(&name[0]), "content").unwrap();
            let path = Path::new(&path);
            let file = path.file_name().unwrap().to_str().unwrap();
            let (random, encoded) = file.split_once('-').unwrap();
            assert_eq!(random.len(), 12);
            assert_eq!(encoded, text(&name[1]));
            let directory = path.parent().unwrap();
            assert_eq!(
                directory.file_name().unwrap().to_str(),
                want.rsplit('/').next()
            );
            assert_eq!(fs::read_to_string(path).unwrap(), "content");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                for (part, mode) in [(path, 0o600), (directory, 0o700)] {
                    let found = fs::metadata(part).unwrap().permissions().mode();
                    assert_eq!(found & 0o777, mode, "{}", part.display());
                }
            }
            roots.insert(directory.parent().unwrap().to_path_buf());
        }
    }
    assert_eq!(roots.len(), 1);
    let root = roots.into_iter().next().unwrap();
    assert_eq!(root.parent().unwrap(), temporary.path());
    let name = root.file_name().unwrap().to_str().unwrap();
    assert!(name.starts_with("dsh-spill-") && name.len() == 16, "{name}");
}

#[cfg(unix)]
fn link(target: &str, at: &Path) {
    std::os::unix::fs::symlink(target, at).unwrap();
}

#[cfg(not(unix))]
fn link(_target: &str, _at: &Path) {
    unreachable!("cases with links are skipped")
}

fn remove(path: &Path) {
    match fs::symlink_metadata(path) {
        Ok(found) if found.is_dir() => fs::remove_dir_all(path).unwrap(),
        Ok(_) => fs::remove_file(path).unwrap(),
        Err(_) => {}
    }
}

/// Applies one recorded change to the tree.
fn apply(root: &Path, step: &Value) {
    let prepare = |path: &str| {
        let at = root.join(path);
        fs::create_dir_all(at.parent().unwrap()).unwrap();
        remove(&at);
        at
    };
    if let Some(write) = step.get("write") {
        let at = prepare(text(&write[0]));
        let bytes = match write[1].as_str() {
            Some(content) => content.as_bytes().to_vec(),
            None => list(&write[1]["bytes"])
                .iter()
                .map(|byte| byte.as_u64().unwrap() as u8)
                .collect(),
        };
        fs::write(at, bytes).unwrap();
    } else if let Some(made) = step.get("link") {
        link(text(&made[1]), &prepare(text(&made[0])));
    } else if let Some(folder) = step.get("folder") {
        remove(&root.join(text(folder)));
        fs::create_dir_all(root.join(text(folder))).unwrap();
    } else if let Some(path) = step.get("remove") {
        remove(&root.join(text(path)));
    }
}

/// What the inbox does with the changes.
fn change(pending: &mut Vec<Message>, changes: Vec<InboxChange>) {
    for change in changes {
        match change {
            InboxChange::Prepend(message) => pending.insert(0, message),
            InboxChange::Replace(id, message) => {
                let at = pending.iter().position(|old| old.id == id).unwrap();
                pending[at] = message;
            }
            InboxChange::Remove(id) => pending.retain(|old| old.id != id),
        }
    }
}

/// Windows writes its own separator into the paths a message names.
fn portable(value: &Value) -> Value {
    let written = ubume_json::stringify(value);
    if cfg!(windows) {
        ubume_json::parse(&written.replace("\\\\", "/")).unwrap()
    } else {
        value.clone()
    }
}

#[test]
fn instruction_files_are_sent_and_followed_as_the_harness_does() {
    let golden = golden("context_instructions.json");
    let mut report = Report::default();
    for (number, case) in list(&golden["cases"]).iter().enumerate() {
        let uses_links = list(&case["setup"])
            .iter()
            .chain(
                list(&case["rounds"])
                    .iter()
                    .flat_map(|round| list(&round["changes"])),
            )
            .any(|step| step.get("link").is_some());
        if uses_links && cfg!(windows) {
            continue;
        }
        let temporary = tempfile::tempdir().unwrap();
        let root = ubume_agent::fs::real_path(temporary.path().to_str().unwrap()).unwrap();
        let root = Path::new(&root);
        let cwd = text(&case["cwd"]);
        fs::create_dir_all(root.join(cwd)).unwrap();
        if let Some(git) = case["git"].as_str() {
            fs::create_dir_all(root.join(git).join(".git")).unwrap();
        }
        for step in list(&case["setup"]) {
            apply(root, step);
        }
        let mut host = Host::current();
        host.home = root.join("home").to_str().unwrap().to_string();
        let cwd = cwd
            .split('/')
            .fold(root.to_path_buf(), |path, part| path.join(part));
        let cwd = cwd.to_str().unwrap();
        let dsh = root.join("dsh");
        let open = || Instructions::new(&host, cwd, dsh.to_str().unwrap());
        let mut instructions = open();
        let mut log = SessionLog::new(header(), Vec::new()).unwrap();
        let mut pending: Vec<Message> = Vec::new();
        for (index, round) in list(&case["rounds"]).iter().enumerate() {
            for step in list(&round["changes"]) {
                apply(root, step);
            }
            if let Some(count) = round["forget"].as_u64().filter(|&count| count > 0) {
                replace_oldest(&mut log, count as usize);
            }
            if round["resume"] == true {
                instructions = open();
            }
            if round["resume"] == true {
                pending.clear();
            }
            for path in list(&round["touched"]) {
                let path = ubume_text::js::trim(text(path));
                if path.is_empty() {
                    continue;
                }
                let changes = instructions.after_touch(&Seen::of(&log), &pending, path);
                change(&mut pending, changes);
            }
            if let Some(count) = round["compact"].as_u64().filter(|&count| count > 0) {
                replace_oldest(&mut log, count as usize);
            }
            let mut messages = if round["claim"] == true {
                std::mem::take(&mut pending)
            } else {
                Vec::new()
            };
            let desired = instructions.before_step(&Seen::of(&log), &messages, &pending);
            pending.clear();
            if let Some(desired) = desired
                && !messages.iter().any(|old| same_payload(old, &desired))
            {
                messages.push(desired);
            }
            let got: Vec<Value> = messages.iter().map(without_id).collect();
            same(
                &mut report,
                || format!("instructions {number} round {index}"),
                &portable(&got.into()),
                &round["messages"],
            );
            for message in &messages {
                add(&mut log, message);
            }
        }
    }
    report.finish("instructions");
}

/// A conversation of `count` turns of long messages inside an open turn, ready to be compacted.
fn long_conversation(count: usize) -> LiveSession {
    let mut events = vec![
        json!({ "type": "turn/start", "data": { "turn": 1 } }),
        json!({ "type": "request/header", "data": {
            "header": { "config": { "provider": "p", "model": "m" } },
            "reason": "initial",
        } }),
    ];
    for number in 0..count {
        events.push(
            json!({ "type": "user/message", "surfaceOp": "append", "data": {
            "content": [{ "type": "text", "text": "word ".repeat(800) }],
            "source": { "kind": "user" }, "role": "user", "id": format!("m{number}"),
        } }),
        );
    }
    let session = session(&events);
    session
        .append(NewEvent::new("turn/start", json!({ "turn": 2 })))
        .unwrap();
    session
}

/// Answers each request with the next of its replies.
struct Replies<F: FnMut(usize) -> Vec<StreamChunk>> {
    asked: usize,
    reply: F,
}

impl<F: FnMut(usize) -> Vec<StreamChunk>> Summarizer for Replies<F> {
    fn summarize(&mut self, _request: SummaryRequest) -> Result<BlockAssembler, String> {
        let mut answer = BlockAssembler::new();
        for chunk in (self.reply)(self.asked) {
            answer.push(&chunk);
        }
        self.asked += 1;
        Ok(answer)
    }
}

fn replies<F: FnMut(usize) -> Vec<StreamChunk>>(reply: F) -> Replies<F> {
    Replies { asked: 0, reply }
}

fn written(length: usize) -> Vec<StreamChunk> {
    vec![
        StreamChunk::BlockEnd {
            index: 0,
            block: ContentBlock::text("s".repeat(length)),
        },
        StreamChunk::Finish {
            reason: FinishReason::Stop,
            replay_state: None,
        },
    ]
}

fn at(cancel: &CancelToken, overflow_retries: u32) -> At<'_> {
    At {
        context_window: 10_000,
        cancel,
        overflow_retries,
    }
}

fn kinds(session: &LiveSession) -> Vec<String> {
    session.with_log(|log| {
        log.events()
            .iter()
            .map(|event| event.kind.clone())
            .collect()
    })
}

fn last_data(session: &LiveSession) -> Value {
    session.with_log(|log| log.events().last().unwrap().data.clone())
}

fn starts(session: &LiveSession) -> usize {
    let kinds = kinds(session);
    kinds
        .iter()
        .filter(|kind| *kind == "compaction/start")
        .count()
}

#[test]
fn a_second_summary_is_asked_for_when_the_first_leaves_too_much() {
    let cancel = CancelToken::new();
    let session = long_conversation(12);
    // Twelve messages of about a thousand tokens; 8000 are allowed.
    let mut summarizer = replies(|asked| written(if asked == 0 { 32_000 } else { 40 }));
    let outcome = before_step(&session, at(&cancel, 0), &mut summarizer).unwrap();
    assert_eq!(outcome, Outcome::Compacted);
    assert_eq!((summarizer.asked, starts(&session)), (2, 2));
}

#[test]
fn compaction_gives_up_after_two_summaries_that_leave_too_much() {
    let cancel = CancelToken::new();
    let session = long_conversation(12);
    let mut summarizer = replies(|asked| written(if asked == 0 { 36_000 } else { 34_000 }));
    let outcome = before_step(&session, at(&cancel, 0), &mut summarizer).unwrap();
    let Outcome::Failed(message) = outcome else {
        panic!("{outcome:?}");
    };
    assert!(
        message.starts_with("compaction still above threshold after 2 compaction attempts ("),
        "{message}"
    );
    assert_eq!(summarizer.asked, 2);
}

#[test]
fn a_refused_request_is_shortened_once() {
    let cancel = CancelToken::new();
    let session = long_conversation(12);
    let mut summarizer = replies(|_| written(40));
    assert!(!after_overflow(&session, at(&cancel, 1), &mut summarizer).unwrap());
    assert_eq!((summarizer.asked, starts(&session)), (0, 0));
    assert!(after_overflow(&session, at(&cancel, 0), &mut summarizer).unwrap());
    assert_eq!(summarizer.asked, 1);
}

#[test]
fn a_cancelled_turn_is_not_compacted() {
    let cancel = CancelToken::new();
    cancel.cancel();
    let session = long_conversation(12);
    let entries = kinds(&session).len();
    let mut summarizer = replies(|_| written(40));
    let outcome = before_step(&session, at(&cancel, 0), &mut summarizer).unwrap();
    assert_eq!(outcome, Outcome::Nothing);
    assert!(!after_overflow(&session, at(&cancel, 0), &mut summarizer).unwrap());
    assert_eq!((summarizer.asked, kinds(&session).len()), (0, entries));
}

#[test]
fn a_summary_cancelled_on_the_way_closes_its_bracket_and_is_not_retried() {
    for overflow in [false, true] {
        let cancel = CancelToken::new();
        let session = long_conversation(12);
        let mut summarizer = replies(|_| {
            cancel.cancel();
            vec![StreamChunk::Finish {
                reason: FinishReason::Aborted { failure: None },
                replay_state: None,
            }]
        });
        if overflow {
            assert!(!after_overflow(&session, at(&cancel, 0), &mut summarizer).unwrap());
        } else {
            let outcome = before_step(&session, at(&cancel, 0), &mut summarizer).unwrap();
            assert_eq!(outcome, Outcome::Failed(String::new()));
        }
        assert_eq!(kinds(&session).last().unwrap(), "compaction/end");
        assert_eq!(last_data(&session)["error"], "Error");
    }
}

/// An answer the log cannot take: parts nested deeper than a saved session may be.
fn unwritable(_: usize) -> Vec<StreamChunk> {
    let mut block = ContentBlock::text("x");
    for number in 0..80 {
        block = ContentBlock::ToolResult {
            tool_call_id: number.to_string(),
            content: vec![block],
            is_error: None,
        };
    }
    let mut chunks = written(40);
    chunks.insert(0, StreamChunk::BlockEnd { index: 1, block });
    chunks
}

#[test]
fn a_summary_the_log_refuses_still_closes_its_bracket() {
    let cancel = CancelToken::new();
    let session = long_conversation(12);
    let mut summarizer = replies(unwritable);
    let outcome = before_step(&session, at(&cancel, 0), &mut summarizer).unwrap();
    assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
    assert_eq!(kinds(&session).last().unwrap(), "compaction/end");
    assert!(last_data(&session)["error"].is_string());

    // The same after a refused request, where a result was shortened on the way.
    let session = long_conversation(12);
    let result = |seq: u64| {
        json!({ "turn": 2, "step": 1, "message": {
            "role": "user", "id": format!("r{seq}"),
            "source": { "kind": "tool", "callId": "c" },
            "content": [{ "type": "tool-result", "toolCallId": "c",
                "content": [{ "type": "text", "text": "y".repeat(20_000) }] }],
        } })
    };
    let call = json!({ "turn": 2, "step": 1, "message": {
        "role": "assistant", "id": "a",
        "source": { "kind": "model", "provider": "p", "model": "m" },
        "content": [{ "type": "tool-call", "id": "c", "name": "bash", "arguments": "{}" }],
    } });
    session
        .append(NewEvent::append("assistant/message", call))
        .unwrap();
    session
        .append(NewEvent::append("tool/result", result(0)))
        .unwrap();
    assert!(after_overflow(&session, at(&cancel, 0), &mut summarizer).unwrap());
}

#[test]
fn counts_a_server_makes_up_do_not_overflow() {
    let huge = json!(u64::MAX);
    for usage in [
        json!({ "inputTokens": huge, "outputTokens": huge, "cacheReadTokens": huge }),
        json!({ "inputTokens": 1e300, "outputTokens": 1 }),
    ] {
        let session = long_conversation(1);
        let message = json!({ "turn": 2, "step": 1, "usage": usage, "message": {
            "role": "assistant", "id": "a",
            "source": { "kind": "model", "provider": "p", "model": "m" },
            "content": [{ "type": "text", "text": "ok" }],
        } });
        session
            .append(NewEvent::append("assistant/message", message))
            .unwrap();
        let more = json!({ "content": [{ "type": "text", "text": "more" }],
            "source": { "kind": "user" }, "role": "user", "id": "u" });
        session
            .append(NewEvent::append("user/message", more))
            .unwrap();
        let measured = session.with_log(|log| measure(log, None));
        assert!(measured.from_usage);
        assert_eq!(measured.total_tokens, u64::MAX);
    }
}

/// Sets when a file was last changed to `days` ago.
fn age(path: &Path, days: u64) {
    let then = std::time::SystemTime::now() - std::time::Duration::from_secs(days * 86_400);
    let file = fs::File::options().write(true).open(path).unwrap();
    file.set_modified(then).unwrap();
}

#[test]
fn the_sweep_deletes_only_old_results_that_were_saved_here() {
    let temporary = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let base = temporary.path();
    let mut host = Host::current();
    for name in ["TMPDIR", "TEMP", "TMP"] {
        host.env.set(name, base.to_str().unwrap());
    }
    let session = "session-0123456789ab";
    let write = |path: std::path::PathBuf, days: u64| {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "x").unwrap();
        age(&path, days);
        path
    };
    #[cfg(unix)]
    let private = |path: &Path| {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    };
    #[cfg(unix)]
    private(base);
    let gone = write(base.join("dsh-spill-AAAAAA").join(session).join("old"), 31);
    let kept = [
        write(base.join("dsh-spill-BBBBBB").join(session).join("new"), 29),
        write(base.join("dsh-spill-CCCCCC").join("session-backup/old"), 31),
        write(
            base.join("dsh-spill-CCCCCC")
                .join(session)
                .join("deeper/old"),
            31,
        ),
        write(base.join("dsh-spill-test-x").join(session).join("old"), 31),
        write(base.join("other").join(session).join("old"), 31),
        write(elsewhere.path().join(session).join("old"), 31),
    ];
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        // A root, a session and a file that are links.
        symlink(elsewhere.path(), base.join("dsh-spill-DDDDDD")).unwrap();
        let root = base.join("dsh-spill-EEEEEE");
        fs::create_dir(&root).unwrap();
        symlink(elsewhere.path().join(session), root.join(session)).unwrap();
        let folder = base.join("dsh-spill-FFFFFF").join(session);
        fs::create_dir_all(&folder).unwrap();
        symlink(&kept[5], folder.join("old")).unwrap();
        for name in ["AAAAAA", "BBBBBB", "CCCCCC", "EEEEEE", "FFFFFF"] {
            let root = base.join(format!("dsh-spill-{name}"));
            private(&root);
            for entry in fs::read_dir(&root).unwrap() {
                let path = entry.unwrap().path();
                if fs::symlink_metadata(&path).unwrap().is_dir() {
                    private(&path);
                }
            }
        }
    }
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs_f64() * 1000.0;
    SpillFiles::new(&host).sweep(now);
    assert!(!gone.exists());
    // Emptied, so the whole folder of that run went.
    assert!(!base.join("dsh-spill-AAAAAA").exists());
    for path in &kept {
        assert!(path.exists(), "{}", path.display());
    }
    #[cfg(unix)]
    for name in [
        "DDDDDD",
        "EEEEEE/session-0123456789ab",
        "FFFFFF/session-0123456789ab/old",
    ] {
        assert!(
            fs::symlink_metadata(base.join(format!("dsh-spill-{name}"))).is_ok(),
            "{name}"
        );
    }
}
