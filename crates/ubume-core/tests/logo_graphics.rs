//! Replays the startup-graphics goldens dumped from the reference by
//! `parity/core/logo_graphics.ts`.

use serde_json::Value;
use sha2::{Digest, Sha256};
use ubume_core::config::settings::StartupLogoRendering;
use ubume_core::shared::startup_logo_dimensions::{LogoCellSize, STARTUP_LOGO_BASE_SIZE};
use ubume_core::terminal::startup_graphics::{
    GraphicsCapabilities, StartupGraphicsChannel, StartupGraphicsOptions, effective_logo_renderer,
    graphics_passthrough, kitty_image_commands, kitty_placeholder_row, kitty_placement_command,
    logo_renderer_status, resolve_logo_renderer,
};
use ubume_testkit::{Report, load_golden};

const REQUESTED: [StartupLogoRendering; 5] = [
    StartupLogoRendering::Auto,
    StartupLogoRendering::Kitty,
    StartupLogoRendering::Iterm2,
    StartupLogoRendering::Sixel,
    StartupLogoRendering::Solid,
];

fn bytes(spec: &Value) -> Vec<u8> {
    let len = spec["len"].as_u64().unwrap_or(0) as usize;
    let seed = spec["seed"].as_u64().unwrap_or(0) as usize;
    (0..len).map(|i| ((i * 31 + seed) & 255) as u8).collect()
}

/// The recorded form of an output: the text, or its length and SHA-256 when long.
fn recorded(text: &str) -> Value {
    if text.encode_utf16().count() <= 20000 {
        return Value::String(text.to_string());
    }
    let digest = Sha256::digest(text.as_bytes());
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    serde_json::json!({ "len": text.encode_utf16().count(), "sha256": hex })
}

fn size(value: &Value) -> Option<LogoCellSize> {
    if value.is_null() {
        return None;
    }
    Some(LogoCellSize {
        columns: value["columns"].as_u64()? as u32,
        rows: value["rows"].as_u64()? as u32,
    })
}

fn caps(value: &Value) -> GraphicsCapabilities {
    serde_json::from_value(value.clone()).expect("capabilities")
}

#[test]
fn renderer_decisions_match_the_reference() {
    let golden: Value = load_golden("core", "logo_graphics.json");
    let mut report = Report::default();
    for case in golden["decisions"].as_array().expect("decisions") {
        let capabilities = caps(&case["caps"]);
        let mut results = case["results"].as_array().expect("results").iter();
        for requested in REQUESTED {
            for true_color in [true, false] {
                let want = results.next().expect("result");
                let resolved = resolve_logo_renderer(requested, &capabilities, true_color);
                let got = serde_json::json!([
                    effective_logo_renderer(requested, &capabilities),
                    resolved.backend,
                    resolved.motion,
                    resolved.reason,
                    logo_renderer_status(requested, &capabilities, true_color),
                ]);
                report.check(
                    || format!("{} {requested} {true_color}", case["caps"]),
                    &got,
                    want,
                );
            }
        }
    }
    report.finish("logo renderer decisions");
}

#[test]
fn probe_replies_match_the_reference() {
    let golden: Value = load_golden("core", "logo_graphics.json");
    let mut report = Report::default();
    for (index, case) in golden["replies"]
        .as_array()
        .expect("replies")
        .iter()
        .enumerate()
    {
        let mut channel = StartupGraphicsChannel::new(StartupGraphicsOptions {
            tmux: case["tmux"].as_bool().unwrap_or(false),
            disabled: case["disabled"].as_bool().unwrap_or(false),
        });
        let mut ever_probed = false;
        for step in case["steps"].as_array().expect("steps") {
            if let Some(refresh) = step.get("probe").and_then(Value::as_bool) {
                let query = channel.probe(refresh);
                ever_probed |= query.is_some();
                report.check(
                    || format!("case {index} probe {refresh}"),
                    query.map(Value::String).unwrap_or(Value::Null),
                    step["query"].clone(),
                );
            } else if step.get("rasterFailure").is_some() {
                channel.report_raster_failure();
            } else if step.get("dispose").is_some() {
                channel.dispose();
            } else if let Some(reply) = step.get("reply").and_then(Value::as_str) {
                report.check(
                    || format!("case {index} delivered {reply:?}"),
                    ever_probed,
                    step["delivered"].as_bool().unwrap_or(false),
                );
                channel.handle_reply(reply);
            } else if step.get("caps").is_some() {
                report.check(
                    || format!("case {index} caps"),
                    channel.capabilities().clone(),
                    caps(&step["caps"]),
                );
                report.check(
                    || format!("case {index} notified"),
                    channel.revision(),
                    step["notified"].as_u64().unwrap_or(0),
                );
            }
        }
    }
    report.finish("logo probe replies");
}

