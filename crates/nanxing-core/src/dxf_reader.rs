use std::collections::HashMap;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::dxf_writer::{
    ACI_CABINEO, ACI_CYAN, ACI_GABARYT, ACI_GREEN, ACI_LAMELLO_EDGE, ACI_LAMELLO_FACE, ACI_MAGENTA,
    ACI_NUTOWANIE, ACI_RED, ACI_YELLOW, DxfEntity, DxfLayerDef, DxfScene, DxfVertex,
    tessellate_dxf_open_polyline, tessellate_dxf_polyline, transform_dxf_entity,
};
use crate::model::GrainDirection;

#[derive(Debug, Clone)]
pub struct ImportedDxfPart {
    pub name: String,
    pub scene: DxfScene,
    pub outer_contour: Vec<[f64; 2]>,
    pub inner_holes: Vec<Vec<[f64; 2]>>,
    pub detected_grain: GrainDirection,
    pub has_asymmetric_ops: bool,
}

#[derive(Debug, Clone)]
struct RawSegment {
    layer: String,
    color_aci: Option<i32>,
    dashed: bool,
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    bulge: f64,
}

pub fn load_dxf_part_from_path(path: &Path) -> Result<ImportedDxfPart> {
    let raw_bytes =
        fs::read(path).with_context(|| format!("Nie można odczytać pliku DXF: {}", path.display()))?;
    let text = String::from_utf8_lossy(&raw_bytes);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Formatka_DXF")
        .to_string();
    parse_dxf_part_str(&text, &stem)
}

