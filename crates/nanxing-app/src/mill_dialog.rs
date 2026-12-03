use crate::theme::*;
use crate::ui_kit::{Icon, draw_icon};
use egui::{
    Align, Align2, Color32, CornerRadius, FontId, Frame, Id, Key, Layout, Margin, Order, Pos2,
    Rect, RichText, ScrollArea, Sense, Shape, Stroke, StrokeKind, Vec2,
};
use nanxing_core::clamps::op_bbox_mm;
use nanxing_core::config::AppConfig;
use nanxing_core::format_num;
use nanxing_core::mill_planner::{MillPass, plan_operation_passes, tessellate_open_chain};
use nanxing_core::model::{
    MillOffsetSide, MillPathConfig, MillStrategy, Operation, PanelProgram, tessellate_loop,
};

const DLG_BG: Color32 = Color32::from_rgb(18, 19, 21);
const DLG_HDR: Color32 = Color32::from_rgb(24, 26, 28);
const DLG_BORDER: Color32 = Color32::from_rgb(54, 58, 62);
const CLOSE_HOV: Color32 = Color32::from_rgb(163, 50, 43);

const COL_F5_PATH: Color32 = Color32::from_rgb(38, 206, 248); // Górne wrzeciono ATC (dociska z PRAWEJ)
const COL_F6_PATH: Color32 = Color32::from_rgb(206, 132, 252); // Dolne wrzeciono Ø12 (dociska z LEWEJ)
const COL_SAWDUST: Color32 = Color32::from_rgb(228, 194, 74); // Kieszeń na trociny (Pocket=1)

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MillEditorAction {
    None,
    ChangedLive,
    Saved,
    Cancelled,
}

#[derive(Default)]
pub struct MillEditorState {
    pub open_op_idx: Option<usize>,
    pub zoom: f32,
    pub pan: Vec2,
    snapshot: Option<MillPathConfig>,
}

impl MillEditorState {
    pub fn is_open(&self) -> bool {
        self.open_op_idx.is_some()
    }

    pub fn open_for(&mut self, op_idx: usize, panel: &PanelProgram) {
        let Some(op) = panel.operations.get(op_idx) else {
            return;
        };
        let Some(cfg) = get_mill_config(op) else {
            return;
        };
        self.snapshot = Some(cfg.clone());
        self.open_op_idx = Some(op_idx);
        self.zoom = 1.0;
        self.pan = Vec2::ZERO;
    }

    pub fn close(&mut self) {
        self.open_op_idx = None;
        self.snapshot = None;
    }

    pub fn draw(
        &mut self,
        ctx: &egui::Context,
        panel: &mut PanelProgram,
        app_cfg: &AppConfig,
    ) -> MillEditorAction {
        let Some(op_idx) = self.open_op_idx else {
            return MillEditorAction::None;
        };
        if op_idx >= panel.operations.len() {
            self.close();
            return MillEditorAction::None;
        }

        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            if let (Some(snap), Some(op_mut)) =
                (self.snapshot.clone(), panel.operations.get_mut(op_idx))
            {
                if let Some(dst) = get_mill_config_mut(op_mut) {
                    *dst = snap;
                }
            }
            self.close();
            return MillEditorAction::Cancelled;
        }

        let op_clone = panel.operations[op_idx].clone();
        let Some(mut edit_cfg) = get_mill_config(&op_clone).cloned() else {
            self.close();
            return MillEditorAction::None;
        };
        let before_cfg = edit_cfg.clone();

        let passes = plan_operation_passes(
            &op_clone,
            panel,
            app_cfg.top_router_dia,
            app_cfg.bottom_spindle_dia,
            app_cfg.saw_blade_thickness,
            app_cfg.max_saw_groove_width,
        );

        // Przyciemnione tło modalne
        let screen_rect = ctx.screen_rect();
        let mut backdrop_click_pos: Option<Pos2> = None;
        egui::Area::new(Id::new("mill_editor_backdrop"))
            .order(Order::Foreground)
            .fixed_pos(screen_rect.min)
            .show(ctx, |ui| {
                let (bg_r, bg_resp) = ui.allocate_exact_size(screen_rect.size(), Sense::click());
                ui.painter().rect_filled(
                    bg_r,
                    0.0_f32,
                    Color32::from_rgba_unmultiplied(0, 0, 0, 165),
                );
                if bg_resp.clicked() {
                    backdrop_click_pos = bg_resp.interact_pointer_pos();
                }
            });

        const DLG_W: f32 = 910.0;
        const HDR_H: f32 = 34.0;
        const BODY_H: f32 = 476.0;
        const FTR_H: f32 = 46.0;
        const CANVAS_W: f32 = 556.0;
        const CTRL_W: f32 = DLG_W - CANVAS_W;

        let mut modal_rect = Rect::NOTHING;
        let mut do_save_close = false;
        let mut do_cancel = false;
        let mut do_reset_auto = false;

        let op_title = op_kind_heading(&op_clone, op_idx);

