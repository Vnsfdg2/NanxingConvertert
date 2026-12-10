use crate::theme::*;
use crate::ui_kit::{self, Icon, show_context_menu};
use egui::{
    Align2, Color32, FontId, Key, PointerButton, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, Vec2,
};
use nanxing_core::clamps::{compute_clamps, op_bbox_mm};
use nanxing_core::config::AppConfig;
use nanxing_core::dxf_writer::{
    DxfEntity, DxfScene, aci_to_rgb, tessellate_dxf_open_polyline, tessellate_dxf_polyline,
};
use nanxing_core::format_num;
use nanxing_core::lamello_p14::{self, Edge, P14, Pt};
use nanxing_core::mill_planner::{
    is_editable_milling_op, plan_operation_passes, tessellate_open_chain,
};
use nanxing_core::model::{
    Operation, PanelProgram, groove_saw_passes, groove_uses_saw_blade, tessellate_loop,
};
use nanxing_core::transforms::PanelTransform;
use std::collections::HashSet;
use std::f64::consts::PI;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewportAction {
    None,
    Transform(PanelTransform),
    ResetTransforms,
    OpenMillEditor(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewMode {
    Cad,
    Dxf2D,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Selection {
    Op(usize),
    Edge(u8),
}

pub struct ViewportState {
    pub zoom: f32,
    pub pan: Vec2,
    pub view_mode: ViewMode,
    pub show_grid: bool,
    pub cursor_mm: Option<(f64, f64)>,
    pub hovered_op: Option<usize>,
    pub hovered_edge: Option<u8>,
    pub hovered_dxf_entity: Option<usize>,
    pub selected_dxf_entity: Option<usize>,
    pub hidden_layers: HashSet<LayerKind>,
    pub hidden_dxf_layers: HashSet<String>,
    pub ctx_menu_pos: Option<Pos2>,
    pub ctx_menu_op: Option<usize>,
}

impl Default for ViewportState {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            pan: Vec2::ZERO,
            view_mode: ViewMode::Cad,
            show_grid: true,
            cursor_mm: None,
            hovered_op: None,
            hovered_edge: None,
            hovered_dxf_entity: None,
            selected_dxf_entity: None,
            hidden_layers: HashSet::new(),
            hidden_dxf_layers: HashSet::new(),
            ctx_menu_pos: None,
            ctx_menu_op: None,
        }
    }
}

impl ViewportState {
    pub fn reset_camera(&mut self) {
        self.zoom = 1.0;
        self.pan = Vec2::ZERO;
    }

    pub fn is_layer_visible(&self, kind: LayerKind) -> bool {
        !self.hidden_layers.contains(&kind)
    }

    pub fn toggle_layer(&mut self, kind: LayerKind) {
        if !self.hidden_layers.remove(&kind) {
            self.hidden_layers.insert(kind);
        }
    }

    pub fn is_dxf_layer_visible(&self, name: &str) -> bool {
        !self.hidden_dxf_layers.contains(&name.to_ascii_uppercase())
    }

    pub fn toggle_dxf_layer(&mut self, name: &str) {
        let key = name.to_ascii_uppercase();
        if !self.hidden_dxf_layers.remove(&key) {
            self.hidden_dxf_layers.insert(key);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn draw_cad_viewport(
    ui: &mut egui::Ui,
    panel: &PanelProgram,
    ghost_ops: &[Operation],
    cfg: &AppConfig,
    vp: &mut ViewportState,
    selection: &mut Option<Selection>,
    external_hover_edge: Option<u8>,
    external_hover_outline_seg: Option<usize>,
    has_user_transforms: bool,
    manual_skip: bool,
    is_upside_down_side: bool,
    is_second_pass: bool,
) -> ViewportAction {
    let available = ui.available_rect_before_wrap();
    let (response, painter) = ui.allocate_painter(available.size(), Sense::click_and_drag());
    let rect = response.rect;

    painter.rect_filled(rect, 0.0_f32, BG_CANVAS);

    let pad_l = 74.0_f32;
    let pad_r = 74.0_f32;
    let pad_t = 68.0_f32;
    let pad_b = if is_upside_down_side { 88.0_f32 } else { 72.0_f32 };
    let ex_t = 68.0_f32;
    let ex_r = (cfg.pin_dx_mm as f32 + cfg.pin_dia_mm as f32 * 0.5).max(20.0) + 12.0;

    let pl = panel.length.max(1.0) as f32;
    let pw = panel.width.max(1.0) as f32;

    let usable_w = (rect.width() - pad_l - pad_r).max(80.0);
    let usable_h = (rect.height() - pad_t - pad_b).max(80.0);
    let zoom_pivot = Pos2::new(
        rect.left() + pad_l + usable_w * 0.5,
        rect.top() + pad_t + usable_h * 0.5,
    );

    if response.double_clicked_by(PointerButton::Middle) {
        vp.reset_camera();
    }

    if response.hovered() {
        let scroll = ui.input(|i| i.raw_scroll_delta.y);
        if scroll.abs() > 0.1 {
            let old_zoom = vp.zoom;
            let factor = if scroll > 0.0 { 1.14_f32 } else { 1.0 / 1.14_f32 };
            let new_zoom = (old_zoom * factor).clamp(0.45, 8.0);
            let ratio = new_zoom / old_zoom;
            let anchor = response.hover_pos().unwrap_or(zoom_pivot);
            vp.pan = (anchor - zoom_pivot) * (1.0 - ratio) + vp.pan * ratio;
            vp.zoom = new_zoom;
        }
    }

    let is_panning = response.dragged_by(PointerButton::Middle)
        || response.dragged_by(PointerButton::Primary)
        || (ui.input(|i| i.key_down(Key::Space)) && response.dragged());
    if is_panning {
        vp.pan += response.drag_delta();
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    }

    let base_scale = (usable_w / (pl + ex_r)).min(usable_h / (pw + ex_t)).max(0.02);
    let scale = base_scale * vp.zoom;

    let cw_px = (pl + ex_r) * scale;
    let ch_px = (pw + ex_t) * scale;
    // Punkt zerowy (0,0) w prawym górnym narożniku formatki (zgodnie z NangXinPCDrillCAM przy MachiningPoint="1"):
    // X rośnie od prawej (0) w lewo (Length), Y rośnie od góry (0) w dół (Width).
    let ox_left = rect.left() + pad_l + (usable_w - cw_px) * 0.5 + vp.pan.x;
    let ox_right = ox_left + pl * scale;
    let oy_top = rect.top() + pad_t + (usable_h - ch_px) * 0.5 + ex_t * scale + vp.pan.y;
    let oy_bottom = oy_top + pw * scale;

    let sx = |x_mm: f64| -> f32 { ox_right - (x_mm as f32) * scale };
    let sy = |y_mm: f64| -> f32 { oy_top + (y_mm as f32) * scale };

    let pointer_pos = response.hover_pos();
    if let Some(pointer) = pointer_pos {
        let mx = ((ox_right - pointer.x) / scale) as f64;
        let my = ((pointer.y - oy_top) / scale) as f64;
        vp.cursor_mm = Some((mx, my));
    } else {
        vp.cursor_mm = None;
    }

    // 1. Siatka zakotwiczona w punkcie (0,0) w prawym górnym narożniku
    if vp.show_grid {
        draw_metric_grid(&painter, rect, ox_right, oy_top, scale, cfg.grid_step_mm as f32);
    }

    let board_rect = Rect::from_min_max(
        Pos2::new(ox_left, oy_top),
        Pos2::new(ox_right, oy_bottom),
    );

    // 2. Realny kontur <Outline> formatki (albo prostokąt L×W) — gdy program jest odwrócony, turkusowe oznaczenie bez kreskowania
    let (board_fill, board_stroke) = if is_upside_down_side {
        (
            Color32::from_rgb(16, 30, 31),
            Stroke::new(1.8_f32, Color32::from_rgb(56, 198, 182)),
        )
    } else {
        (
            Color32::from_rgb(22, 25, 28),
            Stroke::new(1.1_f32, Color32::from_rgb(64, 72, 80)),
        )
    };

    if panel.outline.len() >= 3 {
        let outline_mm = tessellate_loop(&panel.outline, 8.0);
        let pts: Vec<Pos2> = outline_mm
            .iter()
            .map(|p| Pos2::new(sx(p[0]), sy(p[1])))
            .collect();
        draw_filled_concave_poly(&painter, &pts, board_fill);
        if !pts.is_empty() {
            let mut closed = pts;
            closed.push(closed[0]);
            painter.add(Shape::line(closed, board_stroke));
        }
    } else {
        painter.rect_filled(board_rect, 0.0_f32, board_fill);
        painter.rect_stroke(board_rect, 0.0_f32, board_stroke, StrokeKind::Outside);
    }

    if is_upside_down_side {
        let inner_r = board_rect.shrink(4.0);
        if inner_r.width() > 16.0 && inner_r.height() > 16.0 {
            let dash_col = Color32::from_rgba_unmultiplied(56, 198, 182, 85);
            let corners = [
                inner_r.left_top(),
                inner_r.right_top(),
                inner_r.right_bottom(),
                inner_r.left_bottom(),
            ];
            draw_dashed_closed_poly(&painter, &corners, 7.0, 6.0, Stroke::new(1.0_f32, dash_col));
        }
    }

    if panel.operations.is_empty() && ghost_ops.is_empty() {
        draw_diagonal_hatch(&painter, board_rect, 12.0, Color32::from_rgb(44, 49, 53));
        let txt = if cfg.skip_empty_panels {
            "FORMATKA PUSTA — POMINIĘTA PRZY EKSPORCIE"
        } else {
            "FORMATKA PUSTA"
        };
        painter.text(
            board_rect.center(),
            Align2::CENTER_CENTER,
            txt,
            FontId::monospace(12.5_f32),
            Color32::from_rgb(122, 130, 136),
        );
    }

    // 3. Obrzeża <EdgeGroup> (zweryfikowane mapowanie: 1=Dół, 2=Góra, 3=Lewo, 4=Prawo)
    vp.hovered_edge = None;
    let clicked = response.clicked();
    let edge_defs = [
        (
            1u8,
            Pos2::new(ox_left, oy_bottom),
            Pos2::new(ox_right, oy_bottom),
            Vec2::new(0.0, 13.0),
        ),
        (
            2u8,
            Pos2::new(ox_left, oy_top),
            Pos2::new(ox_right, oy_top),
            Vec2::new(0.0, -13.0),
        ),
        (
            3u8,
            Pos2::new(ox_left, oy_top),
            Pos2::new(ox_left, oy_bottom),
            Vec2::new(-16.0, 0.0),
        ),
        (
            4u8,
            Pos2::new(ox_right, oy_top),
            Pos2::new(ox_right, oy_bottom),
            Vec2::new(16.0, 0.0),
        ),
    ];

    for (face, p1, p2, label_off) in edge_defs {
        let th = panel.edges.get(face);
        let code = panel.edges.code_label(face);

        // Zbierz rzeczywiste proste odcinki konturu leżące na tym boku (pomijamy łuki)
        let mut face_segs: Vec<[Pos2; 2]> = Vec::new();
        if panel.outline.len() >= 3 {
            let n = panel.outline.len();
            let tol = 1.0_f64;
            for i in 0..n {
                let a = &panel.outline[i];
                if a.bulge.abs() > 1e-4 {
                    continue;
                }
                let b = &panel.outline[(i + 1) % n];
                if (b.x - a.x).hypot(b.y - a.y) < 5.0 {
                    continue;
                }
                let on_face = match face {
                    1 => (a.y - panel.width).abs() < tol && (b.y - panel.width).abs() < tol,
                    2 => a.y.abs() < tol && b.y.abs() < tol,
                    3 => (a.x - panel.length).abs() < tol && (b.x - panel.length).abs() < tol,
                    4 => a.x.abs() < tol && b.x.abs() < tol,
                    _ => false,
                };
                if on_face {
                    face_segs.push([Pos2::new(sx(a.x), sy(a.y)), Pos2::new(sx(b.x), sy(b.y))]);
                }
            }
        }
        if panel.outline.len() >= 3 && face_segs.is_empty() && th <= 0.01 {
            continue;
        }

        let is_sel = *selection == Some(Selection::Edge(face));
        let edge_hit = Rect::from_two_pos(p1, p2).expand(7.0);
        if let Some(pos) = pointer_pos {
            if edge_hit.contains(pos) {
                vp.hovered_edge = Some(face);
            }
        }
        let is_hov = vp.hovered_edge == Some(face) || external_hover_edge == Some(face);

        let sw = if th <= 0.01 {
            1.0_f32
        } else if (th - 0.4).abs() < 0.1 {
            2.5_f32
        } else if (th - 0.8).abs() < 0.15 {
            3.5_f32
        } else {
            5.0_f32
        };

        if is_sel || is_hov {
            let hi_stroke = Stroke::new(
                sw + 5.0_f32,
                Color32::from_rgba_unmultiplied(ACC_2.r(), ACC_2.g(), ACC_2.b(), 140),
            );
            if !face_segs.is_empty() {
                for seg in &face_segs {
                    painter.line_segment(*seg, hi_stroke);
                }
            } else {
                painter.line_segment([p1, p2], hi_stroke);
            }
        }
        if th > 0.01 && vp.is_layer_visible(LayerKind::Edge) {
            if !face_segs.is_empty() {
                for seg in &face_segs {
                    painter.line_segment(*seg, Stroke::new(sw, COL_EDGE));
                }
            } else {
                painter.line_segment([p1, p2], Stroke::new(sw, COL_EDGE));
            }
        }

        let mid = Pos2::new((p1.x + p2.x) * 0.5, (p1.y + p2.y) * 0.5) + label_off;
        let lbl = if th > 0.01 {
            format!("F{face} {code}")
        } else {
            format!("F{face}")
        };
        painter.text(
            mid,
            Align2::CENTER_CENTER,
            lbl,
            FontId::monospace(10.0_f32),
            if th > 0.01 {
                Color32::from_rgb(174, 180, 184)
            } else {
                TX_3
            },
        );
    }

    // 3b. Skośne i 5-te (ścięty narożnik) proste krawędzie konturu (bez łuków)
    if panel.outline.len() >= 3 {
        let n = panel.outline.len();
        let tol = 1.0_f64;
        let mut slanted_indices: Vec<usize> = Vec::new();
        for i in 0..n {
            let a = &panel.outline[i];
            if a.bulge.abs() > 1e-4 {
                continue; // łuków nie oklejamy
            }
            let b = &panel.outline[(i + 1) % n];
            if (b.x - a.x).hypot(b.y - a.y) < 5.0 {
                continue;
            }
            let is_bbox_straight = ((a.y - panel.width).abs() < tol && (b.y - panel.width).abs() < tol)
                || (a.y.abs() < tol && b.y.abs() < tol)
                || ((a.x - panel.length).abs() < tol && (b.x - panel.length).abs() < tol)
                || (a.x.abs() < tol && b.x.abs() < tol);
            if !is_bbox_straight {
                slanted_indices.push(i);
            }
        }
        let center_scr = board_rect.center();
        for (ord, i) in slanted_indices.into_iter().enumerate() {
            let a = &panel.outline[i];
            let b = &panel.outline[(i + 1) % n];
            let sp1 = Pos2::new(sx(a.x), sy(a.y));
            let sp2 = Pos2::new(sx(b.x), sy(b.y));
            let is_hov = external_hover_outline_seg == Some(i);
            let sw = if a.banded { 3.5_f32 } else { 1.0_f32 };
            if is_hov {
                painter.line_segment(
                    [sp1, sp2],
                    Stroke::new(
                        sw + 5.0_f32,
                        Color32::from_rgba_unmultiplied(ACC_2.r(), ACC_2.g(), ACC_2.b(), 140),
                    ),
                );
            }
            if a.banded && vp.is_layer_visible(LayerKind::Edge) {
                painter.line_segment([sp1, sp2], Stroke::new(3.5_f32, COL_EDGE));
            }
            // Etykieta na zewnątrz skośnego boku (S1, S2, ...)
            let mid = Pos2::new((sp1.x + sp2.x) * 0.5, (sp1.y + sp2.y) * 0.5);
            let dir = sp2 - sp1;
            let nrm = Vec2::new(-dir.y, dir.x).normalized();
            let to_out = if (mid - center_scr).dot(nrm) >= 0.0 {
                nrm
            } else {
                -nrm
            };
            let lbl = format!("S{}", ord + 1);
            painter.text(
                mid + to_out * 14.0,
                Align2::CENTER_CENTER,
                lbl,
                FontId::monospace(10.0_f32),
                if a.banded {
                    Color32::from_rgb(174, 180, 184)
                } else {
                    TX_3
                },
            );
        }
    }

    // 4. Wymiary X / Y + napis pod formatką dla drugiej strony
    draw_dimensions(&painter, panel, board_rect);
    if is_upside_down_side {
        let side_txt = if is_second_pass {
            "DRUGA STRONA FORMATKI (_STR2)"
        } else {
            "DRUGA STRONA FORMATKI"
        };
        let turq = Color32::from_rgb(72, 214, 198);
        let galley = painter.layout_no_wrap(
            side_txt.to_string(),
            FontId::monospace(11.0_f32),
            turq,
        );
        let badge_center = Pos2::new(board_rect.center().x, board_rect.bottom() + 72.0);
        let badge_rect = Rect::from_center_size(badge_center, galley.size() + Vec2::new(14.0, 6.0));
        painter.rect_filled(badge_rect, 0.0_f32, Color32::from_rgb(14, 34, 35));
        painter.rect_stroke(
            badge_rect,
            0.0_f32,
            Stroke::new(1.0_f32, Color32::from_rgb(56, 198, 182)),
            StrokeKind::Inside,
        );
        painter.galley(
            Pos2::new(
                badge_center.x - galley.size().x * 0.5,
                badge_center.y - galley.size().y * 0.5,
            ),
            galley,
            turq,
        );
    }

    // 4b. Półprzezroczyste duchy operacji z drugiej strony / drugiego programu
    for gop in ghost_ops {
        let gkind = LayerKind::of_op(gop);
        if !vp.is_layer_visible(gkind) {
            continue;
        }
        draw_ghost_operation(&painter, gop, panel, scale, &sx, &sy);
    }

    // 5. Wykryte operacje B-Rep (wiercenia, Lamello P14, nuty)
    vp.hovered_op = None;
    for (idx, op) in panel.operations.iter().enumerate() {
        let kind = LayerKind::of_op(op);
        if !vp.is_layer_visible(kind) {
            continue;
        }
        let op_face = match op {
            Operation::VerticalDrill { face, .. }
            | Operation::HorizontalDrill { face, .. }
            | Operation::LamelloP14 { face, .. }
            | Operation::LamelloCabineo { face, .. }
            | Operation::Groove { face, .. }
            | Operation::MillPocket { face, .. } => *face,
            Operation::ContourCut { .. } => 5,
        };

        let is_sel = *selection == Some(Selection::Op(idx));
        let col = kind.color();
        let is_ghost = op_face == 6;

        let hit_rect = match op {
            Operation::VerticalDrill {
                face,
                x,
                y,
                diameter,
                is_through,
                ..
            } => {
                let c = Pos2::new(sx(*x), sy(*y));
                let r_mm = (*diameter as f32) * 0.5;
                let r = (r_mm * scale).max(1.2_f32);
                let is_lamello_imbus = !*is_through
                    && (*face == 5 || *face == 6)
                    && is_edge_lamello_key_hole(panel, *x, *y, *diameter);

                if is_lamello_imbus {
                    // Otwór pod klucz Clamex z lamello_p14_spec.md (#0a0a0a fill, #ecd2f7 stroke, kropka r=1.4px, bez linii krzyżyka)
                    painter.circle(
                        c,
                        r.max(2.2_f32),
                        Color32::from_rgb(10, 10, 10),
                        Stroke::new(if is_sel { 2.0_f32 } else { 1.1_f32 }, COL_LAMELLO_KEY),
                    );
                    painter.circle_filled(c, (1.4_f32).min(r * 0.65), COL_LAMELLO_KEY);
                    Rect::from_center_size(c, Vec2::splat((r + 5.0) * 2.0))
                } else if *is_through {
                    // Otwór przelotowy: pierścień skaluje się wyłącznie w milimetrach świata (bez puchnięcia przy oddalaniu!)
                    let r_thru = (r_mm * scale).max(0.65_f32);
                    let r_ring = (r_mm + 1.45_f32) * scale;
                    let fill_thru = Color32::from_rgba_unmultiplied(
                        COL_VDRILL_THRU.r(),
                        COL_VDRILL_THRU.g(),
                        COL_VDRILL_THRU.b(),
                        230,
                    );
                    painter.circle_filled(c, r_thru, fill_thru);
                    let ring_sw = if is_sel {
                        (1.9_f32).min((scale * 0.9).max(1.05_f32))
                    } else {
                        (scale * 0.48_f32).clamp(0.55_f32, 1.35_f32)
                    };
                    if r_ring > r_thru + 0.35_f32 {
                        painter.circle_stroke(c, r_ring, Stroke::new(ring_sw, COL_VDRILL_THRU));
                    }
                    Rect::from_center_size(c, Vec2::splat((r_ring.max(r_thru) + 4.0) * 2.0))
                } else if *face == 6 {
                    // Otwór nieprzelotowy robiony od dołu formatki (Face 6): pierścień (w X-Ray lekko przygaszony jako druga strona)
                    let ring_w = (1.5_f32).min((r * 0.55).max(0.95_f32));
                    let ring_col = if is_ghost && !is_sel {
                        Color32::from_rgba_unmultiplied(
                            COL_VDRILL.r(),
                            COL_VDRILL.g(),
                            COL_VDRILL.b(),
                            135,
                        )
                    } else {
                        COL_VDRILL
                    };
                    painter.circle_stroke(
                        c,
                        r,
                        Stroke::new(if is_sel { 2.1_f32 } else { ring_w }, ring_col),
                    );
                    Rect::from_center_size(c, Vec2::splat((r + 5.0) * 2.0))
                } else {
                    // Otwór nieprzelotowy z góry (Face 5): pełne kółko średnicy otworu
                    let fill_top = Color32::from_rgba_unmultiplied(
                        COL_VDRILL.r(),
                        COL_VDRILL.g(),
                        COL_VDRILL.b(),
                        225,
                    );
                    painter.circle_filled(c, r, fill_top);
                    if is_sel {
                        painter.circle_stroke(c, r, Stroke::new(1.8_f32, Color32::WHITE));
                    }
                    Rect::from_center_size(c, Vec2::splat((r + 5.0) * 2.0))
                }
            }
            Operation::HorizontalDrill {
                face,
                x,
                y,
                diameter,
                depth,
                ..
            } => {
                // Otwór boczny: czysty prostokątny kanał o średnicy otworu — bez kółka na krawędzi i bez linii środkowej
                let p1 = Pos2::new(sx(*x), sy(*y));
                let p2 = match face {
                    4 => Pos2::new(sx(*x + depth), sy(*y)),
                    3 => Pos2::new(sx(*x - depth), sy(*y)),
                    2 => Pos2::new(sx(*x), sy(*y + depth)),
                    1 => Pos2::new(sx(*x), sy(*y - depth)),
                    _ => p1,
                };
                let half_w = ((*diameter as f32) * 0.5 * scale).max(1.4_f32);
                let bar_rect = if (p1.y - p2.y).abs() < 0.5 {
                    Rect::from_min_max(
                        Pos2::new(p1.x.min(p2.x), p1.y - half_w),
                        Pos2::new(p1.x.max(p2.x), p1.y + half_w),
                    )
                } else {
                    Rect::from_min_max(
                        Pos2::new(p1.x - half_w, p1.y.min(p2.y)),
                        Pos2::new(p1.x + half_w, p1.y.max(p2.y)),
                    )
                };
                painter.rect_filled(
                    bar_rect,
                    0.0_f32,
                    Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 105),
                );
                painter.rect_stroke(
                    bar_rect,
                    0.0_f32,
                    Stroke::new(if is_sel { 1.8_f32 } else { 1.0_f32 }, col),
                    StrokeKind::Inside,
                );
                bar_rect.expand(4.0)
            }
            Operation::LamelloP14 {
                face,
                direction,
                x,
                y,
                max_depth,
                ..
            } => {
                let mut p14 = P14::default();
                let stroke_w = if is_sel { 2.0_f32 } else { 1.0_f32 };
                if (1..=4).contains(face) {
                    // Nuta w krawędzi — odcinek koła (21 pkt, cięciwa 69,56 mm przy h=14 mm), kolor #a98bd4
                    p14.edge_depth = *max_depth;
                    let (edge, s0) = match face {
                        1 => (Edge::F3, *x), // Tył (Y = W)
                        2 => (Edge::F1, *x), // Przód (Y = 0)
                        3 => (Edge::F2, *y), // Prawo (X = L)
                        _ => (Edge::F4, *y), // Lewo (X = 0)
                    };
                    let raw_pts = lamello_p14::edge_slot(&p14, edge, panel.length, panel.width, s0, 20);
                    let screen_pts: Vec<Pos2> =
                        raw_pts.iter().map(|q| Pos2::new(sx(q[0]), sy(q[1]))).collect();
                    let fill_col = Color32::from_rgba_unmultiplied(
                        COL_LAMELLO.r(),
                        COL_LAMELLO.g(),
                        COL_LAMELLO.b(),
                        51,
                    );
                    painter.add(Shape::convex_polygon(
                        screen_pts.clone(),
                        fill_col,
                        Stroke::NONE,
                    ));
                    painter.add(Shape::closed_line(
                        screen_pts.clone(),
                        Stroke::new(stroke_w, COL_LAMELLO),
                    ));
                    screen_bounds(&screen_pts).expand(4.0)
                } else {
                    // Gniazdo w powierzchni — kształt „kości” osadzony idealnie na środku (x, y)
                    let axis_along_u = *direction == 'X';
                    let fill_col = if is_ghost {
                        Color32::from_rgba_unmultiplied(122, 118, 206, 8)
                    } else {
                        Color32::from_rgba_unmultiplied(
                            COL_LAMELLO_FACE.r(),
                            COL_LAMELLO_FACE.g(),
                            COL_LAMELLO_FACE.b(),
                            52,
                        )
                    };
                    for part in face_socket_convex_parts(&p14, *x, *y, axis_along_u) {
                        let pts: Vec<Pos2> =
                            part.iter().map(|q| Pos2::new(sx(q[0]), sy(q[1]))).collect();
                        painter.add(Shape::convex_polygon(pts, fill_col, Stroke::NONE));
                    }
                    let outline_pts: Vec<Pos2> = lamello_p14::face_socket(&p14, *x, *y, axis_along_u)
                        .iter()
                        .map(|q| Pos2::new(sx(q[0]), sy(q[1])))
                        .collect();
                    if is_ghost {
                        let ghost_stroke = Color32::from_rgba_unmultiplied(126, 122, 210, 48);
                        draw_dashed_closed_poly(
                            &painter,
                            &outline_pts,
                            4.5,
                            4.5,
                            Stroke::new(0.95_f32, ghost_stroke),
                        );
                    } else {
                        painter.add(Shape::closed_line(
                            outline_pts.clone(),
                            Stroke::new(stroke_w, COL_LAMELLO_FACE),
                        ));
                    }
                    screen_bounds(&outline_pts).expand(4.0)
                }
            }
            Operation::LamelloCabineo {
                collar_depth,
                body_contour,
                collar_contour,
                ..
            } => {
                let stroke_w = if is_sel {
                    2.0_f32
                } else if is_ghost {
                    0.95_f32
                } else {
                    1.2_f32
                };
                let mut bounds = Rect::NOTHING;

                // 1. Opcjonalny płytki kołnierz pod zaślepkę (np. 1 mm górnym wrzecionem ATC) — sam kontur bez wypełnienia i bez kreskowania
                if collar_depth.is_some() && collar_contour.len() >= 2 {
                    let c_pts: Vec<Pos2> = tessellate_loop(collar_contour, 8.0)
                        .iter()
                        .map(|q| Pos2::new(sx(q[0]), sy(q[1])))
                        .collect();
                    if is_ghost {
                        let c_ghost = Stroke::new(
                            0.95_f32,
                            Color32::from_rgba_unmultiplied(
                                COL_CABINEO.r(),
                                COL_CABINEO.g(),
                                COL_CABINEO.b(),
                                if is_sel { 145 } else { 56 },
                            ),
                        );
                        draw_dashed_closed_poly(&painter, &c_pts, 4.5, 3.8, c_ghost);
                    } else {
                        let c_stroke = Stroke::new(
                            if is_sel { 1.7_f32 } else { 1.05_f32 },
                            Color32::from_rgba_unmultiplied(
                                COL_CABINEO.r(),
                                COL_CABINEO.g(),
                                COL_CABINEO.b(),
                                210,
                            ),
                        );
                        painter.add(Shape::closed_line(c_pts.clone(), c_stroke));
                    }
                    bounds = bounds.union(screen_bounds(&c_pts));
                }

                // 2. Pojedynczy kontur wynikowy z połączenia 3 okręgów Ø15 (jeden scalony obiekt bez 3 osobnych kół)
                let b_pts: Vec<Pos2> = tessellate_loop(body_contour, 7.0)
                    .iter()
                    .map(|q| Pos2::new(sx(q[0]), sy(q[1])))
                    .collect();
                if b_pts.len() >= 3 {
                    let b_fill = if is_ghost {
                        Color32::from_rgba_unmultiplied(
                            COL_CABINEO.r(),
                            COL_CABINEO.g(),
                            COL_CABINEO.b(),
                            10,
                        )
                    } else {
                        Color32::from_rgba_unmultiplied(
                            COL_CABINEO.r(),
                            COL_CABINEO.g(),
                            COL_CABINEO.b(),
                            58,
                        )
                    };
                    draw_filled_concave_poly(&painter, &b_pts, b_fill);
                    if is_ghost {
                        let ghost_col = Color32::from_rgba_unmultiplied(
                            COL_CABINEO.r(),
                            COL_CABINEO.g(),
                            COL_CABINEO.b(),
                            if is_sel { 155 } else { 62 },
                        );
                        draw_dashed_closed_poly(
                            &painter,
                            &b_pts,
                            4.5,
                            3.8,
                            Stroke::new(stroke_w, ghost_col),
                        );
                    } else {
                        painter.add(Shape::closed_line(
                            b_pts.clone(),
                            Stroke::new(stroke_w, COL_CABINEO),
                        ));
                    }
                    bounds = bounds.union(screen_bounds(&b_pts));
                }
                bounds.expand(4.0)
            }
            Operation::Groove {
                face,
                x,
                y,
                end_x,
                end_y,
                width,
                is_rabbet,
                prefer_saw,
                ..
            } => {
                let p1 = Pos2::new(sx(*x), sy(*y));
                let p2 = Pos2::new(sx(*end_x), sy(*end_y));
                let half_w = ((*width as f32) * 0.5 * scale).max(1.6_f32);
                let uses_saw = groove_uses_saw_blade(
                    *face,
                    *y,
                    *end_y,
                    *width,
                    *is_rabbet,
                    *prefer_saw,
                    cfg.saw_blade_thickness,
                    cfg.max_saw_groove_width,
                );
                let gcol = if uses_saw { COL_GROOVE } else { COL_MILL };

                let bar_rect = if (p1.y - p2.y).abs() < 0.5 {
                    Rect::from_min_max(
                        Pos2::new(p1.x.min(p2.x), p1.y - half_w),
                        Pos2::new(p1.x.max(p2.x), p1.y + half_w),
                    )
                } else if (p1.x - p2.x).abs() < 0.5 {
                    Rect::from_min_max(
                        Pos2::new(p1.x - half_w, p1.y.min(p2.y)),
                        Pos2::new(p1.x + half_w, p1.y.max(p2.y)),
                    )
                } else {
                    Rect::from_two_pos(p1, p2).expand(half_w)
                };

                painter.rect_filled(
                    bar_rect,
                    0.0_f32,
                    Color32::from_rgba_unmultiplied(
                        gcol.r(),
                        gcol.g(),
                        gcol.b(),
                        if is_ghost { 10 } else { 68 },
                    ),
                );
                let sw = if is_sel {
                    1.9_f32
                } else if is_ghost {
                    0.95_f32
                } else {
                    1.1_f32
                };
                if is_ghost {
                    let ghost_col = Color32::from_rgba_unmultiplied(
                        gcol.r(),
                        gcol.g(),
                        gcol.b(),
                        if is_sel { 155 } else { 62 },
                    );
                    let corners = [
                        bar_rect.left_top(),
                        bar_rect.right_top(),
                        bar_rect.right_bottom(),
                        bar_rect.left_bottom(),
                    ];
                    draw_dashed_closed_poly(
                        &painter,
                        &corners,
                        4.5,
                        3.8,
                        Stroke::new(sw, ghost_col),
                    );
                } else {
                    painter.rect_stroke(
                        bar_rect,
                        0.0_f32,
                        Stroke::new(sw, gcol),
                        StrokeKind::Inside,
                    );
                }
                let _ = groove_saw_passes(*width, cfg.saw_blade_thickness);
                bar_rect.expand(4.0)
            }
            Operation::MillPocket {
                is_through,
                circle,
                contour,
                ..
            } => {
                let sw = if is_sel {
                    2.0_f32
                } else if is_ghost && !*is_through {
                    0.95_f32
                } else {
                    1.2_f32
                };
                if let Some((cx, cy, dia)) = *circle {
                    let c = Pos2::new(sx(cx), sy(cy));
                    let r_mm = (dia as f32) * 0.5;
                    let r = (r_mm * scale).max(1.8_f32);
                    if *is_through {
                        painter.circle_filled(c, r, BG_CANVAS);
                        painter.circle_stroke(c, r, Stroke::new(sw, COL_MILL));
                        let inner_r = (r_mm - 1.5_f32) * scale;
                        if inner_r > 2.5_f32 && r - inner_r > 0.5_f32 {
                            painter.circle_stroke(
                                c,
                                inner_r,
                                Stroke::new(
                                    (scale * 0.45_f32).clamp(0.55_f32, 0.95_f32),
                                    Color32::from_rgba_unmultiplied(
                                        COL_MILL.r(),
                                        COL_MILL.g(),
                                        COL_MILL.b(),
                                        95,
                                    ),
                                ),
                            );
                        }
                    } else if is_ghost {
                        // Frezowanie z drugiej strony (Face 6 w X-Ray): półprzezroczysty, wyraźnie przygaszony duch z linią przerywaną
                        painter.circle_filled(
                            c,
                            r,
                            Color32::from_rgba_unmultiplied(
                                COL_MILL.r(),
                                COL_MILL.g(),
                                COL_MILL.b(),
                                10,
                            ),
                        );
                        let ghost_col = Color32::from_rgba_unmultiplied(
                            COL_MILL.r(),
                            COL_MILL.g(),
                            COL_MILL.b(),
                            if is_sel { 155 } else { 62 },
                        );
                        draw_dashed_circle(&painter, c, r, Stroke::new(sw, ghost_col));
                    } else {
                        painter.circle_filled(
                            c,
                            r,
                            Color32::from_rgba_unmultiplied(
                                COL_MILL.r(),
                                COL_MILL.g(),
                                COL_MILL.b(),
                                52,
                            ),
                        );
                        painter.circle_stroke(c, r, Stroke::new(sw, COL_MILL));
                    }
                    Rect::from_center_size(c, Vec2::splat((r + 4.0) * 2.0))
                } else {
                    let pts: Vec<Pos2> = tessellate_loop(contour, 8.0)
                        .iter()
                        .map(|q| Pos2::new(sx(q[0]), sy(q[1])))
                        .collect();
                    if pts.len() >= 3 {
                        if *is_through {
                            draw_filled_concave_poly(&painter, &pts, BG_CANVAS);
                            painter.add(Shape::closed_line(pts.clone(), Stroke::new(sw, COL_MILL)));
                        } else if is_ghost {
                            // Gniazdo frezowane z drugiej strony: przygaszony półprzezroczysty duch + styl przerywany
                            let gfill = Color32::from_rgba_unmultiplied(
                                COL_MILL.r(),
                                COL_MILL.g(),
                                COL_MILL.b(),
                                10,
                            );
                            let ghost_col = Color32::from_rgba_unmultiplied(
                                COL_MILL.r(),
                                COL_MILL.g(),
                                COL_MILL.b(),
                                if is_sel { 155 } else { 62 },
                            );
                            draw_filled_concave_poly(&painter, &pts, gfill);
                            draw_dashed_closed_poly(
                                &painter,
                                &pts,
                                4.5,
                                3.8,
                                Stroke::new(sw, ghost_col),
                            );
                        } else {
                            let fill = Color32::from_rgba_unmultiplied(
                                COL_MILL.r(),
                                COL_MILL.g(),
                                COL_MILL.b(),
                                52,
                            );
                            draw_filled_concave_poly(&painter, &pts, fill);
                            painter.add(Shape::closed_line(pts.clone(), Stroke::new(sw, COL_MILL)));
                        }
                    }
                    screen_bounds(&pts).expand(4.0)
                }
            }
            Operation::ContourCut {
                chain, scrap_poly, ..
            } => {
                if scrap_poly.len() >= 3 {
                    let s_pts: Vec<Pos2> = tessellate_loop(scrap_poly, 8.0)
                        .iter()
                        .map(|q| Pos2::new(sx(q[0]), sy(q[1])))
                        .collect();
                    draw_filled_concave_poly(
                        &painter,
                        &s_pts,
                        Color32::from_rgba_unmultiplied(
                            COL_MILL.r(),
                            COL_MILL.g(),
                            COL_MILL.b(),
                            if is_sel { 36 } else { 18 },
                        ),
                    );
                }
                let pts: Vec<Pos2> = tessellate_open_chain(chain, 6.0)
                    .iter()
                    .map(|q| Pos2::new(sx(q[0]), sy(q[1])))
                    .collect();
                if pts.len() >= 2 {
                    painter.add(Shape::line(
                        pts.clone(),
                        Stroke::new(if is_sel { 2.3_f32 } else { 1.45_f32 }, COL_MILL),
                    ));
                }
                screen_bounds(&pts).expand(5.0)
            }
        };

        let editable_mill =
            is_editable_milling_op(op, cfg.saw_blade_thickness, cfg.max_saw_groove_width);

        if is_sel {
            if editable_mill {
                let passes = plan_operation_passes(
                    op,
                    panel,
                    cfg.top_router_dia,
                    cfg.bottom_spindle_dia,
                    cfg.saw_blade_thickness,
                    cfg.max_saw_groove_width,
                );
                draw_selected_mill_passes_overlay(&painter, &passes, &sx, &sy);
            }

            let (bx0, by0, bx1, by1) = op_bbox_mm(op, panel);
            let sel_rect =
                Rect::from_two_pos(Pos2::new(sx(bx0), sy(by0)), Pos2::new(sx(bx1), sy(by1)))
                    .expand(6.0);
            painter.rect_stroke(
                sel_rect,
                0.0_f32,
                Stroke::new(1.1_f32, Color32::WHITE),
                StrokeKind::Outside,
            );
            let sel_lbl = if editable_mill && !is_second_pass {
                format!(
                    "N{:03} · {}  [kliknij ponownie: ścieżka]",
                    (idx + 1) * 10,
                    kind.short_name()
                )
            } else {
                format!("N{:03} · {}", (idx + 1) * 10, kind.short_name())
            };
            painter.text(
                Pos2::new(sel_rect.left(), sel_rect.top() - 4.0),
                Align2::LEFT_BOTTOM,
                sel_lbl,
                FontId::monospace(10.0_f32),
                Color32::WHITE,
            );
        }

        if let Some(pos) = pointer_pos {
            let hits = if let Operation::ContourCut { chain, .. } = op {
                let pts: Vec<Pos2> = tessellate_open_chain(chain, 8.0)
                    .iter()
                    .map(|q| Pos2::new(sx(q[0]), sy(q[1])))
                    .collect();
                is_near_open_poly(pos, &pts, 7.5)
                    || (vp.hovered_op.is_none() && hit_rect.contains(pos))
            } else {
                hit_rect.contains(pos)
            };
            if hits {
                vp.hovered_op = Some(idx);
            }
        }
    }

    // Obszar pływających przycisków w prawym górnym (obracanie/odbijanie) i prawym dolnym rogu (zoom/siatka)
    const CTRL_MARGIN: f32 = 14.0;
    const CTRL_BTN: f32 = 28.0;
    let orient_bar_rect = Rect::from_min_size(
        Pos2::new(
            rect.right() - CTRL_MARGIN - CTRL_BTN,
            rect.top() + CTRL_MARGIN,
        ),
        Vec2::new(CTRL_BTN, CTRL_BTN * 6.0),
    );
    let ctrl_bar_rect = Rect::from_min_size(
        Pos2::new(
            rect.right() - CTRL_MARGIN - CTRL_BTN,
            rect.bottom() - CTRL_MARGIN - CTRL_BTN * 4.0,
        ),
        Vec2::new(CTRL_BTN, CTRL_BTN * 4.0),
    );
    let pointer_on_ctrl = pointer_pos
        .is_some_and(|p| ctrl_bar_rect.contains(p) || orient_bar_rect.contains(p));

    let mut click_mill_editor_op: Option<usize> = None;
    if clicked && !pointer_on_ctrl {
        if let Some(op_idx) = vp.hovered_op {
            let already_selected = *selection == Some(Selection::Op(op_idx));
            if already_selected
                && !is_second_pass
                && panel.operations.get(op_idx).is_some_and(|op| {
                    is_editable_milling_op(op, cfg.saw_blade_thickness, cfg.max_saw_groove_width)
                })
            {
                click_mill_editor_op = Some(op_idx);
            } else {
                *selection = Some(Selection::Op(op_idx));
            }
        } else if let Some(edge_face) = vp.hovered_edge {
            *selection = Some(Selection::Edge(edge_face));
        } else {
            *selection = None;
        }
    }

    // 6. Łapy zaciskowe — stała proporcja wysokości i szerokości, odsunięte powyżej formatki i napisu F2
    let clamps = compute_clamps(panel, cfg);
    for (i, c) in clamps.iter().enumerate() {
        let raw_rect =
            Rect::from_two_pos(Pos2::new(sx(c.x0), sy(c.y0)), Pos2::new(sx(c.x1), sy(c.y1)));
        // Dopilnuj minimalnego odstępu 22 px ponad górną krawędzią formatki (aby nigdy nie najść na F2 ani otwory)
        let min_clear_bottom = oy_top - 22.0_f32;
        let shift_up = (raw_rect.bottom() - min_clear_bottom).max(0.0_f32);
        let crect = raw_rect.translate(Vec2::new(0.0_f32, -shift_up));

        let lip_h = (crect.height() * 0.16_f32).clamp(2.0_f32, 6.0_f32);
        let lip_rect = Rect::from_min_max(
            Pos2::new(crect.left(), crect.bottom() - lip_h),
            crect.right_bottom(),
        );
        let fill = Color32::from_rgba_unmultiplied(35, 39, 42, 238);
        let stroke = Color32::from_rgb(90, 99, 106);
        let lip_col = Color32::from_rgb(58, 65, 72);
        painter.rect_filled(crect, 0.0_f32, fill);
        painter.rect_filled(lip_rect, 0.0_f32, lip_col);
        painter.rect_stroke(crect, 0.0_f32, Stroke::new(1.0_f32, stroke), StrokeKind::Inside);

        let body_h = (crect.height() - lip_h).max(0.0_f32);
        if crect.width() >= 28.0 && body_h >= 10.0 {
            let fsz = (crect.width() * 0.115).clamp(7.0_f32, 12.5_f32);
            painter.text(
                Pos2::new(crect.center().x, crect.top() + body_h * 0.5),
                Align2::CENTER_CENTER,
                format!("Łapa {}", i + 1),
                FontId::monospace(fsz),
                TX_2,
            );
        }
    }

    // 7. Bolec pozycjonujący — czerwono-różowy okrąg, skalowany proporcjonalnie, bez linii środkowych i bez podpisu
    let pin_center = Pos2::new(
        ox_right + (cfg.pin_dx_mm as f32) * scale,
        oy_top + (cfg.pin_dy_mm.min(panel.width * 0.5) as f32) * scale,
    );
    let pin_r = (((cfg.pin_dia_mm * 0.5) as f32) * scale).max(2.0_f32);
    painter.circle(
        pin_center,
        pin_r,
        Color32::from_rgba_unmultiplied(242, 134, 156, 215),
        Stroke::new(1.3_f32, Color32::from_rgb(224, 66, 96)),
    );

    // 8. Punkt zerowy (0,0) w prawym górnym narożniku formatki — skalowany i odsunięty na zewnątrz krawędzi
    draw_origin_gizmo(&painter, Pos2::new(ox_right, oy_top), board_rect);

    // 9. Nakładka lewa górna
    let ovl_pos = rect.left_top() + Vec2::new(12.0, 10.0);
    painter.text(
        ovl_pos,
        Align2::LEFT_TOP,
        format!("{}  [ID: {}]", panel.name, panel.id),
        FontId::monospace(11.5_f32),
        TX,
    );
    let side_tag = if is_upside_down_side {
        if is_second_pass {
            "  ·  Druga strona (_STR2)"
        } else {
            "  ·  Druga strona"
        }
    } else {
        ""
    };
    painter.text(
        ovl_pos + Vec2::new(0.0, 16.0),
        Align2::LEFT_TOP,
        format!(
            "{} × {} × {} mm{}",
            format_num(panel.length),
            format_num(panel.width),
            format_num(panel.thickness),
            side_tag
        ),
        FontId::monospace(10.5_f32),
        if is_upside_down_side {
            Color32::from_rgb(72, 214, 198)
        } else {
            TX_2
        },
    );
    if manual_skip {
        painter.text(
            ovl_pos + Vec2::new(0.0, 32.0),
            Align2::LEFT_TOP,
            "POMIJANA PRZY EKSPORCIE",
            FontId::monospace(10.5_f32),
            WARN,
        );
    }

    // 11a. Pływające przyciski obracania i odbijania w prawym górnym rogu wzdłuż prawej krawędzi
    let has_lamello_p14 = panel
        .operations
        .iter()
        .chain(ghost_ops.iter())
        .any(|op| matches!(op, Operation::LamelloP14 { .. }));
    let mut action = draw_floating_orient_controls(
        ui,
        &painter,
        orient_bar_rect,
        has_user_transforms,
        has_lamello_p14,
    );
    if matches!(action, ViewportAction::None) {
        if let Some(ed_idx) = click_mill_editor_op {
            action = ViewportAction::OpenMillEditor(ed_idx);
        }
    }

    // 11b. Pływające przyciski w prawym dolnym rogu (identyczny odstęp 14 px od prawej krawędzi i od dolnej legendy):
    //      [1] Przybliż (+)   [2] Oddal (−)   [3] Centruj widok (celownik narożny)   [4] Siatka (kratka z 4 linii)
    draw_floating_viewport_controls(ui, &painter, ctrl_bar_rect, vp, true);

    // 12. Podpowiedź na pasku stanu + wąskie menu kontekstowe PPM
    if response.hovered() && !pointer_on_ctrl {
        let can_edit_hov = vp.hovered_op.is_some_and(|oi| {
            !is_second_pass
                && panel.operations.get(oi).is_some_and(|op| {
                    is_editable_milling_op(op, cfg.saw_blade_thickness, cfg.max_saw_groove_width)
                })
        });
        if can_edit_hov {
            ui_kit::set_hint(
                ui.ctx(),
                "Kliknij ponownie lub PPM: edytuj ścieżkę frezowania · Kółko: zoom do kursora",
            );
        } else {
            ui_kit::set_hint(
                ui.ctx(),
                "Kółko: zoom do kursora · ŚPM / przeciągnij: przesuń · Dwuklik ŚPM / F: dopasuj · PPM: menu",
            );
        }
    }

    if response.secondary_clicked() && !pointer_on_ctrl {
        vp.ctx_menu_pos = response.interact_pointer_pos().or(pointer_pos);
        vp.ctx_menu_op = vp.hovered_op;
        if let Some(op_i) = vp.hovered_op {
            *selection = Some(Selection::Op(op_i));
        }
    }

    let editable_ctx_op = vp.ctx_menu_op.filter(|&oi| {
        !is_second_pass
            && panel.operations.get(oi).is_some_and(|op| {
                is_editable_milling_op(op, cfg.saw_blade_thickness, cfg.max_saw_groove_width)
            })
    });
    let mut menu_pos = vp.ctx_menu_pos;
    let ctx_clone = ui.ctx().clone();
    show_context_menu(&ctx_clone, "cad_vp_ppm", &mut menu_pos, |m| {
        if let Some(ed_op) = editable_ctx_op {
            if m.item(Some(Icon::Edit), "Edytuj ścieżkę frezu…", "", true) {
                action = ViewportAction::OpenMillEditor(ed_op);
            }
            m.separator();
        }
        if m.item(Some(Icon::Fit), "Dopasuj widok", "F", true) {
            vp.reset_camera();
        }
        if m.item(Some(Icon::Search), "Powiększenie 100%", "", (vp.zoom - 1.0).abs() > 0.01) {
            vp.zoom = 1.0;
            vp.pan = Vec2::ZERO;
        }
        let grid_lbl = if vp.show_grid {
            "Ukryj siatkę CAD"
        } else {
            "Pokaż siatkę CAD"
        };
        if m.item(Some(Icon::Grid), grid_lbl, "G", true) {
            vp.show_grid = !vp.show_grid;
        }
        m.separator();
        if m.item(Some(Icon::RotateCw), "Obróć +90°", "", true) {
            action = ViewportAction::Transform(PanelTransform::Rotate90Plus);
        }
        if m.item(Some(Icon::RotateCcw), "Obróć -90°", "", true) {
            action = ViewportAction::Transform(PanelTransform::Rotate90Minus);
        }
        if m.item(Some(Icon::FlipV), "Odwróć stronę (F5/F6)", "", true) {
            action = ViewportAction::Transform(PanelTransform::FlipUpsideDown);
        }
        if m.item(Some(Icon::Reset), "Resetuj orientację", "", has_user_transforms) {
            action = ViewportAction::ResetTransforms;
        }
    });
    vp.ctx_menu_pos = menu_pos;

    // 13. Tooltip
    if !pointer_on_ctrl && vp.ctx_menu_pos.is_none() {
        if let Some(pos) = pointer_pos {
            if let Some(op_idx) = vp.hovered_op {
                if let Some(op) = panel.operations.get(op_idx) {
                    let tip = format!("N{:03} · {}", (op_idx + 1) * 10, op);
                    draw_tooltip(&painter, pos + Vec2::new(14.0, 14.0), &tip);
                }
            } else if let Some(edge_face) = vp.hovered_edge {
                let code = panel.edges.code_label(edge_face);
                let tip = format!("{}\n{}", edge_face_label(edge_face), code);
                draw_tooltip(&painter, pos + Vec2::new(14.0, 14.0), &tip);
            }
        }
    }

    action
}

fn draw_floating_orient_controls(
    ui: &mut egui::Ui,
    painter: &egui::Painter,
    bar_rect: Rect,
    has_user_transforms: bool,
    has_lamello_p14: bool,
) -> ViewportAction {
    let mut action = ViewportAction::None;
    let btn_w = bar_rect.width();
    let btn_h = bar_rect.height() / 6.0_f32;

    painter.rect_filled(bar_rect, 0.0_f32, Color32::from_rgb(20, 20, 20));

    let items: [(Option<PanelTransform>, &str); 6] = [
        (
            Some(PanelTransform::Rotate90Plus),
            "Obróć o +90° (zgodnie z ruchem wskazówek zegara)",
        ),
        (
            Some(PanelTransform::Rotate90Minus),
            "Obróć o −90° (przeciwnie do ruchu wskazówek zegara)",
        ),
        (
            Some(PanelTransform::MirrorTopBottom),
            "Lustrzane odbicie Góra / Dół (zamienia krawędź przy łapach z przeciwną bez zmiany strony Z)",
        ),
        (
            Some(PanelTransform::MirrorLeftRight),
            "Lustrzane odbicie Prawo / Lewo (zamienia prawą i lewą krawędź bez zmiany strony Z)",
        ),
        (
            Some(PanelTransform::FlipUpsideDown),
            "Obróć formatkę do góry nogami (przewrót Góra↔Dół + obrót 180° — otwory przy łapach przechodzą na przeciwny bok jako wiercone od dołu)",
        ),
        (
            None,
            "Reset orientacji — przywróć domyślne ułożenie wyznaczone przez silnik",
        ),
    ];

    for (idx, (xf_opt, tip)) in items.iter().enumerate() {
        let r = Rect::from_min_size(
            Pos2::new(bar_rect.left(), bar_rect.top() + (idx as f32) * btn_h),
            Vec2::new(btn_w, btn_h),
        );
        let is_reset = xf_opt.is_none();
        let is_mirror = matches!(
            xf_opt,
            Some(PanelTransform::MirrorTopBottom | PanelTransform::MirrorLeftRight)
        );
        let mirror_blocked = is_mirror && has_lamello_p14;
        let enabled = (!is_reset || has_user_transforms) && !mirror_blocked;

        let mut resp = ui.interact(r, egui::Id::new(("vp_orient_btn", idx)), Sense::click());
        if enabled {
            resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        }
        let eff_tip = if mirror_blocked {
            "Zablokowane: formatka zawiera gniazda Lamello P14 (odbicie lustrzane jest niedozwolone)"
        } else {
            *tip
        };
        resp = resp.on_hover_text(eff_tip);

        let down = enabled && resp.is_pointer_button_down_on();
        let hov = enabled && resp.hovered();

        let bg = if down {
            Color32::from_rgb(14, 58, 73)
        } else if hov {
            Color32::from_rgb(34, 40, 44)
        } else if is_reset && has_user_transforms {
            BG_SEL
        } else {
            Color32::from_rgb(20, 20, 20)
        };
        painter.rect_filled(r, 0.0_f32, bg);

        if idx > 0 {
            painter.line_segment([r.left_top(), r.right_top()], Stroke::new(1.0_f32, LINE_2));
        }

        let icon_col = if !enabled {
            Color32::from_rgba_unmultiplied(TX_3.r(), TX_3.g(), TX_3.b(), 110)
        } else if down || hov {
            Color32::WHITE
        } else if is_reset && has_user_transforms {
            ACC_2
        } else {
            TX
        };
        let c = if down {
            r.center() + Vec2::new(0.0_f32, 1.0_f32)
        } else {
            r.center()
        };

        draw_orient_icon(painter, c, idx, icon_col);

        if enabled && resp.clicked() {
            action = match xf_opt {
                Some(xf) => ViewportAction::Transform(*xf),
                None => ViewportAction::ResetTransforms,
            };
        }
    }

    painter.rect_stroke(
        bar_rect,
        0.0_f32,
        Stroke::new(1.0_f32, LINE_2),
        StrokeKind::Inside,
    );

    action
}

fn draw_orient_icon(painter: &egui::Painter, c: Pos2, idx: usize, col: Color32) {
    let s = Stroke::new(1.35_f32, col);
    match idx {
        0 => {
            // +90° (łuk zgodnie z ruchem wskazówek zegara + grot + mały plus w środku)
            draw_arc_poly(painter, c, 6.4_f32, -2.35_f32, 1.35_f32, s);
            let tip = c + Vec2::new(6.4_f32 * 1.35_f32.cos(), 6.4_f32 * 1.35_f32.sin());
            painter.line_segment([tip, tip + Vec2::new(-1.2, -3.6)], s);
            painter.line_segment([tip, tip + Vec2::new(3.1, -2.0)], s);
            let ps = Stroke::new(1.15_f32, col);
            painter.line_segment([c - Vec2::new(2.2, 0.0), c + Vec2::new(2.2, 0.0)], ps);
            painter.line_segment([c - Vec2::new(0.0, 2.2), c + Vec2::new(0.0, 2.2)], ps);
        }
        1 => {
            // −90° (łuk przeciwnie do ruchu wskazówek zegara + grot + mały minus w środku)
            draw_arc_poly(painter, c, 6.4_f32, -0.79_f32, -4.49_f32, s);
            let a = -4.49_f32;
            let tip = c + Vec2::new(6.4_f32 * a.cos(), 6.4_f32 * a.sin());
            painter.line_segment([tip, tip + Vec2::new(1.2, -3.6)], s);
            painter.line_segment([tip, tip + Vec2::new(-3.1, -2.0)], s);
            let ms = Stroke::new(1.15_f32, col);
            painter.line_segment([c - Vec2::new(2.2, 0.0), c + Vec2::new(2.2, 0.0)], ms);
        }
        2 => {
            // Lustro Góra / Dół (pozioma oś przerywana + trójkąt górny i dolny)
            let axis_s = Stroke::new(1.1_f32, col);
            for dx in [-6.5_f32, -1.5_f32, 3.5_f32] {
                painter.line_segment(
                    [c + Vec2::new(dx, 0.0), c + Vec2::new(dx + 3.0, 0.0)],
                    axis_s,
                );
            }
            // Górny trójkąt
            painter.add(Shape::closed_line(
                vec![
                    c + Vec2::new(-4.5, -2.3),
                    c + Vec2::new(4.5, -2.3),
                    c + Vec2::new(0.0, -6.8),
                ],
                s,
            ));
            // Dolny trójkąt (wypełniony delikatnie dla czytelności odbicia)
            let bot_tri = vec![
                c + Vec2::new(-4.5, 2.3),
                c + Vec2::new(0.0, 6.8),
                c + Vec2::new(4.5, 2.3),
            ];
            painter.add(Shape::convex_polygon(
                bot_tri.clone(),
                Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 70),
                Stroke::NONE,
            ));
            painter.add(Shape::closed_line(bot_tri, s));
        }
        3 => {
            // Lustro Prawo / Lewo (pionowa oś przerywana + trójkąt lewy i prawy)
            let axis_s = Stroke::new(1.1_f32, col);
            for dy in [-6.5_f32, -1.5_f32, 3.5_f32] {
                painter.line_segment(
                    [c + Vec2::new(0.0, dy), c + Vec2::new(0.0, dy + 3.0)],
                    axis_s,
                );
            }
            // Lewy trójkąt
            painter.add(Shape::closed_line(
                vec![
                    c + Vec2::new(-2.3, -4.5),
                    c + Vec2::new(-2.3, 4.5),
                    c + Vec2::new(-6.8, 0.0),
                ],
                s,
            ));
            // Prawy trójkąt
            let right_tri = vec![
                c + Vec2::new(2.3, -4.5),
                c + Vec2::new(6.8, 0.0),
                c + Vec2::new(2.3, 4.5),
            ];
            painter.add(Shape::convex_polygon(
                right_tri.clone(),
                Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 70),
                Stroke::NONE,
            ));
            painter.add(Shape::closed_line(right_tri, s));
        }
        4 => {
            // Przewrót formatki do góry nogami (przekrój płyty w poziomie + łuk przewrotu góra↔dół)
            let plate = Rect::from_center_size(c, Vec2::new(11.0, 2.6));
            painter.rect_filled(
                plate,
                0.0_f32,
                Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 90),
            );
            painter.rect_stroke(plate, 0.0_f32, Stroke::new(1.0_f32, col), StrokeKind::Inside);
            // Półkolista strzałka przewrotu z góry na dół wokół osi poziomej
            draw_arc_poly(painter, c, 6.8_f32, -1.95_f32, 1.95_f32, s);
            let bot_tip = c + Vec2::new(6.8_f32 * 1.95_f32.cos(), 6.8_f32 * 1.95_f32.sin());
            painter.line_segment([bot_tip, bot_tip + Vec2::new(3.2, -0.5)], s);
            painter.line_segment([bot_tip, bot_tip + Vec2::new(1.1, -3.1)], s);
            let top_tip = c + Vec2::new(6.8_f32 * (-1.95_f32).cos(), 6.8_f32 * (-1.95_f32).sin());
            painter.line_segment([top_tip, top_tip + Vec2::new(3.2, 0.5)], s);
            painter.line_segment([top_tip, top_tip + Vec2::new(1.1, 3.1)], s);
        }
        _ => {
            // Reset orientacji (okrągła strzałka powrotu z kropką bazową w środku)
            draw_arc_poly(painter, c, 5.8_f32, -2.25_f32, 2.45_f32, s);
            let tip = c + Vec2::new(5.8_f32 * (-2.25_f32).cos(), 5.8_f32 * (-2.25_f32).sin());
            painter.line_segment([tip, tip + Vec2::new(3.3, -0.3)], s);
            painter.line_segment([tip, tip + Vec2::new(0.4, 3.3)], s);
            painter.circle_filled(c, 1.4_f32, col);
        }
    }
}

