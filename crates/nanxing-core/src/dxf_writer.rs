use crate::model::{GrainDirection, Operation, PanelProgram, Point2, tessellate_loop};

/// Tryb konturu zewnętrznego na warstwie rozkroju w pliku DXF (odpowiednik `TrybKonturuRozkroju` z makra bSolid).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DxfContourMode {
    /// Zawsze prostokąt gabarytowy `[0..Length] × [0..Width]` na warstwie `ROZKROJ`;
    /// jeśli rzeczywisty obrys ze STEPa ma wycięcia / ścięte rogi / łuki, trafia na `FREZOWANIE`.
    RectFormat,
    /// Rzeczywisty obrys zewnętrzny wyznaczony z bryły STEP bezpośrednio na warstwie `ROZKROJ`.
    StepOutline,
}

impl DxfContourMode {
    pub fn as_ini_str(self) -> &'static str {
        match self {
            Self::RectFormat => "rect",
            Self::StepOutline => "step",
        }
    }

    pub fn from_ini_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "step" | "2" | "outline" => Self::StepOutline,
            _ => Self::RectFormat,
        }
    }
}

/// Konfiguracja generatora 2D DXF pod bSolid / frezowanie oraz druk naklejek orientacyjnych.
#[derive(Debug, Clone, PartialEq)]
pub struct DxfExportOptions {
    pub contour_mode: DxfContourMode,
    /// Ukrywa strzałkę usłojenia nawet wtedy, gdy formatka ma ustawione `GrainDirection::Length` / `Width`.
    pub hide_grain_arrow: bool,
    /// Rozdziela otwory wiercone (`<= 36 mm`) na `WIERCENIE` oraz większe otwory/wycięcia na `FREZOWANIE`.
    /// Gdy `false`, wszystko poza rozkrojem, bokiem i strzałką trafia na wspólną warstwę `layer_widmo`.
    pub split_drill_and_mill: bool,
    /// Tworzy osobne warstwy z głębokością dla nieprzelotowych operacji (`Wiercenie GW12`, `Frezowanie GF6`, `CABINEO GF10`).
    pub depth_layers: bool,
    pub draw_drills: bool,
    pub draw_side_holes: bool,
    pub draw_milling: bool,
    pub include_bottom_ops: bool,
    /// Próg średnicy wiercenia (domyślnie `36.0 mm` jak w `StepDoDXF_bSolid.bas`).
    pub drill_max_dia_mm: f64,
    /// Skala strzałki dla formatek `>= 300 × 200 mm` (domyślnie `0.40`).
    pub arrow_scale_large: f64,
    /// Skala strzałki dla mniejszych formatek `< 300 × 200 mm` (domyślnie `0.85`).
    pub arrow_scale_small: f64,
    pub layer_gabaryt: String,
    pub layer_rozkroj: String,
    pub layer_wiercenie: String,
    pub layer_frezowanie: String,
    pub layer_nutowanie: String,
    pub layer_wiercenie_bok: String,
    pub layer_lamello_bok: String,
    pub layer_lamello_pow: String,
    pub layer_cabineo: String,
    pub layer_widmo: String,
    pub layer_strzalka: String,
}

impl Default for DxfExportOptions {
    fn default() -> Self {
        Self {
            contour_mode: DxfContourMode::RectFormat,
            hide_grain_arrow: false,
            split_drill_and_mill: true,
            depth_layers: true,
            draw_drills: true,
            draw_side_holes: true,
            draw_milling: true,
            include_bottom_ops: true,
            drill_max_dia_mm: 36.0,
            arrow_scale_large: 0.40,
            arrow_scale_small: 0.85,
            layer_gabaryt: "GABARYT".to_string(),
            layer_rozkroj: "KONTUR".to_string(),
            layer_wiercenie: "WIERCENIE".to_string(),
            layer_frezowanie: "FREZOWANIE".to_string(),
            layer_nutowanie: "NUTOWANIE".to_string(),
            layer_wiercenie_bok: "WIERCENIE_BOK".to_string(),
            layer_lamello_bok: "LAMELLO_BOK".to_string(),
            layer_lamello_pow: "LAMELLO_POW".to_string(),
            layer_cabineo: "CABINEO".to_string(),
            layer_widmo: "INSETS D 1.0".to_string(),
            layer_strzalka: "STRZALKA".to_string(),
        }
    }
}

// Standardowe kolory AutoCAD Color Index (ACI):
pub const ACI_RED: i32 = 1; // acamRED (KONTUR — faktyczny obrys ze STEPa)
pub const ACI_YELLOW: i32 = 2; // acamYELLOW (FREZOWANIE / INSETS D 1.0)
pub const ACI_GREEN: i32 = 3; // acamGREEN (WIERCENIE_BOK)
pub const ACI_CYAN: i32 = 4; // acamCYAN (WIERCENIE)
pub const ACI_NUTOWANIE: i32 = 5; // acamBLUE (NUTOWANIE oraz wręg w kolorze nutowania)
pub const ACI_MAGENTA: i32 = 6; // acamMAGENTA (STRZALKA)
pub const ACI_GABARYT: i32 = 8; // szary CAD (GABARYT — prostokątny bounding box)
pub const ACI_LAMELLO_EDGE: i32 = 30; // pomarańczowy (LAMELLO_BOK — łuki w krawędziach)
pub const ACI_CABINEO: i32 = 40; // złoto-bursztynowy (CABINEO — złączki Lamello Cabineo + kołnierz)
pub const ACI_LAMELLO_FACE: i32 = 211; // jasny fiolet (LAMELLO_POW — gniazda "kości" w powierzchni)

/// Konwertuje numer koloru AutoCAD Color Index (`ACI`) na czytelny kolor RGB do podglądu CAD na czarnym tle.
pub fn aci_to_rgb(aci: i32) -> [u8; 3] {
    match aci {
        1 => [244, 72, 72],     // Red (KONTUR)
        2 => [245, 218, 66],    // Yellow (FREZOWANIE / GF)
        3 => [72, 222, 104],    // Green (WIERCENIE_BOK)
        4 => [66, 218, 236],    // Cyan (WIERCENIE / GW)
        5 => [82, 152, 255],    // Blue (NUTOWANIE / wręg)
        6 => [232, 92, 242],    // Magenta (STRZALKA)
        7 => [226, 230, 234],   // White
        8 => [138, 146, 154],   // Gray (GABARYT — bounding box)
        9 => [190, 196, 202],
        30 => [246, 146, 52],   // Orange (LAMELLO_BOK)
        40 => [248, 184, 56],   // Amber-Gold (CABINEO)
        211 => [216, 138, 248], // Light Violet (LAMELLO_POW)
        other => {
            // Deterministyczny fallback dla dowolnego innego indeksu ACI 1..255
            let h = ((other.unsigned_abs() * 47) % 360) as f32;
            let c = 0.72_f32;
            let x = c * (1.0 - (((h / 60.0) % 2.0) - 1.0).abs());
            let m = 0.22_f32;
            let (r, g, b) = if h < 60.0 {
                (c, x, 0.0)
            } else if h < 120.0 {
                (x, c, 0.0)
            } else if h < 180.0 {
                (0.0, c, x)
            } else if h < 240.0 {
                (0.0, x, c)
            } else if h < 300.0 {
                (x, 0.0, c)
            } else {
                (c, 0.0, x)
            };
            [
                ((r + m) * 255.0).round() as u8,
                ((g + m) * 255.0).round() as u8,
                ((b + m) * 255.0).round() as u8,
            ]
        }
    }
}