pub fn parse_dxf_part_str(text: &str, name: &str) -> Result<ImportedDxfPart> {
    let lines: Vec<&str> = text.lines().collect();
    let mut pairs: Vec<(i32, &str)> = Vec::with_capacity(lines.len() / 2);
    let mut idx = 0usize;
    while idx + 1 < lines.len() {
        let code_str = lines[idx].trim();
        let val_str = lines[idx + 1].trim();
        if let Ok(code) = code_str.parse::<i32>() {
            pairs.push((code, val_str));
            idx += 2;
        } else {
            idx += 1;
        }
    }

    if pairs.is_empty() {
        bail!("Plik DXF '{}' jest pusty lub ma nieprawidłowy format tekstowy", name);
    }

    let mut layers_map: HashMap<String, i32> = HashMap::new();
    let mut layers_order: Vec<DxfLayerDef> = Vec::new();
    let mut entities: Vec<DxfEntity> = Vec::new();
    let mut loose_segments: Vec<RawSegment> = Vec::new();

    let mut section = "";
    let mut i = 0usize;
    while i < pairs.len() {
        let (code, val) = pairs[i];
        if code == 0 && val.eq_ignore_ascii_case("SECTION") {
            if i + 1 < pairs.len() && pairs[i + 1].0 == 2 {
                section = pairs[i + 1].1;
                i += 2;
                continue;
            }
        } else if code == 0 && val.eq_ignore_ascii_case("ENDSEC") {
            section = "";
            i += 1;
            continue;
        }

        if section.eq_ignore_ascii_case("TABLES") {
            if code == 0 && val.eq_ignore_ascii_case("LAYER") {
                i += 1;
                let mut l_name = String::new();
                let mut l_aci: Option<i32> = None;
                while i < pairs.len() && pairs[i].0 != 0 {
                    match pairs[i].0 {
                        2 => l_name = pairs[i].1.to_string(),
                        62 => {
                            if let Ok(c) = pairs[i].1.parse::<i32>() {
                                l_aci = Some(c.abs());
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                if !l_name.is_empty() && !l_name.eq_ignore_ascii_case("0") {
                    let key = l_name.to_ascii_uppercase();
                    let aci = l_aci.unwrap_or_else(|| default_aci_for_layer(&l_name));
                    if !layers_map.contains_key(&key) {
                        layers_map.insert(key, aci);
                        layers_order.push(DxfLayerDef {
                            name: l_name,
                            color_aci: aci,
                        });
                    }
                }
                continue;
            }
            i += 1;
            continue;
        }

        if section.eq_ignore_ascii_case("ENTITIES") || section.is_empty() {
            if code == 0 {
                let etype = val.to_ascii_uppercase();
                match etype.as_str() {
                    "LWPOLYLINE" => {
                        i += 1;
                        let mut layer = "0".to_string();
                        let mut color_aci: Option<i32> = None;
                        let mut dashed = false;
                        let mut flags = 0i32;
                        let mut verts: Vec<DxfVertex> = Vec::new();
                        let mut pending_x: Option<f64> = None;

                        while i < pairs.len() && pairs[i].0 != 0 {
                            let (c, v) = pairs[i];
                            match c {
                                8 => layer = v.to_string(),
                                62 => color_aci = v.parse::<i32>().ok().map(i32::abs),
                                6 => dashed = v.to_ascii_uppercase().contains("DASH"),
                                70 => flags = v.parse::<i32>().unwrap_or(0),
                                10 => {
                                    if let Ok(x) = v.parse::<f64>() {
                                        pending_x = Some(x);
                                    }
                                }
                                20 => {
                                    if let (Some(x), Ok(y)) = (pending_x.take(), v.parse::<f64>()) {
                                        verts.push(DxfVertex::plain(x, y));
                                    }
                                }
                                42 => {
                                    if let (Some(last), Ok(b)) = (verts.last_mut(), v.parse::<f64>()) {
                                        last.bulge = b;
                                    }
                                }
                                _ => {}
                            }
                            i += 1;
                        }
                        push_parsed_polyline(
                            &mut entities,
                            layer,
                            color_aci,
                            dashed,
                            (flags & 1) != 0,
                            verts,
                        );
                        continue;
                    }
                    "POLYLINE" => {
                        i += 1;
                        let mut layer = "0".to_string();
                        let mut color_aci: Option<i32> = None;
                        let mut dashed = false;
                        let mut flags = 0i32;
                        while i < pairs.len() && pairs[i].0 != 0 {
                            let (c, v) = pairs[i];
                            match c {
                                8 => layer = v.to_string(),
                                62 => color_aci = v.parse::<i32>().ok().map(i32::abs),
                                6 => dashed = v.to_ascii_uppercase().contains("DASH"),
                                70 => flags = v.parse::<i32>().unwrap_or(0),
                                _ => {}
                            }
                            i += 1;
                        }
                        let mut verts: Vec<DxfVertex> = Vec::new();
                        while i < pairs.len() {
                            if pairs[i].0 == 0 {
                                let sub = pairs[i].1.to_ascii_uppercase();
                                if sub == "SEQEND" {
                                    i += 1;
                                    while i < pairs.len() && pairs[i].0 != 0 {
                                        i += 1;
                                    }
                                    break;
                                } else if sub == "VERTEX" {
                                    i += 1;
                                    let mut vx = 0.0_f64;
                                    let mut vy = 0.0_f64;
                                    let mut vb = 0.0_f64;
                                    let mut vflags = 0i32;
                                    let mut has_xy = false;
                                    while i < pairs.len() && pairs[i].0 != 0 {
                                        match pairs[i].0 {
                                            10 => {
                                                if let Ok(n) = pairs[i].1.parse::<f64>() {
                                                    vx = n;
                                                    has_xy = true;
                                                }
                                            }
                                            20 => {
                                                if let Ok(n) = pairs[i].1.parse::<f64>() {
                                                    vy = n;
                                                }
                                            }
                                            42 => {
                                                if let Ok(n) = pairs[i].1.parse::<f64>() {
                                                    vb = n;
                                                }
                                            }
                                            70 => vflags = pairs[i].1.parse::<i32>().unwrap_or(0),
                                            _ => {}
                                        }
                                        i += 1;
                                    }
                                    if has_xy && (vflags & 16) == 0 {
                                        verts.push(DxfVertex::with_bulge(vx, vy, vb));
                                    }
                                    continue;
                                } else {
                                    break;
                                }
                            }
                            i += 1;
                        }
                        push_parsed_polyline(
                            &mut entities,
                            layer,
                            color_aci,
                            dashed,
                            (flags & 1) != 0,
                            verts,
                        );
                        continue;
                    }
                    "CIRCLE" => {
                        i += 1;
                        let mut layer = "0".to_string();
                        let mut color_aci: Option<i32> = None;
                        let mut dashed = false;
                        let mut cx = 0.0_f64;
                        let mut cy = 0.0_f64;
                        let mut r = 0.0_f64;
                        while i < pairs.len() && pairs[i].0 != 0 {
                            match pairs[i].0 {
                                8 => layer = pairs[i].1.to_string(),
                                62 => color_aci = pairs[i].1.parse::<i32>().ok().map(i32::abs),
                                6 => dashed = pairs[i].1.to_ascii_uppercase().contains("DASH"),
                                10 => cx = pairs[i].1.parse::<f64>().unwrap_or(0.0),
                                20 => cy = pairs[i].1.parse::<f64>().unwrap_or(0.0),
                                40 => r = pairs[i].1.parse::<f64>().unwrap_or(0.0),
                                _ => {}
                            }
                            i += 1;
                        }
                        if r > 0.01 {
                            entities.push(DxfEntity::Circle {
                                layer,
                                color_aci,
                                linetype: if dashed { Some("DASHED") } else { None },
                                cx,
                                cy,
                                radius: r,
                            });
                        }
                        continue;
                    }
                    "LINE" => {
                        i += 1;
                        let mut layer = "0".to_string();
                        let mut color_aci: Option<i32> = None;
                        let mut dashed = false;
                        let mut x1 = 0.0_f64;
                        let mut y1 = 0.0_f64;
                        let mut x2 = 0.0_f64;
                        let mut y2 = 0.0_f64;
                        while i < pairs.len() && pairs[i].0 != 0 {
                            match pairs[i].0 {
                                8 => layer = pairs[i].1.to_string(),
                                62 => color_aci = pairs[i].1.parse::<i32>().ok().map(i32::abs),
                                6 => dashed = pairs[i].1.to_ascii_uppercase().contains("DASH"),
                                10 => x1 = pairs[i].1.parse::<f64>().unwrap_or(0.0),
                                20 => y1 = pairs[i].1.parse::<f64>().unwrap_or(0.0),
                                11 => x2 = pairs[i].1.parse::<f64>().unwrap_or(0.0),
                                21 => y2 = pairs[i].1.parse::<f64>().unwrap_or(0.0),
                                _ => {}
                            }
                            i += 1;
                        }
                        if (x2 - x1).hypot(y2 - y1) > 1e-4 {
                            loose_segments.push(RawSegment {
                                layer,
                                color_aci,
                                dashed,
                                x1,
                                y1,
                                x2,
                                y2,
                                bulge: 0.0,
                            });
                        }
                        continue;
                    }
                    "ARC" => {
                        i += 1;
                        let mut layer = "0".to_string();
                        let mut color_aci: Option<i32> = None;
                        let mut dashed = false;
                        let mut cx = 0.0_f64;
                        let mut cy = 0.0_f64;
                        let mut r = 0.0_f64;
                        let mut a0_deg = 0.0_f64;
                        let mut a1_deg = 0.0_f64;
                        while i < pairs.len() && pairs[i].0 != 0 {
                            match pairs[i].0 {
                                8 => layer = pairs[i].1.to_string(),
                                62 => color_aci = pairs[i].1.parse::<i32>().ok().map(i32::abs),
                                6 => dashed = pairs[i].1.to_ascii_uppercase().contains("DASH"),
                                10 => cx = pairs[i].1.parse::<f64>().unwrap_or(0.0),
                                20 => cy = pairs[i].1.parse::<f64>().unwrap_or(0.0),
                                40 => r = pairs[i].1.parse::<f64>().unwrap_or(0.0),
                                50 => a0_deg = pairs[i].1.parse::<f64>().unwrap_or(0.0),
                                51 => a1_deg = pairs[i].1.parse::<f64>().unwrap_or(0.0),
                                _ => {}
                            }
                            i += 1;
                        }
                        if r > 0.01 {
                            let mut sweep_deg = (a1_deg - a0_deg).rem_euclid(360.0);
                            if sweep_deg <= 1e-4 {
                                sweep_deg = 360.0;
                            }
                            if sweep_deg >= 359.99 {
                                entities.push(DxfEntity::Circle {
                                    layer,
                                    color_aci,
                                    linetype: if dashed { Some("DASHED") } else { None },
                                    cx,
                                    cy,
                                    radius: r,
                                });
                            } else {
                                let a0 = a0_deg.to_radians();
                                let a1 = (a0_deg + sweep_deg).to_radians();
                                let x1 = cx + r * a0.cos();
                                let y1 = cy + r * a0.sin();
                                let x2 = cx + r * a1.cos();
                                let y2 = cy + r * a1.sin();
                                let bulge = (sweep_deg.to_radians() * 0.25).tan();
                                loose_segments.push(RawSegment {
                                    layer,
                                    color_aci,
                                    dashed,
                                    x1,
                                    y1,
                                    x2,
                                    y2,
                                    bulge,
                                });
                            }
                        }
                        continue;
                    }
                    _ => {}
                }
            }
        }
        i += 1;
    }

    if !loose_segments.is_empty() {
        stitch_segments_into_entities(loose_segments, &mut entities);
    }

    if entities.is_empty() {
        bail!(
            "Nie znaleziono obsługiwanych encji 2D (POLYLINE / LWPOLYLINE / LINE / ARC / CIRCLE) w pliku '{}'",
            name
        );
    }

    // Upewnij się, że każda warstwa encji istnieje w tablicy warstw
    for ent in &entities {
        let l_name = ent.layer();
        if !l_name.is_empty() && !l_name.eq_ignore_ascii_case("0") {
            let key = l_name.to_ascii_uppercase();
            if !layers_map.contains_key(&key) {
                let aci = ent.color_aci().unwrap_or_else(|| default_aci_for_layer(l_name));
                layers_map.insert(key, aci);
                layers_order.push(DxfLayerDef {
                    name: l_name.to_string(),
                    color_aci: aci,
                });
            }
        }
    }

    // Wybór konturu zewnętrznego formatki
    let raw_outer = select_outer_contour(&entities)?;
    let (min_x, min_y, max_x, max_y) = poly_bbox(&raw_outer);
    let width_x = (max_x - min_x).max(1.0);
    let height_y = (max_y - min_y).max(1.0);

    // Przesunięcie całej sceny i konturu tak, aby lewy dolny róg konturu leżał w (0, 0)
    let shift_entities: Vec<DxfEntity> = entities
        .iter()
        .map(|e| transform_dxf_entity(e, 0.0, -min_x, -min_y))
        .collect();
    let outer_contour: Vec<[f64; 2]> = raw_outer
        .into_iter()
        .map(|p| [p[0] - min_x, p[1] - min_y])
        .collect();

    let detected_grain = detect_grain_from_entities(&shift_entities);
    let inner_holes = extract_through_holes(&shift_entities, &outer_contour);
    let has_asymmetric_ops = detect_asymmetric_ops(&shift_entities);

    Ok(ImportedDxfPart {
        name: name.to_string(),
        scene: DxfScene {
            width_x,
            height_y,
            layers: layers_order,
            entities: shift_entities,
        },
        outer_contour,
        inner_holes,
        detected_grain,
        has_asymmetric_ops,
    })
}

fn push_parsed_polyline(
    entities: &mut Vec<DxfEntity>,
    layer: String,
    color_aci: Option<i32>,
    dashed: bool,
    mut closed: bool,
    mut verts: Vec<DxfVertex>,
) {
    if verts.len() < 2 {
        return;
    }
    if verts.len() >= 3 {
        let first = verts[0];
        let last = verts[verts.len() - 1];
        if (first.x - last.x).hypot(first.y - last.y) <= 1e-3 && last.bulge.abs() <= 1e-6 {
            closed = true;
            verts.pop();
        }
    }
    if verts.len() < 2 {
        return;
    }
    let linetype = if dashed { Some("DASHED") } else { None };
    if closed {
        entities.push(DxfEntity::ClosedPolyline {
            layer,
            color_aci,
            linetype,
            vertices: verts,
        });
    } else {
        entities.push(DxfEntity::OpenPolyline {
            layer,
            color_aci,
            linetype,
            vertices: verts,
        });
    }
}

fn stitch_segments_into_entities(segments: Vec<RawSegment>, out: &mut Vec<DxfEntity>) {
    const SNAP_TOL: f64 = 0.05;
    let mut used = vec![false; segments.len()];

    for start_idx in 0..segments.len() {
        if used[start_idx] {
            continue;
        }
        used[start_idx] = true;
        let seed = &segments[start_idx];
        let layer = seed.layer.clone();
        let color_aci = seed.color_aci;
        let dashed = seed.dashed;

        let mut chain_verts = vec![DxfVertex::with_bulge(seed.x1, seed.y1, seed.bulge)];
        let mut cur_end = (seed.x2, seed.y2);

        loop {
            let mut found: Option<(usize, bool)> = None;
            let mut best_d = SNAP_TOL;
            for (j, cand) in segments.iter().enumerate() {
                if used[j]
                    || !cand.layer.eq_ignore_ascii_case(&layer)
                    || cand.dashed != dashed
                {
                    continue;
                }
                let d_fwd = (cand.x1 - cur_end.0).hypot(cand.y1 - cur_end.1);
                if d_fwd <= best_d {
                    best_d = d_fwd;
                    found = Some((j, false));
                }
                let d_rev = (cand.x2 - cur_end.0).hypot(cand.y2 - cur_end.1);
                if d_rev <= best_d {
                    best_d = d_rev;
                    found = Some((j, true));
                }
            }

            if let Some((j, rev)) = found {
                used[j] = true;
                let s = &segments[j];
                if !rev {
                    chain_verts.push(DxfVertex::with_bulge(s.x1, s.y1, s.bulge));
                    cur_end = (s.x2, s.y2);
                } else {
                    chain_verts.push(DxfVertex::with_bulge(s.x2, s.y2, -s.bulge));
                    cur_end = (s.x1, s.y1);
                }
            } else {
                break;
            }
        }

        let start_pt = (chain_verts[0].x, chain_verts[0].y);
        let closed =
            chain_verts.len() >= 2 && (cur_end.0 - start_pt.0).hypot(cur_end.1 - start_pt.1) <= SNAP_TOL;
        let linetype = if dashed { Some("DASHED") } else { None };
        if closed {
            out.push(DxfEntity::ClosedPolyline {
                layer,
                color_aci,
                linetype,
                vertices: chain_verts,
            });
        } else {
            chain_verts.push(DxfVertex::plain(cur_end.0, cur_end.1));
            out.push(DxfEntity::OpenPolyline {
                layer,
                color_aci,
                linetype,
                vertices: chain_verts,
            });
        }
    }
}

fn select_outer_contour(entities: &[DxfEntity]) -> Result<Vec<[f64; 2]>> {
    let mut preferred_best: Option<(f64, Vec<[f64; 2]>)> = None;
    let mut non_gabaryt_best: Option<(f64, Vec<[f64; 2]>)> = None;
    let mut any_closed_best: Option<(f64, Vec<[f64; 2]>)> = None;

    let mut all_min_x = f64::INFINITY;
    let mut all_min_y = f64::INFINITY;
    let mut all_max_x = f64::NEG_INFINITY;
    let mut all_max_y = f64::NEG_INFINITY;

    for ent in entities {
        let lyr_up = ent.layer().trim().to_ascii_uppercase();
        let closed_poly_opt: Option<Vec<[f64; 2]>> = match ent {
            DxfEntity::ClosedPolyline { vertices, .. } => {
                let p = tessellate_dxf_polyline(vertices, 6.0);
                for q in &p {
                    all_min_x = all_min_x.min(q[0]);
                    all_min_y = all_min_y.min(q[1]);
                    all_max_x = all_max_x.max(q[0]);
                    all_max_y = all_max_y.max(q[1]);
                }
                (p.len() >= 3).then_some(p)
            }
            DxfEntity::OpenPolyline { vertices, .. } => {
                let p = tessellate_dxf_open_polyline(vertices, 8.0);
                for q in &p {
                    all_min_x = all_min_x.min(q[0]);
                    all_min_y = all_min_y.min(q[1]);
                    all_max_x = all_max_x.max(q[0]);
                    all_max_y = all_max_y.max(q[1]);
                }
                None
            }
            DxfEntity::Circle { cx, cy, radius, .. } => {
                all_min_x = all_min_x.min(cx - radius);
                all_min_y = all_min_y.min(cy - radius);
                all_max_x = all_max_x.max(cx + radius);
                all_max_y = all_max_y.max(cy + radius);
                let c_verts = make_circle_dxf_vertices(*cx, *cy, *radius);
                let p = tessellate_dxf_polyline(&c_verts, 6.0);
                (p.len() >= 3).then_some(p)
            }
        };

        if let Some(poly) = closed_poly_opt {
            let area = polygon_unsigned_area(&poly);
            if area <= 1.0 {
                continue;
            }
            if is_contour_layer_name(&lyr_up)
                && preferred_best.as_ref().is_none_or(|(best_a, _)| area > *best_a)
            {
                preferred_best = Some((area, poly.clone()));
            }
            if !is_auxiliary_layer_name(&lyr_up)
                && non_gabaryt_best
                    .as_ref()
                    .is_none_or(|(best_a, _)| area > *best_a)
            {
                non_gabaryt_best = Some((area, poly.clone()));
            }
            if any_closed_best
                .as_ref()
                .is_none_or(|(best_a, _)| area > *best_a)
            {
                any_closed_best = Some((area, poly));
            }
        }
    }

    if let Some((_, poly)) = preferred_best {
        return Ok(poly);
    }

    let bbox_area = ((all_max_x - all_min_x).max(0.0)) * ((all_max_y - all_min_y).max(0.0));
    let total_w = (all_max_x - all_min_x).max(1.0);
    let total_h = (all_max_y - all_min_y).max(1.0);
    if let Some((area, poly)) = non_gabaryt_best {
        let (px0, py0, px1, py1) = poly_bbox(&poly);
        let spans_most_of_part = (px1 - px0) >= total_w * 0.7 && (py1 - py0) >= total_h * 0.7;
        if bbox_area <= 1.0 || spans_most_of_part || area >= bbox_area * 0.05 {
            return Ok(poly);
        }
    }

    if let Some((area, poly)) = any_closed_best {
        let (px0, py0, px1, py1) = poly_bbox(&poly);
        let spans_most_of_part = (px1 - px0) >= total_w * 0.7 && (py1 - py0) >= total_h * 0.7;
        if bbox_area <= 1.0 || spans_most_of_part || area >= bbox_area * 0.05 {
            return Ok(poly);
        }
    }

    if all_min_x.is_finite() && all_max_x > all_min_x + 0.5 && all_max_y > all_min_y + 0.5 {
        return Ok(vec![
            [all_min_x, all_min_y],
            [all_max_x, all_min_y],
            [all_max_x, all_max_y],
            [all_min_x, all_max_y],
        ]);
    }

    bail!("Nie udało się wyznaczyć obrysu zewnętrznego formatki z pliku DXF")
}

fn is_contour_layer_name(up: &str) -> bool {
    matches!(
        up,
        "KONTUR"
            | "ROZKROJ"
            | "ROZKRÓJ"
            | "OUTLINE"
            | "CONTOUR"
            | "CUT"
            | "BORDER"
            | "OBRYS"
            | "FORMATKA"
            | "CIECIE_ZEWN"
            | "CIĘCIE_ZEWN"
            | "OUTER"
            | "EXTERIOR"
            | "PERIMETER"
    )
}

fn is_auxiliary_layer_name(up: &str) -> bool {
    up == "GABARYT"
        || up == "STRZALKA"
        || up.starts_with("WIERCENIE")
        || up.starts_with("LAMELLO")
        || up.starts_with("CABINEO")
        || up.starts_with("NUTOWANIE")
}

fn detect_grain_from_entities(entities: &[DxfEntity]) -> GrainDirection {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut found = false;

    for ent in entities {
        let up = ent.layer().trim().to_ascii_uppercase();
        if up == "STRZALKA" || up == "GRAIN" || up == "USLOJENIE" {
            match ent {
                DxfEntity::ClosedPolyline { vertices, .. }
                | DxfEntity::OpenPolyline { vertices, .. } => {
                    for v in vertices {
                        min_x = min_x.min(v.x);
                        min_y = min_y.min(v.y);
                        max_x = max_x.max(v.x);
                        max_y = max_y.max(v.y);
                        found = true;
                    }
                }
                _ => {}
            }
        }
    }

    if !found {
        return GrainDirection::None;
    }
    let dx = (max_x - min_x).max(0.0);
    let dy = (max_y - min_y).max(0.0);
    if dx > dy * 1.1 {
        GrainDirection::Length
    } else if dy > dx * 1.1 {
        GrainDirection::Width
    } else {
        GrainDirection::None
    }
}

pub fn polygon_unsigned_area(pts: &[[f64; 2]]) -> f64 {
    if pts.len() < 3 {
        return 0.0;
    }
    let mut s = 0.0;
    for i in 0..pts.len() {
        let a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        s += a[0] * b[1] - b[0] * a[1];
    }
    0.5 * s.abs()
}

pub fn poly_bbox(pts: &[[f64; 2]]) -> (f64, f64, f64, f64) {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for p in pts {
        min_x = min_x.min(p[0]);
        min_y = min_y.min(p[1]);
        max_x = max_x.max(p[0]);
        max_y = max_y.max(p[1]);
    }
    if !min_x.is_finite() {
        (0.0, 0.0, 0.0, 0.0)
    } else {
        (min_x, min_y, max_x, max_y)
    }
}

/// Wykrywa wewnętrzne przelotowe otwory (np. ramy okienne, ażurowe żebra stelaży 3D) nadające się do sub-nestingu.
pub fn extract_through_holes(
    entities: &[DxfEntity],
    outer_contour: &[[f64; 2]],
) -> Vec<Vec<[f64; 2]>> {
    let outer_area = polygon_unsigned_area(outer_contour);
    if outer_area < 2_500.0 {
        return Vec::new();
    }
    let (ox0, oy0, ox1, oy1) = poly_bbox(outer_contour);
    let mut holes: Vec<Vec<[f64; 2]>> = Vec::new();

    for ent in entities {
        if ent.is_dashed() {
            continue;
        }
        let up = ent.layer().trim().to_ascii_uppercase();
        if up == "GABARYT"
            || up == "STRZALKA"
            || up == "GRAIN"
            || up == "USLOJENIE"
            || up.starts_with("WIERCENIE")
            || up.starts_with("NUTOWANIE")
            || up.starts_with("LAMELLO")
            || up.starts_with("CABINEO")
            || up.contains(" GW")
            || up.contains(" GF")
        {
            continue;
        }

        let cand_opt: Option<Vec<[f64; 2]>> = match ent {
            DxfEntity::ClosedPolyline { vertices, .. } => {
                let p = tessellate_dxf_polyline(vertices, 6.0);
                (p.len() >= 3).then_some(p)
            }
            DxfEntity::Circle { cx, cy, radius, .. } if *radius >= 25.0 => {
                let c_verts = make_circle_dxf_vertices(*cx, *cy, *radius);
                let p = tessellate_dxf_polyline(&c_verts, 6.0);
                (p.len() >= 3).then_some(p)
            }
            _ => None,
        };

        let Some(poly) = cand_opt else {
            continue;
        };
        let area = polygon_unsigned_area(&poly);
        if area < 1_600.0 || area >= outer_area * 0.94 {
            continue;
        }
        let (hx0, hy0, hx1, hy1) = poly_bbox(&poly);
        if (hx1 - hx0) < 40.0 || (hy1 - hy0) < 40.0 {
            continue;
        }
        if hx0 <= ox0 + 1.5 || hy0 <= oy0 + 1.5 || hx1 >= ox1 - 1.5 || hy1 >= oy1 - 1.5 {
            continue;
        }
        if !poly.iter().step_by((poly.len() / 8).max(1)).all(|&pt| point_in_poly_simple(pt, outer_contour)) {
            continue;
        }

        // Unikaj duplikatów tego samego otworu na różnych warstwach
        let is_dup = holes.iter().any(|existing| {
            let (ex0, ey0, ex1, ey1) = poly_bbox(existing);
            (ex0 - hx0).abs() < 2.0
                && (ey0 - hy0).abs() < 2.0
                && (ex1 - hx1).abs() < 2.0
                && (ey1 - hy1).abs() < 2.0
        });
        if !is_dup {
            holes.push(poly);
        }
    }

    holes
}

/// Zwraca `true`, jeśli scena DXF zawiera jednostronne (nieprzelotowe / boczne) obróbki technologiczne.
pub fn detect_asymmetric_ops(entities: &[DxfEntity]) -> bool {
    for ent in entities {
        if ent.is_dashed() {
            return true;
        }
        let up = ent.layer().trim().to_ascii_uppercase();
        if up.contains(" GW")
            || up.contains(" GF")
            || up.starts_with("NUTOWANIE")
            || up.starts_with("LAMELLO")
            || up.starts_with("CABINEO")
            || up.starts_with("WIERCENIE_BOK")
        {
            return true;
        }
    }
    false
}

fn point_in_poly_simple(pt: [f64; 2], poly: &[[f64; 2]]) -> bool {
    let n = poly.len();
    if n < 3 {
        return false;
    }
    let mut inside = false;
    let mut j = n - 1;
    for i in 0..n {
        let pi = poly[i];
        let pj = poly[j];
        if ((pi[1] > pt[1]) != (pj[1] > pt[1]))
            && (pt[0] < (pj[0] - pi[0]) * (pt[1] - pi[1]) / (pj[1] - pi[1]) + pi[0])
        {
            inside = !inside;
        }
        j = i;
    }
    inside
}

fn make_circle_dxf_vertices(cx: f64, cy: f64, radius: f64) -> Vec<DxfVertex> {
    let b = (std::f64::consts::FRAC_PI_8).tan();
    vec![
        DxfVertex::with_bulge(cx, cy - radius, b),
        DxfVertex::with_bulge(cx + radius, cy, b),
        DxfVertex::with_bulge(cx, cy + radius, b),
        DxfVertex::with_bulge(cx - radius, cy, b),
    ]
}

fn default_aci_for_layer(layer: &str) -> i32 {
    let up = layer.trim().to_ascii_uppercase();
    if up == "GABARYT" {
        ACI_GABARYT
    } else if is_contour_layer_name(&up) {
        ACI_RED
    } else if up.starts_with("WIERCENIE_BOK") {
        ACI_GREEN
    } else if up.starts_with("WIERCENIE") {
        ACI_CYAN
    } else if up.starts_with("NUTOWANIE") {
        ACI_NUTOWANIE
    } else if up.starts_with("LAMELLO_BOK") {
        ACI_LAMELLO_EDGE
    } else if up.starts_with("LAMELLO") {
        ACI_LAMELLO_FACE
    } else if up.starts_with("CABINEO") {
        ACI_CABINEO
    } else if up == "STRZALKA" || up == "GRAIN" {
        ACI_MAGENTA
    } else if up.starts_with("FREZOWANIE") {
        ACI_YELLOW
    } else {
        7
    }
}
