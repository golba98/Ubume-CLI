//! That no thread of the engine outlives its browser. A test of its own, so that no other
//! test's threads are counted.

#![cfg(unix)]

mod browser_engine_common;

use browser_engine_common::*;
use serde_json::json;
use ubume_core::CancelToken;

/// The threads of this process, one line each, under a header.
fn threads() -> usize {
    let pid = std::process::id().to_string();
    let flag = if cfg!(target_os = "macos") {
        "-M"
    } else {
        "-T"
    };
    let output = std::process::Command::new("ps")
        .args([flag, "-p", &pid])
        .output()
        .expect("ps runs");
    String::from_utf8_lossy(&output.stdout).lines().count() - 1
}

#[test]
fn a_closed_or_dropped_browser_leaves_no_thread() {
    let Some(chromium) = ubume_testkit::chromium() else {
        return;
    };
    let site = Site::start(json!({ "http://site.test/": { "body": "x" } }));
    let before = threads();
    for dropped in [false, true] {
        let browser = launch(&chromium);
        let (_context, page) = page(&browser, &site);
        let cancel = CancelToken::new();
        page.goto("http://site.test/", within(&cancel, 10_000))
            .expect("the page");
        assert!(threads() > before);
        if dropped {
            drop(browser);
        } else {
            browser.close();
        }
        // The site's own threads end with their connections.
        until("end of the threads", || threads() == before);
    }
}
