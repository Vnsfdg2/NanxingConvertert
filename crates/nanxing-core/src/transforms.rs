use crate::mill_planner::reverse_open_chain_after_reflection;
use crate::model::{
    ConvertOptions, EdgeBanding, GrainDirection, MillOffsetSide, Operation, PanelProgram, Point2,
    groove_can_use_saw_width, groove_uses_saw_blade, reverse_loop_after_reflection,
    tessellate_loop,
};

/// Transformacje orientacji formatki na stole 6-stronnej wiertarki Nanxing
/// (układ podglądu: punkt (0,0) w prawym górnym narożniku przy bolcu, łapy u góry Y=0).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelTransform {
    /// Obrót o +90° (zgodnie z ruchem wskazówek zegara w widoku z góry)
    Rotate90Plus,
    /// Obrót o −90° (przeciwnie do ruchu wskazówek zegara w widoku z góry)
    Rotate90Minus,
    /// Lustrzane odbicie Góra / Dół (oś pozioma: Y -> W - Y, bez zmiany strony Z)
    MirrorTopBottom,
    /// Lustrzane odbicie Prawo / Lewo (oś pionowa: X -> L - X, bez zmiany strony Z)
    MirrorLeftRight,
    /// Fizyczny przewrót formatki do góry nogami (Góra↔Dół Z + obrót 180° względem łap:
    /// X -> X, Y -> W - Y, Z -> T - Z; otwory przy łapach przechodzą na przeciwny bok i są wiercone od dołu)
    FlipUpsideDown,
}

impl PanelTransform {
    pub fn short_chip_label(self) -> &'static str {
        match self {
            Self::Rotate90Plus => "+90°",
            Self::Rotate90Minus => "−90°",
            Self::MirrorTopBottom => "Lustro G/D",
            Self::MirrorLeftRight => "Lustro P/L",
            Self::FlipUpsideDown => "Do góry nogami",
        }
    }

    pub fn inverse(self) -> Self {
        match self {
            Self::Rotate90Plus => Self::Rotate90Minus,
            Self::Rotate90Minus => Self::Rotate90Plus,
            Self::MirrorTopBottom => Self::MirrorTopBottom,
            Self::MirrorLeftRight => Self::MirrorLeftRight,
            Self::FlipUpsideDown => Self::FlipUpsideDown,
        }
    }
}

/// Dopisuje krok transformacji z uproszczeniem oczywistych cofnięć (np. +90° i −90° albo podwójne lustro).
pub fn push_simplified_transform(steps: &mut Vec<PanelTransform>, next: PanelTransform) {
    if let Some(&last) = steps.last() {
        let cancels = matches!(
            (last, next),
            (PanelTransform::Rotate90Plus, PanelTransform::Rotate90Minus)
                | (PanelTransform::Rotate90Minus, PanelTransform::Rotate90Plus)
                | (PanelTransform::MirrorTopBottom, PanelTransform::MirrorTopBottom)
                | (PanelTransform::MirrorLeftRight, PanelTransform::MirrorLeftRight)
                | (PanelTransform::FlipUpsideDown, PanelTransform::FlipUpsideDown)
        );
        if cancels {
            steps.pop();
            return;
        }
    }
    steps.push(next);
    if steps.len() >= 4 {
        let n = steps.len();
        if steps[n - 4..]
            .iter()
            .all(|&s| s == PanelTransform::Rotate90Plus)
            || steps[n - 4..]
                .iter()
                .all(|&s| s == PanelTransform::Rotate90Minus)
        {
            steps.truncate(n - 4);
        }
    }
}

/// Formatuje zwięzły napis na chip w lewym panelu opisujący wykonaną zmianę orientacji.
pub fn format_transforms_chip(steps: &[PanelTransform]) -> Option<String> {
    if steps.is_empty() {
        return None;
    }
    let mut parts: Vec<&'static str> = Vec::new();
    let mut i = 0;
    while i < steps.len() {
        if i + 2 < steps.len()
            && steps[i] == PanelTransform::Rotate90Plus
            && steps[i + 1] == PanelTransform::Rotate90Plus
            && steps[i + 2] == PanelTransform::Rotate90Plus
        {
            parts.push("−90°");
            i += 3;
        } else if i + 2 < steps.len()
            && steps[i] == PanelTransform::Rotate90Minus
            && steps[i + 1] == PanelTransform::Rotate90Minus
            && steps[i + 2] == PanelTransform::Rotate90Minus
        {
            parts.push("+90°");
            i += 3;
        } else if i + 1 < steps.len()
            && ((steps[i] == PanelTransform::Rotate90Plus
                && steps[i + 1] == PanelTransform::Rotate90Plus)
                || (steps[i] == PanelTransform::Rotate90Minus
                    && steps[i + 1] == PanelTransform::Rotate90Minus))
        {
            parts.push("180°");
            i += 2;
        } else {
            parts.push(steps[i].short_chip_label());
            i += 1;
        }
    }
    Some(parts.join(" · "))
}

