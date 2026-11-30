use crate::mill_dialog::{MillEditorAction, MillEditorState};
use crate::nesting_ui::{NestingUiState, draw_toolbar_nesting_toggle};
use crate::settings::{SettingsAction, SettingsCategory, SettingsDialogState};
use crate::theme::*;
use crate::viewport::{
    Selection, ViewMode, ViewportAction, ViewportState, draw_cad_viewport, draw_dxf_viewport,
};
use egui::{Color32, CornerRadius, Frame, Key, Margin, RichText, ScrollArea, Stroke, Vec2};
use nanxing_core::config::AppConfig;
use nanxing_core::csv_edges::apply_csv_edges_from_file;
use nanxing_core::dxf_writer::{
    aci_to_rgb, build_dxf_scene, render_dxf, short_dxf_layer_legend_name,
};
use nanxing_core::mill_planner::{
    is_editable_milling_op, plan_operation_passes, tessellate_open_chain,
};
use nanxing_core::model::{
    GrainDirection, Operation, PanelProgram, groove_can_use_saw_width, groove_saw_passes,
    groove_uses_saw_blade, tessellate_loop,
};
use nanxing_core::scx_writer::render_scx_xml_full;
use nanxing_core::transforms::{
    PanelTransform, build_scx_passes, ensure_saw_grooves_on_top, format_transforms_chip,
    has_dual_scx_passes_with_saw, recompute_panel_warnings,
};
use nanxing_core::{
    LoadedStepPanel, format_num, load_step_panel, resolve_export_dirs, save_program_dxf,
    save_program_scx_passes,
};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BottomTab {
    Operations,
    DxfLayers,
    ProgramCode,
    DxfCode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveModal {
    About,
}

pub struct NanxingStudioApp {
    pub cfg_path: PathBuf,
    pub cfg: AppConfig,
    pub settings_dlg: SettingsDialogState,
    pub mill_dlg: MillEditorState,
    pub nesting: NestingUiState,
    pub panels: Vec<LoadedStepPanel>,
    pub selected_idx: usize,
    pub active_scx_pass: usize,
    pub selection: Option<Selection>,
    pub hover_edge_from_inspector: Option<u8>,
    pub hover_dxf_layer: Option<String>,
    pub search_query: String,
    pub viewport: ViewportState,
    pub bottom_tab: BottomTab,
    pub active_folder_path: String,
    pub status_msg: String,
    pub status_highlight: bool,
    active_modal: Option<ActiveModal>,
}

impl NanxingStudioApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        configure_industrial_theme(&cc.egui_ctx);

        let cfg_path = resolve_config_path();
        let cfg = AppConfig::load_or_create(&cfg_path);
        let start_path = if !cfg.default_open_dir.trim().is_empty() {
            cfg.default_open_dir.clone()
        } else {
            "Brak wczytanego folderu STEP".to_string()
        };

        Self {
            cfg_path,
            cfg,
            settings_dlg: SettingsDialogState::default(),
            mill_dlg: MillEditorState::default(),
            nesting: NestingUiState::default(),
            panels: Vec::new(),
            selected_idx: 0,
            active_scx_pass: 0,
            selection: None,
            hover_edge_from_inspector: None,
            hover_dxf_layer: None,
            search_query: String::new(),
            viewport: ViewportState::default(),
            bottom_tab: BottomTab::Operations,
            active_folder_path: start_path,
            status_msg: "Gotowy — otwórz plik lub folder STEP, aby wygenerować SCX i DXF".to_string(),
            status_highlight: false,
            active_modal: None,
        }
    }

    fn set_status(&mut self, msg: impl Into<String>) {
        self.status_msg = msg.into();
        self.status_highlight = true;
    }

    fn save_config(&mut self) {
        if let Err(err) = self.cfg.save(&self.cfg_path) {
            self.set_status(format!("Uwaga: {err}"));
        }
    }

    fn redetect_all(&mut self) {
        let opts = self.cfg.to_convert_options();
        for p in &mut self.panels {
            p.redetect(&opts);
        }
    }

    fn is_panel_skipped(&self, p: &LoadedStepPanel) -> bool {
        p.manual_skip || (self.cfg.skip_empty_panels && p.program.operations.is_empty())
    }

    fn exportable_count(&self) -> usize {
        self.panels
            .iter()
            .filter(|p| !self.is_panel_skipped(p))
            .count()
    }

    fn open_step_folder_dialog(&mut self) {
        let mut dlg = rfd::FileDialog::new().set_title("Wybierz folder z plikami .STEP / .STP");
        if let Some(dir) = existing_dir(&self.cfg.default_open_dir) {
            dlg = dlg.set_directory(dir);
        }
        let Some(folder) = dlg.pick_folder() else {
            return;
        };

        let mut paths: Vec<PathBuf> = Vec::new();
        if let Ok(entries) = fs::read_dir(&folder) {
            for entry in entries.flatten() {
                let p = entry.path();
                if is_step_file(&p) {
                    paths.push(p);
                }
            }
        }
        paths.sort();

        if paths.is_empty() {
            self.set_status("Nie znaleziono plików .step / .stp w wybranym folderze");
            return;
        }

        self.load_step_paths(&paths, Some(folder));
    }

    fn open_step_files_dialog(&mut self) {
        let mut dlg = rfd::FileDialog::new()
            .set_title("Wybierz pliki .STEP / .STP")
            .add_filter("STEP 3D CAD (*.step, *.stp)", &["step", "stp", "STEP", "STP"]);
        if let Some(dir) = existing_dir(&self.cfg.default_open_dir) {
            dlg = dlg.set_directory(dir);
        }
        let Some(files) = dlg.pick_files() else {
            return;
        };
        let parent = files.first().and_then(|f| f.parent()).map(Path::to_path_buf);
        self.load_step_paths(&files, parent);
    }

    fn load_step_paths(&mut self, paths: &[PathBuf], folder: Option<PathBuf>) {
        let opts = self.cfg.to_convert_options();
        let mut loaded = Vec::new();
        let mut errors = 0usize;
        let mut last_err = String::new();

        for p in paths {
            match load_step_panel(p, &opts) {
                Ok(panel) => loaded.push(panel),
                Err(e) => {
                    errors += 1;
                    last_err = e;
                }
            }
        }

        if loaded.is_empty() {
            self.set_status(format!("Błąd odczytu STEP: {last_err}"));
            return;
        }

        if let Some(dir) = folder {
            self.active_folder_path = dir.display().to_string();
        }
        let count = loaded.len();
        let total_ops: usize = loaded.iter().map(|p| p.program.operations.len()).sum();
        self.panels = loaded;
        self.selected_idx = 0;
        self.selection = None;
        self.viewport.reset_camera();

        if errors > 0 {
            self.set_status(format!(
                "Wczytano {count} plików STEP ({total_ops} operacji) · błędów: {errors}"
            ));
        } else {
            self.set_status(format!("Wczytano {count} plików STEP · wykryto {total_ops} operacji"));
        }
    }

    fn open_csv_edges_dialog(&mut self) {
        if self.nesting.mode_active {
            match self
                .nesting
                .open_or_update_csv_dialog(&self.cfg.default_csv_dir)
            {
                Ok(msg) => self.set_status(msg),
                Err(err) if !err.is_empty() => self.set_status(err),
                _ => {}
            }
            return;
        }
        if self.panels.is_empty() {
            self.set_status("Najpierw wczytaj pliki STEP, aby przypisać obrzeża z CSV");
            return;
        }
        let mut dlg = rfd::FileDialog::new()
            .set_title("Wybierz plik .CSV obrzeży (F1..F4)")
            .add_filter("CSV (*.csv)", &["csv", "CSV"]);
        if let Some(dir) = existing_dir(&self.cfg.default_csv_dir) {
            dlg = dlg.set_directory(dir);
        }
        let Some(file) = dlg.pick_file() else {
            return;
        };

        let mut programs: Vec<PanelProgram> =
            self.panels.iter().map(|p| p.program.clone()).collect();
        match apply_csv_edges_from_file(&file, &mut programs) {
            Ok(matched) => {
                for (dst, prog) in self.panels.iter_mut().zip(programs.into_iter()) {
                    dst.program.edges = prog.edges;
                    dst.edge_manual = [false; 4];
                }
                self.set_status(format!(
                    "Obrzeża zaktualizowane z CSV (dopasowano {matched} z {})",
                    self.panels.len()
                ));
            }
            Err(err) => self.set_status(format!("Błąd CSV: {err}")),
        }
    }

    /// Zwraca parę katalogów `(<baza>\SCX, <baza>\DXF)` (zawsze 3-literowe nazwy folderów bez dopisków).
    fn export_dirs_for_panel(&self, panel: &LoadedStepPanel) -> (PathBuf, PathBuf) {
        if !self.cfg.default_save_dir.trim().is_empty() {
            return resolve_export_dirs(Path::new(self.cfg.default_save_dir.trim()));
        }
        if let Some(src) = &panel.source_path {
            if let Some(parent) = src.parent() {
                return resolve_export_dirs(parent);
            }
        }
        let cur = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        resolve_export_dirs(&cur)
    }

    fn export_current_scx(&mut self) {
        let Some(panel) = self.panels.get(self.selected_idx) else {
            self.set_status("Brak wybranej formatki do zapisu");
            return;
        };
        if panel.manual_skip {
            self.set_status("Pominięto — formatka oznaczona jako pomijana");
            return;
        }
        let (scx_dir, _) = self.export_dirs_for_panel(panel);
        let opts = self.cfg.to_convert_options();
        match save_program_scx_passes(&panel.program, &panel.file_stem, &scx_dir, &opts) {
            Ok(paths) if !paths.is_empty() => {
                if paths.len() == 1 {
                    self.set_status(format!("Zapisano SCX: {}", paths[0].display()));
                } else {
                    let names: Vec<String> = paths
                        .iter()
                        .filter_map(|p| p.file_name().and_then(|s| s.to_str()).map(String::from))
                        .collect();
                    self.set_status(format!(
                        "Zapisano {} pliki SCX ({}) → {}",
                        paths.len(),
                        names.join(", "),
                        scx_dir.display()
                    ));
                }
            }
            Ok(_) => self.set_status("Pominięto SCX — formatka pusta (0 operacji)"),
            Err(err) => self.set_status(format!("Błąd zapisu SCX: {err}")),
        }
    }

    fn export_current_dxf(&mut self) {
        let Some(panel) = self.panels.get(self.selected_idx) else {
            self.set_status("Brak wybranej formatki do zapisu");
            return;
        };
        if panel.manual_skip {
            self.set_status("Pominięto — formatka oznaczona jako pomijana");
            return;
        }
        let (_, dxf_dir) = self.export_dirs_for_panel(panel);
        let dxf_opts = self.cfg.to_dxf_options();
        match save_program_dxf(&panel.dxf_program, &panel.file_stem, &dxf_dir, &dxf_opts) {
            Ok(path) => self.set_status(format!("Zapisano DXF: {}", path.display())),
            Err(err) => self.set_status(format!("Błąd zapisu DXF: {err}")),
        }
    }

    /// Główny eksport automatyczny: zapisuje jednocześnie programy `.scx` (w tym `_STR2.scx` dla dwustronnych) do `SCX\`
    /// oraz pojedynczy wspólny `.dxf` na formatkę do `DXF\`.
    fn export_all_both(&mut self) {
        if self.panels.is_empty() {
            self.set_status("Najpierw wczytaj pliki STEP");
            return;
        }
        let opts = self.cfg.to_convert_options();
        let dxf_opts = self.cfg.to_dxf_options();
        let mut scx_saved = 0usize;
        let mut str2_cnt = 0usize;
        let mut scx_skipped = 0usize;
        let mut dxf_saved = 0usize;
        let mut last_scx_dir = PathBuf::new();
        let mut last_dxf_dir = PathBuf::new();

        for panel in &self.panels {
            let (scx_dir, dxf_dir) = self.export_dirs_for_panel(panel);
            last_scx_dir = scx_dir.clone();
            last_dxf_dir = dxf_dir.clone();
            if panel.manual_skip {
                scx_skipped += 1;
                continue;
            }
            match save_program_scx_passes(&panel.program, &panel.file_stem, &scx_dir, &opts) {
                Ok(paths) if !paths.is_empty() => {
                    scx_saved += paths.len();
                    if paths.len() > 1 {
                        str2_cnt += paths.len() - 1;
                    }
                }
                Ok(_) => scx_skipped += 1,
                Err(err) => {
                    self.set_status(format!("Błąd zapisu SCX ({}): {err}", panel.file_stem));
                    return;
                }
            }
            match save_program_dxf(&panel.dxf_program, &panel.file_stem, &dxf_dir, &dxf_opts) {
                Ok(_) => dxf_saved += 1,
                Err(err) => {
                    self.set_status(format!("Błąd zapisu DXF ({}): {err}", panel.file_stem));
                    return;
                }
            }
        }
        let str2_note = if str2_cnt > 0 {
            format!(" (w tym {str2_cnt}×_STR2)")
        } else {
            String::new()
        };
        self.set_status(format!(
            "Pełny eksport: {scx_saved} SCX{str2_note} → {} (pominięte: {scx_skipped}) · {dxf_saved} DXF → {}",
            last_scx_dir.display(),
            last_dxf_dir.display()
        ));
    }

    fn export_all_scx(&mut self) {
        if self.panels.is_empty() {
            self.set_status("Najpierw wczytaj pliki STEP");
            return;
        }
        let opts = self.cfg.to_convert_options();
        let mut saved = 0usize;
        let mut str2_cnt = 0usize;
        let mut skipped = 0usize;
        let mut last_dir = PathBuf::new();

        for panel in &self.panels {
            let (scx_dir, _) = self.export_dirs_for_panel(panel);
            last_dir = scx_dir.clone();
            if panel.manual_skip {
                skipped += 1;
                continue;
            }
            match save_program_scx_passes(&panel.program, &panel.file_stem, &scx_dir, &opts) {
                Ok(paths) if !paths.is_empty() => {
                    saved += paths.len();
                    if paths.len() > 1 {
                        str2_cnt += paths.len() - 1;
                    }
                }
                Ok(_) => skipped += 1,
                Err(err) => {
                    self.set_status(format!("Błąd zapisu SCX ({}): {err}", panel.file_stem));
                    return;
                }
            }
        }
        let str2_note = if str2_cnt > 0 {
            format!(" (w tym {str2_cnt}×_STR2)")
        } else {
            String::new()
        };
        self.set_status(format!(
            "Zapisano {saved} plików SCX{str2_note} → {} (pominięte: {skipped})",
            last_dir.display()
        ));
    }

    fn export_all_dxf(&mut self) {
        if self.panels.is_empty() {
            self.set_status("Najpierw wczytaj pliki STEP");
            return;
        }
        let dxf_opts = self.cfg.to_dxf_options();
        let mut saved = 0usize;
        let mut skipped = 0usize;
        let mut last_dir = PathBuf::new();

        for panel in &self.panels {
            let (_, dxf_dir) = self.export_dirs_for_panel(panel);
            last_dir = dxf_dir.clone();
            if panel.manual_skip {
                skipped += 1;
                continue;
            }
            match save_program_dxf(&panel.dxf_program, &panel.file_stem, &dxf_dir, &dxf_opts) {
                Ok(_) => saved += 1,
                Err(err) => {
                    self.set_status(format!("Błąd zapisu DXF ({}): {err}", panel.file_stem));
                    return;
                }
            }
        }
        self.set_status(format!(
            "Zapisano {saved} plików DXF → {} (pominięte ręcznie: {skipped})",
            last_dir.display()
        ));
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        if ctx.wants_keyboard_input() || self.settings_dlg.open || self.mill_dlg.is_open() {
            return;
        }
        ctx.input(|i| {
            if i.key_pressed(Key::Escape) {
                self.active_modal = None;
                return;
            }
            if i.modifiers.ctrl {
                if i.key_pressed(Key::O) {
                    self.open_step_folder_dialog();
                } else if i.key_pressed(Key::L) {
                    self.open_csv_edges_dialog();
                } else if i.key_pressed(Key::S) {
                    self.export_all_both();
                } else if i.key_pressed(Key::Comma) {
                    self.settings_dlg
                        .open_with(&self.cfg, SettingsCategory::Paths);
                }
            } else if !i.modifiers.alt {
                if i.key_pressed(Key::F5) {
                    self.redetect_all();
                    self.set_status("Przeliczono geometrię B-Rep dla wszystkich formatek");
                } else if i.key_pressed(Key::F8) {
                    self.nesting.mode_active = !self.nesting.mode_active;
                    if self.nesting.mode_active {
                        self.set_status("Tryb Nesting 2D (sparrow + jagua-rs) — ustaw płytę na dole i uruchom rozkrój");
                    } else {
                        self.set_status("Powrót do widoku pojedynczej formatki");
                    }
                } else if i.key_pressed(Key::Num1) {
                    self.nesting.mode_active = false;
                    self.viewport.view_mode = ViewMode::XRay;
                } else if i.key_pressed(Key::Num2) {
                    self.nesting.mode_active = false;
                    self.viewport.view_mode = ViewMode::TopF5;
                } else if i.key_pressed(Key::Num3) {
                    self.nesting.mode_active = false;
                    self.viewport.view_mode = ViewMode::BottomF6;
                } else if i.key_pressed(Key::Num4) {
                    self.nesting.mode_active = false;
                    self.viewport.view_mode = ViewMode::Dxf2D;
                    if self.bottom_tab == BottomTab::Operations {
                        self.bottom_tab = BottomTab::DxfLayers;
                    }
                } else if i.key_pressed(Key::F) {
                    if self.nesting.mode_active {
                        self.nesting.reset_camera();
                    } else {
                        self.viewport.reset_camera();
                    }
                } else if i.key_pressed(Key::G) && self.viewport.view_mode != ViewMode::Dxf2D {
                    self.viewport.show_grid = !self.viewport.show_grid;
                } else if i.key_pressed(Key::ArrowDown) && !self.panels.is_empty() {
                    self.selected_idx = (self.selected_idx + 1).min(self.panels.len() - 1);
                    self.active_scx_pass = 0;
                    self.selection = None;
                    self.viewport.reset_camera();
                } else if i.key_pressed(Key::ArrowUp) && self.selected_idx > 0 {
                    self.selected_idx -= 1;
                    self.active_scx_pass = 0;
                    self.selection = None;
                    self.viewport.reset_camera();
                }
            }
        });
    }
}

