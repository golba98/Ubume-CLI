//! A flexbox engine that computes the same layout as Yoga 3.2.1, the engine behind Ink.
//!
//! This is a line-by-line port of Yoga's `algorithm/` folder (CalculateLayout, FlexLine,
//! BoundAxis, Align, Baseline, Cache, PixelGrid) and the parts of `Node` and `Style` they
//! use, restricted to what Ink can set: left-to-right direction, relative and absolute
//! positioning without insets (absolute is only used by `<Static>`), no aspect ratio, no
//! `display: contents`, no scroll overflow. All arithmetic is in `f32`, as in Yoga, because
//! the rounding of fractional sizes decides which cell a box lands on.
//!
//! A tree starts with every node dirty and empty caches, as the nodes Ink creates. A second
//! layout of the same tree reuses what was not dirtied in between, as Yoga does: subtrees
//! answered from the cache keep their earlier, already rounded, positions and flex bases.

mod style;

pub(crate) use style::{
    Align, Display, Edge, FlexDirection, FlexWrap, Gutter, Justify, Length, PositionType, Style,
};

/// Yoga's undefined value.
const UNDEFINED: f32 = f32::NAN;

fn is_undefined(value: f32) -> bool {
    value.is_nan()
}

fn is_defined(value: f32) -> bool {
    !value.is_nan()
}

/// `std::max` as C++ evaluates it: `(a < b) ? b : a`.
fn cpp_max(a: f32, b: f32) -> f32 {
    if a < b { b } else { a }
}

/// `std::min` as C++ evaluates it: `(b < a) ? b : a`.
fn cpp_min(a: f32, b: f32) -> f32 {
    if b < a { b } else { a }
}

/// `yoga::maxOrDefined`: the larger value, or whichever one is defined.
fn max_or_defined(a: f32, b: f32) -> f32 {
    if is_defined(a) && is_defined(b) {
        cpp_max(a, b)
    } else if is_undefined(a) {
        b
    } else {
        a
    }
}

/// `yoga::minOrDefined`: the smaller value, or whichever one is defined.
fn min_or_defined(a: f32, b: f32) -> f32 {
    if is_defined(a) && is_defined(b) {
        cpp_min(a, b)
    } else if is_undefined(a) {
        b
    } else {
        a
    }
}

/// `yoga::inexactEquals` for floats: within 0.0001, or both undefined.
fn inexact_equals(a: f32, b: f32) -> bool {
    if is_defined(a) && is_defined(b) {
        (a - b).abs() < 0.0001
    } else {
        is_undefined(a) && is_undefined(b)
    }
}

/// `yoga::inexactEquals` for doubles.
fn inexact_equals_f64(a: f64, b: f64) -> bool {
    if !a.is_nan() && !b.is_nan() {
        (a - b).abs() < 0.0001
    } else {
        a.is_nan() && b.is_nan()
    }
}

/// `FloatOptional::operator==`: equal values, or both undefined.
fn optional_equals(a: f32, b: f32) -> bool {
    a == b || (is_undefined(a) && is_undefined(b))
}

/// `FloatOptional::operator>=`.
fn optional_at_least(a: f32, b: f32) -> bool {
    a > b || optional_equals(a, b)
}

/// How a size constraint is to be read (`SizingMode` in Yoga).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SizingMode {
    StretchFit,
    FitContent,
    MaxContent,
}

/// The physical edges a layout result is kept for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PhysicalEdge {
    Left = 0,
    Top = 1,
    Right = 2,
    Bottom = 3,
}

/// Width or height.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Dimension {
    Width = 0,
    Height = 1,
}

fn is_row(direction: FlexDirection) -> bool {
    matches!(direction, FlexDirection::Row | FlexDirection::RowReverse)
}

fn is_column(direction: FlexDirection) -> bool {
    matches!(
        direction,
        FlexDirection::Column | FlexDirection::ColumnReverse
    )
}

/// The cross axis of a main axis, for left-to-right layout.
fn cross_direction(direction: FlexDirection) -> FlexDirection {
    if is_column(direction) {
        FlexDirection::Row
    } else {
        FlexDirection::Column
    }
}

fn flex_start_edge(direction: FlexDirection) -> PhysicalEdge {
    match direction {
        FlexDirection::Column => PhysicalEdge::Top,
        FlexDirection::ColumnReverse => PhysicalEdge::Bottom,
        FlexDirection::Row => PhysicalEdge::Left,
        FlexDirection::RowReverse => PhysicalEdge::Right,
    }
}

fn flex_end_edge(direction: FlexDirection) -> PhysicalEdge {
    match direction {
        FlexDirection::Column => PhysicalEdge::Bottom,
        FlexDirection::ColumnReverse => PhysicalEdge::Top,
        FlexDirection::Row => PhysicalEdge::Right,
        FlexDirection::RowReverse => PhysicalEdge::Left,
    }
}

fn inline_start_edge(direction: FlexDirection) -> PhysicalEdge {
    if is_row(direction) {
        PhysicalEdge::Left
    } else {
        PhysicalEdge::Top
    }
}

fn inline_end_edge(direction: FlexDirection) -> PhysicalEdge {
    if is_row(direction) {
        PhysicalEdge::Right
    } else {
        PhysicalEdge::Bottom
    }
}

fn dimension(direction: FlexDirection) -> Dimension {
    if is_row(direction) {
        Dimension::Width
    } else {
        Dimension::Height
    }
}

/// `fallbackAlignment(Justify)`: what overflowing content justifies with.
fn fallback_justify(justify: Justify) -> Justify {
    match justify {
        Justify::SpaceBetween | Justify::SpaceAround | Justify::SpaceEvenly => Justify::FlexStart,
        other => other,
    }
}

/// `fallbackAlignment(Align)`: what overflowing lines align with.
fn fallback_align(align: Align) -> Align {
    match align {
        Align::SpaceBetween | Align::Stretch | Align::SpaceAround | Align::SpaceEvenly => {
            Align::FlexStart
        }
        other => other,
    }
}

/// One remembered measurement (`CachedMeasurement`).
#[derive(Debug, Clone, Copy)]
struct CachedMeasurement {
    available_width: f32,
    available_height: f32,
    width_mode: SizingMode,
    height_mode: SizingMode,
    computed_width: f32,
    computed_height: f32,
}

impl Default for CachedMeasurement {
    fn default() -> Self {
        CachedMeasurement {
            available_width: -1.0,
            available_height: -1.0,
            width_mode: SizingMode::MaxContent,
            height_mode: SizingMode::MaxContent,
            computed_width: -1.0,
            computed_height: -1.0,
        }
    }
}

const MAX_CACHED_MEASUREMENTS: usize = 8;

/// `LayoutResults`: what the algorithm writes for a node.
#[derive(Debug, Clone)]
pub(crate) struct LayoutResults {
    pub(crate) position: [f32; 4],
    pub(crate) dimensions: [f32; 2],
    pub(crate) measured: [f32; 2],
    pub(crate) margin: [f32; 4],
    pub(crate) border: [f32; 4],
    pub(crate) padding: [f32; 4],
    computed_flex_basis: f32,
    had_overflow: bool,
    generation_count: u32,
    /// Whether the layout pass ran on this node since its results were last reset
    /// (`lastOwnerDirection` being set in Yoga).
    laid_out: bool,
    next_cached_measurements_index: usize,
    cached_measurements: [CachedMeasurement; MAX_CACHED_MEASUREMENTS],
    cached_layout: CachedMeasurement,
}

impl Default for LayoutResults {
    fn default() -> Self {
        LayoutResults {
            position: [0.0; 4],
            dimensions: [UNDEFINED; 2],
            measured: [UNDEFINED; 2],
            margin: [0.0; 4],
            border: [0.0; 4],
            padding: [0.0; 4],
            computed_flex_basis: UNDEFINED,
            had_overflow: false,
            generation_count: 0,
            laid_out: false,
            next_cached_measurements_index: 0,
            cached_measurements: [CachedMeasurement::default(); MAX_CACHED_MEASUREMENTS],
            cached_layout: CachedMeasurement::default(),
        }
    }
}

/// Measures a leaf: given the available width and height (undefined when unconstrained),
/// returns its width and height. Ink's text nodes are the only leaves with one.
pub(crate) trait Measure {
    fn measure(&mut self, node: usize, width: f32, height: f32) -> (f32, f32);
}

/// A node of the layout tree.
#[derive(Debug, Clone)]
pub(crate) struct Node {
    pub(crate) style: Style,
    pub(crate) layout: LayoutResults,
    pub(crate) children: Vec<usize>,
    owner: Option<usize>,
    /// Whether the node is measured by the `Measure` implementation (Yoga's text node type).
    pub(crate) has_measure: bool,
    /// Whether the node must be laid out again; cleared by a layout pass that places it.
    dirty: bool,
    line_index: usize,
    processed_dimensions: [Length; 2],
}

impl Node {
    fn new(style: Style, has_measure: bool) -> Node {
        Node {
            style,
            layout: LayoutResults::default(),
            children: Vec::new(),
            owner: None,
            has_measure,
            dirty: true,
            line_index: 0,
            processed_dimensions: [Length::UNDEFINED; 2],
        }
    }
}

/// The flex lines' running totals (`FlexLineRunningLayout`).
#[derive(Debug, Default)]
struct LineLayout {
    total_flex_grow_factors: f32,
    total_flex_shrink_scaled_factors: f32,
    remaining_free_space: f32,
    main_dim: f32,
    cross_dim: f32,
}

/// One flex line (`FlexLine`).
struct FlexLine {
    items: Vec<usize>,
    size_consumed: f32,
    number_of_auto_margins: usize,
    layout: LineLayout,
}

/// Where an absolute child without insets sits on one axis of its parent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Start,
    End,
    Center,
}

/// A tree of nodes and the layout pass over it.
pub(crate) struct Tree {
    pub(crate) nodes: Vec<Node>,
    generation: u32,
}

impl Tree {
    pub(crate) fn new() -> Tree {
        Tree {
            nodes: Vec::new(),
            generation: 0,
        }
    }

    /// Adds a node without a parent and returns its index.
    pub(crate) fn add(&mut self, style: Style, has_measure: bool) -> usize {
        self.nodes.push(Node::new(style, has_measure));
        self.nodes.len() - 1
    }

    /// Appends `child` to `parent`'s children.
    pub(crate) fn append(&mut self, parent: usize, child: usize) {
        self.nodes[parent].children.push(child);
        self.nodes[child].owner = Some(parent);
    }

    /// Removes every child of `node`, as Ink removes the items of a `<Static>` once they
    /// are written (`YGNodeRemoveChild` for each), and marks `node` dirty.
    pub(crate) fn remove_children(&mut self, node: usize) {
        let children = std::mem::take(&mut self.nodes[node].children);
        for child in children {
            self.nodes[child].layout = LayoutResults::default();
            self.nodes[child].owner = None;
            self.mark_dirty_and_propagate(node);
        }
    }

    /// `markDirtyAndPropagate`: dirties the node and its owners up to the first one that is
    /// dirty already, forgetting their flex bases.
    fn mark_dirty_and_propagate(&mut self, node: usize) {
        let mut current = Some(node);
        while let Some(node) = current {
            if self.nodes[node].dirty {
                break;
            }
            self.nodes[node].dirty = true;
            self.nodes[node].layout.computed_flex_basis = UNDEFINED;
            current = self.nodes[node].owner;
        }
    }

    fn style(&self, node: usize) -> &Style {
        &self.nodes[node].style
    }

    // ── Node helpers ────────────────────────────────────────────────────────────────────

    fn resolve_flex_grow(&self, node: usize) -> f32 {
        if self.nodes[node].owner.is_none() {
            return 0.0;
        }
        let grow = self.style(node).flex_grow;
        if is_defined(grow) { grow } else { 0.0 }
    }

