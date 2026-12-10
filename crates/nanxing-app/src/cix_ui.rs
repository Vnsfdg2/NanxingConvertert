//! Podtryb **Rozkrój CIX** wewnątrz widoku Nesting 2D (`nanxing-app`).
//!
//! Współdzieli płótno arkusza i kamerę z `nesting_ui.rs`, natomiast podmienia:
//! - lewy panel na 3 zakładki: `[Arkusze | Kolejność | Operacje CIX]`,
//! - dolny pasek na `Start rozkroju`, oś czasu symulacji i `Eksport CIX`,
//! - wysuwaną szufladę na profil materiału (`Wiórowa`/`MDF`), `DP`, offset cokołu i wagi ILS,
//! - kwadratowe ikony w prawym dolnym rogu płótna na widoki rozkroju i tryb ręcznej edycji wejścia.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use egui::{
    Align, Align2, Color32, FontId, Frame, Key, Layout, Margin, Pos2, Rect, ScrollArea, Sense,
    Shape, Stroke, StrokeKind, Ui, Vec2,
};
use nanxing_core::cix_planner::{
    CixPartStep, CixPlannerConfig, CixSheetPlan, PartCutClass, SheetCutOverrides,
    plan_sheet_cix_cut, project_cursor_to_lead_in, reevaluate_sheet_plan,
};
use nanxing_core::cix_writer::{
    CixExportOptions, CixMaterialPreset, CixSheetOpsSummary, extract_sheet_cix_ops,
    render_sheet_cix,
};
use nanxing_core::config::AppConfig;
use nanxing_core::nesting::{NestInputPart, NestResult, NestedSheet};

