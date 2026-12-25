//! Replays the markdown parser goldens dumped from the reference by `parity/ui/markdown_parser.ts`
//! and ports the reference's colocated parser tests.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::Value;
use ubume_testkit::{Report, load_golden};
use ubume_ui::render::markdown_parser::{
    Block, InlinePart, MarkdownOptions, MarkdownParser, Segment, is_shell_code_language,
    split_table_cells,
};

/// JSON with every number as a double, so `3` from the reference equals `3.0` from Rust.
fn normalize(value: Value) -> Value {
    match value {
        Value::Number(number) => number.as_f64().map_or(Value::Null, Value::from),
        Value::Array(items) => Value::Array(items.into_iter().map(normalize).collect()),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key, value)| (key, normalize(value)))
                .collect(),
        ),
        other => other,
    }
}

fn segments_json(segments: &[Arc<Segment>]) -> Value {
    let plain: Vec<&Segment> = segments.iter().map(|segment| &**segment).collect();
    normalize(serde_json::to_value(plain).expect("segments serialize"))
}

fn parse(parser: &mut MarkdownParser, source: &str) -> Vec<Arc<Segment>> {
    parser.parse_markdown(source, MarkdownOptions::default())
}

fn streaming() -> MarkdownOptions<'static> {
    MarkdownOptions {
        streaming: true,
        cache_key: None,
    }
}

fn text(parts: &[InlinePart]) -> String {
    parts.iter().map(|part| part.text.as_str()).collect()
}

fn short(text: &str) -> String {
    let shown: String = text.chars().take(160).collect();
    format!("{shown:?}")
}

#[test]
fn documents_match_the_reference() {
    let mut report = Report::default();
    let mut parser = MarkdownParser::new();
    for file in 0.. {
        let path = format!("markdown_parser_docs_{file}.json");
        let golden_path = ubume_testkit::golden_dir("ui").join(&path);
        if !golden_path.exists() {
            assert!(file > 0, "no document goldens");
            break;
        }
        let golden: Value = load_golden("ui", &path);
        for case in golden["cases"].as_array().expect("cases") {
            let doc = case["doc"].as_str().expect("doc");
            let want = normalize(case["segments"].clone());
            let got = segments_json(&parse(&mut parser, doc));
            report.check(|| format!("document {}", short(doc)), got, want.clone());
            let want_streaming = match &case["streaming"] {
                Value::Null => want,
                other => normalize(other.clone()),
            };
            let got = segments_json(&parser.parse_markdown(doc, streaming()));
            report.check(
                || format!("streaming document {}", short(doc)),
                got,
                want_streaming,
            );
        }
    }
    report.finish("markdown documents");
}

#[test]
fn inline_cells_and_languages_match_the_reference() {
    let golden: Value = load_golden("ui", "markdown_parser_inline.json");
    let mut report = Report::default();
    let mut parser = MarkdownParser::new();
    for case in golden["inline"].as_array().expect("inline") {
        let input = case["text"].as_str().expect("text");
        let got = normalize(serde_json::to_value(parser.parse_inline(input)).expect("parts"));
        report.check(
            || format!("inline {}", short(input)),
            got,
            normalize(case["parts"].clone()),
        );
        // A second lookup comes from the cache and must be identical.
        let got = normalize(serde_json::to_value(parser.parse_inline(input)).expect("parts"));
        report.check(
            || format!("cached inline {}", short(input)),
            got,
            normalize(case["parts"].clone()),
        );
    }
    for case in golden["cells"].as_array().expect("cells") {
        let line = case["line"].as_str().expect("line");
        let want: Option<Vec<String>> =
            serde_json::from_value(case["cells"].clone()).expect("cells");
        report.check(
            || format!("cells {}", short(line)),
            split_table_cells(line),
            want,
        );
    }
    for case in golden["shell"].as_array().expect("shell") {
        let language = case["language"].as_str().expect("language");
        report.check(
            || format!("shell {language:?}"),
            is_shell_code_language(language),
            case["shell"].as_bool().expect("bool"),
        );
    }
    report.finish("markdown inline");
}

