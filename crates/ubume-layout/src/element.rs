//! The element tree: Ink's `<Box>` and `<Text>` with their props as builder methods, named
//! as the props are, in snake case, so a JSX tree translates one prop at a time.
//!
//! A prop left unset is a prop not passed. Ink treats `prop={undefined}` differently for a
//! few props (a margin, padding or gap of `undefined` is set to 0; `display={undefined}`
//! hides the box); translate those by passing the value Ink ends up with.

/// A number accepted by the numeric props, converted as JavaScript numbers are when they
/// reach the layout engine (rounded to the nearest `f32`).
pub trait Number {
    /// The value as the layout engine stores it.
    fn to_f32(self) -> f32;
}

macro_rules! number {
    ($($t:ty),*) => {$(
        impl Number for $t {
            fn to_f32(self) -> f32 {
                self as f32
            }
        }
    )*};
}

number!(i8, i16, i32, i64, u8, u16, u32, u64, usize, isize, f32, f64);

/// A width, height or flex basis: Ink's number, percentage string or `auto`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Dimension {
    /// Sized by the content and the flex rules (`undefined` or `"auto"` in Ink).
    Auto,
    /// A number of cells.
    Points(f32),
    /// A percentage of the parent's size. Ink passes `Number.parseInt` of the string, so
    /// `"33.3%"` is 33; use [`Dimension::parse`] to read a string the same way.
    Percent(f32),
}

impl Dimension {
    /// A number of cells.
    pub fn points(value: impl Number) -> Dimension {
        Dimension::Points(value.to_f32())
    }

    /// A percentage of the parent's size.
    pub fn percent(value: impl Number) -> Dimension {
        Dimension::Percent(value.to_f32())
    }

    /// Reads a string prop the way Ink does: `"auto"` is automatic and anything else is a
    /// percentage of `Number.parseInt(text, 10)` (NaN, which leaves the size undefined, when
    /// there are no digits).
    pub fn parse(text: &str) -> Dimension {
        if text == "auto" {
            return Dimension::Auto;
        }
        Dimension::Percent(parse_int(text))
    }
}

/// `Number.parseInt(text, 10)`, NaN when there are no digits.
fn parse_int(text: &str) -> f32 {
    let text = ubume_text::js::trim_start(text);
    let (negative, rest) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return f32::NAN;
    }
    let value: f64 = digits.parse().unwrap_or(f64::INFINITY);
    (if negative { -value } else { value }) as f32
}

macro_rules! number_dimension {
    ($($t:ty),*) => {$(
        impl From<$t> for Dimension {
            fn from(value: $t) -> Dimension {
                Dimension::Points(value as f32)
            }
        }
    )*};
}

number_dimension!(i8, i16, i32, i64, u8, u16, u32, u64, usize, isize, f32, f64);

impl From<&str> for Dimension {
    fn from(text: &str) -> Dimension {
        Dimension::parse(text)
    }
}

/// `flexDirection`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlexDirection {
    /// Left to right (Ink's default for a box).
    Row,
    /// Right to left.
    RowReverse,
    /// Top to bottom.
    Column,
    /// Bottom to top.
    ColumnReverse,
}

/// `flexWrap`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlexWrap {
    /// One line (Ink's default).
    NoWrap,
    /// Items that do not fit start a new line after the last.
    Wrap,
    /// Items that do not fit start a new line before the last.
    WrapReverse,
}

/// `justifyContent`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JustifyContent {
    /// Packed at the start (the default).
    FlexStart,
    /// Centred.
    Center,
    /// Packed at the end.
    FlexEnd,
    /// Free space between items only.
    SpaceBetween,
    /// Half a share of free space at each end, one between items.
    SpaceAround,
    /// Equal free space at the ends and between items.
    SpaceEvenly,
}

/// `alignItems`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlignItems {
    /// Fill the cross axis (the default).
    Stretch,
    /// At the start of the cross axis.
    FlexStart,
    /// Centred on the cross axis.
    Center,
    /// At the end of the cross axis.
    FlexEnd,
    /// Aligned on the first line of text.
    Baseline,
}