fn draw_arc_poly(
    painter: &egui::Painter,
    center: Pos2,
    radius: f32,
    a0: f32,
    a1: f32,
    stroke: Stroke,
) {
    let steps = 14usize;
    let pts: Vec<Pos2> = (0..=steps)
        .map(|i| {
            let t = (i as f32) / (steps as f32);
            let a = a0 + (a1 - a0) * t;
            center + Vec2::new(radius * a.cos(), radius * a.sin())
        })
        .collect();
    painter.add(Shape::line(pts, stroke));
}

fn draw_floating_viewport_controls(
    ui: &mut egui::Ui,
    painter: &egui::Painter,
    bar_rect: Rect,
    vp: &mut ViewportState,
    show_grid_btn: bool,
) {
    let count = if show_grid_btn { 4usize } else { 3usize };
    let btn_h = bar_rect.height() / (count as f32);
    let btn_w = bar_rect.width();

    painter.rect_filled(bar_rect, 0.0_f32, Color32::from_rgb(20, 20, 20));

    let tips = [
        "Przybliż (+)",
        "Oddal (−)",
        "Wycentruj i dopasuj widok (F)",
        "Pokaż / ukryj siatkę (G)",
    ];

    for (idx, tip) in tips[..count].iter().enumerate() {
        let r = Rect::from_min_size(
            Pos2::new(bar_rect.left(), bar_rect.top() + (idx as f32) * btn_h),
            Vec2::new(btn_w, btn_h),
        );
        let resp = ui
            .interact(r, egui::Id::new(("vp_float_btn", idx)), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(*tip);

        let down = resp.is_pointer_button_down_on();
        let hov = resp.hovered();
        let toggled_on = idx == 3 && vp.show_grid;

        let bg = if down {
            Color32::from_rgb(14, 58, 73)
        } else if hov {
            Color32::from_rgb(34, 40, 44)
        } else if toggled_on {
            BG_SEL
        } else {
            Color32::from_rgb(20, 20, 20)
        };
        painter.rect_filled(r, 0.0_f32, bg);

        if idx > 0 {
            painter.line_segment(
                [r.left_top(), r.right_top()],
                Stroke::new(1.0_f32, LINE_2),
            );
        }

        let icon_col = if down || hov {
            Color32::WHITE
        } else if toggled_on {
            ACC_2
        } else {
            TX
        };
        let c = if down {
            r.center() + Vec2::new(0.0_f32, 1.0_f32)
        } else {
            r.center()
        };
        let stroke = Stroke::new(1.4_f32, icon_col);

        match idx {
            0 => {
                // + (Przybliż)
                painter.line_segment([c - Vec2::new(5.0, 0.0), c + Vec2::new(5.0, 0.0)], stroke);
                painter.line_segment([c - Vec2::new(0.0, 5.0), c + Vec2::new(0.0, 5.0)], stroke);
            }
            1 => {
                // − (Oddal)
                painter.line_segment([c - Vec2::new(5.0, 0.0), c + Vec2::new(5.0, 0.0)], stroke);
            }
            2 => {
                // Ikona centrowania / dopasowania widoku (4 narożniki kadru + punkt centralny)
                let d = 6.0_f32;
                let a = 3.2_f32;
                let s = Stroke::new(1.3_f32, icon_col);
                // Lewy górny
                painter.line_segment(
                    [c + Vec2::new(-d, -d), c + Vec2::new(-d + a, -d)],
                    s,
                );
                painter.line_segment(
                    [c + Vec2::new(-d, -d), c + Vec2::new(-d, -d + a)],
                    s,
                );
                // Prawy górny
                painter.line_segment([c + Vec2::new(d, -d), c + Vec2::new(d - a, -d)], s);
                painter.line_segment([c + Vec2::new(d, -d), c + Vec2::new(d, -d + a)], s);
                // Lewy dolny
                painter.line_segment([c + Vec2::new(-d, d), c + Vec2::new(-d + a, d)], s);
                painter.line_segment([c + Vec2::new(-d, d), c + Vec2::new(-d, d - a)], s);
                // Prawy dolny
                painter.line_segment([c + Vec2::new(d, d), c + Vec2::new(d - a, d)], s);
                painter.line_segment([c + Vec2::new(d, d), c + Vec2::new(d, d - a)], s);
                // Środek kadru
                painter.circle_filled(c, 1.6_f32, icon_col);
            }
            _ => {
                // Kratka z 4 linii (2 pionowe + 2 poziome) do ukrywania / pokazywania siatki
                let ext = 6.5_f32;
                let off = 2.4_f32;
                let gs = Stroke::new(1.2_f32, icon_col);
                painter.line_segment(
                    [c + Vec2::new(-off, -ext), c + Vec2::new(-off, ext)],
                    gs,
                );
                painter.line_segment(
                    [c + Vec2::new(off, -ext), c + Vec2::new(off, ext)],
                    gs,
                );
                painter.line_segment(
                    [c + Vec2::new(-ext, -off), c + Vec2::new(ext, -off)],
                    gs,
                );
                painter.line_segment(
                    [c + Vec2::new(-ext, off), c + Vec2::new(ext, off)],
                    gs,
                );
            }
        }

        if resp.clicked() {
            match idx {
                0 => vp.zoom = (vp.zoom * 1.25).clamp(0.45, 8.0),
                1 => vp.zoom = (vp.zoom / 1.25).clamp(0.45, 8.0),
                2 => vp.reset_camera(),
                _ => vp.show_grid = !vp.show_grid,
            }
        }
    }

    painter.rect_stroke(
        bar_rect,
        0.0_f32,
        Stroke::new(1.0_f32, LINE_2),
        StrokeKind::Inside,
    );

    // Klikalny wskaźnik powiększenia % po lewej od dolnej krawędzi paska zoomu (klik = powrót do 100%)
    let pct_rect = Rect::from_min_size(
        Pos2::new(bar_rect.left() - 50.0, bar_rect.bottom() - 24.0),
        Vec2::new(46.0, 24.0),
    );
    let pct_resp = ui
        .interact(
            pct_rect,
            ui.id().with(("vp_zoom_pct_chip", show_grid_btn)),
            Sense::click(),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text("Aktualny zoom — kliknij, aby przywrócić 100%");
    let pct_hov = pct_resp.hovered();
    painter.rect_filled(
        pct_rect,
        0.0_f32,
        if pct_hov { BG_3 } else { Color32::from_rgb(20, 20, 20) },
    );
    painter.rect_stroke(
        pct_rect,
        0.0_f32,
        Stroke::new(1.0_f32, if pct_hov { ACC } else { LINE_2 }),
        StrokeKind::Inside,
    );
    painter.text(
        pct_rect.center(),
        Align2::CENTER_CENTER,
        format!("{:.0}%", vp.zoom * 100.0),
        FontId::monospace(FS_XS),
        if (vp.zoom - 1.0).abs() > 0.01 { ACC_2 } else { TX_2 },
    );
    if pct_resp.clicked() {
        vp.zoom = 1.0;
        vp.pan = Vec2::ZERO;
    }
}

fn draw_metric_grid(
    painter: &egui::Painter,
    rect: Rect,
    ox_right: f32,
    oy_top: f32,
    scale: f32,
    cfg_step_mm: f32,
) {
    let base_step = cfg_step_mm.clamp(10.0, 500.0);
    let step_mm = if base_step * scale < 14.0 {
        base_step * 5.0
    } else {
        base_step
    };
    let major_step = step_mm * 5.0;

    // x_mm rośnie w lewo od ox_right: sx = ox_right - x_mm * scale
    let x_min_mm = (ox_right - rect.right()) / scale;
    let x_max_mm = (ox_right - rect.left()) / scale;
    // y_mm rośnie w dół od oy_top: sy = oy_top + y_mm * scale
    let y_min_mm = (rect.top() - oy_top) / scale;
    let y_max_mm = (rect.bottom() - oy_top) / scale;

    let mut x = (x_min_mm / step_mm).ceil() * step_mm;
    while x <= x_max_mm {
        let sx = ox_right - x * scale;
        let is_major = (x / major_step - (x / major_step).round()).abs() < 0.01;
        let col = if is_major {
            Color32::from_rgb(30, 30, 30)
        } else {
            Color32::from_rgb(22, 22, 22)
        };
        painter.line_segment(
            [Pos2::new(sx, rect.top()), Pos2::new(sx, rect.bottom())],
            Stroke::new(1.0_f32, col),
        );
        x += step_mm;
    }

    let mut y = (y_min_mm / step_mm).ceil() * step_mm;
    while y <= y_max_mm {
        let sy = oy_top + y * scale;
        let is_major = (y / major_step - (y / major_step).round()).abs() < 0.01;
        let col = if is_major {
            Color32::from_rgb(30, 30, 30)
        } else {
            Color32::from_rgb(22, 22, 22)
        };
        painter.line_segment(
            [Pos2::new(rect.left(), sy), Pos2::new(rect.right(), sy)],
            Stroke::new(1.0_f32, col),
        );
        y += step_mm;
    }
}

fn draw_diagonal_hatch(painter: &egui::Painter, rect: Rect, step: f32, col: Color32) {
    let stroke = Stroke::new(1.0_f32, col);
    let mut d = -rect.height();
    while d < rect.width() {
        let x1 = (rect.left() + d).max(rect.left());
        let y1 = rect.top() + (x1 - (rect.left() + d));
        let y2 = rect.bottom().min(rect.top() + (rect.right() - (rect.left() + d)));
        let x2 = rect.left() + d + (y2 - rect.top());
        if x1 <= rect.right() && y1 <= rect.bottom() && x2 >= rect.left() && y2 >= rect.top() {
            painter.line_segment([Pos2::new(x1, y1), Pos2::new(x2, y2)], stroke);
        }
        d += step;
    }
}

/// Rysuje zamkniętą linię przerywaną z ciągłym przenoszeniem fazy łuku wzdłuż wszystkich wierzchołków
/// (dzięki czemu gęsto teselowane półkola np. na główkach kości Lamello P14 mają identyczny duchowy wzór kreskowania jak proste odcinki).
fn draw_dashed_closed_poly(
    painter: &egui::Painter,
    pts: &[Pos2],
    dash_len: f32,
    gap_len: f32,
    stroke: Stroke,
) {
    let n = pts.len();
    if n < 2 {
        return;
    }
    let dash = dash_len.max(1.0);
    let gap = gap_len.max(1.0);
    let period = dash + gap;

    let mut phase = 0.0_f32;
    let mut cur_dash: Vec<Pos2> = Vec::with_capacity(8);

    for i in 0..n {
        let mut a = pts[i];
        let b = pts[(i + 1) % n];
        let mut seg_rem = (b - a).length();
        if seg_rem < 1e-3 {
            continue;
        }
        let dir = (b - a) / seg_rem;

        while seg_rem > 1e-3 {
            if phase < dash {
                let take = (dash - phase).min(seg_rem);
                if cur_dash.is_empty() {
                    cur_dash.push(a);
                }
                let next_p = a + dir * take;
                cur_dash.push(next_p);
                a = next_p;
                seg_rem -= take;
                phase += take;
                if phase >= dash - 1e-4 {
                    if cur_dash.len() >= 2 {
                        painter.add(Shape::line(std::mem::take(&mut cur_dash), stroke));
                    } else {
                        cur_dash.clear();
                    }
                }
            } else {
                let take = (period - phase).min(seg_rem);
                a += dir * take;
                seg_rem -= take;
                phase += take;
                if phase >= period - 1e-4 {
                    phase = 0.0_f32;
                }
            }
        }
    }

    if cur_dash.len() >= 2 {
        painter.add(Shape::line(cur_dash, stroke));
    }
}

/// Rysuje półprzezroczysty „duch” operacji znajdującej się po drugiej stronie formatki
/// (np. dolne gniazda Lamello w widoku strony głównej albo operacje 1. programu w podglądzie `_STR2`).
fn draw_ghost_operation(
    painter: &egui::Painter,
    op: &Operation,
    panel: &PanelProgram,
    scale: f32,
    sx: &dyn Fn(f64) -> f32,
    sy: &dyn Fn(f64) -> f32,
) {
    match op {
        Operation::LamelloP14 {
            face,
            direction,
            x,
            y,
            max_depth,
            ..
        } => {
            let mut p14 = P14::default();
            if (1..=4).contains(face) {
                p14.edge_depth = *max_depth;
                let (edge, s0) = match face {
                    1 => (Edge::F3, *x),
                    2 => (Edge::F1, *x),
                    3 => (Edge::F2, *y),
                    _ => (Edge::F4, *y),
                };
                let raw_pts = lamello_p14::edge_slot(&p14, edge, panel.length, panel.width, s0, 20);
                let screen_pts: Vec<Pos2> =
                    raw_pts.iter().map(|q| Pos2::new(sx(q[0]), sy(q[1]))).collect();
                let fill_col = Color32::from_rgba_unmultiplied(118, 114, 198, 7);
                let stroke_col = Color32::from_rgba_unmultiplied(124, 120, 206, 44);
                painter.add(Shape::convex_polygon(
                    screen_pts.clone(),
                    fill_col,
                    Stroke::NONE,
                ));
                draw_dashed_closed_poly(
                    painter,
                    &screen_pts,
                    4.5,
                    4.5,
                    Stroke::new(0.95_f32, stroke_col),
                );
            } else {
                let axis_along_u = *direction == 'X';
                let fill_col = Color32::from_rgba_unmultiplied(122, 118, 206, 7);
                let stroke_col = Color32::from_rgba_unmultiplied(126, 122, 210, 46);
                for part in face_socket_convex_parts(&p14, *x, *y, axis_along_u) {
                    let pts: Vec<Pos2> =
                        part.iter().map(|q| Pos2::new(sx(q[0]), sy(q[1]))).collect();
                    painter.add(Shape::convex_polygon(pts, fill_col, Stroke::NONE));
                }
                let outline_pts: Vec<Pos2> = lamello_p14::face_socket(&p14, *x, *y, axis_along_u)
                    .iter()
                    .map(|q| Pos2::new(sx(q[0]), sy(q[1])))
                    .collect();
                draw_dashed_closed_poly(
                    painter,
                    &outline_pts,
                    4.5,
                    4.5,
                    Stroke::new(0.95_f32, stroke_col),
                );
            }
        }
        Operation::VerticalDrill {
            x, y, diameter, ..
        } => {
            let c = Pos2::new(sx(*x), sy(*y));
            let r = (((*diameter as f32) * 0.5) * scale).max(1.8_f32);
            let col = Color32::from_rgba_unmultiplied(
                COL_VDRILL.r(),
                COL_VDRILL.g(),
                COL_VDRILL.b(),
                70,
            );
            painter.circle_stroke(c, r, Stroke::new(1.0_f32, col));
        }
        Operation::HorizontalDrill {
            face,
            x,
            y,
            diameter,
            depth,
            ..
        } => {
            let p1 = Pos2::new(sx(*x), sy(*y));
            let p2 = match face {
                4 => Pos2::new(sx(*x + depth), sy(*y)),
                3 => Pos2::new(sx(*x - depth), sy(*y)),
                2 => Pos2::new(sx(*x), sy(*y + depth)),
                1 => Pos2::new(sx(*x), sy(*y - depth)),
                _ => p1,
            };
            let half_w = ((*diameter as f32) * 0.5 * scale).max(1.4_f32);
            let r = if (p1.y - p2.y).abs() < 0.5 {
                Rect::from_min_max(
                    Pos2::new(p1.x.min(p2.x), p1.y - half_w),
                    Pos2::new(p1.x.max(p2.x), p1.y + half_w),
                )
            } else {
                Rect::from_min_max(
                    Pos2::new(p1.x - half_w, p1.y.min(p2.y)),
                    Pos2::new(p1.x + half_w, p1.y.max(p2.y)),
                )
            };
            let stroke_col = Color32::from_rgba_unmultiplied(
                COL_SDRILL.r(),
                COL_SDRILL.g(),
                COL_SDRILL.b(),
                75,
            );
            let pts = [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom()];
            draw_dashed_closed_poly(painter, &pts, 4.0, 3.0, Stroke::new(1.0_f32, stroke_col));
        }
        Operation::LamelloCabineo {
            body_contour,
            ..
        } => {
            let pts: Vec<Pos2> = tessellate_loop(body_contour, 10.0)
                .iter()
                .map(|q| Pos2::new(sx(q[0]), sy(q[1])))
                .collect();
            let col = Color32::from_rgba_unmultiplied(
                COL_CABINEO.r(),
                COL_CABINEO.g(),
                COL_CABINEO.b(),
                58,
            );
            draw_dashed_closed_poly(painter, &pts, 4.0, 3.5, Stroke::new(1.0_f32, col));
        }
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
            let gw = ((*width as f32) * scale).max(3.0);
            let col = Color32::from_rgba_unmultiplied(
                COL_GROOVE.r(),
                COL_GROOVE.g(),
                COL_GROOVE.b(),
                45,
            );
            painter.line_segment([p1, p2], Stroke::new(gw, col));
        }
        Operation::MillPocket {
            circle, contour, ..
        } => {
            let col = Color32::from_rgba_unmultiplied(
                COL_MILL.r(),
                COL_MILL.g(),
                COL_MILL.b(),
                58,
            );
            if let Some((cx, cy, dia)) = *circle {
                let c = Pos2::new(sx(cx), sy(cy));
                let r = (((dia as f32) * 0.5) * scale).max(2.0_f32);
                draw_dashed_circle(painter, c, r, Stroke::new(1.0_f32, col));
            } else {
                let pts: Vec<Pos2> = tessellate_loop(contour, 10.0)
                    .iter()
                    .map(|q| Pos2::new(sx(q[0]), sy(q[1])))
                    .collect();
                draw_dashed_closed_poly(painter, &pts, 4.0, 3.5, Stroke::new(1.0_f32, col));
            }
        }
        Operation::ContourCut { chain, .. } => {
            let pts: Vec<Pos2> = tessellate_open_chain(chain, 10.0)
                .iter()
                .map(|q| Pos2::new(sx(q[0]), sy(q[1])))
                .collect();
            if pts.len() >= 2 {
                let col = Color32::from_rgba_unmultiplied(
                    COL_MILL.r(),
                    COL_MILL.g(),
                    COL_MILL.b(),
                    58,
                );
                painter.add(Shape::line(pts, Stroke::new(1.0_f32, col)));
            }
        }
    }
}

fn draw_selected_mill_passes_overlay(
    painter: &egui::Painter,
    passes: &[nanxing_core::mill_planner::MillPass],
    sx: &dyn Fn(f64) -> f32,
    sy: &dyn Fn(f64) -> f32,
) {
    for pass in passes {
        let pts: Vec<Pos2> = pass
            .centerline_pts
            .iter()
            .map(|q| Pos2::new(sx(q[0]), sy(q[1])))
            .collect();
        if pts.len() < 2 {
            continue;
        }
        let col = if pass.pocket {
            Color32::from_rgb(236, 204, 84)
        } else if pass.face == 6 {
            Color32::from_rgb(206, 132, 252)
        } else {
            Color32::from_rgb(38, 206, 248)
        };
        painter.add(Shape::line(pts.clone(), Stroke::new(1.65_f32, col)));

        // Rysuj grot kierunku w połowie długości przejścia
        let mut total = 0.0_f32;
        for i in 0..(pts.len() - 1) {
            total += (pts[i + 1] - pts[i]).length();
        }
        if total >= 12.0 {
            let half = total * 0.5;
            let mut acc = 0.0_f32;
            for i in 0..(pts.len() - 1) {
                let seg = pts[i + 1] - pts[i];
                let sl = seg.length();
                if acc + sl >= half && sl > 1e-3 {
                    let t = (half - acc) / sl;
                    let p = pts[i] + seg * t;
                    let u = seg / sl;
                    let n = Vec2::new(-u.y, u.x);
                    painter.add(Shape::convex_polygon(
                        vec![p + u * 4.8, p - u * 4.0 + n * 3.5, p - u * 4.0 - n * 3.5],
                        col,
                        Stroke::NONE,
                    ));
                    break;
                }
                acc += sl;
            }
        }
    }
}

fn is_near_open_poly(p: Pos2, pts: &[Pos2], tol: f32) -> bool {
    if pts.len() < 2 {
        return false;
    }
    let tol2 = tol * tol;
    for i in 0..(pts.len() - 1) {
        let a = pts[i];
        let b = pts[i + 1];
        let ab = b - a;
        let l2 = ab.length_sq();
        let d2 = if l2 < 1e-6 {
            (p - a).length_sq()
        } else {
            let t = ((p - a).dot(ab) / l2).clamp(0.0, 1.0);
            (p - (a + ab * t)).length_sq()
        };
        if d2 <= tol2 {
            return true;
        }
    }
    false
}

fn draw_dashed_circle(painter: &egui::Painter, center: Pos2, radius: f32, stroke: Stroke) {
    let steps = ((radius * 0.9).ceil() as usize).clamp(16, 64);
    let mut pts = Vec::with_capacity(steps);
    for i in 0..steps {
        let a = (i as f32 / steps as f32) * std::f32::consts::TAU;
        pts.push(Pos2::new(center.x + radius * a.cos(), center.y + radius * a.sin()));
    }
    draw_dashed_closed_poly(painter, &pts, 4.5, 3.5, stroke);
}

/// Wypełnia dowolny wielokąt prosty (w tym wklęsły: wycięcia narożne R20, komory Cabineo, fasolki) metodą ear-clipping.
fn draw_filled_concave_poly(painter: &egui::Painter, raw_pts: &[Pos2], fill: Color32) {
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

            let mut any_inside = false;
            for &ip in &idx_list {
                if ip == ia || ip == ib || ip == ic {
                    continue;
                }
                if point_in_tri_screen(pts[ip as usize], a, b, c, orient) {
                    any_inside = true;
                    break;
                }
            }
            if !any_inside {
                mesh.add_triangle(ia, ib, ic);
                idx_list.remove(i);
                ear_found = true;
                break;
            }
        }

        if !ear_found {
            // Awaryjny podział pozostałych wierzchołków przy zdegenerowanych mikrokrawędziach
            let ia = idx_list[0];
            let ib = idx_list[1];
            let ic = idx_list[2];
            mesh.add_triangle(ia, ib, ic);
            idx_list.remove(1);
        }
    }

    if idx_list.len() == 3 {
        mesh.add_triangle(idx_list[0], idx_list[1], idx_list[2]);
    }
    painter.add(Shape::mesh(mesh));
}