#[test]
fn streaming_sessions_match_the_reference() {
    let mut report = Report::default();
    let mut parser = MarkdownParser::new();
    let mut contents: HashMap<u64, String> = HashMap::new();
    let mut outputs: HashMap<u64, Vec<Value>> = HashMap::new();
    for file in 0.. {
        let path = format!("markdown_parser_stream_{file}.json");
        if !ubume_testkit::golden_dir("ui").join(&path).exists() {
            assert!(file > 0, "no streaming goldens");
            break;
        }
        let golden: Value = load_golden("ui", &path);
        for step in golden["steps"].as_array().expect("steps") {
            let stream = step["stream"].as_u64().expect("stream");
            let prefix = step["prefix"].as_u64().expect("prefix") as usize;
            let previous = contents.remove(&stream).unwrap_or_default();
            let mut content: String = previous.chars().take(prefix).collect();
            content.push_str(step["append"].as_str().expect("append"));
            if step["reset"].as_bool().expect("reset") {
                parser.reset();
            }
            let key = step["key"].as_str().map(str::to_string);
            let options = MarkdownOptions {
                streaming: step["streaming"].as_bool().expect("streaming"),
                cache_key: key.as_deref(),
            };
            let got = segments_json(&parser.parse_markdown(&content, options));
            let keep = step["keep"].as_u64().expect("keep") as usize;
            let mut want: Vec<Value> = outputs.remove(&stream).unwrap_or_default();
            want.truncate(keep);
            want.extend(
                step["tail"]
                    .as_array()
                    .expect("tail")
                    .iter()
                    .cloned()
                    .map(normalize),
            );
            let want_value = Value::Array(want.clone());
            report.check(
                || format!("stream {stream} key {key:?} content {}", short(&content)),
                got,
                want_value,
            );
            contents.insert(stream, content);
            outputs.insert(stream, want);
        }
    }
    report.finish("markdown streaming");
}

#[test]
fn word_character_table_matches_the_reference() {
    let golden: Value = load_golden("ui", "markdown_parser_inline.json");
    let ranges: Vec<(u32, u32)> =
        serde_json::from_value(golden["wordRanges"].clone()).expect("ranges");
    let mut parser = MarkdownParser::new();
    let mut report = Report::default();
    // `_x_` after a letter or number is not emphasis; anywhere else it is.
    let inside = |code: u32| {
        ranges
            .iter()
            .any(|&(start, end)| start <= code && code <= end)
    };
    // ASCII punctuation is markup of its own, so only letters and digits are probed there.
    for code in (0x80u32..=0xFFFF)
        .chain(0x30..=0x39)
        .chain(0x41..=0x5A)
        .chain(0x61..=0x7A)
    {
        let Some(character) = char::from_u32(code) else {
            continue;
        };
        let parts = parser.parse_inline(&format!("{character}_x_"));
        let emphasized = parts.iter().any(|part| part.italic);
        report.check(|| format!("U+{code:04X}"), emphasized, !inside(code));
    }
    report.finish("markdown word characters");
}

// ── Ported reference tests ──────────────────────────────────────────────────────────────────

fn first(parser: &mut MarkdownParser, source: &str) -> Arc<Segment> {
    parse(parser, source).first().cloned().expect("a segment")
}

fn table(
    parser: &mut MarkdownParser,
    source: &str,
) -> (Vec<Vec<InlinePart>>, Vec<&'static str>, Vec<Vec<String>>) {
    let segment = first(parser, source);
    let Block::Table {
        headers,
        alignments,
        rows,
        ..
    } = &segment.block
    else {
        panic!("expected a table, got {:?}", segment.block);
    };
    (
        headers.clone(),
        alignments.iter().map(|alignment| alignment.id()).collect(),
        rows.iter()
            .map(|row| row.iter().map(|cell| text(cell)).collect())
            .collect(),
    )
}

#[test]
fn tables_retain_empty_surplus_and_missing_cells_with_alignment_directives() {
    let mut parser = MarkdownParser::new();
    let (headers, alignments, rows) = table(
        &mut parser,
        "| Left | Center | Right |\n| :--- | :---: | ---: |\n| a | | c |\n| extra | b | c | d |\n| short |\n",
    );
    assert_eq!(alignments, ["left", "center", "right", "left"]);
    assert_eq!(text(&headers[3]), "Column 4");
    assert_eq!(
        rows,
        [
            ["a", "", "c", ""],
            ["extra", "b", "c", "d"],
            ["short", "", "", ""]
        ]
    );
}