/// Aplikuje pojedynczą transformację do `PanelProgram` (oraz opcjonalnie do tablicy ręcznych obrzeży `[F1, F2, F3, F4]`).
pub fn apply_panel_transform(
    panel: &mut PanelProgram,
    edge_manual: Option<&mut [bool; 4]>,
    xf: PanelTransform,
    opts: &ConvertOptions,
) {
    let old_l = panel.length;
    let old_w = panel.width;
    let t = panel.thickness;

    let map_xy = |x: f64, y: f64| -> (f64, f64) {
        match xf {
            PanelTransform::Rotate90Plus => (y, old_l - x),
            PanelTransform::Rotate90Minus => (old_w - y, x),
            PanelTransform::MirrorTopBottom => (x, old_w - y),
            PanelTransform::MirrorLeftRight => (old_l - x, y),
            PanelTransform::FlipUpsideDown => (x, old_w - y),
        }
    };

    // Mapa dla operacji <Machining Face="1..4">:
    // 1 = Tył/Dół ekranu (Y = W), 2 = Przód/Góra ekranu (Y = 0), 3 = Lewo ekranu (X = L), 4 = Prawo ekranu (X = 0)
    let map_machining_side_face = |f: u8| -> u8 {
        match xf {
            PanelTransform::Rotate90Plus => match f {
                2 => 4, // Góra (Y=0) -> Prawo (X=0)
                4 => 1, // Prawo (X=0) -> Dół (Y=W)
                1 => 3, // Dół (Y=W) -> Lewo (X=L)
                3 => 2, // Lewo (X=L) -> Góra (Y=0)
                other => other,
            },
            PanelTransform::Rotate90Minus => match f {
                2 => 3, // Góra (Y=0) -> Lewo (X=L)
                3 => 1, // Lewo (X=L) -> Dół (Y=W)
                1 => 4, // Dół (Y=W) -> Prawo (X=0)
                4 => 2, // Prawo (X=0) -> Góra (Y=0)
                other => other,
            },
            PanelTransform::MirrorTopBottom | PanelTransform::FlipUpsideDown => match f {
                1 => 2,
                2 => 1,
                other => other,
            },
            PanelTransform::MirrorLeftRight => match f {
                3 => 4,
                4 => 3,
                other => other,
            },
        }
    };

    let is_reflection = matches!(
        xf,
        PanelTransform::MirrorTopBottom
            | PanelTransform::MirrorLeftRight
            | PanelTransform::FlipUpsideDown
    );

    let transform_loop = |pts: &mut Vec<Point2>| {
        for p in pts.iter_mut() {
            let (nx, ny) = map_xy(p.x, p.y);
            p.x = clean_zero(nx);
            p.y = clean_zero(ny);
        }
        if is_reflection {
            reverse_loop_after_reflection(pts);
        }
    };

    // 1. Wymiary i usłojenie
    if matches!(xf, PanelTransform::Rotate90Plus | PanelTransform::Rotate90Minus) {
        panel.length = old_w;
        panel.width = old_l;
        panel.grain = match panel.grain {
            GrainDirection::Length => GrainDirection::Width,
            GrainDirection::Width => GrainDirection::Length,
            GrainDirection::None => GrainDirection::None,
        };
    }

    // 2. Kontur <Outline>
    transform_loop(&mut panel.outline);

    // 3. Obrzeża <EdgeGroup> (1=Dół, 2=Góra, 3=Lewo, 4=Prawo)
    let old_edges = panel.edges.clone();
    let mut new_edges = EdgeBanding::default();
    for old_f in 1..=4u8 {
        let new_f = map_machining_side_face(old_f);
        new_edges.set(new_f, old_edges.get(old_f));
    }
    panel.edges = new_edges;

    if let Some(m) = edge_manual {
        let old_m = *m;
        let mut new_m = [false; 4];
        for old_f in 1..=4u8 {
            let new_f = map_machining_side_face(old_f);
            new_m[(new_f - 1) as usize] = old_m[(old_f - 1) as usize];
        }
        *m = new_m;
    }

    // 4. Operacje <Machining>
    let swap_dir = matches!(xf, PanelTransform::Rotate90Plus | PanelTransform::Rotate90Minus);
    let flip_z = xf == PanelTransform::FlipUpsideDown;

    for op in &mut panel.operations {
        match op {
            Operation::HorizontalDrill {
                face, x, y, z, ..
            } => {
                let (nx, ny) = map_xy(*x, *y);
                *x = clean_zero(nx);
                *y = clean_zero(ny);
                *face = map_machining_side_face(*face);
                if flip_z {
                    *z = clean_zero(t - *z);
                }
            }
            Operation::VerticalDrill {
                face,
                x,
                y,
                is_through,
                ..
            } => {
                let (nx, ny) = map_xy(*x, *y);
                *x = clean_zero(nx);
                *y = clean_zero(ny);
                if flip_z && !*is_through {
                    *face = if *face == 5 { 6 } else { 5 };
                }
            }
            Operation::LamelloP14 {
                face,
                direction,
                x,
                y,
                z,
                ..
            } => {
                let (nx, ny) = map_xy(*x, *y);
                *x = clean_zero(nx);
                *y = clean_zero(ny);
                if swap_dir {
                    *direction = if *direction == 'X' { 'Y' } else { 'X' };
                }
                if (1..=4).contains(face) {
                    *face = map_machining_side_face(*face);
                    if flip_z {
                        *z = clean_zero(t - *z);
                    }
                } else if flip_z {
                    *face = if *face == 5 { 6 } else { 5 };
                    *z = if *face == 5 { t } else { 0.0 };
                }
            }
            Operation::LamelloCabineo {
                face,
                edge_face,
                x,
                y,
                drills,
                body_contour,
                collar_contour,
                ..
            } => {
                let (nx, ny) = map_xy(*x, *y);
                *x = clean_zero(nx);
                *y = clean_zero(ny);
                *edge_face = map_machining_side_face(*edge_face);
                if flip_z {
                    *face = if *face == 5 { 6 } else { 5 };
                }
                for d in drills.iter_mut() {
                    let (dx, dy) = map_xy(d.0, d.1);
                    d.0 = clean_zero(dx);
                    d.1 = clean_zero(dy);
                }
                transform_loop(body_contour);
                if !collar_contour.is_empty() {
                    transform_loop(collar_contour);
                }
            }
            Operation::Groove {
                face,
                x,
                y,
                z,
                end_x,
                end_y,
                end_z,
                tool_offset,
                mill_config,
                ..
            } => {
                let (nx, ny) = map_xy(*x, *y);
                let (nex, ney) = map_xy(*end_x, *end_y);
                *x = clean_zero(nx);
                *y = clean_zero(ny);
                *end_x = clean_zero(nex);
                *end_y = clean_zero(ney);
                if is_reflection {
                    if tool_offset == "左" {
                        *tool_offset = "右".to_string();
                    } else if tool_offset == "右" {
                        *tool_offset = "左".to_string();
                    }
                    mill_config.offset_side = match mill_config.offset_side {
                        MillOffsetSide::Left => MillOffsetSide::Right,
                        MillOffsetSide::Right => MillOffsetSide::Left,
                        other => other,
                    };
                }
                if flip_z {
                    *face = if *face == 5 { 6 } else { 5 };
                    *z = clean_zero(t - *z);
                    *end_z = clean_zero(t - *end_z);
                }
            }
            Operation::MillPocket {
                face,
                is_through,
                circle,
                contour,
                ..
            } => {
                if flip_z && !*is_through {
                    *face = if *face == 5 { 6 } else { 5 };
                }
                if let Some((cx, cy, _)) = circle.as_mut() {
                    let (ncx, ncy) = map_xy(*cx, *cy);
                    *cx = clean_zero(ncx);
                    *cy = clean_zero(ncy);
                }
                transform_loop(contour);
            }
            Operation::ContourCut {
                chain,
                entry_edge_face,
                exit_edge_face,
                scrap_poly,
                ..
            } => {
                for p in chain.iter_mut() {
                    let (nx, ny) = map_xy(p.x, p.y);
                    p.x = clean_zero(nx);
                    p.y = clean_zero(ny);
                }
                let mapped_entry = map_machining_side_face(*entry_edge_face);
                let mapped_exit = map_machining_side_face(*exit_edge_face);
                if is_reflection {
                    reverse_open_chain_after_reflection(chain);
                    *entry_edge_face = mapped_exit;
                    *exit_edge_face = mapped_entry;
                } else {
                    *entry_edge_face = mapped_entry;
                    *exit_edge_face = mapped_exit;
                }
                if !scrap_poly.is_empty() {
                    transform_loop(scrap_poly);
                }
            }
        }
    }

    if flip_z {
        panel.flipped_top_bottom = !panel.flipped_top_bottom;
    }

    recompute_panel_warnings(panel, opts);
}