impl eframe::App for NanxingStudioApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if let Some(nest_msg) = self.nesting.poll_worker() {
            self.set_status(nest_msg);
        }
        if self.nesting.is_running {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }

        self.handle_shortcuts(ctx);
        self.draw_menubar(ctx);
        self.draw_toolbar(ctx);
        self.draw_statusbar(ctx);
        self.draw_left_panel(ctx);
        self.draw_right_panel(ctx);
        self.draw_center_panel(ctx);
        self.draw_modals(ctx);

        if self.mill_dlg.is_open() {
            let mut mill_act = MillEditorAction::None;
            if let Some(panel) = self.panels.get_mut(self.selected_idx) {
                mill_act = self.mill_dlg.draw(ctx, &mut panel.program, &self.cfg);
            }
            match mill_act {
                MillEditorAction::Saved => {
                    self.set_status("Zastosowano ustawienia ścieżki frezowania");
                }
                MillEditorAction::Cancelled => {
                    self.set_status("Anulowano edycję ścieżki frezowania");
                }
                MillEditorAction::ChangedLive | MillEditorAction::None => {}
            }
        }

        match self.settings_dlg.draw(ctx, &mut self.cfg) {
            SettingsAction::ChangedLive => {
                self.redetect_all();
            }
            SettingsAction::SaveAndClose => {
                self.redetect_all();
                self.save_config();
                self.set_status(format!(
                    "Zapisano ustawienia w {}",
                    self.cfg_path.display()
                ));
            }
            SettingsAction::CancelAndRevert => {
                self.redetect_all();
            }
            SettingsAction::None => {}
        }
    }
}

impl NanxingStudioApp {
    fn draw_menubar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("menubar")
            .exact_height(26.0_f32)
            .frame(
                Frame::NONE
                    .fill(BG_1)
                    .stroke(Stroke::new(1.0_f32, LINE))
                    .inner_margin(Margin::symmetric(6, 2)),
            )
            .show(ctx, |ui| {
                egui::menu::bar(ui, |ui| {
                    ui.menu_button("Plik", |ui| {
                        if ui.button("Otwórz folder STEP…   Ctrl+O").clicked() {
                            ui.close_menu();
                            self.open_step_folder_dialog();
                        }
                        if ui.button("Otwórz pojedyncze pliki STEP…").clicked() {
                            ui.close_menu();
                            self.open_step_files_dialog();
                        }
                        if ui.button("Wczytaj CSV obrzeży…  Ctrl+L").clicked() {
                            ui.close_menu();
                            self.open_csv_edges_dialog();
                        }
                        if ui.button("Dodaj pliki DXF do nestingu…").clicked() {
                            ui.close_menu();
                            self.nesting.mode_active = true;
                            if let Some(msg) = self.nesting.open_dxf_files_dialog(&self.cfg.default_open_dir) {
                                self.set_status(msg);
                            }
                        }
                        ui.separator();
                        if ui
                            .button("Eksportuj wszystko (SCX + DXF)   Ctrl+S")
                            .clicked()
                        {
                            ui.close_menu();
                            self.export_all_both();
                        }
                        if ui.button("Eksportuj tylko SCX (do SCX\\)").clicked() {
                            ui.close_menu();
                            self.export_all_scx();
                        }
                        if ui.button("Eksportuj tylko DXF (do DXF\\)").clicked() {
                            ui.close_menu();
                            self.export_all_dxf();
                        }
                        ui.separator();
                        if ui.button("Zamknij   Alt+F4").clicked() {
                            ui.close_menu();
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                    });

                    ui.menu_button("Widok", |ui| {
                        let m = self.viewport.view_mode;
                        if ui
                            .button(format!(
                                "{}X-Ray   1",
                                if m == ViewMode::XRay { "● " } else { "   " }
                            ))
                            .clicked()
                        {
                            self.viewport.view_mode = ViewMode::XRay;
                            ui.close_menu();
                        }
                        if ui
                            .button(format!(
                                "{}Góra    2",
                                if m == ViewMode::TopF5 { "● " } else { "   " }
                            ))
                            .clicked()
                        {
                            self.viewport.view_mode = ViewMode::TopF5;
                            ui.close_menu();
                        }
                        if ui
                            .button(format!(
                                "{}Dół     3",
                                if m == ViewMode::BottomF6 { "● " } else { "   " }
                            ))
                            .clicked()
                        {
                            self.viewport.view_mode = ViewMode::BottomF6;
                            ui.close_menu();
                        }
                        if ui
                            .button(format!(
                                "{}Podgląd 2D DXF   4",
                                if !self.nesting.mode_active && m == ViewMode::Dxf2D {
                                    "● "
                                } else {
                                    "   "
                                }
                            ))
                            .clicked()
                        {
                            self.nesting.mode_active = false;
                            self.viewport.view_mode = ViewMode::Dxf2D;
                            if self.bottom_tab == BottomTab::Operations {
                                self.bottom_tab = BottomTab::DxfLayers;
                            }
                            ui.close_menu();
                        }
                        if ui
                            .button(format!(
                                "{}Rozkrój / Nesting 2D   F8",
                                if self.nesting.mode_active { "● " } else { "   " }
                            ))
                            .clicked()
                        {
                            self.nesting.mode_active = !self.nesting.mode_active;
                            ui.close_menu();
                        }
                        ui.separator();
                        if ui.button("Dopasuj widok   F").clicked() {
                            self.viewport.reset_camera();
                            ui.close_menu();
                        }
                        if m != ViewMode::Dxf2D
                            && ui
                                .button(format!(
                                    "{}Siatka CAD   G",
                                    if self.viewport.show_grid { "✓ " } else { "   " }
                                ))
                                .clicked()
                        {
                            self.viewport.show_grid = !self.viewport.show_grid;
                            ui.close_menu();
                        }
                    });

                    // Bezpośredni przycisk Ustawienia (zastępuje kaskadowe menu Maszyna)
                    if ui
                        .button("Ustawienia")
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text("Otwórz okno ustawień z grupami (Ctrl+,)")
                        .clicked()
                    {
                        self.settings_dlg
                            .open_with(&self.cfg, SettingsCategory::Paths);
                    }

                    ui.menu_button("Narzędzia", |ui| {
                        if ui.button("Przelicz B-Rep   F5").clicked() {
                            ui.close_menu();
                            self.redetect_all();
                            self.set_status("Przeliczono wszystkie wczytane formatki STEP");
                        }
                    });

                    ui.menu_button("Pomoc", |ui| {
                        if ui.button("O programie").clicked() {
                            self.active_modal = Some(ActiveModal::About);
                            ui.close_menu();
                        }
                    });
                });
            });
    }

    fn draw_toolbar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("toolbar")
            .exact_height(42.0_f32)
            .frame(
                Frame::NONE
                    .fill(BG_2)
                    .stroke(Stroke::new(1.0_f32, LINE))
                    .inner_margin(Margin::symmetric(8, 6)),
            )
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    if toolbar_btn(ui, "Otwórz folder STEP", false).clicked() {
                        self.open_step_folder_dialog();
                    }
                    if toolbar_btn(ui, "Otwórz pliki STEP", false).clicked() {
                        self.open_step_files_dialog();
                    }
                    let csv_btn_lbl = if self.nesting.mode_active {
                        "CSV pozycje (kol. 35+)"
                    } else {
                        "Wczytaj CSV obrzeży"
                    };
                    if toolbar_btn(ui, csv_btn_lbl, false).clicked() {
                        self.open_csv_edges_dialog();
                    }

                    ui.separator();

                    if toolbar_btn(ui, "Przelicz", false).clicked() {
                        self.redetect_all();
                        let n = self.panels.len();
                        let ops: usize = self
                            .panels
                            .iter()
                            .map(|p| p.program.operations.len())
                            .sum();
                        self.set_status(format!("Przeliczono {n} formatek · {ops} operacji"));
                    }

                    ui.separator();

                    // Główny przycisk pełnego automatu (SCX -> SCX\, DXF -> DXF\)
                    if toolbar_btn(ui, "Eksportuj SCX + DXF", true)
                        .on_hover_text(
                            "Pełny automat: zapisuje programy .scx do folderu SCX oraz rysunki 2D .dxf do folderu DXF (Ctrl+S)",
                        )
                        .clicked()
                    {
                        self.export_all_both();
                    }

                    // Dwa przyciski poboczne do pojedynczego formatu
                    if toolbar_btn(ui, "Tylko SCX", false)
                        .on_hover_text("Eksportuje wyłącznie programy .scx do folderu SCX")
                        .clicked()
                    {
                        self.export_all_scx();
                    }
                    if toolbar_btn(ui, "Tylko DXF", false)
                        .on_hover_text("Eksportuje wyłącznie rysunki 2D .dxf (bSolid / naklejki) do folderu DXF")
                        .clicked()
                    {
                        self.export_all_dxf();
                    }

                    ui.separator();