/// Zwraca skróconą nazwę warstwy DXF do kompaktowej legendy podglądu (bez utraty sufiksów głębokości `GW` / `GF`).
pub fn short_dxf_layer_legend_name(name: &str) -> String {
    let trimmed = name.trim();
    let up = trimmed.to_ascii_uppercase();
    if up == "GABARYT" {
        return "Gabaryt".to_string();
    }
    if up == "KONTUR" || up == "ROZKROJ" {
        return "Kontur".to_string();
    }
    if up == "WIERCENIE" {
        return "Wierc.".to_string();
    }
    if up == "WIERCENIE_BOK" {
        return "Wierc. bok".to_string();
    }
    if up == "FREZOWANIE" {
        return "Frez.".to_string();
    }
    if up == "NUTOWANIE" {
        return "Nut.".to_string();
    }
    if up == "LAMELLO_BOK" {
        return "Lam. bok".to_string();
    }
    if up == "LAMELLO_POW" {
        return "Lam. pow.".to_string();
    }
    if up == "CABINEO" {
        return "Cabineo".to_string();
    }
    if up == "STRZALKA" {
        return "Strzałka".to_string();
    }
    if let Some((first, rest)) = trimmed.split_once(' ') {
        let f_up = first.to_ascii_uppercase();
        let short_first = match f_up.as_str() {
            "WIERCENIE" => "Wierc.",
            "FREZOWANIE" => "Frez.",
            "NUTOWANIE" => "Nut.",
            "CABINEO" => "Cab.",
            "LAMELLO_POW" => "Lam. pow.",
            "LAMELLO_BOK" => "Lam. bok",
            _ => first,
        };
        return format!("{short_first} {rest}");
    }
    trimmed.to_string()
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DxfVertex {
    pub x: f64,
    pub y: f64,
    pub bulge: f64,
}

impl DxfVertex {
    pub fn plain(x: f64, y: f64) -> Self {
        Self { x, y, bulge: 0.0 }
    }

    pub fn with_bulge(x: f64, y: f64, bulge: f64) -> Self {
        Self { x, y, bulge }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum DxfEntity {
    ClosedPolyline {
        layer: String,
        color_aci: Option<i32>,
        linetype: Option<&'static str>,
        vertices: Vec<DxfVertex>,
    },
    OpenPolyline {
        layer: String,
        color_aci: Option<i32>,
        linetype: Option<&'static str>,
        vertices: Vec<DxfVertex>,
    },
    Circle {
        layer: String,
        color_aci: Option<i32>,
        linetype: Option<&'static str>,
        cx: f64,
        cy: f64,
        radius: f64,
    },
}

impl DxfEntity {
    pub fn layer(&self) -> &str {
        match self {
            Self::ClosedPolyline { layer, .. }
            | Self::OpenPolyline { layer, .. }
            | Self::Circle { layer, .. } => layer.as_str(),
        }
    }

    pub fn color_aci(&self) -> Option<i32> {
        match self {
            Self::ClosedPolyline { color_aci, .. }
            | Self::OpenPolyline { color_aci, .. }
            | Self::Circle { color_aci, .. } => *color_aci,
        }
    }

    pub fn is_dashed(&self) -> bool {
        match self {
            Self::ClosedPolyline { linetype, .. }
            | Self::OpenPolyline { linetype, .. }
            | Self::Circle { linetype, .. } => {
                linetype.is_some_and(|lt| lt.eq_ignore_ascii_case("DASHED"))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DxfLayerDef {
    pub name: String,
    pub color_aci: i32,
}

/// Kompletna scena 2D DXF (wspólne źródło prawdy dla zapisu pliku `.dxf` oraz bezpośredniego podglądu DXF w aplikacji).
#[derive(Debug, Clone)]
pub struct DxfScene {
    pub width_x: f64,
    pub height_y: f64,
    pub layers: Vec<DxfLayerDef>,
    pub entities: Vec<DxfEntity>,
}

/// Rozwija zamkniętą polilinię `DxfVertex` (z łukami `bulge`) na gęstą listę punktów 2D `[x, y]` w układzie DXF.
pub fn tessellate_dxf_polyline(vertices: &[DxfVertex], max_step_deg: f64) -> Vec<[f64; 2]> {
    let n = vertices.len();
    if n == 0 {
        return Vec::new();
    }
    let step_rad = max_step_deg.clamp(2.0, 45.0).to_radians();
    let mut out = Vec::with_capacity(n * 2);

    for i in 0..n {
        let a = vertices[i];
        let b_pt = vertices[(i + 1) % n];
        let b = a.bulge;
        if b.abs() <= 1e-6 {
            out.push([a.x, a.y]);
            continue;
        }
        let dx = b_pt.x - a.x;
        let dy = b_pt.y - a.y;
        let chord2 = dx * dx + dy * dy;
        if chord2 < 1e-10 {
            out.push([a.x, a.y]);
            continue;
        }
        let theta = 4.0 * b.atan();
        let mx = 0.5 * (a.x + b_pt.x);
        let my = 0.5 * (a.y + b_pt.y);
        let k = (1.0 - b * b) / (4.0 * b);
        let cx = mx - dy * k;
        let cy = my + dx * k;
        let r = ((a.x - cx).powi(2) + (a.y - cy).powi(2)).sqrt();
        let a0 = (a.y - cy).atan2(a.x - cx);
        let steps = ((theta.abs() / step_rad).ceil() as usize).clamp(2, 48);
        for s in 0..steps {
            let ang = a0 + theta * (s as f64 / steps as f64);
            out.push([cx + r * ang.cos(), cy + r * ang.sin()]);
        }
    }
    out
}

/// Rozwija otwartą polilinię `DxfVertex` (z łukami `bulge`) na gęstą listę punktów 2D `[x, y]` w układzie DXF.
pub fn tessellate_dxf_open_polyline(vertices: &[DxfVertex], max_step_deg: f64) -> Vec<[f64; 2]> {
    let n = vertices.len();
    if n == 0 {
        return Vec::new();
    }
    if n == 1 {
        return vec![[vertices[0].x, vertices[0].y]];
    }
    let step_rad = max_step_deg.clamp(2.0, 45.0).to_radians();
    let mut out = Vec::with_capacity(n * 2);

    for i in 0..(n - 1) {
        let a = vertices[i];
        let b_pt = vertices[i + 1];
        let b = a.bulge;
        if b.abs() <= 1e-6 {
            out.push([a.x, a.y]);
            continue;
        }
        let dx = b_pt.x - a.x;
        let dy = b_pt.y - a.y;
        let chord2 = dx * dx + dy * dy;
        if chord2 < 1e-10 {
            out.push([a.x, a.y]);
            continue;
        }
        let theta = 4.0 * b.atan();
        let mx = 0.5 * (a.x + b_pt.x);
        let my = 0.5 * (a.y + b_pt.y);
        let k = (1.0 - b * b) / (4.0 * b);
        let cx = mx - dy * k;
        let cy = my + dx * k;
        let r = ((a.x - cx).powi(2) + (a.y - cy).powi(2)).sqrt();
        let a0 = (a.y - cy).atan2(a.x - cx);
        let steps = ((theta.abs() / step_rad).ceil() as usize).clamp(2, 48);
        for s in 0..steps {
            let ang = a0 + theta * (s as f64 / steps as f64);
            out.push([cx + r * ang.cos(), cy + r * ang.sin()]);
        }
    }
    let last = vertices[n - 1];
    out.push([last.x, last.y]);
    out
}

/// Obraca (o kąt `angle_rad` wokół `(0,0)`) i przesuwa (o `(tx, ty)`) encję DXF z zachowaniem łuków `bulge` i okręgów.
pub fn transform_dxf_entity(ent: &DxfEntity, angle_rad: f64, tx: f64, ty: f64) -> DxfEntity {
    transform_dxf_entity_ex(ent, false, angle_rad, tx, ty)
}

/// Przekształca encję DXF zgodnie z konwencją `jagua-rs`:
/// opcjonalne odbicie względem osi X (`(x, y) -> (x, -y)` i zmiana znaku `bulge`), następnie obrót o `angle_rad` i przesunięcie `(tx, ty)`.
pub fn transform_dxf_entity_ex(
    ent: &DxfEntity,
    reflected: bool,
    angle_rad: f64,
    tx: f64,
    ty: f64,
) -> DxfEntity {
    let (sin_a, cos_a) = angle_rad.sin_cos();
    let bulge_sign = if reflected { -1.0 } else { 1.0 };
    let map_xy = |x: f64, y: f64| -> (f64, f64) {
        let yr = if reflected { -y } else { y };
        (x * cos_a - yr * sin_a + tx, x * sin_a + yr * cos_a + ty)
    };
    match ent {
        DxfEntity::ClosedPolyline {
            layer,
            color_aci,
            linetype,
            vertices,
        } => DxfEntity::ClosedPolyline {
            layer: layer.clone(),
            color_aci: *color_aci,
            linetype: *linetype,
            vertices: vertices
                .iter()
                .map(|v| {
                    let (nx, ny) = map_xy(v.x, v.y);
                    DxfVertex {
                        x: nx,
                        y: ny,
                        bulge: v.bulge * bulge_sign,
                    }
                })
                .collect(),
        },
        DxfEntity::OpenPolyline {
            layer,
            color_aci,
            linetype,
            vertices,
        } => DxfEntity::OpenPolyline {
            layer: layer.clone(),
            color_aci: *color_aci,
            linetype: *linetype,
            vertices: vertices
                .iter()
                .map(|v| {
                    let (nx, ny) = map_xy(v.x, v.y);
                    DxfVertex {
                        x: nx,
                        y: ny,
                        bulge: v.bulge * bulge_sign,
                    }
                })
                .collect(),
        },
        DxfEntity::Circle {
            layer,
            color_aci,
            linetype,
            cx,
            cy,
            radius,
        } => {
            let (ncx, ncy) = map_xy(*cx, *cy);
            DxfEntity::Circle {
                layer: layer.clone(),
                color_aci: *color_aci,
                linetype: *linetype,
                cx: ncx,
                cy: ncy,
                radius: *radius,
            }
        }
    }
}

/// Serializuje dowolną scenę `DxfScene` (np. cały ułożony arkusz nestingu) do standardu AutoCAD R12 (`AC1009`).
pub fn serialize_dxf_scene(scene: &DxfScene) -> String {
    serialize_r12_dxf(&scene.layers, &scene.entities, scene.width_x, scene.height_y)
}

fn fmt_dxf(v: f64) -> String {
    let clean = if v.abs() < 1e-6 { 0.0 } else { v };
    let s = format!("{:.4}", clean);
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-0" {
        "0.0".to_string()
    } else if !trimmed.contains('.') {
        format!("{trimmed}.0")
    } else {
        trimmed.to_string()
    }
}

/// Formatuje głębokość warstwy `GW` / `GF` identycznie jak `FormatujGlebokoscWarstwy` w VBA (`GW10`, `GW13.5`).
pub fn format_depth_suffix(depth: f64) -> String {
    let g = (depth.abs() * 10.0).round() / 10.0;
    if (g - g.round()).abs() < 0.05 {
        format!("{}", g.round() as i64)
    } else {
        format!("{:.1}", g)
    }
}

/// Konwertuje współrzędne `(x, y)` z układu `PanelProgram` na prawoskrętny układ kartezjański 2D DXF
/// z `(0,0)` w lewym dolnym narożniku (`det = (-1)*(-1) = +1`, zachowuje orientację i znak `bulge`).
#[inline]
fn to_dxf_xy(panel: &PanelProgram, x: f64, y: f64) -> (f64, f64) {
    (panel.length - x, panel.width - y)
}

fn ensure_layer(layers: &mut Vec<DxfLayerDef>, name: &str, color_aci: i32) {
    let clean = name.trim();
    if clean.is_empty() {
        return;
    }
    if !layers
        .iter()
        .any(|l| l.name.eq_ignore_ascii_case(clean))
    {
        layers.push(DxfLayerDef {
            name: clean.to_string(),
            color_aci,
        });
    }
}

/// Buduje kompletną scenę 2D DXF (warstwy + kolory ACI + encje geometryczne) identyczną z eksportowanym plikiem `.dxf`.
pub fn build_dxf_scene(panel: &PanelProgram, opts: &DxfExportOptions) -> DxfScene {
    let l = panel.length.max(0.0);
    let w = panel.width.max(0.0);

    let lyr_gab = non_empty_or(&opts.layer_gabaryt, "GABARYT");
    let lyr_kon = non_empty_or(&opts.layer_rozkroj, "KONTUR");
    let lyr_wierc_base = non_empty_or(&opts.layer_wiercenie, "WIERCENIE");
    let lyr_frez_base = non_empty_or(&opts.layer_frezowanie, "FREZOWANIE");
    let lyr_nut_base = non_empty_or(&opts.layer_nutowanie, "NUTOWANIE");
    let lyr_side = non_empty_or(&opts.layer_wiercenie_bok, "WIERCENIE_BOK");
    let lyr_lam_bok = non_empty_or(&opts.layer_lamello_bok, "LAMELLO_BOK");
    let lyr_lam_pow = non_empty_or(&opts.layer_lamello_pow, "LAMELLO_POW");
    let lyr_cabineo = non_empty_or(&opts.layer_cabineo, "CABINEO");
    let lyr_widmo = non_empty_or(&opts.layer_widmo, "INSETS D 1.0");
    let lyr_arrow = non_empty_or(&opts.layer_strzalka, "STRZALKA");

    let mut layers: Vec<DxfLayerDef> = Vec::new();
    let mut entities: Vec<DxfEntity> = Vec::new();

    // 1. Dwie osobne warstwy konturu zewnętrznego:
    //    - prostokątny bounding box `[0..L] × [0..W]` (warstwa GABARYT, kolor szary ACI 8)
    //    - faktyczny kontur ze wszystkimi wycięciami/łukami ze STEPa (warstwa KONTUR, kolor czerwony ACI 1)
    ensure_layer(&mut layers, &lyr_gab, ACI_GABARYT);
    ensure_layer(&mut layers, &lyr_kon, ACI_RED);

    let pure_rect = is_pure_bounding_rect(&panel.outline, l, w);
    let outline_dxf_pts: Vec<Point2> = panel
        .outline
        .iter()
        .map(|pt| {
            let (dx, dy) = to_dxf_xy(panel, pt.x, pt.y);
            Point2 {
                x: dx,
                y: dy,
                radius2: pt.radius2,
                bulge: pt.bulge,
                banded: pt.banded,
            }
        })
        .collect();

    let rect_verts = vec![
        DxfVertex::plain(0.0, 0.0),
        DxfVertex::plain(l, 0.0),
        DxfVertex::plain(l, w),
        DxfVertex::plain(0.0, w),
    ];

    // Warstwa 1: Prostokątny bounding box
    entities.push(DxfEntity::ClosedPolyline {
        layer: lyr_gab,
        color_aci: None,
        linetype: None,
        vertices: rect_verts.clone(),
    });

    // Warstwa 2: Faktyczny kontur zewnętrzny z bryły STEP (ze wszystkimi łukami, narożnikami i wycięciami obwodu)
    let contour_segments_dxf: Vec<((f64, f64), (f64, f64))>;
    if !pure_rect && outline_dxf_pts.len() >= 3 {
        let verts = build_contour_vertices_dxf(&outline_dxf_pts);
        contour_segments_dxf = segments_from_loop_pts(&outline_dxf_pts);
        entities.push(DxfEntity::ClosedPolyline {
            layer: lyr_kon,
            color_aci: None,
            linetype: None,
            vertices: if verts.len() >= 2 { verts } else { rect_verts },
        });
    } else {
        contour_segments_dxf = vec![
            ((0.0, 0.0), (l, 0.0)),
            ((l, 0.0), (l, w)),
            ((l, w), (0.0, w)),
            ((0.0, w), (0.0, 0.0)),
        ];
        entities.push(DxfEntity::ClosedPolyline {
            layer: lyr_kon,
            color_aci: None,
            linetype: None,
            vertices: rect_verts,
        });
    }

    // 2. Operacje technologiczne z `PanelProgram`
    for op in &panel.operations {
        match op {
            Operation::VerticalDrill {
                face,
                x,
                y,
                diameter,
                depth,
                is_through,
            } => {
                if *face == 6 && !opts.include_bottom_ops {
                    continue;
                }
                if *diameter <= 0.1 {
                    continue;
                }
                let is_drill = *diameter <= (opts.drill_max_dia_mm + 0.05);
                if is_drill && !opts.draw_drills {
                    continue;
                }
                if !is_drill && !opts.draw_milling {
                    continue;
                }

                let (layer_name, aci) = if !opts.split_drill_and_mill {
                    (lyr_widmo.clone(), ACI_YELLOW)
                } else if is_drill {
                    if *is_through || !opts.depth_layers || *depth <= 0.05 {
                        (lyr_wierc_base.clone(), ACI_CYAN)
                    } else {
                        (
                            format!("Wiercenie GW{}", format_depth_suffix(*depth)),
                            ACI_CYAN,
                        )
                    }
                } else if *is_through || !opts.depth_layers || *depth <= 0.05 {
                    (lyr_frez_base.clone(), ACI_YELLOW)
                } else {
                    (
                        format!("Frezowanie GF{}", format_depth_suffix(*depth)),
                        ACI_YELLOW,
                    )
                };

                ensure_layer(&mut layers, &layer_name, aci);
                let (cx, cy) = to_dxf_xy(panel, *x, *y);
                let lt = if *face == 6 && !*is_through {
                    Some("DASHED")
                } else {
                    None
                };
                entities.push(DxfEntity::Circle {
                    layer: layer_name,
                    color_aci: None,
                    linetype: lt,
                    cx,
                    cy,
                    radius: *diameter * 0.5,
                });
            }

            Operation::HorizontalDrill {
                face,
                x,
                y,
                diameter,
                depth,
                ..
            } => {
                if !opts.draw_side_holes || *diameter <= 0.1 || *depth <= 0.2 {
                    continue;
                }
                ensure_layer(&mut layers, &lyr_side, ACI_GREEN);

                if let Some(verts) = build_side_hole_rect_dxf(
                    panel,
                    *face,
                    *x,
                    *y,
                    *diameter * 0.5,
                    *depth,
                    &contour_segments_dxf,
                ) {
                    entities.push(DxfEntity::ClosedPolyline {
                        layer: lyr_side.clone(),
                        color_aci: None,
                        linetype: None,
                        vertices: verts,
                    });
                }
            }

            Operation::Groove {
                face,
                x,
                y,
                end_x,
                end_y,
                depth,
                width,
                tool_offset,
                is_rabbet,
                ..
            } => {
                if *face == 6 && !opts.include_bottom_ops {
                    continue;
                }
                if !opts.draw_milling || *width <= 0.1 {
                    continue;
                }
                let is_thru = *depth >= (panel.thickness - 0.15);
                // Nutowanie = osobna warstwa (NUTOWANIE / Nutowanie GF..);
                // Wręg = warstwa frezowania z głębokością (Frezowanie GF..), ale w kolorze nutowania (ACI_NUTOWANIE).
                let (layer_name, aci, ent_aci) = if !opts.split_drill_and_mill {
                    (lyr_widmo.clone(), ACI_NUTOWANIE, Some(ACI_NUTOWANIE))
                } else if *is_rabbet {
                    let lname = if !is_thru && *depth > 0.05 {
                        format!("Frezowanie GF{}", format_depth_suffix(*depth))
                    } else {
                        lyr_frez_base.clone()
                    };
                    (lname, ACI_NUTOWANIE, Some(ACI_NUTOWANIE))
                } else if is_thru || !opts.depth_layers || *depth <= 0.05 {
                    (lyr_nut_base.clone(), ACI_NUTOWANIE, None)
                } else {
                    (
                        format!("Nutowanie GF{}", format_depth_suffix(*depth)),
                        ACI_NUTOWANIE,
                        None,
                    )
                };
                ensure_layer(&mut layers, &layer_name, aci);

                if let Some(verts) =
                    build_groove_rect_dxf(panel, *x, *y, *end_x, *end_y, *width, tool_offset)
                {
                    entities.push(DxfEntity::ClosedPolyline {
                        layer: layer_name,
                        color_aci: ent_aci,
                        linetype: if *face == 6 && !is_thru {
                            Some("DASHED")
                        } else {
                            None
                        },
                        vertices: verts,
                    });
                }
            }

            Operation::LamelloP14 {
                face,
                direction,
                x,
                y,
                max_depth,
                ..
            } => {
                if (1..=4).contains(face) {
                    if !opts.draw_side_holes || *max_depth <= 0.2 {
                        continue;
                    }
                    ensure_layer(&mut layers, &lyr_lam_bok, ACI_LAMELLO_EDGE);
                    if let Some(verts) = build_edge_lamello_arc_dxf(
                        panel,
                        *face,
                        *x,
                        *y,
                        *max_depth,
                        &contour_segments_dxf,
                    ) {
                        entities.push(DxfEntity::ClosedPolyline {
                            layer: lyr_lam_bok.clone(),
                            color_aci: None,
                            linetype: None,
                            vertices: verts,
                        });
                    }
                } else {
                    if *face == 6 && !opts.include_bottom_ops {
                        continue;
                    }
                    if !opts.draw_milling {
                        continue;
                    }
                    ensure_layer(&mut layers, &lyr_lam_pow, ACI_LAMELLO_FACE);
                    let (cx, cy) = to_dxf_xy(panel, *x, *y);
                    let verts = build_face_lamello_bone_dxf(cx, cy, *direction == 'X');
                    entities.push(DxfEntity::ClosedPolyline {
                        layer: lyr_lam_pow.clone(),
                        color_aci: None,
                        linetype: if *face == 6 { Some("DASHED") } else { None },
                        vertices: verts,
                    });
                }
            }

            Operation::LamelloCabineo {
                face,
                depth,
                collar_depth,
                body_contour,
                collar_contour,
                ..
            } => {
                if *face == 6 && !opts.include_bottom_ops {
                    continue;
                }
                if !opts.draw_milling {
                    continue;
                }
                let lt = if *face == 6 { Some("DASHED") } else { None };

                let body_layer = if opts.depth_layers && *depth > 0.05 {
                    format!("{} GF{}", lyr_cabineo, format_depth_suffix(*depth))
                } else {
                    lyr_cabineo.clone()
                };
                if body_contour.len() >= 2 {
                    ensure_layer(&mut layers, &body_layer, ACI_CABINEO);
                    let verts = map_loop_to_dxf_vertices(panel, body_contour);
                    entities.push(DxfEntity::ClosedPolyline {
                        layer: body_layer,
                        color_aci: None,
                        linetype: lt,
                        vertices: verts,
                    });
                }

                if let Some(cd) = collar_depth {
                    if *cd > 0.05 && collar_contour.len() >= 2 {
                        let collar_layer = if opts.depth_layers {
                            format!("{} GF{}", lyr_cabineo, format_depth_suffix(*cd))
                        } else {
                            lyr_cabineo.clone()
                        };
                        ensure_layer(&mut layers, &collar_layer, ACI_CABINEO);
                        let c_verts = map_loop_to_dxf_vertices(panel, collar_contour);
                        entities.push(DxfEntity::ClosedPolyline {
                            layer: collar_layer,
                            color_aci: None,
                            linetype: lt,
                            vertices: c_verts,
                        });
                    }
                }
            }

            Operation::MillPocket {
                face,
                depth,
                is_through,
                circle,
                contour,
                ..
            } => {
                if *face == 6 && !*is_through && !opts.include_bottom_ops {
                    continue;
                }
                if !opts.draw_milling {
                    continue;
                }
                let is_thru = *is_through || *depth >= (panel.thickness - 0.15);
                let (layer_name, aci) = resolve_milling_layer(
                    opts,
                    &lyr_frez_base,
                    &lyr_widmo,
                    *depth,
                    is_thru,
                );
                let lt = if *face == 6 && !is_thru {
                    Some("DASHED")
                } else {
                    None
                };

                if let Some((cx_pp, cy_pp, dia)) = *circle {
                    if dia > 0.1 {
                        ensure_layer(&mut layers, &layer_name, aci);
                        let (cx, cy) = to_dxf_xy(panel, cx_pp, cy_pp);
                        entities.push(DxfEntity::Circle {
                            layer: layer_name,
                            color_aci: None,
                            linetype: lt,
                            cx,
                            cy,
                            radius: dia * 0.5,
                        });
                    }
                } else if contour.len() >= 2 {
                    ensure_layer(&mut layers, &layer_name, aci);
                    let verts = map_loop_to_dxf_vertices(panel, contour);
                    entities.push(DxfEntity::ClosedPolyline {
                        layer: layer_name,
                        color_aci: None,
                        linetype: lt,
                        vertices: verts,
                    });
                }
            }

            // Podcięcie konturu zewnętrznego — kształt jest już rysowany na warstwie KONTUR (a obwiednia na GABARYT)
            Operation::ContourCut { .. } => {}
        }
    }

    // 3. Strzałka usłojenia na środku formatki (domyślnie włączona)
    if !opts.hide_grain_arrow && panel.grain != GrainDirection::None && l > 1.0 && w > 1.0 {
        if let Some(arrow_verts) = build_grain_arrow_dxf(l, w, panel.grain, opts) {
            ensure_layer(&mut layers, &lyr_arrow, ACI_MAGENTA);
            entities.push(DxfEntity::ClosedPolyline {
                layer: lyr_arrow,
                color_aci: None,
                linetype: None,
                vertices: arrow_verts,
            });
        }
    }

    DxfScene {
        width_x: l,
        height_y: w,
        layers,
        entities,
    }
}

/// Generuje kompletny plik ASCII DXF (standard R12 `AC1009`).
pub fn render_dxf(panel: &PanelProgram, opts: &DxfExportOptions) -> String {
    let scene = build_dxf_scene(panel, opts);
    serialize_r12_dxf(&scene.layers, &scene.entities, scene.width_x, scene.height_y)
}

fn map_loop_to_dxf_vertices(panel: &PanelProgram, loop_pts: &[Point2]) -> Vec<DxfVertex> {
    let dxf_pts: Vec<Point2> = loop_pts
        .iter()
        .map(|pt| {
            let (dx, dy) = to_dxf_xy(panel, pt.x, pt.y);
            Point2 {
                x: dx,
                y: dy,
                radius2: pt.radius2,
                bulge: pt.bulge,
                banded: pt.banded,
            }
        })
        .collect();
    build_contour_vertices_dxf(&dxf_pts)
}

fn resolve_milling_layer(
    opts: &DxfExportOptions,
    lyr_frez_base: &str,
    lyr_widmo: &str,
    depth: f64,
    is_through: bool,
) -> (String, i32) {
    if !opts.split_drill_and_mill {
        (lyr_widmo.to_string(), ACI_YELLOW)
    } else if is_through || !opts.depth_layers || depth <= 0.05 {
        (lyr_frez_base.to_string(), ACI_YELLOW)
    } else {
        (
            format!("Frezowanie GF{}", format_depth_suffix(depth)),
            ACI_YELLOW,
        )
    }
}

fn non_empty_or(val: &str, fallback: &str) -> String {
    let t = val.trim();
    if t.is_empty() {
        fallback.to_string()
    } else {
        t.to_string()
    }
}

/// Sprawdza, czy kontur z `PanelProgram` jest czystym prostokątem gabarytowym `[0..L] × [0..W]` bez łuków i ścięć.
pub fn is_pure_bounding_rect(outline: &[Point2], l: f64, w: f64) -> bool {
    if outline.len() != 4 {
        return false;
    }
    let tol = 0.5;
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;

    for i in 0..4 {
        let p = outline[i];
        if p.radius2.unwrap_or(0.0).abs() > 0.05 || p.bulge.abs() > 1e-5 {
            return false;
        }
        min_x = min_x.min(p.x);
        max_x = max_x.max(p.x);
        min_y = min_y.min(p.y);
        max_y = max_y.max(p.y);

        let is_corner_x = p.x.abs() <= tol || (p.x - l).abs() <= tol;
        let is_corner_y = p.y.abs() <= tol || (p.y - w).abs() <= tol;
        if !is_corner_x || !is_corner_y {
            return false;
        }

        let next = outline[(i + 1) % 4];
        let horiz_or_vert = (p.x - next.x).abs() <= tol || (p.y - next.y).abs() <= tol;
        if !horiz_or_vert {
            return false;
        }
    }

    min_x.abs() <= tol
        && (max_x - l).abs() <= tol
        && min_y.abs() <= tol
        && (max_y - w).abs() <= tol
}

fn segments_from_loop_pts(pts: &[Point2]) -> Vec<((f64, f64), (f64, f64))> {
    let poly = tessellate_loop(pts, 12.0);
    let n = poly.len();
    if n < 2 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        out.push(((a[0], a[1]), (b[0], b[1])));
    }
    out
}

/// Konwertuje wierzchołki `Point2` (zarówno z bezpośrednim `bulge`, jak i z zaokrągleniem narożnika `radius2`) na `DxfVertex`.
fn build_contour_vertices_dxf(pts: &[Point2]) -> Vec<DxfVertex> {
    let n = pts.len();
    if n < 3 {
        return pts
            .iter()
            .map(|p| DxfVertex::with_bulge(p.x, p.y, p.bulge))
            .collect();
    }

    let mut out = Vec::with_capacity(n * 2);
    for i in 0..n {
        let prev = pts[(i + n - 1) % n];
        let cur = pts[i];
        let next = pts[(i + 1) % n];

        if cur.bulge.abs() > 1e-6 {
            out.push(DxfVertex::with_bulge(cur.x, cur.y, cur.bulge));
            continue;
        }

        let r = cur.radius2.unwrap_or(0.0).abs();
        if r <= 0.05 {
            out.push(DxfVertex::plain(cur.x, cur.y));
            continue;
        }

        let v_in = (prev.x - cur.x, prev.y - cur.y);
        let v_out = (next.x - cur.x, next.y - cur.y);
        let len_in = v_in.0.hypot(v_in.1);
        let len_out = v_out.0.hypot(v_out.1);

        if len_in < 1e-4 || len_out < 1e-4 {
            out.push(DxfVertex::plain(cur.x, cur.y));
            continue;
        }

        let u_in = (v_in.0 / len_in, v_in.1 / len_in);
        let u_out = (v_out.0 / len_out, v_out.1 / len_out);

        let dot = (u_in.0 * u_out.0 + u_in.1 * u_out.1).clamp(-1.0, 1.0);
        let alpha = dot.acos();
        if alpha < 0.05 || (std::f64::consts::PI - alpha) < 0.05 {
            out.push(DxfVertex::plain(cur.x, cur.y));
            continue;
        }

        let half_alpha = alpha * 0.5;
        let max_tan = len_in.min(len_out) * 0.49;
        let tan_dist = (r / half_alpha.tan()).min(max_tan);
        if tan_dist <= 0.02 {
            out.push(DxfVertex::plain(cur.x, cur.y));
            continue;
        }

        let p_start = (cur.x + u_in.0 * tan_dist, cur.y + u_in.1 * tan_dist);
        let p_end = (cur.x + u_out.0 * tan_dist, cur.y + u_out.1 * tan_dist);

        let dir_before = (-u_in.0, -u_in.1);
        let cross = dir_before.0 * u_out.1 - dir_before.1 * u_out.0;
        let sweep = std::f64::consts::PI - alpha;
        let sign = if cross >= 0.0 { 1.0 } else { -1.0 };
        let bulge = sign * (sweep * 0.25).tan();

        out.push(DxfVertex::with_bulge(p_start.0, p_start.1, bulge));
        out.push(DxfVertex::plain(p_end.0, p_end.1));
    }

    out
}

/// Buduje prostokąt otworu bocznego (`WIERCENIE_BOK`) przyklejony jednym bokiem do krawędzi konturu rozkroju.
fn build_side_hole_rect_dxf(
    panel: &PanelProgram,
    face: u8,
    x: f64,
    y: f64,
    half_width: f64,
    depth: f64,
    contour_segments_dxf: &[((f64, f64), (f64, f64))],
) -> Option<Vec<DxfVertex>> {
    let (p_entry_pp, p_inner_pp) = match face {
        4 => ((x, y), (x + depth, y)),
        3 => ((x, y), (x - depth, y)),
        2 => ((x, y), (x, y + depth)),
        1 => ((x, y), (x, y - depth)),
        _ => return None,
    };

    let (mut x1, mut y1) = to_dxf_xy(panel, p_entry_pp.0, p_entry_pp.1);
    let (x2, y2) = to_dxf_xy(panel, p_inner_pp.0, p_inner_pp.1);

    let dx = x2 - x1;
    let dy = y2 - y1;
    let len = dx.hypot(dy);
    if len <= 0.2 {
        return None;
    }
    let ux = dx / len;
    let uy = dy / len;

    const MAX_SNAP_DIST: f64 = 25.0;
    let mut best_dist = f64::INFINITY;
    let mut best_t = 0.0_f64;

    for &(seg_a, seg_b) in contour_segments_dxf {
        if let Some(t_hit) = intersect_ray_line_with_segment(x1, y1, ux, uy, seg_a, seg_b) {
            let d = t_hit.abs();
            if d < best_dist && d <= MAX_SNAP_DIST && (len - t_hit) > 0.5 {
                best_dist = d;
                best_t = t_hit;
            }
        }
    }

    if best_dist <= MAX_SNAP_DIST {
        x1 += best_t * ux;
        y1 += best_t * uy;
    }

    let nx = -uy;
    let ny = ux;

    Some(vec![
        DxfVertex::plain(x1 - half_width * nx, y1 - half_width * ny),
        DxfVertex::plain(x2 - half_width * nx, y2 - half_width * ny),
        DxfVertex::plain(x2 + half_width * nx, y2 + half_width * ny),
        DxfVertex::plain(x1 + half_width * nx, y1 + half_width * ny),
    ])
}

/// Buduje łukowate gniazdo krawędziowe Lamello P14 widoczne od góry (odcinek koła R=50.2 mm + prosta cięciwa na krawędzi).
fn build_edge_lamello_arc_dxf(
    panel: &PanelProgram,
    face: u8,
    x: f64,
    y: f64,
    max_depth: f64,
    contour_segments_dxf: &[((f64, f64), (f64, f64))],
) -> Option<Vec<DxfVertex>> {
    const R: f64 = 50.2;
    let h = max_depth.clamp(1.0, R * 0.92);
    let th = ((R - h) / R).acos();
    let half_chord = R * th.sin();
    let bulge = (th * 0.5).tan();

    let (p_entry_pp, p_inner_pp) = match face {
        4 => ((x, y), (x + h, y)),
        3 => ((x, y), (x - h, y)),
        2 => ((x, y), (x, y + h)),
        1 => ((x, y), (x, y - h)),
        _ => return None,
    };

    let (mut mx, mut my) = to_dxf_xy(panel, p_entry_pp.0, p_entry_pp.1);
    let (ix_pt, iy_pt) = to_dxf_xy(panel, p_inner_pp.0, p_inner_pp.1);
    let dx = ix_pt - mx;
    let dy = iy_pt - my;
    let len = dx.hypot(dy);
    if len <= 0.2 {
        return None;
    }
    let ix = dx / len;
    let iy = dy / len;

    const MAX_SNAP_DIST: f64 = 25.0;
    let mut best_dist = f64::INFINITY;
    let mut best_t = 0.0_f64;
    for &(seg_a, seg_b) in contour_segments_dxf {
        if let Some(t_hit) = intersect_ray_line_with_segment(mx, my, ix, iy, seg_a, seg_b) {
            let d = t_hit.abs();
            if d < best_dist && d <= MAX_SNAP_DIST && (h - t_hit) > 1.0 {
                best_dist = d;
                best_t = t_hit;
            }
        }
    }
    if best_dist <= MAX_SNAP_DIST {
        mx += best_t * ix;
        my += best_t * iy;
    }

    let tx = iy;
    let ty = -ix;

    let p1x = mx + half_chord * tx;
    let p1y = my + half_chord * ty;
    let p2x = mx - half_chord * tx;
    let p2y = my - half_chord * ty;

    Some(vec![
        DxfVertex::with_bulge(p1x, p1y, bulge),
        DxfVertex::plain(p2x, p2y),
    ])
}

/// Buduje uproszczone gniazdo powierzchniowe Lamello P14 w kształcie „kości” (wąski środek 7 mm + pogrubione półokrągłe końce Ø10 mm).
fn build_face_lamello_bone_dxf(cx: f64, cy: f64, axis_along_x: bool) -> Vec<DxfVertex> {
    let p14 = crate::lamello_p14::P14::default();
    let l = crate::lamello_p14::chord(p14.cutter_d * 0.5, p14.face_depth);
    let h = l * 0.5;
    let nw = p14.sock_w * 0.5;
    let e2 = p14.end_w * 0.5;
    let el = p14.end_len;
    let r = p14.end_r.min(el).min(e2);

    let local: [(f64, f64, f64); 12] = [
        (-h + el, -nw, 0.0),
        (h - el, -nw, 0.0),
        (h - el, -e2, 0.0),
        (h - r, -e2, 1.0),
        (h - r, e2, 0.0),
        (h - el, e2, 0.0),
        (h - el, nw, 0.0),
        (-h + el, nw, 0.0),
        (-h + el, e2, 0.0),
        (-h + r, e2, 1.0),
        (-h + r, -e2, 0.0),
        (-h + el, -e2, 0.0),
    ];

    local
        .into_iter()
        .map(|(a, b, bulge)| {
            let (dx, dy) = if axis_along_x {
                (cx + a, cy + b)
            } else {
                (cx - b, cy + a)
            };
            DxfVertex { x: dx, y: dy, bulge }
        })
        .collect()
}

fn intersect_ray_line_with_segment(
    ax: f64,
    ay: f64,
    ux: f64,
    uy: f64,
    seg_a: (f64, f64),
    seg_b: (f64, f64),
) -> Option<f64> {
    let sx = seg_b.0 - seg_a.0;
    let sy = seg_b.1 - seg_a.1;
    let det = ux * (-sy) - uy * (-sx);
    if det.abs() < 1e-6 {
        return None;
    }
    let rx = seg_a.0 - ax;
    let ry = seg_a.1 - ay;
    let t = (rx * (-sy) - ry * (-sx)) / det;
    let u = (ux * ry - uy * rx) / det;
    if (-0.001..=1.001).contains(&u) {
        Some(t)
    } else {
        None
    }
}

fn build_groove_rect_dxf(
    panel: &PanelProgram,
    x: f64,
    y: f64,
    end_x: f64,
    end_y: f64,
    width: f64,
    tool_offset: &str,
) -> Option<Vec<DxfVertex>> {
    let dx = end_x - x;
    let dy = end_y - y;
    let len = dx.hypot(dy);
    if len <= 0.1 {
        return None;
    }
    let ux = dx / len;
    let uy = dy / len;
    let nx = -uy;
    let ny = ux;

    let (off_min, off_max) = match tool_offset.trim() {
        "左" | "L" | "Left" => (0.0, width),
        "右" | "R" | "Right" => (-width, 0.0),
        _ => (-width * 0.5, width * 0.5),
    };

    let corners_pp = [
        (x + nx * off_min, y + ny * off_min),
        (end_x + nx * off_min, end_y + ny * off_min),
        (end_x + nx * off_max, end_y + ny * off_max),
        (x + nx * off_max, y + ny * off_max),
    ];

    Some(
        corners_pp
            .into_iter()
            .map(|(px, py)| {
                let (dx_cad, dy_cad) = to_dxf_xy(panel, px, py);
                DxfVertex::plain(dx_cad, dy_cad)
            })
            .collect(),
    )
}

fn build_grain_arrow_dxf(
    d_x: f64,
    d_y: f64,
    grain: GrainDirection,
    opts: &DxfExportOptions,
) -> Option<Vec<DxfVertex>> {
    if grain == GrainDirection::None || d_x <= 1.0 || d_y <= 1.0 {
        return None;
    }

    let cx = d_x * 0.5;
    let cy = d_y * 0.5;
    let margin = 2.0_f64;

    let scale_large = if opts.arrow_scale_large > 0.0 && opts.arrow_scale_large < 1.0 {
        opts.arrow_scale_large
    } else {
        0.40
    };
    let scale_small = if opts.arrow_scale_small > 0.0 && opts.arrow_scale_small < 1.0 {
        opts.arrow_scale_small
    } else {
        0.85
    };

    let smaller_dim = d_x.min(d_y);
    let max_dim = d_x.max(d_y);
    let scale = if max_dim < 300.0 || smaller_dim < 200.0 {
        scale_small
    } else {
        scale_large
    };

    const RATIO_LEN_TO_WIDTH: f64 = 1.5;

    let (along_dim, cross_dim) = match grain {
        GrainDirection::Length => (d_x, d_y),
        GrainDirection::Width => (d_y, d_x),
        GrainDirection::None => return None,
    };

    let mut h_head = smaller_dim * scale;
    let mut arrow_len = h_head * RATIO_LEN_TO_WIDTH;

    let mut max_allowed_len = along_dim * scale;
    if max_allowed_len > (along_dim - 2.0 * margin) {
        max_allowed_len = (along_dim - 2.0 * margin).max(1.0);
    }
    if arrow_len > max_allowed_len {
        arrow_len = max_allowed_len;
        h_head = arrow_len / RATIO_LEN_TO_WIDTH;
    }

    let max_allowed_h = (cross_dim - 2.0 * margin).max(1.0);
    if h_head > max_allowed_h {
        h_head = max_allowed_h;
        arrow_len = h_head * RATIO_LEN_TO_WIDTH;
    }

    if h_head < 2.0 {
        h_head = (smaller_dim * 0.6).max(0.8);
        arrow_len = (h_head * RATIO_LEN_TO_WIDTH).min((along_dim - 1.0).max(1.0));
    }

    let h_shaft = h_head * 0.38;
    let head_len = arrow_len * 0.34;

    let a_start = -arrow_len * 0.5;
    let a_end = arrow_len * 0.5;
    let a_neck = a_end - head_len;

    let b_shaft = h_shaft * 0.5;
    let b_head = h_head * 0.5;

    let local_pts = [
        (a_start, -b_shaft),
        (a_neck, -b_shaft),
        (a_neck, -b_head),
        (a_end, 0.0),
        (a_neck, b_head),
        (a_neck, b_shaft),
        (a_start, b_shaft),
    ];

    let verts = local_pts
        .into_iter()
        .map(|(a, b)| match grain {
            GrainDirection::Length => DxfVertex::plain(cx + a, cy + b),
            GrainDirection::Width => DxfVertex::plain(cx - b, cy + a),
            GrainDirection::None => unreachable!(),
        })
        .collect();

    Some(verts)
}

/// Tworzy, modyfikuje lub usuwa warstwę `STRZALKA` (kierunek usłojenia) w istniejącej scenie `DxfScene`.
pub fn sync_scene_grain_arrow(
    scene: &mut DxfScene,
    grain: GrainDirection,
    opts: &DxfExportOptions,
) {
    let lyr_arrow = non_empty_or(&opts.layer_strzalka, "STRZALKA");
    let is_arrow_layer = |name: &str| {
        let up = name.trim().to_ascii_uppercase();
        name.eq_ignore_ascii_case(&lyr_arrow)
            || up == "STRZALKA"
            || up == "GRAIN"
            || up == "USLOJENIE"
    };

    scene.entities.retain(|e| !is_arrow_layer(e.layer()));
    scene.layers.retain(|l| !is_arrow_layer(&l.name));

    if !opts.hide_grain_arrow
        && grain != GrainDirection::None
        && scene.width_x > 1.0
        && scene.height_y > 1.0
    {
        if let Some(arrow_verts) =
            build_grain_arrow_dxf(scene.width_x, scene.height_y, grain, opts)
        {
            ensure_layer(&mut scene.layers, &lyr_arrow, ACI_MAGENTA);
            scene.entities.push(DxfEntity::ClosedPolyline {
                layer: lyr_arrow,
                color_aci: None,
                linetype: None,
                vertices: arrow_verts,
            });
        }
    }
}

fn serialize_r12_dxf(
    layers: &[DxfLayerDef],
    entities: &[DxfEntity],
    max_x: f64,
    max_y: f64,
) -> String {
    let mut out = String::with_capacity(4096 + entities.len() * 160);

    // ── HEADER ──
    out.push_str("0\r\nSECTION\r\n2\r\nHEADER\r\n");
    out.push_str("9\r\n$ACADVER\r\n1\r\nAC1009\r\n");
    out.push_str(&format!(
        "9\r\n$EXTMIN\r\n10\r\n0.0\r\n20\r\n0.0\r\n30\r\n0.0\r\n\
         9\r\n$EXTMAX\r\n10\r\n{}\r\n20\r\n{}\r\n30\r\n0.0\r\n",
        fmt_dxf(max_x),
        fmt_dxf(max_y)
    ));
    out.push_str("0\r\nENDSEC\r\n");

    // ── TABLES (LTYPE + LAYER) ──
    out.push_str("0\r\nSECTION\r\n2\r\nTABLES\r\n");

    out.push_str("0\r\nTABLE\r\n2\r\nLTYPE\r\n70\r\n2\r\n");
    out.push_str(
        "0\r\nLTYPE\r\n2\r\nCONTINUOUS\r\n70\r\n0\r\n3\r\nSolid line\r\n72\r\n65\r\n73\r\n0\r\n40\r\n0.0\r\n",
    );
    out.push_str(
        "0\r\nLTYPE\r\n2\r\nDASHED\r\n70\r\n0\r\n3\r\nDashed __ __ __\r\n72\r\n65\r\n73\r\n2\r\n40\r\n6.5\r\n49\r\n4.0\r\n49\r\n-2.5\r\n",
    );
    out.push_str("0\r\nENDTAB\r\n");

    out.push_str(&format!(
        "0\r\nTABLE\r\n2\r\nLAYER\r\n70\r\n{}\r\n",
        layers.len() + 1
    ));
    out.push_str("0\r\nLAYER\r\n2\r\n0\r\n70\r\n0\r\n62\r\n7\r\n6\r\nCONTINUOUS\r\n");
    for lyr in layers {
        out.push_str(&format!(
            "0\r\nLAYER\r\n2\r\n{}\r\n70\r\n0\r\n62\r\n{}\r\n6\r\nCONTINUOUS\r\n",
            lyr.name, lyr.color_aci
        ));
    }
    out.push_str("0\r\nENDTAB\r\n");
    out.push_str("0\r\nENDSEC\r\n");

    // ── ENTITIES ──
    out.push_str("0\r\nSECTION\r\n2\r\nENTITIES\r\n");
    for ent in entities {
        match ent {
            DxfEntity::Circle {
                layer,
                color_aci,
                linetype,
                cx,
                cy,
                radius,
            } => {
                out.push_str(&format!("0\r\nCIRCLE\r\n8\r\n{}\r\n", layer));
                if let Some(c) = color_aci {
                    out.push_str(&format!("62\r\n{}\r\n", c));
                }
                if let Some(lt) = linetype {
                    out.push_str(&format!("6\r\n{}\r\n", lt));
                }
                out.push_str(&format!(
                    "10\r\n{}\r\n20\r\n{}\r\n30\r\n0.0\r\n40\r\n{}\r\n",
                    fmt_dxf(*cx),
                    fmt_dxf(*cy),
                    fmt_dxf(*radius)
                ));
            }
            DxfEntity::ClosedPolyline {
                layer,
                color_aci,
                linetype,
                vertices,
            } => {
                if vertices.len() < 2 {
                    continue;
                }
                out.push_str(&format!("0\r\nPOLYLINE\r\n8\r\n{}\r\n", layer));
                if let Some(c) = color_aci {
                    out.push_str(&format!("62\r\n{}\r\n", c));
                }
                if let Some(lt) = linetype {
                    out.push_str(&format!("6\r\n{}\r\n", lt));
                }
                out.push_str("66\r\n1\r\n10\r\n0.0\r\n20\r\n0.0\r\n30\r\n0.0\r\n70\r\n1\r\n");
                for v in vertices {
                    out.push_str(&format!(
                        "0\r\nVERTEX\r\n8\r\n{}\r\n10\r\n{}\r\n20\r\n{}\r\n30\r\n0.0\r\n",
                        layer,
                        fmt_dxf(v.x),
                        fmt_dxf(v.y)
                    ));
                    if v.bulge.abs() > 1e-6 {
                        out.push_str(&format!("42\r\n{}\r\n", fmt_dxf(v.bulge)));
                    }
                }
                out.push_str(&format!("0\r\nSEQEND\r\n8\r\n{}\r\n", layer));
            }
            DxfEntity::OpenPolyline {
                layer,
                color_aci,
                linetype,
                vertices,
            } => {
                if vertices.len() < 2 {
                    continue;
                }
                out.push_str(&format!("0\r\nPOLYLINE\r\n8\r\n{}\r\n", layer));
                if let Some(c) = color_aci {
                    out.push_str(&format!("62\r\n{}\r\n", c));
                }
                if let Some(lt) = linetype {
                    out.push_str(&format!("6\r\n{}\r\n", lt));
                }
                out.push_str("66\r\n1\r\n10\r\n0.0\r\n20\r\n0.0\r\n30\r\n0.0\r\n70\r\n0\r\n");
                for v in vertices {
                    out.push_str(&format!(
                        "0\r\nVERTEX\r\n8\r\n{}\r\n10\r\n{}\r\n20\r\n{}\r\n30\r\n0.0\r\n",
                        layer,
                        fmt_dxf(v.x),
                        fmt_dxf(v.y)
                    ));
                    if v.bulge.abs() > 1e-6 {
                        out.push_str(&format!("42\r\n{}\r\n", fmt_dxf(v.bulge)));
                    }
                }
                out.push_str(&format!("0\r\nSEQEND\r\n8\r\n{}\r\n", layer));
            }
        }
    }
    out.push_str("0\r\nENDSEC\r\n0\r\nEOF\r\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{EdgeBanding, make_circle_loop};

    fn sample_panel() -> PanelProgram {
        PanelProgram {
            id: "S01_01".into(),
            name: "Bok_P01".into(),
            length: 600.0,
            width: 400.0,
            thickness: 18.0,
            material: Some("EGGER_W1000".into()),
            grain: GrainDirection::Length,
            outline: vec![
                Point2::new(600.0, 400.0),
                Point2::new(0.0, 400.0),
                Point2::new(0.0, 0.0),
                Point2::new(600.0, 0.0),
            ],
            operations: vec![
                Operation::VerticalDrill {
                    face: 5,
                    x: 100.0,
                    y: 50.0,
                    diameter: 8.0,
                    depth: 12.0,
                    is_through: false,
                },
                Operation::MillPocket {
                    face: 5,
                    depth: 18.0,
                    is_through: true,
                    circle: Some((300.0, 200.0, 60.0)),
                    contour: make_circle_loop(300.0, 200.0, 30.0),
                    mill_config: Default::default(),
                },
                Operation::HorizontalDrill {
                    face: 4,
                    x: 0.0,
                    y: 100.0,
                    z: 9.0,
                    diameter: 8.0,
                    depth: 30.0,
                },
                Operation::Groove {
                    face: 5,
                    x: 0.0,
                    y: 20.0,
                    z: 18.0,
                    end_x: 600.0,
                    end_y: 20.0,
                    end_z: 18.0,
                    depth: 6.5,
                    width: 4.0,
                    tool_offset: "中".into(),
                    is_rabbet: false,
                    prefer_saw: true,
                    mill_config: Default::default(),
                },
            ],
            edges: EdgeBanding::default(),
            warnings: vec![],
            flipped_top_bottom: false,
        }
    }

    #[test]
    fn test_bsolid_layers_and_coordinates() {
        let panel = sample_panel();
        let mut opts = DxfExportOptions::default();
        opts.depth_layers = false;
        let dxf = render_dxf(&panel, &opts);

        assert!(dxf.contains("AC1009"));
        assert!(dxf.contains("\r\nGABARYT\r\n"));
        assert!(dxf.contains("\r\nKONTUR\r\n"));
        assert!(dxf.contains("\r\nWIERCENIE\r\n"));
        assert!(dxf.contains("\r\nFREZOWANIE\r\n"));
        assert!(dxf.contains("\r\nNUTOWANIE\r\n"));
        assert!(dxf.contains("\r\nWIERCENIE_BOK\r\n"));
        assert!(dxf.contains("\r\nSTRZALKA\r\n"));

        assert!(
            dxf.contains("0\r\nCIRCLE\r\n8\r\nWIERCENIE\r\n10\r\n500.0\r\n20\r\n350.0\r\n30\r\n0.0\r\n40\r\n4.0\r\n")
        );
        assert!(
            dxf.contains("0\r\nCIRCLE\r\n8\r\nFREZOWANIE\r\n10\r\n300.0\r\n20\r\n200.0\r\n30\r\n0.0\r\n40\r\n30.0\r\n")
        );
    }

    #[test]
    fn test_depth_layers_gw_gf_default_enabled() {
        let panel = sample_panel();
        let opts = DxfExportOptions::default();
        assert!(opts.depth_layers);
        let dxf = render_dxf(&panel, &opts);

        assert!(dxf.contains("\r\nWiercenie GW12\r\n"));
        assert!(dxf.contains("\r\nNutowanie GF6.5\r\n"));
        // Przelotowy Ø60 trafia na główną warstwę FREZOWANIE (bez sufiksu GF)
        assert!(dxf.contains("0\r\nCIRCLE\r\n8\r\nFREZOWANIE\r\n"));
    }

    #[test]
    fn test_grain_arrow_directions_and_none() {
        let mut panel = sample_panel();
        let opts = DxfExportOptions::default();

        let dxf_l = render_dxf(&panel, &opts);
        assert!(dxf_l.contains("0\r\nVERTEX\r\n8\r\nSTRZALKA\r\n10\r\n420.0\r\n20\r\n200.0\r\n"));

        panel.grain = GrainDirection::None;
        let dxf_none = render_dxf(&panel, &opts);
        assert!(!dxf_none.contains("\r\nSTRZALKA\r\n"));

        panel.grain = GrainDirection::Width;
        let dxf_w = render_dxf(&panel, &opts);
        assert!(dxf_w.contains("\r\nSTRZALKA\r\n"));
        assert!(dxf_w.contains("0\r\nVERTEX\r\n8\r\nSTRZALKA\r\n10\r\n300.0\r\n20\r\n280.0\r\n"));
    }

    #[test]
    fn test_dual_contour_layers_gabaryt_and_kontur() {
        let mut panel = sample_panel();
        panel.operations.clear();
        panel.outline = vec![
            Point2::new(0.0, 0.0),
            Point2::new(300.0, 0.0),
            Point2::new(300.0, 200.0),
            Point2::new(600.0, 200.0),
            Point2::new(600.0, 400.0),
            Point2::new(0.0, 400.0),
        ];

        let opts = DxfExportOptions::default();
        let dxf = render_dxf(&panel, &opts);
        // Obie warstwy konturu są obecne: prostokątny GABARYT oraz rzeczywisty KONTUR (bez dublowania na FREZOWANIE)
        assert!(dxf.contains("0\r\nPOLYLINE\r\n8\r\nGABARYT\r\n"));
        assert!(dxf.contains("0\r\nPOLYLINE\r\n8\r\nKONTUR\r\n"));
        assert!(!dxf.contains("0\r\nPOLYLINE\r\n8\r\nFREZOWANIE\r\n"));
    }

    #[test]
    fn test_lamello_bok_arc_and_lamello_pow_bone_layers() {
        let mut panel = sample_panel();
        panel.operations = vec![
            Operation::LamelloP14 {
                face: 3,
                direction: 'Y',
                x: 600.0,
                y: 200.0,
                z: 9.0,
                length: 66.0,
                width: 10.15,
                max_depth: 14.0,
            },
            Operation::LamelloP14 {
                face: 5,
                direction: 'Y',
                x: 300.0,
                y: 200.0,
                z: 18.0,
                length: 66.0,
                width: 9.8,
                max_depth: 14.0,
            },
            Operation::LamelloP14 {
                face: 6,
                direction: 'Y',
                x: 100.0,
                y: 200.0,
                z: 0.0,
                length: 66.0,
                width: 9.8,
                max_depth: 14.0,
            },
        ];

        let opts = DxfExportOptions::default();
        let dxf = render_dxf(&panel, &opts);

        assert!(dxf.contains("\r\nLAMELLO_BOK\r\n"));
        assert!(dxf.contains("\r\nLAMELLO_POW\r\n"));
        assert!(dxf.contains("0\r\nPOLYLINE\r\n8\r\nLAMELLO_BOK\r\n"));
        assert!(dxf.contains("\r\n42\r\n"));
        assert!(dxf.contains("0\r\nPOLYLINE\r\n8\r\nLAMELLO_POW\r\n66\r\n1\r\n"));
        assert!(dxf.contains("0\r\nPOLYLINE\r\n8\r\nLAMELLO_POW\r\n6\r\nDASHED\r\n"));
        assert!(dxf.contains("42\r\n1.0\r\n"));

        let verts = build_edge_lamello_arc_dxf(&panel, 3, 600.0, 200.0, 14.0, &[((0.0, 0.0), (0.0, 400.0))]).unwrap();
        assert_eq!(verts.len(), 2);
        let p1 = verts[0];
        let p2 = verts[1];
        assert!(p1.x.abs() < 1e-6 && p2.x.abs() < 1e-6);
        let dx = p2.x - p1.x;
        let dy = p2.y - p1.y;
        let arc_mid_x = 0.5 * (p1.x + p2.x) + 0.5 * p1.bulge * dy;
        let arc_mid_y = 0.5 * (p1.y + p2.y) + 0.5 * p1.bulge * (-dx);
        assert!((arc_mid_x - 14.0).abs() < 1e-6);
        assert!((arc_mid_y - 200.0).abs() < 1e-6);
    }

    #[test]
    fn test_dxf_scene_layers_colors_and_arc_tessellation() {
        let mut panel = sample_panel();
        panel.operations.push(Operation::VerticalDrill {
            face: 6,
            x: 150.0,
            y: 120.0,
            diameter: 10.0,
            depth: 11.0,
            is_through: false,
        });
        let opts = DxfExportOptions::default();
        let scene = build_dxf_scene(&panel, &opts);

        assert!((scene.width_x - 600.0).abs() < 1e-6);
        assert!((scene.height_y - 400.0).abs() < 1e-6);
        // Sprawdź przypisanie standardowych kolorów ACI dla obu warstw konturu (GABARYT + KONTUR) oraz NUTOWANIE
        let gab = scene.layers.iter().find(|l| l.name == "GABARYT").unwrap();
        assert_eq!(gab.color_aci, ACI_GABARYT);
        let kon = scene.layers.iter().find(|l| l.name == "KONTUR").unwrap();
        assert_eq!(kon.color_aci, ACI_RED);
        assert_eq!(aci_to_rgb(kon.color_aci), [244, 72, 72]);
        let nut = scene
            .layers
            .iter()
            .find(|l| l.name == "Nutowanie GF6.5")
            .unwrap();
        assert_eq!(nut.color_aci, ACI_NUTOWANIE);

        // Otwór od dołu (Face 6) ma is_dashed() == true
        assert!(scene.entities.iter().any(|e| e.is_dashed()));

        // Teselacja półkola z bulge = 1.0 przechodzi przez wierzchołek promienia
        let verts = vec![
            DxfVertex::with_bulge(0.0, -10.0, 1.0),
            DxfVertex::plain(0.0, 10.0),
        ];
        let poly = tessellate_dxf_polyline(&verts, 10.0);
        assert!(poly.iter().any(|q| (q[0] - 10.0).abs() < 0.05 && q[1].abs() < 0.05));
    }
}