/// `alignSelf`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlignSelf {
    /// As the parent's `alignItems` says (the default).
    Auto,
    /// At the start of the cross axis.
    FlexStart,
    /// Centred on the cross axis.
    Center,
    /// At the end of the cross axis.
    FlexEnd,
    /// Fill the cross axis.
    Stretch,
    /// Aligned on the first line of text.
    Baseline,
}

/// `alignContent`, which places the lines of a wrapping box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlignContent {
    /// Lines packed at the start (the default).
    FlexStart,
    /// Lines centred.
    Center,
    /// Lines packed at the end.
    FlexEnd,
    /// Free space between lines only.
    SpaceBetween,
    /// Half a share of free space at each end, one between lines.
    SpaceAround,
    /// Equal free space at the ends and between lines.
    SpaceEvenly,
    /// Lines grown to fill the box.
    Stretch,
}

/// `display`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Display {
    /// Laid out and drawn (the default).
    Flex,
    /// Takes no space and draws nothing, children included.
    None,
}

/// `overflow`, `overflowX` and `overflowY`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Overflow {
    /// Content may draw outside the box (the default).
    Visible,
    /// Content is cut at the inside of the border.
    Hidden,
}

/// `<Text wrap>`: how text wider than its box is fitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextWrap {
    /// Word wrap, breaking words longer than a row (Ink's default).
    #[default]
    Wrap,
    /// Fill rows and break anywhere.
    Hard,
    /// Cut the end and add an ellipsis (`"truncate"`).
    Truncate,
    /// Cut the start and put an ellipsis first.
    TruncateStart,
    /// Cut the middle and put an ellipsis there.
    TruncateMiddle,
    /// Cut the end and add an ellipsis (`"truncate-end"`).
    TruncateEnd,
}

/// The characters of a custom border (`borderStyle` given as an object).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoxChars {
    /// The top-left corner.
    pub top_left: String,
    /// The top edge, repeated across the width.
    pub top: String,
    /// The top-right corner.
    pub top_right: String,
    /// The right edge, repeated down the height.
    pub right: String,
    /// The bottom-right corner.
    pub bottom_right: String,
    /// The bottom edge, repeated across the width.
    pub bottom: String,
    /// The bottom-left corner.
    pub bottom_left: String,
    /// The left edge, repeated down the height.
    pub left: String,
}

/// `borderStyle`: the cli-boxes styles Ink names, or custom characters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BorderStyle {
    /// `┌─┐`.
    Single,
    /// `╔═╗`.
    Double,
    /// `╭─╮`.
    Round,
    /// `┏━┓`.
    Bold,
    /// `╓─╖`: single horizontal, double vertical lines.
    SingleDouble,
    /// `╒═╕`: double horizontal, single vertical lines.
    DoubleSingle,
    /// `+-+`.
    Classic,
    /// Arrows pointing inwards.
    Arrow,
    /// Characters of your own.
    Custom(BoxChars),
}

impl BorderStyle {
    /// The characters this style draws with (cli-boxes 4.0.1).
    pub fn chars(&self) -> BoxChars {
        let make = |chars: [&str; 8]| BoxChars {
            top_left: chars[0].to_string(),
            top: chars[1].to_string(),
            top_right: chars[2].to_string(),
            right: chars[3].to_string(),
            bottom_right: chars[4].to_string(),
            bottom: chars[5].to_string(),
            bottom_left: chars[6].to_string(),
            left: chars[7].to_string(),
        };
        match self {
            BorderStyle::Single => make(["┌", "─", "┐", "│", "┘", "─", "└", "│"]),
            BorderStyle::Double => make(["╔", "═", "╗", "║", "╝", "═", "╚", "║"]),
            BorderStyle::Round => make(["╭", "─", "╮", "│", "╯", "─", "╰", "│"]),
            BorderStyle::Bold => make(["┏", "━", "┓", "┃", "┛", "━", "┗", "┃"]),
            BorderStyle::SingleDouble => make(["╓", "─", "╖", "║", "╜", "─", "╙", "║"]),
            BorderStyle::DoubleSingle => make(["╒", "═", "╕", "│", "╛", "═", "╘", "│"]),
            BorderStyle::Classic => make(["+", "-", "+", "|", "+", "-", "+", "|"]),
            BorderStyle::Arrow => make(["↘", "↓", "↙", "←", "↖", "↑", "↗", "→"]),
            BorderStyle::Custom(chars) => chars.clone(),
        }
    }
}

