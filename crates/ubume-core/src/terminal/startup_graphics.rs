//! Terminal image transport for the startup logo: the capability probe, kitty Unicode
//! placeholders and image uploads, and inline-image tiles spliced into frames. Pure: it
//! returns the bytes to write and never owns the terminal. A port of
//! `src/core/terminal/startupGraphics.ts`.
//!
//! The reference registers one channel per output stream and notifies React listeners when
//! the capabilities change. Here the caller owns the [`StartupGraphicsChannel`], writes the
//! query [`StartupGraphicsChannel::probe`] returns, feeds every terminal reply to
//! [`StartupGraphicsChannel::handle_reply`], and watches
//! [`StartupGraphicsChannel::revision`], which moves whenever the reference would notify.

use std::sync::{Arc, LazyLock};

use base64::Engine;
use indexmap::{IndexMap, IndexSet};
use regex::Regex;

pub use super::logo_renderer::{
    GraphicsCapabilities, LogoBackend, LogoMotion, NO_GRAPHICS, ResolvedLogoRenderer,
    effective_logo_renderer, logo_renderer_status, resolve_logo_renderer,
};
use crate::shared::startup_logo_dimensions::{LogoCellSize, STARTUP_LOGO_BASE_SIZE};

/// The kitty Unicode placeholder character; its foreground color names the image.
pub const KITTY_PLACEHOLDER: char = '\u{10eeee}';

/// The first 48 entries of kitty's row/column diacritics (`gen/rowcolumn-diacritics.txt`).
/// A placeholder's row and column are encoded by index into this table.
const DIACRITICS: [u32; 48] = [
    0x305, 0x30d, 0x30e, 0x310, 0x312, 0x33d, 0x33e, 0x33f, 0x346, 0x34a, 0x34b, 0x34c, 0x350,
    0x351, 0x352, 0x357, 0x35b, 0x363, 0x364, 0x365, 0x366, 0x367, 0x368, 0x369, 0x36a, 0x36b,
    0x36c, 0x36d, 0x36e, 0x36f, 0x483, 0x484, 0x485, 0x486, 0x487, 0x592, 0x593, 0x594, 0x595,
    0x597, 0x598, 0x599, 0x59c, 0x59d, 0x59e, 0x59f, 0x5a0, 0x5a1,
];

/// Largest placeholder row or column index this encoder can address.
pub const KITTY_MAX_PLACEHOLDER_CELLS: u32 = DIACRITICS.len() as u32;

/// The probe written once at startup: a kitty graphics query, XTVERSION, primary device
/// attributes, the cell size in pixels, the background color and iTerm2's cell size and
/// capabilities.
pub const STARTUP_GRAPHICS_QUERY: &str = "\x1b_Ga=q,i=314159,s=1,v=1,f=24,t=d;AAAA\x1b\\\x1b[>q\x1b[c\x1b[16t\x1b]11;?\x07\x1b]1337;ReportCellSize\x07\x1b]1337;Capabilities\x07";

/// Total bytes of staged images a channel keeps.
const MAX_CHANNEL_BYTES: usize = 16 * 1024 * 1024;

fn diacritic(index: u32) -> char {
    char::from_u32(DIACRITICS[index as usize]).unwrap_or(KITTY_PLACEHOLDER)
}

fn placeholder_row(row: u32, columns: u32) -> String {
    let mut text = String::new();
    for column in 0..columns {
        text.push(KITTY_PLACEHOLDER);
        text.push(diacritic(row));
        text.push(diacritic(column));
    }
    text
}

/// One row of kitty placeholders for image row `row`, `columns` cells wide. Each cell is the
/// placeholder followed by the row and column diacritics. The image id is carried by the
/// foreground color the caller draws it in, not by the text.
///
/// Fails when the row or the width is outside the diacritic table.
pub fn kitty_placeholder_row(_id: u32, row: u32, columns: u32) -> Result<String, String> {
    if row >= KITTY_MAX_PLACEHOLDER_CELLS || columns > KITTY_MAX_PLACEHOLDER_CELLS {
        return Err(format!(
            "Kitty placeholder {columns}x{row} exceeds the diacritic table"
        ));
    }
    Ok(placeholder_row(row, columns))
}

