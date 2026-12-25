//! How fast the reader is against `serde_json` on a multi-megabyte document like a saved
//! snapshot. Run in a release build:
//! `cargo test --release -p ubume-json --test json_exact_speed -- --ignored --nocapture`.

use std::time::{Duration, Instant};

use ubume_json::{Value, parse, stringify, validate};

/// About 5 MB of records like the app's snapshots and session lines: text with escapes and
/// non-ASCII characters, integers, fractions, nested lists and objects.
fn snapshot_document() -> String {
    let mut records = Vec::new();
    let mut seed: u64 = 0x5eed;
    let mut next = || {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        seed >> 33
    };
    let mut size = 0;
    while size < 5_000_000 {
        let n = next();
        let record = format!(
            concat!(
                r#"{{"id":"item-{}","createdAt":"2026-12-08T13:05:{:02}.000Z","role":"assistant","#,
                r#""text":"Line one of the answer.\nIt has \"quotes\", a tab\t, é, 漢字 and 😀 {} — and more prose to read through.","#,
                r#""tokens":{{"input":{},"output":{},"ratio":{}}},"tags":["a","b","{}"],"#,
                r#""meta":{{"durationMs":{}.{},"ok":{},"parent":null,"path":"/Users/someone/project/src/file{}.ts"}}}}"#
            ),
            n,
            n % 60,
            n % 997,
            n % 100_000,
            n % 7_000,
            (n % 1000) as f64 / 7.0,
            n % 13,
            n % 5000,
            n % 1000,
            n % 2 == 0,
            n % 300,
        );
        size += record.len() + 1;
        records.push(record);
    }
    format!("[{}]", records.join(","))
}

fn best_of(runs: usize, mut work: impl FnMut()) -> Duration {
    (0..runs)
        .map(|_| {
            let start = Instant::now();
            work();
            start.elapsed()
        })
        .min()
        .unwrap_or_default()
}

#[test]
#[ignore = "a measurement for release builds"]
fn reading_is_at_most_twice_as_slow_as_serde_json() {
    let document = snapshot_document();
    let ours: Value = parse(&document).expect("valid");
    let theirs: Value = serde_json::from_str(&document).expect("valid");
    assert_eq!(stringify(&ours), stringify(&theirs));
    let parse_time = best_of(15, || drop(parse(&document)));
    let validate_time = best_of(15, || drop(validate(&document)));
    let serde_time = best_of(15, || drop(serde_json::from_str::<Value>(&document)));
    println!(
        "{} bytes: parse {:?}, validate {:?}, serde_json::from_str::<Value> {:?}",
        document.len(),
        parse_time,
        validate_time,
        serde_time
    );
    assert!(
        parse_time <= serde_time * 2,
        "parse {parse_time:?} against serde_json {serde_time:?}"
    );
}