        egui::Area::new(Id::new("mill_editor_modal"))
            .order(Order::Tooltip)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                let frame_resp = Frame::NONE
                    .fill(DLG_BG)
                    .stroke(Stroke::new(1.0_f32, DLG_BORDER))
                    .show(ui, |ui| {
                        ui.set_width(DLG_W);
                        ui.spacing_mut().item_spacing = Vec2::ZERO;

                        // ── 1. Nagłówek ──
                        let (hdr_rect, _) =
                            ui.allocate_exact_size(Vec2::new(DLG_W, HDR_H), Sense::hover());
                        ui.painter().rect_filled(hdr_rect, 0.0_f32, DLG_HDR);
                        ui.painter().line_segment(
                            [hdr_rect.left_bottom(), hdr_rect.right_bottom()],
                            Stroke::new(1.0_f32, LINE),
                        );
                        ui.painter().text(
                            Pos2::new(hdr_rect.left() + 14.0_f32, hdr_rect.center().y),
                            Align2::LEFT_CENTER,
                            format!("Edytor ścieżki frezowania  ·  {op_title}"),
                            FontId::proportional(12.5_f32),
                            TX,
                        );

                        let close_rect = Rect::from_min_size(
                            Pos2::new(hdr_rect.right() - 34.0_f32, hdr_rect.top() + 4.0_f32),
                            Vec2::new(28.0_f32, 26.0_f32),
                        );
                        let close_resp = ui
                            .interact(close_rect, Id::new("mill_dlg_close_x"), Sense::click())
                            .on_hover_cursor(egui::CursorIcon::PointingHand);
                        if close_resp.hovered() {
                            ui.painter().rect_filled(close_rect, 0.0_f32, CLOSE_HOV);
                        }
                        draw_icon(
                            ui.painter(),
                            Icon::Close,
                            Rect::from_center_size(close_rect.center(), Vec2::new(11.0_f32, 11.0_f32)),
                            if close_resp.hovered() {
                                Color32::WHITE
                            } else {
                                TX_2
                            },
                        );
                        if close_resp.clicked() {
                            do_cancel = true;
                        }

                        // ── 2. Korpus: Lewe okno przybliżenia CAD + Prawy panel parametrów ──
                        ui.allocate_ui_with_layout(
                            Vec2::new(DLG_W, BODY_H),
                            Layout::left_to_right(Align::TOP),
                            |ui| {
                                ui.spacing_mut().item_spacing = Vec2::ZERO;

                                // Lewa strona: Przybliżony rysunek ścieżki freza
                                ui.allocate_ui_with_layout(
                                    Vec2::new(CANVAS_W, BODY_H),
                                    Layout::top_down(Align::LEFT),
                                    |ui| {
                                        draw_zoomed_mill_canvas(
                                            ui,
                                            Vec2::new(CANVAS_W, BODY_H),
                                            panel,
                                            &op_clone,
                                            &passes,
                                            &mut self.zoom,
                                            &mut self.pan,
                                        );
                                    },
                                );

                                // Pionowa linia podziału
                                let (vline, _) =
                                    ui.allocate_exact_size(Vec2::new(1.0_f32, BODY_H), Sense::hover());
                                ui.painter().line_segment(
                                    [vline.left_top(), vline.left_bottom()],
                                    Stroke::new(1.0_f32, LINE),
                                );

                                // Prawa strona: Proste parametry sterujące ścieżką na żywo
                                ui.allocate_ui_with_layout(
                                    Vec2::new(CTRL_W - 1.0_f32, BODY_H),
                                    Layout::top_down(Align::LEFT),
                                    |ui| {
                                        draw_mill_controls_panel(
                                            ui,
                                            CTRL_W - 1.0_f32,
                                            BODY_H,
                                            &op_clone,
                                            &passes,
                                            app_cfg,
                                            &mut edit_cfg,
                                        );
                                    },
                                );
                            },
                        );

                        // ── 3. Stopka ──
                        let (fline, _) =
                            ui.allocate_exact_size(Vec2::new(DLG_W, 1.0_f32), Sense::hover());
                        ui.painter().line_segment(
                            [fline.left_top(), fline.right_top()],
                            Stroke::new(1.0_f32, LINE),
                        );

                        Frame::NONE
                            .fill(BG_2)
                            .inner_margin(Margin::symmetric(14, 9))
                            .show(ui, |ui| {
                                ui.set_width(DLG_W - 28.0_f32);
                                ui.set_height(FTR_H - 19.0_f32);
                                ui.horizontal_centered(|ui| {
                                    if dlg_btn(ui, "Przywróć auto", 118.0_f32, false).clicked() {
                                        do_reset_auto = true;
                                    }
                                    ui.add_space(10.0_f32);
                                    ui.label(
                                        RichText::new(
                                            "Rolka: przybliż · Przeciągnij: przesuń · F5 dociska z prawej, F6 dociska z lewej",
                                        )
                                        .size(10.0_f32)
                                        .color(TX_3),
                                    );

                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        ui.spacing_mut().item_spacing.x = 8.0_f32;
                                        if dlg_btn(ui, "Zastosuj", 92.0_f32, true).clicked() {
                                            do_save_close = true;
                                        }
                                        if dlg_btn(ui, "Anuluj", 82.0_f32, false).clicked() {
                                            do_cancel = true;
                                        }
                                    });
                                });
                            });
                    });
                modal_rect = frame_resp.response.rect;
            });

        if let Some(click_pos) = backdrop_click_pos {
            if !modal_rect.contains(click_pos) {
                do_save_close = true;
            }
        }

        if do_reset_auto {
            edit_cfg = MillPathConfig::with_lead(app_cfg.mill_lead_ext_mm);
        }

        if do_cancel {
            if let (Some(snap), Some(op_mut)) =
                (self.snapshot.clone(), panel.operations.get_mut(op_idx))
            {
                if let Some(dst) = get_mill_config_mut(op_mut) {
                    *dst = snap;
                }
            }
            self.close();
            return MillEditorAction::Cancelled;
        }

        let mut changed = false;
        if edit_cfg != before_cfg {
            if let Some(op_mut) = panel.operations.get_mut(op_idx) {
                if let Some(dst) = get_mill_config_mut(op_mut) {
                    *dst = edit_cfg;
                    changed = true;
                }
            }
        }

        if do_save_close {
            self.close();
            return MillEditorAction::Saved;
        }

        if changed {
            MillEditorAction::ChangedLive
        } else {
            MillEditorAction::None
        }
    }
}

fn get_mill_config(op: &Operation) -> Option<&MillPathConfig> {
    match op {
        Operation::Groove { mill_config, .. }
        | Operation::MillPocket { mill_config, .. }
        | Operation::ContourCut { mill_config, .. } => Some(mill_config),
        _ => None,
    }
}

fn get_mill_config_mut(op: &mut Operation) -> Option<&mut MillPathConfig> {
    match op {
        Operation::Groove { mill_config, .. }
        | Operation::MillPocket { mill_config, .. }
        | Operation::ContourCut { mill_config, .. } => Some(mill_config),
        _ => None,
    }
}

fn op_kind_heading(op: &Operation, idx: usize) -> String {
    let n_tag = format!("N{:03}", (idx + 1) * 10);
    match op {
        Operation::Groove {
            width,
            depth,
            is_rabbet,
            ..
        } => {
            let kind = if *is_rabbet { "WRĘG FREZEM" } else { "NUTA FREZEM" };
            format!(
                "{n_tag} · {kind} (szer. {} × gł. {} mm)",
                format_num(*width),
                format_num(*depth)
            )
        }
        Operation::MillPocket {
            depth,
            is_through,
            circle,
            ..
        } => {
            if let Some((_, _, dia)) = *circle {
                format!(
                    "{n_tag} · OTWÓR FREZOWANY Ø{} ({})",
                    format_num(dia),
                    if *is_through {
                        "przelot".to_string()
                    } else {
                        format!("gł. {} mm", format_num(*depth))
                    }
                )
            } else if *is_through {
                format!("{n_tag} · WYCIĘCIE PRZELOTOWE WEWNĘTRZNE")
            } else {
                format!("{n_tag} · GNIAZDO WEWNĘTRZNE (gł. {} mm)", format_num(*depth))
            }
        }
        Operation::ContourCut {
            entry_edge_face,
            exit_edge_face,
            ..
        } => format!(
            "{n_tag} · PODCIĘCIE KONTURU (wejście F{entry_edge_face} → wyjście F{exit_edge_face})"
        ),
        _ => n_tag,
    }
}

