//! Instruction files. Reference: `dsh-agent-instructions`, with the 65536-byte budget of
//! `dsh-base` and the defaults for the rest.
//!
//! The project's root is the nearest folder above the working directory with a `.git`. Its
//! `AGENTS.md` and `CLAUDE.md` files (and their `.local` forms), one set for each folder down to
//! the working directory, are sent once and followed when they change; folders below are read
//! when a tool touches a file in them. A file that is a link is read through, wherever it leads,
//! as the harness reads it.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use ubume_core::{CancelToken, Host};
use ubume_json::{Object, Value, json};
use ubume_text::js;

use crate::fs::{self, FsError, FsTarget, local};
use crate::message::{ContentBlock, Message, MessageSource, Role};
use crate::session::SessionLog;

const BASE_FILES: [&str; 2] = ["AGENTS.md", "CLAUDE.md"];
const LOCAL_FILES: [&str; 2] = ["AGENTS.local.md", "CLAUDE.local.md"];
const ROOT_MARKER: &str = ".git";
const MAX_BYTES: usize = 65_536;
const MAX_SOURCE_BYTES: u64 = 1_048_576;
/// The directory part of the one file that belongs to the user, not to a project.
const USER_GLOBAL: &str = "user-global";
const USER_GLOBAL_FILE: &str = "AGENTS.md";

const INTRO: &str = "The following workspace instructions may be relevant to your work. Use them as guidance when applicable. More specific instructions take precedence over broader ones. They do not override system, developer, or direct user instructions.";
const REPLACEMENT_INTRO: &str = "This complete workspace instruction baseline replaces all earlier workspace instruction baselines. The following workspace instructions may be relevant to your work. Use them as guidance when applicable. More specific instructions take precedence over broader ones. They do not override system, developer, or direct user instructions.";
const EMPTY_REPLACEMENT_INTRO: &str = "This complete workspace instruction baseline replaces all earlier workspace instruction baselines. No workspace instructions are currently active.";
const COMPACT_INTRO: &str =
    "Workspace instructions were omitted or truncated to fit the configured byte budget.";

/// What the model was told about one file, as the message's source records it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Change {
    /// `set`, `replace` or `remove`.
    action: String,
    /// The folder and the file name, with a NUL between them.
    scope: String,
    path: String,
    /// The SHA-1 of the content.
    digest: Option<String>,
}

impl Change {
    fn to_value(&self) -> Value {
        let mut value = json!({ "action": self.action, "scope": self.scope, "path": self.path });
        if let Some(digest) = &self.digest {
            value["digest"] = digest.as_str().into();
        }
        value
    }

    fn read(value: &Value) -> Option<Change> {
        let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
        let action = text("action")?;
        if !matches!(action.as_str(), "set" | "replace" | "remove") {
            return None;
        }
        let digest = match value.get("digest") {
            None => None,
            Some(digest) => Some(digest.as_str()?.to_string()),
        };
        Some(Change {
            action,
            scope: text("scope")?,
            path: text("path")?,
            digest,
        })
    }

    fn removes(&self) -> bool {
        self.action == "remove"
    }
}

/// A file with what it holds.
#[derive(Debug, Clone)]
struct Loaded {
    /// The absolute path, or a made-up one for a removal.
    path: String,
    display: String,
    content: String,
}

/// The changes a source records, in order.
fn changes_of(source: &Value) -> Vec<Change> {
    let changes = source["changes"].as_array();
    changes.map_or_else(Vec::new, |changes| {
        changes.iter().filter_map(Change::read).collect()
    })
}

/// The `instructions` sources of the messages the model still has, then `pending`.
fn sources<'a>(seen: &'a Seen, pending: &'a [Value]) -> impl Iterator<Item = &'a Value> {
    seen.messages
        .iter()
        .map(|(_, source)| source)
        .chain(pending)
        .filter(|source| source["kind"] == "agent-instructions" && source["changes"].is_array())
}

/// Entries by key, in the order their keys first appeared.
fn put(entries: &mut Vec<Change>, change: Change) {
    match entries.iter_mut().find(|known| known.scope == change.scope) {
        Some(known) => *known = change,
        None => entries.push(change),
    }
}

fn add(list: &mut Vec<String>, item: String) {
    if !list.contains(&item) {
        list.push(item);
    }
}

