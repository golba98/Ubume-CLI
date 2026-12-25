//! Replays the hook scenarios dumped from the reference by `parity/ui/logo_graphic.ts`, and
//! ports `useStartupLogoGraphic.test.tsx`.

use std::sync::Arc;

use serde_json::{Value, json};
use ubume_core::config::settings::StartupLogoRendering;
use ubume_core::shared::startup_logo_dimensions::LogoCellSize;
use ubume_core::terminal::startup_graphics::{StartupGraphicsChannel, StartupGraphicsOptions};
use ubume_testkit::{Report, load_golden};
use ubume_ui::render::startup_animation::{STARTUP_LOGO_FRAMES, final_startup_logo_frame};
use ubume_ui::render::startup_logo_raster::{
    LogoRaster, LogoRasterOptions, RasterBackend, RasterError, StartupLogoRasterizer,
};
use ubume_ui::render::use_startup_graphics_capabilities::startup_graphics_capabilities;
use ubume_ui::render::use_startup_logo_animation::StartupLogoAnimation;
use ubume_ui::render::use_startup_logo_graphic::{
    LogoGraphicInputs, LogoGraphicUpdate, LogoRasterRequest, StartupLogoGraphic,
};
use ubume_ui::theme::Theme;

fn fnv(text: &str) -> String {
    let mut hash: u32 = 0x811c9dc5;
    for &byte in text.as_bytes() {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(0x01000193);
    }
    format!("{hash:08x}")
}

fn uint(value: &Value) -> u32 {
    value.as_u64().unwrap_or(0) as u32
}

fn backend_id(backend: RasterBackend) -> &'static str {
    match backend {
        RasterBackend::Kitty => "kitty",
        RasterBackend::Iterm2 => "iterm2",
        RasterBackend::Sixel => "sixel",
    }
}

fn options_json(options: &LogoRasterOptions) -> Value {
    let size = options.size.unwrap_or(LogoCellSize {
        columns: 12,
        rows: 3,
    });
    json!({
        "backend": backend_id(options.backend),
        "cellWidth": options.cell_width,
        "cellHeight": options.cell_height,
        "background": options.background,
        "size": { "columns": size.columns, "rows": size.rows },
    })
}

/// The scenario's custom theme overrides, as the script lists them.
fn custom_theme(index: u64) -> Value {
    [
        json!({ "logoPrimary": "red" }),
        json!({ "logoPrimary": "#abc" }),
        json!({ "bg": "#101010" }),
        json!({ "text": "#FFFFFF", "logoSecondary": "#000" }),
        json!({ "logoSecondary": "#12345" }),
    ][index as usize]
        .clone()
}

/// Numbers in the golden compare as doubles, as the reference's JSON holds them.
fn normalize(value: Value) -> Value {
    match value {
        Value::Number(number) => json!(number.as_f64().unwrap_or(f64::NAN)),
        Value::Array(items) => Value::Array(items.into_iter().map(normalize).collect()),
        Value::Object(map) => {
            Value::Object(map.into_iter().map(|(k, v)| (k, normalize(v))).collect())
        }
        other => other,
    }
}

struct Driver {
    graphic: StartupLogoGraphic,
    channel: StartupGraphicsChannel,
    registered: bool,
    requests: Vec<LogoRasterRequest>,
    seen: usize,
    queries: u32,
    props: Value,
}

impl Driver {
    fn render(&mut self) {
        let props = self.props.clone();
        let theme = match props["custom"].as_u64() {
            Some(index) => Theme::resolve("custom", custom_theme(index).as_object()),
            None => Theme::resolve(props["theme"].as_str().unwrap_or("dark"), None),
        };
        let inputs = LogoGraphicInputs {
            frame: &STARTUP_LOGO_FRAMES[props["frame"].as_u64().unwrap_or(0) as usize],
            requested: StartupLogoRendering::from_id(props["requested"].as_str().unwrap_or(""))
                .expect("requested"),
            enabled: props["enabled"].as_bool().unwrap_or(false),
            size: LogoCellSize {
                columns: uint(&props["size"]["columns"]),
                rows: uint(&props["size"]["rows"]),
            },
            paused: props["paused"].as_bool().unwrap_or(false),
            theme: &theme,
            color_depth: props["depth"].as_u64().map(|depth| depth as u32),
        };
        let channel = self.registered.then_some(&mut self.channel);
        let LogoGraphicUpdate {
            query,
            raster,
            warm,
        } = self.graphic.update(&inputs, channel);
        assert!(warm.is_none());
        if query.is_some() {
            self.queries += 1;
        }
        self.requests.extend(raster);
    }

