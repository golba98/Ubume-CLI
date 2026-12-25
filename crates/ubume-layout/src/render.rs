//! Turning an element tree into layout nodes and drawing it, as Ink's DOM, `styles.js`,
//! `renderNodeToOutput`, `renderBackground` and `renderBorder` do.

use ubume_term::Line;
use ubume_text::ansi;

use crate::chalk::{Layer, Sgr, colorize};
use crate::element::{
    AlignContent, AlignItems, AlignSelf, BoxNode, Dimension, Display, Element, FlexDirection,
    FlexWrap, JustifyContent, Overflow, StaticNode, TextChild, TextNode, TextWrap,
};
use crate::measure::{measure_text_node, wrap_text};
use crate::output::{Clip, Output};
use crate::sanitize::sanitize_ansi;
use crate::styled::ansi_to_lines;
use crate::text_style::TextStyle;
use crate::yoga::{self, Edge, Gutter, Length, Measure, PhysicalEdge, Tree};

/// A node's box after layout, in whole cells, relative to its parent's box.
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutBox {
    /// Distance from the parent's left edge.
    pub left: f32,
    /// Distance from the parent's top edge.
    pub top: f32,
    /// Width, including padding and border.
    pub width: f32,
    /// Height, including padding and border.
    pub height: f32,
    /// The boxes of the child elements that produce a node, in order. A text's nested
    /// texts are part of it and have no box.
    pub children: Vec<LayoutBox>,
}

/// What a laid-out node draws.
enum Kind<'a> {
    Root,
    Box {
        node: &'a BoxNode,
    },
    /// A `<Static>`: an unstyled box, drawn only into the static output.
    Static,
    Text {
        text: String,
        wrap: TextWrap,
        style: TextStyle,
    },
}

/// A node of the drawn tree and its layout node.
struct DomNode<'a> {
    kind: Kind<'a>,
    yoga: usize,
    children: Vec<DomNode<'a>>,
}

/// The text of each measured layout node, indexed by layout node.
struct TextMeasure {
    texts: Vec<Option<(String, TextWrap)>>,
}

impl Measure for TextMeasure {
    fn measure(&mut self, node: usize, width: f32, _height: f32) -> (f32, f32) {
        match self.texts.get(node).and_then(Option::as_ref) {
            Some((text, wrap)) => {
                let (width, height) = measure_text_node(text, *wrap, f64::from(width));
                (width as f32, height as f32)
            }
            None => (0.0, 0.0),
        }
    }
}

fn length(dimension: Dimension) -> Length {
    match dimension {
        Dimension::Auto => Length::AUTO,
        Dimension::Points(value) => Length::points(value),
        Dimension::Percent(value) => Length::percent(value),
    }
}

/// A min or max size: Ink sets a string through the percentage setter, so `auto` (which
/// reads as no number) leaves it undefined.
fn limit(dimension: Dimension) -> Length {
    match dimension {
        Dimension::Auto => Length::UNDEFINED,
        other => length(other),
    }
}

fn direction(value: FlexDirection) -> yoga::FlexDirection {
    match value {
        FlexDirection::Row => yoga::FlexDirection::Row,
        FlexDirection::RowReverse => yoga::FlexDirection::RowReverse,
        FlexDirection::Column => yoga::FlexDirection::Column,
        FlexDirection::ColumnReverse => yoga::FlexDirection::ColumnReverse,
    }
}