/// Rysuje okno przybliżonego widoku 2D strefy frezowania (1:1 z układem maszyny: +X w lewo, +Y w dół).
fn draw_zoomed_mill_canvas(
    ui: &mut egui::Ui,
    size: Vec2,
    panel: &PanelProgram,
    op: &Operation,
    passes: &[MillPass],
    zoom: &mut f32,
    pan: &mut Vec2,
) {
    let (response, painter) = ui.allocate_painter(size, Sense::click_and_drag());
    let rect = response.rect;
    painter.rect_filled(rect, 0.0_f32, BG_CANVAS);

    let base_pivot = Pos2::new(rect.center().x, rect.center().y - 10.0);
    if response.double_clicked_by(egui::PointerButton::Middle) {
        *zoom = 1.0;
        *pan = Vec2::ZERO;
    }
    if response.hovered() {
        let scroll = ui.input(|i| i.raw_scroll_delta.y);
        if scroll.abs() > 0.1 {
            let old_z = *zoom;
            let factor = if scroll > 0.0 { 1.14_f32 } else { 1.0 / 1.14_f32 };
            let new_z = (old_z * factor).clamp(0.45, 8.0);
            let ratio = new_z / old_z;
            let anchor = response.hover_pos().unwrap_or(base_pivot);
            *pan = (anchor - base_pivot) * (1.0 - ratio) + (*pan) * ratio;
            *zoom = new_z;
        }
    }
    if response.dragged_by(egui::PointerButton::Primary)
        || response.dragged_by(egui::PointerButton::Middle)
    {
        *pan += response.drag_delta();
    }

    // Wyznacz obszar przybliżenia wokół operacji + dobiegi/wybiegi freza
    let (mut bx0, mut by0, mut bx1, mut by1) = op_bbox_mm(op, panel);
    for p in passes {
        let r = p.cutter_dia * 0.5;
        for q in &p.centerline_pts {
            bx0 = bx0.min(q[0] - r);
            by0 = by0.min(q[1] - r);
            bx1 = bx1.max(q[0] + r);
            by1 = by1.max(q[1] + r);
        }
    }
    if !bx0.is_finite() || (bx1 - bx0) < 1.0 && (by1 - by0) < 1.0 {
        bx0 = 0.0;
        by0 = 0.0;
        bx1 = panel.length.max(100.0);
        by1 = panel.width.max(100.0);
    }

    // Dla bardzo długiego wręgu (np. 1500 mm) pokaż cały wręg z wygodnym marginesem pionowym, ale pozwól przybliżyć narożnik
    let span_x = (bx1 - bx0).max(28.0);
    let span_y = (by1 - by0).max(28.0);
    let margin = (span_x.min(span_y) * 0.32).clamp(18.0, 55.0);
    let vx0 = bx0 - margin;
    let vx1 = bx1 + margin;
    let vy0 = by0 - margin;
    let vy1 = by1 + margin;

    let pad = 34.0_f32;
    let uw = (rect.width() - pad * 2.0).max(80.0);
    let uh = (rect.height() - pad * 2.0 - 26.0).max(80.0);
    let base_scale = (uw / (vx1 - vx0) as f32)
        .min(uh / (vy1 - vy0) as f32)
        .max(0.05);
    let scale = base_scale * (*zoom);

    let cx_mm = 0.5 * (vx0 + vx1);
    let cy_mm = 0.5 * (vy0 + vy1);
    let view_center = Pos2::new(rect.center().x + pan.x, rect.center().y - 10.0 + pan.y);

    // Układ maszyny (identyczny z głównym podglądem): +X rośnie w lewo, +Y rośnie w dół!
    let sx = |x_mm: f64| -> f32 { view_center.x - ((x_mm - cx_mm) as f32) * scale };
    let sy = |y_mm: f64| -> f32 { view_center.y + ((y_mm - cy_mm) as f32) * scale };

    let clipped = painter.with_clip_rect(rect);

    // 1. Siatka pomocnicza co 10 mm / 50 mm
    draw_closeup_grid(&clipped, rect, sx(0.0), sy(0.0), scale);

    // 2. Prostokąt gabarytowy [0..L] × [0..W] przerywaną szarą linią (widać odcięty róg!)
    let gab_rect = Rect::from_two_pos(
        Pos2::new(sx(panel.length), sy(0.0)),
        Pos2::new(sx(0.0), sy(panel.width)),
    );
    let gab_corners = [
        gab_rect.left_top(),
        gab_rect.right_top(),
        gab_rect.right_bottom(),
        gab_rect.left_bottom(),
    ];
    draw_dashed_poly(
        &clipped,
        &gab_corners,
        true,
        5.0,
        4.0,
        Stroke::new(1.0_f32, Color32::from_rgb(56, 62, 68)),
    );

    // 3. Odcinany odpad w podcięciu konturu (scrap_poly)
    if let Operation::ContourCut { scrap_poly, .. } = op {
        if scrap_poly.len() >= 3 {
            let s_pts: Vec<Pos2> = tessellate_loop(scrap_poly, 6.0)
                .iter()
                .map(|q| Pos2::new(sx(q[0]), sy(q[1])))
                .collect();
            draw_concave_fill(
                &clipped,
                &s_pts,
                Color32::from_rgba_unmultiplied(180, 68, 58, 28),
            );
        }
    }

    // 4. Płyta właściwa (<Outline>)
    if panel.outline.len() >= 3 {
        let out_pts: Vec<Pos2> = tessellate_loop(&panel.outline, 6.0)
            .iter()
            .map(|q| Pos2::new(sx(q[0]), sy(q[1])))
            .collect();
        draw_concave_fill(&clipped, &out_pts, Color32::from_rgb(25, 29, 34));
        if !out_pts.is_empty() {
            let mut cl = out_pts;
            cl.push(cl[0]);
            clipped.add(Shape::line(
                cl,
                Stroke::new(1.4_f32, Color32::from_rgb(96, 108, 120)),
            ));
        }
    } else {
        clipped.rect_filled(gab_rect, 0.0_f32, Color32::from_rgb(25, 29, 34));
        clipped.rect_stroke(
            gab_rect,
            0.0_f32,
            Stroke::new(1.4_f32, Color32::from_rgb(96, 108, 120)),
            StrokeKind::Inside,
        );
    }

    // 5. Naklejone obrzeża F1..F4 na widocznych krawędziach formatki
    let edge_lines = [
        (
            1u8,
            Pos2::new(sx(panel.length), sy(panel.width)),
            Pos2::new(sx(0.0), sy(panel.width)),
            Vec2::new(0.0, 14.0),
        ),
        (
            2u8,
            Pos2::new(sx(panel.length), sy(0.0)),
            Pos2::new(sx(0.0), sy(0.0)),
            Vec2::new(0.0, -14.0),
        ),
        (
            3u8,
            Pos2::new(sx(panel.length), sy(0.0)),
            Pos2::new(sx(panel.length), sy(panel.width)),
            Vec2::new(-28.0, 0.0),
        ),
        (
            4u8,
            Pos2::new(sx(0.0), sy(0.0)),
            Pos2::new(sx(0.0), sy(panel.width)),
            Vec2::new(28.0, 0.0),
        ),
    ];
    for (eface, p1, p2, loff) in edge_lines {
        let th = panel.edges.get(eface);
        let code = panel.edges.code_label(eface);
        if th > 0.01 {
            let sw = (th as f32 * scale).clamp(3.2_f32, 7.5_f32);
            clipped.line_segment([p1, p2], Stroke::new(sw, Color32::from_rgb(236, 184, 72)));
        }
        let seg_box = Rect::from_two_pos(p1, p2).expand(24.0);
        if seg_box.intersects(rect) {
            let mid = Pos2::new(
                ((p1.x + p2.x) * 0.5).clamp(rect.left() + 44.0, rect.right() - 44.0),
                ((p1.y + p2.y) * 0.5).clamp(rect.top() + 22.0, rect.bottom() - 38.0),
            ) + loff;
            let txt = if th > 0.01 {
                format!("F{eface} OBRZEŻE {code}")
            } else {
                format!("F{eface} (surowa)")
            };
            let col = if th > 0.01 {
                Color32::from_rgb(242, 196, 92)
            } else {
                TX_3
            };
            draw_canvas_tag(&clipped, mid, &txt, col);
        }
    }

    // 6. Zarys docelowej geometrii obróbki (próg wręgu / kontur gniazda / linia podcięcia)
    draw_target_feature_reference(&clipped, op, scale, &sx, &sy);

    // 7. Wyliczone przejścia freza (pas szerokości Øfrez + strzałki posuwu + kierunek docisku obrzeża + START/KONIEC)
    for (p_idx, pass) in passes.iter().enumerate() {
        draw_single_mill_pass(&clipped, pass, p_idx, scale, &sx, &sy);
    }

    // 8. Dolny pasek legendy na płótnie + przycisk dopasowania widoku
    let leg_h = 26.0_f32;
    let leg_rect = Rect::from_min_max(
        Pos2::new(rect.left(), rect.bottom() - leg_h),
        rect.right_bottom(),
    );
    painter.rect_filled(leg_rect, 0.0_f32, Color32::from_rgba_unmultiplied(15, 17, 19, 235));
    painter.line_segment(
        [leg_rect.left_top(), leg_rect.right_top()],
        Stroke::new(1.0_f32, LINE),
    );

    let mut lx = leg_rect.left() + 10.0_f32;
    let ly = leg_rect.center().y;
    for (sw_col, lbl) in [
        (COL_F5_PATH, "F5 Góra ATC (docisk PRAWY)"),
        (COL_F6_PATH, "F6 Dół Ø12 (docisk LEWY)"),
        (COL_SAWDUST, "Trociny (Pocket=1)"),
    ] {
        let sw_r = Rect::from_center_size(Pos2::new(lx + 4.0, ly), Vec2::new(8.0, 8.0));
        painter.rect_filled(sw_r, 0.0_f32, sw_col);
        let g = painter.layout_no_wrap(lbl.to_string(), FontId::proportional(10.0_f32), TX_2);
        let gw = g.size().x;
        painter.galley(Pos2::new(lx + 12.0, ly - g.size().y * 0.5), g, TX_2);
        lx += 12.0 + gw + 14.0;
    }

    let fit_rect = Rect::from_min_size(
        Pos2::new(leg_rect.right() - 72.0_f32, leg_rect.top() + 3.0_f32),
        Vec2::new(64.0_f32, 20.0_f32),
    );
    let fit_resp = ui
        .interact(fit_rect, Id::new("mill_canvas_fit_btn"), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text("Dopasuj przybliżenie do ścieżki freza");
    painter.rect_filled(
        fit_rect,
        0.0_f32,
        if fit_resp.hovered() {
            Color32::from_rgb(34, 42, 48)
        } else {
            BG_0
        },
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
        "Dopasuj",
        FontId::proportional(10.0_f32),
        TX,
    );
    if fit_resp.clicked() {
        *zoom = 1.0;
        *pan = Vec2::ZERO;
    }
}

fn draw_target_feature_reference(
    painter: &egui::Painter,
    op: &Operation,
    scale: f32,
    sx: &dyn Fn(f64) -> f32,
    sy: &dyn Fn(f64) -> f32,
) {
    let ref_col = Color32::from_rgba_unmultiplied(245, 214, 96, 175);
    match op {
        Operation::Groove {
            x,
            y,
            end_x,
            end_y,
            width,
            ..
        } => {
            let p1 = Pos2::new(sx(*x), sy(*y));
            let p2 = Pos2::new(sx(*end_x), sy(*end_y));
            let hw = ((*width as f32) * 0.5 * scale).max(1.5_f32);
            let r = if (p1.y - p2.y).abs() < 0.5 {
                Rect::from_min_max(
                    Pos2::new(p1.x.min(p2.x), p1.y - hw),
                    Pos2::new(p1.x.max(p2.x), p1.y + hw),
                )
            } else if (p1.x - p2.x).abs() < 0.5 {
                Rect::from_min_max(
                    Pos2::new(p1.x - hw, p1.y.min(p2.y)),
                    Pos2::new(p1.x + hw, p1.y.max(p2.y)),
                )
            } else {
                Rect::from_two_pos(p1, p2).expand(hw)
            };
            painter.rect_filled(
                r,
                0.0_f32,
                Color32::from_rgba_unmultiplied(224, 198, 78, 28),
            );
            let pts = [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom()];
            draw_dashed_poly(painter, &pts, true, 5.0, 3.5, Stroke::new(1.15_f32, ref_col));
        }
        Operation::MillPocket { contour, .. } => {
            let pts: Vec<Pos2> = tessellate_loop(contour, 6.0)
                .iter()
                .map(|q| Pos2::new(sx(q[0]), sy(q[1])))
                .collect();
            if pts.len() >= 3 {
                painter.add(Shape::closed_line(pts, Stroke::new(1.3_f32, ref_col)));
            }
        }
        Operation::ContourCut { chain, .. } => {
            let pts: Vec<Pos2> = tessellate_open_chain(chain, 5.0)
                .iter()
                .map(|q| Pos2::new(sx(q[0]), sy(q[1])))
                .collect();
            if pts.len() >= 2 {
                painter.add(Shape::line(pts, Stroke::new(1.8_f32, ref_col)));
            }
        }
        _ => {}
    }
}

fn draw_single_mill_pass(
    painter: &egui::Painter,
    pass: &MillPass,
    pass_idx: usize,
    scale: f32,
    sx: &dyn Fn(f64) -> f32,
    sy: &dyn Fn(f64) -> f32,
) {
    let base_col = if pass.pocket {
        COL_SAWDUST
    } else if pass.face == 6 {
        COL_F6_PATH
    } else {
        COL_F5_PATH
    };

    if pass.pocket {
        let poly: Vec<Pos2> = tessellate_loop(&pass.scx_vertices, 6.0)
            .iter()
            .map(|q| Pos2::new(sx(q[0]), sy(q[1])))
            .collect();
        if poly.len() >= 3 {
            draw_concave_fill(
                painter,
                &poly,
                Color32::from_rgba_unmultiplied(
                    COL_SAWDUST.r(),
                    COL_SAWDUST.g(),
                    COL_SAWDUST.b(),
                    34,
                ),
            );
            let b = poly_bounds(&poly);
            draw_sawdust_hatch_in_poly(
                painter,
                &poly,
                b,
                9.0,
                Color32::from_rgba_unmultiplied(
                    COL_SAWDUST.r(),
                    COL_SAWDUST.g(),
                    COL_SAWDUST.b(),
                    72,
                ),
            );
            painter.add(Shape::closed_line(
                poly.clone(),
                Stroke::new(1.5_f32, COL_SAWDUST),
            ));
            draw_canvas_tag(
                painter,
                b.center(),
                &format!("F{} · TROCINY (Pocket=1)", pass.face),
                COL_SAWDUST,
            );
        }
        return;
    }

    let pts: Vec<Pos2> = pass
        .centerline_pts
        .iter()
        .map(|q| Pos2::new(sx(q[0]), sy(q[1])))
        .collect();
    if pts.len() < 2 {
        return;
    }

    // 1. Półprzezroczysty ślad szerokości freza (np. Ø12 mm) wzdłuż toru narzędzia
    let cutter_r_px = ((pass.cutter_dia as f32) * 0.5 * scale).max(2.0_f32);
    let sweep_col = Color32::from_rgba_unmultiplied(base_col.r(), base_col.g(), base_col.b(), 36);
    let edge_col = Color32::from_rgba_unmultiplied(base_col.r(), base_col.g(), base_col.b(), 95);
    for i in 0..(pts.len() - 1) {
        let a = pts[i];
        let b = pts[i + 1];
        let d = b - a;
        let len = d.length();
        if len > 0.2 {
            let n = Vec2::new(-d.y / len, d.x / len) * cutter_r_px;
            painter.add(Shape::convex_polygon(
                vec![a + n, b + n, b - n, a - n],
                sweep_col,
                Stroke::NONE,
            ));
            painter.line_segment([a + n, b + n], Stroke::new(0.8_f32, edge_col));
            painter.line_segment([a - n, b - n], Stroke::new(0.8_f32, edge_col));
        }
        painter.circle_filled(a, cutter_r_px, sweep_col);
    }
    let last_pt = *pts.last().unwrap();
    painter.circle_filled(last_pt, cutter_r_px, sweep_col);
    painter.circle_stroke(pts[0], cutter_r_px, Stroke::new(1.0_f32, edge_col));
    painter.circle_stroke(last_pt, cutter_r_px, Stroke::new(1.0_f32, edge_col));

    // 2. Linia osi środka freza (ciągła dla F5 Góra, przerywana dla F6 Dół)
    if pass.face == 6 {
        draw_dashed_poly(painter, &pts, false, 7.0, 4.5, Stroke::new(2.1_f32, base_col));
    } else {
        painter.add(Shape::line(pts.clone(), Stroke::new(2.1_f32, base_col)));
    }

    // 3. Strzałki kierunku posuwu + małe groty pokazujące, z której strony płytka freza dociska obrzeże!
    draw_pass_direction_and_compression_arrows(painter, &pts, pass.face, cutter_r_px, base_col);

    // 4. Znaczniki START i KONIEC przejścia
    let start_p = pts[0];
    painter.circle(
        start_p,
        4.6_f32,
        Color32::from_rgb(38, 168, 86),
        Stroke::new(1.4_f32, Color32::WHITE),
    );
    let end_p = last_pt;
    let end_sq = Rect::from_center_size(end_p, Vec2::splat(7.6_f32));
    painter.rect_filled(end_sq, 1.0_f32, Color32::from_rgb(224, 88, 68));
    painter.rect_stroke(
        end_sq,
        1.0_f32,
        Stroke::new(1.2_f32, Color32::WHITE),
        StrokeKind::Outside,
    );

    let y_shift = if pass_idx % 2 == 0 { -14.0_f32 } else { 14.0_f32 };
    draw_canvas_tag(
        painter,
        start_p + Vec2::new(0.0, y_shift),
        &format!("START #{} (F{})", pass_idx + 1, pass.face),
        base_col,
    );
}

fn draw_pass_direction_and_compression_arrows(
    painter: &egui::Painter,
    pts: &[Pos2],
    face: u8,
    cutter_r_px: f32,
    col: Color32,
) {
    let mut total_px = 0.0_f32;
    for i in 0..(pts.len() - 1) {
        total_px += (pts[i + 1] - pts[i]).length();
    }
    if total_px < 18.0 {
        return;
    }

    let step = (total_px / 3.0_f32).clamp(42.0_f32, 95.0_f32);
    let mut next_mark = step * 0.45_f32;
    let mut acc = 0.0_f32;

    for i in 0..(pts.len() - 1) {
        let a = pts[i];
        let b = pts[i + 1];
        let seg = b - a;
        let slen = seg.length();
        if slen < 1e-3 {
            continue;
        }
        let u = seg / slen;
        // Na ekranie egui (+X w prawo, +Y w dół): prawa strona wektora u = (ux, uy) to (-uy, ux), lewa to (uy, -ux)!
        let screen_right = Vec2::new(-u.y, u.x);
        let press_dir = if face == 6 {
            -screen_right // F6 Dół dociska obrzeże po LEWEJ stronie posuwu
        } else {
            screen_right // F5 Góra dociska obrzeże po PRAWEJ stronie posuwu
        };

        while next_mark <= acc + slen {
            let t = (next_mark - acc) / slen;
            let p = a + seg * t;

            // Grot kierunku posuwu na osi freza
            let ah = 6.2_f32;
            painter.add(Shape::convex_polygon(
                vec![
                    p + u * (ah * 0.65),
                    p - u * (ah * 0.55) + screen_right * (ah * 0.48),
                    p - u * (ah * 0.55) - screen_right * (ah * 0.48),
                ],
                col,
                Stroke::NONE,
            ));

            // Mała strzałka docisku noża do krawędzi płyty/obrzeża
            if cutter_r_px >= 6.0 {
                let p_edge_start = p + press_dir * (cutter_r_px * 0.42);
                let p_edge_tip = p + press_dir * (cutter_r_px * 0.96);
                let press_col = Color32::from_rgb(108, 232, 138);
                painter.line_segment([p_edge_start, p_edge_tip], Stroke::new(1.3_f32, press_col));
                let perp = u * 2.6_f32;
                painter.add(Shape::convex_polygon(
                    vec![
                        p_edge_tip,
                        p_edge_tip - press_dir * 3.6_f32 + perp,
                        p_edge_tip - press_dir * 3.6_f32 - perp,
                    ],
                    press_col,
                    Stroke::NONE,
                ));
            }

            next_mark += step;
        }
        acc += slen;
    }
}

/// Prawy panel prostych kontrolek sterujących wybraną operacją frezowania.
fn draw_mill_controls_panel(
    ui: &mut egui::Ui,
    width: f32,
    height: f32,
    op: &Operation,
    passes: &[MillPass],
    app_cfg: &AppConfig,
    cfg: &mut MillPathConfig,
) {
    let is_groove = matches!(op, Operation::Groove { .. });
    let is_pocket = matches!(op, Operation::MillPocket { .. });
    let is_contour = matches!(op, Operation::ContourCut { .. });
    let is_through_op = match op {
        Operation::ContourCut { .. } => true,
        Operation::MillPocket { is_through, depth, .. } => *is_through || *depth >= 17.5,
        Operation::Groove { depth, .. } => *depth >= 17.5,
        _ => false,
    };

    Frame::NONE
        .fill(DLG_BG)
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            let iw = width - 28.0_f32;
            ui.set_width(iw);
            ui.set_height(height - 20.0_f32);

            ScrollArea::vertical()
                .id_salt("mill_ctrl_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.set_width(iw - 4.0_f32);
                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 5.0);

                    // 1. Strategia ścieżki
                    section_label(ui, "1. TRYB GENEROWANIA ŚCIEŻKI");
                    let strategies: Vec<(MillStrategy, &str, &str)> = if is_groove {
                        vec![
                            (
                                MillStrategy::Auto,
                                "Auto (1 linia dla wręgu <= Ø12)",
                                "Dla szerokości <= Øfreza tworzy 1 otwartą linię z korektą na próg wręgu.",
                            ),
                            (
                                MillStrategy::SingleLine,
                                "Pojedyncza linia otwarta (Closed=0)",
                                "Jeden przejazd frezem z dobiegiem i wybiegiem poza krawędź formatki.",
                            ),
                            (
                                MillStrategy::PocketTrociny,
                                "Kieszeń zamknięta na trociny (Pocket=1)",
                                "Wybiera cały prostokąt wręgu/nuty jako zamkniętą kieszeń.",
                            ),
                        ]
                    } else if is_pocket {
                        let _ = is_through_op;
                        vec![
                            (
                                MillStrategy::Auto,
                                "Auto — Kieszeń na trociny (Pocket=1)",
                                "Przerabia całe wnętrze gniazda/otworu na trociny (bez luźnego klocka!).",
                            ),
                            (
                                MillStrategy::ContourSingleSpindle,
                                "Tylko objazd po obwodzie (Pocket=0)",
                                "Frezuje wyłącznie po linii konturu bez wybierania środka.",
                            ),
                        ]
                    } else {
                        vec![
                            (
                                MillStrategy::Auto,
                                "Auto — Ochrona obrzeża (F5 + F6)",
                                "Gdy krawędź wyjścia ma obrzeże, dzieli ścieżkę na górne F5 i dolne F6 wrzeciono.",
                            ),
                            (
                                MillStrategy::ContourDualSpindle,
                                "Zawsze 2 wrzeciona F5 + F6 (wejście z obu stron)",
                                "Oba wrzeciona wchodzą od zewnątrz do środka, dociskając obrzeże do płyty.",
                            ),
                            (
                                MillStrategy::ContourSingleSpindle,
                                "1 wrzeciono — pełny przejazd bez podziału",
                                "Pojedynczy przejazd jednym wrzecionem od początku do końca podcięcia.",
                            ),
                            (
                                MillStrategy::PocketTrociny,
                                "Kieszeń zamknięta na trociny (Pocket=1)",
                                "Traktuje cały obszar wycięcia narożnego jako zamkniętą kieszeń.",
                            ),
                        ]
                    };

                    for (st, title, desc) in strategies {
                        if strategy_choice_row(ui, iw - 6.0_f32, cfg.strategy == st, title, desc)
                            .clicked()
                        {
                            cfg.strategy = st;
                        }
                    }

                    ui.add_space(4.0_f32);

                    // 2. Kierunek posuwu i zamiana wrzecion
                    section_label(ui, "2. KIERUNEK I WRZECIONO");
                    ui.columns(2, |cols| {
                        let r1 = toggle_chip_btn_ico(
                            &mut cols[0],
                            Some(Icon::FlipH),
                            if cfg.reverse_direction {
                                "Kierunek: Odwrócony"
                            } else {
                                "Odwróć kierunek"
                            },
                            cfg.reverse_direction,
                        )
                        .on_hover_text("Zamienia punkt START i KONIEC przejazdu freza");
                        if r1.clicked() {
                            cfg.reverse_direction = !cfg.reverse_direction;
                        }

                        let r2 = toggle_chip_btn_ico(
                            &mut cols[1],
                            Some(Icon::FlipV),
                            if cfg.swap_spindles {
                                "Wrzeciona: Zamienione"
                            } else {
                                "Zamień F5 / F6"
                            },
                            cfg.swap_spindles,
                        )
                        .on_hover_text(
                            "Przełącza między górnym wrzecionem ATC (F5) a dolnym wrzecionem Ø12 (F6)",
                        );
                        if r2.clicked() {
                            cfg.swap_spindles = !cfg.swap_spindles;
                        }
                    });

                    ui.add_space(4.0_f32);

                    // 3. Korekta strony freza (odsunięcie o promień narzędzia)
                    section_label(ui, "3. STRONA PROWADZENIA FREZA (KOREKTA PROMIENIA)");
                    ui.columns(4, |cols| {
                        for (ci, (side, lbl)) in [
                            (MillOffsetSide::Auto, "Auto"),
                            (MillOffsetSide::Left, "Lewo"),
                            (MillOffsetSide::Center, "Środek"),
                            (MillOffsetSide::Right, "Prawo"),
                        ]
                        .into_iter()
                        .enumerate()
                        {
                            if toggle_chip_btn_ico(&mut cols[ci], None, lbl, cfg.offset_side == side)
                                .clicked()
                            {
                                cfg.offset_side = side;
                            }
                        }
                    });

                    let bake_resp = toggle_chip_btn_ico(
                        ui,
                        Some(if cfg.bake_geometric_offset {
                            Icon::Check
                        } else {
                            Icon::Circle
                        }),
                        if cfg.bake_geometric_offset {
                            "Korekta przeliczona we współrzędnych X/Y (ToolOffset=\"中\")"
                        } else {
                            "Korekta atrybutem maszyny ToolOffset=\"左/右\""
                        },
                        cfg.bake_geometric_offset,
                    );
                    if bake_resp.clicked() {
                        cfg.bake_geometric_offset = !cfg.bake_geometric_offset;
                    }

                    ui.add_space(4.0_f32);

                    // 4. Dobieg / wybieg poza obrys oraz parametry podziału 2 wrzecion
                    if !is_pocket || cfg.strategy != MillStrategy::Auto {
                        section_label(ui, "4. DOBIEG / WYBIEG I PUNKT PODZIAŁU");
                        slider_param_row(
                            ui,
                            "Dobieg / wybieg poza krawędź",
                            "mm",
                            &mut cfg.lead_ext_mm,
                            0.0..=25.0,
                        );
                    }

                    let has_dual_pass = passes.iter().any(|p| p.face == 5 && !p.pocket)
                        && passes.iter().any(|p| p.face == 6 && !p.pocket);
                    if is_contour
                        || cfg.strategy == MillStrategy::ContourDualSpindle
                        || has_dual_pass
                    {
                        let split_lbl = if cfg.split_from_exit_mm <= 0.05 {
                            "Punkt podziału od wyjścia (0 = Auto narożnik)"
                        } else {
                            "Punkt podziału od krawędzi wyjścia"
                        };
                        slider_param_row(
                            ui,
                            split_lbl,
                            "mm",
                            &mut cfg.split_from_exit_mm,
                            0.0..=150.0,
                        );
                        slider_param_row(
                            ui,
                            "Zakładka wrzecion F5 / F6",
                            "mm",
                            &mut cfg.split_overlap_mm,
                            0.0..=15.0,
                        );
                    }

                    if is_contour {
                        ui.add_space(3.0_f32);
                        section_label(ui, "5. ODPAD NAROŻNY NA WIERTARCE");
                        ui.columns(3, |cols| {
                            for (ci, (opt_val, lbl)) in [
                                (None, "Auto (>Ø12)"),
                                (Some(true), "Na trociny"),
                                (Some(false), "Bez kieszeni"),
                            ]
                            .into_iter()
                            .enumerate()
                            {
                                if toggle_chip_btn_ico(
                                    &mut cols[ci],
                                    None,
                                    lbl,
                                    cfg.hog_scrap_to_sawdust == opt_val,
                                )
                                .clicked()
                                {
                                    cfg.hog_scrap_to_sawdust = opt_val;
                                }
                            }
                        });
                    }

                    // 6. Podsumowanie wygenerowanych bloków <Machining Type="3">
                    ui.add_space(6.0_f32);
                    section_label(
                        ui,
                        &format!(
                            "WYNIK W PLIKU .SCX ({} PRZEJŚĆ · FREZ Ø{}/Ø{} MM)",
                            passes.len(),
                            format_num(app_cfg.top_router_dia),
                            format_num(app_cfg.bottom_spindle_dia),
                        ),
                    );
                    Frame::NONE
                        .fill(BG_0)
                        .stroke(Stroke::new(1.0_f32, LINE))
                        .inner_margin(Margin::symmetric(8, 6))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            for (i, p) in passes.iter().enumerate() {
                                let pcol = if p.pocket {
                                    COL_SAWDUST
                                } else if p.face == 6 {
                                    COL_F6_PATH
                                } else {
                                    COL_F5_PATH
                                };
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(format!("#{}", i + 1))
                                            .monospace()
                                            .size(10.0_f32)
                                            .color(TX_3),
                                    );
                                    ui.label(
                                        RichText::new(&p.label)
                                            .monospace()
                                            .size(10.0_f32)
                                            .color(pcol),
                                    );
                                });
                            }
                        });
                });
        });
}