#[test]
fn table_scanner_honors_escaped_pipes_exact_backtick_runs_and_unmatched_code() {
    let mut parser = MarkdownParser::new();
    assert_eq!(
        split_table_cells("| a\\|b | `c|d` | ``e`|f`` |"),
        Some(vec![
            "a\\|b".to_string(),
            "`c|d`".to_string(),
            "``e`|f``".to_string()
        ])
    );
    let (_, _, rows) = table(
        &mut parser,
        "A | B | C\n--- | --- | ---\na\\|b | `c|d` | ``e`|f``",
    );
    assert_eq!(rows[0], ["a|b", "c|d", "e`|f"]);
    assert_eq!(
        split_table_cells("| `unclosed | value |"),
        Some(vec!["`unclosed".to_string(), "value".to_string()])
    );
    assert_eq!(
        split_table_cells("| a\\\\| b |"),
        Some(vec!["a\\\\".to_string(), "b".to_string()])
    );
}

#[test]
fn invalid_delimiter_pairs_are_readable_paragraphs_not_consumed_tables() {
    let mut parser = MarkdownParser::new();
    for source in [
        "A | B\n-- | ---\nx | y",
        "| A | B |\n| --- |\n| x | y |",
        "plain | pipe",
        "|---|---|",
    ] {
        let blocks = parse(&mut parser, source);
        assert!(
            blocks
                .iter()
                .all(|block| !matches!(block.block, Block::Table { .. }))
        );
        let raw: String = blocks.iter().map(|block| block.raw.as_str()).collect();
        assert!(raw.contains('|'), "{source:?}");
    }
}

#[test]
fn all_heading_levels_closing_hashes_and_setext_titles_are_parsed() {
    let mut parser = MarkdownParser::new();
    for level in 1..=6u8 {
        let segment = first(
            &mut parser,
            &format!("{} C# language ##", "#".repeat(level.into())),
        );
        let Block::Header {
            level: found,
            parts,
        } = &segment.block
        else {
            panic!("expected a header");
        };
        assert_eq!(*found, level);
        assert_eq!(text(parts), "C# language");
    }
    assert!(matches!(
        first(&mut parser, "Title\n===").block,
        Block::Header { .. }
    ));
    assert!(matches!(
        first(&mut parser, "####### literal").block,
        Block::Para { .. }
    ));
}

#[test]
fn nested_mixed_lists_preserve_numbering_tasks_continuation_text_and_loose_groups() {
    let mut parser = MarkdownParser::new();
    let segment = first(
        &mut parser,
        "3. first\n  - nested\n    7) third\n       wrapped continuation\n  - [x] checked\n  - [ ] open\n\n4. last",
    );
    let Block::List { items, .. } = &segment.block else {
        panic!("expected a list");
    };
    let indents: Vec<usize> = items.iter().map(|item| item.indent).collect();
    assert_eq!(indents, [0, 2, 4, 2, 2, 0]);
    assert_eq!(items[2].marker, "7)");
    assert!(text(&items[2].parts).contains("wrapped continuation"));
    assert_eq!(items[3].checked, Some(true));
    assert_eq!(items[4].checked, Some(false));
    assert!(items[5].blank_before);
}

#[test]
fn inline_styling_nests_without_rewriting_code_escapes_or_literal_paths() {
    let mut parser = MarkdownParser::new();
    let parts = parser
        .parse_inline("**bold and *italic*** ~~gone~~ `C:/home/file.ts#L2` \\*literal\\* foo_bar");
    assert_eq!(
        text(&parts),
        "bold and italic gone C:/home/file.ts#L2 *literal* foo_bar"
    );
    assert!(
        parts
            .iter()
            .any(|part| part.bold && part.italic && part.text == "italic")
    );
    assert!(
        parts
            .iter()
            .any(|part| part.strikethrough && part.text == "gone")
    );
    assert!(
        parts
            .iter()
            .any(|part| part.kind.id() == "code" && part.text == "C:/home/file.ts#L2")
    );
    assert_eq!(
        text(&parser.parse_inline("C:\\Users\\_test\\file.ts /home/me/__file__.ts")),
        "C:\\Users\\_test\\file.ts /home/me/__file__.ts"
    );
    let triple = parser.parse_inline("***both***");
    assert!(triple[0].italic && triple[0].bold);
    assert_eq!(
        text(&parser.parse_inline("*italic **bold***")),
        "italic bold"
    );
}

