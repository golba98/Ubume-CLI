//! The render trace of the root records how long the draft is, never what it says. One test,
//! because the installed diagnostics are shared by the whole test binary.

mod app_support;
mod gaps_run;

use app_support::{app, prepared, run_app};
use gaps_run::after;
use ubume_core::perf;
use ubume_core::session::app_session::SessionAction;
use ubume_core::{Env, Host};

#[test]
fn the_render_trace_records_the_length_of_the_draft_and_never_its_text() {
    let (_sandbox, host) = prepared();
    let log = format!("{}/render.jsonl", host.home);
    let mut pairs: Vec<(String, String)> = host
        .env
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
    pairs.push(("UBUME_RENDER_DEBUG".to_string(), "1".to_string()));
    pairs.push(("UBUME_RENDER_DEBUG_FILE".to_string(), log.clone()));
    let host = Host::new(
        host.platform,
        Env::from_pairs(host.platform, pairs),
        &host.home,
        &host.cwd,
    );
    perf::uninstall();
    perf::install_from_host(&host);
    let mut app = app(&host, &[]);
    app.dispatch(SessionAction::SetInput {
        value: "tell nobody: hunter2 \u{1f600}".to_string(),
        cursor: None,
    });
    run_app(&mut app, |_, cx| after(100, cx, |_, _| {}));
    perf::uninstall();
    let text = std::fs::read_to_string(&log).expect("a trace");
    // The composer's own record still carries its value, as in the reference; the root's must not.
    let root: Vec<&str> = text
        .lines()
        .filter(|line| line.contains("\"component\":\"Root\""))
        .collect();
    assert!(!root.is_empty(), "{text}");
    let root = root.join("\n");
    assert!(
        !root.contains("hunter2"),
        "the draft reached the root's trace"
    );
    assert!(!root.contains("inputValue"));
    // 23 UTF-16 units: the emoji counts for two.
    assert!(root.contains("\"inputLength\":23"), "{root}");
}