fn point_in_tri_screen(p: Pos2, a: Pos2, b: Pos2, c: Pos2, orient: f32) -> bool {
    let c1 = ((b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x)) * orient;
    let c2 = ((c.x - b.x) * (p.y - b.y) - (c.y - b.y) * (p.x - b.x)) * orient;
    let c3 = ((a.x - c.x) * (p.y - c.y) - (a.y - c.y) * (p.x - c.x)) * orient;
    c1 >= -1e-3 && c2 >= -1e-3 && c3 >= -1e-3
}

fn draw_dimensions(painter: &egui::Painter, panel: &PanelProgram, board_rect: Rect) {
    let dim_stroke = Stroke::new(1.0_f32, Color32::from_rgb(58, 64, 70));
    let ox = board_rect.left();
    let oy_top = board_rect.top();
    let oy_bot = board_rect.bottom();
    let bw = board_rect.width();
    let bh = board_rect.height();

    let dy = oy_bot + 40.0;
    painter.line_segment([Pos2::new(ox, dy), Pos2::new(ox + bw, dy)], dim_stroke);
    painter.line_segment([Pos2::new(ox, dy - 4.0), Pos2::new(ox, dy + 4.0)], dim_stroke);
    painter.line_segment(
        [Pos2::new(ox + bw, dy - 4.0), Pos2::new(ox + bw, dy + 4.0)],
        dim_stroke,
    );
    painter.text(
        Pos2::new(ox + bw * 0.5, dy + 12.0),
        Align2::CENTER_CENTER,
        format!("X = {} mm", format_num(panel.length)),
        FontId::monospace(10.5_f32),
        TX_2,
    );

    let dx = ox - 42.0;
    painter.line_segment([Pos2::new(dx, oy_top), Pos2::new(dx, oy_bot)], dim_stroke);
    painter.line_segment([Pos2::new(dx - 4.0, oy_top), Pos2::new(dx + 4.0, oy_top)], dim_stroke);
    painter.line_segment([Pos2::new(dx - 4.0, oy_bot), Pos2::new(dx + 4.0, oy_bot)], dim_stroke);
    painter.text(
        Pos2::new(dx - 6.0, oy_top + bh * 0.5),
        Align2::RIGHT_CENTER,
        format!("Y = {}", format_num(panel.width)),
        FontId::monospace(10.5_f32),
        TX_2,
    );
}

