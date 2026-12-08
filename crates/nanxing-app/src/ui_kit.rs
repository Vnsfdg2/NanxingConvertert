//! Wspólny system komponentów GUI (`ui_kit`) dla Nanxing Converter.
//!
//! # Wskazówki dla agentów AI (JAK DODAWAĆ ELEMENTY GUI W PRZYSZŁOŚCI):
//! 1. **Zero emoji**: Nigdy nie używaj znaków Unicode/emoji (`💾`, `▶`, `⏹`, `✕`, `✓`, `⚙`, `▲`, `⟳`) w tekstach UI.
//!    Zawsze używaj [`Icon`] + [`draw_icon`] / [`icon_widget`] lub pola `icon` w [`BtnSpec`].
//!    Jeśli brakuje ikony, dopisz nowy wariant do [`Icon`] i narysuj go wektorowo w [`draw_icon`].
//! 2. **Przyciski**: Zamiast surowego `egui::Button` lub ręcznych ramek używaj [`btn`], [`icon_btn`] albo [`split_button`].
//!    Przyciski nieaktywne muszą przekazywać `disabled_reason`, aby użytkownik wiedział dlaczego akcja jest zablokowana.
//! 3. **Tokeny**: Rozmiary czcionek (`FS_*`), wysokości (`H_*`), odstępy (`SP_*`) i kolory bierz wyłącznie z `crate::theme`.
//! 4. **Mikropodpowiedzi (`set_hint`)**: Dla interakcji z klawiszami modyfikującymi (`Shift`, `R`, `PPM`, kółko myszy)
//!    wywołuj `ui_kit::set_hint(ui.ctx(), "...")` podczas `hovered()`. Podpowiedź pojawi się na dolnym pasku stanu.
//! 5. **Menu kontekstowe PPM**: Korzystaj wyłącznie z [`show_context_menu`] — zachowuje wąską, zgrabną formę (`MENU_W = 192 px`).
//! 6. **Okna dialogowe (`.dlg`)**: Nowe modale buduj przez [`show_modal_dlg`], aby zachować identyczny nagłówek `.dh`,
//!    przycisk zamknięcia `.dx` i stopkę `.df` jak w `nanxing-makieta.html`.

#![allow(dead_code)]

use crate::theme::*;
use egui::{
    Align, Align2, Color32, CornerRadius, FontId, Frame, Id, Key, Layout, Margin, Order, Painter,
    Pos2, Rect, Response, Sense, Shape, Stroke, StrokeKind, TextEdit, Ui, Vec2, pos2,
    vec2,
};
use std::hash::Hash;
use std::ops::RangeInclusive;

// ─────────────────────────────────────────────────────────────────────────────
// Kolory i interpolacja animacji
// ─────────────────────────────────────────────────────────────────────────────

pub fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    Color32::from_rgba_unmultiplied(
        (a.r() as f32 * inv + b.r() as f32 * t).round() as u8,
        (a.g() as f32 * inv + b.g() as f32 * t).round() as u8,
        (a.b() as f32 * inv + b.b() as f32 * t).round() as u8,
        (a.a() as f32 * inv + b.a() as f32 * t).round() as u8,
    )
}

pub fn with_alpha(c: Color32, alpha_mul: f32) -> Color32 {
    let a = ((c.a() as f32) * alpha_mul.clamp(0.0, 1.0)).round() as u8;
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
}

pub fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

// ─────────────────────────────────────────────────────────────────────────────
// Szyna kontekstowych mikropodpowiedzi na dolny pasek stanu + Toasty
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Default)]
struct HintBusState {
    active_hint: Option<String>,
    pending_hint: Option<String>,
    last_non_empty: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Success,
    Warning,
    Error,
}

#[derive(Clone)]
struct ToastEntry {
    kind: ToastKind,
    text: String,
    expires_at: f64,
    with_undo: bool,
}

#[derive(Clone, Default)]
struct ToastState {
    current: Option<ToastEntry>,
    last_text: String,
    last_kind: Option<ToastKind>,
    undo_triggered: bool,
}

fn hint_bus_id() -> Id {
    Id::new("nx_ui_kit_hint_bus")
}

fn toast_bus_id() -> Id {
    Id::new("nx_ui_kit_toast_bus")
}

/// Wywołaj raz na początku `App::update(ctx)` przed rysowaniem paneli.
pub fn begin_frame(ctx: &egui::Context) {
    let prev_changed = ctx.data_mut(|d| {
        let st = d.get_temp_mut_or_default::<HintBusState>(hint_bus_id());
        let changed = st.active_hint != st.pending_hint;
        st.active_hint = st.pending_hint.take();
        if let Some(ref h) = st.active_hint {
            st.last_non_empty = h.clone();
        }
        changed
    });
    if prev_changed {
        ctx.request_repaint();
    }
}

/// Zgłasza kontekstową podpowiedź sterowania (wyświetlaną na dolnym pasku stanu).
pub fn set_hint(ctx: &egui::Context, hint: impl Into<String>) {
    let text = hint.into();
    if text.is_empty() {
        return;
    }
    ctx.data_mut(|d| {
        let st = d.get_temp_mut_or_default::<HintBusState>(hint_bus_id());
        st.pending_hint = Some(text);
    });
}

/// Zwraca aktualną mikropodpowiedź z płynnym zanikaniem (100 ms).
pub fn current_hint_animated(ctx: &egui::Context) -> Option<(String, f32)> {
    let (has_active, display_txt) = ctx.data_mut(|d| {
        let st = d.get_temp_mut_or_default::<HintBusState>(hint_bus_id());
        match &st.active_hint {
            Some(txt) => (true, txt.clone()),
            None => (false, st.last_non_empty.clone()),
        }
    });
    let alpha = ctx.animate_bool_with_time(Id::new("nx_hint_fade"), has_active, 0.10);
    if alpha > 0.01 && !display_txt.is_empty() {
        Some((display_txt, alpha))
    } else {
        None
    }
}

/// Wyświetla powiadomienie typu Toast na dole obszaru roboczego.
pub fn push_toast(ctx: &egui::Context, kind: ToastKind, text: impl Into<String>) {
    let now = ctx.input(|i| i.time);
    let msg = text.into();
    ctx.data_mut(|d| {
        let st = d.get_temp_mut_or_default::<ToastState>(toast_bus_id());
        st.last_text = msg.clone();
        st.last_kind = Some(kind);
        st.current = Some(ToastEntry {
            kind,
            text: msg,
            expires_at: now + 3.4,
            with_undo: false,
        });
    });
    ctx.request_repaint();
}

/// Wyświetla powiadomienie Toast z przyciskiem „Cofnij”.
pub fn push_toast_with_undo(ctx: &egui::Context, kind: ToastKind, text: impl Into<String>) {
    let now = ctx.input(|i| i.time);
    let msg = text.into();
    ctx.data_mut(|d| {
        let st = d.get_temp_mut_or_default::<ToastState>(toast_bus_id());
        st.last_text = msg.clone();
        st.last_kind = Some(kind);
        st.current = Some(ToastEntry {
            kind,
            text: msg,
            expires_at: now + 4.8,
            with_undo: true,
        });
    });
    ctx.request_repaint();
}

/// Sprawdza i konsumuje kliknięcie przycisku „Cofnij” w aktywnym toaście.
pub fn take_toast_undo_clicked(ctx: &egui::Context) -> bool {
    ctx.data_mut(|d| {
        let st = d.get_temp_mut_or_default::<ToastState>(toast_bus_id());
        std::mem::take(&mut st.undo_triggered)
    })
}

