//! The reference's colocated markdown tests: `measure/markdownRows.test.ts` (row layout of
//! tables, lists, code, diffs, quotes and links) and `render/Markdown.test.ts` (what the
//! markdown entry point parses), ported case by case.

use std::sync::Arc;

use ubume_text::{js, split_at_column, width};
use ubume_ui::render::markdown::{
    Block, MarkdownOptions, MarkdownParser, Segment, is_shell_code_language,
};
use ubume_ui::rows::{Span, Tone, append_span, create_row, fit_spans_to_width, wrap_styled_spans};
use ubume_ui::timeline::measure::caches::TimelineMeasureCaches;
use ubume_ui::timeline::measure::markdown_rows::{MarkdownRowOptions, build_markdown_rows};

const WIDTHS: [usize; 6] = [40, 60, 80, 100, 120, 160];
const TABLE: &str = "| Section | What it explains |\n|---|---|\n| Overview | What Ubume is |\n| Installation | How to install Ubume |\n| Provider setup | Supported providers |\n| Basic usage | Example commands |";

/// The parser and row caches a transcript owns.
struct Markdown {
    caches: TimelineMeasureCaches,
}

impl Markdown {
    fn new() -> Markdown {
        Markdown {
            caches: TimelineMeasureCaches::new(),
        }
    }

    fn parse(&mut self, source: &str, streaming: bool) -> Vec<Arc<Segment>> {
        self.caches.parser.parse_markdown(
            source,
            MarkdownOptions {
                streaming,
                cache_key: None,
            },
        )
    }

    fn rows(&mut self, source: &str, width: usize, streaming: bool) -> Vec<Vec<Span>> {
        let segments = self.parse(source, streaming);
        build_markdown_rows(
            &mut self.caches.markdown,
            &segments,
            width,
            MarkdownRowOptions::default(),
        )
    }

    fn lines(&mut self, source: &str, width: usize, streaming: bool) -> Vec<String> {
        self.rows(source, width, streaming)
            .iter()
            .map(|row| js::trim_end(&row_text(row)).to_string())
            .collect()
    }

    fn text(&mut self, source: &str, width: usize) -> String {
        self.lines(source, width, false).join("\n")
    }
}

fn row_text(row: &[Span]) -> String {
    row.iter().map(|span| span.text.as_str()).collect()
}

/// `text.replace(/\s/g, "")`.
fn without_whitespace(text: &str) -> String {
    text.chars().filter(|&c| !js::is_whitespace(c)).collect()
}

#[test]
fn two_column_response_has_a_clean_terminal_table_snapshot() {
    let mut md = Markdown::new();
    assert_eq!(
        md.lines(TABLE, 40, false),
        [
            "Section         What it explains",
            "──────────────  ────────────────────",
            "Overview        What Ubume is",
            "Installation    How to install Ubume",
            "Provider setup  Supported providers",
            "Basic usage     Example commands",
        ]
    );
    let rows = md.rows(TABLE, 40, false);
    assert!(
        rows[0]
            .iter()
            .filter(|span| !js::trim(&span.text).is_empty())
            .all(|span| span.bold == Some(true))
    );
    assert!(
        rows[1]
            .iter()
            .any(|span| span.tone == Some(Tone::BorderSubtle))
    );
}

#[test]
fn five_columns_deliberately_stack_at_40_columns_and_form_aligned_columns_at_60() {
    let mut md = Markdown::new();
    let source = "|First|Second|Third|Fourth|Fifth|\n|---|---|---|---|---|\n|long text|long text|long text|long text|long text|";
    assert_eq!(
        md.lines(source, 40, false),
        [
            "First: long text",
            "Second: long text",
            "Third: long text",
            "Fourth: long text",
            "Fifth: long text",
        ]
    );
    assert_eq!(md.lines(source, 60, false).len(), 3);
    assert!(!md.text(source, 60).contains('|'));
}

