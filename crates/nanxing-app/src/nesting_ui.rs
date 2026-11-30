use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::Instant;

use egui::{
    Align2, Color32, CornerRadius, FontId, Frame, Key, Margin, Order, Pos2, Rect, RichText,
    ScrollArea, Sense, Shape, Stroke, StrokeKind, Vec2,
};
use nanxing_core::config::AppConfig;
use nanxing_core::csv_edges::update_csv_with_nesting_file;
use nanxing_core::dxf_reader::poly_bbox;
use nanxing_core::dxf_writer::{
    DxfEntity, aci_to_rgb, tessellate_dxf_open_polyline, tessellate_dxf_polyline,
    transform_dxf_entity_ex,
};
use nanxing_core::model::GrainDirection;
use nanxing_core::nest_report::{
    NEST_REPORT_FILENAME, NestReportOptions, render_nesting_html_report,
};
use nanxing_core::nesting::{
    FrozenPlacement, NestConfig, NestInputPart, NestResult, NestRotationMode, NestedSheet,
    export_nested_sheet_dxf, point_in_polygon, run_nesting_with_frozen,
};
use nanxing_core::{LoadedStepPanel, format_num};

use crate::theme::*;

const STEP_PART_ID_BASE: u64 = 10_000;
const DXF_PART_ID_BASE: u64 = 100_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NestLeftTab {
    Parts,
    Sheets,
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

enum WorkerMsg {
    Progress(NestResult),
    Finished(Result<NestResult, String>),
}

pub struct NestingUiState {
    pub mode_active: bool,
    pub left_tab: NestLeftTab,
    pub drawer_open: bool,
    pub export_modal_open: bool,
    pub loaded_csv_path: Option<PathBuf>,
    pub update_csv_on_export: bool,

    pub step_overrides: HashMap<String, StepNestOverride>,
    pub dxf_entries: Vec<StandaloneDxfEntry>,
    next_dxf_id: u64,

    pub active_sheet_idx: usize,
    pub show_unplaced_tab: bool,
    pub selected_part_id: Option<u64>,
    pub hovered_instance_idx: Option<usize>,
    /// (sheet_idx, inst_idx, part_id, part_name, is_frozen, menu_pos)
    pub ctx_menu_part: Option<(usize, usize, u64, String, bool, Pos2)>,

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
}

impl Default for NestingUiState {
    fn default() -> Self {
        Self {
            mode_active: false,
            left_tab: NestLeftTab::Parts,
            drawer_open: false,
            export_modal_open: false,
            loaded_csv_path: None,
            update_csv_on_export: true,
            step_overrides: HashMap::new(),
            dxf_entries: Vec::new(),
            next_dxf_id: DXF_PART_ID_BASE,
            active_sheet_idx: 0,
            show_unplaced_tab: false,
            selected_part_id: None,
            hovered_instance_idx: None,
            ctx_menu_part: None,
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
        }
    }
}

impl NestingUiState {
    pub fn reset_camera(&mut self) {
        self.zoom = 1.0;
        self.pan = Vec2::ZERO;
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
                                    "Nesting v0.5 zakończony: ułożono {n_placed} szt. na {n_sheets} płytach · Wykorzystanie: {util:.1}% ({:.1} s)",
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

    fn import_dxf_paths(&mut self, paths: &[PathBuf]) -> String {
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

        // Automatyczne przełączenie lewego panelu na zakładkę "Płyty" i schowanie wysuwanego menu
        self.left_tab = NestLeftTab::Sheets;
        self.drawer_open = false;
        self.ctx_menu_part = None;

        let frozen_placements = self.collect_frozen_placements();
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
            let outcome = run_nesting_with_frozen(
                &parts,
                &nest_cfg,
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
            "Uruchomiono nesting v0.5 dla {} poz. ({total_pcs} szt.)…",
            self.last_parts_snapshot.len()
        ))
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
                    "Zaktualizowano {fname}: dopisano kol. 35..38 (dopasowano {}/{} wierszy, układ górny lewy)",
                    stats.matched_rows, stats.total_rows
                ));
            }
        }

        Ok(format!(
            "Podpięto CSV: {fname} — uruchom nesting, a następnie kliknij ponownie CSV lub Eksport DXF"
        ))
    }

    pub fn export_sheets_dialog(
        &self,
        default_dir: &str,
        cfg: &AppConfig,
    ) -> Result<String, String> {
        let Some(ref res) = self.result else {
            return Err("Najpierw uruchom nesting, aby wygenerować arkusze".to_string());
        };
        if res.sheets.is_empty() {
            return Err("Brak ułożonych arkuszy do zapisania".to_string());
        }

        let mut dlg =
            rfd::FileDialog::new().set_title("Wybierz folder docelowy dla płyt DXF nestingu");
        if let Some(dir) = existing_dir(default_dir) {
            dlg = dlg.set_directory(dir);
        }
        let Some(folder) = dlg.pick_folder() else {
            return Err(String::new());
        };

        if let Err(e) = fs::create_dir_all(&folder) {
            return Err(format!("Nie można utworzyć folderu: {e}"));
        }

        let prefix = sanitize_export_prefix(&cfg.nest_export_prefix);
        let mut sheet_filenames = Vec::with_capacity(res.sheets.len());

        for (i, sheet) in res.sheets.iter().enumerate() {
            let fname = format!("{prefix}_{:02}.dxf", i + 1);
            let out_path = folder.join(&fname);
            let dxf_content = export_nested_sheet_dxf(sheet, &self.last_parts_snapshot);
            fs::write(&out_path, dxf_content)
                .map_err(|e| format!("Błąd zapisu {}: {e}", out_path.display()))?;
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
        if self.update_csv_on_export {
            if let Some(ref csv_path) = self.loaded_csv_path {
                let stats = update_csv_with_nesting_file(csv_path, &res.sheets)?;
                csv_note = format!(" + CSV ({}/{})", stats.matched_rows, stats.total_rows);
            }
        }

        Ok(format!(
            "Zapisano {} płyt ({prefix}_01.dxf…){report_note}{csv_note} w {}",
            res.sheets.len(),
            folder.display()
        ))
    }

    /// Zawartość lewego panelu (`left_panel`) w trybie Nesting v0.5:
    /// - u góry: dwie zakładki w postaci kart (`Formatki` | `Płyty`),
    /// - w środku: lista formatek lub lista wygenerowanych płyt,
    /// - na dole: menu przycisków `+ Dodaj DXF`, `+ Folder DXF`, `Wyczyść DXF` oraz pole wyszukiwania.
    pub fn draw_left_panel_contents(
        &mut self,
        ui: &mut egui::Ui,
        left_w: f32,
        step_panels: &mut [LoadedStepPanel],
        selected_step_idx: &mut usize,
        search_query: &mut String,
        cfg: &AppConfig,
    ) -> Option<String> {
        let mut status_msg: Option<String> = None;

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

        let sheet_cnt = self.result.as_ref().map(|r| r.sheets.len()).unwrap_or(0);

        // 1. Nagłówek lewego panelu
        Frame::NONE
            .fill(BG_2)
            .stroke(Stroke::new(1.0_f32, LINE))
            .inner_margin(Margin::symmetric(12, 6))
            .show(ui, |ui| {
                let inner_w = (left_w - 24.0_f32).max(80.0_f32);
                ui.set_width(inner_w);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("NESTING 2D")
                            .size(10.5_f32)
                            .strong()
                            .color(ACC_2),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("{total_positions} poz. · {total_pcs} szt."))
                                .monospace()
                                .size(10.5_f32)
                                .color(TX_2),
                        );
                    });
                });
            });

        // 2. Zakładki w postaci kart na górze (w miejscu dawnych przycisków DXF): Formatki | Płyty
        let tab_bar_h = 34.0_f32;
        let half_w = (left_w * 0.5).floor();
        let (tabs_rect, _) =
            ui.allocate_exact_size(Vec2::new(left_w, tab_bar_h), Sense::hover());
        let rect_parts = Rect::from_min_size(tabs_rect.left_top(), Vec2::new(half_w, tab_bar_h));
        let rect_sheets = Rect::from_min_max(
            Pos2::new(rect_parts.right(), tabs_rect.top()),
            tabs_rect.right_bottom(),
        );

        let parts_lbl = format!("Formatki ({total_positions})");
        let sheets_lbl = format!("Płyty ({sheet_cnt})");

        if draw_left_card_tab(
            ui,
            rect_parts,
            "nest_tab_parts",
            &parts_lbl,
            self.left_tab == NestLeftTab::Parts,
            false,
        )
        .clicked()
        {
            self.left_tab = NestLeftTab::Parts;
        }
        if draw_left_card_tab(
            ui,
            rect_sheets,
            "nest_tab_sheets",
            &sheets_lbl,
            self.left_tab == NestLeftTab::Sheets,
            self.is_running,
        )
        .clicked()
        {
            self.left_tab = NestLeftTab::Sheets;
        }

        // 3. Dolny dokowany panel lewej kolumny (przeniesione menu + Dodaj DXF / + Folder DXF / Wyczyść DXF + Szukaj + stopka)
        egui::TopBottomPanel::bottom("nest_left_bottom_dxf_menu")
            .frame(Frame::NONE.fill(BG_1))
            .show_inside(ui, |ui| {
                Frame::NONE
                    .fill(BG_1)
                    .stroke(Stroke::new(1.0_f32, LINE))
                    .inner_margin(Margin::symmetric(10, 7))
                    .show(ui, |ui| {
                        ui.set_max_width(left_w - 20.0_f32);
                        ui.spacing_mut().item_spacing = Vec2::new(5.0, 6.0);

                        ui.horizontal(|ui| {
                            if small_action_btn(ui, "+ Dodaj DXF", true)
                                .on_hover_text("Wczytaj pojedyncze pliki 2D .dxf z dysku")
                                .clicked()
                            {
                                status_msg = self.open_dxf_files_dialog(&cfg.default_open_dir);
                            }
                            if small_action_btn(ui, "+ Folder DXF", false)
                                .on_hover_text("Wczytaj wszystkie pliki .dxf z wybranego folderu")
                                .clicked()
                            {
                                status_msg = self.open_dxf_folder_dialog(&cfg.default_open_dir);
                            }
                            if !self.dxf_entries.is_empty()
                                && small_action_btn(ui, "Wyczyść DXF", false)
                                    .on_hover_text(
                                        "Usuń z listy zewnętrzne pliki DXF (formatki STEP zostają)",
                                    )
                                    .clicked()
                            {
                                self.dxf_entries.clear();
                                status_msg =
                                    Some("Wyczyszczono listę zewnętrznych plików DXF".to_string());
                            }
                        });

                        if self.left_tab == NestLeftTab::Parts {
                            ui.horizontal(|ui| {
                                let search_w = if search_query.is_empty() {
                                    ui.available_width()
                                } else {
                                    (ui.available_width() - 24.0_f32).max(80.0_f32)
                                };
                                ui.add(
                                    egui::TextEdit::singleline(search_query)
                                        .hint_text("Szukaj formatki…")
                                        .desired_width(search_w),
                                );
                                if !search_query.is_empty() && ui.small_button("✕").clicked() {
                                    search_query.clear();
                                }
                            });
                        }
                    });

                Frame::NONE
                    .fill(BG_2)
                    .stroke(Stroke::new(1.0_f32, LINE))
                    .inner_margin(Margin::symmetric(12, 6))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let footer_txt = if let Some(ref res) = self.result {
                            format!(
                                "Płyt: {} · Wyk.: {:.1}% · Odpad: {:.2} m²",
                                res.sheets.len(),
                                res.total_utilization_pct,
                                res.total_waste_m2
                            )
                        } else {
                            format!("Do rozkroju: {total_positions} poz. · {total_pcs} szt.")
                        };
                        ui.label(
                            RichText::new(footer_txt)
                                .monospace()
                                .size(10.2_f32)
                                .color(TX_2),
                        );
                    });
            });

        // 4. Środkowa przewijana zawartość wybranej karty (Formatki albo Płyty)
        match self.left_tab {
            NestLeftTab::Parts => {
                self.draw_left_parts_list(ui, left_w, step_panels, selected_step_idx, search_query);
            }
            NestLeftTab::Sheets => {
                self.draw_left_sheets_list(ui, left_w);
            }
        }

        status_msg
    }

    fn draw_left_parts_list(
        &mut self,
        ui: &mut egui::Ui,
        left_w: f32,
        step_panels: &mut [LoadedStepPanel],
        selected_step_idx: &mut usize,
        search_query: &str,
    ) {
        let q = search_query.trim().to_lowercase();
        ScrollArea::vertical()
            .id_salt("nesting_left_parts_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let row_outer_w = ui.available_width().min(left_w);
                ui.set_max_width(row_outer_w);
                ui.spacing_mut().item_spacing = Vec2::ZERO;

                if step_panels.is_empty() && self.dxf_entries.is_empty() {
                    ui.add_space(28.0_f32);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new("Brak formatek do rozkroju")
                                .size(11.5_f32)
                                .color(TX_2),
                        );
                        ui.add_space(4.0_f32);
                        ui.label(
                            RichText::new("Użyj '+ Dodaj DXF' na dole\nlub otwórz folder STEP")
                                .size(10.5_f32)
                                .color(TX_3),
                        );
                    });
                }

                let frozen_ids: std::collections::HashSet<u64> = self
                    .result
                    .as_ref()
                    .map(|r| {
                        r.sheets
                            .iter()
                            .flat_map(|s| s.placed.iter())
                            .filter(|inst| inst.frozen)
                            .map(|inst| inst.part_id)
                            .collect()
                    })
                    .unwrap_or_default();

                let mut pending_select_part: Option<u64> = None;

                // 1. Formatki wczytane ze STEP
                for (idx, loaded) in step_panels.iter_mut().enumerate() {
                    if !q.is_empty()
                        && !loaded.program.name.to_lowercase().contains(&q)
                        && !loaded.program.id.to_lowercase().contains(&q)
                    {
                        continue;
                    }

                    let part_id = STEP_PART_ID_BASE + idx as u64;
                    let is_sel = self.selected_part_id == Some(part_id);
                    let mut enabled = !loaded.manual_skip;
                    let ov = self
                        .step_overrides
                        .entry(loaded.file_stem.clone())
                        .or_default();
                    let cur_grain = ov.grain_override.unwrap_or(loaded.dxf_program.grain);

                    let mut clicked_row = false;
                    let mut grain_cycled = false;
                    let mut mirror_cycled = false;

                    let step_holes = loaded
                        .dxf_program
                        .operations
                        .iter()
                        .filter(|op| {
                            matches!(
                                op,
                                nanxing_core::model::Operation::MillPocket {
                                    is_through: true,
                                    ..
                                }
                            )
                        })
                        .count();
                    let step_slanted = {
                        let pts = &loaded.dxf_program.outline;
                        pts.len() >= 3
                            && (0..pts.len()).any(|i| {
                                let a = pts[i];
                                let b = pts[(i + 1) % pts.len()];
                                let dx = (b.x - a.x).abs();
                                let dy = (b.y - a.y).abs();
                                let l = dx.hypot(dy);
                                l >= 25.0 && dx > 0.07 * l && dy > 0.07 * l
                            })
                    };

                    draw_nest_part_row_inner(
                        ui,
                        ("step_nest_row", idx),
                        row_outer_w,
                        is_sel,
                        frozen_ids.contains(&part_id),
                        &mut enabled,
                        &loaded.program.name,
                        "STEP",
                        ACC_2,
                        loaded.dxf_program.length,
                        loaded.dxf_program.width,
                        loaded.dxf_program.thickness,
                        &mut ov.quantity,
                        cur_grain,
                        ov.mirror_override,
                        step_slanted,
                        step_holes,
                        &mut clicked_row,
                        &mut grain_cycled,
                        &mut mirror_cycled,
                    );

                    loaded.manual_skip = !enabled;
                    if grain_cycled {
                        ov.grain_override = Some(cycle_grain(cur_grain));
                    }
                    if mirror_cycled {
                        ov.mirror_override = cycle_mirror_override(ov.mirror_override);
                    }
                    if clicked_row {
                        *selected_step_idx = idx;
                        pending_select_part = Some(part_id);
                    }
                }

                // 2. Zewnętrzne formatki DXF
                let cur_selected_id = self.selected_part_id;
                for entry in self.dxf_entries.iter_mut() {
                    if !q.is_empty() && !entry.part.name.to_lowercase().contains(&q) {
                        continue;
                    }
                    let part_id = entry.id;
                    let is_sel = cur_selected_id == Some(part_id);
                    let cur_grain = entry.part.grain;
                    let mut clicked_row = false;
                    let mut grain_cycled = false;
                    let mut mirror_cycled = false;

                    draw_nest_part_row_inner(
                        ui,
                        ("dxf_nest_row", part_id),
                        row_outer_w,
                        is_sel,
                        frozen_ids.contains(&part_id),
                        &mut entry.enabled,
                        &entry.part.name,
                        "DXF",
                        OK,
                        entry.part.length,
                        entry.part.width,
                        entry.part.thickness,
                        &mut entry.part.quantity,
                        cur_grain,
                        entry.part.mirror_override,
                        entry.part.has_slanted_edge,
                        entry.part.inner_holes.len(),
                        &mut clicked_row,
                        &mut grain_cycled,
                        &mut mirror_cycled,
                    );

                    if grain_cycled {
                        entry.part.grain = cycle_grain(cur_grain);
                    }
                    if mirror_cycled {
                        entry.part.mirror_override =
                            cycle_mirror_override(entry.part.mirror_override);
                    }
                    if clicked_row {
                        pending_select_part = Some(part_id);
                    }
                }

                if let Some(pid) = pending_select_part {
                    self.select_part_and_jump_to_sheet(pid);
                }
            });
    }

    fn draw_left_sheets_list(&mut self, ui: &mut egui::Ui, left_w: f32) {
        ScrollArea::vertical()
            .id_salt("nesting_left_sheets_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let row_outer_w = ui.available_width().min(left_w);
                ui.set_max_width(row_outer_w);
                ui.spacing_mut().item_spacing = Vec2::ZERO;

                let Some(ref res) = self.result else {
                    ui.add_space(32.0_f32);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new("Brak wyliczonych płyt")
                                .size(11.5_f32)
                                .color(TX_2),
                        );
                        ui.add_space(4.0_f32);
                        ui.label(
                            RichText::new(
                                "Kliknij zielony przycisk\n▶ URUCHOM NESTING na dole",
                            )
                            .size(10.5_f32)
                            .color(TX_3),
                        );
                    });
                    return;
                };

                if self.is_running {
                    Frame::NONE
                        .fill(Color32::from_rgb(38, 28, 14))
                        .stroke(Stroke::new(1.0_f32, WARN))
                        .inner_margin(Margin::symmetric(10, 6))
                        .show(ui, |ui| {
                            ui.set_width((row_outer_w - 20.0_f32).max(100.0_f32));
                            ui.label(
                                RichText::new(format!("⟳ {}", res.phase_label))
                                    .monospace()
                                    .size(10.2_f32)
                                    .color(WARN),
                            );
                        });
                }

                let mut clicked_sheet: Option<usize> = None;
                let mut clicked_unplaced = false;
                let inner_w = (row_outer_w - 22.0_f32).max(160.0_f32);

                for (s_i, sheet) in res.sheets.iter().enumerate() {
                    let is_active = !self.show_unplaced_tab && self.active_sheet_idx == s_i;
                    let bg = if is_active { BG_SEL } else { BG_1 };
                    let util_col = if sheet.utilization_pct >= 75.0 {
                        OK
                    } else if sheet.utilization_pct >= 50.0 {
                        ACC_2
                    } else {
                        WARN
                    };

                    let resp = Frame::NONE
                        .fill(bg)
                        .inner_margin(Margin::symmetric(11, 8))
                        .show(ui, |ui| {
                            ui.set_width(inner_w);
                            ui.spacing_mut().item_spacing.y = 4.0_f32;

                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!("Płyta {}", s_i + 1))
                                        .monospace()
                                        .size(11.8_f32)
                                        .strong()
                                        .color(if is_active { Color32::WHITE } else { TX }),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            RichText::new(format!("{:.1}%", sheet.utilization_pct))
                                                .monospace()
                                                .size(11.5_f32)
                                                .strong()
                                                .color(util_col),
                                        );
                                    },
                                );
                            });

                            ui.add(
                                egui::Label::new(
                                    RichText::new(format!(
                                        "{} · {}×{}",
                                        sheet.material_group,
                                        format_num(sheet.sheet_length),
                                        format_num(sheet.sheet_width)
                                    ))
                                    .monospace()
                                    .size(10.0_f32)
                                    .color(TX_2),
                                )
                                .truncate(),
                            );

                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "Elementów: {} szt.  ·  Odpad: {:.2} m²",
                                        sheet.placed.len(),
                                        sheet.waste_m2
                                    ))
                                    .monospace()
                                    .size(10.0_f32)
                                    .color(TX_3),
                                );
                            });

                            // Mini pasek wykorzystania powierzchni płyty
                            let (bar_rect, _) = ui.allocate_exact_size(
                                Vec2::new(inner_w, 5.0_f32),
                                Sense::hover(),
                            );
                            ui.painter().rect_filled(bar_rect, 0.0_f32, BG_0);
                            let fill_w =
                                bar_rect.width() * (sheet.utilization_pct as f32 / 100.0).clamp(0.0, 1.0);
                            let fill_rect = Rect::from_min_size(
                                bar_rect.left_top(),
                                Vec2::new(fill_w, bar_rect.height()),
                            );
                            ui.painter().rect_filled(fill_rect, 0.0_f32, util_col);

                            // Znaczniki użytych mechanizmów Bloku A na tej płycie
                            if sheet.paired_instances > 0
                                || sheet.frame_nested_instances > 0
                                || sheet.mirrored_instances > 0
                            {
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 2.0);
                                    if sheet.paired_instances > 0 {
                                        ui.label(
                                            RichText::new(format!(
                                                "◸ Pary: {}",
                                                sheet.paired_instances / 2
                                            ))
                                            .monospace()
                                            .size(9.5_f32)
                                            .color(ACC_2),
                                        );
                                    }
                                    if sheet.frame_nested_instances > 0 {
                                        ui.label(
                                            RichText::new(format!(
                                                "回 W ramach: {}",
                                                sheet.frame_nested_instances
                                            ))
                                            .monospace()
                                            .size(9.5_f32)
                                            .color(OK),
                                        );
                                    }
                                    if sheet.mirrored_instances > 0 {
                                        ui.label(
                                            RichText::new(format!(
                                                "⇋ Lustro: {}",
                                                sheet.mirrored_instances
                                            ))
                                            .monospace()
                                            .size(9.5_f32)
                                            .color(WARN),
                                        );
                                    }
                                });
                            }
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

                    if resp
                        .interact(Sense::click())
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        clicked_sheet = Some(s_i);
                    }
                }

                if !res.unplaced.is_empty() {
                    let unp_cnt: usize = res.unplaced.iter().map(|u| u.quantity).sum();
                    let is_act = self.show_unplaced_tab;
                    let resp = Frame::NONE
                        .fill(if is_act {
                            Color32::from_rgb(48, 30, 14)
                        } else {
                            Color32::from_rgb(30, 20, 12)
                        })
                        .inner_margin(Margin::symmetric(11, 8))
                        .show(ui, |ui| {
                            ui.set_width(inner_w);
                            ui.label(
                                RichText::new(format!("▲ Niezmieszczone ({unp_cnt} szt.)"))
                                    .monospace()
                                    .size(11.0_f32)
                                    .strong()
                                    .color(WARN),
                            );
                            ui.label(
                                RichText::new("Kliknij, aby sprawdzić przyczynę")
                                    .size(10.0_f32)
                                    .color(TX_2),
                            );
                        })
                        .response;
                    let r = resp.rect;
                    ui.painter()
                        .line_segment([r.left_bottom(), r.right_bottom()], Stroke::new(1.0_f32, WARN));
                    if resp
                        .interact(Sense::click())
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        clicked_unplaced = true;
                    }
                }

                if let Some(idx) = clicked_sheet {
                    self.active_sheet_idx = idx;
                    self.show_unplaced_tab = false;
                }
                if clicked_unplaced {
                    self.show_unplaced_tab = true;
                }
            });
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

    /// Rysuje środkowe okno w trybie Nesting v0.5:
    /// - u góry: pojedyncza niezasłaniana linia stanu obecnie otwartej płyty,
    /// - na dole: kompaktowy pasek podstawowych opcji + duży kolorowy przycisk,
    /// - w środku: pełnowymiarowe pole płyty,
    /// - nad dolnym paskiem (gdy otwarte): wysuwany w górę segment zaawansowanych sekcji przysłaniający dół płyty.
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
            } else if self.drawer_open {
                self.drawer_open = false;
            }
        }

        // 1. Kompaktowy dolny pasek z najczęściej używanymi parametrami + przycisk wysuwanego segmentu
        let center_left_x = ui.max_rect().left();
        let center_width = ui.max_rect().width();

        let bottom_resp = egui::TopBottomPanel::bottom("nesting_bottom_controls")
            .exact_height(62.0_f32)
            .frame(
                Frame::NONE
                    .fill(BG_2)
                    .stroke(Stroke::new(1.0_f32, LINE_2))
                    .inner_margin(Margin::symmetric(12, 7)),
            )
            .show_inside(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 7.0_f32;

                    ui.label(
                        RichText::new("PŁYTA:")
                            .size(10.5_f32)
                            .strong()
                            .color(ACC_2),
                    );
                    if ui
                        .add(
                            egui::DragValue::new(&mut cfg.nest_sheet_length)
                                .speed(10.0)
                                .range(200.0..=6000.0)
                                .prefix("Dł "),
                        )
                        .changed()
                    {
                        cfg_changed = true;
                    }
                    ui.label(RichText::new("×").color(TX_3));
                    if ui
                        .add(
                            egui::DragValue::new(&mut cfg.nest_sheet_width)
                                .speed(10.0)
                                .range(200.0..=4000.0)
                                .prefix("Sz ")
                                .suffix(" mm"),
                        )
                        .changed()
                    {
                        cfg_changed = true;
                    }

                    egui::ComboBox::from_id_salt("nest_sheet_presets_cb")
                        .selected_text("Format…")
                        .width(78.0_f32)
                        .show_ui(ui, |ui| {
                            for (lbl, pl, pw) in [
                                ("2800 × 2070 mm (Meblowa)", 2800.0, 2070.0),
                                ("2500 × 1250 mm (OSB / Sklejka)", 2500.0, 1250.0),
                                ("2440 × 1220 mm (OSB / MDF)", 2440.0, 1220.0),
                                ("3050 × 1300 mm (HPL / Kompakt)", 3050.0, 1300.0),
                                ("2070 × 1400 mm (Połówka)", 2070.0, 1400.0),
                            ] {
                                if ui.selectable_label(false, lbl).clicked() {
                                    cfg.nest_sheet_length = pl;
                                    cfg.nest_sheet_width = pw;
                                    cfg_changed = true;
                                }
                            }
                        });

                    ui.separator();
                    ui.label(RichText::new("Obrzyn:").size(10.5_f32).color(TX_2));
                    if ui
                        .add(
                            egui::DragValue::new(&mut cfg.nest_trim_mm)
                                .speed(0.5)
                                .range(0.0..=150.0)
                                .suffix(" mm"),
                        )
                        .on_hover_text("Bezpieczny margines od zewnętrznej krawędzi płyty")
                        .changed()
                    {
                        cfg_changed = true;
                    }

                    ui.label(RichText::new("Frez/Luz:").size(10.5_f32).color(TX_2));
                    if ui
                        .add(
                            egui::DragValue::new(&mut cfg.nest_kerf_mm)
                                .speed(0.5)
                                .range(0.0..=80.0)
                                .suffix(" mm"),
                        )
                        .on_hover_text("Minimalny odstęp między formatkami (średnica freza + zapas)")
                        .changed()
                    {
                        cfg_changed = true;
                    }

                    ui.label(RichText::new("Czas:").size(10.5_f32).color(TX_2));
                    if ui
                        .add(
                            egui::DragValue::new(&mut cfg.nest_time_secs)
                                .speed(1.0)
                                .range(2..=300)
                                .suffix(" s"),
                        )
                        .changed()
                    {
                        cfg_changed = true;
                    }

                    ui.separator();

                    // Przycisk otwierający / chowający wysuwany w górę segment zaawansowanych parametrów
                    let active_blok_a = [
                        cfg.nest_allow_mirror,
                        cfg.nest_pair_slanted,
                        cfg.nest_fill_frame_holes,
                    ]
                    .into_iter()
                    .filter(|&b| b)
                    .count();
                    let drawer_lbl = if self.drawer_open {
                        format!("▼ Ukryj opcje ({active_blok_a}/3)")
                    } else {
                        format!("▲ Zaawansowane ({active_blok_a}/3)")
                    };
                    if preset_chip(ui, &drawer_lbl, self.drawer_open)
                        .on_hover_text(
                            "Wysuń panel dokładnych parametrów (Odbicia lustrzane, Parowanie skosów, Wypełnianie ram, Silnik sparrow)",
                        )
                        .clicked()
                    {
                        self.drawer_open = !self.drawer_open;
                    }

                    // Prawa strona: Duży kolorowy przycisk Nesting + Eksport DXF
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0_f32;

                        let elapsed_s = self
                            .run_started_at
                            .map(|t| t.elapsed().as_secs_f32())
                            .unwrap_or(0.0);
                        if draw_big_nesting_button(
                            ui,
                            self.is_running,
                            elapsed_s,
                            cfg.nest_time_secs,
                        )
                        .clicked()
                        {
                            if self.is_running {
                                self.stop_worker();
                                status_msg =
                                    Some("Zatrzymywanie optymalizacji nestingu…".to_string());
                            } else {
                                match self.start_nesting(ctx, step_panels, cfg) {
                                    Ok(msg) => status_msg = Some(msg),
                                    Err(err) => status_msg = Some(err),
                                }
                            }
                        }

                        let has_sheets = self
                            .result
                            .as_ref()
                            .is_some_and(|r| !r.sheets.is_empty());
                        if draw_export_sheets_button(ui, has_sheets && !self.is_running)
                            .on_hover_text(
                                "Zapisz ułożone płyty jako .dxf (z własnym prefiksem) oraz opcjonalny raport nest_raport.html",
                            )
                            .clicked()
                            && has_sheets
                            && !self.is_running
                        {
                            self.export_modal_open = true;
                        }
                    });
                });
            });
        let bottom_bar_top_y = bottom_resp.response.rect.top();

        // 2. Górny pasek stanu — wyłącznie JEDNA czysta linia z informacją o aktualnie otwartej płycie (zero zakładek i nakładania tekstu!)
        egui::TopBottomPanel::top("nesting_single_status_line")
            .exact_height(28.0_f32)
            .frame(
                Frame::NONE
                    .fill(BG_1)
                    .stroke(Stroke::new(1.0_f32, LINE))
                    .inner_margin(Margin::symmetric(12, 5)),
            )
            .show_inside(ui, |ui| {
                let line_w = ui.available_width();
                let (line_text, line_col) = self.build_active_sheet_status_line(cfg);
                ui.add_sized(
                    [line_w, 18.0_f32],
                    egui::Label::new(
                        RichText::new(line_text)
                            .monospace()
                            .size(10.8_f32)
                            .color(line_col),
                    )
                    .truncate(),
                );
            });

        // Wylicz prostokąt wysuwanego segmentu, żeby zablokować przypadkowy zoom/klik płyty pod spodem
        let drawer_h = 186.0_f32;
        let drawer_rect_opt = self.drawer_open.then(|| {
            Rect::from_min_size(
                Pos2::new(center_left_x, (bottom_bar_top_y - drawer_h).max(40.0_f32)),
                Vec2::new(center_width, drawer_h),
            )
        });

        // 3. Główne pole nestingowe (wysuwany segment nie zmniejsza jego rozmiaru — przysłania je od dołu)
        if self.show_unplaced_tab {
            self.draw_unplaced_list(ui);
        } else {
            self.draw_sheet_canvas(ui, step_panels, cfg, drawer_rect_opt);
        }

        // 4. Wysuwany w górę segment zaawansowanych opcji (przysłania dolną część płyty, podzielony na 4 sekcje)
        if let Some(d_rect) = drawer_rect_opt {
            if self.draw_slide_up_drawer(ctx, d_rect, cfg) {
                cfg_changed = true;
            }
        }

        // 5. Menu kontekstowe PPM dla formatki na płycie (bez błękitnych otoczek, krótkie polecenia)
        if let Some((sheet_idx, inst_idx, part_id, part_name, is_frozen, menu_pos)) =
            self.ctx_menu_part.clone()
        {
            let sheet_has_frozen = self
                .result
                .as_ref()
                .and_then(|r| r.sheets.get(sheet_idx))
                .is_some_and(|s| s.placed.iter().any(|p| p.frozen));
            let mut close_menu = false;

            let area_resp = egui::Area::new(egui::Id::new("nest_sheet_part_ctx_menu"))
                .order(Order::Foreground)
                .fixed_pos(menu_pos)
                .show(ctx, |ui| {
                    Frame::NONE
                        .fill(BG_1)
                        .stroke(Stroke::new(1.0_f32, LINE_2))
                        .inner_margin(Margin::same(4))
                        .show(ui, |ui| {
                            ui.set_min_width(126.0_f32);
                            ui.spacing_mut().item_spacing.y = 2.0_f32;

                            let freeze_lbl = if is_frozen { "Odmróź" } else { "Zamróź" };
                            let freeze_col = if is_frozen { TX } else { Color32::from_rgb(96, 224, 148) };
                            if draw_ctx_menu_item(ui, freeze_lbl, freeze_col) {
                                if let Some(new_state) =
                                    self.toggle_freeze_instance(sheet_idx, inst_idx)
                                {
                                    status_msg = Some(if new_state {
                                        format!("Zamrożono: {part_name}")
                                    } else {
                                        format!("Odmrożono: {part_name}")
                                    });
                                }
                                close_menu = true;
                            }

                            if draw_ctx_menu_item(ui, "Odznacz", TX) {
                                if self.uncheck_part_by_id(part_id, step_panels) {
                                    // Odznaczona formatka nie powinna pozostać zamrożona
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
                                close_menu = true;
                            }

                            if sheet_has_frozen {
                                ui.add_space(2.0_f32);
                                let sep_r = ui.available_rect_before_wrap();
                                ui.painter().line_segment(
                                    [
                                        Pos2::new(sep_r.left() + 4.0, sep_r.top()),
                                        Pos2::new(sep_r.right() - 4.0, sep_r.top()),
                                    ],
                                    Stroke::new(1.0_f32, LINE),
                                );
                                ui.add_space(3.0_f32);
                                if draw_ctx_menu_item(ui, "Odmróź płytę", TX_2) {
                                    let cnt = self.unfreeze_sheet(sheet_idx);
                                    status_msg = Some(format!(
                                        "Odmrożono {cnt} formatek na płycie {}",
                                        sheet_idx + 1
                                    ));
                                    close_menu = true;
                                }
                            }
                        });
                });
            let clicked_outside = ctx.input(|i| i.pointer.any_pressed())
                && ctx
                    .input(|i| i.pointer.interact_pos())
                    .is_some_and(|p| !area_resp.response.rect.contains(p));
            if close_menu || clicked_outside {
                self.ctx_menu_part = None;
            }
        }

        // 6. Okno dialogowe eksportu DXF (prefiks nazwy płyt + opcja nest_raport.html)
        if self.export_modal_open {
            if let Some(msg) = self.draw_export_modal(ctx, cfg, &mut cfg_changed) {
                status_msg = Some(msg);
            }
        }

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
        let res = self.result.as_mut()?;
        let sheet = res.sheets.get_mut(sheet_idx)?;
        let inst = sheet.placed.get_mut(inst_idx)?;
        inst.frozen = !inst.frozen;
        Some(inst.frozen)
    }

    fn unfreeze_sheet(&mut self, sheet_idx: usize) -> usize {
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

    fn build_active_sheet_status_line(&self, cfg: &AppConfig) -> (String, Color32) {
        let Some(ref res) = self.result else {
            return (
                format!(
                    "Płyta bazowa: {} × {} mm  ·  Obrzyn: {} mm  ·  Frez/Luz: {} mm  ·  Gotowy do uruchomienia",
                    format_num(cfg.nest_sheet_length),
                    format_num(cfg.nest_sheet_width),
                    format_num(cfg.nest_trim_mm),
                    format_num(cfg.nest_kerf_mm),
                ),
                TX_2,
            );
        };

        if self.show_unplaced_tab {
            let unp_cnt: usize = res.unplaced.iter().map(|u| u.quantity).sum();
            return (
                format!(
                    "Widok: Niezmieszczone elementy ({unp_cnt} szt.)  ·  Przełącz płytę w zakładce 'Płyty' po lewej stronie"
                ),
                WARN,
            );
        }

        if let Some(sheet) = res.sheets.get(self.active_sheet_idx) {
            let mut extras: Vec<String> = Vec::new();
            if sheet.paired_instances > 0 {
                extras.push(format!("pary skosów: {}", sheet.paired_instances / 2));
            }
            if sheet.frame_nested_instances > 0 {
                extras.push(format!("w ramach: {}", sheet.frame_nested_instances));
            }
            if sheet.mirrored_instances > 0 {
                extras.push(format!("lustro: {}", sheet.mirrored_instances));
            }
            let extra_str = if extras.is_empty() {
                String::new()
            } else {
                format!("  ·  [{}]", extras.join(", "))
            };

            let run_prefix = if self.is_running {
                format!("⟳ {}   |   ", res.phase_label)
            } else {
                String::new()
            };

            let txt = format!(
                "{run_prefix}Otwarta: Płyta {} z {} ({})  ·  {}×{} mm  ·  Elementów: {} szt.  ·  Wykorzystanie: {:.1}%  ·  Odpad płyty: {:.2} m²{extra_str}",
                self.active_sheet_idx + 1,
                res.sheets.len(),
                sheet.material_group,
                format_num(sheet.sheet_length),
                format_num(sheet.sheet_width),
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
        cfg: &mut AppConfig,
    ) -> bool {
        let mut changed = false;

        egui::Area::new(egui::Id::new("nesting_slideup_advanced_drawer"))
            .order(Order::Foreground)
            .fixed_pos(d_rect.left_top())
            .show(ctx, |ui| {
                ui.set_min_size(d_rect.size());
                ui.set_max_size(d_rect.size());

                // Tło przysłaniające płytę z wyraźną górną krawędzią akcentową
                let p = ui.painter();
                p.rect_filled(
                    Rect::from_min_max(
                        d_rect.left_top() - Vec2::new(0.0, 6.0),
                        d_rect.right_top(),
                    ),
                    0.0_f32,
                    Color32::from_rgba_unmultiplied(0, 0, 0, 120),
                );

                Frame::NONE
                    .fill(Color32::from_rgb(19, 21, 24))
                    .stroke(Stroke::new(1.0_f32, LINE_2))
                    .inner_margin(Margin::symmetric(14, 10))
                    .show(ui, |ui| {
                        ui.set_width((d_rect.width() - 28.0_f32).max(200.0_f32));
                        ui.set_height((d_rect.height() - 20.0_f32).max(120.0_f32));

                        // Górna linia akcentowa
                        ui.painter().line_segment(
                            [d_rect.left_top(), d_rect.right_top()],
                            Stroke::new(2.0_f32, ACC_2),
                        );

                        // Pasek tytułowy wysuwanego segmentu
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(
                                    "ZAAWANSOWANE PARAMETRY NESTINGU  ·  KAŻDĄ FUNKCJĘ MOŻNA WYŁĄCZYĆ W RAZIE POTRZEBY",
                                )
                                .size(10.5_f32)
                                .strong()
                                .color(ACC_2),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if small_action_btn(ui, "✕ Zamknij panel (Esc)", false)
                                        .clicked()
                                    {
                                        self.drawer_open = false;
                                    }
                                    if small_action_btn(ui, "↺ Przywróć domyślne", false)
                                        .on_hover_text(
                                            "Przywróć bezpieczne domyślne parametry algorytmu nestingu",
                                        )
                                        .clicked()
                                    {
                                        let def = AppConfig::default();
                                        cfg.nest_rotation_mode = def.nest_rotation_mode;
                                        cfg.nest_allow_mirror = def.nest_allow_mirror;
                                        cfg.nest_mirror_skip_asymmetric =
                                            def.nest_mirror_skip_asymmetric;
                                        cfg.nest_pair_slanted = def.nest_pair_slanted;
                                        cfg.nest_pair_min_gain_pct = def.nest_pair_min_gain_pct;
                                        cfg.nest_fill_frame_holes = def.nest_fill_frame_holes;
                                        cfg.nest_min_hole_dim_mm = def.nest_min_hole_dim_mm;
                                        cfg.nest_workers = def.nest_workers;
                                        cfg.nest_simplify_tol = def.nest_simplify_tol;
                                        cfg.nest_explore_pct = def.nest_explore_pct;
                                        cfg.nest_rng_seed = def.nest_rng_seed;
                                        cfg.nest_group_by_material = def.nest_group_by_material;
                                        changed = true;
                                    }
                                },
                            );
                        });

                        ui.add_space(6.0_f32);

                        // 4 równe sekcje w kolumnach
                        ui.columns(4, |cols| {
                            // ── SEKCJA 1: OBRÓT I ODBICIA LUSTRZANE ──
                            draw_drawer_section(&mut cols[0], "1. OBRÓT I LUSTRO", |ui| {
                                let cur_rot =
                                    NestRotationMode::from_ini_str(&cfg.nest_rotation_mode);
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
                                    for mode in [
                                        NestRotationMode::RespectGrain,
                                        NestRotationMode::Step90,
                                        NestRotationMode::Step5,
                                        NestRotationMode::Continuous,
                                    ] {
                                        if preset_chip(ui, mode.label(), cur_rot == mode).clicked()
                                        {
                                            cfg.nest_rotation_mode = mode.as_ini_str().to_string();
                                            changed = true;
                                        }
                                    }
                                });
                                ui.add_space(4.0_f32);
                                if ui
                                    .checkbox(
                                        &mut cfg.nest_allow_mirror,
                                        "Odbicia lustrzane (Mirror — OSB / stelaże)",
                                    )
                                    .on_hover_text(
                                        "Pozwala algorytmowi odbijać formatki na lewą stronę w celu lepszego zazębienia",
                                    )
                                    .changed()
                                {
                                    changed = true;
                                }
                                ui.add_enabled_ui(cfg.nest_allow_mirror, |ui| {
                                    if ui
                                        .checkbox(
                                            &mut cfg.nest_mirror_skip_asymmetric,
                                            "Chroń jednostronne obróbki przed lustrem",
                                        )
                                        .on_hover_text(
                                            "Blokuje odbicie lustrzane dla formatek posiadających nieprzelotowe wiercenia, nuty lub gniazda",
                                        )
                                        .changed()
                                    {
                                        changed = true;
                                    }
                                });
                            });

                            // ── SEKCJA 2: INTELIGENCJA KSZTAŁTÓW (BLOK A) ──
                            draw_drawer_section(
                                &mut cols[1],
                                "2. PAROWANIE SKOSÓW I RAMY",
                                |ui| {
                                    if ui
                                        .checkbox(
                                            &mut cfg.nest_pair_slanted,
                                            "Paruj skośne formatki w prostokąty",
                                        )
                                        .on_hover_text(
                                            "Wstępnie składa pary trójkątów/trapezów przeciwprostokątnymi w zwarte bloki",
                                        )
                                        .changed()
                                    {
                                        changed = true;
                                    }
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new("Min. zysk pary:")
                                                .size(10.2_f32)
                                                .color(TX_2),
                                        );
                                        if ui
                                            .add_enabled(
                                                cfg.nest_pair_slanted,
                                                egui::DragValue::new(&mut cfg.nest_pair_min_gain_pct)
                                                    .speed(0.5)
                                                    .range(1.0..=50.0)
                                                    .suffix(" %"),
                                            )
                                            .changed()
                                        {
                                            changed = true;
                                        }
                                    });

                                    ui.add_space(3.0_f32);
                                    if ui
                                        .checkbox(
                                            &mut cfg.nest_fill_frame_holes,
                                            "Wypełniaj otwory wewnątrz ram",
                                        )
                                        .on_hover_text(
                                            "Tworzy z dużych przelotowych wycięć osobny kontener i układa w nich mniejsze formatki",
                                        )
                                        .changed()
                                    {
                                        changed = true;
                                    }
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new("Min. otwór ramy:")
                                                .size(10.2_f32)
                                                .color(TX_2),
                                        );
                                        if ui
                                            .add_enabled(
                                                cfg.nest_fill_frame_holes,
                                                egui::DragValue::new(&mut cfg.nest_min_hole_dim_mm)
                                                    .speed(5.0)
                                                    .range(40.0..=1500.0)
                                                    .suffix(" mm"),
                                            )
                                            .changed()
                                        {
                                            changed = true;
                                        }
                                    });
                                },
                            );

                            // ── SEKCJA 3: SILNIK SPARROW + JAGUA-RS ──
                            draw_drawer_section(
                                &mut cols[2],
                                "3. SILNIK SPARROW + JAGUA-RS",
                                |ui| {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new("Wątki CPU (0=auto):")
                                                .size(10.2_f32)
                                                .color(TX_2),
                                        );
                                        if ui
                                            .add(
                                                egui::DragValue::new(&mut cfg.nest_workers)
                                                    .range(0..=32),
                                            )
                                            .changed()
                                        {
                                            changed = true;
                                        }
                                    });
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new("Uproszczenie łuków:")
                                                .size(10.2_f32)
                                                .color(TX_2),
                                        );
                                        if ui
                                            .add(
                                                egui::DragValue::new(&mut cfg.nest_simplify_tol)
                                                    .speed(0.0002)
                                                    .range(0.0..=0.02)
                                                    .fixed_decimals(4),
                                            )
                                            .on_hover_text("0.0 = brak uproszczenia wielokątów")
                                            .changed()
                                        {
                                            changed = true;
                                        }
                                    });
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new("Faza eksploracji:")
                                                .size(10.2_f32)
                                                .color(TX_2),
                                        );
                                        if ui
                                            .add(
                                                egui::DragValue::new(&mut cfg.nest_explore_pct)
                                                    .range(20..=95)
                                                    .suffix(" %"),
                                            )
                                            .on_hover_text("Pozostały procent czasu idzie na fazę kompresji")
                                            .changed()
                                        {
                                            changed = true;
                                        }
                                    });
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new("Ziarno losowe (Seed):")
                                                .size(10.2_f32)
                                                .color(TX_2),
                                        );
                                        if ui
                                            .add(
                                                egui::DragValue::new(&mut cfg.nest_rng_seed)
                                                    .range(0..=999_999),
                                            )
                                            .on_hover_text("Zmień numer ziarna, aby uzyskać inny wariant ułożenia")
                                            .changed()
                                        {
                                            changed = true;
                                        }
                                    });
                                },
                            );

                            // ── SEKCJA 4: GRUPOWANIE, WIDOK I RAPORT ──
                            draw_drawer_section(&mut cols[3], "4. ORGANIZACJA, WIDOK I RAPORT", |ui| {
                                if ui
                                    .checkbox(
                                        &mut cfg.nest_group_by_material,
                                        "Osobne płyty wg materiału / grubości",
                                    )
                                    .changed()
                                {
                                    changed = true;
                                }
                                ui.checkbox(
                                    &mut self.show_inner_layers,
                                    "Rysuj warstwy wierceń i frezowań 2D",
                                );
                                ui.checkbox(
                                    &mut self.show_part_labels,
                                    "Pokaż etykiety detali i symbol ⇋ lustra",
                                );
                                ui.add_space(4.0_f32);
                                if ui
                                    .checkbox(
                                        &mut cfg.nest_export_html_report,
                                        "Generuj nest_raport.html (A4 poziomo)",
                                    )
                                    .changed()
                                {
                                    changed = true;
                                }
                                if cfg.nest_export_html_report
                                    && ui
                                        .checkbox(
                                            &mut cfg.nest_open_html_report,
                                            "Otwórz raport po zapisie",
                                        )
                                        .changed()
                                {
                                    changed = true;
                                }
                            });
                        });
                    });
            });

        changed
    }

    fn draw_export_modal(
        &mut self,
        ctx: &egui::Context,
        cfg: &mut AppConfig,
        cfg_changed: &mut bool,
    ) -> Option<String> {
        let mut status_out: Option<String> = None;
        let mut trigger_export = false;
        let mut close_modal = false;

        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            close_modal = true;
        }

        let sheet_count = self.result.as_ref().map(|r| r.sheets.len()).unwrap_or(0);
        let preview_pfx = sanitize_export_prefix(&cfg.nest_export_prefix);

        egui::Window::new("💾 Eksport płyt DXF i raportu")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .min_width(410.0_f32)
            .max_width(410.0_f32)
            .frame(
                Frame::NONE
                    .fill(BG_1)
                    .stroke(Stroke::new(1.5_f32, ACC_2))
                    .inner_margin(Margin::same(16)),
            )
            .show(ctx, |ui| {
                ui.label(
                    RichText::new("Początkowy człon nazwy płyt (program dopisze numer na końcu):")
                        .size(12.0_f32)
                        .color(TX),
                );
                ui.add_space(6.0_f32);

                let resp = ui.add(
                    egui::TextEdit::singleline(&mut cfg.nest_export_prefix)
                        .desired_width(f32::INFINITY)
                        .hint_text("np. KUCHNIA_BIALY lub ARKUSZ"),
                );
                if resp.changed() {
                    *cfg_changed = true;
                }
                if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    trigger_export = true;
                }

                ui.add_space(6.0_f32);
                let sample = if sheet_count > 1 {
                    format!("{preview_pfx}_01.dxf  …  {preview_pfx}_{sheet_count:02}.dxf")
                } else {
                    format!("{preview_pfx}_01.dxf")
                };
                ui.label(
                    RichText::new(format!("Podgląd nazw:  {sample}"))
                        .monospace()
                        .size(11.0_f32)
                        .color(ACC_2),
                );

                ui.add_space(10.0_f32);
                if ui
                    .checkbox(
                        &mut cfg.nest_export_html_report,
                        "Zapisz raport wydruku nest_raport.html (A4 w poziomie)",
                    )
                    .changed()
                {
                    *cfg_changed = true;
                }
                if cfg.nest_export_html_report
                    && ui
                        .checkbox(
                            &mut cfg.nest_open_html_report,
                            "Otwórz nest_raport.html w przeglądarce po zapisie",
                        )
                        .changed()
                {
                    *cfg_changed = true;
                }
                if let Some(ref csv_path) = self.loaded_csv_path {
                    let csv_fname = csv_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("plik.csv");
                    ui.checkbox(
                        &mut self.update_csv_on_export,
                        format!("Dopisz pozycje (kol. 35..38) do: {csv_fname}"),
                    );
                }

                ui.add_space(14.0_f32);
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new("💾 Wybierz folder i zapisz…")
                                    .strong()
                                    .color(Color32::WHITE),
                            )
                            .fill(ACC)
                            .min_size(Vec2::new(220.0_f32, 30.0_f32)),
                        )
                        .clicked()
                    {
                        trigger_export = true;
                    }
                    ui.add_space(8.0_f32);
                    if ui
                        .add(
                            egui::Button::new(RichText::new("Anuluj").color(TX_2))
                                .fill(BG_2)
                                .min_size(Vec2::new(90.0_f32, 30.0_f32)),
                        )
                        .clicked()
                    {
                        close_modal = true;
                    }
                });
            });

        if trigger_export {
            self.export_modal_open = false;
            let def_dir = if !cfg.default_save_dir.trim().is_empty() {
                &cfg.default_save_dir
            } else {
                &cfg.default_open_dir
            };
            match self.export_sheets_dialog(def_dir, cfg) {
                Ok(msg) => status_out = Some(msg),
                Err(err) if !err.is_empty() => status_out = Some(err),
                _ => {}
            }
        } else if close_modal {
            self.export_modal_open = false;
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

        let ptr_in_drawer = response
            .hover_pos()
            .is_some_and(|p| occluded_bottom_rect.is_some_and(|dr| dr.contains(p)));

        let active_sheet: Option<NestedSheet> = self
            .result
            .as_ref()
            .and_then(|r| r.sheets.get(self.active_sheet_idx))
            .cloned();

        let sheet_l = active_sheet
            .as_ref()
            .map(|s| s.sheet_length)
            .unwrap_or(cfg.nest_sheet_length)
            .max(100.0);
        let sheet_w = active_sheet
            .as_ref()
            .map(|s| s.sheet_width)
            .unwrap_or(cfg.nest_sheet_width)
            .max(100.0);
        let trim_mm = active_sheet
            .as_ref()
            .map(|s| s.trim_mm)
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
        if response.dragged() && !ptr_in_drawer {
            self.pan += response.drag_delta();
        }
        if ui.input(|i| i.key_pressed(Key::F)) && response.hovered() && !ptr_in_drawer {
            self.reset_camera();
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
        // Odczyt współrzędnych kursora względem górnego lewego rogu płyty
        self.cursor_mm = pointer_mm.map(|(mx, my)| (mx, sheet_w - my));

        let sheet_rect =
            Rect::from_min_max(Pos2::new(ox_left, oy_top), Pos2::new(ox_right, oy_bottom));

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

        draw_sheet_dimensions(&painter, sheet_l, sheet_w, sheet_rect);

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
                if pts.len() >= 2 {
                    let stroke = if is_hov {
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
                        let mir_mark = if inst.reflected { " ⇋" } else { "" };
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
                if let Some(h_idx) = self.hovered_instance_idx {
                    self.selected_part_id = Some(sheet.placed[h_idx].part_id);
                } else {
                    self.selected_part_id = None;
                }
            }

            if response.secondary_clicked() && !ptr_in_drawer {
                if let (Some(h_idx), Some(pos)) = (self.hovered_instance_idx, pointer_pos) {
                    let inst = &sheet.placed[h_idx];
                    self.selected_part_id = Some(inst.part_id);
                    self.ctx_menu_part = Some((
                        self.active_sheet_idx,
                        h_idx,
                        inst.part_id,
                        inst.name.clone(),
                        inst.frozen,
                        pos,
                    ));
                } else {
                    self.ctx_menu_part = None;
                }
            }

            if let (Some(pos), Some(h_idx)) = (pointer_pos, self.hovered_instance_idx) {
                let inst = &sheet.placed[h_idx];
                let mut tags = Vec::new();
                if inst.reflected {
                    tags.push("Odbicie lustrzane (⇋)");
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
                let (min_x, _min_y, _max_x, max_y) = poly_bbox(&inst.transformed_contour);
                let x_tl = min_x.max(0.0);
                let y_tl = (sheet.sheet_width - max_y).max(0.0);
                let tip = format!(
                    "{}  (szt. #{})\nPozycja (górny lewy): X={}  Y={} mm\nObrót: {:.1}°  ·  Pow.: {:.3} m²{}",
                    inst.name,
                    inst.copy_index,
                    format_num(x_tl),
                    format_num(y_tl),
                    inst.rotation_deg,
                    inst.area_mm2 * 1e-6,
                    tag_line
                );
                draw_nest_tooltip(&painter, pos + Vec2::new(14.0, 14.0), &tip);
            }
        } else {
            painter.text(
                sheet_rect.center() - Vec2::new(0.0, 8.0),
                Align2::CENTER_CENTER,
                "ARKUSZ GOTOWY DO ROZKROJU v0.5 (sparrow + jagua-rs)",
                FontId::monospace(12.5_f32),
                TX_2,
            );
            painter.text(
                sheet_rect.center() + Vec2::new(0.0, 12.0),
                Align2::CENTER_CENTER,
                "Wybierz formatki w lewym panelu i kliknij ▶ URUCHOM NESTING (opcje Bloku A pod ▲ Zaawansowane)",
                FontId::proportional(11.5_f32),
                TX_3,
            );
        }

        // Pływający przycisk dopasowania widoku (przesunięty nad wysuwany segment, jeśli otwarty)
        let fit_y = occluded_bottom_rect
            .map(|dr| dr.top() - 38.0_f32)
            .unwrap_or(rect.bottom() - 38.0_f32);
        let fit_rect = Rect::from_min_size(
            Pos2::new(rect.right() - 38.0_f32, fit_y.max(rect.top() + 8.0_f32)),
            Vec2::splat(28.0_f32),
        );
        let fit_resp = ui
            .interact(fit_rect, egui::Id::new("nest_fit_cam_btn"), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text("Dopasuj widok arkusza (klawisz F)");
        painter.rect_filled(
            fit_rect,
            0.0_f32,
            if fit_resp.hovered() { BG_PRI } else { BG_2 },
        );
        painter.rect_stroke(
            fit_rect,
            0.0_f32,
            Stroke::new(1.0_f32, if fit_resp.hovered() { ACC_2 } else { LINE_2 }),
            StrokeKind::Inside,
        );
        painter.text(
            fit_rect.center(),
            Align2::CENTER_CENTER,
            "⊡",
            FontId::proportional(14.0_f32),
            TX,
        );
        if fit_resp.clicked() {
            self.reset_camera();
        }
    }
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

fn draw_drawer_section(
    ui: &mut egui::Ui,
    title: &str,
    add_contents: impl FnOnce(&mut egui::Ui),
) {
    Frame::NONE
        .fill(BG_1)
        .stroke(Stroke::new(1.0_f32, LINE_2))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.set_min_height(118.0_f32);
            ui.spacing_mut().item_spacing = Vec2::new(6.0, 5.0);
            ui.label(RichText::new(title).size(10.0_f32).strong().color(ACC_2));
            ui.separator();
            add_contents(ui);
        });
}

/// Przycisk przełącznika trybu Nesting umieszczany maksymalnie po prawej stronie górnego paska narzędzi.
pub fn draw_toolbar_nesting_toggle(
    ui: &mut egui::Ui,
    active: bool,
    is_running: bool,
) -> egui::Response {
    let label = if is_running {
        "⊞  NESTING (LICZY…)"
    } else if active {
        "⊞  NESTING  ●"
    } else {
        "⊞  Nesting"
    };
    let font = FontId::proportional(11.8_f32);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), font.clone(), Color32::WHITE);
    let btn_w = (galley.size().x + 26.0_f32).max(112.0_f32);
    let btn_h = 28.0_f32;

    let (rect, resp) = ui.allocate_exact_size(Vec2::new(btn_w, btn_h), Sense::click());
    let hov = resp.hovered();
    let down = resp.is_pointer_button_down_on();

    let (fill, border, fg) = if active {
        if down {
            (Color32::from_rgb(16, 86, 52), OK, Color32::WHITE)
        } else if hov {
            (
                Color32::from_rgb(26, 128, 76),
                Color32::from_rgb(110, 230, 150),
                Color32::WHITE,
            )
        } else {
            (Color32::from_rgb(20, 106, 62), OK, Color32::WHITE)
        }
    } else if hov {
        (Color32::from_rgb(24, 62, 46), OK, Color32::WHITE)
    } else {
        (
            Color32::from_rgb(18, 40, 30),
            Color32::from_rgb(56, 132, 86),
            Color32::from_rgb(172, 232, 192),
        )
    };

    ui.painter().rect_filled(rect, 0.0_f32, fill);
    ui.painter().rect_stroke(
        rect,
        0.0_f32,
        Stroke::new(1.2_f32, border),
        StrokeKind::Inside,
    );
    ui.painter()
        .text(rect.center(), Align2::CENTER_CENTER, label, font, fg);

    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(
            "Przełącznik trybu rozkroju arkuszy 2D (sparrow + jagua-rs) — kliknij ponownie, aby wrócić do widoku formatki (F8)",
        )
}