#[test]
fn links_retain_full_targets_and_nested_labels_partial_links_remain_literal() {
    let mut parser = MarkdownParser::new();
    let parts = parser.parse_inline(
        "[**Docs**](https://example.org/a_(b)) [src/file.ts](/home/me/src/file.ts#L2)",
    );
    assert_eq!(
        text(&parts),
        "Docs (https://example.org/a_(b)) src/file.ts (/home/me/src/file.ts#L2)"
    );
    assert!(parts.iter().any(|part| part.underline && part.bold));
    assert_eq!(
        text(&parser.parse_inline("[partial](https://")),
        "[partial](https://"
    );
}

#[test]
fn fences_preserve_filename_like_lines_tabs_trailing_spaces_empty_lines_and_mismatched_closers() {
    let mut parser = MarkdownParser::new();
    let segment = first(
        &mut parser,
        "~~~~typescript\nfile.ts\n\t  exact  \n\n~~~\n~~~~",
    );
    let Block::Code { lines, closed, .. } = &segment.block else {
        panic!("expected code");
    };
    assert_eq!(lines, &["file.ts", "\t  exact  ", "", "~~~"]);
    assert!(*closed);
    let open = parser.parse_markdown("```ts\nline\n\n", streaming());
    let Block::Code { lines, closed, .. } = &open[0].block else {
        panic!("expected code");
    };
    assert_eq!(lines, &["line", ""]);
    assert!(!*closed);
}

#[test]
fn quotes_rules_hard_line_breaks_and_four_blank_code_lines_retain_structure() {
    let mut parser = MarkdownParser::new();
    let blocks = parse(
        &mut parser,
        "> Quote **bold**\n>\n> > Nested\n\n---\n\nfirst  \nsecond\\\nthird\n\n```text\na\n\n\n\n\nb\n```",
    );
    let kinds: Vec<&str> = blocks
        .iter()
        .map(|block| match block.block {
            Block::Quote { .. } => "quote",
            Block::Rule => "rule",
            Block::Para { .. } => "para",
            Block::Code { .. } => "code",
            _ => "other",
        })
        .collect();
    assert_eq!(kinds, ["quote", "rule", "para", "code"]);
    if let Block::Code { lines, .. } = &blocks[3].block {
        assert_eq!(lines, &["a", "", "", "", "", "b"]);
    }
    if let Block::Para { hard_breaks, .. } = &blocks[2].block {
        assert_eq!(hard_breaks, &[true, true, false]);
    }
}

#[test]
fn unsafe_controls_are_stripped_even_inside_code_meaningful_noise_like_lines_survive() {
    let mut parser = MarkdownParser::new();
    let source =
        "# Title\n\u{1b}[2Jhello\u{1b}]52;c;attack\u{7}\n```text\n\u{1b}[31mred\u{1b}[0m\n```";
    let blocks = parse(&mut parser, source);
    let json = serde_json::to_string(&segments_json(&blocks)).expect("json");
    assert!(!json.contains("\\u001b") && !json.contains("attack") && !json.contains("\\u0007"));
    let code = blocks
        .iter()
        .find_map(|block| match &block.block {
            Block::Code { lines, .. } => Some(lines.clone()),
            _ => None,
        })
        .expect("code");
    assert_eq!(code, ["red"]);
    assert_eq!(
        first(&mut parser, "Assistant: meaningful text").raw,
        "Assistant: meaningful text"
    );
}

const STREAM_SAMPLE: &str = "# Heading\n\nA **bold and *italic*** paragraph.\n\n| A | B |\n| --- | ---: |\n| `x|y` | 漢字 👩🏽‍💻 |\n| z | value |\n\n- [x] item\n  - nested\n\n```ts\n  const n = 1;\n\n```\n\n> quote\n";

