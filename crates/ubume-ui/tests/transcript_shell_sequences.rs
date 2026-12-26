//! Replays `golden/ui/transcript_shell_sequences_*.json`: the reference's real
//! `TranscriptShell` in Ink, driven through conversations built by the real session reducer
//! (with resizes, notices and an overlay hiding the screen), against the Rust main screen
//! driven by the stand-in loop. Every frame's scrollback rows and live rows must agree cell
//! for cell.

mod transcript_support;

use transcript_support::replay_file;
use ubume_testkit::Report;

#[test]
fn sequences_match_the_reference() {
    let mut report = Report::default();
    let mut checks = 0;
    for file in 0..4 {
        checks += replay_file(
            &format!("transcript_shell_sequences_{file}.json"),
            &mut report,
        );
    }
    assert!(checks > 150, "only {checks} frames compared");
    report.finish("transcript shell sequences");
}