    fn observe(&mut self) -> Value {
        let fresh: Vec<Value> = self.requests[self.seen..]
            .iter()
            .map(|request| json!({ "svg": fnv(&request.svg), "options": options_json(&request.options) }))
            .collect();
        self.seen = self.requests.len();
        let depth = self.props["depth"].as_u64().map(|depth| depth as u32);
        let view = startup_graphics_capabilities(self.registered.then_some(&self.channel), depth);
        normalize(json!({
            "id": self.graphic.image_id(),
            "trueColor": view.true_color,
            "queries": self.queries,
            "requests": fresh,
            "rasterFailed": self.channel.capabilities().raster_failed == Some(true),
        }))
    }
}

#[test]
fn hook_scenarios_match_the_reference() {
    let golden: Value = load_golden("ui", "logo_graphic.json");
    let mut report = Report::default();
    for (index, scenario) in golden["scenarios"]
        .as_array()
        .expect("scenarios")
        .iter()
        .enumerate()
    {
        let mut driver = Driver {
            graphic: StartupLogoGraphic::new(false),
            channel: StartupGraphicsChannel::new(StartupGraphicsOptions {
                tmux: scenario["tmux"].as_bool().unwrap_or(false),
                disabled: scenario["disabled"].as_bool().unwrap_or(false),
            }),
            registered: scenario["registered"].as_bool().unwrap_or(false),
            requests: Vec::new(),
            seen: 0,
            queries: 0,
            props: Value::Null,
        };
        for (number, step) in scenario["steps"]
            .as_array()
            .expect("steps")
            .iter()
            .enumerate()
        {
            match step["op"].as_str().unwrap_or("") {
                "mount" | "rerender" => {
                    driver.props = step["props"].clone();
                    driver.render();
                }
                "reply" => {
                    if driver
                        .channel
                        .handle_reply(step["text"].as_str().unwrap_or(""))
                    {
                        driver.render();
                    }
                }
                "resolve" | "reject" => {
                    let request = &driver.requests[step["request"].as_u64().unwrap_or(0) as usize];
                    let result = if step["op"] == "reject" {
                        Err(RasterError::Failed("raster failed".to_string()))
                    } else {
                        Ok(LogoRaster {
                            id: uint(&step["id"]),
                            png: Arc::from(vec![1u8, 7]),
                            tiles: step["tiles"].as_array().map(|tiles| {
                                tiles
                                    .iter()
                                    .map(|tile| tile.as_str().unwrap_or("").to_string())
                                    .collect()
                            }),
                        })
                    };
                    let token = request.token;
                    if driver.graphic.complete(token, result, &mut driver.channel) {
                        driver.render();
                    }
                }
                other => panic!("unknown op {other}"),
            }
            let mut want = step.clone();
            let want = want.as_object_mut().expect("step");
            for key in ["op", "props", "text", "request", "tiles"] {
                want.remove(key);
            }
            if step["op"] == "resolve" {
                want.remove("id");
                want.insert("id".into(), step["id"].clone());
            }
            let got = driver.observe();
            let want = normalize(Value::Object(want.clone()));
            report.check(
                || format!("scenario {index} step {number} {}", step["op"]),
                got,
                want,
            );
        }
        driver.graphic.unmount();
        for late in scenario["late"].as_array().expect("late") {
            let request = &driver.requests[late["request"].as_u64().unwrap_or(0) as usize];
            let id = 1000 + late["request"].as_u64().unwrap_or(0) as u32;
            let token = request.token;
            driver.graphic.complete(
                token,
                Ok(LogoRaster {
                    id,
                    png: Arc::from(vec![1u8]),
                    tiles: None,
                }),
                &mut driver.channel,
            );
            let frame = format!("\x1b[38;2;0;{};{}m\u{10eeee}", (id >> 8) & 255, id & 255);
            report.check(
                || format!("scenario {index} late {id}"),
                driver.channel.prepare_frame(&frame).contains("a=t"),
                late["uploads"].as_bool().unwrap_or(true),
            );
        }
    }
    report.finish("logo_graphic scenarios");
}