fn section_label(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).size(10.0_f32).strong().color(TX_3));
}

fn strategy_choice_row(
    ui: &mut egui::Ui,
    w: f32,
    active: bool,
    title: &str,
    desc: &str,
) -> egui::Response {
    let h = 38.0_f32;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, h), Sense::click());
    let hov = resp.hovered();
    let fill = if active {
        BG_SEL
    } else if hov {
        Color32::from_rgb(24, 28, 32)
    } else {
        BG_0
    };
    let bd = if active { ACC_2 } else if hov { ACC } else { LINE_2 };
    ui.painter().rect_filled(rect, 0.0_f32, fill);
    ui.painter().rect_stroke(
        rect,
        0.0_f32,
        Stroke::new(1.0_f32, bd),
        StrokeKind::Inside,
    );
    let radio_rect = Rect::from_min_size(
        Pos2::new(rect.left() + 8.0_f32, rect.top() + 6.0_f32),
        Vec2::new(10.0_f32, 10.0_f32),
    );
    draw_icon(
        ui.painter(),
        if active { Icon::Dot } else { Icon::Circle },
        radio_rect,
        if active { ACC_2 } else { TX_3 },
    );
    ui.painter().text(
        Pos2::new(rect.left() + 22.0_f32, rect.top() + 5.0_f32),
        Align2::LEFT_TOP,
        title,
        FontId::proportional(11.0_f32),
        if active { Color32::WHITE } else { TX },
    );
    ui.painter().text(
        Pos2::new(rect.left() + 22.0_f32, rect.top() + 21.0_f32),
        Align2::LEFT_TOP,
        desc,
        FontId::proportional(9.6_f32),
        if active { PRI_TX } else { TX_3 },
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn toggle_chip_btn_ico(
    ui: &mut egui::Ui,
    icon: Option<Icon>,
    label: &str,
    active: bool,
) -> egui::Response {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 25.0_f32), Sense::click());
    let hov = resp.hovered();
    let fill = if active {
        BG_PRI
    } else if hov {
        Color32::from_rgb(28, 34, 40)
    } else {
        BG_0
    };
    let bd = if active { ACC_2 } else if hov { ACC } else { LINE_2 };
    let fg = if active { Color32::WHITE } else { TX_2 };
    ui.painter().rect_filled(rect, 0.0_f32, fill);
    ui.painter().rect_stroke(
        rect,
        0.0_f32,
        Stroke::new(1.0_f32, bd),
        StrokeKind::Inside,
    );
    let font = FontId::proportional(10.5_f32);
    let txt_w = ui
        .painter()
        .layout_no_wrap(label.to_string(), font.clone(), fg)
        .size()
        .x;
    let ico_w = if icon.is_some() { 15.0_f32 } else { 0.0_f32 };
    let mut cx = rect.center().x - (txt_w + ico_w) * 0.5_f32;
    if let Some(ico) = icon {
        let ir = Rect::from_min_size(Pos2::new(cx, rect.center().y - 5.5_f32), Vec2::new(11.0_f32, 11.0_f32));
        draw_icon(ui.painter(), ico, ir, fg);
        cx += 15.0_f32;
    }
    ui.painter().text(
        Pos2::new(cx, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        font,
        fg,
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn slider_param_row(
    ui: &mut egui::Ui,
    label: &str,
    unit: &str,
    val: &mut f64,
    range: std::ops::RangeInclusive<f64>,
) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).size(10.5_f32).color(TX_2));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add(
                egui::Slider::new(val, range)
                    .suffix(format!(" {unit}"))
                    .fixed_decimals(1)
                    .clamping(egui::SliderClamping::Always),
            );
        });
    });
}