/// Przelicza ostrzeżenia technologiczne po każdej zmianie orientacji lub ustawień.
pub fn recompute_panel_warnings(panel: &mut PanelProgram, opts: &ConvertOptions) {
    panel.warnings.clear();

    if panel.width < opts.min_panel_width {
        panel.warnings.push(format!(
            "BŁĄD LIMITU: Szerokość {:.1} mm < {:.1} mm (Pr90011)!",
            panel.width, opts.min_panel_width
        ));
    } else if panel.width < opts.anti_pinch_warning_width {
        panel.warnings.push(format!(
            "OSTRZEŻENIE: Szerokość {:.1} mm < {:.1} mm (alarm przytrzaśnięcia Pr90056).",
            panel.width, opts.anti_pinch_warning_width
        ));
    }

    if panel.length < 140.0 && panel.width > panel.length * 1.35 {
        panel.warnings.push(format!(
            "UWAGA: Krótki bok ({:.0} mm) od strony łap — obróć formatkę o 90°.",
            panel.length
        ));
    }

    let f6_lamello_cnt = panel
        .operations
        .iter()
        .filter(|o| matches!(o, Operation::LamelloP14 { face: 6, .. }))
        .count();
    let other_ops_cnt = panel.operations.len().saturating_sub(f6_lamello_cnt);

    if f6_lamello_cnt > 0 && other_ops_cnt == 0 {
        panel.warnings.push(
            "UWAGA: Gniazda powierzchniowe Lamello P14 są od spodu (Face 6) — obróć formatkę do góry nogami.".to_string(),
        );
    }

    let mut narrow_nut_warn = false;
    let mut y_nut_warn = false;
    let mut f6_saw_warn = false;
    let mut rabbet_at_clamps_warn = false;
    let mut f6_cabineo_warn = false;

    for op in &panel.operations {
        match *op {
            Operation::Groove {
                face,
                y,
                end_y,
                width,
                is_rabbet,
                prefer_saw,
                ..
            } => {
                // Ostrzeżenia tarczy dotyczą wyłącznie operacji oznaczonych do wykonania tarczą (prefer_saw = true).
                // Frezowanie (prefer_saw = false) może być wykonywane z obu stron (Face 5 i Face 6) oraz w obu osiach.
                if prefer_saw {
                    if !is_rabbet && width < opts.saw_blade_thickness - 0.05 {
                        narrow_nut_warn = true;
                    } else if groove_can_use_saw_width(
                        width,
                        opts.saw_blade_thickness,
                        opts.max_saw_groove_width,
                    ) {
                        if (end_y - y).abs() >= 0.05 {
                            y_nut_warn = true;
                        } else if is_rabbet && face == 5 && y <= panel.width * 0.5 {
                            rabbet_at_clamps_warn = true;
                        }
                        if face == 6 {
                            f6_saw_warn = true;
                        }
                    }
                }
            }
            Operation::LamelloCabineo { face: 6, .. } => {
                f6_cabineo_warn = true;
            }
            _ => {}
        }
    }

    if narrow_nut_warn {
        panel.warnings.push(format!(
            "UWAGA: Nuta węższa niż tarcza {:.1} mm — tarcza jej nie wykona (przełączono na frez ATC).",
            opts.saw_blade_thickness
        ));
    }
    if y_nut_warn {
        panel.warnings.push(
            "UWAGA: Nuta/wręg pod tarczę leży w osi Y — tarcza tnie wyłącznie w osi X (obróć o 90° lub przełącz na frez)."
                .to_string(),
        );
    }
    if f6_saw_warn {
        panel.warnings.push(
            "UWAGA: Nuta/wręg pod tarczę na spodzie (Face 6) — tarcza jest tylko u góry (obróć formatkę do góry nogami)."
                .to_string(),
        );
    }
    if rabbet_at_clamps_warn {
        panel.warnings.push(
            "UWAGA: Wręg pod tarczę leży od strony łap (Y=0) — łapy blokują tarczę, obróć formatkę o 180°."
                .to_string(),
        );
    }
    if f6_cabineo_warn {
        panel.warnings.push(
            "UWAGA: Lamello Cabineo na spodzie (Face 6) — obróć formatkę do góry nogami (kołnierz wymaga górnego ATC)."
                .to_string(),
        );
    }
}