                    // Szybki przełącznik trybu podglądu: Maszyna SCX <-> Bezpośredni Podgląd DXF (z warstwami i kolorami ACI)
                    let in_dxf = self.viewport.view_mode == ViewMode::Dxf2D;
                    let in_nest = self.nesting.mode_active;
                    if toolbar_btn(ui, "Widok Maszyny", !in_dxf && !in_nest)
                        .on_hover_text("Podgląd technologiczny 6-stronnej wiertarki Nanxing (klawisze 1 / 2 / 3)")
                        .clicked()
                        && (in_dxf || in_nest)
                    {
                        self.nesting.mode_active = false;
                        self.viewport.view_mode = ViewMode::XRay;
                        if self.bottom_tab == BottomTab::DxfLayers {
                            self.bottom_tab = BottomTab::Operations;
                        }
                    }
                    if toolbar_btn(ui, "Podgląd DXF", in_dxf && !in_nest)
                        .on_hover_text("Bezpośredni podgląd rysunku 2D DXF z warstwami i kolorami ACI (klawisz 4)")
                        .clicked()
                        && (!in_dxf || in_nest)
                    {
                        self.nesting.mode_active = false;
                        self.viewport.view_mode = ViewMode::Dxf2D;
                        if self.bottom_tab == BottomTab::Operations {
                            self.bottom_tab = BottomTab::DxfLayers;
                        }
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if draw_toolbar_nesting_toggle(
                            ui,
                            self.nesting.mode_active,
                            self.nesting.is_running,
                        )
                        .clicked()
                        {
                            self.nesting.mode_active = !self.nesting.mode_active;
                            if self.nesting.mode_active {
                                self.set_status(
                                    "Tryb Nesting 2D (sparrow + jagua-rs) — wybierz formatki po lewej i kliknij ▶ URUCHOM NESTING",
                                );
                            } else {
                                self.set_status("Powrót do trybu edycji pojedynczej formatki");
                            }
                        }

                        ui.add_space(10.0_f32);

                        ui.add(
                            egui::Label::new(
                                RichText::new(&self.active_folder_path)
                                    .monospace()
                                    .size(11.0_f32)
                                    .color(TX_3),
                            )
                            .truncate(),
                        );
                    });
                });
            });
    }

    fn draw_statusbar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("statusbar")
            .exact_height(24.0_f32)
            .frame(
                Frame::NONE
                    .fill(BG_STATUS)
                    .stroke(Stroke::new(1.0_f32, LINE))
                    .inner_margin(Margin::symmetric(10, 3)),
            )
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.label(
                        RichText::new(&self.status_msg)
                            .monospace()
                            .size(10.5_f32)
                            .color(if self.status_highlight { ACC_2 } else { TX }),
                    );

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let total_ops: usize = self
                            .panels
                            .iter()
                            .map(|p| p.program.operations.len())
                            .sum();

                        ui.label(
                            RichText::new(format!(
                                "Lamello: {}/{} · góra {}, kraw. {} · operacji: {}",
                                format_num(self.cfg.lamello_surface_width),
                                format_num(self.cfg.lamello_edge_width),
                                format_num(self.cfg.lamello_surface_depth),
                                format_num(self.cfg.lamello_edge_depth),
                                total_ops
                            ))
                            .monospace()
                            .size(10.5_f32)
                            .color(TX_2),
                        );

                        ui.add_space(16.0_f32);

                        let active_cursor = if self.nesting.mode_active {
                            self.nesting.cursor_mm
                        } else {
                            self.viewport.cursor_mm
                        };
                        let xy_text = match active_cursor {
                            Some((x, y)) => format!("X {:>7.1}   Y {:>7.1}", x, y),
                            None => "X —   Y —".to_string(),
                        };
                        ui.label(
                            RichText::new(xy_text)
                                .monospace()
                                .size(10.5_f32)
                                .color(TX_2),
                        );
                    });
                });
            });
    }

    fn draw_left_panel(&mut self, ctx: &egui::Context) {
        const LEFT_W: f32 = 288.0;
        egui::SidePanel::left("left_panel")
            .exact_width(LEFT_W)
            .min_width(LEFT_W)
            .max_width(LEFT_W)
            .resizable(false)
            .frame(Frame::NONE.fill(BG_1).stroke(Stroke::new(1.0_f32, LINE)))
            .show(ctx, |ui| {
                ui.set_width(LEFT_W);
                ui.set_max_width(LEFT_W);

                if self.nesting.mode_active {
                    if let Some(msg) = self.nesting.draw_left_panel_contents(
                        ui,
                        LEFT_W,
                        &mut self.panels,
                        &mut self.selected_idx,
                        &mut self.search_query,
                        &self.cfg,
                    ) {
                        self.set_status(msg);
                    }
                    return;
                }

                let q = self.search_query.trim().to_lowercase();
                let matching_indices: Vec<usize> = self
                    .panels
                    .iter()
                    .enumerate()
                    .filter(|(_, p)| {
                        q.is_empty()
                            || p.program.name.to_lowercase().contains(&q)
                            || p.program.id.to_lowercase().contains(&q)
                    })
                    .map(|(i, _)| i)
                    .collect();
                let empty_cnt = self
                    .panels
                    .iter()
                    .filter(|p| p.program.operations.is_empty())
                    .count();

                panel_header(
                    ui,
                    "FORMATKI",
                    &format!(
                        "{}/{} · {} pusta",
                        matching_indices.len(),
                        self.panels.len(),
                        empty_cnt
                    ),
                );

                Frame::NONE
                    .fill(BG_1)
                    .stroke(Stroke::new(1.0_f32, LINE))
                    .inner_margin(Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_max_width(LEFT_W - 20.0_f32);
                        ui.horizontal(|ui| {
                            let search_w = if self.search_query.is_empty() {
                                ui.available_width()
                            } else {
                                (ui.available_width() - 24.0_f32).max(80.0_f32)
                            };
                            ui.add(
                                egui::TextEdit::singleline(&mut self.search_query)
                                    .hint_text("Szukaj formatki, ID…")
                                    .desired_width(search_w),
                            );
                            if !self.search_query.is_empty() && ui.small_button("✕").clicked() {
                                self.search_query.clear();
                            }
                        });
                    });

                let exportable = self.exportable_count();
                let list_h = (ui.available_height() - 28.0).max(80.0);
                ScrollArea::vertical()
                    .id_salt("left_panels_scroll")
                    .max_height(list_h)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let row_outer_w = ui.available_width().min(LEFT_W);
                        ui.set_max_width(row_outer_w);
                        ui.spacing_mut().item_spacing = Vec2::ZERO;

                        if matching_indices.is_empty() {
                            ui.add_space(24.0_f32);
                            ui.vertical_centered(|ui| {
                                let txt = if self.panels.is_empty() {
                                    "Brak wczytanych plików STEP"
                                } else {
                                    "Brak wyników"
                                };
                                ui.label(RichText::new(txt).color(TX_3));
                            });
                        }
                        let mut toggle_skip_idx: Option<usize> = None;
                        for idx in matching_indices {
                            let loaded = &self.panels[idx];
                            let prog = &loaded.program;
                            let is_sel = idx == self.selected_idx;
                            let is_empty = prog.operations.is_empty();
                            let man_skip = loaded.manual_skip;
                            let xf_chip = format_transforms_chip(&loaded.user_transforms);

                            let row_bg = if is_sel { BG_SEL } else { BG_1 };
                            let inner_w = (row_outer_w - 24.0_f32).max(160.0_f32);
                            let mut skip_btn_rect = egui::Rect::NOTHING;

                            let resp = Frame::NONE
                                .fill(row_bg)
                                .inner_margin(Margin::symmetric(12, 8))
                                .show(ui, |ui| {
                                    ui.set_width(inner_w);
                                    ui.set_max_width(inner_w);
                                    ui.spacing_mut().item_spacing.y = 3.0_f32;

                                    ui.horizontal(|ui| {
                                        let name_w = (inner_w - 86.0_f32).max(80.0_f32);
                                        ui.allocate_ui_with_layout(
                                            Vec2::new(name_w, 18.0_f32),
                                            egui::Layout::left_to_right(egui::Align::Center),
                                            |ui| {
                                                let mut title_rt = RichText::new(&prog.name)
                                                    .monospace()
                                                    .size(11.5_f32)
                                                    .color(if man_skip || is_empty {
                                                        TX_3
                                                    } else {
                                                        TX
                                                    });
                                                if man_skip {
                                                    title_rt = title_rt.strikethrough();
                                                }
                                                ui.add(egui::Label::new(title_rt).truncate());
                                            },
                                        );

                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                ui.spacing_mut().item_spacing.x = 6.0_f32;
                                                ui.label(
                                                    RichText::new(format!("{:02}", idx + 1))
                                                        .monospace()
                                                        .size(10.5_f32)
                                                        .color(TX_3),
                                                );

                                                // Przycisk ręcznego pomijania formatki (interakcja rejestrowana na wierzchu pod wierszem)
                                                let btn_txt =
                                                    if man_skip { "Pomijana" } else { "Pomiń" };
                                                let btn_w = if man_skip { 60.0_f32 } else { 46.0_f32 };
                                                let (b_rect, _) = ui.allocate_exact_size(
                                                    Vec2::new(btn_w, 18.0_f32),
                                                    egui::Sense::hover(),
                                                );
                                                skip_btn_rect = b_rect;
                                                let is_btn_hov = ui.rect_contains_pointer(b_rect);
                                                let (bfill, bstroke, bfg) = if man_skip {
                                                    (
                                                        Color32::from_rgb(52, 38, 16),
                                                        WARN,
                                                        WARN,
                                                    )
                                                } else if is_btn_hov {
                                                    (
                                                        Color32::from_rgb(38, 44, 50),
                                                        WARN,
                                                        Color32::WHITE,
                                                    )
                                                } else {
                                                    (
                                                        Color32::from_rgb(28, 32, 36),
                                                        Color32::from_rgb(76, 84, 92),
                                                        TX_2,
                                                    )
                                                };
                                                ui.painter().rect_filled(b_rect, 0.0_f32, bfill);
                                                ui.painter().rect_stroke(
                                                    b_rect,
                                                    0.0_f32,
                                                    Stroke::new(1.0_f32, bstroke),
                                                    egui::StrokeKind::Inside,
                                                );
                                                ui.painter().text(
                                                    b_rect.center(),
                                                    egui::Align2::CENTER_CENTER,
                                                    btn_txt,
                                                    egui::FontId::proportional(10.0_f32),
                                                    bfg,
                                                );
                                            },
                                        );
                                    });

                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(format!(
                                                "{} × {} × {} mm  ·  ID: {}",
                                                format_num(prog.length),
                                                format_num(prog.width),
                                                format_num(prog.thickness),
                                                prog.id
                                            ))
                                            .monospace()
                                            .size(10.5_f32)
                                            .color(TX_2),
                                        )
                                        .truncate(),
                                    );

                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new("■")
                                                .size(7.0_f32)
                                                .color(if man_skip { WARN } else { OK }),
                                        );
                                        let orient = if man_skip {
                                            "Formatka pomijana"
                                        } else if prog.flipped_top_bottom {
                                            "Strona z większą liczbą obróbek u góry (Face 5)"
                                        } else {
                                            "Orientacja bazowa"
                                        };
                                        ui.label(RichText::new(orient).size(10.5_f32).color(TX_3));
                                    });

                                    for w in &prog.warnings {
                                        ui.horizontal_top(|ui| {
                                            ui.spacing_mut().item_spacing.x = 5.0_f32;
                                            ui.label(RichText::new("■").size(7.0_f32).color(WARN));
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(w).size(10.0_f32).color(WARN),
                                                )
                                                .wrap(),
                                            );
                                        });
                                    }

                                    ui.add_space(2.0_f32);
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing = Vec2::new(4.0, 3.0);
                                        if man_skip {
                                            draw_flat_tag(ui, "Pomijana", WARN);
                                        }
                                        if is_empty {
                                            let lbl = if self.cfg.skip_empty_panels {
                                                "Pusta · pomijana"
                                            } else {
                                                "Pusta"
                                            };
                                            draw_flat_tag(ui, lbl, TX_3);
                                        } else {
                                            let drills = prog
                                                .operations
                                                .iter()
                                                .filter(|o| {
                                                    matches!(
                                                        o,
                                                        Operation::VerticalDrill { .. }
                                                            | Operation::HorizontalDrill { .. }
                                                    )
                                                })
                                                .count();
                                            let lams = prog
                                                .operations
                                                .iter()
                                                .filter(|o| {
                                                    matches!(o, Operation::LamelloP14 { .. })
                                                })
                                                .count();
                                            let cabineos = prog
                                                .operations
                                                .iter()
                                                .filter(|o| {
                                                    matches!(o, Operation::LamelloCabineo { .. })
                                                })
                                                .count();
                                            let grooves = prog
                                                .operations
                                                .iter()
                                                .filter(|o| matches!(o, Operation::Groove { .. }))
                                                .count();
                                            let mills = prog
                                                .operations
                                                .iter()
                                                .filter(|o| {
                                                    matches!(
                                                        o,
                                                        Operation::MillPocket { .. }
                                                            | Operation::ContourCut { .. }
                                                    )
                                                })
                                                .count();
                                            if drills > 0 {
                                                draw_flat_tag(
                                                    ui,
                                                    &format!("Wiercenia {drills}"),
                                                    COL_VDRILL,
                                                );
                                            }
                                            if lams > 0 {
                                                draw_flat_tag(
                                                    ui,
                                                    &format!("Lamello P14 ×{lams}"),
                                                    COL_LAMELLO,
                                                );
                                            }
                                            if cabineos > 0 {
                                                draw_flat_tag(
                                                    ui,
                                                    &format!("Cabineo ×{cabineos}"),
                                                    COL_CABINEO,
                                                );
                                            }
                                            if has_dual_scx_passes_with_saw(
                                                prog,
                                                self.cfg.saw_blade_thickness,
                                                self.cfg.max_saw_groove_width,
                                            ) {
                                                draw_flat_tag(
                                                    ui,
                                                    "2 programy (+_STR2)",
                                                    WARN,
                                                );
                                            }
                                            if grooves > 0 {
                                                draw_flat_tag(
                                                    ui,
                                                    &format!("Nuta/Wręg ×{grooves}"),
                                                    COL_GROOVE,
                                                );
                                            }
                                            if mills > 0 {
                                                draw_flat_tag(
                                                    ui,
                                                    &format!("Frezowanie ×{mills}"),
                                                    COL_MILL,
                                                );
                                            }
                                        }
                                        let ec = prog.edges.active_count();
                                        if ec > 0 {
                                            draw_flat_tag(
                                                ui,
                                                &format!("Obrzeża CSV {ec}/4"),
                                                COL_EDGE,
                                            );
                                        }
                                        // Chip informujący o ręcznej zmianie orientacji
                                        if let Some(ref xf_txt) = xf_chip {
                                            draw_flat_tag(
                                                ui,
                                                &format!("Orient.: {xf_txt}"),
                                                ACC_2,
                                            );
                                        }
                                    });
                                })
                                .response;

                            let r = resp.rect;
                            if is_sel {
                                ui.painter().line_segment(
                                    [r.left_top(), r.left_bottom()],
                                    Stroke::new(2.0_f32, ACC_2),
                                );
                            }
                            ui.painter().line_segment(
                                [r.left_bottom(), r.right_bottom()],
                                Stroke::new(1.0_f32, LINE),
                            );

                            let row_click = resp.interact(egui::Sense::click());
                            let skip_click = ui
                                .interact(
                                    skip_btn_rect,
                                    egui::Id::new(("left_skip_btn", idx)),
                                    egui::Sense::click(),
                                )
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .on_hover_text(if man_skip {
                                    "Formatka pomijana — kliknij, aby włączyć ponownie"
                                } else {
                                    "Kliknij, aby pominąć tę formatkę"
                                });

                            if skip_click.clicked() {
                                toggle_skip_idx = Some(idx);
                            } else if row_click.clicked() {
                                let ptr_on_skip = row_click
                                    .interact_pointer_pos()
                                    .is_some_and(|p| skip_btn_rect.expand(2.0).contains(p));
                                if !ptr_on_skip {
                                    self.selected_idx = idx;
                                    self.active_scx_pass = 0;
                                    self.selection = None;
                                    self.viewport.reset_camera();
                                }
                            }
                        }

                        if let Some(s_idx) = toggle_skip_idx {
                            if let Some(p) = self.panels.get_mut(s_idx) {
                                p.manual_skip = !p.manual_skip;
                            }
                        }
                });

                Frame::NONE
                    .fill(BG_2)
                    .stroke(Stroke::new(1.0_f32, LINE))
                    .inner_margin(Margin::symmetric(12, 6))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new(format!(
                                "Do eksportu: {exportable} / {}",
                                self.panels.len()
                            ))
                            .monospace()
                            .size(10.5_f32)
                            .color(TX_3),
                        );
                    });
            });
    }

    fn draw_right_panel(&mut self, ctx: &egui::Context) {
        self.hover_edge_from_inspector = None;
        self.hover_dxf_layer = None;

        if self.nesting.mode_active {
            return;
        }

        const RIGHT_W: f32 = 400.0;
        egui::SidePanel::right("right_panel")
            .exact_width(RIGHT_W)
            .min_width(RIGHT_W)
            .max_width(RIGHT_W)
            .resizable(false)
            .frame(Frame::NONE.fill(BG_1).stroke(Stroke::new(1.0_f32, LINE)))
            .show(ctx, |ui| {
                ui.set_width(RIGHT_W);
                ui.set_max_width(RIGHT_W);
                ui.spacing_mut().item_spacing = Vec2::ZERO;

                // ── KARTA 1: GABARYTY FORMATKI ──
                if let Some(loaded) = self.panels.get(self.selected_idx).cloned() {
                    let conv_opts = self.cfg.to_convert_options();
                    let passes = build_scx_passes(&loaded.program, &conv_opts);
                    let pass_idx = self.active_scx_pass.min(passes.len().saturating_sub(1));
                    let active_pass = &passes[pass_idx];
                    let prog = &active_pass.scx_program;
                    let active_scx_filename =
                        format!("{}{}.scx", loaded.file_stem, active_pass.file_suffix);

                    panel_header(ui, "GABARYTY FORMATKI", "");
                    draw_full_width_dimensions_strip(
                        ui,
                        RIGHT_W,
                        prog.length,
                        prog.width,
                        prog.thickness,
                    );
                    draw_h_line(ui);

                    // ── KARTA 2: OBRZEŻA (w Widoku Maszyny) <-> OPCJE DXF (w Podglądzie DXF) ──
                    if self.viewport.view_mode == ViewMode::Dxf2D {
                        panel_header(ui, "OPCJE DXF", "");
                        let mut cfg_changed = false;
                        let mut new_grain_opt: Option<GrainDirection> = None;
                        let cur_grain = if self.cfg.dxf_hide_grain_arrow {
                            GrainDirection::None
                        } else {
                            self.panels[self.selected_idx].dxf_program.grain
                        };

                        Frame::NONE
                            .fill(BG_1)
                            .inner_margin(Margin::symmetric(12, 8))
                            .show(ui, |ui| {
                                ui.columns(2, |cols| {
                                    if draw_dxf_opt_toggle(
                                        &mut cols[0],
                                        "Warstwy głębokości",
                                        "GW / GF",
                                        self.cfg.dxf_depth_layers,
                                    )
                                    .clicked()
                                    {
                                        self.cfg.dxf_depth_layers = !self.cfg.dxf_depth_layers;
                                        cfg_changed = true;
                                    }
                                    if draw_dxf_opt_toggle(
                                        &mut cols[1],
                                        "Operacje z dołu",
                                        "DASHED",
                                        self.cfg.dxf_include_bottom_ops,
                                    )
                                    .clicked()
                                    {
                                        self.cfg.dxf_include_bottom_ops =
                                            !self.cfg.dxf_include_bottom_ops;
                                        cfg_changed = true;
                                    }
                                });

                                ui.add_space(6.0_f32);
                                ui.label(
                                    RichText::new("Strzałka kierunku (STRZALKA):")
                                        .size(10.0_f32)
                                        .color(TX_3),
                                );
                                ui.add_space(3.0_f32);
                                ui.columns(3, |cols| {
                                    for (ci, (g_val, g_lbl)) in [
                                        (GrainDirection::Length, "Wzdłuż X"),
                                        (GrainDirection::Width, "W poprzek Y"),
                                        (GrainDirection::None, "Brak"),
                                    ]
                                    .into_iter()
                                    .enumerate()
                                    {
                                        let on = cur_grain == g_val;
                                        let resp = draw_dxf_grain_btn(&mut cols[ci], g_lbl, on);
                                        if resp.clicked() {
                                            new_grain_opt = Some(g_val);
                                        }
                                    }
                                });
                            });

                        if let Some(ng) = new_grain_opt {
                            if ng != GrainDirection::None && self.cfg.dxf_hide_grain_arrow {
                                self.cfg.dxf_hide_grain_arrow = false;
                                cfg_changed = true;
                            }
                            if let Some(p) = self.panels.get_mut(self.selected_idx) {
                                p.set_dxf_grain(ng);
                            }
                        }
                        if cfg_changed {
                            self.save_config();
                        }
                    } else {
                        panel_header(ui, "OBRZEŻA", "F1..F4");
                        Frame::NONE
                            .fill(BG_1)
                            .inner_margin(Margin::symmetric(12, 8))
                            .show(ui, |ui| {
                                let faces = [
                                    (1u8, "F1", "Dół", 0usize),
                                    (2u8, "F2", "Góra", 1usize),
                                    (3u8, "F3", "Lewo", 2usize),
                                    (4u8, "F4", "Prawo", 3usize),
                                ];
                                let shift_held = ui.input(|i| i.modifiers.shift);
                                ui.columns(4, |cols| {
                                    for (i, (face, code_f, side_s, m_idx)) in
                                        faces.into_iter().enumerate()
                                    {
                                        let col_ui = &mut cols[i];
                                        let th =
                                            self.panels[self.selected_idx].program.edges.get(face);
                                        let edge_code = self.panels[self.selected_idx]
                                            .program
                                            .edges
                                            .code_label(face);
                                        let is_manual =
                                            self.panels[self.selected_idx].edge_manual[m_idx];
                                        let is_sel = self.selection == Some(Selection::Edge(face));

                                        let fill = if is_sel { BG_SEL } else { BG_0 };
                                        let stroke = if is_sel { ACC_2 } else { LINE_2 };
                                        let resp = Frame::NONE
                                            .fill(fill)
                                            .stroke(Stroke::new(1.0_f32, stroke))
                                            .inner_margin(Margin::symmetric(6, 5))
                                            .show(col_ui, |ui| {
                                                ui.set_width(ui.available_width());
                                                ui.horizontal(|ui| {
                                                    ui.label(
                                                        RichText::new(code_f)
                                                            .monospace()
                                                            .strong()
                                                            .size(11.0_f32)
                                                            .color(ACC_2),
                                                    );
                                                    ui.with_layout(
                                                        egui::Layout::right_to_left(
                                                            egui::Align::Center,
                                                        ),
                                                        |ui| {
                                                            ui.label(
                                                                RichText::new(side_s)
                                                                    .size(9.5_f32)
                                                                    .color(TX_3),
                                                            );
                                                        },
                                                    );
                                                });
                                                ui.add_space(3.0_f32);
                                                ui.horizontal(|ui| {
                                                    ui.label(
                                                        RichText::new(edge_code)
                                                            .monospace()
                                                            .size(11.0_f32)
                                                            .color(if th > 0.01 { TX } else { TX_3 }),
                                                    );
                                                    ui.with_layout(
                                                        egui::Layout::right_to_left(
                                                            egui::Align::Center,
                                                        ),
                                                        |ui| {
                                                            ui.label(
                                                                RichText::new("■")
                                                                    .size(6.5_f32)
                                                                    .color(if is_manual {
                                                                        WARN
                                                                    } else {
                                                                        ACC
                                                                    }),
                                                            );
                                                        },
                                                    );
                                                });
                                            })
                                            .response;

                                        let interact = resp.interact(egui::Sense::click());
                                        if interact.hovered() {
                                            self.hover_edge_from_inspector = Some(face);
                                        }
                                        if interact.clicked() {
                                            self.panels[self.selected_idx]
                                                .program
                                                .edges
                                                .cycle_face_dir(face, !shift_held);
                                            self.panels[self.selected_idx].edge_manual[m_idx] =
                                                true;
                                            self.selection = Some(Selection::Edge(face));
                                        }
                                    }
                                });
                                ui.add_space(5.0_f32);
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(
                                            "Klik — następny kod · Shift+klik — poprzedni. ",
                                        )
                                        .size(10.0_f32)
                                        .color(TX_3),
                                    );
                                    ui.label(RichText::new("■").size(8.0_f32).color(WARN));
                                    ui.label(
                                        RichText::new(" ręczna korekta").size(10.0_f32).color(TX_3),
                                    );
                                });
                            });
                    }
                    draw_h_line(ui);

                    // ── KARTA 3 (ROSNĄCA): Tabela operacji | Warstwy DXF | Kod .scx | Kod .dxf ──
                    let active_edges_cnt = prog.edges.active_count();
                    let rows_total = prog.operations.len() + active_edges_cnt;
                    let dxf_opts_ins = self.cfg.to_dxf_options();
                    let dxf_scene_ins = build_dxf_scene(&loaded.dxf_program, &dxf_opts_ins);
                    let dxf_layers_cnt = dxf_scene_ins.layers.len();

                    Frame::NONE
                        .fill(BG_2)
                        .stroke(Stroke::new(1.0_f32, LINE))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing = Vec2::ZERO;
                                if tab_button(
                                    ui,
                                    &format!("Operacje [{rows_total}]"),
                                    self.bottom_tab == BottomTab::Operations,
                                )
                                .clicked()
                                {
                                    self.bottom_tab = BottomTab::Operations;
                                }
                                if tab_button(
                                    ui,
                                    &format!("Warstwy DXF [{dxf_layers_cnt}]"),
                                    self.bottom_tab == BottomTab::DxfLayers,
                                )
                                .clicked()
                                {
                                    self.bottom_tab = BottomTab::DxfLayers;
                                }
                                if tab_button(
                                    ui,
                                    "Kod .scx",
                                    self.bottom_tab == BottomTab::ProgramCode,
                                )
                                .clicked()
                                {
                                    self.bottom_tab = BottomTab::ProgramCode;
                                }
                                if tab_button(
                                    ui,
                                    "Kod .dxf",
                                    self.bottom_tab == BottomTab::DxfCode,
                                )
                                .clicked()
                                {
                                    self.bottom_tab = BottomTab::DxfCode;
                                }
                            });
                        });

                    let body_h = (ui.available_height() - 26.0).max(160.0);
                    let mut pending_groove_tool_change: Option<(usize, bool)> = None;
                    let mut pending_open_mill_editor: Option<usize> = None;

                    match self.bottom_tab {
                        BottomTab::Operations => {
                            // Stałe szerokości kolumn tabeli (suma 376 px + margines paska przewijania)
                            const W_NO: f32 = 42.0;
                            const W_OP: f32 = 112.0;
                            const W_XY: f32 = 68.0;
                            const W_PM: f32 = 152.0;

                            // Przypięty nagłówek kolumn
                            Frame::NONE
                                .fill(Color32::from_rgb(23, 23, 23))
                                .stroke(Stroke::new(1.0_f32, LINE))
                                .inner_margin(Margin::symmetric(8, 5))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 6.0_f32;
                                        col_header(ui, "#", W_NO);
                                        col_header(ui, "OPERACJA", W_OP);
                                        col_header(ui, "POZ. X / Y", W_XY);
                                        col_header(ui, "PARAMETRY", W_PM);
                                    });
                                });

                            ScrollArea::vertical()
                                .id_salt("ops_table_scroll")
                                .max_height((body_h - 24.0).max(120.0))
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    ui.spacing_mut().item_spacing = Vec2::ZERO;
                                    if rows_total == 0 {
                                        ui.add_space(28.0_f32);
                                        ui.vertical_centered(|ui| {
                                            let msg = if self.cfg.skip_empty_panels {
                                                "Formatka bez obróbek.\nZostanie pominięta przy eksporcie."
                                            } else {
                                                "Formatka bez obróbek.\nZostanie wyeksportowana jako pusty program."
                                            };
                                            ui.label(RichText::new(msg).color(TX_3));
                                        });
                                    } else {
                                        for (idx, op) in prog.operations.iter().enumerate() {
                                            let kind = LayerKind::of_op(op);
                                            let is_sel = self.selection == Some(Selection::Op(idx));
                                            let (
                                                face_u8,
                                                op_col,
                                                op_label,
                                                x_line,
                                                y_line,
                                                p1,
                                                p2,
                                            ) = match op {
                                                Operation::VerticalDrill {
                                                    face,
                                                    x,
                                                    y,
                                                    diameter,
                                                    depth,
                                                    is_through,
                                                } => (
                                                    *face,
                                                    if *is_through {
                                                        COL_VDRILL_THRU
                                                    } else {
                                                        kind.color()
                                                    },
                                                    kind.short_name(),
                                                    format!("{:.1}", x),
                                                    format!("{:.1}", y),
                                                    format!(
                                                        "Ø{} · gł. {:.1}",
                                                        format_num(*diameter),
                                                        depth
                                                    ),
                                                    if *is_through {
                                                        "przelot (góra+dół)".to_string()
                                                    } else if *face == 6 {
                                                        "od dołu (pierścień)".to_string()
                                                    } else {
                                                        String::new()
                                                    },
                                                ),
                                                Operation::HorizontalDrill {
                                                    face,
                                                    x,
                                                    y,
                                                    z,
                                                    diameter,
                                                    depth,
                                                } => (
                                                    *face,
                                                    kind.color(),
                                                    kind.short_name(),
                                                    format!("{:.1}", x),
                                                    format!("{:.1}", y),
                                                    format!(
                                                        "Ø{} · gł. {:.1}",
                                                        format_num(*diameter),
                                                        depth
                                                    ),
                                                    format!("Z {:.1}", z),
                                                ),
                                                Operation::LamelloP14 {
                                                    face,
                                                    direction,
                                                    x,
                                                    y,
                                                    z,
                                                    width,
                                                    max_depth,
                                                    ..
                                                } => (
                                                    *face,
                                                    if *face >= 5 {
                                                        COL_LAMELLO_FACE
                                                    } else {
                                                        COL_LAMELLO
                                                    },
                                                    kind.short_name(),
                                                    format!("{:.1}", x),
                                                    format!("{:.1}", y),
                                                    format!(
                                                        "dir {} · W{}",
                                                        direction,
                                                        format_num(*width)
                                                    ),
                                                    format!(
                                                        "gł. {} · Z {:.1}",
                                                        format_num(*max_depth),
                                                        z
                                                    ),
                                                ),
                                                Operation::LamelloCabineo {
                                                    face,
                                                    edge_face,
                                                    x,
                                                    y,
                                                    drill_diameter,
                                                    depth,
                                                    collar_depth,
                                                    ..
                                                } => (
                                                    *face,
                                                    COL_CABINEO,
                                                    "CABINEO",
                                                    format!("{:.1}", x),
                                                    format!("{:.1}", y),
                                                    format!(
                                                        "3×Ø{} · gł. {}",
                                                        format_num(*drill_diameter),
                                                        format_num(*depth)
                                                    ),
                                                    if let Some(cd) = collar_depth {
                                                        format!(
                                                            "+ kołnierz ATC gł. {} (kraw. F{edge_face})",
                                                            format_num(*cd)
                                                        )
                                                    } else {
                                                        format!("krawędź F{edge_face}")
                                                    },
                                                ),
                                                Operation::Groove {
                                                    face,
                                                    x,
                                                    y,
                                                    end_y,
                                                    width,
                                                    depth,
                                                    is_rabbet,
                                                    prefer_saw,
                                                    ..
                                                } => {
                                                    let uses_saw = groove_uses_saw_blade(
                                                        *face,
                                                        *y,
                                                        *end_y,
                                                        *width,
                                                        *is_rabbet,
                                                        *prefer_saw,
                                                        self.cfg.saw_blade_thickness,
                                                        self.cfg.max_saw_groove_width,
                                                    );
                                                    let passes_n = groove_saw_passes(
                                                        *width,
                                                        self.cfg.saw_blade_thickness,
                                                    );
                                                    let tool_info = if uses_saw {
                                                        format!("tarcza X · {passes_n} przej.")
                                                    } else {
                                                        let mp = plan_operation_passes(
                                                            op,
                                                            prog,
                                                            self.cfg.top_router_dia,
                                                            self.cfg.bottom_spindle_dia,
                                                            self.cfg.saw_blade_thickness,
                                                            self.cfg.max_saw_groove_width,
                                                        );
                                                        if mp.len() == 1 && !mp[0].pocket {
                                                            format!(
                                                                "1 linia Ø{} (klik: ścieżka)",
                                                                format_num(mp[0].cutter_dia)
                                                            )
                                                        } else {
                                                            format!(
                                                                "frez ATC · {} przej. (ścieżka)",
                                                                mp.len()
                                                            )
                                                        }
                                                    };
                                                    (
                                                        *face,
                                                        if uses_saw { COL_GROOVE } else { COL_MILL },
                                                        if *is_rabbet { "WRĘG" } else { "NUTA" },
                                                        format!("{:.1}", x),
                                                        format!("{:.1}", y),
                                                        format!(
                                                            "szer. {} · gł. {}",
                                                            format_num(*width),
                                                            format_num(*depth)
                                                        ),
                                                        tool_info,
                                                    )
                                                }
                                                Operation::MillPocket {
                                                    face,
                                                    depth,
                                                    is_through,
                                                    circle,
                                                    contour,
                                                    ..
                                                } => {
                                                    if let Some((cx, cy, dia)) = *circle {
                                                        (
                                                            *face,
                                                            COL_MILL,
                                                            if *is_through {
                                                                "OTWÓR PRZEL."
                                                            } else {
                                                                "OTWÓR FREZ."
                                                            },
                                                            format!("{:.1}", cx),
                                                            format!("{:.1}", cy),
                                                            format!(
                                                                "Ø{} · gł. {}",
                                                                format_num(dia),
                                                                format_num(*depth)
                                                            ),
                                                            if *is_through {
                                                                "Pocket=1 trociny (ścieżka)"
                                                                    .to_string()
                                                            } else if *face == 6 {
                                                                "od dołu F6 · Pocket=1".to_string()
                                                            } else {
                                                                "kieszeń Pocket=1 (ścieżka)"
                                                                    .to_string()
                                                            },
                                                        )
                                                    } else {
                                                        let pts = tessellate_loop(contour, 12.0);
                                                        let (mut x0, mut y0, mut x1, mut y1) = (
                                                            f64::INFINITY,
                                                            f64::INFINITY,
                                                            f64::NEG_INFINITY,
                                                            f64::NEG_INFINITY,
                                                        );
                                                        for q in &pts {
                                                            x0 = x0.min(q[0]);
                                                            y0 = y0.min(q[1]);
                                                            x1 = x1.max(q[0]);
                                                            y1 = y1.max(q[1]);
                                                        }
                                                        let (mx, my, sx_mm, sy_mm) =
                                                            if x0.is_finite() {
                                                                (
                                                                    0.5 * (x0 + x1),
                                                                    0.5 * (y0 + y1),
                                                                    x1 - x0,
                                                                    y1 - y0,
                                                                )
                                                            } else {
                                                                (0.0, 0.0, 0.0, 0.0)
                                                            };
                                                        (
                                                            *face,
                                                            COL_MILL,
                                                            if *is_through {
                                                                "PRZELOT FREZ."
                                                            } else {
                                                                "GNIAZDO FREZ."
                                                            },
                                                            format!("{:.1}", mx),
                                                            format!("{:.1}", my),
                                                            format!(
                                                                "{:.0}×{:.0} · gł. {}",
                                                                sx_mm,
                                                                sy_mm,
                                                                format_num(*depth)
                                                            ),
                                                            if *is_through {
                                                                "Pocket=1 trociny (ścieżka)"
                                                                    .to_string()
                                                            } else if *face == 6 {
                                                                "dół F6 · Pocket=1 (ścieżka)"
                                                                    .to_string()
                                                            } else {
                                                                "kieszeń Pocket=1 (ścieżka)"
                                                                    .to_string()
                                                            },
                                                        )
                                                    }
                                                }
                                                Operation::ContourCut {
                                                    chain,
                                                    entry_edge_face,
                                                    exit_edge_face,
                                                    ..
                                                } => {
                                                    let pts = tessellate_open_chain(chain, 8.0);
                                                    let (mut x0, mut y0, mut x1, mut y1) = (
                                                        f64::INFINITY,
                                                        f64::INFINITY,
                                                        f64::NEG_INFINITY,
                                                        f64::NEG_INFINITY,
                                                    );
                                                    for q in &pts {
                                                        x0 = x0.min(q[0]);
                                                        y0 = y0.min(q[1]);
                                                        x1 = x1.max(q[0]);
                                                        y1 = y1.max(q[1]);
                                                    }
                                                    let (mx, my, sx_mm, sy_mm) = if x0.is_finite() {
                                                        (
                                                            0.5 * (x0 + x1),
                                                            0.5 * (y0 + y1),
                                                            x1 - x0,
                                                            y1 - y0,
                                                        )
                                                    } else {
                                                        (0.0, 0.0, 0.0, 0.0)
                                                    };
                                                    let mp = plan_operation_passes(
                                                        op,
                                                        prog,
                                                        self.cfg.top_router_dia,
                                                        self.cfg.bottom_spindle_dia,
                                                        self.cfg.saw_blade_thickness,
                                                        self.cfg.max_saw_groove_width,
                                                    );
                                                    let dual = mp
                                                        .iter()
                                                        .any(|p| p.face == 5 && !p.pocket)
                                                        && mp
                                                            .iter()
                                                            .any(|p| p.face == 6 && !p.pocket);
                                                    let p2_txt = if dual {
                                                        "F5+F6 ochr. obrzeża (ścieżka)".to_string()
                                                    } else {
                                                        format!("{} przej. (klik: ścieżka)", mp.len())
                                                    };
                                                    (
                                                        5,
                                                        COL_MILL,
                                                        "PODCIĘCIE KONT.",
                                                        format!("{:.1}", mx),
                                                        format!("{:.1}", y0.max(0.0).min(my)),
                                                        format!(
                                                            "{:.0}×{:.0} · F{entry_edge_face}→F{exit_edge_face}",
                                                            sx_mm, sy_mm
                                                        ),
                                                        p2_txt,
                                                    )
                                                }
                                            };

                                                let groove_row_toggle =
                                                    if is_sel && !active_pass.is_second_side_pass {
                                                        if let Operation::Groove {
                                                            width,
                                                            prefer_saw,
                                                            ..
                                                        } = *op
                                                        {
                                                            if groove_can_use_saw_width(
                                                                width,
                                                                self.cfg.saw_blade_thickness,
                                                                self.cfg.max_saw_groove_width,
                                                            ) {
                                                                let pn = groove_saw_passes(
                                                                    width,
                                                                    self.cfg.saw_blade_thickness,
                                                                );
                                                                Some((idx, prefer_saw, pn))
                                                            } else {
                                                                None
                                                            }
                                                        } else {
                                                            None
                                                        }
                                                    } else {
                                                        None
                                                    };

                                                let (row_resp, toggled_to) = draw_ops_row(
                                                    ui,
                                                    is_sel,
                                                    &format!("N{:03}", (idx + 1) * 10),
                                                    op_col,
                                                    op_label,
                                                    face_short_label(face_u8),
                                                    &x_line,
                                                    &y_line,
                                                    &p1,
                                                    &p2,
                                                    groove_row_toggle,
                                                    (W_NO, W_OP, W_XY, W_PM),
                                                );
                                                if let Some(new_pref) = toggled_to {
                                                    self.selection = Some(Selection::Op(idx));
                                                    pending_groove_tool_change =
                                                        Some((idx, new_pref));
                                                } else if row_resp.clicked() {
                                                    if is_sel
                                                        && !active_pass.is_second_side_pass
                                                        && is_editable_milling_op(
                                                            op,
                                                            self.cfg.saw_blade_thickness,
                                                            self.cfg.max_saw_groove_width,
                                                        )
                                                    {
                                                        pending_open_mill_editor = Some(idx);
                                                    } else {
                                                        self.selection = Some(Selection::Op(idx));
                                                    }
                                                }
                                            }

                                            for (face, m_idx) in
                                                [(1u8, 0usize), (2, 1), (3, 2), (4, 3)]
                                            {
                                                let th = prog.edges.get(face);
                                                if th <= 0.01 {
                                                    continue;
                                                }
                                                let is_sel =
                                                    self.selection == Some(Selection::Edge(face));
                                                let manual = loaded.edge_manual[m_idx];
                                                if draw_ops_row(
                                                    ui,
                                                    is_sel,
                                                    "OBRZ",
                                                    COL_EDGE,
                                                    "OBRZEŻE",
                                                    edge_face_label(face),
                                                    "—",
                                                    "",
                                                    prog.edges.code_label(face),
                                                    if manual { "ręcznie" } else { "CSV" },
                                                    None,
                                                    (W_NO, W_OP, W_XY, W_PM),
                                                )
                                                .0
                                                .clicked()
                                                {
                                                    self.selection = Some(Selection::Edge(face));
                                                }
                                            }
                                        }
                                    });
                        }
                        BottomTab::DxfLayers => {
                            Frame::NONE
                                .fill(Color32::from_rgb(23, 23, 23))
                                .stroke(Stroke::new(1.0_f32, LINE))
                                .inner_margin(Margin::symmetric(8, 5))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 6.0_f32;
                                        col_header(ui, "KOLOR", 48.0);
                                        col_header(ui, "WARSTWA DXF", 156.0);
                                        col_header(ui, "ELEMENTY", 96.0);
                                        col_header(ui, "WIDOK", 62.0);
                                    });
                                });

                            ScrollArea::vertical()
                                .id_salt("dxf_layers_scroll")
                                .max_height((body_h - 24.0).max(120.0))
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    ui.spacing_mut().item_spacing = Vec2::ZERO;
                                    for lyr in &dxf_scene_ins.layers {
                                        let [r, g, b] = aci_to_rgb(lyr.color_aci);
                                        let col = Color32::from_rgb(r, g, b);
                                        let visible =
                                            self.viewport.is_dxf_layer_visible(&lyr.name);
                                        let ent_cnt = dxf_scene_ins
                                            .entities
                                            .iter()
                                            .filter(|e| e.layer().eq_ignore_ascii_case(&lyr.name))
                                            .count();
                                        let dashed_cnt = dxf_scene_ins
                                            .entities
                                            .iter()
                                            .filter(|e| {
                                                e.layer().eq_ignore_ascii_case(&lyr.name)
                                                    && e.is_dashed()
                                            })
                                            .count();

                                        let row_resp = Frame::NONE
                                            .fill(if visible {
                                                BG_1
                                            } else {
                                                Color32::from_rgb(15, 15, 15)
                                            })
                                            .inner_margin(Margin::symmetric(8, 6))
                                            .show(ui, |ui| {
                                                ui.set_width(ui.available_width());
                                                ui.horizontal(|ui| {
                                                    ui.spacing_mut().item_spacing.x = 6.0_f32;
                                                    ui.allocate_ui_with_layout(
                                                        Vec2::new(48.0, 20.0),
                                                        egui::Layout::left_to_right(
                                                            egui::Align::Center,
                                                        ),
                                                        |ui| {
                                                            ui.spacing_mut().item_spacing.x = 4.0;
                                                            ui.label(
                                                                RichText::new("■")
                                                                    .size(12.0_f32)
                                                                    .color(if visible {
                                                                        col
                                                                    } else {
                                                                        TX_3
                                                                    }),
                                                            );
                                                            ui.label(
                                                                RichText::new(format!(
                                                                    "c{}",
                                                                    lyr.color_aci
                                                                ))
                                                                .monospace()
                                                                .size(9.5_f32)
                                                                .color(TX_3),
                                                            );
                                                        },
                                                    );
                                                    ui.allocate_ui_with_layout(
                                                        Vec2::new(156.0, 20.0),
                                                        egui::Layout::left_to_right(
                                                            egui::Align::Center,
                                                        ),
                                                        |ui| {
                                                            let mut rt = RichText::new(&lyr.name)
                                                                .monospace()
                                                                .size(10.8_f32)
                                                                .color(if visible {
                                                                    col
                                                                } else {
                                                                    TX_3
                                                                });
                                                            if !visible {
                                                                rt = rt.strikethrough();
                                                            }
                                                            ui.add(egui::Label::new(rt).truncate());
                                                        },
                                                    );
                                                    ui.allocate_ui_with_layout(
                                                        Vec2::new(96.0, 20.0),
                                                        egui::Layout::left_to_right(
                                                            egui::Align::Center,
                                                        ),
                                                        |ui| {
                                                            let info = if dashed_cnt > 0 {
                                                                format!(
                                                                    "{ent_cnt} ({dashed_cnt} przeryw.)"
                                                                )
                                                            } else {
                                                                format!("{ent_cnt} obiekt.")
                                                            };
                                                            ui.label(
                                                                RichText::new(info)
                                                                    .monospace()
                                                                    .size(10.0_f32)
                                                                    .color(TX_2),
                                                            );
                                                        },
                                                    );
                                                    ui.label(
                                                        RichText::new(if visible {
                                                            "● Widoczna"
                                                        } else {
                                                            "○ Ukryta"
                                                        })
                                                        .size(10.0_f32)
                                                        .color(if visible { OK } else { TX_3 }),
                                                    );
                                                });
                                            })
                                            .response;

                                        let r_rect = row_resp.rect;
                                        ui.painter().line_segment(
                                            [r_rect.left_bottom(), r_rect.right_bottom()],
                                            Stroke::new(1.0_f32, Color32::from_rgb(26, 26, 26)),
                                        );
                                        let interact = row_resp
                                            .interact(egui::Sense::click())
                                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                                            .on_hover_text(
                                                "Klik: pokaż / ukryj warstwę w podglądzie DXF",
                                            );
                                        if interact.hovered() {
                                            self.hover_dxf_layer = Some(lyr.name.clone());
                                        }
                                        if interact.clicked() {
                                            self.viewport.toggle_dxf_layer(&lyr.name);
                                            if self.viewport.view_mode != ViewMode::Dxf2D {
                                                self.viewport.view_mode = ViewMode::Dxf2D;
                                            }
                                        }
                                    }
                                });
                        }
                        BottomTab::ProgramCode => {
                            let xml = render_scx_xml_full(
                                prog,
                                self.cfg.saw_blade_thickness,
                                self.cfg.max_saw_groove_width,
                                self.cfg.top_router_dia,
                                self.cfg.bottom_spindle_dia,
                            );
                            let lines_cnt = xml.lines().count();
                            let (copy_clicked, save_clicked) = draw_code_header_bar(
                                ui,
                                "scx_code_hdr",
                                &format!("{active_scx_filename} · {lines_cnt} linii"),
                            );
                            if copy_clicked {
                                ui.ctx().copy_text(xml.clone());
                                self.set_status("Skopiowano kod SCX do schowka");
                            }
                            if save_clicked {
                                self.export_current_scx();
                            }

                            ScrollArea::both()
                                .id_salt("code_scroll")
                                .max_height((body_h - 30.0).max(80.0))
                                .show(ui, |ui| {
                                    Frame::NONE.inner_margin(Margin::symmetric(8, 6)).show(
                                        ui,
                                        |ui| {
                                            for (i, line) in xml.lines().enumerate() {
                                                ui.horizontal(|ui| {
                                                    ui.label(
                                                        RichText::new(format!("{:>3} ", i + 1))
                                                            .monospace()
                                                            .size(10.5_f32)
                                                            .color(Color32::from_rgb(68, 68, 68)),
                                                    );
                                                    let lcol = if line.contains("<Machining") {
                                                        ACC_2
                                                    } else if line.contains("<Panel")
                                                        || line.contains("<Root")
                                                    {
                                                        WARN
                                                    } else {
                                                        TX_2
                                                    };
                                                    ui.label(
                                                        RichText::new(line)
                                                            .monospace()
                                                            .size(10.5_f32)
                                                            .color(lcol),
                                                    );
                                                });
                                            }
                                        },
                                    );
                                });
                        }
                        BottomTab::DxfCode => {
                            let dxf_text = render_dxf(&loaded.dxf_program, &dxf_opts_ins);
                            let dxf_lines_cnt = dxf_text.lines().count();
                            let dxf_filename = format!("{}.dxf", loaded.file_stem);
                            let (copy_clicked, save_clicked) = draw_code_header_bar(
                                ui,
                                "dxf_code_hdr",
                                &format!("{dxf_filename} · {dxf_lines_cnt} linii"),
                            );
                            if copy_clicked {
                                ui.ctx().copy_text(dxf_text.clone());
                                self.set_status("Skopiowano kod DXF do schowka");
                            }
                            if save_clicked {
                                self.export_current_dxf();
                            }

                            ScrollArea::both()
                                .id_salt("dxf_code_scroll")
                                .max_height((body_h - 30.0).max(80.0))
                                .show(ui, |ui| {
                                    Frame::NONE.inner_margin(Margin::symmetric(8, 6)).show(
                                        ui,
                                        |ui| {
                                            for (i, line) in dxf_text.lines().enumerate() {
                                                ui.horizontal(|ui| {
                                                    ui.label(
                                                        RichText::new(format!("{:>4} ", i + 1))
                                                            .monospace()
                                                            .size(10.5_f32)
                                                            .color(Color32::from_rgb(68, 68, 68)),
                                                    );
                                                    let trimmed = line.trim();
                                                    let lcol = if matches!(
                                                        trimmed,
                                                        "POLYLINE" | "CIRCLE" | "VERTEX" | "LAYER"
                                                    ) {
                                                        ACC_2
                                                    } else if matches!(
                                                        trimmed,
                                                        "SECTION" | "ENDSEC" | "EOF" | "DASHED"
                                                    ) {
                                                        WARN
                                                    } else {
                                                        TX_2
                                                    };
                                                    ui.label(
                                                        RichText::new(line)
                                                            .monospace()
                                                            .size(10.5_f32)
                                                            .color(lcol),
                                                    );
                                                });
                                            }
                                        },
                                    );
                                });
                        }
                    }

                    // Zastosuj zmianę narzędzia Nuta / Wręg z wiersza tabeli operacji (Tarcza <-> Frez ATC)
                    if let Some((pass_op_i, new_pref)) = pending_groove_tool_change {
                        let mut flipped_auto = false;
                        if let Some(panel) = self.panels.get_mut(self.selected_idx) {
                            let real_i = map_pass1_idx_to_program_idx(
                                &panel.program,
                                pass_op_i,
                                self.cfg.saw_blade_thickness,
                                self.cfg.max_saw_groove_width,
                            );
                            if let Some(Operation::Groove { prefer_saw, .. }) =
                                panel.program.operations.get_mut(real_i)
                            {
                                *prefer_saw = new_pref;
                            }
                            if new_pref {
                                flipped_auto = ensure_saw_grooves_on_top(
                                    &mut panel.program,
                                    Some(&mut panel.edge_manual),
                                    &conv_opts,
                                );
                            }
                            recompute_panel_warnings(&mut panel.program, &conv_opts);
                        }
                        if flipped_auto {
                            self.set_status(
                                "Przełączono na tarczę X — formatka obrócona tarczą do góry (Face 5)",
                            );
                        }
                    }

                    if let Some(pass_op_i) = pending_open_mill_editor {
                        if let Some(panel) = self.panels.get(self.selected_idx) {
                            let real_i = map_pass1_idx_to_program_idx(
                                &panel.program,
                                pass_op_i,
                                self.cfg.saw_blade_thickness,
                                self.cfg.max_saw_groove_width,
                            );
                            self.mill_dlg.open_for(real_i, &panel.program);
                        }
                    }

                    Frame::NONE
                        .fill(BG_2)
                        .stroke(Stroke::new(1.0_f32, LINE))
                        .inner_margin(Margin::symmetric(12, 5))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                RichText::new(format!(
                                    "{} operacji · {} obrzeża",
                                    prog.operations.len(),
                                    active_edges_cnt
                                ))
                                .monospace()
                                .size(10.5_f32)
                                .color(TX_3),
                            );
                        });
                } else {
                    panel_header(ui, "INSPEKTOR FORMATKI", "brak danych");
                    Frame::NONE.inner_margin(Margin::same(16)).show(ui, |ui| {
                        ui.label(
                            RichText::new(
                                "Wczytaj plik lub folder STEP, aby zobaczyć wymiary, wykryte operacje oraz podgląd kodu .scx.",
                            )
                            .color(TX_3),
                        );
                    });
                }
            });
    }

    fn draw_center_panel(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(Frame::NONE.fill(BG_0))
            .show(ctx, |ui| {
                if self.nesting.mode_active {
                    let (cfg_changed, msg_opt) = self.nesting.draw_center_nesting_panel(
                        ctx,
                        ui,
                        &mut self.panels,
                        &mut self.cfg,
                    );
                    if cfg_changed {
                        self.save_config();
                    }
                    if let Some(m) = msg_opt {
                        self.set_status(m);
                    }
                    return;
                }

                ui.spacing_mut().item_spacing = Vec2::ZERO;

                let is_dxf_mode = self.viewport.view_mode == ViewMode::Dxf2D;
                let dxf_scene_opt = if is_dxf_mode {
                    self.panels.get(self.selected_idx).map(|loaded| {
                        build_dxf_scene(&loaded.dxf_program, &self.cfg.to_dxf_options())
                    })
                } else {
                    None
                };

                // Dolna interaktywna legenda (#legend) — pozycje dodawane jedna za drugą z automatycznym zawijaniem do kolejnej linii
                let mut legend_hover_dxf_layer: Option<String> = None;
                egui::TopBottomPanel::bottom("viewport_legend")
                    .frame(
                        Frame::NONE
                            .fill(BG_1)
                            .stroke(Stroke::new(1.0_f32, LINE))
                            .inner_margin(Margin::symmetric(12, 6)),
                    )
                    .show_inside(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(12.0, 5.0);
                            if let Some(ref dxf_scene) = dxf_scene_opt {
                                ui.label(RichText::new("WARSTWY DXF").small().color(ACC_2));
                                for (li, lyr) in dxf_scene.layers.iter().enumerate() {
                                    let [r, g, b] = aci_to_rgb(lyr.color_aci);
                                    let col = Color32::from_rgb(r, g, b);
                                    let visible = self.viewport.is_dxf_layer_visible(&lyr.name);
                                    let short_lbl = short_dxf_layer_legend_name(&lyr.name);
                                    let resp = draw_legend_chip(
                                        ui,
                                        ("dxf_leg_item", li),
                                        col,
                                        &short_lbl,
                                        visible,
                                        true,
                                    );
                                    if resp.hovered() {
                                        legend_hover_dxf_layer = Some(lyr.name.clone());
                                    }
                                    if resp
                                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                                        .on_hover_text(format!(
                                            "Warstwa DXF: {} (ACI {}) — kliknij, aby pokazać/ukryć",
                                            lyr.name, lyr.color_aci
                                        ))
                                        .clicked()
                                    {
                                        self.viewport.toggle_dxf_layer(&lyr.name);
                                    }
                                }
                            } else {
                                ui.label(RichText::new("LEGENDA").small().color(TX_3));
                                for (ki, kind) in LayerKind::ALL.into_iter().enumerate() {
                                    let visible = self.viewport.is_layer_visible(kind);
                                    let resp = draw_legend_chip(
                                        ui,
                                        ("cad_leg_item", ki),
                                        kind.color(),
                                        kind.full_name(),
                                        visible,
                                        false,
                                    );
                                    if resp
                                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                                        .on_hover_text("Klik: pokaż / ukryj warstwę")
                                        .clicked()
                                    {
                                        self.viewport.toggle_layer(kind);
                                    }
                                }

                                ui.separator();
                                ui.label(
                                    RichText::new("● Góra")
                                        .size(10.5_f32)
                                        .color(COL_VDRILL),
                                );
                                ui.label(
                                    RichText::new("◯ Dół").size(10.5_f32).color(COL_VDRILL),
                                );
                                ui.label(
                                    RichText::new("◉ Przelot")
                                        .size(10.5_f32)
                                        .color(COL_VDRILL_THRU),
                                );
                            }
                        });
                    });

                // Zintegrowany dolny pasek nad legendą: kompaktowy przełącznik programów (Strona 1 / _STR2)
                // oraz połączone pojedyncze ostrzeżenia i status strony (bez dublowania banerów na płótnie)
                let conv_opts = self.cfg.to_convert_options();
                if !is_dxf_mode {
                    if let Some(loaded_ref) = self.panels.get(self.selected_idx) {
                    let passes_bar = build_scx_passes(&loaded_ref.program, &conv_opts);
                    let cur_pass = if passes_bar.len() > 1 {
                        self.active_scx_pass.min(passes_bar.len() - 1)
                    } else {
                        0
                    };
                    if passes_bar.len() <= 1 {
                        self.active_scx_pass = 0;
                    }
                    let active_pass_ref = &passes_bar[cur_pass];
                    let manual_flips = loaded_ref
                        .user_transforms
                        .iter()
                        .filter(|&&xf| xf == PanelTransform::FlipUpsideDown)
                        .count();
                    let is_upside_down_side =
                        (manual_flips % 2 == 1) ^ active_pass_ref.is_second_side_pass;
                    let is_back_view = self.viewport.view_mode == ViewMode::BottomF6;

                    let side_note: Option<(&str, Color32)> = match (is_upside_down_side, is_back_view) {
                        (true, true) => Some((
                            "👁⟲ Widok od spodu (po obrocie 180°)",
                            Color32::from_rgb(104, 214, 196),
                        )),
                        (true, false) => Some((
                            if active_pass_ref.is_second_side_pass {
                                "⟲ Druga strona · obrót 180° (_STR2)"
                            } else {
                                "⟲ Odwrócona do góry nogami"
                            },
                            WARN,
                        )),
                        (false, true) => Some((
                            "👁 Widok od spodu (Face 6)",
                            Color32::from_rgb(164, 152, 236),
                        )),
                        (false, false) => None,
                    };

                    let warnings_ref = &active_pass_ref.scx_program.warnings;
                    let show_bar =
                        passes_bar.len() > 1 || side_note.is_some() || !warnings_ref.is_empty();

                    if show_bar {
                        let mut next_pass = cur_pass;
                        egui::TopBottomPanel::bottom("viewport_bottom_info_bar")
                            .frame(
                                Frame::NONE
                                    .fill(Color32::from_rgb(19, 20, 22))
                                    .stroke(Stroke::new(1.0_f32, LINE))
                                    .inner_margin(Margin::symmetric(12, 5)),
                            )
                            .show_inside(ui, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = Vec2::new(8.0, 4.0);

                                    if passes_bar.len() > 1 {
                                        for (p_i, p_item) in passes_bar.iter().enumerate() {
                                            let active = cur_pass == p_i;
                                            let short_lbl = if p_i == 0 {
                                                format!(
                                                    "Strona 1 ({})",
                                                    p_item.scx_program.operations.len()
                                                )
                                            } else {
                                                format!(
                                                    "Strona 2 · _STR2 ({})",
                                                    p_item.scx_program.operations.len()
                                                )
                                            };
                                            let fill = if active {
                                                if p_i == 0 {
                                                    BG_PRI
                                                } else {
                                                    Color32::from_rgb(66, 44, 18)
                                                }
                                            } else {
                                                Color32::from_rgb(26, 28, 30)
                                            };
                                            let border = if active {
                                                if p_i == 0 {
                                                    ACC_2
                                                } else {
                                                    WARN
                                                }
                                            } else {
                                                LINE_2
                                            };
                                            let fg = if active { Color32::WHITE } else { TX_2 };
                                            let resp = ui.add(
                                                egui::Button::new(
                                                    RichText::new(short_lbl)
                                                        .monospace()
                                                        .size(10.5_f32)
                                                        .color(fg),
                                                )
                                                .fill(fill)
                                                .stroke(Stroke::new(1.0_f32, border))
                                                .corner_radius(CornerRadius::ZERO),
                                            );
                                            if resp
                                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                                .on_hover_text(format!(
                                                    "{}{}.scx",
                                                    loaded_ref.file_stem, p_item.file_suffix
                                                ))
                                                .clicked()
                                            {
                                                next_pass = p_i;
                                            }
                                        }

                                        if side_note.is_some() || !warnings_ref.is_empty() {
                                            ui.separator();
                                        }
                                    }

                                    if let Some((note_txt, note_col)) = side_note {
                                        ui.label(
                                            RichText::new(note_txt)
                                                .monospace()
                                                .size(10.5_f32)
                                                .color(note_col),
                                        );
                                        if !warnings_ref.is_empty() {
                                            ui.label(RichText::new("·").color(TX_3));
                                        }
                                    }

                                    if !warnings_ref.is_empty() {
                                        let combined = warnings_ref
                                            .iter()
                                            .map(|w| format!("▲ {w}"))
                                            .collect::<Vec<_>>()
                                            .join("   ·   ");
                                        ui.label(
                                            RichText::new(combined)
                                                .monospace()
                                                .size(10.5_f32)
                                                .color(WARN),
                                        );
                                    }
                                });
                            });

                        if next_pass != cur_pass {
                            self.active_scx_pass = next_pass;
                            self.selection = None;
                        }
                    }
                    }
                }

                // Płótno CAD (Maszyna SCX albo Bezpośredni Podgląd DXF)
                let combined_hover_dxf_layer = legend_hover_dxf_layer
                    .as_deref()
                    .or(self.hover_dxf_layer.as_deref());
                let vp_action = if let Some(loaded) = self.panels.get(self.selected_idx) {
                    if is_dxf_mode {
                        let scene =
                            build_dxf_scene(&loaded.dxf_program, &self.cfg.to_dxf_options());
                        let disp_xfs = loaded.dxf_display_transforms();
                        draw_dxf_viewport(
                            ui,
                            &loaded.file_stem,
                            &scene,
                            &disp_xfs,
                            &mut self.viewport,
                            combined_hover_dxf_layer,
                            !loaded.user_transforms.is_empty(),
                            loaded.manual_skip,
                        )
                    } else {
                        let passes = build_scx_passes(&loaded.program, &conv_opts);
                        let pass_idx = self.active_scx_pass.min(passes.len().saturating_sub(1));
                        let active_pass = &passes[pass_idx];
                        let manual_flips = loaded
                            .user_transforms
                            .iter()
                            .filter(|&&xf| xf == PanelTransform::FlipUpsideDown)
                            .count();
                        let is_upside_down_side =
                            (manual_flips % 2 == 1) ^ active_pass.is_second_side_pass;

                        draw_cad_viewport(
                            ui,
                            &active_pass.scx_program,
                            &active_pass.ghost_operations,
                            &self.cfg,
                            &mut self.viewport,
                            &mut self.selection,
                            self.hover_edge_from_inspector,
                            !loaded.user_transforms.is_empty(),
                            loaded.manual_skip,
                            is_upside_down_side,
                            active_pass.is_second_side_pass,
                        )
                    }
                } else {
                    Frame::NONE.fill(BG_CANVAS).show(ui, |ui| {
                        ui.centered_and_justified(|ui| {
                            ui.label(
                                RichText::new("Załaduj plik lub folder STEP, aby wyświetlić podgląd formatki")
                                    .size(12.5_f32)
                                    .color(TX_3),
                            );
                        });
                    });
                    ViewportAction::None
                };

                match vp_action {
                    ViewportAction::Transform(xf) => {
                        let opts = self.cfg.to_convert_options();
                        if let Some(panel) = self.panels.get_mut(self.selected_idx) {
                            panel.apply_transform(xf, &opts);
                            self.selection = None;
                            let name = panel.program.name.clone();
                            self.set_status(format!(
                                "Zmieniono orientację ({}) dla: {}",
                                xf.short_chip_label(),
                                name
                            ));
                        }
                    }
                    ViewportAction::ResetTransforms => {
                        let opts = self.cfg.to_convert_options();
                        if let Some(panel) = self.panels.get_mut(self.selected_idx) {
                            panel.reset_transforms(&opts);
                            self.selection = None;
                            let name = panel.program.name.clone();
                            self.set_status(format!(
                                "Przywrócono orientację domyślną dla: {}",
                                name
                            ));
                        }
                    }
                    ViewportAction::OpenMillEditor(pass_op_i) => {
                        if let Some(panel) = self.panels.get(self.selected_idx) {
                            let real_i = map_pass1_idx_to_program_idx(
                                &panel.program,
                                pass_op_i,
                                self.cfg.saw_blade_thickness,
                                self.cfg.max_saw_groove_width,
                            );
                            self.mill_dlg.open_for(real_i, &panel.program);
                        }
                    }
                    ViewportAction::None => {}
                }
            });
    }

    fn draw_modals(&mut self, ctx: &egui::Context) {
        let Some(modal) = self.active_modal else {
            return;
        };

        match modal {
            ActiveModal::About => {
                let mut open = true;
                let mut close_clicked = false;
                egui::Window::new("O programie")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .fixed_size([440.0, 175.0])
                    .open(&mut open)
                    .show(ctx, |ui| {
                        Frame::NONE.inner_margin(Margin::same(14)).show(ui, |ui| {
                            ui.label(
                                RichText::new(format!(
                                    "Nanxing Converter v{}",
                                    env!("CARGO_PKG_VERSION")
                                ))
                                .strong()
                                .color(TX),
                            );
                            ui.add_space(6.0_f32);
                            ui.label(
                                RichText::new(
                                    "Natywna aplikacja Windows w Rust (egui + B-Rep ISO-10303-21 + True-Shape Nesting sparrow/jagua-rs) dla 6-stronnej wiertarki CNC Nanxing oraz rozkroju arkuszy 2D DXF.",
                                )
                                .color(TX_2),
                            );
                            ui.add_space(6.0_f32);
                            ui.label(
                                RichText::new(format!("Plik konfiguracji: {}", self.cfg_path.display()))
                                    .monospace()
                                    .size(10.5_f32)
                                    .color(TX_3),
                            );
                            ui.add_space(12.0_f32);
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if toolbar_btn(ui, "Zamknij", true).clicked() {
                                        close_clicked = true;
                                    }
                                },
                            );
                        });
                    });
                if !open || close_clicked {
                    self.active_modal = None;
                }
            }
        }
    }
}

