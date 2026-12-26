//! Replays the terminal title module against the reference (`parity/core/process_title.ts`):
//! sanitizing and sequences, removal of title sequences from strings and from byte streams
//! split anywhere (invalid UTF-8 included), the guarded write, the deduplicating writer and
//! the title-mode mapping.

use serde::Deserialize;
use ubume_core::config::settings::TerminalTitleMode;
use ubume_core::terminal::terminal_title::{
    TerminalTitleSequenceStripper, TerminalTitleState, TitleAction, TitleOrigin, TitleStream,
    TitleTraceContext, TitleWriteOptions, build_terminal_title_sequence, compute_terminal_title,
    derive_terminal_title, format_terminal_title_label, normalize_terminal_title,
    reassert_terminal_title, sanitize_terminal_title, strip_terminal_title_sequences,
    trace_terminal_title_sequences, write_guarded_terminal_output,
};
use ubume_core::{Env, Host, Platform};
use ubume_testkit::{Report, load_golden};
use ubume_text::js::utf16_len;

#[derive(Deserialize)]
struct Title {
    value: String,
    sanitized: String,
    normalized: String,
    sequence: String,
}

#[derive(Deserialize)]
struct Absent {
    undefined: String,
    null: String,
}

#[derive(Deserialize)]
struct Strip {
    text: String,
    stripped: String,
    found: bool,
}

