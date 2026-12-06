//! Tokeny wizualne i konfiguracja motywu przemysłowego (CAD / Windows flat UI).
//!
//! # Wskazówki dla agentów AI:
//! - Nigdy nie wpisuj surowych `Color32::from_rgb(...)` ani przypadkowych rozmiarów czcionek w widokach.
//! - Korzystaj ze stałych z tego pliku (`FS_*`, `H_*`, `SP_*`, kolory tła i stanów) oraz komponentów z `crate::ui_kit`.
//! - Wszystkie narożniki pozostają ostre (`CornerRadius::ZERO`), a obramowania mają grubość `1.0 px`.
//! - Nie używaj znaków emoji jako ikon — używaj `crate::ui_kit::{Icon, draw_icon}`.

#![allow(dead_code)]

use egui::{Color32, CornerRadius, FontId, Margin, Stroke, Visuals};
use nanxing_core::model::Operation;

// ── Skala typografii (px) ──
pub const FS_XS: f32 = 9.5;
pub const FS_SM: f32 = 10.5;
pub const FS_MD: f32 = 11.5;
pub const FS_LG: f32 = 12.5;

// ── Stałe wysokości kontrolek i pasów (px) ──
pub const H_ROW: f32 = 24.0;
pub const H_LIST_BAR: f32 = 26.0;
pub const H_DLG_BTN: f32 = 28.0;
pub const H_PANEL_HDR: f32 = 30.0;
pub const H_DLG_HDR: f32 = 32.0;
pub const H_BAR_CTRL: f32 = 34.0;
pub const H_TOP_BAR: f32 = 44.0;
pub const H_NEST_BAR: f32 = 56.0;

// ── Skala odstępów (px) ──
pub const SP_XS: f32 = 4.0;
pub const SP_SM: f32 = 8.0;
pub const SP_MD: f32 = 12.0;

// ── Paleta z makiety nanxing-makieta.html (ostre, płaskie CAD/Windows UI) ──
pub const BG_0: Color32 = Color32::from_rgb(14, 14, 14); // #0e0e0e
pub const BG_1: Color32 = Color32::from_rgb(18, 18, 18); // #121212
pub const BG_2: Color32 = Color32::from_rgb(22, 22, 22); // #161616
pub const BG_3: Color32 = Color32::from_rgb(27, 27, 27); // #1b1b1b
pub const BG_CANVAS: Color32 = Color32::from_rgb(12, 12, 12); // #0c0c0c
pub const BG_STATUS: Color32 = Color32::from_rgb(13, 17, 20); // #0d1114
pub const BG_SEL: Color32 = Color32::from_rgb(17, 33, 41); // #112129
pub const BG_PRI: Color32 = Color32::from_rgb(12, 58, 73); // #0c3a49
pub const BG_PRI_HOV: Color32 = Color32::from_rgb(15, 75, 95); // #0f4b5f
pub const BG_SEC: Color32 = Color32::from_rgb(26, 26, 26); // #1a1a1a
pub const BG_SEC_HOV: Color32 = Color32::from_rgb(34, 36, 38); // #222426

pub const LINE: Color32 = Color32::from_rgb(37, 37, 37); // #252525
pub const LINE_2: Color32 = Color32::from_rgb(48, 48, 48); // #303030

pub const TX: Color32 = Color32::from_rgb(205, 209, 212); // #cdd1d4
pub const TX_2: Color32 = Color32::from_rgb(138, 144, 150); // #8a9096
pub const TX_3: Color32 = Color32::from_rgb(91, 97, 103); // #5b6167

pub const ACC: Color32 = Color32::from_rgb(14, 138, 176); // #0e8ab0
pub const ACC_2: Color32 = Color32::from_rgb(20, 168, 212); // #14a8d4
pub const PRI_TX: Color32 = Color32::from_rgb(196, 236, 248); // #c4ecf8
pub const PRI_BORDER: Color32 = Color32::from_rgb(14, 109, 139); // #0e6d8b

// ── Kolory stanów semantycznych (tło / hover / obwódka / tekst) ──
pub const WARN: Color32 = Color32::from_rgb(214, 162, 74); // #d6a24a
pub const WARN_BG: Color32 = Color32::from_rgb(28, 24, 16); // #1c1810
pub const WARN_HOV: Color32 = Color32::from_rgb(40, 33, 20);
pub const WARN_BORDER: Color32 = Color32::from_rgb(107, 84, 38); // #6b5426