fn dlg_btn(ui: &mut egui::Ui, label: &str, width: f32, primary: bool) -> egui::Response {
    let resp = ui.add_sized(
        [width, 28.0_f32],
        egui::Button::new(
            RichText::new(label)
                .size(11.5_f32)
                .color(if primary { Color32::WHITE } else { TX }),
        )
        .fill(if primary {
            BG_PRI
        } else {
            Color32::from_rgb(26, 28, 30)
        })
        .stroke(Stroke::new(
            1.0_f32,
            if primary { ACC_2 } else { LINE_2 },
        ))
        .corner_radius(CornerRadius::ZERO),
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn draw_canvas_tag(painter: &egui::Painter, center: Pos2, text: &str, col: Color32) {
    let galley = painter.layout_no_wrap(text.to_string(), FontId::monospace(9.5_f32), col);
    let pad = Vec2::new(4.5, 2.0);
    let r = Rect::from_center_size(center, galley.size() + pad * 2.0);
    painter.rect_filled(r, 2.0_f32, Color32::from_rgba_unmultiplied(10, 12, 14, 218));
    painter.rect_stroke(
        r,
        2.0_f32,
        Stroke::new(0.8_f32, Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 120)),
        StrokeKind::Inside,
    );
    painter.galley(r.min + pad, galley, col);
}

fn draw_closeup_grid(
    painter: &egui::Painter,
    rect: Rect,
    ox0: f32,
    oy0: f32,
    scale: f32,
) {
    let step_mm = if scale >= 3.5 {
        10.0_f32
    } else if scale >= 1.2 {
        25.0_f32
    } else {
        50.0_f32
    };
    let step_px = step_mm * scale;
    if step_px < 8.0 {
        return;
    }
    let minor = Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 8));
    let major = Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 18));

    let k_min_x = ((rect.left() - ox0) / step_px).floor() as i32;
    let k_max_x = ((rect.right() - ox0) / step_px).ceil() as i32;
    for k in k_min_x..=k_max_x {
        let x = ox0 + (k as f32) * step_px;
        painter.line_segment(
            [Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())],
            if k % 5 == 0 { major } else { minor },
        );
    }

    let k_min_y = ((rect.top() - oy0) / step_px).floor() as i32;
    let k_max_y = ((rect.bottom() - oy0) / step_px).ceil() as i32;
    for k in k_min_y..=k_max_y {
        let y = oy0 + (k as f32) * step_px;
        painter.line_segment(
            [Pos2::new(rect.left(), y), Pos2::new(rect.right(), y)],
            if k % 5 == 0 { major } else { minor },
        );
    }
}

