//! The reference's colocated tests for the startup logo: `logoVariants.test.ts`,
//! `startupLogoLayout.test.ts`, `responsiveHeader.test.ts`, `startupAnimation.test.ts`,
//! `useStartupLogoAnimation.test.tsx`, `startupLogoAsset.test.ts` (the SVG half) and
//! `startupBrandingRows.test.ts`.

use std::collections::BTreeSet;

use serde_json::Value;
use ubume_core::config::settings::{StartupHeaderMiddleLine, StartupLogoStyle};
use ubume_core::env::{Env, Platform};
use ubume_core::shared::startup_logo_dimensions::{LogoCellSize, STARTUP_LOGO_COLUMNS_PER_ROW};
use ubume_core::terminal::startup_graphics::KITTY_MAX_PLACEHOLDER_CELLS;
use ubume_json::Tri;
use ubume_testkit::load_golden;
use ubume_text::string_width;
use ubume_ui::layout::LayoutMode;
use ubume_ui::render::logo_variants::*;
use ubume_ui::render::responsive_header::{
    HEADER_CONSTRAINTS, HeaderArrangement, ResponsiveHeader, ResponsiveHeaderInput,
    compute_responsive_header,
};
use ubume_ui::render::startup_animation::*;
use ubume_ui::render::startup_logo_asset::{LogoColors, LogoPose, startup_logo_svg};
use ubume_ui::render::startup_logo_layout::*;
use ubume_ui::render::use_startup_logo_animation::StartupLogoAnimation;
use ubume_ui::render::wordmark_art::{MAX_WORDMARK_ROWS, WORDMARK_ROWS, wordmark_art};
use ubume_ui::rows::{Row, Tone};
use ubume_ui::theme::{Theme, ThemeToken};
use ubume_ui::timeline::measure::startup_branding_rows::*;

fn env(pairs: &[(&str, &str)]) -> Env {
    Env::from_pairs(Platform::Linux, pairs.iter().copied())
}

fn no_env() -> Env {
    env(&[])
}

// ── logoVariants.test.ts ───────────────────────────────────────────────────────────────────

#[test]
fn select_logo_variant_thresholds() {
    let e = no_env();
    assert_eq!(select_logo_variant(LOGO_LARGE_MIN_COLS, &e), LOGO_LARGE);
    assert_eq!(
        select_logo_variant(LOGO_LARGE_MIN_COLS + 80.0, &e),
        LOGO_LARGE
    );
    // LOGO_LARGE_MIN_COLS = LOGO_MEDIUM_MIN_COLS = 72: the large logo wins at this threshold.
    assert_eq!(select_logo_variant(LOGO_MEDIUM_MIN_COLS, &e), LOGO_LARGE);
    assert_eq!(select_logo_variant(LOGO_COMPACT_MIN_COLS, &e), LOGO_COMPACT);
    assert!(select_logo_variant(LOGO_COMPACT_MIN_COLS - 1.0, &e).is_empty());
    assert!(select_logo_variant(0.0, &e).is_empty());
    // One below the large threshold skips straight to the compact logo: no thin ASCII.
    assert_eq!(
        select_logo_variant(LOGO_LARGE_MIN_COLS - 1.0, &e),
        LOGO_COMPACT
    );
    assert_eq!(
        select_logo_variant(LOGO_MEDIUM_MIN_COLS - 1.0, &e),
        LOGO_COMPACT
    );
    assert_eq!(select_logo_variant(80.0, &e), LOGO_LARGE);
    assert_eq!(select_logo_variant(100.0, &e), LOGO_LARGE);
    for cols in [72.0, 80.0, 100.0, 120.0, 200.0] {
        assert_ne!(select_logo_variant(cols, &e), LOGO_MEDIUM, "{cols}");
    }
}

#[test]
fn environment_overrides() {
    let none = env(&[("UBUME_NO_ASCII_LOGO", "1")]);
    assert!(select_logo_variant(200.0, &none).is_empty());
    assert!(select_logo_variant(LOGO_LARGE_MIN_COLS, &none).is_empty());
    assert!(select_logo_variant_for_viewport(200.0, 60.0, &none).is_empty());
    let compact = env(&[("UBUME_COMPACT_LOGO", "1")]);
    assert_eq!(select_logo_variant(200.0, &compact), LOGO_COMPACT);
    assert_eq!(
        select_logo_variant(LOGO_LARGE_MIN_COLS, &compact),
        LOGO_COMPACT
    );
    assert_eq!(
        select_logo_variant_for_viewport(200.0, 60.0, &compact),
        LOGO_COMPACT
    );
    assert!(
        select_logo_variant_for_viewport(200.0, LOGO_COMPACT_MIN_ROWS - 1.0, &compact).is_empty()
    );
    // Removed pre-rename CODEXA_* logo variables are ignored.
    let legacy = env(&[("CODEXA_NO_ASCII_LOGO", "1"), ("CODEXA_COMPACT_LOGO", "1")]);
    assert_eq!(select_logo_variant(200.0, &legacy), LOGO_LARGE);
}

#[test]
fn viewport_selection_degrades_by_rows() {
    let e = no_env();
    assert_eq!(
        select_logo_variant_for_viewport(130.0, 40.0, &e),
        LOGO_LARGE
    );
    assert_eq!(
        select_logo_variant_for_viewport(LOGO_LARGE_MIN_COLS, LOGO_LARGE_MIN_ROWS, &e),
        LOGO_LARGE
    );
    assert_eq!(
        select_logo_variant_for_viewport(120.0, 18.0, &e),
        LOGO_MEDIUM
    );
    assert_eq!(
        select_logo_variant_for_viewport(120.0, 14.0, &e),
        LOGO_COMPACT
    );
    assert!(select_logo_variant_for_viewport(120.0, 10.0, &e).is_empty());
    assert!(select_logo_variant_for_viewport(LOGO_COMPACT_MIN_COLS - 1.0, 40.0, &e).is_empty());
    assert_eq!(
        select_logo_variant_for_viewport(LOGO_MEDIUM_MIN_COLS, LOGO_MEDIUM_MIN_ROWS, &e),
        LOGO_MEDIUM
    );
    assert_eq!(
        select_logo_variant_for_viewport(LOGO_MEDIUM_MIN_COLS, LOGO_MEDIUM_MIN_ROWS - 1.0, &e),
        LOGO_COMPACT
    );
}