/// The layout style of a box: Ink's `Box` defaults, then its props in the order
/// `styles.js` applies them.
fn box_style(node: &BoxNode) -> yoga::Style {
    let mut style = yoga::Style::default();
    let set = |edges: &mut [Length; 9], edge: Edge, value: Option<f32>| {
        if let Some(value) = value {
            edges[edge as usize] = Length::points(value);
        }
    };

    set(&mut style.margin, Edge::All, node.margin);
    set(&mut style.margin, Edge::Horizontal, node.margin_x);
    set(&mut style.margin, Edge::Vertical, node.margin_y);
    set(&mut style.margin, Edge::Start, node.margin_left);
    set(&mut style.margin, Edge::End, node.margin_right);
    set(&mut style.margin, Edge::Top, node.margin_top);
    set(&mut style.margin, Edge::Bottom, node.margin_bottom);

    set(&mut style.padding, Edge::All, node.padding);
    set(&mut style.padding, Edge::Horizontal, node.padding_x);
    set(&mut style.padding, Edge::Vertical, node.padding_y);
    set(&mut style.padding, Edge::Left, node.padding_left);
    set(&mut style.padding, Edge::Right, node.padding_right);
    set(&mut style.padding, Edge::Top, node.padding_top);
    set(&mut style.padding, Edge::Bottom, node.padding_bottom);

    style.flex_grow = node.flex_grow.unwrap_or(0.0);
    style.flex_shrink = node.flex_shrink.unwrap_or(1.0);
    style.flex_wrap = match node.flex_wrap.unwrap_or(FlexWrap::NoWrap) {
        FlexWrap::NoWrap => yoga::FlexWrap::NoWrap,
        FlexWrap::Wrap => yoga::FlexWrap::Wrap,
        FlexWrap::WrapReverse => yoga::FlexWrap::WrapReverse,
    };
    style.flex_direction = direction(node.flex_direction.unwrap_or(FlexDirection::Row));
    if let Some(basis) = node.flex_basis {
        style.flex_basis = length(basis);
    }
    if let Some(align) = node.align_items {
        style.align_items = match align {
            AlignItems::Stretch => yoga::Align::Stretch,
            AlignItems::FlexStart => yoga::Align::FlexStart,
            AlignItems::Center => yoga::Align::Center,
            AlignItems::FlexEnd => yoga::Align::FlexEnd,
            AlignItems::Baseline => yoga::Align::Baseline,
        };
    }
    if let Some(align) = node.align_self {
        style.align_self = match align {
            AlignSelf::Auto => yoga::Align::Auto,
            AlignSelf::FlexStart => yoga::Align::FlexStart,
            AlignSelf::Center => yoga::Align::Center,
            AlignSelf::FlexEnd => yoga::Align::FlexEnd,
            AlignSelf::Stretch => yoga::Align::Stretch,
            AlignSelf::Baseline => yoga::Align::Baseline,
        };
    }
    if let Some(align) = node.align_content {
        style.align_content = match align {
            AlignContent::FlexStart => yoga::Align::FlexStart,
            AlignContent::Center => yoga::Align::Center,
            AlignContent::FlexEnd => yoga::Align::FlexEnd,
            AlignContent::SpaceBetween => yoga::Align::SpaceBetween,
            AlignContent::SpaceAround => yoga::Align::SpaceAround,
            AlignContent::SpaceEvenly => yoga::Align::SpaceEvenly,
            AlignContent::Stretch => yoga::Align::Stretch,
        };
    }
    if let Some(justify) = node.justify_content {
        style.justify_content = match justify {
            JustifyContent::FlexStart => yoga::Justify::FlexStart,
            JustifyContent::Center => yoga::Justify::Center,
            JustifyContent::FlexEnd => yoga::Justify::FlexEnd,
            JustifyContent::SpaceBetween => yoga::Justify::SpaceBetween,
            JustifyContent::SpaceAround => yoga::Justify::SpaceAround,
            JustifyContent::SpaceEvenly => yoga::Justify::SpaceEvenly,
        };
    }

    if let Some(width) = node.width {
        style.dimensions[0] = length(width);
    }
    if let Some(height) = node.height {
        style.dimensions[1] = length(height);
    }
    if let Some(value) = node.min_width {
        style.min_dimensions[0] = limit(value);
    }
    if let Some(value) = node.min_height {
        style.min_dimensions[1] = limit(value);
    }
    if let Some(value) = node.max_width {
        style.max_dimensions[0] = limit(value);
    }
    if let Some(value) = node.max_height {
        style.max_dimensions[1] = limit(value);
    }

    if let Some(display) = node.display {
        style.display = match display {
            Display::Flex => yoga::Display::Flex,
            Display::None => yoga::Display::None,
        };
    }

    let border = if node.border_style.is_some() {
        1.0
    } else {
        0.0
    };
    let edge =
        |shown: Option<bool>| Length::points(if shown == Some(false) { 0.0 } else { border });
    style.border[Edge::Top as usize] = edge(node.border_shown.top);
    style.border[Edge::Bottom as usize] = edge(node.border_shown.bottom);
    style.border[Edge::Left as usize] = edge(node.border_shown.left);
    style.border[Edge::Right as usize] = edge(node.border_shown.right);

    let gap = |gaps: &mut [Length; 3], gutter: Gutter, value: Option<f32>| {
        if let Some(value) = value {
            gaps[gutter as usize] = Length::points(value);
        }
    };
    gap(&mut style.gap, Gutter::All, node.gap);
    gap(&mut style.gap, Gutter::Column, node.column_gap);
    gap(&mut style.gap, Gutter::Row, node.row_gap);
    style
}

