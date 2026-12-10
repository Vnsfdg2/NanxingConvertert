use std::f64::consts::{FRAC_PI_2, FRAC_PI_8, PI};

use crate::mill_planner::{detect_contour_undercuts, reverse_open_chain_after_reflection};
use crate::model::{
    ConvertOptions, EdgeBanding, MillPathConfig, Operation, PanelProgram, Point2, Vec3,
    groove_can_use_saw_width, make_circle_loop, reverse_loop_after_reflection, tessellate_loop,
};
use crate::step_parser::{
    NormalizedStepSolid, StepCircleEdge, StepCylinderFace, StepLoop2D, StepPlaneFace,
};

#[derive(Debug, Clone)]
struct CylinderGroup {
    origin: Vec3,
    axis: Vec3,
    radius: f64,
    vertices: Vec<Vec3>,
    circle_edges: Vec<StepCircleEdge>,
}

/// Wykrywa geometrię formatki i operacje w natywnym układzie STEP (po wyborze głównej ściany górnej Face 5,
/// ale PRZED maszynowym obrotem w osi Z pod łapy `auto_orient_in_z`).
pub fn detect_panel_program_raw(
    solid: &NormalizedStepSolid,
    file_stem: &str,
    opts: &ConvertOptions,
) -> PanelProgram {
    let groups = group_coaxial_cylinders(&solid.cylinders);
    let mut used_group_idx = vec![false; groups.len()];
    let mut used_plane_idx = vec![false; solid.planes.len()];

    let mut lamello_ops: Vec<Operation> = Vec::new();
    let mut lamello_origins: Vec<(Vec3, Vec3)> = Vec::new();

    // 1. Detect Lamello P14 (R ≈ 50.2 mm)
    for (idx, g) in groups.iter().enumerate() {
        if (g.radius - 50.2).abs() <= 0.6 {
            if let Some(op) =
                classify_lamello_p14(g, solid.length, solid.width, solid.thickness, opts)
            {
                lamello_ops.push(op);
                lamello_origins.push((g.origin, g.axis));
                used_group_idx[idx] = true;
            }
        }
    }

    // Mark companion Lamello neck cylinders (e.g. TopSolid R=47.5 / R=48.66 co-axial with R=50.2)
    for (idx, g) in groups.iter().enumerate() {
        if used_group_idx[idx] {
            continue;
        }
        if g.radius >= 45.0 && g.radius <= 52.0 {
            for (lo, la) in &lamello_origins {
                if g.axis.dot(*la).abs() > 0.99 && point_to_line_dist(g.origin, *lo, *la) < 1.0 {
                    used_group_idx[idx] = true;
                    break;
                }
            }
        }
    }

    // 2. Detect Lamello Cabineo (3 współliniowe otwory częściowe Ø15 przy krawędzi + opcjonalny kołnierz pod zaślepkę)
    let cabineo_ops = detect_lamello_cabineo(
        &groups,
        &mut used_group_idx,
        &solid.planes,
        &mut used_plane_idx,
        solid.length,
        solid.width,
        solid.thickness,
    );

    // 3. Detect standard vertical and horizontal drill holes (1.5 mm ..= max_drill_diameter)
    let max_drill_dia = opts.max_drill_diameter.max(15.0);
    let mut drill_ops: Vec<Operation> = Vec::new();
    for (idx, g) in groups.iter().enumerate() {
        if used_group_idx[idx] {
            continue;
        }
        let dia = g.radius * 2.0;
        if dia < 1.5 || dia > max_drill_dia + 0.05 {
            continue;
        }

        let over_edge_lamello = g.axis.z.abs() > 0.99
            && lamello_ops.iter().any(|lop| {
                if let Operation::LamelloP14 { face, x, y, .. } = *lop {
                    (1..=4).contains(&face)
                        && is_hole_in_edge_lamello_zone(
                            face,
                            x,
                            y,
                            g.origin.x,
                            g.origin.y,
                            dia,
                            solid.length,
                            solid.width,
                        )
                } else {
                    false
                }
            });
            if !opts.include_partial_holes && !over_edge_lamello && !is_full_360_hole(g) {
                continue;
            }
            // Nawet przy włączonym include_partial_holes ignoruj drobne zaokrąglenia narożne wewnątrz gniazd Lamello P14 (poza otworem pod klucz Clamex)
            if !over_edge_lamello
                && is_cylinder_inside_lamello_body(
                    g,
                    solid.length,
                    solid.width,
                    solid.thickness,
                    &lamello_ops,
                )
            {
                used_group_idx[idx] = true;
                continue;
            }

        let eff_dia = if opts.swap_d11_to_d12 && (dia - 11.0).abs() < 0.25 {
            12.0
        } else {
            round_dia(dia)
        };

        if g.axis.z.abs() > 0.99 {
            if let Some(op) = classify_vertical_hole(g, eff_dia, solid.thickness, opts) {
                used_group_idx[idx] = true;
                mark_circular_floor_plane(
                    &solid.planes,
                    &mut used_plane_idx,
                    g.origin.x,
                    g.origin.y,
                    g.radius,
                );
                drill_ops.push(op);
            }
        } else if g.axis.x.abs() > 0.99 || g.axis.y.abs() > 0.99 {
            if let Some(op) = classify_horizontal_hole(
                g,
                eff_dia,
                solid.length,
                solid.width,
                solid.thickness,
                opts,
            ) {
                used_group_idx[idx] = true;
                drill_ops.push(op);
            }
        }
    }

    // 4. Osobna metoda wykrywania dużych okrągłych otworów (powyżej max_drill_diameter, np. Ø60 przelotowe lub gniazda okrągłe)
    let large_circle_ops = detect_large_circular_holes(
        &groups,
        &mut used_group_idx,
        &solid.planes,
        &mut used_plane_idx,
        solid.length,
        solid.width,
        solid.thickness,
        max_drill_dia,
        opts.mill_lead_ext_mm,
    );

    // 5. Wykrywanie nut (Groove), wręgów krawędziowych (Rabbet) oraz gniazd nieprzelotowych (prostokątne / fasolki góra i dół)
    let (mut groove_ops, pocket_ops) = detect_planar_grooves_and_pockets(
        solid,
        &mut used_plane_idx,
        &lamello_ops,
        opts,
    );

    // 6. Wykrywanie nieokrągłych wycięć przelotowych (np. prostokątne okienka 15×200 z pętli wewnętrznych FACE_BOUND)
    let through_cutout_ops =
        detect_through_cutouts(solid, &large_circle_ops, &pocket_ops, opts.mill_lead_ext_mm);

    // 6b. Wykrywanie podcięć w konturze zewnętrznym (<Outline>: wycięcia narożne L, zaokrąglenia naroży R20, wcięcia U)
    let contour_cut_ops = if opts.detect_contour_undercuts {
        detect_contour_undercuts(
            &solid.outline,
            solid.length,
            solid.width,
            opts.mill_lead_ext_mm,
        )
    } else {
        Vec::new()
    };

    let mut mill_ops = Vec::new();
    mill_ops.extend(large_circle_ops);
    mill_ops.extend(pocket_ops);
    mill_ops.extend(through_cutout_ops);
    mill_ops.extend(contour_cut_ops);

    let mut cabineo_ops = cabineo_ops;

    // 7. Determine whether panel needs automatic top/bottom flip (180° around Y axis)
    let mut flipped = false;
    let mut outline = solid.outline.clone();
    if opts.auto_flip_top_bottom
        && should_flip_top_bottom(
            &lamello_ops,
            &cabineo_ops,
            &groove_ops,
            &mill_ops,
            &drill_ops,
            solid.length,
            solid.width,
            opts,
        )
    {
        flipped = true;
        flip_operations_around_y(&mut lamello_ops, solid.length, solid.thickness);
        flip_operations_around_y(&mut cabineo_ops, solid.length, solid.thickness);
        flip_operations_around_y(&mut groove_ops, solid.length, solid.thickness);
        flip_operations_around_y(&mut mill_ops, solid.length, solid.thickness);
        flip_operations_around_y(&mut drill_ops, solid.length, solid.thickness);
        for p in &mut outline {
            p.x = solid.length - p.x;
        }
        reverse_loop_after_reflection(&mut outline);
    }

    // 8. Dla każdego gniazda krawędziowego Lamello P14 (Face 1..4) dopasuj otwór pod klucz Clamex (jeśli występuje w STEP)
    let mut imbus_ops: Vec<Operation> = Vec::new();
    for op in &lamello_ops {
        if let Operation::LamelloP14 { face, x, y, z, .. } = *op {
            if (1..=4).contains(&face) {
                let mut found_hole: Option<(u8, f64, f64, f64, f64, bool)> = None;
                drill_ops.retain(|d| {
                    if let Operation::VerticalDrill {
                        face: hface,
                        x: dx,
                        y: dy,
                        diameter,
                        depth,
                        is_through,
                    } = *d
                    {
                        if is_hole_in_edge_lamello_zone(
                            face,
                            x,
                            y,
                            dx,
                            dy,
                            diameter,
                            solid.length,
                            solid.width,
                        ) {
                            if found_hole.is_none() {
                                found_hole = Some((hface, dx, dy, diameter, depth, is_through));
                            }
                            return false;
                        }
                    }
                    true
                });

                if let Some((hface, hx, hy, hdia, hdepth, is_through)) = found_hole {
                    let min_clamex_depth = if hface == 6 {
                        z.clamp(1.0, solid.thickness)
                    } else {
                        (solid.thickness - z).clamp(1.0, solid.thickness)
                    };
                    let final_depth = if is_through {
                        solid.thickness
                    } else {
                        hdepth.max(min_clamex_depth).min(solid.thickness)
                    };
                    imbus_ops.push(Operation::VerticalDrill {
                        face: if is_through { 5 } else { hface },
                        x: hx,
                        y: hy,
                        diameter: hdia,
                        depth: final_depth,
                        is_through,
                    });
                }
            }
        }
    }

    let mut operations = Vec::new();
    operations.extend(drill_ops);
    operations.extend(imbus_ops);
    operations.extend(lamello_ops);
    operations.extend(cabineo_ops);
    operations.extend(groove_ops);
    operations.extend(mill_ops);

    let short_id = extract_short_id(file_stem, solid.product_name.as_deref());

    let step_edges = edges_from_banded_outline(&outline, solid.length, solid.width);

    let mut prog = PanelProgram {
        id: short_id,
        name: file_stem.to_string(),
        length: solid.length,
        width: solid.width,
        thickness: solid.thickness,
        material: opts.material.clone(),
        grain: opts.grain,
        outline,
        operations,
        edges: step_edges,
        warnings: Vec::new(),
        flipped_top_bottom: flipped,
    };

    crate::transforms::recompute_panel_warnings(&mut prog, opts);
    prog
}

