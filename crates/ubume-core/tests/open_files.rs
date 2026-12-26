//! Node raises its limit on open files when it starts, and what it starts inherits that.

#![cfg(unix)]

use std::process::Command;

/// Run by the test below, in a process with a low limit.
#[test]
#[ignore = "run by the test that lowers the limit"]
fn helper_raises_the_limit() {
    ubume_core::raise_open_files_limit();
    let child = Command::new("sh").args(["-c", "ulimit -Sn"]).output();
    let child = String::from_utf8(child.unwrap().stdout).unwrap();
    println!("child has {}.", child.trim());
}

#[test]
fn the_limit_on_open_files_is_raised_for_children_too() {
    let limits = "ulimit -Sn 200; ulimit -Hn 4000; ulimit -Sn; exec \"$0\" --ignored --nocapture";
    let output = Command::new("sh")
        .args(["-c", limits])
        .arg(std::env::current_exe().unwrap())
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.starts_with("200\n"), "{text}");
    assert!(text.contains("child has 4000."), "{text}");
    // Without an upper bound: far above what macOS gives.
    let limits = "ulimit -Sn 200; exec \"$0\" --ignored --nocapture";
    let output = Command::new("sh")
        .args(["-c", limits])
        .arg(std::env::current_exe().unwrap())
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    let raised = text.split("child has ").nth(1).unwrap();
    let raised = raised.split('.').next().unwrap();
    assert!(
        raised == "unlimited" || raised.parse::<u64>().unwrap() > 2000,
        "{text}"
    );
}
