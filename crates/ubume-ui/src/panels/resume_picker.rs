//! The `/resume` overlay (`resume-picker` screen): a tabbed, searchable list of Ubume
//! conversations and the sessions of the native command-line tools, filterable by provider tab,
//! scope (this folder or every project) and, on the Local tab, backend and model.
//!
//! Data: the conversations the application holds are shown at once. When the application can
//! load the session catalog ([`ResumePickerProps::can_load`]), the state asks for the catalog of
//! the current scope with [`ResumePickerAction::Load`], once per scope and mount, and the
//! application hands the answer back with [`ResumePickerState::loaded`]; the catalog then
//! replaces the conversations. An answer that arrives after [`ResumePickerState::unmount`] is
//! dropped.
//!
//! State: tab, scope, filters, query and selection live here, seeded from the saved
//! [`ResumePickerPosition`]; every change is reported with
//! [`ResumePickerAction::PositionChange`] so the application can restore it on the next
//! opening. The saved selection is applied once the matching row appears (it may arrive with the
//! catalog).
//!
//! Keys, while focused (list mode): Up/`k`, Down/`j`, Home/End, Page Up/Page Down move;
//! Left/Right or `1` to `9` switch tab; `a` toggles the scope; `/` starts a search; `b` and `m`
//! cycle backend and model on the Local tab; Enter resumes or views; `o` resumes a native
//! session in its own tool; `c` continues it in Ubume; Esc closes. Search mode: typing filters,
//! Backspace and Delete erase, Enter keeps the query, Esc clears it.

use std::borrow::Cow;

use ubume_core::Host;
use ubume_core::external_sessions::types::ExternalSessionSummary;
use ubume_core::provider_launcher::types::LocalBackendId;
use ubume_core::session::session_catalog::{
    SessionCatalogResult, SessionFilter, SessionRef, SessionSummary, conversation_summary,
    filter_session_catalog,
};
use ubume_core::workspace::app_data::workspace_storage_key;
use ubume_core::workspace::conversation_store::ConversationListEntry;
use ubume_layout::{
    BorderStyle, BoxNode, Dimension, Element, FlexDirection, Overflow, TextNode, TextWrap,
};
use ubume_term::input::Key;
use ubume_text::{clamp_visual, js, width as text_width};

use super::responsive_picker_viewport::{
    PickerViewport, PickerViewportOptions, calculate_responsive_picker_viewport,
};
use super::resume_picker_rows::{
    BackendFilter, ExternalListScope, RESUME_PICKER_TABS, ResumePickerPosition, ResumePickerTab,
    RowEnv, next_resume_tab, resume_tab_label, session_row_text,
};
use crate::layout::PanelLayout;
use crate::theme::{Theme, ThemeToken};

/// The Local tab's backend filter, in the order `b` cycles through it.
const BACKENDS: [BackendFilter; 3] = [
    BackendFilter::All,
    BackendFilter::Only(LocalBackendId::LmStudio),
    BackendFilter::Only(LocalBackendId::Unsloth),
];

/// What the resume picker is drawn from.
#[derive(Debug, Clone, Copy)]
pub struct ResumePickerProps<'a> {
    /// Restoring a session: every key but Esc is ignored and the status says so.
    pub loading: bool,
    /// The Ubume conversations shown until (or unless) the catalog loads.
    pub conversations: &'a [ConversationListEntry],
    /// The host the conversations' folders are read against.
    pub host: &'a Host,
    /// Whether the application can load the catalog (`loadSessions` is given).
    pub can_load: bool,
    /// Whether Enter on any row is handed to the application (`onSelectSession` is given).
    pub has_select_session: bool,
    /// Whether the application opens a native session for reading (`onOpenExternal`).
    pub has_open_external: bool,
    /// Whether `o` is wired (`onResumeExternalNative`).
    pub has_resume_external_native: bool,
    /// Whether `c` is wired (`onContinueExternal`).
    pub has_continue_external: bool,
    /// Whether the application listens to position changes (`onPositionChange`).
    pub has_position_change: bool,
    /// Whether this is the local development channel, which always offers the Codexa tabs.
    pub local_dev_channel: bool,
    /// The time, zone and path rules the row texts are written against.
    pub row_env: RowEnv,
    /// Whether the picker holds keyboard focus; keys are ignored without it.
    pub focused: bool,
}