fn draw_dashed_poly(
    painter: &egui::Painter,
    pts: &[Pos2],
    closed: bool,
    dash_len: f32,
    gap_len: f32,
    stroke: Stroke,
) {
    let n = pts.len();
    if n < 2 {
        return;
    }
    let period = (dash_len + gap_len).max(1.0);
    let mut phase = 0.0_f32;
    let mut cur_dash: Vec<Pos2> = Vec::new();
    let segs = if closed { n } else { n - 1 };

    for i in 0..segs {
        let a = pts[i];
        let b = pts[(i + 1) % n];
        let seg = b - a;
        let slen = seg.length();
        if slen < 1e-4 {
            continue;
        }
        let dir = seg / slen;
        let mut cur_p = a;
        let mut rem = slen;

        while rem > 1e-4 {
            if phase < dash_len {
                let take = (dash_len - phase).min(rem);
                if cur_dash.is_empty() {
                    cur_dash.push(cur_p);
                }
                cur_p += dir * take;
                cur_dash.push(cur_p);
                rem -= take;
                phase += take;
                if phase >= dash_len - 1e-4 && cur_dash.len() >= 2 {
                    painter.add(Shape::line(std::mem::take(&mut cur_dash), stroke));
                }
            } else {
                if cur_dash.len() >= 2 {
                    painter.add(Shape::line(std::mem::take(&mut cur_dash), stroke));
                } else {
                    cur_dash.clear();
                }
                let take = (period - phase).min(rem);
                cur_p += dir * take;
                rem -= take;
                phase += take;
                if phase >= period - 1e-4 {
                    phase = 0.0;
                }
            }
        }
    }
    if cur_dash.len() >= 2 {
        painter.add(Shape::line(cur_dash, stroke));
    }
}