fn draw_axis_badge(painter: &egui::Painter, center: Pos2, label: &str, font_px: f32, col: Color32) {
    let galley = painter.layout_no_wrap(label.to_string(), FontId::monospace(font_px), col);
    let pad = Vec2::new(3.0, 1.5);
    let bg_rect = Rect::from_center_size(center, galley.size() + pad * 2.0);
    painter.rect_filled(
        bg_rect,
        2.0_f32,
        Color32::from_rgba_unmultiplied(8, 10, 12, 215),
    );
    painter.galley(bg_rect.min + pad, galley, col);
}

fn draw_origin_gizmo(painter: &egui::Painter, origin: Pos2, board_rect: Rect) {
    // Punkt (0,0) w prawym górnym narożniku: strzałki +X (w lewo) i +Y (w dół) odsunięte NA ZEWNĄTRZ krawędzi formatki
    // oraz skalowane proporcjonalnie przy oddalaniu widoku.
    let min_px = board_rect.width().min(board_rect.height());
    let k = (min_px / 135.0_f32).clamp(0.42_f32, 1.0_f32);

    let off = (10.5_f32 * k).max(5.5_f32);
    let al = 34.0_f32 * k;
    let ah = (5.2_f32 * k).max(3.0_f32);
    let sw = (1.65_f32 * k).max(1.1_f32);
    let font_px = (11.0_f32 * k.max(0.76_f32)).max(8.5_f32);

    let x_col = Color32::from_rgb(255, 98, 98);
    let y_col = Color32::from_rgb(92, 232, 122);
    let o_col = Color32::from_rgb(56, 206, 248);

    // Strzałka X powyżej górnej krawędzi formatki
    let x_start = origin + Vec2::new(0.0, -off);
    let x_tip = x_start - Vec2::new(al, 0.0);
    painter.line_segment([x_start, x_tip], Stroke::new(sw, x_col));
    painter.add(Shape::convex_polygon(
        vec![
            x_tip,
            x_tip + Vec2::new(ah, -ah * 0.58),
            x_tip + Vec2::new(ah, ah * 0.58),
        ],
        x_col,
        Stroke::NONE,
    ));
    draw_axis_badge(
        painter,
        x_tip + Vec2::new(-8.0 * k.max(0.75), 0.0),
        "X",
        font_px,
        x_col,
    );

    // Strzałka Y na prawo od prawej krawędzi formatki
    let y_start = origin + Vec2::new(off, 0.0);
    let y_tip = y_start + Vec2::new(0.0, al);
    painter.line_segment([y_start, y_tip], Stroke::new(sw, y_col));
    painter.add(Shape::convex_polygon(
        vec![
            y_tip,
            y_tip + Vec2::new(-ah * 0.58, -ah),
            y_tip + Vec2::new(ah * 0.58, -ah),
        ],
        y_col,
        Stroke::NONE,
    ));
    draw_axis_badge(
        painter,
        y_tip + Vec2::new(0.0, 9.0 * k.max(0.75)),
        "Y",
        font_px,
        y_col,
    );

    // Precyzyjny punkt zerowy (0,0) w samym narożniku + czytelna etykieta po przekątnej na zewnątrz
    let r0 = (3.4_f32 * k).max(1.9_f32);
    painter.circle(origin, r0, BG_CANVAS, Stroke::new((1.4_f32 * k).max(1.0_f32), o_col));
    painter.circle_filled(origin, (1.3_f32 * k).max(0.8_f32), o_col);
    draw_axis_badge(
        painter,
        origin + Vec2::new(18.0 * k.max(0.75), -11.0 * k.max(0.75)),
        "(0,0)",
        (10.2_f32 * k.max(0.78_f32)).max(8.2_f32),
        o_col,
    );
}