/// What the picker asks the application to do.
#[derive(Debug, Clone, PartialEq)]
pub enum ResumePickerAction {
    /// Load the session catalog of this scope and answer with [`ResumePickerState::loaded`].
    Load(ExternalListScope),
    /// Enter on any row, when the application takes every selection (`onSelectSession`).
    SelectSession(Box<SessionSummary>),
    /// Enter on an Ubume conversation (`onSelect`), with its id.
    Select(String),
    /// Enter on a native session (`onOpenExternal`).
    OpenExternal(Box<ExternalSessionSummary>),
    /// `o` on a native session (`onResumeExternalNative`).
    ResumeExternalNative(Box<ExternalSessionSummary>),
    /// `c` on a native session (`onContinueExternal`).
    ContinueExternal(Box<ExternalSessionSummary>),
    /// Close the picker (`onCancel`).
    Cancel,
    /// The tab, scope, filters, query or highlighted row changed (`onPositionChange`).
    PositionChange(ResumePickerPosition),
}

/// How far the catalog of one scope has got.
#[derive(Debug, Clone, PartialEq)]
pub enum ListState {
    /// Asked for, not answered yet.
    Loading,
    /// Loaded.
    Ready(SessionCatalogResult),
    /// The load failed with this message.
    Error(String),
}

/// The picker's own state.
#[derive(Debug, Clone, PartialEq)]
pub struct ResumePickerState {
    tab: ResumePickerTab,
    scope: ExternalListScope,
    backend: BackendFilter,
    model: String,
    query: String,
    searching: bool,
    selected_index: usize,
    scroll_offset: usize,
    workspace_list: Option<ListState>,
    all_list: Option<ListState>,
    pending_selection: Option<String>,
    selected_key: Option<String>,
    mounted: bool,
    pending_loads: Vec<ExternalListScope>,
    list_epoch: u64,
    effect_items: Option<Vec<String>>,
    effect_start: Option<usize>,
    effect_position: Option<ResumePickerPosition>,
    /// The values the last render computed, which the key handler works from.
    render: Option<RenderCache>,
    /// The state values the last render was made for.
    rendered_for: Option<StateSnapshot>,
}

/// The values of the state whose change makes the picker draw again.
#[derive(Debug, Clone, PartialEq)]
struct StateSnapshot {
    tab: ResumePickerTab,
    scope: ExternalListScope,
    backend: BackendFilter,
    model: String,
    query: String,
    searching: bool,
    selected_index: usize,
    scroll_offset: usize,
    list_epoch: u64,
}

/// What the key handler reads from the render it belongs to.
#[derive(Debug, Clone, PartialEq)]
struct RenderCache {
    tabs: Vec<ResumePickerTab>,
    models: Vec<String>,
    item_keys: Vec<String>,
    display_index: usize,
    capacity: usize,
    selected: Option<SessionSummary>,
}

/// Everything one draw computes from the state and the props.
struct Derived<'a> {
    sessions: Cow<'a, [SessionSummary]>,
    tabs: Vec<ResumePickerTab>,
    items: Vec<usize>,
    models: Vec<String>,
    display_index: usize,
    rows: usize,
    width: usize,
    viewport: PickerViewport,
    selected: Option<usize>,
    list: Option<&'a ListState>,
}

impl Derived<'_> {
    /// What the key handler reads from this render.
    fn cache(&self) -> RenderCache {
        RenderCache {
            tabs: self.tabs.clone(),
            models: self.models.clone(),
            item_keys: self
                .items
                .iter()
                .map(|item| self.sessions[*item].key.clone())
                .collect(),
            display_index: self.display_index,
            capacity: self.viewport.capacity,
            selected: self.selected.map(|item| self.sessions[item].clone()),
        }
    }
}