/// The layout style of a text: `flexGrow: 0, flexShrink: 1, flexDirection: 'row'`.
fn text_style() -> yoga::Style {
    yoga::Style {
        flex_grow: 0.0,
        flex_shrink: 1.0,
        flex_direction: yoga::FlexDirection::Row,
        ..yoga::Style::default()
    }
}

/// The text's own styling, with the background it inherits when it sets none.
fn resolve_style(node: &TextNode, inherited_background: Option<&str>) -> TextStyle {
    TextStyle {
        color: node.color.clone(),
        background: node
            .background_color
            .clone()
            .or_else(|| inherited_background.map(str::to_string)),
        dim: node.dim_color,
        bold: node.bold,
        italic: node.italic,
        underline: node.underline,
        strikethrough: node.strikethrough,
        inverse: node.inverse,
    }
}

/// `squashTextNodes`: the strings and styled nested texts of a text, joined and sanitized.
fn squash(node: &TextNode, inherited_background: Option<&str>) -> String {
    let mut text = String::new();
    for child in &node.children {
        match child {
            TextChild::Str(value) => text.push_str(value),
            TextChild::Text(nested) => {
                // A nested `<Text>` without children renders nothing.
                if nested.children.is_empty() {
                    continue;
                }
                let inner = squash(nested, inherited_background);
                if !inner.is_empty() {
                    text.push_str(&resolve_style(nested, inherited_background).apply(&inner));
                }
            }
        }
    }
    sanitize_ansi(&text)
}

struct Builder {
    tree: Tree,
    texts: Vec<Option<(String, TextWrap)>>,
    /// The layout node of the `<Static>` Ink keeps: the last one completed.
    last_static: Option<usize>,
    /// The layout nodes of every `<Static>`.
    statics: Vec<usize>,
    /// Whether some `<Static>` has items: Ink then commits again to remove them, and lays
    /// the tree out a second time.
    static_items: bool,
}

/// The layout style of a `<Static>`: Yoga's defaults with `position: absolute` and
/// `flexDirection: column` (it is a bare `ink-box`, without `<Box>`'s defaults).
fn static_style() -> yoga::Style {
    yoga::Style {
        position_type: yoga::PositionType::Absolute,
        flex_direction: yoga::FlexDirection::Column,
        ..yoga::Style::default()
    }
}

impl Builder {
    fn add(&mut self, style: yoga::Style, text: Option<(String, TextWrap)>) -> usize {
        let index = self.tree.add(style, text.is_some());
        self.texts.push(text);
        index
    }

    /// Adds an element and its children under `parent`; nothing for a childless text.
    fn element<'a>(
        &mut self,
        element: &'a Element,
        parent: usize,
        background: Option<&str>,
    ) -> Option<DomNode<'a>> {
        match element {
            Element::Box(node) => {
                let yoga = self.add(box_style(node), None);
                self.tree.append(parent, yoga);
                let background = match node.background_color.as_deref() {
                    Some(color) if !color.is_empty() => Some(color),
                    _ => background,
                };
                let children = node
                    .children
                    .iter()
                    .filter_map(|child| self.element(child, yoga, background))
                    .collect();
                Some(DomNode {
                    kind: Kind::Box { node },
                    yoga,
                    children,
                })
            }
            Element::Static(node) => Some(self.static_node(node, parent, background)),
            Element::Text(node) => {
                if node.children.is_empty() {
                    return None;
                }
                let text = squash(node, background);
                let yoga = self.add(text_style(), Some((text.clone(), node.wrap)));
                self.tree.append(parent, yoga);
                Some(DomNode {
                    kind: Kind::Text {
                        text,
                        wrap: node.wrap,
                        style: resolve_style(node, background),
                    },
                    yoga,
                    children: Vec::new(),
                })
            }
        }
    }
}