use crate::theme::*;
use crate::ui_kit::{
    self, BtnSpec, BtnVariant, Icon, btn, draw_icon, icon_btn, num_field_f64, segmented,
    split_button,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NestSubView {
    #[default]
    Layout,
    CixCut,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CixLeftTab {
    Sheets,
    #[default]
    Order,
    Ops,
}

pub struct CixCutState {
    pub sub_view: NestSubView,
    pub left_tab: CixLeftTab,
    pub plans: HashMap<usize, CixSheetPlan>,
    pub ops_cache: HashMap<usize, CixSheetOpsSummary>,
    pub overrides: HashMap<usize, SheetCutOverrides>,
    pub selected_step_idx: Option<usize>,
    /// Indeks wiersza aktualnie przeciąganego w zakładce `Kolejność` (Grab -> Move -> Drop).
    pub drag_order_idx: Option<usize>,

    // Kwadratowe ikony widoków w prawym dolnym rogu płótna
    pub show_order_numbers: bool,
    pub show_leadins: bool,
    pub show_support: bool,
    pub show_heatmap: bool,
    pub show_rapids: bool,
    pub lead_in_edit_mode: bool,

    // Oś czasu symulacji w dolnym pasku
    pub sim_playing: bool,
    pub sim_t: f32,
    pub sim_speed: f32,
    pub last_frame_time: Option<f64>,
}

impl Default for CixCutState {
    fn default() -> Self {
        Self {
            sub_view: NestSubView::Layout,
            left_tab: CixLeftTab::Order,
            plans: HashMap::new(),
            ops_cache: HashMap::new(),
            overrides: HashMap::new(),
            selected_step_idx: None,
            drag_order_idx: None,
            show_order_numbers: true,
            show_leadins: true,
            show_support: false,
            show_heatmap: false,
            show_rapids: true,
            lead_in_edit_mode: false,
            sim_playing: false,
            sim_t: 0.0,
            sim_speed: 2.0,
            last_frame_time: None,
        }
    }
}

impl CixCutState {
    pub fn invalidate_all(&mut self) {
        self.plans.clear();
        self.ops_cache.clear();
        self.overrides.clear();
        self.selected_step_idx = None;
        self.drag_order_idx = None;
        self.sim_playing = false;
        self.sim_t = 0.0;
        self.last_frame_time = None;
    }

    pub fn ensure_plan_for_sheet(
        &mut self,
        sheet_idx: usize,
        sheet: &NestedSheet,
        inputs: &[NestInputPart],
        cfg: &AppConfig,
    ) {
        let needs_plan = self
            .plans
            .get(&sheet_idx)
            .map(|p| p.steps.len() != sheet.placed.len())
            .unwrap_or(true);
        if needs_plan {
            let pcfg = CixPlannerConfig::from_app_config(cfg);
            let ov = self.overrides.entry(sheet_idx).or_default();
            let plan = plan_sheet_cix_cut(sheet, inputs, &pcfg, ov);
            let opts = CixExportOptions::from_app_config(cfg);
            let ops = extract_sheet_cix_ops(sheet, inputs, &plan, &opts);
            self.plans.insert(sheet_idx, plan);
            self.ops_cache.insert(sheet_idx, ops);
        }
    }

    pub fn recompute_sheet(
        &mut self,
        sheet_idx: usize,
        sheet: &NestedSheet,
        inputs: &[NestInputPart],
        cfg: &AppConfig,
    ) {
        let pcfg = CixPlannerConfig::from_app_config(cfg);
        let ov = self.overrides.entry(sheet_idx).or_default();
        let plan = plan_sheet_cix_cut(sheet, inputs, &pcfg, ov);
        let opts = CixExportOptions::from_app_config(cfg);
        let ops = extract_sheet_cix_ops(sheet, inputs, &plan, &opts);
        self.plans.insert(sheet_idx, plan);
        self.ops_cache.insert(sheet_idx, ops);
    }

    pub fn recompute_all_sheets(
        &mut self,
        result: &NestResult,
        inputs: &[NestInputPart],
        cfg: &AppConfig,
    ) {
        for (idx, sheet) in result.sheets.iter().enumerate() {
            self.recompute_sheet(idx, sheet, inputs, cfg);
        }
    }

    pub fn reevaluate_sheet(
        &mut self,
        sheet_idx: usize,
        sheet: &NestedSheet,
        inputs: &[NestInputPart],
        cfg: &AppConfig,
    ) {
        let existing_order = self
            .plans
            .get(&sheet_idx)
            .map(|p| p.order.clone())
            .unwrap_or_else(|| (0..sheet.placed.len()).collect());
        let pcfg = CixPlannerConfig::from_app_config(cfg);
        let ov = self.overrides.entry(sheet_idx).or_default();
        let plan = reevaluate_sheet_plan(sheet, inputs, &existing_order, &pcfg, ov);
        let opts = CixExportOptions::from_app_config(cfg);
        let ops = extract_sheet_cix_ops(sheet, inputs, &plan, &opts);
        self.plans.insert(sheet_idx, plan);
        self.ops_cache.insert(sheet_idx, ops);
    }

    pub fn refresh_ops_cache(
        &mut self,
        result: &NestResult,
        inputs: &[NestInputPart],
        cfg: &AppConfig,
    ) {
        let opts = CixExportOptions::from_app_config(cfg);
        for (idx, sheet) in result.sheets.iter().enumerate() {
            if let Some(plan) = self.plans.get(&idx) {
                let ops = extract_sheet_cix_ops(sheet, inputs, plan, &opts);
                self.ops_cache.insert(idx, ops);
            }
        }
    }

    pub fn export_cix_dialog(
        &mut self,
        result: &NestResult,
        inputs: &[NestInputPart],
        cfg: &AppConfig,
        single_sheet_idx: Option<usize>,
    ) -> Option<Result<String, String>> {
        if result.sheets.is_empty() {
            return Some(Err("Brak ułożonych arkuszy do wyeksportowania do .CIX".to_string()));
        }
        let mut dlg = rfd::FileDialog::new().set_title(if single_sheet_idx.is_some() {
            "Wybierz folder docelowy dla pliku Biesse .CIX (aktywna płyta)"
        } else {
            "Wybierz folder docelowy dla plików Biesse .CIX (wszystkie płyty)"
        });
        if !cfg.default_save_dir.trim().is_empty() {
            dlg = dlg.set_directory(&cfg.default_save_dir);
        } else if !cfg.default_open_dir.trim().is_empty() {
            dlg = dlg.set_directory(&cfg.default_open_dir);
        }
        let folder: PathBuf = dlg.pick_folder()?;

        let opts = CixExportOptions::from_app_config(cfg);
        let prefix_raw = if cfg.nest_export_prefix.trim().is_empty() {
            "ARKUSZ"
        } else {
            cfg.nest_export_prefix.trim()
        };
        let prefix = {
            let p = sanitize_cix_ascii_token(prefix_raw);
            if p.is_empty() {
                "ARKUSZ".to_string()
            } else {
                p
            }
        };

        let indices: Vec<usize> = match single_sheet_idx {
            Some(i) if i < result.sheets.len() => vec![i],
            _ => (0..result.sheets.len()).collect(),
        };

        let mut saved = 0usize;
        let mut total_drills = 0usize;
        let mut total_grooves = 0usize;
        let mut total_cutouts = 0usize;
        let mut total_warnings = 0usize;

        for idx in indices {
            let sheet = &result.sheets[idx];
            self.ensure_plan_for_sheet(idx, sheet, inputs, cfg);
            let Some(plan) = self.plans.get(&idx) else {
                continue;
            };
            let (cix_text, summary) = render_sheet_cix(sheet, inputs, plan, &opts);
            let mat_clean = sanitize_cix_ascii_token(&sheet.material_group);
            let fname = if mat_clean.is_empty() {
                format!("{prefix}_{:02}.cix", idx + 1)
            } else {
                format!("{prefix}_{:02}_{mat_clean}.cix", idx + 1)
            };
            let path = folder.join(fname);
            if let Err(e) = fs::write(&path, cix_text.as_bytes()) {
                return Some(Err(format!("Błąd zapisu '{}': {e}", path.display())));
            }
            saved += 1;
            total_drills += summary.drills.len();
            total_grooves += summary.grooves.len();
            total_cutouts += summary.cutouts.len();
            total_warnings += summary.warnings.len();
        }

        let warn_suffix = if total_warnings > 0 {
            format!(" · UWAGA: {total_warnings} ostrzeżeń wierteł")
        } else {
            String::new()
        };
        Some(Ok(format!(
            "Zapisano {saved} plik(ów) .CIX ({total_cutouts} rozkrojów, {total_drills} wierceń, {total_grooves} rowków){warn_suffix} w {}",
            folder.display()
        )))
    }
}

/// Filtruje fragment nazwy pliku `.CIX` do czystego ASCII (`A-Z`, `a-z`, `0-9`, `-`, `_`)
/// wymaganego przez maszyny Biesse: zamienia polskie słowo `Płyta` na `Board`,
/// transliteruje znaki diakrytyczne oraz redukuje powtarzające się podkreślenia.
fn sanitize_cix_ascii_token(raw: &str) -> String {
    let mut text = raw.to_string();
    for pat in ["Płyta", "płyta", "PŁYTA", "Plyta", "plyta", "PLYTA"] {
        text = text.replace(pat, "Board");
    }

    let mut out = String::with_capacity(text.len());
    let mut prev_underscore = false;
    for ch in text.chars() {
        let mapped: &str = match ch {
            'ą' => "a",
            'ć' => "c",
            'ę' => "e",
            'ł' => "l",
            'ń' => "n",
            'ó' => "o",
            'ś' => "s",
            'ź' | 'ż' => "z",
            'Ą' => "A",
            'Ć' => "C",
            'Ę' => "E",
            'Ł' => "L",
            'Ń' => "N",
            'Ó' => "O",
            'Ś' => "S",
            'Ź' | 'Ż' => "Z",
            'ä' | 'á' | 'à' | 'â' => "a",
            'ö' | 'ô' | 'ò' => "o",
            'ü' | 'ú' | 'ù' | 'û' => "u",
            'é' | 'è' | 'ê' | 'ë' => "e",
            'Ä' | 'Á' | 'À' | 'Â' => "A",
            'Ö' | 'Ô' | 'Ò' => "O",
            'Ü' | 'Ú' | 'Ù' | 'Û' => "U",
            'É' | 'È' | 'Ê' | 'Ë' => "E",
            'ß' => "ss",
            c if c.is_ascii_alphanumeric() || c == '-' => {
                out.push(c);
                prev_underscore = false;
                continue;
            }
            _ => "_",
        };
        if mapped == "_" {
            if !prev_underscore && !out.is_empty() {
                out.push('_');
                prev_underscore = true;
            }
        } else {
            out.push_str(mapped);
            prev_underscore = false;
        }
    }
    out.trim_matches(|c| c == '_' || c == '-').to_string()
}

fn class_color(cls: PartCutClass) -> Color32 {
    match cls {
        PartCutClass::Small => Color32::from_rgb(168, 86, 102),
        PartCutClass::Plinth => Color32::from_rgb(122, 98, 184),
        PartCutClass::Medium => Color32::from_rgb(56, 126, 162),
        PartCutClass::Anchor => Color32::from_rgb(56, 138, 98),
    }
}

fn support_color(s: f64) -> Color32 {
    if s >= 0.80 {
        OK
    } else if s >= 0.45 {
        WARN
    } else {
        BAD
    }
}

/// Rysuje zawartość lewego panelu w trybie `Rozkrój CIX`: 3 zakładki `[Arkusze | Kolejność | Operacje CIX]`.
pub fn draw_cix_left_panel(
    ui: &mut Ui,
    cix: &mut CixCutState,
    result: Option<&NestResult>,
    inputs: &[NestInputPart],
    active_sheet_idx: &mut usize,
    cfg: &AppConfig,
) {
    let ctx = ui.ctx().clone();

    // Nagłówek 30 px
    let (hdr_rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 30.0), Sense::hover());
    ui.painter().rect_filled(hdr_rect, 0.0, BG_2);
    ui.painter().line_segment(
        [hdr_rect.left_bottom(), hdr_rect.right_bottom()],
        Stroke::new(1.0_f32, LINE),
    );
    draw_icon(
        ui.painter(),
        Icon::CutOrder,
        Rect::from_center_size(Pos2::new(hdr_rect.left() + 16.0, hdr_rect.center().y), Vec2::splat(13.0)),
        ACC_2,
    );
    ui.painter().text(
        Pos2::new(hdr_rect.left() + 28.0, hdr_rect.center().y),
        Align2::LEFT_CENTER,
        "ROZKRÓJ CIX (BSOLID)",
        FontId::proportional(FS_XS),
        TX,
    );

    // Pasek 3 zakładek: Arkusze | Kolejność | Operacje CIX
    let tabs_w = ui.available_width();
    let (tabs_rect, _) = ui.allocate_exact_size(Vec2::new(tabs_w, H_BAR_CTRL), Sense::hover());
    ui.painter().rect_filled(tabs_rect, 0.0, BG_1);
    ui.painter().line_segment(
        [tabs_rect.left_bottom(), tabs_rect.right_bottom()],
        Stroke::new(1.0_f32, LINE),
    );

    let tabs = [
        (CixLeftTab::Sheets, "Arkusze"),
        (CixLeftTab::Order, "Kolejność"),
        (CixLeftTab::Ops, "Operacje CIX"),
    ];
    let tab_w = tabs_w / 3.0;
    for (idx, (tab, lbl)) in tabs.iter().enumerate() {
        let r = Rect::from_min_size(
            Pos2::new(tabs_rect.left() + idx as f32 * tab_w, tabs_rect.top()),
            Vec2::new(tab_w, H_BAR_CTRL),
        );
        let active = cix.left_tab == *tab;
        let resp = ui
            .interact(r, egui::Id::new(("cix_left_tab", idx)), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        if resp.hovered() && !active {
            ui.painter().rect_filled(r, 0.0, BG_2);
        }
        ui.painter().text(
            r.center(),
            Align2::CENTER_CENTER,
            *lbl,
            FontId::proportional(FS_SM),
            if active { TX } else { TX_2 },
        );
        if active {
            ui.painter().line_segment(
                [Pos2::new(r.left() + 2.0, r.bottom() - 1.5), Pos2::new(r.right() - 2.0, r.bottom() - 1.5)],
                Stroke::new(2.0_f32, ACC_2),
            );
        }
        if resp.clicked() {
            cix.left_tab = *tab;
        }
    }

    let Some(res) = result else {
        ui.add_space(24.0);
        ui.centered_and_justified(|ui| {
            ui.label(
                egui::RichText::new("Najpierw uruchom nesting w trybie Układanie")
                    .size(FS_SM)
                    .color(TX_3),
            );
        });
        return;
    };

    if res.sheets.is_empty() {
        ui.add_space(24.0);
        ui.centered_and_justified(|ui| {
            ui.label(egui::RichText::new("Brak ułożonych płyt").size(FS_SM).color(TX_3));
        });
        return;
    }

    if *active_sheet_idx >= res.sheets.len() {
        *active_sheet_idx = 0;
    }
    let sheet_idx = *active_sheet_idx;
    let sheet = &res.sheets[sheet_idx];
    cix.ensure_plan_for_sheet(sheet_idx, sheet, inputs, cfg);

    ScrollArea::vertical()
        .id_salt("cix_left_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            match cix.left_tab {
                CixLeftTab::Sheets => {
                    for (idx, sh) in res.sheets.iter().enumerate() {
                        let sel = idx == sheet_idx;
                        let (r, resp) = ui.allocate_exact_size(
                            Vec2::new(ui.available_width(), 40.0),
                            Sense::click(),
                        );
                        let bg = if sel { BG_3 } else if resp.hovered() { BG_2 } else { BG_1 };
                        ui.painter().rect_filled(r, 0.0, bg);
                        if sel {
                            ui.painter().line_segment(
                                [r.left_top(), r.left_bottom()],
                                Stroke::new(3.0_f32, ACC_2),
                            );
                        }
                        ui.painter().line_segment(
                            [r.left_bottom(), r.right_bottom()],
                            Stroke::new(1.0_f32, LINE),
                        );
                        ui.painter().text(
                            Pos2::new(r.left() + 10.0, r.top() + 13.0),
                            Align2::LEFT_CENTER,
                            format!("Płyta {}  ·  {}", idx + 1, sh.material_group),
                            FontId::proportional(FS_SM),
                            if sel { TX } else { TX_2 },
                        );
                        let sub = format!(
                            "{}×{} mm · {} szt. · {:.1}%",
                            sh.sheet_length.round() as i64,
                            sh.sheet_width.round() as i64,
                            sh.placed.len(),
                            sh.utilization_pct
                        );
                        ui.painter().text(
                            Pos2::new(r.left() + 10.0, r.top() + 28.0),
                            Align2::LEFT_CENTER,
                            sub,
                            FontId::monospace(FS_XS),
                            TX_3,
                        );
                        if resp.clicked() {
                            *active_sheet_idx = idx;
                            cix.selected_step_idx = None;
                            cix.sim_playing = false;
                            cix.sim_t = 0.0;
                        }
                    }
                }
                CixLeftTab::Order => {
                    let steps_snapshot: Vec<CixPartStep> = cix
                        .plans
                        .get(&sheet_idx)
                        .map(|p| p.steps.clone())
                        .unwrap_or_default();
                    let n = steps_snapshot.len();
                    let mut row_rects: Vec<Rect> = Vec::with_capacity(n);

                    for (k, st) in steps_snapshot.iter().enumerate() {
                        let sel = cix.selected_step_idx == Some(k);
                        let is_dragging_me = cix.drag_order_idx == Some(k);
                        let (r, resp) = ui.allocate_exact_size(
                            Vec2::new(ui.available_width(), 34.0),
                            Sense::click_and_drag(),
                        );
                        row_rects.push(r);

                        if resp.drag_started() {
                            cix.drag_order_idx = Some(k);
                            cix.selected_step_idx = Some(k);
                        } else if resp.clicked() {
                            cix.selected_step_idx = Some(k);
                        }

                        let bg = if is_dragging_me {
                            BG_PRI
                        } else if sel {
                            BG_3
                        } else if resp.hovered() {
                            BG_2
                        } else {
                            BG_1
                        };
                        ui.painter().rect_filled(r, 0.0, bg);
                        if sel || is_dragging_me {
                            ui.painter().line_segment(
                                [r.left_top(), r.left_bottom()],
                                Stroke::new(3.0_f32, ACC_2),
                            );
                        }
                        ui.painter().line_segment(
                            [r.left_bottom(), r.right_bottom()],
                            Stroke::new(1.0_f32, LINE),
                        );

                        // Numer kolejności
                        let num_rect = Rect::from_min_size(
                            Pos2::new(r.left() + 6.0, r.center().y - 9.0),
                            Vec2::new(22.0, 18.0),
                        );
                        ui.painter().rect_filled(num_rect, 0.0, class_color(st.class));
                        ui.painter().text(
                            num_rect.center(),
                            Align2::CENTER_CENTER,
                            format!("{}", k + 1),
                            FontId::monospace(FS_XS),
                            Color32::WHITE,
                        );

                        // Nazwa i wymiary
                        let title = format!(
                            "{}  ({}×{})",
                            st.name,
                            st.bbox_w.round() as i64,
                            st.bbox_h.round() as i64
                        );
                        ui.painter().text(
                            Pos2::new(r.left() + 34.0, r.top() + 11.0),
                            Align2::LEFT_CENTER,
                            title,
                            FontId::proportional(FS_SM),
                            if sel || is_dragging_me { TX } else { TX_2 },
                        );

                        // Podparcie + tag klasy + czy ręczne wejście
                        let sup_pct = (st.lead_in.edge_support * 100.0).round() as i32;
                        let mode_lbl = if st.lead_in.is_manual {
                            "ręczne"
                        } else if st.lead_in.is_plinth_offset {
                            "cokół 100mm"
                        } else {
                            "środek"
                        };
                        ui.painter().text(
                            Pos2::new(r.left() + 34.0, r.top() + 24.5),
                            Align2::LEFT_CENTER,
                            format!("{} · podp. {}% · {}", st.class.short_tag(), sup_pct, mode_lbl),
                            FontId::monospace(FS_XS),
                            support_color(st.lead_in.edge_support),
                        );

                        if resp.hovered() {
                            if cix.drag_order_idx.is_some() {
                                ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
                            } else {
                                ctx.set_cursor_icon(egui::CursorIcon::Grab);
                            }
                            ui_kit::set_hint(
                                &ctx,
                                "Chwyć i przeciągnij wiersz w górę/dół, aby zmienić kolejność cięcia",
                            );
                        }
                    }

                    // Obsługa Grab -> Move -> Drop z podświetloną linią wstawienia między wierszami
                    if let Some(from_idx) = cix.drag_order_idx {
                        ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
                        let ptr_y = ctx.pointer_interact_pos().map(|p| p.y);
                        let mut drop_slot = from_idx;
                        if let Some(py) = ptr_y {
                            drop_slot = n;
                            for (i, rr) in row_rects.iter().enumerate() {
                                if py < rr.center().y {
                                    drop_slot = i;
                                    break;
                                }
                            }
                            // Rysuj wyraźną poziomą linię wstawienia (ACC_2, 2.5 px) z trójkątnym znacznikiem po lewej
                            if !row_rects.is_empty() {
                                let line_y = if drop_slot < row_rects.len() {
                                    row_rects[drop_slot].top()
                                } else {
                                    row_rects.last().unwrap().bottom()
                                };
                                let x0 = row_rects[0].left();
                                let x1 = row_rects[0].right();
                                ui.painter().line_segment(
                                    [Pos2::new(x0, line_y), Pos2::new(x1, line_y)],
                                    Stroke::new(2.5_f32, ACC_2),
                                );
                                ui.painter().circle_filled(Pos2::new(x0 + 4.0, line_y), 3.5, ACC_2);
                            }
                        }

                        if !ctx.input(|i| i.pointer.primary_down()) {
                            cix.drag_order_idx = None;
                            if drop_slot != from_idx && drop_slot != from_idx + 1 {
                                if let Some(plan) = cix.plans.get_mut(&sheet_idx) {
                                    if from_idx < plan.order.len() {
                                        let moved = plan.order.remove(from_idx);
                                        let ins = if drop_slot > from_idx {
                                            (drop_slot - 1).min(plan.order.len())
                                        } else {
                                            drop_slot.min(plan.order.len())
                                        };
                                        plan.order.insert(ins, moved);
                                        cix.selected_step_idx = Some(ins);
                                    }
                                }
                                cix.reevaluate_sheet(sheet_idx, sheet, inputs, cfg);
                            }
                        }
                    }
                }
                CixLeftTab::Ops => {
                    if let Some(ops) = cix.ops_cache.get(&sheet_idx).cloned() {
                        // Ostrzeżenia (brak wiertła w tabeli)
                        if !ops.warnings.is_empty() {
                            Frame::NONE
                                .fill(Color32::from_rgb(48, 28, 22))
                                .stroke(Stroke::new(1.0_f32, WARN))
                                .inner_margin(Margin::same(6))
                                .show(ui, |ui| {
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "Ostrzeżenia ({})",
                                            ops.warnings.len()
                                        ))
                                        .size(FS_XS)
                                        .color(WARN)
                                        .strong(),
                                    );
                                    for w in ops.warnings.iter().take(8) {
                                        ui.label(egui::RichText::new(w).size(FS_XS).color(TX));
                                    }
                                });
                            ui.add_space(6.0);
                        }

                        draw_ops_section_hdr(
                            ui,
                            Icon::Drill,
                            &format!("Wiercenia B_GEO ({})", ops.drills.len()),
                        );
                        for d in &ops.drills {
                            draw_ops_row(
                                ui,
                                &format!("{}  ·  {}", d.op_id, d.tnm),
                                &format!("{}  ({:.0}, {:.0})", d.part_name, d.x, d.y),
                            );
                        }

                        if !ops.ref_geoms.is_empty() {
                            draw_ops_section_hdr(
                                ui,
                                Icon::Circle,
                                &format!("Sama geometria GEO bez operacji ({})", ops.ref_geoms.len()),
                            );
                        }

                        draw_ops_section_hdr(
                            ui,
                            Icon::Edit,
                            &format!("Rowki ROUTG CRC=5 CW ({})", ops.grooves.len()),
                        );
                        for g in &ops.grooves {
                            draw_ops_row(
                                ui,
                                &format!("{}  DP {:.1}", g.tnm, g.depth_mm),
                                &format!("{}  [{}]", g.part_name, g.layer),
                            );
                        }

                        draw_ops_section_hdr(
                            ui,
                            Icon::CutOrder,
                            &format!("Rozkrój ROUTG CRC=6 CCW ({})", ops.cutouts.len()),
                        );
                        for c in &ops.cutouts {
                            draw_ops_row(
                                ui,
                                &format!("#{}  [{}]  {}  DP {}", c.order_idx, c.part_code, c.tnm, c.dp),
                                &format!("{}  ({} odc.)", c.part_name, c.ccw_path.len().saturating_sub(1)),
                            );
                        }
                    }
                }
            }
        });
}