/// Standard padded base64, the encoding every image protocol here carries its bytes in.
pub fn image_base64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// The kitty commands that upload `png` as image `id` (base64 in 4096-byte chunks, direct
/// transmission only) followed by its virtual placement for `size`.
pub fn kitty_image_commands(id: u32, png: &[u8], size: LogoCellSize) -> String {
    let data = image_base64(png);
    let mut result = String::new();
    let mut offset = 0;
    while offset < data.len() {
        let end = (offset + 4096).min(data.len());
        let more = u8::from(offset + 4096 < data.len());
        result.push_str("\x1b_G");
        if offset == 0 {
            result.push_str(&format!("a=t,t=d,f=100,i={id},q=2,m={more}"));
        } else {
            result.push_str(&format!("m={more}"));
        }
        result.push(';');
        result.push_str(&data[offset..end]);
        result.push_str("\x1b\\");
        offset += 4096;
    }
    result + &kitty_placement_command(id, size)
}

/// A virtual placement for Unicode placeholders. The explicit placement id makes a repeated
/// command replace the placement instead of adding another one.
pub fn kitty_placement_command(id: u32, size: LogoCellSize) -> String {
    format!(
        "\x1b_Ga=p,U=1,i={id},p=1,c={},r={},q=2\x1b\\",
        size.columns, size.rows
    )
}

/// Wraps graphics data in tmux's passthrough sequence when output goes through tmux.
pub fn graphics_passthrough(data: &str, tmux: bool) -> String {
    if tmux && !data.is_empty() {
        format!("\x1bPtmux;{}\x1b\\", data.replace('\x1b', "\x1b\x1b"))
    } else {
        data.to_string()
    }
}

/// The 24-bit foreground escape whose color names image `id`.
pub fn image_color_escape(id: u32) -> String {
    format!("\x1b[38;2;{};{};{}m", id >> 16, (id >> 8) & 255, id & 255)
}

/// How a channel was created.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StartupGraphicsOptions {
    /// Output passes through tmux: commands are wrapped for passthrough.
    pub tmux: bool,
    /// Never probe (GNU screen, dumb terminals, screen readers).
    pub disabled: bool,
}

fn pattern(source: &str) -> Regex {
    Regex::new(source).unwrap_or_else(|error| panic!("invalid pattern {source}: {error}"))
}

static KITTY_OK: LazyLock<Regex> = LazyLock::new(|| pattern(r"\x1b_Gi=314159;OK\x1b\\"));
static KITTY_VERSION: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?i-u:kitty)\(?([0-9.]+)"));
static SIXEL_ATTRIBUTE: LazyLock<Regex> = LazyLock::new(|| pattern(r"\x1b\[\?[0-9;]*;4(?:;|c)"));
static CAPABILITIES: LazyLock<Regex> = LazyLock::new(|| pattern(r"Capabilities=([A-Za-z0-9]+)"));
static FEATURE: LazyLock<Regex> = LazyLock::new(|| pattern(r"[A-Z][a-z]*[0-9]*"));
static IDENTITY: LazyLock<Regex> = LazyLock::new(|| pattern(r"\x1bP>\|([^\x1b]+)"));
static INLINE_IDENTITY: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?i-u:iTerm2|WezTerm)"));
static CELL_PIXELS: LazyLock<Regex> = LazyLock::new(|| pattern(r"\x1b\[6;([0-9]+);([0-9]+)t"));
static ITERM_CELLS: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"ReportCellSize=([0-9.]+);([0-9.]+)(?:;([0-9.]+))?"));
static BACKGROUND: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"(?i-u:\x1b\]11;rgb:([a-f0-9]{2,4})/([a-f0-9]{2,4})/([a-f0-9]{2,4}))")
});
static SCREEN_CHANGE: LazyLock<Regex> = LazyLock::new(|| pattern(r"\x1b\[\?1049[hl]|\x1b\[[23]J"));

/// `Number(text)` for a run of digits and dots: empty is 0, a malformed number is NaN.
fn js_number(text: &str) -> f64 {
    if text.is_empty() {
        return 0.0;
    }
    text.parse::<f64>().unwrap_or(f64::NAN)
}