// ── useStartupLogoGraphic.test.tsx ─────────────────────────────────────────────────────────

const KITTY_REPLY: &str = "\x1b_Gi=314159;OK\x1b\\\x1bP>|kitty(0.47.1)\x1b\\";

fn inputs<'a>(
    theme: &'a Theme,
    requested: StartupLogoRendering,
    size: LogoCellSize,
    paused: bool,
) -> LogoGraphicInputs<'a> {
    LogoGraphicInputs {
        frame: final_startup_logo_frame(),
        requested,
        enabled: true,
        size,
        paused,
        theme,
        color_depth: Some(24),
    }
}

fn raster(id: u32, byte: u8) -> Result<LogoRaster, RasterError> {
    Ok(LogoRaster {
        id,
        png: Arc::from(vec![byte]),
        tiles: None,
    })
}

fn base() -> LogoCellSize {
    LogoCellSize {
        columns: 12,
        rows: 3,
    }
}

fn rows(rows: u32) -> LogoCellSize {
    LogoCellSize {
        columns: rows * 4,
        rows,
    }
}

/// A channel that answered the probe as kitty 0.47.1 does.
fn kitty_channel(
    graphic: &mut StartupLogoGraphic,
    theme: &Theme,
    size: LogoCellSize,
) -> StartupGraphicsChannel {
    let mut channel = StartupGraphicsChannel::new(StartupGraphicsOptions::default());
    let update = graphic.update(
        &inputs(theme, StartupLogoRendering::Auto, size, true),
        Some(&mut channel),
    );
    assert!(update.query.is_some());
    assert!(channel.handle_reply(KITTY_REPLY));
    channel
}

#[test]
fn graphical_asset_recolors_without_replay_and_ignores_asynchronous_work_after_unmount() {
    let dark = Theme::built_in("dark").expect("dark");
    let purple = Theme::built_in("purple").expect("purple");
    let mono = Theme::built_in("mono").expect("mono");
    let animation = StartupLogoAnimation::new(false, 0.0);
    assert_eq!(animation.frame().at_ms, 520.0);
    let mut channel = StartupGraphicsChannel::new(StartupGraphicsOptions::default());
    let mut graphic = StartupLogoGraphic::new(false);
    let mut requests: Vec<LogoRasterRequest> = Vec::new();
    let frame = animation.frame();
    let render = |graphic: &mut StartupLogoGraphic,
                  channel: &mut StartupGraphicsChannel,
                  theme: &Theme,
                  requests: &mut Vec<LogoRasterRequest>| {
        let update = graphic.update(
            &LogoGraphicInputs {
                frame,
                ..inputs(theme, StartupLogoRendering::Iterm2, base(), false)
            },
            Some(channel),
        );
        requests.extend(update.raster);
        update.query
    };
    assert!(render(&mut graphic, &mut channel, dark, &mut requests).is_some());
    render(&mut graphic, &mut channel, dark, &mut requests);
    channel.handle_reply("\x1b_Gi=314159;OK\x1b\\");
    render(&mut graphic, &mut channel, dark, &mut requests);
    channel.handle_reply("\x1bP>|kitty(0.47.1)\x1b\\");
    render(&mut graphic, &mut channel, dark, &mut requests);
    let token = |requests: &Vec<LogoRasterRequest>, index: usize| requests[index].token;
    assert_eq!(requests.len(), 1);
    assert!(graphic.complete(token(&requests, 0), raster(123, 1), &mut channel));
    render(&mut graphic, &mut channel, dark, &mut requests);
    assert_eq!(graphic.image_id(), Some(123));
    render(&mut graphic, &mut channel, purple, &mut requests);
    assert_eq!(
        graphic.image_id(),
        Some(123),
        "retain the graphical frame while recoloring, never flash blocks"
    );
    assert_eq!(requests.len(), 2);
    assert_ne!(requests[0].svg, requests[1].svg);
    graphic.complete(token(&requests, 1), raster(124, 2), &mut channel);
    render(&mut graphic, &mut channel, purple, &mut requests);
    assert_eq!(graphic.image_id(), Some(124));
    render(&mut graphic, &mut channel, mono, &mut requests);
    graphic.unmount();
    assert!(!graphic.complete(token(&requests, 2), raster(125, 3), &mut channel));
    assert!(
        !channel
            .prepare_frame("\x1b[38;2;0;0;125m\u{10eeee}")
            .contains("a=t")
    );
}