fn scope_of(directory: &str, name: &str) -> String {
    format!("{directory}\0{name}")
}

fn split_scope(scope: &str) -> (&str, &str) {
    scope.split_once('\0').unwrap_or((scope, ""))
}

/// SHA-1, which the log keeps to recognise a file's content.
fn sha1(text: &str) -> String {
    let mut state: [u32; 5] = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0];
    let mut data = text.as_bytes().to_vec();
    data.push(0x80);
    while data.len() % 64 != 56 {
        data.push(0);
    }
    data.extend((text.len() as u64 * 8).to_be_bytes());
    for chunk in data.as_chunks::<64>().0 {
        let mut words = [0u32; 80];
        for (word, bytes) in words.iter_mut().zip(chunk.as_chunks::<4>().0) {
            *word = u32::from_be_bytes(*bytes);
        }
        for i in 16..80 {
            words[i] = (words[i - 3] ^ words[i - 8] ^ words[i - 14] ^ words[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = state;
        for (i, word) in words.iter().enumerate() {
            let (f, k) = match i {
                0..20 => ((b & c) | (!b & d), 0x5a827999),
                20..40 => (b ^ c ^ d, 0x6ed9eba1),
                40..60 => ((b & c) | (b & d) | (c & d), 0x8f1bbcdc),
                _ => (b ^ c ^ d, 0xca62c1d6),
            };
            let next = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*word);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, next);
        }
        for (total, part) in state.iter_mut().zip([a, b, c, d, e]) {
            *total = total.wrapping_add(part);
        }
    }
    state.iter().fold(String::new(), |mut hex, word| {
        let _ = write!(hex, "{word:08x}");
        hex
    })
}

/// How a file's part of a message is written.
type Section<'a> = dyn Fn(&Loaded) -> String + 'a;

/// What was left out of a message, or cut.
struct Cut<'a> {
    omitted: &'a [Loaded],
    /// The path, its length, and how much of it is in the message.
    truncated: Option<(&'a str, usize, usize)>,
}

const NOTHING_CUT: Cut<'static> = Cut {
    omitted: &[],
    truncated: None,
};

fn marker(cut: &Cut<'_>) -> String {
    let mut parts = Vec::new();
    if !cut.omitted.is_empty() {
        let paths: Vec<&str> = cut
            .omitted
            .iter()
            .map(|file| file.display.as_str())
            .collect();
        parts.push(format!("omitted {}", paths.join(", ")));
    }
    if let Some((path, from, to)) = cut.truncated {
        parts.push(format!("truncated {path} from {from} to {to} bytes"));
    }
    if parts.is_empty() {
        return String::new();
    }
    format!(
        "Workspace instruction budget {MAX_BYTES} bytes: {}",
        parts.join("; ")
    )
}

/// Keeps a file from ending the frame it is quoted in. Only this exact spelling is changed, as
/// in the reference.
fn escape(text: &str) -> String {
    text.replace("</system-reminder>", "<\\/system-reminder>")
}

fn joined(blocks: &[String]) -> String {
    let blocks: Vec<&str> = blocks
        .iter()
        .map(String::as_str)
        .filter(|block| !block.is_empty())
        .collect();
    escape(&blocks.join("\n\n"))
}

fn frame(files: &[Loaded], cut: &Cut<'_>, intro: &str, section: &Section<'_>) -> String {
    let mut blocks = vec![marker(cut), intro.to_string()];
    blocks.extend(files.iter().map(section));
    format!("<system-reminder>\n{}\n</system-reminder>", joined(&blocks))
}