#[test]
fn placeholders_uploads_and_passthrough_match_the_reference() {
    let golden: Value = load_golden("core", "logo_graphics.json");
    let mut report = Report::default();
    for case in golden["placeholders"].as_array().expect("placeholders") {
        let row = case["row"].as_u64().unwrap_or(0) as u32;
        let columns = case["columns"].as_u64().unwrap_or(0) as u32;
        let got = match kitty_placeholder_row(7, row, columns) {
            Ok(text) => serde_json::json!({ "ok": text }),
            Err(message) => serde_json::json!({ "err": format!("RangeError: {message}") }),
        };
        report.check(|| format!("{columns}x{row}"), got, case["result"].clone());
    }
    for case in golden["uploads"].as_array().expect("uploads") {
        let id = case["id"].as_u64().unwrap_or(0) as u32;
        let cell = size(&case["size"]).expect("size");
        let png = bytes(&case["png"]);
        report.check(
            || format!("upload {id} {}", png.len()),
            recorded(&kitty_image_commands(id, &png, cell)),
            case["commands"].clone(),
        );
        report.check(
            || format!("placement {id}"),
            Value::String(kitty_placement_command(id, cell)),
            case["placement"].clone(),
        );
    }
    for case in golden["passthrough"].as_array().expect("passthrough") {
        let data = case["data"].as_str().unwrap_or("");
        let tmux = case["tmux"].as_bool().unwrap_or(false);
        report.check(
            || format!("{data:?} {tmux}"),
            Value::String(graphics_passthrough(data, tmux)),
            case["out"].clone(),
        );
    }
    report.finish("logo placeholders and uploads");
}

#[test]
fn channel_scripts_match_the_reference() {
    let golden: Value = load_golden("core", "logo_graphics.json");
    let mut report = Report::default();
    for (index, script) in golden["scripts"]
        .as_array()
        .expect("scripts")
        .iter()
        .enumerate()
    {
        let mut channel = StartupGraphicsChannel::new(StartupGraphicsOptions {
            tmux: script["tmux"].as_bool().unwrap_or(false),
            disabled: false,
        });
        for (step, op) in script["ops"].as_array().expect("ops").iter().enumerate() {
            let what = || format!("script {index} step {step} {op}");
            match op["op"].as_str().unwrap_or("") {
                "stage" => {
                    let id = op["id"].as_u64().unwrap_or(0) as u32;
                    let tiles = op["tiles"].as_array().map(|tiles| {
                        tiles
                            .iter()
                            .map(|tile| tile.as_str().unwrap_or("").to_string())
                            .collect()
                    });
                    let cell = size(&op["size"]).unwrap_or(STARTUP_LOGO_BASE_SIZE);
                    let result = channel.stage(id, bytes(&op["png"]), tiles, cell);
                    let got = result
                        .err()
                        .map(|message| Value::String(format!("RangeError: {message}")))
                        .unwrap_or(Value::Null);
                    report.check(what, got, op["err"].clone());
                }
                "prepare" => {
                    let frame = op["frame"].as_str().unwrap_or("");
                    report.check(
                        what,
                        recorded(&channel.prepare_frame(frame)),
                        op["out"].clone(),
                    );
                }
                "transform" => {
                    let frame = op["frame"].as_str().unwrap_or("");
                    report.check(
                        what,
                        recorded(&channel.transform_frame(frame)),
                        op["out"].clone(),
                    );
                }
                "refresh" => {
                    report.check(
                        what,
                        Value::String(channel.refresh_placements()),
                        op["out"].clone(),
                    );
                }
                "rasterFailure" => {
                    channel.report_raster_failure();
                    report.check(what, channel.capabilities().clone(), caps(&op["caps"]));
                }
                "writeFailure" => {
                    channel.report_write_failure();
                    report.check(what, channel.capabilities().clone(), caps(&op["caps"]));
                }
                "dispose" => {
                    report.check(what, Value::String(channel.dispose()), op["out"].clone());
                }
                other => panic!("unknown op {other}"),
            }
        }
    }
    report.finish("logo channel scripts");
}