/// Rysuje pływający `#toast` u dołu wskazanego prostokąta płótna (z fade 200 ms).
pub fn draw_toast_overlay(ui: &mut Ui, canvas_rect: Rect) {
    let ctx = ui.ctx().clone();
    let now = ctx.input(|i| i.time);

    let (is_visible, text, kind, with_undo, remaining) = ctx.data_mut(|d| {
        let st = d.get_temp_mut_or_default::<ToastState>(toast_bus_id());
        if let Some(ref cur) = st.current {
            if now < cur.expires_at {
                return (
                    true,
                    cur.text.clone(),
                    cur.kind,
                    cur.with_undo,
                    (cur.expires_at - now) as f32,
                );
            }
            st.current = None;
        }
        (
            false,
            st.last_text.clone(),
            st.last_kind.unwrap_or(ToastKind::Info),
            false,
            0.0,
        )
    });

    if is_visible {
        ctx.request_repaint_after(std::time::Duration::from_millis(
            ((remaining.min(0.25) * 1000.0) as u64).max(30),
        ));
    }

    let alpha = ctx.animate_bool_with_time(Id::new("nx_toast_fade"), is_visible, 0.20);
    if alpha <= 0.01 || text.is_empty() {
        return;
    }

    let (bg, border, fg, ico) = match kind {
        ToastKind::Info => (TOAST_BG, TOAST_BORDER, TOAST_TX, Icon::Dot),
        ToastKind::Success => (OK_BG, OK_BORDER, OK_TX, Icon::Check),
        ToastKind::Warning => (WARN_BG, WARN_BORDER, WARN, Icon::Warning),
        ToastKind::Error => (BAD_BG, BAD_BORDER, BAD_TX, Icon::Close),
    };

    let font = FontId::proportional(FS_MD);
    let galley = ui.painter().layout_no_wrap(text.clone(), font.clone(), with_alpha(fg, alpha));
    let undo_w = if with_undo { 62.0 } else { 0.0 };
    let w = (galley.size().x + 42.0 + undo_w).min(canvas_rect.width() - 24.0);
    let h = 30.0;
    let rect = Rect::from_center_size(
        pos2(canvas_rect.center().x, canvas_rect.bottom() - 26.0),
        vec2(w, h),
    );

    egui::Area::new(Id::new("nx_canvas_toast_area"))
        .order(Order::Foreground)
        .fixed_pos(rect.min)
        .interactable(with_undo)
        .show(&ctx, |ui| {
            let (r, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
            let p = ui.painter();
            p.rect_filled(r, 0.0_f32, with_alpha(bg, alpha * 0.96));
            p.rect_stroke(
                r,
                0.0,
                Stroke::new(1.0_f32, with_alpha(border, alpha)),
                StrokeKind::Inside,
            );

            let ico_rect = Rect::from_center_size(pos2(r.left() + 14.0, r.center().y), vec2(12.0, 12.0));
            draw_icon(p, ico, ico_rect, with_alpha(fg, alpha));

            p.galley(
                pos2(r.left() + 26.0, r.center().y - galley.size().y * 0.5),
                galley,
                with_alpha(fg, alpha),
            );

            if with_undo {
                let btn_r = Rect::from_min_max(
                    pos2(r.right() - 56.0, r.top() + 4.0),
                    pos2(r.right() - 6.0, r.bottom() - 4.0),
                );
                let resp = ui.interact(btn_r, Id::new("nx_toast_undo_btn"), Sense::click());
                let btn_bg = if resp.hovered() {
                    with_alpha(ACC, alpha * 0.45)
                } else {
                    with_alpha(BG_0, alpha * 0.55)
                };
                p.rect_filled(btn_r, 0.0_f32, btn_bg);
                p.rect_stroke(
                    btn_r,
                    0.0,
                    Stroke::new(1.0_f32, with_alpha(border, alpha)),
                    StrokeKind::Inside,
                );
                p.text(
                    btn_r.center(),
                    Align2::CENTER_CENTER,
                    "Cofnij",
                    FontId::proportional(FS_SM),
                    with_alpha(PRI_TX, alpha),
                );
                if resp.clicked() {
                    ctx.data_mut(|d| {
                        let st = d.get_temp_mut_or_default::<ToastState>(toast_bus_id());
                        st.undo_triggered = true;
                        st.current = None;
                    });
                }
            }
        });
}

/// Rysuje wektorowy, płynnie obracający się łuk (spinner 270°), używany w panelu postępu i pasku statusu.
pub fn draw_spinner(
    painter: &egui::Painter,
    center: Pos2,
    radius: f32,
    stroke_w: f32,
    color: Color32,
    time_secs: f64,
) {
    let start_ang = (time_secs * std::f64::consts::TAU) as f32;
    let sweep = std::f32::consts::TAU * 0.72;
    let steps = 14usize;
    let pts: Vec<Pos2> = (0..=steps)
        .map(|i| {
            let t = i as f32 / steps as f32;
            let a = start_ang + sweep * t;
            pos2(center.x + radius * a.cos(), center.y + radius * a.sin())
        })
        .collect();
    painter.add(egui::Shape::line(pts, Stroke::new(stroke_w, color)));
}

// ─────────────────────────────────────────────────────────────────────────────
// Wektorowe ikony (100% bez emoji)
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Icon {
    File,
    Folder,
    Csv,
    Play,
    Stop,
    Refresh,
    Reset,
    Export,
    Gear,
    ChevronUp,
    ChevronDown,
    ChevronLeft,
    ChevronRight,
    Plus,
    Minus,
    Close,
    Check,
    Warning,
    Trash,
    Search,
    More,
    Eye,
    EyeOff,
    RotateCw,
    RotateCcw,
    FlipH,
    FlipV,
    Mirror,
    MoveArrows,
    Fit,
    Grid,
    Freeze,
    Unfreeze,
    Clipboard,
    Undo,
    Redo,
    SidebarLeft,
    SidebarRight,
    Help,
    Sheet,
    Remnant,
    Duplicate,
    Edit,
    Dot,
    Circle,
    Square,
    AlignLeft,
    AlignCenter,
    AlignRight,
    GrainX,
    GrainY,
    NoGrain,
    Rotate90,
    Lock,
    Thickness,
    CopySettings,
    Menu,
    Drill,
    Nest,
    Swap,
    Cube,
    Link,
    Pause,
    CutOrder,
    SupportEdge,
    Heatmap,
    RapidPath,
    LeadInEdit,
}

/// Rysuje ostrą ikonę wektorową (1.25–1.4 px) wewnątrz `rect` w stylu `nanxing-makieta.html`.
pub fn draw_icon(painter: &Painter, icon: Icon, rect: Rect, color: Color32) {
    let s = rect.width().min(rect.height());
    let sq = Rect::from_center_size(rect.center(), vec2(s, s));
    let map = |nx: f32, ny: f32| -> Pos2 { pos2(sq.left() + nx * s, sq.top() + ny * s) };
    let sw = (s * 0.095).clamp(1.15, 1.6);
    let st = Stroke::new(sw, color);

    match icon {
        Icon::File => {
            let pts = vec![
                map(0.22, 0.10),
                map(0.60, 0.10),
                map(0.78, 0.28),
                map(0.78, 0.90),
                map(0.22, 0.90),
                map(0.22, 0.10),
            ];
            painter.add(Shape::line(pts, st));
            painter.add(Shape::line(
                vec![map(0.58, 0.10), map(0.58, 0.30), map(0.78, 0.30)],
                st,
            ));
        }
        Icon::Folder => {
            let pts = vec![
                map(0.10, 0.24),
                map(0.38, 0.24),
                map(0.48, 0.35),
                map(0.90, 0.35),
                map(0.90, 0.84),
                map(0.10, 0.84),
                map(0.10, 0.24),
            ];
            painter.add(Shape::line(pts, st));
        }
        Icon::Csv => {
            let r = Rect::from_min_max(map(0.14, 0.16), map(0.86, 0.84));
            painter.rect_stroke(r, 0.0_f32, st, StrokeKind::Inside);
            painter.line_segment([map(0.14, 0.40), map(0.86, 0.40)], st);
            painter.line_segment([map(0.14, 0.62), map(0.86, 0.62)], st);
            painter.line_segment([map(0.42, 0.16), map(0.42, 0.84)], st);
        }
        Icon::Play => {
            painter.add(Shape::convex_polygon(
                vec![map(0.24, 0.16), map(0.82, 0.50), map(0.24, 0.84)],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Stop => {
            let r = Rect::from_min_max(map(0.22, 0.22), map(0.78, 0.78));
            painter.rect_filled(r, 0.0_f32, color);
        }
        Icon::Refresh => {
            draw_arc(painter, sq.center(), s * 0.34, -2.5, 2.3, st);
            painter.add(Shape::line(
                vec![map(0.62, 0.14), map(0.82, 0.22), map(0.74, 0.42)],
                st,
            ));
        }
        Icon::Reset | Icon::RotateCcw => {
            draw_arc(painter, sq.center(), s * 0.33, -2.2, 2.6, st);
            painter.add(Shape::line(
                vec![map(0.38, 0.14), map(0.18, 0.22), map(0.26, 0.42)],
                st,
            ));
        }
        Icon::RotateCw => {
            draw_arc(painter, sq.center(), s * 0.33, -0.9, 3.9, st);
            painter.add(Shape::line(
                vec![map(0.62, 0.14), map(0.82, 0.22), map(0.74, 0.42)],
                st,
            ));
        }
        Icon::Export => {
            painter.line_segment([map(0.50, 0.14), map(0.50, 0.66)], st);
            painter.add(Shape::line(
                vec![map(0.28, 0.46), map(0.50, 0.68), map(0.72, 0.46)],
                st,
            ));
            painter.add(Shape::line(
                vec![
                    map(0.16, 0.66),
                    map(0.16, 0.86),
                    map(0.84, 0.86),
                    map(0.84, 0.66),
                ],
                st,
            ));
        }
        Icon::Gear => {
            let c = sq.center();
            painter.circle_stroke(c, s * 0.17, st);
            painter.circle_stroke(c, s * 0.32, Stroke::new(sw * 0.9, color));
            for i in 0..8 {
                let a = (i as f32) * std::f32::consts::FRAC_PI_4;
                let p1 = c + vec2(a.cos(), a.sin()) * (s * 0.31);
                let p2 = c + vec2(a.cos(), a.sin()) * (s * 0.43);
                painter.line_segment([p1, p2], st);
            }
        }
        Icon::ChevronUp => {
            painter.add(Shape::line(
                vec![map(0.22, 0.64), map(0.50, 0.34), map(0.78, 0.64)],
                st,
            ));
        }
        Icon::ChevronDown => {
            painter.add(Shape::line(
                vec![map(0.22, 0.36), map(0.50, 0.66), map(0.78, 0.36)],
                st,
            ));
        }
        Icon::ChevronLeft => {
            painter.add(Shape::line(
                vec![map(0.64, 0.22), map(0.34, 0.50), map(0.64, 0.78)],
                st,
            ));
        }
        Icon::ChevronRight => {
            painter.add(Shape::line(
                vec![map(0.36, 0.22), map(0.66, 0.50), map(0.36, 0.78)],
                st,
            ));
        }
        Icon::Plus => {
            painter.line_segment([map(0.50, 0.18), map(0.50, 0.82)], st);
            painter.line_segment([map(0.18, 0.50), map(0.82, 0.50)], st);
        }
        Icon::Minus => {
            painter.line_segment([map(0.20, 0.50), map(0.80, 0.50)], st);
        }
        Icon::Close => {
            painter.line_segment([map(0.22, 0.22), map(0.78, 0.78)], st);
            painter.line_segment([map(0.78, 0.22), map(0.22, 0.78)], st);
        }
        Icon::Check => {
            painter.add(Shape::line(
                vec![map(0.18, 0.52), map(0.41, 0.76), map(0.84, 0.26)],
                Stroke::new(sw * 1.15, color),
            ));
        }
        Icon::Warning => {
            painter.add(Shape::line(
                vec![
                    map(0.50, 0.14),
                    map(0.88, 0.84),
                    map(0.12, 0.84),
                    map(0.50, 0.14),
                ],
                st,
            ));
            painter.line_segment([map(0.50, 0.40), map(0.50, 0.62)], st);
            painter.circle_filled(map(0.50, 0.73), sw * 0.65, color);
        }
        Icon::Trash => {
            painter.line_segment([map(0.18, 0.26), map(0.82, 0.26)], st);
            painter.add(Shape::line(
                vec![
                    map(0.36, 0.26),
                    map(0.36, 0.15),
                    map(0.64, 0.15),
                    map(0.64, 0.26),
                ],
                st,
            ));
            painter.add(Shape::line(
                vec![
                    map(0.26, 0.26),
                    map(0.30, 0.86),
                    map(0.70, 0.86),
                    map(0.74, 0.26),
                ],
                st,
            ));
            painter.line_segment([map(0.43, 0.40), map(0.43, 0.72)], st);
            painter.line_segment([map(0.57, 0.40), map(0.57, 0.72)], st);
        }
        Icon::Search => {
            painter.circle_stroke(map(0.43, 0.43), s * 0.26, st);
            painter.line_segment([map(0.62, 0.62), map(0.86, 0.86)], st);
        }
        Icon::More => {
            let r = (s * 0.075).max(1.2);
            painter.circle_filled(map(0.24, 0.50), r, color);
            painter.circle_filled(map(0.50, 0.50), r, color);
            painter.circle_filled(map(0.76, 0.50), r, color);
        }
        Icon::Eye => {
            draw_arc(painter, map(0.50, 0.68), s * 0.42, -2.35, -0.79, st);
            draw_arc(painter, map(0.50, 0.32), s * 0.42, 0.79, 2.35, st);
            painter.circle_stroke(sq.center(), s * 0.13, st);
        }
        Icon::EyeOff => {
            draw_icon(painter, Icon::Eye, rect, color);
            painter.line_segment([map(0.18, 0.82), map(0.82, 0.18)], st);
        }
        Icon::FlipH => {
            painter.line_segment([map(0.16, 0.36), map(0.84, 0.36)], st);
            painter.add(Shape::line(
                vec![map(0.66, 0.20), map(0.84, 0.36), map(0.66, 0.52)],
                st,
            ));
            painter.line_segment([map(0.84, 0.66), map(0.16, 0.66)], st);
            painter.add(Shape::line(
                vec![map(0.34, 0.50), map(0.16, 0.66), map(0.34, 0.82)],
                st,
            ));
        }
        Icon::FlipV => {
            painter.line_segment([map(0.36, 0.16), map(0.36, 0.84)], st);
            painter.add(Shape::line(
                vec![map(0.20, 0.34), map(0.36, 0.16), map(0.52, 0.34)],
                st,
            ));
            painter.line_segment([map(0.66, 0.16), map(0.66, 0.84)], st);
            painter.add(Shape::line(
                vec![map(0.50, 0.66), map(0.66, 0.84), map(0.82, 0.66)],
                st,
            ));
        }
        Icon::Mirror => {
            painter.line_segment([map(0.50, 0.14), map(0.50, 0.86)], st);
            painter.add(Shape::line(
                vec![
                    map(0.14, 0.72),
                    map(0.38, 0.28),
                    map(0.38, 0.72),
                    map(0.14, 0.72),
                ],
                st,
            ));
            painter.add(Shape::line(
                vec![
                    map(0.86, 0.72),
                    map(0.62, 0.28),
                    map(0.62, 0.72),
                    map(0.86, 0.72),
                ],
                st,
            ));
        }
        Icon::MoveArrows => {
            painter.line_segment([map(0.50, 0.14), map(0.50, 0.86)], st);
            painter.line_segment([map(0.14, 0.50), map(0.86, 0.50)], st);
            painter.add(Shape::line(
                vec![map(0.36, 0.26), map(0.50, 0.12), map(0.64, 0.26)],
                st,
            ));
            painter.add(Shape::line(
                vec![map(0.36, 0.74), map(0.50, 0.88), map(0.64, 0.74)],
                st,
            ));
            painter.add(Shape::line(
                vec![map(0.26, 0.36), map(0.12, 0.50), map(0.26, 0.64)],
                st,
            ));
            painter.add(Shape::line(
                vec![map(0.74, 0.36), map(0.88, 0.50), map(0.74, 0.64)],
                st,
            ));
        }
        Icon::Fit => {
            painter.add(Shape::line(
                vec![map(0.16, 0.36), map(0.16, 0.16), map(0.36, 0.16)],
                st,
            ));
            painter.add(Shape::line(
                vec![map(0.64, 0.16), map(0.84, 0.16), map(0.84, 0.36)],
                st,
            ));
            painter.add(Shape::line(
                vec![map(0.16, 0.64), map(0.16, 0.84), map(0.36, 0.84)],
                st,
            ));
            painter.add(Shape::line(
                vec![map(0.64, 0.84), map(0.84, 0.84), map(0.84, 0.64)],
                st,
            ));
            painter.circle_filled(sq.center(), sw * 0.9, color);
        }
        Icon::Grid => {
            let r = Rect::from_min_max(map(0.16, 0.16), map(0.84, 0.84));
            painter.rect_stroke(r, 0.0_f32, st, StrokeKind::Inside);
            painter.line_segment([map(0.50, 0.16), map(0.50, 0.84)], st);
            painter.line_segment([map(0.16, 0.50), map(0.84, 0.50)], st);
        }
        Icon::Freeze => {
            let r = Rect::from_min_max(map(0.22, 0.44), map(0.78, 0.86));
            painter.rect_stroke(r, 0.0_f32, st, StrokeKind::Inside);
            draw_arc(painter, map(0.50, 0.44), s * 0.18, -std::f32::consts::PI, 0.0_f32, st);
        }
        Icon::Unfreeze => {
            let r = Rect::from_min_max(map(0.22, 0.46), map(0.78, 0.86));
            painter.rect_stroke(r, 0.0_f32, st, StrokeKind::Inside);
            draw_arc(painter, map(0.62, 0.36), s * 0.18, -std::f32::consts::PI, 0.0_f32, st);
        }
        Icon::Clipboard => {
            let r = Rect::from_min_max(map(0.22, 0.24), map(0.78, 0.88));
            painter.rect_stroke(r, 0.0_f32, st, StrokeKind::Inside);
            let top = Rect::from_min_max(map(0.36, 0.12), map(0.64, 0.28));
            painter.rect_filled(top, 0.0_f32, BG_1);
            painter.rect_stroke(top, 0.0_f32, st, StrokeKind::Inside);
        }
        Icon::Undo => {
            painter.line_segment([map(0.22, 0.40), map(0.66, 0.40)], st);
            painter.add(Shape::line(
                vec![map(0.40, 0.22), map(0.20, 0.40), map(0.40, 0.58)],
                st,
            ));
            draw_arc(painter, map(0.62, 0.58), s * 0.18, -1.57, 1.8, st);
        }
        Icon::Redo => {
            painter.line_segment([map(0.78, 0.40), map(0.34, 0.40)], st);
            painter.add(Shape::line(
                vec![map(0.60, 0.22), map(0.80, 0.40), map(0.60, 0.58)],
                st,
            ));
            draw_arc(painter, map(0.38, 0.58), s * 0.18, 1.34, 4.71, st);
        }
        Icon::SidebarLeft => {
            let r = Rect::from_min_max(map(0.12, 0.18), map(0.88, 0.82));
            painter.rect_stroke(r, 0.0_f32, st, StrokeKind::Inside);
            painter.line_segment([map(0.38, 0.18), map(0.38, 0.82)], st);
        }
        Icon::SidebarRight => {
            let r = Rect::from_min_max(map(0.12, 0.18), map(0.88, 0.82));
            painter.rect_stroke(r, 0.0_f32, st, StrokeKind::Inside);
            painter.line_segment([map(0.62, 0.18), map(0.62, 0.82)], st);
        }
        Icon::Help => {
            draw_arc(painter, map(0.50, 0.36), s * 0.16, -2.7, 1.1, st);
            painter.line_segment([map(0.57, 0.50), map(0.50, 0.62)], st);
            painter.circle_filled(map(0.50, 0.78), sw * 0.75, color);
        }
        Icon::Sheet => {
            let r = Rect::from_min_max(map(0.12, 0.22), map(0.88, 0.78));
            painter.rect_stroke(r, 0.0_f32, st, StrokeKind::Inside);
            painter.line_segment([map(0.48, 0.22), map(0.48, 0.78)], st);
            painter.line_segment([map(0.48, 0.52), map(0.88, 0.52)], st);
        }
        Icon::Remnant => {
            painter.add(Shape::line(
                vec![
                    map(0.14, 0.20),
                    map(0.86, 0.20),
                    map(0.86, 0.52),
                    map(0.52, 0.52),
                    map(0.52, 0.82),
                    map(0.14, 0.82),
                    map(0.14, 0.20),
                ],
                st,
            ));
        }
        Icon::Duplicate => {
            let r1 = Rect::from_min_max(map(0.32, 0.32), map(0.86, 0.86));
            painter.rect_stroke(r1, 0.0_f32, st, StrokeKind::Inside);
            painter.add(Shape::line(
                vec![
                    map(0.28, 0.68),
                    map(0.14, 0.68),
                    map(0.14, 0.14),
                    map(0.68, 0.14),
                    map(0.68, 0.28),
                ],
                st,
            ));
        }
        Icon::Edit => {
            painter.add(Shape::line(
                vec![
                    map(0.66, 0.16),
                    map(0.84, 0.34),
                    map(0.36, 0.82),
                    map(0.16, 0.84),
                    map(0.18, 0.64),
                    map(0.66, 0.16),
                ],
                st,
            ));
        }
        Icon::Dot => {
            painter.circle_filled(sq.center(), (s * 0.22).max(2.0), color);
        }
        Icon::Circle => {
            painter.circle_stroke(sq.center(), s * 0.30, st);
        }
        Icon::Square => {
            let r = Rect::from_min_max(map(0.24, 0.24), map(0.76, 0.76));
            painter.rect_filled(r, 0.0_f32, color);
        }
        Icon::AlignLeft => {
            painter.line_segment([map(0.22, 0.16), map(0.22, 0.84)], st);
            let r = Rect::from_min_max(map(0.36, 0.32), map(0.82, 0.68));
            painter.rect_stroke(r, 0.0_f32, st, StrokeKind::Inside);
        }
        Icon::AlignCenter => {
            painter.line_segment([map(0.50, 0.12), map(0.50, 0.88)], st);
            let r = Rect::from_min_max(map(0.24, 0.32), map(0.76, 0.68));
            painter.rect_stroke(r, 0.0_f32, st, StrokeKind::Inside);
        }
        Icon::AlignRight => {
            painter.line_segment([map(0.78, 0.16), map(0.78, 0.84)], st);
            let r = Rect::from_min_max(map(0.18, 0.32), map(0.64, 0.68));
            painter.rect_stroke(r, 0.0_f32, st, StrokeKind::Inside);
        }
        Icon::GrainX => {
            // Pojedyncza wyraźna strzałka pozioma (kierunek słoja wzdłuż X)
            painter.line_segment([map(0.14, 0.50), map(0.84, 0.50)], st);
            painter.add(Shape::line(
                vec![map(0.58, 0.24), map(0.84, 0.50), map(0.58, 0.76)],
                st,
            ));
        }
        Icon::GrainY => {
            // Pojedyncza wyraźna strzałka pionowa (kierunek słoja wzdłuż Y)
            painter.line_segment([map(0.50, 0.86), map(0.50, 0.16)], st);
            painter.add(Shape::line(
                vec![map(0.24, 0.42), map(0.50, 0.16), map(0.76, 0.42)],
                st,
            ));
        }
        Icon::NoGrain => {
            draw_arc(painter, sq.center(), s * 0.31, -2.35, 2.85, st);
            painter.add(Shape::line(
                vec![map(0.19, 0.16), map(0.19, 0.36), map(0.39, 0.36)],
                st,
            ));
        }
        Icon::Rotate90 => {
            draw_arc(painter, sq.center(), s * 0.31, -0.75, 4.15, st);
            painter.add(Shape::line(
                vec![map(0.81, 0.16), map(0.81, 0.36), map(0.61, 0.36)],
                st,
            ));
        }
        Icon::Lock => {
            let body = Rect::from_min_max(map(0.22, 0.44), map(0.78, 0.85));
            painter.rect_stroke(body, 0.0_f32, st, StrokeKind::Inside);
            painter.line_segment([map(0.34, 0.44), map(0.34, 0.31)], st);
            painter.line_segment([map(0.66, 0.44), map(0.66, 0.31)], st);
            draw_arc(
                painter,
                map(0.50, 0.31),
                s * 0.16,
                std::f32::consts::PI,
                std::f32::consts::TAU,
                st,
            );
        }
        Icon::Thickness => {
            painter.line_segment([map(0.125, 0.3125), map(0.875, 0.3125)], st);
            painter.line_segment([map(0.125, 0.6875), map(0.875, 0.6875)], st);
            painter.line_segment([map(0.50, 0.3125), map(0.50, 0.6875)], st);
            painter.add(Shape::line(
                vec![map(0.375, 0.44), map(0.50, 0.3125), map(0.625, 0.44)],
                st,
            ));
            painter.add(Shape::line(
                vec![map(0.375, 0.56), map(0.50, 0.6875), map(0.625, 0.56)],
                st,
            ));
        }
        Icon::CopySettings => {
            let front = Rect::from_min_max(map(0.19, 0.22), map(0.69, 0.84));
            painter.rect_stroke(front, 0.0_f32, st, StrokeKind::Inside);
            painter.add(Shape::line(
                vec![
                    map(0.375, 0.22),
                    map(0.375, 0.11),
                    map(0.81, 0.11),
                    map(0.81, 0.72),
                    map(0.69, 0.72),
                ],
                st,
            ));
        }
        Icon::Menu => {
            painter.line_segment([map(0.16, 0.28), map(0.84, 0.28)], st);
            painter.line_segment([map(0.16, 0.50), map(0.84, 0.50)], st);
            painter.line_segment([map(0.16, 0.72), map(0.84, 0.72)], st);
        }
        Icon::Drill => {
            painter.circle_stroke(sq.center(), s * 0.17, st);
            painter.line_segment([map(0.50, 0.12), map(0.50, 0.28)], st);
            painter.line_segment([map(0.50, 0.72), map(0.50, 0.88)], st);
            painter.line_segment([map(0.12, 0.50), map(0.28, 0.50)], st);
            painter.line_segment([map(0.72, 0.50), map(0.88, 0.50)], st);
        }
        Icon::Nest => {
            let outer = Rect::from_min_max(map(0.12, 0.12), map(0.88, 0.88));
            painter.rect_stroke(outer, 0.0_f32, st, StrokeKind::Inside);
            let r1 = Rect::from_min_max(map(0.22, 0.22), map(0.54, 0.48));
            let r2 = Rect::from_min_max(map(0.60, 0.22), map(0.78, 0.78));
            let r3 = Rect::from_min_max(map(0.22, 0.54), map(0.54, 0.78));
            painter.rect_stroke(r1, 0.0_f32, st, StrokeKind::Inside);
            painter.rect_stroke(r2, 0.0_f32, st, StrokeKind::Inside);
            painter.rect_stroke(r3, 0.0_f32, st, StrokeKind::Inside);
        }
        Icon::Swap => {
            painter.line_segment([map(0.18, 0.34), map(0.82, 0.34)], st);
            painter.add(Shape::line(
                vec![map(0.64, 0.18), map(0.82, 0.34), map(0.64, 0.50)],
                st,
            ));
            painter.line_segment([map(0.82, 0.66), map(0.18, 0.66)], st);
            painter.add(Shape::line(
                vec![map(0.36, 0.50), map(0.18, 0.66), map(0.36, 0.82)],
                st,
            ));
        }
        Icon::Cube => {
            painter.add(Shape::line(
                vec![
                    map(0.50, 0.12),
                    map(0.86, 0.31),
                    map(0.86, 0.69),
                    map(0.50, 0.88),
                    map(0.14, 0.69),
                    map(0.14, 0.31),
                    map(0.50, 0.12),
                ],
                st,
            ));
            painter.add(Shape::line(
                vec![map(0.14, 0.31), map(0.50, 0.50), map(0.86, 0.31)],
                st,
            ));
            painter.line_segment([map(0.50, 0.50), map(0.50, 0.88)], st);
        }
        Icon::Link => {
            painter.line_segment([map(0.40, 0.60), map(0.60, 0.40)], st);
            painter.add(Shape::line(
                vec![
                    map(0.34, 0.46),
                    map(0.20, 0.60),
                    map(0.20, 0.72),
                    map(0.28, 0.80),
                    map(0.40, 0.80),
                    map(0.54, 0.66),
                ],
                st,
            ));
            painter.add(Shape::line(
                vec![
                    map(0.66, 0.54),
                    map(0.80, 0.40),
                    map(0.80, 0.28),
                    map(0.72, 0.20),
                    map(0.60, 0.20),
                    map(0.46, 0.34),
                ],
                st,
            ));
        }
        Icon::Pause => {
            painter.rect_filled(Rect::from_min_max(map(0.24, 0.18), map(0.42, 0.82)), 0.0, color);
            painter.rect_filled(Rect::from_min_max(map(0.58, 0.18), map(0.76, 0.82)), 0.0, color);
        }
        Icon::CutOrder => {
            // Ścieżka z 3 ponumerowanymi węzłami (kolejność + wejścia)
            painter.line_segment([map(0.22, 0.26), map(0.76, 0.26)], st);
            painter.line_segment([map(0.76, 0.26), map(0.26, 0.74)], st);
            painter.line_segment([map(0.26, 0.74), map(0.78, 0.74)], st);
            painter.circle_filled(map(0.22, 0.26), s * 0.11, color);
            painter.circle_filled(map(0.76, 0.26), s * 0.09, color);
            painter.circle_filled(map(0.78, 0.74), s * 0.11, color);
        }
        Icon::SupportEdge => {
            // Prostokąt formatki z belkami podparcia wokół krawędzi
            painter.rect_stroke(
                Rect::from_min_max(map(0.26, 0.26), map(0.74, 0.74)),
                0.0,
                st,
                StrokeKind::Middle,
            );
            let st2 = Stroke::new(sw * 1.4, color);
            painter.line_segment([map(0.24, 0.12), map(0.76, 0.12)], st2);
            painter.line_segment([map(0.12, 0.24), map(0.12, 0.76)], st2);
            painter.line_segment([map(0.24, 0.88), map(0.54, 0.88)], st2);
        }
        Icon::Heatmap => {
            // Siatka 2x2 o różnych intensywnościach (mapa cieplna kar)
            painter.rect_filled(Rect::from_min_max(map(0.14, 0.14), map(0.46, 0.46)), 0.0, color);
            painter.rect_filled(
                Rect::from_min_max(map(0.54, 0.14), map(0.86, 0.46)),
                0.0,
                with_alpha(color, 0.55),
            );
            painter.rect_filled(
                Rect::from_min_max(map(0.14, 0.54), map(0.46, 0.86)),
                0.0,
                with_alpha(color, 0.30),
            );
            painter.rect_stroke(
                Rect::from_min_max(map(0.54, 0.54), map(0.86, 0.86)),
                0.0,
                st,
                StrokeKind::Middle,
            );
        }
        Icon::RapidPath => {
            // Przerywana strzałka jazdy jałowej (G0)
            painter.line_segment([map(0.14, 0.82), map(0.32, 0.64)], st);
            painter.line_segment([map(0.42, 0.54), map(0.60, 0.36)], st);
            painter.line_segment([map(0.70, 0.26), map(0.84, 0.14)], st);
            painter.line_segment([map(0.84, 0.14), map(0.64, 0.16)], st);
            painter.line_segment([map(0.84, 0.14), map(0.82, 0.34)], st);
        }
        Icon::LeadInEdit => {
            // Krawędź formatki + punkt wejścia + skośna strzałka wejścia (TIN=4)
            painter.rect_stroke(
                Rect::from_min_max(map(0.16, 0.30), map(0.84, 0.84)),
                0.0,
                st,
                StrokeKind::Middle,
            );
            painter.circle_filled(map(0.50, 0.30), s * 0.11, color);
            painter.line_segment([map(0.28, 0.10), map(0.46, 0.26)], st);
            painter.line_segment([map(0.46, 0.26), map(0.34, 0.26)], st);
            painter.line_segment([map(0.46, 0.26), map(0.46, 0.14)], st);
        }
    }
}

fn draw_arc(painter: &Painter, center: Pos2, radius: f32, a0: f32, a1: f32, stroke: Stroke) {
    let steps = 14usize;
    let pts: Vec<Pos2> = (0..=steps)
        .map(|i| {
            let t = i as f32 / steps as f32;
            let a = a0 + (a1 - a0) * t;
            center + vec2(a.cos() * radius, a.sin() * radius)
        })
        .collect();
    painter.add(Shape::line(pts, stroke));
}

/// Rysuje samodzielną ikonę wektorową jako mały widżet w `ui.horizontal(...)`.
pub fn icon_widget(ui: &mut Ui, icon: Icon, size: f32, color: Color32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    if ui.is_rect_visible(rect) {
        draw_icon(ui.painter(), icon, rect, color);
    }
    resp
}

// ─────────────────────────────────────────────────────────────────────────────
// Wspólny przycisk `btn` + `icon_btn` + `split_button` (animacja hover 120 ms)
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BtnVariant {
    Primary,
    Secondary,
    Ghost,
    Success,
    Danger,
    Violet,
}

pub struct BtnSpec<'a> {
    pub id_salt: &'a str,
    pub label: &'a str,
    pub icon: Option<Icon>,
    pub trailing_icon: Option<Icon>,
    pub variant: BtnVariant,
    pub height: f32,
    pub min_width: f32,
    pub active: bool,
    pub enabled: bool,
    pub disabled_reason: Option<&'a str>,
    pub tooltip: Option<&'a str>,
    pub hint: Option<&'a str>,
}

impl<'a> BtnSpec<'a> {
    pub fn new(id_salt: &'a str, label: &'a str) -> Self {
        Self {
            id_salt,
            label,
            icon: None,
            trailing_icon: None,
            variant: BtnVariant::Secondary,
            height: H_DLG_BTN,
            min_width: 0.0,
            active: false,
            enabled: true,
            disabled_reason: None,
            tooltip: None,
            hint: None,
        }
    }

    pub fn primary(id_salt: &'a str, label: &'a str) -> Self {
        Self::new(id_salt, label).variant(BtnVariant::Primary)
    }

    pub fn ghost(id_salt: &'a str, label: &'a str) -> Self {
        Self::new(id_salt, label).variant(BtnVariant::Ghost)
    }

    pub fn variant(mut self, v: BtnVariant) -> Self {
        self.variant = v;
        self
    }

    pub fn icon(mut self, ico: Icon) -> Self {
        self.icon = Some(ico);
        self
    }

    pub fn trailing_icon(mut self, ico: Icon) -> Self {
        self.trailing_icon = Some(ico);
        self
    }

    pub fn height(mut self, h: f32) -> Self {
        self.height = h;
        self
    }

    pub fn min_width(mut self, w: f32) -> Self {
        self.min_width = w;
        self
    }

    pub fn active(mut self, a: bool) -> Self {
        self.active = a;
        self
    }

    pub fn enabled(mut self, e: bool) -> Self {
        self.enabled = e;
        self
    }

    pub fn disabled_reason(mut self, reason: &'a str) -> Self {
        self.disabled_reason = Some(reason);
        self
    }

    pub fn tooltip(mut self, tip: &'a str) -> Self {
        self.tooltip = Some(tip);
        self
    }

    pub fn hint(mut self, h: &'a str) -> Self {
        self.hint = Some(h);
        self
    }
}

fn variant_palette(
    variant: BtnVariant,
    active: bool,
) -> ((Color32, Color32, Color32), (Color32, Color32, Color32)) {
    if active && matches!(variant, BtnVariant::Secondary | BtnVariant::Ghost) {
        return ((BG_PRI, PRI_BORDER, PRI_TX), (BG_PRI_HOV, ACC_2, PRI_TX));
    }
    match variant {
        BtnVariant::Primary => ((BG_PRI, PRI_BORDER, PRI_TX), (BG_PRI_HOV, ACC_2, PRI_TX)),
        BtnVariant::Secondary => ((BG_SEC, LINE_2, TX), (BG_SEC_HOV, ACC, Color32::WHITE)),
        BtnVariant::Ghost => (
            (Color32::TRANSPARENT, Color32::TRANSPARENT, TX_2),
            (BG_3, LINE_2, TX),
        ),
        BtnVariant::Success => ((OK_BG, OK_BORDER, OK_TX), (OK_HOV, OK, Color32::WHITE)),
        BtnVariant::Danger => ((BAD_BG, BAD_BORDER, BAD_TX), (BAD_HOV, BAD, Color32::WHITE)),
        BtnVariant::Violet => ((VIO_BG, VIO_BORDER, VIO_TX), (VIO_HOV, VIO_BORDER, Color32::WHITE)),
    }
}

pub fn btn(ui: &mut Ui, spec: BtnSpec<'_>) -> Response {
    let w = calc_btn_width(ui, &spec);
    let sense = if spec.enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(vec2(w, spec.height), sense);
    paint_and_handle_btn(ui, rect, resp, &spec)
}

fn calc_btn_width(ui: &Ui, spec: &BtnSpec<'_>) -> f32 {
    let font = FontId::proportional(FS_MD);
    let ico_sz = 13.0_f32;
    let gap = 6.0_f32;
    let pad_x = if spec.label.is_empty() { 7.0 } else { 10.0 };

    let text_w = if spec.label.is_empty() {
        0.0
    } else {
        ui.painter()
            .layout_no_wrap(spec.label.to_string(), font, TX)
            .size()
            .x
    };
    let lead_w = if spec.icon.is_some() {
        ico_sz + if spec.label.is_empty() { 0.0 } else { gap }
    } else {
        0.0
    };
    let trail_w = if spec.trailing_icon.is_some() {
        ico_sz + if spec.label.is_empty() && spec.icon.is_none() {
            0.0
        } else {
            gap
        }
    } else {
        0.0
    };
    (pad_x * 2.0 + lead_w + text_w + trail_w).max(spec.min_width)
}

fn disabled_palette(variant: BtnVariant) -> ((Color32, Color32, Color32), (Color32, Color32, Color32)) {
    match variant {
        BtnVariant::Ghost => (
            (Color32::TRANSPARENT, Color32::TRANSPARENT, Color32::from_rgb(92, 96, 102)),
            (Color32::from_rgb(30, 32, 35), Color32::from_rgb(56, 58, 62), Color32::from_rgb(126, 130, 136)),
        ),
        _ => (
            (Color32::from_rgb(24, 25, 27), Color32::from_rgb(44, 46, 50), Color32::from_rgb(104, 108, 114)),
            (Color32::from_rgb(34, 36, 40), Color32::from_rgb(66, 70, 76), Color32::from_rgb(138, 142, 148)),
        ),
    }
}

fn paint_and_handle_btn(ui: &mut Ui, rect: Rect, mut resp: Response, spec: &BtnSpec<'_>) -> Response {
    let id = ui.make_persistent_id(spec.id_salt);
    let font = FontId::proportional(FS_MD);
    let ico_sz = 13.0_f32;
    let gap = 6.0_f32;

    let text_w = if spec.label.is_empty() {
        0.0
    } else {
        ui.painter()
            .layout_no_wrap(spec.label.to_string(), font.clone(), TX)
            .size()
            .x
    };
    let lead_w = if spec.icon.is_some() {
        ico_sz + if spec.label.is_empty() { 0.0 } else { gap }
    } else {
        0.0
    };
    let trail_w = if spec.trailing_icon.is_some() {
        ico_sz + if spec.label.is_empty() && spec.icon.is_none() {
            0.0
        } else {
            gap
        }
    } else {
        0.0
    };

    let hov_t = ui
        .ctx()
        .animate_bool_with_time(id.with("hov"), resp.hovered(), 0.12);

    let ((bg0, bd0, fg0), (bg1, bd1, fg1)) = if spec.enabled {
        variant_palette(spec.variant, spec.active)
    } else {
        disabled_palette(spec.variant)
    };
    let mut bg = lerp_color(bg0, bg1, hov_t);
    let bd = lerp_color(bd0, bd1, hov_t);
    let fg = lerp_color(fg0, fg1, hov_t);
    if spec.enabled && resp.is_pointer_button_down_on() {
        bg = lerp_color(bg, BG_0, 0.35);
    }

    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        if bg.a() > 0 {
            p.rect_filled(rect, 0.0_f32, bg);
        }
        if bd.a() > 0 {
            p.rect_stroke(rect, 0.0_f32, Stroke::new(1.0_f32, bd), StrokeKind::Inside);
        }

        let content_w = lead_w + text_w + trail_w;
        let mut x = rect.center().x - content_w * 0.5;
        let cy = rect.center().y;

        if let Some(ico) = spec.icon {
            let ir = Rect::from_min_size(pos2(x, cy - ico_sz * 0.5), vec2(ico_sz, ico_sz));
            draw_icon(p, ico, ir, fg);
            x += lead_w;
        }
        if !spec.label.is_empty() {
            p.text(pos2(x, cy), Align2::LEFT_CENTER, spec.label, font, fg);
            x += text_w;
        }
        if let Some(tico) = spec.trailing_icon {
            if !spec.label.is_empty() || spec.icon.is_some() {
                x += gap;
            }
            let ir = Rect::from_min_size(pos2(x, cy - 11.0 * 0.5), vec2(11.0, 11.0));
            draw_icon(p, tico, ir, fg);
        }
    }

    if spec.enabled {
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            if let Some(h) = spec.hint {
                set_hint(ui.ctx(), h);
            }
        }
        if let Some(tip) = spec.tooltip {
            resp = resp.on_hover_text(tip);
        }
    } else if resp.hovered() {
        if let Some(reason) = spec.disabled_reason.or(spec.hint).or(spec.tooltip) {
            set_hint(ui.ctx(), reason);
        }
    }

    resp
}

pub fn icon_btn(
    ui: &mut Ui,
    id_salt: &str,
    icon: Icon,
    size: f32,
    active: bool,
    enabled: bool,
    tooltip: Option<&str>,
) -> Response {
    btn(
        ui,
        BtnSpec {
            id_salt,
            label: "",
            icon: Some(icon),
            trailing_icon: None,
            variant: if active {
                BtnVariant::Primary
            } else {
                BtnVariant::Ghost
            },
            height: size,
            min_width: size,
            active,
            enabled,
            disabled_reason: tooltip,
            tooltip,
            hint: None,
        },
    )
}

/// Split-button: lewa część uruchamia główną akcję, prawa strzałka `▾` otwiera wąskie menu popover.
/// Alokuje pojedynczy prostokąt o dokładnej wysokości `h`, dzięki czemu zachowuje idealne wyrównanie
/// pionowe zarówno w układach `LeftToRight`, jak i `RightToLeft`.
pub fn split_button(
    ui: &mut Ui,
    id_salt: &str,
    main_spec: BtnSpec<'_>,
    menu_enabled: bool,
    add_menu: impl FnOnce(&mut ContextMenuUi),
) -> Response {
    split_button_dir(ui, id_salt, main_spec, menu_enabled, true, MENU_W, add_menu)
}

pub fn split_button_down(
    ui: &mut Ui,
    id_salt: &str,
    main_spec: BtnSpec<'_>,
    menu_enabled: bool,
    menu_width: f32,
    add_menu: impl FnOnce(&mut ContextMenuUi),
) -> Response {
    split_button_dir(ui, id_salt, main_spec, menu_enabled, false, menu_width, add_menu)
}

pub fn split_button_dir(
    ui: &mut Ui,
    id_salt: &str,
    mut main_spec: BtnSpec<'_>,
    menu_enabled: bool,
    open_upwards: bool,
    menu_width: f32,
    add_menu: impl FnOnce(&mut ContextMenuUi),
) -> Response {
    let pop_id = ui.make_persistent_id(id_salt).with("split_pop");
    let mut is_open = ui
        .ctx()
        .data_mut(|d| d.get_temp::<bool>(pop_id).unwrap_or(false));

    main_spec.trailing_icon = None;
    let h = main_spec.height;
    let variant = main_spec.variant;
    let active = main_spec.active;
    let arrow_w = 24.0_f32;
    let main_w = calc_btn_width(ui, &main_spec);

    let (full_rect, _) = ui.allocate_exact_size(vec2(main_w + arrow_w, h), Sense::hover());
    let main_rect = Rect::from_min_size(full_rect.left_top(), vec2(main_w, h));
    let ar = Rect::from_min_max(
        pos2(main_rect.right(), full_rect.top()),
        full_rect.right_bottom(),
    );

    let main_sense = if main_spec.enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let main_resp_raw = ui.interact(main_rect, ui.make_persistent_id(main_spec.id_salt), main_sense);
    let main_resp = paint_and_handle_btn(ui, main_rect, main_resp_raw, &main_spec);

    let arrow_sense = if menu_enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let aresp = ui.interact(ar, pop_id.with("arrow_btn"), arrow_sense);
    let hov_t = ui.ctx().animate_bool_with_time(
        pop_id.with("ahov"),
        aresp.hovered() || (menu_enabled && is_open),
        0.12,
    );
    let ((bg0, bd0, fg0), (bg1, bd1, fg1)) = if menu_enabled {
        variant_palette(variant, active || is_open)
    } else {
        disabled_palette(variant)
    };
    let bg = lerp_color(bg0, bg1, hov_t);
    let bd = lerp_color(bd0, bd1, hov_t);
    let fg = lerp_color(fg0, fg1, hov_t);

    if ui.is_rect_visible(ar) {
        let p = ui.painter();
        if bg.a() > 0 {
            p.rect_filled(ar, 0.0_f32, bg);
        }
        if bd.a() > 0 {
            p.rect_stroke(ar, 0.0_f32, Stroke::new(1.0_f32, bd), StrokeKind::Inside);
        }
        let ir = Rect::from_center_size(ar.center(), vec2(11.0, 11.0));
        draw_icon(
            p,
            if is_open {
                Icon::ChevronUp
            } else {
                Icon::ChevronDown
            },
            ir,
            fg,
        );
    }

    if menu_enabled {
        if aresp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            if let Some(h_txt) = main_spec.hint {
                set_hint(ui.ctx(), h_txt);
            }
        }
        if aresp.clicked() {
            is_open = !is_open;
        }
    } else if aresp.hovered() {
        if let Some(reason) = main_spec
            .disabled_reason
            .or(main_spec.hint)
            .or(main_spec.tooltip)
        {
            set_hint(ui.ctx(), reason);
        }
    }

    if is_open && menu_enabled {
        let ctx = ui.ctx().clone();
        let pos = if open_upwards {
            pos2(full_rect.left(), full_rect.top() - 4.0)
        } else {
            pos2(full_rect.left(), full_rect.bottom() + 3.0)
        };
        let closed = show_popup_menu_at_width(
            &ctx,
            pop_id,
            pos,
            full_rect,
            open_upwards,
            menu_width,
            add_menu,
        );
        if closed {
            is_open = false;
        }
    } else if !menu_enabled {
        is_open = false;
    }

    ui.ctx().data_mut(|d| d.insert_temp(pop_id, is_open));
    main_resp
}

