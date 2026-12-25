//! Which component has the keyboard.
//!
//! A port of the focus manager inside Ink's `App` component and of its `useFocus` hook, which
//! the reference relies on: components register under an id in the order they appear, Tab and
//! Shift+Tab move between the registered ones, Escape leaves nothing focused, and a component
//! that asks for it takes the focus when it appears and nothing else has it.
//!
//! Nothing here reads input or draws. The application tells the manager which focusable
//! components are on screen after each change ([`FocusManager::sync`]), passes it every input
//! string ([`FocusManager::on_input`]), and asks which id is focused.

const ESCAPE: &str = "\u{1b}";
const TAB: &str = "\t";
const SHIFT_TAB: &str = "\u{1b}[Z";

/// A focusable component that is on screen: one `useFocus` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mounted {
    /// What tells this component apart from the others across changes (its place in the
    /// tree). Two components may share an id but never a key.
    pub key: String,
    /// The focus id it registers under.
    pub id: String,
    /// Take the focus when appearing, if nothing has it.
    pub auto_focus: bool,
    /// Whether it can be focused with Tab at the moment.
    pub is_active: bool,
}

impl Mounted {
    /// An active component registered under `id`, keyed by the same text.
    pub fn new(id: &str, auto_focus: bool) -> Self {
        Self {
            key: id.to_string(),
            id: id.to_string(),
            auto_focus,
            is_active: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Focusable {
    id: String,
    is_active: bool,
}

/// The focus state of the interface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FocusManager {
    enabled: bool,
    /// The registered components, in the order they registered.
    focusables: Vec<Focusable>,
    active: Option<String>,
    /// The components on screen at the last [`FocusManager::sync`].
    mounted: Vec<Mounted>,
}

impl Default for FocusManager {
    fn default() -> Self {
        Self {
            enabled: true,
            focusables: Vec::new(),
            active: None,
            mounted: Vec::new(),
        }
    }
}

impl FocusManager {
    /// Nothing registered, nothing focused, Tab navigation on.
    pub fn new() -> Self {
        Self::default()
    }

    /// The focused id, if any.
    pub fn active_id(&self) -> Option<&str> {
        self.active.as_deref()
    }

    /// Whether a component registered under `id` has the focus. An empty id never has it.
    pub fn is_focused(&self, id: &str) -> bool {
        !id.is_empty() && self.active.as_deref() == Some(id)
    }

    /// Turns Tab, Shift+Tab and Escape handling on.
    pub fn enable(&mut self) {
        self.enabled = true;
    }

    /// Turns Tab, Shift+Tab and Escape handling off. Explicit [`focus`](Self::focus) calls
    /// still work.
    pub fn disable(&mut self) {
        self.enabled = false;
    }

    /// Focuses `id` if a component is registered under it, active or not.
    pub fn focus(&mut self, id: &str) {
        if self.focusables.iter().any(|focusable| focusable.id == id) {
            self.active = Some(id.to_string());
        }
    }

    fn active_index(&self) -> Option<usize> {
        let active = self.active.as_deref()?;
        self.focusables
            .iter()
            .position(|focusable| focusable.id == active)
    }

    /// Moves the focus to the next active component, wrapping to the first.
    pub fn focus_next(&mut self) {
        let from = self.active_index().map_or(0, |index| index + 1);
        let next = self
            .focusables
            .iter()
            .skip(from)
            .chain(self.focusables.iter())
            .find(|focusable| focusable.is_active);
        self.active = next.map(|focusable| focusable.id.clone());
    }

    /// Moves the focus to the previous active component, wrapping to the last.
    pub fn focus_previous(&mut self) {
        let before = self.active_index().unwrap_or(0);
        let previous = self.focusables[..before]
            .iter()
            .rev()
            .chain(self.focusables.iter().rev())
            .find(|focusable| focusable.is_active);
        self.active = previous.map(|focusable| focusable.id.clone());
    }

    /// Registers a component under `id`, after those already registered.
    pub fn add(&mut self, id: &str, auto_focus: bool) {
        self.focusables.push(Focusable {
            id: id.to_string(),
            is_active: true,
        });
        if auto_focus && self.active.as_deref().is_none_or(str::is_empty) {
            self.active = Some(id.to_string());
        }
    }

    /// Removes every component registered under `id`; the focus goes with it.
    pub fn remove(&mut self, id: &str) {
        if self.active.as_deref() == Some(id) {
            self.active = None;
        }
        self.focusables.retain(|focusable| focusable.id != id);
    }

    /// Lets Tab reach the components registered under `id` again.
    pub fn activate(&mut self, id: &str) {
        for focusable in self.focusables.iter_mut().filter(|item| item.id == id) {
            focusable.is_active = true;
        }
    }

    /// Keeps Tab from reaching the components registered under `id`; the focus leaves them.
    pub fn deactivate(&mut self, id: &str) {
        if self.active.as_deref() == Some(id) {
            self.active = None;
        }
        for focusable in self.focusables.iter_mut().filter(|item| item.id == id) {
            focusable.is_active = false;
        }
    }

    /// Tells the manager which focusable components are on screen now, in tree order. This is
    /// what one committed render does to the registrations: components that went away, or
    /// whose id or auto-focus changed, unregister first; then new and changed ones register in
    /// order, and each new or changed one is marked active or inactive.
    pub fn sync(&mut self, mounted: &[Mounted]) {
        let before = std::mem::take(&mut self.mounted);
        let reregisters =
            |old: &Mounted, new: &Mounted| old.id != new.id || old.auto_focus != new.auto_focus;
        for old in &before {
            let kept = mounted.iter().find(|new| new.key == old.key);
            if kept.is_none_or(|new| reregisters(old, new)) {
                self.remove(&old.id);
            }
        }
        for new in mounted {
            let old = before.iter().find(|old| old.key == new.key);
            if old.is_none_or(|old| reregisters(old, new)) {
                self.add(&new.id, new.auto_focus);
            }
            if old.is_none_or(|old| old.id != new.id || old.is_active != new.is_active) {
                if new.is_active {
                    self.activate(&new.id);
                } else {
                    self.deactivate(&new.id);
                }
            }
        }
        self.mounted = mounted.to_vec();
    }

    /// Applies one input string, as the key parser emitted it. Handlers that read the focus
    /// for this same input must do so before calling this: they see the focus as it was.
    pub fn on_input(&mut self, input: &str) {
        if !self.enabled {
            return;
        }
        if input == ESCAPE {
            self.active = None;
        }
        if self.focusables.is_empty() {
            return;
        }
        match input {
            TAB => self.focus_next(),
            SHIFT_TAB => self.focus_previous(),
            _ => {}
        }
    }
}