/// The tabs that fit `width` columns around the active one: grown leftwards from it, then
/// rightwards, while the labels (two spaces apart) fit. The active tab is always included.
pub fn visible_resume_tabs(
    tabs: &[ResumePickerTab],
    active: ResumePickerTab,
    width: usize,
) -> Vec<ResumePickerTab> {
    if tabs.is_empty() {
        return Vec::new();
    }
    let selected = tabs.iter().position(|tab| *tab == active).unwrap_or(0);
    let mut start = selected;
    let mut end = selected + 1;
    let mut used = text_width(resume_tab_label(tabs[selected]));
    while start > 0 && used + 2 + text_width(resume_tab_label(tabs[start - 1])) <= width {
        start -= 1;
        used += 2 + text_width(resume_tab_label(tabs[start]));
    }
    while end < tabs.len() && used + 2 + text_width(resume_tab_label(tabs[end])) <= width {
        used += 2 + text_width(resume_tab_label(tabs[end]));
        end += 1;
    }
    tabs[start..end].to_vec()
}

/// `value` without its last code point.
fn without_last_scalar(value: &str) -> String {
    let mut text = value.to_string();
    text.pop();
    text
}

/// The conversations as catalog entries, as the picker shows them before the catalog loads.
fn conversation_sessions(props: &ResumePickerProps<'_>) -> Vec<SessionSummary> {
    props
        .conversations
        .iter()
        .map(|entry| {
            let root = entry.metadata.workspace_root.as_deref();
            let key = match (&entry.storage_workspace_key, root) {
                (Some(key), _) => key.clone(),
                (None, Some(root)) if !root.is_empty() => workspace_storage_key(root),
                _ => "current".to_string(),
            };
            conversation_summary(entry, root, &key, props.host)
        })
        .collect()
}

fn colored(text: TextNode, theme: &Theme, token: ThemeToken) -> TextNode {
    match theme.raw(token) {
        Some(color) => text.color(color),
        None => text,
    }
}

/// The position of `item` in `all`, which it was borrowed from.
fn index_in(all: &[SessionSummary], item: &SessionSummary) -> usize {
    let base = all.as_ptr() as usize;
    let at = std::ptr::from_ref(item) as usize;
    (at - base) / std::mem::size_of::<SessionSummary>()
}

impl ResumePickerState {
    /// The state when the picker opens, seeded from the position saved by the previous opening.
    /// Call [`ResumePickerState::settle`] before the first draw.
    pub fn new(position: Option<&ResumePickerPosition>) -> ResumePickerState {
        let saved = position.cloned().unwrap_or_default();
        ResumePickerState {
            tab: saved.tab,
            scope: saved.scope,
            backend: saved.backend.unwrap_or_default(),
            model: saved.model.unwrap_or_default(),
            query: saved.query.unwrap_or_default(),
            searching: false,
            selected_index: 0,
            scroll_offset: 0,
            workspace_list: None,
            all_list: None,
            pending_selection: saved.selected_id.clone(),
            selected_key: saved.selected_id,
            mounted: true,
            pending_loads: Vec::new(),
            list_epoch: 0,
            effect_items: None,
            effect_start: None,
            effect_position: None,
            render: None,
            rendered_for: None,
        }
    }

    fn snapshot(&self) -> StateSnapshot {
        StateSnapshot {
            tab: self.tab,
            scope: self.scope,
            backend: self.backend,
            model: self.model.clone(),
            query: self.query.clone(),
            searching: self.searching,
            selected_index: self.selected_index,
            scroll_offset: self.scroll_offset,
            list_epoch: self.list_epoch,
        }
    }

    /// The provider tab shown.
    pub fn tab(&self) -> ResumePickerTab {
        self.tab
    }

    /// The scope shown.
    pub fn scope(&self) -> ExternalListScope {
        self.scope
    }

    /// The search query.
    pub fn query(&self) -> &str {
        &self.query
    }

    /// Whether a search is being typed.
    pub fn searching(&self) -> bool {
        self.searching
    }

    /// The Local backend filter.
    pub fn backend(&self) -> BackendFilter {
        self.backend
    }

    /// The Local model filter (empty is every model).
    pub fn model(&self) -> &str {
        &self.model
    }