impl Builder {
    fn static_node<'a>(
        &mut self,
        node: &'a StaticNode,
        parent: usize,
        background: Option<&str>,
    ) -> DomNode<'a> {
        let yoga = self.add(static_style(), None);
        self.tree.append(parent, yoga);
        let children = node
            .children
            .iter()
            .filter_map(|child| self.element(child, yoga, background))
            .collect();
        self.statics.push(yoga);
        self.static_items |= !node.children.is_empty();
        self.last_static = Some(yoga);
        DomNode {
            kind: Kind::Static,
            yoga,
            children,
        }
    }
}

/// An element laid out under Ink's root node for a terminal `columns` wide.
struct Laid<'a> {
    tree: Tree,
    root: DomNode<'a>,
    /// The layout node of the `<Static>` whose content is the static output.
    static_node: Option<usize>,
}

/// Which layout of the tree to compute.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pass {
    /// The tree as given.
    Full,
    /// The tree as Ink lays it out again once the `<Static>` items are written and removed.
    AfterStatic,
}

fn lay_out(element: &Element, columns: usize, pass: Pass) -> Laid<'_> {
    let mut builder = Builder {
        tree: Tree::new(),
        texts: Vec::new(),
        last_static: None,
        statics: Vec::new(),
        static_items: false,
    };
    let mut root_style = yoga::Style::default();
    root_style.dimensions[0] = Length::points(columns as f32);
    let root = builder.add(root_style, None);
    let child = builder.element(element, root, None);
    let mut measure = TextMeasure {
        texts: std::mem::take(&mut builder.texts),
    };
    let static_node = builder.last_static;
    let mut tree = builder.tree;
    tree.calculate_layout(&mut measure, root, f32::NAN, f32::NAN);
    // Even items that draw nothing (a childless text) make Ink commit and lay out again.
    if pass == Pass::AfterStatic && builder.static_items {
        for &node in &builder.statics {
            tree.remove_children(node);
        }
        tree.calculate_layout(&mut measure, root, f32::NAN, f32::NAN);
    }
    Laid {
        tree,
        root: DomNode {
            kind: Kind::Root,
            yoga: root,
            children: child.into_iter().collect(),
        },
        static_node,
    }
}

/// The boxes of `node` and its children; without the children of a `<Static>` when
/// `skip_static_items` is set (they are gone from the live layout).
fn layout_box(tree: &Tree, node: &DomNode<'_>, skip_static_items: bool) -> LayoutBox {
    let layout = &tree.nodes[node.yoga].layout;
    let children = if skip_static_items && matches!(node.kind, Kind::Static) {
        Vec::new()
    } else {
        node.children
            .iter()
            .map(|child| layout_box(tree, child, skip_static_items))
            .collect()
    };
    LayoutBox {
        left: layout.position[PhysicalEdge::Left as usize],
        top: layout.position[PhysicalEdge::Top as usize],
        width: layout.dimensions[0],
        height: layout.dimensions[1],
        children,
    }
}

/// Lays out `element` as Ink does for a terminal `columns` wide, and returns the box of
/// Ink's root node: `columns` wide, as tall as the content, with the element's box as its
/// only child (or no child when the element is a text without children).
pub fn layout(element: &Element, columns: usize) -> LayoutBox {
    let laid = lay_out(element, columns, Pass::Full);
    layout_box(&laid.tree, &laid.root, false)
}

/// The output of one render, split as Ink's renderer splits it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Frame {
    /// The rows of the `<Static>` content, written once above the live rows. Empty when
    /// the tree has no `<Static>` or its content has no height.
    pub static_lines: Vec<Line>,
    /// The live rows: one line per row of the root node, each without its trailing
    /// unstyled whitespace. Empty when the content has no height.
    pub lines: Vec<Line>,
}