#[test]
fn logo_shapes_and_widths() {
    assert_eq!(LOGO_LARGE.len(), 6);
    assert_eq!(LOGO_MEDIUM.len(), 4);
    assert_eq!(LOGO_COMPACT.len(), 1);
    assert_eq!(get_logo_width(&[]), 0);
    assert!((get_logo_width(LOGO_LARGE) as f64) < LOGO_LARGE_MIN_COLS);
    assert!((get_logo_width(LOGO_MEDIUM) as f64) < LOGO_MEDIUM_MIN_COLS);
    assert!((get_logo_width(LOGO_COMPACT) as f64) < LOGO_COMPACT_MIN_COLS);
    for row in LOGO_LARGE.iter().chain(LOGO_MEDIUM) {
        assert!(!row.trim().is_empty(), "{row:?}");
    }
    for rows in [
        LOGO_LARGE_MIN_ROWS,
        LOGO_MEDIUM_MIN_ROWS,
        LOGO_COMPACT_MIN_ROWS,
    ] {
        assert!(rows > 0.0);
    }
}

// ── startupLogoLayout.test.ts ──────────────────────────────────────────────────────────────

/// Mirrors the transcript shell: 1-col gutter + 2 padding, 1-row gutter, 5-row composer,
/// safety + reserve.
fn terminal(cols: f64, rows: f64) -> StartupLogoLayoutInput {
    StartupLogoLayoutInput {
        inner_width: cols - 3.0,
        terminal_rows: rows,
        available_rows: (rows - 1.0).max(10.0) - 5.0 - 2.0,
        metadata_rows: 3.0,
        previous: None,
    }
}

fn assert_valid(size: Option<StartupLogoSize>, input: &StartupLogoLayoutInput, label: &str) {
    let Some(size) = size else {
        return;
    };
    assert_eq!(
        size.columns,
        size.rows * STARTUP_LOGO_COLUMNS_PER_ROW,
        "{label}: aspect"
    );
    assert!(
        (MIN_LOGO_ROWS..=MAX_LOGO_ROWS).contains(&size.rows),
        "{label}: row bounds"
    );
    assert!(
        size.columns <= KITTY_MAX_PLACEHOLDER_CELLS,
        "{label}: placeholder table"
    );
    assert!(
        (startup_metadata_offset(Some(size)) + MIN_METADATA_COLUMNS as usize) as f64
            <= input.inner_width,
        "{label}: metadata keeps its minimum column"
    );
    assert!(
        startup_header_rows(Some(size.cells()), input.metadata_rows as usize) as f64
            <= input.available_rows,
        "{label}: header fits the live viewport"
    );
}

#[test]
fn the_mark_keeps_its_base_size_from_compact_to_fullscreen_terminals() {
    let sizes: [(f64, f64, Option<u32>); 10] = [
        (20.0, 8.0, None),
        (40.0, 12.0, None),
        (60.0, 20.0, Some(3)),
        (80.0, 24.0, Some(3)),
        (100.0, 30.0, Some(3)),
        (120.0, 40.0, Some(3)),
        (160.0, 45.0, Some(3)),
        (200.0, 60.0, Some(3)),
        (240.0, 70.0, Some(3)),
        (300.0, 90.0, Some(3)),
    ];
    for (cols, rows, expected) in sizes {
        let input = terminal(cols, rows);
        let size = select_startup_logo_size(&input);
        assert_eq!(size.map(|size| size.rows), expected, "{cols}x{rows}");
        assert_valid(size, &input, &format!("{cols}x{rows}"));
        if let Some(size) = size {
            assert_eq!(size, BASE_STARTUP_LOGO_SIZE);
        }
    }
}

#[test]
fn every_size_in_a_dense_sweep_is_valid_and_monotonic_in_each_dimension() {
    for cols in 1..=320 {
        let mut previous_rows = 0;
        for rows in (1..=100).step_by(3) {
            let input = terminal(cols as f64, rows as f64);
            let size = select_startup_logo_size(&input);
            assert_valid(size, &input, &format!("{cols}x{rows}"));
            let current = size.map_or(0, |size| size.rows);
            assert!(
                current >= previous_rows,
                "{cols}x{rows} never shrinks when taller"
            );
            previous_rows = current;
        }
    }
    for rows in (8..=100).step_by(7) {
        let mut previous_rows = 0;
        for cols in 1..=320 {
            let size = select_startup_logo_size(&terminal(cols as f64, rows as f64));
            let current = size.map_or(0, |size| size.rows);
            assert!(
                current >= previous_rows,
                "{cols}x{rows} never shrinks when wider"
            );
            previous_rows = current;
        }
    }
}

#[test]
fn breakpoints_are_exact_on_both_sides() {
    assert_eq!(
        select_startup_logo_size(&terminal(COMPACT_STARTUP_MIN_WIDTH + 2.0, 30.0)),
        None
    );
    assert_eq!(
        select_startup_logo_size(&terminal(COMPACT_STARTUP_MIN_WIDTH + 3.0, 30.0)),
        Some(BASE_STARTUP_LOGO_SIZE)
    );
    // MIN_LOGO_ROWS == MAX_LOGO_ROWS: there is no whole-row boundary to cross.
    for target in (MIN_LOGO_ROWS..=MAX_LOGO_ROWS).skip(1) {
        let rows = (target as f64 * 7.0).ceil();
        let rows_of = |input| select_startup_logo_size(&input).map(|size| size.rows);
        assert_eq!(rows_of(terminal(400.0, rows)), Some(target));
        assert_eq!(rows_of(terminal(400.0, rows - 1.0)), Some(target - 1));
    }
    assert_eq!(
        select_startup_logo_size(&terminal(400.0, 12.0)).map(|size| size.rows),
        Some(MIN_LOGO_ROWS)
    );
    assert_eq!(
        select_startup_logo_size(&StartupLogoLayoutInput {
            available_rows: 2.0,
            ..terminal(400.0, 12.0)
        }),
        None
    );
    assert_eq!(
        select_startup_logo_size(&terminal(45.0, 200.0)).map(|size| size.rows),
        Some(MIN_LOGO_ROWS)
    );
}

#[test]
fn a_previous_size_never_grows_or_keeps_the_mark_past_its_constraints() {
    let previous = Some(StartupLogoSize {
        columns: 32,
        rows: 8,
        gap: 4,
    });
    assert_eq!(
        select_startup_logo_size(&StartupLogoLayoutInput {
            previous,
            ..terminal(400.0, 70.0)
        }),
        Some(BASE_STARTUP_LOGO_SIZE)
    );
    assert_eq!(
        select_startup_logo_size(&StartupLogoLayoutInput {
            previous,
            available_rows: 2.0,
            ..terminal(400.0, 70.0)
        }),
        None
    );
}