    /// The session highlighted in a picker drawn with `props` and `layout`, by its key.
    pub fn selected_key(
        &self,
        props: &ResumePickerProps<'_>,
        layout: Option<&PanelLayout>,
    ) -> Option<String> {
        let derived = self.derive(props, layout);
        derived
            .selected
            .map(|item| derived.sessions[item].key.clone())
    }

    /// In a picker drawn with `props` and `layout`: which of the listed sessions is
    /// highlighted, which is shown first, and how many are listed.
    pub fn list_position(
        &self,
        props: &ResumePickerProps<'_>,
        layout: Option<&PanelLayout>,
    ) -> (usize, usize, usize) {
        let derived = self.derive(props, layout);
        let (highlighted, first) = (derived.display_index, derived.viewport.start);
        (highlighted, first, derived.items.len())
    }

    /// The keys of the sessions listed, in their order.
    pub fn listed_keys(
        &self,
        props: &ResumePickerProps<'_>,
        layout: Option<&PanelLayout>,
    ) -> Vec<String> {
        let derived = self.derive(props, layout);
        let key = |item: &usize| derived.sessions[*item].key.clone();
        derived.items.iter().map(key).collect()
    }

    /// The catalog state of `scope`, once asked for.
    pub fn list(&self, scope: ExternalListScope) -> Option<&ListState> {
        match scope {
            ExternalListScope::Workspace => self.workspace_list.as_ref(),
            ExternalListScope::All => self.all_list.as_ref(),
        }
    }

    fn set_list(&mut self, scope: ExternalListScope, state: ListState) {
        self.list_epoch += 1;
        match scope {
            ExternalListScope::Workspace => self.workspace_list = Some(state),
            ExternalListScope::All => self.all_list = Some(state),
        }
    }

    /// Takes in the answer to a [`ResumePickerAction::Load`]. It is dropped when the picker was
    /// unmounted or the scope was not asked for. Call [`ResumePickerState::settle`] afterwards.
    pub fn loaded(
        &mut self,
        scope: ExternalListScope,
        result: Result<SessionCatalogResult, String>,
    ) {
        let asked = self.pending_loads.contains(&scope);
        self.pending_loads.retain(|pending| *pending != scope);
        if !self.mounted || !asked {
            return;
        }
        self.set_list(
            scope,
            match result {
                Ok(result) => ListState::Ready(result),
                Err(message) => ListState::Error(message),
            },
        );
    }

    /// The picker was closed: answers that arrive later are dropped.
    pub fn unmount(&mut self) {
        self.mounted = false;
    }