/// The background reply's channel scaled to 0–255, as two lowercase hex digits.
fn background_channel(hex: &str) -> String {
    let value = u32::from_str_radix(hex, 16).unwrap_or(0) as f64;
    let max = 16f64.powi(hex.len() as i32) - 1.0;
    let scaled = ubume_text::js::round(value * 255.0 / max);
    format!("{:02x}", scaled as u32)
}

/// One terminal's startup image transport. Image ids belong to this channel; only these ids
/// are deleted on shutdown.
#[derive(Debug, Clone)]
pub struct StartupGraphicsChannel {
    options: StartupGraphicsOptions,
    capabilities: GraphicsCapabilities,
    revision: u64,
    probed: bool,
    disposed: bool,
    transmitted: IndexSet<u32>,
    pending: IndexMap<u32, Arc<[u8]>>,
    retained: IndexMap<u32, Arc<[u8]>>,
    inline: IndexMap<u32, Arc<[String]>>,
    sizes: IndexMap<u32, LogoCellSize>,
    asset_bytes: IndexMap<u32, usize>,
    /// Images whose placeholders the latest full logo frame drew.
    on_screen: IndexSet<u32>,
}

impl StartupGraphicsChannel {
    /// A channel with nothing confirmed yet.
    pub fn new(options: StartupGraphicsOptions) -> StartupGraphicsChannel {
        StartupGraphicsChannel {
            options,
            capabilities: GraphicsCapabilities {
                multiplexed: Some(options.tmux),
                ..NO_GRAPHICS
            },
            revision: 0,
            probed: false,
            disposed: false,
            transmitted: IndexSet::new(),
            pending: IndexMap::new(),
            retained: IndexMap::new(),
            inline: IndexMap::new(),
            sizes: IndexMap::new(),
            asset_bytes: IndexMap::new(),
            on_screen: IndexSet::new(),
        }
    }

    /// What the terminal has confirmed so far.
    pub fn capabilities(&self) -> &GraphicsCapabilities {
        &self.capabilities
    }