#[test]
fn hard_constraints_hide_the_mark_and_invalid_dimensions_hide_it_safely() {
    let roomy = terminal(200.0, 60.0);
    assert_eq!(
        select_startup_logo_size(&roomy),
        Some(BASE_STARTUP_LOGO_SIZE)
    );
    let with_rows = |available_rows| StartupLogoLayoutInput {
        available_rows,
        ..roomy
    };
    assert_eq!(
        select_startup_logo_size(&with_rows(3.0)),
        Some(BASE_STARTUP_LOGO_SIZE)
    );
    assert_eq!(select_startup_logo_size(&with_rows(2.0)), None);
    for bad in [f64::NAN, f64::INFINITY, -1.0, 0.0] {
        for input in [
            StartupLogoLayoutInput {
                inner_width: bad,
                ..roomy
            },
            StartupLogoLayoutInput {
                terminal_rows: bad,
                ..roomy
            },
            with_rows(bad),
        ] {
            assert_eq!(select_startup_logo_size(&input), None);
        }
    }
    assert_eq!(
        select_startup_logo_size(&StartupLogoLayoutInput {
            metadata_rows: f64::NAN,
            ..roomy
        }),
        None
    );
    assert!(startup_logo_budget(0.0, 0.0).is_finite());
}

#[test]
fn metadata_is_centered_beside_tall_marks_and_top_aligned_at_the_base_size() {
    let base = Some(BASE_STARTUP_LOGO_SIZE.cells());
    assert_eq!(startup_metadata_top(base, 3), 0);
    assert_eq!(
        startup_metadata_top(base, 2),
        0,
        "Hidden keeps adjacent rows"
    );
    for rows in MIN_LOGO_ROWS..=MAX_LOGO_ROWS {
        let size = Some(LogoCellSize {
            columns: rows * 4,
            rows,
        });
        for metadata_rows in [2, 3] {
            let top = startup_metadata_top(size, metadata_rows);
            let bottom = rows as usize - top - metadata_rows;
            assert!(top.abs_diff(bottom) <= 1);
            assert_eq!(startup_header_rows(size, metadata_rows), rows as usize);
        }
    }
    assert_eq!(startup_metadata_top(None, 3), 0);
    assert_eq!(startup_header_rows(None, 2), 2);
    assert_eq!(startup_metadata_offset(None), 0);
    assert_eq!(startup_metadata_offset(Some(BASE_STARTUP_LOGO_SIZE)), 14);
}

// ── responsiveHeader.test.ts ───────────────────────────────────────────────────────────────

/// The header inputs the reference's test allocates for a terminal size, read from the
/// golden (they depend on the composer measurement owned by another module).
fn allocation(
    cols: u64,
    rows: u64,
    style: StartupLogoStyle,
) -> (ResponsiveHeaderInput, ResponsiveHeader) {
    let golden: Value = load_golden("ui", "logo_layout.json");
    let found = golden["allocations"]
        .as_array()
        .expect("allocations")
        .iter()
        .find(|case| case[0].as_u64() == Some(cols) && case[1].as_u64() == Some(rows))
        .unwrap_or_else(|| panic!("no allocation for {cols}x{rows}"))
        .clone();
    let input = ResponsiveHeaderInput {
        inner_width: found[2].as_f64().expect("width"),
        terminal_rows: rows as f64,
        available_rows: found[3].as_f64().expect("rows"),
        metadata_rows: 3.0,
        style,
        previous: None,
        hide_logo: false,
    };
    (input, compute_responsive_header(&input))
}

const STYLES: [StartupLogoStyle; 3] = [
    StartupLogoStyle::Normal,
    StartupLogoStyle::Minimal,
    StartupLogoStyle::Simple,
];

#[test]
fn dense_viewport_sweep_bounds_every_logo_metadata_column_and_header_independently() {
    for name in ["normal", "minimal", "simple"] {
        let golden: Value = load_golden("ui", &format!("logo_header_{name}.json"));
        let style = StartupLogoStyle::from_id(name).expect("style");
        for case in golden["sizes"].as_array().expect("sizes") {
            let input = ResponsiveHeaderInput {
                inner_width: case[2].as_f64().expect("width"),
                terminal_rows: case[1].as_f64().expect("rows"),
                available_rows: case[3].as_f64().expect("available"),
                metadata_rows: 3.0,
                style,
                previous: None,
                hide_logo: false,
            };
            let plan = compute_responsive_header(&input);
            let label = format!("{name} {}x{}", case[0], case[1]);
            assert!(plan.total_rows as f64 <= input.available_rows, "{label}");
            assert!(plan.metadata_width as f64 <= input.inner_width, "{label}");
            if let Some(size) = plan.size {
                assert!(
                    size.columns > 0 && size.columns as f64 <= input.inner_width,
                    "{label}"
                );
                assert!(
                    size.rows > 0 && size.rows as f64 <= input.available_rows,
                    "{label}"
                );
                match plan.arrangement {
                    HeaderArrangement::Beside => assert!(
                        (size.columns + size.gap) as f64 + plan.metadata_width as f64
                            <= input.inner_width,
                        "{label}"
                    ),
                    HeaderArrangement::Stacked => assert!(
                        (size.rows as usize + plan.metadata_rows) as f64 <= input.available_rows,
                        "{label}"
                    ),
                }
            }
            assert_eq!(compute_responsive_header(&input), plan, "{label}");
        }
    }
}

#[test]
fn reference_geometry_independent_axes_and_fixed_native_maximums() {
    assert_eq!(
        allocation(100, 22, StartupLogoStyle::Normal).1.size,
        Some(StartupLogoSize {
            columns: 45,
            rows: 6,
            gap: 2
        })
    );
    assert_eq!(
        allocation(100, 22, StartupLogoStyle::Minimal).1.size,
        Some(BASE_STARTUP_LOGO_SIZE)
    );
    for style in STYLES {
        let reference = allocation(100, 22, style).1.size.expect("reference");
        assert_eq!(
            allocation(200, 22, style).1.size.map(|size| size.rows),
            Some(reference.rows)
        );
        assert!(allocation(80, 60, style).1.size.expect("size").columns <= reference.columns);
        for (cols, rows) in [
            (100, 22),
            (120, 30),
            (140, 35),
            (160, 40),
            (200, 50),
            (240, 60),
            (300, 80),
        ] {
            assert_eq!(
                allocation(cols, rows, style).1.size,
                Some(reference),
                "{cols}x{rows}"
            );
        }
    }
    assert_eq!(wordmark_art(6.0), Ok(LOGO_LARGE));
    for rows in WORDMARK_ROWS..=MAX_WORDMARK_ROWS {
        let art = wordmark_art(rows as f64).expect("art");
        assert_eq!(art.len(), rows);
        assert!(
            art.iter()
                .all(|line| line.chars().all(|c| " █╗║╔═╝╚".contains(c))),
            "enlargement uses native connected glyphs"
        );
        let limit = ubume_text::js::round(45.0 * rows as f64 / 6.0) as usize;
        assert!(art.iter().all(|line| string_width(line) <= limit));
    }
}

