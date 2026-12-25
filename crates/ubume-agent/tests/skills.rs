//! Skill files, the catalog of them and `/name`: compared with the harness, and as an agent
//! with a scripted model sees them.

#[path = "support/bench.rs"]
mod bench;

use std::path::Path;
use std::sync::Arc;

use bench::{Bench, calls, entries, results, say, says, text_of};
use ubume_agent::agent::Agent;
use ubume_agent::message::{ContentBlock, Message, MessageSource, Role};
use ubume_agent::tools::skill::{
    Sources, catalog_message, entry, invoked_names, parse_header, render_content,
};
use ubume_core::{Env, Host, Platform};
use ubume_json::{Value, json};
use ubume_testkit::{Report, load_golden};

fn golden() -> Value {
    load_golden("agent", "skills.json")
}

/// Headers this runtime refuses although the reference may read them: what its parser would
/// make of them is not certain to be what `yaml` makes of them, and a mistake could show a
/// hidden skill. They ask for a merge, which can set any field; hold a CR that does not end a
/// line; or have a line of nothing but a colon.
fn refused_here(raw: &str) -> bool {
    let header = raw.split("\n---").next().unwrap_or(raw);
    raw.contains("!!merge")
        || header
            .replace("\r\n", "\n")
            .trim_end_matches('\r')
            .contains('\r')
        || header.lines().any(|line| line.trim() == ":")
}

#[test]
fn headers_are_read_as_the_harness_reads_them() {
    let golden = golden();
    let mut report = Report::default();
    for case in golden["headers"].as_array().unwrap() {
        let raw = case[0].as_str().unwrap();
        let got = parse_header(raw).map(|header| {
            let mut value = json!({
                "name": header.name,
                "description": header.description,
                "invocation": {
                    "modelInvocable": header.model_invocable,
                    "userInvocable": header.user_invocable,
                },
                "content": header.content,
            });
            if let Some(when) = header.when_to_use {
                value["whenToUse"] = when.into();
            }
            value
        });
        let want = (!case[1].is_null()).then(|| case[1].clone());
        let want = want.filter(|_| !refused_here(raw));
        report.check(|| format!("{raw:?}"), got, want);
    }
    report.finish("skill headers");
}

#[cfg(unix)]
fn link(target: &str, path: &Path) -> bool {
    std::os::unix::fs::symlink(target, path).unwrap();
    true
}

/// Links and modes are made on Unix only.
#[cfg(not(unix))]
fn link(_: &str, _: &Path) -> bool {
    false
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u64) {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::Permissions::from_mode(mode as u32);
    std::fs::set_permissions(path, mode).unwrap();
}

#[cfg(not(unix))]
fn set_mode(_: &Path, _: u64) {}