/// Segments as JSON without the `streaming` flag, which a reused prefix may carry stale.
fn without_streaming(segments: &[Arc<Segment>]) -> Value {
    fn strip(value: &mut Value) {
        match value {
            Value::Object(map) => {
                map.remove("streaming");
                map.values_mut().for_each(strip);
            }
            Value::Array(items) => items.iter_mut().for_each(strip),
            _ => {}
        }
    }
    let mut value = segments_json(segments);
    strip(&mut value);
    value
}

#[test]
fn character_streaming_and_arbitrary_chunks_converge_to_exact_stateless_parsing() {
    // The sample is ASCII apart from whole characters, so cuts are taken on char boundaries.
    let points: Vec<char> = STREAM_SAMPLE.chars().collect();
    for step in [1usize, 2, 5, 11, 29] {
        let mut parser = MarkdownParser::new();
        let mut stateless = MarkdownParser::new();
        let key = format!("step-{step}");
        let mut end = step;
        while end < points.len() {
            let source: String = points[..end].iter().collect();
            let incremental = parser.parse_markdown(
                &source,
                MarkdownOptions {
                    streaming: true,
                    cache_key: Some(&key),
                },
            );
            let plain = stateless.parse_markdown(&source, streaming());
            assert_eq!(
                without_streaming(&incremental),
                without_streaming(&plain),
                "step {step}, offset {end}"
            );
            end += step;
        }
        let incremental = parser.parse_markdown(
            STREAM_SAMPLE,
            MarkdownOptions {
                streaming: false,
                cache_key: Some(&key),
            },
        );
        assert_eq!(
            segments_json(&incremental),
            segments_json(&parse(&mut stateless, STREAM_SAMPLE))
        );
    }
}

#[test]
fn streaming_reuses_stable_blocks_and_resets_correctly_after_interruption_or_replacement() {
    let mut parser = MarkdownParser::new();
    let mut stateless = MarkdownParser::new();
    let keyed = |streaming: bool| MarkdownOptions {
        streaming,
        cache_key: Some("run"),
    };
    let first = parser.parse_markdown("# Stable\n\nParagraph", keyed(true));
    let second = parser.parse_markdown("# Stable\n\nParagraph grows", keyed(true));
    assert!(Arc::ptr_eq(&first[0], &second[0]));
    assert_eq!(
        segments_json(&parser.parse_markdown("Replacement\n\n```\nnew", keyed(false))),
        segments_json(&parse(&mut stateless, "Replacement\n\n```\nnew"))
    );
    parser.reset();
    assert_eq!(
        segments_json(&parser.parse_markdown("Resumed **done**", keyed(false))),
        segments_json(&parse(&mut stateless, "Resumed **done**"))
    );
}

#[test]
fn deep_nesting_and_malformed_or_empty_input_remain_bounded_and_readable() {
    let mut parser = MarkdownParser::new();
    assert!(parse(&mut parser, "").is_empty());
    for source in [
        format!("{}keep", "> ".repeat(1000)),
        "*".repeat(2000),
        "[".repeat(2000),
        format!("{}- keep", "  ".repeat(1000)),
        "```".to_string(),
        "| A | B |\n| --- | ---".to_string(),
    ] {
        assert!(!parse(&mut parser, &source).is_empty());
    }
}

#[test]
fn prose_preserves_trailing_windows_and_unc_path_separators() {
    let mut parser = MarkdownParser::new();
    for source in [
        ["C:", "Users", "_test", "folder", ""].join("\\"),
        ["", "", "server", "share", ""].join("\\"),
    ] {
        let segment = first(&mut parser, &source);
        let Block::Para { lines, .. } = &segment.block else {
            panic!("expected a paragraph");
        };
        assert_eq!(text(&lines[0]), source);
    }
}

/// DIVERGENCES.md: the reference's engine runs out of stack on a table this long and shows
/// the text as plain paragraphs instead.
#[test]
fn a_table_of_a_million_rows_is_still_a_table() {
    let mut source = String::from("| n |\n|---|\n");
    for _ in 0..1_000_000 {
        source.push_str("| 1 |\n");
    }
    let mut parser = MarkdownParser::default();
    let segment = first(&mut parser, &source);
    let Block::Table { rows, .. } = &segment.block else {
        panic!("expected a table");
    };
    assert_eq!(rows.len(), 1_000_000);
}