/// The longest start of `text` of at most `bytes` bytes that ends between characters.
fn start_of(text: &str, bytes: usize) -> &str {
    let mut end = bytes.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Puts `files`, broadest first, into one message of at most [`MAX_BYTES`]: the broadest are
/// left out first, then the last one is cut. Returns the text and the files it represents.
fn fit_budget(files: &[Loaded], intro: &str, section: &Section<'_>) -> (String, Vec<Loaded>) {
    let full = frame(files, &NOTHING_CUT, intro, section);
    if full.len() <= MAX_BYTES {
        return (full, files.to_vec());
    }
    for start in 1..files.len() {
        let cut = Cut {
            omitted: &files[..start],
            truncated: None,
        };
        let text = frame(&files[start..], &cut, intro, section);
        if text.len() <= MAX_BYTES {
            return (text, files[start..].to_vec());
        }
    }
    let Some((last, omitted)) = files.split_last() else {
        return (String::new(), Vec::new());
    };
    let original = last.content.len();
    let shortened = |bytes: usize| Loaded {
        content: start_of(&last.content, bytes).to_string(),
        ..last.clone()
    };
    let cut = |included: usize| Cut {
        omitted,
        truncated: Some((&last.display, original, included)),
    };
    for intro in [intro, COMPACT_INTRO] {
        let (mut low, mut high) = (0, original as i64);
        let mut best = shortened(0);
        while low <= high {
            let mid = (low + high) / 2;
            let candidate = shortened(mid as usize);
            let text = frame(
                std::slice::from_ref(&candidate),
                &cut(candidate.content.len()),
                intro,
                section,
            );
            if text.len() <= MAX_BYTES {
                best = candidate;
                low = mid + 1;
            } else {
                high = mid - 1;
            }
        }
        let included = best.content.len();
        let text = frame(std::slice::from_ref(&best), &cut(included), intro, section);
        if text.len() <= MAX_BYTES {
            let represented = if included > 0 || original == 0 {
                vec![last.clone()]
            } else {
                Vec::new()
            };
            return (text, represented);
        }
    }
    let notice = escape(&marker(&cut(0)));
    let with_heading = joined(&[notice.clone(), section(&shortened(0))]);
    if with_heading.len() <= MAX_BYTES {
        let represented = (original == 0).then(|| last.clone());
        return (with_heading, represented.into_iter().collect());
    }
    (start_of(&notice, MAX_BYTES).to_string(), Vec::new())
}

fn baseline_section(file: &Loaded) -> String {
    format!("Instructions from: {}\n\n{}", file.display, file.content)
}

/// A file on the disk, as far as discovery asks about it.
enum Found {
    Present(FsTarget, u64),
    Absent,
    /// It could not be looked at, so what is known about it stays.
    Unavailable,
}

/// The instruction files of one session.
pub struct Instructions {
    host: Host,
    cwd: String,
    dsh_home: String,
    /// For the baseline last loaded: its identity, and the files that did not fit into it.
    prepared: Option<(String, HashSet<String>)>,
}

/// The instruction messages the conversation holds. It is taken from the log first, so that no
/// file is read while the log is locked.
#[derive(Debug, Default, Clone)]
pub struct Seen {
    /// Their content and source, oldest first.
    messages: Vec<(Value, Value)>,
}

impl Seen {
    pub fn of(log: &SessionLog) -> Seen {
        let events = log.nodes().iter().filter_map(|&seq| {
            let event = log.events().get(usize::try_from(seq).ok()?)?;
            (event.kind == "user/message").then_some(&event.data)
        });
        let messages = events
            .filter(|data| data["source"]["kind"] == "agent-instructions")
            .map(|data| (data["content"].clone(), data["source"].clone()))
            .collect();
        Seen { messages }
    }
}

/// A change to the messages that wait for the next step.
#[derive(Debug, Clone, PartialEq)]
pub enum InboxChange {
    /// Put it in front of the others.
    Prepend(Message),
    /// Put it where the message with this id waits.
    Replace(String, Message),
    /// Give up the message with this id.
    Remove(String),
}

/// Whether a message is one of these, which the harness finds among those that wait.
pub fn is_instructions(message: &Message) -> bool {
    message.source.to_value()["kind"] == "agent-instructions"
}

/// Whether two messages say the same, whatever their ids.
pub fn same_payload(left: &Message, right: &Message) -> bool {
    left.content == right.content && left.source.to_value() == right.source.to_value()
}

/// `syncInbox`: how the waiting messages must change so that `desired` is the only instructions
/// message among them, or none when there is nothing to say or it has been said.
pub fn sync_inbox(
    seen: &Seen,
    claimed: &[Message],
    pending: &[Message],
    desired: Option<Message>,
) -> Vec<InboxChange> {
    let pending: Vec<&Message> = pending.iter().filter(|m| is_instructions(m)).collect();
    let remove = |message: &&Message| InboxChange::Remove(message.id.clone());
    let desired = desired
        .filter(|new| !claimed.iter().any(|old| same_payload(old, new)) && !supplied(seen, new));
    let Some(desired) = desired else {
        return pending.iter().map(remove).collect();
    };
    if let Some(reused) = pending.iter().find(|old| same_payload(old, &desired)) {
        let others = pending.iter().filter(|old| old.id != reused.id);
        return others.map(remove).collect();
    }
    let Some((replaced, others)) = pending.split_first() else {
        return vec![InboxChange::Prepend(desired)];
    };
    let first = InboxChange::Replace(replaced.id.clone(), desired);
    [first]
        .into_iter()
        .chain(others.iter().map(remove))
        .collect()
}

/// What reconciling needs to know of this pre-step.
struct Pass<'a> {
    root: &'a str,
    /// The sources of the messages of this pre-step that the log does not hold yet.
    authority: &'a [Value],
    /// The sources of the instructions messages that wait to be sent.
    waiting: &'a [Value],
    include_baseline: bool,
    excluded: Option<&'a HashSet<String>>,
    touched: Option<&'a str>,
}