    fn resolve_flex_shrink(&self, node: usize) -> f32 {
        if self.nodes[node].owner.is_none() {
            return 0.0;
        }
        let shrink = self.style(node).flex_shrink;
        if is_defined(shrink) { shrink } else { 0.0 }
    }

    fn is_absolute(&self, node: usize) -> bool {
        self.style(node).position_type == PositionType::Absolute
    }

    fn is_node_flexible(&self, node: usize) -> bool {
        !self.is_absolute(node)
            && (self.resolve_flex_grow(node) != 0.0 || self.resolve_flex_shrink(node) != 0.0)
    }

    fn process_dimensions(&mut self, node: usize) {
        for dim in [Dimension::Width, Dimension::Height] {
            let style = &self.nodes[node].style;
            let max = style.max_dimensions[dim as usize];
            let min = style.min_dimensions[dim as usize];
            let processed = if max.is_defined() && max.inexact_equals(min) {
                max
            } else {
                style.dimensions[dim as usize]
            };
            self.nodes[node].processed_dimensions[dim as usize] = processed;
        }
    }

    fn has_definite_length(&self, node: usize, dim: Dimension, owner_size: f32) -> bool {
        let used = self.nodes[node].processed_dimensions[dim as usize].resolve(owner_size);
        is_defined(used) && used >= 0.0
    }

    fn resolved_dimension(&self, node: usize, dim: Dimension, reference: f32) -> f32 {
        self.nodes[node].processed_dimensions[dim as usize].resolve(reference)
    }

    fn measured(&self, node: usize, dim: Dimension) -> f32 {
        self.nodes[node].layout.measured[dim as usize]
    }

    fn set_measured(&mut self, node: usize, dim: Dimension, value: f32) {
        self.nodes[node].layout.measured[dim as usize] = value;
    }

    fn position(&self, node: usize, edge: PhysicalEdge) -> f32 {
        self.nodes[node].layout.position[edge as usize]
    }

    fn set_position_value(&mut self, node: usize, edge: PhysicalEdge, value: f32) {
        self.nodes[node].layout.position[edge as usize] = value;
    }

    fn dimension_with_margin(&self, node: usize, axis: FlexDirection, width_size: f32) -> f32 {
        self.measured(node, dimension(axis)) + self.style(node).margin_for_axis(axis, width_size)
    }

    fn is_layout_dimension_defined(&self, node: usize, axis: FlexDirection) -> bool {
        let value = self.measured(node, dimension(axis));
        is_defined(value) && value >= 0.0
    }

    /// `Node::setPosition`: the initial position from the margins (insets are not supported).
    fn set_initial_position(&mut self, node: usize, owner_width: f32) {
        let style = &self.nodes[node].style;
        let main_axis = style.flex_direction;
        let cross_axis = cross_direction(main_axis);
        // Static and relative positions without insets resolve to `-1 * 0`.
        let relative = -0.0f32;
        let main_start = style.inline_start_margin(main_axis, owner_width) + relative;
        let main_end = style.inline_end_margin(main_axis, owner_width) + relative;
        let cross_start = style.inline_start_margin(cross_axis, owner_width) + relative;
        let cross_end = style.inline_end_margin(cross_axis, owner_width) + relative;
        self.set_position_value(node, inline_start_edge(main_axis), main_start);
        self.set_position_value(node, inline_end_edge(main_axis), main_end);
        self.set_position_value(node, inline_start_edge(cross_axis), cross_start);
        self.set_position_value(node, inline_end_edge(cross_axis), cross_end);
    }

    fn padding_and_border_for_axis(&self, node: usize, axis: FlexDirection, width: f32) -> f32 {
        let style = self.style(node);
        style.inline_start_padding_and_border(axis, width)
            + style.inline_end_padding_and_border(axis, width)
    }

    fn resolved_min(&self, node: usize, dim: Dimension, reference: f32) -> f32 {
        self.style(node).min_dimensions[dim as usize].resolve(reference)
    }

    fn resolved_max(&self, node: usize, dim: Dimension, reference: f32) -> f32 {
        self.style(node).max_dimensions[dim as usize].resolve(reference)
    }

    fn bound_axis_within_min_and_max(
        &self,
        node: usize,
        axis: FlexDirection,
        value: f32,
        axis_size: f32,
    ) -> f32 {
        let dim = dimension(axis);
        let min = self.resolved_min(node, dim, axis_size);
        let max = self.resolved_max(node, dim, axis_size);
        if optional_at_least(max, 0.0) && value > max {
            return max;
        }
        if optional_at_least(min, 0.0) && value < min {
            return min;
        }
        value
    }

    fn bound_axis(
        &self,
        node: usize,
        axis: FlexDirection,
        value: f32,
        axis_size: f32,
        width_size: f32,
    ) -> f32 {
        max_or_defined(
            self.bound_axis_within_min_and_max(node, axis, value, axis_size),
            self.padding_and_border_for_axis(node, axis, width_size),
        )
    }

    fn resolve_child_alignment(&self, node: usize, child: usize) -> Align {
        let child_style = self.style(child);
        let align = if child_style.align_self == Align::Auto {
            self.style(node).align_items
        } else {
            child_style.align_self
        };
        if align == Align::Baseline && is_column(self.style(node).flex_direction) {
            return Align::FlexStart;
        }
        align
    }

    fn calculate_baseline(&self, node: usize) -> f32 {
        let mut baseline_child = None;
        for &child in &self.nodes[node].children {
            if self.nodes[child].line_index > 0 {
                break;
            }
            if self.is_absolute(child) {
                continue;
            }
            if self.resolve_child_alignment(node, child) == Align::Baseline {
                baseline_child = Some(child);
                break;
            }
            if baseline_child.is_none() {
                baseline_child = Some(child);
            }
        }
        match baseline_child {
            None => self.measured(node, Dimension::Height),
            Some(child) => self.calculate_baseline(child) + self.position(child, PhysicalEdge::Top),
        }
    }

    fn is_baseline_layout(&self, node: usize) -> bool {
        let style = self.style(node);
        if is_column(style.flex_direction) {
            return false;
        }
        if style.align_items == Align::Baseline {
            return true;
        }
        self.nodes[node].children.iter().any(|&child| {
            !self.is_absolute(child) && self.style(child).align_self == Align::Baseline
        })
    }

    fn constrain_max_size_for_mode(
        &self,
        node: usize,
        axis: FlexDirection,
        owner_axis_size: f32,
        owner_width: f32,
        mode: &mut SizingMode,
        size: &mut f32,
    ) {
        let max_size = self.resolved_max(node, dimension(axis), owner_axis_size)
            + self.style(node).margin_for_axis(axis, owner_width);
        match *mode {
            SizingMode::StretchFit | SizingMode::FitContent => {
                if !(is_undefined(max_size) || *size < max_size) {
                    *size = max_size;
                }
            }
            SizingMode::MaxContent => {
                if is_defined(max_size) {
                    *mode = SizingMode::FitContent;
                    *size = max_size;
                }
            }
        }
    }

    // ── Flex basis ──────────────────────────────────────────────────────────────────────

    #[allow(clippy::too_many_arguments)]
    fn compute_flex_basis_for_child(
        &mut self,
        measure: &mut dyn Measure,
        node: usize,
        child: usize,
        width: f32,
        width_mode: SizingMode,
        height: f32,
        owner_width: f32,
        owner_height: f32,
        height_mode: SizingMode,
        depth: u32,
    ) {
        let main_axis = self.style(node).flex_direction;
        let is_main_axis_row = is_row(main_axis);
        let main_axis_size = if is_main_axis_row { width } else { height };
        let main_axis_owner_size = if is_main_axis_row {
            owner_width
        } else {
            owner_height
        };

        let mut child_width = UNDEFINED;
        let mut child_height = UNDEFINED;

        let resolved_flex_basis = self.style(child).flex_basis.resolve(main_axis_owner_size);
        let is_row_style_dim_defined =
            self.has_definite_length(child, Dimension::Width, owner_width);
        let is_column_style_dim_defined =
            self.has_definite_length(child, Dimension::Height, owner_height);

        if is_defined(resolved_flex_basis) && is_defined(main_axis_size) {
            if is_undefined(self.nodes[child].layout.computed_flex_basis) {
                let padding_and_border =
                    self.padding_and_border_for_axis(child, main_axis, owner_width);
                self.nodes[child].layout.computed_flex_basis =
                    max_or_defined(resolved_flex_basis, padding_and_border);
            }
        } else if is_main_axis_row && is_row_style_dim_defined {
            let padding_and_border =
                self.padding_and_border_for_axis(child, FlexDirection::Row, owner_width);
            self.nodes[child].layout.computed_flex_basis = max_or_defined(
                self.resolved_dimension(child, Dimension::Width, owner_width),
                padding_and_border,
            );
        } else if !is_main_axis_row && is_column_style_dim_defined {
            let padding_and_border =
                self.padding_and_border_for_axis(child, FlexDirection::Column, owner_width);
            self.nodes[child].layout.computed_flex_basis = max_or_defined(
                self.resolved_dimension(child, Dimension::Height, owner_height),
                padding_and_border,
            );
        } else {
            let mut child_width_mode = SizingMode::MaxContent;
            let mut child_height_mode = SizingMode::MaxContent;

            let margin_row = self
                .style(child)
                .margin_for_axis(FlexDirection::Row, owner_width);
            let margin_column = self
                .style(child)
                .margin_for_axis(FlexDirection::Column, owner_width);

            if is_row_style_dim_defined {
                child_width =
                    self.resolved_dimension(child, Dimension::Width, owner_width) + margin_row;
                child_width_mode = SizingMode::StretchFit;
            }
            if is_column_style_dim_defined {
                child_height =
                    self.resolved_dimension(child, Dimension::Height, owner_height) + margin_column;
                child_height_mode = SizingMode::StretchFit;
            }

            // Overflow is never `scroll` in Ink, so both of Yoga's overflow checks pass.
            if is_undefined(child_width) && is_defined(width) {
                child_width = width;
                child_width_mode = SizingMode::FitContent;
            }
            if is_undefined(child_height) && is_defined(height) {
                child_height = height;
                child_height_mode = SizingMode::FitContent;
            }

            let has_exact_width = is_defined(width) && width_mode == SizingMode::StretchFit;
            let child_width_stretch = self.resolve_child_alignment(node, child) == Align::Stretch
                && child_width_mode != SizingMode::StretchFit;
            if !is_main_axis_row
                && !is_row_style_dim_defined
                && has_exact_width
                && child_width_stretch
            {
                child_width = width;
                child_width_mode = SizingMode::StretchFit;
            }

            let has_exact_height = is_defined(height) && height_mode == SizingMode::StretchFit;
            let child_height_stretch = self.resolve_child_alignment(node, child) == Align::Stretch
                && child_height_mode != SizingMode::StretchFit;
            if is_main_axis_row
                && !is_column_style_dim_defined
                && has_exact_height
                && child_height_stretch
            {
                child_height = height;
                child_height_mode = SizingMode::StretchFit;
            }

            self.constrain_max_size_for_mode(
                child,
                FlexDirection::Row,
                owner_width,
                owner_width,
                &mut child_width_mode,
                &mut child_width,
            );
            self.constrain_max_size_for_mode(
                child,
                FlexDirection::Column,
                owner_height,
                owner_width,
                &mut child_height_mode,
                &mut child_height,
            );

            self.calculate_layout_internal(
                measure,
                child,
                child_width,
                child_height,
                child_width_mode,
                child_height_mode,
                owner_width,
                owner_height,
                false,
                depth,
            );

            let basis = max_or_defined(
                self.measured(child, dimension(main_axis)),
                self.padding_and_border_for_axis(child, main_axis, owner_width),
            );
            self.nodes[child].layout.computed_flex_basis = basis;
        }
    }

    // ── Leaves ──────────────────────────────────────────────────────────────────────────