/// Lays out `element` as [`layout`] does, then as Ink lays it out again once the items of
/// every `<Static>` are written and removed: the layout behind the live rows of
/// [`render_frame`], and what Ink's `measureElement` reports after that commit. The same as
/// [`layout`] for a tree without a `<Static>`; the `<Static>` boxes have no children here.
pub fn live_layout(element: &Element, columns: usize) -> LayoutBox {
    let laid = lay_out(element, columns, Pass::AfterStatic);
    layout_box(&laid.tree, &laid.root, true)
}

/// Draws `element` as Ink's `renderToString(element, {columns})` does, and returns the rows
/// a terminal shows for that output: the `<Static>` rows first, then one line per row of
/// the root node, each without its trailing unstyled whitespace. Nothing when the content
/// has no height. When there are static rows and the live output prints as an empty string
/// (a single blank row), only the static rows are returned, as `renderToString` drops it.
pub fn render(element: &Element, columns: usize) -> Vec<Line> {
    let parts = render_parts(element, columns);
    let mut lines = parts.static_lines;
    if lines.is_empty() || !parts.live_text.is_empty() {
        lines.extend(parts.live_lines);
    }
    lines
}

/// Draws `element` like [`render`], keeping the `<Static>` rows apart from the live rows,
/// as Ink's renderer returns them (`staticOutput` and `output`).
pub fn render_frame(element: &Element, columns: usize) -> Frame {
    let parts = render_parts(element, columns);
    Frame {
        static_lines: parts.static_lines,
        lines: parts.live_lines,
    }
}

/// The rows of an escape string that holds `rows` rows.
fn lines_of(text: &str, rows: usize) -> Vec<Line> {
    let mut lines = ansi_to_lines(text);
    // A string a wrap left unterminated can swallow line breaks; the rows stay.
    if lines.len() < rows {
        lines.resize(rows, Line::new());
    }
    lines
}

/// Both outputs as escape strings and as lines.
struct Parts {
    static_text: String,
    static_lines: Vec<Line>,
    live_text: String,
    live_lines: Vec<Line>,
}

/// The static output comes from the tree as given. Ink then removes the `<Static>` items
/// and lays the tree out again, reusing Yoga's caches for what the removal did not dirty;
/// the live output it leaves on screen (and `renderToString` returns) comes from that second
/// layout, which can differ from a fresh layout by a rounded cell or more.
fn render_parts(element: &Element, columns: usize) -> Parts {
    let full = lay_out(element, columns, Pass::Full);
    let (static_text, static_rows) = full
        .static_node
        .and_then(|node| draw_node(&full, node, false))
        .unwrap_or_default();
    let live = if full.static_node.is_some() {
        lay_out(element, columns, Pass::AfterStatic)
    } else {
        full
    };
    let (live_text, live_rows) = draw_node(&live, live.root.yoga, true).unwrap_or_default();
    Parts {
        // Ink keeps the static output only when it prints something.
        static_lines: if static_text.is_empty() {
            Vec::new()
        } else {
            lines_of(&static_text, static_rows)
        },
        static_text,
        live_lines: if live_rows == 0 {
            Vec::new()
        } else {
            lines_of(&live_text, live_rows)
        },
        live_text,
    }
}

/// `renderToString`'s escape string: the static output, a line feed, then the live output;
/// either alone when the other is empty.
pub(crate) fn render_ansi(element: &Element, columns: usize) -> String {
    let parts = render_parts(element, columns);
    match (parts.static_text.is_empty(), parts.live_text.is_empty()) {
        (false, false) => format!("{}\n{}", parts.static_text, parts.live_text),
        (false, true) => parts.static_text,
        _ => parts.live_text,
    }
}

/// Draws the subtree of layout node `yoga` into an `Output` of that node's size, as the
/// renderer does for the root (skipping `<Static>` content) and for the static node.
/// Returns the escape string and its row count, or `None` when the node has no height.
fn draw_node(laid: &Laid<'_>, yoga: usize, skip_static: bool) -> Option<(String, usize)> {
    let node = find(&laid.root, yoga)?;
    let layout = &laid.tree.nodes[yoga].layout;
    let (width, height) = (
        f64::from(layout.dimensions[0]),
        f64::from(layout.dimensions[1]),
    );
    if height.is_nan() || height <= 0.0 {
        return None;
    }
    let mut output = Output::new(width, height);
    draw(&laid.tree, node, &mut output, 0.0, 0.0, skip_static);
    Some((output.get(), height.ceil() as usize))
}