pub fn detect_panel_program(
    solid: &NormalizedStepSolid,
    file_stem: &str,
    opts: &ConvertOptions,
) -> PanelProgram {
    let mut prog = detect_panel_program_raw(solid, file_stem, opts);
    if opts.auto_flip_top_bottom {
        crate::transforms::auto_orient_in_z(&mut prog, opts);
    }
    prog
}

/// Mapuje krawędzie konturu oznaczone jako okleinowane (`Point2::banded == true`)
/// na 4 główne boki prostokąta obwiedni (`F1 Dół`, `F2 Góra`, `F3 Lewo`, `F4 Prawo`).
/// Skośne boki, ścięte narożniki (5. bok) oraz łuki pozostają w `outline[i].banded`.
fn edges_from_banded_outline(outline: &[Point2], length: f64, width: f64) -> EdgeBanding {
    let mut edges = EdgeBanding::default();
    let n = outline.len();
    if n < 2 {
        return edges;
    }
    let tol = 1.0_f64;
    for i in 0..n {
        let a = &outline[i];
        if !a.banded || a.bulge.abs() > 1e-4 {
            continue;
        }
        let b = &outline[(i + 1) % n];
        if (b.x - a.x).hypot(b.y - a.y) < 1.0 {
            continue;
        }
        if (a.y - width).abs() < tol && (b.y - width).abs() < tol {
            edges.face1_bottom = 1.0;
        } else if a.y.abs() < tol && b.y.abs() < tol {
            edges.face2_top = 1.0;
        } else if (a.x - length).abs() < tol && (b.x - length).abs() < tol {
            edges.face3_left = 1.0;
        } else if a.x.abs() < tol && b.x.abs() < tol {
            edges.face4_right = 1.0;
        }
    }
    edges
}

/// Osobna metoda wykrywania dużych okrągłych otworów pionowych (`dia > max_drill_dia`, np. Ø60 pod przelotkę kablową).
#[allow(clippy::too_many_arguments)]
fn detect_large_circular_holes(
    groups: &[CylinderGroup],
    used_group_idx: &mut [bool],
    planes: &[StepPlaneFace],
    used_plane_idx: &mut [bool],
    length: f64,
    width: f64,
    thickness: f64,
    max_drill_dia: f64,
    lead_ext_mm: f64,
) -> Vec<Operation> {
    let mut ops = Vec::new();
    let max_reasonable_dia = length.max(width) + 5.0;

    for (idx, g) in groups.iter().enumerate() {
        if used_group_idx[idx] || g.axis.z.abs() <= 0.99 {
            continue;
        }
        let dia = g.radius * 2.0;
        if dia <= max_drill_dia + 0.05 || dia > max_reasonable_dia {
            continue;
        }
        if !is_full_360_hole(g) {
            continue;
        }
        if g.vertices.is_empty() {
            continue;
        }

        // Musi leżeć wewnątrz gabarytu formatki (nie zewnętrzny zaokrąglony narożnik)
        let cx = g.origin.x;
        let cy = g.origin.y;
        if cx < -1.0 || cx > length + 1.0 || cy < -1.0 || cy > width + 1.0 {
            continue;
        }

        let z_min = g.vertices.iter().map(|v| v.z).fold(f64::INFINITY, f64::min);
        let z_max = g
            .vertices
            .iter()
            .map(|v| v.z)
            .fold(f64::NEG_INFINITY, f64::max);
        let touches_top = (z_max - thickness).abs() < 0.6;
        let touches_bot = z_min.abs() < 0.6;

        let clean_dia = round_dia(dia);
        let clean_r = clean_dia * 0.5;
        let contour = make_circle_loop(cx, cy, clean_r);

        let (face, depth, is_through) = if touches_top && touches_bot {
            (5u8, thickness, true)
        } else if touches_top {
            let d = thickness - z_min;
            if d < 0.4 {
                continue;
            }
            (5u8, d, false)
        } else if touches_bot {
            if z_max < 0.4 {
                continue;
            }
            (6u8, z_max, false)
        } else {
            continue;
        };

        used_group_idx[idx] = true;
        mark_circular_floor_plane(planes, used_plane_idx, cx, cy, g.radius);

        ops.push(Operation::MillPocket {
            face,
            depth: round_mm(depth),
            is_through,
            circle: Some((cx, cy, clean_dia)),
            contour,
            mill_config: MillPathConfig::with_lead(lead_ext_mm),
        });
    }

    ops
}

