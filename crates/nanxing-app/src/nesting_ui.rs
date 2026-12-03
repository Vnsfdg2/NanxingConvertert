#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::Instant;

use egui::{
    Align2, Color32, FontId, Frame, Key, Margin, Order, Pos2, Rect, RichText,
    ScrollArea, Sense, Shape, Stroke, StrokeKind, Vec2,
};
use nanxing_core::config::AppConfig;
use nanxing_core::csv_edges::{export_split_csv_per_sheet_files, update_csv_with_nesting_file};
use nanxing_core::dxf_writer::{
    DxfEntity, aci_to_rgb, tessellate_dxf_open_polyline, tessellate_dxf_polyline,
    transform_dxf_entity_ex,
};
use nanxing_core::model::GrainDirection;
use nanxing_core::nest_report::{
    NEST_REPORT_FILENAME, NestReportOptions, render_nesting_html_report,
};
use nanxing_core::nesting::{
    DetectedRemnant, FrozenPlacement, ManualDragCollider, NestConfig, NestInputPart, NestResult,
    NestRotationMode, NestedSheet, detect_sheet_remnants_single, export_nested_sheet_dxf,
    point_in_polygon, repack_single_sheet, run_nesting_with_stock_and_frozen,
};
use nanxing_core::stock_sheets::{
    StockSheetEntry, load_stock_sheets, next_remnant_code, save_stock_sheets,
};
use nanxing_core::{LoadedStepPanel, format_num};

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

#[derive(Debug, Clone)]
pub struct StepNestOverride {
    pub quantity: usize,
    pub grain_override: Option<GrainDirection>,
    pub mirror_override: Option<bool>,
}