impl Instructions {
    /// `cwd` is the session's working directory and `dsh_home` the harness home Ubume made.
    pub fn new(host: &Host, cwd: &str, dsh_home: &str) -> Instructions {
        let flavor = host.flavor();
        Instructions {
            host: host.clone(),
            cwd: cwd.to_string(),
            dsh_home: flavor.resolve(&host.cwd, &[dsh_home]),
            prepared: None,
        }
    }

    fn resolve(&self, base: &str, path: &str) -> String {
        self.host.flavor().resolve(base, &[path])
    }

    fn relative(&self, from: &str, to: &str) -> String {
        self.host.flavor().relative(&self.host.cwd, from, to)
    }

    fn dirname<'a>(&self, path: &'a str) -> &'a str {
        self.host.flavor().dirname(path)
    }

    fn stat(&self, path: &str) -> Found {
        let Ok(target) = fs::resolve(&self.host, &self.cwd, path) else {
            return Found::Unavailable;
        };
        match local::probe(&target.key) {
            Ok(Some(found)) if found.is_file => Found::Present(target, found.size),
            Ok(_) => Found::Absent,
            Err(_) => Found::Unavailable,
        }
    }

    /// The text of a file of acceptable size.
    fn read(target: &FsTarget, size: u64) -> Option<String> {
        if size > MAX_SOURCE_BYTES {
            return None;
        }
        read_within(target, MAX_SOURCE_BYTES).ok()?
    }

    fn project_root(&self) -> String {
        let start = self.resolve(&self.host.cwd, &self.cwd);
        let mut current = start.clone();
        loop {
            let marker = self.host.flavor().join(&[&current, ROOT_MARKER]);
            let exists = fs::resolve(&self.host, &self.cwd, &marker)
                .and_then(|target| local::probe(&target.key))
                .is_ok_and(|found| found.is_some());
            if exists {
                return current;
            }
            let parent = self.dirname(&current);
            if parent == current {
                return start;
            }
            current = parent.to_string();
        }
    }

    /// The folders from `root` down to `directory`.
    fn chain(&self, root: &str, directory: &str) -> Vec<String> {
        let root = self.resolve(&self.host.cwd, root);
        let mut current = self.resolve(&self.host.cwd, directory);
        let mut chain = Vec::new();
        while current != root {
            let parent = self.dirname(&current).to_string();
            chain.push(current.clone());
            if parent == current {
                break;
            }
            current = parent;
        }
        chain.push(root);
        chain.reverse();
        chain
    }

    /// The folders below the working directory on the way to a touched file.
    fn below(&self, touched: &str) -> Vec<String> {
        let root = self.resolve(&self.host.cwd, &self.cwd);
        let file = self.resolve(&root, touched);
        let directory = self.dirname(&file);
        let relative = self.relative(&root, directory);
        if relative.is_empty()
            || relative.starts_with("..")
            || self.host.flavor().is_absolute(&relative)
        {
            return Vec::new();
        }
        self.chain(&root, directory).split_off(1)
    }

    fn user_global_display(&self) -> String {
        let default = self.host.join(&[&self.host.home, ".dsh"]);
        let home = if self.dsh_home == default {
            "~/.dsh"
        } else {
            "$DSH_HOME"
        };
        format!("{home}/{USER_GLOBAL_FILE}")
    }

    fn scope_for(&self, display: &str) -> String {
        let user = matches!(display, "~/.dsh/AGENTS.md" | "$DSH_HOME/AGENTS.md");
        let directory = if user {
            USER_GLOBAL
        } else {
            self.dirname(display)
        };
        scope_of(directory, self.host.flavor().basename(display, None))
    }

    /// Every instruction file of the baseline that can be read, broadest first.
    fn load_baseline(&self, root: &str) -> Vec<Loaded> {
        let mut candidates = vec![(
            self.host.join(&[&self.dsh_home, USER_GLOBAL_FILE]),
            self.user_global_display(),
        )];
        for directory in self.chain(root, &self.cwd) {
            for name in BASE_FILES.iter().chain(&LOCAL_FILES) {
                let path = self.host.join(&[&directory, name]);
                let display = self.relative(root, &path);
                candidates.push((path, display));
            }
        }
        let mut seen = HashSet::new();
        let mut loaded = Vec::new();
        for (path, display) in candidates {
            let Found::Present(target, size) = self.stat(&path) else {
                continue;
            };
            if !seen.insert(path.clone()) {
                continue;
            }
            if let Some(content) = Instructions::read(&target, size) {
                loaded.push(Loaded {
                    path,
                    display,
                    content,
                });
            }
        }
        loaded
    }

    /// Drops a file that says the same as an earlier one of its folder.
    fn distinct(&self, files: &[Loaded]) -> Vec<Loaded> {
        let mut seen = HashSet::new();
        files
            .iter()
            .filter(|file| {
                let digest = sha1(js::trim(&file.content));
                seen.insert((self.dirname(&file.display).to_string(), digest))
            })
            .cloned()
            .collect()
    }

    fn baseline_changes(&self, files: &[Loaded]) -> Vec<Change> {
        let mut changes = Vec::new();
        for file in files {
            put(
                &mut changes,
                Change {
                    action: "set".to_string(),
                    scope: self.scope_for(&file.display),
                    path: file.display.clone(),
                    digest: Some(sha1(&file.content)),
                },
            );
        }
        changes
    }

    fn identity(&self, root: &str) -> String {
        ubume_json::stringify(&json!({
            "projectRoot": self.relative(&self.cwd, root),
            "projectRootMarkers": [ROOT_MARKER],
            "maxBytes": MAX_BYTES,
            "maxSourceBytes": MAX_SOURCE_BYTES,
            "instructionFileCandidates": BASE_FILES,
            "localInstructionFileCandidates": LOCAL_FILES,
        }))
    }

    /// `compose`: the one message that brings the model up to date, if anything has to be said.
    /// With nothing touched, a message that already waits is kept as it is.
    fn compose(
        &mut self,
        seen: &Seen,
        claimed: &[Message],
        pending: &[Message],
        touched: Option<&str>,
    ) -> Option<Message> {
        let pending: Vec<&Message> = pending.iter().filter(|m| is_instructions(m)).collect();
        if let (None, Some(first)) = (touched, pending.first()) {
            return Some((*first).clone());
        }
        let source = |message: &&Message| message.source.to_value();
        let waiting: Vec<Value> = pending.iter().map(source).collect();
        let mut authority: Vec<Value> = claimed.iter().map(|m| m.source.to_value()).collect();
        let root = self.project_root();
        let identity = self.identity(&root);
        let baseline = authority
            .iter()
            .rev()
            .chain(seen.messages.iter().rev().map(|(_, source)| source))
            .find(|source| source["kind"] == "agent-instructions" && source["baseline"] == true)
            .cloned();
        let keep = baseline
            .as_ref()
            .is_some_and(|source| source["baselineIdentity"] == identity.as_str());
        let mut excluded = self
            .prepared
            .as_ref()
            .filter(|(known, _)| keep && *known == identity)
            .map(|(_, excluded)| excluded.clone());

        let mut content = Vec::new();
        let mut changes: Vec<Change> = Vec::new();
        let mut preparation = None;
        let mut new_baseline = false;
        if baseline.is_none() || !keep || excluded.is_none() {
            let replacing = baseline.as_ref().filter(|_| !keep);
            let observed = self.load_baseline(&root);
            let distinct = self.distinct(&observed);
            let observed = if distinct.is_empty() {
                Vec::new()
            } else {
                observed
            };
            let rendered = (!distinct.is_empty() || replacing.is_some()).then(|| {
                let intro = match replacing {
                    None => INTRO,
                    Some(_) if distinct.is_empty() => EMPTY_REPLACEMENT_INTRO,
                    Some(_) => REPLACEMENT_INTRO,
                };
                fit_budget(&distinct, intro, &baseline_section)
            });
            let (text, included) = rendered.unwrap_or_default();
            let included = self.baseline_changes(&included);
            let mut left_out: HashSet<String> = self
                .baseline_changes(&observed)
                .into_iter()
                .map(|change| change.scope)
                .collect();
            for change in &included {
                left_out.remove(&change.scope);
            }
            excluded = Some(left_out.clone());
            preparation = Some((identity.clone(), left_out));
            if !keep && !text.is_empty() {
                content.push(ContentBlock::text(text));
                if let Some(replaced) = replacing {
                    changes.extend(
                        changes_of(replaced)
                            .into_iter()
                            .filter(|change| {
                                !change.removes()
                                    && !included.iter().any(|new| new.scope == change.scope)
                            })
                            .map(|change| Change {
                                action: "remove".to_string(),
                                digest: None,
                                ..change
                            }),
                    );
                }
                changes.extend(included);
                authority.push(source_value(true, &identity, &changes));
                new_baseline = true;
            }
        }
        let pass = Pass {
            root: &root,
            authority: &authority,
            waiting: &waiting,
            include_baseline: keep,
            excluded: excluded.as_ref().filter(|_| keep),
            touched,
        };
        if let Some((text, updated)) = self.update(seen, &pass) {
            content.push(ContentBlock::text(text));
            changes.extend(updated);
        }
        if preparation.is_some() {
            self.prepared = preparation;
        }
        if content.is_empty() {
            return None;
        }
        let source = source_value(new_baseline, &identity, &changes);
        let Value::Object(source) = source else {
            return None;
        };
        Some(Message::new(
            Role::User,
            content,
            MessageSource::Other(source),
        ))
    }

    /// `reconcileInstructionContext`: compares what the model was told with what the files now
    /// say, and writes the differences.
    fn update(&self, seen: &Seen, pass: &Pass<'_>) -> Option<(String, Vec<Change>)> {
        let mut effective: Vec<Change> = Vec::new();
        for source in sources(seen, pass.authority) {
            for change in changes_of(source) {
                put(&mut effective, change);
            }
        }
        let files = || BASE_FILES.iter().chain(&LOCAL_FILES);
        let directory_of = |directory: &str| {
            let relative = self.relative(pass.root, directory);
            if relative.is_empty() {
                ".".to_string()
            } else {
                relative
            }
        };
        let mut baseline = vec![scope_of(USER_GLOBAL, USER_GLOBAL_FILE)];
        for directory in self.chain(pass.root, &self.cwd) {
            let directory = directory_of(&directory);
            baseline.extend(files().map(|name| scope_of(&directory, name)));
        }
        let mut scopes: Vec<String> = Vec::new();
        if pass.include_baseline {
            for scope in &baseline {
                add(&mut scopes, scope.clone());
            }
        }
        let skip = |scope: &str| !pass.include_baseline && baseline.iter().any(|s| s == scope);
        for change in pass.waiting.iter().flat_map(changes_of) {
            if !skip(&change.scope) {
                add(&mut scopes, change.scope);
            }
        }
        for change in &effective {
            if skip(&change.scope) {
                continue;
            }
            let (directory, _) = split_scope(&change.scope);
            if directory == USER_GLOBAL {
                add(&mut scopes, scope_of(USER_GLOBAL, USER_GLOBAL_FILE));
            } else {
                for name in files() {
                    add(&mut scopes, scope_of(directory, name));
                }
            }
        }
        for directory in pass
            .touched
            .map(|path| self.below(path))
            .unwrap_or_default()
        {
            let directory = directory_of(&directory);
            for name in files() {
                add(&mut scopes, scope_of(&directory, name));
            }
        }

        let mut directories: Vec<(&str, Vec<&str>)> = Vec::new();
        for scope in &scopes {
            let (directory, _) = split_scope(scope);
            match directories
                .iter_mut()
                .find(|(known, _)| *known == directory)
            {
                Some((_, of_it)) => of_it.push(scope),
                None => directories.push((directory, vec![scope])),
            }
        }

        let mut items: Vec<(Change, Loaded)> = Vec::new();
        let mut seen_paths = HashSet::new();
        let removal = |scope: &str, path: &str| {
            let change = Change {
                action: "remove".to_string(),
                scope: scope.to_string(),
                path: path.to_string(),
                digest: None,
            };
            let file = Loaded {
                path: format!("removed:{scope}"),
                display: path.to_string(),
                content: String::new(),
            };
            (change, file)
        };
        let known = |scope: &str| {
            effective
                .iter()
                .find(|change| change.scope == scope && !change.removes())
        };
        for (directory, of_directory) in directories {
            let mut probed = Vec::new();
            for scope in of_directory {
                let excluded = pass
                    .excluded
                    .is_some_and(|excluded| excluded.contains(scope))
                    && baseline.iter().any(|s| s == scope);
                if !excluded {
                    probed.push(scope);
                } else if let Some(previous) = known(scope) {
                    items.push(removal(scope, &previous.path));
                }
            }
            let first_item = items.len();
            let mut added_paths = Vec::new();
            let mut digests = HashSet::new();
            for scope in probed {
                let previous = known(scope);
                let (_, name) = split_scope(scope);
                let base = match directory {
                    USER_GLOBAL => self.dsh_home.clone(),
                    "." => pass.root.to_string(),
                    _ => self.host.join(&[pass.root, directory]),
                };
                let path = self.host.join(&[&base, name]);
                let (target, size) = match self.stat(&path) {
                    Found::Present(target, size) => (target, size),
                    Found::Absent => {
                        if let Some(previous) = previous {
                            items.push(removal(scope, &previous.path));
                        }
                        continue;
                    }
                    Found::Unavailable => {
                        if previous.is_none() {
                            continue;
                        }
                        // One file that cannot be looked at leaves its whole folder as it was.
                        items.truncate(first_item);
                        for path in &added_paths {
                            seen_paths.remove(path);
                        }
                        break;
                    }
                };
                if !seen_paths.insert(path.clone()) {
                    continue;
                }
                added_paths.push(path.clone());
                let Some(content) = Instructions::read(&target, size) else {
                    continue;
                };
                let display = if directory == USER_GLOBAL {
                    self.user_global_display()
                } else {
                    self.relative(pass.root, &path)
                };
                if !digests.insert(sha1(js::trim(&content))) {
                    if let Some(previous) = previous {
                        items.push(removal(scope, &previous.path));
                    }
                    continue;
                }
                let digest = sha1(&content);
                if previous.is_some_and(|previous| {
                    previous.path == display && previous.digest.as_ref() == Some(&digest)
                }) {
                    continue;
                }
                let change = Change {
                    action: if previous.is_some() { "replace" } else { "set" }.to_string(),
                    scope: scope.to_string(),
                    path: display.clone(),
                    digest: Some(digest),
                };
                let file = Loaded {
                    path,
                    display,
                    content,
                };
                items.push((change, file));
            }
        }
        if items.is_empty() {
            return None;
        }
        let files: Vec<Loaded> = items.iter().map(|(_, file)| file.clone()).collect();
        let changes: HashMap<&str, &Change> = items
            .iter()
            .map(|(change, file)| (file.path.as_str(), change))
            .collect();
        let section = |file: &Loaded| {
            changes
                .get(file.path.as_str())
                .map_or_else(String::new, |change| self.changed_section(change, file))
        };
        let (text, represented) = fit_budget(&files, "", &section);
        let changes: Vec<Change> = items
            .iter()
            .filter(|(_, file)| represented.iter().any(|kept| kept.path == file.path))
            .map(|(change, _)| change.clone())
            .collect();
        (!text.is_empty() && !changes.is_empty()).then_some((text, changes))
    }

    fn changed_section(&self, change: &Change, file: &Loaded) -> String {
        match change.action.as_str() {
            "set" => {
                let scope = self.scope_for(&file.display);
                format!(
                    "Additional instructions from: {}\n\nThese instructions apply to work under \
                     `{}`. Use them as guidance when relevant; more specific instructions take \
                     precedence. They do not override system, developer, or direct user \
                     instructions.\n\n{}",
                    file.display,
                    split_scope(&scope).0,
                    file.content
                )
            }
            "remove" => format!(
                "Instructions removed: {}\n\nThe previously loaded instructions from this file \
                 no longer apply.",
                change.path
            ),
            _ => format!(
                "Updated instructions from: {}\n\nThis file changed after it was loaded. Use the \
                 following content instead of the previously loaded instructions from this \
                 file.\n\n{}",
                change.path, file.content
            ),
        }
    }

    /// What a `read`, `write` or `edit` of `path` changes about what waits, looked at once the
    /// step it was part of has ended. `pending` is what waits for the next step.
    pub fn after_touch(
        &mut self,
        seen: &Seen,
        pending: &[Message],
        path: &str,
    ) -> Vec<InboxChange> {
        let desired = self.compose(seen, &[], pending, Some(path));
        sync_inbox(seen, &[], pending, desired)
    }

    /// The message a step about to start should carry, given the messages it took from the inbox
    /// and those that still wait. The caller takes the waiting ones out and puts this after the
    /// last claimed message; a step that does not start goes through [`sync_inbox`] instead.
    pub fn before_step(
        &mut self,
        seen: &Seen,
        claimed: &[Message],
        pending: &[Message],
    ) -> Option<Message> {
        self.compose(seen, claimed, pending, None)
    }
}