/// Wykrywa złączki meblowe Lamello Cabineo (3 współliniowe nakładające się komory Ø15 mm prostopadłe do krawędzi + opcjonalny kołnierz).
fn detect_lamello_cabineo(
    groups: &[CylinderGroup],
    used_group_idx: &mut [bool],
    planes: &[StepPlaneFace],
    used_plane_idx: &mut [bool],
    length: f64,
    width: f64,
    thickness: f64,
) -> Vec<Operation> {
    #[derive(Clone)]
    struct BoreCand {
        group_idx: usize,
        x: f64,
        y: f64,
        dia: f64,
        z_min: f64,
        z_max: f64,
    }

    let mut cands: Vec<BoreCand> = Vec::new();
    for (idx, g) in groups.iter().enumerate() {
        if used_group_idx[idx] || g.axis.z.abs() <= 0.99 || g.vertices.is_empty() {
            continue;
        }
        let dia = g.radius * 2.0;
        // Komory Cabineo mają Ø15 mm (tolerancja 13.8..16.2 mm) i są otwartymi łukami (< 360°)
        if !(13.8..=16.2).contains(&dia) || is_full_360_hole(g) {
            continue;
        }
        let z_min = g.vertices.iter().map(|v| v.z).fold(f64::INFINITY, f64::min);
        let z_max = g
            .vertices
            .iter()
            .map(|v| v.z)
            .fold(f64::NEG_INFINITY, f64::max);
        if (z_max - z_min) < 4.0 {
            continue;
        }
        cands.push(BoreCand {
            group_idx: idx,
            x: g.origin.x,
            y: g.origin.y,
            dia: round_dia(dia),
            z_min,
            z_max,
        });
    }

    let mut used_cand = vec![false; cands.len()];
    let mut out = Vec::new();

    for i in 0..cands.len() {
        if used_cand[i] {
            continue;
        }
        for j in (i + 1)..cands.len() {
            if used_cand[j] {
                continue;
            }
            for k in (j + 1)..cands.len() {
                if used_cand[k] {
                    continue;
                }
                let mut tri = [cands[i].clone(), cands[j].clone(), cands[k].clone()];
                // Wspólny przedział Z komór
                if (tri[0].z_min - tri[1].z_min).abs() > 0.6
                    || (tri[1].z_min - tri[2].z_min).abs() > 0.6
                    || (tri[0].z_max - tri[1].z_max).abs() > 0.6
                    || (tri[1].z_max - tri[2].z_max).abs() > 0.6
                {
                    continue;
                }

                // Sprawdź współliniowość wzdłuż osi X (prostopadle do krawędzi X=0 lub X=L) albo osi Y (prostopadle do Y=0 lub Y=W)
                let same_y =
                    (tri[0].y - tri[1].y).abs() < 0.35 && (tri[1].y - tri[2].y).abs() < 0.35;
                let same_x =
                    (tri[0].x - tri[1].x).abs() < 0.35 && (tri[1].x - tri[2].x).abs() < 0.35;
                if !same_y && !same_x {
                    continue;
                }

                let (edge_face, ref_x, ref_y, drills_ordered) = if same_y {
                    tri.sort_by(|a, b| a.x.partial_cmp(&b.x).unwrap());
                    let p1 = tri[1].x - tri[0].x;
                    let p2 = tri[2].x - tri[1].x;
                    // Rozstaw środków otworów Cabineo: 10.0 mm (blok CAD) lub 11.2 mm (katalog Lamello) -> tolerancja 8.0..13.5 mm
                    if !(8.0..=13.5).contains(&p1)
                        || !(8.0..=13.5).contains(&p2)
                        || (p1 - p2).abs() > 1.0
                    {
                        continue;
                    }
                    let y_avg = (tri[0].y + tri[1].y + tri[2].y) / 3.0;
                    let d_left = tri[0].x;
                    let d_right = length - tri[2].x;
                    if (2.0..=18.5).contains(&d_left) && d_left <= d_right {
                        (
                            4u8,
                            0.0,
                            y_avg,
                            [
                                (tri[0].x, y_avg),
                                (tri[1].x, y_avg),
                                (tri[2].x, y_avg),
                            ],
                        )
                    } else if (2.0..=18.5).contains(&d_right) {
                        (
                            3u8,
                            length,
                            y_avg,
                            [
                                (tri[2].x, y_avg),
                                (tri[1].x, y_avg),
                                (tri[0].x, y_avg),
                            ],
                        )
                    } else {
                        continue;
                    }
                } else {
                    tri.sort_by(|a, b| a.y.partial_cmp(&b.y).unwrap());
                    let p1 = tri[1].y - tri[0].y;
                    let p2 = tri[2].y - tri[1].y;
                    if !(8.0..=13.5).contains(&p1)
                        || !(8.0..=13.5).contains(&p2)
                        || (p1 - p2).abs() > 1.0
                    {
                        continue;
                    }
                    let x_avg = (tri[0].x + tri[1].x + tri[2].x) / 3.0;
                    let d_front = tri[0].y;
                    let d_back = width - tri[2].y;
                    if (2.0..=18.5).contains(&d_front) && d_front <= d_back {
                        (
                            2u8,
                            x_avg,
                            0.0,
                            [
                                (x_avg, tri[0].y),
                                (x_avg, tri[1].y),
                                (x_avg, tri[2].y),
                            ],
                        )
                    } else if (2.0..=18.5).contains(&d_back) {
                        (
                            1u8,
                            x_avg,
                            width,
                            [
                                (x_avg, tri[2].y),
                                (x_avg, tri[1].y),
                                (x_avg, tri[0].y),
                            ],
                        )
                    } else {
                        continue;
                    }
                };

                let mid_pt = drills_ordered[1];
                let z0 = (tri[0].z_min + tri[1].z_min + tri[2].z_min) / 3.0;
                let z1 = (tri[0].z_max + tri[1].z_max + tri[2].z_max) / 3.0;

                // Znajdź płaszczyznę dna głównego gniazda (na z0 dla Face 5 od góry albo na z1 dla Face 6 od dołu)
                let mut floor_plane_idx: Option<usize> = None;
                let mut entry_face: Option<u8> = None;
                for (p_idx, pl) in planes.iter().enumerate() {
                    if used_plane_idx[p_idx] || pl.normal.z.abs() <= 0.99 {
                        continue;
                    }
                    let Some(ref lp) = pl.outer_loop_2d else {
                        continue;
                    };
                    if !bbox_contains_pt(lp.bbox, mid_pt.0, mid_pt.1, 2.0) {
                        continue;
                    }
                    if pl.outward_normal.z > 0.95 && (pl.origin.z - z0).abs() < 0.5 {
                        floor_plane_idx = Some(p_idx);
                        entry_face = Some(5);
                        break;
                    } else if pl.outward_normal.z < -0.95 && (pl.origin.z - z1).abs() < 0.5 {
                        floor_plane_idx = Some(p_idx);
                        entry_face = Some(6);
                        break;
                    }
                }

                let face = entry_face.unwrap_or_else(|| {
                    if (thickness - z1) <= z0 {
                        5
                    } else {
                        6
                    }
                });
                let total_depth = if face == 5 {
                    thickness - z0
                } else {
                    z1
                };
                if !(6.0..=16.5).contains(&total_depth) {
                    continue;
                }

                if let Some(fp_idx) = floor_plane_idx {
                    used_plane_idx[fp_idx] = true;
                }
                // Zawsze buduj jeden czysty kontur wynikowy z połączenia 3 okręgów Ø15 (ucięty krawędzią formatki)
                let body_contour = build_cabineo_union_contour(
                    edge_face,
                    ref_x,
                    ref_y,
                    drills_ordered,
                    tri[0].dia * 0.5,
                );

                // Sprawdź obecność płytkiego kołnierza pod zaślepkę (np. Z = 17.0 przy T = 18.0 -> gł. 1.0 mm, szer. ~19 mm / R = 9.5)
                let mut collar_depth: Option<f64> = None;
                let mut collar_radius = tri[0].dia * 0.5 + 2.0; // domyślnie 9.5 mm
                for (p_idx, pl) in planes.iter().enumerate() {
                    if used_plane_idx[p_idx] || pl.normal.z.abs() <= 0.99 {
                        continue;
                    }
                    let Some(ref lp) = pl.outer_loop_2d else {
                        continue;
                    };
                    if !bbox_contains_pt(lp.bbox, mid_pt.0, mid_pt.1, 3.0) {
                        continue;
                    }
                    if face == 5 && pl.outward_normal.z > 0.95 {
                        let cd = thickness - pl.origin.z;
                        if (0.4..=3.8).contains(&cd) && pl.origin.z > z0 + 2.0 {
                            used_plane_idx[p_idx] = true;
                            collar_depth = Some(round_mm(cd));
                            let span = if same_y {
                                (lp.bbox.3 - lp.bbox.1) * 0.5
                            } else {
                                (lp.bbox.2 - lp.bbox.0) * 0.5
                            };
                            if (8.0..=13.5).contains(&span) {
                                collar_radius = round_mm(span);
                            }
                        }
                    } else if face == 6 && pl.outward_normal.z < -0.95 {
                        let cd = pl.origin.z;
                        if (0.4..=3.8).contains(&cd) && pl.origin.z < z1 - 2.0 {
                            used_plane_idx[p_idx] = true;
                            collar_depth = Some(round_mm(cd));
                            let span = if same_y {
                                (lp.bbox.3 - lp.bbox.1) * 0.5
                            } else {
                                (lp.bbox.2 - lp.bbox.0) * 0.5
                            };
                            if (8.0..=13.5).contains(&span) {
                                collar_radius = round_mm(span);
                            }
                        }
                    }
                }

                // Oznacz również walec kołnierza (np. R = 9.5 mm wokół najgłębszego otworu drills_ordered[2]), aby nic go ponownie nie wzięło
                for (g_idx, g) in groups.iter().enumerate() {
                    if used_group_idx[g_idx] || g.axis.z.abs() <= 0.99 {
                        continue;
                    }
                    if (8.0..=13.5).contains(&g.radius)
                        && (g.origin.x - drills_ordered[2].0)
                            .hypot(g.origin.y - drills_ordered[2].1)
                            < 1.5
                    {
                        used_group_idx[g_idx] = true;
                        collar_radius = round_mm(g.radius);
                    }
                }

                let collar_contour = if collar_depth.is_some() {
                    build_stadium_edge_contour(
                        edge_face,
                        ref_x,
                        ref_y,
                        drills_ordered[2],
                        collar_radius,
                    )
                } else {
                    Vec::new()
                };

                used_cand[i] = true;
                used_cand[j] = true;
                used_cand[k] = true;
                used_group_idx[tri[0].group_idx] = true;
                used_group_idx[tri[1].group_idx] = true;
                used_group_idx[tri[2].group_idx] = true;

                out.push(Operation::LamelloCabineo {
                    face,
                    edge_face,
                    x: ref_x,
                    y: ref_y,
                    drills: drills_ordered,
                    drill_diameter: tri[0].dia,
                    depth: round_mm(total_depth),
                    collar_depth,
                    body_contour,
                    collar_contour,
                });
                break;
            }
            if used_cand[i] {
                break;
            }
        }
    }

    out
}