// ─────────────────────────────────────────────────────────────────────────────
// Przełącznik `switch` (.sw), `segmented` (.seg), `tri_checkbox`, `num_field`
// ─────────────────────────────────────────────────────────────────────────────

pub fn switch(ui: &mut Ui, id_salt: impl Hash, value: &mut bool, enabled: bool) -> bool {
    let id = ui.make_persistent_id(id_salt);
    let sz = vec2(30.0, 15.0);
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(sz, sense);
    let mut changed = false;
    if enabled && resp.clicked() {
        *value = !*value;
        changed = true;
    }
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }

    let t = ui.ctx().animate_bool_with_time(id, *value, 0.12);
    let alpha = if enabled { 1.0 } else { 0.4 };
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let bg = lerp_color(
            Color32::from_rgb(29, 29, 29),
            Color32::from_rgb(11, 52, 66),
            t,
        );
        let bd = lerp_color(Color32::from_rgb(54, 54, 54), ACC, t);
        let thumb_col = lerp_color(Color32::from_rgb(106, 112, 118), ACC_2, t);
        p.rect_filled(rect, 0.0_f32, with_alpha(bg, alpha));
        p.rect_stroke(
            rect,
            0.0,
            Stroke::new(1.0_f32, with_alpha(bd, alpha)),
            StrokeKind::Inside,
        );
        let x = rect.left() + 2.5 + t * (rect.width() - 5.0 - 9.0);
        let thumb = Rect::from_min_size(pos2(x, rect.top() + 3.0), vec2(9.0, 9.0));
        p.rect_filled(thumb, 0.0_f32, with_alpha(thumb_col, alpha));
    }
    changed
}

