//! Replays the presentation cache goldens dumped from the reference by `parity/ui/markdown_cache.ts`.

use serde::Deserialize;
use ubume_testkit::{Report, load_golden};
use ubume_ui::render::markdown_cache::MarkdownCache;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
enum Op {
    Get {
        key: String,
        result: Option<i64>,
    },
    Set {
        key: String,
        value: i64,
        cost: Option<usize>,
    },
    Clear,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Session {
    max_entries: usize,
    max_characters: usize,
    ops: Vec<Op>,
    held: Vec<Vec<String>>,
}

#[derive(Deserialize)]
struct Golden {
    sessions: Vec<Session>,
}

#[test]
fn cache_sessions_match_the_reference() {
    let golden: Golden = load_golden("ui", "markdown_cache.json");
    let mut report = Report::default();
    for (number, session) in golden.sessions.iter().enumerate() {
        let mut cache = MarkdownCache::new(session.max_entries, session.max_characters);
        for (step, (op, held)) in session.ops.iter().zip(&session.held).enumerate() {
            match op {
                Op::Get { key, result } => {
                    let got = cache.get(key).copied();
                    report.check(
                        || format!("session {number} step {step} get {key:?}"),
                        got,
                        *result,
                    );
                }
                Op::Set { key, value, cost } => match cost {
                    Some(cost) => cache.set_with_cost(key, *value, *cost),
                    None => cache.set(key, *value),
                },
                Op::Clear => cache.clear(),
            }
            let keys: Vec<String> = cache.keys().into_iter().map(str::to_string).collect();
            report.check(
                || format!("session {number} step {step} contents"),
                &keys,
                held,
            );
        }
    }
    report.finish("markdown cache");
}