/// Automatycznie dobiera optymalny obrót w osi Z (0°, +90°, 180°, −90°) przy wczytywaniu formatki.
/// Zwraca liczbę kroków `Rotate90Plus` (`0..=3`), o jaką obrócono program maszynowy względem natywnego STEPa.
pub fn auto_orient_in_z(panel: &mut PanelProgram, opts: &ConvertOptions) -> usize {
    let is_rect = is_axis_aligned_rectangle(&panel.outline, panel.length, panel.width);

    let mut candidates: Vec<(usize, PanelProgram)> = Vec::with_capacity(4);
    let mut cur = panel.clone();
    for rot_steps in 0..4usize {
        if rot_steps > 0 {
            apply_panel_transform(&mut cur, None, PanelTransform::Rotate90Plus, opts);
        }
        candidates.push((rot_steps, cur.clone()));
    }

    let best_idx = candidates
        .iter()
        .enumerate()
        .max_by_key(|(_, (rot_steps, cand))| score_z_candidate(cand, is_rect, *rot_steps, opts))
        .map(|(idx, _)| idx)
        .unwrap_or(0);

    if best_idx > 0 {
        *panel = candidates.swap_remove(best_idx).1;
    } else {
        recompute_panel_warnings(panel, opts);
    }
    best_idx
}