/// Odwzorowuje indeks operacji z 1. przejścia (`active_pass.scx_program.operations`) na indeks w głównym `panel.operations`
/// (uwzględniając ewentualne dolne gniazda Lamello/tarczy przeniesione do `_STR2`).
fn map_pass1_idx_to_program_idx(
    panel: &PanelProgram,
    pass1_idx: usize,
    saw_thickness: f64,
    max_saw_width: f64,
) -> usize {
    if !has_dual_scx_passes_with_saw(panel, saw_thickness, max_saw_width) {
        return pass1_idx;
    }
    let mut seen_pass1 = 0usize;
    for (real_i, op) in panel.operations.iter().enumerate() {
        let in_second_pass = match *op {
            Operation::LamelloP14 { face: 6, .. } => true,
            Operation::Groove {
                face: 6,
                width,
                prefer_saw: true,
                ..
            } => groove_can_use_saw_width(width, saw_thickness, max_saw_width),
            _ => false,
        };
        if !in_second_pass {
            if seen_pass1 == pass1_idx {
                return real_i;
            }
            seen_pass1 += 1;
        }
    }
    pass1_idx
}

fn resolve_config_path() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            return dir.join("nanxing_config.ini");
        }
    }
    PathBuf::from("nanxing_config.ini")
}