/// Segmented control w stylu `.seg` z `nanxing-makieta.html`.
pub fn segmented(
    ui: &mut Ui,
    id_salt: impl Hash,
    options: &[(Option<Icon>, &str)],
    selected: &mut usize,
    height: f32,
    full_width: Option<f32>,
) -> bool {
    let base_id = ui.make_persistent_id(id_salt);
    let mut changed = false;
    let n = options.len().max(1);
    let per_w = full_width.map(|fw| fw / n as f32);

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for (idx, (ico_opt, lbl)) in options.iter().enumerate() {
            let is_sel = *selected == idx;
            let font = FontId::proportional(FS_SM);
            let txt_w = ui
                .painter()
                .layout_no_wrap((*lbl).to_string(), font.clone(), TX)
                .size()
                .x;
            let ico_w = if ico_opt.is_some() { 15.0 } else { 0.0 };
            let w = per_w.unwrap_or(txt_w + ico_w + 18.0);
            let (rect, resp) = ui.allocate_exact_size(vec2(w, height), Sense::click());

            let hov_t = ui
                .ctx()
                .animate_bool_with_time(base_id.with(idx), resp.hovered() && !is_sel, 0.12);
            let bg = if is_sel {
                BG_PRI
            } else {
                lerp_color(BG_1, BG_3, hov_t)
            };
            let fg = if is_sel {
                PRI_TX
            } else {
                lerp_color(TX_2, TX, hov_t)
            };
            let bd = if is_sel { PRI_BORDER } else { LINE_2 };

            if ui.is_rect_visible(rect) {
                let p = ui.painter();
                p.rect_filled(rect, 0.0_f32, bg);
                p.rect_stroke(rect, 0.0_f32, Stroke::new(1.0_f32, bd), StrokeKind::Inside);

                let total_c = ico_w + txt_w;
                let mut cx = rect.center().x - total_c * 0.5;
                if let Some(ico) = ico_opt {
                    let ir = Rect::from_min_size(pos2(cx, rect.center().y - 5.5), vec2(11.0, 11.0));
                    draw_icon(p, *ico, ir, fg);
                    cx += 15.0;
                }
                p.text(pos2(cx, rect.center().y), Align2::LEFT_CENTER, *lbl, font, fg);
            }

            if resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if resp.clicked() && !is_sel {
                *selected = idx;
                changed = true;
            }
        }
    });
    changed
}