/// Buduje pojedynczy zamknięty kontur wynikowy z sumy mnogościowej (boolean union) 3 nakładających się okręgów Ø15
/// dla złączki Lamello Cabineo, ucięty dokładnie wzdłuż krawędzi `edge_face`.
pub fn build_cabineo_union_contour(
    edge_face: u8,
    ref_x: f64,
    ref_y: f64,
    drills: [(f64, f64); 3],
    radius: f64,
) -> Vec<Point2> {
    let r = radius.max(1.0);
    let avg_x = (drills[0].0 + drills[1].0 + drills[2].0) / 3.0;
    let avg_y = (drills[0].1 + drills[1].1 + drills[2].1) / 3.0;

    // Lokalny prawoskrętny układ (u = w głąb formatki, t = wzdłuż krawędzi; det(u, t) = +1)
    let (base_x, base_y, ux, uy, tx, ty) = match edge_face {
        4 => (ref_x, avg_y, 1.0, 0.0, 0.0, 1.0),
        3 => (ref_x, avg_y, -1.0, 0.0, 0.0, -1.0),
        2 => (avg_x, ref_y, 0.0, 1.0, -1.0, 0.0),
        _ => (avg_x, ref_y, 0.0, -1.0, 1.0, 0.0),
    };

    let mut s = [0.0_f64; 3];
    for (k, &(dx, dy)) in drills.iter().enumerate() {
        s[k] = (dx - base_x) * ux + (dy - base_y) * uy;
    }
    s.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

    // Jeśli okręgi nie nakładają się na siebie (nietypowy rozstaw >= 2R), użyj obrysu fasolkowego
    if (s[1] - s[0]) >= 2.0 * r - 0.05 || (s[2] - s[1]) >= 2.0 * r - 0.05 {
        let inner = (base_x + s[2] * ux, base_y + s[2] * uy);
        return build_stadium_edge_contour(edge_face, ref_x, ref_y, inner, r);
    }

    let map_sw = |sv: f64, wv: f64, bulge: f64| -> Point2 {
        Point2::with_bulge(base_x + sv * ux + wv * tx, base_y + sv * uy + wv * ty, bulge)
    };

    let push_ccw_arc = |pts: &mut Vec<Point2>, cs: f64, a0: f64, a1: f64| {
        let mut delta = a1 - a0;
        while delta < -1e-9 {
            delta += 2.0 * PI;
        }
        if delta <= 1e-6 {
            return;
        }
        let n_seg = ((delta / (FRAC_PI_2 + 0.08)).ceil() as usize).max(1);
        let step = delta / (n_seg as f64);
        let sub_bulge = (0.25 * step).tan();
        for i in 0..n_seg {
            let ang = a0 + step * (i as f64);
            pts.push(map_sw(cs + r * ang.cos(), r * ang.sin(), sub_bulge));
        }
    };

    let m01 = 0.5 * (s[0] + s[1]);
    let h01 = (r * r - (0.5 * (s[1] - s[0])).powi(2)).max(0.0).sqrt();
    let m12 = 0.5 * (s[1] + s[2]);
    let h12 = (r * r - (0.5 * (s[2] - s[1])).powi(2)).max(0.0).sqrt();

    let mut out = Vec::with_capacity(14);
    if s[0] < r - 0.02 && s[0] > -r + 0.02 {
        let h_edge = (r * r - s[0] * s[0]).max(0.0).sqrt();
        // 1. Dolny łuk okręgu 0: od krawędzi (0, -h_edge) do przewężenia (m01, -h01)
        push_ccw_arc(&mut out, s[0], (-h_edge).atan2(-s[0]), (-h01).atan2(m01 - s[0]));
        // 2. Dolny łuk okręgu 1: od (m01, -h01) do (m12, -h12)
        push_ccw_arc(&mut out, s[1], (-h01).atan2(m01 - s[1]), (-h12).atan2(m12 - s[1]));
        // 3. Tylny pełny łuk okręgu 2: od (m12, -h12) przez wierzchołek (s2+R, 0) do (m12, +h12)
        push_ccw_arc(&mut out, s[2], (-h12).atan2(m12 - s[2]), h12.atan2(m12 - s[2]));
        // 4. Górny łuk okręgu 1: od (m12, +h12) do (m01, +h01)
        push_ccw_arc(&mut out, s[1], h12.atan2(m12 - s[1]), h01.atan2(m01 - s[1]));
        // 5. Górny łuk okręgu 0: od (m01, +h01) z powrotem do krawędzi (0, +h_edge)
        push_ccw_arc(&mut out, s[0], h01.atan2(m01 - s[0]), h_edge.atan2(-s[0]));
        // 6. Zamknięcie prostym odcinkiem wzdłuż krawędzi formatki (0, +h_edge) -> (0, -h_edge)
        out.push(map_sw(0.0, h_edge, 0.0));
    } else {
        // Wszystkie 3 okręgi całkowicie wewnątrz formatki
        push_ccw_arc(&mut out, s[0], -PI, (-h01).atan2(m01 - s[0]));
        push_ccw_arc(&mut out, s[1], (-h01).atan2(m01 - s[1]), (-h12).atan2(m12 - s[1]));
        push_ccw_arc(&mut out, s[2], (-h12).atan2(m12 - s[2]), h12.atan2(m12 - s[2]));
        push_ccw_arc(&mut out, s[1], h12.atan2(m12 - s[1]), h01.atan2(m01 - s[1]));
        push_ccw_arc(&mut out, s[0], h01.atan2(m01 - s[0]), PI);
    }

    out
}

/// Buduje czysty zamknięty obrys fasolkowy otwarty na krawędź `edge_face` (2 proste ścianki + półkole `2 × 90°` + odcinek na krawędzi).
fn build_stadium_edge_contour(
    edge_face: u8,
    ref_x: f64,
    ref_y: f64,
    inner_center: (f64, f64),
    radius: f64,
) -> Vec<Point2> {
    let b90 = FRAC_PI_8.tan();
    let (cx, cy) = inner_center;
    // Zwracamy pętlę CCW w układzie (x, y)
    match edge_face {
        4 => {
            // Lewa krawędź X ≈ 0 -> w głąb +X do cx + radius
            vec![
                Point2::new(ref_x, cy - radius),
                Point2::with_bulge(cx, cy - radius, b90),
                Point2::with_bulge(cx + radius, cy, b90),
                Point2::new(cx, cy + radius),
                Point2::new(ref_x, cy + radius),
            ]
        }
        3 => {
            // Prawa krawędź X ≈ L -> w głąb -X do cx - radius
            vec![
                Point2::new(ref_x, cy + radius),
                Point2::with_bulge(cx, cy + radius, b90),
                Point2::with_bulge(cx - radius, cy, b90),
                Point2::new(cx, cy - radius),
                Point2::new(ref_x, cy - radius),
            ]
        }
        2 => {
            // Przednia krawędź Y ≈ 0 -> w głąb +Y do cy + radius
            vec![
                Point2::new(cx + radius, ref_y),
                Point2::with_bulge(cx + radius, cy, b90),
                Point2::with_bulge(cx, cy + radius, b90),
                Point2::new(cx - radius, cy),
                Point2::new(cx - radius, ref_y),
            ]
        }
        _ => {
            // Tylna krawędź Y ≈ W -> w głąb -Y do cy - radius
            vec![
                Point2::new(cx - radius, ref_y),
                Point2::with_bulge(cx - radius, cy, b90),
                Point2::with_bulge(cx, cy - radius, b90),
                Point2::new(cx + radius, cy),
                Point2::new(cx + radius, ref_y),
            ]
        }
    }
}