fn existing_dir(s: &str) -> Option<PathBuf> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }
    let p = PathBuf::from(trimmed);
    if p.is_dir() { Some(p) } else { None }
}

fn is_step_file(p: &Path) -> bool {
    p.is_file()
        && p.extension()
            .and_then(|e| e.to_str())
            .map(|e| matches!(e.to_ascii_lowercase().as_str(), "step" | "stp"))
            .unwrap_or(false)
}

fn panel_header(ui: &mut egui::Ui, title: &str, sub: &str) {
    let max_w = ui.available_width();
    Frame::NONE
        .fill(BG_2)
        .stroke(Stroke::new(1.0_f32, LINE))
        .inner_margin(Margin::symmetric(12, 6))
        .show(ui, |ui| {
            let inner_w = (max_w - 24.0_f32).max(80.0_f32);
            ui.set_width(inner_w);
            ui.set_max_width(inner_w);
            ui.horizontal(|ui| {
                ui.label(RichText::new(title).size(10.5_f32).strong().color(TX_2));
                if !sub.is_empty() {
                    let sub_max = (ui.available_width() - 4.0_f32).max(40.0_f32);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.set_max_width(sub_max);
                        ui.add(
                            egui::Label::new(
                                RichText::new(sub).monospace().size(10.5_f32).color(TX_3),
                            )
                            .truncate(),
                        );
                    });
                }
            });
        });
}