#[test]
fn folders_are_searched_as_the_harness_searches_them() {
    let golden = golden();
    let mut report = Report::default();
    for (number, case) in golden["trees"].as_array().unwrap().iter().enumerate() {
        let entries = case["entries"].as_array().unwrap();
        let needs_unix = entries
            .iter()
            .any(|e| e.get("link").is_some() || e.get("mode").is_some());
        if needs_unix && !cfg!(unix) {
            continue;
        }
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap();
        let at = |path: &Value| root.join(path.as_str().unwrap());
        std::fs::create_dir_all(root.join("work")).unwrap();
        for entry in entries {
            let path = at(&entry["path"]);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            if entry.get("dir").is_some() {
                std::fs::create_dir_all(&path).unwrap();
            } else if let Some(target) = entry.get("link") {
                assert!(link(target.as_str().unwrap(), &path));
            } else if let Some(bytes) = entry.get("bytes") {
                let bytes = bytes.as_array().unwrap().iter();
                let bytes: Vec<u8> = bytes.map(|b| b.as_u64().unwrap() as u8).collect();
                std::fs::write(&path, bytes).unwrap();
            } else {
                std::fs::write(&path, entry["content"].as_str().unwrap()).unwrap();
            }
            if let Some(mode) = entry.get("mode") {
                set_mode(&path, mode.as_u64().unwrap());
            }
        }

        let text = |path: &Path| path.to_string_lossy().into_owned();
        let mut env = Env::default();
        env.set("DSH_AGENTS_HOME", &text(&root.join("agents")));
        if case["bundled"] == json!(true) {
            env.set("DSH_BUNDLED_SKILL_DIR", &text(&root.join("bundled")));
        }
        let home = text(&root.join("home"));
        let host = Host::new(Platform::current(), env, &home, &text(&root));
        let sources = Sources::new(&host, &text(&root.join("dsh")));
        let cwd = text(&at(&case["cwd"]));
        let snapshot = sources.snapshot(Some(&cwd));
        for entry in entries.iter().filter(|e| e.get("mode").is_some()) {
            set_mode(&at(&entry["path"]), 0o700);
        }

        let what = |part: &str| format!("tree {number} {part}: {entries:?}");
        report.check(
            || what("complete"),
            snapshot.complete,
            case["complete"] == json!(true),
        );
        let got: Vec<Value> = snapshot
            .skills
            .iter()
            .map(|skill| {
                let header = &skill.header;
                let rendered =
                    render_content(&header.name, Some(&skill.directory), &header.content);
                let rendered = rendered.replace(&text(&root), "${root}").replace('\\', "/");
                json!({
                    "name": header.name,
                    "description": header.description,
                    "source": skill.source,
                    "model": header.model_invocable,
                    "user": header.user_invocable,
                    "rendered": rendered,
                })
            })
            .collect();
        report.check(|| what("skills"), Value::from(got), case["skills"].clone());
    }
    report.finish("skill folders");
}

#[test]
fn the_catalog_the_content_and_the_names_are_the_harness_s() {
    let golden = golden();
    let mut report = Report::default();
    for case in golden["catalogs"].as_array().unwrap() {
        let skills = case["skills"].as_array().unwrap().iter();
        let entries: Vec<_> = skills
            .map(|skill| {
                entry(
                    skill["name"].as_str().unwrap(),
                    skill["description"].as_str().unwrap(),
                )
            })
            .collect();
        for (key, update) in [("first", false), ("update", true)] {
            let message = catalog_message(&entries, update);
            let what = || format!("{key} {}", case["skills"]);
            let want = &case[key];
            report.check(
                what,
                text_of(&message),
                want["text"].as_str().unwrap().into(),
            );
            report.check(
                what,
                ubume_json::stringify(&message.source.to_value()),
                ubume_json::stringify(&want["source"]),
            );
        }
    }
    for case in golden["contents"].as_array().unwrap() {
        let got = render_content(
            case["name"].as_str().unwrap(),
            case["path"].as_str(),
            case["content"].as_str().unwrap(),
        );
        report.check(
            || case.to_string(),
            got.as_str(),
            case["rendered"].as_str().unwrap(),
        );
    }
    for case in golden["gestures"].as_array().unwrap() {
        let text = vec![ContentBlock::text(case[0].as_str().unwrap())];
        let message = Message::new(Role::User, text.clone(), MessageSource::User);
        let other = Message::new(Role::User, text, MessageSource::Other(Default::default()));
        let got = json!(invoked_names(&[other.clone(), message]));
        report.check(|| case[0].to_string(), got, case[1].clone());
        assert!(invoked_names(&[other]).is_empty());
    }
    report.finish("skill texts");
}

fn skill_file(name: &str, description: &str, extra: &str) -> String {
    format!("---\nname: {name}\ndescription: {description}\n{extra}---\nSteps of {name}.\n")
}