fn score_z_candidate(
    cand: &PanelProgram,
    is_rect: bool,
    rot_steps: usize,
    opts: &ConvertOptions,
) -> (bool, bool, bool, bool, i64, i64, i64, i64, i64) {
    let l = cand.length;
    let w = cand.width;

    let valid_min_width = w + 1e-3 >= opts.min_panel_width;
    let geom = analyze_datum_edges(&cand.outline, l, w);

    let ops_at_clamps = cand
        .operations
        .iter()
        .filter(|op| {
            matches!(
                op,
                Operation::HorizontalDrill { face: 2, .. }
                    | Operation::LamelloP14 { face: 2, .. }
                    | Operation::LamelloCabineo { edge_face: 2, .. }
            )
        })
        .count() as i64;

    // Liczba nut/wręgów kwalifikujących się na tarczę piły w osi X (także przy podziale dwustronnym _STR2)
    let saw_grooves_in_x = cand
        .operations
        .iter()
        .filter(|op| {
            if let Operation::Groove {
                face,
                y,
                end_y,
                width,
                is_rabbet,
                prefer_saw,
                ..
            } = **op
            {
                groove_uses_saw_blade(
                    if face == 6 { 5 } else { face },
                    y,
                    end_y,
                    width,
                    is_rabbet,
                    prefer_saw,
                    opts.saw_blade_thickness,
                    opts.max_saw_groove_width,
                )
            } else {
                false
            }
        })
        .count() as i64;

    // Wręg pod tarczę NIE może leżeć od strony łap zaciskowych (Y = 0) — preferujemy przeciwny bok (Y = W)!
    let saw_rabbets_at_clamps = cand
        .operations
        .iter()
        .filter(|op| {
            if let Operation::Groove {
                face,
                y,
                end_y,
                width,
                is_rabbet: true,
                prefer_saw: true,
                ..
            } = **op
            {
                groove_uses_saw_blade(
                    if face == 6 { 5 } else { face },
                    y,
                    end_y,
                    width,
                    true,
                    true,
                    opts.saw_blade_thickness,
                    opts.max_saw_groove_width,
                ) && y <= w * 0.5
            } else {
                false
            }
        })
        .count() as i64;

    let tie_break = -(rot_steps as i64);

    if is_rect {
        let is_longer_side = l + 0.5 >= w;
        (
            valid_min_width,
            is_longer_side,
            true,
            true,
            0,
            saw_grooves_in_x,
            -saw_rabbets_at_clamps,
            -ops_at_clamps,
            tie_break,
        )
    } else {
        let not_too_narrow_for_clamps = l >= 130.0 || l + 0.5 >= w;
        let straight_top_mm = (geom.longest_top_segment_len * 10.0).round() as i64;
        (
            valid_min_width,
            not_too_narrow_for_clamps && geom.clamps_supported,
            geom.square_top_right_corner,
            geom.full_unbroken_top_edge,
            straight_top_mm,
            saw_grooves_in_x,
            -saw_rabbets_at_clamps,
            -ops_at_clamps,
            tie_break,
        )
    }
}

struct DatumEdgeAnalysis {
    square_top_right_corner: bool,
    clamps_supported: bool,
    full_unbroken_top_edge: bool,
    longest_top_segment_len: f64,
}