#[test]
fn all_requested_dimensions_build_bounded_compact_header_rows_with_long_unicode_labels() {
    // The Normal style's rows come from the intro row builder in another module; the compact
    // styles are built here.
    let golden: Value = load_golden("ui", "logo_layout.json");
    for case in golden["allocations"].as_array().expect("allocations") {
        let (cols, rows) = (
            case[0].as_u64().expect("cols"),
            case[1].as_u64().expect("rows"),
        );
        for style in [StartupLogoStyle::Minimal, StartupLogoStyle::Simple] {
            let (input, plan) = allocation(cols, rows, style);
            let mut item = intro();
            item.intro.logo_style = Some(style);
            item.intro.workspace_path = Tri::Value("/開発/👩🏽‍💻/".repeat(30));
            item.intro.provider_label = Tri::Value("Long provider ".repeat(30));
            item.intro.logo_size = plan.size.map_or(Tri::Null, Tri::Value);
            item.intro.header_layout = Some(plan);
            let width = input.inner_width as usize;
            let built = build_compact_startup_rows_settled(&item, width).expect("compact rows");
            assert!(
                built
                    .iter()
                    .all(|row| string_width(&text(row)) <= width.max(1)),
                "{style} {cols}x{rows}"
            );
            assert_eq!(built.len(), plan.total_rows, "{style} {cols}x{rows}");
        }
    }
}

#[test]
fn invalid_geometry_and_hidden_decorations_produce_bounded_metadata_only_plans() {
    for value in [f64::NAN, f64::INFINITY, -1.0, 0.0] {
        let plan = compute_responsive_header(&ResponsiveHeaderInput {
            inner_width: value,
            terminal_rows: value,
            available_rows: value,
            metadata_rows: 3.0,
            style: StartupLogoStyle::Normal,
            previous: None,
            hide_logo: false,
        });
        assert_eq!(plan.size, None);
        assert_eq!(plan.total_rows, 0);
    }
    let plan = compute_responsive_header(&ResponsiveHeaderInput {
        inner_width: 97.0,
        terminal_rows: 22.0,
        available_rows: 3.0,
        metadata_rows: 3.0,
        style: StartupLogoStyle::Normal,
        previous: None,
        hide_logo: true,
    });
    assert_eq!(plan.size, None);
    assert_eq!(plan.total_rows, 3);
    assert!(wordmark_art(0.0).is_err());
    assert!(wordmark_art(f64::INFINITY).is_err());
}

#[test]
fn wordmark_stays_native_across_resizes_and_still_falls_back_to_the_compact_identity() {
    let header = |inner_width, terminal_rows, available_rows, previous| {
        compute_responsive_header(&ResponsiveHeaderInput {
            inner_width,
            terminal_rows,
            available_rows,
            metadata_rows: 3.0,
            style: StartupLogoStyle::Normal,
            previous,
            hide_logo: false,
        })
    };
    let mut previous = header(108.0, 40.0, 25.0, None).size;
    assert_eq!(previous.map(|size| size.rows as usize), Some(WORDMARK_ROWS));
    for (inner_width, terminal_rows) in [(104.0, 40.0), (200.0, 60.0), (300.0, 80.0), (105.0, 40.0)]
    {
        let next = header(inner_width, terminal_rows, 25.0, previous);
        assert_eq!(
            next.size,
            Some(StartupLogoSize {
                columns: 45,
                rows: 6,
                gap: 2
            })
        );
        previous = next.size;
    }
    assert_eq!(
        header(97.0, 22.0, 15.0, previous)
            .size
            .map(|size| size.rows),
        Some(6)
    );
    assert_eq!(
        header(97.0, 22.0, 4.0, previous).size.map(|size| size.rows),
        Some(1)
    );
}

// ── startupAnimation.test.ts ───────────────────────────────────────────────────────────────

const BASE_CELLS: LogoCellSize = LogoCellSize {
    columns: 12,
    rows: 3,
};

#[test]
fn completed_mark_has_three_enlarged_balanced_glyphs_in_a_fixed_cell_region() {
    let grid = build_startup_logo_grid(Some(0.0), Some(0.0), BASE_CELLS);
    assert_eq!(grid.height, 3);
    assert_eq!(grid.width, 12);
    for row in 0..3 {
        let line = startup_logo_row_text(&grid, row);
        assert_eq!(string_width(&line), 12);
        assert!(!line.chars().any(|c| ('\u{2800}'..='\u{28ff}').contains(&c)));
        assert!(line.chars().any(|c| "█▀▄".contains(c)));
    }
    // Left and right bracket tips meet at the middle row; the slash travels upward right.
    assert!(grid.rows[1][0..2].iter().any(Option::is_some));
    assert!(grid.rows[1][10..12].iter().any(Option::is_some));
    assert!(
        grid.rows[0][6..8]
            .iter()
            .any(|cell| cell.is_some_and(|cell| cell.tone == Tone::Text))
    );
    assert!(
        grid.rows[2][4..6]
            .iter()
            .any(|cell| cell.is_some_and(|cell| cell.tone == Tone::Text))
    );
    assert_eq!(
        grid,
        startup_logo_grid(final_startup_logo_frame(), BASE_CELLS)
    );
    for row in &grid.rows {
        let tones: Vec<Tone> = row.iter().flatten().map(|cell| cell.tone).collect();
        assert!(tones.contains(&Tone::LogoPrimary) && tones.contains(&Tone::LogoSecondary));
    }
}