fn draw_h_line(ui: &mut egui::Ui) {
    let (rect, _) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), egui::Sense::hover());
    ui.painter()
        .line_segment([rect.left_top(), rect.right_top()], Stroke::new(1.0_f32, LINE));
}

fn toolbar_btn(ui: &mut egui::Ui, label: &str, primary: bool) -> egui::Response {
    let font = egui::FontId::proportional(11.5_f32);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), font.clone(), TX);
    let btn_w = galley.size().x + 22.0_f32;
    let btn_h = 28.0_f32;

    let (rect, resp) = ui.allocate_exact_size(Vec2::new(btn_w, btn_h), egui::Sense::click());
    let down = resp.is_pointer_button_down_on();
    let hov = resp.hovered();

    let (fill, border, fg) = if primary {
        if down {
            (Color32::from_rgb(8, 38, 48), ACC_2, Color32::WHITE)
        } else if hov {
            (Color32::from_rgb(18, 78, 98), ACC_2, Color32::WHITE)
        } else {
            (BG_PRI, PRI_BORDER, PRI_TX)
        }
    } else if down {
        (Color32::from_rgb(14, 52, 66), ACC_2, PRI_TX)
    } else if hov {
        (Color32::from_rgb(36, 42, 46), ACC, Color32::WHITE)
    } else {
        (Color32::from_rgb(26, 26, 26), LINE_2, TX)
    };

    ui.painter().rect_filled(rect, 0.0_f32, fill);
    ui.painter().rect_stroke(
        rect,
        0.0_f32,
        Stroke::new(1.0_f32, border),
        egui::StrokeKind::Inside,
    );
    let text_center = if down {
        rect.center() + Vec2::new(0.0_f32, 1.0_f32)
    } else {
        rect.center()
    };
    ui.painter().text(
        text_center,
        egui::Align2::CENTER_CENTER,
        label,
        font,
        fg,
    );

    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn tab_button(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    let resp = ui.add_sized(
        [0.0, 30.0],
        egui::Button::new(
            RichText::new(label)
                .size(11.5_f32)
                .color(if active { TX } else { TX_2 }),
        )
        .fill(if active { BG_1 } else { BG_2 })
        .stroke(Stroke::new(1.0_f32, LINE))
        .corner_radius(CornerRadius::ZERO),
    );
    if active {
        let r = resp.rect;
        ui.painter().line_segment(
            [r.left_bottom(), r.right_bottom()],
            Stroke::new(2.0_f32, ACC_2),
        );
    }
    resp
}