/// 3-stanowy checkbox nagłówkowy (`Some(true)` = wszystkie, `Some(false)` = żadne, `None` = częściowo).
pub fn tri_checkbox(ui: &mut Ui, id_salt: impl Hash, state: Option<bool>, label: &str) -> bool {
    let _id = ui.make_persistent_id(id_salt);
    let font = FontId::proportional(FS_SM);
    let txt_w = if label.is_empty() {
        0.0
    } else {
        ui.painter()
            .layout_no_wrap(label.to_string(), font.clone(), TX_2)
            .size()
            .x
            + 6.0
    };
    let (rect, resp) = ui.allocate_exact_size(vec2(15.0 + txt_w, 18.0), Sense::click());
    let box_r = Rect::from_min_size(pos2(rect.left(), rect.center().y - 6.5), vec2(13.0, 13.0));

    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let active = state != Some(false);
        let bg = if active { BG_PRI } else { BG_0 };
        let bd = if resp.hovered() || active {
            ACC_2
        } else {
            LINE_2
        };
        p.rect_filled(box_r, 0.0_f32, bg);
        p.rect_stroke(box_r, 0.0_f32, Stroke::new(1.0_f32, bd), StrokeKind::Inside);

        match state {
            Some(true) => draw_icon(p, Icon::Check, box_r.shrink(1.5), PRI_TX),
            None => draw_icon(p, Icon::Minus, box_r.shrink(2.0), ACC_2),
            Some(false) => {}
        }

        if !label.is_empty() {
            let fg = if resp.hovered() { TX } else { TX_2 };
            p.text(
                pos2(box_r.right() + 6.0, rect.center().y),
                Align2::LEFT_CENTER,
                label,
                font,
                fg,
            );
        }
    }
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp.clicked()
}