#[test]
fn slash_appears_alone_followed_by_left_and_then_overlapping_right_bracket_arrival() {
    let frames = &*STARTUP_LOGO_FRAMES;
    assert_eq!(
        frames[0].pose,
        LogoPose {
            left: None,
            right: None
        }
    );
    let left = frames.iter().find(|frame| frame.at_ms == 80.0).expect("80");
    assert_eq!(left.pose.left, Some(20.0));
    assert_eq!(left.pose.right, None);
    let overlap = frames
        .iter()
        .find(|frame| frame.at_ms == 160.0)
        .expect("160");
    assert_eq!(overlap.pose.right, Some(20.0));
    assert!(
        overlap
            .pose
            .left
            .is_some_and(|left| left > 0.0 && left < 20.0)
    );
    for side in [0, 1] {
        let positions: Vec<f64> = frames
            .iter()
            .filter_map(|frame| {
                if side == 0 {
                    frame.pose.left
                } else {
                    frame.pose.right
                }
            })
            .collect();
        assert!(positions.windows(2).all(|pair| pair[1] <= pair[0]));
    }
    assert!(
        frames
            .iter()
            .find(|frame| frame.at_ms == 400.0)
            .expect("400")
            .impact
    );
    assert!(!final_startup_logo_frame().impact);
    assert_eq!(final_startup_logo_frame().at_ms, 520.0);
}

#[test]
fn all_frames_preserve_slash_cells_valid_widths_and_escape_free_geometry() {
    let slash = startup_logo_grid(&STARTUP_LOGO_FRAMES[0], BASE_CELLS);
    for frame in STARTUP_LOGO_FRAMES.iter() {
        let grid = startup_logo_grid(frame, BASE_CELLS);
        assert_eq!(grid.rows.len(), 3);
        for row in 0..3 {
            let text = startup_logo_row_text(&grid, row);
            assert_eq!(string_width(&text), BASE_STARTUP_LOGO_SIZE.columns as usize);
            assert!(!text.contains('\x1b'));
            for (column, cell) in slash.rows[row].iter().enumerate() {
                if cell.is_some() {
                    assert_eq!(&grid.rows[row][column], cell);
                }
            }
        }
    }
}

#[test]
fn animation_gate_respects_style_layout_non_tty_and_reduced_motion() {
    let empty = no_env();
    let base = StartupAnimationDecision {
        is_tty: true,
        env: &empty,
        logo_style: StartupLogoStyle::Minimal,
        animation_enabled: true,
        logo_size: Some(BASE_CELLS),
    };
    assert!(should_play_startup_animation(&base));
    assert!(should_play_startup_animation(&StartupAnimationDecision {
        logo_style: StartupLogoStyle::Simple,
        ..base
    }));
    let reduced = env(&[(NO_STARTUP_ANIMATION_ENV, "1")]);
    for decision in [
        StartupAnimationDecision {
            logo_style: StartupLogoStyle::Normal,
            ..base
        },
        StartupAnimationDecision {
            animation_enabled: false,
            ..base
        },
        StartupAnimationDecision {
            env: &reduced,
            ..base
        },
        StartupAnimationDecision {
            is_tty: false,
            ..base
        },
        // The responsive layout found no room for the mark.
        StartupAnimationDecision {
            logo_size: None,
            ..base
        },
    ] {
        assert!(!should_play_startup_animation(&decision));
    }
}

fn grid_rows(size: LogoCellSize) -> Vec<String> {
    let grid = startup_logo_grid(final_startup_logo_frame(), size);
    (0..grid.rows.len())
        .map(|row| startup_logo_row_text(&grid, row))
        .collect()
}

#[test]
fn golden_the_base_mark_is_unchanged_and_larger_marks_keep_the_same_design() {
    assert_eq!(
        grid_rows(BASE_CELLS),
        [" ▄▀   ▄▀ ▀▄ ", "█    ▄▀    █", " ▀▄ ▄▀   ▄▀ "]
    );
    assert_eq!(
        grid_rows(LogoCellSize {
            columns: 24,
            rows: 6
        }),
        [
            "    ▄▀       ▄█   ▀▄    ",
            "   █▀       ▄█     ▀█   ",
            " ▄█         █        █▄ ",
            " ▀█        █         █▀ ",
            "   █▄     █▀       ▄█   ",
            "    ▀▄   █▀       ▄▀    ",
        ]
    );
}

#[test]
fn every_responsive_size_draws_a_complete_mirrored_escape_free_mark() {
    for logo_rows in MIN_LOGO_ROWS..=MAX_LOGO_ROWS {
        let size = LogoCellSize {
            columns: logo_rows * 4,
            rows: logo_rows,
        };
        for frame in STARTUP_LOGO_FRAMES.iter() {
            let grid = startup_logo_grid(frame, size);
            assert_eq!((grid.width, grid.height), (size.columns, size.rows));
            assert_eq!(grid.rows.len(), size.rows as usize);
            for row in 0..size.rows as usize {
                let text = startup_logo_row_text(&grid, row);
                assert_eq!(string_width(&text), size.columns as usize);
                assert!(text.chars().all(|c| " █▀▄".contains(c)));
            }
        }
        let final_grid = startup_logo_grid(final_startup_logo_frame(), size);
        let tones: BTreeSet<String> = final_grid
            .rows
            .iter()
            .flatten()
            .flatten()
            .map(|cell| format!("{:?}", cell.tone))
            .collect();
        assert_eq!(tones.len(), 3);
        let width = size.columns as usize;
        for cells in final_grid.rows.iter().take(size.rows as usize) {
            for column in 0..width {
                let Some(left) = cells[column] else {
                    continue;
                };
                if left.tone != Tone::LogoPrimary {
                    continue;
                }
                let right = cells[width - 1 - column].expect("mirror");
                assert_eq!(right.tone, Tone::LogoSecondary);
                assert_eq!(right.char, left.char);
            }
        }
        let slash_columns = |row: usize| -> Vec<usize> {
            final_grid.rows[row]
                .iter()
                .enumerate()
                .filter(|(_, cell)| cell.is_some_and(|cell| cell.tone == Tone::Text))
                .map(|(column, _)| column)
                .collect()
        };
        let top = slash_columns(0);
        let bottom = slash_columns(size.rows as usize - 1);
        assert!(top.iter().min() > bottom.iter().max());
    }
}

#[test]
fn grids_are_built_alike_per_size_and_frame() {
    // The reference caches grids by identity; here equal inputs give equal grids.
    let size = LogoCellSize {
        columns: 32,
        rows: 8,
    };
    assert_eq!(
        startup_logo_grid(final_startup_logo_frame(), size),
        startup_logo_grid(final_startup_logo_frame(), size)
    );
    assert_ne!(
        startup_logo_grid(final_startup_logo_frame(), size),
        startup_logo_grid(&STARTUP_LOGO_FRAMES[0], size)
    );
}

// ── startupLogoAsset.test.ts (the SVG; the pixel checks are in logo_raster.rs) ──────────────

