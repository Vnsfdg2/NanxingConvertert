#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use egui::{
    Align2, Color32, FontId, Frame, Key, Margin, Order, Pos2, Rect, RichText,
    ScrollArea, Sense, Shape, Stroke, StrokeKind, Vec2,
};
use nanxing_core::sticker_labels::{
    BiesseLabelExportOptions, BiesseManualMeta, MAX_LABEL_FIELD_LEN, StickerGraphicParams,
    export_biesse_labels_package, render_part_sticker_preview_rgb,
};
use nanxing_core::config::AppConfig;
use nanxing_core::csv_edges::{
    ManualRectCsvRow, build_manual_order_csv_string, export_in_memory_csv_with_nesting,
    export_split_csv_per_sheet_files, load_manual_rect_rows_from_csv_file,
    update_csv_with_nesting_file,
};
use nanxing_core::dxf_writer::{
    DxfEntity, aci_to_rgb, sync_scene_grain_arrow, tessellate_dxf_open_polyline,
    tessellate_dxf_polyline, transform_dxf_entity_ex,
};
use nanxing_core::model::{EdgeBanding, GrainDirection};
use nanxing_core::nest_report::{
    NEST_REPORT_FILENAME, NestReportOptions, render_nesting_html_report,
};
use nanxing_core::parts_list_report::{
    PARTS_LIST_FILENAME, PartsListReportOptions, render_parts_list_html_report,
};
use nanxing_core::nesting::{
    DetectedRemnant, FrozenPlacement, ManualDragCollider, NestConfig, NestEngineMode, NestInputPart,
    NestResult, NestRotationMode, NestedSheet, detect_sheet_remnants_single,
    export_nested_sheet_dxf, point_in_polygon, repack_single_sheet_with_progress,
    run_nesting_with_stock_and_frozen,
};
use nanxing_core::stock_sheets::{
    StockSheetEntry, load_stock_sheets, next_remnant_code, save_stock_sheets,
};
use nanxing_core::{LoadedStepPanel, format_num};

use crate::cix_ui::{
    CixCutState, NestSubView, draw_cix_bottom_bar, draw_cix_canvas_overlays,
    draw_cix_corner_buttons, draw_cix_drawer_contents, draw_cix_left_panel,
};
use crate::rect_table_dialog::{RectTableAction, RectTableDialogState};
use crate::theme::*;
use crate::ui_kit::{
    self, BtnSpec, BtnVariant, Icon, ToastKind, btn, draw_icon, ease_out_cubic, icon_btn,
    icon_widget, lerp_color, num_field_f64, segmented, show_context_menu, show_modal_dlg,
    show_popover, split_button, switch, tri_checkbox,
};

const STEP_PART_ID_BASE: u64 = 10_000;
const DXF_PART_ID_BASE: u64 = 100_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NestLeftTab {
    Parts,
    Sheets,
    StockSheets,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NestGroupMode {
    Thickness,
    Dimensions,
    None,
}

#[derive(Debug, Clone)]
pub struct PartSettingsClipboard {
    pub grain: GrainDirection,
    pub rotation_override: Option<bool>,
    pub mirror_override: Option<bool>,
    pub frozen_flag: bool,
    pub thickness: f64,
}

#[derive(Debug, Clone)]
pub struct StepNestOverride {
    pub quantity: usize,
    pub grain_override: Option<GrainDirection>,
    pub rotation_override: Option<bool>,
    pub mirror_override: Option<bool>,
    pub thickness_override: Option<f64>,
    pub frozen_flag: bool,
    pub status_reset: bool,
}

impl Default for StepNestOverride {
    fn default() -> Self {
        Self {
            quantity: 1,
            grain_override: Some(GrainDirection::None),
            rotation_override: None,
            mirror_override: Some(false),
            thickness_override: None,
            frozen_flag: false,
            status_reset: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct InMemoryCsv {
    pub filename: String,
    pub content: String,
    pub client: String,
    pub row_count: usize,
}

#[derive(Debug, Clone)]
pub struct StandaloneDxfEntry {
    pub id: u64,
    #[allow(dead_code)]
    pub source_path: PathBuf,
    pub is_manual_rect: bool,
    pub raw_manual_row: Option<ManualRectCsvRow>,
    pub enabled: bool,
    pub rotation_override: Option<bool>,
    pub frozen_flag: bool,
    pub status_reset: bool,
    pub part: NestInputPart,
}

#[derive(Debug, Clone)]
pub struct ClipboardEntry {
    pub part_id: u64,
    pub name: String,
    pub length: f64,
    pub width: f64,
    pub selected: bool,
}

#[derive(Debug, Clone)]
pub struct ProgressLogEntry {
    pub elapsed_s: f32,
    pub label: String,
    pub detail: String,
}

enum WorkerMsg {
    Progress(NestResult),
    SingleSheetProgress {
        target_sheet_idx: Option<usize>,
        progress: NestResult,
    },
    Finished(Result<NestResult, String>),
    SingleSheetFinished {
        /// `Some(idx)` = zastąp płytę `idx`, `None` = dodaj jako nową płytę
        target_sheet_idx: Option<usize>,
        result: Result<(NestedSheet, Vec<u64>), String>,
    },
}

struct ActivePartDrag {
    sheet_idx: usize,
    inst_idx: usize,
    grab_offset_mm: (f64, f64),
    collider: ManualDragCollider,
    blocked_last_frame: bool,
    ghost_mode: bool,
    ghost_colliding: bool,
    ghost_outside: bool,
}

struct ClipboardCarry {
    entry: ClipboardEntry,
    sheet_idx: usize,
    collider: ManualDragCollider,
    instance: nanxing_core::nesting::NestedPartInstance,
    colliding: bool,
    outside_sheet: bool,
}

pub struct NestingUiState {
    pub mode_active: bool,
    pub left_tab: NestLeftTab,
    pub drawer_open: bool,
    pub export_modal_open: bool,
    pub export_biesse_no_csv: bool,
    pub export_manual_client: String,
    pub export_manual_order_no: String,
    pub export_manual_material: String,
    pub loaded_csv_path: Option<PathBuf>,
    pub in_memory_csv: Option<InMemoryCsv>,
    pub rect_table_dlg: RectTableDialogState,
    pub update_csv_on_export: bool,
    pub clipboard: Vec<ClipboardEntry>,
    pub clipboard_collapsed: bool,
    pub manual_move_mode: bool,
    active_drag: Option<ActivePartDrag>,
    clipboard_carry: Option<ClipboardCarry>,
    was_dragging_part: bool,

    pub step_overrides: HashMap<String, StepNestOverride>,
    pub dxf_entries: Vec<StandaloneDxfEntry>,
    next_dxf_id: u64,

    pub stock_sheets: Vec<StockSheetEntry>,
    next_stock_id: u64,
    pub add_rect_open: bool,
    pub new_rect_name: String,
    pub new_rect_len: f64,
    pub new_rect_wid: f64,
    pub renaming_stock_id: Option<u64>,
    pub rename_stock_buf: String,
    pub stock_search_query: String,

    pub active_sheet_idx: usize,
    pub show_unplaced_tab: bool,
    pub selected_part_id: Option<u64>,
    pub hovered_instance_idx: Option<usize>,
    /// (sheet_idx, inst_idx, part_id, part_name, is_frozen, menu_pos)
    pub ctx_menu_part: Option<(usize, usize, u64, String, bool, Pos2)>,
    /// (sheet_idx, rem_idx, menu_pos)
    pub ctx_menu_remnant: Option<(usize, usize, Pos2)>,

    pub zoom: f32,
    pub pan: Vec2,
    pub cursor_mm: Option<(f64, f64)>,
    pub show_inner_layers: bool,
    pub show_part_labels: bool,

    pub result: Option<NestResult>,
    pub last_parts_snapshot: HashMap<u64, NestInputPart>,
    pub is_running: bool,
    pub run_started_at: Option<Instant>,
    pub run_time_limit_secs: u64,
    pub run_was_cancelled: bool,
    pub progress_log: Vec<ProgressLogEntry>,
    pub run_finish_hold_until: Option<Instant>,
    pub run_finish_ok: bool,
    pub run_finish_elapsed_s: f32,
    pub live_compression_width_mm: Option<f64>,
    cancel_flag: Option<Arc<AtomicBool>>,
    worker_rx: Option<Receiver<WorkerMsg>>,

    pub sheet_popover_open: bool,
    pub params_popover_open: bool,
    pub export_custom_dir: String,
    pub selected_part_ids: HashSet<u64>,
    pub parts_sort_mode: u8,
    pub parts_filter_mode: u8,
    pub group_mode: NestGroupMode,
    pub collapsed_mat_groups: HashSet<String>,
    pub settings_clipboard: Option<PartSettingsClipboard>,
    pub custom_thk_buf: String,
    pub ctx_menu_canvas_empty: Option<Pos2>,
    pub ctx_menu_left_part: Option<(u64, Pos2)>,
    pub ctx_menu_left_sheet: Option<(usize, Pos2)>,
    pub ctx_menu_left_stock: Option<(u64, Pos2)>,
    pub editing_stock_dims_id: Option<u64>,
    pub edit_stock_len: f64,
    pub edit_stock_wid: f64,
    pub pending_undo_records: Vec<(String, NestUndoPayload)>,
    pub cix: CixCutState,
    pub sticker_preview_open: bool,
    pub sticker_preview_title: String,
    pub sticker_preview_code: String,
    pub sticker_preview_template: Option<String>,
    pub sticker_preview_dims: String,
    pub sticker_preview_counts: String,
    pub sticker_preview_tex: Option<egui::TextureHandle>,
}

#[derive(Clone)]
pub struct NestUndoPayload {
    pub result: Option<NestResult>,
    pub clipboard: Vec<ClipboardEntry>,
    pub step_overrides: HashMap<String, StepNestOverride>,
    pub dxf_entries: Vec<StandaloneDxfEntry>,
}

impl Default for NestingUiState {
    fn default() -> Self {
        let loaded_stock = load_stock_sheets(&stock_sheets_db_path());
        let max_sid = loaded_stock.iter().map(|s| s.id).max().unwrap_or(500_000);
        let def_code = next_remnant_code(&loaded_stock, &[]);
        Self {
            mode_active: false,
            left_tab: NestLeftTab::Parts,
            drawer_open: false,
            export_modal_open: false,
            export_biesse_no_csv: false,
            export_manual_client: String::new(),
            export_manual_order_no: String::new(),
            export_manual_material: String::new(),
            loaded_csv_path: None,
            in_memory_csv: None,
            rect_table_dlg: RectTableDialogState::default(),
            update_csv_on_export: true,
            clipboard: Vec::new(),
            clipboard_collapsed: false,
            manual_move_mode: false,
            active_drag: None,
            clipboard_carry: None,
            was_dragging_part: false,
            step_overrides: HashMap::new(),
            dxf_entries: Vec::new(),
            next_dxf_id: DXF_PART_ID_BASE,
            stock_sheets: loaded_stock,
            next_stock_id: max_sid + 1,
            add_rect_open: false,
            new_rect_name: def_code,
            new_rect_len: 1400.0,
            new_rect_wid: 2070.0,
            renaming_stock_id: None,
            rename_stock_buf: String::new(),
            stock_search_query: String::new(),
            active_sheet_idx: 0,
            show_unplaced_tab: false,
            selected_part_id: None,
            hovered_instance_idx: None,
            ctx_menu_part: None,
            ctx_menu_remnant: None,
            zoom: 1.0,
            pan: Vec2::ZERO,
            cursor_mm: None,
            show_inner_layers: true,
            show_part_labels: true,
            result: None,
            last_parts_snapshot: HashMap::new(),
            is_running: false,
            run_started_at: None,
            run_time_limit_secs: 60,
            run_was_cancelled: false,
            progress_log: Vec::new(),
            run_finish_hold_until: None,
            run_finish_ok: true,
            run_finish_elapsed_s: 0.0,
            live_compression_width_mm: None,
            cancel_flag: None,
            worker_rx: None,
            sheet_popover_open: false,
            params_popover_open: false,
            export_custom_dir: String::new(),
            selected_part_ids: HashSet::new(),
            parts_sort_mode: 0,
            parts_filter_mode: 0,
            group_mode: NestGroupMode::Thickness,
            collapsed_mat_groups: HashSet::new(),
            settings_clipboard: None,
            custom_thk_buf: String::new(),
            ctx_menu_canvas_empty: None,
            ctx_menu_left_part: None,
            ctx_menu_left_sheet: None,
            ctx_menu_left_stock: None,
            editing_stock_dims_id: None,
            edit_stock_len: 1400.0,
            edit_stock_wid: 2070.0,
            pending_undo_records: Vec::new(),
            cix: CixCutState::default(),
            sticker_preview_open: false,
            sticker_preview_title: String::new(),
            sticker_preview_code: String::new(),
            sticker_preview_template: None,
            sticker_preview_dims: String::new(),
            sticker_preview_counts: String::new(),
            sticker_preview_tex: None,
        }
    }
}

impl NestingUiState {
    pub fn snapshot_for_undo(&self) -> NestUndoPayload {
        NestUndoPayload {
            result: self.result.clone(),
            clipboard: self.clipboard.clone(),
            step_overrides: self.step_overrides.clone(),
            dxf_entries: self.dxf_entries.clone(),
        }
    }

    pub fn apply_undo_payload(&mut self, payload: NestUndoPayload) {
        self.result = payload.result;
        self.clipboard = payload.clipboard;
        self.step_overrides = payload.step_overrides;
        self.dxf_entries = payload.dxf_entries;
        self.exit_manual_move_mode();
    }

    pub fn record_undo(&mut self, label: impl Into<String>) {
        let snap = self.snapshot_for_undo();
        self.pending_undo_records.push((label.into(), snap));
        if self.pending_undo_records.len() > 24 {
            self.pending_undo_records.remove(0);
        }
    }

    pub fn reset_camera(&mut self) {
        self.zoom = 1.0;
        self.pan = Vec2::ZERO;
    }

    pub fn cancel_clipboard_carry(&mut self) {
        if let Some(carry) = self.clipboard_carry.take() {
            self.clipboard.push(carry.entry);
            self.clipboard_collapsed = false;
        }
    }

    pub fn exit_manual_move_mode(&mut self) {
        self.manual_move_mode = false;
        self.active_drag = None;
        self.cancel_clipboard_carry();
    }

    pub fn is_in_finish_hold(&self) -> bool {
        self.run_finish_hold_until
            .is_some_and(|until| Instant::now() < until)
    }

    pub fn current_status_line(&self) -> String {
        if let Some(last) = self.progress_log.last() {
            if last.detail.is_empty() {
                last.label.clone()
            } else {
                format!("{} · {}", last.label, last.detail)
            }
        } else {
            "Przygotowanie obliczeń nestingu…".to_string()
        }
    }

    fn push_progress_step_to(
        log: &mut Vec<ProgressLogEntry>,
        label: &str,
        detail: &str,
        elapsed_s: f32,
    ) {
        let lbl = label.trim();
        if lbl.is_empty() {
            return;
        }
        let det = detail.trim();
        if let Some(last) = log.last_mut() {
            if last.label == lbl {
                if !det.is_empty() {
                    last.detail = det.to_string();
                }
                return;
            }
        }
        log.push(ProgressLogEntry {
            elapsed_s,
            label: lbl.to_string(),
            detail: det.to_string(),
        });
    }

    pub fn poll_worker(&mut self) -> Option<String> {
        let mut status_out: Option<String> = None;
        let mut finished = false;
        let mut finish_summary_label = String::new();
        let mut finish_summary_detail = String::new();

        if let Some(until) = self.run_finish_hold_until {
            if Instant::now() >= until {
                self.run_finish_hold_until = None;
            }
        }

        let live_elapsed = self
            .run_started_at
            .map(|t| t.elapsed().as_secs_f32())
            .unwrap_or(0.0);

        if let Some(ref rx) = self.worker_rx {
            while let Ok(msg) = rx.try_recv() {
                match msg {
                    WorkerMsg::Progress(res) => {
                        self.live_compression_width_mm = res.compression_width_mm;
                        Self::push_progress_step_to(
                            &mut self.progress_log,
                            &res.phase_label,
                            &res.phase_detail,
                            live_elapsed,
                        );
                        if !res.sheets.is_empty() {
                            if self.active_sheet_idx >= res.sheets.len() {
                                self.active_sheet_idx = res.sheets.len() - 1;
                            }
                            self.result = Some(res);
                        }
                    }
                    WorkerMsg::SingleSheetProgress {
                        target_sheet_idx,
                        progress,
                    } => {
                        self.live_compression_width_mm = progress.compression_width_mm;
                        Self::push_progress_step_to(
                            &mut self.progress_log,
                            &progress.phase_label,
                            &progress.phase_detail,
                            live_elapsed,
                        );
                        if let (Some(idx), Some(live_sh)) =
                            (target_sheet_idx, progress.sheets.into_iter().next())
                        {
                            if let Some(ref mut cur) = self.result {
                                if idx < cur.sheets.len() {
                                    let mut sh = live_sh;
                                    sh.sheet_index = idx;
                                    cur.sheets[idx] = sh;
                                }
                            }
                        }
                    }
                    WorkerMsg::Finished(outcome) => {
                        finished = true;
                        match outcome {
                            Ok(res) => {
                                let n_sheets = res.sheets.len();
                                let waste = res.total_waste_m2;
                                let util = res.total_utilization_pct;
                                let sheet_word = match n_sheets {
                                    1 => "płyta",
                                    2..=4 => "płyty",
                                    _ => "płyt",
                                };
                                if self.run_was_cancelled {
                                    status_out = Some(format!(
                                        "Przerwano. Zachowano najlepszy dotychczasowy rozkład ({n_sheets} {sheet_word} · {util:.1}%)"
                                    ));
                                    finish_summary_label = "Przerwano".to_string();
                                    finish_summary_detail =
                                        "zachowano najlepszy dotychczasowy rozkład".to_string();
                                } else {
                                    let waste_str = format!("{waste:.2}").replace('.', ",");
                                    status_out = Some(format!(
                                        "Gotowe: {n_sheets} {sheet_word} · odpad {waste_str} m² · wyk. {util:.1}% ({:.1} s)",
                                        res.elapsed_secs
                                    ));
                                    finish_summary_label = "Gotowe".to_string();
                                    finish_summary_detail = format!(
                                        "{n_sheets} {sheet_word} · odpad {waste_str} m² · wyk. {util:.1}%"
                                    );
                                }
                                if self.active_sheet_idx >= n_sheets && n_sheets > 0 {
                                    self.active_sheet_idx = 0;
                                }
                                self.result = Some(res);
                                self.cix.invalidate_all();
                            }
                            Err(err) => {
                                status_out = Some(format!("Błąd nestingu: {err}"));
                                finish_summary_label = "Błąd obliczeń".to_string();
                                finish_summary_detail = err;
                            }
                        }
                    }
                    WorkerMsg::SingleSheetFinished {
                        target_sheet_idx,
                        result,
                    } => {
                        finished = true;
                        match result {
                            Ok((new_sheet, leftover_ids)) => {
                                let placed_cnt = new_sheet.placed.len();
                                let util = new_sheet.utilization_pct;
                                let waste_str =
                                    format!("{:.2}", new_sheet.waste_m2).replace('.', ",");
                                // Usuń ze Schowka te pozycje, które były zaznaczone do wrzucenia,
                                // a potem dopisz z powrotem ewentualne `leftover_ids` (nic nie ginie!)
                                self.clipboard.retain(|c| !c.selected);
                                for pid in &leftover_ids {
                                    if let Some(p) = self.last_parts_snapshot.get(pid) {
                                        self.clipboard.push(ClipboardEntry {
                                            part_id: *pid,
                                            name: p.name.clone(),
                                            length: p.length,
                                            width: p.width,
                                            selected: true,
                                        });
                                    }
                                }

                                let sheet_num_1based;
                                if let Some(ref mut res) = self.result {
                                    if let Some(idx) = target_sheet_idx {
                                        if idx < res.sheets.len() {
                                            res.sheets[idx] = new_sheet;
                                            sheet_num_1based = idx + 1;
                                        } else {
                                            res.sheets.push(new_sheet);
                                            sheet_num_1based = res.sheets.len();
                                            self.active_sheet_idx = res.sheets.len() - 1;
                                        }
                                    } else {
                                        res.sheets.push(new_sheet);
                                        sheet_num_1based = res.sheets.len();
                                        self.active_sheet_idx = res.sheets.len() - 1;
                                        self.show_unplaced_tab = false;
                                    }
                                    // Przelicz łączne statystyki wszystkich płyt
                                    let total_sheet_area: f64 = res
                                        .sheets
                                        .iter()
                                        .map(|s| s.sheet_length * s.sheet_width)
                                        .sum::<f64>()
                                        .max(1.0);
                                    let total_used: f64 =
                                        res.sheets.iter().map(|s| s.used_area_mm2).sum();
                                    res.total_utilization_pct =
                                        (total_used / total_sheet_area * 100.0).min(100.0);
                                    res.total_waste_m2 =
                                        ((total_sheet_area - total_used).max(0.0)) * 1e-6;
                                } else {
                                    sheet_num_1based = 1;
                                }

                                let rem_note = if leftover_ids.is_empty() {
                                    String::new()
                                } else {
                                    format!(
                                        " · {} szt. → Schowek",
                                        leftover_ids.len()
                                    )
                                };
                                status_out = Some(format!(
                                    "Przeliczono Płytę {sheet_num_1based}: {placed_cnt} szt. · odpad {waste_str} m² · wyk. {util:.1}%{rem_note}"
                                ));
                                finish_summary_label =
                                    format!("Gotowe · Płyta {sheet_num_1based}");
                                finish_summary_detail = format!(
                                    "{placed_cnt} szt. · odpad {waste_str} m²{rem_note}"
                                );
                            }
                            Err(err) => {
                                status_out = Some(format!("Błąd dopakowania płyty: {err}"));
                                finish_summary_label = "Błąd obliczeń".to_string();
                                finish_summary_detail = err;
                            }
                        }
                    }
                }
            }
        }

        if finished {
            let final_elapsed = self
                .run_started_at
                .map(|t| t.elapsed().as_secs_f32())
                .unwrap_or(0.0);
            if !finish_summary_label.is_empty() {
                Self::push_progress_step_to(
                    &mut self.progress_log,
                    &finish_summary_label,
                    &finish_summary_detail,
                    final_elapsed,
                );
            }
            self.run_finish_elapsed_s = final_elapsed;
            self.run_finish_ok = !self.run_was_cancelled;
            self.run_finish_hold_until = Some(Instant::now() + Duration::from_millis(1500));
            self.live_compression_width_mm = None;
            self.is_running = false;
            self.worker_rx = None;
            self.cancel_flag = None;
            self.run_started_at = None;
        }

        status_out
    }

    pub fn stop_worker(&mut self) {
        self.run_was_cancelled = true;
        if let Some(ref flag) = self.cancel_flag {
            flag.store(true, Ordering::Relaxed);
        }
    }

    pub fn open_dxf_files_dialog(&mut self, default_dir: &str) -> Option<String> {
        let mut dlg = rfd::FileDialog::new()
            .set_title("Dodaj pliki formatek 2D DXF do nestingu")
            .add_filter("Rysunki CAD 2D (*.dxf)", &["dxf", "DXF"]);
        if let Some(dir) = existing_dir(default_dir) {
            dlg = dlg.set_directory(dir);
        }
        let paths = dlg.pick_files()?;
        self.left_tab = NestLeftTab::Parts;
        Some(self.import_dxf_paths(&paths))
    }

    pub fn persist_stock_sheets(&self) {
        let _ = save_stock_sheets(&stock_sheets_db_path(), &self.stock_sheets);
    }

    pub fn open_stock_dxf_files_dialog(&mut self, default_dir: &str) -> Option<String> {
        let mut dlg = rfd::FileDialog::new()
            .set_title("Dodaj arkusz / resztkę z pliku 2D DXF do bazy Arkusze")
            .add_filter("Rysunki CAD 2D (*.dxf)", &["dxf", "DXF"]);
        if let Some(dir) = existing_dir(default_dir) {
            dlg = dlg.set_directory(dir);
        }
        let paths = dlg.pick_files()?;
        let mut ok_cnt = 0usize;
        let mut last_err = String::new();
        for path in &paths {
            let id = self.next_stock_id;
            self.next_stock_id += 1;
            match StockSheetEntry::from_dxf_path(id, path, true) {
                Ok(entry) => {
                    self.stock_sheets.push(entry);
                    ok_cnt += 1;
                }
                Err(e) => {
                    last_err = e.to_string();
                }
            }
        }
        if ok_cnt > 0 {
            self.persist_stock_sheets();
            self.left_tab = NestLeftTab::StockSheets;
            Some(format!("Dodano {ok_cnt} arkuszy DXF do zakładki Arkusze"))
        } else {
            Some(format!("Nie udało się wczytać arkusza DXF: {last_err}"))
        }
    }

    pub fn refresh_sheet_remnant(&mut self, sheet_idx: usize, cfg: &AppConfig) {
        let Some(ref mut res) = self.result else {
            return;
        };
        if !cfg.nest_detect_remnants {
            if let Some(sheet) = res.sheets.get_mut(sheet_idx) {
                sheet.remnants.clear();
            }
            return;
        }
        let existing_code = res
            .sheets
            .get(sheet_idx)
            .and_then(|s| s.remnants.first().map(|r| r.code.clone()));
        let code = existing_code.unwrap_or_else(|| {
            let extra: Vec<String> = res
                .sheets
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != sheet_idx)
                .flat_map(|(_, s)| s.remnants.iter().map(|r| r.code.clone()))
                .collect();
            next_remnant_code(&self.stock_sheets, &extra)
        });
        if let Some(sheet) = res.sheets.get_mut(sheet_idx) {
            detect_sheet_remnants_single(
                sheet,
                cfg.nest_kerf_mm.clamp(0.0, 100.0),
                cfg.nest_min_remnant_dim_mm.clamp(100.0, 2000.0),
                code,
            );
        }
    }

    pub fn refresh_all_remnants(&mut self, cfg: &AppConfig) {
        let cnt = self.result.as_ref().map(|r| r.sheets.len()).unwrap_or(0);
        for idx in 0..cnt {
            self.refresh_sheet_remnant(idx, cfg);
        }
    }

    pub fn open_dxf_folder_dialog(&mut self, default_dir: &str) -> Option<String> {
        let mut dlg = rfd::FileDialog::new().set_title("Wybierz folder z plikami .DXF do nestingu");
        if let Some(dir) = existing_dir(default_dir) {
            dlg = dlg.set_directory(dir);
        }
        let folder = dlg.pick_folder()?;
        let mut paths: Vec<PathBuf> = Vec::new();
        if let Ok(entries) = fs::read_dir(&folder) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_file()
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("dxf"))
                {
                    paths.push(p);
                }
            }
        }
        paths.sort();
        if paths.is_empty() {
            return Some("Nie znaleziono plików .dxf w wybranym folderze".to_string());
        }
        self.left_tab = NestLeftTab::Parts;
        Some(self.import_dxf_paths(&paths))
    }

    pub fn import_dropped_dxf_paths(&mut self, paths: &[PathBuf]) -> String {
        if self.left_tab == NestLeftTab::StockSheets {
            let mut ok_cnt = 0usize;
            let mut last_err = String::new();
            for path in paths {
                let id = self.next_stock_id;
                self.next_stock_id += 1;
                match StockSheetEntry::from_dxf_path(id, path, true) {
                    Ok(entry) => {
                        self.stock_sheets.push(entry);
                        ok_cnt += 1;
                    }
                    Err(e) => last_err = e.to_string(),
                }
            }
            if ok_cnt > 0 {
                self.persist_stock_sheets();
                return format!("Dodano {ok_cnt} arkuszy DXF (Drag & Drop)");
            }
            return format!("Błąd odczytu arkusza DXF: {last_err}");
        }
        self.left_tab = NestLeftTab::Parts;
        self.import_dxf_paths(paths)
    }

    pub fn import_dxf_paths(&mut self, paths: &[PathBuf]) -> String {
        let mut ok_cnt = 0usize;
        let mut err_cnt = 0usize;
        let mut last_err = String::new();

        for path in paths {
            let id = self.next_dxf_id;
            self.next_dxf_id += 1;
            match NestInputPart::from_dxf_path(id, path, 1, Some(GrainDirection::None)) {
                Ok(mut part) => {
                    part.mirror_override = Some(false);
                    self.selected_part_id = Some(id);
                    self.dxf_entries.push(StandaloneDxfEntry {
                        id,
                        source_path: path.clone(),
                        is_manual_rect: false,
                        raw_manual_row: None,
                        enabled: true,
                        rotation_override: None,
                        frozen_flag: false,
                        status_reset: true,
                        part,
                    });
                    ok_cnt += 1;
                }
                Err(e) => {
                    err_cnt += 1;
                    last_err = e.to_string();
                }
            }
        }

        if err_cnt == 0 {
            format!("Dodano {ok_cnt} plików DXF do listy nestingu")
        } else if ok_cnt > 0 {
            format!("Dodano {ok_cnt} plików DXF ({err_cnt} błędów: {last_err})")
        } else {
            format!("Nie udało się wczytać DXF: {last_err}")
        }
    }

    pub fn has_any_csv(&self) -> bool {
        self.loaded_csv_path.is_some() || self.in_memory_csv.is_some()
    }

    pub fn open_rect_table_dialog(&mut self) {
        let client = self
            .in_memory_csv
            .as_ref()
            .map(|c| c.client.as_str())
            .unwrap_or("");
        let existing: Vec<ManualRectCsvRow> = self
            .dxf_entries
            .iter()
            .filter(|e| e.is_manual_rect)
            .map(|e| {
                if let Some(ref raw) = e.raw_manual_row {
                    let mut r = raw.clone();
                    r.quantity = e.part.quantity;
                    r.grain = e.part.grain;
                    r.thickness = e.part.thickness;
                    r
                } else {
                    ManualRectCsvRow {
                        name: e.part.name.clone(),
                        length: e.part.length,
                        width: e.part.width,
                        thickness: e.part.thickness,
                        quantity: e.part.quantity,
                        material: e
                            .part
                            .material_group
                            .split('·')
                            .nth(1)
                            .map(|s| s.trim().to_string())
                            .unwrap_or_else(|| "Biały".to_string()),
                        grain: e.part.grain,
                        edges: [
                            e.part.edges.get(1) > 0.01,
                            e.part.edges.get(2) > 0.01,
                            e.part.edges.get(3) > 0.01,
                            e.part.edges.get(4) > 0.01,
                        ],
                    }
                }
            })
            .collect();
        self.rect_table_dlg.open_with_existing(client, &existing);
    }

    pub fn draw_rect_table_modal(
        &mut self,
        ctx: &egui::Context,
        cfg: &AppConfig,
    ) -> Option<String> {
        match self.rect_table_dlg.draw(ctx, self.loaded_csv_path.is_some()) {
            RectTableAction::Applied { client, rows } => {
                Some(self.apply_manual_rect_table(client, rows, cfg))
            }
            RectTableAction::None => None,
        }
    }

    pub fn apply_manual_rect_table(
        &mut self,
        client: String,
        rows: Vec<ManualRectCsvRow>,
        cfg: &AppConfig,
    ) -> String {
        let dxf_opts = cfg.to_dxf_options();
        self.dxf_entries.retain(|e| !e.is_manual_rect);

        let mut total_pcs = 0usize;
        for row in &rows {
            let id = self.next_dxf_id;
            self.next_dxf_id += 1;
            let edges = EdgeBanding {
                face1_bottom: if row.edges[0] { 1.0 } else { 0.0 },
                face2_top: if row.edges[1] { 1.0 } else { 0.0 },
                face3_left: if row.edges[2] { 1.0 } else { 0.0 },
                face4_right: if row.edges[3] { 1.0 } else { 0.0 },
            };
            let mut part = NestInputPart::from_manual_rect(
                id,
                row.name.clone(),
                &row.material,
                row.length,
                row.width,
                row.thickness,
                row.quantity,
                row.grain,
                edges,
                &dxf_opts,
            );
            part.mirror_override = Some(false);
            total_pcs += part.quantity;
            self.selected_part_id = Some(id);
            self.dxf_entries.push(StandaloneDxfEntry {
                id,
                source_path: PathBuf::new(),
                is_manual_rect: true,
                raw_manual_row: Some(row.clone()),
                enabled: true,
                rotation_override: None,
                frozen_flag: false,
                status_reset: true,
                part,
            });
        }

        let csv_content = build_manual_order_csv_string(&client, &rows);
        let safe_client: String = client
            .trim()
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let safe_client = safe_client.trim_matches('_');
        let filename = if safe_client.is_empty() {
            "formatki_zlecenie.csv".to_string()
        } else {
            format!("{safe_client}.csv")
        };
        let row_count = rows.len();
        self.in_memory_csv = Some(InMemoryCsv {
            filename: filename.clone(),
            content: csv_content,
            client,
            row_count,
        });
        self.left_tab = NestLeftTab::Parts;

        format!(
            "Dodano {row_count} poz. ({total_pcs} szt.) z tabelki · wirtualny CSV w pamięci: {filename}"
        )
    }

    /// Wczytuje prostokątne formatki bezpośrednio z pliku `.csv` (np. `LUMENA_GARBARCZYK_pelny.csv`)
    /// od razu na listę w lewym panelu i podpina ten plik jako aktywny CSV projektu.
    pub fn import_manual_rects_from_csv_dialog(
        &mut self,
        default_dir: &str,
        cfg: &AppConfig,
    ) -> Option<String> {
        let mut dlg = rfd::FileDialog::new()
            .set_title("Wczytaj prostokątne formatki bezpośrednio z pliku .CSV")
            .add_filter("CSV (*.csv)", &["csv", "CSV"]);
        if let Some(ref prev) = self.loaded_csv_path {
            if let Some(parent) = prev.parent() {
                if parent.is_dir() {
                    dlg = dlg.set_directory(parent);
                }
            }
        } else if let Some(dir) = existing_dir(default_dir) {
            dlg = dlg.set_directory(dir);
        }
        let file = dlg.pick_file()?;

        let (client, rows) = match load_manual_rect_rows_from_csv_file(&file) {
            Ok(v) => v,
            Err(e) => return Some(format!("Błąd CSV: {e}")),
        };

        let dxf_opts = cfg.to_dxf_options();
        self.dxf_entries.retain(|e| !e.is_manual_rect);

        let mut total_pcs = 0usize;
        for row in &rows {
            let id = self.next_dxf_id;
            self.next_dxf_id += 1;
            let edges = EdgeBanding {
                face1_bottom: if row.edges[0] { 1.0 } else { 0.0 },
                face2_top: if row.edges[1] { 1.0 } else { 0.0 },
                face3_left: if row.edges[2] { 1.0 } else { 0.0 },
                face4_right: if row.edges[3] { 1.0 } else { 0.0 },
            };
            let mut part = NestInputPart::from_manual_rect(
                id,
                row.name.clone(),
                &row.material,
                row.length,
                row.width,
                row.thickness,
                row.quantity,
                row.grain,
                edges,
                &dxf_opts,
            );
            part.mirror_override = Some(false);
            total_pcs += part.quantity;
            self.selected_part_id = Some(id);
            self.dxf_entries.push(StandaloneDxfEntry {
                id,
                source_path: file.clone(),
                is_manual_rect: true,
                raw_manual_row: Some(row.clone()),
                enabled: true,
                rotation_override: None,
                frozen_flag: false,
                status_reset: true,
                part,
            });
        }

        let fname = file
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("plik.csv")
            .to_string();
        if !client.trim().is_empty() {
            self.rect_table_dlg.client = client.clone();
        }
        self.loaded_csv_path = Some(file);
        self.in_memory_csv = None;
        self.left_tab = NestLeftTab::Parts;

        Some(format!(
            "Wczytano {} poz. ({total_pcs} szt.) z CSV {fname} bezpośrednio do nestingu",
            rows.len()
        ))
    }

    pub fn collect_active_parts(
        &self,
        step_panels: &[LoadedStepPanel],
        cfg: &AppConfig,
    ) -> Vec<NestInputPart> {
        let dxf_opts = cfg.to_dxf_options();
        let mut out: Vec<NestInputPart> = Vec::new();

        for (idx, loaded) in step_panels.iter().enumerate() {
            if loaded.manual_skip {
                continue;
            }
            let ov = self.step_overrides.get(&loaded.file_stem);
            let qty = ov.map(|o| o.quantity).unwrap_or(1);
            if qty == 0 {
                continue;
            }
            let grain_ov = Some(
                ov.and_then(|o| o.grain_override)
                    .unwrap_or(GrainDirection::None),
            );
            let part_id = STEP_PART_ID_BASE + idx as u64;
            let mut part =
                NestInputPart::from_step_panel(part_id, loaded, &dxf_opts, qty, grain_ov);
            part.mirror_override = Some(ov.and_then(|o| o.mirror_override).unwrap_or(false));
            part.rotation_90_override = ov.and_then(|o| o.rotation_override);
            if let Some(thk) = ov.and_then(|o| o.thickness_override) {
                part.thickness = thk;
                let mat_str = loaded
                    .dxf_program
                    .material
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Płyta");
                part.material_group = format!("{}mm · {}", format_num(thk), mat_str);
            }
            out.push(part);
        }

        let mut arrow_opts = cfg.to_dxf_options();
        arrow_opts.hide_grain_arrow = false;
        for entry in &self.dxf_entries {
            if entry.enabled && entry.part.quantity > 0 {
                let mut part = entry.part.clone();
                part.rotation_90_override = entry.rotation_override;
                sync_scene_grain_arrow(&mut part.scene, part.grain, &arrow_opts);
                out.push(part);
            }
        }

        out
    }

    pub fn start_nesting(
        &mut self,
        ctx: &egui::Context,
        step_panels: &[LoadedStepPanel],
        cfg: &AppConfig,
    ) -> Result<String, String> {
        if self.is_running {
            return Err("Optymalizacja już trwa".to_string());
        }

        let parts = self.collect_active_parts(step_panels, cfg);
        if parts.is_empty() {
            return Err(
                "Brak aktywnych formatek — wczytaj pliki STEP lub kliknij '+ Dodaj DXF' na dole lewego panelu"
                    .to_string(),
            );
        }

        // Automatyczne przełączenie lewego panelu na zakładkę "Płyty" (stan otwarcia szuflady zostaje zapamiętany)
        self.left_tab = NestLeftTab::Sheets;
        self.ctx_menu_part = None;
        self.ctx_menu_remnant = None;
        self.ctx_menu_canvas_empty = None;
        self.exit_manual_move_mode();
        self.clipboard.clear();
        for ov in self.step_overrides.values_mut() {
            ov.status_reset = false;
        }
        for de in &mut self.dxf_entries {
            de.status_reset = false;
        }

        let frozen_placements = self.collect_frozen_placements();
        let stock_snapshot = self.stock_sheets.clone();
        let base_seq = next_remnant_seq_num(&self.stock_sheets, &[]);
        let total_pcs: usize = parts.iter().map(|p| p.quantity).sum();
        self.last_parts_snapshot = parts.iter().map(|p| (p.part_id, p.clone())).collect();
        self.active_sheet_idx = 0;
        self.show_unplaced_tab = false;

        let nest_cfg = NestConfig {
            sheet_length: cfg.nest_sheet_length.max(100.0),
            sheet_width: cfg.nest_sheet_width.max(100.0),
            trim_mm: cfg.nest_trim_mm.clamp(0.0, 200.0),
            kerf_mm: cfg.nest_kerf_mm.clamp(0.0, 100.0),
            engine_mode: NestEngineMode::from_ini_str(&cfg.nest_engine_mode),
            rotation_mode: NestRotationMode::from_ini_str(&cfg.nest_rotation_mode),
            time_limit_secs: cfg.nest_time_secs.clamp(2, 600),
            group_by_material: cfg.nest_group_by_material,
            allow_mirror: cfg.nest_allow_mirror,
            mirror_skip_asymmetric: cfg.nest_mirror_skip_asymmetric,
            pair_slanted_parts: cfg.nest_pair_slanted,
            pair_min_gain_pct: cfg.nest_pair_min_gain_pct.clamp(1.0, 60.0),
            fill_frame_holes: cfg.nest_fill_frame_holes,
            min_hole_dim_mm: cfg.nest_min_hole_dim_mm.clamp(40.0, 2000.0),
            workers: cfg.nest_workers,
            simplify_tolerance: cfg.nest_simplify_tol,
            explore_pct: cfg.nest_explore_pct.clamp(20, 95),
            rng_seed: cfg.nest_rng_seed,
            detect_remnants: cfg.nest_detect_remnants,
            min_remnant_dim_mm: cfg.nest_min_remnant_dim_mm.clamp(100.0, 2000.0),
            base_remnant_seq: base_seq,
        };

        let cancel_flag = Arc::new(AtomicBool::new(false));
        let cancel_for_thread = Arc::clone(&cancel_flag);
        let (tx, rx) = mpsc::channel::<WorkerMsg>();
        let ctx_clone = ctx.clone();

        self.is_running = true;
        self.run_started_at = Some(Instant::now());
        self.run_time_limit_secs = cfg.nest_time_secs.clamp(2, 600);
        self.run_was_cancelled = false;
        self.progress_log.clear();
        self.run_finish_hold_until = None;
        self.live_compression_width_mm = None;
        self.drawer_open = false;
        self.sheet_popover_open = false;
        self.params_popover_open = false;
        self.cancel_flag = Some(cancel_flag);
        self.worker_rx = Some(rx);

        std::thread::spawn(move || {
            let tx_prog = tx.clone();
            let ctx_prog = ctx_clone.clone();
            let outcome = run_nesting_with_stock_and_frozen(
                &parts,
                &nest_cfg,
                &stock_snapshot,
                &frozen_placements,
                cancel_for_thread,
                move |res| {
                    let _ = tx_prog.send(WorkerMsg::Progress(res));
                    ctx_prog.request_repaint();
                },
            )
            .map_err(|e| e.to_string());

            let _ = tx.send(WorkerMsg::Finished(outcome));
            ctx_clone.request_repaint();
        });

        Ok(format!(
            "Uruchomiono nesting v0.6 dla {} poz. ({total_pcs} szt.)…",
            self.last_parts_snapshot.len()
        ))
    }

    /// Przelicza wyłącznie JEDNĄ płytę (`Some(idx)` = aktualnie otwartą z zachowaniem zielonych
    /// zamrożonych formatek, `None` = tworzy nową płytę z zaznaczonych pozycji w Schowku).
    pub fn start_single_sheet_repack(
        &mut self,
        ctx: &egui::Context,
        cfg: &AppConfig,
        target_sheet_idx: Option<usize>,
    ) -> Result<String, String> {
        if self.is_running {
            return Err("Optymalizacja już trwa".to_string());
        }
        let Some(ref res) = self.result else {
            return Err("Najpierw uruchom pełny nesting".to_string());
        };

        let mut frozen_instances = Vec::new();
        let mut candidate_ids: Vec<u64> = Vec::new();
        let (sheet_index, material_group) = if let Some(idx) = target_sheet_idx {
            let Some(sheet) = res.sheets.get(idx) else {
                return Err("Brak otwartej płyty do przeliczenia".to_string());
            };
            for inst in &sheet.placed {
                if inst.frozen {
                    frozen_instances.push(inst.clone());
                } else {
                    candidate_ids.push(inst.part_id);
                }
            }
            (idx, sheet.material_group.clone())
        } else {
            let grp = res
                .sheets
                .get(self.active_sheet_idx)
                .map(|s| s.material_group.clone())
                .unwrap_or_else(|| "Nowa płyta".to_string());
            (res.sheets.len(), grp)
        };

        let mut from_clip = 0usize;
        for c in &self.clipboard {
            if c.selected {
                candidate_ids.push(c.part_id);
                from_clip += 1;
            }
        }

        if frozen_instances.is_empty() && candidate_ids.is_empty() {
            return Err("Brak formatek do ułożenia na tej płycie (zaznacz pozycje w Schowku)".to_string());
        }

        let nest_cfg = NestConfig {
            sheet_length: cfg.nest_sheet_length.max(100.0),
            sheet_width: cfg.nest_sheet_width.max(100.0),
            trim_mm: cfg.nest_trim_mm.clamp(0.0, 200.0),
            kerf_mm: cfg.nest_kerf_mm.clamp(0.0, 100.0),
            engine_mode: NestEngineMode::from_ini_str(&cfg.nest_engine_mode),
            rotation_mode: NestRotationMode::from_ini_str(&cfg.nest_rotation_mode),
            time_limit_secs: cfg.nest_time_secs.clamp(2, 600),
            group_by_material: false,
            allow_mirror: cfg.nest_allow_mirror,
            mirror_skip_asymmetric: cfg.nest_mirror_skip_asymmetric,
            pair_slanted_parts: cfg.nest_pair_slanted,
            pair_min_gain_pct: cfg.nest_pair_min_gain_pct.clamp(1.0, 60.0),
            fill_frame_holes: cfg.nest_fill_frame_holes,
            min_hole_dim_mm: cfg.nest_min_hole_dim_mm.clamp(40.0, 2000.0),
            workers: cfg.nest_workers,
            simplify_tolerance: cfg.nest_simplify_tol,
            explore_pct: cfg.nest_explore_pct.clamp(20, 95),
            rng_seed: cfg.nest_rng_seed,
            detect_remnants: cfg.nest_detect_remnants,
            min_remnant_dim_mm: cfg.nest_min_remnant_dim_mm.clamp(100.0, 2000.0),
            base_remnant_seq: next_remnant_seq_num(&self.stock_sheets, &[]),
        };

        let parts_snapshot = self.last_parts_snapshot.clone();
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let cancel_for_thread = Arc::clone(&cancel_flag);
        let (tx, rx) = mpsc::channel::<WorkerMsg>();
        let ctx_clone = ctx.clone();

        self.is_running = true;
        self.run_started_at = Some(Instant::now());
        self.run_time_limit_secs = cfg.nest_time_secs.clamp(2, 20);
        self.run_was_cancelled = false;
        self.progress_log.clear();
        self.run_finish_hold_until = None;
        self.live_compression_width_mm = None;
        self.drawer_open = false;
        self.sheet_popover_open = false;
        self.params_popover_open = false;
        self.cancel_flag = Some(cancel_flag);
        self.worker_rx = Some(rx);
        self.ctx_menu_part = None;
        self.exit_manual_move_mode();

        let frozen_cnt = frozen_instances.len();
        let mat_clone = material_group.clone();
        std::thread::spawn(move || {
            let tx_prog = tx.clone();
            let ctx_prog = ctx_clone.clone();
            let outcome = repack_single_sheet_with_progress(
                sheet_index,
                &mat_clone,
                &frozen_instances,
                &candidate_ids,
                &parts_snapshot,
                &nest_cfg,
                cancel_for_thread,
                move |progress| {
                    let _ = tx_prog.send(WorkerMsg::SingleSheetProgress {
                        target_sheet_idx,
                        progress,
                    });
                    ctx_prog.request_repaint();
                },
            )
            .map_err(|e| e.to_string());

            let _ = tx.send(WorkerMsg::SingleSheetFinished {
                target_sheet_idx,
                result: outcome,
            });
            ctx_clone.request_repaint();
        });

        Ok(if let Some(idx) = target_sheet_idx {
            format!(
                "Przeliczam tylko Płytę {} (zamrożone: {frozen_cnt}, ze Schowka: {from_clip})…",
                idx + 1,
            )
        } else {
            format!("Tworzę nową płytę z {from_clip} szt. ze Schowka…")
        })
    }

    fn move_instance_to_clipboard(
        &mut self,
        sheet_idx: usize,
        inst_idx: usize,
        cfg: &AppConfig,
    ) -> Option<String> {
        let pre = self.snapshot_for_undo();
        let res = self.result.as_mut()?;
        self.pending_undo_records.push(("przeniesienie do schowka".to_string(), pre));
        let sheet = res.sheets.get_mut(sheet_idx)?;
        if inst_idx >= sheet.placed.len() {
            return None;
        }
        let inst = sheet.placed.remove(inst_idx);
        let (len, wid) = self
            .last_parts_snapshot
            .get(&inst.part_id)
            .map(|p| (p.length, p.width))
            .unwrap_or((inst.bbox_w, inst.bbox_h));

        // Przelicz statystyki płyty po zdjęciu tej sztuki
        sheet.used_area_mm2 = sheet.placed.iter().map(|p| p.area_mm2).sum();
        let sheet_area_mm2 = (sheet.sheet_length * sheet.sheet_width).max(1.0);
        sheet.utilization_pct = (sheet.used_area_mm2 / sheet_area_mm2 * 100.0).min(100.0);
        sheet.waste_m2 = ((sheet_area_mm2 - sheet.used_area_mm2).max(0.0)) * 1e-6;
        sheet.mirrored_instances = sheet.placed.iter().filter(|p| p.reflected).count();
        sheet.paired_instances = sheet.placed.iter().filter(|p| p.paired_slant).count();
        sheet.frame_nested_instances = sheet.placed.iter().filter(|p| p.inside_frame).count();

        let total_sheet_area: f64 = res
            .sheets
            .iter()
            .map(|s| s.sheet_length * s.sheet_width)
            .sum::<f64>()
            .max(1.0);
        let total_used: f64 = res.sheets.iter().map(|s| s.used_area_mm2).sum();
        res.total_utilization_pct = (total_used / total_sheet_area * 100.0).min(100.0);
        res.total_waste_m2 = ((total_sheet_area - total_used).max(0.0)) * 1e-6;

        let name = inst.name.clone();
        self.clipboard.push(ClipboardEntry {
            part_id: inst.part_id,
            name: name.clone(),
            length: len,
            width: wid,
            selected: true,
        });
        self.clipboard_collapsed = false;
        self.refresh_sheet_remnant(sheet_idx, cfg);
        Some(format!("Przeniesiono do Schowka: {name}"))
    }

    pub fn sync_csv_file_if_sheets_ready(
        &self,
        file: &std::path::Path,
    ) -> Result<Option<(usize, usize)>, String> {
        if let Some(ref res) = self.result {
            if !res.sheets.is_empty() {
                let stats = update_csv_with_nesting_file(file, &res.sheets)?;
                return Ok(Some((stats.matched_rows, stats.total_rows)));
            }
        }
        Ok(None)
    }

    pub fn open_or_update_csv_dialog(&mut self, default_dir: &str) -> Result<String, String> {
        let mut dlg = rfd::FileDialog::new()
            .set_title("Wybierz plik .CSV do zapisu pozycji nestingu (kol. 35..38)")
            .add_filter("CSV (*.csv)", &["csv", "CSV"]);
        if let Some(ref prev) = self.loaded_csv_path {
            if let Some(parent) = prev.parent() {
                if parent.is_dir() {
                    dlg = dlg.set_directory(parent);
                }
            }
        } else if let Some(dir) = existing_dir(default_dir) {
            dlg = dlg.set_directory(dir);
        }

        let Some(file) = dlg.pick_file() else {
            return Err(String::new());
        };
        let fname = file
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("plik.csv")
            .to_string();
        self.loaded_csv_path = Some(file.clone());

        if let Some(ref res) = self.result {
            if !res.sheets.is_empty() {
                let stats = update_csv_with_nesting_file(&file, &res.sheets)?;
                return Ok(format!(
                    "Zaktualizowano {fname}: dopisano kol. 35..38 (dopasowano {}/{} wierszy, układ Biesse .MNO: lewy dolny, Y w górę, DEG CCW)",
                    stats.matched_rows, stats.total_rows
                ));
            }
        }

        Ok(format!(
            "Podpięto CSV: {fname} — uruchom nesting, a następnie kliknij ponownie CSV lub Eksport DXF"
        ))
    }

    pub fn export_sheets_dialog(
        &mut self,
        default_dir: &str,
        cfg: &AppConfig,
    ) -> Result<String, String> {
        let mut dlg =
            rfd::FileDialog::new().set_title("Wybierz folder docelowy dla płyt DXF nestingu");
        if let Some(dir) = existing_dir(default_dir) {
            dlg = dlg.set_directory(dir);
        }
        let Some(folder) = dlg.pick_folder() else {
            return Err(String::new());
        };
        self.export_sheets_to_folder(&folder, cfg)
    }

    pub fn export_sheets_to_folder(
        &mut self,
        folder: &std::path::Path,
        cfg: &AppConfig,
    ) -> Result<String, String> {
        let Some(ref res) = self.result else {
            return Err("Najpierw uruchom nesting, aby wygenerować arkusze".to_string());
        };
        if res.sheets.is_empty() {
            return Err("Brak ułożonych arkuszy do zapisania".to_string());
        }

        if let Err(e) = fs::create_dir_all(folder) {
            return Err(format!("Nie można utworzyć folderu: {e}"));
        }

        let prefix = sanitize_export_prefix(&cfg.nest_export_prefix);
        let mut sheet_filenames = Vec::with_capacity(res.sheets.len());
        let mut sheet_stems = Vec::with_capacity(res.sheets.len());

        for (i, sheet) in res.sheets.iter().enumerate() {
            let stem = format!("{prefix}_{:02}", i + 1);
            let fname = format!("{stem}.dxf");
            let out_path = folder.join(&fname);
            let dxf_content = export_nested_sheet_dxf(sheet, &self.last_parts_snapshot);
            fs::write(&out_path, dxf_content)
                .map_err(|e| format!("Błąd zapisu {}: {e}", out_path.display()))?;
            sheet_stems.push(stem);
            sheet_filenames.push(fname);
        }

        let mut report_note = String::new();
        if cfg.nest_export_html_report {
            let html = render_nesting_html_report(
                &res.sheets,
                &self.last_parts_snapshot,
                &sheet_filenames,
                &NestReportOptions {
                    job_title: prefix.clone(),
                    client_name: self
                        .in_memory_csv
                        .as_ref()
                        .map(|c| c.client.clone())
                        .filter(|s| !s.trim().is_empty())
                        .or_else(|| {
                            let c = self.rect_table_dlg.client.trim();
                            if c.is_empty() { None } else { Some(c.to_string()) }
                        }),
                    show_inner_ops: self.show_inner_layers,
                    print_bw_default: true,
                },
            );
            let report_path = folder.join(NEST_REPORT_FILENAME);
            fs::write(&report_path, html.as_bytes())
                .map_err(|e| format!("Błąd zapisu {}: {e}", report_path.display()))?;
            if cfg.nest_open_html_report {
                open_in_default_browser(&report_path);
            }
            report_note.push_str(&format!(" + {NEST_REPORT_FILENAME}"));
        }
        if cfg.nest_export_parts_list {
            let parts_html = render_parts_list_html_report(
                &res.sheets,
                &self.last_parts_snapshot,
                self.loaded_csv_path.as_deref(),
                &PartsListReportOptions {
                    job_title: prefix.clone(),
                    print_bw_default: true,
                },
            );
            let parts_list_path = folder.join(PARTS_LIST_FILENAME);
            fs::write(&parts_list_path, parts_html.as_bytes())
                .map_err(|e| format!("Błąd zapisu {}: {e}", parts_list_path.display()))?;
            report_note.push_str(&format!(" + {PARTS_LIST_FILENAME}"));
        }

        let mut csv_note = String::new();
        if let Some(ref csv_path) = self.loaded_csv_path {
            if self.update_csv_on_export {
                let stats = update_csv_with_nesting_file(csv_path, &res.sheets)?;
                csv_note.push_str(&format!(" + CSV ({}/{})", stats.matched_rows, stats.total_rows));
            }
            if cfg.nest_split_csv_per_sheet {
                let split =
                    export_split_csv_per_sheet_files(csv_path, folder, &sheet_stems, &res.sheets)?;
                csv_note.push_str(&format!(" + {}× płytowe .csv", split.len()));
            }
            if cfg.nest_export_biesse_labels {
                let biesse_opts = BiesseLabelExportOptions {
                    project_name: prefix.clone(),
                    biesse_base_dir: cfg.nest_biesse_base_dir.clone(),
                    label_name: cfg.nest_biesse_label_name.clone(),
                    layout_name: cfg.nest_biesse_layout_name.clone(),
                    gfx: StickerGraphicParams::from_config(cfg),
                    ..BiesseLabelExportOptions::default()
                };
                let b_stats = export_biesse_labels_package(
                    folder,
                    Some(csv_path.as_path()),
                    &res.sheets,
                    &self.last_parts_snapshot,
                    &biesse_opts,
                )?;
                csv_note.push_str(&format!(
                    " + Biesse_GROUP (_lbl.xml + .mno + {}×DrwP)",
                    b_stats.unique_drwp_count
                ));
            }
        } else if self.export_biesse_no_csv {
            let biesse_opts = BiesseLabelExportOptions {
                project_name: prefix.clone(),
                biesse_base_dir: cfg.nest_biesse_base_dir.clone(),
                label_name: cfg.nest_biesse_label_name.clone(),
                layout_name: cfg.nest_biesse_layout_name.clone(),
                manual_meta: BiesseManualMeta {
                    client: self.export_manual_client.clone(),
                    order_no: self.export_manual_order_no.clone(),
                    material: self.export_manual_material.clone(),
                },
                gfx: StickerGraphicParams::from_config(cfg),
                ..BiesseLabelExportOptions::default()
            };
            let b_stats = export_biesse_labels_package(
                folder,
                None,
                &res.sheets,
                &self.last_parts_snapshot,
                &biesse_opts,
            )?;
            csv_note.push_str(&format!(
                " + Biesse_GROUP (_lbl.xml + .mno + {}×DrwP)",
                b_stats.unique_drwp_count
            ));
        }
        if let Some(ref mem_csv) = self.in_memory_csv {
            let (m_stats, m_split) = export_in_memory_csv_with_nesting(
                &mem_csv.content,
                folder,
                &mem_csv.filename,
                &sheet_stems,
                &res.sheets,
                cfg.nest_split_csv_per_sheet,
            )?;
            csv_note.push_str(&format!(
                " + {} ({}/{})",
                mem_csv.filename, m_stats.matched_rows, m_stats.total_rows
            ));
            if m_split > 0 {
                csv_note.push_str(&format!(" + {m_split}× płytowe .csv"));
            }
        }

        let used_stock_ids: Vec<u64> = res
            .sheets
            .iter()
            .filter_map(|s| s.stock_sheet_id)
            .collect();
        if !used_stock_ids.is_empty() {
            let mut changed_stock = false;
            for entry in &mut self.stock_sheets {
                if used_stock_ids.contains(&entry.id) {
                    entry.used = true;
                    entry.selected = false;
                    changed_stock = true;
                }
            }
            if changed_stock {
                let _ = save_stock_sheets(&stock_sheets_db_path(), &self.stock_sheets);
            }
        }

        Ok(format!(
            "Zapisano {} płyt ({prefix}_01.dxf…){report_note}{csv_note} w {}",
            res.sheets.len(),
            folder.display()
        ))
    }

    pub fn export_parts_list_only_dialog(
        &mut self,
        default_dir: &str,
        cfg: &AppConfig,
    ) -> Result<String, String> {
        let Some(ref res) = self.result else {
            return Err("Najpierw uruchom nesting, aby wygenerować płyty".to_string());
        };
        if res.sheets.is_empty() {
            return Err("Brak ułożonych formatek do wygenerowania spisu".to_string());
        }

        let prefix = sanitize_export_prefix(&cfg.nest_export_prefix);
        let default_fname = format!("{prefix}_{PARTS_LIST_FILENAME}");
        let start_dir = if !self.export_custom_dir.trim().is_empty() {
            self.export_custom_dir.as_str()
        } else {
            default_dir
        };
        let mut dlg = rfd::FileDialog::new()
            .set_title("Zapisz spis formatek do druku (HTML A4)")
            .add_filter("Dokument HTML (*.html)", &["html", "htm"])
            .set_file_name(&default_fname);
        if !start_dir.trim().is_empty() && PathBuf::from(start_dir).exists() {
            dlg = dlg.set_directory(start_dir);
        }
        let Some(out_path) = dlg.save_file() else {
            return Err(String::new());
        };

        let html = render_parts_list_html_report(
            &res.sheets,
            &self.last_parts_snapshot,
            self.loaded_csv_path.as_deref(),
            &PartsListReportOptions {
                job_title: prefix,
                print_bw_default: true,
            },
        );
        fs::write(&out_path, html.as_bytes())
            .map_err(|e| format!("Błąd zapisu '{}': {e}", out_path.display()))?;
        open_in_default_browser(&out_path);
        Ok(format!("Zapisano spis formatek: {}", out_path.display()))
    }

    pub fn export_biesse_labels_only_dialog(
        &mut self,
        default_dir: &str,
        cfg: &AppConfig,
    ) -> Result<String, String> {
        let Some(ref res) = self.result else {
            return Err("Najpierw uruchom nesting, aby wygenerować płyty".to_string());
        };
        if res.sheets.is_empty() {
            return Err("Brak ułożonych arkuszy do wygenerowania naklejek".to_string());
        }
        let start_dir = if !self.export_custom_dir.trim().is_empty() {
            self.export_custom_dir.as_str()
        } else {
            default_dir
        };
        let mut dlg = rfd::FileDialog::new()
            .set_title("Wybierz folder docelowy dla zestawu naklejek BiessePrint (.mno + DrwP)");
        if !start_dir.trim().is_empty() && PathBuf::from(start_dir).exists() {
            dlg = dlg.set_directory(start_dir);
        }
        let Some(folder) = dlg.pick_folder() else {
            return Err(String::new());
        };

        let prefix = sanitize_export_prefix(&cfg.nest_export_prefix);
        let biesse_opts = BiesseLabelExportOptions {
            project_name: prefix,
            biesse_base_dir: cfg.nest_biesse_base_dir.clone(),
            label_name: cfg.nest_biesse_label_name.clone(),
            layout_name: cfg.nest_biesse_layout_name.clone(),
            manual_meta: BiesseManualMeta {
                client: self.export_manual_client.clone(),
                order_no: self.export_manual_order_no.clone(),
                material: self.export_manual_material.clone(),
            },
            gfx: StickerGraphicParams::from_config(cfg),
            ..BiesseLabelExportOptions::default()
        };
        let stats = export_biesse_labels_package(
            &folder,
            self.loaded_csv_path.as_deref(),
            &res.sheets,
            &self.last_parts_snapshot,
            &biesse_opts,
        )?;
        Ok(format!(
            "Zapisano naklejki BiessePrint ({} płyt, _lbl.xml + .mno + {}×DrwP.jpg) w {}",
            stats.sheets_count,
            stats.unique_drwp_count,
            stats.group_dir.display()
        ))
    }

    pub fn export_single_sheet_dialog(
        &self,
        sheet_idx: usize,
        default_dir: &str,
        cfg: &AppConfig,
    ) -> Result<String, String> {
        let Some(ref res) = self.result else {
            return Err("Najpierw uruchom nesting".to_string());
        };
        let Some(sheet) = res.sheets.get(sheet_idx) else {
            return Err("Brak wybranej płyty do zapisania".to_string());
        };
        let prefix = sanitize_export_prefix(&cfg.nest_export_prefix);
        let default_fname = format!("{prefix}_{:02}.dxf", sheet_idx + 1);
        let mut dlg = rfd::FileDialog::new()
            .set_title(format!("Zapisz płytę {} jako DXF", sheet_idx + 1))
            .set_file_name(&default_fname)
            .add_filter("Rysunek CAD 2D (*.dxf)", &["dxf"]);
        if let Some(dir) = existing_dir(default_dir) {
            dlg = dlg.set_directory(dir);
        }
        let Some(out_path) = dlg.save_file() else {
            return Err(String::new());
        };
        let dxf_content = export_nested_sheet_dxf(sheet, &self.last_parts_snapshot);
        fs::write(&out_path, dxf_content)
            .map_err(|e| format!("Błąd zapisu {}: {e}", out_path.display()))?;
        Ok(format!(
            "Zapisano płytę {} → {}",
            sheet_idx + 1,
            out_path.display()
        ))
    }

    /// Zawartość lewego panelu w trybie Nesting — stały układ 5 pasów (lista nigdy nie skacze między zakładkami):
    /// 1. Nagłówek 30 px (`NESTING 2D` + menu `⋯`)
    /// 2. Zakładki 34 px (`Formatki` | `Płyty` | `Arkusze`) z animowanym podkreśleniem (160 ms)
    /// 3. Pasek narzędzi i wyszukiwania 34 px (stała wysokość na każdej zakładce)
    /// 4. Pasek listy 26 px (3-stanowy checkbox / sortowanie / filtr — stała wysokość)
    /// 5. Przewijana lista + wysuwany pasek zbiorczy (140 ms) + jedna stopka 24 px na dole.
    pub fn draw_left_panel_contents(
        &mut self,
        ui: &mut egui::Ui,
        left_w: f32,
        step_panels: &mut Vec<LoadedStepPanel>,
        selected_step_idx: &mut usize,
        search_query: &mut String,
        cfg: &AppConfig,
    ) -> Option<String> {
        let mut status_msg: Option<String> = None;
        let ctx = ui.ctx().clone();

        if self.cix.sub_view == NestSubView::CixCut {
            let inputs: Vec<NestInputPart> = self.last_parts_snapshot.values().cloned().collect();
            draw_cix_left_panel(
                ui,
                &mut self.cix,
                self.result.as_ref(),
                &inputs,
                &mut self.active_sheet_idx,
                cfg,
            );
            return status_msg;
        }

        let active_step_cnt = step_panels.iter().filter(|p| !p.manual_skip).count();
        let active_dxf_cnt = self.dxf_entries.iter().filter(|d| d.enabled).count();
        let total_positions = active_step_cnt + active_dxf_cnt;

        let total_pcs: usize = step_panels
            .iter()
            .filter(|p| !p.manual_skip)
            .map(|p| {
                self.step_overrides
                    .get(&p.file_stem)
                    .map(|o| o.quantity)
                    .unwrap_or(1)
            })
            .sum::<usize>()
            + self
                .dxf_entries
                .iter()
                .filter(|d| d.enabled)
                .map(|d| d.part.quantity)
                .sum::<usize>();

        let raw_area_m2: f64 = (step_panels
            .iter()
            .filter(|p| !p.manual_skip)
            .map(|p| {
                let q = self
                    .step_overrides
                    .get(&p.file_stem)
                    .map(|o| o.quantity)
                    .unwrap_or(1) as f64;
                p.dxf_program.length * p.dxf_program.width * q
            })
            .sum::<f64>()
            + self
                .dxf_entries
                .iter()
                .filter(|d| d.enabled)
                .map(|d| d.part.area_mm2 * d.part.quantity as f64)
                .sum::<f64>())
            * 1e-6;
        let total_area_m2 = if raw_area_m2 <= 1e-6 { 0.0 } else { raw_area_m2 };

        let sheet_cnt = self.result.as_ref().map(|r| r.sheets.len()).unwrap_or(0);
        let avail_stock_cnt = self.stock_sheets.iter().filter(|s| !s.used).count();

        ui.spacing_mut().item_spacing = Vec2::ZERO;

        // ── PAS 1: Nagłówek 30 px (bez zdublowanego licznika, z menu ⋯) ──
        let mut hdr_menu_pos: Option<Pos2> = ctx
            .data_mut(|d| d.get_temp::<Option<Pos2>>(egui::Id::new("nest_left_hdr_menu")))
            .unwrap_or(None);

        Frame::NONE
            .fill(BG_2)
            .stroke(Stroke::new(1.0_f32, LINE))
            .inner_margin(Margin::symmetric(12, 4))
            .show(ui, |ui| {
                ui.set_width((left_w - 24.0_f32).max(80.0_f32));
                ui.set_height(22.0_f32);
                ui.horizontal_centered(|ui| {
                    ui.label(
                        RichText::new("NESTING 2D")
                            .size(FS_SM)
                            .strong()
                            .color(ACC_2),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let more_resp = icon_btn(
                            ui,
                            "nest_left_hdr_more",
                            Icon::More,
                            22.0,
                            hdr_menu_pos.is_some(),
                            true,
                            Some("Opcje listy (sortowanie, grupowanie, czyszczenie)"),
                        );
                        if more_resp.clicked() {
                            hdr_menu_pos = if hdr_menu_pos.is_some() {
                                None
                            } else {
                                Some(Pos2::new(more_resp.rect.left(), more_resp.rect.bottom() + 2.0))
                            };
                        }
                    });
                });
            });

        show_context_menu(&ctx, "nest_left_hdr_ppm", &mut hdr_menu_pos, |m| {
            m.header_label("SORTOWANIE FORMATEK");
            for (mi, lbl) in [
                (0u8, "Wg nazwy"),
                (1u8, "Wg powierzchni"),
                (2u8, "Wg wymiaru"),
                (3u8, "Wg ilości"),
            ] {
                let ico = if self.parts_sort_mode == mi {
                    Some(Icon::Dot)
                } else {
                    None
                };
                if m.item(ico, lbl, "", true) {
                    self.parts_sort_mode = mi;
                }
            }
            m.separator();
            m.header_label("GRUPOWANIE");
            for (gm, lbl) in [
                (NestGroupMode::Thickness, "Grubość"),
                (NestGroupMode::Dimensions, "Wymiar"),
                (NestGroupMode::None, "Brak"),
            ] {
                let ico = if self.group_mode == gm {
                    Some(Icon::Dot)
                } else {
                    None
                };
                if m.item(ico, lbl, "", true) {
                    self.group_mode = gm;
                    self.collapsed_mat_groups.clear();
                }
            }
            if self.group_mode != NestGroupMode::None
                && m.item(None, "Rozwiń wszystkie grupy", "", !self.collapsed_mat_groups.is_empty())
            {
                self.collapsed_mat_groups.clear();
            }
            m.separator();
            if m.danger_item(
                Some(Icon::Trash),
                "Wyczyść zewnętrzne DXF",
                "",
                !self.dxf_entries.is_empty(),
            ) {
                self.record_undo("wyczyszczenie zewnętrznych DXF");
                let removed_cnt = self.dxf_entries.len();
                self.dxf_entries.clear();
                let msg = format!("Usunięto {removed_cnt} zewnętrznych pozycji DXF");
                ui_kit::push_toast_with_undo(&ctx, ToastKind::Info, msg.clone());
                status_msg = Some(msg);
            }
        });
        ctx.data_mut(|d| d.insert_temp(egui::Id::new("nest_left_hdr_menu"), hdr_menu_pos));

        // ── PAS 2: Zakładki 34 px z płynnie przesuwanym podkreśleniem (160 ms) ──
        let tab_bar_h = H_BAR_CTRL;
        let w_tab = (left_w / 3.0_f32).floor();
        let (tabs_rect, _) = ui.allocate_exact_size(Vec2::new(left_w, tab_bar_h), Sense::hover());
        let rect_parts = Rect::from_min_size(tabs_rect.left_top(), Vec2::new(w_tab, tab_bar_h));
        let rect_sheets = Rect::from_min_size(
            Pos2::new(rect_parts.right(), tabs_rect.top()),
            Vec2::new(w_tab, tab_bar_h),
        );
        let rect_stock = Rect::from_min_max(
            Pos2::new(rect_sheets.right(), tabs_rect.top()),
            tabs_rect.right_bottom(),
        );

        let parts_lbl = format!("Formatki {total_positions}");
        let sheets_lbl = format!("Płyty {sheet_cnt}");
        let stock_lbl = format!("Arkusze {avail_stock_cnt}");

        for (t_rect, t_id, t_lbl, t_val, warn_pulse) in [
            (rect_parts, "nest_tab_parts", parts_lbl.as_str(), NestLeftTab::Parts, false),
            (rect_sheets, "nest_tab_sheets", sheets_lbl.as_str(), NestLeftTab::Sheets, self.is_running),
            (rect_stock, "nest_tab_stock", stock_lbl.as_str(), NestLeftTab::StockSheets, false),
        ] {
            if draw_left_card_tab_clean(
                ui,
                t_rect,
                t_id,
                t_lbl,
                self.left_tab == t_val,
                warn_pulse,
            )
            .clicked()
            {
                self.left_tab = t_val;
            }
        }

        let target_tab_x = match self.left_tab {
            NestLeftTab::Parts => rect_parts.left(),
            NestLeftTab::Sheets => rect_sheets.left(),
            NestLeftTab::StockSheets => rect_stock.left(),
        };
        let target_tab_w = match self.left_tab {
            NestLeftTab::StockSheets => rect_stock.width(),
            _ => w_tab,
        };
        let anim_x = ctx.animate_value_with_time(
            egui::Id::new("nest_left_tab_underline_x"),
            target_tab_x,
            0.16,
        );
        let ul_col = if self.left_tab == NestLeftTab::Sheets && self.is_running {
            WARN
        } else {
            ACC_2
        };
        ui.painter().line_segment(
            [
                Pos2::new(anim_x + 1.0, tabs_rect.bottom() - 1.0),
                Pos2::new(anim_x + target_tab_w - 1.0, tabs_rect.bottom() - 1.0),
            ],
            Stroke::new(2.2_f32, ul_col),
        );

        // ── PAS 3: Pasek narzędzi i wyszukiwania — ZAWSZE stała wysokość 34 px ──
        let mut add_rect_btn_rect = Rect::NOTHING;
        Frame::NONE
            .fill(BG_1)
            .stroke(Stroke::new(1.0_f32, LINE))
            .inner_margin(Margin::symmetric(8, 4))
            .show(ui, |ui| {
                ui.set_width((left_w - 16.0_f32).max(80.0_f32));
                ui.set_height(26.0_f32);
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0_f32;
                    match self.left_tab {
                        NestLeftTab::Parts => {
                            let mut open_step_files = false;
                            let mut open_step_dir = false;
                            let step_r = split_button(
                                ui,
                                "nest_add_step_split",
                                BtnSpec::new("nest_add_step_b", "+ STEP")
                                    .height(25.0)
                                    .hint("Wczytaj pliki lub folder STEP 3D"),
                                true,
                                |m| {
                                    if m.item(Some(Icon::Folder), "Otwórz folder STEP…", "Ctrl+O", true) {
                                        open_step_dir = true;
                                    }
                                    if m.item(Some(Icon::File), "Dodaj pliki STEP…", "", true) {
                                        open_step_files = true;
                                    }
                                },
                            );
                            if step_r.clicked() {
                                open_step_files = true;
                            }
                            if open_step_files {
                                if let Some(msg) = load_step_into_vec_dialog(step_panels, cfg, false) {
                                    status_msg = Some(msg);
                                }
                            } else if open_step_dir {
                                if let Some(msg) = load_step_into_vec_dialog(step_panels, cfg, true) {
                                    status_msg = Some(msg);
                                }
                            }

                            let mut open_dxf_files = false;
                            let mut open_dxf_dir = false;
                            let dxf_r = split_button(
                                ui,
                                "nest_add_dxf_split",
                                BtnSpec::primary("nest_add_dxf_b", "+ DXF")
                                    .height(25.0)
                                    .hint("Wczytaj pliki lub folder 2D DXF"),
                                true,
                                |m| {
                                    if m.item(Some(Icon::File), "Dodaj pliki DXF…", "", true) {
                                        open_dxf_files = true;
                                    }
                                    if m.item(Some(Icon::Folder), "Dodaj folder DXF…", "", true) {
                                        open_dxf_dir = true;
                                    }
                                },
                            );
                            if dxf_r.clicked() {
                                open_dxf_files = true;
                            }
                            if open_dxf_files {
                                status_msg = self.open_dxf_files_dialog(&cfg.default_open_dir);
                            } else if open_dxf_dir {
                                status_msg = self.open_dxf_folder_dialog(&cfg.default_open_dir);
                            }

                            let mut open_rect_table = false;
                            let mut import_rect_csv = false;
                            let tbl_r = split_button(
                                ui,
                                "nest_add_rect_split",
                                BtnSpec::new("nest_add_rect_table_btn", "+ Tabela")
                                    .height(25.0)
                                    .active(self.rect_table_dlg.open)
                                    .hint("Wpisz prostokątne formatki w tabelce · ▾: wczytaj formatki bezpośrednio z CSV"),
                                true,
                                |m| {
                                    if m.item(Some(Icon::Plus), "Wpisz formatki ręcznie…", "", true) {
                                        open_rect_table = true;
                                    }
                                    if m.item(Some(Icon::Csv), "Wczytaj formatki z CSV…", "", true) {
                                        import_rect_csv = true;
                                    }
                                },
                            );
                            if tbl_r.clicked() {
                                open_rect_table = true;
                            }
                            if open_rect_table {
                                self.open_rect_table_dialog();
                            } else if import_rect_csv {
                                let csv_dir = if !cfg.default_csv_dir.trim().is_empty() {
                                    &cfg.default_csv_dir
                                } else {
                                    &cfg.default_open_dir
                                };
                                status_msg = self.import_manual_rects_from_csv_dialog(csv_dir, cfg);
                            }

                            if !search_query.trim().is_empty() {
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    ui.label(
                                        RichText::new(format!("Filtr: {}", search_query.trim()))
                                            .monospace()
                                            .size(FS_XS)
                                            .color(ACC_2),
                                    );
                                });
                            }
                        }
                        NestLeftTab::Sheets => {
                            let info = if search_query.trim().is_empty() {
                                "Kliknij płytę, aby ją otworzyć · PPM: opcje".to_string()
                            } else {
                                format!("Filtr: {}", search_query.trim())
                            };
                            ui.label(
                                RichText::new(info)
                                    .size(FS_SM)
                                    .color(if search_query.trim().is_empty() { TX_3 } else { ACC_2 }),
                            );
                        }
                        NestLeftTab::StockSheets => {
                            let r_btn = btn(
                                ui,
                                BtnSpec::primary("nest_stock_add_rect", "+ Prostokąt")
                                    .height(25.0)
                                    .active(self.add_rect_open)
                                    .hint("Dodaj prostokątny arkusz / resztkę w popoverze"),
                            );
                            add_rect_btn_rect = r_btn.rect;
                            if r_btn.clicked() {
                                if !self.add_rect_open {
                                    self.new_rect_name = next_remnant_code(&self.stock_sheets, &[]);
                                }
                                self.add_rect_open = !self.add_rect_open;
                            }

                            if btn(
                                ui,
                                BtnSpec::new("nest_stock_add_dxf", "+ DXF")
                                    .height(25.0)
                                    .hint("Zaimportuj kształtowy arkusz / resztkę z pliku .dxf"),
                            )
                            .clicked()
                            {
                                status_msg = self.open_stock_dxf_files_dialog(&cfg.default_open_dir);
                            }

                            draw_compact_search_box(
                                ui,
                                "nest_stock_q",
                                &mut self.stock_search_query,
                                "Szukaj…",
                            );
                        }
                    }
                });
            });

        // Popover `+ Prostokąt` (zakotwiczony przy przycisku — nie przesuwa listy!)
        let mut save_new_rect = false;
        show_popover(
            &ctx,
            "nest_add_rect_popover",
            &mut self.add_rect_open,
            add_rect_btn_rect,
            246.0,
            false,
            |ui| {
                ui.label(RichText::new("NOWY ARKUSZ PROSTOKĄTNY").size(FS_XS).strong().color(ACC_2));
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Kod / nazwa:").size(FS_SM).color(TX_2));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.new_rect_name)
                            .desired_width(ui.available_width())
                            .font(FontId::monospace(FS_MD))
                            .hint_text("np. R01"),
                    );
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Długość X:").size(FS_SM).color(TX_2));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        num_field_f64(
                            ui,
                            "new_rect_l_nf",
                            &mut self.new_rect_len,
                            100.0..=6000.0,
                            10.0,
                            0,
                            "mm",
                            None,
                            96.0,
                            24.0,
                            true,
                        );
                    });
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Szerokość Y:").size(FS_SM).color(TX_2));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        num_field_f64(
                            ui,
                            "new_rect_w_nf",
                            &mut self.new_rect_wid,
                            100.0..=6000.0,
                            10.0,
                            0,
                            "mm",
                            None,
                            96.0,
                            24.0,
                            true,
                        );
                    });
                });
                ui.add_space(4.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if btn(
                        ui,
                        BtnSpec::primary("save_new_rect_ok", "Zapisz arkusz")
                            .icon(Icon::Check)
                            .height(25.0),
                    )
                    .clicked()
                    {
                        save_new_rect = true;
                    }
                });
            },
        );
        if save_new_rect {
            let nm = if self.new_rect_name.trim().is_empty() {
                next_remnant_code(&self.stock_sheets, &[])
            } else {
                self.new_rect_name.trim().to_string()
            };
            let id = self.next_stock_id;
            self.next_stock_id += 1;
            self.stock_sheets.push(StockSheetEntry::new_rectangle(
                id,
                nm.clone(),
                self.new_rect_len,
                self.new_rect_wid,
                true,
            ));
            self.persist_stock_sheets();
            self.new_rect_name = next_remnant_code(&self.stock_sheets, &[]);
            self.add_rect_open = false;
            let msg = format!(
                "Dodano arkusz {nm} ({}×{} mm)",
                format_num(self.new_rect_len),
                format_num(self.new_rect_wid)
            );
            ui_kit::push_toast(&ctx, ToastKind::Success, msg.clone());
            status_msg = Some(msg);
        }

        // ── PAS 4: Pasek listy — ZAWSZE stała wysokość 28 px ──
        Frame::NONE
            .fill(BG_1)
            .stroke(Stroke::new(1.0_f32, LINE))
            .inner_margin(Margin::symmetric(10, 4))
            .show(ui, |ui| {
                ui.set_width((left_w - 20.0_f32).max(80.0_f32));
                ui.set_height(20.0_f32);
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    match self.left_tab {
                        NestLeftTab::Parts => {
                            ui.label(
                                RichText::new("Grupuj:")
                                    .size(FS_SM)
                                    .color(TX_2),
                            );
                            let mut g_idx: usize = match self.group_mode {
                                NestGroupMode::Thickness => 0,
                                NestGroupMode::Dimensions => 1,
                                NestGroupMode::None => 2,
                            };
                            if segmented(
                                ui,
                                "nest_group_mode_seg",
                                &[(None, "Grubość"), (None, "Wymiar"), (None, "Brak")],
                                &mut g_idx,
                                20.0,
                                None,
                            ) {
                                self.group_mode = match g_idx {
                                    0 => NestGroupMode::Thickness,
                                    1 => NestGroupMode::Dimensions,
                                    _ => NestGroupMode::None,
                                };
                                self.collapsed_mat_groups.clear();
                            }

                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let filter_lbl = match self.parts_filter_mode {
                                    1 => "Włączone",
                                    2 => "Niezmieszcz.",
                                    3 => "Z lustrem",
                                    _ => "Filtr",
                                };
                                if btn(
                                    ui,
                                    BtnSpec::ghost("nest_filter_cyc", filter_lbl)
                                        .height(19.0)
                                        .active(self.parts_filter_mode != 0)
                                        .hint("Kliknij, aby przełączyć filtr widocznych formatek"),
                                )
                                .clicked()
                                {
                                    self.parts_filter_mode = (self.parts_filter_mode + 1) % 4;
                                }
                            });
                        }
                        NestLeftTab::Sheets => {
                            let unp_total: usize = self
                                .result
                                .as_ref()
                                .map(|r| r.unplaced.iter().map(|u| u.quantity).sum())
                                .unwrap_or(0);
                            ui.label(
                                RichText::new(format!("Wyliczone płyty: {sheet_cnt}"))
                                    .monospace()
                                    .size(FS_XS)
                                    .color(TX_3),
                            );
                            if unp_total > 0 {
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if btn(
                                        ui,
                                        BtnSpec::ghost(
                                            "nest_unp_jump",
                                            &format!("Niezmieszczone: {unp_total}"),
                                        )
                                        .icon(Icon::Warning)
                                        .active(self.show_unplaced_tab)
                                        .height(19.0),
                                    )
                                    .clicked()
                                    {
                                        self.show_unplaced_tab = !self.show_unplaced_tab;
                                    }
                                });
                            }
                        }
                        NestLeftTab::StockSheets => {
                            let avail_total = self.stock_sheets.iter().filter(|s| !s.used).count();
                            let sel_avail = self
                                .stock_sheets
                                .iter()
                                .filter(|s| !s.used && s.selected)
                                .count();
                            let tri = if avail_total == 0 || sel_avail == 0 {
                                Some(false)
                            } else if sel_avail == avail_total {
                                Some(true)
                            } else {
                                None
                            };
                            if tri_checkbox(ui, "nest_stock_all_cb", tri, "Użyj dostępnych") && avail_total > 0 {
                                let turn_on = tri != Some(true);
                                for s in self.stock_sheets.iter_mut() {
                                    if !s.used {
                                        s.selected = turn_on;
                                    }
                                }
                                self.persist_stock_sheets();
                            }
                        }
                    }
                });
            });

        // ── PAS 5b (od dołu): Jedna stała stopka 24 px + animowany pasek zbiorczy (140 ms) ──
        let batch_active =
            self.left_tab == NestLeftTab::Parts && self.selected_part_ids.len() >= 2;
        let batch_t = ctx.animate_bool_with_time(
            egui::Id::new("nest_batch_bar_anim"),
            batch_active,
            0.14,
        );
        let batch_h = (52.0 * batch_t).round();

        egui::TopBottomPanel::bottom("nest_left_single_footer")
            .exact_height(24.0_f32 + batch_h)
            .frame(Frame::NONE.fill(BG_2))
            .show_inside(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                if batch_h >= 2.0 {
                    Frame::NONE
                        .fill(BG_PRI)
                        .stroke(Stroke::new(1.0_f32, PRI_BORDER))
                        .inner_margin(Margin::symmetric(8, 4))
                        .show(ui, |ui| {
                            ui.set_width((left_w - 16.0).max(80.0));
                            ui.set_height((batch_h - 8.0).max(1.0));
                            if batch_t > 0.55 {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(format!(
                                            "Zaznaczono: {}",
                                            self.selected_part_ids.len()
                                        ))
                                        .monospace()
                                        .size(FS_SM)
                                        .color(PRI_TX),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if icon_btn(
                                                ui,
                                                "batch_clr_sel",
                                                Icon::Close,
                                                18.0,
                                                false,
                                                true,
                                                Some("Wyczyść zaznaczenie zbiorcze"),
                                            )
                                            .clicked()
                                            {
                                                self.selected_part_ids.clear();
                                            }
                                        },
                                    );
                                });
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    if btn(ui, BtnSpec::new("b_qty_p", "Ilość +1").height(20.0)).clicked() {
                                        self.apply_batch_qty_delta(step_panels, 1);
                                    }
                                    if btn(ui, BtnSpec::new("b_grn", "Słój").height(20.0)).clicked() {
                                        self.apply_batch_cycle_grain(step_panels, cfg);
                                    }
                                    if btn(ui, BtnSpec::new("b_mir", "Lustro").height(20.0)).clicked() {
                                        self.apply_batch_cycle_mirror(step_panels);
                                    }
                                });
                            }
                        });
                }

                Frame::NONE
                    .fill(BG_1)
                    .stroke(Stroke::new(1.0_f32, LINE_2))
                    .inner_margin(Margin::symmetric(10, 4))
                    .show(ui, |ui| {
                        ui.set_width((left_w - 20.0_f32).max(80.0_f32));
                        ui.set_height(18.0_f32);
                        if self.left_tab == NestLeftTab::Parts {
                            let all_total = step_panels.len() + self.dxf_entries.len();
                            let area_pl = format!("{total_area_m2:.2}").replace('.', ",");
                            ui.horizontal_centered(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                ui.label(RichText::new("Włączone").monospace().size(FS_SM).color(TX_2));
                                ui.label(
                                    RichText::new(format!("{total_positions}/{all_total}"))
                                        .monospace()
                                        .size(FS_SM)
                                        .strong()
                                        .color(TX),
                                );
                                ui.add_space(6.0);
                                ui.label(
                                    RichText::new(format!("{total_pcs}"))
                                        .monospace()
                                        .size(FS_SM)
                                        .strong()
                                        .color(TX),
                                );
                                ui.label(RichText::new("szt").monospace().size(FS_SM).color(TX_2));

                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.spacing_mut().item_spacing.x = 3.0;
                                        ui.label(RichText::new("m²").monospace().size(FS_SM).color(TX_2));
                                        ui.label(
                                            RichText::new(area_pl)
                                                .monospace()
                                                .size(FS_SM)
                                                .strong()
                                                .color(TX),
                                        );
                                    },
                                );
                            });
                        } else {
                            let footer_txt = if let Some(ref res) = self.result {
                                format!(
                                    "Płyt: {} · Wyk.: {:.1}% · Odpad: {:.2} m²",
                                    res.sheets.len(),
                                    res.total_utilization_pct,
                                    res.total_waste_m2
                                )
                            } else {
                                format!(
                                    "{total_positions} poz. · {total_pcs} szt. · {total_area_m2:.2} m²"
                                )
                            };
                            ui.label(
                                RichText::new(footer_txt)
                                    .monospace()
                                    .size(FS_SM)
                                    .color(TX_2),
                            );
                        }
                    });
            });

        // ── PAS 5a: Środkowa przewijana lista wybranej zakładki ──
        match self.left_tab {
            NestLeftTab::Parts => {
                if let Some(m) =
                    self.draw_left_parts_list(ui, left_w, step_panels, selected_step_idx, search_query, cfg)
                {
                    status_msg = Some(m);
                }
            }
            NestLeftTab::Sheets => {
                if let Some(m) = self.draw_left_sheets_list(ui, left_w, cfg, search_query) {
                    status_msg = Some(m);
                }
            }
            NestLeftTab::StockSheets => {
                if let Some(m) = self.draw_left_stock_sheets_list(ui, left_w) {
                    status_msg = Some(m);
                }
            }
        }

        status_msg
    }

    fn apply_batch_qty_delta(&mut self, step_panels: &[LoadedStepPanel], delta: isize) {
        for sp in step_panels.iter().enumerate() {
            let pid = STEP_PART_ID_BASE + sp.0 as u64;
            if self.selected_part_ids.contains(&pid) {
                let ov = self.step_overrides.entry(sp.1.file_stem.clone()).or_default();
                ov.quantity = (ov.quantity as isize + delta).clamp(1, 999) as usize;
            }
        }
        for de in &mut self.dxf_entries {
            if self.selected_part_ids.contains(&de.id) {
                de.part.quantity = (de.part.quantity as isize + delta).clamp(1, 999) as usize;
            }
        }
    }

    fn sync_snapshot_grain_arrow(&mut self, part_id: u64, grain: GrainDirection, cfg: &AppConfig) {
        if let Some(snap) = self.last_parts_snapshot.get_mut(&part_id) {
            snap.grain = grain;
            let mut arrow_opts = cfg.to_dxf_options();
            arrow_opts.hide_grain_arrow = false;
            sync_scene_grain_arrow(&mut snap.scene, grain, &arrow_opts);
        }
    }

    fn apply_batch_cycle_grain(&mut self, step_panels: &[LoadedStepPanel], cfg: &AppConfig) {
        let mut arrow_opts = cfg.to_dxf_options();
        arrow_opts.hide_grain_arrow = false;
        let mut changed_ids: Vec<(u64, GrainDirection)> = Vec::new();
        for (i, sp) in step_panels.iter().enumerate() {
            let pid = STEP_PART_ID_BASE + i as u64;
            if self.selected_part_ids.contains(&pid) {
                let ov = self.step_overrides.entry(sp.file_stem.clone()).or_default();
                let g = ov.grain_override.unwrap_or(sp.dxf_program.grain);
                let next_g = cycle_grain(g);
                ov.grain_override = Some(next_g);
                changed_ids.push((pid, next_g));
            }
        }
        for de in &mut self.dxf_entries {
            if self.selected_part_ids.contains(&de.id) {
                de.part.grain = cycle_grain(de.part.grain);
                sync_scene_grain_arrow(&mut de.part.scene, de.part.grain, &arrow_opts);
                changed_ids.push((de.id, de.part.grain));
            }
        }
        for (pid, g) in changed_ids {
            self.sync_snapshot_grain_arrow(pid, g, cfg);
        }
    }

    fn apply_batch_cycle_mirror(&mut self, step_panels: &[LoadedStepPanel]) {
        for (i, sp) in step_panels.iter().enumerate() {
            let pid = STEP_PART_ID_BASE + i as u64;
            if self.selected_part_ids.contains(&pid) {
                let ov = self.step_overrides.entry(sp.file_stem.clone()).or_default();
                ov.mirror_override = cycle_mirror_override(ov.mirror_override);
            }
        }
        for de in &mut self.dxf_entries {
            if self.selected_part_ids.contains(&de.id) {
                de.part.mirror_override = cycle_mirror_override(de.part.mirror_override);
            }
        }
    }

    fn draw_left_parts_list(
        &mut self,
        ui: &mut egui::Ui,
        left_w: f32,
        step_panels: &mut Vec<LoadedStepPanel>,
        selected_step_idx: &mut usize,
        search_query: &str,
        cfg: &AppConfig,
    ) -> Option<String> {
        let mut status_out: Option<String> = None;
        let ctx = ui.ctx().clone();
        let q = search_query.trim().to_lowercase();

        // Globalne skróty klawiszowe w zakładce Formatki (Ctrl+D, Ctrl+Shift+C/V, Del)
        let mut req_duplicate_id: Option<u64> = None;
        let mut req_copy_settings_id: Option<u64> = None;
        let mut req_paste_settings = false;
        let mut req_delete_id: Option<u64> = None;
        let mut req_replace_file_id: Option<u64> = None;
        let mut req_set_thickness: Option<(u64, f64)> = None;
        let mut req_sticker_preview_id: Option<u64> = None;

        if !ctx.wants_keyboard_input() {
            let (del_p, dup_p, cpy_p, pst_p) = ctx.input(|i| {
                let ctrl = i.modifiers.ctrl || i.modifiers.command;
                let shift = i.modifiers.shift;
                (
                    i.key_pressed(Key::Delete),
                    ctrl && !shift && i.key_pressed(Key::D),
                    ctrl && shift && i.key_pressed(Key::C),
                    ctrl && shift && i.key_pressed(Key::V),
                )
            });
            if del_p {
                req_delete_id = self.selected_part_id;
            }
            if dup_p {
                req_duplicate_id = self.selected_part_id;
            }
            if cpy_p {
                req_copy_settings_id = self.selected_part_id;
            }
            if pst_p && self.settings_clipboard.is_some() {
                req_paste_settings = true;
            }
        }

        // Mapa stanu rozmieszczenia: part_id -> (placed_cnt, Vec<sheet_1based>)
        let mut placement_map: HashMap<u64, (usize, Vec<usize>)> = HashMap::new();
        let mut frozen_ids: HashSet<u64> = HashSet::new();
        if let Some(ref res) = self.result {
            for (si, sh) in res.sheets.iter().enumerate() {
                for inst in &sh.placed {
                    if inst.frozen {
                        frozen_ids.insert(inst.part_id);
                    }
                    let e = placement_map.entry(inst.part_id).or_insert((0, Vec::new()));
                    e.0 += 1;
                    if !e.1.contains(&(si + 1)) {
                        e.1.push(si + 1);
                    }
                }
            }
        }

        struct SortItem {
            is_step: bool,
            idx: usize,
            part_id: u64,
            name: String,
            area_m2_one: f64,
            max_dim: f64,
            qty: usize,
            enabled: bool,
            thickness: f64,
            group_key: String,
        }
        let mut items: Vec<SortItem> = Vec::new();

        for (idx, loaded) in step_panels.iter().enumerate() {
            if !q.is_empty()
                && !loaded.program.name.to_lowercase().contains(&q)
                && !loaded.program.id.to_lowercase().contains(&q)
            {
                continue;
            }
            let pid = STEP_PART_ID_BASE + idx as u64;
            let enabled = !loaded.manual_skip;
            let ov = self.step_overrides.get(&loaded.file_stem);
            let qty = ov.map(|o| o.quantity).unwrap_or(1);
            let mir = ov.and_then(|o| o.mirror_override);
            let thk = ov
                .and_then(|o| o.thickness_override)
                .unwrap_or(loaded.dxf_program.thickness);
            let placed = placement_map.get(&pid).map(|x| x.0).unwrap_or(0);

            match self.parts_filter_mode {
                1 if !enabled => continue,
                2 if !(self.result.is_some() && enabled && placed < qty) => continue,
                3 if mir.is_none() => continue,
                _ => {}
            }
            let l = loaded.dxf_program.length;
            let w = loaded.dxf_program.width;
            let group_key = match self.group_mode {
                NestGroupMode::Thickness => format!("{} mm", format_num(thk)),
                NestGroupMode::Dimensions => format!("{}×{}", format_num(l), format_num(w)),
                NestGroupMode::None => String::new(),
            };
            items.push(SortItem {
                is_step: true,
                idx,
                part_id: pid,
                name: loaded.program.name.clone(),
                area_m2_one: (l * w) * 1e-6,
                max_dim: l.max(w),
                qty,
                enabled,
                thickness: thk,
                group_key,
            });
        }

        for (d_idx, entry) in self.dxf_entries.iter().enumerate() {
            if !q.is_empty() && !entry.part.name.to_lowercase().contains(&q) {
                continue;
            }
            let pid = entry.id;
            let placed = placement_map.get(&pid).map(|x| x.0).unwrap_or(0);
            match self.parts_filter_mode {
                1 if !entry.enabled => continue,
                2 if !(self.result.is_some() && entry.enabled && placed < entry.part.quantity) => {
                    continue
                }
                3 if entry.part.mirror_override.is_none() => continue,
                _ => {}
            }
            let thk = entry.part.thickness;
            let group_key = match self.group_mode {
                NestGroupMode::Thickness => format!("{} mm", format_num(thk)),
                NestGroupMode::Dimensions => format!(
                    "{}×{}",
                    format_num(entry.part.length),
                    format_num(entry.part.width)
                ),
                NestGroupMode::None => String::new(),
            };
            items.push(SortItem {
                is_step: false,
                idx: d_idx,
                part_id: pid,
                name: entry.part.name.clone(),
                area_m2_one: entry.part.area_mm2 * 1e-6,
                max_dim: entry.part.length.max(entry.part.width),
                qty: entry.part.quantity,
                enabled: entry.enabled,
                thickness: thk,
                group_key,
            });
        }

        match self.parts_sort_mode {
            1 => items.sort_by(|a, b| {
                b.area_m2_one
                    .partial_cmp(&a.area_m2_one)
                    .unwrap_or(std::cmp::Ordering::Equal)
            }),
            2 => items.sort_by(|a, b| {
                b.max_dim
                    .partial_cmp(&a.max_dim)
                    .unwrap_or(std::cmp::Ordering::Equal)
            }),
            3 => items.sort_by(|a, b| b.qty.cmp(&a.qty).then_with(|| a.name.cmp(&b.name))),
            _ => items.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase())),
        }

        // Podział na uporządkowane grupy
        let mut group_order: Vec<(String, f64, Vec<usize>)> = Vec::new();
        if self.group_mode == NestGroupMode::None {
            if !items.is_empty() {
                group_order.push((String::new(), 0.0, (0..items.len()).collect()));
            }
        } else {
            let mut key_to_pos: HashMap<String, usize> = HashMap::new();
            for (i, it) in items.iter().enumerate() {
                if let Some(&pos) = key_to_pos.get(&it.group_key) {
                    group_order[pos].2.push(i);
                } else {
                    let pos = group_order.len();
                    key_to_pos.insert(it.group_key.clone(), pos);
                    group_order.push((it.group_key.clone(), it.thickness, vec![i]));
                }
            }
            if self.group_mode == NestGroupMode::Thickness {
                group_order.sort_by(|a, b| {
                    a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal)
                });
            }
        }

        let mut pending_select_part: Option<u64> = None;
        let mut toggle_freeze_part: Option<(u64, bool)> = None;
        let mut toggle_group_eye: Option<String> = None;
        let mut toggle_group_collapse: Option<String> = None;

        let scroll_out = ScrollArea::vertical()
            .id_salt("nesting_left_parts_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let row_outer_w = ui.available_width().min(left_w);
                ui.set_max_width(row_outer_w);
                ui.spacing_mut().item_spacing = Vec2::ZERO;

                if step_panels.is_empty() && self.dxf_entries.is_empty() {
                    let empty_r = Rect::from_min_size(
                        ui.cursor().min,
                        Vec2::new(row_outer_w, ui.available_height().max(140.0)),
                    );
                    ui.allocate_exact_size(empty_r.size(), Sense::hover());
                    ui_kit::draw_subtle_empty_hint(
                        ui,
                        empty_r,
                        "Użyj + STEP / + DXF powyżej",
                        "lub upuść pliki .STEP / .DXF tutaj",
                    );
                    return None::<(String, usize, usize, f64, usize, bool)>;
                }

                let clip_top = ui.clip_rect().top();
                let mut sticky_info: Option<(String, usize, usize, f64, usize, bool)> = None;

                for (grp_key, _grp_thk, grp_indices) in &group_order {
                    let has_header = !grp_key.is_empty();
                    let collapsed = has_header && self.collapsed_mat_groups.contains(grp_key);

                    let grp_cnt = grp_indices.len();
                    let grp_pcs: usize = grp_indices.iter().map(|&i| items[i].qty).sum();
                    let grp_area: f64 = grp_indices
                        .iter()
                        .map(|&i| items[i].area_m2_one * items[i].qty as f64)
                        .sum();
                    let grp_on: usize = grp_indices.iter().filter(|&&i| items[i].enabled).count();

                    let mut hdr_top = 0.0_f32;
                    if has_header {
                        let (gr, clicked_hdr, clicked_eye) = draw_group_header_row(
                            ui,
                            grp_key,
                            row_outer_w,
                            grp_cnt,
                            grp_pcs,
                            grp_area,
                            grp_on,
                            collapsed,
                        );
                        hdr_top = gr.top();
                        if clicked_eye {
                            toggle_group_eye = Some(grp_key.clone());
                        } else if clicked_hdr {
                            toggle_group_collapse = Some(grp_key.clone());
                        }
                    }

                    let body_start_y = ui.cursor().min.y;
                    if !collapsed {
                        for &item_pos in grp_indices {
                            let item = &items[item_pos];
                            let part_id = item.part_id;
                            let placement_info = self.result.as_ref().map(|_| {
                                placement_map
                                    .get(&part_id)
                                    .cloned()
                                    .unwrap_or((0, Vec::new()))
                            });

                            if item.is_step {
                                let loaded = &mut step_panels[item.idx];
                                let enabled = !loaded.manual_skip;
                                let ov = self
                                    .step_overrides
                                    .entry(loaded.file_stem.clone())
                                    .or_default();
                                let cur_grain = ov
                                    .grain_override
                                    .unwrap_or(GrainDirection::None);
                                let cur_thk = ov
                                    .thickness_override
                                    .unwrap_or(loaded.dxf_program.thickness);
                                let rot_allowed = ov
                                    .rotation_override
                                    .unwrap_or(cur_grain == GrainDirection::None);
                                let mir_allowed = ov.mirror_override.unwrap_or(false);
                                let is_frozen =
                                    ov.frozen_flag || frozen_ids.contains(&part_id);
                                let effective_placement = if ov.status_reset {
                                    None
                                } else {
                                    placement_info.as_ref()
                                };

                                let thumb_pts: Vec<[f64; 2]> =
                                    if loaded.dxf_program.outline.len() >= 3 {
                                        loaded
                                            .dxf_program
                                            .outline
                                            .iter()
                                            .map(|v| [v.x, v.y])
                                            .collect()
                                    } else {
                                        vec![
                                            [0.0, 0.0],
                                            [loaded.dxf_program.length, 0.0],
                                            [loaded.dxf_program.length, loaded.dxf_program.width],
                                            [0.0, loaded.dxf_program.width],
                                        ]
                                    };

                                let mut actions = TileActions::default();
                                draw_nest_part_row_modern(
                                    ui,
                                    ("step_nest_row", item.idx),
                                    part_id,
                                    row_outer_w,
                                    enabled,
                                    &loaded.program.name,
                                    "STEP",
                                    false,
                                    loaded.dxf_program.length,
                                    loaded.dxf_program.width,
                                    cur_thk,
                                    item.area_m2_one,
                                    &thumb_pts,
                                    &[],
                                    &mut ov.quantity,
                                    cur_grain,
                                    rot_allowed,
                                    mir_allowed,
                                    is_frozen,
                                    effective_placement,
                                    &mut actions,
                                );

                                if actions.cycle_grain {
                                    let next_g = cycle_grain(cur_grain);
                                    ov.grain_override = Some(next_g);
                                    if let Some(snap) = self.last_parts_snapshot.get_mut(&part_id) {
                                        snap.grain = next_g;
                                        let mut arrow_opts = cfg.to_dxf_options();
                                        arrow_opts.hide_grain_arrow = false;
                                        sync_scene_grain_arrow(&mut snap.scene, next_g, &arrow_opts);
                                    }
                                }
                                if actions.toggle_rot {
                                    ov.rotation_override = Some(!rot_allowed);
                                }
                                if actions.toggle_mirror {
                                    ov.mirror_override = Some(!mir_allowed);
                                }
                                if actions.toggle_freeze {
                                    let next_f = !is_frozen;
                                    ov.frozen_flag = next_f;
                                    toggle_freeze_part = Some((part_id, next_f));
                                }
                                if let Some(pos) = actions.open_ppm {
                                    self.selected_part_id = Some(part_id);
                                    self.ctx_menu_left_part = Some((part_id, pos));
                                }
                                if actions.clicked_tile {
                                    let ctrl = ctx.input(|i| i.modifiers.ctrl || i.modifiers.command);
                                    self.selected_part_id = Some(part_id);
                                    *selected_step_idx = item.idx;
                                    if ctrl {
                                        if !self.selected_part_ids.remove(&part_id) {
                                            self.selected_part_ids.insert(part_id);
                                        }
                                        pending_select_part = Some(part_id);
                                    } else {
                                        loaded.manual_skip = !loaded.manual_skip;
                                        pending_select_part = Some(part_id);
                                    }
                                }
                            } else if let Some(entry) = self.dxf_entries.get_mut(item.idx) {
                                let cur_grain = entry.part.grain;
                                let rot_allowed = entry
                                    .rotation_override
                                    .unwrap_or(cur_grain == GrainDirection::None);
                                let mir_allowed = entry.part.mirror_override.unwrap_or(false);
                                let is_frozen =
                                    entry.frozen_flag || frozen_ids.contains(&part_id);
                                let effective_placement = if entry.status_reset {
                                    None
                                } else {
                                    placement_info.as_ref()
                                };

                                let mut actions = TileActions::default();
                                draw_nest_part_row_modern(
                                    ui,
                                    ("dxf_nest_row", part_id),
                                    part_id,
                                    row_outer_w,
                                    entry.enabled,
                                    &entry.part.name,
                                    if entry.is_manual_rect { "PROST." } else { "DXF" },
                                    !entry.is_manual_rect,
                                    entry.part.length,
                                    entry.part.width,
                                    entry.part.thickness,
                                    item.area_m2_one,
                                    &entry.part.outer_contour,
                                    &entry.part.inner_holes,
                                    &mut entry.part.quantity,
                                    cur_grain,
                                    rot_allowed,
                                    mir_allowed,
                                    is_frozen,
                                    effective_placement,
                                    &mut actions,
                                );

                                if actions.cycle_grain {
                                    let next_g = cycle_grain(cur_grain);
                                    entry.part.grain = next_g;
                                    let mut arrow_opts = cfg.to_dxf_options();
                                    arrow_opts.hide_grain_arrow = false;
                                    sync_scene_grain_arrow(&mut entry.part.scene, next_g, &arrow_opts);
                                    if let Some(snap) = self.last_parts_snapshot.get_mut(&part_id) {
                                        snap.grain = next_g;
                                        sync_scene_grain_arrow(&mut snap.scene, next_g, &arrow_opts);
                                    }
                                }
                                if actions.toggle_rot {
                                    entry.rotation_override = Some(!rot_allowed);
                                }
                                if actions.toggle_mirror {
                                    entry.part.mirror_override = Some(!mir_allowed);
                                }
                                if actions.toggle_freeze {
                                    let next_f = !is_frozen;
                                    entry.frozen_flag = next_f;
                                    toggle_freeze_part = Some((part_id, next_f));
                                }
                                if let Some(pos) = actions.open_ppm {
                                    self.selected_part_id = Some(part_id);
                                    self.ctx_menu_left_part = Some((part_id, pos));
                                }
                                if actions.clicked_tile {
                                    let ctrl = ctx.input(|i| i.modifiers.ctrl || i.modifiers.command);
                                    self.selected_part_id = Some(part_id);
                                    if ctrl {
                                        if !self.selected_part_ids.remove(&part_id) {
                                            self.selected_part_ids.insert(part_id);
                                        }
                                        pending_select_part = Some(part_id);
                                    } else {
                                        entry.enabled = !entry.enabled;
                                        pending_select_part = Some(part_id);
                                    }
                                }
                            }
                        }
                    }

                    let body_end_y = ui.cursor().min.y;
                    if has_header && !collapsed && hdr_top < clip_top && body_end_y > clip_top + 26.0
                    {
                        sticky_info =
                            Some((grp_key.clone(), grp_cnt, grp_pcs, grp_area, grp_on, collapsed));
                    }
                    let _ = body_start_y;
                }

                sticky_info
            });

        // Przyklejony nagłówek aktywnej grupy (sticky header na wierzchu ScrollArea)
        if let Some((sk, scnt, spcs, sarea, son, scoll)) = scroll_out.inner {
            let sr = Rect::from_min_size(
                scroll_out.inner_rect.left_top(),
                Vec2::new(scroll_out.inner_rect.width(), 26.0),
            );
            let (clicked_hdr, clicked_eye) = paint_sticky_group_header(
                ui,
                sr,
                &sk,
                scnt,
                spcs,
                sarea,
                son,
                scoll,
            );
            if clicked_eye {
                toggle_group_eye = Some(sk);
            } else if clicked_hdr {
                toggle_group_collapse = Some(sk);
            }
        }

        if let Some(gk) = toggle_group_collapse {
            if !self.collapsed_mat_groups.remove(&gk) {
                self.collapsed_mat_groups.insert(gk);
            }
        }

        if let Some(gk) = toggle_group_eye {
            let all_on = items
                .iter()
                .filter(|it| it.group_key == gk)
                .all(|it| it.enabled);
            let target_en = !all_on;
            for it in &items {
                if it.group_key == gk {
                    if it.is_step {
                        if let Some(sp) = step_panels.get_mut(it.idx) {
                            sp.manual_skip = !target_en;
                        }
                    } else if let Some(de) = self.dxf_entries.get_mut(it.idx) {
                        de.enabled = target_en;
                    }
                }
            }
        }

        if let Some((pid, freeze_val)) = toggle_freeze_part {
            if let Some(ref mut res) = self.result {
                for sh in &mut res.sheets {
                    for inst in &mut sh.placed {
                        if inst.part_id == pid {
                            inst.frozen = freeze_val;
                        }
                    }
                }
            }
        }

        if let Some(pid) = pending_select_part {
            self.select_part_and_jump_to_sheet(pid);
        }

        // Menu kontekstowe PPM / ⋯ (szerokość 236 px, z kaskadowym podmenu `Zmień grubość ▸`)
        if let Some((pid, pos)) = self.ctx_menu_left_part {
            let mut open_pos = Some(pos);
            let is_dxf = pid >= DXF_PART_ID_BASE;
            let cur_thk = if is_dxf {
                self.dxf_entries
                    .iter()
                    .find(|x| x.id == pid)
                    .map(|e| e.part.thickness)
                    .unwrap_or(18.0)
            } else {
                step_panels
                    .get((pid - STEP_PART_ID_BASE) as usize)
                    .map(|sp| {
                        self.step_overrides
                            .get(&sp.file_stem)
                            .and_then(|o| o.thickness_override)
                            .unwrap_or(sp.dxf_program.thickness)
                    })
                    .unwrap_or(18.0)
            };
            let thk_right = format!("{} mm", format_num(cur_thk));
            let has_clip = self.settings_clipboard.is_some();

            ui_kit::show_context_menu_with_width(&ctx, "nest_left_part_ppm", &mut open_pos, 272.0, |m| {
                if m.item_with_hint(
                    Some(Icon::Duplicate),
                    "Duplikuj",
                    "Ctrl+D",
                    true,
                    "Kopia formatki zaraz pod oryginałem (ten sam plik, własne ustawienia)",
                ) {
                    req_duplicate_id = Some(pid);
                }

                m.submenu_item(
                    "thk_sub",
                    Some(Icon::Thickness),
                    "Zmień grubość",
                    &thk_right,
                    "Przenosi formatkę do innej grupy grubości",
                    178.0,
                    |sub| {
                        sub.header_label("GRUBOŚĆ FORMATKI");
                        for &t in &[12.0_f64, 16.0, 18.0, 19.0, 25.0, 28.0, 36.0, 38.0] {
                            let is_cur = (t - cur_thk).abs() < 0.05;
                            let lbl = format!("{} mm", format_num(t));
                            let ht = format!(
                                "Ustaw grubość {} mm: formatka przejdzie do grupy {} mm",
                                format_num(t),
                                format_num(t)
                            );
                            if sub.item_with_hint(
                                if is_cur { Some(Icon::Check) } else { None },
                                &lbl,
                                "",
                                true,
                                &ht,
                            ) {
                                req_set_thickness = Some((pid, t));
                            }
                        }
                        sub.separator();
                        // Pole inline `Inna [___] Enter`
                        let row_w = sub.ui.available_width().max(168.0);
                        sub.ui.allocate_ui_with_layout(
                            Vec2::new(row_w, 26.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.add_space(10.0);
                                ui.label(RichText::new("Inna").size(FS_MD).color(TX));
                                ui.add_space(6.0);
                                let te = ui.add_sized(
                                    [58.0, 20.0],
                                    egui::TextEdit::singleline(&mut self.custom_thk_buf)
                                        .font(FontId::monospace(FS_SM))
                                        .hint_text("mm"),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.add_space(8.0);
                                        ui.label(
                                            RichText::new("Enter")
                                                .monospace()
                                                .size(FS_XS)
                                                .color(TX_3),
                                        );
                                    },
                                );
                                if te.has_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                                    let parsed = self
                                        .custom_thk_buf
                                        .trim()
                                        .replace(',', ".")
                                        .parse::<f64>();
                                    if let Ok(v) = parsed {
                                        if (3.0..=80.0).contains(&v) {
                                            req_set_thickness = Some((pid, v));
                                            self.custom_thk_buf.clear();
                                            sub.clicked_any = true;
                                        }
                                    }
                                }
                            },
                        );
                    },
                );

                m.separator();
                if m.item_with_hint(
                    Some(Icon::Eye),
                    "Podgląd grafiki naklejki (DrwP)…",
                    "",
                    true,
                    "Wyświetla podgląd obrazka DrwP*.jpg z paskami obrzeży i wyliczonym kodem (2K2D / 1K1D1S / 0D0K)",
                ) {
                    req_sticker_preview_id = Some(pid);
                }
                if m.item_with_hint(
                    Some(Icon::File),
                    "Podmień plik…",
                    "",
                    true,
                    "Wczytaj inny STEP/DXF, zachowując ustawienia",
                ) {
                    req_replace_file_id = Some(pid);
                }
                if m.item_with_hint(
                    Some(Icon::CopySettings),
                    "Kopiuj ustawienia",
                    "Ctrl+Shift+C",
                    true,
                    "Słój, obrót, lustro, zamrożenie, grubość",
                ) {
                    req_copy_settings_id = Some(pid);
                }
                if m.item_with_hint(
                    Some(Icon::CopySettings),
                    "Wklej ustawienia na zaznaczone",
                    "Ctrl+Shift+V",
                    has_clip,
                    "Zastosuj skopiowane ustawienia do zaznaczonych lub włączonych formatek",
                ) {
                    req_paste_settings = true;
                }
                m.separator();
                if m.danger_item_with_hint(
                    Some(Icon::Trash),
                    "Usuń z listy",
                    "Del",
                    true,
                    "Usuwa wpis z listy (plik na dysku zostaje)",
                ) {
                    req_delete_id = Some(pid);
                }
            });
            if open_pos.is_none() {
                self.ctx_menu_left_part = None;
            }
        }

        // Wykonanie akcji z menu PPM / skrótów klawiszowych
        if let Some(pid) = req_sticker_preview_id {
            self.open_sticker_preview_for_part(&ctx, pid, step_panels, cfg);
        }
        if let Some((pid, new_thk)) = req_set_thickness {
            if pid >= DXF_PART_ID_BASE {
                if let Some(e) = self.dxf_entries.iter_mut().find(|x| x.id == pid) {
                    e.part.thickness = new_thk;
                    e.part.material_group = format!("{}mm · DXF", format_num(new_thk));
                    e.status_reset = true;
                }
            } else if let Some(sp) = step_panels.get((pid - STEP_PART_ID_BASE) as usize) {
                let ov = self.step_overrides.entry(sp.file_stem.clone()).or_default();
                ov.thickness_override = Some(new_thk);
                ov.status_reset = true;
            }
            let msg = format!("Zmieniono grubość formatki na {} mm", format_num(new_thk));
            ui_kit::push_toast(&ctx, ToastKind::Info, msg.clone());
            status_out = Some(msg);
        }

        if let Some(pid) = req_duplicate_id {
            if pid >= DXF_PART_ID_BASE {
                if let Some(pos) = self.dxf_entries.iter().position(|x| x.id == pid) {
                    let orig = self.dxf_entries[pos].clone();
                    let new_id = self.next_dxf_id;
                    self.next_dxf_id += 1;
                    let mut cloned = orig;
                    cloned.id = new_id;
                    cloned.part.part_id = new_id;
                    cloned.part.name = format!("{}_kopia", cloned.part.name);
                    cloned.status_reset = true;
                    let nm = cloned.part.name.clone();
                    self.dxf_entries.insert(pos + 1, cloned);
                    self.selected_part_id = Some(new_id);
                    let msg = format!("Zduplikowano formatkę: {nm}");
                    ui_kit::push_toast(&ctx, ToastKind::Info, msg.clone());
                    status_out = Some(msg);
                }
            } else {
                let idx = (pid - STEP_PART_ID_BASE) as usize;
                if let Some(orig) = step_panels.get(idx).cloned() {
                    let orig_ov = self.step_overrides.get(&orig.file_stem).cloned().unwrap_or_default();
                    let mut cloned = orig;
                    let mut suffix = 1usize;
                    let base_stem = cloned.file_stem.clone();
                    loop {
                        let cand = if suffix == 1 {
                            format!("{base_stem}_kopia")
                        } else {
                            format!("{base_stem}_kopia_{suffix}")
                        };
                        if !step_panels.iter().any(|p| p.file_stem == cand) {
                            cloned.file_stem = cand;
                            break;
                        }
                        suffix += 1;
                    }
                    cloned.program.name = format!("{}_kopia", cloned.program.name);
                    let nm = cloned.program.name.clone();
                    let mut new_ov = orig_ov;
                    new_ov.status_reset = true;
                    self.step_overrides.insert(cloned.file_stem.clone(), new_ov);
                    step_panels.insert(idx + 1, cloned);
                    let msg = format!("Zduplikowano formatkę: {nm}");
                    ui_kit::push_toast(&ctx, ToastKind::Info, msg.clone());
                    status_out = Some(msg);
                }
            }
        }

        if let Some(pid) = req_copy_settings_id {
            let copied = if pid >= DXF_PART_ID_BASE {
                self.dxf_entries.iter().find(|e| e.id == pid).map(|e| PartSettingsClipboard {
                    grain: e.part.grain,
                    rotation_override: e.rotation_override,
                    mirror_override: e.part.mirror_override,
                    frozen_flag: e.frozen_flag,
                    thickness: e.part.thickness,
                })
            } else {
                step_panels.get((pid - STEP_PART_ID_BASE) as usize).map(|sp| {
                    let ov = self.step_overrides.get(&sp.file_stem);
                    PartSettingsClipboard {
                        grain: ov.and_then(|o| o.grain_override).unwrap_or(sp.dxf_program.grain),
                        rotation_override: ov.and_then(|o| o.rotation_override),
                        mirror_override: ov.and_then(|o| o.mirror_override),
                        frozen_flag: ov.is_some_and(|o| o.frozen_flag),
                        thickness: ov
                            .and_then(|o| o.thickness_override)
                            .unwrap_or(sp.dxf_program.thickness),
                    }
                })
            };
            if let Some(clip) = copied {
                self.settings_clipboard = Some(clip);
                let msg = "Skopiowano ustawienia formatki (słój, obrót, lustro, zamrożenie, grubość)".to_string();
                ui_kit::push_toast(&ctx, ToastKind::Info, msg.clone());
                status_out = Some(msg);
            }
        }

        if req_paste_settings {
            if let Some(clip) = self.settings_clipboard.clone() {
                let mut arrow_opts = cfg.to_dxf_options();
                arrow_opts.hide_grain_arrow = false;
                let mut synced_ids: Vec<u64> = Vec::new();
                let use_sel = !self.selected_part_ids.is_empty();
                let mut applied = 0usize;
                for (idx, sp) in step_panels.iter().enumerate() {
                    let pid = STEP_PART_ID_BASE + idx as u64;
                    let matches = if use_sel {
                        self.selected_part_ids.contains(&pid)
                    } else {
                        !sp.manual_skip
                    };
                    if matches {
                        let ov = self.step_overrides.entry(sp.file_stem.clone()).or_default();
                        ov.grain_override = Some(clip.grain);
                        ov.rotation_override = clip.rotation_override;
                        ov.mirror_override = clip.mirror_override;
                        ov.frozen_flag = clip.frozen_flag;
                        ov.thickness_override = Some(clip.thickness);
                        synced_ids.push(pid);
                        applied += 1;
                    }
                }
                for de in &mut self.dxf_entries {
                    let matches = if use_sel {
                        self.selected_part_ids.contains(&de.id)
                    } else {
                        de.enabled
                    };
                    if matches {
                        de.part.grain = clip.grain;
                        sync_scene_grain_arrow(&mut de.part.scene, clip.grain, &arrow_opts);
                        de.rotation_override = clip.rotation_override;
                        de.part.mirror_override = clip.mirror_override;
                        de.frozen_flag = clip.frozen_flag;
                        de.part.thickness = clip.thickness;
                        de.part.material_group = format!("{}mm · DXF", format_num(clip.thickness));
                        synced_ids.push(de.id);
                        applied += 1;
                    }
                }
                for pid in synced_ids {
                    self.sync_snapshot_grain_arrow(pid, clip.grain, cfg);
                }
                let msg = format!("Wklejono ustawienia do {applied} formatek");
                ui_kit::push_toast(&ctx, ToastKind::Success, msg.clone());
                status_out = Some(msg);
            }
        }

        if let Some(pid) = req_replace_file_id {
            if pid >= DXF_PART_ID_BASE {
                let mut dlg = rfd::FileDialog::new()
                    .set_title("Wybierz nowy plik DXF do podmiany")
                    .add_filter("Rysunki CAD 2D (*.dxf)", &["dxf", "DXF"]);
                if let Some(dir) = existing_dir(&cfg.default_open_dir) {
                    dlg = dlg.set_directory(dir);
                }
                if let Some(path) = dlg.pick_file() {
                    if let Some(entry) = self.dxf_entries.iter_mut().find(|e| e.id == pid) {
                        let keep_qty = entry.part.quantity;
                        let keep_grain = entry.part.grain;
                        let keep_mir = entry.part.mirror_override;
                        let keep_thk = entry.part.thickness;
                        match NestInputPart::from_dxf_path(pid, &path, keep_qty, Some(keep_grain)) {
                            Ok(mut new_part) => {
                                new_part.mirror_override = keep_mir;
                                new_part.thickness = keep_thk;
                                entry.source_path = path;
                                entry.part = new_part;
                                entry.status_reset = true;
                                let msg = format!("Podmieniono plik DXF: {}", entry.part.name);
                                ui_kit::push_toast(&ctx, ToastKind::Success, msg.clone());
                                status_out = Some(msg);
                            }
                            Err(err) => {
                                status_out = Some(format!("Błąd podmiany DXF: {err}"));
                            }
                        }
                    }
                }
            } else {
                let idx = (pid - STEP_PART_ID_BASE) as usize;
                let mut dlg = rfd::FileDialog::new()
                    .set_title("Wybierz nowy plik STEP do podmiany")
                    .add_filter("STEP 3D CAD (*.step, *.stp)", &["step", "stp", "STEP", "STP"]);
                if let Some(dir) = existing_dir(&cfg.default_open_dir) {
                    dlg = dlg.set_directory(dir);
                }
                if let Some(path) = dlg.pick_file() {
                    let opts = cfg.to_convert_options();
                    match nanxing_core::load_step_panel(&path, &opts) {
                        Ok(mut new_panel) => {
                            if let Some(slot) = step_panels.get_mut(idx) {
                                let old_stem = slot.file_stem.clone();
                                let old_skip = slot.manual_skip;
                                new_panel.manual_skip = old_skip;
                                if let Some(mut ov) = self.step_overrides.remove(&old_stem) {
                                    ov.status_reset = true;
                                    self.step_overrides.insert(new_panel.file_stem.clone(), ov);
                                }
                                let nm = new_panel.program.name.clone();
                                *slot = new_panel;
                                let msg = format!("Podmieniono plik STEP: {nm}");
                                ui_kit::push_toast(&ctx, ToastKind::Success, msg.clone());
                                status_out = Some(msg);
                            }
                        }
                        Err(err) => {
                            status_out = Some(format!("Błąd podmiany STEP: {err}"));
                        }
                    }
                }
            }
        }

        if let Some(did) = req_delete_id {
            if did >= DXF_PART_ID_BASE {
                if let Some(pos) = self.dxf_entries.iter().position(|e| e.id == did) {
                    self.record_undo("usunięcie formatki DXF");
                    let removed = self.dxf_entries.remove(pos);
                    if self.selected_part_id == Some(did) {
                        self.selected_part_id = None;
                    }
                    self.selected_part_ids.remove(&did);
                    let msg = format!("Usunięto z listy: {}", removed.part.name);
                    ui_kit::push_toast_with_undo(&ctx, ToastKind::Info, msg.clone());
                    status_out = Some(msg);
                }
            } else {
                let idx = (did - STEP_PART_ID_BASE) as usize;
                if idx < step_panels.len() {
                    let removed = step_panels.remove(idx);
                    self.step_overrides.remove(&removed.file_stem);
                    if *selected_step_idx >= step_panels.len() && !step_panels.is_empty() {
                        *selected_step_idx = step_panels.len() - 1;
                    }
                    if self.selected_part_id == Some(did) {
                        self.selected_part_id = None;
                    }
                    self.selected_part_ids.remove(&did);
                    let msg = format!("Usunięto z listy: {}", removed.program.name);
                    ui_kit::push_toast(&ctx, ToastKind::Info, msg.clone());
                    status_out = Some(msg);
                }
            }
        }

        status_out
    }

    fn draw_left_sheets_list(
        &mut self,
        ui: &mut egui::Ui,
        left_w: f32,
        cfg: &AppConfig,
        search_query: &str,
    ) -> Option<String> {
        let mut status_out: Option<String> = None;
        let ctx = ui.ctx().clone();
        let q = search_query.trim().to_lowercase();

        ScrollArea::vertical()
            .id_salt("nesting_left_sheets_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let row_outer_w = ui.available_width().min(left_w);
                ui.set_max_width(row_outer_w);
                ui.spacing_mut().item_spacing = Vec2::ZERO;

                let Some(ref res) = self.result else {
                    let empty_r = Rect::from_min_size(
                        ui.cursor().min,
                        Vec2::new(row_outer_w, ui.available_height().max(140.0)),
                    );
                    ui.allocate_exact_size(empty_r.size(), Sense::hover());
                    ui_kit::draw_subtle_empty_hint(
                        ui,
                        empty_r,
                        "Brak wyliczonych płyt",
                        "Kliknij Uruchom nesting na dolnym pasku",
                    );
                    return;
                };

                if self.is_running {
                    Frame::NONE
                        .fill(WARN_BG)
                        .stroke(Stroke::new(1.0_f32, WARN_BORDER))
                        .inner_margin(Margin::symmetric(10, 6))
                        .show(ui, |ui| {
                            ui.set_width((row_outer_w - 20.0_f32).max(100.0_f32));
                            ui.horizontal(|ui| {
                                icon_widget(ui, Icon::Refresh, 12.0, WARN);
                                ui.label(
                                    RichText::new(&res.phase_label)
                                        .monospace()
                                        .size(FS_SM)
                                        .color(WARN),
                                );
                            });
                        });
                }

                let mut clicked_sheet: Option<usize> = None;
                let inner_w = (row_outer_w - 22.0_f32).max(160.0_f32);

                for (s_i, sheet) in res.sheets.iter().enumerate() {
                    if !q.is_empty()
                        && !sheet.material_group.to_lowercase().contains(&q)
                        && !format!("płyta {}", s_i + 1).contains(&q)
                    {
                        continue;
                    }

                    let is_active = !self.show_unplaced_tab && self.active_sheet_idx == s_i;
                    let sh_id = egui::Id::new(("nest_sheet_row", s_i));
                    let prev_hov = ctx
                        .data_mut(|d| d.get_temp::<bool>(sh_id.with("hov")).unwrap_or(false));
                    let hov_t = ctx.animate_bool_with_time(sh_id.with("hova"), prev_hov, 0.10);
                    let bg = if is_active {
                        lerp_color(BG_SEL, Color32::from_rgb(24, 54, 68), hov_t)
                    } else {
                        lerp_color(BG_1, Color32::from_rgb(30, 36, 42), hov_t)
                    };
                    let util_col = if sheet.utilization_pct >= 75.0 {
                        OK
                    } else if sheet.utilization_pct >= 50.0 {
                        ACC_2
                    } else {
                        WARN
                    };
                    let mut open_sheet_ppm: Option<Pos2> = None;

                    let resp = Frame::NONE
                        .fill(bg)
                        .inner_margin(Margin::symmetric(11, 8))
                        .show(ui, |ui| {
                            ui.set_width(inner_w);
                            ui.spacing_mut().item_spacing.y = 4.0_f32;

                            ui.horizontal(|ui| {
                                let sheet_hdr = if let Some(ref st_name) = sheet.stock_sheet_name {
                                    format!("Płyta {} · [{st_name}]", s_i + 1)
                                } else {
                                    format!("Płyta {}", s_i + 1)
                                };
                                ui.label(
                                    RichText::new(sheet_hdr)
                                        .monospace()
                                        .size(FS_MD)
                                        .strong()
                                        .color(if is_active { Color32::WHITE } else { TX }),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let m_resp = icon_btn(
                                            ui,
                                            &format!("sh_card_more_{s_i}"),
                                            Icon::More,
                                            19.0,
                                            false,
                                            true,
                                            Some("Akcje dla tej płyty (PPM)"),
                                        );
                                        if m_resp.clicked() {
                                            open_sheet_ppm = Some(m_resp.rect.left_bottom());
                                        }
                                        ui.label(
                                            RichText::new(format!("{:.1}%", sheet.utilization_pct))
                                                .monospace()
                                                .size(FS_MD)
                                                .strong()
                                                .color(util_col),
                                        );
                                    },
                                );
                            });

                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(format!(
                                            "{} · {}×{}",
                                            sheet.material_group,
                                            format_num(sheet.sheet_length),
                                            format_num(sheet.sheet_width)
                                        ))
                                        .monospace()
                                        .size(FS_XS)
                                        .color(TX_2),
                                    )
                                    .truncate(),
                                );
                                let rem_suffix = sheet
                                    .remnants
                                    .iter()
                                    .find(|r| !r.hidden)
                                    .map(|r| format!(" · {} ({}×{})", r.code, format_num(r.bbox_w), format_num(r.bbox_h)))
                                    .unwrap_or_default();
                                ui.label(
                                    RichText::new(format!(
                                        "{} szt. · odpad {:.2} m²{rem_suffix}",
                                        sheet.placed.len(),
                                        sheet.waste_m2
                                    ))
                                    .monospace()
                                    .size(FS_XS)
                                    .color(TX_3),
                                );
                            });

                            let (bar_rect, _) = ui.allocate_exact_size(
                                Vec2::new(inner_w, 4.0_f32),
                                Sense::hover(),
                            );
                            ui.painter().rect_filled(bar_rect, 0.0_f32, BG_0);
                            let fill_w = bar_rect.width()
                                * (sheet.utilization_pct as f32 / 100.0).clamp(0.0, 1.0);
                            ui.painter().rect_filled(
                                Rect::from_min_size(
                                    bar_rect.left_top(),
                                    Vec2::new(fill_w, bar_rect.height()),
                                ),
                                0.0_f32,
                                util_col,
                            );
                        })
                        .response;

                    let r = resp.rect;
                    let is_sh_hov = ui.rect_contains_pointer(r);
                    ctx.data_mut(|d| d.insert_temp(sh_id.with("hov"), is_sh_hov));
                    if is_active {
                        ui.painter().line_segment(
                            [r.left_top(), r.left_bottom()],
                            Stroke::new(2.5_f32, ACC_2),
                        );
                    }
                    ui.painter()
                        .line_segment([r.left_bottom(), r.right_bottom()], Stroke::new(1.0_f32, LINE));

                    let inter = resp
                        .interact(Sense::click())
                        .on_hover_cursor(egui::CursorIcon::PointingHand);
                    if inter.hovered() {
                        ui_kit::set_hint(&ctx, "Klik: otwórz płytę · PPM: przelicz, eksportuj lub odmróź");
                    }
                    if inter.clicked() && open_sheet_ppm.is_none() {
                        clicked_sheet = Some(s_i);
                    }
                    if inter.secondary_clicked() {
                        open_sheet_ppm = inter.interact_pointer_pos();
                    }
                    if let Some(pos) = open_sheet_ppm {
                        self.ctx_menu_left_sheet = Some((s_i, pos));
                    }
                }

                if let Some(idx) = clicked_sheet {
                    self.active_sheet_idx = idx;
                    self.show_unplaced_tab = false;
                }
            });

        // Wąskie menu kontekstowe PPM karty płyty
        if let Some((s_idx, pos)) = self.ctx_menu_left_sheet {
            let mut open_pos = Some(pos);
            let mut do_repack = false;
            let mut do_export_one = false;
            let mut do_unfreeze = false;
            let mut do_save_rem = false;

            let (has_frozen, has_unsaved_rem) = self
                .result
                .as_ref()
                .and_then(|r| r.sheets.get(s_idx))
                .map(|s| {
                    (
                        s.placed.iter().any(|p| p.frozen),
                        s.remnants.iter().any(|rem| !rem.hidden && !rem.saved_to_stock),
                    )
                })
                .unwrap_or((false, false));

            show_context_menu(&ctx, "nest_left_sheet_ppm", &mut open_pos, |m| {
                if m.item(Some(Icon::Refresh), "Przelicz tę płytę", "", !self.is_running) {
                    do_repack = true;
                }
                if m.item(Some(Icon::Export), "Eksportuj tę płytę DXF…", "", !self.is_running) {
                    do_export_one = true;
                }
                if m.item(Some(Icon::Unfreeze), "Odmróź wszystko na płycie", "", has_frozen) {
                    do_unfreeze = true;
                }
                if has_unsaved_rem {
                    m.separator();
                    if m.item(Some(Icon::Remnant), "Dodaj resztkę do Arkuszy", "", true) {
                        do_save_rem = true;
                    }
                }
            });

            if do_repack {
                self.active_sheet_idx = s_idx;
                self.show_unplaced_tab = false;
                match self.start_single_sheet_repack(&ctx, cfg, Some(s_idx)) {
                    Ok(msg) => status_out = Some(msg),
                    Err(err) => status_out = Some(err),
                }
            } else if do_export_one {
                let def_dir = if !cfg.default_save_dir.trim().is_empty() {
                    &cfg.default_save_dir
                } else {
                    &cfg.default_open_dir
                };
                match self.export_single_sheet_dialog(s_idx, def_dir, cfg) {
                    Ok(msg) => {
                        ui_kit::push_toast(&ctx, ToastKind::Success, msg.clone());
                        status_out = Some(msg);
                    }
                    Err(err) if !err.is_empty() => status_out = Some(err),
                    _ => {}
                }
            } else if do_unfreeze {
                let cnt = self.unfreeze_sheet(s_idx);
                status_out = Some(format!("Odmrożono {cnt} formatek na płycie {}", s_idx + 1));
            } else if do_save_rem {
                if let Some(rem) = self
                    .result
                    .as_ref()
                    .and_then(|r| r.sheets.get(s_idx))
                    .and_then(|s| s.remnants.iter().find(|r| !r.hidden && !r.saved_to_stock))
                    .cloned()
                {
                    let id = self.next_stock_id;
                    self.next_stock_id += 1;
                    self.stock_sheets.push(StockSheetEntry::from_contour(
                        id,
                        rem.code.clone(),
                        &rem.contour,
                        false,
                    ));
                    self.persist_stock_sheets();
                    if let Some(sh) = self
                        .result
                        .as_mut()
                        .and_then(|r| r.sheets.get_mut(s_idx))
                    {
                        for rm in &mut sh.remnants {
                            if rm.code == rem.code {
                                rm.saved_to_stock = true;
                            }
                        }
                    }
                    let msg = format!("Dodano resztkę {} do zakładki Arkusze", rem.code);
                    ui_kit::push_toast(&ctx, ToastKind::Success, msg.clone());
                    status_out = Some(msg);
                }
            }

            if open_pos.is_none() {
                self.ctx_menu_left_sheet = None;
            }
        }

        status_out
    }

    fn draw_left_stock_sheets_list(&mut self, ui: &mut egui::Ui, left_w: f32) -> Option<String> {
        let mut status_out: Option<String> = None;
        let mut persist_needed = false;
        let mut delete_id: Option<u64> = None;
        let mut start_rename: Option<(u64, String)> = None;
        let mut commit_rename: Option<(u64, String)> = None;
        let mut cancel_rename = false;
        let ctx = ui.ctx().clone();

        // F2 rozpoczyna zmianę nazwy zaznaczonego arkusza
        if self.renaming_stock_id.is_none()
            && !ctx.wants_keyboard_input()
            && ctx.input(|i| i.key_pressed(Key::F2))
        {
            if let Some(first_sel) = self.stock_sheets.iter().find(|s| s.selected) {
                start_rename = Some((first_sel.id, first_sel.name.clone()));
            }
        }

        let q = self.stock_search_query.trim().to_lowercase();

        ScrollArea::vertical()
            .id_salt("nesting_left_stock_sheets_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let row_outer_w = ui.available_width().min(left_w);
                ui.set_max_width(row_outer_w);
                ui.spacing_mut().item_spacing = Vec2::ZERO;

                if self.stock_sheets.is_empty() {
                    let empty_r = Rect::from_min_size(
                        ui.cursor().min,
                        Vec2::new(row_outer_w, ui.available_height().max(140.0)),
                    );
                    ui.allocate_exact_size(empty_r.size(), Sense::hover());
                    ui_kit::draw_subtle_empty_hint(
                        ui,
                        empty_r,
                        "Brak arkuszy i resztek w bazie",
                        "Użyj + Prostokąt / + DXF powyżej lub upuść plik .DXF",
                    );
                    return;
                }

                let inner_w = (row_outer_w - 20.0_f32).max(120.0_f32);

                for entry in &mut self.stock_sheets {
                    if !q.is_empty() && !entry.name.to_lowercase().contains(&q) {
                        continue;
                    }

                    let is_used = entry.used;
                    let is_renaming = self.renaming_stock_id == Some(entry.id);
                    let is_editing_dims = self.editing_stock_dims_id == Some(entry.id);
                    let stk_id = egui::Id::new(("nest_stock_row", entry.id));
                    let prev_hov = ctx
                        .data_mut(|d| d.get_temp::<bool>(stk_id.with("hov")).unwrap_or(false));
                    let hov_t = ctx.animate_bool_with_time(stk_id.with("hova"), prev_hov, 0.10);
                    let bg = if is_used {
                        lerp_color(BG_0, Color32::from_rgb(24, 26, 29), hov_t)
                    } else if entry.selected {
                        lerp_color(BG_SEL, Color32::from_rgb(24, 54, 68), hov_t)
                    } else {
                        lerp_color(BG_1, Color32::from_rgb(30, 36, 42), hov_t)
                    };
                    let mut open_ppm: Option<Pos2> = None;

                    let resp = Frame::NONE
                        .fill(bg)
                        .inner_margin(Margin::symmetric(10, 7))
                        .show(ui, |ui| {
                            ui.set_width(inner_w);
                            ui.spacing_mut().item_spacing.y = 4.0_f32;

                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0_f32;
                                let cb_id = egui::Id::new(("stock_sheet_cb", entry.id));
                                let mut sel = entry.selected && !entry.used;
                                if draw_square_checkbox(ui, cb_id, &mut sel) {
                                    entry.selected = sel;
                                    if sel && entry.used {
                                        entry.used = false;
                                    }
                                    persist_needed = true;
                                }

                                let name_max_w = (inner_w - 64.0_f32).max(60.0_f32);
                                if is_renaming {
                                    let te_id = egui::Id::new(("stock_rename_te", entry.id));
                                    let te_resp = ui.add_sized(
                                        [name_max_w, 20.0_f32],
                                        egui::TextEdit::singleline(&mut self.rename_stock_buf)
                                            .id(te_id)
                                            .font(FontId::monospace(11.0_f32)),
                                    );
                                    if !te_resp.has_focus()
                                        && !ui.input(|i| i.pointer.any_pressed())
                                    {
                                        te_resp.request_focus();
                                    }
                                    if ui.input(|i| i.key_pressed(Key::Enter))
                                        || (te_resp.lost_focus()
                                            && !ui.input(|i| i.key_pressed(Key::Escape)))
                                    {
                                        commit_rename =
                                            Some((entry.id, self.rename_stock_buf.clone()));
                                    } else if ui.input(|i| i.key_pressed(Key::Escape)) {
                                        cancel_rename = true;
                                    }
                                } else {
                                    let mut rt = RichText::new(&entry.name)
                                        .monospace()
                                        .size(FS_MD)
                                        .strong()
                                        .color(if is_used {
                                            TX_3
                                        } else if entry.selected {
                                            Color32::WHITE
                                        } else {
                                            TX
                                        });
                                    if is_used {
                                        rt = rt.strikethrough();
                                    }
                                    // Zwykły klik tylko zaznacza arkusz (zmiana nazwy pod PPM lub F2!)
                                    let nm_resp = ui.add_sized(
                                        [name_max_w, 18.0_f32],
                                        egui::Label::new(rt).truncate().sense(Sense::click()),
                                    );
                                    if nm_resp.clicked() {
                                        if entry.used {
                                            entry.used = false;
                                            entry.selected = true;
                                        } else {
                                            entry.selected = !entry.selected;
                                        }
                                        persist_needed = true;
                                    }
                                    if nm_resp.double_clicked() {
                                        start_rename = Some((entry.id, entry.name.clone()));
                                    }
                                }

                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.spacing_mut().item_spacing.x = 2.0;
                                        if icon_btn(
                                            ui,
                                            &format!("stk_del_{}", entry.id),
                                            Icon::Trash,
                                            19.0,
                                            false,
                                            true,
                                            Some("Usuń arkusz z bazy"),
                                        )
                                        .clicked()
                                        {
                                            delete_id = Some(entry.id);
                                        }
                                        let m_r = icon_btn(
                                            ui,
                                            &format!("stk_more_{}", entry.id),
                                            Icon::More,
                                            19.0,
                                            false,
                                            true,
                                            Some("Opcje arkusza (PPM)"),
                                        );
                                        if m_r.clicked() {
                                            open_ppm = Some(m_r.rect.left_bottom());
                                        }
                                    },
                                );
                            });

                            if is_editing_dims && entry.is_rectangular {
                                ui.horizontal(|ui| {
                                    num_field_f64(
                                        ui,
                                        ("stk_ed_l", entry.id),
                                        &mut self.edit_stock_len,
                                        100.0..=6000.0,
                                        10.0,
                                        0,
                                        "mm",
                                        None,
                                        76.0,
                                        22.0,
                                        true,
                                    );
                                    ui.label(RichText::new("×").color(TX_3));
                                    num_field_f64(
                                        ui,
                                        ("stk_ed_w", entry.id),
                                        &mut self.edit_stock_wid,
                                        100.0..=6000.0,
                                        10.0,
                                        0,
                                        "mm",
                                        None,
                                        76.0,
                                        22.0,
                                        true,
                                    );
                                    if icon_btn(
                                        ui,
                                        &format!("stk_ed_ok_{}", entry.id),
                                        Icon::Check,
                                        22.0,
                                        true,
                                        true,
                                        Some("Zapisz nowy wymiar"),
                                    )
                                    .clicked()
                                    {
                                        *entry = StockSheetEntry::new_rectangle(
                                            entry.id,
                                            entry.name.clone(),
                                            self.edit_stock_len,
                                            self.edit_stock_wid,
                                            entry.selected,
                                        );
                                        self.editing_stock_dims_id = None;
                                        persist_needed = true;
                                    }
                                });
                            } else {
                                ui.horizontal(|ui| {
                                    let shape_lbl = if entry.is_rectangular {
                                        "Prostokąt"
                                    } else {
                                        "Kształt / L"
                                    };
                                    let dim_col = if is_used { TX_3 } else { TX_2 };
                                    ui.label(
                                        RichText::new(format!(
                                            "{}×{} mm · {} · {:.2} m²",
                                            format_num(entry.length),
                                            format_num(entry.width),
                                            shape_lbl,
                                            entry.area_mm2 * 1e-6
                                        ))
                                        .monospace()
                                        .size(FS_XS)
                                        .color(dim_col),
                                    );

                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if is_used {
                                                ui.label(
                                                    RichText::new("Wykorzystana")
                                                        .monospace()
                                                        .size(FS_XS)
                                                        .color(TX_3),
                                                );
                                            } else if entry.selected {
                                                ui.label(
                                                    RichText::new("Do użycia")
                                                        .monospace()
                                                        .size(FS_XS)
                                                        .color(ACC_2),
                                                );
                                            }
                                        },
                                    );
                                });
                            }
                        })
                        .response;

                    let r = resp.rect;
                    let is_stk_hov = ui.rect_contains_pointer(r);
                    ctx.data_mut(|d| d.insert_temp(stk_id.with("hov"), is_stk_hov));
                    if !is_used && entry.selected {
                        ui.painter().line_segment(
                            [r.left_top(), r.left_bottom()],
                            Stroke::new(2.2_f32, ACC_2),
                        );
                    }
                    ui.painter()
                        .line_segment([r.left_bottom(), r.right_bottom()], Stroke::new(1.0_f32, LINE));

                    let inter = resp
                        .interact(Sense::click())
                        .on_hover_cursor(egui::CursorIcon::PointingHand);
                    if inter.hovered() {
                        ui_kit::set_hint(
                            &ctx,
                            "Ctrl+klik: aktywuj / dezaktywuj · PPM: menu arkusza · F2 / dwuklik: zmień nazwę",
                        );
                    }
                    if inter.clicked() && ctx.input(|i| i.modifiers.ctrl) {
                        if entry.used {
                            entry.used = false;
                            entry.selected = true;
                        } else {
                            entry.selected = !entry.selected;
                        }
                        persist_needed = true;
                    }
                    if inter.secondary_clicked() {
                        open_ppm = inter.interact_pointer_pos();
                    }
                    if let Some(pos) = open_ppm {
                        self.ctx_menu_left_stock = Some((entry.id, pos));
                    }
                }
            });

        // Wąskie menu kontekstowe PPM dla wiersza w zakładce Arkusze
        if let Some((sid, pos)) = self.ctx_menu_left_stock {
            let mut open_pos = Some(pos);
            let snap = self.stock_sheets.iter().find(|s| s.id == sid).cloned();
            if let Some(st) = snap {
                show_context_menu(&ctx, "nest_left_stock_ppm", &mut open_pos, |m| {
                    if st.used && m.item(Some(Icon::Refresh), "Użyj ponownie", "", true) {
                        if let Some(dst) = self.stock_sheets.iter_mut().find(|x| x.id == sid) {
                            dst.used = false;
                            dst.selected = true;
                            persist_needed = true;
                        }
                    }
                    if m.item(Some(Icon::Edit), "Zmień nazwę", "F2", true) {
                        start_rename = Some((st.id, st.name.clone()));
                    }
                    if st.is_rectangular
                        && m.item(Some(Icon::Sheet), "Edytuj wymiary…", "", true)
                    {
                        self.editing_stock_dims_id = Some(st.id);
                        self.edit_stock_len = st.length;
                        self.edit_stock_wid = st.width;
                    }
                    if m.item(Some(Icon::Duplicate), "Duplikuj arkusz", "", true) {
                        let new_id = self.next_stock_id;
                        self.next_stock_id += 1;
                        let mut dup = st.clone();
                        dup.id = new_id;
                        dup.used = false;
                        dup.selected = true;
                        dup.name = next_remnant_code(&self.stock_sheets, &[]);
                        self.stock_sheets.push(dup);
                        persist_needed = true;
                    }
                    m.separator();
                    if m.danger_item(Some(Icon::Trash), "Usuń arkusz", "", true) {
                        delete_id = Some(sid);
                    }
                });
            }
            if open_pos.is_none() {
                self.ctx_menu_left_stock = None;
            }
        }

        if let Some((rid, old_nm)) = start_rename {
            self.renaming_stock_id = Some(rid);
            self.rename_stock_buf = old_nm;
        }
        if cancel_rename {
            self.renaming_stock_id = None;
        }
        if let Some((rid, new_nm)) = commit_rename {
            let trimmed = new_nm.trim().to_string();
            if !trimmed.is_empty() {
                if let Some(e) = self.stock_sheets.iter_mut().find(|x| x.id == rid) {
                    if e.name != trimmed {
                        e.name = trimmed.clone();
                        persist_needed = true;
                        status_out = Some(format!("Zmieniono nazwę arkusza na: {trimmed}"));
                    }
                }
            }
            self.renaming_stock_id = None;
        }
        if let Some(did) = delete_id {
            if let Some(pos) = self.stock_sheets.iter().position(|x| x.id == did) {
                let removed = self.stock_sheets.remove(pos);
                if self.renaming_stock_id == Some(did) {
                    self.renaming_stock_id = None;
                }
                persist_needed = true;
                let msg = format!("Usunięto z bazy Arkusze: {}", removed.name);
                ui_kit::push_toast(&ctx, ToastKind::Info, msg.clone());
                status_out = Some(msg);
            }
        }
        if persist_needed {
            self.persist_stock_sheets();
        }

        status_out
    }

    fn select_part_and_jump_to_sheet(&mut self, part_id: u64) {
        self.selected_part_id = Some(part_id);
        if let Some(ref res) = self.result {
            let on_cur = res
                .sheets
                .get(self.active_sheet_idx)
                .is_some_and(|s| s.placed.iter().any(|pi| pi.part_id == part_id));
            if !on_cur {
                if let Some((s_idx, _)) = res
                    .sheets
                    .iter()
                    .enumerate()
                    .find(|(_, s)| s.placed.iter().any(|pi| pi.part_id == part_id))
                {
                    self.active_sheet_idx = s_idx;
                    self.show_unplaced_tab = false;
                }
            }
        }
    }

    /// Rysuje środkowe okno w trybie Nesting:
    /// - u góry: czysta linia stanu otwartej płyty / trybu przesuwania (bez powtarzania parametrów paska),
    /// - na dole: pasek 56 px z kontrolką Płyta, polami num_field, split-buttonami Eksport i Uruchom
    ///   oraz wkomponowanym w górną krawędź paska przyciskiem wysuwania szuflady zaawansowanej,
    /// - nad paskiem: animowana (180 ms ease-out) szuflada zaawansowana bez przycisków zamknij/reset w rogu.
    pub fn draw_center_nesting_panel(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        step_panels: &mut [LoadedStepPanel],
        cfg: &mut AppConfig,
    ) -> (bool, Option<String>) {
        let mut cfg_changed = false;
        let mut status_msg: Option<String> = None;

        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            if self.clipboard_carry.is_some() {
                self.cancel_clipboard_carry();
            } else if self.ctx_menu_part.is_some() {
                self.ctx_menu_part = None;
            } else if self.ctx_menu_remnant.is_some() {
                self.ctx_menu_remnant = None;
            } else if self.ctx_menu_canvas_empty.is_some() {
                self.ctx_menu_canvas_empty = None;
            } else if self.manual_move_mode {
                self.exit_manual_move_mode();
            } else if self.drawer_open {
                self.drawer_open = false;
            }
        }

        let center_left_x = ui.max_rect().left();
        let center_width = ui.max_rect().width();
        let def_cfg = AppConfig::default();

        let _ = &def_cfg;

        let mut sheet_btn_rect = Rect::NOTHING;
        let mut params_btn_rect = Rect::NOTHING;
        let mut trigger_single_sheet_export = false;
        let mut trigger_biesse_labels_export = false;
        let mut trigger_parts_list_export = false;

        let show_progress_panel = self.is_running || self.is_in_finish_hold();
        let bottom_resp = if self.cix.sub_view == NestSubView::CixCut && !show_progress_panel {
            let inputs: Vec<NestInputPart> = self.last_parts_snapshot.values().cloned().collect();
            draw_cix_bottom_bar(
                ui,
                &mut self.cix,
                self.result.as_ref(),
                &inputs,
                self.active_sheet_idx,
                cfg,
                &mut status_msg,
            )
        } else {
            egui::TopBottomPanel::bottom("nesting_bottom_controls")
            .exact_height(H_NEST_BAR)
            .frame(
                Frame::NONE
                    .fill(BG_2)
                    .stroke(Stroke::new(1.0_f32, LINE_2))
                    .inner_margin(Margin::symmetric(12, 6)),
            )
            .show_inside(ui, |ui| {
                let compact_mode = center_width < 980.0;
                let shift_held = ctx.input(|i| i.modifiers.shift);
                let can_single = !self.show_unplaced_tab
                    && self
                        .result
                        .as_ref()
                        .is_some_and(|r| self.active_sheet_idx < r.sheets.len());

                if show_progress_panel {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0_f32;

                        // Prawa strona: Zatrzymaj (w trakcie) lub Uruchom nesting (podczas 1,5 s podsumowania)
                        if self.is_running {
                            if btn(
                                ui,
                                BtnSpec::new("nest_stop_btn", "Zatrzymaj")
                                    .icon(Icon::Stop)
                                    .variant(BtnVariant::Danger)
                                    .height(H_BAR_CTRL)
                                    .min_width(172.0)
                                    .hint("Zatrzymaj obliczenia i zachowaj najlepszy dotychczasowy wynik"),
                            )
                            .clicked()
                            {
                                self.stop_worker();
                                status_msg =
                                    Some("Zatrzymywanie optymalizacji nestingu…".to_string());
                            }
                        } else {
                            let run_lbl = if shift_held && can_single {
                                format!("Przelicz płytę {}", self.active_sheet_idx + 1)
                            } else {
                                "Uruchom nesting".to_string()
                            };
                            let mut run_single_from_menu = false;
                            let mut run_new_seed_from_menu = false;
                            let mut run_unfreeze_all_from_menu = false;

                            let main_run_resp = split_button(
                                ui,
                                "nest_run_split",
                                BtnSpec::new("nest_run_main", &run_lbl)
                                    .icon(Icon::Play)
                                    .variant(BtnVariant::Success)
                                    .height(H_BAR_CTRL)
                                    .min_width(148.0)
                                    .hint("Uruchom pełny nesting lub wybierz wariant z menu obok"),
                                true,
                                |m| {
                                    if m.item(
                                        Some(Icon::Refresh),
                                        "Przelicz otwartą płytę",
                                        "",
                                        can_single,
                                    ) {
                                        run_single_from_menu = true;
                                    }
                                    if m.item(Some(Icon::Play), "Nowy wariant (Seed +1)", "", true) {
                                        run_new_seed_from_menu = true;
                                    }
                                    let any_frozen = !self.collect_frozen_placements().is_empty();
                                    if m.item(
                                        Some(Icon::Unfreeze),
                                        "Odmróź wszystko i uruchom",
                                        "",
                                        any_frozen,
                                    ) {
                                        run_unfreeze_all_from_menu = true;
                                    }
                                },
                            );

                            if main_run_resp.clicked()
                                || run_single_from_menu
                                || run_new_seed_from_menu
                                || run_unfreeze_all_from_menu
                            {
                                if run_new_seed_from_menu {
                                    cfg.nest_rng_seed = cfg.nest_rng_seed.wrapping_add(1);
                                    cfg_changed = true;
                                }
                                if run_unfreeze_all_from_menu {
                                    if let Some(ref mut res) = self.result {
                                        for s in &mut res.sheets {
                                            for p in &mut s.placed {
                                                p.frozen = false;
                                            }
                                        }
                                    }
                                }
                                let do_single = run_single_from_menu
                                    || (shift_held && can_single && main_run_resp.clicked());
                                let outcome = if do_single {
                                    self.start_single_sheet_repack(
                                        ctx,
                                        cfg,
                                        Some(self.active_sheet_idx),
                                    )
                                } else {
                                    self.start_nesting(ctx, step_panels, cfg)
                                };
                                match outcome {
                                    Ok(msg) => status_msg = Some(msg),
                                    Err(err) => {
                                        ui_kit::push_toast(ctx, ToastKind::Warning, err.clone());
                                        status_msg = Some(err);
                                    }
                                }
                            }
                        }

                        // Przycisk Eksport (zablokowany podczas obliczeń)
                        let has_sheets = self
                            .result
                            .as_ref()
                            .is_some_and(|r| !r.sheets.is_empty());
                        let exp_enabled = has_sheets && !self.is_running;
                        let exp_reason = if self.is_running {
                            "Zaczekaj na zakończenie obliczeń"
                        } else {
                            "Najpierw uruchom nesting, aby wygenerować płyty"
                        };
                        let exp_variant = if self.has_any_csv() {
                            BtnVariant::Violet
                        } else {
                            BtnVariant::Primary
                        };
                        let main_exp_resp = split_button(
                            ui,
                            "nest_exp_split",
                            BtnSpec::new("nest_exp_main", "Eksport")
                                .variant(exp_variant)
                                .icon(Icon::Export)
                                .height(H_BAR_CTRL)
                                .enabled(exp_enabled)
                                .disabled_reason(exp_reason),
                            exp_enabled,
                            |m| {
                                if m.item(Some(Icon::Export), "Eksportuj wszystkie płyty…", "", true) {
                                    self.export_modal_open = true;
                                }
                                if m.item(
                                    Some(Icon::File),
                                    "Eksportuj tylko otwartą płytę…",
                                    "",
                                    can_single,
                                ) {
                                    trigger_single_sheet_export = true;
                                }
                                if m.item(
                                    Some(Icon::Export),
                                    "Eksportuj same naklejki Biesse (.mno)…",
                                    "",
                                    self.loaded_csv_path.is_some(),
                                ) {
                                    trigger_biesse_labels_export = true;
                                }
                                if m.item(
                                    Some(Icon::File),
                                    "Eksportuj sam spis formatek (HTML A4)…",
                                    "",
                                    true,
                                ) {
                                    trigger_parts_list_export = true;
                                }
                            },
                        );
                        if main_exp_resp.clicked() && exp_enabled {
                            self.export_modal_open = true;
                        }

                        // Lewa / środkowa strefa Panelu Postępu (czas + 2 wiersze dziennika + pasek 3 px)
                        let trk_w = (ui.available_width() - 6.0).max(160.0);
                        let trk_h = ui.available_height().max(40.0);
                        let (trk_rect, trk_resp) =
                            ui.allocate_exact_size(Vec2::new(trk_w, trk_h), Sense::click());
                        if !self.is_running && trk_resp.clicked() {
                            self.run_finish_hold_until = None;
                        }

                        let p = ui.painter_at(trk_rect);
                        let elapsed_s = if self.is_running {
                            self.run_started_at
                                .map(|t| t.elapsed().as_secs_f32())
                                .unwrap_or(0.0)
                        } else {
                            self.run_finish_elapsed_s
                        };
                        let limit_s = self.run_time_limit_secs.max(1) as f32;
                        let target_pct = if self.is_running {
                            (elapsed_s / limit_s).clamp(0.02, 1.0)
                        } else if self.run_finish_ok {
                            1.0
                        } else {
                            (elapsed_s / limit_s).clamp(0.02, 1.0)
                        };
                        let anim_pct = ctx.animate_value_with_time(
                            egui::Id::new("nest_bar_prog_val"),
                            target_pct,
                            0.18,
                        );

                        // Cienki pasek postępu (3 px) uniesiony 2 px nad dolną krawędzią strefy
                        let bar_h = 3.0_f32;
                        let bar_top = trk_rect.bottom() - bar_h - 1.0;
                        let bar_bg = Rect::from_min_size(
                            Pos2::new(trk_rect.left(), bar_top),
                            Vec2::new(trk_rect.width(), bar_h),
                        );
                        p.rect_filled(bar_bg, 0.0_f32, BG_0);
                        let bar_col = if self.is_running {
                            PROG_BAR
                        } else if self.run_finish_ok {
                            OK
                        } else {
                            WARN
                        };
                        let bar_fg = Rect::from_min_size(
                            bar_bg.min,
                            Vec2::new(bar_bg.width() * anim_pct, bar_h),
                        );
                        p.rect_filled(bar_fg, 0.0_f32, bar_col);

                        // Zegar po lewej (format 0:00 / 1:00)
                        let fmt_mm_ss = |s: f32| -> String {
                            let total = s.max(0.0).floor() as u64;
                            format!("{}:{:02}", total / 60, total % 60)
                        };
                        let time_str = fmt_mm_ss(elapsed_s);
                        let lim_str = format!(" / {}", fmt_mm_ss(limit_s));
                        let clock_base_y = bar_top - 6.0;
                        let g_big = p.layout_no_wrap(
                            time_str,
                            FontId::monospace(21.0),
                            TX,
                        );
                        let g_lim = p.layout_no_wrap(
                            lim_str,
                            FontId::monospace(11.0),
                            TX_3,
                        );
                        let big_pos = Pos2::new(trk_rect.left(), clock_base_y - g_big.size().y);
                        let lim_pos = Pos2::new(
                            big_pos.x + g_big.size().x,
                            clock_base_y - g_lim.size().y - 2.0,
                        );
                        p.galley(big_pos, g_big, TX);
                        p.galley(lim_pos, g_lim, TX_3);

                        // Dziennik 2 ostatnich wierszy czynności (nowe od dołu, starszy wyżej przygaszony)
                        let log_left = trk_rect.left() + 128.0;
                        let log_right = trk_rect.right();
                        if log_right - log_left > 60.0 {
                            let log_clip = Rect::from_min_max(
                                Pos2::new(log_left, trk_rect.top()),
                                Pos2::new(log_right, bar_top - 3.0),
                            );
                            let lp = ui.painter_at(log_clip);
                            let total_entries = self.progress_log.len();
                            let visible_slice: &[ProgressLogEntry] = if total_entries >= 2 {
                                &self.progress_log[total_entries - 2..]
                            } else {
                                &self.progress_log[..]
                            };
                            let time_now = ctx.input(|i| i.time);
                            let row_h = 15.0_f32;
                            let bottom_row_cy = bar_top - 11.5;

                            if visible_slice.is_empty() {
                                let cy = bottom_row_cy;
                                ui_kit::draw_spinner(
                                    &lp,
                                    Pos2::new(log_left + 6.0, cy),
                                    4.5,
                                    1.4,
                                    WARN,
                                    time_now,
                                );
                                lp.text(
                                    Pos2::new(log_left + 18.0, cy),
                                    Align2::LEFT_CENTER,
                                    "0:00",
                                    FontId::monospace(10.5),
                                    TX_3,
                                );
                                lp.text(
                                    Pos2::new(log_left + 52.0, cy),
                                    Align2::LEFT_CENTER,
                                    "Przygotowanie obliczeń…",
                                    FontId::monospace(11.0),
                                    TX,
                                );
                            } else {
                                for (idx, entry) in visible_slice.iter().enumerate() {
                                    let is_latest = idx + 1 == visible_slice.len();
                                    let rows_above = (visible_slice.len() - 1 - idx) as f32;
                                    let cy = bottom_row_cy - rows_above * (row_h + 2.0);
                                    let alpha = if is_latest { 1.0 } else { 0.62 };

                                    let ico_center = Pos2::new(log_left + 6.0, cy);
                                    if is_latest && self.is_running {
                                        ui_kit::draw_spinner(
                                            &lp,
                                            ico_center,
                                            4.5,
                                            1.4,
                                            WARN,
                                            time_now,
                                        );
                                    } else if is_latest && !self.run_finish_ok {
                                        let r_ico = Rect::from_center_size(ico_center, Vec2::splat(10.0));
                                        draw_icon(&lp, Icon::Stop, r_ico, WARN);
                                    } else {
                                        let r_ico = Rect::from_center_size(ico_center, Vec2::splat(10.5));
                                        draw_icon(&lp, Icon::Check, r_ico, ui_kit::with_alpha(OK, alpha));
                                    }

                                    let ts = fmt_mm_ss(entry.elapsed_s);
                                    lp.text(
                                        Pos2::new(log_left + 18.0, cy),
                                        Align2::LEFT_CENTER,
                                        ts,
                                        FontId::monospace(10.5),
                                        ui_kit::with_alpha(TX_3, alpha),
                                    );

                                    let line_txt = if entry.detail.is_empty() {
                                        entry.label.clone()
                                    } else {
                                        format!("{} · {}", entry.label, entry.detail)
                                    };
                                    let txt_col = if is_latest {
                                        TX
                                    } else {
                                        ui_kit::with_alpha(TX_2, alpha)
                                    };
                                    lp.text(
                                        Pos2::new(log_left + 52.0, cy),
                                        Align2::LEFT_CENTER,
                                        line_txt,
                                        FontId::monospace(11.0),
                                        txt_col,
                                    );
                                }
                            }
                        }
                    });
                } else {
                    ui.horizontal_centered(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0_f32;

                        // 1. Skonsolidowana kontrolka PŁYTA (otwiera popover z presetami + Dł/Sz)
                        let preset_tag =
                            sheet_preset_short_name(cfg.nest_sheet_length, cfg.nest_sheet_width);
                        let sheet_lbl = if let Some(pn) = preset_tag {
                            format!(
                                "PŁYTA  {}×{} · {pn}",
                                format_num(cfg.nest_sheet_length),
                                format_num(cfg.nest_sheet_width)
                            )
                        } else {
                            format!(
                                "PŁYTA  {}×{} mm",
                                format_num(cfg.nest_sheet_length),
                                format_num(cfg.nest_sheet_width)
                            )
                        };
                        let s_resp = btn(
                            ui,
                            BtnSpec::new("nest_sheet_pop_btn", &sheet_lbl)
                                .icon(Icon::Sheet)
                                .trailing_icon(Icon::ChevronDown)
                                .height(H_BAR_CTRL)
                                .active(self.sheet_popover_open)
                                .enabled(!self.is_running)
                                .disabled_reason("Parametry zablokowane podczas obliczeń")
                                .hint("Kliknij, aby wybrać format płyty lub wpisać własny wymiar Dł × Sz"),
                        );
                        sheet_btn_rect = s_resp.rect;
                        if s_resp.clicked() {
                            self.sheet_popover_open = !self.sheet_popover_open;
                            self.params_popover_open = false;
                        }

                        ui.separator();

                        // 2. Pola parametrów: Margines, a przy szerokim oknie też Frez/Luz i Czas
                        ui.label(RichText::new("Margines").size(FS_SM).color(TX_2));
                        if num_field_f64(
                            ui,
                            "nest_bar_trim",
                            &mut cfg.nest_trim_mm,
                            0.0..=150.0,
                            0.5,
                            1,
                            "mm",
                            None,
                            64.0,
                            H_BAR_CTRL,
                            !self.is_running,
                        ) {
                            cfg_changed = true;
                        }

                        if !compact_mode {
                            ui.label(RichText::new("Frez/Luz").size(FS_SM).color(TX_2));
                            if num_field_f64(
                                ui,
                                "nest_bar_kerf",
                                &mut cfg.nest_kerf_mm,
                                0.0..=80.0,
                                0.5,
                                1,
                                "mm",
                                None,
                                64.0,
                                H_BAR_CTRL,
                                !self.is_running,
                            ) {
                                cfg_changed = true;
                            }

                            ui.label(RichText::new("Czas").size(FS_SM).color(TX_2));
                            let mut secs_f = cfg.nest_time_secs as f64;
                            if num_field_f64(
                                ui,
                                "nest_bar_time",
                                &mut secs_f,
                                2.0..=300.0,
                                1.0,
                                0,
                                "s",
                                None,
                                56.0,
                                H_BAR_CTRL,
                                !self.is_running,
                            ) {
                                cfg.nest_time_secs = secs_f.round() as u64;
                                cfg_changed = true;
                            }
                        } else {
                            let p_resp = btn(
                                ui,
                                BtnSpec::new("nest_compact_params_btn", "Parametry")
                                    .trailing_icon(Icon::ChevronDown)
                                    .height(H_BAR_CTRL)
                                    .active(self.params_popover_open)
                                    .enabled(!self.is_running)
                                    .disabled_reason("Parametry zablokowane podczas obliczeń"),
                            );
                            params_btn_rect = p_resp.rect;
                            if p_resp.clicked() {
                                self.params_popover_open = !self.params_popover_open;
                                self.sheet_popover_open = false;
                            }
                        }

                        // 3. Prawa strona: Split-button Uruchom nesting + Split-button Eksport
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 8.0_f32;

                            let run_lbl = if shift_held && can_single {
                                format!("Przelicz płytę {}", self.active_sheet_idx + 1)
                            } else {
                                "Uruchom nesting".to_string()
                            };
                            let mut run_single_from_menu = false;
                            let mut run_new_seed_from_menu = false;
                            let mut run_unfreeze_all_from_menu = false;

                            let main_run_resp = split_button(
                                ui,
                                "nest_run_split",
                                BtnSpec::new("nest_run_main", &run_lbl)
                                    .icon(Icon::Play)
                                    .variant(BtnVariant::Success)
                                    .height(H_BAR_CTRL)
                                    .min_width(148.0)
                                    .hint("Uruchom pełny nesting lub wybierz wariant z menu obok"),
                                true,
                                |m| {
                                    if m.item(
                                        Some(Icon::Refresh),
                                        "Przelicz otwartą płytę",
                                        "",
                                        can_single,
                                    ) {
                                        run_single_from_menu = true;
                                    }
                                    if m.item(Some(Icon::Play), "Nowy wariant (Seed +1)", "", true) {
                                        run_new_seed_from_menu = true;
                                    }
                                    let any_frozen = !self.collect_frozen_placements().is_empty();
                                    if m.item(
                                        Some(Icon::Unfreeze),
                                        "Odmróź wszystko i uruchom",
                                        "",
                                        any_frozen,
                                    ) {
                                        run_unfreeze_all_from_menu = true;
                                    }
                                },
                            );

                            if main_run_resp.clicked()
                                || run_single_from_menu
                                || run_new_seed_from_menu
                                || run_unfreeze_all_from_menu
                            {
                                if run_new_seed_from_menu {
                                    cfg.nest_rng_seed = cfg.nest_rng_seed.wrapping_add(1);
                                    cfg_changed = true;
                                }
                                if run_unfreeze_all_from_menu {
                                    if let Some(ref mut res) = self.result {
                                        for s in &mut res.sheets {
                                            for p in &mut s.placed {
                                                p.frozen = false;
                                            }
                                        }
                                    }
                                }
                                let do_single = run_single_from_menu
                                    || (shift_held && can_single && main_run_resp.clicked());
                                let outcome = if do_single {
                                    self.start_single_sheet_repack(
                                        ctx,
                                        cfg,
                                        Some(self.active_sheet_idx),
                                    )
                                } else {
                                    self.start_nesting(ctx, step_panels, cfg)
                                };
                                match outcome {
                                    Ok(msg) => status_msg = Some(msg),
                                    Err(err) => {
                                        ui_kit::push_toast(ctx, ToastKind::Warning, err.clone());
                                        status_msg = Some(err);
                                    }
                                }
                            }

                            let has_sheets = self
                                .result
                                .as_ref()
                                .is_some_and(|r| !r.sheets.is_empty());
                            let exp_enabled = has_sheets && !self.is_running;
                            let exp_reason = "Najpierw uruchom nesting, aby wygenerować płyty";

                            let exp_variant = if self.has_any_csv() {
                                BtnVariant::Violet
                            } else {
                                BtnVariant::Primary
                            };
                            let exp_hint = if self.has_any_csv() {
                                "Eksport płyt DXF, raportu HTML i zapis CSV zamówienia (CSV aktywny)"
                            } else {
                                "Otwiera podgląd eksportu płyt DXF i raportu HTML (bez CSV)"
                            };

                            let main_exp_resp = split_button(
                                ui,
                                "nest_exp_split",
                                BtnSpec::new("nest_exp_main", "Eksport")
                                    .variant(exp_variant)
                                    .icon(Icon::Export)
                                    .height(H_BAR_CTRL)
                                    .enabled(exp_enabled)
                                    .disabled_reason(exp_reason)
                                    .hint(exp_hint),
                                exp_enabled,
                                |m| {
                                    if m.item(Some(Icon::Export), "Eksportuj wszystkie płyty…", "", true) {
                                        self.export_modal_open = true;
                                    }
                                    if m.item(
                                        Some(Icon::File),
                                        "Eksportuj tylko otwartą płytę…",
                                        "",
                                        can_single,
                                    ) {
                                        trigger_single_sheet_export = true;
                                    }
                                    if m.item(
                                        Some(Icon::Export),
                                        "Eksportuj same naklejki Biesse (.mno)…",
                                        "",
                                        self.loaded_csv_path.is_some(),
                                    ) {
                                        trigger_biesse_labels_export = true;
                                    }
                                    if m.item(
                                        Some(Icon::File),
                                        "Eksportuj sam spis formatek (HTML A4)…",
                                        "",
                                        true,
                                    ) {
                                        trigger_parts_list_export = true;
                                    }
                                    m.separator();
                                    let html_ico = if cfg.nest_export_html_report {
                                        Some(Icon::Check)
                                    } else {
                                        None
                                    };
                                    if m.item(html_ico, "Generuj raport HTML (A4)", "", true) {
                                        cfg.nest_export_html_report = !cfg.nest_export_html_report;
                                        cfg_changed = true;
                                    }
                                    let plist_ico = if cfg.nest_export_parts_list {
                                        Some(Icon::Check)
                                    } else {
                                        None
                                    };
                                    if m.item(plist_ico, "Generuj spis formatek (HTML A4)", "", true) {
                                        cfg.nest_export_parts_list = !cfg.nest_export_parts_list;
                                        cfg_changed = true;
                                    }
                                    if self.has_any_csv() {
                                        let csv_ico = if cfg.nest_split_csv_per_sheet {
                                            Some(Icon::Check)
                                        } else {
                                            None
                                        };
                                        if m.item(csv_ico, "Tnij CSV per płyta", "", true) {
                                            cfg.nest_split_csv_per_sheet = !cfg.nest_split_csv_per_sheet;
                                            cfg_changed = true;
                                        }
                                        if self.loaded_csv_path.is_some() {
                                            let biesse_ico = if cfg.nest_export_biesse_labels {
                                                Some(Icon::Check)
                                            } else {
                                                None
                                            };
                                            if m.item(
                                                biesse_ico,
                                                "Generuj naklejki Biesse (.mno + DrwP)",
                                                "",
                                                true,
                                            ) {
                                                cfg.nest_export_biesse_labels =
                                                    !cfg.nest_export_biesse_labels;
                                                cfg_changed = true;
                                            }
                                        }
                                    }
                                },
                            );
                            if main_exp_resp.clicked() && exp_enabled {
                                self.export_modal_open = true;
                            }
                        });
                    });
                }
            })
        };

        if trigger_single_sheet_export {
            let def_dir = if !cfg.default_save_dir.trim().is_empty() {
                &cfg.default_save_dir
            } else {
                &cfg.default_open_dir
            };
            match self.export_single_sheet_dialog(self.active_sheet_idx, def_dir, cfg) {
                Ok(msg) => {
                    ui_kit::push_toast(ctx, ToastKind::Success, msg.clone());
                    status_msg = Some(msg);
                }
                Err(err) if !err.is_empty() => {
                    ui_kit::push_toast(ctx, ToastKind::Error, err.clone());
                    status_msg = Some(err);
                }
                _ => {}
            }
        }

        if trigger_biesse_labels_export {
            let def_dir = if !cfg.default_save_dir.trim().is_empty() {
                &cfg.default_save_dir
            } else {
                &cfg.default_open_dir
            };
            match self.export_biesse_labels_only_dialog(def_dir, cfg) {
                Ok(msg) => {
                    ui_kit::push_toast(ctx, ToastKind::Success, msg.clone());
                    status_msg = Some(msg);
                }
                Err(err) if !err.is_empty() => {
                    ui_kit::push_toast(ctx, ToastKind::Error, err.clone());
                    status_msg = Some(err);
                }
                _ => {}
            }
        }

        if trigger_parts_list_export {
            let def_dir = if !cfg.default_save_dir.trim().is_empty() {
                &cfg.default_save_dir
            } else {
                &cfg.default_open_dir
            };
            match self.export_parts_list_only_dialog(def_dir, cfg) {
                Ok(msg) => {
                    ui_kit::push_toast(ctx, ToastKind::Success, msg.clone());
                    status_msg = Some(msg);
                }
                Err(err) if !err.is_empty() => {
                    ui_kit::push_toast(ctx, ToastKind::Error, err.clone());
                    status_msg = Some(err);
                }
                _ => {}
            }
        }

        // Popover wyboru formatu PŁYTY
        let mut sheet_pop_open = self.sheet_popover_open;
        let mut close_sheet_pop = false;
        show_popover(
            ctx,
            "nest_sheet_format_popover",
            &mut sheet_pop_open,
            sheet_btn_rect,
            268.0,
            true,
            |ui| {
                ui.label(RichText::new("FORMAT PŁYTY BAZOWEJ").size(FS_XS).strong().color(ACC_2));
                ui.add_space(4.0_f32);
                for (lbl, pl, pw) in [
                    ("2800 × 2070 mm · Meblowa", 2800.0, 2070.0),
                    ("2500 × 1250 mm · OSB / Sklejka", 2500.0, 1250.0),
                    ("2440 × 1220 mm · OSB / MDF", 2440.0, 1220.0),
                    ("3050 × 1300 mm · HPL / Kompakt", 3050.0, 1300.0),
                    ("2070 × 1400 mm · Połówka", 2070.0, 1400.0),
                ] {
                    let is_cur = (cfg.nest_sheet_length - pl).abs() < 0.5
                        && (cfg.nest_sheet_width - pw).abs() < 0.5;
                    if btn(
                        ui,
                        BtnSpec::ghost(lbl, lbl)
                            .icon(if is_cur { Icon::Dot } else { Icon::Circle })
                            .active(is_cur)
                            .min_width(248.0)
                            .height(25.0),
                    )
                    .clicked()
                    {
                        cfg.nest_sheet_length = pl;
                        cfg.nest_sheet_width = pw;
                        cfg_changed = true;
                        close_sheet_pop = true;
                    }
                }
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Długość X:").size(FS_SM).color(TX_2));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if num_field_f64(
                            ui,
                            "pop_sheet_len",
                            &mut cfg.nest_sheet_length,
                            200.0..=6000.0,
                            10.0,
                            0,
                            "mm",
                            None,
                            96.0,
                            26.0,
                            true,
                        ) {
                            cfg_changed = true;
                        }
                    });
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Szerokość Y:").size(FS_SM).color(TX_2));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if num_field_f64(
                            ui,
                            "pop_sheet_wid",
                            &mut cfg.nest_sheet_width,
                            200.0..=4000.0,
                            10.0,
                            0,
                            "mm",
                            None,
                            96.0,
                            26.0,
                            true,
                        ) {
                            cfg_changed = true;
                        }
                    });
                });
            },
        );
        self.sheet_popover_open = sheet_pop_open && !close_sheet_pop;

        // Popover zwiniętych parametrów przy wąskim oknie
        show_popover(
            ctx,
            "nest_compact_params_popover",
            &mut self.params_popover_open,
            params_btn_rect,
            220.0,
            true,
            |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Frez / Luz:").size(FS_SM).color(TX_2));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if num_field_f64(
                            ui,
                            "pop_kerf_mm",
                            &mut cfg.nest_kerf_mm,
                            0.0..=80.0,
                            0.5,
                            1,
                            "mm",
                            None,
                            84.0,
                            26.0,
                            !self.is_running,
                        ) {
                            cfg_changed = true;
                        }
                    });
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Limit czasu:").size(FS_SM).color(TX_2));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let mut secs_f = cfg.nest_time_secs as f64;
                        if num_field_f64(
                            ui,
                            "pop_time_s",
                            &mut secs_f,
                            2.0..=300.0,
                            1.0,
                            0,
                            "s",
                            None,
                            84.0,
                            26.0,
                            !self.is_running,
                        ) {
                            cfg.nest_time_secs = secs_f.round() as u64;
                            cfg_changed = true;
                        }
                    });
                });
            },
        );

        let bottom_bar_top_y = bottom_resp.response.rect.top();

        // 2. Górna linia statusu (28 px) — bez powtarzania wymiarów płyty z dolnego paska!
        //    W trybie przesuwania ręcznego działa jako jawny baner modalny trybu.
        let status_bg = if self.manual_move_mode {
            BG_PRI
        } else {
            BG_1
        };
        let status_bd = if self.manual_move_mode { ACC_2 } else { LINE };
        egui::TopBottomPanel::top("nesting_single_status_line")
            .exact_height(28.0_f32)
            .frame(
                Frame::NONE
                    .fill(status_bg)
                    .stroke(Stroke::new(1.0_f32, status_bd))
                    .inner_margin(Margin::symmetric(12, 5)),
            )
            .show_inside(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    if self.manual_move_mode {
                        icon_widget(ui, Icon::MoveArrows, 13.0, PRI_TX);
                        ui.label(
                            RichText::new(
                                "TRYB PRZESUWANIA RĘCZNEGO  ·  Przeciągnij formatkę  ·  R obrót 90°  ·  PPM menu  ·  Esc wyjście",
                            )
                            .monospace()
                            .size(FS_SM)
                            .strong()
                            .color(PRI_TX),
                        );
                    } else {
                        let line_w = ui.available_width();
                        let (line_text, line_col) = self.build_active_sheet_status_line(cfg);
                        ui.add_sized(
                            [line_w, 18.0_f32],
                            egui::Label::new(
                                RichText::new(line_text)
                                    .monospace()
                                    .size(FS_SM)
                                    .color(line_col),
                            )
                            .truncate(),
                        );
                    }
                });
            });

        // Animacja wysuwanej szuflady (180 ms ease-out)
        let raw_drawer_t = ctx.animate_bool_with_time(
            egui::Id::new("nest_adv_drawer_anim"),
            self.drawer_open,
            0.18,
        );
        let eased_t = ease_out_cubic(raw_drawer_t);
        let full_drawer_h = (if center_width < 880.0 { 330.0_f32 } else { 196.0_f32 })
            .min(ctx.screen_rect().height() * 0.45);
        let cur_drawer_h = full_drawer_h * eased_t;

        // Uchwyt wkomponowany w górną krawędź dolnego paska (ponowne kliknięcie zamyka szufladę!)
        let pull_w = 126.0_f32;
        let pull_h = 19.0_f32;
        let pull_rect = Rect::from_center_size(
            Pos2::new(center_left_x + center_width * 0.5, bottom_bar_top_y - 1.0),
            Vec2::new(pull_w, pull_h),
        );

        let drawer_rect_opt = (cur_drawer_h > 1.0).then(|| {
            Rect::from_min_max(
                Pos2::new(center_left_x, (bottom_bar_top_y - cur_drawer_h).max(40.0_f32)),
                Pos2::new(center_left_x + center_width, bottom_bar_top_y),
            )
        });
        let occluded_for_canvas = match (drawer_rect_opt, show_progress_panel) {
            (Some(dr), false) => Some(dr.union(pull_rect)),
            (Some(dr), true) => Some(dr),
            (None, false) => Some(pull_rect),
            (None, true) => None,
        };

        // 3. Główne pole nestingowe
        let canvas_avail = ui.available_rect_before_wrap();
        if self.show_unplaced_tab {
            self.draw_unplaced_list(ui);
        } else {
            self.draw_sheet_canvas(ui, step_panels, cfg, occluded_for_canvas);
        }

        // 3b. Pływający "Schowek" w górnym prawym rogu płótna
        if !self.clipboard.is_empty() && !self.show_unplaced_tab {
            if let Some(msg) = self.draw_clipboard_overlay(ctx, canvas_avail, cfg) {
                status_msg = Some(msg);
            }
        }

        // 4. Animowana szuflada zaawansowana (bez przycisków Zamknij i Przywróć domyślne w rogu)
        if let Some(d_rect) = drawer_rect_opt {
            let content_alpha = ((raw_drawer_t - 0.35) / 0.65).clamp(0.0, 1.0);
            if self.draw_slide_up_drawer(ctx, d_rect, content_alpha, pull_rect, cfg) {
                cfg_changed = true;
            }
        }

        // 4b. Rysowanie uchwytu wysuwania wkomponowanego w górną krawędź dolnego paska (ukryty podczas panelu postępu)
        if !show_progress_panel {
            egui::Area::new(egui::Id::new("nest_bottom_bar_top_edge_pull"))
                .order(Order::Foreground)
                .fixed_pos(pull_rect.min)
                .show(ctx, |ui| {
                    let (r, resp) = ui.allocate_exact_size(pull_rect.size(), Sense::click());
                    let hov = resp.hovered();
                    let hov_t = ctx.animate_bool_with_time(
                        egui::Id::new("nest_pull_hov"),
                        hov || self.drawer_open,
                        0.12,
                    );
                    let bg = lerp_color(BG_2, BG_PRI, hov_t * 0.85);
                    let bd = lerp_color(LINE_2, ACC_2, hov_t);
                    let fg = lerp_color(TX_2, PRI_TX, hov_t);

                    let p = ui.painter();
                    p.rect_filled(r, 0.0_f32, bg);
                    p.rect_stroke(r, 0.0_f32, Stroke::new(1.0_f32, bd), StrokeKind::Inside);

                    let lbl = "Zaawansowane";
                    let font = FontId::proportional(FS_SM);
                    let txt_w = p.layout_no_wrap(lbl.to_string(), font.clone(), fg).size().x;
                    let content_w = 10.0 + 5.0 + txt_w;
                    let mut x = r.center().x - content_w * 0.5;
                    let cy = r.center().y;
                    let chev_r = Rect::from_min_size(Pos2::new(x, cy - 5.0), Vec2::new(10.0, 10.0));
                    draw_icon(
                        p,
                        if self.drawer_open {
                            Icon::ChevronDown
                        } else {
                            Icon::ChevronUp
                        },
                        chev_r,
                        fg,
                    );
                    x += 15.0;

                    p.text(
                        Pos2::new(x, cy),
                        Align2::LEFT_CENTER,
                        lbl,
                        font,
                        fg,
                    );

                    if hov {
                        ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                        ui_kit::set_hint(
                            ctx,
                            if self.drawer_open {
                                "Kliknij ponownie (lub Esc), aby schować zaawansowane parametry"
                            } else {
                                "Rozwiń zaawansowane parametry algorytmu nestingu"
                            },
                        );
                    }
                    if resp.clicked() {
                        self.drawer_open = !self.drawer_open;
                    }
                });
        }

        // 5. Wąskie menu kontekstowe PPM dla formatki na płótnie
        if let Some((sheet_idx, inst_idx, part_id, part_name, is_frozen, menu_pos)) =
            self.ctx_menu_part.clone()
        {
            let mut open_pos = Some(menu_pos);
            let (sheet_has_frozen, sheet_has_unfrozen) = self
                .result
                .as_ref()
                .and_then(|r| r.sheets.get(sheet_idx))
                .map(|s| {
                    (
                        s.placed.iter().any(|p| p.frozen),
                        s.placed.iter().any(|p| !p.frozen),
                    )
                })
                .unwrap_or((false, false));

            show_context_menu(ctx, "nest_part_ppm", &mut open_pos, |m| {
                let freeze_lbl = if is_frozen { "Odmróź formatkę" } else { "Zamróź formatkę" };
                let freeze_ico = if is_frozen { Icon::Unfreeze } else { Icon::Freeze };
                if m.item(Some(freeze_ico), freeze_lbl, "", true) {
                    if let Some(new_state) = self.toggle_freeze_instance(sheet_idx, inst_idx) {
                        status_msg = Some(if new_state {
                            format!("Zamrożono: {part_name}")
                        } else {
                            format!("Odmrożono: {part_name}")
                        });
                    }
                }
                if m.item(Some(Icon::Clipboard), "Do schowka", "", true) {
                    if let Some(msg) = self.move_instance_to_clipboard(sheet_idx, inst_idx, cfg) {
                        status_msg = Some(msg);
                    }
                }
                if m.item(Some(Icon::Close), "Odznacz z rozkroju", "Del", true) {
                    if self.uncheck_part_by_id(part_id, step_panels) {
                        if let Some(ref mut res) = self.result {
                            for s in &mut res.sheets {
                                for p in &mut s.placed {
                                    if p.part_id == part_id {
                                        p.frozen = false;
                                    }
                                }
                            }
                        }
                        status_msg = Some(format!("Odznaczono: {part_name}"));
                    }
                }
                if sheet_has_unfrozen || sheet_has_frozen {
                    m.separator();
                    if sheet_has_unfrozen
                        && m.item(Some(Icon::Freeze), "Zamróź całą płytę", "", true)
                    {
                        let cnt = self.freeze_sheet(sheet_idx);
                        status_msg = Some(format!(
                            "Zamrożono {cnt} formatek na płycie {}",
                            sheet_idx + 1
                        ));
                    }
                    if sheet_has_frozen
                        && m.item(Some(Icon::Unfreeze), "Odmróź całą płytę", "", true)
                    {
                        let cnt = self.unfreeze_sheet(sheet_idx);
                        status_msg = Some(format!(
                            "Odmrożono {cnt} formatek na płycie {}",
                            sheet_idx + 1
                        ));
                    }
                }
            });

            if open_pos.is_none() {
                self.ctx_menu_part = None;
            }
        }

        // 5b. Wąskie menu kontekstowe PPM dla resztki na płótnie
        if let Some((sheet_idx, rem_idx, menu_pos)) = self.ctx_menu_remnant {
            let rem_snapshot: Option<DetectedRemnant> = self
                .result
                .as_ref()
                .and_then(|r| r.sheets.get(sheet_idx))
                .and_then(|s| s.remnants.get(rem_idx))
                .cloned();

            if let Some(rem) = rem_snapshot {
                let mut open_pos = Some(menu_pos);
                show_context_menu(ctx, "nest_remnant_ppm", &mut open_pos, |m| {
                    m.header_label(&format!(
                        "{} · {}×{} mm",
                        rem.code,
                        format_num(rem.bbox_w),
                        format_num(rem.bbox_h)
                    ));
                    m.separator();
                    let add_lbl = if rem.saved_to_stock {
                        "Już w Arkuszach"
                    } else {
                        "Dodaj do Arkuszy"
                    };
                    if m.item(Some(Icon::Remnant), add_lbl, "", !rem.saved_to_stock) {
                        let id = self.next_stock_id;
                        self.next_stock_id += 1;
                        let entry = StockSheetEntry::from_contour(
                            id,
                            rem.code.clone(),
                            &rem.contour,
                            false,
                        );
                        self.stock_sheets.push(entry);
                        self.persist_stock_sheets();
                        if let Some(r_mut) = self
                            .result
                            .as_mut()
                            .and_then(|r| r.sheets.get_mut(sheet_idx))
                            .and_then(|s| s.remnants.get_mut(rem_idx))
                        {
                            r_mut.saved_to_stock = true;
                        }
                        let msg = format!(
                            "Dodano resztkę {} ({}×{} mm) do zakładki Arkusze",
                            rem.code,
                            format_num(rem.bbox_w),
                            format_num(rem.bbox_h)
                        );
                        ui_kit::push_toast(ctx, ToastKind::Success, msg.clone());
                        status_msg = Some(msg);
                    }
                    if m.item(Some(Icon::EyeOff), "Ukryj resztkę", "", true) {
                        if let Some(r_mut) = self
                            .result
                            .as_mut()
                            .and_then(|r| r.sheets.get_mut(sheet_idx))
                            .and_then(|s| s.remnants.get_mut(rem_idx))
                        {
                            r_mut.hidden = true;
                        }
                        status_msg = Some(format!(
                            "Ukryto resztkę {} na płycie {}",
                            rem.code,
                            sheet_idx + 1
                        ));
                    }
                });
                if open_pos.is_none() {
                    self.ctx_menu_remnant = None;
                }
            } else {
                self.ctx_menu_remnant = None;
            }
        }

        // 5c. Wąskie menu kontekstowe PPM dla pustego płótna Nestingu
        let mut empty_pos = self.ctx_menu_canvas_empty;
        show_context_menu(
            ctx,
            "nest_empty_canvas_ppm",
            &mut empty_pos,
            |m| {
                if m.item(Some(Icon::Fit), "Dopasuj widok", "F", true) {
                    self.reset_camera();
                }
                if m.item(
                    Some(Icon::Search),
                    "Powiększenie 100%",
                    "",
                    (self.zoom - 1.0).abs() > 0.01,
                ) {
                    self.zoom = 1.0;
                    self.pan = Vec2::ZERO;
                }
                let mv_lbl = if self.manual_move_mode {
                    "Zakończ przesuwanie"
                } else {
                    "Tryb przesuwania formatek"
                };
                if m.item(Some(Icon::MoveArrows), mv_lbl, "", self.result.is_some() && !self.is_running) {
                    if self.manual_move_mode {
                        self.exit_manual_move_mode();
                    } else {
                        self.manual_move_mode = true;
                    }
                }
                m.separator();
                if m.item(
                    Some(if self.show_inner_layers { Icon::Check } else { Icon::Eye }),
                    "Warstwy wierceń i frezowań",
                    "",
                    true,
                ) {
                    self.show_inner_layers = !self.show_inner_layers;
                }
                if m.item(
                    Some(if self.show_part_labels { Icon::Check } else { Icon::Mirror }),
                    "Etykiety detali i lustro",
                    "",
                    true,
                ) {
                    self.show_part_labels = !self.show_part_labels;
                }
            },
        );
        self.ctx_menu_canvas_empty = empty_pos;

        // 6. Okno dialogowe eksportu Nestingu w stylu `.dlg` z `nanxing-makieta.html`
        if self.export_modal_open {
            if let Some(msg) = self.draw_export_modal(ctx, cfg, &mut cfg_changed) {
                status_msg = Some(msg);
            }
        }
        if self.sticker_preview_open {
            self.draw_sticker_preview_modal(ctx);
        }

        ui_kit::draw_toast_overlay(ui, canvas_avail);

        (cfg_changed, status_msg)
    }

    fn collect_frozen_placements(&self) -> Vec<FrozenPlacement> {
        let Some(ref res) = self.result else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (s_idx, sheet) in res.sheets.iter().enumerate() {
            for inst in &sheet.placed {
                if inst.frozen {
                    out.push(FrozenPlacement {
                        sheet_index: s_idx,
                        material_group: sheet.material_group.clone(),
                        instance: inst.clone(),
                    });
                }
            }
        }
        out
    }

    fn toggle_freeze_instance(&mut self, sheet_idx: usize, inst_idx: usize) -> Option<bool> {
        self.record_undo("zamrożenie / odmrożenie formatki");
        let res = self.result.as_mut()?;
        let sheet = res.sheets.get_mut(sheet_idx)?;
        let inst = sheet.placed.get_mut(inst_idx)?;
        inst.frozen = !inst.frozen;
        Some(inst.frozen)
    }

    fn freeze_sheet(&mut self, sheet_idx: usize) -> usize {
        self.record_undo("zamrożenie płyty");
        let Some(ref mut res) = self.result else {
            return 0;
        };
        let Some(sheet) = res.sheets.get_mut(sheet_idx) else {
            return 0;
        };
        let mut count = 0usize;
        for inst in &mut sheet.placed {
            if !inst.frozen {
                inst.frozen = true;
                count += 1;
            }
        }
        count
    }

    fn unfreeze_sheet(&mut self, sheet_idx: usize) -> usize {
        self.record_undo("odmrożenie płyty");
        let Some(ref mut res) = self.result else {
            return 0;
        };
        let Some(sheet) = res.sheets.get_mut(sheet_idx) else {
            return 0;
        };
        let mut count = 0usize;
        for inst in &mut sheet.placed {
            if inst.frozen {
                inst.frozen = false;
                count += 1;
            }
        }
        count
    }

    fn is_part_enabled(&self, part_id: u64, step_panels: &[LoadedStepPanel]) -> bool {
        if part_id >= STEP_PART_ID_BASE && part_id < DXF_PART_ID_BASE {
            let idx = (part_id - STEP_PART_ID_BASE) as usize;
            return step_panels.get(idx).map(|p| !p.manual_skip).unwrap_or(true);
        }
        self.dxf_entries
            .iter()
            .find(|e| e.id == part_id)
            .map(|e| e.enabled)
            .unwrap_or(true)
    }

    fn uncheck_part_by_id(&mut self, part_id: u64, step_panels: &mut [LoadedStepPanel]) -> bool {
        if part_id >= STEP_PART_ID_BASE && part_id < DXF_PART_ID_BASE {
            let idx = (part_id - STEP_PART_ID_BASE) as usize;
            if let Some(p) = step_panels.get_mut(idx) {
                p.manual_skip = true;
                return true;
            }
            return false;
        }
        if let Some(e) = self.dxf_entries.iter_mut().find(|e| e.id == part_id) {
            e.enabled = false;
            return true;
        }
        false
    }

    fn build_active_sheet_status_line(&self, _cfg: &AppConfig) -> (String, Color32) {
        let Some(ref res) = self.result else {
            return (
                "Gotowy do rozkroju — wybierz formatki po lewej i kliknij Uruchom nesting".to_string(),
                TX_2,
            );
        };

        if self.show_unplaced_tab {
            let unp_cnt: usize = res.unplaced.iter().map(|u| u.quantity).sum();
            return (
                format!(
                    "Niezmieszczone elementy ({unp_cnt} szt.)  ·  Przełącz płytę w zakładce 'Płyty' po lewej"
                ),
                WARN,
            );
        }

        if let Some(sheet) = res.sheets.get(self.active_sheet_idx) {
            let stock_tag = sheet
                .stock_sheet_name
                .as_ref()
                .map(|nm| format!(" [Arkusz: {nm}]"))
                .unwrap_or_default();

            let prefix = if self.is_running {
                format!("{}  ·  ", res.phase_label)
            } else {
                String::new()
            };

            let txt = format!(
                "{prefix}Płyta {} z {}{stock_tag} ({})  ·  Elementów: {} szt.  ·  Wykorzystanie: {:.1}%  ·  Odpad: {:.2} m²",
                self.active_sheet_idx + 1,
                res.sheets.len(),
                sheet.material_group,
                sheet.placed.len(),
                sheet.utilization_pct,
                sheet.waste_m2
            );
            let col = if self.is_running { WARN } else { TX };
            (txt, col)
        } else {
            (res.phase_label.clone(), WARN)
        }
    }

    fn draw_slide_up_drawer(
        &mut self,
        ctx: &egui::Context,
        d_rect: Rect,
        content_alpha: f32,
        pull_rect: Rect,
        cfg: &mut AppConfig,
    ) -> bool {
        let mut changed = false;
        let mut recompute_remnants = false;
        let def = AppConfig::default();
        let enabled = !self.is_running;

        let area_resp = egui::Area::new(egui::Id::new("nesting_slideup_advanced_drawer"))
            .order(Order::Middle)
            .fixed_pos(d_rect.left_top())
            .show(ctx, |ui| {
                ui.set_min_size(d_rect.size());
                ui.set_max_size(d_rect.size());
                ui.set_clip_rect(d_rect.expand2(Vec2::new(0.0, 10.0)));

                // Subtelny cień 8 px nad górną krawędzią szuflady (bez czarnej nakładki zasłaniającej płótno)
                let p = ui.painter();
                for band in 0..4 {
                    let y0 = d_rect.top() - (band as f32 + 1.0) * 2.0;
                    let a = (38_u8).saturating_sub(band * 9);
                    p.rect_filled(
                        Rect::from_min_max(
                            Pos2::new(d_rect.left(), y0),
                            Pos2::new(d_rect.right(), y0 + 2.0),
                        ),
                        0.0_f32,
                        Color32::from_rgba_unmultiplied(0, 0, 0, a),
                    );
                }

                Frame::NONE
                    .fill(Color32::from_rgb(18, 20, 23))
                    .stroke(Stroke::NONE)
                    .inner_margin(Margin::ZERO)
                    .show(ui, |ui| {
                        ui.set_width(d_rect.width().max(200.0_f32));
                        ui.set_height(d_rect.height().max(40.0_f32));
                        ui.spacing_mut().item_spacing = Vec2::ZERO;

                        ui.painter().line_segment(
                            [d_rect.left_top(), d_rect.right_top()],
                            Stroke::new(1.5_f32, ACC_2),
                        );

                        let wide = d_rect.width() >= 880.0;
                        let ncols = if wide { 4 } else { 2 };

                        // Subtelne pionowe linie podziału 1 px między 4 równymi sekcjami (1/4 szerokości każda)
                        let div_col = Color32::from_rgb(38, 42, 47);
                        for di in 1..ncols {
                            let x = d_rect.left() + (d_rect.width() * di as f32 / ncols as f32).round();
                            ui.painter().line_segment(
                                [Pos2::new(x, d_rect.top() + 1.5), Pos2::new(x, d_rect.bottom())],
                                Stroke::new(1.0_f32, div_col),
                            );
                        }

                        if content_alpha <= 0.02 {
                            return;
                        }
                        ui.multiply_opacity(content_alpha);

                        if self.cix.sub_view == NestSubView::CixCut {
                            let inputs: Vec<NestInputPart> =
                                self.last_parts_snapshot.values().cloned().collect();
                            Frame::NONE
                                .inner_margin(Margin::symmetric(14, 10))
                                .show(ui, |ui| {
                                    if draw_cix_drawer_contents(
                                        ui,
                                        &mut self.cix,
                                        self.result.as_ref(),
                                        &inputs,
                                        self.active_sheet_idx,
                                        cfg,
                                    ) {
                                        changed = true;
                                    }
                                });
                            return;
                        }

                        ScrollArea::vertical()
                            .id_salt("nest_adv_drawer_scroll")
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing = Vec2::ZERO;
                                ui.columns(ncols, |cols| {
                                    // ── KARTA 1: OBRÓT I LUSTRO ──
                                    draw_adv_card(
                                        &mut cols[0],
                                        "OBRÓT I LUSTRO",
                                        None,
                                        &mut changed,
                                        |ui, chg, _| {
                                            let cur_rot =
                                                NestRotationMode::from_ini_str(&cfg.nest_rotation_mode);
                                            let modes = [
                                                NestRotationMode::RespectGrain,
                                                NestRotationMode::Step90,
                                                NestRotationMode::Step5,
                                                NestRotationMode::Continuous,
                                            ];
                                            let mut sel_idx = modes
                                                .iter()
                                                .position(|&m| m == cur_rot)
                                                .unwrap_or(0);
                                            let seg_opts = [
                                                (None, "0°"),
                                                (None, "90°"),
                                                (None, "5°"),
                                                (None, "Dowolny"),
                                            ];
                                            ui.add_enabled_ui(enabled, |ui| {
                                                if segmented(
                                                    ui,
                                                    "nest_rot_seg",
                                                    &seg_opts,
                                                    &mut sel_idx,
                                                    24.0,
                                                    Some(ui.available_width()),
                                                ) {
                                                    cfg.nest_rotation_mode =
                                                        modes[sel_idx].as_ini_str().to_string();
                                                    *chg = true;
                                                }
                                            });

                                            ui.separator();

                                            ui.horizontal(|ui| {
                                                ui.label(
                                                    RichText::new("Odbicia lustrzane (Mirror)")
                                                        .size(FS_SM)
                                                        .color(if cfg.nest_allow_mirror { TX } else { TX_2 }),
                                                );
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(egui::Align::Center),
                                                    |ui| {
                                                        if switch(
                                                            ui,
                                                            "nest_sw_mirror",
                                                            &mut cfg.nest_allow_mirror,
                                                            enabled,
                                                        ) {
                                                            *chg = true;
                                                        }
                                                    },
                                                );
                                            });
                                            let mirror_on = cfg.nest_allow_mirror;
                                            ui.horizontal(|ui| {
                                                ui.label(
                                                    RichText::new("Chroń obróbki jednostronne")
                                                        .size(FS_SM)
                                                        .color(if mirror_on { TX_2 } else { TX_3 }),
                                                );
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(egui::Align::Center),
                                                    |ui| {
                                                        if switch(
                                                            ui,
                                                            "nest_sw_mir_asym",
                                                            &mut cfg.nest_mirror_skip_asymmetric,
                                                            enabled && mirror_on,
                                                        ) {
                                                            *chg = true;
                                                        }
                                                    },
                                                );
                                            });
                                        },
                                    );

                                    // ── KARTA 2: PAROWANIE SKOSÓW I RAMY ──
                                    let c1 = if wide { 1 } else { 1 };
                                    draw_adv_card(
                                        &mut cols[c1],
                                        "PAROWANIE SKOSÓW I RAMY",
                                        Some(("nest_sw_pair", &mut cfg.nest_pair_slanted, enabled)),
                                        &mut changed,
                                        |ui, chg, pair_on| {
                                            draw_adv_num_row(
                                                ui,
                                                "adv_pair_gain",
                                                "Min. zysk pary:",
                                                &mut cfg.nest_pair_min_gain_pct,
                                                1.0..=50.0,
                                                0.5,
                                                1,
                                                "%",
                                                def.nest_pair_min_gain_pct,
                                                enabled && pair_on,
                                                chg,
                                            );
                                            ui.separator();
                                            ui.horizontal(|ui| {
                                                ui.label(
                                                    RichText::new("Wypełniaj otwory w ramach")
                                                        .size(FS_SM)
                                                        .color(TX_2),
                                                );
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(egui::Align::Center),
                                                    |ui| {
                                                        if switch(
                                                            ui,
                                                            "nest_sw_frames",
                                                            &mut cfg.nest_fill_frame_holes,
                                                            enabled,
                                                        ) {
                                                            *chg = true;
                                                        }
                                                    },
                                                );
                                            });
                                            draw_adv_num_row(
                                                ui,
                                                "adv_hole_min",
                                                "Min. otwór ramy:",
                                                &mut cfg.nest_min_hole_dim_mm,
                                                40.0..=1500.0,
                                                5.0,
                                                0,
                                                "mm",
                                                def.nest_min_hole_dim_mm,
                                                enabled && cfg.nest_fill_frame_holes,
                                                chg,
                                            );
                                        },
                                    );

                                    if !wide {
                                        cols[0].add_space(6.0);
                                        cols[1].add_space(6.0);
                                    }

                                    // ── KARTA 3: SILNIK OPTYMALIZACJI ──
                                    let c2 = if wide { 2 } else { 0 };
                                    draw_adv_card(
                                        &mut cols[c2],
                                        "SILNIK OPTYMALIZACJI",
                                        None,
                                        &mut changed,
                                        |ui, chg, _| {
                                            let cur_eng =
                                                NestEngineMode::from_ini_str(&cfg.nest_engine_mode);
                                            let guil_variant = if cur_eng == NestEngineMode::GuillotineY {
                                                NestEngineMode::GuillotineY
                                            } else {
                                                NestEngineMode::GuillotineX
                                            };
                                            let eng_modes = [
                                                NestEngineMode::Sparrow,
                                                NestEngineMode::MaxRects,
                                                guil_variant,
                                            ];
                                            let mut eng_idx = eng_modes
                                                .iter()
                                                .position(|&m| m == cur_eng)
                                                .unwrap_or(0);
                                            let guil_lbl = if cur_eng == NestEngineMode::GuillotineY {
                                                "Gilotyna Y"
                                            } else {
                                                "Gilotyna X"
                                            };
                                            let eng_opts = [
                                                (None, "Kształty"),
                                                (None, "Prostokąty"),
                                                (None, guil_lbl),
                                            ];
                                            let mut seg_switched = false;
                                            let seg_resp = ui.add_enabled_ui(enabled, |ui| {
                                                if segmented(
                                                    ui,
                                                    "nest_eng_seg",
                                                    &eng_opts,
                                                    &mut eng_idx,
                                                    24.0,
                                                    Some(ui.available_width()),
                                                ) {
                                                    cfg.nest_engine_mode =
                                                        eng_modes[eng_idx].as_ini_str().to_string();
                                                    *chg = true;
                                                    seg_switched = true;
                                                }
                                            })
                                            .response
                                            .on_hover_text(
                                                "Kształty = Sparrow · Prostokąty = MaxRects · Gilotyna X / Y (kliknij ponownie, aby przełączyć X ↔ Y)",
                                            );
                                            if enabled
                                                && !seg_switched
                                                && (cur_eng == NestEngineMode::GuillotineX
                                                    || cur_eng == NestEngineMode::GuillotineY)
                                                && ui.input(|i| i.pointer.primary_clicked())
                                            {
                                                if let Some(pos) =
                                                    ui.input(|i| i.pointer.interact_pos())
                                                {
                                                    let third_x = seg_resp.rect.left()
                                                        + seg_resp.rect.width() * (2.0 / 3.0);
                                                    if seg_resp.rect.contains(pos)
                                                        && pos.x >= third_x
                                                    {
                                                        let next_g =
                                                            if cur_eng == NestEngineMode::GuillotineX {
                                                                NestEngineMode::GuillotineY
                                                            } else {
                                                                NestEngineMode::GuillotineX
                                                            };
                                                        cfg.nest_engine_mode =
                                                            next_g.as_ini_str().to_string();
                                                        *chg = true;
                                                    }
                                                }
                                            }
                                            ui.add_space(4.0_f32);

                                            let sparrow_en =
                                                enabled && cur_eng == NestEngineMode::Sparrow;

                                            let mut workers_f = cfg.nest_workers as f64;
                                            let mut w_chg = false;
                                            draw_adv_num_row(
                                                ui,
                                                "adv_workers",
                                                "Wątki CPU (0=auto):",
                                                &mut workers_f,
                                                0.0..=32.0,
                                                1.0,
                                                0,
                                                "",
                                                def.nest_workers as f64,
                                                sparrow_en,
                                                &mut w_chg,
                                            );
                                            if w_chg {
                                                cfg.nest_workers = workers_f.round() as usize;
                                                *chg = true;
                                            }

                                            draw_adv_num_row(
                                                ui,
                                                "adv_simp_tol",
                                                "Uproszczenie łuków:",
                                                &mut cfg.nest_simplify_tol,
                                                0.0..=0.02,
                                                0.0002,
                                                4,
                                                "",
                                                def.nest_simplify_tol,
                                                sparrow_en,
                                                chg,
                                            );

                                            let mut exp_f = cfg.nest_explore_pct as f64;
                                            let mut e_chg = false;
                                            draw_adv_num_row(
                                                ui,
                                                "adv_explore",
                                                "Faza eksploracji:",
                                                &mut exp_f,
                                                20.0..=95.0,
                                                1.0,
                                                0,
                                                "%",
                                                def.nest_explore_pct as f64,
                                                sparrow_en,
                                                &mut e_chg,
                                            );
                                            if e_chg {
                                                cfg.nest_explore_pct = exp_f.round() as u64;
                                                *chg = true;
                                            }

                                            let mut seed_f = cfg.nest_rng_seed as f64;
                                            let mut s_chg = false;
                                            draw_adv_num_row(
                                                ui,
                                                "adv_seed",
                                                "Ziarno (Seed):",
                                                &mut seed_f,
                                                0.0..=999_999.0,
                                                1.0,
                                                0,
                                                "",
                                                def.nest_rng_seed as f64,
                                                sparrow_en,
                                                &mut s_chg,
                                            );
                                            if s_chg {
                                                cfg.nest_rng_seed = seed_f.round() as u64;
                                                *chg = true;
                                            }
                                        },
                                    );

                                    // ── KARTA 4: RESZTKI I GRUPOWANIE ──
                                    let c3 = if wide { 3 } else { 1 };
                                    let prev_rem = cfg.nest_detect_remnants;
                                    let prev_rem_dim = cfg.nest_min_remnant_dim_mm;
                                    draw_adv_card(
                                        &mut cols[c3],
                                        "RESZTKI I GRUPOWANIE",
                                        Some(("nest_sw_rem", &mut cfg.nest_detect_remnants, enabled)),
                                        &mut changed,
                                        |ui, chg, rem_on| {
                                            draw_adv_num_row(
                                                ui,
                                                "adv_rem_min",
                                                "Min. bok resztki:",
                                                &mut cfg.nest_min_remnant_dim_mm,
                                                150.0..=1500.0,
                                                10.0,
                                                0,
                                                "mm",
                                                def.nest_min_remnant_dim_mm,
                                                enabled && rem_on,
                                                chg,
                                            );
                                            ui.separator();
                                            ui.horizontal(|ui| {
                                                ui.label(
                                                    RichText::new("Grupuj wg materiału i grub.")
                                                        .size(FS_SM)
                                                        .color(TX_2),
                                                );
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(egui::Align::Center),
                                                    |ui| {
                                                        if switch(
                                                            ui,
                                                            "nest_sw_mat_grp",
                                                            &mut cfg.nest_group_by_material,
                                                            enabled,
                                                        ) {
                                                            *chg = true;
                                                        }
                                                    },
                                                );
                                            });
                                        },
                                    );
                                    if cfg.nest_detect_remnants != prev_rem
                                        || (cfg.nest_min_remnant_dim_mm - prev_rem_dim).abs() > 1e-4
                                    {
                                        recompute_remnants = true;
                                    }
                                });
                            });
                    });
            });

        // Kliknięcie poza szufladą (w płótno powyżej) zamyka szufladę
        if self.drawer_open && ctx.input(|i| i.pointer.primary_clicked()) {
            if let Some(ptr) = ctx.input(|i| i.pointer.interact_pos()) {
                let win_r = area_resp.response.rect;
                if ptr.y < win_r.top() && !pull_rect.contains(ptr) {
                    self.drawer_open = false;
                }
            }
        }

        if recompute_remnants {
            self.refresh_all_remnants(cfg);
        }

        changed
    }

    fn open_sticker_preview_for_part(
        &mut self,
        ctx: &egui::Context,
        pid: u64,
        step_panels: &[LoadedStepPanel],
        cfg: &AppConfig,
    ) {
        let part_opt: Option<NestInputPart> = if pid >= DXF_PART_ID_BASE {
            self.dxf_entries
                .iter()
                .find(|e| e.id == pid)
                .map(|e| e.part.clone())
        } else {
            let idx = (pid - STEP_PART_ID_BASE) as usize;
            step_panels.get(idx).map(|loaded| {
                let dxf_opts = cfg.to_dxf_options();
                let ov = self.step_overrides.get(&loaded.file_stem);
                let grain_ov = Some(
                    ov.and_then(|o| o.grain_override)
                        .unwrap_or(GrainDirection::None),
                );
                let mut part = NestInputPart::from_step_panel(pid, loaded, &dxf_opts, 1, grain_ov);
                if let Some(thk) = ov.and_then(|o| o.thickness_override) {
                    part.thickness = thk;
                }
                part
            })
        };

        let Some(part) = part_opt else {
            return;
        };

        let has_edge_source = self.loaded_csv_path.is_some()
            || step_panels.iter().any(|sp| {
                sp.program.edges.active_count() > 0
                    || sp.dxf_program.outline.iter().any(|p| p.banded)
            })
            || self.dxf_entries.iter().any(|e| {
                e.part.edges.active_count() > 0
                    || e.part.banded_outline.iter().any(|p| p.banded)
            });

        let gfx = StickerGraphicParams::from_config(cfg);
        let (rgb, code_res) = render_part_sticker_preview_rgb(&part, has_edge_source, &gfx);
        let color_img = egui::ColorImage::from_rgb(
            [rgb.width() as usize, rgb.height() as usize],
            rgb.as_raw(),
        );
        let tex = ctx.load_texture(
            "sticker_drwp_preview",
            color_img,
            egui::TextureOptions::LINEAR,
        );

        self.sticker_preview_title = part.name.clone();
        self.sticker_preview_code = code_res.code.clone();
        self.sticker_preview_template = code_res.matched_template;
        self.sticker_preview_dims = format!(
            "{} × {} × {} mm",
            format_num(part.length),
            format_num(part.width),
            format_num(part.thickness),
        );
        self.sticker_preview_counts = format!(
            "Długie (D): {}  ·  Krótkie (K): {}  ·  Skośne (S): {}",
            code_res.counts.long_count,
            code_res.counts.short_count,
            code_res.counts.slant_count,
        );
        self.sticker_preview_tex = Some(tex);
        self.sticker_preview_open = true;
    }

    fn draw_sticker_preview_modal(&mut self, ctx: &egui::Context) {
        let mut close_req = false;
        let closed = show_modal_dlg(
            ctx,
            "dlg_sticker_drwp_preview",
            "Podgląd grafiki naklejki (DrwP)",
            480.0,
            |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new(&self.sticker_preview_title)
                                .size(FS_LG)
                                .strong()
                                .color(TX),
                        );
                        ui.label(
                            RichText::new(&self.sticker_preview_dims)
                                .monospace()
                                .size(FS_SM)
                                .color(TX_2),
                        );
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let code_color = if self.sticker_preview_code == "BRAK" {
                            TX_3
                        } else if self.sticker_preview_code == "0D0K" {
                            TX_2
                        } else {
                            ACC_2
                        };
                        Frame::new()
                            .fill(BG_0)
                            .stroke(Stroke::new(1.0_f32, code_color))
                            .inner_margin(Margin::symmetric(10, 4))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(&self.sticker_preview_code)
                                        .monospace()
                                        .size(16.0)
                                        .strong()
                                        .color(code_color),
                                );
                            });
                    });
                });

                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(&self.sticker_preview_counts)
                            .size(FS_SM)
                            .color(TX_2),
                    );
                    if let Some(ref tpl) = self.sticker_preview_template {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                RichText::new(format!("Szablon: {tpl}"))
                                    .size(FS_SM)
                                    .color(ACC_2),
                            );
                        });
                    }
                });

                ui.add_space(10.0);
                if let Some(ref tex) = self.sticker_preview_tex {
                    ui.vertical_centered(|ui| {
                        Frame::new()
                            .fill(Color32::WHITE)
                            .stroke(Stroke::new(1.0_f32, BG_2))
                            .inner_margin(Margin::same(4))
                            .show(ui, |ui| {
                                ui.image((tex.id(), Vec2::splat(380.0)));
                            });
                    });
                }

                ui.add_space(8.0);
                ui.label(
                    RichText::new(
                        "Parametry pasków obrzeży i kolejności oklejania (K→D / D→K) możesz dostosować w Ustawienia → Naklejki.",
                    )
                    .size(FS_XS)
                    .color(TX_3),
                );
            },
            |ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if btn(
                        ui,
                        BtnSpec::primary("Zamknij", "Zamknij podgląd DrwP").min_width(96.0),
                    )
                    .clicked()
                    {
                        close_req = true;
                    }
                });
            },
        );
        if closed || close_req {
            self.sticker_preview_open = false;
        }
    }

    fn draw_export_modal(
        &mut self,
        ctx: &egui::Context,
        cfg: &mut AppConfig,
        cfg_changed: &mut bool,
    ) -> Option<String> {
        let mut status_out: Option<String> = None;
        let mut confirm_export = false;
        let mut cancel_export = false;
        let mut pick_folder_clicked = false;

        if self.export_custom_dir.trim().is_empty() {
            let base = if !cfg.default_save_dir.trim().is_empty() {
                cfg.default_save_dir.trim().to_string()
            } else if !cfg.default_open_dir.trim().is_empty() {
                cfg.default_open_dir.trim().to_string()
            } else {
                std::env::current_dir()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|_| ".".to_string())
            };
            self.export_custom_dir = base;
        }

        let sheets_ref = self
            .result
            .as_ref()
            .map(|r| r.sheets.as_slice())
            .unwrap_or(&[]);
        let sheet_count = sheets_ref.len();
        let preview_pfx = sanitize_export_prefix(&cfg.nest_export_prefix);
        let extra_html = usize::from(cfg.nest_export_html_report);
        let extra_csv = if self.loaded_csv_path.is_some() && cfg.nest_split_csv_per_sheet {
            sheet_count
        } else {
            0
        };
        let extra_parts_list = usize::from(cfg.nest_export_parts_list);
        let biesse_active = if self.loaded_csv_path.is_some() {
            cfg.nest_export_biesse_labels
        } else {
            self.export_biesse_no_csv
        };
        let extra_biesse = if biesse_active { 3 } else { 0 };
        let total_files = sheet_count + extra_html + extra_parts_list + extra_csv + extra_biesse;

        let closed = show_modal_dlg(
            ctx,
            "dlg_nest_export",
            "Eksportuj płyty nestingu (DXF + Raport)",
            620.0,
            |ui| {
                // Katalog wyjściowy (.fld)
                ui.label(RichText::new("KATALOG WYJŚCIOWY").size(FS_SM).color(TX_3));
                ui.horizontal(|ui| {
                    let avail_w = (ui.available_width() - 86.0).max(160.0);
                    let (box_r, _) =
                        ui.allocate_exact_size(Vec2::new(avail_w, 26.0), Sense::hover());
                    ui.painter().rect_filled(box_r, 0.0_f32, BG_0);
                    ui.painter().rect_stroke(
                        box_r,
                        0.0_f32,
                        Stroke::new(1.0_f32, LINE_2),
                        StrokeKind::Inside,
                    );
                    let g = ui.painter().layout_no_wrap(
                        self.export_custom_dir.clone(),
                        FontId::monospace(11.0),
                        TX,
                    );
                    ui.painter().with_clip_rect(box_r.shrink2(Vec2::new(6.0, 0.0))).galley(
                        Pos2::new(box_r.left() + 8.0, box_r.center().y - g.size().y * 0.5),
                        g,
                        TX,
                    );
                    if btn(
                        ui,
                        BtnSpec::new("nest_dlg_pick_dir", "Zmień…")
                            .icon(Icon::Folder)
                            .height(26.0),
                    )
                    .clicked()
                    {
                        pick_folder_clicked = true;
                    }
                });

                ui.horizontal(|ui| {
                    ui.label(RichText::new("Prefiks nazw plików:").size(FS_SM).color(TX_2));
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut cfg.nest_export_prefix)
                            .desired_width(220.0)
                            .font(FontId::monospace(FS_MD))
                            .hint_text("np. KUCHNIA_BIALY"),
                    );
                    if resp.changed() {
                        *cfg_changed = true;
                    }
                });

                ui.add_space(4.0_f32);

                // Tabela podglądu: Pliki | Szt. | Status
                let full_w = ui.available_width();
                let col_file_w = (full_w * 0.48).floor();
                let col_cnt_w = 54.0_f32;
                let (th_r, _) = ui.allocate_exact_size(Vec2::new(full_w, 24.0), Sense::hover());
                ui.painter().line_segment(
                    [th_r.left_bottom(), th_r.right_bottom()],
                    Stroke::new(1.0_f32, LINE_2),
                );
                ui.painter().text(
                    Pos2::new(th_r.left() + 6.0, th_r.center().y),
                    Align2::LEFT_CENTER,
                    "Pliki",
                    FontId::monospace(11.0),
                    TX_3,
                );
                ui.painter().text(
                    Pos2::new(th_r.left() + col_file_w + 6.0, th_r.center().y),
                    Align2::LEFT_CENTER,
                    "Szt.",
                    FontId::monospace(11.0),
                    TX_3,
                );
                ui.painter().text(
                    Pos2::new(th_r.left() + col_file_w + col_cnt_w + 6.0, th_r.center().y),
                    Align2::LEFT_CENTER,
                    "Status",
                    FontId::monospace(11.0),
                    TX_3,
                );

                ScrollArea::vertical()
                    .id_salt("dlg_nest_exp_scroll")
                    .max_height(210.0)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for (i, sheet) in sheets_ref.iter().enumerate() {
                            let rw = ui.available_width();
                            let (rr, _) =
                                ui.allocate_exact_size(Vec2::new(rw, 24.0), Sense::hover());
                            ui.painter().line_segment(
                                [rr.left_bottom(), rr.right_bottom()],
                                Stroke::new(1.0_f32, Color32::from_rgb(28, 28, 28)),
                            );
                            let csv_s = if self.loaded_csv_path.is_some() && cfg.nest_split_csv_per_sheet {
                                format!(" · {preview_pfx}_{:02}.csv", i + 1)
                            } else {
                                String::new()
                            };
                            let fname = format!("{preview_pfx}_{:02}.dxf{csv_s}", i + 1);
                            ui.painter().text(
                                Pos2::new(rr.left() + 6.0, rr.center().y),
                                Align2::LEFT_CENTER,
                                fname,
                                FontId::monospace(11.0),
                                TX_2,
                            );
                            ui.painter().text(
                                Pos2::new(rr.left() + col_file_w + 6.0, rr.center().y),
                                Align2::LEFT_CENTER,
                                format!("{}", sheet.placed.len()),
                                FontId::monospace(11.0),
                                TX_2,
                            );
                            let status_lbl = format!(
                                "OK · {:.1}% ({}×{} mm)",
                                sheet.utilization_pct,
                                format_num(sheet.sheet_length),
                                format_num(sheet.sheet_width)
                            );
                            ui.painter().text(
                                Pos2::new(rr.left() + col_file_w + col_cnt_w + 6.0, rr.center().y),
                                Align2::LEFT_CENTER,
                                status_lbl,
                                FontId::monospace(11.0),
                                OK,
                            );
                        }
                        if cfg.nest_export_html_report {
                            let rw = ui.available_width();
                            let (rr, _) =
                                ui.allocate_exact_size(Vec2::new(rw, 24.0), Sense::hover());
                            ui.painter().text(
                                Pos2::new(rr.left() + 6.0, rr.center().y),
                                Align2::LEFT_CENTER,
                                NEST_REPORT_FILENAME,
                                FontId::monospace(11.0),
                                TX_2,
                            );
                            ui.painter().text(
                                Pos2::new(rr.left() + col_file_w + 6.0, rr.center().y),
                                Align2::LEFT_CENTER,
                                "—",
                                FontId::monospace(11.0),
                                TX_3,
                            );
                            ui.painter().text(
                                Pos2::new(rr.left() + col_file_w + col_cnt_w + 6.0, rr.center().y),
                                Align2::LEFT_CENTER,
                                "Raport wydruku A4",
                                FontId::monospace(11.0),
                                ACC_2,
                            );
                        }
                        if cfg.nest_export_parts_list {
                            let rw = ui.available_width();
                            let (rr, _) =
                                ui.allocate_exact_size(Vec2::new(rw, 24.0), Sense::hover());
                            ui.painter().text(
                                Pos2::new(rr.left() + 6.0, rr.center().y),
                                Align2::LEFT_CENTER,
                                PARTS_LIST_FILENAME,
                                FontId::monospace(11.0),
                                TX_2,
                            );
                            ui.painter().text(
                                Pos2::new(rr.left() + col_file_w + 6.0, rr.center().y),
                                Align2::LEFT_CENTER,
                                "—",
                                FontId::monospace(11.0),
                                TX_3,
                            );
                            ui.painter().text(
                                Pos2::new(rr.left() + col_file_w + col_cnt_w + 6.0, rr.center().y),
                                Align2::LEFT_CENTER,
                                "Spis formatek A4 (odznaczanie)",
                                FontId::monospace(11.0),
                                ACC_2,
                            );
                        }
                        if biesse_active {
                            let rw = ui.available_width();
                            let (rr, _) =
                                ui.allocate_exact_size(Vec2::new(rw, 24.0), Sense::hover());
                            ui.painter().text(
                                Pos2::new(rr.left() + 6.0, rr.center().y),
                                Align2::LEFT_CENTER,
                                format!(r"{preview_pfx}_GROUP\{preview_pfx}_lbl.xml"),
                                FontId::monospace(11.0),
                                TX_2,
                            );
                            ui.painter().text(
                                Pos2::new(rr.left() + col_file_w + 6.0, rr.center().y),
                                Align2::LEFT_CENTER,
                                "—",
                                FontId::monospace(11.0),
                                TX_3,
                            );
                            ui.painter().text(
                                Pos2::new(rr.left() + col_file_w + col_cnt_w + 6.0, rr.center().y),
                                Align2::LEFT_CENTER,
                                "Naklejki Biesse (_lbl.xml + .mno + DrwP)",
                                FontId::monospace(11.0),
                                ACC_2,
                            );
                        }
                    });

                ui.add_space(6.0_f32);
                ui.horizontal(|ui| {
                    if switch(ui, "dlg_nest_html_sw", &mut cfg.nest_export_html_report, true) {
                        *cfg_changed = true;
                    }
                    ui.label(RichText::new("Generuj nest_raport.html (A4)").size(FS_SM).color(TX_2));
                    if cfg.nest_export_html_report {
                        ui.add_space(10.0);
                        if switch(ui, "dlg_nest_open_html_sw", &mut cfg.nest_open_html_report, true) {
                            *cfg_changed = true;
                        }
                        ui.label(RichText::new("Otwórz po zapisie").size(FS_SM).color(TX_2));
                    }
                });
                ui.horizontal(|ui| {
                    if switch(ui, "dlg_nest_plist_sw", &mut cfg.nest_export_parts_list, true) {
                        *cfg_changed = true;
                    }
                    ui.label(
                        RichText::new("Generuj spis_formatek.html (A4 — odznaczanie Nesting / Pakowanie)")
                            .size(FS_SM)
                            .color(TX_2),
                    );
                });

                if let Some(ref csv_path) = self.loaded_csv_path {
                    let csv_fname = csv_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("plik.csv");
                    ui.horizontal(|ui| {
                        switch(ui, "dlg_nest_upd_csv", &mut self.update_csv_on_export, true);
                        ui.label(
                            RichText::new(format!("Dopisz pozycje do {csv_fname}"))
                                .size(FS_SM)
                                .color(TX_2),
                        );
                        ui.add_space(10.0);
                        if switch(ui, "dlg_nest_split_csv", &mut cfg.nest_split_csv_per_sheet, true) {
                            *cfg_changed = true;
                        }
                        ui.label(RichText::new("Tnij CSV per płyta").size(FS_SM).color(TX_2));
                    });
                    ui.horizontal(|ui| {
                        if switch(
                            ui,
                            "dlg_nest_biesse_labels",
                            &mut cfg.nest_export_biesse_labels,
                            true,
                        ) {
                            *cfg_changed = true;
                        }
                        ui.label(
                            RichText::new(
                                "Zestaw naklejek BiessePrint (<NAZWA>_GROUP: _lbl.xml + .mno + DrwP*.jpg)",
                            )
                            .size(FS_SM)
                            .color(TX_2),
                        );
                    });
                } else {
                    ui.horizontal(|ui| {
                        switch(
                            ui,
                            "dlg_nest_biesse_labels_nocsv",
                            &mut self.export_biesse_no_csv,
                            true,
                        );
                        let lbl_txt = if self.export_biesse_no_csv {
                            "Naklejki robocze BiessePrint (bez CSV — uzupełnij pola poniżej):"
                        } else {
                            "Brak CSV — naklejki BiessePrint pominięte (włącz ręcznie dla naklejek roboczych)"
                        };
                        let lbl_col = if self.export_biesse_no_csv { TX_2 } else { WARN };
                        ui.label(RichText::new(lbl_txt).size(FS_SM).color(lbl_col));
                    });
                    if self.export_biesse_no_csv {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Klient:").size(FS_SM).color(TX_3));
                            ui.add(
                                egui::TextEdit::singleline(&mut self.export_manual_client)
                                    .char_limit(MAX_LABEL_FIELD_LEN)
                                    .desired_width(130.0)
                                    .font(FontId::monospace(FS_SM))
                                    .hint_text("np. KOWALSKI"),
                            );
                            ui.label(RichText::new("Nr zlec.:").size(FS_SM).color(TX_3));
                            ui.add(
                                egui::TextEdit::singleline(&mut self.export_manual_order_no)
                                    .char_limit(MAX_LABEL_FIELD_LEN)
                                    .desired_width(82.0)
                                    .font(FontId::monospace(FS_SM))
                                    .hint_text("np. 6950"),
                            );
                            ui.label(RichText::new("Materiał:").size(FS_SM).color(TX_3));
                            ui.add(
                                egui::TextEdit::singleline(&mut self.export_manual_material)
                                    .char_limit(MAX_LABEL_FIELD_LEN)
                                    .desired_width(130.0)
                                    .font(FontId::monospace(FS_SM))
                                    .hint_text("np. BIALA 18"),
                            );
                        });
                    }
                }

                ui.add_space(4.0_f32);
                ui.label(
                    RichText::new(format!(
                        "Do zapisu: {total_files} plików z {sheet_count} płyt."
                    ))
                    .size(FS_MD)
                    .color(TX_3),
                );
            },
            |ui| {
                let cta = format!("Eksportuj {total_files} plików");
                if btn(
                    ui,
                    BtnSpec::primary("dlg_nest_exp_ok", &cta)
                        .icon(Icon::Export)
                        .enabled(sheet_count > 0),
                )
                .clicked()
                {
                    confirm_export = true;
                }
                if btn(ui, BtnSpec::new("dlg_nest_exp_cancel", "Anuluj")).clicked() {
                    cancel_export = true;
                }
            },
        );

        if pick_folder_clicked {
            let mut dlg =
                rfd::FileDialog::new().set_title("Wybierz folder docelowy dla płyt DXF nestingu");
            if let Some(dir) = existing_dir(&self.export_custom_dir) {
                dlg = dlg.set_directory(dir);
            }
            if let Some(chosen) = dlg.pick_folder() {
                self.export_custom_dir = chosen.display().to_string();
                cfg.default_save_dir = self.export_custom_dir.clone();
                *cfg_changed = true;
            }
            return None;
        }

        if confirm_export {
            self.export_modal_open = false;
            let folder = PathBuf::from(self.export_custom_dir.trim());
            match self.export_sheets_to_folder(&folder, cfg) {
                Ok(msg) => {
                    ui_kit::push_toast(ctx, ToastKind::Success, msg.clone());
                    status_out = Some(msg);
                }
                Err(err) if !err.is_empty() => {
                    ui_kit::push_toast(ctx, ToastKind::Error, err.clone());
                    status_out = Some(err);
                }
                _ => {}
            }
        } else if closed || cancel_export {
            self.export_modal_open = false;
        }

        status_out
    }

    fn draw_clipboard_overlay(
        &mut self,
        ctx: &egui::Context,
        canvas_rect: Rect,
        cfg: &AppConfig,
    ) -> Option<String> {
        let mut status_out: Option<String> = None;
        let orange = Color32::from_rgb(235, 138, 36);
        let orange_soft = Color32::from_rgb(248, 178, 92);
        let bg_orange = Color32::from_rgba_unmultiplied(36, 25, 14, 240);

        let anchor_right = canvas_rect.right() - 10.0_f32;
        let anchor_top = canvas_rect.top() + 10.0_f32;

        let mut trigger_repack_active = false;
        let mut trigger_new_sheet = false;
        let mut trigger_pick_idx: Option<usize> = None;

        if self.clipboard_collapsed {
            let pill_w = 132.0_f32;
            egui::Area::new(egui::Id::new("nest_schowek_overlay"))
                .order(Order::Foreground)
                .fixed_pos(Pos2::new(anchor_right - pill_w, anchor_top))
                .show(ctx, |ui| {
                    Frame::NONE
                        .fill(bg_orange)
                        .stroke(Stroke::new(1.4_f32, orange))
                        .inner_margin(Margin::symmetric(10, 6))
                        .show(ui, |ui| {
                            ui.set_width(pill_w - 20.0_f32);
                            let mut expand_clicked = false;
                            ui.horizontal(|ui| {
                                if ui
                                    .add(
                                        egui::Label::new(
                                            RichText::new(format!("Schowek ({})", self.clipboard.len()))
                                                .monospace()
                                                .size(11.0_f32)
                                                .strong()
                                                .color(orange_soft),
                                        )
                                        .sense(Sense::click()),
                                    )
                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                    .clicked()
                                {
                                    expand_clicked = true;
                                }
                                if icon_btn(ui, "schowek_exp_ico", Icon::ChevronDown, 18.0, false, true, Some("Rozwiń Schowek")).clicked() {
                                    expand_clicked = true;
                                }
                            });
                            if expand_clicked {
                                self.clipboard_collapsed = false;
                            }
                        });
                });
            return None;
        }

        let box_w = 286.0_f32;
        let selected_cnt = self.clipboard.iter().filter(|c| c.selected).count();

        egui::Area::new(egui::Id::new("nest_schowek_overlay"))
            .order(Order::Foreground)
            .fixed_pos(Pos2::new(anchor_right - box_w, anchor_top))
            .show(ctx, |ui| {
                Frame::NONE
                    .fill(bg_orange)
                    .stroke(Stroke::new(1.5_f32, orange))
                    .inner_margin(Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_width(box_w - 20.0_f32);
                        ui.spacing_mut().item_spacing.y = 6.0_f32;

                        // Nagłówek Schowka
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("Schowek ({})", self.clipboard.len()))
                                    .monospace()
                                    .size(12.0_f32)
                                    .strong()
                                    .color(orange_soft),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if icon_btn(ui, "schowek_col_ico", Icon::ChevronUp, 20.0, false, true, Some("Zwiń Schowek")).clicked() {
                                        self.clipboard_collapsed = true;
                                    }
                                },
                            );
                        });

                        // Lista formatek w Schowku (nazwa + wymiary)
                        ScrollArea::vertical()
                            .id_salt("nest_schowek_scroll")
                            .max_height(190.0_f32)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.y = 4.0_f32;
                                for (idx, item) in self.clipboard.iter_mut().enumerate() {
                                    ui.horizontal(|ui| {
                                        draw_square_checkbox(
                                            ui,
                                            egui::Id::new(("schowek_chk", idx)),
                                            &mut item.selected,
                                        );
                                        ui.add_sized(
                                            [130.0_f32, 16.0_f32],
                                            egui::Label::new(
                                                RichText::new(&item.name)
                                                    .monospace()
                                                    .size(10.5_f32)
                                                    .color(if item.selected { TX } else { TX_3 }),
                                            )
                                            .truncate(),
                                        );
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                let (pick_rect, _) = ui.allocate_exact_size(
                                                    Vec2::splat(18.0_f32),
                                                    Sense::hover(),
                                                );
                                                let pick_resp = ui
                                                    .interact(
                                                        pick_rect,
                                                        egui::Id::new(("schowek_pick_btn", idx)),
                                                        Sense::click(),
                                                    )
                                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                                    .on_hover_text(
                                                        "Chwyć pod kursor i umieść ręcznie na płycie (R = obrót 90°, Esc = anuluj)",
                                                    );
                                                if pick_resp.hovered() {
                                                    ui.painter().rect_filled(
                                                        pick_rect,
                                                        2.0_f32,
                                                        Color32::from_rgba_unmultiplied(
                                                            235, 138, 36, 56,
                                                        ),
                                                    );
                                                }
                                                draw_cursor_pick_icon(
                                                    ui.painter(),
                                                    pick_rect.center(),
                                                    if pick_resp.hovered() {
                                                        Color32::WHITE
                                                    } else {
                                                        orange_soft
                                                    },
                                                );
                                                if pick_resp.clicked() && !self.is_running {
                                                    trigger_pick_idx = Some(idx);
                                                }

                                                ui.label(
                                                    RichText::new(format!(
                                                        "{}×{}",
                                                        format_num(item.length),
                                                        format_num(item.width)
                                                    ))
                                                    .monospace()
                                                    .size(9.8_f32)
                                                    .color(orange_soft),
                                                );
                                            },
                                        );
                                    });
                                }
                            });

                        // Dolne przyciski akcji
                        let can_act = !self.is_running && selected_cnt > 0;
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0_f32;
                            if btn(
                                ui,
                                BtnSpec::primary("schowek_repack_here", "Dopakuj tu")
                                    .icon(Icon::Play)
                                    .height(26.0)
                                    .min_width(118.0)
                                    .enabled(can_act)
                                    .disabled_reason("Zaznacz przynajmniej jedną pozycję w Schowku")
                                    .tooltip("Dopakuj zaznaczone formatki ze Schowka na otwartą płytę"),
                            )
                            .clicked()
                            {
                                trigger_repack_active = true;
                            }

                            if ui
                                .add_enabled(
                                    can_act,
                                    egui::Button::new(
                                        RichText::new("+ Nowa płyta")
                                            .size(11.0_f32)
                                            .color(orange_soft),
                                    )
                                    .fill(BG_1)
                                    .stroke(Stroke::new(1.0_f32, orange))
                                    .min_size(Vec2::new(112.0_f32, 26.0_f32)),
                                )
                                .on_hover_text(
                                    "Utwórz nową płytę z zaznaczonych formatek w Schowku",
                                )
                                .clicked()
                            {
                                trigger_new_sheet = true;
                            }
                        });
                    });
            });

        if let Some(pick_idx) = trigger_pick_idx {
            if let Some(msg) = self.start_clipboard_carry_from_idx(pick_idx, cfg) {
                status_out = Some(msg);
            }
        } else if trigger_repack_active {
            match self.start_single_sheet_repack(ctx, cfg, Some(self.active_sheet_idx)) {
                Ok(m) => status_out = Some(m),
                Err(e) => status_out = Some(e),
            }
        } else if trigger_new_sheet {
            match self.start_single_sheet_repack(ctx, cfg, None) {
                Ok(m) => status_out = Some(m),
                Err(e) => status_out = Some(e),
            }
        }

        status_out
    }

    fn start_clipboard_carry_from_idx(&mut self, idx: usize, cfg: &AppConfig) -> Option<String> {
        if idx >= self.clipboard.len() {
            return None;
        }
        // Jeśli już niesiemy inną formatkę ze Schowka, odłóż ją najpierw bezpiecznie z powrotem
        self.cancel_clipboard_carry();
        let Some(sheet_ref) = self
            .result
            .as_ref()
            .and_then(|r| r.sheets.get(self.active_sheet_idx))
        else {
            return Some("Najpierw otwórz płytę, na której chcesz położyć formatkę".to_string());
        };

        let part_id = self.clipboard[idx].part_id;
        let Some(part) = self.last_parts_snapshot.get(&part_id).cloned() else {
            return Some("Brak geometrii formatki w pamięci bieżącego nestingu".to_string());
        };
        let Ok(collider) = ManualDragCollider::for_new_part(
            sheet_ref,
            &part,
            &self.last_parts_snapshot,
            cfg.nest_kerf_mm,
        ) else {
            return Some("Nie udało się zainicjować kolizji dla wybranej formatki".to_string());
        };

        let entry = self.clipboard.remove(idx);
        let next_copy = self
            .result
            .as_ref()
            .map(|r| {
                r.sheets
                    .iter()
                    .flat_map(|s| s.placed.iter())
                    .filter(|p| p.part_id == part_id)
                    .map(|p| p.copy_index)
                    .max()
                    .unwrap_or(0)
                    + 1
            })
            .unwrap_or(1);

        let init_center = self
            .cursor_mm
            .unwrap_or((sheet_ref.sheet_length * 0.5, sheet_ref.sheet_width * 0.5));
        let inst = collider.build_instance_centered_at(&part, next_copy, init_center, 0.0);
        let outside = is_center_outside_sheet(inst.label_center, sheet_ref);
        let colliding = collider.collides(inst.tx, inst.ty, inst.rotation_deg, inst.reflected);
        let name = entry.name.clone();

        self.active_drag = None;
        self.ctx_menu_part = None;
        self.ctx_menu_remnant = None;
        self.ctx_menu_canvas_empty = None;
        self.show_unplaced_tab = false;
        self.clipboard_carry = Some(ClipboardCarry {
            entry,
            sheet_idx: self.active_sheet_idx,
            collider,
            instance: inst,
            colliding,
            outside_sheet: outside,
        });

        Some(format!(
            "Wstawianie ze Schowka: {name} (LPM = połóż, R = obrót 90°, Esc/PPM = wróć do Schowka)"
        ))
    }

    fn commit_clipboard_carry_to_sheet(&mut self, cfg: &AppConfig) {
        let Some(carry) = self.clipboard_carry.take() else {
            return;
        };
        if carry.colliding || carry.outside_sheet {
            self.clipboard.push(carry.entry);
            self.clipboard_collapsed = false;
            return;
        }
        self.record_undo("wstawienie formatki ze Schowka");
        let sheet_idx = carry.sheet_idx;
        if let Some(ref mut res) = self.result {
            if let Some(sheet) = res.sheets.get_mut(sheet_idx) {
                sheet.placed.push(carry.instance);
                sheet.used_area_mm2 = sheet.placed.iter().map(|p| p.area_mm2).sum();
                let sheet_area_mm2 = (sheet.sheet_length * sheet.sheet_width).max(1.0);
                sheet.utilization_pct = (sheet.used_area_mm2 / sheet_area_mm2 * 100.0).min(100.0);
                sheet.waste_m2 = ((sheet_area_mm2 - sheet.used_area_mm2).max(0.0)) * 1e-6;
                sheet.mirrored_instances = sheet.placed.iter().filter(|p| p.reflected).count();
                sheet.paired_instances = sheet.placed.iter().filter(|p| p.paired_slant).count();
                sheet.frame_nested_instances =
                    sheet.placed.iter().filter(|p| p.inside_frame).count();
            }
            let total_sheet_area: f64 = res
                .sheets
                .iter()
                .map(|s| s.sheet_length * s.sheet_width)
                .sum::<f64>()
                .max(1.0);
            let total_used: f64 = res.sheets.iter().map(|s| s.used_area_mm2).sum();
            res.total_utilization_pct = (total_used / total_sheet_area * 100.0).min(100.0);
            res.total_waste_m2 = ((total_sheet_area - total_used).max(0.0)) * 1e-6;
        }
        self.refresh_sheet_remnant(sheet_idx, cfg);
    }

    fn draw_unplaced_list(&self, ui: &mut egui::Ui) {
        Frame::NONE
            .fill(BG_CANVAS)
            .inner_margin(Margin::same(24))
            .show(ui, |ui| {
                ui.label(
                    RichText::new("Elementy niezmieszczone na arkuszu")
                        .size(13.0_f32)
                        .strong()
                        .color(WARN),
                );
                ui.add_space(10.0_f32);
                if let Some(ref res) = self.result {
                    for u in &res.unplaced {
                        Frame::NONE
                            .fill(BG_1)
                            .stroke(Stroke::new(1.0_f32, LINE_2))
                            .inner_margin(Margin::symmetric(12, 8))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(format!("{}  (×{})", u.name, u.quantity))
                                            .monospace()
                                            .strong()
                                            .color(TX),
                                    );
                                    ui.label(RichText::new("—").color(TX_3));
                                    ui.label(RichText::new(&u.reason).color(WARN));
                                });
                            });
                        ui.add_space(6.0_f32);
                    }
                }
            });
    }

    fn draw_sheet_canvas(
        &mut self,
        ui: &mut egui::Ui,
        step_panels: &[LoadedStepPanel],
        cfg: &AppConfig,
        occluded_bottom_rect: Option<Rect>,
    ) {
        let available = ui.available_rect_before_wrap();
        let (response, painter) = ui.allocate_painter(available.size(), Sense::click_and_drag());
        let rect = response.rect;

        painter.rect_filled(rect, 0.0_f32, BG_CANVAS);

        // Pływający pasek widoku w prawym dolnym rogu płótna: [% Zoom] [Warstwy 2D] [Etykiety] [Przesuwanie] [Dopasuj]
        let fit_y = occluded_bottom_rect
            .map(|dr| dr.top() - 38.0_f32)
            .unwrap_or(rect.bottom() - 38.0_f32)
            .max(rect.top() + 8.0_f32);
        let fit_rect = Rect::from_min_size(Pos2::new(rect.right() - 38.0_f32, fit_y), Vec2::splat(28.0_f32));
        let move_rect = Rect::from_min_size(Pos2::new(rect.right() - 68.0_f32, fit_y), Vec2::splat(28.0_f32));
        let lbls_rect = Rect::from_min_size(Pos2::new(rect.right() - 98.0_f32, fit_y), Vec2::splat(28.0_f32));
        let lyrs_rect = Rect::from_min_size(Pos2::new(rect.right() - 128.0_f32, fit_y), Vec2::splat(28.0_f32));
        let pct_rect = Rect::from_min_size(Pos2::new(rect.right() - 178.0_f32, fit_y), Vec2::new(46.0_f32, 28.0_f32));
        let in_cix = self.cix.sub_view == NestSubView::CixCut;
        let floating_bar_union = if in_cix {
            Rect::from_min_max(
                Pos2::new(rect.right() - 268.0_f32, fit_y),
                Pos2::new(rect.right() - 10.0_f32, fit_y + 28.0_f32),
            )
        } else {
            fit_rect.union(pct_rect)
        };

        let ptr_in_drawer = response.hover_pos().is_some_and(|p| {
            occluded_bottom_rect.is_some_and(|dr| dr.contains(p))
                || floating_bar_union.contains(p)
        });

        if !self.manual_move_mode
            || self
                .active_drag
                .as_ref()
                .is_some_and(|d| d.sheet_idx != self.active_sheet_idx)
        {
            self.active_drag = None;
        }

        let active_sheet_dims = self
            .result
            .as_ref()
            .and_then(|r| r.sheets.get(self.active_sheet_idx))
            .map(|s| (s.sheet_length, s.sheet_width, s.trim_mm));

        let sheet_l = active_sheet_dims
            .map(|d| d.0)
            .unwrap_or(cfg.nest_sheet_length)
            .max(100.0);
        let sheet_w = active_sheet_dims
            .map(|d| d.1)
            .unwrap_or(cfg.nest_sheet_width)
            .max(100.0);
        let trim_mm = active_sheet_dims
            .map(|d| d.2)
            .unwrap_or(cfg.nest_trim_mm)
            .max(0.0);

        let pad_l = 64.0_f32;
        let pad_r = 46.0_f32;
        let pad_t = 38.0_f32;
        let pad_b = 50.0_f32;

        let usable_w = (rect.width() - pad_l - pad_r).max(80.0_f32);
        let usable_h = (rect.height() - pad_t - pad_b).max(80.0_f32);
        let base_scale = (usable_w / sheet_l as f32)
            .min(usable_h / sheet_w as f32)
            .max(0.01_f32);

        if response.hovered() && !ptr_in_drawer {
            let scroll = ui.input(|i| i.raw_scroll_delta.y);
            if scroll.abs() > 0.1 {
                let old_zoom = self.zoom;
                let factor = if scroll > 0.0 { 1.14_f32 } else { 1.0 / 1.14_f32 };
                let new_zoom = (old_zoom * factor).clamp(0.4, 14.0);
                if let Some(ptr) = response.hover_pos() {
                    let old_scale = base_scale * old_zoom;
                    let new_scale = base_scale * new_zoom;
                    let old_ox = rect.left()
                        + pad_l
                        + (usable_w - sheet_l as f32 * old_scale) * 0.5
                        + self.pan.x;
                    let old_oy_b = rect.top()
                        + pad_t
                        + (usable_h - sheet_w as f32 * old_scale) * 0.5
                        + sheet_w as f32 * old_scale
                        + self.pan.y;
                    let mm_x = (ptr.x - old_ox) / old_scale;
                    let mm_y = (old_oy_b - ptr.y) / old_scale;

                    let base_new_ox =
                        rect.left() + pad_l + (usable_w - sheet_l as f32 * new_scale) * 0.5;
                    let base_new_oy_b = rect.top()
                        + pad_t
                        + (usable_h - sheet_w as f32 * new_scale) * 0.5
                        + sheet_w as f32 * new_scale;
                    self.pan.x = ptr.x - mm_x * new_scale - base_new_ox;
                    self.pan.y = ptr.y + mm_y * new_scale - base_new_oy_b;
                }
                self.zoom = new_zoom;
            }
        }
        if (ui.input(|i| i.key_pressed(Key::F)) && response.hovered() && !ptr_in_drawer)
            || (!ptr_in_drawer && response.double_clicked_by(egui::PointerButton::Middle))
        {
            self.reset_camera();
        }

        // Przesuwanie kamery (ŚPM, Spacja+LPM lub LPM poza trybem przesuwania / edycji wejścia CIX)
        let mmb_drag = response.dragged_by(egui::PointerButton::Middle)
            || (ui.input(|i| i.key_down(Key::Space)) && response.dragged());
        let cix_lead_edit = in_cix && self.cix.lead_in_edit_mode;
        if !ptr_in_drawer
            && (mmb_drag
                || (self.clipboard_carry.is_none()
                    && !self.manual_move_mode
                    && !cix_lead_edit
                    && response.dragged_by(egui::PointerButton::Primary))
                || (self.clipboard_carry.is_none()
                    && self.manual_move_mode
                    && !cix_lead_edit
                    && self.active_drag.is_none()
                    && self.hovered_instance_idx.is_none()
                    && response.dragged_by(egui::PointerButton::Primary)))
        {
            self.pan += response.drag_delta();
        }

        let scale = base_scale * self.zoom;
        let cw_px = sheet_l as f32 * scale;
        let ch_px = sheet_w as f32 * scale;
        let ox_left = rect.left() + pad_l + (usable_w - cw_px) * 0.5 + self.pan.x;
        let oy_top = rect.top() + pad_t + (usable_h - ch_px) * 0.5 + self.pan.y;
        let ox_right = ox_left + cw_px;
        let oy_bottom = oy_top + ch_px;

        let to_screen = |mx: f64, my: f64| -> Pos2 {
            Pos2::new(ox_left + (mx as f32) * scale, oy_bottom - (my as f32) * scale)
        };

        let pointer_pos = response.hover_pos().filter(|_| !ptr_in_drawer);
        let pointer_mm = pointer_pos.map(|p| {
            let mx = ((p.x - ox_left) / scale) as f64;
            let my = ((oy_bottom - p.y) / scale) as f64;
            (mx, my)
        });
        // Odczyt współrzędnych kursora w układzie Biesse .MNO (lewy dolny róg (0,0), Y w górę)
        self.cursor_mm = pointer_mm;

        // Najpierw wyznacz najechaną formatkę i obsłuż interaktywne przesuwanie z jagua-rs!
        self.hovered_instance_idx = None;
        if let Some(sheet_ref) = self
            .result
            .as_ref()
            .and_then(|r| r.sheets.get(self.active_sheet_idx))
        {
            let mut best_hov_area = f64::INFINITY;
            for (inst_idx, inst) in sheet_ref.placed.iter().enumerate() {
                if let Some((mx, my)) = pointer_mm {
                    if point_in_polygon([mx, my], &inst.transformed_contour)
                        && inst.area_mm2 < best_hov_area
                    {
                        best_hov_area = inst.area_mm2;
                        self.hovered_instance_idx = Some(inst_idx);
                    }
                }
            }
        }

        // Przesuwanie i wstawianie formatki chwyconej ze Schowka (ikona kursora)
        let mut carry_handled_click = false;
        if self.clipboard_carry.is_some() && !self.is_running {
            // Jeśli użytkownik przełączył płytę podczas niesienia formatki, przebuduj kolider pod nową płytę
            let need_rebuild = self
                .clipboard_carry
                .as_ref()
                .is_some_and(|c| c.sheet_idx != self.active_sheet_idx);
            if need_rebuild {
                let mut rebuilt_ok = false;
                if let (Some(carry), Some(sheet_ref)) = (
                    self.clipboard_carry.as_mut(),
                    self.result
                        .as_ref()
                        .and_then(|r| r.sheets.get(self.active_sheet_idx)),
                ) {
                    if let Some(part) = self.last_parts_snapshot.get(&carry.entry.part_id) {
                        if let Ok(col) = ManualDragCollider::for_new_part(
                            sheet_ref,
                            part,
                            &self.last_parts_snapshot,
                            cfg.nest_kerf_mm,
                        ) {
                            carry.sheet_idx = self.active_sheet_idx;
                            carry.collider = col;
                            rebuilt_ok = true;
                        }
                    }
                }
                if !rebuilt_ok {
                    self.cancel_clipboard_carry();
                }
            }

            let shift_down = ui.input(|i| i.modifiers.shift);
            if let Some(ref mut carry) = self.clipboard_carry {
                if let Some((mx, my)) = pointer_mm {
                    let dx = mx - carry.instance.label_center[0];
                    let dy = my - carry.instance.label_center[1];
                    let mut ntx = carry.instance.tx + dx;
                    let mut nty = carry.instance.ty + dy;
                    let cur_rot = carry.instance.rotation_deg;
                    carry.collider.apply_pose_to_instance(
                        &mut carry.instance,
                        ntx,
                        nty,
                        cur_rot,
                    );
                    if shift_down {
                        if let Some(sheet_ref) = self
                            .result
                            .as_ref()
                            .and_then(|r| r.sheets.get(carry.sheet_idx))
                        {
                            let (sx, sy) = compute_shift_snap_delta(
                                &carry.instance.transformed_contour,
                                sheet_ref,
                                None,
                                cfg.nest_kerf_mm,
                                20.0,
                            );
                            if (sx.abs() > 1e-4 || sy.abs() > 1e-4)
                                && !carry.collider.collides(
                                    ntx + sx,
                                    nty + sy,
                                    cur_rot,
                                    carry.instance.reflected,
                                )
                            {
                                ntx += sx;
                                nty += sy;
                                carry.collider.apply_pose_to_instance(
                                    &mut carry.instance,
                                    ntx,
                                    nty,
                                    cur_rot,
                                );
                            }
                        }
                    }
                }

                if ui.input(|i| i.key_pressed(Key::R)) && !ptr_in_drawer {
                    let (ntx, nty, nrot) = carry
                        .collider
                        .rotate_90_ccw_unconstrained(&carry.instance);
                    carry
                        .collider
                        .apply_pose_to_instance(&mut carry.instance, ntx, nty, nrot);
                }

                if let Some(sheet_ref) = self
                    .result
                    .as_ref()
                    .and_then(|r| r.sheets.get(carry.sheet_idx))
                {
                    carry.outside_sheet =
                        is_center_outside_sheet(carry.instance.label_center, sheet_ref);
                } else {
                    carry.outside_sheet = true;
                }
                carry.colliding = carry.collider.collides(
                    carry.instance.tx,
                    carry.instance.ty,
                    carry.instance.rotation_deg,
                    carry.instance.reflected,
                );
                ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
            }

            if response.secondary_clicked() && !ptr_in_drawer {
                self.cancel_clipboard_carry();
                carry_handled_click = true;
            } else if response.clicked() && !ptr_in_drawer {
                self.commit_clipboard_carry_to_sheet(cfg);
                carry_handled_click = true;
            }
        }

        if self.manual_move_mode && !self.is_running && self.clipboard_carry.is_none() {
            let mut remnant_dirty_sheet: Option<usize> = None;
            let primary_down = ui.input(|i| i.pointer.primary_down());
            let ctrl_down = ui.input(|i| i.modifiers.ctrl || i.modifiers.command);
            let shift_down = ui.input(|i| i.modifiers.shift);

            if !primary_down {
                if let Some(prev_drag) = self.active_drag.take() {
                    if prev_drag.ghost_mode
                        && (prev_drag.ghost_outside || prev_drag.ghost_colliding)
                    {
                        let _ = self.move_instance_to_clipboard(
                            prev_drag.sheet_idx,
                            prev_drag.inst_idx,
                            cfg,
                        );
                    } else {
                        remnant_dirty_sheet = Some(prev_drag.sheet_idx);
                    }
                }
                self.was_dragging_part = false;
            } else if self.active_drag.is_none()
                && !ptr_in_drawer
                && response.drag_started_by(egui::PointerButton::Primary)
            {
                if let (Some(h_idx), Some((mx, my))) = (self.hovered_instance_idx, pointer_mm) {
                    let mut start_drag_opt: Option<(u64, (f64, f64), ManualDragCollider)> = None;
                    if let Some(sheet_ref) = self
                        .result
                        .as_ref()
                        .and_then(|r| r.sheets.get(self.active_sheet_idx))
                    {
                        let inst = &sheet_ref.placed[h_idx];
                        if !inst.frozen {
                            if let Ok(collider) = ManualDragCollider::new(
                                sheet_ref,
                                h_idx,
                                &self.last_parts_snapshot,
                                cfg.nest_kerf_mm,
                            ) {
                                start_drag_opt = Some((inst.part_id, (mx - inst.tx, my - inst.ty), collider));
                            }
                        }
                    }
                    if let Some((pid, grab_off, collider)) = start_drag_opt {
                        self.record_undo("przesunięcie formatki na płycie");
                        self.selected_part_id = Some(pid);
                        self.active_drag = Some(ActivePartDrag {
                            sheet_idx: self.active_sheet_idx,
                            inst_idx: h_idx,
                            grab_offset_mm: grab_off,
                            collider,
                            blocked_last_frame: false,
                            ghost_mode: ctrl_down,
                            ghost_colliding: false,
                            ghost_outside: false,
                        });
                        self.was_dragging_part = true;
                    }
                }
            }

            // Aktualizacja pozycji w trakcie przeciągania (normalnie jagua-rs, z Ctrl = tryb ducha)
            if let (Some(ref mut drag), Some((mx, my))) = (&mut self.active_drag, pointer_mm) {
                if ctrl_down {
                    drag.ghost_mode = true;
                } else if drag.ghost_mode && !drag.ghost_colliding && !drag.ghost_outside {
                    drag.ghost_mode = false;
                }

                if let Some(sheet_mut) = self
                    .result
                    .as_mut()
                    .and_then(|r| r.sheets.get_mut(drag.sheet_idx))
                {
                    let target_tx = mx - drag.grab_offset_mm.0;
                    let target_ty = my - drag.grab_offset_mm.1;
                    if drag.ghost_mode {
                        let (tx_now, ty_now, rot_now, refl_now, center_now) = {
                            if let Some(inst) = sheet_mut.placed.get_mut(drag.inst_idx) {
                                drag.collider.apply_pose_to_instance(
                                    inst,
                                    target_tx,
                                    target_ty,
                                    inst.rotation_deg,
                                );
                                (
                                    inst.tx,
                                    inst.ty,
                                    inst.rotation_deg,
                                    inst.reflected,
                                    inst.label_center,
                                )
                            } else {
                                (0.0, 0.0, 0.0, false, [0.0, 0.0])
                            }
                        };
                        drag.ghost_outside = is_center_outside_sheet(center_now, sheet_mut);
                        drag.ghost_colliding =
                            drag.collider.collides(tx_now, ty_now, rot_now, refl_now);
                        drag.blocked_last_frame = drag.ghost_colliding;
                        self.hovered_instance_idx = Some(drag.inst_idx);
                    } else if let Some(inst) = sheet_mut.placed.get(drag.inst_idx).cloned() {
                        let (mut snap_dx, mut snap_dy) = (0.0, 0.0);
                        if shift_down {
                            let shift_x = target_tx - inst.tx;
                            let shift_y = target_ty - inst.ty;
                            let cand_contour: Vec<[f64; 2]> = inst
                                .transformed_contour
                                .iter()
                                .map(|p| [p[0] + shift_x, p[1] + shift_y])
                                .collect();
                            (snap_dx, snap_dy) = compute_shift_snap_delta(
                                &cand_contour,
                                sheet_mut,
                                Some(drag.inst_idx),
                                cfg.nest_kerf_mm,
                                20.0,
                            );
                        }
                        let (new_tx, new_ty, blocked) = drag.collider.resolve_move(
                            inst.tx,
                            inst.ty,
                            target_tx + snap_dx,
                            target_ty + snap_dy,
                            inst.rotation_deg,
                            inst.reflected,
                        );
                        if let Some(inst_mut) = sheet_mut.placed.get_mut(drag.inst_idx) {
                            drag.collider.apply_pose_to_instance(
                                inst_mut,
                                new_tx,
                                new_ty,
                                inst_mut.rotation_deg,
                            );
                        }
                        drag.blocked_last_frame = blocked;
                        drag.ghost_colliding = false;
                        drag.ghost_outside = false;
                        self.hovered_instance_idx = Some(drag.inst_idx);
                    }
                }
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            } else if let Some(h_idx) = self.hovered_instance_idx {
                let is_frozen = self
                    .result
                    .as_ref()
                    .and_then(|r| r.sheets.get(self.active_sheet_idx))
                    .and_then(|s| s.placed.get(h_idx))
                    .is_some_and(|i| i.frozen);
                if !is_frozen && !ptr_in_drawer {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
                }
            }

            // Klawisz R obraca formatkę o +90° CCW (z Ctrl / w trybie ducha obraca zawsze swobodnie!)
            if ui.input(|i| i.key_pressed(Key::R)) && !ptr_in_drawer {
                let target_idx = self
                    .active_drag
                    .as_ref()
                    .map(|d| d.inst_idx)
                    .or(self.hovered_instance_idx);
                if let Some(t_idx) = target_idx {
                    let pre_rot_snap = self.snapshot_for_undo();
                    let mut rotated_ok = false;
                    let allow_ghost_rot = self
                        .active_drag
                        .as_ref()
                        .is_some_and(|d| ctrl_down || d.ghost_mode);
                    if let Some(sheet_mut) = self
                        .result
                        .as_mut()
                        .and_then(|r| r.sheets.get_mut(self.active_sheet_idx))
                    {
                        let is_frozen =
                            sheet_mut.placed.get(t_idx).is_some_and(|i| i.frozen);
                        if !is_frozen {
                            if let Ok(col) = ManualDragCollider::new(
                                sheet_mut,
                                t_idx,
                                &self.last_parts_snapshot,
                                cfg.nest_kerf_mm,
                            ) {
                                let rot_pose = if allow_ghost_rot {
                                    Some(col.rotate_90_ccw_unconstrained(&sheet_mut.placed[t_idx]))
                                } else {
                                    col.try_rotate_90_ccw(&sheet_mut.placed[t_idx])
                                };
                                if let Some((ntx, nty, nrot)) = rot_pose {
                                    col.apply_pose_to_instance(
                                        &mut sheet_mut.placed[t_idx],
                                        ntx,
                                        nty,
                                        nrot,
                                    );
                                    rotated_ok = true;
                                    let c_now = sheet_mut.placed[t_idx].label_center;
                                    let refl_now = sheet_mut.placed[t_idx].reflected;
                                    let out_now = is_center_outside_sheet(c_now, sheet_mut);
                                    let col_now = col.collides(ntx, nty, nrot, refl_now);
                                    if let (Some(ref mut drag), Some((mx, my))) =
                                        (&mut self.active_drag, pointer_mm)
                                    {
                                        drag.grab_offset_mm = (mx - ntx, my - nty);
                                        drag.collider = col;
                                        if allow_ghost_rot {
                                            drag.ghost_mode = true;
                                            drag.ghost_outside = out_now;
                                            drag.ghost_colliding = col_now;
                                            drag.blocked_last_frame = col_now;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if rotated_ok {
                        self.pending_undo_records.push(("obrót formatki o 90°".to_string(), pre_rot_snap));
                        if self.active_drag.is_none() {
                            remnant_dirty_sheet = Some(self.active_sheet_idx);
                        }
                    }
                }
            }

            if let Some(dirty_idx) = remnant_dirty_sheet {
                self.refresh_sheet_remnant(dirty_idx, cfg);
            }
        }

        let active_sheet: Option<NestedSheet> = self
            .result
            .as_ref()
            .and_then(|r| r.sheets.get(self.active_sheet_idx))
            .cloned();

        let sheet_rect =
            Rect::from_min_max(Pos2::new(ox_left, oy_top), Pos2::new(ox_right, oy_bottom));

        let custom_sheet_poly = active_sheet
            .as_ref()
            .and_then(|s| s.sheet_contour.as_ref())
            .filter(|c| c.len() >= 3);

        if let Some(sc) = custom_sheet_poly {
            painter.rect_filled(sheet_rect, 0.0_f32, Color32::from_rgb(13, 15, 18));
            draw_dashed_rect(
                &painter,
                sheet_rect,
                Stroke::new(1.0_f32, Color32::from_rgb(52, 60, 68)),
            );
            let s_pts: Vec<Pos2> = sc.iter().map(|p| to_screen(p[0], p[1])).collect();
            painter.add(Shape::closed_line(
                s_pts,
                Stroke::new(1.6_f32, Color32::from_rgb(126, 138, 152)),
            ));
        } else {
            painter.rect_filled(sheet_rect, 0.0_f32, Color32::from_rgb(17, 20, 23));
            painter.rect_stroke(
                sheet_rect,
                0.0_f32,
                Stroke::new(1.4_f32, Color32::from_rgb(92, 102, 112)),
                StrokeKind::Inside,
            );

            if trim_mm > 0.05 && sheet_l > 2.0 * trim_mm && sheet_w > 2.0 * trim_mm {
                let p_min = to_screen(trim_mm, sheet_w - trim_mm);
                let p_max = to_screen(sheet_l - trim_mm, trim_mm);
                let trim_rect = Rect::from_min_max(p_min, p_max);
                draw_dashed_rect(
                    &painter,
                    trim_rect,
                    Stroke::new(1.0_f32, Color32::from_rgb(62, 72, 82)),
                );
            }
        }

        draw_sheet_dimensions(&painter, sheet_l, sheet_w, sheet_rect);

        // Wyraźny punkt bazowy (0, 0) w lewym dolnym rogu płyty (układ Biesse .MNO / DXF: Y w górę)
        let origin_pt = Pos2::new(ox_left, oy_bottom);
        painter.circle_filled(origin_pt, 3.5_f32, Color32::from_rgb(230, 82, 82));
        painter.text(
            origin_pt + Vec2::new(-8.0_f32, 11.0_f32),
            Align2::RIGHT_CENTER,
            "0,0",
            FontId::monospace(9.5_f32),
            Color32::from_rgb(230, 110, 110),
        );

        self.hovered_instance_idx = None;

        if let Some(ref sheet) = active_sheet {
            // Wybieraj najmniejszy (np. wewnętrzny detal w ramie), gdy kursor leży nad ramą
            let mut best_hov_area = f64::INFINITY;
            for (inst_idx, inst) in sheet.placed.iter().enumerate() {
                if let Some((mx, my)) = pointer_mm {
                    if point_in_polygon([mx, my], &inst.transformed_contour)
                        && inst.area_mm2 < best_hov_area
                    {
                        best_hov_area = inst.area_mm2;
                        self.hovered_instance_idx = Some(inst_idx);
                    }
                }
            }

            let hovered_remnant_idx: Option<usize> = if self.hovered_instance_idx.is_none() {
                pointer_mm.and_then(|(mx, my)| {
                    sheet
                        .remnants
                        .iter()
                        .enumerate()
                        .find(|(_, r)| !r.hidden && point_in_polygon([mx, my], &r.contour))
                        .map(|(ri, _)| ri)
                })
            } else {
                None
            };

            // Szare zakreskowane resztki aż do granicy płyty (warstwa Resztka)
            for (r_idx, rem) in sheet.remnants.iter().enumerate() {
                if rem.hidden {
                    continue;
                }
                draw_gray_hatched_remnant(
                    &painter,
                    rem,
                    hovered_remnant_idx == Some(r_idx),
                    scale,
                    &to_screen,
                );
            }

            for (inst_idx, inst) in sheet.placed.iter().enumerate() {
                let is_hov = self.hovered_instance_idx == Some(inst_idx);
                let is_sel = self.selected_part_id == Some(inst.part_id);
                let is_enabled = self.is_part_enabled(inst.part_id, step_panels);
                let ghost_drag_state = self
                    .active_drag
                    .as_ref()
                    .filter(|d| d.inst_idx == inst_idx && d.ghost_mode)
                    .map(|d| d.ghost_colliding || d.ghost_outside);

                let pts: Vec<Pos2> = inst
                    .transformed_contour
                    .iter()
                    .map(|p| to_screen(p[0], p[1]))
                    .collect();

                if pts.len() >= 3 {
                    let base_tint = part_color_tint(inst.part_id);
                    let fill_col = if in_cix {
                        if is_hov {
                            Color32::from_rgb(66, 71, 78)
                        } else {
                            Color32::from_rgb(54, 58, 64)
                        }
                    } else if let Some(is_red) = ghost_drag_state {
                        if is_red {
                            Color32::from_rgba_unmultiplied(235, 52, 52, 118)
                        } else {
                            Color32::from_rgba_unmultiplied(
                                base_tint.r(),
                                base_tint.g(),
                                base_tint.b(),
                                24,
                            )
                        }
                    } else if !is_enabled {
                        Color32::from_rgba_unmultiplied(40, 44, 48, 36)
                    } else if is_hov {
                        Color32::from_rgba_unmultiplied(36, 152, 196, 72)
                    } else if inst.frozen {
                        Color32::from_rgba_unmultiplied(46, 178, 102, 46)
                    } else if is_sel {
                        Color32::from_rgba_unmultiplied(24, 128, 168, 56)
                    } else {
                        base_tint
                    };
                    if pts.len() == 4 {
                        painter.add(Shape::convex_polygon(pts.clone(), fill_col, Stroke::NONE));
                    } else {
                        painter.add(Shape::closed_line(
                            pts.clone(),
                            Stroke::new(
                                if ghost_drag_state == Some(true) { 4.2_f32 } else { 3.2_f32 },
                                Color32::from_rgba_unmultiplied(
                                    fill_col.r(),
                                    fill_col.g(),
                                    fill_col.b(),
                                    if ghost_drag_state == Some(true) { 120 } else { 38 },
                                ),
                            ),
                        ));
                    }
                }

                // Warstwy wewnętrzne (ukryte w trybie Rozkrój CIX)
                if self.show_inner_layers && !in_cix {
                    let inner_alpha: u8 = if ghost_drag_state.is_some() { 105 } else { 205 };
                    if let Some(part) = self.last_parts_snapshot.get(&inst.part_id) {
                        let rot_rad = inst.rotation_deg.to_radians();
                        for ent in &part.scene.entities {
                            let lyr = ent.layer();
                            if lyr.eq_ignore_ascii_case("KONTUR")
                                || lyr.eq_ignore_ascii_case("ROZKROJ")
                            {
                                continue;
                            }
                            let aci = ent.color_aci().unwrap_or_else(|| {
                                part.scene
                                    .layers
                                    .iter()
                                    .find(|l| l.name.eq_ignore_ascii_case(lyr))
                                    .map(|l| l.color_aci)
                                    .unwrap_or(7)
                            });
                            let [r, g, b] = aci_to_rgb(aci);
                            let col = Color32::from_rgba_unmultiplied(r, g, b, inner_alpha);
                            let xf_ent = transform_dxf_entity_ex(
                                ent,
                                inst.reflected,
                                rot_rad,
                                inst.tx,
                                inst.ty,
                            );
                            match xf_ent {
                                DxfEntity::Circle { cx, cy, radius, .. } => {
                                    let c = to_screen(cx, cy);
                                    let rad_px = (radius as f32 * scale).max(1.1_f32);
                                    painter.circle_stroke(c, rad_px, Stroke::new(1.05_f32, col));
                                }
                                DxfEntity::ClosedPolyline { vertices, .. } => {
                                    let p_mm = tessellate_dxf_polyline(&vertices, 10.0);
                                    let s_pts: Vec<Pos2> =
                                        p_mm.iter().map(|q| to_screen(q[0], q[1])).collect();
                                    if s_pts.len() >= 2 {
                                        painter.add(Shape::closed_line(
                                            s_pts,
                                            Stroke::new(1.05_f32, col),
                                        ));
                                    }
                                }
                                DxfEntity::OpenPolyline { vertices, .. } => {
                                    let p_mm = tessellate_dxf_open_polyline(&vertices, 10.0);
                                    let s_pts: Vec<Pos2> =
                                        p_mm.iter().map(|q| to_screen(q[0], q[1])).collect();
                                    if s_pts.len() >= 2 {
                                        painter
                                            .add(Shape::line(s_pts, Stroke::new(1.05_f32, col)));
                                    }
                                }
                            }
                        }
                    }
                }

                // Kontur zewnętrzny detalu
                let drag_blocked_here = self
                    .active_drag
                    .as_ref()
                    .is_some_and(|d| d.inst_idx == inst_idx && d.blocked_last_frame);
                let is_dragging_here = self
                    .active_drag
                    .as_ref()
                    .is_some_and(|d| d.inst_idx == inst_idx);

                if pts.len() >= 2 {
                    if let Some(is_red) = ghost_drag_state {
                        let dash_col = if is_red {
                            Color32::from_rgb(255, 76, 76)
                        } else {
                            Color32::from_rgb(255, 162, 48)
                        };
                        draw_dashed_polygon(&painter, &pts, Stroke::new(2.2_f32, dash_col));
                    } else {
                        let stroke = if in_cix {
                            if is_hov {
                                Stroke::new(1.5_f32, Color32::from_rgb(155, 165, 178))
                            } else {
                                Stroke::new(1.0_f32, Color32::from_rgb(92, 98, 108))
                            }
                        } else if drag_blocked_here {
                            Stroke::new(2.4_f32, Color32::from_rgb(255, 146, 48))
                        } else if is_dragging_here {
                            Stroke::new(2.2_f32, ACC_2)
                        } else if is_hov {
                            Stroke::new(2.0_f32, Color32::WHITE)
                        } else if inst.frozen {
                            Stroke::new(1.9_f32, Color32::from_rgb(74, 212, 128))
                        } else if is_sel {
                            Stroke::new(1.8_f32, ACC_2)
                        } else if inst.inside_frame {
                            Stroke::new(1.45_f32, Color32::from_rgb(82, 224, 152))
                        } else {
                            Stroke::new(1.3_f32, Color32::from_rgb(242, 88, 88))
                        };
                        painter.add(Shape::closed_line(pts, stroke));
                    }
                }

                // Etykieta nazwy (ukryta w trybie Rozkrój CIX)
                if self.show_part_labels && !in_cix {
                    let px_w = inst.bbox_w as f32 * scale;
                    let px_h = inst.bbox_h as f32 * scale;
                    if px_w >= 34.0 && px_h >= 16.0 {
                        let c_pos = to_screen(inst.label_center[0], inst.label_center[1]);
                        let short_name = truncate_label(&inst.name, (px_w / 6.8) as usize);
                        let mir_mark = if inst.reflected { " [L]" } else { "" };
                        let lbl = format!("{} #{}{}", short_name, inst.copy_index, mir_mark);
                        let font_sz = (px_h * 0.22).clamp(9.0_f32, 12.0_f32);
                        let lbl_col = if inst.reflected {
                            Color32::from_rgb(252, 214, 138)
                        } else {
                            Color32::from_rgb(232, 238, 242)
                        };
                        let galley =
                            painter.layout_no_wrap(lbl, FontId::monospace(font_sz), lbl_col);
                        let bg_r = Rect::from_center_size(
                            c_pos,
                            galley.size() + Vec2::new(6.0_f32, 3.0_f32),
                        );
                        painter.rect_filled(
                            bg_r,
                            2.0_f32,
                            Color32::from_rgba_unmultiplied(10, 12, 14, 185),
                        );
                        painter.galley(c_pos - galley.size() * 0.5, galley, lbl_col);
                    }
                }
            }

            // Pionowa przerywana linia kompresji Sparrow (podczas fazy Kompresji)
            if self.is_running {
                if let Some(comp_x_mm) = self.live_compression_width_mm {
                    let cx_clamped = comp_x_mm.clamp(0.0, sheet.sheet_length);
                    let p_top = to_screen(cx_clamped, sheet.sheet_width);
                    let p_bot = to_screen(cx_clamped, 0.0);
                    let y0 = p_top.y.min(p_bot.y);
                    let y1 = p_top.y.max(p_bot.y);
                    let dash = 8.0_f32;
                    let gap = 5.0_f32;
                    let mut y = y0;
                    let line_stroke = Stroke::new(1.8_f32, ui_kit::with_alpha(ACC_2, 0.92));
                    while y < y1 {
                        let seg_end = (y + dash).min(y1);
                        painter.line_segment(
                            [Pos2::new(p_top.x, y), Pos2::new(p_top.x, seg_end)],
                            line_stroke,
                        );
                        y += dash + gap;
                    }
                    let lbl = format!("{:.0} mm", cx_clamped);
                    let galley = painter.layout_no_wrap(lbl, FontId::monospace(10.5_f32), PRI_TX);
                    let badge_pos = Pos2::new(p_top.x, y0 - 11.0);
                    let badge_r = Rect::from_center_size(
                        badge_pos,
                        galley.size() + Vec2::new(8.0, 4.0),
                    );
                    painter.rect_filled(badge_r, 0.0_f32, BG_PRI);
                    painter.rect_stroke(
                        badge_r,
                        0.0_f32,
                        Stroke::new(1.0_f32, ACC_2),
                        StrokeKind::Inside,
                    );
                    painter.galley(badge_pos - galley.size() * 0.5, galley, PRI_TX);
                }
            }

            // Rysowanie ducha formatki niesionej pod kursorem ze Schowka
            if let Some(ref carry) = self.clipboard_carry {
                let inst = &carry.instance;
                let pts: Vec<Pos2> = inst
                    .transformed_contour
                    .iter()
                    .map(|p| to_screen(p[0], p[1]))
                    .collect();
                let is_red = carry.colliding || carry.outside_sheet;
                if pts.len() >= 3 {
                    let base_tint = part_color_tint(inst.part_id);
                    let fill_col = if is_red {
                        Color32::from_rgba_unmultiplied(235, 52, 52, 118)
                    } else {
                        Color32::from_rgba_unmultiplied(
                            base_tint.r(),
                            base_tint.g(),
                            base_tint.b(),
                            26,
                        )
                    };
                    if pts.len() == 4 {
                        painter.add(Shape::convex_polygon(pts.clone(), fill_col, Stroke::NONE));
                    } else {
                        painter.add(Shape::closed_line(
                            pts.clone(),
                            Stroke::new(if is_red { 4.2_f32 } else { 3.0_f32 }, fill_col),
                        ));
                    }
                    let dash_col = if is_red {
                        Color32::from_rgb(255, 76, 76)
                    } else {
                        Color32::from_rgb(255, 162, 48)
                    };
                    draw_dashed_polygon(&painter, &pts, Stroke::new(2.2_f32, dash_col));
                }
                let c_pos = to_screen(inst.label_center[0], inst.label_center[1]);
                let hint = if is_red {
                    format!("{} (kolizja → Schowek)", inst.name)
                } else {
                    format!("{} (LPM = połóż · R = obrót)", inst.name)
                };
                let galley = painter.layout_no_wrap(
                    hint,
                    FontId::monospace(10.5_f32),
                    if is_red {
                        Color32::from_rgb(255, 190, 190)
                    } else {
                        Color32::from_rgb(255, 212, 150)
                    },
                );
                let bg_r = Rect::from_center_size(c_pos, galley.size() + Vec2::new(8.0, 4.0));
                painter.rect_filled(bg_r, 2.0_f32, Color32::from_rgba_unmultiplied(12, 14, 16, 210));
                painter.galley(c_pos - galley.size() * 0.5, galley, TX);
            }

            if !carry_handled_click && response.clicked() && !ptr_in_drawer {
                self.ctx_menu_part = None;
                self.ctx_menu_remnant = None;
                if let Some(h_idx) = self.hovered_instance_idx {
                    self.selected_part_id = Some(sheet.placed[h_idx].part_id);
                } else {
                    self.selected_part_id = None;
                }
            }

            if !carry_handled_click && response.secondary_clicked() && !ptr_in_drawer {
                self.exit_manual_move_mode();
                if let (Some(h_idx), Some(pos)) = (self.hovered_instance_idx, pointer_pos) {
                    let inst = &sheet.placed[h_idx];
                    self.selected_part_id = Some(inst.part_id);
                    self.ctx_menu_remnant = None;
                    self.ctx_menu_part = Some((
                        self.active_sheet_idx,
                        h_idx,
                        inst.part_id,
                        inst.name.clone(),
                        inst.frozen,
                        pos,
                    ));
                } else if let (Some(r_idx), Some(pos)) = (hovered_remnant_idx, pointer_pos) {
                    self.ctx_menu_part = None;
                    self.ctx_menu_remnant = Some((self.active_sheet_idx, r_idx, pos));
                } else {
                    self.ctx_menu_part = None;
                    self.ctx_menu_remnant = None;
                    self.ctx_menu_canvas_empty = pointer_pos;
                }
            }

            if response.hovered() && !ptr_in_drawer {
                if self.hovered_instance_idx.is_some() {
                    if self.manual_move_mode {
                        ui_kit::set_hint(ui.ctx(), "Przeciągnij formatkę · R obrót 90° · PPM menu · Esc wyjście");
                    } else {
                        ui_kit::set_hint(ui.ctx(), "PPM menu formatki · R obrót (w trybie przesuwania) · Kółko: zoom");
                    }
                } else if hovered_remnant_idx.is_some() {
                    ui_kit::set_hint(ui.ctx(), "PPM na resztce: Dodaj do Arkuszy lub Ukryj");
                } else {
                    ui_kit::set_hint(ui.ctx(), "Kółko: zoom do kursora · ŚPM / przeciągnij: przesuń · Dwuklik ŚPM / F: dopasuj · PPM: menu");
                }
            }

            if !in_cix {
            if let (Some(pos), Some(h_idx)) = (pointer_pos, self.hovered_instance_idx) {
                let inst = &sheet.placed[h_idx];
                let mut tags = Vec::new();
                if inst.reflected {
                    tags.push("Odbicie lustrzane");
                }
                if inst.paired_slant {
                    tags.push("Sparowany skos");
                }
                if inst.inside_frame {
                    tags.push("Wewnątrz otworu ramy");
                }
                let tag_line = if tags.is_empty() {
                    String::new()
                } else {
                    format!("\nTryb: {}", tags.join(" · "))
                };
                let deg_ccw = inst.rotation_deg.rem_euclid(360.0);
                let tip = format!(
                    "{}  (szt. #{})\nPozycja (lewy dolny, 0,0): X={}  Y={} mm\nObrót (CCW): {:.1}°  ·  Pow.: {:.3} m²{}",
                    inst.name,
                    inst.copy_index,
                    format_num(inst.tx),
                    format_num(inst.ty),
                    deg_ccw,
                    inst.area_mm2 * 1e-6,
                    tag_line
                );
                draw_nest_tooltip(&painter, pos + Vec2::new(14.0, 14.0), &tip);
            } else if let (Some(pos), Some(r_idx)) = (pointer_pos, hovered_remnant_idx) {
                let rem = &sheet.remnants[r_idx];
                let saved_note = if rem.saved_to_stock {
                    " · zapisana w Arkuszach"
                } else {
                    ""
                };
                let tip = format!(
                    "Resztka {}  ({}×{} mm · {:.2} m²{})\nPPM → Dodaj do arkuszy / Ukryj resztkę",
                    rem.code,
                    format_num(rem.bbox_w),
                    format_num(rem.bbox_h),
                    rem.area_mm2 * 1e-6,
                    saved_note
                );
                draw_nest_tooltip(&painter, pos + Vec2::new(14.0, 14.0), &tip);
            }
            }
        } else {
            if response.secondary_clicked() && !ptr_in_drawer {
                self.ctx_menu_canvas_empty = pointer_pos;
            }
            ui_kit::draw_subtle_empty_hint(
                ui,
                sheet_rect,
                "Wybierz formatki po lewej i kliknij Uruchom nesting na dolnym pasku",
                "Obsługiwane przeciąganie i upuszczanie plików .STEP, .DXF oraz folderów tutaj",
            );
        }

        // Wyraźna obwódka płótna w jawnym trybie przesuwania ręcznego
        if self.manual_move_mode {
            painter.rect_stroke(
                rect.shrink(1.0),
                0.0_f32,
                Stroke::new(1.5_f32, ACC_2),
                StrokeKind::Inside,
            );
        }

        if in_cix {
            if let Some(sheet_cloned) = self
                .result
                .as_ref()
                .and_then(|r| r.sheets.get(self.active_sheet_idx))
                .cloned()
            {
                let inputs: Vec<NestInputPart> =
                    self.last_parts_snapshot.values().cloned().collect();
                draw_cix_canvas_overlays(
                    ui,
                    &painter,
                    &response,
                    ptr_in_drawer,
                    &mut self.cix,
                    self.active_sheet_idx,
                    &sheet_cloned,
                    &inputs,
                    cfg,
                    ox_left,
                    oy_bottom,
                    scale,
                );
            }
            let (_bar_u, want_reset) =
                draw_cix_corner_buttons(ui, &painter, rect, fit_y, self.zoom, &mut self.cix);
            if want_reset {
                self.reset_camera();
            }
            return;
        }

        // Pływający pasek widoku w prawym dolnym rogu: [% Zoom] [Warstwy 2D] [Etykiety] [Przesuwanie] [Dopasuj]
        let pct_resp = ui
            .interact(pct_rect, egui::Id::new("nest_zoom_pct_btn"), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text("Aktualne powiększenie — kliknij, aby przywrócić 100%");
        painter.rect_filled(pct_rect, 0.0_f32, if pct_resp.hovered() { BG_3 } else { BG_2 });
        painter.rect_stroke(
            pct_rect,
            0.0_f32,
            Stroke::new(1.0_f32, if pct_resp.hovered() { ACC } else { LINE_2 }),
            StrokeKind::Inside,
        );
        painter.text(
            pct_rect.center(),
            Align2::CENTER_CENTER,
            format!("{:.0}%", self.zoom * 100.0),
            FontId::monospace(FS_XS),
            if (self.zoom - 1.0).abs() > 0.01 { ACC_2 } else { TX_2 },
        );
        if pct_resp.clicked() {
            self.zoom = 1.0;
            self.pan = Vec2::ZERO;
        }

        for (b_rect, b_id, b_ico, b_active, b_tip, kind) in [
            (
                lyrs_rect,
                "nest_tog_inner_lyrs",
                Icon::Grid,
                self.show_inner_layers,
                "Pokaż / ukryj warstwy wierceń i frezowań 2D",
                0u8,
            ),
            (
                lbls_rect,
                "nest_tog_part_lbls",
                Icon::Mirror,
                self.show_part_labels,
                "Pokaż / ukryj etykiety detali i oznaczenie lustra",
                1u8,
            ),
            (
                move_rect,
                "nest_manual_move_btn",
                Icon::MoveArrows,
                self.manual_move_mode,
                "Tryb ręcznego przesuwania formatek (R = obrót 90°, Esc = wyjście)",
                2u8,
            ),
            (
                fit_rect,
                "nest_fit_cam_btn",
                Icon::Fit,
                false,
                "Dopasuj widok arkusza (klawisz F)",
                3u8,
            ),
        ] {
            let b_resp = ui
                .interact(b_rect, egui::Id::new(b_id), Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text(b_tip);
            let b_bg = if b_active {
                BG_PRI
            } else if b_resp.hovered() {
                BG_3
            } else {
                BG_2
            };
            let b_bd = if b_active || b_resp.hovered() {
                ACC_2
            } else {
                LINE_2
            };
            let b_fg = if b_active {
                PRI_TX
            } else if b_resp.hovered() {
                TX
            } else {
                TX_2
            };
            painter.rect_filled(b_rect, 0.0_f32, b_bg);
            painter.rect_stroke(b_rect, 0.0_f32, Stroke::new(1.0_f32, b_bd), StrokeKind::Inside);
            draw_icon(
                &painter,
                b_ico,
                Rect::from_center_size(b_rect.center(), Vec2::splat(13.5_f32)),
                b_fg,
            );
            if b_resp.clicked() {
                match kind {
                    0 => self.show_inner_layers = !self.show_inner_layers,
                    1 => self.show_part_labels = !self.show_part_labels,
                    2 => {
                        if self.manual_move_mode {
                            self.exit_manual_move_mode();
                        } else {
                            self.manual_move_mode = true;
                            self.ctx_menu_part = None;
                            self.ctx_menu_remnant = None;
                        }
                    }
                    _ => self.reset_camera(),
                }
            }
        }
    }
}

/// Rysuje ostrą wektorową ikonę 4-kierunkowego przesuwania (krzyż ze strzałkami) — 100% niezależna od czcionki.
fn draw_move_arrows_icon(painter: &egui::Painter, c: Pos2, col: Color32) {
    let r = 7.5_f32;
    let a = 2.6_f32;
    let st = Stroke::new(1.35_f32, col);
    // Osie X i Y
    painter.line_segment([Pos2::new(c.x - r, c.y), Pos2::new(c.x + r, c.y)], st);
    painter.line_segment([Pos2::new(c.x, c.y - r), Pos2::new(c.x, c.y + r)], st);
    // Groty strzałek (lewo, prawo, góra, dół)
    painter.line_segment([Pos2::new(c.x - r, c.y), Pos2::new(c.x - r + a, c.y - a)], st);
    painter.line_segment([Pos2::new(c.x - r, c.y), Pos2::new(c.x - r + a, c.y + a)], st);
    painter.line_segment([Pos2::new(c.x + r, c.y), Pos2::new(c.x + r - a, c.y - a)], st);
    painter.line_segment([Pos2::new(c.x + r, c.y), Pos2::new(c.x + r - a, c.y + a)], st);
    painter.line_segment([Pos2::new(c.x, c.y - r), Pos2::new(c.x - a, c.y - r + a)], st);
    painter.line_segment([Pos2::new(c.x, c.y - r), Pos2::new(c.x + a, c.y - r + a)], st);
    painter.line_segment([Pos2::new(c.x, c.y + r), Pos2::new(c.x - a, c.y + r - a)], st);
    painter.line_segment([Pos2::new(c.x, c.y + r), Pos2::new(c.x + a, c.y + r - a)], st);
}

fn draw_left_card_tab(
    ui: &mut egui::Ui,
    rect: Rect,
    id_salt: &'static str,
    label: &str,
    active: bool,
    pulsing_warn: bool,
) -> egui::Response {
    let resp = ui
        .interact(rect, egui::Id::new(id_salt), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let hov = resp.hovered();

    let bg = if active {
        BG_1
    } else if hov {
        Color32::from_rgb(26, 30, 34)
    } else {
        BG_0
    };
    ui.painter().rect_filled(rect, 0.0_f32, bg);
    ui.painter().rect_stroke(
        rect,
        0.0_f32,
        Stroke::new(1.0_f32, LINE),
        StrokeKind::Inside,
    );

    if active {
        let accent = if pulsing_warn { WARN } else { ACC_2 };
        ui.painter().line_segment(
            [
                Pos2::new(rect.left() + 1.0, rect.bottom() - 1.0),
                Pos2::new(rect.right() - 1.0, rect.bottom() - 1.0),
            ],
            Stroke::new(2.5_f32, accent),
        );
    }

    let fg = if pulsing_warn {
        WARN
    } else if active {
        Color32::WHITE
    } else if hov {
        TX
    } else {
        TX_2
    };
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(11.5_f32),
        fg,
    );

    resp
}

fn count_modified_advanced_params(cfg: &AppConfig, def: &AppConfig) -> usize {
    let mut n = 0usize;
    if cfg.nest_rotation_mode != def.nest_rotation_mode {
        n += 1;
    }
    if cfg.nest_allow_mirror != def.nest_allow_mirror {
        n += 1;
    }
    if cfg.nest_mirror_skip_asymmetric != def.nest_mirror_skip_asymmetric {
        n += 1;
    }
    if cfg.nest_pair_slanted != def.nest_pair_slanted {
        n += 1;
    }
    if (cfg.nest_pair_min_gain_pct - def.nest_pair_min_gain_pct).abs() > 1e-4 {
        n += 1;
    }
    if cfg.nest_fill_frame_holes != def.nest_fill_frame_holes {
        n += 1;
    }
    if (cfg.nest_min_hole_dim_mm - def.nest_min_hole_dim_mm).abs() > 1e-4 {
        n += 1;
    }
    if cfg.nest_workers != def.nest_workers {
        n += 1;
    }
    if (cfg.nest_simplify_tol - def.nest_simplify_tol).abs() > 1e-6 {
        n += 1;
    }
    if cfg.nest_explore_pct != def.nest_explore_pct {
        n += 1;
    }
    if cfg.nest_rng_seed != def.nest_rng_seed {
        n += 1;
    }
    if cfg.nest_detect_remnants != def.nest_detect_remnants {
        n += 1;
    }
    if (cfg.nest_min_remnant_dim_mm - def.nest_min_remnant_dim_mm).abs() > 1e-4 {
        n += 1;
    }
    if cfg.nest_group_by_material != def.nest_group_by_material {
        n += 1;
    }
    n
}

fn sheet_preset_short_name(l: f64, w: f64) -> Option<&'static str> {
    for (name, pl, pw) in [
        ("Meblowa", 2800.0, 2070.0),
        ("OSB/Sklejka", 2500.0, 1250.0),
        ("MDF", 2440.0, 1220.0),
        ("HPL", 3050.0, 1300.0),
        ("Połówka", 2070.0, 1400.0),
    ] {
        if (l - pl).abs() < 0.5 && (w - pw).abs() < 0.5 {
            return Some(name);
        }
    }
    None
}

fn draw_adv_card(
    ui: &mut egui::Ui,
    title: &str,
    master_switch: Option<(&str, &mut bool, bool)>,
    changed: &mut bool,
    add_contents: impl FnOnce(&mut egui::Ui, &mut bool, bool),
) {
    Frame::NONE
        .fill(Color32::TRANSPARENT)
        .stroke(Stroke::NONE)
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
            let mut master_on = true;
            ui.horizontal(|ui| {
                ui.label(RichText::new(title).size(FS_XS).strong().color(ACC_2));
                if let Some((sw_id, val, en)) = master_switch {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if switch(ui, sw_id, val, en) {
                            *changed = true;
                        }
                    });
                    master_on = *val;
                }
            });
            add_contents(ui, changed, master_on);
        });
}

#[allow(clippy::too_many_arguments)]
fn draw_adv_num_row(
    ui: &mut egui::Ui,
    id_salt: &str,
    label: &str,
    value: &mut f64,
    range: std::ops::RangeInclusive<f64>,
    speed: f64,
    decimals: usize,
    unit: &str,
    default_val: f64,
    enabled: bool,
    changed: &mut bool,
) {
    let is_diff = (*value - default_val).abs() > 1e-5;
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(label)
                .size(FS_SM)
                .color(if enabled { TX_2 } else { TX_3 }),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if icon_btn(
                ui,
                &format!("{id_salt}_rst"),
                Icon::Reset,
                22.0,
                false,
                enabled && is_diff,
                Some("Przywróć wartość domyślną"),
            )
            .clicked()
            {
                *value = default_val;
                *changed = true;
            }
            if num_field_f64(
                ui,
                id_salt,
                value,
                range,
                speed,
                decimals,
                unit,
                None,
                82.0,
                24.0,
                enabled,
            ) {
                *changed = true;
            }
        });
    });
}

/// Przycisk przełącznika trybu Nesting umieszczany po prawej stronie górnego paska narzędzi (wektorowy, bez emoji).
pub fn draw_toolbar_nesting_toggle(
    ui: &mut egui::Ui,
    active: bool,
    is_running: bool,
) -> egui::Response {
    let label = if is_running {
        "Nesting (liczy…)"
    } else {
        "Nesting 2D"
    };
    btn(
        ui,
        BtnSpec::new("toolbar_nesting_toggle", label)
            .icon(if is_running { Icon::Refresh } else { Icon::Grid })
            .variant(if active {
                BtnVariant::Success
            } else {
                BtnVariant::Secondary
            })
            .active(active)
            .height(28.0)
            .min_width(114.0)
            .hint("F8 · przełącz między edycją pojedynczej formatki a rozkrojem płyt 2D"),
    )
}

fn draw_left_card_tab_clean(
    ui: &mut egui::Ui,
    rect: Rect,
    id_salt: &'static str,
    label: &str,
    active: bool,
    pulsing_warn: bool,
) -> egui::Response {
    let resp = ui
        .interact(rect, egui::Id::new(id_salt), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let hov_t = ui.ctx().animate_bool_with_time(
        egui::Id::new(id_salt).with("thov"),
        resp.hovered() && !active,
        0.12,
    );
    let bg = if active {
        BG_1
    } else {
        lerp_color(BG_0, BG_3, hov_t)
    };
    ui.painter().rect_filled(rect, 0.0_f32, bg);
    ui.painter().rect_stroke(
        rect,
        0.0_f32,
        Stroke::new(1.0_f32, LINE),
        StrokeKind::Inside,
    );
    let fg = if pulsing_warn {
        WARN
    } else if active {
        Color32::WHITE
    } else {
        lerp_color(TX_2, TX, hov_t)
    };
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(FS_MD),
        fg,
    );
    resp
}

fn draw_compact_search_box(
    ui: &mut egui::Ui,
    id_salt: &str,
    query: &mut String,
    hint: &str,
) {
    let avail = ui.available_width().max(48.0);
    let has_txt = !query.is_empty();
    let te_w = if has_txt { (avail - 22.0).max(32.0) } else { avail };
    ui.add_sized(
        [te_w, 24.0],
        egui::TextEdit::singleline(query)
            .id_salt(id_salt)
            .hint_text(hint)
            .font(FontId::proportional(FS_SM)),
    );
    if has_txt
        && icon_btn(
            ui,
            &format!("{id_salt}_clr"),
            Icon::Close,
            20.0,
            false,
            true,
            Some("Wyczyść filtr"),
        )
        .clicked()
    {
        query.clear();
    }
}

fn load_step_into_vec_dialog(
    step_panels: &mut Vec<LoadedStepPanel>,
    cfg: &AppConfig,
    pick_folder: bool,
) -> Option<String> {
    let paths: Vec<PathBuf> = if pick_folder {
        let mut dlg = rfd::FileDialog::new().set_title("Wybierz folder z plikami .STEP / .STP");
        if let Some(dir) = existing_dir(&cfg.default_open_dir) {
            dlg = dlg.set_directory(dir);
        }
        let folder = dlg.pick_folder()?;
        let mut out = Vec::new();
        if let Ok(entries) = fs::read_dir(&folder) {
            for e in entries.flatten() {
                let p = e.path();
                if p.is_file()
                    && p.extension()
                        .and_then(|s| s.to_str())
                        .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "step" | "stp"))
                {
                    out.push(p);
                }
            }
        }
        out.sort();
        out
    } else {
        let mut dlg = rfd::FileDialog::new()
            .set_title("Wybierz pliki .STEP / .STP")
            .add_filter("STEP 3D CAD (*.step, *.stp)", &["step", "stp", "STEP", "STP"]);
        if let Some(dir) = existing_dir(&cfg.default_open_dir) {
            dlg = dlg.set_directory(dir);
        }
        dlg.pick_files()?
    };

    if paths.is_empty() {
        return Some("Nie znaleziono plików .step / .stp".to_string());
    }
    let opts = cfg.to_convert_options();
    let mut added = 0usize;
    for p in &paths {
        if let Ok(panel) = nanxing_core::load_step_panel(p, &opts) {
            step_panels.push(panel);
            added += 1;
        }
    }
    Some(format!("Dodano {added} formatek STEP do rozkroju"))
}

#[derive(Default)]
struct TileActions {
    clicked_tile: bool,
    cycle_grain: bool,
    toggle_rot: bool,
    toggle_mirror: bool,
    toggle_freeze: bool,
    open_ppm: Option<Pos2>,
}

fn fmt_pl_2(val: f64) -> String {
    let v = if val.abs() < 1e-6 { 0.0 } else { val };
    format!("{v:.2}").replace('.', ",")
}

#[allow(clippy::too_many_arguments)]
fn draw_group_header_row(
    ui: &mut egui::Ui,
    grp_key: &str,
    row_outer_w: f32,
    cnt: usize,
    pcs: usize,
    area_m2: f64,
    on_cnt: usize,
    collapsed: bool,
) -> (Rect, bool, bool) {
    let (gr, _) = ui.allocate_exact_size(Vec2::new(row_outer_w, 26.0), Sense::hover());
    let (clicked_hdr, clicked_eye) =
        paint_group_header_in_rect(ui, gr, grp_key, cnt, pcs, area_m2, on_cnt, collapsed, false);
    (gr, clicked_hdr, clicked_eye)
}

#[allow(clippy::too_many_arguments)]
fn paint_sticky_group_header(
    ui: &mut egui::Ui,
    rect: Rect,
    grp_key: &str,
    cnt: usize,
    pcs: usize,
    area_m2: f64,
    on_cnt: usize,
    collapsed: bool,
) -> (bool, bool) {
    paint_group_header_in_rect(ui, rect, grp_key, cnt, pcs, area_m2, on_cnt, collapsed, true)
}

#[allow(clippy::too_many_arguments)]
fn paint_group_header_in_rect(
    ui: &mut egui::Ui,
    gr: Rect,
    grp_key: &str,
    cnt: usize,
    pcs: usize,
    area_m2: f64,
    on_cnt: usize,
    collapsed: bool,
    is_sticky: bool,
) -> (bool, bool) {
    let id_base = egui::Id::new(("nest_gh", grp_key, is_sticky));
    let eye_r = Rect::from_center_size(Pos2::new(gr.right() - 18.0, gr.center().y), Vec2::new(24.0, 22.0));
    let hdr_r = Rect::from_min_max(gr.left_top(), Pos2::new(eye_r.left() - 2.0, gr.bottom()));

    let hdr_resp = ui.interact(hdr_r, id_base.with("hdr"), Sense::click());
    let eye_resp = ui.interact(eye_r, id_base.with("eye"), Sense::click());

    if ui.is_rect_visible(gr) {
        let p = ui.painter();
        p.rect_filled(gr, 0.0_f32, BG_3);
        p.line_segment(
            [gr.left_bottom(), gr.right_bottom()],
            Stroke::new(1.0_f32, LINE_2),
        );

        // Chevron (obrót -90° przy zwinięciu)
        let ch_center = Pos2::new(gr.left() + 14.0, gr.center().y);
        let ch_r = Rect::from_center_size(ch_center, Vec2::splat(13.0));
        draw_icon(
            p,
            if collapsed {
                Icon::ChevronRight
            } else {
                Icon::ChevronDown
            },
            ch_r,
            TX_3,
        );

        let title_gal = p.layout_no_wrap(
            grp_key.to_string(),
            FontId::monospace(12.0_f32),
            TX,
        );
        let tx_x = gr.left() + 26.0;
        p.galley(
            Pos2::new(tx_x, gr.center().y - title_gal.size().y * 0.5),
            title_gal.clone(),
            TX,
        );

        let meta_txt = format!(
            "{cnt} form. · {pcs} szt · {} m² · {on_cnt}/{cnt} wł.",
            fmt_pl_2(area_m2)
        );
        let meta_x = tx_x + title_gal.size().x + 8.0;
        let max_meta_w = (eye_r.left() - meta_x - 4.0).max(0.0);
        if max_meta_w > 12.0 {
            let clip_p = p.with_clip_rect(Rect::from_min_max(
                Pos2::new(meta_x, gr.top()),
                Pos2::new(eye_r.left() - 4.0, gr.bottom()),
            ));
            clip_p.text(
                Pos2::new(meta_x, gr.center().y),
                Align2::LEFT_CENTER,
                meta_txt,
                FontId::monospace(FS_SM),
                TX_2,
            );
        }

        // Ikona oka w prawym rogu nagłówka
        if eye_resp.hovered() {
            p.rect_filled(eye_r, 0.0_f32, Color32::from_rgb(38, 40, 44));
        }
        let eye_col = if eye_resp.hovered() {
            TX
        } else if on_cnt > 0 {
            ACC_2
        } else {
            TX_3
        };
        draw_icon(
            p,
            Icon::Eye,
            Rect::from_center_size(eye_r.center(), Vec2::splat(14.0)),
            eye_col,
        );
    }

    if hdr_resp.hovered() || eye_resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        ui_kit::set_hint(
            ui.ctx(),
            "Klik: zwiń/rozwiń grupę · oko: włącz/wyłącz całą grupę",
        );
    }

    (hdr_resp.clicked(), eye_resp.clicked())
}

fn draw_dashed_closed_poly(painter: &egui::Painter, pts: &[Pos2], stroke: Stroke, dash: f32, gap: f32) {
    if pts.len() < 2 {
        return;
    }
    let period = (dash + gap).max(1.0);
    for i in 0..pts.len() {
        let a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        let dir = b - a;
        let len = dir.length();
        if len < 0.5 {
            continue;
        }
        let u = dir / len;
        let mut t = 0.0_f32;
        while t < len {
            let t_end = (t + dash).min(len);
            painter.line_segment([a + u * t, a + u * t_end], stroke);
            t += period;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_kafelek_d_preview(
    painter: &egui::Painter,
    rect: Rect,
    part_id: u64,
    pts: &[[f64; 2]],
    inner_holes: &[Vec<[f64; 2]>],
    grain: GrainDirection,
    enabled: bool,
    opacity: f32,
    cutout_bg: Color32,
) {
    if pts.len() < 3 {
        return;
    }
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for p in pts {
        min_x = min_x.min(p[0]);
        max_x = max_x.max(p[0]);
        min_y = min_y.min(p[1]);
        max_y = max_y.max(p[1]);
    }
    let dx = (max_x - min_x).max(1.0);
    let dy = (max_y - min_y).max(1.0);
    let s = rect.width().min(rect.height());
    let sc = ((0.84 * s) / dx as f32).min((0.84 * s) / dy as f32);
    let w = dx as f32 * sc;
    let h = dy as f32 * sc;
    let ox = rect.center().x - w * 0.5;
    let oy_top = rect.center().y - h * 0.5;
    let oy_bot = rect.center().y + h * 0.5;

    let map_pt = |p: &[f64; 2]| -> Pos2 {
        Pos2::new(
            ox + ((p[0] - min_x) as f32) * sc,
            oy_bot - ((p[1] - min_y) as f32) * sc,
        )
    };

    let screen_pts: Vec<Pos2> = pts.iter().map(map_pt).collect();
    let (fill_col, stroke_col) = if enabled {
        let col = part_color_solid(part_id);
        (
            ui_kit::with_alpha(col, 0.34 * opacity),
            ui_kit::with_alpha(col, opacity),
        )
    } else {
        let gray = Color32::from_rgb(86, 90, 96);
        (
            ui_kit::with_alpha(gray, 0.22 * opacity.max(0.35)),
            ui_kit::with_alpha(gray, 0.72 * opacity.max(0.35)),
        )
    };

    // Wypełnienie kształtu (wielokąt wypukły lub triangulacja wachlarzowa od środka ciężkości)
    if screen_pts.len() >= 3 {
        painter.add(Shape::convex_polygon(
            screen_pts.clone(),
            fill_col,
            Stroke::NONE,
        ));
    }

    // Strzałka usłojenia w kolorze tła kafelka — wygląda jak wycięcie w podglądzie kształtu
    if grain != GrainDirection::None && w > 8.0 && h > 8.0 {
        let cx = ox + w * 0.5;
        let cy = oy_top + h * 0.5;
        let (along, cross) = match grain {
            GrainDirection::Length => (w, h),
            GrainDirection::Width => (h, w),
            GrainDirection::None => (0.0, 0.0),
        };
        let arrow_len = (along * 0.62).min((cross * 1.5).max(10.0)).min((along - 4.0).max(4.0));
        let head_w = (cross * 0.48).min(arrow_len * 0.72).max(4.0).min((cross - 3.0).max(3.0));
        let shaft_w = (head_w * 0.38).max(1.8);
        let head_len = (arrow_len * 0.40).max(3.0);

        let a_start = -arrow_len * 0.5;
        let a_end = arrow_len * 0.5;
        let a_neck = a_end - head_len;
        let b_shaft = shaft_w * 0.5;
        let b_head = head_w * 0.5;

        let map_arrow = |a: f32, b: f32| -> Pos2 {
            match grain {
                GrainDirection::Length => Pos2::new(cx + a, cy + b),
                GrainDirection::Width => Pos2::new(cx + b, cy - a),
                GrainDirection::None => Pos2::new(cx, cy),
            }
        };

        let shaft = vec![
            map_arrow(a_start, -b_shaft),
            map_arrow(a_neck, -b_shaft),
            map_arrow(a_neck, b_shaft),
            map_arrow(a_start, b_shaft),
        ];
        let head = vec![
            map_arrow(a_neck, -b_head),
            map_arrow(a_end, 0.0),
            map_arrow(a_neck, b_head),
        ];
        painter.add(Shape::convex_polygon(shaft, cutout_bg, Stroke::NONE));
        painter.add(Shape::convex_polygon(head, cutout_bg, Stroke::NONE));
    }

    // Obrys główny: 2.2 px ciągły (wygaszony przez opacity dla wyłączonych)
    let main_stroke = Stroke::new(2.2_f32, stroke_col);
    painter.add(Shape::closed_line(screen_pts, main_stroke));

    // Otwory wewnętrzne (fill = kolor tła kafelka, stroke 1.5 px w kolorze formatki)
    for hole in inner_holes {
        if hole.len() >= 3 {
            let h_pts: Vec<Pos2> = hole.iter().map(map_pt).collect();
            painter.add(Shape::convex_polygon(
                h_pts.clone(),
                cutout_bg,
                Stroke::NONE,
            ));
            painter.add(Shape::closed_line(h_pts, Stroke::new(1.5_f32, stroke_col)));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_rail_slot(
    ui: &mut egui::Ui,
    id: egui::Id,
    rect: Rect,
    icon: Icon,
    active_col: Option<Color32>,
    enabled: bool,
    opacity: f32,
    hint: &str,
) -> bool {
    if !enabled {
        if ui.is_rect_visible(rect) {
            draw_icon(
                ui.painter(),
                icon,
                Rect::from_center_size(rect.center(), Vec2::splat(13.5)),
                Color32::from_rgb(48, 52, 56),
            );
        }
        return false;
    }

    let resp = ui.interact(rect, id, Sense::click());
    let hov = resp.hovered();
    if hov {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        ui_kit::set_hint(ui.ctx(), hint);
    }
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        if hov {
            p.rect_filled(rect, 0.0_f32, BG_3);
        }
        let col = if hov {
            ui_kit::with_alpha(TX, opacity.max(0.85))
        } else if let Some(ac) = active_col {
            ui_kit::with_alpha(ac, opacity)
        } else {
            ui_kit::with_alpha(TX_3, opacity)
        };
        draw_icon(
            p,
            icon,
            Rect::from_center_size(rect.center(), Vec2::splat(13.5)),
            col,
        );
    }
    resp.clicked()
}

fn draw_qty_badge(
    ui: &mut egui::Ui,
    id: egui::Id,
    pvw_rect: Rect,
    quantity: &mut usize,
    enabled: bool,
    opacity: f32,
) {
    let txt = format!("×{}", *quantity);
    let font = FontId::monospace(11.0_f32);
    let text_w = ui
        .painter()
        .layout_no_wrap(txt.clone(), font.clone(), Color32::WHITE)
        .size()
        .x;
    let bw = (text_w + 12.0).max(28.0);
    let bh = 20.0_f32;
    let br = Rect::from_min_size(
        Pos2::new(pvw_rect.right() - bw - 5.0, pvw_rect.bottom() - bh - 5.0),
        Vec2::new(bw, bh),
    );

    if !enabled {
        if ui.is_rect_visible(br) {
            let p = ui.painter();
            p.rect_filled(br, 0.0_f32, Color32::from_rgb(28, 30, 34));
            p.text(
                br.center(),
                Align2::CENTER_CENTER,
                txt,
                font,
                Color32::from_rgb(82, 86, 92),
            );
        }
        return;
    }

    let edit_id = id.with("q_edit");
    let buf_id = id.with("q_buf");
    let drag_start_id = id.with("q_drag_start");
    let is_editing = ui
        .ctx()
        .data_mut(|d| d.get_temp::<bool>(edit_id).unwrap_or(false));

    if is_editing {
        let mut buf = ui
            .ctx()
            .data_mut(|d| d.get_temp::<String>(buf_id).unwrap_or_else(|| quantity.to_string()));
        let edit_r = Rect::from_min_size(
            Pos2::new(pvw_rect.right() - 44.0 - 5.0, pvw_rect.bottom() - bh - 5.0),
            Vec2::new(44.0, bh),
        );
        let mut close_edit = false;
        let mut child_ui = ui.new_child(egui::UiBuilder::new().max_rect(edit_r));
        let te = child_ui.add_sized(
            edit_r.size(),
            egui::TextEdit::singleline(&mut buf)
                .id(id.with("q_te"))
                .font(FontId::monospace(11.0)),
        );
        if !te.has_focus() && !child_ui.input(|i| i.pointer.any_pressed()) {
            te.request_focus();
        }
        if child_ui.input(|i| i.key_pressed(Key::Enter)) {
            if let Ok(v) = buf.trim().parse::<usize>() {
                *quantity = v.clamp(1, 999);
            }
            close_edit = true;
        } else if child_ui.input(|i| i.key_pressed(Key::Escape)) || te.lost_focus() {
            if !child_ui.input(|i| i.key_pressed(Key::Escape)) {
                if let Ok(v) = buf.trim().parse::<usize>() {
                    *quantity = v.clamp(1, 999);
                }
            }
            close_edit = true;
        }
        ui.ctx().data_mut(|d| {
            d.insert_temp(buf_id, buf);
            if close_edit {
                d.insert_temp(edit_id, false);
            }
        });
        return;
    }

    let resp = ui.interact(br, id.with("q_badge"), Sense::click_and_drag());
    if resp.hovered() || resp.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        ui_kit::set_hint(ui.ctx(), "Ilość: przeciągnij w bok lub kółko (dwuklik = wpisz)");
    }

    if resp.double_clicked() {
        ui.ctx().data_mut(|d| {
            d.insert_temp(edit_id, true);
            d.insert_temp(buf_id, quantity.to_string());
        });
    } else if resp.drag_started() {
        let px = ui.input(|i| i.pointer.interact_pos().map(|p| p.x).unwrap_or(0.0));
        ui.ctx()
            .data_mut(|d| d.insert_temp(drag_start_id, (px, *quantity)));
    } else if resp.dragged() {
        if let Some((sx, sv)) = ui
            .ctx()
            .data_mut(|d| d.get_temp::<(f32, usize)>(drag_start_id))
        {
            if let Some(cx) = ui.input(|i| i.pointer.interact_pos().map(|p| p.x)) {
                let delta = ((cx - sx) / 6.0).round() as isize;
                *quantity = (sv as isize + delta).clamp(1, 999) as usize;
            }
        }
    } else if resp.hovered() {
        let scroll_y = ui.input(|i| i.raw_scroll_delta.y);
        if scroll_y.abs() > 0.1 {
            let delta: isize = if scroll_y > 0.0 { 1 } else { -1 };
            *quantity = (*quantity as isize + delta).clamp(1, 999) as usize;
        }
    }

    if ui.is_rect_visible(br) {
        let p = ui.painter();
        let bg = if enabled {
            if resp.hovered() || resp.dragged() {
                ACC_2
            } else {
                ACC
            }
        } else {
            ui_kit::with_alpha(LINE_2, opacity.max(0.75))
        };
        p.rect_filled(br, 0.0_f32, bg);
        p.text(
            br.center(),
            Align2::CENTER_CENTER,
            txt,
            font,
            ui_kit::with_alpha(Color32::WHITE, opacity.max(0.75)),
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_nest_part_row_modern(
    ui: &mut egui::Ui,
    id_salt: impl std::hash::Hash,
    part_id: u64,
    row_outer_w: f32,
    enabled: bool,
    name: &str,
    source_tag: &str,
    is_dxf: bool,
    length: f64,
    width: f64,
    thickness: f64,
    area_m2_one: f64,
    outline_pts: &[[f64; 2]],
    inner_holes: &[Vec<[f64; 2]>],
    quantity: &mut usize,
    grain: GrainDirection,
    rot_allowed: bool,
    mirror_allowed: bool,
    is_frozen: bool,
    placement_info: Option<&(usize, Vec<usize>)>,
    actions: &mut TileActions,
) {
    let row_id = ui.make_persistent_id(id_salt);
    let row_h = 112.0_f32;
    let (r, bg_resp) = ui.allocate_exact_size(Vec2::new(row_outer_w, row_h), Sense::click());

    let is_row_hovered = ui.rect_contains_pointer(r);
    let hov_t = ui
        .ctx()
        .animate_bool_with_time(row_id.with("rhov_a"), is_row_hovered, 0.12);
    let target_op = if enabled {
        1.0_f32
    } else if is_row_hovered {
        0.44_f32
    } else {
        0.26_f32
    };
    let opacity = ui
        .ctx()
        .animate_value_with_time(row_id.with("op_a"), target_op, 0.15);

    let row_bg = if enabled {
        lerp_color(BG_1, BG_2, hov_t)
    } else {
        lerp_color(BG_0, Color32::from_rgb(19, 20, 22), hov_t)
    };

    // 3-kolumnowy układ: 1fr (tekst) | 30 px (szyna) | 100 px (podgląd)
    let pvw_w = 100.0_f32;
    let rail_w = 30.0_f32;
    let pvw_rect = Rect::from_min_max(
        Pos2::new((r.right() - pvw_w).max(r.left() + 120.0), r.top()),
        r.right_bottom(),
    );
    let rail_rect = Rect::from_min_max(
        Pos2::new((pvw_rect.left() - rail_w).max(r.left() + 90.0), r.top()),
        Pos2::new(pvw_rect.left(), r.bottom()),
    );
    let tx_rect = Rect::from_min_max(
        Pos2::new(r.left() + 12.0, r.top() + 8.0),
        Pos2::new((rail_rect.left() - 4.0).max(r.left() + 60.0), r.bottom() - 8.0),
    );

    if ui.is_rect_visible(r) {
        let p = ui.painter();
        p.rect_filled(r, 0.0_f32, row_bg);
        // Wyraźna linia separująca (1.5 px, jaśniejsza od tła) między kolejnymi kafelkami
        p.line_segment(
            [
                Pos2::new(r.left(), r.bottom() - 0.75),
                Pos2::new(r.right(), r.bottom() - 0.75),
            ],
            Stroke::new(1.5_f32, Color32::from_rgb(50, 54, 58)),
        );

        // Tło i pionowe linie szyny (30 px)
        p.rect_filled(
            rail_rect,
            0.0_f32,
            Color32::from_rgba_unmultiplied(0, 0, 0, 46),
        );
        p.line_segment(
            [rail_rect.left_top(), rail_rect.left_bottom()],
            Stroke::new(1.0_f32, LINE),
        );
        p.line_segment(
            [rail_rect.right_top(), rail_rect.right_bottom()],
            Stroke::new(1.0_f32, LINE),
        );
    }

    // ── KOLUMNA 1: Tekst (.tx) — malowana bezpośrednio na painterze (bez modyfikacji kursora listy!) ──
    if ui.is_rect_visible(tx_rect) {
        let clip_p = ui.painter().with_clip_rect(tx_rect);
        let x0 = tx_rect.left();

        // 1. Nazwa (lewy górny róg, 11.5 px mono, przekreślona gdy wyłączona)
        let nm_y = tx_rect.top() + 8.0;
        let nm_col = ui_kit::with_alpha(TX, opacity);
        let nm_gal = clip_p.layout_no_wrap(name.to_string(), FontId::monospace(FS_MD), nm_col);
        let nm_w = nm_gal.size().x.min(tx_rect.width());
        clip_p.galley(
            Pos2::new(x0, nm_y - nm_gal.size().y * 0.5),
            nm_gal,
            nm_col,
        );
        if !enabled {
            clip_p.line_segment(
                [Pos2::new(x0, nm_y), Pos2::new(x0 + nm_w, nm_y)],
                Stroke::new(1.0_f32, ui_kit::with_alpha(TX_3, opacity.max(0.75))),
            );
        }

        // 2. Wymiar (11 px mono, tx2)
        let dm_y = tx_rect.top() + 27.0;
        clip_p.text(
            Pos2::new(x0, dm_y),
            Align2::LEFT_CENTER,
            format!(
                "{}×{}×{} mm",
                format_num(length),
                format_num(width),
                format_num(thickness),
            ),
            FontId::monospace(11.0_f32),
            ui_kit::with_alpha(TX_2, opacity),
        );

        // 3. Powierzchnia sztuki i razem (10 px mono)
        let mt_y = tx_rect.top() + 45.0;
        let total_area = area_m2_one * (*quantity as f64);
        let prefix_col = ui_kit::with_alpha(TX_2, opacity);
        let pref_gal = clip_p.layout_no_wrap(
            format!("{} m² · razem ", fmt_pl_2(area_m2_one)),
            FontId::monospace(10.0_f32),
            prefix_col,
        );
        let pref_w = pref_gal.size().x;
        clip_p.galley(
            Pos2::new(x0, mt_y - pref_gal.size().y * 0.5),
            pref_gal,
            prefix_col,
        );
        clip_p.text(
            Pos2::new(x0 + pref_w, mt_y),
            Align2::LEFT_CENTER,
            format!("{} m²", fmt_pl_2(total_area)),
            FontId::monospace(10.0_f32),
            ui_kit::with_alpha(TX, opacity),
        );

        // 4. Stopka tekstu (.fo) przypięta do dołu kolumny 1
        let fo_y = tx_rect.bottom() - 7.0;
        let src_col = ui_kit::with_alpha(if is_dxf { OK } else { ACC_2 }, opacity);
        let src_gal = clip_p.layout_no_wrap(
            source_tag.to_string(),
            FontId::monospace(10.0_f32),
            src_col,
        );
        clip_p.galley(
            Pos2::new(x0, fo_y - src_gal.size().y * 0.5),
            src_gal.clone(),
            src_col,
        );

        let (stt_txt, stt_col) = match placement_info {
            None => ("nowa".to_string(), ACC_2),
            Some((placed, sheets)) => {
                let needed = *quantity;
                if *placed < needed {
                    (format!("▲ {placed}/{needed}"), WARN)
                } else if sheets.is_empty() {
                    (format!("{placed}/{needed}"), OK)
                } else {
                    let tags: Vec<String> = sheets.iter().take(3).map(|n| format!("P{n}")).collect();
                    (format!("{placed}/{needed} · {}", tags.join(", ")), OK)
                }
            }
        };
        let stt_x = x0 + src_gal.size().x + 8.0;
        clip_p.text(
            Pos2::new(stt_x, fo_y),
            Align2::LEFT_CENTER,
            stt_txt,
            FontId::monospace(10.0_f32),
            ui_kit::with_alpha(stt_col, opacity),
        );
    }

    // ── KOLUMNA 2: Szyna 4 przełączników (.rail, 30 px) ──
    let slot_h = 22.0_f32;
    let slot_gap = 2.0_f32;
    let total_rail_h = 4.0 * slot_h + 3.0 * slot_gap;
    let rail_y0 = rail_rect.center().y - total_rail_h * 0.5;
    let slot_rect = |idx: usize| -> Rect {
        Rect::from_center_size(
            Pos2::new(
                rail_rect.center().x,
                rail_y0 + (idx as f32) * (slot_h + slot_gap) + slot_h * 0.5,
            ),
            Vec2::new(24.0, slot_h),
        )
    };

    // Slot 1: Słój
    let (g_ico, g_col, g_hint) = match grain {
        GrainDirection::Length => (
            Icon::GrainX,
            Some(ACC_2),
            "Słój wzdłuż X (klik: zmień na Y)",
        ),
        GrainDirection::Width => (
            Icon::GrainY,
            Some(WARN),
            "Słój wzdłuż Y (klik: zmień na brak)",
        ),
        GrainDirection::None => (
            Icon::NoGrain,
            None,
            "Bez słoja (klik: zmień na X)",
        ),
    };
    if draw_rail_slot(
        ui,
        row_id.with("sl_g"),
        slot_rect(0),
        g_ico,
        g_col,
        enabled,
        opacity,
        g_hint,
    ) {
        actions.cycle_grain = true;
    }

    // Slot 2: Obrót 90°
    if draw_rail_slot(
        ui,
        row_id.with("sl_r"),
        slot_rect(1),
        Icon::Rotate90,
        if rot_allowed { Some(ACC_2) } else { None },
        enabled,
        opacity,
        if rot_allowed {
            "Obrót 90° dozwolony"
        } else {
            "Obrót 90° zablokowany"
        },
    ) {
        actions.toggle_rot = true;
    }

    // Slot 3: Lustro
    if draw_rail_slot(
        ui,
        row_id.with("sl_m"),
        slot_rect(2),
        Icon::Mirror,
        if mirror_allowed { Some(OK) } else { None },
        enabled,
        opacity,
        if mirror_allowed {
            "Lustro dozwolone"
        } else {
            "Lustro niedozwolone"
        },
    ) {
        actions.toggle_mirror = true;
    }

    // Slot 4: Zamrożenie
    if draw_rail_slot(
        ui,
        row_id.with("sl_f"),
        slot_rect(3),
        Icon::Lock,
        if is_frozen { Some(WARN) } else { None },
        enabled,
        opacity,
        if is_frozen {
            "Zamrożona pozycja"
        } else {
            "Pozycja swobodna"
        },
    ) {
        actions.toggle_freeze = true;
    }

    // ── KOLUMNA 3: Podgląd (.pvw, 100 px) ──
    let pvw_sq = Rect::from_center_size(pvw_rect.center(), Vec2::splat(88.0));
    if ui.is_rect_visible(pvw_rect) {
        paint_kafelek_d_preview(
            ui.painter(),
            pvw_sq,
            part_id,
            outline_pts,
            inner_holes,
            grain,
            enabled,
            opacity,
            row_bg,
        );
    }

    // Przycisk `⋯` w prawym górnym rogu podglądu (pojawia się na hoverze kafelka)
    let more_alpha = ui
        .ctx()
        .animate_bool_with_time(row_id.with("mo_a"), is_row_hovered, 0.10);
    if more_alpha > 0.04 {
        let mo_r = Rect::from_min_size(
            Pos2::new(pvw_rect.right() - 26.0, pvw_rect.top() + 2.0),
            Vec2::new(24.0, 22.0),
        );
        let mo_resp = ui.interact(mo_r, row_id.with("mo_btn"), Sense::click());
        if mo_resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            ui_kit::set_hint(
                ui.ctx(),
                "Więcej: podmień plik, kopiuj ustawienia, usuń (lub PPM)",
            );
        }
        if ui.is_rect_visible(mo_r) {
            let p = ui.painter();
            if mo_resp.hovered() {
                p.rect_filled(mo_r, 0.0_f32, ui_kit::with_alpha(BG_3, more_alpha));
            }
            draw_icon(
                p,
                Icon::More,
                Rect::from_center_size(mo_r.center(), Vec2::splat(14.0)),
                ui_kit::with_alpha(if mo_resp.hovered() { TX } else { TX_2 }, more_alpha),
            );
        }
        if mo_resp.clicked() {
            actions.open_ppm = Some(Pos2::new(mo_r.left(), mo_r.bottom() + 2.0));
        }
    }

    // Plakietka ilości `×N` w prawym dolnym rogu podglądu
    draw_qty_badge(ui, row_id, pvw_rect, quantity, enabled, opacity);

    if bg_resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        ui_kit::set_hint(
            ui.ctx(),
            "Klik: włącz/wyłącz z rozkroju · Ctrl+klik: zaznacz wiele · PPM: menu",
        );
    }
    if bg_resp.clicked() {
        actions.clicked_tile = true;
    }
    if bg_resp.secondary_clicked() {
        actions.open_ppm = ui.input(|i| i.pointer.interact_pos());
    }
}

/// Kwadratowy checkbox z wektorowym znacznikiem `Icon::Check`.
fn draw_square_checkbox(ui: &mut egui::Ui, id: egui::Id, checked: &mut bool) -> bool {
    let size = Vec2::splat(14.0_f32);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let resp = ui
        .interact(rect, id, Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.clicked() {
        *checked = !*checked;
    }

    let border_col = if *checked || resp.hovered() {
        ACC_2
    } else {
        LINE_2
    };
    ui.painter().rect_filled(rect, 0.0_f32, if *checked { BG_PRI } else { BG_0 });
    ui.painter()
        .rect_stroke(rect, 0.0_f32, Stroke::new(1.1_f32, border_col), StrokeKind::Inside);
    if *checked {
        draw_icon(ui.painter(), Icon::Check, rect.shrink(1.5), PRI_TX);
    }

    resp.clicked()
}

fn cycle_grain(g: GrainDirection) -> GrainDirection {
    match g {
        GrainDirection::Length => GrainDirection::Width,
        GrainDirection::Width => GrainDirection::None,
        GrainDirection::None => GrainDirection::Length,
    }
}

fn cycle_mirror_override(cur: Option<bool>) -> Option<bool> {
    match cur {
        None => Some(true),
        Some(true) => Some(false),
        Some(false) => None,
    }
}

fn part_color_solid(part_id: u64) -> Color32 {
    const PALETTE: [(u8, u8, u8); 8] = [
        (0x2a, 0x6a, 0x8a), // #2a6a8a
        (0x2f, 0x7a, 0x58), // #2f7a58
        (0x7a, 0x5f, 0x2e), // #7a5f2e
        (0x5b, 0x4c, 0x88), // #5b4c88
        (0x2b, 0x77, 0x77), // #2b7777
        (0x7e, 0x43, 0x50), // #7e4350
        (0x58, 0x7a, 0x38), // #587a38
        (0x40, 0x59, 0x9a), // #40599a
    ];
    let (r, g, b) = PALETTE[(part_id as usize) % PALETTE.len()];
    Color32::from_rgb(r, g, b)
}

fn part_color_tint(part_id: u64) -> Color32 {
    let c = part_color_solid(part_id);
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), 54)
}

fn truncate_label(s: &str, max_chars: usize) -> String {
    let cap = max_chars.max(4);
    if s.chars().count() <= cap {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(cap.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn draw_dashed_rect(painter: &egui::Painter, rect: Rect, stroke: Stroke) {
    let corners = [
        rect.left_top(),
        rect.right_top(),
        rect.right_bottom(),
        rect.left_bottom(),
    ];
    for i in 0..4 {
        let a = corners[i];
        let b = corners[(i + 1) % 4];
        let dir = b - a;
        let len = dir.length();
        if len < 1.0 {
            continue;
        }
        let u = dir / len;
        let mut t = 0.0_f32;
        while t < len {
            let t_end = (t + 6.0_f32).min(len);
            painter.line_segment([a + u * t, a + u * t_end], stroke);
            t += 10.5_f32;
        }
    }
}

fn compute_shift_snap_delta(
    contour: &[[f64; 2]],
    sheet: &NestedSheet,
    skip_inst_idx: Option<usize>,
    kerf_mm: f64,
    tol_mm: f64,
) -> (f64, f64) {
    if contour.is_empty() {
        return (0.0, 0.0);
    }
    let mut x0 = f64::INFINITY;
    let mut y0 = f64::INFINITY;
    let mut x1 = f64::NEG_INFINITY;
    let mut y1 = f64::NEG_INFINITY;
    for p in contour {
        x0 = x0.min(p[0]);
        y0 = y0.min(p[1]);
        x1 = x1.max(p[0]);
        y1 = y1.max(p[1]);
    }
    let trim = sheet.trim_mm.max(0.0);
    let kerf = kerf_mm.max(0.0);

    let mut best_dx = 0.0_f64;
    let mut best_dx_abs = tol_mm;
    let mut best_dy = 0.0_f64;
    let mut best_dy_abs = tol_mm;

    let mut try_x = |cand_dx: f64| {
        let d = cand_dx.abs();
        if d < best_dx_abs {
            best_dx_abs = d;
            best_dx = cand_dx;
        }
    };
    let mut try_y = |cand_dy: f64| {
        let d = cand_dy.abs();
        if d < best_dy_abs {
            best_dy_abs = d;
            best_dy = cand_dy;
        }
    };

    try_x(trim - x0);
    try_x((sheet.sheet_length - trim) - x1);
    try_y(trim - y0);
    try_y((sheet.sheet_width - trim) - y1);

    for (idx, other) in sheet.placed.iter().enumerate() {
        if skip_inst_idx == Some(idx) || other.transformed_contour.is_empty() {
            continue;
        }
        let mut ox0 = f64::INFINITY;
        let mut oy0 = f64::INFINITY;
        let mut ox1 = f64::NEG_INFINITY;
        let mut oy1 = f64::NEG_INFINITY;
        for p in &other.transformed_contour {
            ox0 = ox0.min(p[0]);
            oy0 = oy0.min(p[1]);
            ox1 = ox1.max(p[0]);
            oy1 = oy1.max(p[1]);
        }
        // Dociągnięcie na luz frezu + wyrównanie w osi
        try_x((ox1 + kerf) - x0);
        try_x((ox0 - kerf) - x1);
        try_x(ox0 - x0);
        try_x(ox1 - x1);

        try_y((oy1 + kerf) - y0);
        try_y((oy0 - kerf) - y1);
        try_y(oy0 - y0);
        try_y(oy1 - y1);
    }

    (best_dx, best_dy)
}

fn is_center_outside_sheet(center: [f64; 2], sheet: &NestedSheet) -> bool {
    if let Some(ref poly) = sheet.sheet_contour {
        if poly.len() >= 3 {
            return !point_in_polygon(center, poly);
        }
    }
    center[0] < 0.0
        || center[0] > sheet.sheet_length
        || center[1] < 0.0
        || center[1] > sheet.sheet_width
}

fn draw_dashed_polygon(painter: &egui::Painter, pts: &[Pos2], stroke: Stroke) {
    if pts.len() < 2 {
        return;
    }
    for i in 0..pts.len() {
        let a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        let dir = b - a;
        let len = dir.length();
        if len < 1.0 {
            continue;
        }
        let u = dir / len;
        let mut t = 0.0_f32;
        while t < len {
            let t_end = (t + 7.0_f32).min(len);
            painter.line_segment([a + u * t, a + u * t_end], stroke);
            t += 12.0_f32;
        }
    }
}

/// Wektorowa ikona kursora (strzałka wskaźnika) w wierszu Schowka — 100% niezależna od czcionki.
fn draw_cursor_pick_icon(painter: &egui::Painter, c: Pos2, col: Color32) {
    let tip = Pos2::new(c.x - 4.0, c.y - 5.0);
    let left_b = Pos2::new(c.x - 4.0, c.y + 4.5);
    let notch = Pos2::new(c.x - 1.2, c.y + 1.8);
    let right_b = Pos2::new(c.x + 3.5, c.y + 1.4);
    let tail_end = Pos2::new(c.x + 1.6, c.y + 5.6);
    let st = Stroke::new(1.25_f32, col);
    painter.line_segment([tip, left_b], st);
    painter.line_segment([left_b, notch], st);
    painter.line_segment([tip, right_b], st);
    painter.line_segment([right_b, notch], st);
    painter.line_segment([notch, tail_end], st);
}

fn draw_sheet_dimensions(painter: &egui::Painter, sheet_l: f64, sheet_w: f64, sheet_rect: Rect) {
    let dim_stroke = Stroke::new(1.0_f32, Color32::from_rgb(56, 62, 68));
    let ox = sheet_rect.left();
    let oy_top = sheet_rect.top();
    let oy_bot = sheet_rect.bottom();
    let bw = sheet_rect.width();
    let bh = sheet_rect.height();

    let dy = oy_bot + 20.0_f32;
    painter.line_segment([Pos2::new(ox, dy), Pos2::new(ox + bw, dy)], dim_stroke);
    painter.line_segment([Pos2::new(ox, dy - 4.0), Pos2::new(ox, dy + 4.0)], dim_stroke);
    painter.line_segment(
        [Pos2::new(ox + bw, dy - 4.0), Pos2::new(ox + bw, dy + 4.0)],
        dim_stroke,
    );
    painter.text(
        Pos2::new(ox + bw * 0.5, dy + 11.0),
        Align2::CENTER_CENTER,
        format!("Arkusz X = {} mm", format_num(sheet_l)),
        FontId::monospace(10.2_f32),
        TX_2,
    );

    let dx = ox - 22.0_f32;
    painter.line_segment([Pos2::new(dx, oy_top), Pos2::new(dx, oy_bot)], dim_stroke);
    painter.line_segment([Pos2::new(dx - 4.0, oy_top), Pos2::new(dx + 4.0, oy_top)], dim_stroke);
    painter.line_segment([Pos2::new(dx - 4.0, oy_bot), Pos2::new(dx + 4.0, oy_bot)], dim_stroke);
    painter.text(
        Pos2::new(dx - 6.0, oy_top + bh * 0.5),
        Align2::RIGHT_CENTER,
        format!("{}", format_num(sheet_w)),
        FontId::monospace(10.2_f32),
        TX_2,
    );
}

fn draw_nest_tooltip(painter: &egui::Painter, pos: Pos2, text: &str) {
    let galley = painter.layout_no_wrap(text.to_string(), FontId::monospace(10.5_f32), TX);
    let pad = Vec2::new(8.0, 6.0);
    let r = Rect::from_min_size(pos, galley.size() + pad * 2.0);
    painter.rect_filled(r, 0.0_f32, Color32::from_rgba_unmultiplied(14, 16, 18, 240));
    painter.rect_stroke(r, 0.0_f32, Stroke::new(1.0_f32, ACC_2), StrokeKind::Inside);
    painter.galley(pos + pad, galley, TX);
}

fn existing_dir(s: &str) -> Option<PathBuf> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    let p = PathBuf::from(t);
    p.is_dir().then_some(p)
}

fn sanitize_export_prefix(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim_matches(|c: char| c == ' ' || c == '_' || c == '.');
    if trimmed.is_empty() {
        "ARKUSZ".to_string()
    } else {
        trimmed.to_string()
    }
}

fn open_in_default_browser(path: &std::path::Path) {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "", &path.to_string_lossy()])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = std::process::Command::new("xdg-open").arg(path).spawn();
    }
}

fn stock_sheets_db_path() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            return dir.join("nanxing_sheets.tsv");
        }
    }
    PathBuf::from("nanxing_sheets.tsv")
}

fn next_remnant_seq_num(existing: &[StockSheetEntry], extra: &[String]) -> u32 {
    let code = next_remnant_code(existing, extra);
    code.strip_prefix('R')
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(1)
}

/// Rysuje wektorową ikonę kosza na śmieci w rogu wiersza `Arkusze` — 100% niezależna od czcionki.
fn draw_trash_icon(painter: &egui::Painter, c: Pos2, col: Color32) {
    let st = Stroke::new(1.15_f32, col);
    // Pokrywka i uchwyt
    painter.line_segment([Pos2::new(c.x - 5.0, c.y - 3.8), Pos2::new(c.x + 5.0, c.y - 3.8)], st);
    painter.line_segment([Pos2::new(c.x - 2.0, c.y - 5.5), Pos2::new(c.x + 2.0, c.y - 5.5)], st);
    painter.line_segment([Pos2::new(c.x - 2.0, c.y - 5.5), Pos2::new(c.x - 2.0, c.y - 3.8)], st);
    painter.line_segment([Pos2::new(c.x + 2.0, c.y - 5.5), Pos2::new(c.x + 2.0, c.y - 3.8)], st);
    // Kubełek (lekki trapez)
    let tl = Pos2::new(c.x - 4.0, c.y - 3.6);
    let tr = Pos2::new(c.x + 4.0, c.y - 3.6);
    let br = Pos2::new(c.x + 3.3, c.y + 5.4);
    let bl = Pos2::new(c.x - 3.3, c.y + 5.4);
    painter.line_segment([tl, bl], st);
    painter.line_segment([tr, br], st);
    painter.line_segment([bl, br], st);
    // Dwa wewnętrzne pionowe żebra kosza
    painter.line_segment([Pos2::new(c.x - 1.3, c.y - 1.6), Pos2::new(c.x - 1.1, c.y + 3.5)], st);
    painter.line_segment([Pos2::new(c.x + 1.3, c.y - 1.6), Pos2::new(c.x + 1.1, c.y + 3.5)], st);
}

/// Rysuje szary zakreskowany obszar resztki (pojedynczy prostokąt lub złączony kształt L z 2 prostokątów)
/// wraz z szarym obrysem i czytelną krótką etykietą wymiaru + nazwy (`R01 · 1140×2070`).
fn draw_gray_hatched_remnant(
    painter: &egui::Painter,
    rem: &DetectedRemnant,
    hovered: bool,
    scale: f32,
    to_screen: &dyn Fn(f64, f64) -> Pos2,
) {
    if rem.contour.len() < 3 {
        return;
    }

    let hatch_col = if hovered {
        Color32::from_rgba_unmultiplied(186, 194, 204, 108)
    } else {
        Color32::from_rgba_unmultiplied(148, 156, 166, 72)
    };
    let border_col = if hovered {
        Color32::from_rgb(212, 218, 226)
    } else {
        Color32::from_rgb(154, 162, 172)
    };
    let hatch_stroke = Stroke::new(1.0_f32, hatch_col);

    // Odstęp linii kreskowania stały w pikselach ekranu (~11 px вдоль osi X/Y -> ~7.8 px prostopadle)
    let step_mm = (12.0_f32 / scale.max(0.02_f32)).max(15.0_f32) as f64;
    for r in &rem.rects {
        let (x0, y0, x1, y1) = (r[0], r[1], r[2], r[3]);
        if x1 <= x0 + 1.0 || y1 <= y0 + 1.0 {
            continue;
        }
        let fill_rect = Rect::from_min_max(to_screen(x0, y1), to_screen(x1, y0));
        painter.rect_filled(
            fill_rect,
            0.0_f32,
            Color32::from_rgba_unmultiplied(140, 148, 158, if hovered { 26 } else { 15 }),
        );
        // Rodzina prostych 45°: x - y = k  dla k od (x0 - y1) do (x1 - y0)
        let k_min = ((x0 - y1) / step_mm).floor() as i64;
        let k_max = ((x1 - y0) / step_mm).ceil() as i64;
        for ki in k_min..=k_max {
            let k = (ki as f64) * step_mm;
            if let Some((a, b)) = clip_diag_line_to_rect(k, x0, y0, x1, y1) {
                painter.line_segment([to_screen(a[0], a[1]), to_screen(b[0], b[1])], hatch_stroke);
            }
        }
    }

    let poly_pts: Vec<Pos2> = rem.contour.iter().map(|p| to_screen(p[0], p[1])).collect();
    painter.add(Shape::closed_line(
        poly_pts,
        Stroke::new(if hovered { 1.85_f32 } else { 1.35_f32 }, border_col),
    ));

    let px_w = rem.bbox_w as f32 * scale;
    let px_h = rem.bbox_h as f32 * scale;
    if px_w >= 46.0 && px_h >= 20.0 {
        let c_pos = to_screen(rem.label_center[0], rem.label_center[1]);
        let saved_mark = if rem.saved_to_stock { " [zapisana]" } else { "" };
        let lbl = format!(
            "{} · {}×{}{}",
            rem.code,
            format_num(rem.bbox_w),
            format_num(rem.bbox_h),
            saved_mark
        );
        let font_sz = (px_h.min(px_w) * 0.14).clamp(9.5_f32, 12.0_f32);
        let txt_col = Color32::from_rgb(214, 220, 228);
        let galley = painter.layout_no_wrap(lbl, FontId::monospace(font_sz), txt_col);
        let bg_r = Rect::from_center_size(c_pos, galley.size() + Vec2::new(8.0_f32, 4.0_f32));
        painter.rect_filled(
            bg_r,
            2.0_f32,
            Color32::from_rgba_unmultiplied(18, 21, 25, 215),
        );
        painter.rect_stroke(
            bg_r,
            2.0_f32,
            Stroke::new(1.0_f32, Color32::from_rgb(132, 140, 150)),
            StrokeKind::Inside,
        );
        painter.galley(c_pos - galley.size() * 0.5, galley, txt_col);
    }
}

/// Przycina prostą `x - y = k` (nachylenie 45°) do prostokąta `[x0, x1] × [y0, y1]`.
fn clip_diag_line_to_rect(
    k: f64,
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
) -> Option<([f64; 2], [f64; 2])> {
    // Parametryzacja: x = y + k  =>  x0 <= y + k <= x1  <=>  x0 - k <= y <= x1 - k
    let ya = y0.max(x0 - k);
    let yb = y1.min(x1 - k);
    if yb <= ya + 1e-3 {
        return None;
    }
    Some(([ya + k, ya], [yb + k, yb]))
}