/// Pole liczbowe bez przycisków `±`: zmiana przeciąganiem LPM, kółkiem myszy na hoverze, dwuklik = wpis z klawiatury.
#[allow(clippy::too_many_arguments)]
pub fn num_field_f64(
    ui: &mut Ui,
    id_salt: impl Hash,
    value: &mut f64,
    range: RangeInclusive<f64>,
    speed: f64,
    decimals: usize,
    unit: &str,
    default_val: Option<f64>,
    width: f32,
    height: f32,
    enabled: bool,
) -> bool {
    let id = ui.make_persistent_id(id_salt);
    let edit_id = id.with("editing");
    let buf_id = id.with("buf");

    let mut is_editing = ui
        .ctx()
        .data_mut(|d| d.get_temp::<bool>(edit_id).unwrap_or(false));
    if !enabled {
        is_editing = false;
    }

    let mut changed = false;

    if is_editing {
        let mut buf = ui
            .ctx()
            .data_mut(|d| d.get_temp::<String>(buf_id).unwrap_or_default());
        let te = TextEdit::singleline(&mut buf)
            .desired_width(width)
            .font(FontId::monospace(FS_MD));
        let resp = ui.add_sized([width, height], te);
        resp.request_focus();

        let enter = ui.input(|i| i.key_pressed(Key::Enter));
        let esc = ui.input(|i| i.key_pressed(Key::Escape));

        if esc {
            is_editing = false;
        } else if enter || resp.lost_focus() {
            let norm = buf.trim().replace(',', ".");
            if let Ok(parsed) = norm.parse::<f64>() {
                let clamped = parsed.clamp(*range.start(), *range.end());
                if (clamped - *value).abs() > 1e-6 {
                    *value = clamped;
                    changed = true;
                }
            }
            is_editing = false;
        }
        ui.ctx().data_mut(|d| {
            d.insert_temp(edit_id, is_editing);
            d.insert_temp(buf_id, buf);
        });
        return changed;
    }

    let sense = if enabled {
        Sense::click_and_drag()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), sense);

    if enabled {
        if resp.double_clicked() || (resp.clicked() && ui.input(|i| i.modifiers.ctrl)) {
            let init = format!("{:.*}", decimals, *value);
            ui.ctx().data_mut(|d| {
                d.insert_temp(edit_id, true);
                d.insert_temp(buf_id, init);
            });
            return false;
        }

        if resp.dragged() {
            let dx = resp.drag_delta().x as f64;
            if dx.abs() > 0.0 {
                let next = (*value + dx * speed * 0.5).clamp(*range.start(), *range.end());
                let factor = 10_f64.powi(decimals as i32);
                let rounded = (next * factor).round() / factor;
                if (rounded - *value).abs() > 1e-6 {
                    *value = rounded;
                    changed = true;
                }
            }
        }

        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
            set_hint(
                ui.ctx(),
                "Przeciągnij lub kręć kółkiem myszy · dwuklik = wpisz z klawiatury",
            );
            let scroll = ui.input(|i| i.raw_scroll_delta.y);
            if scroll.abs() > 0.1 {
                let dir = if scroll > 0.0 { 1.0 } else { -1.0 };
                let next = (*value + dir * speed).clamp(*range.start(), *range.end());
                let factor = 10_f64.powi(decimals as i32);
                let rounded = (next * factor).round() / factor;
                if (rounded - *value).abs() > 1e-6 {
                    *value = rounded;
                    changed = true;
                }
            }
        }
    }

    let hov_t = ui
        .ctx()
        .animate_bool_with_time(id.with("hov"), enabled && (resp.hovered() || resp.dragged()), 0.12);
    let alpha = if enabled { 1.0 } else { 0.45 };
    let is_modified = default_val.is_some_and(|dv| (*value - dv).abs() > 1e-4);

    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let bg = with_alpha(lerp_color(BG_0, BG_2, hov_t), alpha);
        let bd = with_alpha(lerp_color(LINE_2, ACC, hov_t), alpha);
        p.rect_filled(rect, 0.0_f32, bg);
        p.rect_stroke(rect, 0.0_f32, Stroke::new(1.0_f32, bd), StrokeKind::Inside);

        if is_modified {
            p.circle_filled(
                pos2(rect.left() + 5.5, rect.center().y),
                2.2,
                with_alpha(WARN, alpha),
            );
        }

        let val_str = format!("{:.*}", decimals, *value);
        let unit_w = if unit.is_empty() {
            0.0
        } else {
            let ug = p.layout_no_wrap(
                unit.to_string(),
                FontId::monospace(FS_XS),
                with_alpha(TX_3, alpha),
            );
            let uw = ug.size().x;
            p.galley(
                pos2(rect.right() - uw - 6.0, rect.center().y - ug.size().y * 0.5),
                ug,
                with_alpha(TX_3, alpha),
            );
            uw + 4.0
        };

        p.text(
            pos2(rect.right() - unit_w - 6.0, rect.center().y),
            Align2::RIGHT_CENTER,
            val_str,
            FontId::monospace(FS_MD),
            with_alpha(TX, alpha),
        );
    }

    changed
}

// ─────────────────────────────────────────────────────────────────────────────
// Wąskie, zgrabne menu kontekstowe PPM i Popovery
// ─────────────────────────────────────────────────────────────────────────────

pub struct ContextMenuUi<'a> {
    pub ui: &'a mut Ui,
    pub clicked_any: bool,
    pub menu_width: f32,
    pub menu_id: Id,
    pub sub_rect: Option<Rect>,
    pub hovered_other_item: bool,
}

impl<'a> ContextMenuUi<'a> {
    pub fn item(
        &mut self,
        icon: Option<Icon>,
        label: &str,
        shortcut: &str,
        enabled: bool,
    ) -> bool {
        self.item_internal(icon, label, shortcut, enabled, false, None)
    }

