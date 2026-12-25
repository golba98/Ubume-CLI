//! The reference's `startupGraphics.test.ts` cases.

use ubume_core::config::settings::StartupLogoRendering;
use ubume_core::shared::startup_logo_dimensions::{LogoCellSize, STARTUP_LOGO_BASE_SIZE};
use ubume_core::terminal::startup_graphics::{
    GraphicsCapabilities, KITTY_MAX_PLACEHOLDER_CELLS, KITTY_PLACEHOLDER, LogoBackend, NO_GRAPHICS,
    StartupGraphicsChannel, StartupGraphicsOptions, effective_logo_renderer, graphics_passthrough,
    image_color_escape, kitty_image_commands, kitty_placeholder_row, logo_renderer_status,
};
use ubume_text::string_width;

const BASE: LogoCellSize = STARTUP_LOGO_BASE_SIZE;

fn channel() -> StartupGraphicsChannel {
    StartupGraphicsChannel::new(StartupGraphicsOptions::default())
}

fn row(id: u32, index: u32, columns: u32) -> String {
    kitty_placeholder_row(id, index, columns).expect("placeholder row")
}

fn kitty_channel() -> StartupGraphicsChannel {
    let mut channel = channel();
    channel.probe(false).expect("query");
    channel.handle_reply("\x1b_Gi=314159;OK\x1b\\\x1bP>|kitty(0.47.1)\x1b\\");
    channel
}

#[test]
fn graphics_require_positive_protocol_and_placeholder_replies_even_when_explicitly_selected() {
    let mut channel = channel();
    for choice in StartupLogoRendering::ALL {
        assert_eq!(
            effective_logo_renderer(*choice, channel.capabilities()),
            LogoBackend::Solid
        );
    }
    let first = channel.probe(false).expect("first probe");
    assert!(first.contains("a=q"));
    assert_eq!(channel.probe(false), None, "a second probe sends nothing");
    channel.handle_reply("\x1b_Gi=314159;OK\x1b\\");
    assert_eq!(
        effective_logo_renderer(StartupLogoRendering::Auto, channel.capabilities()),
        LogoBackend::Solid
    );
    channel.handle_reply("\x1bP>|kitty(0.47.1)\x1b\\");
    assert_eq!(
        effective_logo_renderer(StartupLogoRendering::Auto, channel.capabilities()),
        LogoBackend::Kitty
    );
    assert_eq!(
        effective_logo_renderer(StartupLogoRendering::Solid, channel.capabilities()),
        LogoBackend::Solid
    );
    for requested in [StartupLogoRendering::Iterm2, StartupLogoRendering::Sixel] {
        assert_eq!(
            effective_logo_renderer(requested, channel.capabilities()),
            LogoBackend::Kitty,
            "an unavailable saved preference must retain supported graphical output"
        );
        let status = logo_renderer_status(requested, channel.capabilities(), true);
        assert!(
            status.starts_with("Kitty Graphics")
                && status.contains("Selected protocol unavailable")
        );
    }
    let iterm = GraphicsCapabilities {
        iterm2: true,
        ..NO_GRAPHICS
    };
    assert_eq!(
        effective_logo_renderer(StartupLogoRendering::Iterm2, &iterm),
        LogoBackend::Solid
    );
    let sixel = GraphicsCapabilities {
        sixel: true,
        ..NO_GRAPHICS
    };
    assert_eq!(
        effective_logo_renderer(StartupLogoRendering::Sixel, &sixel),
        LogoBackend::Solid
    );
    channel.dispose();
    assert!(!channel.handle_reply("\x1bP>|kitty(0.47.1)\x1b\\"));
}

#[test]
fn kitty_placeholders_occupy_exactly_12_cells_in_all_three_rows() {
    for index in 0..3 {
        let text = row(0x123456, index, BASE.columns);
        assert_eq!(string_width(&text), 12);
        assert_eq!(text.matches(KITTY_PLACEHOLDER).count(), 12);
        assert!(
            !text
                .chars()
                .any(|c| ('\u{2800}'..='\u{28ff}').contains(&c) || c == '\x1b')
        );
    }
}

#[test]
fn invalid_geometry_excessive_assets_and_disposal_cannot_stage_graphical_work() {
    // NaN, Infinity, negative and fractional sizes cannot be expressed in `u32`.
    let mut channel = channel();
    for value in [0, 49] {
        let size = LogoCellSize {
            columns: value,
            rows: 3,
        };
        assert_eq!(
            channel.stage(1, Vec::new(), None, size),
            Err("Invalid startup graphics region".to_string())
        );
    }
    assert!(kitty_placeholder_row(1, 49, 12).is_err());
    assert!(kitty_placeholder_row(1, 48, 12).is_err());
    assert_eq!(
        channel.stage(1, vec![0u8; 16 * 1024 * 1024 + 1], None, BASE),
        Err("Startup graphics asset exceeds cache budget".to_string())
    );
    assert_eq!(
        channel.stage(1, Vec::new(), Some(vec!["one tile".to_string()]), BASE),
        Err("Invalid startup graphics region".to_string())
    );
    channel.dispose();
    assert_eq!(channel.stage(2, vec![1], None, BASE), Ok(()));
    let frame = format!("{}{}", image_color_escape(2), row(2, 0, 12));
    assert_eq!(channel.prepare_frame(&frame), "");
}