/// Per-edge values with Ink's fallback to the value for all edges.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct EdgeProps<T> {
    pub(crate) all: Option<T>,
    pub(crate) top: Option<T>,
    pub(crate) bottom: Option<T>,
    pub(crate) left: Option<T>,
    pub(crate) right: Option<T>,
}

/// A `<Box>`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BoxNode {
    pub(crate) flex_direction: Option<FlexDirection>,
    pub(crate) flex_wrap: Option<FlexWrap>,
    pub(crate) flex_grow: Option<f32>,
    pub(crate) flex_shrink: Option<f32>,
    pub(crate) flex_basis: Option<Dimension>,
    pub(crate) width: Option<Dimension>,
    pub(crate) height: Option<Dimension>,
    pub(crate) min_width: Option<Dimension>,
    pub(crate) min_height: Option<Dimension>,
    pub(crate) max_width: Option<Dimension>,
    pub(crate) max_height: Option<Dimension>,
    pub(crate) padding: Option<f32>,
    pub(crate) padding_x: Option<f32>,
    pub(crate) padding_y: Option<f32>,
    pub(crate) padding_top: Option<f32>,
    pub(crate) padding_bottom: Option<f32>,
    pub(crate) padding_left: Option<f32>,
    pub(crate) padding_right: Option<f32>,
    pub(crate) margin: Option<f32>,
    pub(crate) margin_x: Option<f32>,
    pub(crate) margin_y: Option<f32>,
    pub(crate) margin_top: Option<f32>,
    pub(crate) margin_bottom: Option<f32>,
    pub(crate) margin_left: Option<f32>,
    pub(crate) margin_right: Option<f32>,
    pub(crate) gap: Option<f32>,
    pub(crate) column_gap: Option<f32>,
    pub(crate) row_gap: Option<f32>,
    pub(crate) align_items: Option<AlignItems>,
    pub(crate) align_self: Option<AlignSelf>,
    pub(crate) align_content: Option<AlignContent>,
    pub(crate) justify_content: Option<JustifyContent>,
    pub(crate) display: Option<Display>,
    pub(crate) overflow: Option<Overflow>,
    pub(crate) overflow_x: Option<Overflow>,
    pub(crate) overflow_y: Option<Overflow>,
    pub(crate) border_style: Option<BorderStyle>,
    pub(crate) border_shown: EdgeProps<bool>,
    pub(crate) border_color: EdgeProps<String>,
    pub(crate) border_background_color: EdgeProps<String>,
    pub(crate) border_dim_color: EdgeProps<bool>,
    pub(crate) background_color: Option<String>,
    pub(crate) children: Vec<Element>,
}

