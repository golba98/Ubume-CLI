//! The layout behaviours that look surprising but are what Ink draws, each spelled out. The
//! expected values are Ink's (see `golden/layout/quirks.json` and
//! `golden/layout/static-quirks.json`, which replay them in full).

use ubume_layout::{
    BorderStyle, BoxNode, Element, FlexDirection, LayoutBox, Overflow, StaticNode, TextNode,
    TextWrap, layout, live_layout, render, render_frame, render_to_string,
};

fn text_rows(element: impl Into<Element>, columns: usize) -> Vec<String> {
    render(&element.into(), columns)
        .iter()
        .map(|line| line.text())
        .collect()
}

/// The box of the element under the root: `(left, top, width, height)` of it and of each
/// child.
fn child_boxes(element: impl Into<Element>, columns: usize) -> Vec<(f32, f32, f32, f32)> {
    let root = layout(&element.into(), columns);
    let top = &root.children[0];
    let size = |node: &LayoutBox| (node.left, node.top, node.width, node.height);
    std::iter::once(size(top))
        .chain(top.children.iter().map(size))
        .collect()
}

fn grow(label: &str) -> BoxNode {
    BoxNode::new().flex_grow(1).child(TextNode::new(label))
}

#[test]
fn fractional_shares_round_to_the_cell_grid() {
    // 10 / 3 = 3.33…: edges land on 3.33 and 6.67, which round to 3 and 7.
    let row = BoxNode::new().children([grow("a"), grow("b"), grow("c")]);
    assert_eq!(
        child_boxes(row.clone(), 10),
        vec![
            (0.0, 0.0, 10.0, 1.0),
            (0.0, 0.0, 3.0, 1.0),
            (3.0, 0.0, 4.0, 1.0),
            (7.0, 0.0, 3.0, 1.0)
        ]
    );
    assert_eq!(text_rows(row, 10), vec!["a  b   c"]);

    // Widths of 2.5 accumulate to edges at 2.5, 5 and 7.5.
    let halves = BoxNode::new().children(
        ["a", "b", "c"].map(|label| BoxNode::new().width(2.5).child(TextNode::new(label))),
    );
    assert_eq!(text_rows(halves, 30), vec!["a  b c"]);
}

#[test]
fn a_percentage_of_an_undefined_height_is_ignored() {
    let column = BoxNode::new()
        .flex_direction(ubume_layout::FlexDirection::Column)
        .child(BoxNode::new().height("50%").child(TextNode::new("tall")));
    assert_eq!(
        child_boxes(column, 20),
        vec![(0.0, 0.0, 20.0, 1.0), (0.0, 0.0, 20.0, 1.0)]
    );
}

#[test]
fn shrinking_stops_at_the_min_width() {
    let row = BoxNode::new()
        .child(
            BoxNode::new()
                .min_width(8)
                .child(TextNode::new("aaaaaaaaaa")),
        )
        .child(BoxNode::new().child(TextNode::new("bbbbbbbbbb")));
    assert_eq!(
        child_boxes(row.clone(), 12),
        vec![
            (0.0, 0.0, 12.0, 3.0),
            (0.0, 0.0, 8.0, 3.0),
            (8.0, 0.0, 4.0, 3.0)
        ]
    );
    assert_eq!(
        text_rows(row, 12),
        vec!["aaaaaaaabbbb", "aa      bbbb", "        bb"]
    );
}

#[test]
fn a_border_takes_the_last_column_from_the_text() {
    let boxed = BoxNode::new()
        .border_style(BorderStyle::Round)
        .child(TextNode::new("0123456789abcdef"));
    assert_eq!(
        text_rows(boxed, 10),
        vec!["╭────────╮", "│01234567│", "│89abcdef│", "╰────────╯"]
    );
}

#[test]
fn a_text_squeezed_to_zero_width_wraps_one_character_per_row() {
    let row = BoxNode::new()
        .child(
            BoxNode::new()
                .width(6)
                .flex_shrink(0)
                .child(TextNode::new("xyz")),
        )
        .child(TextNode::new("squeezed"));
    let boxes = child_boxes(row.clone(), 6);
    assert_eq!(boxes[2], (6.0, 0.0, 0.0, 9.0));
    assert_eq!(
        text_rows(row, 6),
        vec![
            "xyz", "      s", "      q", "      u", "      e", "      e", "      z", "      e",
            "      d"
        ]
    );

    // Truncation to no width leaves nothing at all.
    let truncated = BoxNode::new()
        .child(
            BoxNode::new()
                .width(6)
                .flex_shrink(0)
                .child(TextNode::new("xyz")),
        )
        .child(TextNode::new("squeezed").wrap(TextWrap::Truncate));
    assert_eq!(text_rows(truncated, 6), vec!["xyz"]);
}

#[test]
fn clipping_blanks_a_wide_character_it_cuts() {
    let row = BoxNode::new()
        .child(
            BoxNode::new()
                .width(5)
                .overflow(Overflow::Hidden)
                .child(TextNode::new("日本語日本語")),
        )
        .child(TextNode::new("|"));
    assert_eq!(text_rows(row, 9), vec!["日本 |", "語日", "本語"]);
}

