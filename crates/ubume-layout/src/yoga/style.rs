//! A node's style as Yoga keeps it (`Style` and `StyleLength`), and the edge resolution the
//! algorithm reads it through.

use super::{FlexDirection as Axis, PhysicalEdge, flex_end_edge, flex_start_edge, max_or_defined};

/// The unit of a style length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unit {
    Undefined,
    Point,
    Percent,
    Auto,
}

/// `StyleLength`: undefined, `auto`, points or a percentage.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Length {
    pub(crate) value: f32,
    pub(crate) unit: Unit,
}

impl Length {
    pub(crate) const UNDEFINED: Length = Length {
        value: f32::NAN,
        unit: Unit::Undefined,
    };
    pub(crate) const AUTO: Length = Length {
        value: f32::NAN,
        unit: Unit::Auto,
    };

    /// `StyleLength::points`: undefined for NaN and infinities.
    pub(crate) fn points(value: f32) -> Length {
        if value.is_nan() || value.is_infinite() {
            Length::UNDEFINED
        } else {
            Length {
                value,
                unit: Unit::Point,
            }
        }
    }

    /// `StyleLength::percent`: undefined for NaN and infinities.
    pub(crate) fn percent(value: f32) -> Length {
        if value.is_nan() || value.is_infinite() {
            Length::UNDEFINED
        } else {
            Length {
                value,
                unit: Unit::Percent,
            }
        }
    }

    pub(crate) fn is_defined(self) -> bool {
        self.unit != Unit::Undefined
    }

    pub(crate) fn is_auto(self) -> bool {
        self.unit == Unit::Auto
    }

    /// The length against a reference length; undefined for `auto` and undefined lengths.
    pub(crate) fn resolve(self, reference: f32) -> f32 {
        match self.unit {
            Unit::Point => self.value,
            Unit::Percent => self.value * reference * 0.01,
            Unit::Undefined | Unit::Auto => f32::NAN,
        }
    }

    pub(crate) fn inexact_equals(self, other: Length) -> bool {
        self.unit == other.unit && super::inexact_equals(self.value, other.value)
    }
}

/// `FlexDirection`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FlexDirection {
    Column,
    ColumnReverse,
    Row,
    RowReverse,
}

/// `Justify`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Justify {
    FlexStart,
    Center,
    FlexEnd,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
}

/// `Align`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Align {
    Auto,
    FlexStart,
    Center,
    FlexEnd,
    Stretch,
    Baseline,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
}

/// `Wrap`: whether items wrap onto more lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FlexWrap {
    NoWrap,
    Wrap,
    WrapReverse,
}

/// `Display`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Display {
    Flex,
    None,
}

/// `PositionType`: `relative` takes part in flex layout; `absolute` is laid out on its
/// own against its parent (Ink's `<Static>`). Insets are not supported, so an absolute
/// node is placed by its parent's justification and alignment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PositionType {
    Relative,
    Absolute,
}

/// The edges a style length can be set on (`Edge`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Edge {
    Left = 0,
    Top = 1,
    Right = 2,
    Bottom = 3,
    Start = 4,
    End = 5,
    Horizontal = 6,
    Vertical = 7,
    All = 8,
}

/// The gutters a gap can be set on (`Gutter`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Gutter {
    Column = 0,
    Row = 1,
    All = 2,
}

type Edges = [Length; 9];

/// A node's style. Defaults are Yoga's, not Ink's; Ink's defaults are applied when the
/// element is converted.
#[derive(Debug, Clone)]
pub(crate) struct Style {
    pub(crate) flex_direction: Axis,
    pub(crate) justify_content: Justify,
    pub(crate) align_content: Align,
    pub(crate) align_items: Align,
    pub(crate) align_self: Align,
    pub(crate) flex_wrap: FlexWrap,
    pub(crate) display: Display,
    pub(crate) position_type: PositionType,
    pub(crate) flex_grow: f32,
    pub(crate) flex_shrink: f32,
    pub(crate) flex_basis: Length,
    pub(crate) margin: Edges,
    pub(crate) padding: Edges,
    pub(crate) border: Edges,
    pub(crate) gap: [Length; 3],
    pub(crate) dimensions: [Length; 2],
    pub(crate) min_dimensions: [Length; 2],
    pub(crate) max_dimensions: [Length; 2],
}

impl Default for Style {
    fn default() -> Self {
        Style {
            flex_direction: Axis::Column,
            justify_content: Justify::FlexStart,
            align_content: Align::FlexStart,
            align_items: Align::Stretch,
            align_self: Align::Auto,
            flex_wrap: FlexWrap::NoWrap,
            display: Display::Flex,
            position_type: PositionType::Relative,
            flex_grow: f32::NAN,
            flex_shrink: f32::NAN,
            flex_basis: Length::AUTO,
            margin: [Length::UNDEFINED; 9],
            padding: [Length::UNDEFINED; 9],
            border: [Length::UNDEFINED; 9],
            gap: [Length::UNDEFINED; 3],
            dimensions: [Length::AUTO; 2],
            min_dimensions: [Length::UNDEFINED; 2],
            max_dimensions: [Length::UNDEFINED; 2],
        }
    }
}