#[test]
fn a_failed_terminal_write_selects_a_diagnosed_fallback_and_reuploads() {
    // The frame lock that catches the failed write belongs to another module; this drives
    // the channel the way it does.
    let mut channel = channel();
    let frame = format!("{}{}", image_color_escape(1), row(1, 0, 12));
    channel.stage(1, vec![1], None, BASE).expect("stage");
    assert!(channel.prepare_frame(&frame).contains("a=t"));
    channel.report_write_failure();
    assert_eq!(channel.capabilities().raster_failed, Some(true));
    assert!(
        logo_renderer_status(StartupLogoRendering::Auto, channel.capabilities(), true)
            .contains("Image rendering failed")
    );
    assert!(
        channel.prepare_frame(&frame).contains("a=t"),
        "residency is not trusted"
    );
    assert!(channel.refresh_placements().contains("a=p"));
    channel.dispose();
}

#[test]
fn encoded_cache_budget_evicts_obsolete_staged_assets_before_transmission() {
    let mut channel = channel();
    let bytes = vec![0u8; 6 * 1024 * 1024];
    for id in [1, 2, 3] {
        channel.stage(id, bytes.clone(), None, BASE).expect("stage");
    }
    let first = format!("{}{}", image_color_escape(1), row(1, 0, 12));
    assert_eq!(channel.prepare_frame(&first), "");
    let third = format!("{}{}", image_color_escape(3), row(3, 0, 12));
    assert!(channel.prepare_frame(&third).contains("a=t"));
    channel.dispose();
}

#[test]
fn inline_kitty_data_is_bounded_ssh_safe_and_has_no_filesystem_transfer() {
    let commands = kitty_image_commands(321, &[0u8; 10000], BASE);
    assert!(commands.contains("a=t,t=d,f=100,i=321,q=2"));
    assert!(commands.contains("a=p,U=1,i=321,p=1,c=12,r=3"));
    assert!(!commands.contains("t=f") && !commands.contains("t=s"));
    for chunk in commands.split("\x1b_G").skip(1) {
        let payload = chunk.split_once(';').map_or("", |(_, rest)| rest);
        let payload = payload.trim_end_matches("\x1b\\");
        if payload
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/' || c == '=')
        {
            assert!(payload.len() <= 4096);
        }
    }
    assert_eq!(
        graphics_passthrough("\x1b_Gtest\x1b\\", true),
        "\x1bPtmux;\x1b\x1b_Gtest\x1b\x1b\\\x1b\\"
    );
}

#[test]
fn images_transmit_in_the_frame_transaction_and_only_owned_images_are_cleaned_up() {
    let mut channel = channel();
    channel
        .stage(0x123456, vec![1, 2, 3], None, BASE)
        .expect("stage");
    assert_eq!(channel.prepare_frame("ordinary Ink output\n"), "");
    let frame = format!("\x1b[38;2;18;52;86m{}\x1b[39m", row(0x123456, 0, 12));
    let commands = channel.prepare_frame(&frame);
    let write = format!("{commands}{frame}");
    assert!(write.contains("a=t"));
    assert!(write.find("a=t") < write.find(KITTY_PLACEHOLDER));
    assert_eq!(
        channel.prepare_frame(&format!("\x1b[38;2;18;52;86m{KITTY_PLACEHOLDER}")),
        ""
    );
    assert_eq!(channel.dispose(), "\x1b_Ga=d,d=I,i=1193046,q=2\x1b\\");
    assert_eq!(channel.dispose(), "");
}