/// Pełnoszerokościowy, bezmarginesowy pasek 3 wymiarów formatki (`LENGTH`, `WIDTH`, `THICKNESS`).
fn draw_full_width_dimensions_strip(
    ui: &mut egui::Ui,
    full_w: f32,
    length: f64,
    width: f64,
    thickness: f64,
) {
    let cell_h = 46.0_f32;
    let (strip_rect, _) =
        ui.allocate_exact_size(Vec2::new(full_w, cell_h), egui::Sense::hover());
    ui.painter().rect_filled(strip_rect, 0.0_f32, BG_0);

    let items = [
        ("LENGTH", length),
        ("WIDTH", width),
        ("THICKNESS", thickness),
    ];
    let w3 = (full_w / 3.0_f32).floor();

    for (i, (label, val)) in items.into_iter().enumerate() {
        let x0 = strip_rect.left() + (i as f32) * w3;
        let x1 = if i == 2 {
            strip_rect.right()
        } else {
            x0 + w3
        };
        let crect = egui::Rect::from_min_max(
            egui::Pos2::new(x0, strip_rect.top()),
            egui::Pos2::new(x1, strip_rect.bottom()),
        );
        if i > 0 {
            ui.painter().line_segment(
                [crect.left_top(), crect.left_bottom()],
                Stroke::new(1.0_f32, LINE),
            );
        }
        ui.painter().text(
            egui::Pos2::new(crect.left() + 12.0_f32, crect.top() + 8.0_f32),
            egui::Align2::LEFT_TOP,
            label,
            egui::FontId::proportional(9.5_f32),
            TX_3,
        );
        let num_str = format_num(val);
        let galley = ui.painter().layout_no_wrap(
            num_str,
            egui::FontId::monospace(15.5_f32),
            TX,
        );
        let num_pos = egui::Pos2::new(crect.left() + 12.0_f32, crect.top() + 21.0_f32);
        let num_w = galley.size().x;
        ui.painter().galley(num_pos, galley, TX);
        ui.painter().text(
            egui::Pos2::new(num_pos.x + num_w + 4.0_f32, crect.top() + 25.0_f32),
            egui::Align2::LEFT_TOP,
            "mm",
            egui::FontId::proportional(10.0_f32),
            TX_3,
        );
    }
}