#[test]
fn long_empty_and_unicode_cells_keep_every_value_at_all_required_widths() {
    let mut md = Markdown::new();
    let long_word = "unbroken".repeat(15);
    let url = format!("https://example.org/{}", "x".repeat(70));
    let values = [
        "alpha beta gamma delta epsilon",
        "",
        "漢字 日本語 👩🏽‍💻 e\u{301}",
        long_word.as_str(),
        url.as_str(),
    ];
    let source = format!(
        "|First|Second|Third|Fourth|Fifth|\n|---|---|---|---|---|\n|{}|",
        values.join("|")
    );
    for target in WIDTHS {
        let rows = md.rows(&source, target, false);
        for row in &rows {
            assert!(width(&row_text(row)) <= target, "overflow at {target}");
        }
        let compact = without_whitespace(&rows.iter().map(|row| row_text(row)).collect::<String>());
        let separator: Vec<&Span> = rows
            .get(1)
            .map(|row| {
                row.iter()
                    .filter(|span| span.tone == Some(Tone::BorderSubtle))
                    .collect()
            })
            .unwrap_or_default();
        let reconstructed: Vec<String> = if separator.is_empty() {
            values.iter().map(|_| compact.clone()).collect()
        } else {
            separator
                .iter()
                .enumerate()
                .map(|(col, span)| {
                    let start: usize = separator[..col]
                        .iter()
                        .map(|cell| width(&cell.text) + 2)
                        .sum();
                    let cells: String = rows[2..]
                        .iter()
                        .map(|row| {
                            let text = row_text(row);
                            let split = split_at_column(&text, start);
                            let rest = format!("{}{}", split.current, split.after);
                            split_at_column(&rest, width(&span.text)).before.to_string()
                        })
                        .collect();
                    without_whitespace(&cells)
                })
                .collect()
        };
        for (col, value) in values.iter().enumerate() {
            assert!(
                reconstructed[col].contains(&without_whitespace(value)),
                "missing {value} at {target}"
            );
        }
        assert!(compact.contains("👩🏽‍💻"));
        assert!(compact.contains("e\u{301}"));
    }
}

#[test]
fn alignment_directives_apply_independently_to_headers_and_wrapped_cell_rows() {
    let mut md = Markdown::new();
    let source = "|Left heading|Center heading|Right heading|\n|:---|:---:|---:|\n|L|C|R|";
    let output = md.lines(source, 60, false);
    let header = &output[0];
    let body = &output[2];
    let at = |text: &str, needle: &str| text.find(needle).expect("present");
    assert_eq!(at(body, "L"), at(header, "Left"));
    assert!(at(body, "C") > at(header, "Center"));
    assert!(at(body, "R") > at(header, "Right"));
    assert_eq!(js::utf16_len(body), 12 + 2 + 14 + 2 + 13);
}

#[test]
fn cell_styling_and_literal_pipes_survive_both_tabular_and_stacked_layouts() {
    let mut md = Markdown::new();
    let source = "| A | B | C | D | E |\n|---|---|---|---|---|\n| **bold** | *italic* | `x|y` | a\\|b | ~~removed~~ |";
    for target in [25, 60] {
        let rows = md.rows(source, target, false);
        let spans: Vec<&Span> = rows.iter().flatten().collect();
        assert!(
            spans
                .iter()
                .any(|span| span.text == "bold" && span.bold == Some(true))
        );
        assert!(
            spans
                .iter()
                .any(|span| span.text == "italic" && span.italic == Some(true))
        );
        assert!(
            spans
                .iter()
                .any(|span| span.text == "x|y" && span.tone == Some(Tone::Info))
        );
        assert!(
            spans
                .iter()
                .any(|span| span.text == "removed" && span.strikethrough == Some(true))
        );
        let text: Vec<String> = rows.iter().map(|row| row_text(row)).collect();
        assert!(text.join("\n").contains("a|b"));
    }
}