#[derive(Deserialize)]
struct ByteStream {
    chunks: Vec<Vec<u8>>,
    outputs: Vec<String>,
    flush: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TextStream {
    chunks: Vec<String>,
    outputs: Vec<String>,
    flush: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LongStream {
    prefix: String,
    size: usize,
    chunk_size: usize,
    tail: String,
    lengths: Vec<usize>,
    flushed: usize,
}

#[derive(Deserialize)]
struct Guarded {
    text: String,
    action: Option<String>,
    accept: Option<bool>,
    writes: Vec<String>,
    result: bool,
}

#[derive(Deserialize)]
struct WriterStep {
    kind: String,
    value: String,
    force: Option<bool>,
    writes: Vec<String>,
    returned: Option<String>,
    intended: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Computed {
    mode: String,
    workspace_name: Option<String>,
    app_name: Option<String>,
    title: String,
}

#[derive(Deserialize)]
struct Derived {
    root: String,
    mode: String,
    label: String,
    title: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    hard_titles: Vec<Title>,
    hard_strips: Vec<Strip>,
    hard_streams: Vec<TextStream>,
    hard_byte_streams: Vec<ByteStream>,
    titles: Vec<Title>,
    absent: Absent,
    strips: Vec<Strip>,
    streams: Vec<ByteStream>,
    text_streams: Vec<TextStream>,
    long_streams: Vec<LongStream>,
    guarded: Vec<Guarded>,
    writers: Vec<Vec<WriterStep>>,
    computed: Vec<Computed>,
    derived: Vec<Derived>,
    reasserted: Vec<String>,
}

fn context(stream: TitleStream, origin: TitleOrigin) -> TitleTraceContext {
    TitleTraceContext::new("test", stream, origin)
}

fn mode(id: &str) -> TerminalTitleMode {
    TerminalTitleMode::from_id(id).expect("a title mode")
}

#[test]
fn terminal_title_matches_the_reference() {
    let golden: Golden = load_golden("core", "process_title.json");
    let mut report = Report::default();

    for case in &golden.titles {
        report.check(
            || format!("title {:?}", case.value),
            (
                sanitize_terminal_title(&case.value),
                normalize_terminal_title(Some(&case.value)),
                build_terminal_title_sequence(&case.value),
            ),
            (
                case.sanitized.clone(),
                case.normalized.clone(),
                case.sequence.clone(),
            ),
        );
    }
    report.check(
        || "absent title".to_string(),
        normalize_terminal_title(None),
        golden.absent.undefined.clone(),
    );
    report.check(
        || "null title".to_string(),
        normalize_terminal_title(None),
        golden.absent.null.clone(),
    );

    for case in &golden.strips {
        let found = trace_terminal_title_sequences(
            &case.text,
            &context(TitleStream::Stdout, TitleOrigin::Child),
        );
        report.check(
            || format!("strip {:?}", case.text),
            (strip_terminal_title_sequences(&case.text), found),
            (case.stripped.clone(), case.found),
        );
    }

    for case in &golden.streams {
        let mut stripper =
            TerminalTitleSequenceStripper::new(context(TitleStream::Stdout, TitleOrigin::Shell));
        let outputs: Vec<String> = case
            .chunks
            .iter()
            .map(|chunk| stripper.process_bytes(chunk))
            .collect();
        report.check(
            || format!("byte stream {:?}", case.chunks),
            (outputs, stripper.flush()),
            (case.outputs.clone(), case.flush.clone()),
        );
    }

    for case in &golden.text_streams {
        let mut stripper =
            TerminalTitleSequenceStripper::new(context(TitleStream::Stderr, TitleOrigin::Child));
        let outputs: Vec<String> = case
            .chunks
            .iter()
            .map(|chunk| stripper.process(chunk))
            .collect();
        report.check(
            || format!("text stream {:?}", case.chunks),
            (outputs, stripper.flush()),
            (case.outputs.clone(), case.flush.clone()),
        );
    }

    for case in &golden.long_streams {
        let whole = format!(
            "before{}{}{}{}",
            case.prefix,
            "é".repeat(3),
            "x".repeat(case.size),
            case.tail
        );
        // Only BMP characters, so characters and UTF-16 units coincide.
        let scalars: Vec<char> = whole.chars().collect();
        let mut stripper =
            TerminalTitleSequenceStripper::new(context(TitleStream::Stdout, TitleOrigin::Shell));
        let lengths: Vec<usize> = scalars
            .chunks(case.chunk_size)
            .map(|chunk| utf16_len(&stripper.process(&chunk.iter().collect::<String>())))
            .collect();
        report.check(
            || format!("long stream {} {}", case.size, case.chunk_size),
            (lengths, utf16_len(&stripper.flush())),
            (case.lengths.clone(), case.flushed),
        );
    }

    for case in &golden.guarded {
        let mut writes = Vec::new();
        let accept = case.accept;
        let mut write = |chunk: &str| {
            writes.push(chunk.to_string());
            accept != Some(false)
        };
        let mut trace = context(TitleStream::Stdout, TitleOrigin::Child);
        trace.action = case
            .action
            .as_deref()
            .map(|id| TitleAction::from_id(id).expect("an action"));
        let result = write_guarded_terminal_output(&mut write, &case.text, &trace);
        report.check(
            || {
                format!(
                    "guarded {:?} {:?} {:?}",
                    case.text, case.action, case.accept
                )
            },
            (writes, result),
            (case.writes.clone(), case.result),
        );
    }

    for (index, steps) in golden.writers.iter().enumerate() {
        let mut state = TerminalTitleState::new();
        for step in steps {
            let mut writes = Vec::new();
            let mut write = |chunk: &str| writes.push(chunk.to_string());
            let options = TitleWriteOptions {
                force: step.force,
                reason: Some("test"),
            };
            let mut returned = None;
            match step.kind.as_str() {
                "set" => state.set_terminal_title(&step.value, options, &mut write),
                "write" => state.write_title(&step.value, options, &mut write),
                "setIntended" => {
                    returned = Some(state.set_intended(Some(&step.value), options, &mut write));
                }
                "reassert" => state.reassert_intended(options, &mut write),
                other => panic!("unknown step {other}"),
            }
            report.check(
                || {
                    format!(
                        "writer {index} {} {:?} {:?}",
                        step.kind, step.value, step.force
                    )
                },
                (writes, returned, state.intended().to_string()),
                (
                    step.writes.clone(),
                    step.returned.clone(),
                    step.intended.clone(),
                ),
            );
        }
    }

    for case in &golden.computed {
        report.check(
            || {
                format!(
                    "computed {} {:?} {:?}",
                    case.mode, case.workspace_name, case.app_name
                )
            },
            compute_terminal_title(
                mode(&case.mode),
                case.workspace_name.as_deref(),
                case.app_name.as_deref(),
            ),
            case.title.clone(),
        );
    }

    let host = Host::new(
        Platform::Darwin,
        Env::new(Platform::Darwin),
        "/home/u",
        "/usr/bin",
    );
    for case in &golden.derived {
        report.check(
            || format!("derived {:?} {}", case.root, case.mode),
            (
                format_terminal_title_label(&case.root, mode(&case.mode), &host),
                derive_terminal_title(&case.root, mode(&case.mode), &host),
            ),
            (case.label.clone(), case.title.clone()),
        );
    }

    let mut reasserted = Vec::new();
    reassert_terminal_title(None, &mut |chunk| reasserted.push(chunk.to_string()));
    reassert_terminal_title(Some("Other\u{7}"), &mut |chunk| {
        reasserted.push(chunk.to_string());
    });
    report.check(
        || "reasserted".to_string(),
        reasserted,
        golden.reasserted.clone(),
    );

    report.finish("process_title");
}

// ─── Ported from `core/terminal/terminalTitle.test.ts` ──────────────────────────

fn posix_host() -> Host {
    Host::new(
        Platform::Linux,
        Env::new(Platform::Linux),
        "/home/u",
        "/work",
    )
}

fn child() -> TitleTraceContext {
    context(TitleStream::Stdout, TitleOrigin::Child)
}

fn shell() -> TitleTraceContext {
    context(TitleStream::Stdout, TitleOrigin::Shell)
}

fn options(force: Option<bool>, reason: Option<&str>) -> TitleWriteOptions<'_> {
    TitleWriteOptions { force, reason }
}

#[test]
fn build_terminal_title_sequence_emits_osc_0_and_osc_2_with_sanitized_title_text() {
    assert_eq!(
        build_terminal_title_sequence("Ubume\u{7}!"),
        "\x1b]0;Ubume !\x07\x1b]2;Ubume !\x07"
    );
    assert_eq!(sanitize_terminal_title("  Ubume  "), "Ubume");
}

#[test]
fn title_normalization_never_exposes_raw_windows_paths() {
    assert_eq!(
        normalize_terminal_title(Some("C:\\WINDOWS\\system")),
        "Ubume"
    );
    assert_eq!(normalize_terminal_title(Some("c:/Users/example")), "Ubume");
    assert_eq!(normalize_terminal_title(Some("\\\\server\\share")), "Ubume");
    assert_eq!(
        build_terminal_title_sequence("C:\\WINDOWS\\system"),
        build_terminal_title_sequence("Ubume")
    );
}

#[test]
fn strip_removes_osc_0_title_sequences_with_bel_terminator() {
    assert_eq!(
        strip_terminal_title_sequences("hello\x1b]0;C:\\WINDOWS\\system\x07world"),
        "helloworld"
    );
}

#[test]
fn strip_removes_osc_2_title_sequences_with_bel_terminator() {
    assert_eq!(
        strip_terminal_title_sequences("hello\x1b]2;Codex\x07world"),
        "helloworld"
    );
}

#[test]
fn strip_preserves_normal_ansi_sgr_colour_sequences() {
    let input = "\x1b[31mred\x1b[0m";
    assert_eq!(strip_terminal_title_sequences(input), input);
}

#[test]
fn strip_removes_title_osc_from_mixed_output_while_preserving_sgr() {
    assert_eq!(
        strip_terminal_title_sequences(
            "start\x1b]0;C:\\WINDOWS\\system\x07middle\x1b[32mok\x1b[0mend"
        ),
        "startmiddle\x1b[32mok\x1b[0mend"
    );
}

#[test]
fn strip_removes_osc_title_sequences_with_st_terminator() {
    assert_eq!(
        strip_terminal_title_sequences("hello\x1b]0;C:\\WINDOWS\\system\x1b\\world"),
        "helloworld"
    );
}

#[test]
fn strip_from_chunk_handles_byte_input() {
    assert_eq!(
        ubume_core::terminal::terminal_title::strip_terminal_title_sequences_from_chunk(
            "hello\x1b]0;C:\\WINDOWS\\system\x07world".as_bytes()
        ),
        "helloworld"
    );
}

#[test]
fn stripper_removes_title_sequences_split_across_chunks() {
    let mut stripper = TerminalTitleSequenceStripper::new(child());
    assert_eq!(stripper.process("hello\x1b]0;C:\\WINDOWS"), "hello");
    assert_eq!(stripper.process("\\system\x07world"), "world");
    assert_eq!(stripper.flush(), "");
}

#[test]
fn format_terminal_title_label_follows_the_workspace_leaf_and_app_name_rules() {
    let root = "C:\\Development\\1-JavaScript\\13-Custom-CLI-Normal";
    let host = posix_host();
    assert_eq!(
        format_terminal_title_label(root, mode("dir"), &host),
        "13-Custom-CLI-Normal"
    );
    assert_eq!(
        format_terminal_title_label(root, mode("name"), &host),
        "Ubume"
    );
    assert_eq!(
        format_terminal_title_label(root, mode("simple"), &host),
        "Ubume"
    );
}

#[test]
fn derive_terminal_title_follows_terminal_title_mode_on_startup() {
    let root = "C:\\Development\\1-JavaScript\\13-Custom-CLI-Normal";
    let host = posix_host();
    assert_eq!(
        derive_terminal_title(root, mode("dir"), &host),
        "13-Custom-CLI-Normal"
    );
    assert_eq!(derive_terminal_title(root, mode("name"), &host), "Ubume");
    assert_eq!(derive_terminal_title(root, mode("simple"), &host), "Ubume");
}

#[test]
fn compute_terminal_title_follows_the_requested_mapping() {
    assert_eq!(
        compute_terminal_title(mode("dir"), Some("13-Custom-CLI-Normal"), None),
        "13-Custom-CLI-Normal"
    );
    assert_eq!(compute_terminal_title(mode("name"), None, None), "Ubume");
    assert_eq!(compute_terminal_title(mode("simple"), None, None), "Ubume");
    assert_eq!(
        compute_terminal_title(mode("dir"), None, Some("Other")),
        "Other"
    );
}

/// The reference also checks that `process.title` is untouched; nothing here can change it.
#[test]
fn reassert_terminal_title_writes_both_title_sequences() {
    let mut writes = Vec::new();
    reassert_terminal_title(Some("Ubume"), &mut |chunk| writes.push(chunk.to_string()));
    assert_eq!(writes, [build_terminal_title_sequence("Ubume")]);
}

#[test]
fn set_terminal_title_deduplicates_identical_title_writes() {
    let mut state = TerminalTitleState::new();
    let mut writes = Vec::new();
    let mut write = |chunk: &str| writes.push(chunk.to_string());
    state.set_terminal_title("Ubume", options(None, None), &mut write);
    state.set_terminal_title("Ubume", options(None, None), &mut write);
    state.set_terminal_title("Other", options(None, None), &mut write);
    assert_eq!(
        writes,
        [
            build_terminal_title_sequence("Ubume"),
            build_terminal_title_sequence("Other")
        ]
    );
}

#[test]
fn write_title_delegates_to_central_title_writer_with_force_support() {
    let mut state = TerminalTitleState::new();
    let mut writes = Vec::new();
    state.write_title("Ubume", options(Some(true), Some("test")), &mut |chunk| {
        writes.push(chunk.to_string());
    });
    assert_eq!(writes, [build_terminal_title_sequence("Ubume")]);
}

#[test]
fn intended_terminal_title_fallback_is_safe_and_later_replaced_by_workspace_title() {
    let mut state = TerminalTitleState::new();
    let mut writes = Vec::new();
    state.set_intended(
        Some("C:\\WINDOWS\\system"),
        options(Some(true), Some("test-fallback")),
        &mut |chunk| writes.push(chunk.to_string()),
    );
    assert_eq!(state.intended(), "Ubume");
    assert_eq!(writes.last(), Some(&build_terminal_title_sequence("Ubume")));

    state.set_intended(
        Some("13-Custom-CLI-Normal"),
        options(Some(true), Some("test-workspace")),
        &mut |chunk| writes.push(chunk.to_string()),
    );
    assert_eq!(state.intended(), "13-Custom-CLI-Normal");
    assert_eq!(
        writes.last(),
        Some(&build_terminal_title_sequence("13-Custom-CLI-Normal"))
    );
}

#[test]
fn busy_idle_reassertion_keeps_the_same_intended_title() {
    let mut state = TerminalTitleState::new();
    let mut writes = Vec::new();
    let mut write = |chunk: &str| writes.push(chunk.to_string());
    state.set_intended(
        Some("13-Custom-CLI-Normal"),
        options(Some(true), None),
        &mut write,
    );
    state.reassert_intended(options(None, Some("busy-start")), &mut write);
    state.reassert_intended(options(None, Some("busy-end")), &mut write);
    assert_eq!(state.intended(), "13-Custom-CLI-Normal");
    assert_eq!(
        writes,
        vec![build_terminal_title_sequence("13-Custom-CLI-Normal"); 3]
    );
}

#[test]
fn write_guarded_terminal_output_strips_external_title_osc_and_preserves_sgr() {
    let mut writes = Vec::new();
    let result = write_guarded_terminal_output(
        &mut |chunk| {
            writes.push(chunk.to_string());
            true
        },
        "start\x1b]0;C:\\WINDOWS\\system\x07middle\x1b[32mok\x1b[0mend",
        &child(),
    );
    assert!(result);
    assert_eq!(writes, ["startmiddle\x1b[32mok\x1b[0mend"]);
}

#[test]
fn set_terminal_title_force_option_bypasses_dedup() {
    let mut state = TerminalTitleState::new();
    let mut writes = Vec::new();
    let mut write = |chunk: &str| writes.push(chunk.to_string());
    state.set_terminal_title("Ubume", options(None, None), &mut write);
    state.set_terminal_title("Ubume", options(Some(true), None), &mut write);
    state.set_terminal_title("Ubume", options(Some(true), None), &mut write);
    assert_eq!(writes, vec![build_terminal_title_sequence("Ubume"); 3]);
}

#[test]
fn strip_handles_very_long_unterminated_osc_without_hanging() {
    let long = format!("\x1b]0;{}", "A".repeat(100_000));
    let start = std::time::Instant::now();
    let result = strip_terminal_title_sequences(&long);
    assert!(
        start.elapsed() < std::time::Duration::from_millis(100),
        "must complete in under 100 ms"
    );
    assert!(
        result.contains("\x1b]0;"),
        "unterminated sequence passes through unchanged"
    );
}

#[test]
fn strip_strips_osc_sequence_with_empty_title() {
    assert_eq!(
        strip_terminal_title_sequences("pre\x1b]0;\x07post"),
        "prepost"
    );
    assert_eq!(
        strip_terminal_title_sequences("pre\x1b]2;\x1b\\post"),
        "prepost"
    );
}

#[test]
fn stripper_handles_osc_split_across_chunks_with_st_terminator() {
    let mut stripper = TerminalTitleSequenceStripper::new(child());
    assert_eq!(stripper.process("hello\x1b]2;MyTitle"), "hello");
    assert_eq!(stripper.process("\x1b\\world"), "world");
    assert_eq!(stripper.flush(), "");
}

#[test]
fn trace_does_not_hang_on_crafted_adversarial_input() {
    let crafted = format!("\x1b]0;{}\x1b]2;{}", "X".repeat(10_000), "Y".repeat(10_000));
    let start = std::time::Instant::now();
    let found = trace_terminal_title_sequences(&crafted, &child());
    assert!(
        start.elapsed() < std::time::Duration::from_millis(100),
        "must complete in under 100 ms"
    );
    assert!(!found, "no complete sequences in adversarial input");
}

const TITLE: &str = "\u{1b}]0;child title\u{7}";

#[test]
fn strip_keeps_text_beyond_64k_characters() {
    let body = "x".repeat(100_000);
    assert_eq!(
        strip_terminal_title_sequences(&format!("{TITLE}{body}")),
        body
    );
    assert_eq!(
        strip_terminal_title_sequences(&format!("{body}{TITLE}tail")),
        format!("{body}tail")
    );
}

#[test]
fn the_stateful_stripper_never_truncates_large_chunks_that_contain_a_title() {
    let mut stripper = TerminalTitleSequenceStripper::new(shell());
    let body = "y".repeat(150_000);
    let output = stripper.process(&format!("{TITLE}{body}{TITLE}end")) + &stripper.flush();
    assert_eq!(output, format!("{body}end"));
}

#[test]
fn the_stateful_stripper_decodes_utf8_split_across_byte_chunks() {
    let mut stripper = TerminalTitleSequenceStripper::new(shell());
    let text = "é漢字👩🏽\u{200d}💻ñ€".repeat(50);
    let mut output = String::new();
    for chunk in text.as_bytes().chunks(5) {
        output.push_str(&stripper.process_bytes(chunk));
    }
    output.push_str(&stripper.flush());
    assert_eq!(output, text);
}

#[test]
fn an_unterminated_title_start_does_not_swallow_the_rest_of_the_stream() {
    let mut stripper = TerminalTitleSequenceStripper::new(shell());
    let chunk = "z".repeat(16_384);
    let mut output = stripper.process("before\u{1b}]0;never closed ");
    for _ in 0..12 {
        output.push_str(&stripper.process(&chunk));
    }
    let before_flush = output.len();
    output.push_str(&stripper.flush());
    assert!(
        before_flush > 64 * 1024,
        "pending text is released once it cannot be a title"
    );
    assert_eq!(
        output,
        format!("before\u{1b}]0;never closed {}", chunk.repeat(12))
    );
}

#[test]
fn a_title_split_across_chunks_is_still_stripped() {
    let mut stripper = TerminalTitleSequenceStripper::new(shell());
    let output =
        stripper.process("a\u{1b}]0;ti") + &stripper.process("tle\u{7}b") + &stripper.flush();
    assert_eq!(output, "ab");
}

#[test]
fn hardened_title_handling_matches_the_reference() {
    let golden: Golden = load_golden("core", "process_title.json");
    let mut report = Report::default();
    for case in &golden.hard_titles {
        report.check(
            || format!("hard title {:?}", case.value),
            (
                sanitize_terminal_title(&case.value),
                normalize_terminal_title(Some(&case.value)),
                build_terminal_title_sequence(&case.value),
            ),
            (
                case.sanitized.clone(),
                case.normalized.clone(),
                case.sequence.clone(),
            ),
        );
    }
    for case in &golden.hard_strips {
        let found = trace_terminal_title_sequences(
            &case.text,
            &context(TitleStream::Stdout, TitleOrigin::Child),
        );
        report.check(
            || format!("hard strip {:?}", case.text),
            (strip_terminal_title_sequences(&case.text), found),
            (case.stripped.clone(), case.found),
        );
    }
    for case in &golden.hard_streams {
        let mut stripper =
            TerminalTitleSequenceStripper::new(context(TitleStream::Stderr, TitleOrigin::Child));
        let outputs: Vec<String> = case
            .chunks
            .iter()
            .map(|chunk| stripper.process(chunk))
            .collect();
        report.check(
            || format!("hard text stream {:?}", case.chunks),
            (outputs, stripper.flush()),
            (case.outputs.clone(), case.flush.clone()),
        );
    }
    for case in &golden.hard_byte_streams {
        let mut stripper =
            TerminalTitleSequenceStripper::new(context(TitleStream::Stdout, TitleOrigin::Shell));
        let outputs: Vec<String> = case
            .chunks
            .iter()
            .map(|chunk| stripper.process_bytes(chunk))
            .collect();
        report.check(
            || format!("hard byte stream {:?}", case.chunks),
            (outputs, stripper.flush()),
            (case.outputs.clone(), case.flush.clone()),
        );
    }
    report.finish("process_title_hardened");
}

#[test]
fn sanitize_terminal_title_strips_c1_controls_and_bidi_overrides_and_stripper_strips_osc_1_c1_osc_and_split_prefixes()
 {
    assert_eq!(
        sanitize_terminal_title("ok\u{9b}31m\u{202E}title\u{7f}"),
        "ok 31mtitle"
    );

    let mut stripper =
        TerminalTitleSequenceStripper::new(context(TitleStream::Stdout, TitleOrigin::Shell));
    let output = stripper.process("A\u{1b}]1")
        + &stripper.process(";hidden\u{9c}B\u{9d}2")
        + &stripper.process(";more\u{7}C")
        + &stripper.flush();
    assert_eq!(output, "ABC");
    assert_eq!(
        strip_terminal_title_sequences("x\u{9d}1;hidden\u{9c}y"),
        "xy"
    );
}