/// The drawn node whose layout node is `yoga`.
fn find<'n, 'a>(node: &'n DomNode<'a>, yoga: usize) -> Option<&'n DomNode<'a>> {
    if node.yoga == yoga {
        return Some(node);
    }
    node.children.iter().find_map(|child| find(child, yoga))
}

fn border_width(node: &BoxNode, shown: Option<bool>) -> f64 {
    if node.border_style.is_some() && shown != Some(false) {
        1.0
    } else {
        0.0
    }
}

/// `renderNodeToOutput`.
fn draw(
    tree: &Tree,
    node: &DomNode<'_>,
    output: &mut Output,
    offset_x: f64,
    offset_y: f64,
    skip_static: bool,
) {
    if skip_static && matches!(node.kind, Kind::Static) {
        return;
    }
    let yoga = &tree.nodes[node.yoga];
    if yoga.style.display == yoga::Display::None {
        return;
    }
    let layout = &yoga.layout;
    let x = offset_x + f64::from(layout.position[PhysicalEdge::Left as usize]);
    let y = offset_y + f64::from(layout.position[PhysicalEdge::Top as usize]);

    match &node.kind {
        Kind::Text { text, wrap, style } => {
            if text.is_empty() {
                return;
            }
            let mut text = text.clone();
            let max_width = f64::from(layout.dimensions[0])
                - f64::from(layout.padding[PhysicalEdge::Left as usize])
                - f64::from(layout.padding[PhysicalEdge::Right as usize])
                - f64::from(layout.border[PhysicalEdge::Left as usize])
                - f64::from(layout.border[PhysicalEdge::Right as usize]);
            if ansi::widest_line(&text) as f64 > max_width {
                let columns = if max_width > 0.0 {
                    max_width as usize
                } else {
                    0
                };
                text = wrap_text(&text, columns, *wrap);
            }
            output.write(x, y, text, Some(style.clone()));
        }
        Kind::Box { node: element } => {
            draw_background(element, layout, x, y, output);
            draw_border(element, layout, x, y, output);
            let hidden = |axis: Option<Overflow>| {
                axis.or(element.overflow) == Some(Overflow::Hidden)
                    || element.overflow == Some(Overflow::Hidden)
            };
            let clip_x = hidden(element.overflow_x);
            let clip_y = hidden(element.overflow_y);
            let clipped = clip_x || clip_y;
            if clipped {
                let border = |edge: PhysicalEdge| f64::from(layout.border[edge as usize]);
                let width = f64::from(layout.dimensions[0]);
                let height = f64::from(layout.dimensions[1]);
                output.clip(Clip {
                    x1: clip_x.then(|| x + border(PhysicalEdge::Left)),
                    x2: clip_x.then(|| x + width - border(PhysicalEdge::Right)),
                    y1: clip_y.then(|| y + border(PhysicalEdge::Top)),
                    y2: clip_y.then(|| y + height - border(PhysicalEdge::Bottom)),
                });
            }
            for child in &node.children {
                draw(tree, child, output, x, y, skip_static);
            }
            if clipped {
                output.unclip();
            }
        }
        Kind::Root | Kind::Static => {
            for child in &node.children {
                draw(tree, child, output, x, y, skip_static);
            }
        }
    }
}

/// `renderBackground`.
fn draw_background(
    node: &BoxNode,
    layout: &yoga::LayoutResults,
    x: f64,
    y: f64,
    output: &mut Output,
) {
    let Some(color) = node
        .background_color
        .as_deref()
        .filter(|color| !color.is_empty())
    else {
        return;
    };
    let left = border_width(node, node.border_shown.left);
    let right = border_width(node, node.border_shown.right);
    let top = border_width(node, node.border_shown.top);
    let bottom = border_width(node, node.border_shown.bottom);
    let content_width = f64::from(layout.dimensions[0]) - left - right;
    let content_height = f64::from(layout.dimensions[1]) - top - bottom;
    if !(content_width > 0.0 && content_height > 0.0) {
        return;
    }
    let line = colorize(
        &" ".repeat(content_width as usize),
        Some(color),
        Layer::Background,
    );
    let mut row = 0.0;
    while row < content_height {
        output.write(x + left, y + top + row, line.clone(), None);
        row += 1.0;
    }
}