#[test]
fn headings_lists_and_code_have_restrained_snapshots_and_stable_hanging_indentation() {
    let mut md = Markdown::new();
    assert_eq!(
        md.lines(
            "# Summary\n\n- first item\n  - nested\n3. third\n- [x] complete\n\n```ts\n  const n = 1;\n```",
            40,
            false
        ),
        [
            "Summary",
            "",
            "• first item",
            "  • nested",
            "3. third",
            "☑ complete",
            "",
            "ts",
            "│   const n = 1;",
        ]
    );
    let result = md.lines(&format!("12. {}", "word ".repeat(30)), 40, false);
    assert!(result[1..].iter().all(|line| line.starts_with("    ")));
    assert!(
        md.lines(&format!("{}- keep this text", "  ".repeat(1000)), 40, false)
            .iter()
            .any(|line| line.contains("keep this text"))
    );
}

#[test]
fn code_folds_preserve_exact_characters_instead_of_moving_words_or_deleting_whitespace() {
    let mut md = Markdown::new();
    let code = format!("  leading  spaces {} trailing  ", "👩🏽‍💻漢字".repeat(12));
    let source = format!("```ts\nfile.ts\n{code}\n\n```");
    for target in WIDTHS {
        let rows = md.rows(&source, target, false);
        let body = &rows[2..rows.len() - 1];
        let data: Vec<String> = body
            .iter()
            .map(|row| {
                let text: String = row
                    .iter()
                    .filter(|span| span.tone != Some(Tone::Dim))
                    .map(|span| span.text.as_str())
                    .collect();
                text.trim_end_matches(' ').to_string()
            })
            .collect();
        // Read source spans, before outer row padding, to keep trailing source spaces.
        let content: String = body
            .iter()
            .map(|row| row.get(1).map_or("", |span| span.text.as_str()))
            .collect();
        assert_eq!(content, code);
        assert!(rows.iter().all(|row| width(&row_text(row)) <= target));
        assert!(!data.is_empty());
        if target < 120 {
            assert!(
                rows.iter()
                    .any(|row| row.first().is_some_and(|span| span.text == "↳ "))
            );
        }
        assert_eq!(rows[1][1].text, "file.ts");
    }
}

#[test]
fn shell_code_uses_a_language_label_and_preserves_raw_commands_and_tabs() {
    let mut md = Markdown::new();
    let source = "```bash\n\tprintf 'a  b'  \n\n# Assistant: a meaningful comment\n```";
    assert_eq!(
        md.lines(source, 60, false),
        [
            "bash",
            "│   printf 'a  b'",
            "│",
            "│ # Assistant: a meaningful comment",
        ]
    );
    let segments = md.parse(source, false);
    if let Block::Code { lines, .. } = &segments[0].block {
        assert_eq!(lines[0], "\tprintf 'a  b'  ");
    }
}

#[test]
fn diff_highlighting_never_trims_or_rewrites_the_source_lines() {
    let mut md = Markdown::new();
    let rows = md.rows("```diff\n\n-old  \n+new  \n context  \n\n```", 40, false);
    let spans: Vec<&Span> = rows.iter().flatten().collect();
    assert!(
        spans
            .iter()
            .any(|span| span.text == "-old  " && span.tone == Some(Tone::Error))
    );
    assert!(
        spans
            .iter()
            .any(|span| span.text == "+new  " && span.tone == Some(Tone::Success))
    );
    assert!(spans.iter().any(|span| span.text == " context  "));
    assert_eq!(rows.len(), 6);
}

#[test]
fn quotes_and_long_links_wrap_inside_the_width_with_access_to_original_targets() {
    let mut md = Markdown::new();
    let target_url = format!("https://example.org/{}", "x".repeat(100));
    let source = format!("> **Quote** [Docs]({target_url})\n>\n> > Nested");
    for target in WIDTHS {
        let rows = md.rows(&source, target, false);
        assert!(rows.iter().all(|row| width(&row_text(row)) <= target));
        let compact: String = rows
            .iter()
            .flatten()
            .flat_map(|span| span.text.chars())
            .filter(|&c| !js::is_whitespace(c) && c != '│')
            .collect();
        assert!(compact.contains(&target_url));
        assert!(
            rows.iter()
                .flatten()
                .any(|span| span.underline == Some(true))
        );
    }
}