    fn derive<'a>(
        &'a self,
        props: &ResumePickerProps<'_>,
        layout: Option<&PanelLayout>,
    ) -> Derived<'a> {
        let list = self.list(self.scope);
        let sessions: Cow<'a, [SessionSummary]> = match list {
            Some(ListState::Ready(result)) => Cow::Borrowed(result.sessions.as_slice()),
            _ => Cow::Owned(conversation_sessions(props)),
        };
        let mut tabs = RESUME_PICKER_TABS.to_vec();
        for provider in [ResumePickerTab::CodexaNative, ResumePickerTab::CodexaCupy] {
            if props.local_dev_channel
                || sessions
                    .iter()
                    .any(|session| session.provider_id.as_deref() == Some(provider.id()))
            {
                tabs.push(provider);
            }
        }
        let local = self.tab == ResumePickerTab::Local;
        let filter = SessionFilter {
            provider: Some(self.tab.id()),
            backend: Some(if local { self.backend.id() } else { "all" }),
            model: Some(if local { self.model.as_str() } else { "" }),
            query: Some(self.query.as_str()),
        };
        let items: Vec<usize> = filter_session_catalog(&sessions, &filter)
            .into_iter()
            .map(|kept| index_in(&sessions, kept))
            .collect();
        let mut models: Vec<String> = Vec::new();
        let model_filter = SessionFilter {
            provider: Some("local"),
            backend: Some(self.backend.id()),
            ..SessionFilter::default()
        };
        for session in filter_session_catalog(&sessions, &model_filter) {
            if let Some(model) = session
                .model_id
                .as_deref()
                .filter(|model| !model.is_empty())
                && !models.iter().any(|known| known == model)
            {
                models.push(model.to_string());
            }
        }
        models.sort_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
        let identity_index = self
            .selected_key
            .as_ref()
            .and_then(|key| items.iter().position(|item| &sessions[*item].key == key));
        let display_index = identity_index
            .unwrap_or_else(|| self.selected_index.min(items.len().saturating_sub(1)));
        let rows = layout.map_or(12, |layout| layout.available_rows).max(1);
        let width = layout
            .map_or(80, |layout| layout.available_cols)
            .saturating_sub(4)
            .max(1);
        let chrome_rows = if rows >= 6 {
            5
        } else if rows >= 4 {
            3
        } else {
            0
        };
        let viewport = calculate_responsive_picker_viewport(PickerViewportOptions::new(
            items.len(),
            display_index,
            rows,
            chrome_rows,
            self.scroll_offset,
        ));
        let selected = items.get(display_index).copied();
        Derived {
            sessions,
            tabs,
            items,
            models,
            display_index,
            rows,
            width,
            viewport,
            selected,
            list,
        }
    }

    /// Draws again when a state value changed since the last draw, and runs the effects that
    /// follow, as React does after every commit until nothing changes: the catalog of the
    /// shown scope is asked for once, the saved selection is applied once its row exists, the
    /// scroll offset follows the drawn window, and the position is reported. Call it after
    /// every batch of keys and after [`ResumePickerState::loaded`]; it returns what to ask
    /// the application for. Nothing happens when no state value changed.
    pub fn settle(
        &mut self,
        props: &ResumePickerProps<'_>,
        layout: Option<&PanelLayout>,
    ) -> Vec<ResumePickerAction> {
        if self.rendered_for.as_ref() == Some(&self.snapshot()) {
            return Vec::new();
        }
        self.props_changed(props, layout)
    }

    /// Draws again whatever changed, for a picker whose props or layout changed, and runs the
    /// effects like [`ResumePickerState::settle`].
    pub fn props_changed(
        &mut self,
        props: &ResumePickerProps<'_>,
        layout: Option<&PanelLayout>,
    ) -> Vec<ResumePickerAction> {
        let mut actions = Vec::new();
        loop {
            let before = (self.selected_index, self.scroll_offset, self.list_epoch);
            let derived = self.derive(props, layout);
            let selected_key = derived
                .selected
                .map(|item| derived.sessions[item].key.clone());
            let item_keys: Vec<String> = derived
                .items
                .iter()
                .map(|item| derived.sessions[*item].key.clone())
                .collect();
            let pending_index = self
                .pending_selection
                .as_ref()
                .and_then(|pending| item_keys.iter().position(|key| key == pending));
            let start = derived.viewport.start;
            let cache = derived.cache();
            drop(derived);
            self.render = Some(cache);
            let position = ResumePickerPosition {
                tab: self.tab,
                scope: self.scope,
                selected_id: selected_key.clone(),
                backend: Some(self.backend),
                model: Some(self.model.clone()),
                query: Some(self.query.clone()),
            };
            // The render records the highlighted row as the selection identity.
            if self.selected_key.is_none() {
                self.selected_key = selected_key;
            }
            // Ask for the catalog of the shown scope once.
            let scope = self.scope;
            if props.can_load && self.list(scope).is_none() && !self.pending_loads.contains(&scope)
            {
                self.pending_loads.push(scope);
                self.set_list(scope, ListState::Loading);
                actions.push(ResumePickerAction::Load(scope));
            }
            // Restore the remembered selection once its row exists; otherwise keep the index
            // in range when the list changes.
            if self.effect_items.as_ref() != Some(&item_keys) {
                match pending_index {
                    Some(index) => {
                        self.pending_selection = None;
                        self.selected_key = Some(item_keys[index].clone());
                        self.selected_index = index;
                    }
                    None => {
                        self.selected_index =
                            self.selected_index.min(item_keys.len().saturating_sub(1));
                    }
                }
                self.effect_items = Some(item_keys);
            }
            if self.effect_start != Some(start) {
                self.effect_start = Some(start);
                self.scroll_offset = start;
            }
            if self.effect_position.as_ref() != Some(&position) {
                self.effect_position = Some(position.clone());
                if props.has_position_change {
                    actions.push(ResumePickerAction::PositionChange(position));
                }
            }
            if before == (self.selected_index, self.scroll_offset, self.list_epoch) {
                self.rendered_for = Some(self.snapshot());
                return actions;
            }
        }
    }

    fn reset_selection(&mut self) {
        self.pending_selection = None;
        self.selected_key = None;
        self.selected_index = 0;
        self.scroll_offset = 0;
    }

    fn switch_tab(&mut self, next: ResumePickerTab) {
        self.tab = next;
        self.searching = false;
        self.reset_selection();
    }

    /// Handles one key, as the picker's `useInput` handler does. Nothing happens unless
    /// `props.focused`.
    ///
    /// `rendered` is the state as last drawn, and `props` and `layout` are what it was drawn
    /// with. Every key of one stdin chunk is handled before the next draw: values the handler
    /// reads from the drawn picker (the rows, the tab, the highlighted row) come from
    /// `rendered`, while typing, the scope and the remembered selection accumulate in `self`.
    pub fn input(
        &mut self,
        rendered: &ResumePickerState,
        input: &str,
        key: &Key,
        props: &ResumePickerProps<'_>,
        layout: Option<&PanelLayout>,
    ) -> Vec<ResumePickerAction> {
        if !props.focused {
            return Vec::new();
        }
        if props.loading {
            if key.escape {
                return vec![ResumePickerAction::Cancel];
            }
            return Vec::new();
        }
        if rendered.searching {
            if key.escape {
                self.searching = false;
                self.query.clear();
                return Vec::new();
            }
            if key.return_key {
                self.searching = false;
                return Vec::new();
            }
            if key.backspace || key.delete {
                self.query = without_last_scalar(&self.query);
            } else if !key.ctrl && !key.meta && !input.is_empty() {
                self.query.push_str(input);
            }
            self.reset_selection();
            return Vec::new();
        }
        if key.escape {
            return vec![ResumePickerAction::Cancel];
        }
        if let Some(rest) = input.strip_prefix('/') {
            self.searching = true;
            if js::utf16_len(input) > 1 {
                self.query = rest.to_string();
                self.reset_selection();
            }
            return Vec::new();
        }
        let cache = rendered
            .render
            .clone()
            .unwrap_or_else(|| rendered.derive(props, layout).cache());
        let tab = rendered.tab;
        if key.left_arrow {
            self.switch_tab(next_resume_tab(tab, -1, &cache.tabs));
            return Vec::new();
        }
        if key.right_arrow {
            self.switch_tab(next_resume_tab(tab, 1, &cache.tabs));
            return Vec::new();
        }
        if let [digit @ b'1'..=b'9'] = input.as_bytes()
            && let Some(target) = cache.tabs.get(usize::from(digit - b'1'))
        {
            self.switch_tab(*target);
            return Vec::new();
        }
        if input == "a" {
            self.scope = match self.scope {
                ExternalListScope::Workspace => ExternalListScope::All,
                ExternalListScope::All => ExternalListScope::Workspace,
            };
            self.reset_selection();
            return Vec::new();
        }
        if tab == ResumePickerTab::Local && input == "b" {
            let current = BACKENDS
                .iter()
                .position(|backend| *backend == rendered.backend)
                .map_or(-1, |index| index as i64);
            self.backend = BACKENDS[(current + 1).rem_euclid(BACKENDS.len() as i64) as usize];
            self.model.clear();
            self.reset_selection();
            return Vec::new();
        }
        if tab == ResumePickerTab::Local && input == "m" {
            let choices: Vec<&str> = std::iter::once("")
                .chain(cache.models.iter().map(String::as_str))
                .collect();
            let current = choices
                .iter()
                .position(|choice| *choice == rendered.model)
                .map_or(-1, |index| index as i64);
            self.model =
                choices[(current + 1).rem_euclid(choices.len() as i64) as usize].to_string();
            self.reset_selection();
            return Vec::new();
        }
        let selected = cache.selected.as_ref();
        if key.return_key
            && let Some(selected) = selected
        {
            if props.has_select_session {
                return vec![ResumePickerAction::SelectSession(Box::new(
                    selected.clone(),
                ))];
            }
            if let Some(native) = &selected.native {
                return if props.has_open_external {
                    vec![ResumePickerAction::OpenExternal(Box::new(native.clone()))]
                } else {
                    Vec::new()
                };
            }
            if let SessionRef::Ubume(reference) = &selected.session_ref {
                return vec![ResumePickerAction::Select(
                    reference.conversation_id.clone(),
                )];
            }
        }
        if let Some(native) = selected.and_then(|selected| selected.native.as_ref()) {
            if input == "o" {
                return if props.has_resume_external_native {
                    vec![ResumePickerAction::ResumeExternalNative(Box::new(
                        native.clone(),
                    ))]
                } else {
                    Vec::new()
                };
            }
            if input == "c" {
                return if props.has_continue_external {
                    vec![ResumePickerAction::ContinueExternal(Box::new(
                        native.clone(),
                    ))]
                } else {
                    Vec::new()
                };
            }
        }
        let last = cache.item_keys.len() as i64 - 1;
        let current = cache.display_index as i64;
        let page = cache.capacity.max(1) as i64;
        let target = if key.up_arrow || input == "k" {
            current - 1
        } else if key.down_arrow || input == "j" {
            current + 1
        } else if key.home {
            0
        } else if key.end {
            last
        } else if key.page_up {
            current - page
        } else if key.page_down {
            current + page
        } else {
            return Vec::new();
        };
        let next = target.min(last).max(0) as usize;
        self.selected_key = cache.item_keys.get(next).cloned();
        self.selected_index = next;
        Vec::new()
    }
}