fn draw_tooltip(painter: &egui::Painter, pos: Pos2, text: &str) {
    let galley = painter.layout_no_wrap(text.to_string(), FontId::monospace(10.5_f32), TX);
    let rect = Rect::from_min_size(pos, galley.size() + Vec2::new(14.0, 8.0));
    painter.rect_filled(rect, 0.0_f32, Color32::from_rgb(26, 31, 34));
    painter.rect_stroke(
        rect,
        0.0_f32,
        Stroke::new(1.0_f32, Color32::from_rgb(47, 58, 64)),
        StrokeKind::Outside,
    );
    painter.galley(pos + Vec2::new(7.0, 4.0), galley, TX);
}

fn screen_bounds(pts: &[Pos2]) -> Rect {
    let mut r = Rect::NOTHING;
    for &p in pts {
        r.extend_with(p);
    }
    r
}

fn is_edge_lamello_key_hole(panel: &PanelProgram, x: f64, y: f64, diameter: f64) -> bool {
    panel.operations.iter().any(|op| {
        if let Operation::LamelloP14 {
            face,
            x: lx,
            y: ly,
            ..
        } = *op
        {
            (1..=4).contains(&face)
                && nanxing_core::detector::is_hole_in_edge_lamello_zone(
                    face,
                    lx,
                    ly,
                    x,
                    y,
                    diameter,
                    panel.length,
                    panel.width,
                )
        } else {
            false
        }
    })
}