#[test]
fn inline_style_boundaries_do_not_create_word_breaks_or_lose_attributes() {
    let spans = [
        Span::plain("some "),
        Span::plain("pre"),
        Span::toned("bold", Tone::Text)
            .bold()
            .italic()
            .underline()
            .strikethrough(),
        Span::plain("post"),
    ];
    let wrapped = wrap_styled_spans(&spans, 12);
    let lines: Vec<String> = wrapped
        .iter()
        .map(|row| js::trim_end(&row_text(row)).to_string())
        .collect();
    assert_eq!(lines, ["some", "preboldpost"]);
    let styled = wrapped[1]
        .iter()
        .find(|span| span.text == "bold")
        .expect("styled span");
    assert!(
        styled.bold == Some(true)
            && styled.italic == Some(true)
            && styled.underline == Some(true)
            && styled.strikethrough == Some(true)
    );
    let copied = &fit_spans_to_width(std::slice::from_ref(styled), 2)[0];
    assert!(
        copied.italic == Some(true)
            && copied.underline == Some(true)
            && copied.strikethrough == Some(true)
    );
    let mut appended = vec![Span::toned("a", Tone::Text).italic()];
    append_span(&mut appended, Span::plain("b"));
    assert_eq!(appended.len(), 2);
    assert_ne!(
        create_row("style", &[Span::plain("same")], 12, None),
        create_row(
            "style",
            &[Span::toned("same", Tone::Text).italic()],
            12,
            None
        )
    );
    assert!(
        !wrap_styled_spans(&[Span::plain("漢字")], 1).is_empty(),
        "wide graphemes must not hang a tiny viewport"
    );
}

#[test]
fn streaming_column_allocation_stays_stable_while_cell_text_grows_and_final_output_converges() {
    let mut md = Markdown::new();
    let start = "|First|Second|\n|---|---|\n|a|";
    let mut previous_header = String::new();
    for count in 1..=80 {
        let output = md.lines(&format!("{start}{}", "z".repeat(count)), 40, true);
        if !previous_header.is_empty() {
            assert_eq!(output[0], previous_header);
        }
        previous_header = output[0].clone();
        assert!(without_whitespace(&output.concat()).contains(&"z".repeat(count)));
    }
    let text = md.text(&format!("{start}{}", "z".repeat(80)), 40);
    assert!(!text.contains("|---") && !text.contains("|First"));
    assert_eq!(
        md.lines(&format!("{start}{}|\n", "z".repeat(80)), 40, true)[0],
        previous_header
    );
    assert_eq!(
        md.lines(
            &format!("{start}{}|\n|next|value|\n", "z".repeat(80)),
            40,
            true
        )[0],
        previous_header
    );
}

#[test]
fn resize_invalidates_layout_preserves_content_and_restores_prior_width_output() {
    let mut md = Markdown::new();
    let source = "|First|Second|Third|Fourth|Fifth|\n|---|---|---|---|---|\n|alpha omega|beta theta|gamma delta|fourth value|fifth value|";
    let wide = md.lines(source, 120, false);
    let narrow = md.lines(source, 40, false);
    assert_ne!(wide, narrow);
    assert_eq!(md.lines(source, 120, false), wide);
    md.caches.reset();
    assert_eq!(md.lines(source, 40, false), narrow);
}

// ── render/Markdown.test.ts ──────────────────────────────────────────────────────────────────

const SAMPLE: &str = "# Summary\n\nThe current rendering path is flattening the assistant response into a dense block.\n\nWhat needs to improve:\n\n- Preserve paragraph spacing.\n- Keep bullet lists readable.\n- Keep code blocks separate.\n- Avoid merging activity logs with final answers.\n\nSteps:\n\n1. Sanitize unsafe control characters.\n2. Preserve markdown structure.\n3. Render semantic blocks with spacing.\n4. Verify streaming still works.\n\nExample command:\n\n```powershell\nnpm run typecheck\nnpm run build\n```\n\nAssistant: Done. Formatting pipeline is now applied.";

fn parse_markdown(source: &str) -> Vec<Arc<Segment>> {
    MarkdownParser::new().parse_markdown(source, MarkdownOptions::default())
}