fn draw_ops_section_hdr(ui: &mut Ui, icon: Icon, title: &str) {
    let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 24.0), Sense::hover());
    ui.painter().rect_filled(r, 0.0, BG_2);
    ui.painter().line_segment([r.left_bottom(), r.right_bottom()], Stroke::new(1.0_f32, LINE));
    draw_icon(
        ui.painter(),
        icon,
        Rect::from_center_size(Pos2::new(r.left() + 14.0, r.center().y), Vec2::splat(11.5)),
        ACC_2,
    );
    ui.painter().text(
        Pos2::new(r.left() + 26.0, r.center().y),
        Align2::LEFT_CENTER,
        title,
        FontId::proportional(FS_XS),
        TX,
    );
}

fn draw_ops_row(ui: &mut Ui, top: &str, sub: &str) {
    let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 30.0), Sense::hover());
    ui.painter().line_segment([r.left_bottom(), r.right_bottom()], Stroke::new(1.0_f32, LINE));
    ui.painter().text(
        Pos2::new(r.left() + 10.0, r.top() + 10.0),
        Align2::LEFT_CENTER,
        top,
        FontId::monospace(FS_XS),
        TX,
    );
    ui.painter().text(
        Pos2::new(r.left() + 10.0, r.top() + 22.0),
        Align2::LEFT_CENTER,
        sub,
        FontId::proportional(FS_XS),
        TX_3,
    );
}