fn analyze_datum_edges(outline: &[Point2], length: f64, _width: f64) -> DatumEdgeAnalysis {
    if outline.len() < 3 {
        return DatumEdgeAnalysis {
            square_top_right_corner: true,
            clamps_supported: true,
            full_unbroken_top_edge: true,
            longest_top_segment_len: length,
        };
    }

    const TOL: f64 = 0.6;
    let mut top_intervals: Vec<(f64, f64)> = Vec::new();
    let mut right_intervals: Vec<(f64, f64)> = Vec::new();

    let poly = tessellate_loop(outline, 10.0);
    let n = poly.len();
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        if a[1].abs() <= TOL && b[1].abs() <= TOL && (a[0] - b[0]).abs() > 1e-3 {
            top_intervals.push((a[0].min(b[0]), a[0].max(b[0])));
        }
        if a[0].abs() <= TOL && b[0].abs() <= TOL && (a[1] - b[1]).abs() > 1e-3 {
            right_intervals.push((a[1].min(b[1]), a[1].max(b[1])));
        }
    }

    let merged_top = merge_1d_intervals(top_intervals);
    let merged_right = merge_1d_intervals(right_intervals);

    let longest_top = merged_top
        .iter()
        .map(|(x0, x1)| x1 - x0)
        .fold(0.0_f64, f64::max);

    let full_unbroken_top = merged_top.len() == 1
        && merged_top[0].0 <= TOL + 0.5
        && (length - merged_top[0].1) <= TOL + 0.5;

    let min_ref = 25.0_f64.min(length * 0.4);
    let top_touches_origin = merged_top
        .iter()
        .any(|&(x0, x1)| x0 <= TOL + 0.5 && x1 >= min_ref);
    let right_touches_origin = merged_right
        .iter()
        .any(|&(y0, y1)| y0 <= TOL + 0.5 && y1 >= 18.0);
    let square_top_right = top_touches_origin && right_touches_origin;

    let c1 = length * 0.20;
    let c2 = length * 0.80;
    let clamp1_ok = merged_top
        .iter()
        .any(|&(x0, x1)| x0 <= c1 + 10.0 && x1 >= c1 - 10.0 && (x1 - x0) >= 35.0);
    let clamp2_ok = merged_top
        .iter()
        .any(|&(x0, x1)| x0 <= c2 + 10.0 && x1 >= c2 - 10.0 && (x1 - x0) >= 35.0);

    DatumEdgeAnalysis {
        square_top_right_corner: square_top_right,
        clamps_supported: clamp1_ok && clamp2_ok,
        full_unbroken_top_edge: full_unbroken_top,
        longest_top_segment_len: longest_top,
    }
}

fn merge_1d_intervals(mut ivs: Vec<(f64, f64)>) -> Vec<(f64, f64)> {
    if ivs.is_empty() {
        return ivs;
    }
    ivs.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut out = vec![ivs[0]];
    for (a, b) in ivs.into_iter().skip(1) {
        let last = out.last_mut().unwrap();
        if a <= last.1 + 1.0 {
            last.1 = last.1.max(b);
        } else {
            out.push((a, b));
        }
    }
    out
}

fn is_axis_aligned_rectangle(outline: &[Point2], length: f64, width: f64) -> bool {
    if outline.is_empty() {
        return true;
    }
    if outline
        .iter()
        .any(|p| p.bulge.abs() > 1e-5 || p.radius2.unwrap_or(0.0).abs() > 0.05)
    {
        return false;
    }
    let a = analyze_datum_edges(outline, length, width);
    if !a.full_unbroken_top_edge || !a.square_top_right_corner {
        return false;
    }
    const TOL: f64 = 0.6;
    let mut bot = Vec::new();
    let mut left = Vec::new();
    let mut right = Vec::new();
    let n = outline.len();
    for i in 0..n {
        let p = outline[i];
        let q = outline[(i + 1) % n];
        let on_box = p.x.abs() <= TOL
            || (p.x - length).abs() <= TOL
            || p.y.abs() <= TOL
            || (p.y - width).abs() <= TOL;
        if !on_box {
            return false;
        }
        if (p.y - width).abs() <= TOL && (q.y - width).abs() <= TOL && (p.x - q.x).abs() > 1e-3 {
            bot.push((p.x.min(q.x), p.x.max(q.x)));
        }
        if (p.x - length).abs() <= TOL && (q.x - length).abs() <= TOL && (p.y - q.y).abs() > 1e-3 {
            left.push((p.y.min(q.y), p.y.max(q.y)));
        }
        if p.x.abs() <= TOL && q.x.abs() <= TOL && (p.y - q.y).abs() > 1e-3 {
            right.push((p.y.min(q.y), p.y.max(q.y)));
        }
    }
    let m_bot = merge_1d_intervals(bot);
    let m_left = merge_1d_intervals(left);
    let m_right = merge_1d_intervals(right);

    m_bot.len() == 1
        && (m_bot[0].1 - m_bot[0].0 - length).abs() <= 1.2
        && m_left.len() == 1
        && (m_left[0].1 - m_left[0].0 - width).abs() <= 1.2
        && m_right.len() == 1
        && (m_right[0].1 - m_right[0].0 - width).abs() <= 1.2
}

fn clean_zero(v: f64) -> f64 {
    if v.abs() < 1e-7 { 0.0 } else { v }
}