#[test]
fn the_svg_keeps_three_strokes_with_theme_colors_across_poses() {
    for name in Theme::built_in_names() {
        let theme = Theme::built_in(name).expect("theme");
        let color = |token| theme.raw(token).unwrap_or("").to_string();
        let colors = LogoColors {
            primary: color(ThemeToken::LogoPrimary),
            secondary: color(ThemeToken::LogoSecondary),
            highlight: color(ThemeToken::Text),
        };
        let svg = startup_logo_svg(
            LogoPose {
                left: Some(0.0),
                right: Some(0.0),
            },
            &colors,
            false,
        );
        assert_eq!(svg.matches("<polyline").count(), 3);
        assert!(svg.contains(&format!("stroke=\"{}\"", colors.primary)));
        assert!(svg.contains(&format!("stroke=\"{}\"", colors.secondary)));
    }
    let colors = LogoColors {
        primary: "#aaaaaa".into(),
        secondary: "#bbbbbb".into(),
        highlight: "#cccccc".into(),
    };
    for frame in STARTUP_LOGO_FRAMES.iter() {
        let svg = startup_logo_svg(frame.pose, &colors, frame.impact);
        assert_eq!(svg.contains("id=\"left\""), frame.pose.left.is_some());
        assert_eq!(svg.contains("id=\"right\""), frame.pose.right.is_some());
        assert!(svg.contains("id=\"slash\""));
        assert!(
            !svg.chars()
                .any(|c| ('\u{2800}'..='\u{28ff}').contains(&c) || c == '\x1b')
        );
    }
}

// ── useStartupLogoAnimation.test.tsx ───────────────────────────────────────────────────────

/// Fires every timer due up to `now + ms`, each at its own deadline.
fn advance(animation: &mut StartupLogoAnimation, now: &mut f64, ms: f64) {
    let target = *now + ms;
    while let Some(deadline) = animation.next_deadline()
        && deadline <= target
    {
        *now = deadline;
        animation.fire(deadline);
    }
    *now = target;
}

#[test]
fn one_shot_animation_follows_finite_frames_and_never_restarts() {
    let mut now = 0.0;
    let mut animation = StartupLogoAnimation::new(true, now);
    assert_eq!(animation.frame().at_ms, 0.0);
    assert!(animation.timer().is_some());
    advance(&mut animation, &mut now, 240.0);
    assert_eq!(animation.frame().at_ms, 240.0);
    // A theme change is a rerender with the same input: nothing restarts.
    animation.set_enabled(true, now);
    assert_eq!(animation.frame().at_ms, 240.0);
    assert!(animation.timer().is_some());
    advance(&mut animation, &mut now, 160.0);
    assert!(animation.frame().impact);
    advance(&mut animation, &mut now, 120.0);
    assert_eq!(animation.frame(), final_startup_logo_frame());
    assert!(animation.timer().is_none());
    animation.set_enabled(true, now);
    assert_eq!(animation.frame(), final_startup_logo_frame());
    advance(&mut animation, &mut now, 5000.0);
    assert!(animation.timer().is_none());
}

#[test]
fn unmount_cancels_pending_work_without_updates_after_unmount() {
    let mut now = 0.0;
    let mut animation = StartupLogoAnimation::new(true, now);
    advance(&mut animation, &mut now, 80.0);
    let last = *animation.frame();
    animation.unmount();
    assert!(animation.timer().is_none());
    advance(&mut animation, &mut now, 1000.0);
    assert_eq!(*animation.frame(), last);
}

#[test]
fn disabled_animation_starts_complete_and_cannot_begin_later() {
    let mut animation = StartupLogoAnimation::new(false, 0.0);
    assert_eq!(animation.frame(), final_startup_logo_frame());
    assert!(animation.timer().is_none());
    animation.set_enabled(true, 0.0);
    assert_eq!(animation.frame(), final_startup_logo_frame());
    assert!(animation.timer().is_none());
}

#[test]
fn disabling_motion_or_hiding_a_running_presentation_settles_and_cancels_it() {
    let mut now = 0.0;
    let mut animation = StartupLogoAnimation::new(true, now);
    advance(&mut animation, &mut now, 140.0);
    animation.set_enabled(false, now);
    assert_eq!(animation.frame(), final_startup_logo_frame());
    assert!(animation.timer().is_none());
    animation.set_enabled(true, now);
    assert_eq!(animation.frame(), final_startup_logo_frame());
    assert!(animation.timer().is_none());
}

#[test]
fn a_late_scheduler_skips_overdue_frames_instead_of_extending_the_entrance() {
    let mut animation = StartupLogoAnimation::new(true, 0.0);
    // The 40 ms timer runs, but the clock already reads 1000 ms.
    assert_eq!(animation.next_deadline(), Some(40.0));
    animation.fire(1000.0);
    assert_eq!(animation.frame(), final_startup_logo_frame());
    assert!(animation.timer().is_none());
}

// ── startupBrandingRows.test.ts ────────────────────────────────────────────────────────────

fn intro() -> IntroRenderTimelineItem {
    IntroRenderTimelineItem {
        key: "intro".into(),
        padded: true,
        intro: IntroDetails {
            version: "0.1.18".into(),
            layout_mode: LayoutMode::Expanded,
            startup_header_mode: None,
            auth_label: "Authenticated".into(),
            workspace_label: "project".into(),
            provider_label: Tri::Value("Example Provider".into()),
            model_label: Tri::Value("Example Model (Low)".into()),
            middle_line: None,
            startup_model_label: Tri::Absent,
            usage_label: Tri::Absent,
            workspace_path: Tri::Value("~/project".into()),
            logo_style: Some(StartupLogoStyle::Minimal),
            logo_size: Tri::Absent,
            header_layout: None,
        },
    }
}

fn text(row: &Row) -> String {
    row.spans.iter().map(|span| span.text.as_str()).collect()
}

/// `text.slice(start)` in UTF-16 units, as the reference's assertions cut rows.
fn from(text: &str, start: usize) -> &str {
    ubume_text::js::slice(text, start as i64, i64::MAX)
}

fn rows_at(item: &IntroRenderTimelineItem, width: usize) -> Vec<Row> {
    build_compact_startup_rows_settled(item, width).expect("compact rows")
}

