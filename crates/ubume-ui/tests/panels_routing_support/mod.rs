//! What the routing panels' replay tests share: the layout records the parity scripts write
//! beside every frame, and the picker layout built from them.

#![allow(dead_code)]

use serde::Deserialize;
use ubume_ui::layout::{
    ActivePanelLayout, AppLayoutBudget, BottomChromeBudget, Layout, LayoutMode, PanelLayout,
};
use ubume_ui::panels::model_picker_screen::PickerLayout;

pub fn mode(name: &str) -> LayoutMode {
    match name {
        "compact" => LayoutMode::Compact,
        "regular" => LayoutMode::Regular,
        "expanded" => LayoutMode::Expanded,
        other => panic!("unknown layout mode {other}"),
    }
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct LayoutJson {
    pub cols: usize,
    pub rows: usize,
    pub mode: String,
    pub content_width: usize,
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct PanelLayoutJson {
    pub mode: String,
    pub available_rows: usize,
    pub available_cols: usize,
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ActiveJson {
    pub width: usize,
    pub height: usize,
    pub available_rows: usize,
    pub available_cols: usize,
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ChromeJson {
    pub runtime_metadata_rows: usize,
    pub composer_rows: usize,
    pub transient_status_rows: usize,
    pub bottom_padding_rows: usize,
    pub total_rows: usize,
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct BudgetJson {
    pub mode: String,
    pub rows: usize,
    pub cols: usize,
    pub header_rows: usize,
    pub header_gap_rows: usize,
    pub panel_stage_padding_y: usize,
    pub active_panel_rows: usize,
    pub active_panel_cols: usize,
    pub bottom_chrome_budget: ChromeJson,
    pub composer_rows: usize,
    pub show_normal_logo: bool,
    pub show_compact_header: bool,
    pub place_metadata_beside_logo: bool,
    pub place_metadata_below_logo: bool,
    pub transcript_rows: usize,
    pub panel_rows: usize,
    pub show_panel_column_headers: bool,
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ContextsJson {
    pub panel_available_rows: usize,
    pub active_panel_layout: ActiveJson,
    pub panel_layout: PanelLayoutJson,
    pub app_layout_budget: BudgetJson,
}

/// The picker's surroundings as the reference had them: AppShell's contexts, or only the
/// terminal layout.
pub fn picker_layout(layout: &LayoutJson, contexts: Option<&ContextsJson>) -> PickerLayout {
    let mut picker = PickerLayout {
        layout: Some(Layout {
            cols: layout.cols,
            rows: layout.rows,
            mode: mode(&layout.mode),
        }),
        content_width: Some(layout.content_width),
        ..PickerLayout::default()
    };
    if let Some(contexts) = contexts {
        let panel = &contexts.panel_layout;
        let active = &contexts.active_panel_layout;
        let budget = &contexts.app_layout_budget;
        let chrome = &budget.bottom_chrome_budget;
        picker.shell_panel_layout = Some(PanelLayout {
            mode: mode(&panel.mode),
            available_rows: panel.available_rows,
            available_cols: panel.available_cols,
        });
        picker.active_panel_layout = Some(ActivePanelLayout {
            width: active.width,
            height: active.height,
            available_rows: active.available_rows,
            available_cols: active.available_cols,
        });
        picker.available_rows = Some(contexts.panel_available_rows);
        picker.app_layout_budget = Some(AppLayoutBudget {
            mode: mode(&budget.mode),
            rows: budget.rows,
            cols: budget.cols,
            header_rows: budget.header_rows,
            header_gap_rows: budget.header_gap_rows,
            panel_stage_padding_y: budget.panel_stage_padding_y,
            active_panel_rows: budget.active_panel_rows,
            active_panel_cols: budget.active_panel_cols,
            bottom_chrome_budget: BottomChromeBudget {
                runtime_metadata_rows: chrome.runtime_metadata_rows,
                composer_rows: chrome.composer_rows,
                transient_status_rows: chrome.transient_status_rows,
                bottom_padding_rows: chrome.bottom_padding_rows,
                total_rows: chrome.total_rows,
            },
            composer_rows: budget.composer_rows,
            show_normal_logo: budget.show_normal_logo,
            show_compact_header: budget.show_compact_header,
            place_metadata_beside_logo: budget.place_metadata_beside_logo,
            place_metadata_below_logo: budget.place_metadata_below_logo,
            transcript_rows: budget.transcript_rows,
            panel_rows: budget.panel_rows,
            show_panel_column_headers: budget.show_panel_column_headers,
        });
    }
    picker
}