fn draw_big_nesting_button(
    ui: &mut egui::Ui,
    is_running: bool,
    elapsed_s: f32,
    budget_s: u64,
) -> egui::Response {
    let btn_size = Vec2::new(196.0_f32, 46.0_f32);
    let (rect, resp) = ui.allocate_exact_size(btn_size, Sense::click());
    let hov = resp.hovered();
    let down = resp.is_pointer_button_down_on();

    let (fill, border, title, sub) = if is_running {
        let f = if down {
            Color32::from_rgb(128, 36, 26)
        } else if hov {
            Color32::from_rgb(188, 58, 42)
        } else {
            Color32::from_rgb(162, 46, 34)
        };
        (
            f,
            WARN,
            "⏹  ZATRZYMAJ NESTING".to_string(),
            format!("Czas: {elapsed_s:.1} s / {budget_s} s"),
        )
    } else {
        let f = if down {
            Color32::from_rgb(16, 104, 56)
        } else if hov {
            Color32::from_rgb(32, 164, 92)
        } else {
            Color32::from_rgb(24, 138, 76)
        };
        (
            f,
            Color32::from_rgb(98, 232, 148),
            "▶  URUCHOM NESTING".to_string(),
            "sparrow + jagua-rs v0.5".to_string(),
        )
    };

    ui.painter().rect_filled(rect, 0.0_f32, fill);
    ui.painter().rect_stroke(
        rect,
        0.0_f32,
        Stroke::new(1.5_f32, border),
        StrokeKind::Inside,
    );

    if is_running && budget_s > 0 {
        let pct = (elapsed_s / budget_s as f32).clamp(0.0, 1.0);
        let prog_rect = Rect::from_min_max(
            Pos2::new(rect.left() + 2.0, rect.bottom() - 4.0),
            Pos2::new(
                rect.left() + 2.0 + (rect.width() - 4.0) * pct,
                rect.bottom() - 1.5,
            ),
        );
        ui.painter().rect_filled(prog_rect, 0.0_f32, WARN);
    }

    ui.painter().text(
        Pos2::new(rect.center().x, rect.top() + 16.0_f32),
        Align2::CENTER_CENTER,
        title,
        FontId::proportional(12.5_f32),
        Color32::WHITE,
    );
    ui.painter().text(
        Pos2::new(rect.center().x, rect.top() + 32.5_f32),
        Align2::CENTER_CENTER,
        sub,
        FontId::monospace(9.2_f32),
        Color32::from_rgba_unmultiplied(240, 250, 244, 215),
    );

    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn draw_export_sheets_button(ui: &mut egui::Ui, enabled: bool) -> egui::Response {
    let btn_size = Vec2::new(118.0_f32, 46.0_f32);
    let (rect, resp) = ui.allocate_exact_size(btn_size, Sense::click());
    let hov = resp.hovered() && enabled;

    let (fill, border, fg) = if !enabled {
        (BG_1, LINE, TX_3)
    } else if hov {
        (Color32::from_rgb(18, 78, 98), ACC_2, Color32::WHITE)
    } else {
        (BG_PRI, PRI_BORDER, PRI_TX)
    };

    ui.painter().rect_filled(rect, 0.0_f32, fill);
    ui.painter().rect_stroke(
        rect,
        0.0_f32,
        Stroke::new(1.0_f32, border),
        StrokeKind::Inside,
    );
    ui.painter().text(
        Pos2::new(rect.center().x, rect.top() + 16.5_f32),
        Align2::CENTER_CENTER,
        "💾 Eksport DXF",
        FontId::proportional(11.5_f32),
        fg,
    );
    ui.painter().text(
        Pos2::new(rect.center().x, rect.top() + 32.0_f32),
        Align2::CENTER_CENTER,
        "Zapisz płyty",
        FontId::monospace(9.2_f32),
        if enabled { TX_2 } else { TX_3 },
    );

    if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_nest_part_row_inner(
    ui: &mut egui::Ui,
    id_salt: impl std::hash::Hash,
    row_outer_w: f32,
    selected: bool,
    is_frozen: bool,
    enabled: &mut bool,
    name: &str,
    source_tag: &str,
    tag_col: Color32,
    length: f64,
    width: f64,
    thickness: f64,
    quantity: &mut usize,
    grain: GrainDirection,
    mirror_override: Option<bool>,
    has_slanted: bool,
    hole_cnt: usize,
    clicked_row: &mut bool,
    grain_cycled: &mut bool,
    mirror_cycled: &mut bool,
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
    let inner_w = (row_outer_w - 20.0_f32).max(160.0_f32);

    let resp = Frame::NONE
        .fill(row_bg)
        .inner_margin(Margin::symmetric(10, 7))
        .show(ui, |ui| {
            ui.set_width(inner_w);
            ui.set_max_width(inner_w);
            ui.spacing_mut().item_spacing.y = 4.0_f32;

            // Wiersz 1: kwadratowy checkbox + nazwa formatki + tag STEP/DXF
            ui.horizontal(|ui| {
                draw_square_checkbox(ui, row_id.with("chk"), enabled);

                let mut title_rt = RichText::new(name)
                    .monospace()
                    .size(11.2_f32)
                    .color(if *enabled { TX } else { TX_3 });
                if !*enabled {
                    title_rt = title_rt.strikethrough();
                }
                let max_lbl_w = (inner_w - 72.0_f32).max(60.0_f32);
                let lbl_resp = ui.add_sized(
                    [max_lbl_w, 18.0_f32],
                    egui::Label::new(title_rt).truncate().sense(Sense::click()),
                );
                if lbl_resp.clicked() {
                    *clicked_row = true;
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(source_tag)
                            .monospace()
                            .size(9.5_f32)
                            .color(tag_col),
                    );
                    if hole_cnt > 0 {
                        ui.label(
                            RichText::new("回")
                                .size(10.0_f32)
                                .color(OK),
                        )
                        .on_hover_text(format!("Wykryto otwór wewnętrzny ramy ({hole_cnt})"));
                    }
                    if has_slanted {
                        ui.label(
                            RichText::new("◸")
                                .size(10.0_f32)
                                .color(ACC_2),
                        )
                        .on_hover_text("Formatka posiada skośne krawędzie (kandydat do parowania)");
                    }
                });
            });

            // Wiersz 2: same wymiary (bez zbędnego napisu Płyta ani ścieżki DXF)
            ui.horizontal(|ui| {
                let dim_resp = ui.add(
                    egui::Label::new(
                        RichText::new(format!(
                            "{}×{}×{}",
                            format_num(length),
                            format_num(width),
                            format_num(thickness),
                        ))
                        .monospace()
                        .size(10.0_f32)
                        .color(TX_3),
                    )
                    .sense(Sense::click()),
                );
                if dim_resp.clicked() {
                    *clicked_row = true;
                }
            });

            // Wiersz 3: pole ilości z klawiatury (domyślnie x1) + Lustro + Słój
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 3.5_f32;

                let qty_id = row_id.with("qty_buf");
                let mut qty_buf: String = ui
                    .ctx()
                    .data_mut(|d| d.get_temp::<String>(qty_id))
                    .unwrap_or_else(|| format!("x{}", (*quantity).clamp(1, 999)));

                let te_resp = ui.add_sized(
                    [48.0_f32, 20.0_f32],
                    egui::TextEdit::singleline(&mut qty_buf)
                        .font(FontId::monospace(10.5_f32))
                        .horizontal_align(egui::Align::Center),
                );
                if te_resp.changed() {
                    let digits: String = qty_buf.chars().filter(|c| c.is_ascii_digit()).collect();
                    if let Ok(n) = digits.parse::<usize>() {
                        if n >= 1 {
                            *quantity = n.min(999);
                        }
                    }
                }
                if te_resp.lost_focus() {
                    qty_buf = format!("x{}", (*quantity).clamp(1, 999));
                } else if !te_resp.has_focus() {
                    let expected = format!("x{}", (*quantity).clamp(1, 999));
                    if qty_buf != expected {
                        qty_buf = expected;
                    }
                }
                ui.ctx().data_mut(|d| d.insert_temp(qty_id, qty_buf));

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0_f32;

                    let (g_lbl, g_col) = match grain {
                        GrainDirection::Length => ("⇄ X", ACC_2),
                        GrainDirection::Width => ("⇅ Y", WARN),
                        GrainDirection::None => ("↻ Brak", TX_2),
                    };
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new(g_lbl).monospace().size(9.6_f32).color(g_col),
                            )
                            .fill(BG_0)
                            .stroke(Stroke::new(1.0_f32, LINE_2))
                            .corner_radius(CornerRadius::ZERO),
                        )
                        .on_hover_text("Kierunek usłojenia — kliknij, aby zmienić")
                        .clicked()
                    {
                        *grain_cycled = true;
                    }

                    let (m_lbl, m_col) = match mirror_override {
                        None => ("⇋ Auto", TX_3),
                        Some(true) => ("⇋ TAK", OK),
                        Some(false) => ("⇋ NIE", WARN),
                    };
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new(m_lbl).monospace().size(9.4_f32).color(m_col),
                            )
                            .fill(BG_0)
                            .stroke(Stroke::new(1.0_f32, LINE_2))
                            .corner_radius(CornerRadius::ZERO),
                        )
                        .on_hover_text(
                            "Odbicie lustrzane tej formatki (Auto = wg ustawień globalnych / TAK = wymuś / NIE = zablokuj)",
                        )
                        .clicked()
                    {
                        *mirror_cycled = true;
                    }
                });
            });
        })
        .response;

    let r = resp.rect;
    if is_frozen {
        ui.painter().rect_stroke(
            r.shrink(0.5_f32),
            0.0_f32,
            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(74, 212, 128, 120)),
            StrokeKind::Inside,
        );
        ui.painter().line_segment(
            [r.left_top(), r.left_bottom()],
            Stroke::new(3.0_f32, Color32::from_rgb(74, 212, 128)),
        );
    } else if selected {
        ui.painter()
            .line_segment([r.left_top(), r.left_bottom()], Stroke::new(2.0_f32, ACC_2));
    }
    ui.painter()
        .line_segment([r.left_bottom(), r.right_bottom()], Stroke::new(1.0_f32, LINE));
}