/// The length that applies on a physical edge, for left-to-right layout.
fn edge_value(edges: &Edges, edge: PhysicalEdge) -> Length {
    let pick = |order: &[Edge]| {
        order
            .iter()
            .map(|edge| edges[*edge as usize])
            .find(|length| length.is_defined())
            .unwrap_or(edges[Edge::All as usize])
    };
    match edge {
        PhysicalEdge::Left => pick(&[Edge::Start, Edge::Left, Edge::Horizontal]),
        PhysicalEdge::Top => pick(&[Edge::Top, Edge::Vertical]),
        PhysicalEdge::Right => pick(&[Edge::End, Edge::Right, Edge::Horizontal]),
        PhysicalEdge::Bottom => pick(&[Edge::Bottom, Edge::Vertical]),
    }
}

fn inline_start(axis: Axis) -> PhysicalEdge {
    super::inline_start_edge(axis)
}

fn inline_end(axis: Axis) -> PhysicalEdge {
    super::inline_end_edge(axis)
}

impl Style {
    fn margin_on(&self, edge: PhysicalEdge, width: f32) -> f32 {
        let value = edge_value(&self.margin, edge).resolve(width);
        if value.is_nan() { 0.0 } else { value }
    }

    fn padding_on(&self, edge: PhysicalEdge, width: f32) -> f32 {
        max_or_defined(edge_value(&self.padding, edge).resolve(width), 0.0)
    }

    fn border_on(&self, edge: PhysicalEdge) -> f32 {
        max_or_defined(edge_value(&self.border, edge).resolve(0.0), 0.0)
    }

    pub(crate) fn inline_start_margin(&self, axis: Axis, width: f32) -> f32 {
        self.margin_on(inline_start(axis), width)
    }

    pub(crate) fn inline_end_margin(&self, axis: Axis, width: f32) -> f32 {
        self.margin_on(inline_end(axis), width)
    }

    pub(crate) fn flex_start_margin(&self, axis: Axis, width: f32) -> f32 {
        self.margin_on(flex_start_edge(axis), width)
    }

    pub(crate) fn flex_end_margin(&self, axis: Axis, width: f32) -> f32 {
        self.margin_on(flex_end_edge(axis), width)
    }

    pub(crate) fn margin_for_axis(&self, axis: Axis, width: f32) -> f32 {
        self.inline_start_margin(axis, width) + self.inline_end_margin(axis, width)
    }

    pub(crate) fn inline_start_padding(&self, axis: Axis, width: f32) -> f32 {
        self.padding_on(inline_start(axis), width)
    }

    pub(crate) fn inline_end_padding(&self, axis: Axis, width: f32) -> f32 {
        self.padding_on(inline_end(axis), width)
    }

    pub(crate) fn inline_start_border(&self, axis: Axis) -> f32 {
        self.border_on(inline_start(axis))
    }

    pub(crate) fn inline_end_border(&self, axis: Axis) -> f32 {
        self.border_on(inline_end(axis))
    }

    pub(crate) fn inline_start_padding_and_border(&self, axis: Axis, width: f32) -> f32 {
        self.inline_start_padding(axis, width) + self.inline_start_border(axis)
    }

    pub(crate) fn inline_end_padding_and_border(&self, axis: Axis, width: f32) -> f32 {
        self.inline_end_padding(axis, width) + self.inline_end_border(axis)
    }

    pub(crate) fn flex_start_padding_and_border(&self, axis: Axis, width: f32) -> f32 {
        self.padding_on(flex_start_edge(axis), width) + self.border_on(flex_start_edge(axis))
    }

    pub(crate) fn flex_end_padding_and_border(&self, axis: Axis, width: f32) -> f32 {
        self.padding_on(flex_end_edge(axis), width) + self.border_on(flex_end_edge(axis))
    }

    pub(crate) fn gap_for_axis(&self, axis: Axis, owner_size: f32) -> f32 {
        let gutter = if super::is_row(axis) {
            Gutter::Column
        } else {
            Gutter::Row
        };
        let specific = self.gap[gutter as usize];
        let gap = if specific.is_defined() {
            specific
        } else {
            self.gap[Gutter::All as usize]
        };
        max_or_defined(gap.resolve(owner_size), 0.0)
    }

    pub(crate) fn flex_start_margin_is_auto(&self, axis: Axis) -> bool {
        edge_value(&self.margin, flex_start_edge(axis)).is_auto()
    }

    pub(crate) fn flex_end_margin_is_auto(&self, axis: Axis) -> bool {
        edge_value(&self.margin, flex_end_edge(axis)).is_auto()
    }
}