    #[allow(clippy::too_many_arguments)]
    fn measure_node_with_measure_func(
        &mut self,
        measure: &mut dyn Measure,
        node: usize,
        mut available_width: f32,
        mut available_height: f32,
        width_mode: SizingMode,
        height_mode: SizingMode,
        owner_width: f32,
        owner_height: f32,
    ) {
        if width_mode == SizingMode::MaxContent {
            available_width = UNDEFINED;
        }
        if height_mode == SizingMode::MaxContent {
            available_height = UNDEFINED;
        }

        let layout = &self.nodes[node].layout;
        let padding_and_border_row = layout.padding[PhysicalEdge::Left as usize]
            + layout.padding[PhysicalEdge::Right as usize]
            + layout.border[PhysicalEdge::Left as usize]
            + layout.border[PhysicalEdge::Right as usize];
        let padding_and_border_column = layout.padding[PhysicalEdge::Top as usize]
            + layout.padding[PhysicalEdge::Bottom as usize]
            + layout.border[PhysicalEdge::Top as usize]
            + layout.border[PhysicalEdge::Bottom as usize];

        let inner_width = if is_undefined(available_width) {
            available_width
        } else {
            max_or_defined(0.0, available_width - padding_and_border_row)
        };
        let inner_height = if is_undefined(available_height) {
            available_height
        } else {
            max_or_defined(0.0, available_height - padding_and_border_column)
        };

        if width_mode == SizingMode::StretchFit && height_mode == SizingMode::StretchFit {
            let width = self.bound_axis(
                node,
                FlexDirection::Row,
                available_width,
                owner_width,
                owner_width,
            );
            let height = self.bound_axis(
                node,
                FlexDirection::Column,
                available_height,
                owner_height,
                owner_width,
            );
            self.set_measured(node, Dimension::Width, width);
            self.set_measured(node, Dimension::Height, height);
        } else {
            let (measured_width, measured_height) =
                measure.measure(node, inner_width, inner_height);
            let (measured_width, measured_height) = if is_undefined(measured_height)
                || measured_height < 0.0
                || is_undefined(measured_width)
                || measured_width < 0.0
            {
                (
                    max_or_defined(0.0, measured_width),
                    max_or_defined(0.0, measured_height),
                )
            } else {
                (measured_width, measured_height)
            };

            let width_value =
                if matches!(width_mode, SizingMode::MaxContent | SizingMode::FitContent) {
                    measured_width + padding_and_border_row
                } else {
                    available_width
                };
            let width = self.bound_axis(
                node,
                FlexDirection::Row,
                width_value,
                owner_width,
                owner_width,
            );
            let height_value =
                if matches!(height_mode, SizingMode::MaxContent | SizingMode::FitContent) {
                    measured_height + padding_and_border_column
                } else {
                    available_height
                };
            let height = self.bound_axis(
                node,
                FlexDirection::Column,
                height_value,
                owner_height,
                owner_width,
            );
            self.set_measured(node, Dimension::Width, width);
            self.set_measured(node, Dimension::Height, height);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn measure_node_without_children(
        &mut self,
        node: usize,
        available_width: f32,
        available_height: f32,
        width_mode: SizingMode,
        height_mode: SizingMode,
        owner_width: f32,
        owner_height: f32,
    ) {
        let layout = &self.nodes[node].layout;
        let mut width = available_width;
        if matches!(width_mode, SizingMode::MaxContent | SizingMode::FitContent) {
            width = layout.padding[PhysicalEdge::Left as usize]
                + layout.padding[PhysicalEdge::Right as usize]
                + layout.border[PhysicalEdge::Left as usize]
                + layout.border[PhysicalEdge::Right as usize];
        }
        let mut height = available_height;
        if matches!(height_mode, SizingMode::MaxContent | SizingMode::FitContent) {
            height = layout.padding[PhysicalEdge::Top as usize]
                + layout.padding[PhysicalEdge::Bottom as usize]
                + layout.border[PhysicalEdge::Top as usize]
                + layout.border[PhysicalEdge::Bottom as usize];
        }
        let width = self.bound_axis(node, FlexDirection::Row, width, owner_width, owner_width);
        self.set_measured(node, Dimension::Width, width);
        let height = self.bound_axis(
            node,
            FlexDirection::Column,
            height,
            owner_height,
            owner_width,
        );
        self.set_measured(node, Dimension::Height, height);
    }

    #[allow(clippy::too_many_arguments)]
    fn measure_node_with_fixed_size(
        &mut self,
        node: usize,
        available_width: f32,
        available_height: f32,
        width_mode: SizingMode,
        height_mode: SizingMode,
        owner_width: f32,
        owner_height: f32,
    ) -> bool {
        if (is_defined(available_width)
            && width_mode == SizingMode::FitContent
            && available_width <= 0.0)
            || (is_defined(available_height)
                && height_mode == SizingMode::FitContent
                && available_height <= 0.0)
            || (width_mode == SizingMode::StretchFit && height_mode == SizingMode::StretchFit)
        {
            let width = if is_undefined(available_width)
                || (width_mode == SizingMode::FitContent && available_width < 0.0)
            {
                0.0
            } else {
                available_width
            };
            let width = self.bound_axis(node, FlexDirection::Row, width, owner_width, owner_width);
            self.set_measured(node, Dimension::Width, width);
            let height = if is_undefined(available_height)
                || (height_mode == SizingMode::FitContent && available_height < 0.0)
            {
                0.0
            } else {
                available_height
            };
            let height = self.bound_axis(
                node,
                FlexDirection::Column,
                height,
                owner_height,
                owner_width,
            );
            self.set_measured(node, Dimension::Height, height);
            return true;
        }
        false
    }

    fn zero_out_layout_recursively(&mut self, node: usize) {
        self.nodes[node].layout = LayoutResults::default();
        self.nodes[node].layout.dimensions = [0.0, 0.0];
        let children = self.nodes[node].children.clone();
        for child in children {
            self.zero_out_layout_recursively(child);
        }
    }

    fn calculate_available_inner_dimension(
        &self,
        node: usize,
        dim: Dimension,
        available_dim: f32,
        padding_and_border: f32,
        owner_dim: f32,
    ) -> f32 {
        let mut available_inner_dim = available_dim - padding_and_border;
        if is_defined(available_inner_dim) {
            let min = self.resolved_min(node, dim, owner_dim);
            let min_inner_dim = if is_undefined(min) {
                0.0
            } else {
                min - padding_and_border
            };
            let max = self.resolved_max(node, dim, owner_dim);
            let max_inner_dim = if is_undefined(max) {
                f32::MAX
            } else {
                max - padding_and_border
            };
            available_inner_dim = max_or_defined(
                min_or_defined(available_inner_dim, max_inner_dim),
                min_inner_dim,
            );
        }
        available_inner_dim
    }

    #[allow(clippy::too_many_arguments)]
    fn compute_flex_basis_for_children(
        &mut self,
        measure: &mut dyn Measure,
        node: usize,
        available_inner_width: f32,
        available_inner_height: f32,
        width_mode: SizingMode,
        height_mode: SizingMode,
        main_axis: FlexDirection,
        perform_layout: bool,
        depth: u32,
    ) -> f32 {
        let mut total_outer_flex_basis = 0.0f32;
        let mut single_flex_child = None;
        let children = self.nodes[node].children.clone();
        let sizing_mode_main_dim = if is_row(main_axis) {
            width_mode
        } else {
            height_mode
        };
        if sizing_mode_main_dim == SizingMode::StretchFit {
            for &child in &children {
                if self.is_node_flexible(child) {
                    if single_flex_child.is_some()
                        || inexact_equals(self.resolve_flex_grow(child), 0.0)
                        || inexact_equals(self.resolve_flex_shrink(child), 0.0)
                    {
                        single_flex_child = None;
                        break;
                    }
                    single_flex_child = Some(child);
                }
            }
        }

        for &child in &children {
            self.process_dimensions(child);
            if self.style(child).display == Display::None {
                self.zero_out_layout_recursively(child);
                self.nodes[child].dirty = false;
                continue;
            }
            if perform_layout {
                self.set_initial_position(child, available_inner_width);
            }
            if self.is_absolute(child) {
                continue;
            }
            if single_flex_child == Some(child) {
                self.nodes[child].layout.computed_flex_basis = 0.0;
            } else {
                self.compute_flex_basis_for_child(
                    measure,
                    node,
                    child,
                    available_inner_width,
                    width_mode,
                    available_inner_height,
                    available_inner_width,
                    available_inner_height,
                    height_mode,
                    depth,
                );
            }
            total_outer_flex_basis += self.nodes[child].layout.computed_flex_basis
                + self
                    .style(child)
                    .margin_for_axis(main_axis, available_inner_width);
        }
        total_outer_flex_basis
    }

    // ── Flexible lengths ────────────────────────────────────────────────────────────────

    #[allow(clippy::too_many_arguments)]
    fn distribute_free_space_second_pass(
        &mut self,
        measure: &mut dyn Measure,
        line: &mut FlexLine,
        node: usize,
        main_axis: FlexDirection,
        cross_axis: FlexDirection,
        main_axis_owner_size: f32,
        available_inner_main_dim: f32,
        available_inner_cross_dim: f32,
        available_inner_width: f32,
        available_inner_height: f32,
        main_axis_overflows: bool,
        sizing_mode_cross_dim: SizingMode,
        perform_layout: bool,
        depth: u32,
    ) -> f32 {
        let mut delta_free_space = 0.0f32;
        let is_main_axis_row = is_row(main_axis);
        let is_node_flex_wrap = self.style(node).flex_wrap != FlexWrap::NoWrap;

        for index in 0..line.items.len() {
            let child = line.items[index];
            let child_flex_basis = self.bound_axis_within_min_and_max(
                child,
                main_axis,
                self.nodes[child].layout.computed_flex_basis,
                main_axis_owner_size,
            );
            let mut updated_main_size = child_flex_basis;

            if is_defined(line.layout.remaining_free_space)
                && line.layout.remaining_free_space < 0.0
            {
                let flex_shrink_scaled_factor = -self.resolve_flex_shrink(child) * child_flex_basis;
                if flex_shrink_scaled_factor != 0.0 {
                    let child_size = if is_defined(line.layout.total_flex_shrink_scaled_factors)
                        && line.layout.total_flex_shrink_scaled_factors == 0.0
                    {
                        child_flex_basis + flex_shrink_scaled_factor
                    } else {
                        child_flex_basis
                            + (line.layout.remaining_free_space
                                / line.layout.total_flex_shrink_scaled_factors)
                                * flex_shrink_scaled_factor
                    };
                    updated_main_size = self.bound_axis(
                        child,
                        main_axis,
                        child_size,
                        available_inner_main_dim,
                        available_inner_width,
                    );
                }
            } else if is_defined(line.layout.remaining_free_space)
                && line.layout.remaining_free_space > 0.0
            {
                let flex_grow_factor = self.resolve_flex_grow(child);
                if !flex_grow_factor.is_nan() && flex_grow_factor != 0.0 {
                    updated_main_size = self.bound_axis(
                        child,
                        main_axis,
                        child_flex_basis
                            + line.layout.remaining_free_space
                                / line.layout.total_flex_grow_factors
                                * flex_grow_factor,
                        available_inner_main_dim,
                        available_inner_width,
                    );
                }
            }

            delta_free_space += updated_main_size - child_flex_basis;

            let margin_main = self
                .style(child)
                .margin_for_axis(main_axis, available_inner_width);
            let margin_cross = self
                .style(child)
                .margin_for_axis(cross_axis, available_inner_width);

            let mut child_cross_size;
            let mut child_main_size = updated_main_size + margin_main;
            let mut child_cross_mode;
            let mut child_main_mode = SizingMode::StretchFit;

            let start_auto = self.style(child).flex_start_margin_is_auto(cross_axis);
            let end_auto = self.style(child).flex_end_margin_is_auto(cross_axis);
            if !available_inner_cross_dim.is_nan()
                && !self.has_definite_length(
                    child,
                    dimension(cross_axis),
                    available_inner_cross_dim,
                )
                && sizing_mode_cross_dim == SizingMode::StretchFit
                && !(is_node_flex_wrap && main_axis_overflows)
                && self.resolve_child_alignment(node, child) == Align::Stretch
                && !start_auto
                && !end_auto
            {
                child_cross_size = available_inner_cross_dim;
                child_cross_mode = SizingMode::StretchFit;
            } else if !self.has_definite_length(
                child,
                dimension(cross_axis),
                available_inner_cross_dim,
            ) {
                child_cross_size = available_inner_cross_dim;
                child_cross_mode = if is_undefined(child_cross_size) {
                    SizingMode::MaxContent
                } else {
                    SizingMode::FitContent
                };
            } else {
                child_cross_size = self.resolved_dimension(
                    child,
                    dimension(cross_axis),
                    available_inner_cross_dim,
                ) + margin_cross;
                let is_loose_percentage_measurement =
                    self.nodes[child].processed_dimensions[dimension(cross_axis) as usize].unit
                        == style::Unit::Percent
                        && sizing_mode_cross_dim != SizingMode::StretchFit;
                child_cross_mode =
                    if is_undefined(child_cross_size) || is_loose_percentage_measurement {
                        SizingMode::MaxContent
                    } else {
                        SizingMode::StretchFit
                    };
            }

            self.constrain_max_size_for_mode(
                child,
                main_axis,
                available_inner_main_dim,
                available_inner_width,
                &mut child_main_mode,
                &mut child_main_size,
            );
            self.constrain_max_size_for_mode(
                child,
                cross_axis,
                available_inner_cross_dim,
                available_inner_width,
                &mut child_cross_mode,
                &mut child_cross_size,
            );

            let requires_stretch_layout =
                !self.has_definite_length(child, dimension(cross_axis), available_inner_cross_dim)
                    && self.resolve_child_alignment(node, child) == Align::Stretch
                    && !start_auto
                    && !end_auto;

            let (child_width, child_height) = if is_main_axis_row {
                (child_main_size, child_cross_size)
            } else {
                (child_cross_size, child_main_size)
            };
            let (child_width_mode, child_height_mode) = if is_main_axis_row {
                (child_main_mode, child_cross_mode)
            } else {
                (child_cross_mode, child_main_mode)
            };

            let is_layout_pass = perform_layout && !requires_stretch_layout;
            self.calculate_layout_internal(
                measure,
                child,
                child_width,
                child_height,
                child_width_mode,
                child_height_mode,
                available_inner_width,
                available_inner_height,
                is_layout_pass,
                depth,
            );
            let overflow =
                self.nodes[node].layout.had_overflow || self.nodes[child].layout.had_overflow;
            self.nodes[node].layout.had_overflow = overflow;
        }
        delta_free_space
    }

    fn distribute_free_space_first_pass(
        &self,
        line: &mut FlexLine,
        main_axis: FlexDirection,
        main_axis_owner_size: f32,
        available_inner_main_dim: f32,
        available_inner_width: f32,
    ) {
        let mut delta_free_space = 0.0f32;
        for &child in &line.items {
            let child_flex_basis = self.bound_axis_within_min_and_max(
                child,
                main_axis,
                self.nodes[child].layout.computed_flex_basis,
                main_axis_owner_size,
            );

            if line.layout.remaining_free_space < 0.0 {
                let flex_shrink_scaled_factor = -self.resolve_flex_shrink(child) * child_flex_basis;
                if is_defined(flex_shrink_scaled_factor) && flex_shrink_scaled_factor != 0.0 {
                    let base_main_size = child_flex_basis
                        + line.layout.remaining_free_space
                            / line.layout.total_flex_shrink_scaled_factors
                            * flex_shrink_scaled_factor;
                    let bound_main_size = self.bound_axis(
                        child,
                        main_axis,
                        base_main_size,
                        available_inner_main_dim,
                        available_inner_width,
                    );
                    if is_defined(base_main_size)
                        && is_defined(bound_main_size)
                        && base_main_size != bound_main_size
                    {
                        delta_free_space += bound_main_size - child_flex_basis;
                        line.layout.total_flex_shrink_scaled_factors -= -self
                            .resolve_flex_shrink(child)
                            * self.nodes[child].layout.computed_flex_basis;
                    }
                }
            } else if is_defined(line.layout.remaining_free_space)
                && line.layout.remaining_free_space > 0.0
            {
                let flex_grow_factor = self.resolve_flex_grow(child);
                if is_defined(flex_grow_factor) && flex_grow_factor != 0.0 {
                    let base_main_size = child_flex_basis
                        + line.layout.remaining_free_space / line.layout.total_flex_grow_factors
                            * flex_grow_factor;
                    let bound_main_size = self.bound_axis(
                        child,
                        main_axis,
                        base_main_size,
                        available_inner_main_dim,
                        available_inner_width,
                    );
                    if is_defined(base_main_size)
                        && is_defined(bound_main_size)
                        && base_main_size != bound_main_size
                    {
                        delta_free_space += bound_main_size - child_flex_basis;
                        line.layout.total_flex_grow_factors -= flex_grow_factor;
                    }
                }
            }
        }
        line.layout.remaining_free_space -= delta_free_space;
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_flexible_length(
        &mut self,
        measure: &mut dyn Measure,
        node: usize,
        line: &mut FlexLine,
        main_axis: FlexDirection,
        cross_axis: FlexDirection,
        main_axis_owner_size: f32,
        available_inner_main_dim: f32,
        available_inner_cross_dim: f32,
        available_inner_width: f32,
        available_inner_height: f32,
        main_axis_overflows: bool,
        sizing_mode_cross_dim: SizingMode,
        perform_layout: bool,
        depth: u32,
    ) {
        let original_free_space = line.layout.remaining_free_space;
        self.distribute_free_space_first_pass(
            line,
            main_axis,
            main_axis_owner_size,
            available_inner_main_dim,
            available_inner_width,
        );
        let distributed_free_space = self.distribute_free_space_second_pass(
            measure,
            line,
            node,
            main_axis,
            cross_axis,
            main_axis_owner_size,
            available_inner_main_dim,
            available_inner_cross_dim,
            available_inner_width,
            available_inner_height,
            main_axis_overflows,
            sizing_mode_cross_dim,
            perform_layout,
            depth,
        );
        line.layout.remaining_free_space = original_free_space - distributed_free_space;
    }

    #[allow(clippy::too_many_arguments)]
    fn justify_main_axis(
        &mut self,
        node: usize,
        line: &mut FlexLine,
        main_axis: FlexDirection,
        cross_axis: FlexDirection,
        sizing_mode_main_dim: SizingMode,
        sizing_mode_cross_dim: SizingMode,
        main_axis_owner_size: f32,
        owner_width: f32,
        available_inner_main_dim: f32,
        available_inner_cross_dim: f32,
        available_inner_width: f32,
        perform_layout: bool,
    ) {
        let style = self.style(node).clone();
        let leading_padding_and_border_main =
            style.flex_start_padding_and_border(main_axis, owner_width);
        let trailing_padding_and_border_main =
            style.flex_end_padding_and_border(main_axis, owner_width);
        let gap = style.gap_for_axis(main_axis, available_inner_main_dim);

        if sizing_mode_main_dim == SizingMode::FitContent && line.layout.remaining_free_space > 0.0
        {
            let min_dim = style.min_dimensions[dimension(main_axis) as usize];
            let resolved_min = min_dim.resolve(main_axis_owner_size);
            if min_dim.is_defined() && is_defined(resolved_min) {
                let min_available_main_dim = resolved_min
                    - leading_padding_and_border_main
                    - trailing_padding_and_border_main;
                let occupied_space_by_child_nodes =
                    available_inner_main_dim - line.layout.remaining_free_space;
                line.layout.remaining_free_space =
                    max_or_defined(0.0, min_available_main_dim - occupied_space_by_child_nodes);
            } else {
                line.layout.remaining_free_space = 0.0;
            }
        }

        let mut leading_main_dim = 0.0f32;
        let mut between_main_dim = gap;
        let justify_content = if line.layout.remaining_free_space >= 0.0 {
            style.justify_content
        } else {
            fallback_justify(style.justify_content)
        };

        if line.number_of_auto_margins == 0 {
            let count = line.items.len();
            match justify_content {
                Justify::Center => leading_main_dim = line.layout.remaining_free_space / 2.0,
                Justify::FlexEnd => leading_main_dim = line.layout.remaining_free_space,
                Justify::SpaceBetween => {
                    if count > 1 {
                        between_main_dim += line.layout.remaining_free_space / (count - 1) as f32;
                    }
                }
                Justify::SpaceEvenly => {
                    leading_main_dim = line.layout.remaining_free_space / (count + 1) as f32;
                    between_main_dim += leading_main_dim;
                }
                Justify::SpaceAround => {
                    leading_main_dim = 0.5 * line.layout.remaining_free_space / count as f32;
                    between_main_dim += leading_main_dim * 2.0;
                }
                Justify::FlexStart => {}
            }
        }

        line.layout.main_dim = leading_padding_and_border_main + leading_main_dim;
        line.layout.cross_dim = 0.0;

        let mut max_ascent_for_current_line = 0.0f32;
        let mut max_descent_for_current_line = 0.0f32;
        let is_node_baseline_layout = self.is_baseline_layout(node);
        let last = line.items.last().copied();
        for index in 0..line.items.len() {
            let child = line.items[index];
            if self.style(child).flex_start_margin_is_auto(main_axis)
                && line.layout.remaining_free_space > 0.0
            {
                line.layout.main_dim +=
                    line.layout.remaining_free_space / line.number_of_auto_margins as f32;
            }

            if perform_layout {
                let edge = flex_start_edge(main_axis);
                let value = self.position(child, edge) + line.layout.main_dim;
                self.set_position_value(child, edge, value);
            }

            if Some(child) != last {
                line.layout.main_dim += between_main_dim;
            }

            if self.style(child).flex_end_margin_is_auto(main_axis)
                && line.layout.remaining_free_space > 0.0
            {
                line.layout.main_dim +=
                    line.layout.remaining_free_space / line.number_of_auto_margins as f32;
            }

            let can_skip_flex = !perform_layout && sizing_mode_cross_dim == SizingMode::StretchFit;
            if can_skip_flex {
                line.layout.main_dim += self
                    .style(child)
                    .margin_for_axis(main_axis, available_inner_width)
                    + self.nodes[child].layout.computed_flex_basis;
                line.layout.cross_dim = available_inner_cross_dim;
            } else {
                line.layout.main_dim +=
                    self.dimension_with_margin(child, main_axis, available_inner_width);

                if is_node_baseline_layout {
                    let ascent = self.calculate_baseline(child)
                        + self
                            .style(child)
                            .flex_start_margin(FlexDirection::Column, available_inner_width);
                    let descent = self.measured(child, Dimension::Height)
                        + self
                            .style(child)
                            .margin_for_axis(FlexDirection::Column, available_inner_width)
                        - ascent;
                    max_ascent_for_current_line =
                        max_or_defined(max_ascent_for_current_line, ascent);
                    max_descent_for_current_line =
                        max_or_defined(max_descent_for_current_line, descent);
                } else {
                    line.layout.cross_dim = max_or_defined(
                        line.layout.cross_dim,
                        self.dimension_with_margin(child, cross_axis, available_inner_width),
                    );
                }
            }
        }
        line.layout.main_dim += trailing_padding_and_border_main;

        if is_node_baseline_layout {
            line.layout.cross_dim = max_ascent_for_current_line + max_descent_for_current_line;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn calculate_flex_line(
        &mut self,
        node: usize,
        owner_width: f32,
        main_axis_owner_size: f32,
        available_inner_width: f32,
        available_inner_main_dim: f32,
        start: &mut usize,
        line_count: usize,
    ) -> FlexLine {
        let mut items = Vec::new();
        let mut size_consumed = 0.0f32;
        let mut total_flex_grow_factors = 0.0f32;
        let mut total_flex_shrink_scaled_factors = 0.0f32;
        let mut number_of_auto_margins = 0;
        let mut first_element_in_line = None;
        let mut size_consumed_including_min_constraint = 0.0f32;
        let main_axis = self.style(node).flex_direction;
        let is_node_flex_wrap = self.style(node).flex_wrap != FlexWrap::NoWrap;
        let gap = self
            .style(node)
            .gap_for_axis(main_axis, available_inner_main_dim);
        let _ = owner_width;

        let children = self.nodes[node].children.clone();
        while *start < children.len() {
            let child = children[*start];
            if self.style(child).display == Display::None || self.is_absolute(child) {
                *start += 1;
                continue;
            }
            if first_element_in_line.is_none() {
                first_element_in_line = Some(child);
            }
            if self.style(child).flex_start_margin_is_auto(main_axis) {
                number_of_auto_margins += 1;
            }
            if self.style(child).flex_end_margin_is_auto(main_axis) {
                number_of_auto_margins += 1;
            }

            self.nodes[child].line_index = line_count;
            let child_margin_main_axis = self
                .style(child)
                .margin_for_axis(main_axis, available_inner_width);
            let child_leading_gap_main_axis = if first_element_in_line == Some(child) {
                0.0
            } else {
                gap
            };
            let flex_basis_with_min_and_max_constraints = self.bound_axis_within_min_and_max(
                child,
                main_axis,
                self.nodes[child].layout.computed_flex_basis,
                main_axis_owner_size,
            );

            if size_consumed_including_min_constraint
                + flex_basis_with_min_and_max_constraints
                + child_margin_main_axis
                + child_leading_gap_main_axis
                > available_inner_main_dim
                && is_node_flex_wrap
                && !items.is_empty()
            {
                break;
            }

            size_consumed_including_min_constraint += flex_basis_with_min_and_max_constraints
                + child_margin_main_axis
                + child_leading_gap_main_axis;
            size_consumed += flex_basis_with_min_and_max_constraints
                + child_margin_main_axis
                + child_leading_gap_main_axis;

            if self.is_node_flexible(child) {
                total_flex_grow_factors += self.resolve_flex_grow(child);
                total_flex_shrink_scaled_factors +=
                    -self.resolve_flex_shrink(child) * self.nodes[child].layout.computed_flex_basis;
            }
            items.push(child);
            *start += 1;
        }

        if total_flex_grow_factors > 0.0 && total_flex_grow_factors < 1.0 {
            total_flex_grow_factors = 1.0;
        }
        if total_flex_shrink_scaled_factors > 0.0 && total_flex_shrink_scaled_factors < 1.0 {
            total_flex_shrink_scaled_factors = 1.0;
        }

        FlexLine {
            items,
            size_consumed,
            number_of_auto_margins,
            layout: LineLayout {
                total_flex_grow_factors,
                total_flex_shrink_scaled_factors,
                ..LineLayout::default()
            },
        }
    }

    // ── The algorithm ───────────────────────────────────────────────────────────────────

    #[allow(clippy::too_many_arguments)]
    fn calculate_layout_impl(
        &mut self,
        measure: &mut dyn Measure,
        node: usize,
        available_width: f32,
        available_height: f32,
        width_mode: SizingMode,
        height_mode: SizingMode,
        owner_width: f32,
        owner_height: f32,
        perform_layout: bool,
        depth: u32,
    ) {
        let style = self.style(node).clone();
        let margin_row_leading = style.inline_start_margin(FlexDirection::Row, owner_width);
        let margin_row_trailing = style.inline_end_margin(FlexDirection::Row, owner_width);
        let margin_column_leading = style.inline_start_margin(FlexDirection::Column, owner_width);
        let margin_column_trailing = style.inline_end_margin(FlexDirection::Column, owner_width);
        {
            let layout = &mut self.nodes[node].layout;
            layout.margin[PhysicalEdge::Left as usize] = margin_row_leading;
            layout.margin[PhysicalEdge::Right as usize] = margin_row_trailing;
            layout.margin[PhysicalEdge::Top as usize] = margin_column_leading;
            layout.margin[PhysicalEdge::Bottom as usize] = margin_column_trailing;
            layout.border[PhysicalEdge::Left as usize] =
                style.inline_start_border(FlexDirection::Row);
            layout.border[PhysicalEdge::Right as usize] =
                style.inline_end_border(FlexDirection::Row);
            layout.border[PhysicalEdge::Top as usize] =
                style.inline_start_border(FlexDirection::Column);
            layout.border[PhysicalEdge::Bottom as usize] =
                style.inline_end_border(FlexDirection::Column);
            layout.padding[PhysicalEdge::Left as usize] =
                style.inline_start_padding(FlexDirection::Row, owner_width);
            layout.padding[PhysicalEdge::Right as usize] =
                style.inline_end_padding(FlexDirection::Row, owner_width);
            layout.padding[PhysicalEdge::Top as usize] =
                style.inline_start_padding(FlexDirection::Column, owner_width);
            layout.padding[PhysicalEdge::Bottom as usize] =
                style.inline_end_padding(FlexDirection::Column, owner_width);
        }
        let margin_axis_row = margin_row_leading + margin_row_trailing;
        let margin_axis_column = margin_column_leading + margin_column_trailing;

        if self.nodes[node].has_measure {
            self.measure_node_with_measure_func(
                measure,
                node,
                available_width - margin_axis_row,
                available_height - margin_axis_column,
                width_mode,
                height_mode,
                owner_width,
                owner_height,
            );
            return;
        }

        let child_count = self.nodes[node].children.len();
        if child_count == 0 {
            self.measure_node_without_children(
                node,
                available_width - margin_axis_row,
                available_height - margin_axis_column,
                width_mode,
                height_mode,
                owner_width,
                owner_height,
            );
            return;
        }

        if !perform_layout
            && self.measure_node_with_fixed_size(
                node,
                available_width - margin_axis_row,
                available_height - margin_axis_column,
                width_mode,
                height_mode,
                owner_width,
                owner_height,
            )
        {
            return;
        }

        self.nodes[node].layout.had_overflow = false;

        // STEP 1: values for the rest of the algorithm.
        let main_axis = style.flex_direction;
        let cross_axis = cross_direction(main_axis);
        let is_main_axis_row = is_row(main_axis);
        let is_node_flex_wrap = style.flex_wrap != FlexWrap::NoWrap;

        let main_axis_owner_size = if is_main_axis_row {
            owner_width
        } else {
            owner_height
        };
        let cross_axis_owner_size = if is_main_axis_row {
            owner_height
        } else {
            owner_width
        };

        let padding_and_border_axis_main =
            self.padding_and_border_for_axis(node, main_axis, owner_width);
        let padding_and_border_axis_cross =
            self.padding_and_border_for_axis(node, cross_axis, owner_width);
        let leading_padding_and_border_cross =
            style.flex_start_padding_and_border(cross_axis, owner_width);

        let mut sizing_mode_main_dim = if is_main_axis_row {
            width_mode
        } else {
            height_mode
        };
        let sizing_mode_cross_dim = if is_main_axis_row {
            height_mode
        } else {
            width_mode
        };

        let padding_and_border_axis_row = if is_main_axis_row {
            padding_and_border_axis_main
        } else {
            padding_and_border_axis_cross
        };
        let padding_and_border_axis_column = if is_main_axis_row {
            padding_and_border_axis_cross
        } else {
            padding_and_border_axis_main
        };

        // STEP 2: available size in the main and cross directions.
        let available_inner_width = self.calculate_available_inner_dimension(
            node,
            Dimension::Width,
            available_width - margin_axis_row,
            padding_and_border_axis_row,
            owner_width,
        );
        let available_inner_height = self.calculate_available_inner_dimension(
            node,
            Dimension::Height,
            available_height - margin_axis_column,
            padding_and_border_axis_column,
            owner_height,
        );

        let mut available_inner_main_dim = if is_main_axis_row {
            available_inner_width
        } else {
            available_inner_height
        };
        let available_inner_cross_dim = if is_main_axis_row {
            available_inner_height
        } else {
            available_inner_width
        };

        // STEP 3: flex basis of each item.
        let mut total_main_dim = 0.0f32;
        total_main_dim += self.compute_flex_basis_for_children(
            measure,
            node,
            available_inner_width,
            available_inner_height,
            width_mode,
            height_mode,
            main_axis,
            perform_layout,
            depth,
        );
        if child_count > 1 {
            total_main_dim +=
                style.gap_for_axis(main_axis, available_inner_main_dim) * (child_count - 1) as f32;
        }

        let main_axis_overflows = sizing_mode_main_dim != SizingMode::MaxContent
            && total_main_dim > available_inner_main_dim;

        if is_node_flex_wrap
            && main_axis_overflows
            && sizing_mode_main_dim == SizingMode::FitContent
        {
            sizing_mode_main_dim = SizingMode::StretchFit;
        }

        // STEP 4: collect the items into flex lines.
        let mut start = 0usize;
        let mut line_count = 0usize;
        let mut total_line_cross_dim = 0.0f32;
        let cross_axis_gap = style.gap_for_axis(cross_axis, available_inner_cross_dim);
        let mut max_line_main_dim = 0.0f32;

        while start < child_count {
            let mut line = self.calculate_flex_line(
                node,
                owner_width,
                main_axis_owner_size,
                available_inner_width,
                available_inner_main_dim,
                &mut start,
                line_count,
            );

            let can_skip_flex = !perform_layout && sizing_mode_cross_dim == SizingMode::StretchFit;

            // STEP 5: resolve the flexible lengths on the main axis.
            let mut size_based_on_content = false;
            if sizing_mode_main_dim != SizingMode::StretchFit {
                let min_inner_width = self.resolved_min(node, Dimension::Width, owner_width)
                    - padding_and_border_axis_row;
                let max_inner_width = self.resolved_max(node, Dimension::Width, owner_width)
                    - padding_and_border_axis_row;
                let min_inner_height = self.resolved_min(node, Dimension::Height, owner_height)
                    - padding_and_border_axis_column;
                let max_inner_height = self.resolved_max(node, Dimension::Height, owner_height)
                    - padding_and_border_axis_column;
                let min_inner_main_dim = if is_main_axis_row {
                    min_inner_width
                } else {
                    min_inner_height
                };
                let max_inner_main_dim = if is_main_axis_row {
                    max_inner_width
                } else {
                    max_inner_height
                };

                if is_defined(min_inner_main_dim) && line.size_consumed < min_inner_main_dim {
                    available_inner_main_dim = min_inner_main_dim;
                } else if is_defined(max_inner_main_dim) && line.size_consumed > max_inner_main_dim
                {
                    available_inner_main_dim = max_inner_main_dim;
                } else {
                    let node_flex_grow = self.resolve_flex_grow(node);
                    if (is_defined(line.layout.total_flex_grow_factors)
                        && line.layout.total_flex_grow_factors == 0.0)
                        || (is_defined(node_flex_grow) && node_flex_grow == 0.0)
                    {
                        available_inner_main_dim = line.size_consumed;
                    }
                    size_based_on_content = true;
                }
            }

            if !size_based_on_content && is_defined(available_inner_main_dim) {
                line.layout.remaining_free_space = available_inner_main_dim - line.size_consumed;
            } else if line.size_consumed < 0.0 {
                line.layout.remaining_free_space = -line.size_consumed;
            }

            if !can_skip_flex {
                self.resolve_flexible_length(
                    measure,
                    node,
                    &mut line,
                    main_axis,
                    cross_axis,
                    main_axis_owner_size,
                    available_inner_main_dim,
                    available_inner_cross_dim,
                    available_inner_width,
                    available_inner_height,
                    main_axis_overflows,
                    sizing_mode_cross_dim,
                    perform_layout,
                    depth,
                );
            }

            let overflow =
                self.nodes[node].layout.had_overflow || line.layout.remaining_free_space < 0.0;
            self.nodes[node].layout.had_overflow = overflow;

            // STEP 6: main-axis justification and cross-axis size.
            self.justify_main_axis(
                node,
                &mut line,
                main_axis,
                cross_axis,
                sizing_mode_main_dim,
                sizing_mode_cross_dim,
                main_axis_owner_size,
                owner_width,
                available_inner_main_dim,
                available_inner_cross_dim,
                available_inner_width,
                perform_layout,
            );

            let mut container_cross_axis = available_inner_cross_dim;
            if matches!(
                sizing_mode_cross_dim,
                SizingMode::MaxContent | SizingMode::FitContent
            ) {
                container_cross_axis = self.bound_axis(
                    node,
                    cross_axis,
                    line.layout.cross_dim + padding_and_border_axis_cross,
                    cross_axis_owner_size,
                    owner_width,
                ) - padding_and_border_axis_cross;
            }

            if !is_node_flex_wrap && sizing_mode_cross_dim == SizingMode::StretchFit {
                line.layout.cross_dim = available_inner_cross_dim;
            }

            if !is_node_flex_wrap {
                line.layout.cross_dim = self.bound_axis(
                    node,
                    cross_axis,
                    line.layout.cross_dim + padding_and_border_axis_cross,
                    cross_axis_owner_size,
                    owner_width,
                ) - padding_and_border_axis_cross;
            }

            // STEP 7: cross-axis alignment.
            if perform_layout {
                for index in 0..line.items.len() {
                    let child = line.items[index];
                    let mut leading_cross_dim = leading_padding_and_border_cross;
                    let align_item = self.resolve_child_alignment(node, child);
                    let start_auto = self.style(child).flex_start_margin_is_auto(cross_axis);
                    let end_auto = self.style(child).flex_end_margin_is_auto(cross_axis);

                    if align_item == Align::Stretch && !start_auto && !end_auto {
                        if !self.has_definite_length(
                            child,
                            dimension(cross_axis),
                            available_inner_cross_dim,
                        ) {
                            let mut child_main_size = self.measured(child, dimension(main_axis));
                            let mut child_cross_size = line.layout.cross_dim;
                            child_main_size += self
                                .style(child)
                                .margin_for_axis(main_axis, available_inner_width);

                            let mut child_main_mode = SizingMode::StretchFit;
                            let mut child_cross_mode = SizingMode::StretchFit;
                            self.constrain_max_size_for_mode(
                                child,
                                main_axis,
                                available_inner_main_dim,
                                available_inner_width,
                                &mut child_main_mode,
                                &mut child_main_size,
                            );
                            self.constrain_max_size_for_mode(
                                child,
                                cross_axis,
                                available_inner_cross_dim,
                                available_inner_width,
                                &mut child_cross_mode,
                                &mut child_cross_size,
                            );

                            let (child_width, child_height) = if is_main_axis_row {
                                (child_main_size, child_cross_size)
                            } else {
                                (child_cross_size, child_main_size)
                            };

                            let cross_axis_does_not_grow =
                                style.align_content != Align::Stretch && is_node_flex_wrap;
                            let child_width_mode = if is_undefined(child_width)
                                || (!is_main_axis_row && cross_axis_does_not_grow)
                            {
                                SizingMode::MaxContent
                            } else {
                                SizingMode::StretchFit
                            };
                            let child_height_mode = if is_undefined(child_height)
                                || (is_main_axis_row && cross_axis_does_not_grow)
                            {
                                SizingMode::MaxContent
                            } else {
                                SizingMode::StretchFit
                            };

                            self.calculate_layout_internal(
                                measure,
                                child,
                                child_width,
                                child_height,
                                child_width_mode,
                                child_height_mode,
                                available_inner_width,
                                available_inner_height,
                                true,
                                depth,
                            );
                        }
                    } else {
                        let remaining_cross_dim = container_cross_axis
                            - self.dimension_with_margin(child, cross_axis, available_inner_width);
                        if start_auto && end_auto {
                            leading_cross_dim += max_or_defined(0.0, remaining_cross_dim / 2.0);
                        } else if end_auto {
                        } else if start_auto {
                            leading_cross_dim += max_or_defined(0.0, remaining_cross_dim);
                        } else if align_item == Align::FlexStart {
                        } else if align_item == Align::Center {
                            leading_cross_dim += remaining_cross_dim / 2.0;
                        } else {
                            leading_cross_dim += remaining_cross_dim;
                        }
                    }
                    let edge = flex_start_edge(cross_axis);
                    let value =
                        self.position(child, edge) + total_line_cross_dim + leading_cross_dim;
                    self.set_position_value(child, edge, value);
                }
            }

            let applied_cross_gap = if line_count != 0 { cross_axis_gap } else { 0.0 };
            total_line_cross_dim += line.layout.cross_dim + applied_cross_gap;
            max_line_main_dim = max_or_defined(max_line_main_dim, line.layout.main_dim);
            line_count += 1;
        }

        // STEP 8: multi-line content alignment.
        if perform_layout && (is_node_flex_wrap || self.is_baseline_layout(node)) {
            self.align_lines(
                measure,
                node,
                &style,
                line_count,
                total_line_cross_dim,
                cross_axis_gap,
                sizing_mode_cross_dim,
                available_inner_width,
                available_inner_height,
                available_inner_cross_dim,
                padding_and_border_axis_cross,
                leading_padding_and_border_cross,
                cross_axis_owner_size,
                owner_height,
                owner_width,
                depth,
            );
        }

        // STEP 9: final dimensions.
        let width = self.bound_axis(
            node,
            FlexDirection::Row,
            available_width - margin_axis_row,
            owner_width,
            owner_width,
        );
        self.set_measured(node, Dimension::Width, width);
        let height = self.bound_axis(
            node,
            FlexDirection::Column,
            available_height - margin_axis_column,
            owner_height,
            owner_width,
        );
        self.set_measured(node, Dimension::Height, height);

        if matches!(
            sizing_mode_main_dim,
            SizingMode::MaxContent | SizingMode::FitContent
        ) {
            let value = self.bound_axis(
                node,
                main_axis,
                max_line_main_dim,
                main_axis_owner_size,
                owner_width,
            );
            self.set_measured(node, dimension(main_axis), value);
        }

        if matches!(
            sizing_mode_cross_dim,
            SizingMode::MaxContent | SizingMode::FitContent
        ) {
            let value = self.bound_axis(
                node,
                cross_axis,
                total_line_cross_dim + padding_and_border_axis_cross,
                cross_axis_owner_size,
                owner_width,
            );
            self.set_measured(node, dimension(cross_axis), value);
        }

        if perform_layout && style.flex_wrap == FlexWrap::WrapReverse {
            let children = self.nodes[node].children.clone();
            let edge = flex_start_edge(cross_axis);
            for child in children {
                if self.is_absolute(child) {
                    continue;
                }
                let value = self.measured(node, dimension(cross_axis))
                    - self.position(child, edge)
                    - self.measured(child, dimension(cross_axis));
                self.set_position_value(child, edge, value);
            }
        }

        if perform_layout {
            // STEP 10: trailing positions of the children.
            let needs_main_trailing = matches!(
                main_axis,
                FlexDirection::RowReverse | FlexDirection::ColumnReverse
            );
            if needs_main_trailing {
                let children = self.nodes[node].children.clone();
                for child in children {
                    if self.style(child).display == Display::None || self.is_absolute(child) {
                        continue;
                    }
                    let value = self.measured(node, dimension(main_axis))
                        - self.measured(child, dimension(main_axis))
                        - self.position(child, flex_start_edge(main_axis));
                    self.set_position_value(child, flex_end_edge(main_axis), value);
                }
            }
            // STEP 11: size and place the absolute children. Every node is a containing
            // block (no node is `static`), so a node lays out its own absolute children.
            self.layout_absolute_children(
                measure,
                node,
                if is_main_axis_row {
                    sizing_mode_main_dim
                } else {
                    sizing_mode_cross_dim
                },
                depth,
            );
        }
    }

    /// `layoutAbsoluteDescendants` for a node that is its children's containing block:
    /// lays out and places each displayed absolute child.
    fn layout_absolute_children(
        &mut self,
        measure: &mut dyn Measure,
        node: usize,
        width_mode: SizingMode,
        depth: u32,
    ) {
        let children = self.nodes[node].children.clone();
        for child in children {
            if self.style(child).display == Display::None || !self.is_absolute(child) {
                continue;
            }
            let style = self.style(node);
            let border_row = style.inline_start_border(FlexDirection::Row)
                + style.inline_end_border(FlexDirection::Row);
            let border_column = style.inline_start_border(FlexDirection::Column)
                + style.inline_end_border(FlexDirection::Column);
            let containing_width = self.measured(node, Dimension::Width) - border_row;
            let containing_height = self.measured(node, Dimension::Height) - border_column;
            self.layout_absolute_child(
                measure,
                node,
                child,
                containing_width,
                containing_height,
                width_mode,
                depth,
            );
            // The cross axis is never reversed, so only the main axis needs a trailing
            // position. Without insets the position stays relative to the parent.
            let main_axis = self.style(node).flex_direction;
            if matches!(
                main_axis,
                FlexDirection::RowReverse | FlexDirection::ColumnReverse
            ) {
                let value = self.measured(node, dimension(main_axis))
                    - self.measured(child, dimension(main_axis))
                    - self.position(child, flex_start_edge(main_axis));
                self.set_position_value(child, flex_end_edge(main_axis), value);
            }
        }
    }

    /// `layoutAbsoluteChild` for a child without insets or an aspect ratio: sizes it from
    /// its own width and height, or by its content within the containing block, then places
    /// it by the parent's justification and alignment.
    #[allow(clippy::too_many_arguments)]
    fn layout_absolute_child(
        &mut self,
        measure: &mut dyn Measure,
        node: usize,
        child: usize,
        containing_width: f32,
        containing_height: f32,
        width_mode: SizingMode,
        depth: u32,
    ) {
        let main_axis = self.style(node).flex_direction;
        let cross_axis = cross_direction(main_axis);
        let is_main_axis_row = is_row(main_axis);

        let mut child_width = UNDEFINED;
        let mut child_height = UNDEFINED;
        let margin_row = self
            .style(child)
            .margin_for_axis(FlexDirection::Row, containing_width);
        let margin_column = self
            .style(child)
            .margin_for_axis(FlexDirection::Column, containing_width);

        if self.has_definite_length(child, Dimension::Width, containing_width) {
            child_width =
                self.resolved_dimension(child, Dimension::Width, containing_width) + margin_row;
        }
        if self.has_definite_length(child, Dimension::Height, containing_height) {
            child_height = self.resolved_dimension(child, Dimension::Height, containing_height)
                + margin_column;
        }

        if is_undefined(child_width) || is_undefined(child_height) {
            let mut child_width_mode = if is_undefined(child_width) {
                SizingMode::MaxContent
            } else {
                SizingMode::StretchFit
            };
            let child_height_mode = if is_undefined(child_height) {
                SizingMode::MaxContent
            } else {
                SizingMode::StretchFit
            };
            // A column parent with a known width lets the content wrap to that width.
            if !is_main_axis_row
                && is_undefined(child_width)
                && width_mode != SizingMode::MaxContent
                && is_defined(containing_width)
                && containing_width > 0.0
            {
                child_width = containing_width;
                child_width_mode = SizingMode::FitContent;
            }
            self.calculate_layout_internal(
                measure,
                child,
                child_width,
                child_height,
                child_width_mode,
                child_height_mode,
                containing_width,
                containing_height,
                false,
                depth,
            );
            child_width = self.measured(child, Dimension::Width)
                + self
                    .style(child)
                    .margin_for_axis(FlexDirection::Row, containing_width);
            child_height = self.measured(child, Dimension::Height)
                + self
                    .style(child)
                    .margin_for_axis(FlexDirection::Column, containing_width);
        }

        self.calculate_layout_internal(
            measure,
            child,
            child_width,
            child_height,
            SizingMode::StretchFit,
            SizingMode::StretchFit,
            containing_width,
            containing_height,
            true,
            depth,
        );

        let main_place = match self.style(node).justify_content {
            Justify::FlexStart | Justify::SpaceBetween => Place::Start,
            Justify::FlexEnd => Place::End,
            Justify::Center | Justify::SpaceAround | Justify::SpaceEvenly => Place::Center,
        };
        self.place_absolute_child(node, child, main_axis, main_place, containing_width);

        let mut align = self.resolve_child_alignment(node, child);
        if self.style(node).flex_wrap == FlexWrap::WrapReverse {
            if align == Align::FlexEnd {
                align = Align::FlexStart;
            } else if align != Align::Center {
                align = Align::FlexEnd;
            }
        }
        let cross_place = match align {
            Align::FlexEnd => Place::End,
            Align::Center => Place::Center,
            _ => Place::Start,
        };
        self.place_absolute_child(node, child, cross_axis, cross_place, containing_width);
    }

    /// `setFlexStartLayoutPosition`, `setFlexEndLayoutPosition` and
    /// `setCenterLayoutPosition`: an absolute child's position on one axis, inside the
    /// parent's padding box.
    fn place_absolute_child(
        &mut self,
        node: usize,
        child: usize,
        axis: FlexDirection,
        place: Place,
        containing_width: f32,
    ) {
        let start = flex_start_edge(axis);
        let end = flex_end_edge(axis);
        let parent = &self.nodes[node].layout;
        let (border_start, border_end) =
            (parent.border[start as usize], parent.border[end as usize]);
        let (padding_start, padding_end) =
            (parent.padding[start as usize], parent.padding[end as usize]);
        let parent_size = self.measured(node, dimension(axis));
        let child_size = self.measured(child, dimension(axis));
        let child_style = self.style(child);
        let position = match place {
            Place::Start => {
                child_style.flex_start_margin(axis, containing_width) + border_start + padding_start
            }
            Place::End => {
                let flex_end_position =
                    border_end + child_style.flex_end_margin(axis, containing_width) + padding_end;
                parent_size - child_size - flex_end_position
            }
            Place::Center => {
                let content = parent_size - border_start - border_end - padding_start - padding_end;
                let outer = child_size + child_style.margin_for_axis(axis, containing_width);
                (content - outer) / 2.0
                    + border_start
                    + child_style.flex_start_margin(axis, containing_width)
                    + padding_start
            }
        };
        self.set_position_value(child, start, position);
    }

    #[allow(clippy::too_many_arguments)]
    fn align_lines(
        &mut self,
        measure: &mut dyn Measure,
        node: usize,
        style: &Style,
        line_count: usize,
        total_line_cross_dim: f32,
        cross_axis_gap: f32,
        sizing_mode_cross_dim: SizingMode,
        available_inner_width: f32,
        available_inner_height: f32,
        available_inner_cross_dim: f32,
        padding_and_border_axis_cross: f32,
        leading_padding_and_border_cross: f32,
        cross_axis_owner_size: f32,
        owner_height: f32,
        owner_width: f32,
        depth: u32,
    ) {
        let main_axis = style.flex_direction;
        let cross_axis = cross_direction(main_axis);
        let is_main_axis_row = is_row(main_axis);
        let mut lead_per_line = 0.0f32;
        let mut current_lead = leading_padding_and_border_cross;
        let mut extra_space_per_line = 0.0f32;

        let unclamped_cross_dim = if sizing_mode_cross_dim == SizingMode::StretchFit {
            available_inner_cross_dim + padding_and_border_axis_cross
        } else if self.has_definite_length(node, dimension(cross_axis), cross_axis_owner_size) {
            self.resolved_dimension(node, dimension(cross_axis), cross_axis_owner_size)
        } else {
            total_line_cross_dim + padding_and_border_axis_cross
        };
        let inner_cross_dim = self.bound_axis(
            node,
            cross_axis,
            unclamped_cross_dim,
            owner_height,
            owner_width,
        ) - padding_and_border_axis_cross;
        let remaining_align_content_dim = inner_cross_dim - total_line_cross_dim;
        let align_content = if remaining_align_content_dim >= 0.0 {
            style.align_content
        } else {
            fallback_align(style.align_content)
        };
        let lines = line_count as f32;
        match align_content {
            Align::FlexEnd => current_lead += remaining_align_content_dim,
            Align::Center => current_lead += remaining_align_content_dim / 2.0,
            Align::Stretch => extra_space_per_line = remaining_align_content_dim / lines,
            Align::SpaceAround => {
                current_lead += remaining_align_content_dim / (2.0 * lines);
                lead_per_line = remaining_align_content_dim / lines;
            }
            Align::SpaceEvenly => {
                current_lead += remaining_align_content_dim / (lines + 1.0);
                lead_per_line = remaining_align_content_dim / (lines + 1.0);
            }
            Align::SpaceBetween => {
                if line_count > 1 {
                    lead_per_line = remaining_align_content_dim / (lines - 1.0);
                }
            }
            Align::Auto | Align::FlexStart | Align::Baseline => {}
        }

        let children = self.nodes[node].children.clone();
        let mut end = 0usize;
        for i in 0..line_count {
            let start = end;
            let mut index = start;
            let mut line_height = 0.0f32;
            let mut max_ascent = 0.0f32;
            let mut max_descent = 0.0f32;
            while index < children.len() {
                let child = children[index];
                if self.style(child).display == Display::None || self.is_absolute(child) {
                    index += 1;
                    continue;
                }
                if self.nodes[child].line_index != i {
                    break;
                }
                if self.is_layout_dimension_defined(child, cross_axis) {
                    line_height = max_or_defined(
                        line_height,
                        self.measured(child, dimension(cross_axis))
                            + self
                                .style(child)
                                .margin_for_axis(cross_axis, available_inner_width),
                    );
                }
                if self.resolve_child_alignment(node, child) == Align::Baseline {
                    let ascent = self.calculate_baseline(child)
                        + self
                            .style(child)
                            .flex_start_margin(FlexDirection::Column, available_inner_width);
                    let descent = self.measured(child, Dimension::Height)
                        + self
                            .style(child)
                            .margin_for_axis(FlexDirection::Column, available_inner_width)
                        - ascent;
                    max_ascent = max_or_defined(max_ascent, ascent);
                    max_descent = max_or_defined(max_descent, descent);
                    line_height = max_or_defined(line_height, max_ascent + max_descent);
                }
                index += 1;
            }
            end = index;
            current_lead += if i != 0 { cross_axis_gap } else { 0.0 };
            line_height += extra_space_per_line;

            for &child in &children[start..end] {
                if self.style(child).display == Display::None || self.is_absolute(child) {
                    continue;
                }
                let edge = flex_start_edge(cross_axis);
                match self.resolve_child_alignment(node, child) {
                    Align::FlexStart => {
                        // Insets are not supported, so the flex-start position is zero.
                        self.set_position_value(child, edge, current_lead + 0.0);
                    }
                    Align::FlexEnd => {
                        let value = current_lead + line_height
                            - self
                                .style(child)
                                .flex_end_margin(cross_axis, available_inner_width)
                            - self.measured(child, dimension(cross_axis));
                        self.set_position_value(child, edge, value);
                    }
                    Align::Center => {
                        let child_height = self.measured(child, dimension(cross_axis));
                        self.set_position_value(
                            child,
                            edge,
                            current_lead + (line_height - child_height) / 2.0,
                        );
                    }
                    Align::Stretch => {
                        let value = current_lead
                            + self
                                .style(child)
                                .flex_start_margin(cross_axis, available_inner_width);
                        self.set_position_value(child, edge, value);
                        if !self.has_definite_length(
                            child,
                            dimension(cross_axis),
                            available_inner_cross_dim,
                        ) {
                            let child_width = if is_main_axis_row {
                                self.measured(child, Dimension::Width)
                                    + self
                                        .style(child)
                                        .margin_for_axis(main_axis, available_inner_width)
                            } else {
                                lead_per_line + line_height
                            };
                            let child_height = if !is_main_axis_row {
                                self.measured(child, Dimension::Height)
                                    + self
                                        .style(child)
                                        .margin_for_axis(cross_axis, available_inner_width)
                            } else {
                                lead_per_line + line_height
                            };
                            if !(inexact_equals(
                                child_width,
                                self.measured(child, Dimension::Width),
                            ) && inexact_equals(
                                child_height,
                                self.measured(child, Dimension::Height),
                            )) {
                                self.calculate_layout_internal(
                                    measure,
                                    child,
                                    child_width,
                                    child_height,
                                    SizingMode::StretchFit,
                                    SizingMode::StretchFit,
                                    available_inner_width,
                                    available_inner_height,
                                    true,
                                    depth,
                                );
                            }
                        }
                    }
                    Align::Baseline => {
                        let value = current_lead + max_ascent - self.calculate_baseline(child);
                        self.set_position_value(child, PhysicalEdge::Top, value);
                    }
                    Align::Auto | Align::SpaceBetween | Align::SpaceAround | Align::SpaceEvenly => {
                    }
                }
            }
            current_lead = current_lead + lead_per_line + line_height;
        }
    }

    /// Whether a cached measurement of a measured leaf can stand for a new request.
    #[allow(clippy::too_many_arguments)]
    fn can_use_cached_measurement(
        width_mode: SizingMode,
        available_width: f32,
        height_mode: SizingMode,
        available_height: f32,
        last: &CachedMeasurement,
        margin_row: f32,
        margin_column: f32,
    ) -> bool {
        if (is_defined(last.computed_height) && last.computed_height < 0.0)
            || (is_defined(last.computed_width) && last.computed_width < 0.0)
        {
            return false;
        }
        let effective_width = round_value_to_pixel_grid(available_width as f64, 1.0, false, false);
        let effective_height =
            round_value_to_pixel_grid(available_height as f64, 1.0, false, false);
        let effective_last_width =
            round_value_to_pixel_grid(last.available_width as f64, 1.0, false, false);
        let effective_last_height =
            round_value_to_pixel_grid(last.available_height as f64, 1.0, false, false);

        let has_same_width_spec =
            last.width_mode == width_mode && inexact_equals(effective_last_width, effective_width);
        let has_same_height_spec = last.height_mode == height_mode
            && inexact_equals(effective_last_height, effective_height);

        let size_is_exact_and_matches = |mode: SizingMode, size: f32, last_computed: f32| {
            mode == SizingMode::StretchFit && inexact_equals(size, last_computed)
        };
        let old_size_is_max_content_and_still_fits =
            |mode: SizingMode, size: f32, last_mode: SizingMode, last_computed: f32| {
                mode == SizingMode::FitContent
                    && last_mode == SizingMode::MaxContent
                    && (size >= last_computed || inexact_equals(size, last_computed))
            };
        let new_size_is_stricter_and_still_valid =
            |mode: SizingMode,
             size: f32,
             last_mode: SizingMode,
             last_size: f32,
             last_computed: f32| {
                last_mode == SizingMode::FitContent
                    && mode == SizingMode::FitContent
                    && is_defined(last_size)
                    && is_defined(size)
                    && is_defined(last_computed)
                    && last_size > size
                    && (last_computed <= size || inexact_equals(size, last_computed))
            };

        let width_is_compatible = has_same_width_spec
            || size_is_exact_and_matches(
                width_mode,
                available_width - margin_row,
                last.computed_width,
            )
            || old_size_is_max_content_and_still_fits(
                width_mode,
                available_width - margin_row,
                last.width_mode,
                last.computed_width,
            )
            || new_size_is_stricter_and_still_valid(
                width_mode,
                available_width - margin_row,
                last.width_mode,
                last.available_width,
                last.computed_width,
            );
        let height_is_compatible = has_same_height_spec
            || size_is_exact_and_matches(
                height_mode,
                available_height - margin_column,
                last.computed_height,
            )
            || old_size_is_max_content_and_still_fits(
                height_mode,
                available_height - margin_column,
                last.height_mode,
                last.computed_height,
            )
            || new_size_is_stricter_and_still_valid(
                height_mode,
                available_height - margin_column,
                last.height_mode,
                last.available_height,
                last.computed_height,
            );
        width_is_compatible && height_is_compatible
    }

    /// `calculateLayoutInternal`: lays out or measures a node unless a cached result applies.
    #[allow(clippy::too_many_arguments)]
    fn calculate_layout_internal(
        &mut self,
        measure: &mut dyn Measure,
        node: usize,
        available_width: f32,
        available_height: f32,
        width_mode: SizingMode,
        height_mode: SizingMode,
        owner_width: f32,
        owner_height: f32,
        perform_layout: bool,
        depth: u32,
    ) -> bool {
        let depth = depth + 1;
        let need_to_visit_node = (self.nodes[node].dirty
            && self.nodes[node].layout.generation_count != self.generation)
            || !self.nodes[node].layout.laid_out;

        if need_to_visit_node {
            let layout = &mut self.nodes[node].layout;
            layout.next_cached_measurements_index = 0;
            layout.cached_layout = CachedMeasurement::default();
        }

        enum Cached {
            None,
            Layout,
            Measurement(usize),
        }
        let mut cached = Cached::None;
        let layout = &self.nodes[node].layout;

        if self.nodes[node].has_measure {
            let margin_axis_row = self
                .style(node)
                .margin_for_axis(FlexDirection::Row, owner_width);
            let margin_axis_column = self
                .style(node)
                .margin_for_axis(FlexDirection::Column, owner_width);
            if Self::can_use_cached_measurement(
                width_mode,
                available_width,
                height_mode,
                available_height,
                &layout.cached_layout,
                margin_axis_row,
                margin_axis_column,
            ) {
                cached = Cached::Layout;
            } else {
                let entries = &layout.cached_measurements[..layout.next_cached_measurements_index];
                for (i, entry) in entries.iter().enumerate() {
                    if Self::can_use_cached_measurement(
                        width_mode,
                        available_width,
                        height_mode,
                        available_height,
                        entry,
                        margin_axis_row,
                        margin_axis_column,
                    ) {
                        cached = Cached::Measurement(i);
                        break;
                    }
                }
            }
        } else if perform_layout {
            let entry = &layout.cached_layout;
            if inexact_equals(entry.available_width, available_width)
                && inexact_equals(entry.available_height, available_height)
                && entry.width_mode == width_mode
                && entry.height_mode == height_mode
            {
                cached = Cached::Layout;
            }
        } else {
            let entries = &layout.cached_measurements[..layout.next_cached_measurements_index];
            for (i, entry) in entries.iter().enumerate() {
                if inexact_equals(entry.available_width, available_width)
                    && inexact_equals(entry.available_height, available_height)
                    && entry.width_mode == width_mode
                    && entry.height_mode == height_mode
                {
                    cached = Cached::Measurement(i);
                    break;
                }
            }
        }

        let cached_entry = match cached {
            Cached::None => None,
            Cached::Layout => Some(layout.cached_layout),
            Cached::Measurement(i) => Some(layout.cached_measurements[i]),
        };

        if let (false, Some(entry)) = (need_to_visit_node, cached_entry) {
            self.set_measured(node, Dimension::Width, entry.computed_width);
            self.set_measured(node, Dimension::Height, entry.computed_height);
        } else {
            self.calculate_layout_impl(
                measure,
                node,
                available_width,
                available_height,
                width_mode,
                height_mode,
                owner_width,
                owner_height,
                perform_layout,
                depth,
            );
            self.nodes[node].layout.laid_out = true;

            if cached_entry.is_none() {
                let measured_width = self.measured(node, Dimension::Width);
                let measured_height = self.measured(node, Dimension::Height);
                let layout = &mut self.nodes[node].layout;
                if layout.next_cached_measurements_index == MAX_CACHED_MEASUREMENTS {
                    layout.next_cached_measurements_index = 0;
                }
                let new_entry = CachedMeasurement {
                    available_width,
                    available_height,
                    width_mode,
                    height_mode,
                    computed_width: measured_width,
                    computed_height: measured_height,
                };
                if perform_layout {
                    layout.cached_layout = new_entry;
                } else {
                    let index = layout.next_cached_measurements_index;
                    layout.cached_measurements[index] = new_entry;
                    layout.next_cached_measurements_index += 1;
                }
            }
        }

        if perform_layout {
            let width = self.measured(node, Dimension::Width);
            let height = self.measured(node, Dimension::Height);
            self.nodes[node].layout.dimensions = [width, height];
            self.nodes[node].dirty = false;
        }

        self.nodes[node].layout.generation_count = self.generation;
        need_to_visit_node || cached_entry.is_none()
    }

    /// `calculateLayout`: lays out the tree under `root` for an owner of the given size
    /// (undefined for unconstrained), then rounds every box to whole cells.
    pub(crate) fn calculate_layout(
        &mut self,
        measure: &mut dyn Measure,
        root: usize,
        owner_width: f32,
        owner_height: f32,
    ) {
        self.generation += 1;
        self.process_dimensions(root);

        let (width, width_mode) = if self.has_definite_length(root, Dimension::Width, owner_width) {
            (
                self.resolved_dimension(root, Dimension::Width, owner_width)
                    + self
                        .style(root)
                        .margin_for_axis(FlexDirection::Row, owner_width),
                SizingMode::StretchFit,
            )
        } else if is_defined(self.resolved_max(root, Dimension::Width, owner_width)) {
            (
                self.resolved_max(root, Dimension::Width, owner_width),
                SizingMode::FitContent,
            )
        } else {
            let mode = if is_undefined(owner_width) {
                SizingMode::MaxContent
            } else {
                SizingMode::StretchFit
            };
            (owner_width, mode)
        };

        let (height, height_mode) =
            if self.has_definite_length(root, Dimension::Height, owner_height) {
                (
                    self.resolved_dimension(root, Dimension::Height, owner_height)
                        + self
                            .style(root)
                            .margin_for_axis(FlexDirection::Column, owner_width),
                    SizingMode::StretchFit,
                )
            } else if is_defined(self.resolved_max(root, Dimension::Height, owner_height)) {
                (
                    self.resolved_max(root, Dimension::Height, owner_height),
                    SizingMode::FitContent,
                )
            } else {
                let mode = if is_undefined(owner_height) {
                    SizingMode::MaxContent
                } else {
                    SizingMode::StretchFit
                };
                (owner_height, mode)
            };

        if self.calculate_layout_internal(
            measure,
            root,
            width,
            height,
            width_mode,
            height_mode,
            owner_width,
            owner_height,
            true,
            0,
        ) {
            self.set_initial_position(root, owner_width);
            self.round_layout_results_to_pixel_grid(root, 0.0, 0.0);
        }
    }

    fn round_layout_results_to_pixel_grid(
        &mut self,
        node: usize,
        absolute_left: f64,
        absolute_top: f64,
    ) {
        let layout = &self.nodes[node].layout;
        let node_left = layout.position[PhysicalEdge::Left as usize] as f64;
        let node_top = layout.position[PhysicalEdge::Top as usize] as f64;
        let node_width = layout.dimensions[Dimension::Width as usize] as f64;
        let node_height = layout.dimensions[Dimension::Height as usize] as f64;

        let absolute_node_left = absolute_left + node_left;
        let absolute_node_top = absolute_top + node_top;
        let absolute_node_right = absolute_node_left + node_width;
        let absolute_node_bottom = absolute_node_top + node_height;

        let text_rounding = self.nodes[node].has_measure;

        let left = round_value_to_pixel_grid(node_left, 1.0, false, text_rounding);
        let top = round_value_to_pixel_grid(node_top, 1.0, false, text_rounding);

        let has_fractional_width = !inexact_equals_f64(node_width % 1.0, 0.0)
            && !inexact_equals_f64(node_width % 1.0, 1.0);
        let has_fractional_height = !inexact_equals_f64(node_height % 1.0, 0.0)
            && !inexact_equals_f64(node_height % 1.0, 1.0);

        let width = round_value_to_pixel_grid(
            absolute_node_right,
            1.0,
            text_rounding && has_fractional_width,
            text_rounding && !has_fractional_width,
        ) - round_value_to_pixel_grid(absolute_node_left, 1.0, false, text_rounding);
        let height = round_value_to_pixel_grid(
            absolute_node_bottom,
            1.0,
            text_rounding && has_fractional_height,
            text_rounding && !has_fractional_height,
        ) - round_value_to_pixel_grid(absolute_node_top, 1.0, false, text_rounding);

        let layout = &mut self.nodes[node].layout;
        layout.position[PhysicalEdge::Left as usize] = left;
        layout.position[PhysicalEdge::Top as usize] = top;
        layout.dimensions = [width, height];

        let children = self.nodes[node].children.clone();
        for child in children {
            self.round_layout_results_to_pixel_grid(child, absolute_node_left, absolute_node_top);
        }
    }
}

/// `roundValueToPixelGrid`: rounds a coordinate to the cell grid, half up, unless asked to
/// round up or down.
pub(crate) fn round_value_to_pixel_grid(
    value: f64,
    point_scale_factor: f64,
    force_ceil: bool,
    force_floor: bool,
) -> f32 {
    let mut scaled_value = value * point_scale_factor;
    let mut fractial = scaled_value % 1.0;
    if fractial < 0.0 {
        fractial += 1.0;
    }
    if inexact_equals_f64(fractial, 0.0) {
        scaled_value -= fractial;
    } else if inexact_equals_f64(fractial, 1.0) || force_ceil {
        scaled_value = scaled_value - fractial + 1.0;
    } else if force_floor {
        scaled_value -= fractial;
    } else {
        scaled_value = scaled_value - fractial
            + if !fractial.is_nan() && (fractial > 0.5 || inexact_equals_f64(fractial, 0.5)) {
                1.0
            } else {
                0.0
            };
    }
    if scaled_value.is_nan() || point_scale_factor.is_nan() {
        UNDEFINED
    } else {
        (scaled_value / point_scale_factor) as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounding_to_the_cell_grid_is_half_up_and_respects_forcing() {
        assert_eq!(round_value_to_pixel_grid(2.4, 1.0, false, false), 2.0);
        assert_eq!(round_value_to_pixel_grid(2.5, 1.0, false, false), 3.0);
        assert_eq!(round_value_to_pixel_grid(2.49996, 1.0, false, false), 3.0);
        assert_eq!(round_value_to_pixel_grid(2.1, 1.0, true, false), 3.0);
        assert_eq!(round_value_to_pixel_grid(2.9, 1.0, false, true), 2.0);
        assert_eq!(round_value_to_pixel_grid(-2.5, 1.0, false, false), -2.0);
        assert_eq!(round_value_to_pixel_grid(-2.6, 1.0, false, false), -3.0);
        assert!(round_value_to_pixel_grid(f64::NAN, 1.0, false, false).is_nan());
    }

    #[test]
    fn helpers_follow_cpp_semantics() {
        assert_eq!(max_or_defined(f32::NAN, 3.0), 3.0);
        assert_eq!(min_or_defined(2.0, f32::NAN), 2.0);
        assert!(inexact_equals(f32::NAN, f32::NAN));
        assert!(!optional_at_least(f32::NAN, 0.0));
        assert!(optional_at_least(0.0, 0.0));
    }
}
