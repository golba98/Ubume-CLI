//! What every overlay panel offers to the screen.
//!
//! A panel keeps the state its component keeps in the reference, and works its props out from
//! the application as last drawn ([`State::get`](crate::runtime::state::State::get)) each time
//! it needs them. While one of its functions runs, the panel is out of the application: it can
//! change anything there, and what it opens or closes shows with the next drawing.

use std::any::Any;

use ubume_core::Millis;
use ubume_layout::Element;
use ubume_term::input::KeyInput;
use ubume_ui::chrome::app_shell::PanelContexts;

use crate::app::App;
use crate::runtime::event_loop::Cx;
use crate::runtime::focus::Mounted;

/// The component of an open overlay. `room` is the space it had when it was last drawn, and
/// `None` before that.
pub trait Panel: Any {
    /// The focusable components in it, in tree order.
    fn mounted(&self, app: &App) -> Vec<Mounted>;

    /// The panel as it looks now. A component that changes its state while it renders does
    /// that here too.
    fn view(&mut self, app: &App, room: &PanelContexts) -> Element;

    /// After a drawing: the state becomes the drawn one, and its effects run. Called after
    /// every drawing, so it must settle: ask for another one ([`App::redraw`]) only when
    /// something that shows has changed.
    fn drawn(&mut self, app: &mut App, cx: &mut Cx<App>, room: Option<&PanelContexts>);

    /// One key. Several keys of one read all see the state as last drawn. The screen is drawn
    /// again afterwards.
    fn input(
        &mut self,
        app: &mut App,
        cx: &mut Cx<App>,
        room: Option<&PanelContexts>,
        key: &KeyInput,
    );

    /// Text from the terminal before it is split into keys.
    fn chunk(&mut self, _app: &mut App, _cx: &mut Cx<App>, _text: &str) {}

    /// The time of day at which it next changes by itself.
    fn next_deadline(&self, _app: &App) -> Option<Millis> {
        None
    }

    /// Makes the change that is due. The screen is drawn again afterwards.
    fn poll(&mut self, _app: &mut App, _cx: &mut Cx<App>, _room: Option<&PanelContexts>) {}

    /// The panel leaves the screen: what its effects clean up.
    fn unmount(&mut self, _app: &mut App, _cx: &mut Cx<App>) {}
}
