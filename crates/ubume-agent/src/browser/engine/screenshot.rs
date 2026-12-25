//! Screenshots as Playwright takes them: animations held, the caret hidden, the masked
//! elements covered, at one pixel for each CSS pixel.
//!
//! Playwright draws the covers in the page, whose styles and scripts can take them away again.
//! Here the same places are also painted over in the finished picture.

use std::collections::HashMap;
use std::io::Cursor;
use std::time::Duration;

use base64::Engine;
use image::ImageFormat;
use ubume_json::{Value, json};

use super::actions::{self, Rect, bounding_box, framed_box};
use super::locator::{Element, Fault, Found, Locator, Selector, backoff};
use super::{Failure, FailureKind, Frame, Limit, Page};

/// The colour of a mask, for the page and for the picture.
const MASK: &str = "#F0F";
const MASK_PIXEL: [u8; 3] = [255, 0, 255];

/// How long a masked frame has to draw its masks.
const PAINT_WAIT: Duration = Duration::from_secs(2);

/// Settles after two frames of the isolated world, whose `requestAnimationFrame` the page
/// cannot replace, or with `false` when the time is up. Playwright takes the picture as soon
/// as the masks are added, and a frame in a process of its own has then often not painted
/// them: the secrets they cover show.
const PAINTED: &str = "function(limit) { return new Promise((done) => { const late = setTimeout(() => done(false), limit); requestAnimationFrame(() => requestAnimationFrame(() => { clearTimeout(late); done(true); })); }); }";

/// A part of the document to photograph, in CSS pixels.
#[derive(Debug, PartialEq)]
struct Area {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    /// Whether all of it is inside the viewport.
    fits: bool,
}

/// A picture as Chromium took it.
struct Taken {
    png: Vec<u8>,
    /// The point of the document at its corner.
    corner: (f64, f64),
    /// Its pixels for a CSS pixel.
    scale: f64,
}

/// The whole pixels around a box.
fn enclosing(x: f64, y: f64, width: f64, height: f64) -> (f64, f64, f64, f64) {
    let left = (x + 1e-3).floor();
    let top = (y + 1e-3).floor();
    let right = (x + width - 1e-3).ceil();
    let bottom = (y + height - 1e-3).ceil();
    (left, top, right - left, bottom - top)
}

impl Frame {
    fn can_be_frozen(&self) -> bool {
        let state = self.page.connection.lock();
        state
            .pages
            .get(&self.page.target)
            .and_then(|page| page.frames.get(&self.id))
            .is_some_and(|frame| frame.utility.is_some() && frame.pending.is_none())
    }
}

impl Page {
    /// A PNG of the viewport, or of one element, with everything `mask` matches covered; one
    /// pixel for each CSS pixel, as the viewport is set to. A
    /// mask that cannot be applied fails the call.
    pub fn screenshot(
        &self,
        target: Option<&Locator>,
        mask: &[Locator],
        limit: Limit<'_>,
    ) -> Result<Vec<u8>, Failure> {
        self.screenshot_with(target, &|| mask.to_vec(), limit)
    }

    /// [`Page::screenshot`] with everything `secret` matches covered in every frame, those
    /// included that come up while the picture is taken.
    pub fn screenshot_without(
        &self,
        target: Option<&Locator>,
        secret: &Selector,
        limit: Limit<'_>,
    ) -> Result<Vec<u8>, Failure> {
        let everywhere = || {
            let frames = self.frames().into_iter();
            frames.map(|frame| frame.locator(secret.clone())).collect()
        };
        self.screenshot_with(target, &everywhere, limit)
    }

    fn screenshot_with(
        &self,
        target: Option<&Locator>,
        mask: &dyn Fn() -> Vec<Locator>,
        limit: Limit<'_>,
    ) -> Result<Vec<u8>, Failure> {
        let result = match target {
            None => self.photograph(mask, None, limit),
            Some(locator) => locator.with(limit, false, |element| {
                self.photograph(mask, Some(element), limit)
                    .map(Some)
                    .map_err(Fault::Fatal)
            }),
        };
        // Sent without waiting, so that it also happens after a cancel.
        self.in_every_frame("this.unmask(); this.thawAnimations();");
        result
    }