#[test]
fn resize_suspension_prepares_only_the_settled_region_without_restarting_animation() {
    let dark = Theme::built_in("dark").expect("dark");
    let mut graphic = StartupLogoGraphic::new(false);
    let mut channel = kitty_channel(&mut graphic, dark, rows(3));
    let mut sizes = Vec::new();
    let mut drive =
        |graphic: &mut StartupLogoGraphic, channel: &mut StartupGraphicsChannel, size, paused| {
            let update = graphic.update(
                &inputs(dark, StartupLogoRendering::Auto, size, paused),
                Some(channel),
            );
            if let Some(request) = update.raster {
                let size = request.options.size.expect("size");
                sizes.push(size.rows);
                let id = 200 + sizes.len() as u32;
                if graphic.complete(request.token, raster(id, 1), channel) {
                    graphic.update(
                        &inputs(dark, StartupLogoRendering::Auto, size, paused),
                        Some(channel),
                    );
                }
            }
        };
    drive(&mut graphic, &mut channel, rows(3), true);
    drive(&mut graphic, &mut channel, rows(3), false);
    assert_eq!(graphic.image_id(), Some(201));
    for count in [4, 5, 6, 7, 8] {
        drive(&mut graphic, &mut channel, rows(count), true);
    }
    drive(&mut graphic, &mut channel, rows(8), false);
    assert_eq!(sizes, [3, 8]);
    assert_eq!(graphic.image_id(), Some(202));
}

#[test]
fn a_failing_rasterizer_degrades_to_solid_once_and_is_not_retried_on_every_resize() {
    let dark = Theme::built_in("dark").expect("dark");
    let mut graphic = StartupLogoGraphic::new(false);
    let mut channel = kitty_channel(&mut graphic, dark, rows(3));
    let mut calls = 0;
    for count in [3, 3, 4, 5, 6, 8, 3] {
        let update = graphic.update(
            &inputs(dark, StartupLogoRendering::Auto, rows(count), false),
            Some(&mut channel),
        );
        if let Some(request) = update.raster {
            calls += 1;
            let failure = Err(RasterError::Failed("sharp unavailable".to_string()));
            if graphic.complete(request.token, failure, &mut channel) {
                graphic.update(
                    &inputs(dark, StartupLogoRendering::Auto, rows(count), false),
                    Some(&mut channel),
                );
            }
        }
        assert_eq!(graphic.image_id(), None);
    }
    assert_eq!(
        calls, 1,
        "resizes after a deterministic failure do not re-attempt"
    );
    assert_eq!(channel.capabilities().raster_failed, Some(true));
}