/// Rysuje dolny pasek w trybie `Rozkrój CIX`:
/// - po lewej: `Play/Pauza`, `Reset`, prędkość `1×/2×/4×`, suwak osi czasu symulacji,
/// - po prawej: `Eksport CIX` (ze split menu), `Start rozkroju` (ILS).
pub fn draw_cix_bottom_bar(
    ui: &mut Ui,
    cix: &mut CixCutState,
    result: Option<&NestResult>,
    inputs: &[NestInputPart],
    active_sheet_idx: usize,
    cfg: &AppConfig,
    status_msg: &mut Option<String>,
) -> egui::InnerResponse<()> {
    let ctx = ui.ctx().clone();
    let has_sheets = result.is_some_and(|r| !r.sheets.is_empty());
    let active_sheet = result.and_then(|r| r.sheets.get(active_sheet_idx));
    let n_parts = active_sheet.map(|s| s.placed.len()).unwrap_or(0);

    // Aktualizacja animacji symulacji
    let now = ctx.input(|i| i.time);
    if cix.sim_playing && n_parts > 0 {
        if let Some(prev) = cix.last_frame_time {
            let dt = (now - prev).clamp(0.0, 0.1) as f32;
            let total_secs = (n_parts as f32 * 0.95).max(2.0);
            cix.sim_t += (dt * cix.sim_speed) / total_secs;
            if cix.sim_t >= 1.0 {
                cix.sim_t = 1.0;
                cix.sim_playing = false;
            }
        }
        cix.last_frame_time = Some(now);
        ctx.request_repaint();
    } else {
        cix.last_frame_time = None;
    }

    // Spacja: Play/Pauza symulacji gdy brak fokusu w polu tekstowym
    if has_sheets && !ctx.wants_keyboard_input() && ctx.input(|i| i.key_pressed(Key::Space)) {
        if cix.sim_t >= 0.999 {
            cix.sim_t = 0.0;
        }
        cix.sim_playing = !cix.sim_playing;
    }

    egui::TopBottomPanel::bottom("nesting_bottom_controls")
        .exact_height(H_NEST_BAR)
        .frame(
            Frame::NONE
                .fill(BG_2)
                .stroke(Stroke::new(1.0_f32, LINE_2))
                .inner_margin(Margin::symmetric(12, 6)),
        )
        .show_inside(ui, |ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;

                // 1. Start rozkroju (optymalizacja ILS)
                if btn(
                    ui,
                    BtnSpec::new("cix_start_ils_btn", "Start rozkroju")
                        .icon(Icon::Play)
                        .variant(BtnVariant::Success)
                        .height(H_BAR_CTRL)
                        .min_width(142.0)
                        .enabled(has_sheets)
                        .disabled_reason("Najpierw ułóż arkusze w trybie Układanie")
                        .hint("Uruchom optymalizację kolejności cięcia i wejść ILS dla płyt"),
                )
                .clicked()
                {
                    if let Some(res) = result {
                        cix.recompute_all_sheets(res, inputs, cfg);
                        cix.sim_t = 0.0;
                        cix.sim_playing = false;
                        if let Some(p) = cix.plans.get(&active_sheet_idx) {
                            *status_msg = Some(format!(
                                "Rozkrój ILS ({}): koszt {:.1} → {:.1}, jazda {:.1} m ({:.0} ms)",
                                p.winning_start_name,
                                p.start_cost,
                                p.cost.total,
                                p.cost.total_travel_mm / 1000.0,
                                p.compute_ms
                            ));
                        }
                    }
                }

                // 2. Eksport CIX (zamiast Eksport DXF)
                let mut export_active_only = false;
                let exp_resp = split_button(
                    ui,
                    "cix_export_split",
                    BtnSpec::new("cix_export_main", "Eksport CIX")
                        .icon(Icon::Export)
                        .variant(BtnVariant::Primary)
                        .height(H_BAR_CTRL)
                        .min_width(124.0)
                        .enabled(has_sheets)
                        .disabled_reason("Najpierw ułóż arkusze w trybie Układanie")
                        .hint("Zapisz pliki Biesse .CIX dla wszystkich ułożonych płyt"),
                    has_sheets,
                    |m| {
                        if m.item(
                            Some(Icon::Sheet),
                            "Zapisz tylko aktywną płytę (.cix)",
                            "",
                            active_sheet.is_some(),
                        ) {
                            export_active_only = true;
                        }
                    },
                );
                if exp_resp.clicked() {
                    if let Some(res) = result {
                        if let Some(out) = cix.export_cix_dialog(res, inputs, cfg, None) {
                            match out {
                                Ok(msg) => *status_msg = Some(msg),
                                Err(err) => *status_msg = Some(err),
                            }
                        }
                    }
                } else if export_active_only {
                    if let Some(res) = result {
                        if let Some(out) =
                            cix.export_cix_dialog(res, inputs, cfg, Some(active_sheet_idx))
                        {
                            match out {
                                Ok(msg) => *status_msg = Some(msg),
                                Err(err) => *status_msg = Some(err),
                            }
                        }
                    }
                }

                // Separator pionowy
                let (sep_r, _) = ui.allocate_exact_size(Vec2::new(1.0, 22.0), Sense::hover());
                ui.painter().rect_filled(sep_r, 0.0, LINE_2);

                // 3. Lewa strona: Oś czasu symulacji
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;

                    let play_ico = if cix.sim_playing { Icon::Pause } else { Icon::Play };
                    if icon_btn(
                        ui,
                        "cix_sim_play_btn",
                        play_ico,
                        H_BAR_CTRL,
                        cix.sim_playing,
                        has_sheets,
                        Some("Odtwórz / zatrzymaj symulację rozkroju (Spacja)"),
                    )
                    .clicked()
                    {
                        if cix.sim_t >= 0.999 {
                            cix.sim_t = 0.0;
                        }
                        cix.sim_playing = !cix.sim_playing;
                    }

                    if icon_btn(
                        ui,
                        "cix_sim_rst_btn",
                        Icon::Reset,
                        H_BAR_CTRL,
                        false,
                        has_sheets,
                        Some("Cofnij symulację na początek"),
                    )
                    .clicked()
                    {
                        cix.sim_t = 0.0;
                        cix.sim_playing = false;
                    }

                    let mut spd_idx = if cix.sim_speed <= 1.5 {
                        0
                    } else if cix.sim_speed <= 3.0 {
                        1
                    } else {
                        2
                    };
                    if segmented(
                        ui,
                        "cix_sim_speed",
                        &[(None, "1×"), (None, "2×"), (None, "4×")],
                        &mut spd_idx,
                        H_BAR_CTRL,
                        None,
                    ) {
                        cix.sim_speed = match spd_idx {
                            0 => 1.0,
                            1 => 2.0,
                            _ => 4.0,
                        };
                    }

                    // Etykieta postępu k/N
                    let step_cur = if n_parts == 0 {
                        0
                    } else {
                        ((cix.sim_t * n_parts as f32).ceil() as usize).min(n_parts)
                    };
                    ui.label(
                        egui::RichText::new(format!("{step_cur}/{n_parts}"))
                            .font(FontId::monospace(FS_SM))
                            .color(TX_2),
                    );

                    // Suwak osi czasu rozciągnięty na wolną szerokość
                    let slider_w = (ui.available_width() - 8.0).max(80.0);
                    ui.scope(|ui| {
                        ui.spacing_mut().slider_width = slider_w;
                        let resp = ui.add_enabled(
                            has_sheets,
                            egui::Slider::new(&mut cix.sim_t, 0.0..=1.0)
                                .show_value(false)
                                .trailing_fill(true),
                        );
                        if resp.dragged() {
                            cix.sim_playing = false;
                        }
                        if resp.hovered() {
                            ui_kit::set_hint(
                                &ctx,
                                "Przeciągnij oś czasu, aby przejrzeć kolejność cięcia i stan płyty",
                            );
                        }
                    });
                });
            });
        })
}