fn kind(segment: &Segment) -> &'static str {
    match segment.block {
        Block::Code { .. } => "code",
        Block::Header { .. } => "header",
        Block::List { .. } => "list",
        Block::Para { .. } => "para",
        Block::Table { .. } => "table",
        Block::Quote { .. } => "quote",
        Block::Rule => "rule",
    }
}

/// Every piece of displayed text in `segments`, one piece per line.
fn segment_text<S: std::borrow::Borrow<Segment>>(segments: &[S]) -> String {
    let parts_text = |parts: &[ubume_ui::render::markdown::InlinePart]| -> Vec<String> {
        parts.iter().map(|part| part.text.clone()).collect()
    };
    segments
        .iter()
        .flat_map(|segment| match &segment.borrow().block {
            Block::Code { lines, .. } => lines.clone(),
            Block::Header { parts, .. } => parts_text(parts),
            Block::List { items, .. } => items
                .iter()
                .flat_map(|item| parts_text(&item.parts))
                .collect(),
            Block::Table { headers, rows, .. } => headers
                .iter()
                .chain(rows.iter().flatten())
                .flat_map(|cell| parts_text(cell))
                .collect(),
            Block::Quote { segments } => vec![segment_text(segments)],
            Block::Rule => Vec::new(),
            Block::Para { lines, .. } => lines.iter().flat_map(|line| parts_text(line)).collect(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn sample_response_produces_separate_segments_not_one_dense_para() {
    let segments = parse_markdown(SAMPLE);
    let kinds: Vec<&str> = segments.iter().map(|segment| kind(segment)).collect();
    assert!(segments.len() >= 7, "expected ≥7 segments, got {kinds:?}");
    assert_eq!(kinds[0], "header", "first segment must be the header");
    assert!(kinds.contains(&"code"), "expected a code segment");
    assert!(kinds.contains(&"list"), "expected a list segment");
}

#[test]
fn blank_lines_between_paragraphs_produce_separate_para_segments() {
    for segment in parse_markdown(SAMPLE) {
        if let Block::Para { lines, .. } = &segment.block {
            let text = lines
                .iter()
                .flatten()
                .map(|part| part.text.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            assert!(
                !(text.contains("rendering path") && text.contains("What needs to improve")),
                "two distinct paragraphs must not share one paragraph segment"
            );
        }
    }
}

#[test]
fn blank_lines_inside_code_blocks_are_preserved() {
    let segments = parse_markdown("```\nline1\n\nline3\n```");
    assert_eq!(segments.len(), 1);
    let Block::Code { lines, .. } = &segments[0].block else {
        panic!("expected a code segment");
    };
    assert_eq!(lines, &["line1", "", "line3"]);
}

#[test]
fn plain_paragraphs_with_no_blank_lines_stay_in_one_segment() {
    let segments = parse_markdown("Line one.\nLine two.\nLine three.");
    assert_eq!(segments.len(), 1);
    let Block::Para { lines, .. } = &segments[0].block else {
        panic!("expected a paragraph");
    };
    assert_eq!(lines.len(), 3);
}

#[test]
fn header_immediately_followed_by_text_produces_two_segments() {
    let segments = parse_markdown("# Title\n\nSome text here.");
    assert_eq!(kind(&segments[0]), "header");
    assert_eq!(kind(&segments[1]), "para");
}

#[test]
fn preserves_local_link_targets_while_displaying_their_labels() {
    let text = segment_text(&parse_markdown(
        "The app shell lives in [`src/App.tsx`](C:/Users/Example/Projects/Project/src/App.tsx#L22).",
    ));
    assert!(text.contains("src/App.tsx"));
    assert!(text.contains("C:/Users"));
    assert!(!text.contains("]("));
}

#[test]
fn preserves_windows_absolute_paths_in_prose() {
    let text = segment_text(&parse_markdown(
        "Formal proof: C:\\Users\\Example\\Projects\\Project\\docs\\proof.md#L26",
    ));
    assert!(text.contains("proof.md#L26"));
    assert!(text.contains("C:\\Users"));
}

#[test]
fn preserves_file_targets_with_encoded_spaces() {
    let text = segment_text(&parse_markdown(
        "Overview: [README.md](file:///C:/Users/Example/Projects/5-Date%20Verification/README.md)",
    ));
    assert!(text.contains("README.md"));
    assert!(text.contains("file://"));
    assert!(text.contains("5-Date%20Verification"));
}

#[test]
fn preserves_local_line_ranges() {
    let text = segment_text(&parse_markdown(
        "See [proof](C:/Users/Example/Projects/Project/docs/proof.md#L26-L31).",
    ));
    assert!(text.contains("proof"));
    assert!(text.contains("#L26-L31"));
    assert!(text.contains("C:/Users"));
}

#[test]
fn external_web_links_show_labels_and_their_complete_targets() {
    let text = segment_text(&parse_markdown(
        "Docs: [OpenAI](https://platform.openai.com/docs).",
    ));
    assert!(text.contains("OpenAI"));
    assert!(text.contains("https://platform.openai.com/docs"));
    assert!(!text.contains("[OpenAI]"));
}

#[test]
fn inline_code_web_links_remain_unchanged() {
    let text = segment_text(&parse_markdown(
        "Use `https://platform.openai.com/docs` for reference.",
    ));
    assert!(text.contains("https://platform.openai.com/docs"));
}

#[test]
fn code_blocks_are_not_rewritten_by_terminal_answer_cleanup() {
    let segments = parse_markdown(
        "```text\nC:/Users/Example/Project/src/App.tsx#L22\n[README.md](file:///C:/Project/README.md)\n```",
    );
    let Block::Code { lines, .. } = &segments[0].block else {
        panic!("expected a code segment");
    };
    assert_eq!(
        lines,
        &[
            "C:/Users/Example/Project/src/App.tsx#L22",
            "[README.md](file:///C:/Project/README.md)",
        ]
    );
}

#[test]
fn recognizes_executable_shell_fence_languages_without_treating_ordinary_code_as_shell() {
    for language in [
        "bash",
        "sh",
        "shell",
        "zsh",
        "fish",
        "powershell",
        "pwsh",
        "cmd",
        "bat",
        "batch",
    ] {
        assert!(is_shell_code_language(language), "{language}");
    }
    assert!(!is_shell_code_language("typescript"));
}

#[test]
fn rich_rendering_leaves_the_original_markdown_untouched() {
    let raw = "# Summary\n\n| A | B |\n|---|---|\n| **value** | `x|y` |\n\n```ts\n\tC:/Users/Example/src/file.ts#L2  \n\n\nconst n = 1;\n```";
    let original = raw.to_string();
    let mut md = Markdown::new();
    let rows = md.rows(raw, 40, false);
    assert!(!rows.is_empty());
    assert_eq!(raw, original);
}

// ── The React path's row-pinning test, as a test of the measured rows ───────────────────────

const MARKDOWN_VISUAL: &str = "# Overview\n\n| Section | Description |\n|---|---|\n| Install | Run `bun install` |\n| Setup | **Configure** providers |\n\n- first item\n  - nested item\n- [x] completed\n\n```ts\n  const n = 1;\n```\n\n> note [Docs](https://example.org)";

/// The reference pins its (unmounted) React markdown view to these measured rows in every
/// theme; the rows themselves carry tones only, so one layout serves every theme. They fill
/// the width exactly, blank separators aside, and keep every block.
#[test]
fn measured_markdown_rows_fill_every_required_terminal_width() {
    let mut md = Markdown::new();
    for target in WIDTHS {
        let rows = md.rows(MARKDOWN_VISUAL, target, false);
        for row in &rows {
            let text = row_text(row);
            assert!(
                text.is_empty() || width(&text) == target,
                "{text:?} at {target}"
            );
        }
        let text = md.text(MARKDOWN_VISUAL, target);
        for needle in [
            "Overview",
            "Section",
            "bun install",
            "Configure",
            "• first item",
            "• nested item",
            "☑ completed",
            "│   const n = 1;",
            "│ note Docs",
            "https://example.org",
        ] {
            assert!(text.contains(needle), "{needle} at {target}:\n{text}");
        }
    }
}