impl Default for StepNestOverride {
    fn default() -> Self {
        Self {
            quantity: 1,
            grain_override: None,
            mirror_override: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct StandaloneDxfEntry {
    pub id: u64,
    #[allow(dead_code)]
    pub source_path: PathBuf,
    pub enabled: bool,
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

enum WorkerMsg {
    Progress(NestResult),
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
}

pub struct NestingUiState {
    pub mode_active: bool,
    pub left_tab: NestLeftTab,
    pub drawer_open: bool,
    pub export_modal_open: bool,
    pub loaded_csv_path: Option<PathBuf>,
    pub update_csv_on_export: bool,
    pub clipboard: Vec<ClipboardEntry>,
    pub clipboard_collapsed: bool,
    pub manual_move_mode: bool,
    active_drag: Option<ActivePartDrag>,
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
    cancel_flag: Option<Arc<AtomicBool>>,
    worker_rx: Option<Receiver<WorkerMsg>>,

    pub sheet_popover_open: bool,
    pub params_popover_open: bool,
    pub export_custom_dir: String,
    pub selected_part_ids: HashSet<u64>,
    pub parts_sort_mode: u8,
    pub parts_filter_mode: u8,
    pub group_parts_by_mat: bool,
    pub collapsed_mat_groups: HashSet<String>,
    pub ctx_menu_canvas_empty: Option<Pos2>,
    pub ctx_menu_left_part: Option<(u64, Pos2)>,
    pub ctx_menu_left_sheet: Option<(usize, Pos2)>,
    pub ctx_menu_left_stock: Option<(u64, Pos2)>,
    pub editing_stock_dims_id: Option<u64>,
    pub edit_stock_len: f64,
    pub edit_stock_wid: f64,
    pub pending_undo_records: Vec<(String, NestUndoPayload)>,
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
            loaded_csv_path: None,
            update_csv_on_export: true,
            clipboard: Vec::new(),
            clipboard_collapsed: false,
            manual_move_mode: false,
            active_drag: None,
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
            cancel_flag: None,
            worker_rx: None,
            sheet_popover_open: false,
            params_popover_open: false,
            export_custom_dir: String::new(),
            selected_part_ids: HashSet::new(),
            parts_sort_mode: 0,
            parts_filter_mode: 0,
            group_parts_by_mat: false,
            collapsed_mat_groups: HashSet::new(),
            ctx_menu_canvas_empty: None,
            ctx_menu_left_part: None,
            ctx_menu_left_sheet: None,
            ctx_menu_left_stock: None,
            editing_stock_dims_id: None,
            edit_stock_len: 1400.0,
            edit_stock_wid: 2070.0,
            pending_undo_records: Vec::new(),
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

    pub fn exit_manual_move_mode(&mut self) {
        self.manual_move_mode = false;
        self.active_drag = None;
    }

    pub fn poll_worker(&mut self) -> Option<String> {
        let mut status_out: Option<String> = None;
        let mut finished = false;

        if let Some(ref rx) = self.worker_rx {
            while let Ok(msg) = rx.try_recv() {
                match msg {
                    WorkerMsg::Progress(res) => {
                        if self.active_sheet_idx >= res.sheets.len() && !res.sheets.is_empty() {
                            self.active_sheet_idx = res.sheets.len() - 1;
                        }
                        self.result = Some(res);
                    }
                    WorkerMsg::Finished(outcome) => {
                        finished = true;
                        match outcome {
                            Ok(res) => {
                                let n_sheets = res.sheets.len();
                                let n_placed: usize =
                                    res.sheets.iter().map(|s| s.placed.len()).sum();
                                let util = res.total_utilization_pct;
                                status_out = Some(format!(
                                    "Nesting v0.6 zakończony: ułożono {n_placed} szt. na {n_sheets} płytach · Wykorzystanie: {util:.1}% ({:.1} s)",
                                    res.elapsed_secs
                                ));
                                if self.active_sheet_idx >= n_sheets && n_sheets > 0 {
                                    self.active_sheet_idx = 0;
                                }
                                self.result = Some(res);
                            }
                            Err(err) => {
                                status_out = Some(format!("Błąd nestingu: {err}"));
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
                                        " · {} szt. wróciło do Schowka",
                                        leftover_ids.len()
                                    )
                                };
                                status_out = Some(format!(
                                    "Przeliczono Płytę {sheet_num_1based}: {placed_cnt} szt. · Wyk. {util:.1}%{rem_note}"
                                ));
                            }
                            Err(err) => {
                                status_out = Some(format!("Błąd dopakowania płyty: {err}"));
                            }
                        }
                    }
                }
            }
        }

        if finished {
            self.is_running = false;
            self.worker_rx = None;
            self.cancel_flag = None;
            self.run_started_at = None;
        }

        status_out
    }

    pub fn stop_worker(&mut self) {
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
            match NestInputPart::from_dxf_path(id, path, 1, None) {
                Ok(part) => {
                    self.selected_part_id = Some(id);
                    self.dxf_entries.push(StandaloneDxfEntry {
                        id,
                        source_path: path.clone(),
                        enabled: true,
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
            let grain_ov = ov.and_then(|o| o.grain_override);
            let part_id = STEP_PART_ID_BASE + idx as u64;
            let mut part =
                NestInputPart::from_step_panel(part_id, loaded, &dxf_opts, qty, grain_ov);
            part.mirror_override = ov.and_then(|o| o.mirror_override);
            out.push(part);
        }

        for entry in &self.dxf_entries {
            if entry.enabled && entry.part.quantity > 0 {
                out.push(entry.part.clone());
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
        self.cancel_flag = Some(cancel_flag);
        self.worker_rx = Some(rx);
        self.ctx_menu_part = None;
        self.exit_manual_move_mode();

        let frozen_cnt = frozen_instances.len();
        let mat_clone = material_group.clone();
        std::thread::spawn(move || {
            let outcome = repack_single_sheet(
                sheet_index,
                &mat_clone,
                &frozen_instances,
                &candidate_ids,
                &parts_snapshot,
                &nest_cfg,
                cancel_for_thread,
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
            report_note = format!(" + {NEST_REPORT_FILENAME}");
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
            let grp_ico = if self.group_parts_by_mat {
                Some(Icon::Check)
            } else {
                None
            };
            if m.item(grp_ico, "Grupuj wg grubości", "", true) {
                self.group_parts_by_mat = !self.group_parts_by_mat;
            }
            if self.group_parts_by_mat && m.item(None, "Rozwiń wszystkie grupy", "", !self.collapsed_mat_groups.is_empty()) {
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

                            draw_compact_search_box(ui, "nest_parts_q", search_query, "Szukaj…");
                        }
                        NestLeftTab::Sheets => {
                            draw_compact_search_box(
                                ui,
                                "nest_sheets_q",
                                search_query,
                                "Filtruj płyty / materiał…",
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

        // ── PAS 4: Pasek listy — ZAWSZE stała wysokość 26 px ──
        Frame::NONE
            .fill(BG_0)
            .stroke(Stroke::new(1.0_f32, LINE))
            .inner_margin(Margin::symmetric(10, 3))
            .show(ui, |ui| {
                ui.set_width((left_w - 20.0_f32).max(80.0_f32));
                ui.set_height(20.0_f32);
                ui.horizontal_centered(|ui| {
                    match self.left_tab {
                        NestLeftTab::Parts => {
                            let all_cnt = step_panels.len() + self.dxf_entries.len();
                            let tri_state = if all_cnt == 0 || total_positions == 0 {
                                Some(false)
                            } else if total_positions == all_cnt {
                                Some(true)
                            } else {
                                None
                            };
                            if tri_checkbox(ui, "nest_parts_all_cb", tri_state, "Wszystkie") && all_cnt > 0 {
                                let turn_on = tri_state != Some(true);
                                for sp in step_panels.iter_mut() {
                                    sp.manual_skip = !turn_on;
                                }
                                for de in self.dxf_entries.iter_mut() {
                                    de.enabled = turn_on;
                                }
                            }

                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let filter_lbl = match self.parts_filter_mode {
                                    1 => "Filtr: Włączone",
                                    2 => "Filtr: Niezmieszcz.",
                                    3 => "Filtr: Z lustrem",
                                    _ => "Filtr: Wszystkie",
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
                                        self.apply_batch_cycle_grain(step_panels);
                                    }
                                    if btn(ui, BtnSpec::new("b_mir", "Lustro").height(20.0)).clicked() {
                                        self.apply_batch_cycle_mirror(step_panels);
                                    }
                                });
                            }
                        });
                }

                Frame::NONE
                    .fill(BG_2)
                    .stroke(Stroke::new(1.0_f32, LINE))
                    .inner_margin(Margin::symmetric(10, 4))
                    .show(ui, |ui| {
                        ui.set_width((left_w - 20.0_f32).max(80.0_f32));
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
                    });
            });

        // ── PAS 5a: Środkowa przewijana lista wybranej zakładki ──
        match self.left_tab {
            NestLeftTab::Parts => {
                if let Some(m) =
                    self.draw_left_parts_list(ui, left_w, step_panels, selected_step_idx, search_query)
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

    fn apply_batch_cycle_grain(&mut self, step_panels: &[LoadedStepPanel]) {
        for (i, sp) in step_panels.iter().enumerate() {
            let pid = STEP_PART_ID_BASE + i as u64;
            if self.selected_part_ids.contains(&pid) {
                let ov = self.step_overrides.entry(sp.file_stem.clone()).or_default();
                let g = ov.grain_override.unwrap_or(sp.dxf_program.grain);
                ov.grain_override = Some(cycle_grain(g));
            }
        }
        for de in &mut self.dxf_entries {
            if self.selected_part_ids.contains(&de.id) {
                de.part.grain = cycle_grain(de.part.grain);
            }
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
        step_panels: &mut [LoadedStepPanel],
        selected_step_idx: &mut usize,
        search_query: &str,
    ) -> Option<String> {
        let mut status_out: Option<String> = None;
        let ctx = ui.ctx().clone();
        let q = search_query.trim().to_lowercase();

        // Obsługa klawisza Delete dla zaznaczonej zewnętrznej formatki DXF
        if !ctx.wants_keyboard_input() && ctx.input(|i| i.key_pressed(Key::Delete)) {
            if let Some(sel_id) = self.selected_part_id {
                if sel_id >= DXF_PART_ID_BASE {
                    if let Some(pos) = self.dxf_entries.iter().position(|e| e.id == sel_id) {
                        self.record_undo("usunięcie formatki DXF");
                        let removed = self.dxf_entries.remove(pos);
                        self.selected_part_id = None;
                        self.selected_part_ids.remove(&sel_id);
                        let msg = format!("Usunięto formatkę DXF: {}", removed.part.name);
                        ui_kit::push_toast_with_undo(&ctx, ToastKind::Info, msg.clone());
                        status_out = Some(msg);
                    }
                }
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

        // Zbuduj ujednoliconą listę indeksów do sortowania i filtrowania
        // Kind: true = STEP(idx), false = DXF(dxf_idx)
        struct SortItem {
            is_step: bool,
            idx: usize,
            part_id: u64,
            name: String,
            area: f64,
            max_dim: f64,
            qty: usize,
            thickness_key: String,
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
            let placed = placement_map.get(&pid).map(|x| x.0).unwrap_or(0);

            match self.parts_filter_mode {
                1 if !enabled => continue,
                2 if !(self.result.is_some() && enabled && placed < qty) => continue,
                3 if mir.is_none() => continue,
                _ => {}
            }
            items.push(SortItem {
                is_step: true,
                idx,
                part_id: pid,
                name: loaded.program.name.clone(),
                area: loaded.dxf_program.length * loaded.dxf_program.width,
                max_dim: loaded.dxf_program.length.max(loaded.dxf_program.width),
                qty,
                thickness_key: format!("Płyta {} mm", format_num(loaded.dxf_program.thickness)),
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
                2 if !(self.result.is_some() && entry.enabled && placed < entry.part.quantity) => continue,
                3 if entry.part.mirror_override.is_none() => continue,
                _ => {}
            }
            items.push(SortItem {
                is_step: false,
                idx: d_idx,
                part_id: pid,
                name: entry.part.name.clone(),
                area: entry.part.area_mm2,
                max_dim: entry.part.length.max(entry.part.width),
                qty: entry.part.quantity,
                thickness_key: format!("Płyta {} mm", format_num(entry.part.thickness)),
            });
        }

        match self.parts_sort_mode {
            1 => items.sort_by(|a, b| b.area.partial_cmp(&a.area).unwrap_or(std::cmp::Ordering::Equal)),
            2 => items.sort_by(|a, b| b.max_dim.partial_cmp(&a.max_dim).unwrap_or(std::cmp::Ordering::Equal)),
            3 => items.sort_by(|a, b| b.qty.cmp(&a.qty).then_with(|| a.name.cmp(&b.name))),
            _ => items.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase())),
        }
        if self.group_parts_by_mat {
            items.sort_by(|a, b| a.thickness_key.cmp(&b.thickness_key));
        }

        let mut pending_select_part: Option<u64> = None;
        let mut delete_dxf_id: Option<u64> = None;

        ScrollArea::vertical()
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
                    return;
                }

                let mut last_grp = String::new();
                for item in &items {
                    if self.group_parts_by_mat && item.thickness_key != last_grp {
                        last_grp = item.thickness_key.clone();
                        let collapsed = self.collapsed_mat_groups.contains(&last_grp);
                        let (gr, gresp) = ui.allocate_exact_size(
                            Vec2::new(row_outer_w, 22.0),
                            Sense::click(),
                        );
                        ui.painter().rect_filled(gr, 0.0_f32, BG_2);
                        ui.painter().line_segment(
                            [gr.left_bottom(), gr.right_bottom()],
                            Stroke::new(1.0_f32, LINE),
                        );
                        draw_icon(
                            ui.painter(),
                            if collapsed { Icon::ChevronRight } else { Icon::ChevronDown },
                            Rect::from_center_size(Pos2::new(gr.left() + 12.0, gr.center().y), Vec2::splat(10.0)),
                            TX_2,
                        );
                        ui.painter().text(
                            Pos2::new(gr.left() + 24.0, gr.center().y),
                            Align2::LEFT_CENTER,
                            &last_grp,
                            FontId::monospace(FS_XS),
                            ACC_2,
                        );
                        if gresp.clicked() {
                            if collapsed {
                                self.collapsed_mat_groups.remove(&last_grp);
                            } else {
                                self.collapsed_mat_groups.insert(last_grp.clone());
                            }
                        }
                    }
                    if self.group_parts_by_mat && self.collapsed_mat_groups.contains(&item.thickness_key) {
                        continue;
                    }

                    let part_id = item.part_id;
                    let is_sel = self.selected_part_id == Some(part_id)
                        || self.selected_part_ids.contains(&part_id);
                    let placement_info = self.result.as_ref().map(|_| {
                        placement_map
                            .get(&part_id)
                            .cloned()
                            .unwrap_or((0, Vec::new()))
                    });

                    if item.is_step {
                        let loaded = &mut step_panels[item.idx];
                        let mut enabled = !loaded.manual_skip;
                        let ov = self
                            .step_overrides
                            .entry(loaded.file_stem.clone())
                            .or_default();
                        let cur_grain = ov.grain_override.unwrap_or(loaded.dxf_program.grain);
                        let mut clicked_row = false;
                        let mut grain_cycled = false;
                        let mut mirror_cycled = false;
                        let mut open_ppm: Option<Pos2> = None;
                        let mut del_req = false;

                        let thumb_pts: Vec<[f64; 2]> = if loaded.dxf_program.outline.len() >= 3 {
                            loaded.dxf_program.outline.iter().map(|v| [v.x, v.y]).collect()
                        } else {
                            vec![
                                [0.0, 0.0],
                                [loaded.dxf_program.length, 0.0],
                                [loaded.dxf_program.length, loaded.dxf_program.width],
                                [0.0, loaded.dxf_program.width],
                            ]
                        };

                        draw_nest_part_row_modern(
                            ui,
                            ("step_nest_row", item.idx),
                            row_outer_w,
                            is_sel,
                            frozen_ids.contains(&part_id),
                            &mut enabled,
                            &loaded.program.name,
                            "STEP",
                            ACC_2,
                            false,
                            loaded.dxf_program.length,
                            loaded.dxf_program.width,
                            loaded.dxf_program.thickness,
                            &thumb_pts,
                            &mut ov.quantity,
                            cur_grain,
                            ov.mirror_override,
                            placement_info.as_ref(),
                            &mut clicked_row,
                            &mut grain_cycled,
                            &mut mirror_cycled,
                            &mut open_ppm,
                            &mut del_req,
                        );
                        loaded.manual_skip = !enabled;
                        if grain_cycled {
                            ov.grain_override = Some(cycle_grain(cur_grain));
                        }
                        if mirror_cycled {
                            ov.mirror_override = cycle_mirror_override(ov.mirror_override);
                        }
                        if let Some(pos) = open_ppm {
                            self.ctx_menu_left_part = Some((part_id, pos));
                        }
                        if clicked_row {
                            *selected_step_idx = item.idx;
                            if ctx.input(|i| i.modifiers.ctrl) {
                                if !self.selected_part_ids.remove(&part_id) {
                                    self.selected_part_ids.insert(part_id);
                                }
                            } else {
                                self.selected_part_ids.clear();
                            }
                            pending_select_part = Some(part_id);
                        }
                    } else if let Some(entry) = self.dxf_entries.get_mut(item.idx) {
                        let cur_grain = entry.part.grain;
                        let mut clicked_row = false;
                        let mut grain_cycled = false;
                        let mut mirror_cycled = false;
                        let mut open_ppm: Option<Pos2> = None;
                        let mut del_req = false;

                        draw_nest_part_row_modern(
                            ui,
                            ("dxf_nest_row", part_id),
                            row_outer_w,
                            is_sel,
                            frozen_ids.contains(&part_id),
                            &mut entry.enabled,
                            &entry.part.name,
                            "DXF",
                            OK,
                            true,
                            entry.part.length,
                            entry.part.width,
                            entry.part.thickness,
                            &entry.part.outer_contour,
                            &mut entry.part.quantity,
                            cur_grain,
                            entry.part.mirror_override,
                            placement_info.as_ref(),
                            &mut clicked_row,
                            &mut grain_cycled,
                            &mut mirror_cycled,
                            &mut open_ppm,
                            &mut del_req,
                        );
                        if grain_cycled {
                            entry.part.grain = cycle_grain(cur_grain);
                        }
                        if mirror_cycled {
                            entry.part.mirror_override =
                                cycle_mirror_override(entry.part.mirror_override);
                        }
                        if del_req {
                            delete_dxf_id = Some(part_id);
                        }
                        if let Some(pos) = open_ppm {
                            self.ctx_menu_left_part = Some((part_id, pos));
                        }
                        if clicked_row {
                            if ctx.input(|i| i.modifiers.ctrl) {
                                if !self.selected_part_ids.remove(&part_id) {
                                    self.selected_part_ids.insert(part_id);
                                }
                            } else {
                                self.selected_part_ids.clear();
                            }
                            pending_select_part = Some(part_id);
                        }
                    }
                }
            });

        if let Some(pid) = pending_select_part {
            self.select_part_and_jump_to_sheet(pid);
        }

        // Wąskie menu kontekstowe PPM dla wiersza formatki
        if let Some((pid, pos)) = self.ctx_menu_left_part {
            let mut open_pos = Some(pos);
            let is_dxf = pid >= DXF_PART_ID_BASE;
            show_context_menu(&ctx, "nest_left_part_ppm", &mut open_pos, |m| {
                if m.item(Some(Icon::Search), "Pokaż na płycie", "", self.result.is_some()) {
                    self.select_part_and_jump_to_sheet(pid);
                }
                m.separator();
                if m.item(Some(Icon::FlipH), "Zmień kierunek słoja", "", true) {
                    if is_dxf {
                        if let Some(e) = self.dxf_entries.iter_mut().find(|x| x.id == pid) {
                            e.part.grain = cycle_grain(e.part.grain);
                        }
                    } else if let Some(sp) = step_panels.get((pid - STEP_PART_ID_BASE) as usize) {
                        let ov = self.step_overrides.entry(sp.file_stem.clone()).or_default();
                        let g = ov.grain_override.unwrap_or(sp.dxf_program.grain);
                        ov.grain_override = Some(cycle_grain(g));
                    }
                }
                if m.item(Some(Icon::Mirror), "Przełącz odbicie lustrzane", "", true) {
                    if is_dxf {
                        if let Some(e) = self.dxf_entries.iter_mut().find(|x| x.id == pid) {
                            e.part.mirror_override = cycle_mirror_override(e.part.mirror_override);
                        }
                    } else if let Some(sp) = step_panels.get((pid - STEP_PART_ID_BASE) as usize) {
                        let ov = self.step_overrides.entry(sp.file_stem.clone()).or_default();
                        ov.mirror_override = cycle_mirror_override(ov.mirror_override);
                    }
                }
                if m.item(Some(Icon::Reset), "Resetuj nadpisania", "", true) {
                    if is_dxf {
                        if let Some(e) = self.dxf_entries.iter_mut().find(|x| x.id == pid) {
                            e.part.mirror_override = None;
                            e.part.quantity = 1;
                        }
                    } else if let Some(sp) = step_panels.get((pid - STEP_PART_ID_BASE) as usize) {
                        self.step_overrides.remove(&sp.file_stem);
                    }
                }
                if is_dxf {
                    m.separator();
                    if m.item(Some(Icon::Duplicate), "Duplikuj pozycję DXF", "", true) {
                        if let Some(orig) = self.dxf_entries.iter().find(|x| x.id == pid).cloned() {
                            let new_id = self.next_dxf_id;
                            self.next_dxf_id += 1;
                            let mut cloned = orig;
                            cloned.id = new_id;
                            cloned.part.part_id = new_id;
                            cloned.part.name = format!("{}_kopia", cloned.part.name);
                            self.dxf_entries.push(cloned);
                        }
                    }
                    if m.danger_item(Some(Icon::Trash), "Usuń z listy", "Del", true) {
                        delete_dxf_id = Some(pid);
                    }
                }
            });
            if open_pos.is_none() {
                self.ctx_menu_left_part = None;
            }
        }

        if let Some(did) = delete_dxf_id {
            if let Some(pos) = self.dxf_entries.iter().position(|e| e.id == did) {
                self.record_undo("usunięcie formatki DXF");
                let removed = self.dxf_entries.remove(pos);
                if self.selected_part_id == Some(did) {
                    self.selected_part_id = None;
                }
                self.selected_part_ids.remove(&did);
                let msg = format!("Usunięto formatkę DXF: {}", removed.part.name);
                ui_kit::push_toast_with_undo(&ctx, ToastKind::Info, msg.clone());
                status_out = Some(msg);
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
                    let bg = if is_active { BG_SEL } else { BG_1 };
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

                            // Miniatura układu płyty + opis wymiaru i odpadu obok
                            ui.horizontal(|ui| {
                                draw_mini_sheet_thumbnail(ui, sheet, Vec2::new(42.0, 26.0));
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
                if m.item(Some(Icon::Refresh), "Przelicz tę płytę", "Shift+klik", !self.is_running) {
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
                    let bg = if is_used {
                        BG_0
                    } else if entry.selected {
                        BG_SEL
                    } else {
                        BG_1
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
                    if !is_used && entry.selected {
                        ui.painter().line_segment(
                            [r.left_top(), r.left_bottom()],
                            Stroke::new(2.2_f32, ACC_2),
                        );
                    }
                    ui.painter()
                        .line_segment([r.left_bottom(), r.right_bottom()], Stroke::new(1.0_f32, LINE));

                    let inter = resp.interact(Sense::click());
                    if inter.hovered() {
                        ui_kit::set_hint(&ctx, "PPM menu arkusza · F2 / dwuklik nazwy: zmień nazwę");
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
            if self.ctx_menu_part.is_some() {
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

        let bottom_resp = egui::TopBottomPanel::bottom("nesting_bottom_controls")
            .exact_height(H_NEST_BAR)
            .frame(
                Frame::NONE
                    .fill(BG_2)
                    .stroke(Stroke::new(1.0_f32, LINE_2))
                    .inner_margin(Margin::symmetric(12, 10)),
            )
            .show_inside(ui, |ui| {
                // Płynny pasek postępu (3 px) wzdłuż górnej krawędzi paska podczas liczenia
                let bar_full = ui.max_rect().expand2(Vec2::new(12.0, 10.0));
                if self.is_running {
                    let elapsed_s = self
                        .run_started_at
                        .map(|t| t.elapsed().as_secs_f32())
                        .unwrap_or(0.0);
                    let target_pct = if cfg.nest_time_secs > 0 {
                        (elapsed_s / cfg.nest_time_secs as f32).clamp(0.02, 1.0)
                    } else {
                        0.5
                    };
                    let anim_pct = ctx.animate_value_with_time(
                        egui::Id::new("nest_bar_prog_val"),
                        target_pct,
                        0.20,
                    );
                    let prog_r = Rect::from_min_size(
                        bar_full.left_top(),
                        Vec2::new(bar_full.width() * anim_pct, 3.0),
                    );
                    ui.painter().rect_filled(prog_r, 0.0_f32, ACC_2);
                }

                let compact_mode = center_width < 980.0;

                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0_f32;

                    // 1. Skonsolidowana kontrolka PŁYTA (otwiera popover z presetami + Dł/Sz)
                    let preset_tag = sheet_preset_short_name(cfg.nest_sheet_length, cfg.nest_sheet_width);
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

                    // 3. Prawa strona: Split-button Uruchom nesting + Split-button Eksport + status pracy
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0_f32;

                        let shift_held = ctx.input(|i| i.modifiers.shift);
                        let can_single = !self.show_unplaced_tab
                            && self
                                .result
                                .as_ref()
                                .is_some_and(|r| self.active_sheet_idx < r.sheets.len());

                        if self.is_running {
                            if btn(
                                ui,
                                BtnSpec::new("nest_stop_btn", "Zatrzymaj")
                                    .icon(Icon::Stop)
                                    .variant(BtnVariant::Danger)
                                    .height(H_BAR_CTRL)
                                    .min_width(142.0)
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
                                    .hint("Shift+klik: przelicz tylko otwartą płytę (zamrożone zostają)"),
                                true,
                                |m| {
                                    if m.item(
                                        Some(Icon::Refresh),
                                        "Przelicz otwartą płytę",
                                        "Shift+klik",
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

                            if main_run_resp.clicked() || run_single_from_menu || run_new_seed_from_menu || run_unfreeze_all_from_menu {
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
                                let do_single = run_single_from_menu || (shift_held && can_single && main_run_resp.clicked());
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

                        let main_exp_resp = split_button(
                            ui,
                            "nest_exp_split",
                            BtnSpec::primary("nest_exp_main", "Eksport")
                                .icon(Icon::Export)
                                .height(H_BAR_CTRL)
                                .enabled(exp_enabled)
                                .disabled_reason(exp_reason)
                                .hint("Otwiera podgląd eksportu płyt DXF, raportu HTML i CSV"),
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
                                if self.loaded_csv_path.is_some() {
                                    let csv_ico = if cfg.nest_split_csv_per_sheet {
                                        Some(Icon::Check)
                                    } else {
                                        None
                                    };
                                    if m.item(csv_ico, "Tnij CSV per płyta", "", true) {
                                        cfg.nest_split_csv_per_sheet = !cfg.nest_split_csv_per_sheet;
                                        cfg_changed = true;
                                    }
                                }
                            },
                        );
                        if main_exp_resp.clicked() && exp_enabled {
                            self.export_modal_open = true;
                        }

                        // Podczas liczenia: zwięzła linia fazy, czasu i najlepszego wyniku
                        if self.is_running {
                            let elapsed_s = self
                                .run_started_at
                                .map(|t| t.elapsed().as_secs_f32())
                                .unwrap_or(0.0);
                            let (phase, util) = self
                                .result
                                .as_ref()
                                .map(|r| (r.phase_label.as_str(), r.total_utilization_pct))
                                .unwrap_or(("Inicjalizacja", 0.0));
                            ui.label(
                                RichText::new(format!(
                                    "{phase} · {elapsed_s:.1}s/{}s · {util:.1}%",
                                    cfg.nest_time_secs
                                ))
                                .monospace()
                                .size(FS_SM)
                                .color(ACC_2),
                            );
                        }
                    });
                });
            });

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
        let occluded_for_canvas = match drawer_rect_opt {
            Some(dr) => Some(dr.union(pull_rect)),
            None => Some(pull_rect),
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

        // 4b. Rysowanie uchwytu wysuwania wkomponowanego w górną krawędź dolnego paska (na wierzchu szwu)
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

        // 5. Wąskie menu kontekstowe PPM dla formatki na płótnie
        if let Some((sheet_idx, inst_idx, part_id, part_name, is_frozen, menu_pos)) =
            self.ctx_menu_part.clone()
        {
            let mut open_pos = Some(menu_pos);
            let sheet_has_frozen = self
                .result
                .as_ref()
                .and_then(|r| r.sheets.get(sheet_idx))
                .is_some_and(|s| s.placed.iter().any(|p| p.frozen));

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
                if sheet_has_frozen {
                    m.separator();
                    if m.item(Some(Icon::Unfreeze), "Odmróź całą płytę", "", true) {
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
                                        Some(("nest_sw_mirror", &mut cfg.nest_allow_mirror, enabled)),
                                        &mut changed,
                                        |ui, chg, mirror_on| {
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
                                                (None, "Słój"),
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

                                            ui.add_space(4.0_f32);
                                            ui.horizontal(|ui| {
                                                ui.label(
                                                    RichText::new("Odbicia lustrzane (Mirror)")
                                                        .size(FS_SM)
                                                        .color(if mirror_on { TX } else { TX_3 }),
                                                );
                                            });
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
                                                enabled,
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
                                                enabled,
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
                                                enabled,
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
                                                enabled,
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
        let total_files = sheet_count + extra_html + extra_csv;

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

        let box_w = 264.0_f32;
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
                                            [134.0_f32, 16.0_f32],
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

        if trigger_repack_active {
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
        let floating_bar_union = fit_rect.union(pct_rect);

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

        // Przesuwanie kamery (ŚPM, Spacja+LPM lub LPM poza trybem przesuwania)
        let mmb_drag = response.dragged_by(egui::PointerButton::Middle)
            || (ui.input(|i| i.key_down(Key::Space)) && response.dragged());
        if !ptr_in_drawer
            && (mmb_drag
                || (!self.manual_move_mode && response.dragged_by(egui::PointerButton::Primary))
                || (self.manual_move_mode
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

        if self.manual_move_mode && !self.is_running {
            let mut remnant_dirty_sheet: Option<usize> = None;
            let primary_down = ui.input(|i| i.pointer.primary_down());
            if !primary_down {
                if let Some(prev_drag) = self.active_drag.take() {
                    remnant_dirty_sheet = Some(prev_drag.sheet_idx);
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
                        });
                        self.was_dragging_part = true;
                    }
                }
            }

            // Aktualizacja pozycji w trakcie przeciągania (detekcja kolizji + ślizganie w jagua-rs)
            if let (Some(ref mut drag), Some((mx, my))) = (&mut self.active_drag, pointer_mm) {
                if let Some(sheet_mut) = self
                    .result
                    .as_mut()
                    .and_then(|r| r.sheets.get_mut(drag.sheet_idx))
                {
                    if let Some(inst) = sheet_mut.placed.get_mut(drag.inst_idx) {
                        let target_tx = mx - drag.grab_offset_mm.0;
                        let target_ty = my - drag.grab_offset_mm.1;
                        let (new_tx, new_ty, blocked) = drag.collider.resolve_move(
                            inst.tx,
                            inst.ty,
                            target_tx,
                            target_ty,
                            inst.rotation_deg,
                            inst.reflected,
                        );
                        drag.collider
                            .apply_pose_to_instance(inst, new_tx, new_ty, inst.rotation_deg);
                        drag.blocked_last_frame = blocked;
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

            // Klawisz R obraca przeciąganą lub najechaną niezamrożoną formatkę o +90° CCW bez kolizji
            if ui.input(|i| i.key_pressed(Key::R)) && !ptr_in_drawer {
                let target_idx = self
                    .active_drag
                    .as_ref()
                    .map(|d| d.inst_idx)
                    .or(self.hovered_instance_idx);
                if let Some(t_idx) = target_idx {
                    let pre_rot_snap = self.snapshot_for_undo();
                    let mut rotated_ok = false;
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
                                if let Some((ntx, nty, nrot)) =
                                    col.try_rotate_90_ccw(&sheet_mut.placed[t_idx])
                                {
                                    col.apply_pose_to_instance(
                                        &mut sheet_mut.placed[t_idx],
                                        ntx,
                                        nty,
                                        nrot,
                                    );
                                    rotated_ok = true;
                                    if let (Some(ref mut drag), Some((mx, my))) =
                                        (&mut self.active_drag, pointer_mm)
                                    {
                                        drag.grab_offset_mm = (mx - ntx, my - nty);
                                        drag.collider = col;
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

                let pts: Vec<Pos2> = inst
                    .transformed_contour
                    .iter()
                    .map(|p| to_screen(p[0], p[1]))
                    .collect();

                if pts.len() >= 3 {
                    let base_tint = part_color_tint(inst.part_id);
                    let fill_col = if !is_enabled {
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
                                3.2_f32,
                                Color32::from_rgba_unmultiplied(
                                    fill_col.r(),
                                    fill_col.g(),
                                    fill_col.b(),
                                    38,
                                ),
                            ),
                        ));
                    }
                }

                // Warstwy wewnętrzne (z pełnym wsparciem odbicia lustrzanego `inst.reflected`!)
                if self.show_inner_layers {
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
                            let col = Color32::from_rgba_unmultiplied(r, g, b, 205);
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
                    let stroke = if drag_blocked_here {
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

                // Etykieta nazwy + #kopia + symbol ⇋ przy odbiciu lustrzanym
                if self.show_part_labels {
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

            if response.clicked() && !ptr_in_drawer {
                self.ctx_menu_part = None;
                self.ctx_menu_remnant = None;
                if let Some(h_idx) = self.hovered_instance_idx {
                    self.selected_part_id = Some(sheet.placed[h_idx].part_id);
                } else {
                    self.selected_part_id = None;
                }
            }

            if response.secondary_clicked() && !ptr_in_drawer {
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

fn draw_mini_part_outline(ui: &mut egui::Ui, pts: &[[f64; 2]], color: Color32) {
    let sz = Vec2::new(26.0, 18.0);
    let (r, _) = ui.allocate_exact_size(sz, Sense::hover());
    if !ui.is_rect_visible(r) || pts.len() < 3 {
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
    let inner = r.shrink(2.0);
    let sc = (inner.width() / dx as f32).min(inner.height() / dy as f32);
    let ox = inner.center().x - (dx as f32 * sc) * 0.5;
    let oy = inner.center().y + (dy as f32 * sc) * 0.5;
    let screen_pts: Vec<Pos2> = pts
        .iter()
        .map(|p| Pos2::new(ox + ((p[0] - min_x) as f32) * sc, oy - ((p[1] - min_y) as f32) * sc))
        .collect();
    ui.painter().add(Shape::closed_line(
        screen_pts,
        Stroke::new(1.1_f32, color),
    ));
}

fn draw_mini_sheet_thumbnail(ui: &mut egui::Ui, sheet: &NestedSheet, sz: Vec2) {
    let (r, _) = ui.allocate_exact_size(sz, Sense::hover());
    if !ui.is_rect_visible(r) {
        return;
    }
    let p = ui.painter();
    p.rect_filled(r, 0.0_f32, BG_0);
    p.rect_stroke(r, 0.0_f32, Stroke::new(1.0_f32, LINE_2), StrokeKind::Inside);
    let inner = r.shrink(2.0);
    let sl = sheet.sheet_length.max(1.0) as f32;
    let sw = sheet.sheet_width.max(1.0) as f32;
    let sc = (inner.width() / sl).min(inner.height() / sw);
    let ox = inner.center().x - sl * sc * 0.5;
    let oy_b = inner.center().y + sw * sc * 0.5;
    for inst in &sheet.placed {
        if inst.transformed_contour.len() >= 3 {
            let pts: Vec<Pos2> = inst
                .transformed_contour
                .iter()
                .map(|q| Pos2::new(ox + q[0] as f32 * sc, oy_b - q[1] as f32 * sc))
                .collect();
            p.add(Shape::closed_line(
                pts,
                Stroke::new(0.9_f32, ACC_2),
            ));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_nest_part_row_modern(
    ui: &mut egui::Ui,
    id_salt: impl std::hash::Hash,
    row_outer_w: f32,
    selected: bool,
    is_frozen: bool,
    enabled: &mut bool,
    name: &str,
    source_tag: &str,
    tag_col: Color32,
    can_delete_dxf: bool,
    length: f64,
    width: f64,
    thickness: f64,
    outline_pts: &[[f64; 2]],
    quantity: &mut usize,
    grain: GrainDirection,
    mirror_override: Option<bool>,
    placement_info: Option<&(usize, Vec<usize>)>,
    clicked_row: &mut bool,
    grain_cycled: &mut bool,
    mirror_cycled: &mut bool,
    open_ppm: &mut Option<Pos2>,
    delete_requested: &mut bool,
) {
    let row_id = ui.make_persistent_id(id_salt);
    let row_bg = if is_frozen && selected {
        Color32::from_rgb(24, 52, 38)
    } else if is_frozen {
        Color32::from_rgb(19, 38, 28)
    } else if selected {
        BG_SEL
    } else {
        BG_1
    };
    let inner_w = (row_outer_w - 20.0_f32).max(150.0_f32);

    let prev_hov = ui
        .ctx()
        .data_mut(|d| d.get_temp::<bool>(row_id.with("rhov")).unwrap_or(false));
    let act_alpha = ui
        .ctx()
        .animate_bool_with_time(row_id.with("act_a"), prev_hov, 0.10);

    let resp = Frame::NONE
        .fill(row_bg)
        .inner_margin(Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.set_width(inner_w);
            ui.set_max_width(inner_w);
            ui.spacing_mut().item_spacing.y = 3.0_f32;

            // Wiersz 1: checkbox + nazwa + tag STEP/DXF + akcje hover (⋯ i ✕)
            ui.horizontal(|ui| {
                draw_square_checkbox(ui, row_id.with("chk"), enabled);

                let mut title_rt = RichText::new(name)
                    .monospace()
                    .size(FS_MD)
                    .color(if *enabled { TX } else { TX_3 });
                if !*enabled {
                    title_rt = title_rt.strikethrough();
                }
                let reserve_r = if can_delete_dxf { 78.0 } else { 58.0 };
                let max_lbl_w = (inner_w - reserve_r).max(52.0_f32);
                let lbl_resp = ui.add_sized(
                    [max_lbl_w, 18.0_f32],
                    egui::Label::new(title_rt).truncate().sense(Sense::click()),
                );
                if lbl_resp.clicked() {
                    *clicked_row = true;
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    if act_alpha > 0.05 {
                        if can_delete_dxf {
                            let del_r = icon_btn(
                                ui,
                                &format!("r_del_{:?}", row_id),
                                Icon::Close,
                                18.0,
                                false,
                                true,
                                Some("Usuń formatkę DXF (Del)"),
                            );
                            if del_r.clicked() {
                                *delete_requested = true;
                            }
                        }
                        let more_r = icon_btn(
                            ui,
                            &format!("r_more_{:?}", row_id),
                            Icon::More,
                            18.0,
                            false,
                            true,
                            Some("Menu formatki (PPM)"),
                        );
                        if more_r.clicked() {
                            *open_ppm = Some(more_r.rect.left_bottom());
                        }
                    }
                    ui.label(
                        RichText::new(source_tag)
                            .monospace()
                            .size(FS_XS)
                            .color(tag_col),
                    );
                });
            });

            // Wiersz 2: miniatura konturu + wymiary + ilość (przeciąganie/kółko) + Słój / Lustro
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                draw_mini_part_outline(
                    ui,
                    outline_pts,
                    if *enabled { ACC_2 } else { TX_3 },
                );

                let dim_resp = ui.add(
                    egui::Label::new(
                        RichText::new(format!(
                            "{}×{}×{}",
                            format_num(length),
                            format_num(width),
                            format_num(thickness),
                        ))
                        .monospace()
                        .size(FS_XS)
                        .color(TX_2),
                    )
                    .sense(Sense::click()),
                );
                if dim_resp.clicked() {
                    *clicked_row = true;
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;

                    let (g_ico, g_txt, _g_col) = match grain {
                        GrainDirection::Length => (Icon::FlipH, "X", ACC_2),
                        GrainDirection::Width => (Icon::FlipV, "Y", WARN),
                        GrainDirection::None => (Icon::Refresh, "—", TX_3),
                    };
                    if btn(
                        ui,
                        BtnSpec::ghost(&format!("r_grn_{:?}", row_id), g_txt)
                            .icon(g_ico)
                            .height(20.0)
                            .tooltip("Kierunek słoja — kliknij, aby przełączyć"),
                    )
                    .clicked()
                    {
                        *grain_cycled = true;
                    }

                    if let Some(m_val) = mirror_override {
                        let m_lbl = if m_val { "TAK" } else { "NIE" };
                        if btn(
                            ui,
                            BtnSpec::ghost(&format!("r_mir_{:?}", row_id), m_lbl)
                                .icon(Icon::Mirror)
                                .active(m_val)
                                .height(20.0)
                                .tooltip("Nadpisanie lustra — kliknij, aby zmienić"),
                        )
                        .clicked()
                        {
                            *mirror_cycled = true;
                        }
                    }

                    // Pole ilości `xN` ze zmianą przeciąganiem, kółkiem myszy i dwuklikiem
                    let mut q_f = *quantity as f64;
                    if num_field_f64(
                        ui,
                        row_id.with("qty_nf"),
                        &mut q_f,
                        1.0..=999.0,
                        1.0,
                        0,
                        "szt",
                        None,
                        52.0,
                        20.0,
                        true,
                    ) {
                        *quantity = q_f.round().clamp(1.0, 999.0) as usize;
                    }
                });
            });

            // Wiersz 3 (tylko po wyliczeniu nestingu): czytelny stan rozmieszczenia np. "2/2 · P1, P2" lub ostrzeżenie
            if let Some((placed_cnt, sheet_nums)) = placement_info {
                if *enabled {
                    let needed = *quantity;
                    let missing = *placed_cnt < needed;
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        if missing {
                            icon_widget(ui, Icon::Warning, 11.0, WARN);
                        }
                        let sh_list = if sheet_nums.is_empty() {
                            String::new()
                        } else {
                            let tags: Vec<String> =
                                sheet_nums.iter().take(4).map(|n| format!("P{n}")).collect();
                            format!(" · {}", tags.join(", "))
                        };
                        let st_txt = if missing {
                            format!("Ułożono {placed_cnt}/{needed}{sh_list} (brak miejsca)")
                        } else {
                            format!("Ułożono {placed_cnt}/{needed}{sh_list}")
                        };
                        ui.label(
                            RichText::new(st_txt)
                                .monospace()
                                .size(FS_XS)
                                .color(if missing { WARN } else { OK }),
                        );
                    });
                }
            }
        })
        .response;

    let r = resp.rect;
    let is_row_hovered = ui.rect_contains_pointer(r);
    ui.ctx()
        .data_mut(|d| d.insert_temp(row_id.with("rhov"), is_row_hovered));

    if is_row_hovered {
        ui_kit::set_hint(
            ui.ctx(),
            "Klik: zaznacz (Ctrl+klik = zbiorczo) · PPM: menu formatki",
        );
    }
    if resp.interact(Sense::click()).secondary_clicked() {
        *open_ppm = ui.input(|i| i.pointer.interact_pos());
    }

    if is_frozen {
        ui.painter().line_segment(
            [r.left_top(), r.left_bottom()],
            Stroke::new(3.0_f32, OK),
        );
    } else if selected {
        ui.painter()
            .line_segment([r.left_top(), r.left_bottom()], Stroke::new(2.0_f32, ACC_2));
    }
    ui.painter()
        .line_segment([r.left_bottom(), r.right_bottom()], Stroke::new(1.0_f32, LINE));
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

fn part_color_tint(part_id: u64) -> Color32 {
    const PALETTE: [(u8, u8, u8); 8] = [
        (32, 96, 128),
        (46, 108, 78),
        (108, 82, 42),
        (82, 66, 118),
        (38, 108, 108),
        (112, 58, 68),
        (72, 98, 52),
        (58, 78, 122),
    ];
    let (r, g, b) = PALETTE[(part_id as usize) % PALETTE.len()];
    Color32::from_rgba_unmultiplied(r, g, b, 46)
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