    /// Moves each time the reference would notify its listeners: after every reply handled
    /// and when a raster failure is latched.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    fn wrap(&self, data: &str) -> String {
        graphics_passthrough(data, self.options.tmux)
    }

    fn size_of(&self, id: u32) -> LogoCellSize {
        self.sizes
            .get(&id)
            .copied()
            .unwrap_or(STARTUP_LOGO_BASE_SIZE)
    }

    /// The query to write to the terminal, or `None` when no probe should be sent. The first
    /// call (`refresh` false) probes once; later `refresh` calls (after a resize) probe
    /// again, but only once the first probe was sent.
    pub fn probe(&mut self, refresh: bool) -> Option<String> {
        if (refresh && !self.probed)
            || (self.probed && !refresh)
            || self.disposed
            || self.options.disabled
        {
            return None;
        }
        self.probed = true;
        // Positive replies, not TERM/KITTY_WINDOW_ID, authorize use. XTVERSION confirms
        // placeholder support instead of assuming every KGP terminal has it.
        Some(self.wrap(STARTUP_GRAPHICS_QUERY))
    }

    /// Reads a reply to the probe. Returns whether listeners are notified (the reference
    /// notifies on every reply handled, changed or not).
    pub fn handle_reply(&mut self, reply: &str) -> bool {
        if self.disposed || !self.probed {
            return false;
        }
        let caps = &mut self.capabilities;
        if KITTY_OK.is_match(reply) {
            caps.kitty = true;
        }
        if let Some(version) = KITTY_VERSION.captures(reply).and_then(|found| found.get(1)) {
            let mut parts = version.as_str().split('.').map(js_number);
            let major = parts.next().unwrap_or(0.0);
            let minor = parts.next().unwrap_or(0.0);
            caps.unicode_placement = major > 0.0 || minor >= 28.0;
        }
        if SIXEL_ATTRIBUTE.is_match(reply) {
            caps.sixel = true;
        }
        if let Some(features) = CAPABILITIES.captures(reply).and_then(|found| found.get(1))
            && FEATURE
                .find_iter(features.as_str())
                .any(|feature| feature.as_str() == "F")
        {
            caps.iterm2 = true;
        }
        if let Some(identity) = IDENTITY.captures(reply).and_then(|found| found.get(1)) {
            caps.identity = Some(identity.as_str().to_string());
        }
        // Positive identity responses from implementations of the inline protocol.
        if INLINE_IDENTITY.is_match(reply) {
            caps.iterm2 = true;
        }
        let cells = CELL_PIXELS.captures(reply);
        let iterm_cells = ITERM_CELLS.captures(reply);
        let group = |captures: &regex::Captures<'_>, index: usize| {
            captures
                .get(index)
                .map_or(f64::NAN, |found| js_number(found.as_str()))
        };
        let (height, width) = if let Some(cells) = &cells {
            (group(cells, 1), group(cells, 2))
        } else if let Some(iterm) = &iterm_cells {
            let scale = iterm.get(3).map_or(1.0, |found| js_number(found.as_str()));
            (group(iterm, 1) * scale, group(iterm, 2) * scale)
        } else {
            (0.0, 0.0)
        };
        if width > 0.0 && width <= 256.0 && height > 0.0 && height <= 512.0 {
            caps.cell_width = Some(ubume_text::js::round(width) as u32);
            caps.cell_height = Some(ubume_text::js::round(height) as u32);
        }
        if let Some(background) = BACKGROUND.captures(reply) {
            let mut color = String::from("#");
            for index in 1..=3 {
                if let Some(channel) = background.get(index) {
                    color.push_str(&background_channel(channel.as_str()));
                }
            }
            caps.background = Some(color);
        }
        self.revision += 1;
        true
    }

    /// Replaces each inline-image row's placeholders with its tile, inside the same frame
    /// write: the tile is drawn with the cursor saved and restored, then the cursor moves
    /// past the region.
    pub fn transform_frame(&self, frame: &str) -> String {
        let mut frame = frame.to_string();
        for (id, tiles) in &self.inline {
            let color = image_color_escape(*id);
            let columns = self.size_of(*id).columns;
            for (row, tile) in tiles.iter().enumerate() {
                // Ink already placed these measured cells. Replace only this owned run.
                let from = format!("{color}{}", placeholder_row(row as u32, columns));
                let to = format!("{color}\x1b7{tile}\x1b8\x1b[{columns}C");
                frame = frame.replace(&from, &to);
            }
        }
        frame
    }

    /// Stages an image: kitty images (`tiles` absent) upload with the next frame that draws
    /// them; inline-protocol `tiles` (one per row) replace the placeholders of each frame.
    /// The size is per image, so one channel serves every responsive logo size.
    pub fn stage(
        &mut self,
        id: u32,
        png: impl Into<Arc<[u8]>>,
        tiles: Option<Vec<String>>,
        size: LogoCellSize,
    ) -> Result<(), String> {
        if self.disposed {
            return Ok(());
        }
        let png = png.into();
        let valid = |value: u32| value > 0 && value <= KITTY_MAX_PLACEHOLDER_CELLS;
        if !valid(size.columns)
            || !valid(size.rows)
            || tiles
                .as_ref()
                .is_some_and(|tiles| tiles.len() != size.rows as usize)
        {
            return Err("Invalid startup graphics region".to_string());
        }
        let bytes = png.len()
            + tiles
                .as_ref()
                .map_or(0, |tiles| tiles.iter().map(String::len).sum());
        if bytes > MAX_CHANNEL_BYTES {
            return Err("Startup graphics asset exceeds cache budget".to_string());
        }
        self.asset_bytes.shift_remove(&id);
        self.asset_bytes.insert(id, bytes);
        while self.asset_bytes.len() > 48
            || self.asset_bytes.values().sum::<usize>() > MAX_CHANNEL_BYTES
        {
            let Some((oldest, _)) = self.asset_bytes.shift_remove_index(0) else {
                break;
            };
            self.pending.shift_remove(&oldest);
            self.retained.shift_remove(&oldest);
            self.inline.shift_remove(&oldest);
            self.sizes.shift_remove(&oldest);
        }
        // Refresh recency: every retained (48) or inline (24) image is among the latest 96
        // distinct stages, so its size is never evicted first.
        self.sizes.shift_remove(&id);
        self.sizes.insert(id, size);
        if self.sizes.len() > 96 {
            self.sizes.shift_remove_index(0);
        }
        if let Some(tiles) = tiles {
            self.inline.insert(id, tiles.into());
            if self.inline.len() > 24 {
                self.inline.shift_remove_index(0);
            }
            return Ok(());
        }
        self.retained.shift_remove(&id);
        self.retained.insert(id, png.clone());
        if self.retained.len() > 48 {
            self.retained.shift_remove_index(0);
        }
        if !self.transmitted.contains(&id) {
            self.pending.insert(id, png);
        }
        if self.pending.len() > 24 {
            self.pending.shift_remove_index(0);
        }
        Ok(())
    }

    /// The kitty commands to write just before `frame`: uploads of staged images the frame
    /// draws, and deletions of images pushed out of the terminal's budget.
    pub fn prepare_frame(&mut self, frame: &str) -> String {
        // Kitty image residency is screen-buffer scoped. Overlays and clear frames can
        // discard placements even though the app still holds the asset.
        let screen_change = SCREEN_CHANGE.is_match(frame);
        if !self.disposed && screen_change {
            for (id, png) in &self.retained {
                self.pending.insert(*id, png.clone());
            }
        }
        if self.disposed || !frame.contains(KITTY_PLACEHOLDER) {
            // Ink diffs may omit unchanged logo rows; only a fresh screen hides them.
            if screen_change {
                self.on_screen.clear();
            }
            return String::new();
        }
        self.on_screen = self
            .retained
            .keys()
            .filter(|id| frame.contains(&image_color_escape(**id)))
            .copied()
            .collect();
        let mut commands = String::new();
        let ids: Vec<u32> = self.pending.keys().copied().collect();
        for id in ids {
            // An obsolete raster must not consume terminal storage.
            if !frame.contains(&image_color_escape(id)) {
                continue;
            }
            let Some(png) = self.pending.get(&id).cloned() else {
                continue;
            };
            commands.push_str(&kitty_image_commands(id, &png, self.size_of(id)));
            self.transmitted.insert(id);
            if self.transmitted.len() > 24
                && let Some(oldest) = self.transmitted.shift_remove_index(0)
            {
                commands.push_str(&format!("\x1b_Ga=d,d=I,i={oldest},q=2\x1b\\"));
            }
            self.pending.shift_remove(&id);
        }
        self.wrap(&commands)
    }

    /// Data-free placement commands for the kitty images in the latest frame. Kitty can
    /// leave an image unpainted when it arrives while an OS-window resize is still settling;
    /// placing it again afterwards forces the repaint.
    pub fn refresh_placements(&self) -> String {
        if self.disposed {
            return String::new();
        }
        let commands: String = self
            .on_screen
            .iter()
            .filter(|id| self.transmitted.contains(*id))
            .map(|id| kitty_placement_command(*id, self.size_of(*id)))
            .collect();
        self.wrap(&commands)
    }

    /// Latches the solid fallback after an image could not be prepared. Returns whether
    /// listeners are notified (only the first time).
    pub fn report_raster_failure(&mut self) -> bool {
        if self.disposed || self.capabilities.raster_failed == Some(true) {
            return false;
        }
        self.capabilities.raster_failed = Some(true);
        self.revision += 1;
        true
    }

    /// A failed terminal write did not commit the transport state prepared for that frame:
    /// every retained image is uploaded again and the solid fallback is latched.
    pub fn report_write_failure(&mut self) -> bool {
        // Retain ownership for shutdown deletion, but never trust residency after a partial
        // write.
        for (id, png) in &self.retained {
            self.pending.insert(*id, png.clone());
        }
        self.on_screen.clear();
        self.report_raster_failure()
    }

    /// Ends the channel and returns the commands deleting every image it uploaded.
    pub fn dispose(&mut self) -> String {
        self.disposed = true;
        self.pending.clear();
        self.inline.clear();
        self.retained.clear();
        self.sizes.clear();
        self.asset_bytes.clear();
        self.on_screen.clear();
        let commands: String = self
            .transmitted
            .iter()
            .map(|id| format!("\x1b_Ga=d,d=I,i={id},q=2\x1b\\"))
            .collect();
        self.transmitted.clear();
        self.wrap(&commands)
    }
}