/// Czysty przycisk menu kontekstowego PPM bez błękitnych obramowań.
fn draw_ctx_menu_item(ui: &mut egui::Ui, label: &str, text_col: Color32) -> bool {
    let desired = Vec2::new(ui.available_width().max(118.0_f32), 24.0_f32);
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.hovered() {
        ui.painter().rect_filled(rect, 2.0_f32, BG_2);
    }
    ui.painter().text(
        Pos2::new(rect.left() + 8.0_f32, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(12.0_f32),
        text_col,
    );
    resp.clicked()
}

/// Niestandardowy kwadratowy checkbox: pusta ramka (odznaczony) / ramka wypełniona niebieskim kwadratem (zaznaczony).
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
    ui.painter().rect_filled(rect, 0.0_f32, BG_0);
    ui.painter()
        .rect_stroke(rect, 0.0_f32, Stroke::new(1.2_f32, border_col), StrokeKind::Inside);
    if *checked {
        let inner = rect.shrink(3.0_f32);
        ui.painter()
            .rect_filled(inner, 0.0_f32, Color32::from_rgb(56, 152, 236));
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

fn small_action_btn(ui: &mut egui::Ui, label: &str, primary: bool) -> egui::Response {
    let fill = if primary { BG_PRI } else { BG_2 };
    let border = if primary { PRI_BORDER } else { LINE_2 };
    let fg = if primary { PRI_TX } else { TX };
    ui.add(
        egui::Button::new(RichText::new(label).size(10.2_f32).color(fg))
            .fill(fill)
            .stroke(Stroke::new(1.0_f32, border))
            .corner_radius(CornerRadius::ZERO),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn preset_chip(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    let fill = if active { BG_PRI } else { BG_1 };
    let border = if active { ACC_2 } else { LINE_2 };
    let fg = if active { Color32::WHITE } else { TX_2 };
    ui.add(
        egui::Button::new(RichText::new(label).monospace().size(10.0_f32).color(fg))
            .fill(fill)
            .stroke(Stroke::new(1.0_f32, border))
            .corner_radius(CornerRadius::ZERO),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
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