#[test]
fn minimal_and_simple_share_a_three_row_logo_and_identically_aligned_runtime_metadata() {
    for build in [build_minimal_startup_rows, build_simple_startup_rows] {
        let mut item = intro();
        item.intro.version = "9.8.7-dev local".into();
        let rows = build(&item, 100);
        assert_eq!(rows.len(), 3);
        let meta = |row: &Row| {
            from(&text(row), STARTUP_METADATA_OFFSET)
                .trim_end()
                .to_string()
        };
        assert_eq!(meta(&rows[0]), "Ubume CLI v9.8.7-dev local");
        assert_eq!(meta(&rows[1]), "Example Provider");
        assert_eq!(meta(&rows[2]), "~/project");
        let grid = startup_logo_grid(final_startup_logo_frame(), BASE_CELLS);
        for (index, row) in rows.iter().enumerate() {
            assert_eq!(
                ubume_text::js::slice(&text(row), 0, 12),
                startup_logo_row_text(&grid, index)
            );
        }
    }
    assert_eq!(
        build_minimal_startup_rows(&intro(), 100),
        build_simple_startup_rows(&intro(), 100)
    );
}

#[test]
fn metadata_never_moves_between_frames_and_logo_never_enters_its_column() {
    let item = intro();
    let settled = rows_at(&item, 100);
    for frame in STARTUP_LOGO_FRAMES.iter() {
        let rows = build_compact_startup_rows(&item, 100, frame).expect("rows");
        for (index, row) in rows.iter().enumerate() {
            let line = text(row);
            assert_eq!(ubume_text::js::slice(&line, 12, 14), "  ");
            assert_eq!(
                from(&line, STARTUP_METADATA_OFFSET),
                from(&text(&settled[index]), STARTUP_METADATA_OFFSET)
            );
            assert_eq!(string_width(&line), 100);
        }
    }
}

#[test]
fn narrow_layouts_hide_the_logo_and_keep_three_bounded_text_rows_including_unicode() {
    for width in [1, 8, 12, 20, 39, 40, 60, 120] {
        let mut item = intro();
        item.intro.workspace_path = Tri::Value("~/漢字/👩🏽‍💻/project".into());
        item.intro.model_label = Tri::Value("模型 ".repeat(30));
        let rows = rows_at(&item, width);
        assert_eq!(rows.len(), 3);
        for row in &rows {
            assert_eq!(string_width(&text(row)), width);
        }
        if width < 40 {
            assert!(
                !text(&rows[0])
                    .chars()
                    .any(|c| ('\u{2801}'..='\u{28ff}').contains(&c))
            );
            assert!(text(&rows[0]).starts_with('U'));
        }
    }
}

#[test]
fn missing_metadata_stays_truthful_while_preserving_all_three_rows() {
    let mut item = intro();
    item.intro.provider_label = Tri::Null;
    item.intro.model_label = Tri::Null;
    item.intro.workspace_path = Tri::Null;
    let missing = rows_at(&item, 100);
    assert_eq!(
        from(&text(&missing[1]), STARTUP_METADATA_OFFSET).trim(),
        "Provider unavailable"
    );
    assert_eq!(from(&text(&missing[2]), STARTUP_METADATA_OFFSET).trim(), "");
    let mut provider_only = intro();
    provider_only.intro.model_label = Tri::Null;
    let rows = rows_at(&provider_only, 100);
    assert_eq!(
        from(&text(&rows[1]), STARTUP_METADATA_OFFSET).trim(),
        "Example Provider"
    );
}

#[test]
fn branding_uses_semantic_theme_roles_without_embedded_ansi() {
    let mut item = intro();
    item.intro.middle_line = Some(StartupHeaderMiddleLine::ProviderModel);
    item.intro.provider_label = Tri::Value("bad\x07provider\x1b[31m\nnext".into());
    item.intro.workspace_path = Tri::Value("~/multi\nline/\u{2028}path".into());
    let rows = rows_at(&item, 100);
    for row in &rows {
        assert!(!text(row).chars().any(|c| c < '\x20' || c == '\x7f'));
    }
    let roles: Vec<Tone> = rows
        .iter()
        .flat_map(|row| row.spans.iter().filter_map(|span| span.tone))
        .collect();
    for role in [
        Tone::LogoPrimary,
        Tone::LogoSecondary,
        Tone::Provider,
        Tone::Model,
    ] {
        assert!(roles.contains(&role), "{role:?}");
    }
    for name in Theme::built_in_names() {
        let theme = Theme::built_in(name).expect("theme");
        assert_eq!(Tone::LogoPrimary.theme_token(), ThemeToken::LogoPrimary);
        assert_eq!(Tone::LogoSecondary.theme_token(), ThemeToken::LogoSecondary);
        assert_eq!(Tone::Provider.theme_token(), ThemeToken::Provider);
        assert_eq!(Tone::Model.theme_token(), ThemeToken::Model);
        assert!(
            theme
                .raw(ThemeToken::LogoPrimary)
                .is_some_and(|c| !c.is_empty())
        );
        assert!(
            theme
                .raw(ThemeToken::LogoSecondary)
                .is_some_and(|c| !c.is_empty())
        );
    }
}

#[test]
fn impact_changes_theme_roles_without_changing_geometry_or_metadata() {
    let assembled = &STARTUP_LOGO_FRAMES[STARTUP_LOGO_FRAMES.len() - 2];
    let impact = build_compact_startup_rows(&intro(), 100, assembled).expect("rows");
    let settled = rows_at(&intro(), 100);
    let texts = |rows: &[Row]| rows.iter().map(text).collect::<Vec<_>>();
    assert_eq!(texts(&impact), texts(&settled));
    assert!(
        impact[1]
            .spans
            .iter()
            .any(|span| span.tone == Some(Tone::Text)
                && span.text.chars().any(|c| "█▀▄".contains(c)))
    );
    assert!(
        settled[1]
            .spans
            .iter()
            .any(|span| span.tone == Some(Tone::LogoPrimary))
    );
}

#[test]
fn normal_bypasses_compact_branding() {
    // The tiny-viewport checks of this case go through the intro row builder of another
    // module; the compact builder's own refusal is checked here.
    let mut normal = intro();
    normal.intro.logo_style = Some(StartupLogoStyle::Normal);
    assert_eq!(build_compact_startup_rows_settled(&normal, 100), None);
    normal.intro.logo_style = None;
    assert_eq!(build_compact_startup_rows_settled(&normal, 100), None);
    for style in [StartupLogoStyle::Minimal, StartupLogoStyle::Simple] {
        let mut item = intro();
        item.intro.logo_style = Some(style);
        let rows = rows_at(&item, 35);
        assert_eq!(rows.len(), 3);
        assert!(text(&rows[0]).starts_with("Ubume CLI v"));
    }
}

