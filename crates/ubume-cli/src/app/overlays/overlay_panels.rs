//! Port of `src/app/overlays/OverlayPanels.tsx`: the panel of the open overlay screen, with
//! what each of its actions does.
//!
//! One [`Panel`] is held at a time. It is made anew exactly when the reference's component is
//! mounted anew: when another screen opens, or when what tells the component of that screen
//! apart changes: its React key, whether what it shows exists, which of two components it is
//! ([`identity`]). The panels themselves are in one file for each group.
//!
//! An answer from another thread finds its panel with [`answer`], by the number of the
//! mounting it was asked for ([`next_mount`]), and is dropped when that panel has left.

use std::any::Any;

use ubume_core::Millis;
use ubume_core::session::types::Screen;
use ubume_layout::{BoxNode, Element};
use ubume_term::input::KeyInput;
use ubume_ui::chrome::app_shell::PanelContexts;

use super::panel::Panel;
use super::{choices, routing, sessions, settings, work};
use crate::app::App;
use crate::runtime::event_loop::Cx;
use crate::runtime::focus::Mounted;

/// What a mounted component is told apart by: its screen, and the key it is given there.
type Identity = (Screen, String);

struct Held {
    identity: Identity,
    mount: u64,
    panel: Box<dyn Panel>,
}

/// The component of the open overlay, between keys.
#[derive(Default)]
pub struct OverlayPart {
    held: Option<Held>,
    /// Counts the mountings.
    mounts: u64,
    /// The room the panel had in the last drawing: what its key handler reads.
    room: Option<PanelContexts>,
}

/// The component the state asks for, or `None` when the screen shows nothing.
fn identity(app: &App) -> Option<Identity> {
    let screen = *app.state.screen.get();
    let key = [work::key, sessions::key, routing::key, settings::key]
        .iter()
        .find_map(|key| key(app, screen))
        .unwrap_or_default();
    (screen != Screen::Main).then_some((screen, key))
}

fn open(app: &App, screen: Screen) -> Option<Box<dyn Panel>> {
    choices::open(app, screen)
        .or_else(|| work::open(app, screen))
        .or_else(|| sessions::open(app, screen))
        .or_else(|| routing::open(app, screen))
        .or_else(|| settings::open(app, screen))
}

/// The number of the mounting a panel that is being made will have: what it hands on with a
/// question, so that [`answer`] finds it again.
pub fn next_mount(app: &App) -> u64 {
    app.screen.panels.mounts + 1
}

/// Runs `call` on the held panel, with the panel out of the application meanwhile.
fn with_panel(
    app: &mut App,
    cx: &mut Cx<App>,
    call: impl FnOnce(&mut dyn Panel, &mut App, &mut Cx<App>, Option<&PanelContexts>),
) {
    let Some(mut held) = app.screen.panels.held.take() else {
        return;
    };
    let room = app.screen.panels.room;
    call(&mut *held.panel, app, cx, room.as_ref());
    app.screen.panels.held = Some(held);
}

/// Gives the panel of mounting `mount` an answer it waits for, and draws the screen again.
/// Nothing happens when that panel has left the screen.
pub fn answer<P: Panel>(
    app: &mut App,
    cx: &mut Cx<App>,
    mount: u64,
    give: impl FnOnce(&mut P, &mut App, &mut Cx<App>),
) {
    let held = app.screen.panels.held.as_ref();
    if held.is_none_or(|held| held.mount != mount) {
        return;
    }
    with_panel(app, cx, |panel, app, cx, _| {
        let panel: &mut dyn Any = panel;
        if let Some(panel) = panel.downcast_mut::<P>() {
            give(panel, app, cx);
        }
    });
    app.redraw();
}

/// Mounts the component the state asks for and unmounts the one it replaces.
pub fn mount(app: &mut App, cx: &mut Cx<App>) {
    let wanted = identity(app);
    let held = app.screen.panels.held.as_ref();
    if held.map(|held| &held.identity) == wanted.as_ref() {
        return;
    }
    with_panel(app, cx, |panel, app, cx, _| panel.unmount(app, cx));
    app.screen.panels.held = None;
    app.screen.panels.room = None;
    let Some(identity) = wanted else { return };
    if let Some(panel) = open(app, identity.0) {
        app.screen.panels.mounts += 1;
        app.screen.panels.held = Some(Held {
            identity,
            mount: app.screen.panels.mounts,
            panel,
        });
    }
}

/// The focusable components on screen, in tree order.
pub fn mounted(app: &App) -> Vec<Mounted> {
    let held = app.screen.panels.held.as_ref();
    held.map(|held| held.panel.mounted(app)).unwrap_or_default()
}

/// The panel of the open overlay, in the room `contexts` describes. `part` is the
/// application's [`OverlayPart`], taken out of it for as long as the screen is drawn.
pub fn view(part: &mut OverlayPart, app: &App, contexts: &PanelContexts) -> Element {
    part.room = Some(*contexts);
    match &mut part.held {
        Some(held) => held.panel.view(app, contexts),
        None => BoxNode::new().into(),
    }
}

/// After a drawing: the component's state becomes the drawn one and its effects run.
pub fn drawn(app: &mut App, cx: &mut Cx<App>) {
    with_panel(app, cx, |panel, app, cx, room| panel.drawn(app, cx, room));
}

/// Text from the terminal before it is split into keys.
pub fn chunk(app: &mut App, cx: &mut Cx<App>, text: &str) {
    with_panel(app, cx, |panel, app, cx, _| panel.chunk(app, cx, text));
    app.redraw();
}

/// One key, against the state as last drawn.
pub fn input(app: &mut App, cx: &mut Cx<App>, key: &KeyInput) {
    with_panel(app, cx, |panel, app, cx, room| {
        panel.input(app, cx, room, key)
    });
    app.redraw();
}

/// The time of day at which the component next changes by itself.
pub fn next_deadline(app: &App) -> Option<Millis> {
    app.screen.panels.held.as_ref()?.panel.next_deadline(app)
}

/// Makes the change that is due.
pub fn poll(app: &mut App, cx: &mut Cx<App>) {
    with_panel(app, cx, |panel, app, cx, room| panel.poll(app, cx, room));
}