#[test]
fn a_resize_never_places_an_image_prepared_for_a_different_cell_region() {
    let dark = Theme::built_in("dark").expect("dark");
    let mut graphic = StartupLogoGraphic::new(false);
    let mut channel = kitty_channel(&mut graphic, dark, rows(3));
    let render = |graphic: &mut StartupLogoGraphic, channel: &mut StartupGraphicsChannel, count| {
        graphic
            .update(
                &inputs(dark, StartupLogoRendering::Auto, rows(count), false),
                Some(channel),
            )
            .raster
    };
    let first = render(&mut graphic, &mut channel, 3).expect("first request");
    assert!(graphic.complete(first.token, raster(11, 1), &mut channel));
    render(&mut graphic, &mut channel, 3);
    assert_eq!(graphic.image_id(), Some(11));
    let superseded = render(&mut graphic, &mut channel, 5).expect("request at 5 rows");
    assert_eq!(superseded.options.size, Some(rows(5)));
    assert_eq!(
        graphic.image_id(),
        None,
        "solid at the new size until its own image is ready"
    );
    let latest = render(&mut graphic, &mut channel, 8).expect("request at 8 rows");
    assert_eq!(latest.options.size, Some(rows(8)));
    // A late result for an intermediate size must not be adopted for the new region.
    assert!(!graphic.complete(superseded.token, raster(12, 2), &mut channel));
    assert_eq!(graphic.image_id(), None);
    assert!(graphic.complete(latest.token, raster(13, 3), &mut channel));
    render(&mut graphic, &mut channel, 8);
    assert_eq!(graphic.image_id(), Some(13));
    assert!(
        channel
            .prepare_frame("\x1b[38;2;0;0;13m\u{10eeee}")
            .contains("i=13,p=1,c=32,r=8"),
        "the staged image is placed at its own size"
    );
}

// ── Frames prepared ahead ──────────────────────────────────────────────────────────────────

#[test]
fn animation_frames_are_prepared_ahead_only_while_the_animation_runs() {
    let dark = Theme::built_in("dark").expect("dark");
    let mut graphic = StartupLogoGraphic::new(true);
    let mut channel = kitty_channel(&mut graphic, dark, base());
    let running = LogoGraphicInputs {
        frame: &STARTUP_LOGO_FRAMES[2],
        ..inputs(dark, StartupLogoRendering::Auto, base(), false)
    };
    let update = graphic.update(&running, Some(&mut channel));
    let warm = update.warm.expect("frames prepared ahead");
    assert_eq!(warm.svgs.len(), STARTUP_LOGO_FRAMES.len());
    assert_eq!(warm.svgs[2], update.raster.expect("current frame").svg);
    assert!(graphic.warming(warm.token));
    // Each frame prepares from the rasterizer's cache afterwards.
    let mut rasterizer = StartupLogoRasterizer::new(1);
    let ids: Vec<u32> = warm
        .svgs
        .iter()
        .map(|svg| rasterizer.rasterize(svg, &warm.options).expect("frame").id)
        .collect();
    let distinct: std::collections::HashSet<&String> = warm.svgs.iter().collect();
    assert_eq!(rasterizer.cached_len(), distinct.len());
    // A later frame changes nothing the warming depends on.
    let next = LogoGraphicInputs {
        frame: &STARTUP_LOGO_FRAMES[3],
        ..running
    };
    assert!(graphic.update(&next, Some(&mut channel)).warm.is_none());
    assert!(graphic.warming(warm.token));
    // The final frame ends it.
    let done = LogoGraphicInputs {
        frame: final_startup_logo_frame(),
        ..running
    };
    let update = graphic.update(&done, Some(&mut channel));
    assert!(update.warm.is_none());
    assert!(!graphic.warming(warm.token));
    let request = update.raster.expect("final frame");
    let again = rasterizer
        .rasterize(&request.svg, &request.options)
        .expect("cached");
    assert_eq!(again.id, *ids.last().expect("ids"));
    // A pause stops it too.
    let mut paused_graphic = StartupLogoGraphic::new(true);
    let mut channel = kitty_channel(&mut paused_graphic, dark, base());
    let paused = LogoGraphicInputs {
        paused: true,
        ..running
    };
    assert!(
        paused_graphic
            .update(&paused, Some(&mut channel))
            .warm
            .is_none()
    );
}