pub const OK: Color32 = Color32::from_rgb(95, 174, 109); // #5fae6d
pub const OK_BG: Color32 = Color32::from_rgb(16, 38, 24);
pub const OK_HOV: Color32 = Color32::from_rgb(22, 52, 32);
pub const OK_BORDER: Color32 = Color32::from_rgb(56, 118, 70);
pub const OK_TX: Color32 = Color32::from_rgb(196, 232, 203); // #c4e8cb

pub const BAD: Color32 = Color32::from_rgb(196, 88, 79); // #c4584f
pub const BAD_BG: Color32 = Color32::from_rgb(43, 22, 20);
pub const BAD_HOV: Color32 = Color32::from_rgb(62, 28, 25);
pub const BAD_BORDER: Color32 = Color32::from_rgb(122, 52, 46);
pub const BAD_TX: Color32 = Color32::from_rgb(242, 198, 194);
/// Cienki pasek postępu w panelu obliczeń nestingu (#f0877d z makiety Panel postępu).
pub const PROG_BAR: Color32 = Color32::from_rgb(240, 135, 125);

// ── Fioletowy stan Eksportu (aktywny plik CSV w projekcie) ──
pub const VIO_BG: Color32 = Color32::from_rgb(42, 26, 74); // #2a1a4a
pub const VIO_HOV: Color32 = Color32::from_rgb(53, 32, 92); // #35205c
pub const VIO_BORDER: Color32 = Color32::from_rgb(139, 108, 240); // #8b6cf0
pub const VIO_TX: Color32 = Color32::from_rgb(234, 223, 255); // #eadfff
pub const VIO_DOT: Color32 = Color32::from_rgb(167, 139, 250); // #a78bfa

// ── Tokeny okien dialogowych (.dlg z nanxing-makieta.html) ──
pub const DLG_BG: Color32 = Color32::from_rgb(20, 20, 20); // #141414
pub const DLG_BORDER: Color32 = Color32::from_rgb(51, 51, 51); // #333333
pub const DLG_HDR_BG: Color32 = Color32::from_rgb(25, 25, 25); // #191919
pub const DLG_FOOT_BG: Color32 = Color32::from_rgb(22, 22, 22); // #161616
pub const DLG_CLOSE_HOV: Color32 = Color32::from_rgb(163, 50, 43); // #a3322b

// ── Tokeny wąskiego menu kontekstowego PPM i toastów ──
pub const MENU_BG: Color32 = Color32::from_rgb(21, 21, 21); // #151515
pub const MENU_BORDER: Color32 = Color32::from_rgb(44, 44, 44); // #2c2c2c
pub const MENU_HOV: Color32 = BG_PRI; // #0c3a49
pub const MENU_W: f32 = 192.0;

pub const TOAST_BG: Color32 = Color32::from_rgb(18, 36, 43); // #12242b
pub const TOAST_BORDER: Color32 = Color32::from_rgb(29, 85, 104); // #1d5568
pub const TOAST_TX: Color32 = Color32::from_rgb(205, 234, 243); // #cdeaf3

// Kolory operacji (KC z makiety + rozróżnienie przelotu, Cabineo i frezowania)
pub const COL_VDRILL: Color32 = Color32::from_rgb(79, 159, 208); // #4f9fd0 (wiercenie pionowe góra / dół)
pub const COL_VDRILL_THRU: Color32 = Color32::from_rgb(62, 207, 142); // #3ecf8e (wiercenie przelotowe góra+dół)
pub const COL_SDRILL: Color32 = Color32::from_rgb(214, 176, 74); // #d6b04a (wiercenie boczne)
pub const COL_LAMELLO: Color32 = Color32::from_rgb(148, 134, 214); // #9486d6 (Lamello P14 w krawędzi)
pub const COL_LAMELLO_FACE: Color32 = Color32::from_rgb(168, 146, 228); // #a892e4 (Lamello P14 w powierzchni)
pub const COL_LAMELLO_KEY: Color32 = Color32::from_rgb(236, 210, 247); // #ecd2f7 (otwór pod klucz Clamex)
pub const COL_CABINEO: Color32 = Color32::from_rgb(232, 142, 74); // #e88e4a (Lamello Cabineo + kołnierz)
pub const COL_GROOVE: Color32 = Color32::from_rgb(212, 104, 95); // #d4685f (Nuta / Wręg)
pub const COL_MILL: Color32 = Color32::from_rgb(224, 198, 78); // #e0c64e (Frezowanie / Gniazdo / Przelot)
pub const COL_EDGE: Color32 = Color32::from_rgb(207, 212, 216); // #cfd4d8 (Obrzeże CSV)

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LayerKind {
    VDrill,
    SDrill,
    Lamello,
    Cabineo,
    Groove,
    Mill,
    Edge,
}