/// Wykrywa nuty (rowki otwarte), wręgi krawędziowe (felce) oraz gniazda nieprzelotowe (prostokątne i fasolki z łukami)
/// z poziomych płaszczyzn dna `PLANE` wewnątrz grubości płyty (`0 < Z < T`).
fn detect_planar_grooves_and_pockets(
    solid: &NormalizedStepSolid,
    used_plane_idx: &mut [bool],
    lamello_ops: &[Operation],
    opts: &ConvertOptions,
) -> (Vec<Operation>, Vec<Operation>) {
    let mut grooves = Vec::new();
    let mut pockets = Vec::new();
    let outline_segs = outline_segments_2d(&solid.outline);

    for (p_idx, pl) in solid.planes.iter().enumerate() {
        if used_plane_idx[p_idx] || pl.normal.z.abs() <= 0.99 {
            continue;
        }
        if pl.origin.z <= 0.25 || pl.origin.z >= solid.thickness - 0.25 {
            continue;
        }
        let Some(ref lp) = pl.outer_loop_2d else {
            continue;
        };
        if lp.is_full_circle || lp.area_abs < 12.0 {
            continue;
        }

        let (face, depth, z_surface) = if pl.outward_normal.z > 0.95 {
            (5u8, solid.thickness - pl.origin.z, solid.thickness)
        } else if pl.outward_normal.z < -0.95 {
            (6u8, pl.origin.z, 0.0)
        } else {
            continue;
        };
        if depth < 0.3 || depth >= solid.thickness - 0.15 {
            continue;
        }

        // Zablokuj przekierowywanie wewnętrznych półek/podcięć pełnej geometrii 3D gniazd Lamello P14 (np. z TopSolid)
        // pod operacje frezowania — zarówno dla gniazd w powierzchni (Face 5/6), jak i gniazd w krawędziach (Face 1..4)!
        if is_plane_inside_lamello_p14(
            pl.origin.z,
            lp.bbox,
            solid.length,
            solid.width,
            solid.thickness,
            lamello_ops,
        ) {
            used_plane_idx[p_idx] = true;
            continue;
        }

        used_plane_idx[p_idx] = true;
        let clean_depth = round_mm(depth);
        let mid_x = 0.5 * (lp.bbox.0 + lp.bbox.2);
        let mid_y = 0.5 * (lp.bbox.1 + lp.bbox.3);

        // Sprawdź, czy pętla jest prostokątem osiowym bez łuków — kandydat na Nut (Groove) lub Wręg (Rabbet)
        if is_axis_aligned_rect_loop(lp) {
            let (x0, y0, x1, y1) = lp.bbox;
            let dx = x1 - x0;
            let dy = y1 - y0;
            let along_x = dx >= dy;
            let (slot_len, slot_w) = if along_x { (dx, dy) } else { (dy, dx) };

            if slot_len > slot_w * 1.5 && slot_w <= 60.0 {
                let (end_a, end_b) = if along_x {
                    ((x0, mid_y), (x1, mid_y))
                } else {
                    ((mid_x, y0), (mid_x, y1))
                };
                let open_a = dist_pt_to_segments(end_a.0, end_a.1, &outline_segs) <= 1.5;
                let open_b = dist_pt_to_segments(end_b.0, end_b.1, &outline_segs) <= 1.5;

                if open_a && open_b {
                    let touches_side_edge = if along_x {
                        y0.abs() <= 0.6 || (y1 - solid.width).abs() <= 0.6
                    } else {
                        x0.abs() <= 0.6 || (x1 - solid.length).abs() <= 0.6
                    };

                    if touches_side_edge || slot_w <= 35.0 {
                        let is_rabbet = touches_side_edge;
                        let prefer_saw = if is_rabbet {
                            opts.rabbet_x_use_saw
                        } else {
                            true
                        };
                        let (sx, sy, ex, ey) = if along_x {
                            (round_mm(x1), round_mm(mid_y), round_mm(x0), round_mm(mid_y))
                        } else {
                            (round_mm(mid_x), round_mm(y0), round_mm(mid_x), round_mm(y1))
                        };
                        grooves.push(Operation::Groove {
                            face,
                            x: sx,
                            y: sy,
                            z: z_surface,
                            end_x: ex,
                            end_y: ey,
                            end_z: z_surface,
                            depth: clean_depth,
                            width: round_mm(slot_w),
                            tool_offset: "中".to_string(),
                            is_rabbet,
                            prefer_saw,
                            mill_config: MillPathConfig::with_lead(opts.mill_lead_ext_mm),
                        });
                        continue;
                    }
                }
            }
        }

        // Każde inne nieprzelotowe wybranie (zamknięty prostokąt, fasolka z półkolami R10, kształt nieregularny) -> MillPocket
        pockets.push(Operation::MillPocket {
            face,
            depth: clean_depth,
            is_through: false,
            circle: None,
            contour: lp.points.clone(),
            mill_config: MillPathConfig::with_lead(opts.mill_lead_ext_mm),
        });
    }

    (grooves, pockets)
}

/// Wykrywa nieokrągłe przelotowe wycięcia wewnętrzne (np. okienko 15×200 mm w `OTWORY_PRZELOTOWE.step`),
/// które mają odpowiadające sobie pętle `FACE_BOUND` zarówno na górnej (`Z ≈ T`), jak i na dolnej (`Z ≈ 0`) ścianie głównej.
fn detect_through_cutouts(
    solid: &NormalizedStepSolid,
    existing_circles: &[Operation],
    existing_pockets: &[Operation],
    lead_ext_mm: f64,
) -> Vec<Operation> {
    let mut top_inners: Vec<&StepLoop2D> = Vec::new();
    let mut bot_inners: Vec<&StepLoop2D> = Vec::new();

    for pl in &solid.planes {
        if pl.normal.z.abs() <= 0.99 {
            continue;
        }
        if (pl.origin.z - solid.thickness).abs() < 0.35 && pl.outward_normal.z > 0.95 {
            for lp in &pl.inner_loops_2d {
                if !lp.is_full_circle && lp.area_abs >= 12.0 {
                    top_inners.push(lp);
                }
            }
        } else if pl.origin.z.abs() < 0.35 && pl.outward_normal.z < -0.95 {
            for lp in &pl.inner_loops_2d {
                if !lp.is_full_circle && lp.area_abs >= 12.0 {
                    bot_inners.push(lp);
                }
            }
        }
    }

    let mut cutouts = Vec::new();
    let mut matched_bot = vec![false; bot_inners.len()];

    for tlp in top_inners {
        let Some((b_idx, _)) = bot_inners.iter().enumerate().find(|&(idx, blp)| {
            !matched_bot[idx]
                && bboxes_match(tlp.bbox, blp.bbox, 0.9)
                && (tlp.area_abs - blp.area_abs).abs() <= tlp.area_abs * 0.06 + 3.0
        }) else {
            continue;
        };
        matched_bot[b_idx] = true;

        // Upewnij się, że nie pokrywa się z już wykrytym dużym otworem okrągłym lub kieszenią
        let dup = existing_circles
            .iter()
            .chain(existing_pockets.iter())
            .any(|op| {
                if let Operation::MillPocket { ref contour, .. } = *op {
                    let b = contour_bbox(contour);
                    bboxes_match(tlp.bbox, b, 1.0)
                } else {
                    false
                }
            });
        if dup {
            continue;
        }

        cutouts.push(Operation::MillPocket {
            face: 5,
            depth: solid.thickness,
            is_through: true,
            circle: None,
            contour: tlp.points.clone(),
            mill_config: MillPathConfig::with_lead(lead_ext_mm),
        });
    }

    cutouts
}

/// Sprawdza, czy pozioma ścianka `PLANE` (`0 < Z < T`) stanowi część pełnej geometrii 3D gniazda T-slot Lamello P14
/// (np. półki i podcięcia gniazd krawędziowych `Face 1..4` oraz powierzchniowych `Face 5..6` eksportowanych z TopSolid).
fn is_plane_inside_lamello_p14(
    plane_z: f64,
    bbox: (f64, f64, f64, f64),
    panel_l: f64,
    panel_w: f64,
    panel_t: f64,
    lamello_ops: &[Operation],
) -> bool {
    let (x0, y0, x1, y1) = bbox;
    let dx_span = x1 - x0;
    let dy_span = y1 - y0;
    let mid_x = 0.5 * (x0 + x1);
    let mid_y = 0.5 * (y0 + y1);

    lamello_ops.iter().any(|op| {
        let Operation::LamelloP14 {
            face: lf,
            direction,
            x: lx,
            y: ly,
            z: lz,
            length: llen,
            max_depth,
            ..
        } = *op
        else {
            return false;
        };

        let max_slot_span = llen.max(70.0) + 14.0; // ~84 mm (chroni prawdziwe długie nuty/wręgi na krawędzi!)
        let half_along = 0.5 * max_slot_span;
        let max_inward = max_depth.max(14.5) + 3.5; // ~18 mm w głąb materiału

        match lf {
            1 => {
                // Krawędź Y = W (w głąb -Y)
                (plane_z - lz).abs() <= 8.0
                    && dx_span <= max_slot_span
                    && dy_span <= max_inward
                    && (mid_x - lx).abs() <= half_along
                    && y0 >= panel_w - max_inward
            }
            2 => {
                // Krawędź Y = 0 (w głąb +Y)
                (plane_z - lz).abs() <= 8.0
                    && dx_span <= max_slot_span
                    && dy_span <= max_inward
                    && (mid_x - lx).abs() <= half_along
                    && y1 <= max_inward
            }
            3 => {
                // Krawędź X = L (w głąb -X)
                (plane_z - lz).abs() <= 8.0
                    && dy_span <= max_slot_span
                    && dx_span <= max_inward
                    && (mid_y - ly).abs() <= half_along
                    && x0 >= panel_l - max_inward
            }
            4 => {
                // Krawędź X = 0 (w głąb +X)
                (plane_z - lz).abs() <= 8.0
                    && dy_span <= max_slot_span
                    && dx_span <= max_inward
                    && (mid_y - ly).abs() <= half_along
                    && x1 <= max_inward
            }
            5 | 6 => {
                // Gniazdo w powierzchni górnej (Face 5) lub dolnej (Face 6) — niezależnie od zwrotu normalnej podcięcia T-slot!
                let z_ok = if lf == 5 {
                    plane_z >= panel_t - max_inward
                } else {
                    plane_z <= max_inward
                };
                if !z_ok {
                    return false;
                }
                if direction == 'X' {
                    dx_span <= max_slot_span
                        && dy_span <= 16.0
                        && (mid_x - lx).abs() <= half_along
                        && (mid_y - ly).abs() <= 9.0
                } else {
                    dy_span <= max_slot_span
                        && dx_span <= 16.0
                        && (mid_y - ly).abs() <= half_along
                        && (mid_x - lx).abs() <= 9.0
                }
            }
            _ => false,
        }
    })
}