fn write(bench: &Bench, path: &str, content: &str) {
    let path = bench.workspace.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

/// The messages of `kind` in the agent's log: their text and their source.
fn said(agent: &Agent, kind: &str) -> Vec<(String, Value)> {
    let messages = entries(agent, "user/message");
    let messages = messages
        .iter()
        .filter(|data| data["source"]["kind"] == kind);
    messages
        .map(|data| {
            let message = Message::from_value(data).unwrap();
            (text_of(&message), data["source"].clone())
        })
        .collect()
}

fn names(source: &Value) -> Vec<String> {
    let entries = source["entries"].as_array().unwrap().iter();
    entries
        .map(|entry| entry["name"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn the_catalog_is_sent_once_and_again_only_when_a_skill_changes() {
    let bench = Bench::new(|_, _| says("done"));
    write(
        &bench,
        ".agents/skills/demo.md",
        &skill_file("demo", "A demo", ""),
    );
    let hidden = skill_file("secret", "Hidden", "disable-model-invocation: true\n");
    write(&bench, ".agents/skills/secret.md", &hidden);
    let agent = bench.agent("s", bench.blueprint());
    say(&agent, "one");
    say(&agent, "two");
    let sent = said(&agent, "skill-catalog");
    assert_eq!(sent.len(), 1, "{sent:#?}");
    assert_eq!(names(&sent[0].1), ["demo"]);
    assert_eq!(sent[0].1.get("update"), None);

    write(
        &bench,
        ".agents/skills/demo.md",
        &skill_file("demo", "Changed", ""),
    );
    say(&agent, "three");
    say(&agent, "four");
    let sent = said(&agent, "skill-catalog");
    assert_eq!(sent.len(), 2, "{sent:#?}");
    assert_eq!(sent[1].1["update"], json!(true));
    assert!(sent[1].0.contains("- `demo`: Changed"));

    // Taking the last one away is said once.
    std::fs::remove_file(bench.workspace.join(".agents/skills/demo.md")).unwrap();
    say(&agent, "five");
    say(&agent, "six");
    let sent = said(&agent, "skill-catalog");
    assert_eq!(sent.len(), 3, "{sent:#?}");
    assert!(names(&sent[2].1).is_empty());
    assert!(sent[2].0.contains("No skills are currently available"));
}

#[test]
fn no_catalog_is_sent_without_skills_or_without_the_tool() {
    let bench = Bench::new(|_, _| says("done"));
    let agent = bench.agent("none", bench.blueprint());
    say(&agent, "one");
    assert!(said(&agent, "skill-catalog").is_empty());

    write(
        &bench,
        ".agents/skills/demo.md",
        &skill_file("demo", "A demo", ""),
    );
    let mut blueprint = bench.blueprint();
    blueprint.tools = blueprint.tools.restricted(|name| name != "skill");
    let agent = bench.agent("untooled", blueprint);
    say(&agent, "/demo");
    assert!(said(&agent, "skill-catalog").is_empty());
    // A person may still ask for a skill by name.
    assert_eq!(said(&agent, "skill-invocation").len(), 1);
}

/// A folder that cannot be read says nothing about which skills there are.
#[cfg(unix)]
#[test]
fn a_look_that_fails_half_way_leaves_the_catalog_alone() {
    let bench = Bench::new(|_, _| says("done"));
    write(
        &bench,
        ".agents/skills/demo.md",
        &skill_file("demo", "A demo", ""),
    );
    let agent = bench.agent("s", bench.blueprint());
    say(&agent, "one");
    write(
        &bench,
        ".agents/skills/two.md",
        &skill_file("two", "Another", ""),
    );
    let locked = bench.workspace.join(".agents/skills/two.md");
    set_mode(&locked, 0);
    say(&agent, "two /demo");
    set_mode(&locked, 0o600);
    assert_eq!(said(&agent, "skill-catalog").len(), 1);
    assert!(said(&agent, "skill-invocation").is_empty());
    say(&agent, "three");
    assert_eq!(said(&agent, "skill-catalog").len(), 2);
}

#[test]
fn a_name_after_a_slash_adds_the_skill_after_the_catalog() {
    let bench = Bench::new(|_, _| says("done"));
    write(
        &bench,
        ".agents/skills/demo.md",
        &skill_file("demo", "A demo", ""),
    );
    let hidden = skill_file("secret", "Hidden", "disable-model-invocation: true\n");
    write(&bench, ".agents/skills/secret.md", &hidden);
    let closed = skill_file("closed", "Closed", "user-invocable: false\n");
    write(&bench, ".agents/skills/closed.md", &closed);
    let agent: Arc<Agent> = bench.agent("s", bench.blueprint());
    say(&agent, "use /secret and /closed and /nothing and /secret");

    let added = said(&agent, "skill-invocation");
    assert_eq!(added.len(), 1, "{added:#?}");
    assert!(added[0].0.starts_with("<skill_content name=\"secret\">"));
    assert!(added[0].0.contains("Steps of secret."));
    let source = r#"{"kind":"skill-invocation","name":"secret","form":"instructions"}"#;
    assert_eq!(ubume_json::stringify(&added[0].1), source);
    let kinds: Vec<Value> = entries(&agent, "user/message")
        .iter()
        .map(|data| data["source"]["kind"].clone())
        .collect();
    let catalog = kinds.iter().position(|kind| kind == "skill-catalog");
    let invocation = kinds.iter().position(|kind| kind == "skill-invocation");
    assert!(catalog.unwrap() < invocation.unwrap(), "{kinds:?}");
}

#[test]
fn a_hidden_skill_is_not_listed_and_cannot_be_loaded() {
    let asked = ["demo", "secret", "nothing", "../demo"];
    let bench = Bench::new(move |request, _| {
        let done = request.messages.iter().flat_map(|message| &message.content);
        let done = done.filter(|block| block.kind() == "tool-result").count();
        match asked.get(done) {
            Some(name) => calls(&[(&format!("c{done}"), "skill", json!({ "name": name }))]),
            None => says("done"),
        }
    });
    write(
        &bench,
        ".agents/skills/demo.md",
        &skill_file("demo", "A demo", ""),
    );
    let hidden = skill_file("secret", "Hidden", "disable-model-invocation: true\n");
    write(&bench, ".agents/skills/secret.md", &hidden);
    let agent = bench.agent("s", bench.blueprint());
    say(&agent, "go");

    let results = results(&agent);
    let folder = bench.workspace.join(".agents").join("skills");
    let loaded = render_content("demo", Some(&folder.to_string_lossy()), "Steps of demo.");
    assert_eq!(
        (results[0].1.as_str(), results[0].2),
        (loaded.as_str(), false)
    );
    let refusals: Vec<&str> = results[1..].iter().map(|r| r.1.as_str()).collect();
    assert_eq!(
        refusals,
        [
            "Error: skill \"secret\" is not available for model invocation",
            "Error: skill \"nothing\" is unknown or no longer available",
            "Error: invalid skill name \"../demo\"",
        ]
    );
    assert_eq!(names(&said(&agent, "skill-catalog")[0].1), ["demo"]);
}

#[test]
fn the_catalog_is_sent_again_once_it_has_been_compacted_away() {
    let bench = Bench::with(
        |request, _| {
            let last = request.messages.last().map(text_of).unwrap_or_default();
            if last.contains("compaction engine") {
                says("Summary.")
            } else {
                says("done")
            }
        },
        |config| config.model.context_window = 12_000,
    );
    write(
        &bench,
        ".agents/skills/demo.md",
        &skill_file("demo", "A demo", ""),
    );
    let agent = bench.agent("s", bench.blueprint());
    let long = "word ".repeat(3_000);
    for _ in 0..4 {
        say(&agent, &long);
    }
    let compacted = entries(&agent, "compaction/summary");
    assert!(!compacted.is_empty(), "the conversation was not compacted");
    let sent = said(&agent, "skill-catalog");
    assert!(sent.len() >= 2, "{sent:#?}");
    assert_eq!(sent[1].1["update"], json!(true));
}