fn draw_dxf_opt_toggle(
    ui: &mut egui::Ui,
    title: &str,
    sub: &str,
    active: bool,
) -> egui::Response {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 38.0_f32), egui::Sense::click());
    let hov = resp.hovered();
    let fill = if active {
        BG_SEL
    } else if hov {
        Color32::from_rgb(24, 28, 32)
    } else {
        BG_0
    };
    let border = if active { ACC_2 } else if hov { ACC } else { LINE_2 };
    ui.painter().rect_filled(rect, 0.0_f32, fill);
    ui.painter().rect_stroke(
        rect,
        0.0_f32,
        Stroke::new(1.0_f32, border),
        egui::StrokeKind::Inside,
    );
    ui.painter().text(
        egui::Pos2::new(rect.left() + 8.0_f32, rect.top() + 6.0_f32),
        egui::Align2::LEFT_TOP,
        title,
        egui::FontId::proportional(10.5_f32),
        if active { TX } else { TX_2 },
    );
    ui.painter().text(
        egui::Pos2::new(rect.left() + 8.0_f32, rect.top() + 21.0_f32),
        egui::Align2::LEFT_TOP,
        sub,
        egui::FontId::monospace(9.5_f32),
        if active { ACC_2 } else { TX_3 },
    );
    ui.painter().text(
        egui::Pos2::new(rect.right() - 8.0_f32, rect.center().y),
        egui::Align2::RIGHT_CENTER,
        if active { "●" } else { "○" },
        egui::FontId::proportional(11.0_f32),
        if active { ACC_2 } else { TX_3 },
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn draw_dxf_grain_btn(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 24.0_f32), egui::Sense::click());
    let hov = resp.hovered();
    let fill = if active {
        BG_PRI
    } else if hov {
        Color32::from_rgb(28, 34, 40)
    } else {
        BG_0
    };
    let border = if active { ACC_2 } else if hov { ACC } else { LINE_2 };
    ui.painter().rect_filled(rect, 0.0_f32, fill);
    ui.painter().rect_stroke(
        rect,
        0.0_f32,
        Stroke::new(1.0_f32, border),
        egui::StrokeKind::Inside,
    );
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::proportional(10.5_f32),
        if active { Color32::WHITE } else { TX_2 },
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Nagłówek zakładek `Kod .scx` oraz `Kod .dxf` z dwoma pełnowysokościowymi przyciskami `Kopiuj` i `Zapisz`
/// (domyślnie w kolorze nagłówka, po najechaniu kursorem niebieskie tło).
fn draw_code_header_bar(
    ui: &mut egui::Ui,
    id_salt: &'static str,
    info_text: &str,
) -> (bool, bool) {
    const HDR_H: f32 = 28.0;
    const BTN_W: f32 = 62.0;
    let hdr_bg = Color32::from_rgb(23, 23, 23);
    let hover_blue = Color32::from_rgb(16, 104, 150);
    let down_blue = Color32::from_rgb(11, 74, 108);

    let full_w = ui.available_width();
    let (hdr_rect, _) = ui.allocate_exact_size(Vec2::new(full_w, HDR_H), egui::Sense::hover());
    ui.painter().rect_filled(hdr_rect, 0.0_f32, hdr_bg);

    ui.painter().text(
        egui::Pos2::new(hdr_rect.left() + 10.0_f32, hdr_rect.center().y),
        egui::Align2::LEFT_CENTER,
        info_text,
        egui::FontId::monospace(10.5_f32),
        TX_2,
    );

    let save_rect = egui::Rect::from_min_max(
        egui::Pos2::new(hdr_rect.right() - BTN_W, hdr_rect.top()),
        hdr_rect.right_bottom(),
    );
    let copy_rect = egui::Rect::from_min_max(
        egui::Pos2::new(save_rect.left() - BTN_W, hdr_rect.top()),
        egui::Pos2::new(save_rect.left(), hdr_rect.bottom()),
    );

    let draw_hdr_btn = |rect: egui::Rect, sub_id: &'static str, lbl: &str| -> bool {
        let resp = ui
            .interact(
                rect,
                egui::Id::new((id_salt, sub_id)),
                egui::Sense::click(),
            )
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        let down = resp.is_pointer_button_down_on();
        let hov = resp.hovered();
        let bg = if down {
            down_blue
        } else if hov {
            hover_blue
        } else {
            hdr_bg
        };
        ui.painter().rect_filled(rect, 0.0_f32, bg);
        ui.painter().line_segment(
            [rect.left_top(), rect.left_bottom()],
            Stroke::new(1.0_f32, LINE),
        );
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            lbl,
            egui::FontId::proportional(11.0_f32),
            if hov || down { Color32::WHITE } else { TX },
        );
        resp.clicked()
    };

    let copy_clicked = draw_hdr_btn(copy_rect, "copy", "Kopiuj");
    let save_clicked = draw_hdr_btn(save_rect, "save", "Zapisz");

    ui.painter().line_segment(
        [hdr_rect.left_bottom(), hdr_rect.right_bottom()],
        Stroke::new(1.0_f32, LINE),
    );

    (copy_clicked, save_clicked)
}

/// Pojedynczy element dolnej legendy (bez zagnieżdżonego `ui.horizontal`, dzięki czemu idealnie zawija się do kolejnej linii).
fn draw_legend_chip(
    ui: &mut egui::Ui,
    id_source: impl std::hash::Hash,
    color: Color32,
    label: &str,
    visible: bool,
    mono: bool,
) -> egui::Response {
    let font = if mono {
        egui::FontId::monospace(10.8_f32)
    } else {
        egui::FontId::proportional(11.2_f32)
    };
    let fg = if visible { TX } else { TX_3 };
    let galley = ui.painter().layout_no_wrap(label.to_string(), font, fg);
    let swatch_s = 8.5_f32;
    let gap = 5.0_f32;
    let total_w = swatch_s + gap + galley.size().x + 2.0_f32;
    let total_h = 18.0_f32;

    let (rect, _) = ui.allocate_exact_size(Vec2::new(total_w, total_h), egui::Sense::hover());
    let resp = ui.interact(rect, egui::Id::new(id_source), egui::Sense::click());

    if resp.hovered() {
        ui.painter().rect_filled(
            rect.expand2(Vec2::new(3.0, 1.5)),
            2.0_f32,
            Color32::from_rgba_unmultiplied(255, 255, 255, 14),
        );
    }

    let sw_col = if visible {
        color
    } else {
        Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 70)
    };
    let sw_rect = egui::Rect::from_center_size(
        egui::Pos2::new(rect.left() + swatch_s * 0.5, rect.center().y),
        Vec2::splat(swatch_s),
    );
    ui.painter().rect_filled(sw_rect, 0.0_f32, sw_col);

    let text_pos = egui::Pos2::new(
        rect.left() + swatch_s + gap,
        rect.center().y - galley.size().y * 0.5,
    );
    let text_end_x = text_pos.x + galley.size().x;
    ui.painter().galley(text_pos, galley, fg);

    if !visible {
        ui.painter().line_segment(
            [
                egui::Pos2::new(text_pos.x, rect.center().y),
                egui::Pos2::new(text_end_x, rect.center().y),
            ],
            Stroke::new(1.0_f32, TX_3),
        );
    }

    resp
}

/// Płaski chip w lewym panelu o z góry znanym dokładnym rozmiarze (nigdy nie łamie liter w pionowy słupek przy zawijaniu wiersza!).
fn draw_flat_tag(ui: &mut egui::Ui, text: &str, accent: Color32) {
    let max_tag_w = ui.max_rect().width().max(90.0_f32);
    let font = egui::FontId::proportional(10.0_f32);
    let mut galley = ui.painter().layout_no_wrap(text.to_string(), font.clone(), TX_2);
    if galley.size().x + 14.0_f32 > max_tag_w {
        let mut job = egui::text::LayoutJob::simple_singleline(text.to_string(), font, TX_2);
        job.wrap.max_width = (max_tag_w - 14.0_f32).max(40.0_f32);
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        galley = ui.fonts(|f| f.layout_job(job));
    }
    let tag_w = (galley.size().x + 13.0_f32).min(max_tag_w);
    let tag_h = 18.0_f32;
    let (r, _) = ui.allocate_exact_size(Vec2::new(tag_w, tag_h), egui::Sense::hover());

    ui.painter()
        .rect_filled(r, 0.0_f32, Color32::from_rgb(21, 21, 21));
    ui.painter().rect_stroke(
        r,
        0.0_f32,
        Stroke::new(1.0_f32, Color32::from_rgb(42, 42, 42)),
        egui::StrokeKind::Inside,
    );
    ui.painter()
        .line_segment([r.left_top(), r.left_bottom()], Stroke::new(2.0_f32, accent));
    ui.painter().galley(
        egui::Pos2::new(r.left() + 7.0_f32, r.center().y - galley.size().y * 0.5),
        galley,
        TX_2,
    );
}

fn col_header(ui: &mut egui::Ui, title: &str, width: f32) {
    ui.allocate_ui_with_layout(
        Vec2::new(width, 14.0_f32),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.label(RichText::new(title).size(9.5_f32).strong().color(TX_3));
        },
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_ops_row(
    ui: &mut egui::Ui,
    selected: bool,
    no: &str,
    col: Color32,
    op_name: &str,
    face_sub: &str,
    x_line: &str,
    y_line: &str,
    param_line1: &str,
    param_line2: &str,
    groove_toggle: Option<(usize, bool, usize)>,
    widths: (f32, f32, f32, f32),
) -> (egui::Response, Option<bool>) {
    let (w_no, w_op, w_xy, w_pm) = widths;
    let bg = if selected { BG_SEL } else { BG_1 };
    let row_h = if groove_toggle.is_some() {
        32.0_f32
    } else {
        28.0_f32
    };
    let mut saw_btn_rect = egui::Rect::NOTHING;
    let mut mill_btn_rect = egui::Rect::NOTHING;

    let resp = Frame::NONE
        .fill(bg)
        .inner_margin(Margin::symmetric(8, 5))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0_f32;

                // Kolumna 1: #
                ui.allocate_ui_with_layout(
                    Vec2::new(w_no, row_h),
                    egui::Layout::top_down(egui::Align::LEFT),
                    |ui| {
                        ui.label(RichText::new(no).monospace().size(10.5_f32).color(TX_3));
                    },
                );

                // Kolumna 2: Operacja + ściana
                ui.allocate_ui_with_layout(
                    Vec2::new(w_op, row_h),
                    egui::Layout::top_down(egui::Align::LEFT),
                    |ui| {
                        ui.spacing_mut().item_spacing.y = 1.0_f32;
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0_f32;
                            ui.label(RichText::new("■").size(8.5_f32).color(col));
                            ui.label(RichText::new(op_name).monospace().size(10.5_f32).color(col));
                        });
                        ui.label(RichText::new(face_sub).size(10.0_f32).color(TX_3));
                    },
                );

                // Kolumna 3: Poz. X / Y
                ui.allocate_ui_with_layout(
                    Vec2::new(w_xy, row_h),
                    egui::Layout::top_down(egui::Align::LEFT),
                    |ui| {
                        ui.spacing_mut().item_spacing.y = 1.0_f32;
                        ui.label(RichText::new(x_line).monospace().size(10.5_f32).color(TX_2));
                        if !y_line.is_empty() {
                            ui.label(RichText::new(y_line).monospace().size(10.5_f32).color(TX_2));
                        }
                    },
                );

                // Kolumna 4: Parametry po lewej + (po zaznaczeniu wiersza Nuty/Wręgu) dwa przyciski Piła / Frez jeden nad drugim po prawej
                if let Some((_, prefer_saw, _)) = groove_toggle {
                    let btn_w = 44.0_f32;
                    let text_w = (w_pm - btn_w - 6.0_f32).max(76.0_f32);
                    ui.allocate_ui_with_layout(
                        Vec2::new(text_w, row_h),
                        egui::Layout::top_down(egui::Align::LEFT),
                        |ui| {
                            ui.spacing_mut().item_spacing.y = 1.0_f32;
                            ui.add(
                                egui::Label::new(
                                    RichText::new(param_line1)
                                        .monospace()
                                        .size(10.5_f32)
                                        .color(TX_2),
                                )
                                .truncate(),
                            );
                            if !param_line2.is_empty() {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(param_line2)
                                            .monospace()
                                            .size(10.0_f32)
                                            .color(TX_3),
                                    )
                                    .truncate(),
                                );
                            }
                        },
                    );

                    let (stack_rect, _) =
                        ui.allocate_exact_size(Vec2::new(btn_w, row_h), egui::Sense::hover());
                    let bh = 15.0_f32;
                    saw_btn_rect = egui::Rect::from_min_size(stack_rect.left_top(), Vec2::new(btn_w, bh));
                    mill_btn_rect = egui::Rect::from_min_size(
                        egui::Pos2::new(stack_rect.left(), stack_rect.top() + bh + 2.0_f32),
                        Vec2::new(btn_w, bh),
                    );

                    let hov_saw = ui.rect_contains_pointer(saw_btn_rect);
                    let hov_mill = ui.rect_contains_pointer(mill_btn_rect);

                    let (s_bg, s_bd, s_fg) = if prefer_saw {
                        (Color32::from_rgb(64, 28, 26), COL_GROOVE, Color32::WHITE)
                    } else if hov_saw {
                        (Color32::from_rgb(32, 38, 44), ACC, TX)
                    } else {
                        (BG_0, LINE_2, TX_3)
                    };
                    ui.painter().rect_filled(saw_btn_rect, 0.0_f32, s_bg);
                    ui.painter().rect_stroke(
                        saw_btn_rect,
                        0.0_f32,
                        Stroke::new(1.0_f32, s_bd),
                        egui::StrokeKind::Inside,
                    );
                    ui.painter().text(
                        saw_btn_rect.center(),
                        egui::Align2::CENTER_CENTER,
                        "Piła",
                        egui::FontId::proportional(9.8_f32),
                        s_fg,
                    );

                    let (m_bg, m_bd, m_fg) = if !prefer_saw {
                        (Color32::from_rgb(56, 48, 18), COL_MILL, Color32::WHITE)
                    } else if hov_mill {
                        (Color32::from_rgb(32, 38, 44), ACC, TX)
                    } else {
                        (BG_0, LINE_2, TX_3)
                    };
                    ui.painter().rect_filled(mill_btn_rect, 0.0_f32, m_bg);
                    ui.painter().rect_stroke(
                        mill_btn_rect,
                        0.0_f32,
                        Stroke::new(1.0_f32, m_bd),
                        egui::StrokeKind::Inside,
                    );
                    ui.painter().text(
                        mill_btn_rect.center(),
                        egui::Align2::CENTER_CENTER,
                        "Frez",
                        egui::FontId::proportional(9.8_f32),
                        m_fg,
                    );
                } else {
                    ui.allocate_ui_with_layout(
                        Vec2::new(w_pm, row_h),
                        egui::Layout::top_down(egui::Align::LEFT),
                        |ui| {
                            ui.spacing_mut().item_spacing.y = 1.0_f32;
                            ui.label(
                                RichText::new(param_line1)
                                    .monospace()
                                    .size(10.5_f32)
                                    .color(TX_2),
                            );
                            if !param_line2.is_empty() {
                                ui.label(
                                    RichText::new(param_line2)
                                        .monospace()
                                        .size(10.0_f32)
                                        .color(TX_3),
                                );
                            }
                        },
                    );
                }
            });
        })
        .response;

    let r = resp.rect;
    if selected {
        ui.painter()
            .line_segment([r.left_top(), r.left_bottom()], Stroke::new(2.0_f32, ACC_2));
    }
    ui.painter().line_segment(
        [r.left_bottom(), r.right_bottom()],
        Stroke::new(1.0_f32, Color32::from_rgb(26, 26, 26)),
    );

    let row_click = resp.interact(egui::Sense::click());
    let mut toggled = None;
    if let Some((op_idx, _, _)) = groove_toggle {
        let saw_resp = ui
            .interact(
                saw_btn_rect,
                egui::Id::new(("ops_row_saw", op_idx)),
                egui::Sense::click(),
            )
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text("Wykonaj tarczą piły 4 mm w osi X (automatycznie u góry Face 5)");
        let mill_resp = ui
            .interact(
                mill_btn_rect,
                egui::Id::new(("ops_row_mill", op_idx)),
                egui::Sense::click(),
            )
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text("Wykonaj frezem wrzeciona ATC (możliwe z obu stron: góra i dół)");
        if saw_resp.clicked() {
            toggled = Some(true);
        } else if mill_resp.clicked() {
            toggled = Some(false);
        }
    }

    (row_click, toggled)
}
