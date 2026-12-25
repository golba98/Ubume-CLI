//! Replays the `.gitignore` matcher against the reference's `ignore` package
//! (`parity/core/workspace_base_ignore.ts`): seeded rule sets full of wildcards, classes,
//! escapes, negations, odd spacing and case differences, each tested against many paths.

use serde::Deserialize;
use ubume_core::workspace::workspace_files::gitignore::Ignore;
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
struct PathResult {
    path: String,
    ignored: Option<bool>,
    unignored: Option<bool>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct Case {
    content: String,
    results: Option<Vec<PathResult>>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct Golden {
    cases: Vec<Case>,
}

#[test]
fn the_ignore_rules_match_the_reference() {
    let golden: Golden = load_golden("core", "workspace_base_ignore.json");
    let mut report = Report::default();
    for (index, case) in golden.cases.iter().enumerate() {
        // Adding rules never fails here: an invalid rule fails when a path is tested.
        report.check(
            || format!("adding case {index}: {:?}", case.content),
            None,
            case.error.clone(),
        );
        let ignore = Ignore::new(&case.content);
        for result in case.results.iter().flatten() {
            let got = match ignore.test(&result.path) {
                Ok(outcome) => (Some(outcome.ignored), Some(outcome.unignored), None),
                Err(error) => (None, None, Some(error)),
            };
            report.check(
                || format!("case {index}: {:?} against {:?}", case.content, result.path),
                got,
                (result.ignored, result.unignored, result.error.clone()),
            );
        }
    }
    report.finish("ignore rules");
}