    /// Runs statements on the page script of every frame that has one, without waiting.
    fn in_every_frame(&self, statements: &str) {
        let mut state = self.connection.lock();
        let Some(page) = state.pages.get(&self.target) else {
            return;
        };
        let scripts: Vec<(String, String)> = page
            .frames
            .values()
            .filter_map(|frame| {
                let ((session, _), object) = frame.script.clone()?;
                Some((session, object))
            })
            .collect();
        for (session, object) in scripts {
            state.tell(
                &session,
                "Runtime.callFunctionOn",
                json!({
                    "functionDeclaration": format!("function() {{ {statements} }}"),
                    "objectId": object
                }),
            );
        }
    }

    fn photograph(
        &self,
        mask: &dyn Fn() -> Vec<Locator>,
        element: Option<&Element>,
        limit: Limit<'_>,
    ) -> Result<Vec<u8>, Failure> {
        for frame in self.frames() {
            let frozen = backoff(&self.connection, limit, || {
                // As Playwright, a frame without a world or on its way elsewhere is not
                // waited for. One that is masked is waited for in `cover`, before the picture.
                if !frame.can_be_frozen() {
                    return Ok(Some(()));
                }
                let script = frame.script(limit)?;
                self.connection.call(
                    &script.session,
                    "Runtime.callFunctionOn",
                    json!({
                        // Covers left from before go first, as Playwright hides highlights.
                        "functionDeclaration": "function() { this.unmask(); this.freezeAnimations(); }",
                        "objectId": script.object
                    }),
                    limit,
                )?;
                Ok(Some(()))
            });
            // A frame that cannot be frozen does not stop the picture, as in Playwright.
            if let Err(failure) = frozen
                && failure.kind != FailureKind::Failed
            {
                return Err(failure);
            }
        }
        let fonts = element.map_or_else(|| self.main_frame(), |element| element.frame.clone());
        if let Ok((session, context)) = fonts.utility(limit) {
            let _ = self.connection.call(
                &session,
                "Runtime.evaluate",
                json!({ "expression": "document.fonts.ready.then(() => {})", "contextId": context, "awaitPromise": true }),
                limit,
            );
        }
        let area = match element {
            Some(element) => Some(self.element_area(element, limit)?),
            None => None,
        };
        // Kept until the picture is taken: the objects are released with them.
        let covers = mask();
        let _covered = self.cover(&covers, area.as_ref(), limit)?;
        let mut secret = self.places(&covers, limit)?;
        let taken = self.capture(area, limit)?;
        // Whatever moved, or came up, before the picture was taken is there by now.
        secret.extend(self.places(&mask(), limit)?);
        paint(taken, &secret)
    }

    /// Where the elements are that `mask` matches now, in the document's coordinates.
    fn places(&self, mask: &[Locator], limit: Limit<'_>) -> Result<Vec<Rect>, Failure> {
        let mut places = Vec::new();
        for locator in mask {
            let found = backoff(&self.connection, limit, || {
                if locator.frame.is_detached() {
                    return Ok(Some(Vec::new()));
                }
                let found = locator.resolve(limit)?;
                let mut boxes = Vec::new();
                for element in &found.elements {
                    boxes.extend(framed_box(element, limit)?);
                }
                Ok(Some(boxes))
            })?;
            places.extend(found);
        }
        if places.is_empty() {
            return Ok(places);
        }
        let scroll = actions::main_value(self, "({ x: scrollX, y: scrollY })", limit)
            .map_err(Fault::into_failure)?;
        for place in &mut places {
            place.x += scroll["x"].as_f64().unwrap_or(0.0);
            place.y += scroll["y"].as_f64().unwrap_or(0.0);
        }
        Ok(places)
    }