impl LayerKind {
    pub const ALL: [LayerKind; 7] = [
        LayerKind::VDrill,
        LayerKind::SDrill,
        LayerKind::Lamello,
        LayerKind::Cabineo,
        LayerKind::Groove,
        LayerKind::Mill,
        LayerKind::Edge,
    ];

    pub fn color(self) -> Color32 {
        match self {
            Self::VDrill => COL_VDRILL,
            Self::SDrill => COL_SDRILL,
            Self::Lamello => COL_LAMELLO,
            Self::Cabineo => COL_CABINEO,
            Self::Groove => COL_GROOVE,
            Self::Mill => COL_MILL,
            Self::Edge => COL_EDGE,
        }
    }

    pub fn full_name(self) -> &'static str {
        match self {
            Self::VDrill => "Wiercenie pionowe",
            Self::SDrill => "Wiercenie boczne",
            Self::Lamello => "Lamello P14",
            Self::Cabineo => "Lamello Cabineo",
            Self::Groove => "Nuta / Wręg",
            Self::Mill => "Frezowanie / Gniazdo",
            Self::Edge => "Obrzeże CSV",
        }
    }

    pub fn short_name(self) -> &'static str {
        match self {
            Self::VDrill => "WIERC. PION.",
            Self::SDrill => "WIERC. BOK.",
            Self::Lamello => "LAMELLO P14",
            Self::Cabineo => "CABINEO",
            Self::Groove => "NUTA / WRĘG",
            Self::Mill => "FREZOWANIE",
            Self::Edge => "OBRZEŻE",
        }
    }

    pub fn of_op(op: &Operation) -> Self {
        match op {
            Operation::VerticalDrill { .. } => Self::VDrill,
            Operation::HorizontalDrill { .. } => Self::SDrill,
            Operation::LamelloP14 { .. } => Self::Lamello,
            Operation::LamelloCabineo { .. } => Self::Cabineo,
            Operation::Groove { .. } => Self::Groove,
            Operation::MillPocket { .. } | Operation::ContourCut { .. } => Self::Mill,
        }
    }
}

pub fn face_short_label(face: u8) -> &'static str {
    match face {
        1 => "F1 DÓŁ",
        2 => "F2 GÓRA",
        3 => "F3 LEWO",
        4 => "F4 PRAWO",
        5 => "F5 GÓRA Z+",
        6 => "F6 DÓŁ Z-",
        _ => "F?",
    }
}

pub fn edge_face_label(face: u8) -> &'static str {
    match face {
        1 => "F1 Dół",
        2 => "F2 Góra",
        3 => "F3 Lewo",
        4 => "F4 Prawo",
        _ => "F?",
    }
}

pub fn configure_industrial_theme(ctx: &egui::Context) {
    let mut visuals = Visuals::dark();
    visuals.panel_fill = BG_1;
    visuals.window_fill = BG_1;
    visuals.extreme_bg_color = BG_0;
    visuals.faint_bg_color = BG_2;
    visuals.override_text_color = Some(TX);
    visuals.selection.bg_fill = BG_PRI;
    visuals.selection.stroke = Stroke::new(1.0_f32, ACC_2);
    visuals.window_corner_radius = CornerRadius::ZERO;
    visuals.menu_corner_radius = CornerRadius::ZERO;
    visuals.window_stroke = Stroke::new(1.0_f32, LINE_2);

    visuals.widgets.noninteractive.bg_fill = BG_1;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, LINE);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TX);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::ZERO;

    visuals.widgets.inactive.bg_fill = Color32::from_rgb(20, 20, 20);
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, LINE_2);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TX);
    visuals.widgets.inactive.corner_radius = CornerRadius::ZERO;

    visuals.widgets.hovered.bg_fill = Color32::from_rgb(31, 31, 31);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, ACC);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, TX);
    visuals.widgets.hovered.corner_radius = CornerRadius::ZERO;

    visuals.widgets.active.bg_fill = BG_PRI;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, ACC_2);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, PRI_TX);
    visuals.widgets.active.corner_radius = CornerRadius::ZERO;

    ctx.set_visuals(visuals);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = egui::vec2(6.0_f32, 4.0_f32);
    style.spacing.button_padding = egui::vec2(9.0_f32, 4.0_f32);
    style.spacing.window_margin = Margin::same(0);
    style.text_styles.insert(
        egui::TextStyle::Body,
        FontId::new(12.0_f32, egui::FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Button,
        FontId::new(11.5_f32, egui::FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Monospace,
        FontId::new(11.0_f32, egui::FontFamily::Monospace),
    );
    style.text_styles.insert(
        egui::TextStyle::Small,
        FontId::new(10.0_f32, egui::FontFamily::Monospace),
    );
    ctx.set_style(style);
}