fn poly_bounds(pts: &[Pos2]) -> Rect {
    let mut r = Rect::NOTHING;
    for &p in pts {
        r.extend_with(p);
    }
    r
}

fn draw_sawdust_hatch_in_poly(
    painter: &egui::Painter,
    poly: &[Pos2],
    bounds: Rect,
    step: f32,
    col: Color32,
) {
    if !bounds.is_positive() {
        return;
    }
    let clipped = painter.with_clip_rect(bounds);
    let _ = poly;
    let h = bounds.height();
    let mut x = bounds.left() - h;
    while x < bounds.right() + h {
        clipped.line_segment(
            [
                Pos2::new(x, bounds.bottom()),
                Pos2::new(x + h, bounds.top()),
            ],
            Stroke::new(1.0_f32, col),
        );
        x += step;
    }
}

fn draw_concave_fill(painter: &egui::Painter, raw_pts: &[Pos2], fill: Color32) {
    let mut pts: Vec<Pos2> = Vec::with_capacity(raw_pts.len());
    for &p in raw_pts {
        if pts.last().is_none_or(|last| (*last - p).length_sq() > 0.09) {
            pts.push(p);
        }
    }
    if pts.len() >= 2 && (pts[0] - *pts.last().unwrap()).length_sq() <= 0.09 {
        pts.pop();
    }
    if pts.len() < 3 {
        return;
    }

    let mut mesh = egui::Mesh::default();
    for &p in &pts {
        mesh.colored_vertex(p, fill);
    }
    let mut area2 = 0.0_f32;
    for i in 0..pts.len() {
        let a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        area2 += a.x * b.y - b.x * a.y;
    }
    if area2.abs() < 1e-2 {
        return;
    }
    let orient = if area2 > 0.0 { 1.0_f32 } else { -1.0_f32 };

    let mut idx_list: Vec<u32> = (0..pts.len() as u32).collect();
    let mut guard = 0usize;
    let max_guard = pts.len() * pts.len() + 16;

    while idx_list.len() > 3 && guard < max_guard {
        guard += 1;
        let m = idx_list.len();
        let mut ear_found = false;
        for i in 0..m {
            let ia = idx_list[(i + m - 1) % m];
            let ib = idx_list[i];
            let ic = idx_list[(i + 1) % m];
            let a = pts[ia as usize];
            let b = pts[ib as usize];
            let c = pts[ic as usize];
            let cross = ((b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)) * orient;
            if cross <= 1e-4 {
                continue;
            }
            let any_in = idx_list.iter().any(|&ip| {
                if ip == ia || ip == ib || ip == ic {
                    return false;
                }
                let p = pts[ip as usize];
                let c1 = ((b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x)) * orient;
                let c2 = ((c.x - b.x) * (p.y - b.y) - (c.y - b.y) * (p.x - b.x)) * orient;
                let c3 = ((a.x - c.x) * (p.y - c.y) - (a.y - c.y) * (p.x - c.x)) * orient;
                c1 >= -1e-3 && c2 >= -1e-3 && c3 >= -1e-3
            });
            if !any_in {
                mesh.add_triangle(ia, ib, ic);
                idx_list.remove(i);
                ear_found = true;
                break;
            }
        }
        if !ear_found {
            mesh.add_triangle(idx_list[0], idx_list[1], idx_list[2]);
            idx_list.remove(1);
        }
    }
    if idx_list.len() == 3 {
        mesh.add_triangle(idx_list[0], idx_list[1], idx_list[2]);
    }
    painter.add(Shape::mesh(mesh));
}