    fn element_area(&self, element: &Element, limit: Limit<'_>) -> Result<Area, Failure> {
        backoff(&self.connection, limit, || {
            let states = element.script(
                "function(node, states) { return this.checkElementStates(node, states); }",
                &[json!(["visible", "stable"])],
                true,
                limit,
            )?;
            if states == json!("error:notconnected") {
                return Err(Fault::Fatal(Failure::failed(
                    "Element is not attached to the DOM",
                )));
            }
            if states.is_object() {
                return Ok(None);
            }
            if actions::scroll_into_view(element, limit)?.is_some() {
                return Ok(None);
            }
            let found = bounding_box(element, limit)?
                .filter(|found| found.width != 0.0 && found.height != 0.0);
            let Some(found) = found else {
                return Err(Fault::Fatal(Failure::failed(
                    "Node is either not visible or not an HTMLElement",
                )));
            };
            let (width, height) = actions::viewport(self, limit)?;
            let scroll = actions::main_value(self, "({ x: scrollX, y: scrollY })", limit)?;
            let (x, y, wide, high) = enclosing(
                found.x + scroll["x"].as_f64().unwrap_or(0.0),
                found.y + scroll["y"].as_f64().unwrap_or(0.0),
                found.width,
                found.height,
            );
            Ok(Some(Area {
                x,
                y,
                width: wide,
                height: high,
                fits: found.width <= width && found.height <= height,
            }))
        })
    }

    fn cover(
        &self,
        mask: &[Locator],
        area: Option<&Area>,
        limit: Limit<'_>,
    ) -> Result<Vec<Found>, Failure> {
        let mut covered = Vec::new();
        let mut frames: HashMap<String, Vec<String>> = HashMap::new();
        let mut scripts = HashMap::new();
        for locator in mask {
            if locator.frame.is_detached() {
                continue;
            }
            let found = backoff(&self.connection, limit, || {
                if locator.frame.is_detached() {
                    return Ok(Some(None));
                }
                let found = locator.resolve(limit)?;
                let script = locator.frame.script(limit)?;
                Ok(Some(Some((found, script))))
            })?;
            let Some((found, script)) = found else {
                continue;
            };
            frames
                .entry(locator.frame.id.clone())
                .or_default()
                .extend(found.elements.iter().map(|element| element.object.clone()));
            scripts.insert(locator.frame.id.clone(), script);
            covered.push(found);
        }
        let mut masked = Vec::new();
        for (frame, elements) in frames {
            let Some(script) = scripts.get(&frame) else {
                continue;
            };
            if elements.is_empty() {
                continue;
            }
            let mut arguments = vec![json!({ "value": MASK })];
            arguments.extend(elements.iter().map(|object| json!({ "objectId": object })));
            let answer = self.connection.call(
                &script.session,
                "Runtime.callFunctionOn",
                json!({
                    "functionDeclaration": "function(color, ...elements) { this.maskElements(elements, color); }",
                    "objectId": script.object,
                    "arguments": arguments,
                    "returnByValue": true,
                    "awaitPromise": true
                }),
                limit,
            )?;
            super::locator::returned(answer).map_err(Fault::into_failure)?;
            masked.push((frame, script.clone()));
        }
        for (frame, script) in masked {
            let answer = self.connection.call(
                &script.session,
                "Runtime.callFunctionOn",
                json!({
                    "functionDeclaration": PAINTED,
                    "objectId": script.object,
                    "arguments": [{ "value": PAINT_WAIT.as_millis() as u64 }],
                    "returnByValue": true,
                    "awaitPromise": true
                }),
                limit,
            )?;
            let answer = super::locator::returned(answer).map_err(Fault::into_failure)?;
            if answer["value"] != json!(true) && self.shows(&frame, area, limit)? {
                return Err(Failure::failed(
                    "A masked frame was not drawn in time, so no screenshot was taken",
                ));
            }
        }
        Ok(covered)
    }