/// Rysuje zawartość wysuwanej szuflady (`drawer_open`) w trybie `Rozkrój CIX`.
pub fn draw_cix_drawer_contents(
    ui: &mut Ui,
    cix: &mut CixCutState,
    result: Option<&NestResult>,
    inputs: &[NestInputPart],
    active_sheet_idx: usize,
    cfg: &mut AppConfig,
) -> bool {
    let mut cfg_changed = false;
    let def = AppConfig::default();

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 18.0;

        // Kolumna 1: Profil materiału / frezu
        ui.vertical(|ui| {
            ui.label(
                egui::RichText::new("MATERIAŁ I FREZ (BIESSE BSOLID)")
                    .size(FS_XS)
                    .color(TX_3)
                    .strong(),
            );
            ui.add_space(6.0);
            let cur_mat = CixMaterialPreset::from_ini_str(&cfg.cix_material_preset);
            let mut mat_idx = match cur_mat {
                CixMaterialPreset::Chipboard => 0,
                CixMaterialPreset::Mdf => 1,
            };
            if segmented(
                ui,
                "cix_drawer_mat_seg",
                &[(None, "Wiórowa (ACRON_Z2)"), (None, "MDF (ROZ-12X24-Z3)")],
                &mut mat_idx,
                26.0,
                None,
            ) {
                cfg.cix_material_preset = if mat_idx == 0 {
                    "chipboard".to_string()
                } else {
                    "mdf".to_string()
                };
                cfg_changed = true;
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Naddatek przelotowy DP:").size(FS_SM).color(TX_2));
                if cur_mat == CixMaterialPreset::Chipboard {
                    if num_field_f64(
                        ui,
                        "cix_chip_dp_f",
                        &mut cfg.cix_chip_dp,
                        0.0..=3.0,
                        0.05,
                        2,
                        "mm",
                        Some(def.cix_chip_dp),
                        74.0,
                        24.0,
                        true,
                    ) {
                        cfg_changed = true;
                    }
                } else if num_field_f64(
                    ui,
                    "cix_mdf_dp_f",
                    &mut cfg.cix_mdf_dp,
                    0.0..=3.0,
                    0.05,
                    2,
                    "mm",
                    Some(def.cix_mdf_dp),
                    74.0,
                    24.0,
                    true,
                ) {
                    cfg_changed = true;
                }
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Offset wejścia cokołu:").size(FS_SM).color(TX_2));
                if num_field_f64(
                    ui,
                    "cix_plinth_off_f",
                    &mut cfg.cix_plinth_offset_mm,
                    20.0..=300.0,
                    5.0,
                    0,
                    "mm",
                    Some(def.cix_plinth_offset_mm),
                    74.0,
                    24.0,
                    true,
                ) {
                    cfg_changed = true;
                }
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui
                    .checkbox(&mut cfg.cix_export_drills, "Wiercenia B_GEO (tylko pionowe)")
                    .on_hover_text("Formatki wyłącznie z otworami pionowymi (np. fronty) dostają operacje B_GEO; pozostałe otwory zapisywane są jako sama geometria GEO.")
                    .changed()
                {
                    cfg_changed = true;
                }
                if ui
                    .checkbox(&mut cfg.cix_export_grooves, "Rowki (CRC=5)")
                    .on_hover_text("Włącz generowanie operacji ROUTG CRC=5 CW dla rowków; gdy wyłączone, rowki zapisywane są jako sama geometria GEO.")
                    .changed()
                {
                    cfg_changed = true;
                }
            });
        });

        // Kolumna 2: Wagi ILS
        ui.vertical(|ui| {
            ui.label(
                egui::RichText::new("WAGI OPTYMALIZACJI ILS")
                    .size(FS_XS)
                    .color(TX_3)
                    .strong(),
            );
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Podparcie ×").size(FS_SM).color(TX_2));
                if num_field_f64(
                    ui,
                    "cix_w_sup",
                    &mut cfg.cix_ils_w_support,
                    0.25..=4.0,
                    0.25,
                    2,
                    "",
                    Some(def.cix_ils_w_support),
                    64.0,
                    24.0,
                    true,
                ) {
                    cfg_changed = true;
                }
                ui.label(egui::RichText::new("Kotwice ×").size(FS_SM).color(TX_2));
                if num_field_f64(
                    ui,
                    "cix_w_anc",
                    &mut cfg.cix_ils_w_anchor,
                    0.0..=4.0,
                    0.25,
                    2,
                    "",
                    Some(def.cix_ils_w_anchor),
                    64.0,
                    24.0,
                    true,
                ) {
                    cfg_changed = true;
                }
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Jazda jałowa ×").size(FS_SM).color(TX_2));
                if num_field_f64(
                    ui,
                    "cix_w_trv",
                    &mut cfg.cix_ils_w_travel,
                    0.25..=4.0,
                    0.25,
                    2,
                    "",
                    Some(def.cix_ils_w_travel),
                    64.0,
                    24.0,
                    true,
                ) {
                    cfg_changed = true;
                }
                let mut it_f = cfg.cix_ils_iterations as f64;
                ui.label(egui::RichText::new("Iteracje").size(FS_SM).color(TX_2));
                if num_field_f64(
                    ui,
                    "cix_ils_it",
                    &mut it_f,
                    60.0..=1200.0,
                    60.0,
                    0,
                    "",
                    Some(def.cix_ils_iterations as f64),
                    64.0,
                    24.0,
                    true,
                ) {
                    cfg.cix_ils_iterations = it_f.round() as usize;
                    cfg_changed = true;
                }
            });
        });

        // Kolumna 3: Statystyki aktywnej płyty
        ui.vertical(|ui| {
            ui.label(
                egui::RichText::new("STATYSTYKI ROZKROJU")
                    .size(FS_XS)
                    .color(TX_3)
                    .strong(),
            );
            ui.add_space(6.0);
            if let Some(p) = cix.plans.get(&active_sheet_idx) {
                let imp = if p.start_cost > 1e-6 {
                    (1.0 - p.cost.total / p.start_cost) * 100.0
                } else {
                    0.0
                };
                ui.label(
                    egui::RichText::new(format!(
                        "Start: {}  ·  koszt {:.1} → {:.1} (−{:.1}%)",
                        p.winning_start_name, p.start_cost, p.cost.total, imp
                    ))
                    .font(FontId::monospace(FS_XS))
                    .color(TX),
                );
                ui.label(
                    egui::RichText::new(format!(
                        "Jazda jałowa: {:.2} m  ·  zaakceptowane: {}/{}  ·  {:.0} ms",
                        p.cost.total_travel_mm / 1000.0,
                        p.accepted_moves,
                        p.total_iterations,
                        p.compute_ms
                    ))
                    .font(FontId::monospace(FS_XS))
                    .color(TX_2),
                );
            } else {
                ui.label(egui::RichText::new("Brak wyliczonego planu").size(FS_XS).color(TX_3));
            }
            ui.add_space(6.0);
            if btn(
                ui,
                BtnSpec::new("cix_reset_ov_btn", "Resetuj ręczne wejścia")
                    .icon(Icon::Reset)
                    .variant(BtnVariant::Ghost)
                    .height(24.0)
                    .enabled(
                        cix.overrides
                            .get(&active_sheet_idx)
                            .is_some_and(|o| !o.lead_ins.is_empty()),
                    )
                    .disabled_reason("Brak ręcznych korekt wejść na tej płycie"),
            )
            .clicked()
            {
                if let Some(ov) = cix.overrides.get_mut(&active_sheet_idx) {
                    ov.lead_ins.clear();
                }
                if let Some(sh) = result.and_then(|r| r.sheets.get(active_sheet_idx)) {
                    cix.reevaluate_sheet(active_sheet_idx, sh, inputs, cfg);
                }
            }
        });
    });

    if cfg_changed {
        if let Some(res) = result {
            cix.refresh_ops_cache(res, inputs, cfg);
            if let Some(sh) = res.sheets.get(active_sheet_idx) {
                cix.recompute_sheet(active_sheet_idx, sh, inputs, cfg);
            }
        }
    }

    cfg_changed
}

