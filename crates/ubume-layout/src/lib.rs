//! Box and Text element tree with a Yoga-subset layout engine, matching Ink's output.
//!
//! Build a tree of [`BoxNode`]s and [`TextNode`]s with the same props as Ink's `<Box>` and
//! `<Text>`, then [`render`] it to styled lines for a terminal of a given width, or
//! [`layout`] it to see where each box lands. The output is cell for cell what Ink 7's
//! `renderToString(element, {columns})` prints.
//!
//! The layout engine is a port of the flexbox algorithm of Yoga 3.2.1
//! (<https://github.com/facebook/yoga>, MIT licence, Copyright (c) Meta Platforms, Inc.
//! and affiliates). The drawing (text measurement and wrapping hooks, borders,
//! backgrounds, clipping and the cell buffer) follows Ink 7.1.0
//! (<https://github.com/vadimdemedes/ink>, MIT licence, Copyright (c) Vadim Demedes), with
//! the styling of chalk 5 and the cell tokenizing of `@alcalzone/ansi-tokenize` (both MIT).
//! Text width, wrapping, truncation and slicing come from `ubume_text`.

mod chalk;
mod element;
mod measure;
mod output;
mod render;
mod sanitize;
mod styled;
mod text_style;
mod yoga;

pub use element::{
    AlignContent, AlignItems, AlignSelf, BorderStyle, BoxChars, BoxNode, Dimension, Display,
    Element, FlexDirection, FlexWrap, JustifyContent, Number, Overflow, StaticNode, TextChild,
    TextNode, TextWrap, spacer,
};
pub use render::{Frame, LayoutBox, layout, live_layout, render, render_frame};

/// `renderToString`'s output as Ink returns it: the `<Static>` rows, then the live rows,
/// joined with line feeds and styled with SGR escape sequences. Empty when the content has
/// no height.
pub fn render_to_string(element: &Element, columns: usize) -> String {
    render::render_ansi(element, columns)
}