    /// Whether any of a frame can be in the picture. A frame element without a box draws
    /// nothing, and one outside the pictured part of the main frame is not in it. Whatever
    /// else cannot be told counts as shown.
    fn shows(&self, frame: &str, area: Option<&Area>, limit: Limit<'_>) -> Result<bool, Failure> {
        let mut at = frame.to_string();
        loop {
            let (parent, session, top) = {
                let state = self.connection.lock();
                let Some(page) = state.pages.get(&self.target) else {
                    return Ok(true);
                };
                let Some(found) = page.frames.get(&at) else {
                    return Ok(false);
                };
                let Some(parent) = found.parent.clone() else {
                    return Ok(true);
                };
                let Some(session) = page.session_of(&parent).map(str::to_string) else {
                    return Ok(true);
                };
                let top = session == page.session;
                (parent, session, top)
            };
            let owner = self.connection.call(
                &session,
                "DOM.getFrameOwner",
                json!({ "frameId": at }),
                limit,
            )?;
            let quads = self.connection.call(
                &session,
                "DOM.getContentQuads",
                json!({ "backendNodeId": owner["backendNodeId"] }),
                limit,
            );
            let quads = match quads {
                Ok(quads) => quads,
                Err(failure) if failure.message.contains("Could not compute") => return Ok(false),
                Err(failure) => return Err(failure),
            };
            let boxes: Vec<[f64; 4]> = quads["quads"]
                .as_array()
                .into_iter()
                .flatten()
                .map(enclosing_quad)
                .filter(|[left, top, right, bottom]| right - left > 0.5 && bottom - top > 0.5)
                .collect();
            if boxes.is_empty() {
                return Ok(false);
            }
            if !top {
                at = parent;
                continue;
            }
            let (left, up, width, height) = match area {
                Some(area) => {
                    let scroll = actions::main_value(self, "({ x: scrollX, y: scrollY })", limit)
                        .map_err(Fault::into_failure)?;
                    let x = scroll["x"].as_f64().unwrap_or(0.0);
                    let y = scroll["y"].as_f64().unwrap_or(0.0);
                    (area.x - x, area.y - y, area.width, area.height)
                }
                None => {
                    let (width, height) =
                        actions::viewport(self, limit).map_err(Fault::into_failure)?;
                    (0.0, 0.0, width, height)
                }
            };
            return Ok(boxes.iter().any(|[x, y, right, bottom]| {
                *x < left + width && *right > left && *y < up + height && *bottom > up
            }));
        }
    }

    fn capture(&self, area: Option<Area>, limit: Limit<'_>) -> Result<Taken, Failure> {
        let metrics = self.call("Page.getLayoutMetrics", json!({}), limit)?;
        let visual = &metrics["visualViewport"];
        let number = |value: &Value| value.as_f64().unwrap_or(0.0);
        let zoom = visual["scale"].as_f64().unwrap_or(1.0);
        let (area, scale) = match area {
            Some(area) => (area, 1.0),
            None => {
                let size = self
                    .connection
                    .lock()
                    .pages
                    .get(&self.target)
                    .map(|page| (page.width, page.height));
                let (width, height) = size.map_or((0.0, 0.0), |(width, height)| {
                    (f64::from(width), f64::from(height))
                });
                let area = Area {
                    x: number(&visual["pageX"]),
                    y: number(&visual["pageY"]),
                    width: (width / zoom + 1e-3).floor(),
                    height: (height / zoom + 1e-3).floor(),
                    fits: true,
                };
                (area, zoom)
            }
        };
        let picture = self.call(
            "Page.captureScreenshot",
            json!({
                "format": "png",
                "clip": { "x": area.x, "y": area.y, "width": area.width, "height": area.height, "scale": scale },
                "captureBeyondViewport": !area.fits
            }),
            limit,
        )?;
        let png = base64::engine::general_purpose::STANDARD
            .decode(picture["data"].as_str().unwrap_or(""))
            .map_err(unreadable)?;
        Ok(Taken {
            png,
            corner: (area.x, area.y),
            scale,
        })
    }
}

fn unreadable(error: impl std::fmt::Display) -> Failure {
    Failure::failed(format!("The screenshot could not be read: {error}"))
}