/// The text of a file, or None as soon as it turns out to be longer than `limit`: a file can
/// grow after it was looked at.
fn read_within(target: &FsTarget, limit: u64) -> Result<Option<String>, FsError> {
    let enough = CancelToken::new();
    let mut text = String::new();
    let mut long = false;
    let read = local::stream_text(target, &enough, &mut |piece| {
        long |= (text.len() + piece.len()) as u64 > limit;
        if long {
            enough.cancel();
        } else {
            text.push_str(piece);
        }
    });
    if long {
        return Ok(None);
    }
    read.map(|()| Some(text))
}

/// The source of an instructions message.
fn source_value(baseline: bool, identity: &str, changes: &[Change]) -> Value {
    let mut source = Object::new();
    source.insert("kind".into(), "agent-instructions".into());
    source.insert("form".into(), "instructions".into());
    if baseline {
        source.insert("baseline".into(), true.into());
        source.insert("baselineIdentity".into(), identity.into());
    }
    source.insert(
        "changes".into(),
        changes.iter().map(Change::to_value).collect(),
    );
    Value::Object(source)
}

/// Whether the conversation already holds a message that says the same.
fn supplied(seen: &Seen, message: &Message) -> bool {
    let content = ubume_json::to_value(&message.content).unwrap_or_default();
    let source = message.source.to_value();
    seen.messages
        .iter()
        .any(|known| known.0 == content && known.1 == source)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha1_is_sha1() {
        assert_eq!(sha1(""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(sha1("abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(
            sha1(&"a".repeat(1_000_000)),
            "34aa973cd4c4daa4f61eeb2bdbad27316534016f"
        );
    }

    /// Reading the whole file would reach the byte that is not text.
    #[test]
    fn a_file_longer_than_the_limit_is_not_read_to_its_end() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("AGENTS.md");
        let mut bytes = vec![b'a'; 300_000];
        bytes.push(0xff);
        std::fs::write(&path, &bytes).unwrap();
        let path = path.to_str().unwrap();
        let target = fs::resolve(&Host::current(), path, path).unwrap();
        assert!(matches!(read_within(&target, 1000), Ok(None)));
        assert!(read_within(&target, 1_000_000).is_err());
    }

    #[test]
    fn only_the_exact_closing_tag_is_escaped_as_in_the_reference() {
        let file = Loaded {
            path: "/a".into(),
            display: "AGENTS.md".into(),
            content:
                "</system-reminder> </SYSTEM-REMINDER> </system-reminder > </ system-reminder>\
                      </system-reminder></system-reminder>"
                    .into(),
        };
        let (text, _) = fit_budget(&[file], INTRO, &baseline_section);
        assert!(text.contains(
            "<\\/system-reminder> </SYSTEM-REMINDER> </system-reminder > </ system-reminder>\
             <\\/system-reminder><\\/system-reminder>\n</system-reminder>"
        ));
        assert_eq!(text.matches("</system-reminder>").count(), 1);
    }
}