#[test]
fn content_wider_than_the_terminal_is_kept() {
    let wide = BoxNode::new()
        .width(12)
        .child(TextNode::new("abcdefghijklmnopqrstuvwxyz"));
    assert_eq!(
        text_rows(wide, 5),
        vec!["abcdefghijkl", "mnopqrstuvwx", "yz"]
    );
}

#[test]
fn a_childless_text_renders_nothing_and_an_empty_one_takes_no_rows() {
    assert!(render(&TextNode::empty().into(), 10).is_empty());
    assert!(render(&TextNode::new("").into(), 10).is_empty());
    let root = layout(&TextNode::empty().into(), 10);
    assert!(root.children.is_empty());
    assert_eq!(layout(&TextNode::new("").into(), 10).children.len(), 1);
}

fn texts(lines: &[ubume_term::Line]) -> Vec<String> {
    lines.iter().map(|line| line.text()).collect()
}

#[test]
fn static_rows_come_first_and_take_no_space() {
    let tree: Element = BoxNode::new()
        .flex_direction(FlexDirection::Column)
        .child(
            StaticNode::new()
                .child(TextNode::new("first"))
                .child(TextNode::new("second")),
        )
        .child(TextNode::new("live"))
        .into();
    assert_eq!(text_rows(tree.clone(), 20), vec!["first", "second", "live"]);
    let frame = render_frame(&tree, 20);
    assert_eq!(texts(&frame.static_lines), vec!["first", "second"]);
    assert_eq!(texts(&frame.lines), vec!["live"]);
    // The absolute `<Static>` box sits on top of the live text, which keeps the first row.
    assert_eq!(
        child_boxes(tree.clone(), 20),
        vec![
            (0.0, 0.0, 20.0, 1.0),
            (0.0, 0.0, 6.0, 2.0),
            (0.0, 0.0, 20.0, 1.0)
        ]
    );
    // Once the items are written Ink removes them; the box stays, empty.
    let live = live_layout(&tree, 20);
    let static_box = &live.children[0].children[0];
    assert_eq!((static_box.width, static_box.height), (0.0, 0.0));
    assert!(static_box.children.is_empty());
}

#[test]
fn an_empty_static_prints_nothing() {
    let tree = BoxNode::new()
        .child(StaticNode::new())
        .child(TextNode::new("live"));
    assert_eq!(text_rows(tree.clone(), 10), vec!["live"]);
    assert!(render_frame(&tree.into(), 10).static_lines.is_empty());
}

#[test]
fn static_output_is_shifted_by_its_offset_and_cut_to_its_own_size() {
    // The `<Static>` is drawn alone into a buffer of its own size, but at its offset inside
    // its parent, so the padding pushes its last rows out of the buffer.
    let tree = BoxNode::new()
        .flex_direction(FlexDirection::Column)
        .padding_x(2)
        .padding_top(1)
        .border_style(BorderStyle::Round)
        .child(StaticNode::new().child(TextNode::new("wrapped static text here")))
        .child(TextNode::new("live"));
    assert_eq!(
        render_to_string(&tree.into(), 12),
        "\n\n   wrapped\n╭──────────╮\n│          │\n│  live    │\n╰──────────╯"
    );
}

#[test]
fn the_second_layout_keeps_what_the_static_removal_did_not_dirty() {
    // The item draws nothing, so removing it dirties nothing: Ink still lays out again, Yoga
    // answers the root from its cache, and the root keeps its unrounded 2.5 rows.
    let tree: Element = BoxNode::new()
        .width(2.25)
        .padding_bottom(1.5)
        .flex_shrink(0)
        .child(StaticNode::new().child(TextNode::empty()))
        .child(TextNode::new("ab"))
        .into();
    assert_eq!(layout(&tree, 8).height, 3.0);
    assert_eq!(live_layout(&tree, 8).height, 2.5);
    assert_eq!(render_to_string(&tree, 8), "ab\n\n");
}

#[test]
fn wrapping_does_not_share_inks_cache_between_texts() {
    // Ink caches wrapped text under `text + width + mode`, so "x…x1" at 5 columns and "x…x"
    // at 15 columns share the key "x…x15wrap" and the second text is drawn with the first
    // one's wrapping. Every text here is wrapped on its own (see DIVERGENCES.md).
    let long = "x".repeat(30);
    let tree = BoxNode::new()
        .flex_direction(FlexDirection::Column)
        .child(
            BoxNode::new()
                .width(5)
                .child(TextNode::new(format!("{long}1"))),
        )
        .child(BoxNode::new().width(15).child(TextNode::new(long.clone())));
    let rows = text_rows(tree, 40);
    assert_eq!(rows.len(), 7 + 2);
    assert_eq!(rows[7..], ["x".repeat(15), "x".repeat(15)]);
}