/// `stylePiece` in `renderBorder`.
fn style_piece(segment: &str, fg: Option<&str>, bg: Option<&str>, dim: Option<bool>) -> String {
    let styled = colorize(segment, fg, Layer::Foreground);
    let styled = colorize(&styled, bg, Layer::Background);
    if dim == Some(true) {
        Sgr::dim().apply(&styled)
    } else {
        styled
    }
}

/// `renderBorder`.
fn draw_border(node: &BoxNode, layout: &yoga::LayoutResults, x: f64, y: f64, output: &mut Output) {
    let Some(border_style) = &node.border_style else {
        return;
    };
    let chars = border_style.chars();
    let width = f64::from(layout.dimensions[0]);
    let height = f64::from(layout.dimensions[1]);
    let colors = &node.border_color;
    let backgrounds = &node.border_background_color;
    let dims = &node.border_dim_color;
    let pick = |edge: &Option<String>, all: &Option<String>| edge.clone().or_else(|| all.clone());

    let show_top = node.border_shown.top != Some(false);
    let show_bottom = node.border_shown.bottom != Some(false);
    let show_left = node.border_shown.left != Some(false);
    let show_right = node.border_shown.right != Some(false);
    let content_width =
        width - if show_left { 1.0 } else { 0.0 } - if show_right { 1.0 } else { 0.0 };
    let repeat =
        |piece: &str, count: f64| piece.repeat(if count > 0.0 { count as usize } else { 0 });

    let horizontal = |shown: bool, start: &str, middle: &str, end: &str| -> String {
        if !shown {
            return String::new();
        }
        let mut line = String::new();
        if show_left {
            line.push_str(start);
        }
        line.push_str(&repeat(middle, content_width));
        if show_right {
            line.push_str(end);
        }
        line
    };

    let top = horizontal(show_top, &chars.top_left, &chars.top, &chars.top_right);
    let top = if top.is_empty() {
        top
    } else {
        style_piece(
            &top,
            pick(&colors.top, &colors.all).as_deref(),
            pick(&backgrounds.top, &backgrounds.all).as_deref(),
            dims.top.or(dims.all),
        )
    };

    let mut vertical_height = height;
    if show_top {
        vertical_height -= 1.0;
    }
    if show_bottom {
        vertical_height -= 1.0;
    }
    let vertical = |shown: bool, piece: &str, color: Option<String>, bg: Option<String>, dim| {
        if !shown {
            return String::new();
        }
        let one = style_piece(piece, color.as_deref(), bg.as_deref(), dim);
        repeat(&format!("{one}\n"), vertical_height)
    };
    let left = vertical(
        show_left,
        &chars.left,
        pick(&colors.left, &colors.all),
        pick(&backgrounds.left, &backgrounds.all),
        dims.left.or(dims.all),
    );
    let right = vertical(
        show_right,
        &chars.right,
        pick(&colors.right, &colors.all),
        pick(&backgrounds.right, &backgrounds.all),
        dims.right.or(dims.all),
    );

    let bottom = horizontal(
        show_bottom,
        &chars.bottom_left,
        &chars.bottom,
        &chars.bottom_right,
    );
    let bottom = if bottom.is_empty() {
        bottom
    } else {
        style_piece(
            &bottom,
            pick(&colors.bottom, &colors.all).as_deref(),
            pick(&backgrounds.bottom, &backgrounds.all).as_deref(),
            dims.bottom.or(dims.all),
        )
    };

    let offset_y = if show_top { 1.0 } else { 0.0 };
    output.write(x, y, top, None);
    output.write(x, y + offset_y, left, None);
    output.write(x + width - 1.0, y + offset_y, right, None);
    output.write(x, y + height - 1.0, bottom, None);
}