fn is_cylinder_inside_lamello_body(
    g: &CylinderGroup,
    panel_l: f64,
    panel_w: f64,
    panel_t: f64,
    lamello_ops: &[Operation],
) -> bool {
    if g.vertices.is_empty() || is_full_360_hole(g) {
        return false;
    }
    let mut x0 = f64::INFINITY;
    let mut y0 = f64::INFINITY;
    let mut z0 = f64::INFINITY;
    let mut x1 = f64::NEG_INFINITY;
    let mut y1 = f64::NEG_INFINITY;
    let mut z1 = f64::NEG_INFINITY;
    for v in &g.vertices {
        x0 = x0.min(v.x);
        y0 = y0.min(v.y);
        z0 = z0.min(v.z);
        x1 = x1.max(v.x);
        y1 = y1.max(v.y);
        z1 = z1.max(v.z);
    }
    is_plane_inside_lamello_p14(
        0.5 * (z0 + z1),
        (x0, y0, x1, y1),
        panel_l,
        panel_w,
        panel_t,
        lamello_ops,
    )
}

fn mark_circular_floor_plane(
    planes: &[StepPlaneFace],
    used_plane_idx: &mut [bool],
    cx: f64,
    cy: f64,
    radius: f64,
) {
    for (p_idx, pl) in planes.iter().enumerate() {
        if used_plane_idx[p_idx] || pl.normal.z.abs() <= 0.99 {
            continue;
        }
        if let Some(ref lp) = pl.outer_loop_2d {
            if lp.is_full_circle {
                if let Some((lx, ly, lr)) = lp.circle_center_radius {
                    if (lx - cx).hypot(ly - cy) < 0.5 && (lr - radius).abs() < 0.5 {
                        used_plane_idx[p_idx] = true;
                    }
                }
            }
        }
    }
}

fn is_axis_aligned_rect_loop(lp: &StepLoop2D) -> bool {
    if lp.has_arcs || lp.points.len() != 4 {
        return false;
    }
    let (x0, y0, x1, y1) = lp.bbox;
    if (x1 - x0) < 0.5 || (y1 - y0) < 0.5 {
        return false;
    }
    let tol = 0.2;
    for p in &lp.points {
        if p.bulge.abs() > 1e-5 {
            return false;
        }
        let on_x = (p.x - x0).abs() <= tol || (p.x - x1).abs() <= tol;
        let on_y = (p.y - y0).abs() <= tol || (p.y - y1).abs() <= tol;
        if !on_x || !on_y {
            return false;
        }
    }
    ((x1 - x0) * (y1 - y0) - lp.area_abs).abs() <= 2.0
}

fn bbox_contains_pt(b: (f64, f64, f64, f64), x: f64, y: f64, margin: f64) -> bool {
    x >= b.0 - margin && x <= b.2 + margin && y >= b.1 - margin && y <= b.3 + margin
}

fn bboxes_match(a: (f64, f64, f64, f64), b: (f64, f64, f64, f64), tol: f64) -> bool {
    (a.0 - b.0).abs() <= tol
        && (a.1 - b.1).abs() <= tol
        && (a.2 - b.2).abs() <= tol
        && (a.3 - b.3).abs() <= tol
}

fn contour_bbox(pts: &[Point2]) -> (f64, f64, f64, f64) {
    let mut x0 = f64::INFINITY;
    let mut y0 = f64::INFINITY;
    let mut x1 = f64::NEG_INFINITY;
    let mut y1 = f64::NEG_INFINITY;
    for q in tessellate_loop(pts, 12.0) {
        x0 = x0.min(q[0]);
        y0 = y0.min(q[1]);
        x1 = x1.max(q[0]);
        y1 = y1.max(q[1]);
    }
    (x0, y0, x1, y1)
}

fn outline_segments_2d(outline: &[Point2]) -> Vec<([f64; 2], [f64; 2])> {
    let poly = tessellate_loop(outline, 10.0);
    let n = poly.len();
    if n < 2 {
        return Vec::new();
    }
    (0..n).map(|i| (poly[i], poly[(i + 1) % n])).collect()
}

fn dist_pt_to_segments(px: f64, py: f64, segs: &[([f64; 2], [f64; 2])]) -> f64 {
    let mut best = f64::INFINITY;
    for &(a, b) in segs {
        let vx = b[0] - a[0];
        let vy = b[1] - a[1];
        let l2 = vx * vx + vy * vy;
        let d = if l2 < 1e-9 {
            (px - a[0]).hypot(py - a[1])
        } else {
            let t = (((px - a[0]) * vx + (py - a[1]) * vy) / l2).clamp(0.0, 1.0);
            (px - (a[0] + t * vx)).hypot(py - (a[1] + t * vy))
        };
        if d < best {
            best = d;
        }
    }
    best
}

fn round_mm(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

/// Extract short barcode/QR ID (e.g. `S01_03`, `S14_15`, `SW_65`) regardless of token order,
/// checking the filename stem first and falling back to the internal STEP `PRODUCT` name.
pub fn extract_short_id(file_stem: &str, product_name: Option<&str>) -> String {
    if let Some(id) = parse_short_id_from_text(file_stem) {
        return id;
    }
    if let Some(prod) = product_name {
        if let Some(id) = parse_short_id_from_text(prod) {
            return id;
        }
    }
    file_stem.to_string()
}

fn parse_short_id_from_text(text: &str) -> Option<String> {
    let tokens: Vec<&str> = text
        .split(|c: char| c == '_' || c == ' ' || c == '-')
        .filter(|t| !t.is_empty())
        .collect();

    let mut cabinet: Option<(usize, String)> = None;
    let mut part_p: Option<String> = None;
    let mut pure_nums: Vec<(usize, &str)> = Vec::new();
    let mut is_wspolne = false;

    for (idx, &tok) in tokens.iter().enumerate() {
        let up = tok.to_ascii_uppercase();
        if up.starts_with('S') && up.len() >= 2 && up[1..].chars().all(|c| c.is_ascii_digit()) {
            if cabinet.is_none() {
                cabinet = Some((idx, up));
            }
        } else if up == "SWSPOLNE" || up == "WSP" || up == "WSPOLNE" {
            is_wspolne = true;
        } else if up.starts_with('P')
            && up.len() >= 2
            && up[1..].chars().all(|c| c.is_ascii_digit())
        {
            if part_p.is_none() {
                part_p = Some(up[1..].to_string());
            }
        } else if (1..=4).contains(&tok.len()) && tok.chars().all(|c| c.is_ascii_digit()) {
            pure_nums.push((idx, tok));
        }
    }

    if let Some((s_idx, s_code)) = cabinet {
        if let Some(p_num) = part_p {
            return Some(format!("{s_code}_{p_num}"));
        }
        if let Some(&(_, num)) = pure_nums.iter().find(|&&(i, _)| i == s_idx + 1) {
            return Some(format!("{s_code}_{num}"));
        }
        if let Some(&(_, num)) = pure_nums.first() {
            return Some(format!("{s_code}_{num}"));
        }
        return Some(s_code);
    }

    if is_wspolne {
        if let Some(p_num) = part_p {
            return Some(format!("SW_{p_num}"));
        }
        if let Some(&(_, num)) = pure_nums.first() {
            return Some(format!("SW_{num}"));
        }
    }

    None
}

fn axial_interval(origin: Vec3, axis: Vec3, verts: &[Vec3]) -> Option<(f64, f64)> {
    if verts.is_empty() {
        return None;
    }
    let mut t_min = f64::INFINITY;
    let mut t_max = f64::NEG_INFINITY;
    for v in verts {
        let t = v.sub(origin).dot(axis);
        t_min = t_min.min(t);
        t_max = t_max.max(t);
    }
    Some((t_min, t_max))
}

fn group_coaxial_cylinders(cyls: &[StepCylinderFace]) -> Vec<CylinderGroup> {
    let mut groups: Vec<CylinderGroup> = Vec::new();
    for c in cyls {
        let mut matched = false;
        for g in &mut groups {
            if (g.radius - c.radius).abs() < 0.15
                && g.axis.dot(c.axis).abs() > 0.995
                && point_to_line_dist(c.origin, g.origin, g.axis) < 0.15
            {
                let overlaps = match (
                    axial_interval(g.origin, g.axis, &g.vertices),
                    axial_interval(g.origin, g.axis, &c.vertices),
                ) {
                    (Some((g0, g1)), Some((c0, c1))) => g0 <= c1 + 0.5 && c0 <= g1 + 0.5,
                    _ => true,
                };
                if overlaps {
                    g.vertices.extend_from_slice(&c.vertices);
                    g.circle_edges.extend_from_slice(&c.circle_edges);
                    matched = true;
                    break;
                }
            }
        }
        if !matched {
            groups.push(CylinderGroup {
                origin: c.origin,
                axis: c.axis,
                radius: c.radius,
                vertices: c.vertices.clone(),
                circle_edges: c.circle_edges.clone(),
            });
        }
    }

    let mut merged = true;
    while merged {
        merged = false;
        'outer: for i in 0..groups.len() {
            for j in (i + 1)..groups.len() {
                let same_line = (groups[i].radius - groups[j].radius).abs() < 0.15
                    && groups[i].axis.dot(groups[j].axis).abs() > 0.995
                    && point_to_line_dist(groups[j].origin, groups[i].origin, groups[i].axis)
                        < 0.15;
                if !same_line {
                    continue;
                }
                let overlaps = match (
                    axial_interval(groups[i].origin, groups[i].axis, &groups[i].vertices),
                    axial_interval(groups[i].origin, groups[i].axis, &groups[j].vertices),
                ) {
                    (Some((a0, a1)), Some((b0, b1))) => a0 <= b1 + 0.5 && b0 <= a1 + 0.5,
                    _ => true,
                };
                if overlaps {
                    let other = groups.remove(j);
                    groups[i].vertices.extend(other.vertices);
                    groups[i].circle_edges.extend(other.circle_edges);
                    merged = true;
                    break 'outer;
                }
            }
        }
    }

    groups
}