    pub fn item_with_hint(
        &mut self,
        icon: Option<Icon>,
        label: &str,
        shortcut: &str,
        enabled: bool,
        hint: &str,
    ) -> bool {
        self.item_internal(icon, label, shortcut, enabled, false, Some(hint))
    }

    pub fn check_item(
        &mut self,
        checked: bool,
        label: &str,
        shortcut: &str,
        enabled: bool,
    ) -> bool {
        let ico = if checked { Some(Icon::Check) } else { None };
        self.item_internal(ico, label, shortcut, enabled, false, None)
    }

    pub fn danger_item(
        &mut self,
        icon: Option<Icon>,
        label: &str,
        shortcut: &str,
        enabled: bool,
    ) -> bool {
        self.item_internal(icon, label, shortcut, enabled, true, None)
    }

    pub fn danger_item_with_hint(
        &mut self,
        icon: Option<Icon>,
        label: &str,
        shortcut: &str,
        enabled: bool,
        hint: &str,
    ) -> bool {
        self.item_internal(icon, label, shortcut, enabled, true, Some(hint))
    }

    fn item_internal(
        &mut self,
        icon: Option<Icon>,
        label: &str,
        shortcut: &str,
        enabled: bool,
        danger: bool,
        hint: Option<&str>,
    ) -> bool {
        let w = self.ui.available_width().max(self.menu_width - 2.0);
        let h = 25.0;
        let sense = if enabled {
            Sense::click()
        } else {
            Sense::hover()
        };
        let (rect, resp) = self.ui.allocate_exact_size(vec2(w, h), sense);

        if resp.hovered() {
            self.hovered_other_item = true;
            if let Some(ht) = hint {
                set_hint(self.ui.ctx(), ht);
            }
        }

        if self.ui.is_rect_visible(rect) {
            let p = self.ui.painter();
            if enabled && resp.hovered() {
                p.rect_filled(
                    rect,
                    0.0_f32,
                    if danger {
                        Color32::from_rgb(122, 47, 42)
                    } else {
                        ACC
                    },
                );
            }
            let alpha = if enabled { 1.0 } else { 0.38 };
            let fg = if danger {
                with_alpha(
                    if enabled && resp.hovered() {
                        Color32::WHITE
                    } else {
                        Color32::from_rgb(224, 120, 111)
                    },
                    alpha,
                )
            } else {
                with_alpha(if enabled && resp.hovered() { Color32::WHITE } else { TX }, alpha)
            };
            let ico_col = if enabled && resp.hovered() {
                fg
            } else if danger {
                fg
            } else {
                with_alpha(TX_2, alpha)
            };

            if let Some(ico) = icon {
                let ir = Rect::from_center_size(pos2(rect.left() + 14.0, rect.center().y), vec2(13.0, 13.0));
                draw_icon(p, ico, ir, ico_col);
            }
            p.text(
                pos2(rect.left() + 28.0, rect.center().y),
                Align2::LEFT_CENTER,
                label,
                FontId::proportional(FS_MD),
                fg,
            );
            if !shortcut.is_empty() {
                let sc_col = if enabled && resp.hovered() {
                    Color32::from_rgb(207, 233, 243)
                } else {
                    with_alpha(TX_3, alpha)
                };
                p.text(
                    pos2(rect.right() - 9.0, rect.center().y),
                    Align2::RIGHT_CENTER,
                    shortcut,
                    FontId::monospace(FS_XS),
                    sc_col,
                );
            }
        }

        if enabled && resp.hovered() {
            self.ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if enabled && resp.clicked() {
            self.clicked_any = true;
            true
        } else {
            false
        }
    }

    /// Pozycja otwierająca kaskadowe podmenu po prawej stronie (np. `Zmień grubość ▸`).
    pub fn submenu_item(
        &mut self,
        sub_key: &str,
        icon: Option<Icon>,
        label: &str,
        right_text: &str,
        hint: &str,
        sub_width: f32,
        add_sub: impl FnOnce(&mut ContextMenuUi),
    ) {
        let w = self.ui.available_width().max(self.menu_width - 2.0);
        let h = 25.0;
        let (rect, resp) = self.ui.allocate_exact_size(vec2(w, h), Sense::click());

        let active_sub_id = self.menu_id.with("active_sub");
        let mut active_sub = self
            .ui
            .ctx()
            .data_mut(|d| d.get_temp::<Option<String>>(active_sub_id).flatten());
        let mut is_open = active_sub.as_deref() == Some(sub_key);

        if resp.hovered() || resp.clicked() {
            is_open = true;
            active_sub = Some(sub_key.to_string());
            self.ui
                .ctx()
                .data_mut(|d| d.insert_temp(active_sub_id, active_sub.clone()));
            if !hint.is_empty() {
                set_hint(self.ui.ctx(), hint);
            }
        }
        let prev_hovered_other = self
            .ui
            .ctx()
            .data_mut(|d| d.get_temp::<bool>(self.menu_id.with("prev_hov_other")).unwrap_or(false));

        if self.ui.is_rect_visible(rect) {
            let p = self.ui.painter();
            let hi = resp.hovered() || is_open;
            if hi {
                p.rect_filled(rect, 0.0_f32, ACC);
            }
            let fg = if hi { Color32::WHITE } else { TX };
            let ico_col = if hi { Color32::WHITE } else { TX_2 };

            if let Some(ico) = icon {
                let ir = Rect::from_center_size(pos2(rect.left() + 14.0, rect.center().y), vec2(13.0, 13.0));
                draw_icon(p, ico, ir, ico_col);
            }
            p.text(
                pos2(rect.left() + 28.0, rect.center().y),
                Align2::LEFT_CENTER,
                label,
                FontId::proportional(FS_MD),
                fg,
            );

            let chev_r = Rect::from_center_size(pos2(rect.right() - 12.0, rect.center().y), vec2(11.0, 11.0));
            draw_icon(
                p,
                Icon::ChevronRight,
                chev_r,
                if hi { Color32::from_rgb(207, 233, 243) } else { TX_3 },
            );
            if !right_text.is_empty() {
                p.text(
                    pos2(rect.right() - 22.0, rect.center().y),
                    Align2::RIGHT_CENTER,
                    right_text,
                    FontId::monospace(FS_XS),
                    if hi { Color32::from_rgb(207, 233, 243) } else { TX_3 },
                );
            }
        }

        if resp.hovered() {
            self.ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }

        if is_open {
            let ctx = self.ui.ctx().clone();
            let screen = ctx.screen_rect();
            let sub_id = self.menu_id.with(("sub_area", sub_key));
            let prev_sub_h = ctx
                .data_mut(|d| d.get_temp::<f32>(sub_id.with("h")).unwrap_or(220.0));
            let sx = if rect.right() + 2.0 + sub_width <= screen.right() - 4.0 {
                rect.right() + 2.0
            } else {
                (rect.left() - sub_width - 2.0).max(screen.left() + 4.0)
            };
            let sy = (rect.top() - 3.0).clamp(
                screen.top() + 4.0,
                (screen.bottom() - prev_sub_h - 4.0).max(screen.top() + 4.0),
            );

            let mut sub_clicked = false;
            let sub_area = egui::Area::new(sub_id)
                .order(Order::Tooltip)
                .fixed_pos(pos2(sx, sy))
                .show(&ctx, |ui| {
                    Frame::NONE
                        .fill(MENU_BG)
                        .stroke(Stroke::new(1.0_f32, MENU_BORDER))
                        .inner_margin(Margin::symmetric(1, 3))
                        .show(ui, |ui| {
                            ui.set_width(sub_width);
                            ui.spacing_mut().item_spacing = Vec2::ZERO;
                            let mut sub_ui = ContextMenuUi {
                                ui,
                                clicked_any: false,
                                menu_width: sub_width,
                                menu_id: sub_id,
                                sub_rect: None,
                                hovered_other_item: false,
                            };
                            add_sub(&mut sub_ui);
                            sub_clicked = sub_ui.clicked_any;
                        });
                });
            let srect = sub_area.response.rect;
            ctx.data_mut(|d| d.insert_temp(sub_id.with("h"), srect.height()));
            self.sub_rect = Some(srect);
            let ptr_in_sub = ctx
                .pointer_hover_pos()
                .is_some_and(|p| srect.expand(4.0).contains(p));
            if sub_clicked {
                self.clicked_any = true;
                self.ui
                    .ctx()
                    .data_mut(|d| d.insert_temp::<Option<String>>(active_sub_id, None));
            } else if (self.hovered_other_item || prev_hovered_other) && !ptr_in_sub && !resp.hovered() {
                self.ui
                    .ctx()
                    .data_mut(|d| d.insert_temp::<Option<String>>(active_sub_id, None));
            }
        }
    }

    pub fn separator(&mut self) {
        let w = self.ui.available_width().max(self.menu_width - 2.0);
        let (r, _) = self.ui.allocate_exact_size(vec2(w, 6.0), Sense::hover());
        self.ui.painter().line_segment(
            [pos2(r.left() + 4.0, r.center().y), pos2(r.right() - 4.0, r.center().y)],
            Stroke::new(1.0_f32, LINE_2),
        );
    }

    pub fn header_label(&mut self, text: &str) {
        let w = self.ui.available_width().max(self.menu_width - 2.0);
        let (r, _) = self.ui.allocate_exact_size(vec2(w, 20.0), Sense::hover());
        self.ui.painter().text(
            pos2(r.left() + 10.0, r.center().y),
            Align2::LEFT_CENTER,
            text,
            FontId::monospace(FS_XS),
            TX_3,
        );
    }
}

/// Rysuje wąskie menu kontekstowe PPM w punkcie `open_pos`. Zamyka się po kliknięciu pozycji,
/// kliknięciu poza menu lub klawiszu `Esc`.
pub fn show_context_menu(
    ctx: &egui::Context,
    id_salt: impl Hash,
    open_pos: &mut Option<Pos2>,
    add_items: impl FnOnce(&mut ContextMenuUi),
) {
    show_context_menu_with_width(ctx, id_salt, open_pos, MENU_W, add_items);
}

pub fn show_context_menu_with_width(
    ctx: &egui::Context,
    id_salt: impl Hash,
    open_pos: &mut Option<Pos2>,
    width: f32,
    add_items: impl FnOnce(&mut ContextMenuUi),
) {
    let Some(pos) = *open_pos else {
        return;
    };
    let closed = show_popup_menu_at_width(
        ctx,
        Id::new(id_salt),
        pos,
        Rect::from_min_size(pos, Vec2::ZERO),
        false,
        width,
        add_items,
    );
    if closed {
        *open_pos = None;
    }
}

fn show_popup_menu_at(
    ctx: &egui::Context,
    id: Id,
    anchor_pos: Pos2,
    ignore_click_rect: Rect,
    open_upwards: bool,
    add_items: impl FnOnce(&mut ContextMenuUi),
) -> bool {
    show_popup_menu_at_width(
        ctx,
        id,
        anchor_pos,
        ignore_click_rect,
        open_upwards,
        MENU_W,
        add_items,
    )
}

pub fn show_popup_menu_at_width(
    ctx: &egui::Context,
    id: Id,
    anchor_pos: Pos2,
    ignore_click_rect: Rect,
    open_upwards: bool,
    width: f32,
    add_items: impl FnOnce(&mut ContextMenuUi),
) -> bool {
    if ctx.input(|i| i.key_pressed(Key::Escape)) {
        ctx.data_mut(|d| d.insert_temp::<Option<String>>(id.with("active_sub"), None));
        return true;
    }

    let screen = ctx.screen_rect();
    let prev_h = ctx
        .data_mut(|d| d.get_temp::<f32>(id.with("last_h")))
        .unwrap_or(140.0);

    let x = anchor_pos
        .x
        .clamp(screen.left() + 4.0, (screen.right() - width - 6.0).max(4.0));
    let y = if open_upwards {
        (anchor_pos.y - prev_h).max(screen.top() + 4.0)
    } else {
        anchor_pos
            .y
            .clamp(screen.top() + 4.0, (screen.bottom() - prev_h - 6.0).max(4.0))
    };

    let mut item_clicked = false;
    let mut sub_rect: Option<Rect> = None;
    let mut hovered_other = false;
    let area_resp = egui::Area::new(id)
        .order(Order::Tooltip)
        .fixed_pos(pos2(x, y))
        .show(ctx, |ui| {
            Frame::NONE
                .fill(MENU_BG)
                .stroke(Stroke::new(1.0_f32, MENU_BORDER))
                .inner_margin(Margin::symmetric(1, 3))
                .show(ui, |ui| {
                    ui.set_width(width);
                    ui.spacing_mut().item_spacing = Vec2::ZERO;
                    let mut menu_ui = ContextMenuUi {
                        ui,
                        clicked_any: false,
                        menu_width: width,
                        menu_id: id,
                        sub_rect: None,
                        hovered_other_item: false,
                    };
                    add_items(&mut menu_ui);
                    item_clicked = menu_ui.clicked_any;
                    sub_rect = menu_ui.sub_rect;
                    hovered_other = menu_ui.hovered_other_item;
                });
        });

    let menu_rect = area_resp.response.rect;
    if hovered_other && sub_rect.is_some() {
        ctx.request_repaint();
    }
    ctx.data_mut(|d| {
        d.insert_temp(id.with("last_h"), menu_rect.height());
        d.insert_temp(id.with("prev_hov_other"), hovered_other);
    });

    if item_clicked {
        ctx.data_mut(|d| d.insert_temp::<Option<String>>(id.with("active_sub"), None));
        return true;
    }

    let any_click = ctx.input(|i| i.pointer.any_pressed());
    if any_click {
        if let Some(ptr) = ctx.input(|i| i.pointer.interact_pos()) {
            let in_sub = sub_rect.is_some_and(|sr| sr.contains(ptr));
            if !menu_rect.contains(ptr) && !in_sub && !ignore_click_rect.contains(ptr) {
                ctx.data_mut(|d| d.insert_temp::<Option<String>>(id.with("active_sub"), None));
                return true;
            }
        }
    }
    false
}

/// Rysuje zakotwiczony popover (np. dla formatu Płyty lub `+ Prostokąt`).
pub fn show_popover(
    ctx: &egui::Context,
    id_salt: impl Hash,
    open: &mut bool,
    anchor_rect: Rect,
    width: f32,
    open_upwards: bool,
    add_contents: impl FnOnce(&mut Ui),
) {
    if !*open {
        return;
    }
    if ctx.input(|i| i.key_pressed(Key::Escape)) {
        *open = false;
        return;
    }

    let id = Id::new(id_salt);
    let screen = ctx.screen_rect();
    let prev_h = ctx
        .data_mut(|d| d.get_temp::<f32>(id.with("pop_h")))
        .unwrap_or(180.0);

    let x = anchor_rect
        .left()
        .clamp(screen.left() + 6.0, (screen.right() - width - 6.0).max(6.0));
    let y = if open_upwards {
        (anchor_rect.top() - prev_h - 4.0).max(screen.top() + 6.0)
    } else {
        (anchor_rect.bottom() + 4.0).min((screen.bottom() - prev_h - 6.0).max(6.0))
    };

    let area_resp = egui::Area::new(id)
        .order(Order::Foreground)
        .fixed_pos(pos2(x, y))
        .show(ctx, |ui| {
            Frame::NONE
                .fill(DLG_BG)
                .stroke(Stroke::new(1.0_f32, DLG_BORDER))
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    ui.set_width(width);
                    add_contents(ui);
                });
        });

    let pop_rect = area_resp.response.rect;
    ctx.data_mut(|d| d.insert_temp(id.with("pop_h"), pop_rect.height()));

    if ctx.input(|i| i.pointer.any_pressed()) {
        if let Some(ptr) = ctx.input(|i| i.pointer.interact_pos()) {
            if !pop_rect.contains(ptr) && !anchor_rect.contains(ptr) {
                *open = false;
            }
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Ramka modalna `.dlg` z `nanxing-makieta.html`
// ─────────────────────────────────────────────────────────────────────────────

/// Rysuje okno modalne w stylu `.dlg` z `nanxing-makieta.html`:
/// przyciemnione tło, belka `.dh` z przyciskiem `.dx` (wektorowy `Icon::Close`), ciało `.db` i stopka `.df`.
/// Zwraca `true`, jeśli okno zostało zamknięte (`✕`, `Esc` lub klik w tło).
pub fn show_modal_dlg(
    ctx: &egui::Context,
    id_salt: impl Hash,
    title: &str,
    width: f32,
    body_fn: impl FnOnce(&mut Ui),
    footer_fn: impl FnOnce(&mut Ui),
) -> bool {
    if ctx.input(|i| i.key_pressed(Key::Escape)) {
        return true;
    }

    let base_id = Id::new(id_salt);
    let screen = ctx.screen_rect();
    let mut backdrop_click_pos: Option<Pos2> = None;

    egui::Area::new(base_id.with("backdrop"))
        .order(Order::Foreground)
        .fixed_pos(screen.min)
        .show(ctx, |ui| {
            let (r, resp) = ui.allocate_exact_size(screen.size(), Sense::click());
            ui.painter()
                .rect_filled(r, 0.0_f32, Color32::from_rgba_unmultiplied(0, 0, 0, 155));
            if resp.clicked() {
                backdrop_click_pos = resp.interact_pointer_pos();
            }
        });

    let dlg_w = width.min(screen.width() * 0.92);
    let mut close_clicked = false;

    let area_resp = egui::Area::new(base_id.with("window"))
        .order(Order::Tooltip)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .show(ctx, |ui| {
            Frame::NONE
                .fill(DLG_BG)
                .stroke(Stroke::new(1.0_f32, DLG_BORDER))
                .corner_radius(CornerRadius::ZERO)
                .show(ui, |ui| {
                    ui.set_width(dlg_w);
                    ui.spacing_mut().item_spacing = Vec2::ZERO;

                    // ── Nagłówek .dh (32 px) ──
                    let (hdr_r, _) = ui.allocate_exact_size(vec2(dlg_w, H_DLG_HDR), Sense::hover());
                    ui.painter().rect_filled(hdr_r, 0.0_f32, DLG_HDR_BG);
                    ui.painter().line_segment(
                        [hdr_r.left_bottom(), hdr_r.right_bottom()],
                        Stroke::new(1.0_f32, LINE),
                    );
                    ui.painter().text(
                        pos2(hdr_r.left() + 14.0, hdr_r.center().y),
                        Align2::LEFT_CENTER,
                        title,
                        FontId::proportional(FS_LG),
                        TX,
                    );

                    // Przycisk .dx (wektorowy Close)
                    let close_r = Rect::from_min_size(
                        pos2(hdr_r.right() - 32.0, hdr_r.top() + 3.0),
                        vec2(28.0, 26.0),
                    );
                    let close_resp = ui.interact(close_r, base_id.with("dx"), Sense::click());
                    if close_resp.hovered() {
                        ui.painter().rect_filled(close_r, 0.0_f32, DLG_CLOSE_HOV);
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    let x_col = if close_resp.hovered() {
                        Color32::WHITE
                    } else {
                        TX_2
                    };
                    draw_icon(
                        ui.painter(),
                        Icon::Close,
                        Rect::from_center_size(close_r.center(), vec2(11.0, 11.0)),
                        x_col,
                    );
                    if close_resp.clicked() {
                        close_clicked = true;
                    }

                    // ── Ciało .db ──
                    Frame::NONE.inner_margin(Margin::same(14)).show(ui, |ui| {
                        ui.set_width(dlg_w - 28.0);
                        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                        body_fn(ui);
                    });

                    // ── Stopka .df ──
                    Frame::NONE
                        .fill(DLG_FOOT_BG)
                        .inner_margin(Margin::symmetric(14, 10))
                        .show(ui, |ui| {
                            ui.set_width(dlg_w - 28.0);
                            ui.painter().line_segment(
                                [
                                    pos2(ui.max_rect().left() - 14.0, ui.max_rect().top() - 10.0),
                                    pos2(ui.max_rect().right() + 14.0, ui.max_rect().top() - 10.0),
                                ],
                                Stroke::new(1.0_f32, LINE),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                footer_fn(ui);
                            });
                        });
                });
        });

    if let Some(click_pt) = backdrop_click_pos {
        if !area_resp.response.rect.contains(click_pt) {
            return true;
        }
    }

    close_clicked
}

// ─────────────────────────────────────────────────────────────────────────────
// Nakładka pustego tła (bez ekranów powitalnych — czysty komunikat + Drag&Drop)
// ─────────────────────────────────────────────────────────────────────────────

/// Rysuje nienachalną informację w pustym obszarze (bez okien powitalnych i dużych przycisków)
/// oraz podświetla obwódkę podczas przeciągania plików nad okno.
pub fn draw_subtle_empty_hint(ui: &mut Ui, rect: Rect, primary_line: &str, dnd_line: &str) {
    let hovering_files = ui.ctx().input(|i| !i.raw.hovered_files.is_empty());
    let p = ui.painter();

    if hovering_files {
        let inner = rect.shrink(8.0);
        p.rect_filled(inner, 0.0_f32, with_alpha(BG_PRI, 0.25));
        p.rect_stroke(inner, 0.0_f32, Stroke::new(1.5_f32, ACC_2), StrokeKind::Inside);
        let ir = Rect::from_center_size(pos2(rect.center().x, rect.center().y - 18.0), vec2(22.0, 22.0));
        draw_icon(p, Icon::Export, ir, ACC_2);
        p.text(
            pos2(rect.center().x, rect.center().y + 10.0),
            Align2::CENTER_CENTER,
            "Upuść pliki lub folder tutaj, aby wczytać",
            FontId::proportional(FS_LG),
            PRI_TX,
        );
        return;
    }

    p.text(
        pos2(rect.center().x, rect.center().y - 9.0),
        Align2::CENTER_CENTER,
        primary_line,
        FontId::proportional(FS_MD),
        TX_3,
    );
    p.text(
        pos2(rect.center().x, rect.center().y + 11.0),
        Align2::CENTER_CENTER,
        dnd_line,
        FontId::monospace(FS_SM),
        with_alpha(TX_3, 0.78),
    );
}