/// Rysuje nakładki rozkroju CIX na wspólnym płótnie arkusza oraz obsługuje ręczną edycję wejścia na płycie.
#[allow(clippy::too_many_arguments)]
pub fn draw_cix_canvas_overlays(
    ui: &mut Ui,
    painter: &egui::Painter,
    canvas_resp: &egui::Response,
    ptr_blocked: bool,
    cix: &mut CixCutState,
    sheet_idx: usize,
    sheet: &NestedSheet,
    inputs: &[NestInputPart],
    cfg: &AppConfig,
    ox: f32,
    oy_b: f32,
    scale: f32,
) {
    cix.ensure_plan_for_sheet(sheet_idx, sheet, inputs, cfg);
    let Some(plan) = cix.plans.get(&sheet_idx).cloned() else {
        return;
    };
    let n = plan.steps.len();
    if n == 0 {
        return;
    }

    let to_screen = |x: f64, y: f64| -> Pos2 {
        Pos2::new(ox + x as f32 * scale, oy_b - y as f32 * scale)
    };
    let to_world = |p: Pos2| -> (f64, f64) {
        (((p.x - ox) / scale) as f64, ((oy_b - p.y) / scale) as f64)
    };

    // Oblicz stan symulacji (ile formatek już wyciętych + aktywna formatka)
    let sim_active = cix.sim_playing || cix.sim_t > 0.0001;
    let sim_pos = cix.sim_t.clamp(0.0, 1.0) * n as f32;
    let cur_sim_k = (sim_pos.floor() as usize).min(n.saturating_sub(1));
    let cur_sim_frac = if cix.sim_t >= 0.999 {
        1.0
    } else {
        sim_pos - cur_sim_k as f32
    };

    // 1. Mapa cieplna kar (nakładana na szare formatki)
    if cix.show_heatmap {
        let max_pen = plan
            .steps
            .iter()
            .map(|s| s.support_penalty + s.anchor_penalty)
            .fold(1.0_f64, f64::max);
        for st in &plan.steps {
            let v = ((st.support_penalty + st.anchor_penalty) / max_pen).clamp(0.0, 1.0) as f32;
            // Skala cieplna: chłodna zieleń/turkus (0.0) -> bursztyn (0.5) -> intensywna czerwień (1.0)
            let (r, g, b) = if v < 0.5 {
                let k = v * 2.0;
                (
                    (42.0 + k * 188.0) as u8,
                    (165.0 + k * 10.0) as u8,
                    (110.0 - k * 65.0) as u8,
                )
            } else {
                let k = (v - 0.5) * 2.0;
                (
                    (230.0 + k * 15.0) as u8,
                    (175.0 - k * 125.0) as u8,
                    (45.0 - k * 10.0) as u8,
                )
            };
            let fill = Color32::from_rgba_unmultiplied(r, g, b, 175);
            let pts: Vec<Pos2> = st.ccw_contour.iter().map(|p| to_screen(p[0], p[1])).collect();
            if pts.len() >= 3 {
                painter.add(Shape::convex_polygon(pts, fill, Stroke::NONE));
            }
            let c = to_screen(
                0.5 * (st.bbox_min[0] + st.bbox_max[0]),
                0.5 * (st.bbox_min[1] + st.bbox_max[1]),
            );
            let y_off = if cix.show_order_numbers { 16.0 } else { 0.0 };
            painter.text(
                Pos2::new(c.x, c.y + y_off),
                Align2::CENTER_CENTER,
                format!("{:.1}", st.support_penalty + st.anchor_penalty),
                FontId::monospace(FS_XS),
                Color32::WHITE,
            );
        }
    }

    // 2. Przyciemnienie już wyciętych formatek podczas symulacji
    if sim_active {
        let done_count = if cix.sim_t >= 0.999 { n } else { cur_sim_k };
        for st in plan.steps.iter().take(done_count) {
            let pts: Vec<Pos2> = st.ccw_contour.iter().map(|p| to_screen(p[0], p[1])).collect();
            if pts.len() >= 3 {
                painter.add(Shape::convex_polygon(
                    pts,
                    Color32::from_rgba_unmultiplied(10, 10, 12, 190),
                    Stroke::new(1.0_f32, Color32::from_rgb(75, 75, 80)),
                ));
            }
        }
    }

    // 3. Jazda jałowa: zaczyna się od 1. formatki (START_POINT #1 -> #2 -> ... -> #N, bez linii od rogu (0,0)!)
    if cix.show_rapids && n >= 2 {
        let limit = if sim_active {
            (cur_sim_k + 1).min(n)
        } else {
            n
        };
        let mut prev = to_screen(plan.steps[0].lead_in.start[0], plan.steps[0].lead_in.start[1]);
        for st in plan.steps.iter().take(limit).skip(1) {
            let next = to_screen(st.lead_in.start[0], st.lead_in.start[1]);
            draw_dashed_line(
                painter,
                prev,
                next,
                7.0,
                5.0,
                Stroke::new(1.2_f32, Color32::from_rgba_unmultiplied(214, 162, 74, 150)),
            );
            prev = next;
        }
    }

    // 4. Widok trzymania arkusza (podparcie krawędzi):
    //    Rysowany WEWNĄTRZ formatki przy jej krawędzi, stałą grubością w px (nie skaluje się z zoomem),
    //    podzielony na wyraźne segmenty z przerwami, żeby linie sąsiednich formatek nigdy się nie nakładały.
    if cix.show_support {
        let done_count = if sim_active {
            if cix.sim_t >= 0.999 { n } else { cur_sim_k }
        } else {
            0
        };
        let stroke_w = 5.0_f32;
        let inset_px = 4.5_f32;
        let corner_pad_px = 5.5_f32;
        let seg_gap_px = 2.6_f32;

        for (k, st) in plan.steps.iter().enumerate() {
            // Podczas symulacji pokazuj podparcie bieżącej i zaznaczonej formatki (lub wszystkich gdy sim nie działa)
            if sim_active && k < done_count {
                continue;
            }
            if let Some(sel_k) = cix.selected_step_idx {
                if !sim_active && k != sel_k {
                    // Dla pozostałych formatek rysujemy nieco cieńsze/przygaszone, a dla zaznaczonej pełne
                }
            }
            let is_focus = if sim_active {
                k == cur_sim_k
            } else {
                cix.selected_step_idx.is_none_or(|sk| sk == k)
            };
            let alpha: u8 = if is_focus { 235 } else { 115 };

            for e in &st.edges_support {
                let m = e.samples.len();
                if m == 0 || e.len_mm < 1e-3 {
                    continue;
                }
                let sp0 = to_screen(e.p0[0], e.p0[1]);
                let sp1 = to_screen(e.p1[0], e.p1[1]);
                let dv = sp1 - sp0;
                let edge_px = dv.length();
                if edge_px < corner_pad_px * 2.0 + 4.0 {
                    continue;
                }
                let dir = dv / edge_px;
                // Kontur w świecie (Y w górę) jest CCW -> w przestrzeni ekranu (Y w dół) jest CW,
                // więc wektor normalny DO WEWNĄTRZ formatki to (dir.y, -dir.x) -> sprawdzamy:
                // dla dolnej krawędzi świata (dir = (+1, 0)) wnętrze ekranu jest W GÓRĘ (0, -1) => (dir.y, -dir.x) = (0, -1)!
                let inward = Vec2::new(dir.y, -dir.x);
                let usable_px = edge_px - corner_pad_px * 2.0;
                let start_base = sp0 + dir * corner_pad_px + inward * inset_px;

                let step_px = usable_px / m as f32;
                let half_gap = (seg_gap_px * 0.5).min(step_px * 0.25);

                for (si, &val) in e.samples.iter().enumerate() {
                    let s0 = si as f32 * step_px + half_gap;
                    let s1 = (si + 1) as f32 * step_px - half_gap;
                    if s1 <= s0 + 0.5 {
                        continue;
                    }
                    let a = start_base + dir * s0;
                    let b = start_base + dir * s1;
                    let base_col = if val >= 0.8 {
                        OK
                    } else if val >= 0.3 {
                        WARN
                    } else {
                        BAD
                    };
                    let col = Color32::from_rgba_unmultiplied(
                        base_col.r(),
                        base_col.g(),
                        base_col.b(),
                        alpha,
                    );
                    painter.line_segment([a, b], Stroke::new(stroke_w, col));
                }
            }
        }
    }

    // 5a. Podgląd pierwszej i ostatniej linii cięcia + punktu wejścia START_POINT (niezależny od numerów)
    if cix.show_leadins {
        for (k, st) in plan.steps.iter().enumerate() {
            let is_sel = cix.selected_step_idx == Some(k);
            let pts = &st.lead_in.path_pts;
            if pts.len() >= 2 {
                // Ostatni odcinek odcinający (powrót do START_POINT) zaznaczony na WARN
                let last_a = to_screen(pts[pts.len() - 2][0], pts[pts.len() - 2][1]);
                let last_b = to_screen(pts[pts.len() - 1][0], pts[pts.len() - 1][1]);
                painter.line_segment(
                    [last_a, last_b],
                    Stroke::new(if is_sel { 3.0_f32 } else { 2.0_f32 }, WARN),
                );
                // Pierwszy odcinek wejściowy na ACC_2
                let first_a = to_screen(pts[0][0], pts[0][1]);
                let first_b = to_screen(pts[1][0], pts[1][1]);
                painter.line_segment(
                    [first_a, first_b],
                    Stroke::new(if is_sel { 2.6_f32 } else { 1.6_f32 }, ACC_2),
                );
            }

            // Kropka START_POINT
            let sp = to_screen(st.lead_in.start[0], st.lead_in.start[1]);
            let dot_col = if st.lead_in.is_manual { WARN } else { ACC_2 };
            painter.circle_filled(sp, if is_sel { 5.5 } else { 4.2 }, dot_col);
            painter.circle_stroke(sp, if is_sel { 5.5 } else { 4.2 }, Stroke::new(1.2_f32, BG_0));
        }
    }

    // 5b. Numery kolejności (1..N) w środku formatki (niezależne od linii wejścia/wyjścia)
    if cix.show_order_numbers {
        for (k, st) in plan.steps.iter().enumerate() {
            let is_sel = cix.selected_step_idx == Some(k);
            let c = to_screen(
                0.5 * (st.bbox_min[0] + st.bbox_max[0]),
                0.5 * (st.bbox_min[1] + st.bbox_max[1]),
            );
            let badge = Rect::from_center_size(c, Vec2::new(24.0, 18.0));
            painter.rect_filled(badge, 0.0, class_color(st.class));
            if is_sel {
                painter.rect_stroke(badge, 0.0, Stroke::new(1.5_f32, Color32::WHITE), StrokeKind::Outside);
            }
            painter.text(
                badge.center(),
                Align2::CENTER_CENTER,
                format!("{}", k + 1),
                FontId::monospace(FS_SM),
                Color32::WHITE,
            );
        }
    }

    // 6. Animacja głowicy freza podczas symulacji (zaczyna bezpośrednio od START_POINT #1)
    if sim_active && cix.sim_t < 0.999 {
        let st = &plan.steps[cur_sim_k];
        let prev_pt = if cur_sim_k == 0 {
            st.lead_in.start
        } else {
            plan.steps[cur_sim_k - 1].lead_in.start
        };
        let head = if cur_sim_frac < 0.25 {
            let g = (cur_sim_frac / 0.25) as f64;
            to_screen(
                prev_pt[0] + (st.lead_in.start[0] - prev_pt[0]) * g,
                prev_pt[1] + (st.lead_in.start[1] - prev_pt[1]) * g,
            )
        } else {
            let g = ((cur_sim_frac - 0.25) / 0.75).clamp(0.0, 1.0) as f64;
            let total_len: f64 = st.lead_in.seg_lengths.iter().sum::<f64>().max(1.0);
            let mut rem = g * total_len;
            let mut cur_p = st.lead_in.path_pts[0];
            let mut drawn = vec![to_screen(cur_p[0], cur_p[1])];
            for (j, &seg_len) in st.lead_in.seg_lengths.iter().enumerate() {
                let a = st.lead_in.path_pts[j];
                let b = st.lead_in.path_pts[j + 1];
                if rem >= seg_len {
                    cur_p = b;
                    drawn.push(to_screen(b[0], b[1]));
                    rem -= seg_len;
                } else {
                    let frac = (rem / seg_len.max(1e-6)).clamp(0.0, 1.0);
                    cur_p = [a[0] + (b[0] - a[0]) * frac, a[1] + (b[1] - a[1]) * frac];
                    drawn.push(to_screen(cur_p[0], cur_p[1]));
                    break;
                }
            }
            if drawn.len() >= 2 {
                painter.add(Shape::line(drawn, Stroke::new(3.0_f32, Color32::from_rgb(255, 154, 60))));
            }
            to_screen(cur_p[0], cur_p[1])
        };
        painter.circle_filled(head, 9.0, Color32::from_rgba_unmultiplied(255, 154, 60, 75));
        painter.circle_filled(head, 4.0, Color32::WHITE);
    }

    // 7. Tryb ręcznej edycji wejścia bezpośrednio na płycie
    if cix.lead_in_edit_mode && !ptr_blocked {
        if let Some(ptr) = canvas_resp.hover_pos() {
            let (wx, wy) = to_world(ptr);
            // Znajdź formatkę pod kursorem (lub najbliższą w promieniu 25 mm)
            let mut hit_k: Option<usize> = None;
            for (k, st) in plan.steps.iter().enumerate() {
                let pad = 18.0;
                if wx >= st.bbox_min[0] - pad
                    && wx <= st.bbox_max[0] + pad
                    && wy >= st.bbox_min[1] - pad
                    && wy <= st.bbox_max[1] + pad
                {
                    hit_k = Some(k);
                    break;
                }
            }
            if let Some(k) = hit_k {
                let st = &plan.steps[k];
                if let Some(ov) = project_cursor_to_lead_in(st, wx, wy, cfg.cix_plinth_offset_mm) {
                    let pts = &st.ccw_contour;
                    let a = pts[ov.edge_idx];
                    let b = pts[(ov.edge_idx + 1) % pts.len()];
                    let preview = to_screen(a[0] + (b[0] - a[0]) * ov.t, a[1] + (b[1] - a[1]) * ov.t);
                    painter.line_segment(
                        [to_screen(a[0], a[1]), to_screen(b[0], b[1])],
                        Stroke::new(3.0_f32, Color32::from_rgba_unmultiplied(20, 168, 212, 160)),
                    );
                    painter.circle_filled(preview, 6.0, WARN);
                    painter.circle_stroke(preview, 6.0, Stroke::new(1.5_f32, Color32::WHITE));

                    ui_kit::set_hint(
                        ui.ctx(),
                        "Tryb edycji wejścia: kliknij lub przeciągnij po krawędzi formatki (snap: środek / 100 mm) · Esc = wyjście",
                    );

                    if canvas_resp.clicked() || canvas_resp.dragged_by(egui::PointerButton::Primary)
                    {
                        cix.overrides
                            .entry(sheet_idx)
                            .or_default()
                            .lead_ins
                            .insert(st.inst_idx, ov);
                        cix.selected_step_idx = Some(k);
                        cix.reevaluate_sheet(sheet_idx, sheet, inputs, cfg);
                    }
                }
            }
        }
        if ui.input(|i| i.key_pressed(Key::Escape)) {
            cix.lead_in_edit_mode = false;
        }
    } else if !ptr_blocked {
        // 8. Tooltip technologiczny rozkroju CIX po najechaniu na formatkę (zamiast tooltipu nestingu)
        if let Some(ptr) = canvas_resp.hover_pos() {
            let (wx, wy) = to_world(ptr);
            let hit_k = plan.steps.iter().enumerate().find_map(|(k, st)| {
                if wx >= st.bbox_min[0]
                    && wx <= st.bbox_max[0]
                    && wy >= st.bbox_min[1]
                    && wy <= st.bbox_max[1]
                {
                    Some(k)
                } else {
                    None
                }
            });
            if let Some(k) = hit_k {
                let st = &plan.steps[k];
                let mode_lbl = if st.lead_in.is_manual {
                    "ręczne"
                } else if st.lead_in.is_plinth_offset {
                    "cokół (offset 100 mm)"
                } else {
                    "środek krawędzi"
                };
                let first_seg = st.lead_in.seg_lengths.first().copied().unwrap_or(0.0);
                let last_seg = st.lead_in.seg_lengths.last().copied().unwrap_or(0.0);
                let tip = format!(
                    "#{}  {}  ({:.0}×{:.0} mm)  ·  {}\n\
                     Podparcie krawędzi wejścia: {:.0}%  ·  niepodparty obwód: {:.0}%\n\
                     Wejście: ({:.0}, {:.0}) mm  [{}]  ·  odc. 1: {:.0} mm  /  ost.: {:.0} mm\n\
                     Kara: {:.1} (kotwica: {:.1})  ·  dojazd jałowy: {:.0} mm",
                    k + 1,
                    st.name,
                    st.bbox_w,
                    st.bbox_h,
                    st.class.label(),
                    st.lead_in.edge_support * 100.0,
                    st.unsupported_ratio * 100.0,
                    st.lead_in.start[0],
                    st.lead_in.start[1],
                    mode_lbl,
                    first_seg,
                    last_seg,
                    st.support_penalty + st.anchor_penalty,
                    st.anchor_penalty,
                    st.rapid_travel_mm,
                );
                draw_cix_tooltip(painter, ptr + Vec2::new(14.0, 14.0), &tip);
            }
        }
    }
}

