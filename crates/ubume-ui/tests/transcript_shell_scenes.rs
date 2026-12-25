//! Replays the scene goldens of the main screen: resizes while idle, while streaming and
//! behind an overlay (with `/clear` and repaints), running turns far taller than the screen
//! at every live window height, home screens of every logo style, header line, usage label,
//! theme and size, cramped terminals and the hold behind an overlay. Each frame's scrollback
//! rows and live rows are compared cell for cell with what the reference's Ink wrote.

mod transcript_support;

use transcript_support::replay_file;
use ubume_testkit::Report;

fn replay(files: &[String], label: &str, minimum: usize) {
    let mut report = Report::default();
    let mut checks = 0;
    for file in files {
        checks += replay_file(file, &mut report);
    }
    assert!(checks >= minimum, "only {checks} frames compared");
    report.finish(label);
}

#[test]
fn resizes_match_the_reference() {
    let files: Vec<String> = (0..3)
        .map(|n| format!("transcript_shell_resizes_{n}.json"))
        .collect();
    replay(&files, "transcript shell resizes", 60);
}

#[test]
fn live_windows_match_the_reference() {
    replay(
        &["transcript_shell_windows.json".to_string()],
        "transcript shell windows",
        100,
    );
}

#[test]
fn home_screens_match_the_reference() {
    let files: Vec<String> = (0..3)
        .map(|n| format!("transcript_shell_headers_{n}.json"))
        .collect();
    replay(&files, "transcript shell home screens", 150);
}

#[test]
fn overlays_clears_and_cramped_sizes_match_the_reference() {
    replay(
        &["transcript_shell_overlay.json".to_string()],
        "transcript shell overlays",
        20,
    );
}