#[test]
fn native_protocols_require_pixel_geometry_sixel_also_requires_a_measured_background() {
    let mut channel = channel();
    assert_eq!(
        channel.probe(true),
        None,
        "Normal resizing must not start logo probes"
    );
    channel.probe(false).expect("probe");
    channel.handle_reply("\x1b]1337;Capabilities=F\x07");
    channel.handle_reply("\x1b[?62;4c");
    let caps = |channel: &StartupGraphicsChannel, requested| {
        effective_logo_renderer(requested, channel.capabilities())
    };
    assert_eq!(
        caps(&channel, StartupLogoRendering::Iterm2),
        LogoBackend::Solid
    );
    channel.handle_reply("\x1b[6;24;10t");
    assert_eq!(
        caps(&channel, StartupLogoRendering::Iterm2),
        LogoBackend::Solid,
        "unknown image erasure lifecycle must fall back"
    );
    channel.handle_reply("\x1bP>|WezTerm 20240203\x1b\\");
    assert_eq!(
        caps(&channel, StartupLogoRendering::Iterm2),
        LogoBackend::Iterm2
    );
    assert_eq!(
        caps(&channel, StartupLogoRendering::Sixel),
        LogoBackend::Iterm2
    );
    channel.handle_reply("\x1b]11;rgb:ffff/8080/0000\x07");
    assert_eq!(
        channel.capabilities().background.as_deref(),
        Some("#ff8000")
    );
    assert_eq!(
        caps(&channel, StartupLogoRendering::Sixel),
        LogoBackend::Sixel
    );
    let multiplexed = GraphicsCapabilities {
        multiplexed: Some(true),
        ..channel.capabilities().clone()
    };
    assert_eq!(
        effective_logo_renderer(StartupLogoRendering::Sixel, &multiplexed),
        LogoBackend::Solid
    );
    channel.dispose();
}

#[test]
fn native_image_tiles_replace_only_owned_measured_rows_inside_the_ink_write() {
    let mut channel = channel();
    let tiles = vec![
        "\x1b]1337;File=inline=1:AA==\x07".to_string(),
        "second".to_string(),
        "third".to_string(),
    ];
    channel
        .stage(0x123456, Vec::new(), Some(tiles.clone()), BASE)
        .expect("stage");
    let line = format!(
        "\x1b[38;2;18;52;86m{}\x1b[39m  Provider\x1b[K",
        row(0x123456, 0, 12)
    );
    let result = channel.transform_frame(&line);
    assert!(result.contains(&format!("\x1b7{}\x1b8\x1b[12C", tiles[0])));
    assert!(result.ends_with("\x1b[39m  Provider\x1b[K"));
    assert!(!result.contains(KITTY_PLACEHOLDER));
    assert_eq!(
        channel.prepare_frame(&line),
        "",
        "native tiles never transmit Kitty commands"
    );
    channel.dispose();
    assert_eq!(channel.transform_frame(&line), line);
}

#[test]
fn kitty_assets_are_uploaded_again_after_alternate_screen_and_clear_transitions() {
    let mut channel = channel();
    let frame = format!("\x1b[38;2;18;52;86m{}", row(0x123456, 0, 12));
    channel
        .stage(0x123456, vec![1, 2, 3], None, BASE)
        .expect("stage");
    assert!(channel.prepare_frame(&frame).contains("a=t"));
    assert_eq!(channel.prepare_frame(&frame), "");
    for control in ["\x1b[?1049h", "\x1b[?1049l", "\x1b[2J"] {
        assert_eq!(channel.prepare_frame(control), "");
        assert!(
            channel.prepare_frame(&frame).contains("a=t"),
            "current buffer receives the cached image"
        );
        assert_eq!(channel.prepare_frame(&frame), "");
    }
    channel.dispose();
}

#[test]
fn placeholders_address_every_responsive_size_through_kittys_diacritic_table() {
    const { assert!(KITTY_MAX_PLACEHOLDER_CELLS >= 40) };
    for (columns, rows) in [(12, 3), (24, 6), (40, 10)] {
        let lines: Vec<String> = (0..rows).map(|index| row(1, index, columns)).collect();
        for line in &lines {
            assert_eq!(
                string_width(line),
                columns as usize,
                "diacritics are zero-width combining marks"
            );
            assert_eq!(line.matches(KITTY_PLACEHOLDER).count(), columns as usize);
        }
        let distinct: std::collections::HashSet<_> = lines.iter().collect();
        assert_eq!(
            distinct.len(),
            rows as usize,
            "each row encodes a distinct row index"
        );
        assert!(
            kitty_image_commands(7, &[0u8; 4], LogoCellSize { columns, rows })
                .contains(&format!("p=1,c={columns},r={rows}"))
        );
    }
    // Each cell carries a distinct (row, column) pair of combining marks.
    let full = row(1, 0, KITTY_MAX_PLACEHOLDER_CELLS);
    let cells: Vec<&str> = full.split(KITTY_PLACEHOLDER).skip(1).collect();
    let distinct: std::collections::HashSet<_> = cells.iter().collect();
    assert_eq!(distinct.len(), KITTY_MAX_PLACEHOLDER_CELLS as usize);
    for mark in cells[0].chars() {
        assert!(('\u{300}'..='\u{5ff}').contains(&mark), "a combining mark");
        assert_eq!(string_width(&mark.to_string()), 0);
    }
    assert!(kitty_placeholder_row(1, 0, KITTY_MAX_PLACEHOLDER_CELLS + 1).is_err());
    assert!(kitty_placeholder_row(1, KITTY_MAX_PLACEHOLDER_CELLS, 12).is_err());
}