/// Pojedyncze przejście obróbcze SCX dla wiertarki Nanxing (1 lub 2 przejścia przy dwustronnym Lamello P14).
#[derive(Debug, Clone)]
pub struct ScxProgramPass {
    pub file_suffix: &'static str,
    pub scx_program: PanelProgram,
    pub ghost_operations: Vec<Operation>,
    pub is_second_side_pass: bool,
}

pub fn op_needs_top_head_from_f6(op: &Operation, saw_thickness: f64, max_saw_width: f64) -> bool {
    match *op {
        Operation::LamelloP14 { face: 6, .. } => true,
        Operation::LamelloCabineo {
            face: 6,
            collar_depth: Some(cd),
            ..
        } => cd > 0.05,
        Operation::Groove {
            face: 6,
            y,
            end_y,
            width,
            prefer_saw: true,
            ..
        } => (end_y - y).abs() < 0.05 && groove_can_use_saw_width(width, saw_thickness, max_saw_width),
        _ => false,
    }
}

fn op_is_top_head_locked_on_f5(op: &Operation, saw_thickness: f64, max_saw_width: f64) -> bool {
    match *op {
        Operation::LamelloP14 { face: 5, .. } => true,
        Operation::LamelloCabineo {
            face: 5,
            collar_depth: Some(cd),
            ..
        } => cd > 0.05,
        Operation::Groove {
            face: 5,
            y,
            end_y,
            width,
            prefer_saw: true,
            ..
        } => (end_y - y).abs() < 0.05 && groove_can_use_saw_width(width, saw_thickness, max_saw_width),
        _ => false,
    }
}

/// Jeśli na spodzie (Face 6) znajduje się nutowanie/wręg wybrane pod tarczę (albo Lamello P14),
/// a na górze (Face 5) nie ma żadnych operacji wymagających górnego agregatu, automatycznie obraca
/// formatkę do góry nogami, aby tarcza zawsze cięła od góry (Face 5). Dodatkowo, jeśli wręg pod tarczę
/// leży od strony łap (Y=0), obraca formatkę o 180° na przeciwny bok (Y=W).
/// Zwraca listę wykonanych transformacji (pustą, jeśli nic nie zmieniono).
pub fn ensure_saw_grooves_on_top_with_steps(
    panel: &mut PanelProgram,
    mut edge_manual: Option<&mut [bool; 4]>,
    opts: &ConvertOptions,
) -> Vec<PanelTransform> {
    let mut applied: Vec<PanelTransform> = Vec::new();

    let f6_top_req = panel
        .operations
        .iter()
        .any(|o| op_needs_top_head_from_f6(o, opts.saw_blade_thickness, opts.max_saw_groove_width));
    let f5_top_req = panel.operations.iter().any(|o| {
        op_is_top_head_locked_on_f5(o, opts.saw_blade_thickness, opts.max_saw_groove_width)
    });

    if f6_top_req && !f5_top_req {
        if panel.length + 1e-6 >= panel.width {
            apply_panel_transform(panel, edge_manual.as_deref_mut(), PanelTransform::FlipUpsideDown, opts);
            push_simplified_transform(&mut applied, PanelTransform::FlipUpsideDown);
        } else {
            apply_panel_transform(panel, edge_manual.as_deref_mut(), PanelTransform::FlipUpsideDown, opts);
            apply_panel_transform(panel, edge_manual.as_deref_mut(), PanelTransform::Rotate90Plus, opts);
            apply_panel_transform(panel, edge_manual.as_deref_mut(), PanelTransform::Rotate90Plus, opts);
            push_simplified_transform(&mut applied, PanelTransform::FlipUpsideDown);
            push_simplified_transform(&mut applied, PanelTransform::Rotate90Plus);
            push_simplified_transform(&mut applied, PanelTransform::Rotate90Plus);
        }
    }

    // Jeśli wręg pod tarczę na Face 5 leży od strony łap (Y=0), a na przeciwnej krawędzi (Y=W) nie ma wręgu,
    // obróć formatkę o 180°, żeby łapy nie blokowały tarczy.
    let rabbet_at_clamps = panel.operations.iter().any(|o| {
        if let Operation::Groove {
            face: 5,
            y,
            end_y,
            width,
            is_rabbet: true,
            prefer_saw: true,
            ..
        } = *o
        {
            groove_uses_saw_blade(
                5,
                y,
                end_y,
                width,
                true,
                true,
                opts.saw_blade_thickness,
                opts.max_saw_groove_width,
            ) && y <= panel.width * 0.5
        } else {
            false
        }
    });
    let rabbet_opposite_clamps = panel.operations.iter().any(|o| {
        if let Operation::Groove {
            face: 5,
            y,
            end_y,
            width,
            is_rabbet: true,
            prefer_saw: true,
            ..
        } = *o
        {
            groove_uses_saw_blade(
                5,
                y,
                end_y,
                width,
                true,
                true,
                opts.saw_blade_thickness,
                opts.max_saw_groove_width,
            ) && y > panel.width * 0.5
        } else {
            false
        }
    });

    if rabbet_at_clamps && !rabbet_opposite_clamps {
        apply_panel_transform(panel, edge_manual.as_deref_mut(), PanelTransform::Rotate90Plus, opts);
        apply_panel_transform(panel, edge_manual, PanelTransform::Rotate90Plus, opts);
        push_simplified_transform(&mut applied, PanelTransform::Rotate90Plus);
        push_simplified_transform(&mut applied, PanelTransform::Rotate90Plus);
    }

    applied
}