/// The picker as a layout element. Draw it in the panel stage.
pub fn view(
    props: &ResumePickerProps<'_>,
    state: &ResumePickerState,
    theme: &Theme,
    layout: Option<&PanelLayout>,
) -> Element {
    let derived = state.derive(props, layout);
    let Derived {
        sessions,
        tabs,
        items,
        display_index,
        rows,
        width,
        viewport,
        selected,
        list,
        ..
    } = &derived;
    let (rows, width, display_index) = (*rows, *width, *display_index);
    let tab = state.tab;
    let query = state.query.as_str();
    let selected = selected.map(|item| &sessions[item]);
    let status = if state.searching {
        format!("Search: {query}")
    } else {
        let mut parts: Vec<String> = vec![
            if state.scope == ExternalListScope::Workspace {
                "This folder"
            } else {
                "All projects"
            }
            .to_string(),
        ];
        if tab == ResumePickerTab::Local {
            parts.push(
                match state.backend {
                    BackendFilter::All => "All backends",
                    BackendFilter::Only(LocalBackendId::Unsloth) => "Unsloth",
                    BackendFilter::Only(LocalBackendId::LmStudio) => "LM Studio",
                }
                .to_string(),
            );
            parts.push(if state.model.is_empty() {
                "All models".to_string()
            } else {
                state.model.clone()
            });
        }
        if !query.is_empty() {
            parts.push(format!("\u{201c}{query}\u{201d}"));
        }
        if !items.is_empty() {
            parts.push(format!("{}/{}", display_index + 1, items.len()));
        }
        if let Some(root) = selected
            .and_then(|selected| selected.workspace_root.as_deref())
            .filter(|root| !root.is_empty())
        {
            parts.push(root.to_string());
        }
        parts.join(" · ")
    };
    let warning: Option<String> = match list {
        Some(ListState::Ready(result)) => result.errors.first().cloned(),
        Some(ListState::Error(message)) => Some(message.clone()),
        _ => None,
    }
    .filter(|message| !message.is_empty());
    let empty = if props.can_load && matches!(list, None | Some(ListState::Loading)) {
        "Loading saved sessions…".to_string()
    } else if let Some(warning) = &warning {
        format!("Could not read some sessions: {warning}")
    } else if !query.is_empty() {
        "No sessions match your search.".to_string()
    } else {
        format!(
            "No {} sessions {}.",
            if tab == ResumePickerTab::All {
                "saved"
            } else {
                resume_tab_label(tab)
            },
            if state.scope == ExternalListScope::Workspace {
                "in this folder — press a for all projects"
            } else {
                "found"
            }
        )
    };
    let hint = format!(
        "{}{} · a projects · / search · \u{2190}\u{2192} section · Esc close",
        if tab == ResumePickerTab::Local {
            "b backend · m model · "
        } else {
            ""
        },
        if selected.is_some_and(|selected| selected.native.is_some()) {
            "Enter view · o native · c continue"
        } else {
            "Enter resume"
        }
    );
    let visible_tabs = visible_resume_tabs(tabs, tab, width.saturating_sub(9).max(1));

    let mut panel = BoxNode::new();
    if rows >= 4 {
        panel = panel.border_style(BorderStyle::Round);
    }
    if let Some(color) = theme.raw(ThemeToken::BorderFocused) {
        panel = panel.border_color(color);
    }
    panel = panel
        .padding_x(if rows >= 4 { 1 } else { 0 })
        .width(Dimension::percent(100))
        .flex_direction(FlexDirection::Column)
        .overflow(Overflow::Hidden);

    if rows >= 4 {
        let mut heading = TextNode::empty()
            .wrap(TextWrap::Truncate)
            .span(colored(TextNode::new("Resume "), theme, ThemeToken::Accent).bold(true));
        if visible_tabs.first() != tabs.first() {
            heading = heading.span(colored(
                TextNode::new("\u{2039} "),
                theme,
                ThemeToken::TextDim,
            ));
        }
        for (index, item) in visible_tabs.iter().enumerate() {
            let active = *item == tab;
            let label = format!(
                "{}{}",
                if index > 0 { "  " } else { "" },
                resume_tab_label(*item)
            );
            heading = heading.span(
                colored(
                    TextNode::new(label),
                    theme,
                    if active {
                        ThemeToken::Accent
                    } else {
                        ThemeToken::TextMuted
                    },
                )
                .bold(active)
                .underline(active),
            );
        }
        if visible_tabs.last() != tabs.last() {
            heading = heading.span(colored(
                TextNode::new(" \u{203a}"),
                theme,
                ThemeToken::TextDim,
            ));
        }
        panel = panel.child(heading);
    }
    if rows >= 6 {
        let text = if props.loading {
            "Restoring session… Esc cancels".to_string()
        } else if let Some(warning) = &warning {
            format!("{status} · {warning}")
        } else {
            status
        };
        panel = panel.child(
            colored(
                TextNode::new(text),
                theme,
                if warning.is_some() {
                    ThemeToken::Error
                } else {
                    ThemeToken::TextDim
                },
            )
            .wrap(TextWrap::Truncate),
        );
    }
    if items.is_empty() {
        panel = panel.child(
            colored(
                TextNode::new(empty),
                theme,
                if warning.is_some() {
                    ThemeToken::Error
                } else {
                    ThemeToken::TextMuted
                },
            )
            .wrap(TextWrap::Truncate),
        );
    }
    for (offset, item) in items[viewport.start..viewport.end].iter().enumerate() {
        let active = viewport.start + offset == display_index;
        let text = format!(
            "{}{}",
            if active { "> " } else { "  " },
            clamp_visual(
                &session_row_text(&sessions[*item], state.scope, &props.row_env),
                width.saturating_sub(2).max(1)
            )
        );
        panel = panel.child(
            colored(
                TextNode::new(text),
                theme,
                if active {
                    ThemeToken::Accent
                } else {
                    ThemeToken::TextMuted
                },
            )
            .bold(active)
            .wrap(TextWrap::Truncate),
        );
    }
    if rows >= 6 {
        panel = panel.child(
            colored(TextNode::new(hint), theme, ThemeToken::TextDim).wrap(TextWrap::Truncate),
        );
    }
    panel.into()
}