fn point_to_line_dist(p: Vec3, line_pt: Vec3, line_dir: Vec3) -> f64 {
    let d = p.sub(line_pt);
    d.cross(line_dir).len()
}

fn is_full_360_hole(g: &CylinderGroup) -> bool {
    if g.circle_edges.iter().any(|e| e.is_full_circle) {
        return true;
    }
    let mut stations: Vec<(f64, f64)> = Vec::new();
    for e in &g.circle_edges {
        if (e.radius - g.radius).abs() > 0.2 {
            continue;
        }
        let proj = e.center.sub(g.origin).dot(g.axis);
        if let Some(st) = stations.iter_mut().find(|(p, _)| (*p - proj).abs() < 0.25) {
            st.1 += e.sweep_deg;
        } else {
            stations.push((proj, e.sweep_deg));
        }
    }
    stations.iter().any(|(_, sweep)| *sweep >= 355.0)
}

fn classify_lamello_p14(
    g: &CylinderGroup,
    l: f64,
    w: f64,
    t: f64,
    opts: &ConvertOptions,
) -> Option<Operation> {
    if g.vertices.is_empty() {
        return None;
    }

    let (t_min, t_max) = axial_interval(g.origin, g.axis, &g.vertices)?;
    let t_mid = 0.5 * (t_min + t_max);
    let mid = Vec3::new(
        g.origin.x + g.axis.x * t_mid,
        g.origin.y + g.axis.y * t_mid,
        g.origin.z + g.axis.z * t_mid,
    );

    if g.axis.z.abs() < 0.05 && (mid.z > t + 5.0 || mid.z < -5.0) {
        let (face, z_face, depth) = if mid.z > t {
            (5u8, t, g.radius - (mid.z - t))
        } else {
            (6u8, 0.0, g.radius - (-mid.z))
        };
        if !(10.0..=18.0).contains(&depth) {
            return None;
        }
        let direction = if g.axis.x.abs() > 0.9 { 'Y' } else { 'X' };
        return Some(Operation::LamelloP14 {
            face,
            direction,
            x: mid.x,
            y: mid.y,
            z: z_face,
            length: opts.lamello_slot_length,
            width: opts.lamello_surface_width,
            max_depth: opts.lamello_surface_depth,
        });
    }

    if g.axis.z.abs() > 0.95 && mid.z > 1.0 && mid.z < t - 1.0 {
        let (face, direction, ex, ey, depth) = if mid.y > w + 5.0 {
            (1u8, 'X', mid.x, w, g.radius - (mid.y - w))
        } else if mid.y < -5.0 {
            (2u8, 'X', mid.x, 0.0, g.radius - (-mid.y))
        } else if mid.x > l + 5.0 {
            (3u8, 'Y', l, mid.y, g.radius - (mid.x - l))
        } else if mid.x < -5.0 {
            (4u8, 'Y', 0.0, mid.y, g.radius - (-mid.x))
        } else {
            return None;
        };

        if !(10.0..=18.0).contains(&depth) {
            return None;
        }

        return Some(Operation::LamelloP14 {
            face,
            direction,
            x: ex,
            y: ey,
            z: mid.z,
            length: opts.lamello_slot_length,
            width: opts.lamello_edge_width,
            max_depth: opts.lamello_edge_depth,
        });
    }

    None
}

fn classify_vertical_hole(
    g: &CylinderGroup,
    dia: f64,
    thickness: f64,
    opts: &ConvertOptions,
) -> Option<Operation> {
    if g.vertices.is_empty() {
        return None;
    }
    let z_min = g.vertices.iter().map(|v| v.z).fold(f64::INFINITY, f64::min);
    let z_max = g
        .vertices
        .iter()
        .map(|v| v.z)
        .fold(f64::NEG_INFINITY, f64::max);

    let touches_top = (z_max - thickness).abs() < 0.6;
    let touches_bot = z_min.abs() < 0.6;

    if touches_top && touches_bot {
        return Some(Operation::VerticalDrill {
            face: 5,
            x: g.origin.x,
            y: g.origin.y,
            diameter: dia,
            depth: thickness,
            is_through: true,
        });
    }

    let (face, raw_depth) = if touches_top {
        (5u8, thickness - z_min)
    } else if touches_bot {
        (6u8, z_max)
    } else {
        return None;
    };

    if raw_depth < 0.5 {
        return None;
    }

    let depth = apply_drill_tip_118(raw_depth, dia, opts.drill_tip_118_max_dia);
    Some(Operation::VerticalDrill {
        face,
        x: g.origin.x,
        y: g.origin.y,
        diameter: dia,
        depth,
        is_through: false,
    })
}

fn classify_horizontal_hole(
    g: &CylinderGroup,
    dia: f64,
    l: f64,
    w: f64,
    t: f64,
    opts: &ConvertOptions,
) -> Option<Operation> {
    if g.vertices.is_empty() {
        return None;
    }
    if g.origin.z < 1.0 || g.origin.z > t - 1.0 {
        return None;
    }

    let (face, ex, ey, raw_depth, inner_coord, axis_is_x) = if g.axis.x.abs() > 0.99 {
        let x_min = g.vertices.iter().map(|v| v.x).fold(f64::INFINITY, f64::min);
        let x_max = g
            .vertices
            .iter()
            .map(|v| v.x)
            .fold(f64::NEG_INFINITY, f64::max);
        if x_min.abs() < 0.6 && x_max < l - 0.6 {
            (4u8, 0.0, g.origin.y, x_max, x_max, true)
        } else if (x_max - l).abs() < 0.6 && x_min > 0.6 {
            (3u8, l, g.origin.y, l - x_min, x_min, true)
        } else {
            return None;
        }
    } else {
        let y_min = g.vertices.iter().map(|v| v.y).fold(f64::INFINITY, f64::min);
        let y_max = g
            .vertices
            .iter()
            .map(|v| v.y)
            .fold(f64::NEG_INFINITY, f64::max);
        if y_min.abs() < 0.6 && y_max < w - 0.6 {
            (2u8, g.origin.x, 0.0, y_max, y_max, false)
        } else if (y_max - w).abs() < 0.6 && y_min > 0.6 {
            (1u8, g.origin.x, w, w - y_min, y_min, false)
        } else {
            return None;
        }
    };

    if raw_depth < 1.0 {
        return None;
    }

    let has_circular_bottom = g.circle_edges.iter().any(|e| {
        let coord = if axis_is_x { e.center.x } else { e.center.y };
        (coord - inner_coord).abs() < 0.4
    });

    let mut depth = if has_circular_bottom {
        apply_drill_tip_118(raw_depth, dia, opts.drill_tip_118_max_dia)
    } else {
        raw_depth + opts.horizontal_no_bottom_allowance
    };

    if depth > opts.max_side_drill_depth {
        depth = opts.max_side_drill_depth;
    }

    Some(Operation::HorizontalDrill {
        face,
        x: ex,
        y: ey,
        z: g.origin.z,
        diameter: dia,
        depth,
    })
}

fn apply_drill_tip_118(raw_depth: f64, dia: f64, max_dia: f64) -> f64 {
    if dia <= max_dia {
        raw_depth + (dia / 2.0) / (59.0_f64.to_radians().tan())
    } else {
        raw_depth
    }
}

fn round_dia(d: f64) -> f64 {
    (d * 10.0).round() / 10.0
}

#[allow(clippy::too_many_arguments)]
pub fn is_hole_in_edge_lamello_zone(
    lam_face: u8,
    lam_x: f64,
    lam_y: f64,
    hole_x: f64,
    hole_y: f64,
    hole_dia: f64,
    panel_length: f64,
    panel_width: f64,
) -> bool {
    if !(4.0..=10.5).contains(&hole_dia) {
        return false;
    }
    let (along_dist, inward_dist) = match lam_face {
        1 => ((hole_x - lam_x).abs(), panel_width - hole_y),
        2 => ((hole_x - lam_x).abs(), hole_y),
        3 => ((hole_y - lam_y).abs(), panel_length - hole_x),
        4 => ((hole_y - lam_y).abs(), hole_x),
        _ => return false,
    };
    along_dist <= 28.0 && (1.5..=18.5).contains(&inward_dist)
}