/// Rozkłada kształt „kości” gniazda powierzchniowego Lamello P14 na 3 wypukłe wielokąty
/// (środkowy wąski pas + lewy i prawy zaokrąglony koniec) dla bezbłędnego wypełnienia w egui.
fn face_socket_convex_parts(p: &P14, u0: f64, v0: f64, axis_along_u: bool) -> [Vec<Pt>; 3] {
    let l = lamello_p14::chord(p.cutter_d / 2.0, p.face_depth);
    let (h, nw, e2) = (l / 2.0, p.sock_w / 2.0, p.end_w / 2.0);
    let el = p.end_len;
    let r = p.end_r.min(el).min(e2).max(0.0);

    let map_pt = |q: Pt| -> Pt {
        if axis_along_u {
            [u0 + q[0], v0 + q[1]]
        } else {
            [u0 + q[1], v0 + q[0]]
        }
    };

    let arc = |dst: &mut Vec<Pt>, cx: f64, cy: f64, a0: f64, a1: f64| {
        if r <= 0.0 {
            return;
        }
        for i in 0..=5 {
            let a = a0 + (a1 - a0) * i as f64 / 5.0;
            dst.push(map_pt([cx + r * a.cos(), cy + r * a.sin()]));
        }
    };

    // 1. Środkowy prostokąt (wąska szyjka 7 mm)
    let center = vec![
        map_pt([-h + el, -nw]),
        map_pt([h - el, -nw]),
        map_pt([h - el, nw]),
        map_pt([-h + el, nw]),
    ];

    // 2. Prawy koniec (10 mm z pełnym półkolem)
    let mut right = Vec::with_capacity(16);
    right.push(map_pt([h - el, -e2]));
    if r > 0.0 {
        right.push(map_pt([h - r, -e2]));
        arc(&mut right, h - r, -e2 + r, -PI / 2.0, 0.0);
        arc(&mut right, h - r, e2 - r, 0.0, PI / 2.0);
        right.push(map_pt([h - el, e2]));
    } else {
        right.push(map_pt([h, -e2]));
        right.push(map_pt([h, e2]));
        right.push(map_pt([h - el, e2]));
    }

    // 3. Lewy koniec (10 mm z pełnym półkolem)
    let mut left = Vec::with_capacity(16);
    left.push(map_pt([-h + el, e2]));
    if r > 0.0 {
        left.push(map_pt([-h + r, e2]));
        arc(&mut left, -h + r, e2 - r, PI / 2.0, PI);
        arc(&mut left, -h + r, -e2 + r, PI, 1.5 * PI);
        left.push(map_pt([-h + el, -e2]));
    } else {
        left.push(map_pt([-h, e2]));
        left.push(map_pt([-h, -e2]));
        left.push(map_pt([-h + el, -e2]));
    }

    [center, right, left]
}