/// Wersja skrócona zwracająca `true`, jeśli formatka została automatycznie obrócona.
pub fn ensure_saw_grooves_on_top(
    panel: &mut PanelProgram,
    edge_manual: Option<&mut [bool; 4]>,
    opts: &ConvertOptions,
) -> bool {
    !ensure_saw_grooves_on_top_with_steps(panel, edge_manual, opts).is_empty()
}

pub fn has_dual_scx_passes(panel: &PanelProgram) -> bool {
    has_dual_scx_passes_with_saw(panel, 4.0, 12.0)
}

pub fn has_dual_scx_passes_with_saw(
    panel: &PanelProgram,
    saw_thickness: f64,
    max_saw_width: f64,
) -> bool {
    let f6_top_only = panel
        .operations
        .iter()
        .filter(|o| op_needs_top_head_from_f6(o, saw_thickness, max_saw_width))
        .count();
    let other_ops = panel.operations.len().saturating_sub(f6_top_only);
    f6_top_only > 0 && other_ops > 0
}

pub fn flip_around_longer_edge(panel: &mut PanelProgram, opts: &ConvertOptions) {
    if panel.length + 1e-6 >= panel.width {
        apply_panel_transform(panel, None, PanelTransform::FlipUpsideDown, opts);
    } else {
        apply_panel_transform(panel, None, PanelTransform::FlipUpsideDown, opts);
        apply_panel_transform(panel, None, PanelTransform::Rotate90Plus, opts);
        apply_panel_transform(panel, None, PanelTransform::Rotate90Plus, opts);
    }
}

pub fn build_scx_passes(panel: &PanelProgram, opts: &ConvertOptions) -> Vec<ScxProgramPass> {
    if !has_dual_scx_passes_with_saw(panel, opts.saw_blade_thickness, opts.max_saw_groove_width) {
        return vec![ScxProgramPass {
            file_suffix: "",
            scx_program: panel.clone(),
            ghost_operations: Vec::new(),
            is_second_side_pass: false,
        }];
    }

    let mut pass1_prog = panel.clone();
    let mut pass1_ops = Vec::with_capacity(panel.operations.len());
    let mut pass1_ghosts = Vec::new();
    let mut is_second_pass_op = Vec::with_capacity(panel.operations.len());

    for op in &panel.operations {
        if op_needs_top_head_from_f6(op, opts.saw_blade_thickness, opts.max_saw_groove_width) {
            pass1_ghosts.push(op.clone());
            is_second_pass_op.push(true);
        } else {
            pass1_ops.push(op.clone());
            is_second_pass_op.push(false);
        }
    }
    pass1_prog.operations = pass1_ops;
    recompute_panel_warnings(&mut pass1_prog, opts);

    let mut flipped_full = panel.clone();
    flip_around_longer_edge(&mut flipped_full, opts);
    flipped_full.id = format!("{}_2", panel.id);
    flipped_full.name = format!("{}_STR2", panel.name);

    let mut pass2_ops = Vec::new();
    let mut pass2_ghosts = Vec::new();
    for (op, &for_pass2) in flipped_full
        .operations
        .iter()
        .zip(is_second_pass_op.iter())
    {
        if for_pass2 {
            pass2_ops.push(op.clone());
        } else {
            pass2_ghosts.push(op.clone());
        }
    }

    let mut pass2_prog = flipped_full;
    pass2_prog.operations = pass2_ops;
    recompute_panel_warnings(&mut pass2_prog, opts);

    vec![
        ScxProgramPass {
            file_suffix: "",
            scx_program: pass1_prog,
            ghost_operations: pass1_ghosts,
            is_second_side_pass: false,
        },
        ScxProgramPass {
            file_suffix: "_STR2",
            scx_program: pass2_prog,
            ghost_operations: pass2_ghosts,
            is_second_side_pass: true,
        },
    ]
}