macro_rules! setters {
    ($($(#[$doc:meta])* $name:ident: $field:ident),* $(,)?) => {$(
        $(#[$doc])*
        pub fn $name(mut self, value: impl Number) -> Self {
            self.$field = Some(value.to_f32());
            self
        }
    )*};
}

macro_rules! dimension_setters {
    ($($(#[$doc:meta])* $name:ident),* $(,)?) => {$(
        $(#[$doc])*
        pub fn $name(mut self, value: impl Into<Dimension>) -> Self {
            self.$name = Some(value.into());
            self
        }
    )*};
}

impl BoxNode {
    /// An empty box with Ink's defaults (row direction, no wrapping, shrink 1).
    pub fn new() -> BoxNode {
        BoxNode::default()
    }

    /// `flexDirection`.
    pub fn flex_direction(mut self, value: FlexDirection) -> Self {
        self.flex_direction = Some(value);
        self
    }

    /// `flexWrap`.
    pub fn flex_wrap(mut self, value: FlexWrap) -> Self {
        self.flex_wrap = Some(value);
        self
    }

    setters! {
        /// `flexGrow`.
        flex_grow: flex_grow,
        /// `flexShrink`.
        flex_shrink: flex_shrink,
        /// `padding`: all four edges.
        padding: padding,
        /// `paddingX`: left and right.
        padding_x: padding_x,
        /// `paddingY`: top and bottom.
        padding_y: padding_y,
        /// `paddingTop`.
        padding_top: padding_top,
        /// `paddingBottom`.
        padding_bottom: padding_bottom,
        /// `paddingLeft`.
        padding_left: padding_left,
        /// `paddingRight`.
        padding_right: padding_right,
        /// `margin`: all four edges.
        margin: margin,
        /// `marginX`: left and right.
        margin_x: margin_x,
        /// `marginY`: top and bottom.
        margin_y: margin_y,
        /// `marginTop`.
        margin_top: margin_top,
        /// `marginBottom`.
        margin_bottom: margin_bottom,
        /// `marginLeft`.
        margin_left: margin_left,
        /// `marginRight`.
        margin_right: margin_right,
        /// `gap`: between items and between lines.
        gap: gap,
        /// `columnGap`: between items of a row.
        column_gap: column_gap,
        /// `rowGap`: between items of a column.
        row_gap: row_gap,
    }

    dimension_setters! {
        /// `flexBasis`.
        flex_basis,
        /// `width`.
        width,
        /// `height`.
        height,
        /// `minWidth`. A percentage or a number; `Auto` leaves it unset.
        min_width,
        /// `minHeight`. A percentage or a number; `Auto` leaves it unset.
        min_height,
        /// `maxWidth`. A percentage or a number; `Auto` leaves it unset.
        max_width,
        /// `maxHeight`. A percentage or a number; `Auto` leaves it unset.
        max_height,
    }

    /// `alignItems`.
    pub fn align_items(mut self, value: AlignItems) -> Self {
        self.align_items = Some(value);
        self
    }

    /// `alignSelf`.
    pub fn align_self(mut self, value: AlignSelf) -> Self {
        self.align_self = Some(value);
        self
    }

    /// `alignContent`.
    pub fn align_content(mut self, value: AlignContent) -> Self {
        self.align_content = Some(value);
        self
    }

    /// `justifyContent`.
    pub fn justify_content(mut self, value: JustifyContent) -> Self {
        self.justify_content = Some(value);
        self
    }

    /// `display`.
    pub fn display(mut self, value: Display) -> Self {
        self.display = Some(value);
        self
    }

    /// `overflow`: both axes.
    pub fn overflow(mut self, value: Overflow) -> Self {
        self.overflow = Some(value);
        self
    }

    /// `overflowX`.
    pub fn overflow_x(mut self, value: Overflow) -> Self {
        self.overflow_x = Some(value);
        self
    }

    /// `overflowY`.
    pub fn overflow_y(mut self, value: Overflow) -> Self {
        self.overflow_y = Some(value);
        self
    }

    /// `borderStyle`.
    pub fn border_style(mut self, value: BorderStyle) -> Self {
        self.border_style = Some(value);
        self
    }

    /// `borderTop`: whether the top edge is drawn (it is by default).
    pub fn border_top(mut self, shown: bool) -> Self {
        self.border_shown.top = Some(shown);
        self
    }

    /// `borderBottom`.
    pub fn border_bottom(mut self, shown: bool) -> Self {
        self.border_shown.bottom = Some(shown);
        self
    }

    /// `borderLeft`.
    pub fn border_left(mut self, shown: bool) -> Self {
        self.border_shown.left = Some(shown);
        self
    }

    /// `borderRight`.
    pub fn border_right(mut self, shown: bool) -> Self {
        self.border_shown.right = Some(shown);
        self
    }

    /// `borderColor`.
    pub fn border_color(mut self, color: impl Into<String>) -> Self {
        self.border_color.all = Some(color.into());
        self
    }

    /// `borderTopColor`.
    pub fn border_top_color(mut self, color: impl Into<String>) -> Self {
        self.border_color.top = Some(color.into());
        self
    }

    /// `borderBottomColor`.
    pub fn border_bottom_color(mut self, color: impl Into<String>) -> Self {
        self.border_color.bottom = Some(color.into());
        self
    }

    /// `borderLeftColor`.
    pub fn border_left_color(mut self, color: impl Into<String>) -> Self {
        self.border_color.left = Some(color.into());
        self
    }

    /// `borderRightColor`.
    pub fn border_right_color(mut self, color: impl Into<String>) -> Self {
        self.border_color.right = Some(color.into());
        self
    }

    /// `borderBackgroundColor`.
    pub fn border_background_color(mut self, color: impl Into<String>) -> Self {
        self.border_background_color.all = Some(color.into());
        self
    }

    /// `borderTopBackgroundColor`.
    pub fn border_top_background_color(mut self, color: impl Into<String>) -> Self {
        self.border_background_color.top = Some(color.into());
        self
    }

    /// `borderBottomBackgroundColor`.
    pub fn border_bottom_background_color(mut self, color: impl Into<String>) -> Self {
        self.border_background_color.bottom = Some(color.into());
        self
    }

    /// `borderLeftBackgroundColor`.
    pub fn border_left_background_color(mut self, color: impl Into<String>) -> Self {
        self.border_background_color.left = Some(color.into());
        self
    }

    /// `borderRightBackgroundColor`.
    pub fn border_right_background_color(mut self, color: impl Into<String>) -> Self {
        self.border_background_color.right = Some(color.into());
        self
    }

    /// `borderDimColor`.
    pub fn border_dim_color(mut self, dim: bool) -> Self {
        self.border_dim_color.all = Some(dim);
        self
    }

    /// `borderTopDimColor`.
    pub fn border_top_dim_color(mut self, dim: bool) -> Self {
        self.border_dim_color.top = Some(dim);
        self
    }

    /// `borderBottomDimColor`.
    pub fn border_bottom_dim_color(mut self, dim: bool) -> Self {
        self.border_dim_color.bottom = Some(dim);
        self
    }

    /// `borderLeftDimColor`.
    pub fn border_left_dim_color(mut self, dim: bool) -> Self {
        self.border_dim_color.left = Some(dim);
        self
    }

    /// `borderRightDimColor`.
    pub fn border_right_dim_color(mut self, dim: bool) -> Self {
        self.border_dim_color.right = Some(dim);
        self
    }

    /// `backgroundColor`: fills the box and becomes the background of the text inside it
    /// that sets none of its own.
    pub fn background_color(mut self, color: impl Into<String>) -> Self {
        self.background_color = Some(color.into());
        self
    }

    /// Appends a child.
    pub fn child(mut self, child: impl Into<Element>) -> Self {
        self.children.push(child.into());
        self
    }

    /// Appends children.
    pub fn children<I, E>(mut self, children: I) -> Self
    where
        I: IntoIterator<Item = E>,
        E: Into<Element>,
    {
        self.children.extend(children.into_iter().map(Into::into));
        self
    }
}

/// What a `<Text>` contains: strings and nested texts.
#[derive(Debug, Clone, PartialEq)]
pub enum TextChild {
    /// A string child.
    Str(String),
    /// A nested `<Text>`, styled on its own; its `wrap` is ignored, as in Ink.
    Text(TextNode),
}

/// A `<Text>`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TextNode {
    pub(crate) color: Option<String>,
    pub(crate) background_color: Option<String>,
    pub(crate) dim_color: bool,
    pub(crate) bold: bool,
    pub(crate) italic: bool,
    pub(crate) underline: bool,
    pub(crate) strikethrough: bool,
    pub(crate) inverse: bool,
    pub(crate) wrap: TextWrap,
    pub(crate) children: Vec<TextChild>,
}

impl TextNode {
    /// A text holding one string. Ink renders nothing at all for a `<Text>` without
    /// children; leave such an element out rather than building it.
    pub fn new(content: impl Into<String>) -> TextNode {
        TextNode::empty().text(content)
    }

    /// A text with no children yet, to be filled with [`TextNode::text`] and
    /// [`TextNode::span`].
    pub fn empty() -> TextNode {
        TextNode::default()
    }

    /// `color`.
    pub fn color(mut self, color: impl Into<String>) -> Self {
        self.color = Some(color.into());
        self
    }

    /// `backgroundColor`. Without it the text takes the nearest enclosing box's.
    pub fn background_color(mut self, color: impl Into<String>) -> Self {
        self.background_color = Some(color.into());
        self
    }

    /// `dimColor`.
    pub fn dim_color(mut self, value: bool) -> Self {
        self.dim_color = value;
        self
    }

    /// `bold`.
    pub fn bold(mut self, value: bool) -> Self {
        self.bold = value;
        self
    }

    /// `italic`.
    pub fn italic(mut self, value: bool) -> Self {
        self.italic = value;
        self
    }

    /// `underline`.
    pub fn underline(mut self, value: bool) -> Self {
        self.underline = value;
        self
    }

    /// `strikethrough`.
    pub fn strikethrough(mut self, value: bool) -> Self {
        self.strikethrough = value;
        self
    }

    /// `inverse`.
    pub fn inverse(mut self, value: bool) -> Self {
        self.inverse = value;
        self
    }

    /// `wrap`.
    pub fn wrap(mut self, value: TextWrap) -> Self {
        self.wrap = value;
        self
    }

    /// Appends a string child. Ink skips empty strings, and so does the output.
    pub fn text(mut self, content: impl Into<String>) -> Self {
        self.children.push(TextChild::Str(content.into()));
        self
    }

    /// Appends a nested text.
    pub fn span(mut self, child: TextNode) -> Self {
        self.children.push(TextChild::Text(child));
        self
    }
}

/// Ink's `<Static>`: content written once above the live output (into the terminal's
/// scrollback), laid out as an absolutely positioned column that takes no space among its
/// siblings. Its children are the rendered items (`items.map(render)` in Ink).
///
/// [`crate::render_frame`] returns its rows apart from the live rows; [`crate::render`]
/// puts them first, as `renderToString` does. When a tree holds more than one, Ink keeps
/// only the one it created last (the last in post-order: an enclosing `<Static>` comes
/// after the ones inside it) and draws none of the others.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StaticNode {
    pub(crate) children: Vec<Element>,
}

impl StaticNode {
    /// An empty `<Static>`.
    pub fn new() -> StaticNode {
        StaticNode::default()
    }

    /// Appends a rendered item.
    pub fn child(mut self, child: impl Into<Element>) -> Self {
        self.children.push(child.into());
        self
    }

    /// Appends rendered items.
    pub fn children<I, E>(mut self, children: I) -> Self
    where
        I: IntoIterator<Item = E>,
        E: Into<Element>,
    {
        self.children.extend(children.into_iter().map(Into::into));
        self
    }
}

/// A node of the tree: a box, a text or a `<Static>`.
#[derive(Debug, Clone, PartialEq)]
pub enum Element {
    /// A `<Box>`.
    Box(Box<BoxNode>),
    /// A `<Text>`.
    Text(TextNode),
    /// A `<Static>`.
    Static(StaticNode),
}

impl From<StaticNode> for Element {
    fn from(node: StaticNode) -> Element {
        Element::Static(node)
    }
}

impl From<BoxNode> for Element {
    fn from(node: BoxNode) -> Element {
        Element::Box(Box::new(node))
    }
}

impl From<TextNode> for Element {
    fn from(node: TextNode) -> Element {
        Element::Text(node)
    }
}

/// Ink's `<Spacer>`: a box that grows to fill the free space.
pub fn spacer() -> BoxNode {
    BoxNode::new().flex_grow(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentage_strings_read_like_parse_int() {
        assert_eq!(Dimension::parse("100%"), Dimension::Percent(100.0));
        assert_eq!(Dimension::parse("33.9%"), Dimension::Percent(33.0));
        assert_eq!(Dimension::parse("auto"), Dimension::Auto);
        assert!(matches!(Dimension::parse("x"), Dimension::Percent(v) if v.is_nan()));
        assert_eq!(Dimension::from(3), Dimension::Points(3.0));
    }
}