fn dxf_display_dims(width_x: f64, height_y: f64, xfs: &[PanelTransform]) -> (f64, f64) {
    let mut bw = width_x;
    let mut bh = height_y;
    for &xf in xfs {
        if matches!(xf, PanelTransform::Rotate90Plus | PanelTransform::Rotate90Minus) {
            std::mem::swap(&mut bw, &mut bh);
        }
    }
    (bw, bh)
}

fn map_dxf_pt_to_display(
    dx: f64,
    dy: f64,
    width_x: f64,
    height_y: f64,
    xfs: &[PanelTransform],
) -> (f64, f64) {
    let mut u = dx;
    let mut v = dy;
    let mut bw = width_x;
    let mut bh = height_y;
    for &xf in xfs {
        match xf {
            PanelTransform::Rotate90Plus => {
                let (nu, nv) = (v, bw - u);
                u = nu;
                v = nv;
                std::mem::swap(&mut bw, &mut bh);
            }
            PanelTransform::Rotate90Minus => {
                let (nu, nv) = (bh - v, u);
                u = nu;
                v = nv;
                std::mem::swap(&mut bw, &mut bh);
            }
            PanelTransform::MirrorTopBottom | PanelTransform::FlipUpsideDown => {
                v = bh - v;
            }
            PanelTransform::MirrorLeftRight => {
                u = bw - u;
            }
        }
    }
    (u, v)
}

fn unmap_display_pt_to_dxf(
    u_disp: f64,
    v_disp: f64,
    disp_w: f64,
    disp_h: f64,
    xfs: &[PanelTransform],
) -> (f64, f64) {
    let mut u = u_disp;
    let mut v = v_disp;
    let mut bw = disp_w;
    let mut bh = disp_h;
    for &xf in xfs.iter().rev() {
        match xf {
            PanelTransform::Rotate90Plus => {
                // Odwrotność (u', v') = (v, old_bw - u), gdzie bw = old_bh, bh = old_bw
                let (old_u, old_v) = (bh - v, u);
                u = old_u;
                v = old_v;
                std::mem::swap(&mut bw, &mut bh);
            }
            PanelTransform::Rotate90Minus => {
                let (old_u, old_v) = (v, bw - u);
                u = old_u;
                v = old_v;
                std::mem::swap(&mut bw, &mut bh);
            }
            PanelTransform::MirrorTopBottom | PanelTransform::FlipUpsideDown => {
                v = bh - v;
            }
            PanelTransform::MirrorLeftRight => {
                u = bw - u;
            }
        }
    }
    (u, v)
}