/// Paints over `places` in a PNG. One where they are covered already stays as it is.
fn paint(taken: Taken, places: &[Rect]) -> Result<Vec<u8>, Failure> {
    let Taken {
        png,
        corner: (left, top),
        scale,
    } = taken;
    if places.is_empty() {
        return Ok(png);
    }
    let decoded = image::load_from_memory_with_format(&png, ImageFormat::Png);
    let mut pixels = decoded.map_err(unreadable)?.into_rgba8();
    let (width, height) = pixels.dimensions();
    let mut changed = false;
    for place in places {
        let (x, y, wide, high) = enclosing(
            (place.x - left) * scale,
            (place.y - top) * scale,
            place.width * scale,
            place.height * scale,
        );
        // A cast from a number below zero gives zero.
        let columns = (x as u32).min(width)..((x + wide) as u32).min(width);
        for row in (y as u32).min(height)..((y + high) as u32).min(height) {
            for column in columns.clone() {
                let [red, green, blue] = MASK_PIXEL;
                let cover = image::Rgba([red, green, blue, 255]);
                changed |= *pixels.get_pixel(column, row) != cover;
                pixels.put_pixel(column, row, cover);
            }
        }
    }
    if !changed {
        return Ok(png);
    }
    let mut painted = Cursor::new(Vec::new());
    let opaque = image::DynamicImage::ImageRgba8(pixels).into_rgb8();
    opaque
        .write_to(&mut painted, ImageFormat::Png)
        .map_err(unreadable)?;
    Ok(painted.into_inner())
}

/// The left, top, right and bottom of the eight numbers of a quad.
fn enclosing_quad(quad: &Value) -> [f64; 4] {
    let mut bounds = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
    for (at, value) in quad.as_array().into_iter().flatten().enumerate() {
        let value = value.as_f64().unwrap_or(0.0);
        let axis = at % 2;
        bounds[axis] = bounds[axis].min(value);
        bounds[axis + 2] = bounds[axis + 2].max(value);
    }
    bounds
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_are_painted_over_in_the_picture() {
        let white = image::RgbaImage::from_pixel(8, 8, image::Rgba([255; 4]));
        let mut png = Cursor::new(Vec::new());
        white.write_to(&mut png, ImageFormat::Png).unwrap();
        let png = png.into_inner();
        let place = |x: f64, y: f64, width: f64, height: f64| Rect {
            x,
            y,
            width,
            height,
        };
        let try_paint = |picture: &[u8], places: &[Rect], corner, scale| {
            let png = picture.to_vec();
            super::paint(Taken { png, corner, scale }, places)
        };
        let paint = |picture: &[u8], places: &[Rect], corner, scale| {
            try_paint(picture, places, corner, scale).ok().unwrap()
        };
        let covered = |picture: &[u8]| {
            let picture = image::load_from_memory(picture).unwrap().into_rgb8();
            assert_eq!(picture.dimensions(), (8, 8));
            let mut covered = Vec::new();
            for (x, y, pixel) in picture.enumerate_pixels() {
                if pixel.0 == MASK_PIXEL {
                    covered.push((x, y));
                } else {
                    assert_eq!(pixel.0, [255; 3]);
                }
            }
            covered.sort_unstable();
            covered
        };
        // A part of a pixel is a pixel, and the picture may start further down the page.
        let painted = paint(&png, &[place(101.5, 202.0, 1.0, 1.0)], (100.0, 200.0), 1.0);
        assert_eq!(covered(&painted), [(1, 2), (2, 2)]);
        // Two pixels for each CSS pixel, and a place that begins before the picture.
        let painted = paint(&png, &[place(-3.0, -1.0, 4.0, 2.0)], (0.0, 0.0), 2.0);
        assert_eq!(covered(&painted), [(0, 0), (0, 1), (1, 0), (1, 1)]);
        // Two places, one of them reaching past the edge.
        let places = [place(7.0, 7.0, 50.0, 50.0), place(0.0, 0.0, 1.0, 1.0)];
        let painted = paint(&png, &places, (0.0, 0.0), 1.0);
        assert_eq!(covered(&painted), [(0, 0), (7, 7)]);
        // Nothing to paint, nothing of it in the picture, or painted already: the same bytes.
        assert_eq!(paint(&png, &[], (0.0, 0.0), 1.0), png);
        let outside = [place(-9.0, 0.0, 5.0, 5.0), place(0.0, 20.0, 5.0, 5.0)];
        assert_eq!(paint(&png, &outside, (0.0, 0.0), 1.0), png);
        assert_eq!(paint(&painted, &places, (0.0, 0.0), 1.0), painted);
        assert!(try_paint(b"no picture", &places, (0.0, 0.0), 1.0).is_err());
    }

    #[test]
    fn a_box_is_widened_to_whole_pixels() {
        assert_eq!(enclosing(1.5, 2.0, 10.0, 10.0005), (1.0, 2.0, 11.0, 10.0));
    }
}