#[test]
fn staged_images_keep_their_own_size_for_placement_and_inline_tile_replacement() {
    let mut channel = channel();
    let small = 0x000101;
    let large = 0x000202;
    channel.stage(small, vec![1], None, BASE).expect("stage");
    channel
        .stage(
            large,
            vec![2],
            None,
            LogoCellSize {
                columns: 32,
                rows: 8,
            },
        )
        .expect("stage");
    let frame = format!(
        "{}{}{}{}",
        image_color_escape(small),
        row(small, 0, 12),
        image_color_escape(large),
        row(large, 0, 32)
    );
    let commands = channel.prepare_frame(&frame);
    assert!(commands.contains(&format!("i={small},p=1,c=12,r=3")));
    assert!(commands.contains(&format!("i={large},p=1,c=32,r=8")));
    let tiles: Vec<String> = (0..6).map(|index| format!("<tile {index}>")).collect();
    let inline_id = 0x000303;
    channel
        .stage(
            inline_id,
            Vec::new(),
            Some(tiles),
            LogoCellSize {
                columns: 24,
                rows: 6,
            },
        )
        .expect("stage");
    let rows: Vec<String> = (0..6)
        .map(|index| {
            format!(
                "{}{}\x1b[39m",
                image_color_escape(inline_id),
                row(inline_id, index, 24)
            )
        })
        .collect();
    let result = channel.transform_frame(&rows.join("\n"));
    for index in 0..6 {
        assert!(result.contains(&format!("\x1b7<tile {index}>\x1b8\x1b[24C")));
    }
    assert!(
        !result.contains(KITTY_PLACEHOLDER),
        "every row of the larger region is replaced"
    );
    channel.dispose();
}

#[test]
fn a_raster_failure_latches_the_solid_fallback_with_an_actionable_status() {
    let mut channel = kitty_channel();
    assert_eq!(
        effective_logo_renderer(StartupLogoRendering::Auto, channel.capabilities()),
        LogoBackend::Kitty
    );
    let before = channel.revision();
    channel.report_raster_failure();
    channel.report_raster_failure();
    assert_eq!(channel.revision(), before + 1, "listeners are told once");
    assert_eq!(
        effective_logo_renderer(StartupLogoRendering::Auto, channel.capabilities()),
        LogoBackend::Solid
    );
    assert_eq!(
        effective_logo_renderer(StartupLogoRendering::Kitty, channel.capabilities()),
        LogoBackend::Solid
    );
    assert_eq!(
        logo_renderer_status(StartupLogoRendering::Auto, channel.capabilities(), true),
        "Solid Text — Image rendering failed"
    );
    assert_eq!(
        logo_renderer_status(StartupLogoRendering::Solid, channel.capabilities(), true),
        "Solid Text"
    );
    // A later capability refresh (after a resize) does not re-enable images.
    if channel.probe(true).is_some() {
        channel.handle_reply("\x1b_Gi=314159;OK\x1b\\\x1bP>|kitty(0.47.1)\x1b\\");
    }
    assert_eq!(
        effective_logo_renderer(StartupLogoRendering::Auto, channel.capabilities()),
        LogoBackend::Solid
    );
    channel.dispose();
    assert!(!channel.report_raster_failure());
}

#[test]
fn placement_refresh_replaces_only_transmitted_images_in_the_latest_logo_frame() {
    let mut channel = channel();
    let wide = LogoCellSize {
        columns: 24,
        rows: 6,
    };
    assert_eq!(channel.refresh_placements(), "", "nothing placed yet");
    channel.stage(0x000101, vec![1], None, wide).expect("stage");
    channel.stage(0x000202, vec![2], None, BASE).expect("stage");
    // Only the first image is drawn; the second was staged but never placed.
    let logo = format!("{}{}", image_color_escape(0x000101), row(0x000101, 0, 24));
    channel.prepare_frame(&logo);
    let refresh = channel.refresh_placements();
    assert_eq!(
        refresh, "\x1b_Ga=p,U=1,i=257,p=1,c=24,r=6,q=2\x1b\\",
        "data-free, same placement id"
    );
    // Partial Ink diffs without logo rows keep the current set; a cleared screen empties it.
    channel.prepare_frame("composer only\n");
    assert_eq!(channel.refresh_placements(), refresh);
    channel.prepare_frame("\x1b[2J\x1b[Hno logo\n");
    assert_eq!(channel.refresh_placements(), "");
    channel.prepare_frame(&logo);
    assert_eq!(channel.refresh_placements(), refresh);
    let tmux = StartupGraphicsChannel::new(StartupGraphicsOptions {
        tmux: true,
        disabled: false,
    });
    assert_eq!(tmux.refresh_placements(), "");
    channel.dispose();
    assert_eq!(channel.refresh_placements(), "");
}