/// Bezpośredni, interaktywny podgląd wygenerowanego rysunku 2D DXF (standard AutoCAD R12 `AC1009`):
/// - czarne tło bez siatki i bez wypełnień obrysów,
/// - dokładne kolory warstw AutoCAD Color Index (`ACI`),
/// - układ współrzędnych `(0,0)`, `X`, `Y` przyklejony na stałe do krawędzi formatki (obraca/odbija się wraz z formatką).
#[allow(clippy::too_many_arguments)]
pub fn draw_dxf_viewport(
    ui: &mut egui::Ui,
    file_stem: &str,
    scene: &DxfScene,
    display_transforms: &[PanelTransform],
    vp: &mut ViewportState,
    external_hover_layer: Option<&str>,
    has_user_transforms: bool,
    has_lamello_p14: bool,
    manual_skip: bool,
) -> ViewportAction {
    let available = ui.available_rect_before_wrap();
    let (response, painter) = ui.allocate_painter(available.size(), Sense::click_and_drag());
    let rect = response.rect;

    // Tło #0c0c0c (BG_CANVAS) w trybie DXF — bez siatki i bez wypełnień obrysów
    painter.rect_filled(rect, 0.0_f32, BG_CANVAS);

    let pad_l = 82.0_f32;
    let pad_r = 82.0_f32;
    let pad_t = 68.0_f32;
    let pad_b = 80.0_f32;

    let (disp_w_mm, disp_h_mm) =
        dxf_display_dims(scene.width_x.max(1.0), scene.height_y.max(1.0), display_transforms);
    let wx = disp_w_mm as f32;
    let wy = disp_h_mm as f32;

    let usable_w = (rect.width() - pad_l - pad_r).max(80.0);
    let usable_h = (rect.height() - pad_t - pad_b).max(80.0);
    let zoom_pivot = Pos2::new(
        rect.left() + pad_l + usable_w * 0.5,
        rect.top() + pad_t + usable_h * 0.5,
    );

    if response.double_clicked_by(PointerButton::Middle) {
        vp.reset_camera();
    }

    if response.hovered() {
        let scroll = ui.input(|i| i.raw_scroll_delta.y);
        if scroll.abs() > 0.1 {
            let old_zoom = vp.zoom;
            let factor = if scroll > 0.0 { 1.14_f32 } else { 1.0 / 1.14_f32 };
            let new_zoom = (old_zoom * factor).clamp(0.45, 10.0);
            let ratio = new_zoom / old_zoom;
            let anchor = response.hover_pos().unwrap_or(zoom_pivot);
            vp.pan = (anchor - zoom_pivot) * (1.0 - ratio) + vp.pan * ratio;
            vp.zoom = new_zoom;
        }
    }

    let is_panning = response.dragged_by(PointerButton::Middle)
        || response.dragged_by(PointerButton::Primary)
        || (ui.input(|i| i.key_down(Key::Space)) && response.dragged());
    if is_panning {
        vp.pan += response.drag_delta();
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    }

    let base_scale = (usable_w / wx).min(usable_h / wy).max(0.02);
    let scale = base_scale * vp.zoom;

    let cw_px = wx * scale;
    let ch_px = wy * scale;
    let ox_left = rect.left() + pad_l + (usable_w - cw_px) * 0.5 + vp.pan.x;
    let ox_right = ox_left + cw_px;
    let oy_top = rect.top() + pad_t + (usable_h - ch_px) * 0.5 + vp.pan.y;
    let oy_bottom = oy_top + ch_px;

    let to_screen = |dxf_x: f64, dxf_y: f64| -> Pos2 {
        let (u, v) = map_dxf_pt_to_display(
            dxf_x,
            dxf_y,
            scene.width_x,
            scene.height_y,
            display_transforms,
        );
        Pos2::new(ox_left + (u as f32) * scale, oy_bottom - (v as f32) * scale)
    };

    let pointer_pos = response.hover_pos();
    if let Some(pointer) = pointer_pos {
        let u_mm = ((pointer.x - ox_left) / scale) as f64;
        let v_mm = ((oy_bottom - pointer.y) / scale) as f64;
        let (mx, my) =
            unmap_display_pt_to_dxf(u_mm, v_mm, disp_w_mm, disp_h_mm, display_transforms);
        vp.cursor_mm = Some((mx, my));
    } else {
        vp.cursor_mm = None;
    }

    let sheet_rect = Rect::from_min_max(Pos2::new(ox_left, oy_top), Pos2::new(ox_right, oy_bottom));

    // 1. Linie wymiarowe aktualnego rzutu na ekranie (z oznaczeniem, która oś DXF leży na którym boku)
    let (_, _, x_is_horiz) = dxf_axes_screen_vectors(scene, display_transforms);
    draw_dxf_dimensions(
        &painter,
        disp_w_mm,
        disp_h_mm,
        x_is_horiz,
        sheet_rect,
    );

    // 2. Renderowanie warstw i encji z DxfScene (bez wypełnień obrysów, z delikatną poświatą na hover)
    let layer_aci_of = |layer_name: &str| -> i32 {
        scene
            .layers
            .iter()
            .find(|l| l.name.eq_ignore_ascii_case(layer_name))
            .map(|l| l.color_aci)
            .unwrap_or(7)
    };

    vp.hovered_dxf_entity = None;

    for (e_idx, ent) in scene.entities.iter().enumerate() {
        let lyr_name = ent.layer();
        if !vp.is_dxf_layer_visible(lyr_name) {
            continue;
        }
        let aci = ent.color_aci().unwrap_or_else(|| layer_aci_of(lyr_name));
        let [r, g, b] = aci_to_rgb(aci);

        let is_layer_ext_hov =
            external_hover_layer.is_some_and(|hl| hl.eq_ignore_ascii_case(lyr_name));
        let is_ent_sel = vp.selected_dxf_entity == Some(e_idx);
        let dashed = ent.is_dashed();

        let stroke_col = if dashed && !is_layer_ext_hov && !is_ent_sel {
            Color32::from_rgba_unmultiplied(r, g, b, 138)
        } else {
            Color32::from_rgb(r, g, b)
        };

        let stroke_w = if is_ent_sel {
            1.95_f32
        } else if is_layer_ext_hov {
            1.65_f32
        } else if dashed {
            1.05_f32
        } else {
            1.25_f32
        };

        match ent {
            DxfEntity::Circle { cx, cy, radius, .. } => {
                let c = to_screen(*cx, *cy);
                let rad_px = ((*radius as f32) * scale).max(1.2_f32);

                if is_layer_ext_hov || is_ent_sel {
                    painter.circle_stroke(
                        c,
                        rad_px,
                        Stroke::new(
                            stroke_w + 1.5_f32,
                            Color32::from_rgba_unmultiplied(r, g, b, 24),
                        ),
                    );
                }
                if dashed {
                    draw_dashed_circle(&painter, c, rad_px, Stroke::new(stroke_w, stroke_col));
                } else {
                    painter.circle_stroke(c, rad_px, Stroke::new(stroke_w, stroke_col));
                }

                if let Some(ptr) = pointer_pos {
                    let dist = (ptr - c).length();
                    if (dist - rad_px).abs() <= 5.5 || (rad_px <= 6.0 && dist <= rad_px + 4.0) {
                        vp.hovered_dxf_entity = Some(e_idx);
                    }
                }
            }
            DxfEntity::ClosedPolyline { vertices, .. } => {
                let poly_mm = tessellate_dxf_polyline(vertices, 8.0);
                let pts: Vec<Pos2> = poly_mm
                    .iter()
                    .map(|q| to_screen(q[0], q[1]))
                    .collect();
                if pts.len() < 2 {
                    continue;
                }

                if is_layer_ext_hov || is_ent_sel {
                    painter.add(Shape::closed_line(
                        pts.clone(),
                        Stroke::new(
                            stroke_w + 1.5_f32,
                            Color32::from_rgba_unmultiplied(r, g, b, 24),
                        ),
                    ));
                }

                if dashed {
                    draw_dashed_closed_poly(
                        &painter,
                        &pts,
                        5.0,
                        3.8,
                        Stroke::new(stroke_w, stroke_col),
                    );
                } else {
                    painter.add(Shape::closed_line(
                        pts.clone(),
                        Stroke::new(stroke_w, stroke_col),
                    ));
                }

                if let Some(ptr) = pointer_pos {
                    if is_near_closed_poly(ptr, &pts, 5.5) {
                        vp.hovered_dxf_entity = Some(e_idx);
                    }
                }
            }
            DxfEntity::OpenPolyline { vertices, .. } => {
                let poly_mm = tessellate_dxf_open_polyline(vertices, 8.0);
                let pts: Vec<Pos2> = poly_mm
                    .iter()
                    .map(|q| to_screen(q[0], q[1]))
                    .collect();
                if pts.len() < 2 {
                    continue;
                }

                if is_layer_ext_hov || is_ent_sel {
                    painter.add(Shape::line(
                        pts.clone(),
                        Stroke::new(
                            stroke_w + 1.5_f32,
                            Color32::from_rgba_unmultiplied(r, g, b, 24),
                        ),
                    ));
                }
                painter.add(Shape::line(pts.clone(), Stroke::new(stroke_w, stroke_col)));

                if let Some(ptr) = pointer_pos {
                    for seg in pts.windows(2) {
                        let ab = seg[1] - seg[0];
                        let l2 = ab.length_sq();
                        let d2 = if l2 < 1e-6 {
                            (ptr - seg[0]).length_sq()
                        } else {
                            let t = ((ptr - seg[0]).dot(ab) / l2).clamp(0.0, 1.0);
                            (ptr - (seg[0] + ab * t)).length_sq()
                        };
                        if d2 <= 30.25 {
                            vp.hovered_dxf_entity = Some(e_idx);
                            break;
                        }
                    }
                }
            }
        }
    }

    // 3. Znacznik punktu zerowego (0,0) oraz osi X i Y przyklejonych do formatki — odsunięty na zewnątrz krawędzi
    let o_screen = to_screen(0.0, 0.0);
    let x1_screen = to_screen(10.0, 0.0);
    let y1_screen = to_screen(0.0, 10.0);
    let x_dir = (x1_screen - o_screen).normalized();
    let y_dir = (y1_screen - o_screen).normalized();
    draw_dxf_origin_gizmo(&painter, o_screen, x_dir, y_dir, sheet_rect);

    // 4. Nakładka informacyjna u góry po lewej
    let ovl_pos = rect.left_top() + Vec2::new(12.0, 10.0);
    painter.text(
        ovl_pos,
        Align2::LEFT_TOP,
        format!("{file_stem}.dxf   [PODGLĄD 2D DXF]"),
        FontId::monospace(11.5_f32),
        ACC_2,
    );
    painter.text(
        ovl_pos + Vec2::new(0.0, 16.0),
        Align2::LEFT_TOP,
        format!(
            "DXF: X={} × Y={} mm  ·  Warstwy: {}  ·  Układ stały względem formatki",
            format_num(scene.width_x),
            format_num(scene.height_y),
            scene.layers.len(),
        ),
        FontId::monospace(10.5_f32),
        TX_2,
    );
    if manual_skip {
        painter.text(
            ovl_pos + Vec2::new(0.0, 32.0),
            Align2::LEFT_TOP,
            "POMIJANA PRZY EKSPORCIE",
            FontId::monospace(10.5_f32),
            WARN,
        );
    }

    // 5. Pływające kontrolki orientacji (prawy górny róg) oraz zoom/centrowanie BEZ przycisku siatki (prawy dolny róg)
    const CTRL_MARGIN: f32 = 14.0;
    const CTRL_BTN: f32 = 28.0;
    let orient_bar_rect = Rect::from_min_size(
        Pos2::new(
            rect.right() - CTRL_MARGIN - CTRL_BTN,
            rect.top() + CTRL_MARGIN,
        ),
        Vec2::new(CTRL_BTN, CTRL_BTN * 6.0),
    );
    let ctrl_bar_rect = Rect::from_min_size(
        Pos2::new(
            rect.right() - CTRL_MARGIN - CTRL_BTN,
            rect.bottom() - CTRL_MARGIN - CTRL_BTN * 3.0,
        ),
        Vec2::new(CTRL_BTN, CTRL_BTN * 3.0),
    );
    let pointer_on_ctrl =
        pointer_pos.is_some_and(|p| ctrl_bar_rect.contains(p) || orient_bar_rect.contains(p));

    if response.clicked() && !pointer_on_ctrl {
        vp.selected_dxf_entity = vp.hovered_dxf_entity;
    }

    let mut action = draw_floating_orient_controls(
        ui,
        &painter,
        orient_bar_rect,
        has_user_transforms,
        has_lamello_p14,
    );
    draw_floating_viewport_controls(ui, &painter, ctrl_bar_rect, vp, false);

    if response.hovered() && !pointer_on_ctrl {
        ui_kit::set_hint(
            ui.ctx(),
            "Kółko: zoom do kursora · ŚPM / przeciągnij: przesuń · Dwuklik ŚPM / F: dopasuj · PPM: menu",
        );
    }

    if response.secondary_clicked() && !pointer_on_ctrl {
        vp.ctx_menu_pos = response.interact_pointer_pos().or(pointer_pos);
    }

    let mut menu_pos = vp.ctx_menu_pos;
    let ctx_clone = ui.ctx().clone();
    show_context_menu(&ctx_clone, "dxf_vp_ppm", &mut menu_pos, |m| {
        if m.item(Some(Icon::Fit), "Dopasuj widok", "F", true) {
            vp.reset_camera();
        }
        if m.item(Some(Icon::Search), "Powiększenie 100%", "", (vp.zoom - 1.0).abs() > 0.01) {
            vp.zoom = 1.0;
            vp.pan = Vec2::ZERO;
        }
        m.separator();
        if m.item(Some(Icon::RotateCw), "Obróć +90°", "", true) {
            action = ViewportAction::Transform(PanelTransform::Rotate90Plus);
        }
        if m.item(Some(Icon::RotateCcw), "Obróć -90°", "", true) {
            action = ViewportAction::Transform(PanelTransform::Rotate90Minus);
        }
        if m.item(Some(Icon::FlipV), "Odwróć stronę (F5/F6)", "", true) {
            action = ViewportAction::Transform(PanelTransform::FlipUpsideDown);
        }
        if m.item(Some(Icon::Reset), "Resetuj orientację", "", has_user_transforms) {
            action = ViewportAction::ResetTransforms;
        }
    });
    vp.ctx_menu_pos = menu_pos;

    // 6. Tooltip encji DXF pod kursorem
    if !pointer_on_ctrl && vp.ctx_menu_pos.is_none() {
        if let (Some(pos), Some(e_idx)) = (pointer_pos, vp.hovered_dxf_entity) {
            if let Some(ent) = scene.entities.get(e_idx) {
                let lyr = ent.layer();
                let aci = ent.color_aci().unwrap_or_else(|| layer_aci_of(lyr));
                let lt_str = if ent.is_dashed() {
                    "DASHED (przerywana — dół)"
                } else {
                    "CONTINUOUS (ciągła)"
                };
                let tip = match ent {
                    DxfEntity::Circle { cx, cy, radius, .. } => format!(
                        "Warstwa: {lyr} (ACI {aci})\nCIRCLE Ø{} @ ({}, {})\nLinia: {lt_str}",
                        format_num(radius * 2.0),
                        format_num(*cx),
                        format_num(*cy)
                    ),
                    DxfEntity::ClosedPolyline { vertices, .. } => {
                        let has_bulge = vertices.iter().any(|v| v.bulge.abs() > 1e-6);
                        let arc_note = if has_bulge { " + łuki bulge" } else { "" };
                        format!(
                            "Warstwa: {lyr} (ACI {aci})\nPOLYLINE zamknięta ({} wierzch.{arc_note})\nLinia: {lt_str}",
                            vertices.len()
                        )
                    }
                    DxfEntity::OpenPolyline { vertices, .. } => {
                        let has_bulge = vertices.iter().any(|v| v.bulge.abs() > 1e-6);
                        let arc_note = if has_bulge { " + łuki bulge" } else { "" };
                        format!(
                            "Warstwa: {lyr} (ACI {aci})\nPOLYLINE otwarta ({} wierzch.{arc_note})\nLinia: {lt_str}",
                            vertices.len()
                        )
                    }
                };
                draw_tooltip(&painter, pos + Vec2::new(14.0, 14.0), &tip);
            }
        }
    }

    action
}

fn dxf_axes_screen_vectors(
    scene: &DxfScene,
    xfs: &[PanelTransform],
) -> ((f64, f64), (f64, f64), bool) {
    let o = map_dxf_pt_to_display(0.0, 0.0, scene.width_x, scene.height_y, xfs);
    let px = map_dxf_pt_to_display(1.0, 0.0, scene.width_x, scene.height_y, xfs);
    let py = map_dxf_pt_to_display(0.0, 1.0, scene.width_x, scene.height_y, xfs);
    let vx = (px.0 - o.0, px.1 - o.1);
    let vy = (py.0 - o.0, py.1 - o.1);
    let x_is_horiz = vx.0.abs() >= vx.1.abs();
    (vx, vy, x_is_horiz)
}

fn is_near_closed_poly(p: Pos2, pts: &[Pos2], tol: f32) -> bool {
    let n = pts.len();
    if n < 2 {
        return false;
    }
    let tol2 = tol * tol;
    for i in 0..n {
        let a = pts[i];
        let b = pts[(i + 1) % n];
        let ab = b - a;
        let l2 = ab.length_sq();
        let d2 = if l2 < 1e-6 {
            (p - a).length_sq()
        } else {
            let t = ((p - a).dot(ab) / l2).clamp(0.0, 1.0);
            (p - (a + ab * t)).length_sq()
        };
        if d2 <= tol2 {
            return true;
        }
    }
    false
}

fn draw_dxf_dimensions(
    painter: &egui::Painter,
    disp_w: f64,
    disp_h: f64,
    x_is_horiz: bool,
    sheet_rect: Rect,
) {
    let dim_stroke = Stroke::new(1.0_f32, Color32::from_rgb(56, 62, 68));
    let ox = sheet_rect.left();
    let oy_top = sheet_rect.top();
    let oy_bot = sheet_rect.bottom();
    let bw = sheet_rect.width();
    let bh = sheet_rect.height();

    let (horiz_axis, vert_axis) = if x_is_horiz { ("X", "Y") } else { ("Y", "X") };

    let dy = oy_bot + 40.0;
    painter.line_segment([Pos2::new(ox, dy), Pos2::new(ox + bw, dy)], dim_stroke);
    painter.line_segment([Pos2::new(ox, dy - 4.0), Pos2::new(ox, dy + 4.0)], dim_stroke);
    painter.line_segment(
        [Pos2::new(ox + bw, dy - 4.0), Pos2::new(ox + bw, dy + 4.0)],
        dim_stroke,
    );
    painter.text(
        Pos2::new(ox + bw * 0.5, dy + 12.0),
        Align2::CENTER_CENTER,
        format!("DXF {horiz_axis} = {} mm", format_num(disp_w)),
        FontId::monospace(10.5_f32),
        TX_2,
    );

    let dx = ox - 42.0;
    painter.line_segment([Pos2::new(dx, oy_top), Pos2::new(dx, oy_bot)], dim_stroke);
    painter.line_segment([Pos2::new(dx - 4.0, oy_top), Pos2::new(dx + 4.0, oy_top)], dim_stroke);
    painter.line_segment([Pos2::new(dx - 4.0, oy_bot), Pos2::new(dx + 4.0, oy_bot)], dim_stroke);
    painter.text(
        Pos2::new(dx - 6.0, oy_top + bh * 0.5),
        Align2::RIGHT_CENTER,
        format!("{vert_axis} = {}", format_num(disp_h)),
        FontId::monospace(10.5_f32),
        TX_2,
    );
}

fn draw_dxf_origin_gizmo(
    painter: &egui::Painter,
    origin: Pos2,
    x_dir: Vec2,
    y_dir: Vec2,
    sheet_rect: Rect,
) {
    let min_px = sheet_rect.width().min(sheet_rect.height());
    let k = (min_px / 135.0_f32).clamp(0.42_f32, 1.0_f32);

    let off = (10.5_f32 * k).max(5.5_f32);
    let al = 35.0_f32 * k;
    let ah = (5.2_f32 * k).max(3.0_f32);
    let sw = (1.65_f32 * k).max(1.1_f32);
    let font_px = (11.0_f32 * k.max(0.76_f32)).max(8.5_f32);

    let x_col = Color32::from_rgb(255, 98, 98);
    let y_col = Color32::from_rgb(92, 232, 122);
    let o_col = Color32::from_rgb(56, 206, 248);

    let ux = if x_dir.length_sq() > 1e-4 {
        x_dir.normalized()
    } else {
        Vec2::new(1.0, 0.0)
    };
    let uy = if y_dir.length_sq() > 1e-4 {
        y_dir.normalized()
    } else {
        Vec2::new(0.0, -1.0)
    };

    // Kierunek na zewnątrz krawędzi X to `-uy`, a na zewnątrz krawędzi Y to `-ux`
    let x_start = origin - uy * off;
    let x_tip = x_start + ux * al;
    let x_perp = Vec2::new(-ux.y, ux.x);
    painter.line_segment([x_start, x_tip], Stroke::new(sw, x_col));
    painter.add(Shape::convex_polygon(
        vec![
            x_tip,
            x_tip - ux * ah + x_perp * (ah * 0.58),
            x_tip - ux * ah - x_perp * (ah * 0.58),
        ],
        x_col,
        Stroke::NONE,
    ));
    draw_axis_badge(
        painter,
        x_tip + ux * (9.5 * k.max(0.75)),
        "X",
        font_px,
        x_col,
    );

    let y_start = origin - ux * off;
    let y_tip = y_start + uy * al;
    let y_perp = Vec2::new(-uy.y, uy.x);
    painter.line_segment([y_start, y_tip], Stroke::new(sw, y_col));
    painter.add(Shape::convex_polygon(
        vec![
            y_tip,
            y_tip - uy * ah + y_perp * (ah * 0.58),
            y_tip - uy * ah - y_perp * (ah * 0.58),
        ],
        y_col,
        Stroke::NONE,
    ));
    draw_axis_badge(
        painter,
        y_tip + uy * (9.5 * k.max(0.75)),
        "Y",
        font_px,
        y_col,
    );

    // Punkt zerowy (0,0) w narożniku + etykieta odsunięta po przekątnej na zewnątrz formatki
    let r0 = (3.4_f32 * k).max(1.9_f32);
    painter.circle(
        origin,
        r0,
        BG_CANVAS,
        Stroke::new((1.4_f32 * k).max(1.0_f32), o_col),
    );
    painter.circle_filled(origin, (1.3_f32 * k).max(0.8_f32), o_col);
    let out_diag = (-ux - uy).normalized();
    draw_axis_badge(
        painter,
        origin + out_diag * (19.0 * k.max(0.75)),
        "(0,0)",
        (10.2_f32 * k.max(0.78_f32)).max(8.2_f32),
        o_col,
    );
}