#[allow(clippy::too_many_arguments)]
fn should_flip_top_bottom(
    lamellos: &[Operation],
    cabineos: &[Operation],
    grooves: &[Operation],
    mills: &[Operation],
    drills: &[Operation],
    length: f64,
    width: f64,
    opts: &ConvertOptions,
) -> bool {
    let lamello_f5 = lamellos
        .iter()
        .filter(|o| matches!(o, Operation::LamelloP14 { face: 5, .. }))
        .count();
    let lamello_f6 = lamellos
        .iter()
        .filter(|o| matches!(o, Operation::LamelloP14 { face: 6, .. }))
        .count();

    // Nutowania / wręgi wybrane lub oznaczone do wykonania tarczą (4..=12 mm) — tak jak Lamello P14
    // ZAWSZE obracamy do góry (Face 5), bo tylko u góry jest tarcza piły!
    // Frezowanie (MillPocket oraz Groove z prefer_saw=false lub poza zakresem tarczy) może być wykonywane z obu stron.
    let saw_grv_f5 = grooves
        .iter()
        .filter(|o| {
            matches!(
                **o,
                Operation::Groove {
                    face: 5,
                    width,
                    prefer_saw: true,
                    ..
                } if groove_can_use_saw_width(width, opts.saw_blade_thickness, opts.max_saw_groove_width)
            )
        })
        .count();
    let saw_grv_f6 = grooves
        .iter()
        .filter(|o| {
            matches!(
                **o,
                Operation::Groove {
                    face: 6,
                    width,
                    prefer_saw: true,
                    ..
                } if groove_can_use_saw_width(width, opts.saw_blade_thickness, opts.max_saw_groove_width)
            )
        })
        .count();

    let top_only_f5 = lamello_f5 + saw_grv_f5;
    let top_only_f6 = lamello_f6 + saw_grv_f6;

    if (top_only_f5 == 0) != (top_only_f6 == 0) {
        return top_only_f6 > 0;
    }
    if top_only_f5 > 0 && top_only_f6 > 0 && top_only_f6 != top_only_f5 {
        return top_only_f6 > top_only_f5;
    }

    // Cabineo z kołnierzem pod zaślepkę preferuje górne wrzeciono ATC (Face 5)
    let cab_f5 = cabineos
        .iter()
        .filter(|o| matches!(o, Operation::LamelloCabineo { face: 5, .. }))
        .count();
    let cab_f6 = cabineos
        .iter()
        .filter(|o| matches!(o, Operation::LamelloCabineo { face: 6, .. }))
        .count();
    if cab_f6 != cab_f5 {
        return cab_f6 > cab_f5;
    }

    // Pozostałe nuty/wręgi frezowane (gdy nie ma Lamello ani tarczy narzucających stronę)
    let router_grv_f5 = grooves
        .iter()
        .filter(|o| matches!(o, Operation::Groove { face: 5, .. }))
        .count()
        .saturating_sub(saw_grv_f5);
    let router_grv_f6 = grooves
        .iter()
        .filter(|o| matches!(o, Operation::Groove { face: 6, .. }))
        .count()
        .saturating_sub(saw_grv_f6);

    let mill_f5 = mills
        .iter()
        .filter(|o| {
            matches!(
                o,
                Operation::MillPocket {
                    face: 5,
                    is_through: false,
                    ..
                }
            )
        })
        .count();
    let mill_f6 = mills
        .iter()
        .filter(|o| {
            matches!(
                o,
                Operation::MillPocket {
                    face: 6,
                    is_through: false,
                    ..
                }
            )
        })
        .count();

    let mut imbus_f5 = 0usize;
    let mut imbus_f6 = 0usize;
    for l in lamellos {
        if let Operation::LamelloP14 { face, x, y, .. } = *l {
            if (1..=4).contains(&face) {
                for d in drills {
                    if let Operation::VerticalDrill {
                        face: df,
                        x: dx,
                        y: dy,
                        diameter,
                        is_through: false,
                        ..
                    } = *d
                    {
                        if is_hole_in_edge_lamello_zone(
                            face, x, y, dx, dy, diameter, length, width,
                        ) {
                            if df == 5 {
                                imbus_f5 += 1;
                            } else if df == 6 {
                                imbus_f6 += 1;
                            }
                        }
                    }
                }
            }
        }
    }

    let blind_f5 = drills
        .iter()
        .filter(|d| {
            matches!(
                d,
                Operation::VerticalDrill {
                    face: 5,
                    is_through: false,
                    ..
                }
            )
        })
        .count();
    let blind_f6 = drills
        .iter()
        .filter(|d| {
            matches!(
                d,
                Operation::VerticalDrill {
                    face: 6,
                    is_through: false,
                    ..
                }
            )
        })
        .count();

    if top_only_f5 > 0 && top_only_f6 > 0 {
        let total_f5 = top_only_f5 + router_grv_f5 + mill_f5 + imbus_f5 + blind_f5;
        let total_f6 = top_only_f6 + router_grv_f6 + mill_f6 + imbus_f6 + blind_f6;
        if total_f6 != total_f5 {
            return total_f6 > total_f5;
        }
    }

    let all_mill_f5 = mill_f5 + router_grv_f5;
    let all_mill_f6 = mill_f6 + router_grv_f6;
    if all_mill_f6 != all_mill_f5 {
        return all_mill_f6 > all_mill_f5;
    }

    if imbus_f6 != imbus_f5 {
        return imbus_f6 > imbus_f5;
    }

    blind_f6 > blind_f5
}

/// Flip panel 180° around Y axis: `x -> L - x, y -> y, z -> T - z, Face 5 <-> 6, Face 3 <-> 4`
fn flip_operations_around_y(ops: &mut [Operation], length: f64, thickness: f64) {
    for op in ops {
        match op {
            Operation::VerticalDrill {
                face,
                x,
                is_through,
                ..
            } => {
                *x = length - *x;
                if !*is_through {
                    *face = if *face == 5 { 6 } else { 5 };
                }
            }
            Operation::HorizontalDrill { face, x, z, .. } => {
                *x = length - *x;
                *z = thickness - *z;
                *face = match *face {
                    3 => 4,
                    4 => 3,
                    other => other,
                };
            }
            Operation::LamelloP14 { face, x, z, .. } => {
                *x = length - *x;
                *z = thickness - *z;
                *face = match *face {
                    5 => 6,
                    6 => 5,
                    3 => 4,
                    4 => 3,
                    other => other,
                };
            }
            Operation::LamelloCabineo {
                face,
                edge_face,
                x,
                drills,
                body_contour,
                collar_contour,
                ..
            } => {
                *x = length - *x;
                *face = if *face == 5 { 6 } else { 5 };
                *edge_face = match *edge_face {
                    3 => 4,
                    4 => 3,
                    other => other,
                };
                for d in drills.iter_mut() {
                    d.0 = length - d.0;
                }
                for p in body_contour.iter_mut() {
                    p.x = length - p.x;
                }
                reverse_loop_after_reflection(body_contour);
                if !collar_contour.is_empty() {
                    for p in collar_contour.iter_mut() {
                        p.x = length - p.x;
                    }
                    reverse_loop_after_reflection(collar_contour);
                }
            }
            Operation::Groove {
                face,
                x,
                end_x,
                z,
                end_z,
                ..
            } => {
                *x = length - *x;
                *end_x = length - *end_x;
                *z = thickness - *z;
                *end_z = thickness - *end_z;
                *face = if *face == 5 { 6 } else { 5 };
            }
            Operation::MillPocket {
                face,
                is_through,
                circle,
                contour,
                ..
            } => {
                if !*is_through {
                    *face = if *face == 5 { 6 } else { 5 };
                }
                if let Some((cx, _, _)) = circle.as_mut() {
                    *cx = length - *cx;
                }
                for p in contour.iter_mut() {
                    p.x = length - p.x;
                }
                reverse_loop_after_reflection(contour);
            }
            Operation::ContourCut {
                chain,
                entry_edge_face,
                exit_edge_face,
                scrap_poly,
                ..
            } => {
                let map_f = |f: u8| match f {
                    3 => 4,
                    4 => 3,
                    other => other,
                };
                let new_entry = map_f(*exit_edge_face);
                let new_exit = map_f(*entry_edge_face);
                *entry_edge_face = new_entry;
                *exit_edge_face = new_exit;

                for p in chain.iter_mut() {
                    p.x = length - p.x;
                }
                reverse_open_chain_after_reflection(chain);

                for p in scrap_poly.iter_mut() {
                    p.x = length - p.x;
                }
                reverse_loop_after_reflection(scrap_poly);
            }
        }
    }
}