fn draw_cix_tooltip(painter: &egui::Painter, pos: Pos2, text: &str) {
    let galley = painter.layout_no_wrap(text.to_string(), FontId::monospace(FS_XS), TX);
    let pad = Vec2::new(8.0, 6.0);
    let rect = Rect::from_min_size(pos, galley.size() + pad * 2.0);
    painter.rect_filled(rect, 0.0, Color32::from_rgba_unmultiplied(14, 16, 19, 238));
    painter.rect_stroke(rect, 0.0, Stroke::new(1.0_f32, ACC_2), StrokeKind::Inside);
    painter.galley(rect.min + pad, galley, TX);
}

/// Rysuje kwadratowe ikony widoków (`28×28`) w prawym dolnym rogu płótna dla podtrybu `Rozkrój CIX`.
pub fn draw_cix_corner_buttons(
    ui: &mut Ui,
    painter: &egui::Painter,
    rect: Rect,
    fit_y: f32,
    zoom: f32,
    cix: &mut CixCutState,
) -> (Rect, bool) {
    let mut want_reset_cam = false;
    let items: [(&str, Icon, bool, &str, u8); 7] = [
        (
            "cix_v_order",
            Icon::CutOrder,
            cix.show_order_numbers,
            "Pokaż / ukryj numery kolejności cięcia (1..N)",
            0,
        ),
        (
            "cix_v_leadins",
            Icon::Swap,
            cix.show_leadins,
            "Pokaż / ukryj punkty wejścia oraz pierwszą (niebieską) i ostatnią (bursztynową) linię cięcia",
            1,
        ),
        (
            "cix_v_sup",
            Icon::SupportEdge,
            cix.show_support,
            "Widok trzymania arkusza (podparcie krawędzi wewnątrz formatki)",
            2,
        ),
        (
            "cix_v_heat",
            Icon::Heatmap,
            cix.show_heatmap,
            "Mapa cieplna kar (ryzyko braku podparcia i przedwczesnego cięcia kotwic)",
            3,
        ),
        (
            "cix_v_rapid",
            Icon::RapidPath,
            cix.show_rapids,
            "Pokaż / ukryj jazdę jałową freza między formatkami (od #1 do #N)",
            4,
        ),
        (
            "cix_v_edit_li",
            Icon::LeadInEdit,
            cix.lead_in_edit_mode,
            "Tryb ręcznej zmiany punktu wejścia bezpośrednio na krawędzi formatki (Esc = wyjście)",
            5,
        ),
        (
            "cix_v_fit",
            Icon::Fit,
            false,
            "Dopasuj widok arkusza (klawisz F)",
            6,
        ),
    ];

    let mut union = Rect::NOTHING;
    for (idx, (id, ico, active, tip, kind)) in items.iter().enumerate() {
        let rev = (items.len() - 1 - idx) as f32;
        let b_rect = Rect::from_min_size(
            Pos2::new(rect.right() - 38.0 - rev * 30.0, fit_y),
            Vec2::splat(28.0),
        );
        union = if union == Rect::NOTHING {
            b_rect
        } else {
            union.union(b_rect)
        };
        let resp = ui
            .interact(b_rect, egui::Id::new(*id), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(*tip);
        let bg = if *active {
            BG_PRI
        } else if resp.hovered() {
            BG_3
        } else {
            BG_2
        };
        let bd = if *active || resp.hovered() {
            ACC_2
        } else {
            LINE_2
        };
        let fg = if *active {
            PRI_TX
        } else if resp.hovered() {
            TX
        } else {
            TX_2
        };
        painter.rect_filled(b_rect, 0.0, bg);
        painter.rect_stroke(b_rect, 0.0, Stroke::new(1.0_f32, bd), StrokeKind::Inside);
        draw_icon(
            painter,
            *ico,
            Rect::from_center_size(b_rect.center(), Vec2::splat(13.5)),
            fg,
        );
        if resp.clicked() {
            match kind {
                0 => cix.show_order_numbers = !cix.show_order_numbers,
                1 => cix.show_leadins = !cix.show_leadins,
                2 => cix.show_support = !cix.show_support,
                3 => cix.show_heatmap = !cix.show_heatmap,
                4 => cix.show_rapids = !cix.show_rapids,
                5 => cix.lead_in_edit_mode = !cix.lead_in_edit_mode,
                _ => want_reset_cam = true,
            }
        }
    }

    // Etykieta % zoomu na lewo od kwadratowych ikon
    let pct_rect = Rect::from_min_size(
        Pos2::new(union.left() - 50.0, fit_y),
        Vec2::new(46.0, 28.0),
    );
    union = union.union(pct_rect);
    painter.rect_filled(pct_rect, 0.0, BG_2);
    painter.rect_stroke(pct_rect, 0.0, Stroke::new(1.0_f32, LINE_2), StrokeKind::Inside);
    painter.text(
        pct_rect.center(),
        Align2::CENTER_CENTER,
        format!("{}%", (zoom * 100.0).round() as i32),
        FontId::monospace(FS_XS),
        TX_2,
    );

    (union, want_reset_cam)
}

fn draw_dashed_line(
    painter: &egui::Painter,
    a: Pos2,
    b: Pos2,
    dash: f32,
    gap: f32,
    stroke: Stroke,
) {
    let v = b - a;
    let len = v.length();
    if len < 1.0 {
        return;
    }
    let dir = v / len;
    let step = dash + gap;
    let mut d = 0.0_f32;
    while d < len {
        let p0 = a + dir * d;
        let p1 = a + dir * (d + dash).min(len);
        painter.line_segment([p0, p1], stroke);
        d += step;
    }
}