#[test]
fn all_middle_line_modes_preserve_the_title_and_path_and_use_current_structured_metadata() {
    let cases = [
        (StartupHeaderMiddleLine::Provider, "Example Provider"),
        (StartupHeaderMiddleLine::Model, "Current Model"),
        (
            StartupHeaderMiddleLine::ProviderModel,
            "Example Provider · Current Model",
        ),
        (
            StartupHeaderMiddleLine::Usage,
            "Context: ~24% used (estimate)",
        ),
    ];
    for (mode, expected) in cases {
        let mut item = intro();
        item.intro.middle_line = Some(mode);
        item.intro.startup_model_label = Tri::Value("Current Model".into());
        item.intro.usage_label = Tri::Value("Context: ~24% used (estimate)".into());
        let rows = rows_at(&item, 100);
        assert_eq!(
            from(&text(&rows[1]), STARTUP_METADATA_OFFSET).trim(),
            expected
        );
        assert!(text(&rows[0]).contains("Ubume CLI v"));
        assert_eq!(
            from(&text(&rows[2]), STARTUP_METADATA_OFFSET).trim(),
            "~/project"
        );
        assert!(
            rows[2]
                .spans
                .iter()
                .any(|span| span.text.contains("~/project")
                    && span.tone == Some(Tone::Text)
                    && span.bold != Some(true))
        );
    }
    let mut hidden_item = intro();
    hidden_item.intro.middle_line = Some(StartupHeaderMiddleLine::Hidden);
    let hidden = rows_at(&hidden_item, 100);
    assert_eq!(hidden.len(), 3);
    assert_eq!(
        from(&text(&hidden[1]), STARTUP_METADATA_OFFSET).trim(),
        "~/project"
    );
    assert_eq!(from(&text(&hidden[2]), STARTUP_METADATA_OFFSET).trim(), "");
    assert_eq!(rows_at(&hidden_item, 20).len(), 2);
    let mut changed = intro();
    changed.intro.middle_line = Some(StartupHeaderMiddleLine::ProviderModel);
    changed.intro.provider_label = Tri::Value("Other Provider".into());
    changed.intro.startup_model_label = Tri::Value("Other Model".into());
    let rows = rows_at(&changed, 100);
    assert_eq!(
        from(&text(&rows[1]), STARTUP_METADATA_OFFSET).trim(),
        "Other Provider · Other Model"
    );
}

#[test]
fn larger_marks_center_their_metadata_beside_the_logo_at_a_proportional_gap() {
    for logo_rows in [4u32, 5, 6, 8, 10] {
        let size = StartupLogoSize {
            columns: logo_rows * 4,
            rows: logo_rows,
            gap: 2u32.max(ubume_text::js::round(logo_rows as f64 / 2.0) as u32),
        };
        let offset = (size.columns + size.gap) as usize;
        for middle_line in [
            StartupHeaderMiddleLine::Provider,
            StartupHeaderMiddleLine::Hidden,
        ] {
            let mut item = intro();
            item.intro.logo_size = Tri::Value(size);
            item.intro.middle_line = Some(middle_line);
            let built = rows_at(&item, 160);
            assert_eq!(built.len(), logo_rows as usize);
            let metadata: Vec<String> = built
                .iter()
                .map(|row| from(&text(row), offset).trim_end().to_string())
                .collect();
            let filled: Vec<usize> = metadata
                .iter()
                .enumerate()
                .filter(|(_, line)| !line.is_empty())
                .map(|(index, _)| index)
                .collect();
            let expected = if middle_line == StartupHeaderMiddleLine::Hidden {
                2
            } else {
                3
            };
            assert_eq!(filled.len(), expected);
            let (first, last) = (filled[0], filled[filled.len() - 1]);
            assert_eq!(last - first, expected - 1, "metadata rows stay adjacent");
            let bottom = logo_rows as usize - 1 - last;
            assert!(first.abs_diff(bottom) <= 1);
            assert!(metadata[first].starts_with("Ubume CLI v"));
            assert_eq!(metadata[last], "~/project");
            for row in &built {
                let line = text(row);
                assert_eq!(string_width(&line), 160);
                assert_eq!(
                    ubume_text::js::slice(&line, size.columns as i64, offset as i64),
                    " ".repeat(size.gap as usize)
                );
                assert!(
                    ubume_text::js::slice(&line, 0, size.columns as i64)
                        .chars()
                        .any(|c| "█▀▄".contains(c)),
                    "every header row carries logo"
                );
            }
        }
    }
}

#[test]
fn large_headers_stay_inside_their_width_with_long_unicode_and_control_character_labels() {
    let mut item = intro();
    item.intro.logo_size = Tri::Value(StartupLogoSize {
        columns: 40,
        rows: 10,
        gap: 5,
    });
    item.intro.workspace_path = Tri::Value(format!(
        "~/漢字/👩🏽‍💻/é́/{}",
        "very-long-directory-name/".repeat(12)
    ));
    item.intro.provider_label = Tri::Value("Prov\x1b[31mider\nwith newline".into());
    item.intro.model_label = Tri::Value("模型 ".repeat(40));
    item.intro.middle_line = Some(StartupHeaderMiddleLine::ProviderModel);
    for width in [69, 70, 100, 237, 297] {
        for row in rows_at(&item, width) {
            assert_eq!(string_width(&text(&row)), width);
            assert!(!text(&row).contains(['\x1b', '\n', '\r']));
        }
    }
}

#[test]
fn a_size_that_no_longer_fits_the_width_falls_back_to_the_base_mark_null_hides_it() {
    let large = StartupLogoSize {
        columns: 40,
        rows: 10,
        gap: 5,
    };
    let mut item = intro();
    item.intro.logo_size = Tri::Value(large);
    // 40 + 5 + 24 metadata columns = 69: one column short falls back to 12×3.
    assert_eq!(rows_at(&item, 69).len(), 10);
    let narrower = rows_at(&item, 68);
    assert_eq!(narrower.len(), 3);
    assert_eq!(narrower, rows_at(&intro(), 68));
    let mut hidden_item = intro();
    hidden_item.intro.logo_size = Tri::Null;
    let hidden = rows_at(&hidden_item, 120);
    assert_eq!(hidden.len(), 3);
    assert!(text(&hidden[0]).starts_with("Ubume CLI v"));
    assert!(!hidden.iter().any(|row| text(row).contains(['█', '▀', '▄'])));
}

#[test]
fn header_constraints_are_the_reference_values() {
    assert_eq!(HEADER_CONSTRAINTS.reference_columns, 97);
    assert_eq!(HEADER_CONSTRAINTS.minimum_wordmark_rows, WORDMARK_ROWS);
}
