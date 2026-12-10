use crate::dxf_writer::is_pure_bounding_rect;
use crate::model::{
    MillOffsetSide, MillPathConfig, MillStrategy, Operation, PanelProgram, Point2,
    groove_uses_saw_blade, loop_signed_area_2d, reverse_loop_same_coords, tessellate_loop,
};

/// Pojedyncze wyliczone przejście frezowania `Type="3"` gotowe do zapisu w `.scx` oraz do wizualizacji 1:1 w oknie przybliżenia.
#[derive(Debug, Clone)]
pub struct MillPass {
    /// `5` = Górne wrzeciono ATC (dociska z prawej), `6` = Dolne stałe wrzeciono Ø12 (dociska z lewej)
    pub face: u8,
    pub depth: f64,
    pub cutter_dia: f64,
    /// `true` -> `Pocket="1" Closed="1"` (rozbicie całego wnętrza na trociny)
    pub pocket: bool,
    /// `true` -> `Closed="1"`, `false` -> otwarta ścieżka `Closed="0"`
    pub closed: bool,
    /// Atrybut `ToolOffset` w XML `.scx` (`"中"`, `"左"`, `"右"` lub `"Undefined"`)
    pub scx_tool_offset: &'static str,
    /// Wierzchołki zapisywane bezpośrednio do `<Machining>` i `<Lines>` w pliku `.scx`
    pub scx_vertices: Vec<Point2>,
    /// Rzeczywisty tor środka freza w mm (do rysowania pasa o szerokości `cutter_dia` i strzałek posuwu)
    pub centerline_pts: Vec<[f64; 2]>,
    pub label: String,
}

/// Rozwija otwarty łańcuch `Point2` (bez zamykania ostatniego punktu z pierwszym!) na polilinię `[x, y]`.
pub fn tessellate_open_chain(pts: &[Point2], max_step_deg: f64) -> Vec<[f64; 2]> {
    let n = pts.len();
    if n == 0 {
        return Vec::new();
    }
    if n == 1 {
        return vec![[pts[0].x, pts[0].y]];
    }
    let step_rad = max_step_deg.clamp(2.0, 45.0).to_radians();
    let mut out = Vec::with_capacity(n * 2);

    for i in 0..(n - 1) {
        let a = pts[i];
        let b_pt = pts[i + 1];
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
    out.push([pts[n - 1].x, pts[n - 1].y]);
    out
}

/// Odwraca kierunek otwartego łańcucha `Point2` BEZ odbicia lustrzanego (`det = +1`).
pub fn reverse_open_chain_same_coords(pts: &mut [Point2]) {
    let n = pts.len();
    if n < 2 {
        if n == 1 {
            pts[0].bulge = 0.0;
        }
        return;
    }
    let orig = pts.to_vec();
    for k in 0..(n - 1) {
        let src_v = orig[n - 1 - k];
        let prev_seg = n - 2 - k;
        pts[k] = Point2 {
            x: src_v.x,
            y: src_v.y,
            radius2: src_v.radius2,
            bulge: -orig[prev_seg].bulge,
            banded: orig[prev_seg].banded,
        };
    }
    pts[n - 1] = Point2 {
        x: orig[0].x,
        y: orig[0].y,
        radius2: orig[0].radius2,
        bulge: 0.0,
        banded: false,
    };
}

/// Odwraca kierunek otwartego łańcucha `Point2` PO odbiciu lustrzanym współrzędnych (`det = -1`).
pub fn reverse_open_chain_after_reflection(pts: &mut [Point2]) {
    let n = pts.len();
    if n < 2 {
        if n == 1 {
            pts[0].bulge = 0.0;
        }
        return;
    }
    let orig = pts.to_vec();
    for k in 0..(n - 1) {
        let src_v = orig[n - 1 - k];
        let prev_seg = n - 2 - k;
        pts[k] = Point2 {
            x: src_v.x,
            y: src_v.y,
            radius2: src_v.radius2,
            bulge: orig[prev_seg].bulge,
            banded: orig[prev_seg].banded,
        };
    }
    pts[n - 1] = Point2 {
        x: orig[0].x,
        y: orig[0].y,
        radius2: orig[0].radius2,
        bulge: 0.0,
        banded: false,
    };
}

/// Wykrywa wszystkie podcięcia w konturze zewnętrznym `<Outline>` względem prostokąta gabarytowego `[0..Length] × [0..Width]`
/// (wycięcia narożne L, zaokrąglenia naroży, podcięcia cokołowe oraz wcięcia U w krawędzi).
pub fn detect_contour_undercuts(
    outline: &[Point2],
    length: f64,
    width: f64,
    default_lead_mm: f64,
) -> Vec<Operation> {
    if outline.len() < 3 || length <= 1.0 || width <= 1.0 {
        return Vec::new();
    }
    if is_pure_bounding_rect(outline, length, width) {
        return Vec::new();
    }

    let mut pts = outline.to_vec();
    // W układzie (x, y) ujemne pole oznacza obieg CW na ekranie: wnętrze formatki leży zawsze po PRAWEJ stronie posuwu,
    // a odcinany odpad leży zawsze po LEWEJ stronie posuwu!
    if loop_signed_area_2d(&pts) > 0.0 {
        reverse_loop_same_coords(&mut pts);
    }

    let n = pts.len();
    const WALL_TOL: f64 = 0.55;
    let mut edge_walls: Vec<Option<u8>> = Vec::with_capacity(n);
    for i in 0..n {
        let a = pts[i];
        let b = pts[(i + 1) % n];
        if a.bulge.abs() > 1e-5 {
            edge_walls.push(None);
        } else {
            edge_walls.push(segment_wall_face(a, b, length, width, WALL_TOL));
        }
    }

    let Some(first_wall_idx) = edge_walls.iter().position(|w| w.is_some()) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    let mut step = 1usize;
    while step <= n {
        let e_idx = (first_wall_idx + step) % n;
        if edge_walls[e_idx].is_none() {
            let run_start_edge = e_idx;
            let mut run_len = 1usize;
            while step + run_len <= n && edge_walls[(first_wall_idx + step + run_len) % n].is_none()
            {
                run_len += 1;
            }
            let prev_wall_edge = (run_start_edge + n - 1) % n;
            let next_wall_edge = (run_start_edge + run_len) % n;

            let mut chain: Vec<Point2> = Vec::with_capacity(run_len + 1);
            for k in 0..run_len {
                let vi = (run_start_edge + k) % n;
                chain.push(pts[vi]);
            }
            let end_vi = (run_start_edge + run_len) % n;
            chain.push(Point2::new(pts[end_vi].x, pts[end_vi].y));

            let tess = tessellate_open_chain(&chain, 6.0);
            let max_inward = max_inward_depth_from_bbox(&tess, length, width);
            let path_len = polyline_length(&tess);

            if max_inward >= 0.8 && path_len >= 1.5 {
                let entry_face = edge_walls[prev_wall_edge]
                    .or_else(|| point_wall_face(chain[0], length, width, 1.5))
                    .unwrap_or(2);
                let exit_face = edge_walls[next_wall_edge]
                    .or_else(|| point_wall_face(*chain.last().unwrap(), length, width, 1.5))
                    .unwrap_or(entry_face);

                let scrap_poly = build_scrap_polygon(&chain, entry_face, exit_face, length, width);

                out.push(Operation::ContourCut {
                    chain,
                    entry_edge_face: entry_face,
                    exit_edge_face: exit_face,
                    scrap_poly,
                    mill_config: MillPathConfig::with_lead(default_lead_mm),
                });
            }

            step += run_len;
        } else {
            step += 1;
        }
    }

    out
}

/// Sprawdza, czy dana operacja jest wykonywana wrzecionem frezującym (`Type="3"`) i podlega edycji w okienku ścieżki.
pub fn is_editable_milling_op(
    op: &Operation,
    saw_thickness: f64,
    max_saw_width: f64,
) -> bool {
    match *op {
        Operation::MillPocket { .. } | Operation::ContourCut { .. } => true,
        Operation::Groove {
            face,
            y,
            end_y,
            width,
            is_rabbet,
            prefer_saw,
            ..
        } => !groove_uses_saw_blade(
            face,
            y,
            end_y,
            width,
            is_rabbet,
            prefer_saw,
            saw_thickness,
            max_saw_width,
        ),
        _ => false,
    }
}

/// Wylicza kompletną listę przejść frezowania `Type="3"` dla danej operacji (wspólne źródło prawdy dla `.scx` i podglądu w przybliżeniu).
pub fn plan_operation_passes(
    op: &Operation,
    panel: &PanelProgram,
    top_router_dia: f64,
    bottom_spindle_dia: f64,
    saw_thickness: f64,
    max_saw_width: f64,
) -> Vec<MillPass> {
    let top_d = top_router_dia.max(2.0);
    let bot_d = bottom_spindle_dia.max(2.0);

    match op {
        Operation::MillPocket {
            face,
            depth,
            is_through,
            contour,
            mill_config,
            ..
        } => plan_mill_pocket_passes(
            *face,
            *depth,
            *is_through,
            contour,
            mill_config,
            panel,
            top_d,
            bot_d,
        ),

        Operation::Groove {
            face,
            x,
            y,
            end_x,
            end_y,
            depth,
            width,
            is_rabbet,
            prefer_saw,
            mill_config,
            ..
        } => {
            if groove_uses_saw_blade(
                *face,
                *y,
                *end_y,
                *width,
                *is_rabbet,
                *prefer_saw,
                saw_thickness,
                max_saw_width,
            ) {
                return Vec::new();
            }
            plan_router_groove_passes(
                *face,
                *x,
                *y,
                *end_x,
                *end_y,
                *depth,
                *width,
                *is_rabbet,
                mill_config,
                panel,
                top_d,
                bot_d,
            )
        }

        Operation::ContourCut {
            chain,
            entry_edge_face,
            exit_edge_face,
            scrap_poly,
            mill_config,
        } => plan_contour_cut_passes(
            chain,
            *entry_edge_face,
            *exit_edge_face,
            scrap_poly,
            mill_config,
            panel,
            top_d,
            bot_d,
        ),

        _ => Vec::new(),
    }
}

#[allow(clippy::too_many_arguments)]
fn plan_mill_pocket_passes(
    base_face: u8,
    depth: f64,
    is_through: bool,
    contour: &[Point2],
    cfg: &MillPathConfig,
    panel: &PanelProgram,
    top_d: f64,
    bot_d: f64,
) -> Vec<MillPass> {
    if contour.len() < 2 {
        return Vec::new();
    }
    let face = if cfg.swap_spindles {
        if base_face == 5 { 6 } else { 5 }
    } else {
        base_face
    };
    let cutter_dia = if face == 6 { bot_d } else { top_d };
    let eff_depth = if is_through || depth >= panel.thickness - 0.05 {
        panel.thickness + 0.1
    } else {
        depth
    };

    let mut loop_pts = contour.to_vec();
    if cfg.reverse_direction {
        reverse_loop_same_coords(&mut loop_pts);
    }

    // Domyślnie dla wszystkich gniazd wewnętrznych: Pocket="1" Closed="1" (wszystko na trociny!)
    let use_pocket = !matches!(
        cfg.strategy,
        MillStrategy::ContourSingleSpindle | MillStrategy::SingleLine
    );

    if use_pocket {
        let mut center_poly = tessellate_loop(&loop_pts, 8.0);
        if let Some(&first) = center_poly.first() {
            center_poly.push(first);
        }
        vec![MillPass {
            face,
            depth: eff_depth,
            cutter_dia,
            pocket: true,
            closed: true,
            scx_tool_offset: "Undefined",
            scx_vertices: loop_pts,
            centerline_pts: center_poly,
            label: format!(
                "F{face} {} · Kieszeń na trociny (Pocket=1)",
                if face == 5 { "Góra ATC" } else { "Dół Ø12" }
            ),
        }]
    } else {
        // Objazd po obwodzie z opcjonalną korektą
        let raw_poly = tessellate_loop(&loop_pts, 6.0);
        let r = cutter_dia * 0.5;
        let shift = match cfg.offset_side {
            MillOffsetSide::Center => 0.0,
            MillOffsetSide::Left => r,
            MillOffsetSide::Right => -r,
            MillOffsetSide::Auto => {
                // Wewnątrz otworu: odsuń do środka otworu
                if loop_signed_area_2d(&loop_pts) < 0.0 {
                    -r
                } else {
                    r
                }
            }
        };
        let shifted = offset_closed_polygon(&raw_poly, shift);
        let scx_v: Vec<Point2> = if cfg.bake_geometric_offset || shift.abs() < 1e-4 {
            shifted.iter().map(|p| Point2::new(p[0], p[1])).collect()
        } else {
            loop_pts
        };
        let scx_off = if cfg.bake_geometric_offset || shift.abs() < 1e-4 {
            "中"
        } else if shift > 0.0 {
            "左"
        } else {
            "右"
        };
        let mut c_pts = shifted;
        if let Some(&first) = c_pts.first() {
            c_pts.push(first);
        }
        vec![MillPass {
            face,
            depth: eff_depth,
            cutter_dia,
            pocket: false,
            closed: true,
            scx_tool_offset: scx_off,
            scx_vertices: scx_v,
            centerline_pts: c_pts,
            label: format!(
                "F{face} {} · Objazd zamknięty (Pocket=0)",
                if face == 5 { "Góra ATC" } else { "Dół Ø12" }
            ),
        }]
    }
}

#[allow(clippy::too_many_arguments)]
fn plan_router_groove_passes(
    base_face: u8,
    x: f64,
    y: f64,
    end_x: f64,
    end_y: f64,
    depth: f64,
    width: f64,
    is_rabbet: bool,
    cfg: &MillPathConfig,
    panel: &PanelProgram,
    top_d: f64,
    bot_d: f64,
) -> Vec<MillPass> {
    let dx0 = end_x - x;
    let dy0 = end_y - y;
    let seg_len = dx0.hypot(dy0);
    if seg_len <= 0.1 || width <= 0.1 {
        return Vec::new();
    }

    let eff_depth = if depth >= panel.thickness - 0.05 {
        panel.thickness + 0.1
    } else {
        depth
    };

    let nominal_d = if base_face == 6 { bot_d } else { top_d };
    // Wręg o szerokości <= Ø12 domyślnie jedzie JEDNĄ LINIĄ (SingleLine);
    // szeroki wręg/nuta (> Ø12) lub wewnętrzna wąska nuta jedzie jako kieszeń (PocketTrociny), chyba że użytkownik wymusił inaczej.
    let resolved_strategy = match cfg.strategy {
        MillStrategy::Auto => {
            if is_rabbet && width <= nominal_d + 0.05 {
                let (ea, eb) = groove_crossed_edge_faces(x, y, end_x, end_y, panel.length, panel.width);
                let both_ends_banded = ea.is_some_and(|f| panel.edges.get(f) > 0.01)
                    && eb.is_some_and(|f| panel.edges.get(f) > 0.01);
                if both_ends_banded && base_face == 5 && eff_depth >= panel.thickness - 0.05 {
                    MillStrategy::ContourDualSpindle
                } else {
                    MillStrategy::SingleLine
                }
            } else if !is_rabbet && (width - nominal_d).abs() <= 0.25 {
                MillStrategy::SingleLine
            } else {
                MillStrategy::PocketTrociny
            }
        }
        other => other,
    };

    if resolved_strategy == MillStrategy::PocketTrociny {
        let face = if cfg.swap_spindles {
            if base_face == 5 { 6 } else { 5 }
        } else {
            base_face
        };
        let cutter_dia = if face == 6 { bot_d } else { top_d };
        let ux = dx0 / seg_len;
        let uy = dy0 / seg_len;
        let nx = -uy;
        let ny = ux;
        let hw = width * 0.5;
        // Dla wręgu otwartego wysuń końce kieszeni o 1.5 mm poza krawędź, aby nie zostawić promienia na wejściu/wyjściu
        let ext = if is_rabbet { 2.0 } else { 0.0 };
        let sx = x - ux * ext;
        let sy = y - uy * ext;
        let ex = end_x + ux * ext;
        let ey = end_y + uy * ext;

        let mut rect_pts = vec![
            Point2::new(sx - nx * hw, sy - ny * hw),
            Point2::new(ex - nx * hw, ey - ny * hw),
            Point2::new(ex + nx * hw, ey + ny * hw),
            Point2::new(sx + nx * hw, sy + ny * hw),
        ];
        if cfg.reverse_direction {
            reverse_loop_same_coords(&mut rect_pts);
        }
        let mut c_pts = tessellate_loop(&rect_pts, 10.0);
        if let Some(&f) = c_pts.first() {
            c_pts.push(f);
        }
        return vec![MillPass {
            face,
            depth: eff_depth,
            cutter_dia,
            pocket: true,
            closed: true,
            scx_tool_offset: "Undefined",
            scx_vertices: rect_pts,
            centerline_pts: c_pts,
            label: format!(
                "F{face} {} · Kieszeń na trociny ({:.1} mm)",
                if face == 5 { "Góra ATC" } else { "Dół Ø12" },
                width
            ),
        }];
    }

    // Wyznacz ściankę wręgu (linia referencyjna, przy której zostaje właściwa formatka)
    // Ustaw kierunek bazowy A -> B tak, aby właściwa formatka leżała po PRAWEJ stronie wektora A -> B!
    let (mut ax, mut ay, mut bx, mut by, has_board_on_right) =
        orient_rabbet_keep_board_right(x, y, end_x, end_y, width, is_rabbet, panel.length, panel.width);

    // Sprawdź, czy na końcach A i B są naklejone obrzeża
    let end_a_face = point_wall_face(Point2::new(ax, ay), panel.length, panel.width, 1.5);
    let end_b_face = point_wall_face(Point2::new(bx, by), panel.length, panel.width, 1.5);
    let a_banded = end_a_face.is_some_and(|f| panel.edges.get(f) > 0.01);
    let b_banded = end_b_face.is_some_and(|f| panel.edges.get(f) > 0.01);

    let lead = cfg.lead_ext_mm.max(0.0);

    if resolved_strategy == MillStrategy::ContourDualSpindle {
        // Dwa wrzeciona: Pass 1 od końca B do punktu podziału, Pass 2 od końca A do punktu podziału
        let (f_main, f_pre) = if cfg.swap_spindles {
            (6u8, 5u8)
        } else {
            (5u8, 6u8)
        };
        let d_main = if f_main == 6 { bot_d } else { top_d };
        let d_pre = if f_pre == 6 { bot_d } else { top_d };

        let len_ab = (bx - ax).hypot(by - ay).max(1.0);
        let ux = (bx - ax) / len_ab;
        let uy = (by - ay) / len_ab;
        // Normalna w LEWO (w stronę odpadu poza krawędź) = (-uy, ux)
        let n_scrap = (-uy, ux);

        let shift_main = compute_line_shift(cfg.offset_side, d_main * 0.5, has_board_on_right);
        let shift_pre = compute_line_shift(cfg.offset_side, d_pre * 0.5, has_board_on_right);

        let split_dist_from_b = if cfg.split_from_exit_mm > 1.0 {
            cfg.split_from_exit_mm.min(len_ab - 4.0).max(4.0)
        } else {
            28.0_f64.min(len_ab * 0.45).max(4.0)
        };
        let overlap_half = (cfg.split_overlap_mm * 0.5).max(1.0);

        // Pass 1 (od B do wnętrza): kierunek -u
        let b_start = (
            bx + ux * lead + n_scrap.0 * shift_pre,
            by + uy * lead + n_scrap.1 * shift_pre,
        );
        let b_stop_dist = (split_dist_from_b + overlap_half).min(len_ab);
        let b_end = (
            bx - ux * b_stop_dist + n_scrap.0 * shift_pre,
            by - uy * b_stop_dist + n_scrap.1 * shift_pre,
        );

        // Pass 2 (od A do wnętrza): kierunek +u
        let a_start = (
            ax - ux * lead + n_scrap.0 * shift_main,
            ay - uy * lead + n_scrap.1 * shift_main,
        );
        let a_stop_dist = (len_ab - split_dist_from_b + overlap_half).min(len_ab);
        let a_end = (
            ax + ux * a_stop_dist + n_scrap.0 * shift_main,
            ay + uy * a_stop_dist + n_scrap.1 * shift_main,
        );

        return vec![
            build_single_segment_pass(
                f_pre,
                eff_depth,
                d_pre,
                b_start,
                b_end,
                (bx + ux * lead, by + uy * lead),
                (bx - ux * b_stop_dist, by - uy * b_stop_dist),
                -shift_pre,
                cfg.bake_geometric_offset,
                format!("1/2: F{f_pre} nacięcie wejściowe od krawędzi"),
            ),
            build_single_segment_pass(
                f_main,
                eff_depth,
                d_main,
                a_start,
                a_end,
                (ax - ux * lead, ay - uy * lead),
                (ax + ux * a_stop_dist, ay + uy * a_stop_dist),
                shift_main,
                cfg.bake_geometric_offset,
                format!("2/2: F{f_main} główne wybranie wręgu"),
            ),
        ];
    }

    // Pojedyncze wrzeciono (SingleLine / ContourSingleSpindle):
    // Jeśli tylko koniec B ma obrzeże, automatycznie odwróć kierunek B -> A (chyba że reverse_direction neguje)
    let auto_rev = !a_banded && b_banded;
    let rev = auto_rev ^ cfg.reverse_direction;
    let mut face = if base_face == 6 {
        6u8
    } else if rev && eff_depth >= panel.thickness - 0.05 {
        // Przy przelotowym wejściu od B (formatka po lewej) dolne wrzeciono dociska z lewej; dla wręgu nieprzelotowego zostaje base_face
        6u8
    } else {
        base_face
    };
    if cfg.swap_spindles {
        face = if face == 5 { 6 } else { 5 };
    }
    let cutter_dia = if face == 6 { bot_d } else { top_d };

    let len_ab = (bx - ax).hypot(by - ay).max(0.5);
    let ux = (bx - ax) / len_ab;
    let uy = (by - ay) / len_ab;
    let n_scrap = (-uy, ux); // lewa strona A->B = w stronę odpadu
    let shift = compute_line_shift(cfg.offset_side, cutter_dia * 0.5, has_board_on_right);

    if rev {
        std::mem::swap(&mut ax, &mut bx);
        std::mem::swap(&mut ay, &mut by);
    }
    let dir_x = if rev { -ux } else { ux };
    let dir_y = if rev { -uy } else { uy };

    let start_on_wall = point_wall_face(Point2::new(ax, ay), panel.length, panel.width, 1.5).is_some();
    let end_on_wall = point_wall_face(Point2::new(bx, by), panel.length, panel.width, 1.5).is_some();
    let ext_in = if start_on_wall { lead } else { 0.0 };
    let ext_out = if end_on_wall { lead } else { 0.0 };

    let ref_s = (ax - dir_x * ext_in, ay - dir_y * ext_in);
    let ref_e = (bx + dir_x * ext_out, by + dir_y * ext_out);
    let cen_s = (ref_s.0 + n_scrap.0 * shift, ref_s.1 + n_scrap.1 * shift);
    let cen_e = (ref_e.0 + n_scrap.0 * shift, ref_e.1 + n_scrap.1 * shift);

    let signed_for_dir = if rev { -shift } else { shift };
    vec![build_single_segment_pass(
        face,
        eff_depth,
        cutter_dia,
        cen_s,
        cen_e,
        ref_s,
        ref_e,
        signed_for_dir,
        cfg.bake_geometric_offset,
        format!(
            "F{face} {} · 1 linia Ø{:.0} (szer. {:.1} mm)",
            if face == 5 { "Góra ATC" } else { "Dół Ø12" },
            cutter_dia,
            width
        ),
    )]
}

#[allow(clippy::too_many_arguments)]
fn build_single_segment_pass(
    face: u8,
    depth: f64,
    cutter_dia: f64,
    cen_s: (f64, f64),
    cen_e: (f64, f64),
    ref_s: (f64, f64),
    ref_e: (f64, f64),
    signed_left_shift: f64,
    bake_offset: bool,
    label: String,
) -> MillPass {
    let (scx_v, scx_off) = if bake_offset || signed_left_shift.abs() < 1e-4 {
        (
            vec![
                Point2::new(cen_s.0, cen_s.1),
                Point2::new(cen_e.0, cen_e.1),
            ],
            "中",
        )
    } else {
        (
            vec![
                Point2::new(ref_s.0, ref_s.1),
                Point2::new(ref_e.0, ref_e.1),
            ],
            if signed_left_shift > 0.0 {
                "左"
            } else {
                "右"
            },
        )
    };
    MillPass {
        face,
        depth,
        cutter_dia,
        pocket: false,
        closed: false,
        scx_tool_offset: scx_off,
        scx_vertices: scx_v,
        centerline_pts: vec![[cen_s.0, cen_s.1], [cen_e.0, cen_e.1]],
        label,
    }
}

#[allow(clippy::too_many_arguments)]
fn plan_contour_cut_passes(
    chain: &[Point2],
    entry_edge_face: u8,
    exit_edge_face: u8,
    scrap_poly: &[Point2],
    cfg: &MillPathConfig,
    panel: &PanelProgram,
    top_d: f64,
    bot_d: f64,
) -> Vec<MillPass> {
    if chain.len() < 2 {
        return Vec::new();
    }
    let full_depth = panel.thickness + 0.1;
    let lead = cfg.lead_ext_mm.max(0.0);

    let active_edges = panel.edges.active_count();
    let has_edge_a = panel.edges.get(entry_edge_face) > 0.01;
    let has_edge_b = panel.edges.get(exit_edge_face) > 0.01;

    // Domyślny dobór strategii pod ochronę obrzeża:
    // - jeśli brak załadowanego CSV (active_edges == 0) albo obie przecinane krawędzie mają obrzeże -> 2 wrzeciona F5 + F6!
    // - jeśli tylko jedna krawędź ma obrzeże -> 1 wrzeciono wchodzące od strony obrzeża!
    let resolved_strategy = match cfg.strategy {
        MillStrategy::Auto => {
            if active_edges == 0 || (has_edge_a && has_edge_b) {
                MillStrategy::ContourDualSpindle
            } else {
                MillStrategy::ContourSingleSpindle
            }
        }
        other => other,
    };

    if resolved_strategy == MillStrategy::PocketTrociny && scrap_poly.len() >= 3 {
        let face = if cfg.swap_spindles { 6u8 } else { 5u8 };
        let cutter_dia = if face == 6 { bot_d } else { top_d };
        let mut expanded_scrap = expand_scrap_poly_into_air(scrap_poly, panel.length, panel.width, 2.5);
        if cfg.reverse_direction {
            reverse_loop_same_coords(&mut expanded_scrap);
        }
        let mut c_pts = tessellate_loop(&expanded_scrap, 8.0);
        if let Some(&f) = c_pts.first() {
            c_pts.push(f);
        }
        return vec![MillPass {
            face,
            depth: full_depth,
            cutter_dia,
            pocket: true,
            closed: true,
            scx_tool_offset: "Undefined",
            scx_vertices: expanded_scrap,
            centerline_pts: c_pts,
            label: format!("F{face} · Wybranie całego naroża na trociny (Pocket=1)"),
        }];
    }

    let base_poly = tessellate_open_chain(chain, 5.0);
    if base_poly.len() < 2 {
        return Vec::new();
    }

    let mut passes: Vec<MillPass> = Vec::new();

    // Sprawdź, czy po odcięciu konturem zostałby luźny klocek (głębokość odpadu > Øfrez + 1.5 mm) -> rozbij najpierw na trociny!
    let max_cutter = top_d.max(bot_d);
    let max_scrap_thickness = estimate_scrap_thickness(scrap_poly, &base_poly);
    let do_hog = cfg
        .hog_scrap_to_sawdust
        .unwrap_or(max_scrap_thickness > max_cutter + 1.5 && scrap_poly.len() >= 3);

    if do_hog && scrap_poly.len() >= 3 {
        let hog_poly = expand_scrap_poly_into_air(scrap_poly, panel.length, panel.width, 2.0);
        let mut c_pts = tessellate_loop(&hog_poly, 8.0);
        if let Some(&f) = c_pts.first() {
            c_pts.push(f);
        }
        passes.push(MillPass {
            face: 5,
            depth: full_depth,
            cutter_dia: top_d,
            pocket: true,
            closed: true,
            scx_tool_offset: "Undefined",
            scx_vertices: hog_poly,
            centerline_pts: c_pts,
            label: "F5 Góra · Rozbicie klocka narożnego na trociny (Pocket=1)".to_string(),
        });
    }

    if resolved_strategy == MillStrategy::ContourDualSpindle {
        // Idąc A -> B: właściwa formatka po PRAWEJ -> F5 Góra dociska z prawej na wejściu A!
        // Idąc B -> A: właściwa formatka po LEWEJ  -> F6 Dół dociska z lewej na wejściu B!
        let (f_from_a, f_from_b) = if cfg.swap_spindles {
            (6u8, 5u8)
        } else {
            (5u8, 6u8)
        };
        let d_a = if f_from_a == 6 { bot_d } else { top_d };
        let d_b = if f_from_b == 6 { bot_d } else { top_d };

        let shift_a = compute_line_shift(cfg.offset_side, d_a * 0.5, true);
        let shift_b = compute_line_shift(cfg.offset_side, d_b * 0.5, true);

        let off_poly_a = offset_open_polyline(&base_poly, shift_a);
        let off_poly_b = offset_open_polyline(&base_poly, shift_b);

        let total_len = polyline_length(&off_poly_b).max(1.0);
        let split_dist_from_a = if cfg.split_from_exit_mm > 1.0 {
            (total_len - cfg.split_from_exit_mm).clamp(2.0, (total_len - 2.0).max(2.0))
        } else {
            find_sharpest_corner_s(&off_poly_b)
                .unwrap_or_else(|| (total_len - 25.0).clamp(total_len * 0.35, total_len * 0.72))
        };
        let ovl = (cfg.split_overlap_mm * 0.5).max(1.0);

        // Ścieżka z wejścia B (w kierunku B -> A, do punktu spotkania z zakładką):
        let mut rev_b = off_poly_b;
        rev_b.reverse();
        let b_take_len = (total_len - split_dist_from_a + ovl).clamp(2.0, total_len);
        let mut sub_b = trim_polyline_from_start(&rev_b, b_take_len);
        extend_polyline_start(&mut sub_b, lead);
        let simp_b = simplify_collinear(&sub_b, 0.03);

        // Ścieżka z wejścia A (w kierunku A -> B, do punktu spotkania z zakładką):
        let total_len_a = polyline_length(&off_poly_a).max(1.0);
        let a_take_len = (split_dist_from_a + ovl).clamp(2.0, total_len_a);
        let mut sub_a = trim_polyline_from_start(&off_poly_a, a_take_len);
        extend_polyline_start(&mut sub_a, lead);
        let simp_a = simplify_collinear(&sub_a, 0.03);

        let mut pass_b = build_open_poly_pass(
            f_from_b,
            full_depth,
            d_b,
            &simp_b,
            format!(
                "1/2: F{f_from_b} {} — wejście od F{exit_edge_face} (docisk obrzeża)",
                if f_from_b == 5 { "Góra" } else { "Dół Ø12" }
            ),
        );
        let mut pass_a = build_open_poly_pass(
            f_from_a,
            full_depth,
            d_a,
            &simp_a,
            format!(
                "2/2: F{f_from_a} {} — wejście od F{entry_edge_face} (docisk obrzeża)",
                if f_from_a == 5 { "Góra" } else { "Dół Ø12" }
            ),
        );

        if cfg.reverse_direction {
            std::mem::swap(&mut pass_a, &mut pass_b);
        }
        passes.push(pass_b);
        passes.push(pass_a);
        return passes;
    }

    // Pojedyncze wrzeciono (ContourSingleSpindle / SingleLine):
    let auto_rev = !has_edge_a && has_edge_b;
    let rev = auto_rev ^ cfg.reverse_direction;
    let mut face = if rev { 6u8 } else { 5u8 };
    if cfg.swap_spindles {
        face = if face == 5 { 6 } else { 5 };
    }
    let cutter_dia = if face == 6 { bot_d } else { top_d };
    let shift = compute_line_shift(cfg.offset_side, cutter_dia * 0.5, true);
    let mut off_poly = offset_open_polyline(&base_poly, shift);
    if rev {
        off_poly.reverse();
    }
    extend_polyline_start(&mut off_poly, lead);
    extend_polyline_end(&mut off_poly, lead);
    let simp = simplify_collinear(&off_poly, 0.03);

    passes.push(build_open_poly_pass(
        face,
        full_depth,
        cutter_dia,
        &simp,
        format!(
            "F{face} {} · Kontur 1 wrzecionem ({} -> {})",
            if face == 5 { "Góra ATC" } else { "Dół Ø12" },
            if rev {
                format!("F{exit_edge_face}")
            } else {
                format!("F{entry_edge_face}")
            },
            if rev {
                format!("F{entry_edge_face}")
            } else {
                format!("F{exit_edge_face}")
            }
        ),
    ));
    passes
}

fn build_open_poly_pass(
    face: u8,
    depth: f64,
    cutter_dia: f64,
    pts: &[[f64; 2]],
    label: String,
) -> MillPass {
    let scx_v: Vec<Point2> = pts.iter().map(|p| Point2::new(p[0], p[1])).collect();
    MillPass {
        face,
        depth,
        cutter_dia,
        pocket: false,
        closed: false,
        scx_tool_offset: "中",
        scx_vertices: scx_v,
        centerline_pts: pts.to_vec(),
        label,
    }
}

fn compute_line_shift(side: MillOffsetSide, r: f64, board_is_on_right: bool) -> f64 {
    // Dodatni shift = przesunięcie w LEWO (n_L = (-ty, tx)) od linii referencyjnej A -> B
    match side {
        MillOffsetSide::Auto => {
            if board_is_on_right {
                r // odpad jest po LEWEJ -> odsuń środek freza o R w lewo (w odpad)
            } else {
                0.0 // wewnętrzna oś nuty
            }
        }
        MillOffsetSide::Center => 0.0,
        MillOffsetSide::Left => r,
        MillOffsetSide::Right => -r,
    }
}

/// Dla wręgu wyznacza linię ścianki wręgu (granicę gotowej płyty) zorientowaną A -> B tak,
/// aby właściwa formatka leżała po PRAWEJ stronie wektora A -> B, a odpad po LEWEJ.
fn orient_rabbet_keep_board_right(
    x: f64,
    y: f64,
    end_x: f64,
    end_y: f64,
    width: f64,
    is_rabbet: bool,
    panel_l: f64,
    panel_w: f64,
) -> (f64, f64, f64, f64, bool) {
    if !is_rabbet {
        return (x, y, end_x, end_y, false);
    }
    let hw = width * 0.5;
    let mid_x = 0.5 * (x + end_x);
    let mid_y = 0.5 * (y + end_y);
    let along_x = (end_x - x).abs() >= (end_y - y).abs();

    if along_x {
        let x_min = x.min(end_x);
        let x_max = x.max(end_x);
        if mid_y <= panel_w * 0.5 {
            // Krawędź górna Y ≈ 0 -> ścianka wręgu jest na Y_shoulder = mid_y + hw; wnętrze płyty (+Y) po PRAWEJ dla ruchu od X_max do X_min!
            let y_sh = (mid_y + hw).min(panel_w);
            (x_max, y_sh, x_min, y_sh, true)
        } else {
            // Krawędź dolna Y ≈ W -> ścianka wręgu jest na Y_shoulder = mid_y - hw; wnętrze płyty (-Y) po PRAWEJ dla ruchu od X_min do X_max!
            let y_sh = (mid_y - hw).max(0.0);
            (x_min, y_sh, x_max, y_sh, true)
        }
    } else {
        let y_min = y.min(end_y);
        let y_max = y.max(end_y);
        if mid_x <= panel_l * 0.5 {
            // Krawędź prawa X ≈ 0 -> ścianka wręgu na X_shoulder = mid_x + hw; wnętrze płyty (+X) po PRAWEJ dla ruchu od Y_min do Y_max!
            let x_sh = (mid_x + hw).min(panel_l);
            (x_sh, y_min, x_sh, y_max, true)
        } else {
            // Krawędź lewa X ≈ L -> ścianka wręgu na X_shoulder = mid_x - hw; wnętrze płyty (-X) po PRAWEJ dla ruchu od Y_max do Y_min!
            let x_sh = (mid_x - hw).max(0.0);
            (x_sh, y_max, x_sh, y_min, true)
        }
    }
}

fn groove_crossed_edge_faces(
    x: f64,
    y: f64,
    end_x: f64,
    end_y: f64,
    l: f64,
    w: f64,
) -> (Option<u8>, Option<u8>) {
    (
        point_wall_face(Point2::new(x, y), l, w, 1.5),
        point_wall_face(Point2::new(end_x, end_y), l, w, 1.5),
    )
}

fn segment_wall_face(a: Point2, b: Point2, l: f64, w: f64, tol: f64) -> Option<u8> {
    if a.y.abs() <= tol && b.y.abs() <= tol && (a.x - b.x).abs() > 0.2 {
        Some(2)
    } else if (a.y - w).abs() <= tol && (b.y - w).abs() <= tol && (a.x - b.x).abs() > 0.2 {
        Some(1)
    } else if a.x.abs() <= tol && b.x.abs() <= tol && (a.y - b.y).abs() > 0.2 {
        Some(4)
    } else if (a.x - l).abs() <= tol && (b.x - l).abs() <= tol && (a.y - b.y).abs() > 0.2 {
        Some(3)
    } else {
        None
    }
}

fn point_wall_face(p: Point2, l: f64, w: f64, tol: f64) -> Option<u8> {
    let mut best: Option<(f64, u8)> = None;
    for (d, f) in [
        (p.y.abs(), 2u8),
        ((p.y - w).abs(), 1u8),
        (p.x.abs(), 4u8),
        ((p.x - l).abs(), 3u8),
    ] {
        if d <= tol && best.is_none_or(|(bd, _)| d < bd) {
            best = Some((d, f));
        }
    }
    best.map(|(_, f)| f)
}

/// Domyka łańcuch podcięcia A -> B przez zewnętrzne narożniki prostokąta gabarytowego z powrotem od B do A.
fn build_scrap_polygon(
    chain: &[Point2],
    entry_face: u8,
    exit_face: u8,
    l: f64,
    w: f64,
) -> Vec<Point2> {
    // Kolejność ścian zewnętrznych w obiegu CW na ekranie: 2 (góra y=0) -> 4 (prawo x=0) -> 1 (dół y=W) -> 3 (lewo x=L)
    // Aby zamknąć odpad od B (na exit_face) z powrotem do A (na entry_face) po zewnętrznym gabarycie, cofamy się CCW na ekranie:
    let prev_cw_face = |f: u8| -> (u8, Point2) {
        match f {
            4 => (2, Point2::new(0.0, 0.0)), // z prawej (4) cofamy się przez (0,0) na górę (2)
            1 => (4, Point2::new(0.0, w)),   // z dołu (1) cofamy się przez (0,W) na prawo (4)
            3 => (1, Point2::new(l, w)),     // z lewej (3) cofamy się przez (L,W) na dół (1)
            _ => (3, Point2::new(l, 0.0)),   // z góry (2) cofamy się przez (L,0) na lewo (3)
        }
    };

    let mut poly = chain.to_vec();
    if let Some(last) = poly.last_mut() {
        last.bulge = 0.0;
    }
    let mut cur_f = exit_face;
    let mut guard = 0usize;
    while cur_f != entry_face && guard < 4 {
        let (nf, corner_pt) = prev_cw_face(cur_f);
        poly.push(corner_pt);
        cur_f = nf;
        guard += 1;
    }
    poly
}

fn expand_scrap_poly_into_air(scrap: &[Point2], l: f64, w: f64, air_ext: f64) -> Vec<Point2> {
    scrap
        .iter()
        .map(|p| {
            let mut nx = p.x;
            let mut ny = p.y;
            if p.x.abs() <= 0.6 {
                nx -= air_ext;
            } else if (p.x - l).abs() <= 0.6 {
                nx += air_ext;
            }
            if p.y.abs() <= 0.6 {
                ny -= air_ext;
            } else if (p.y - w).abs() <= 0.6 {
                ny += air_ext;
            }
            Point2 {
                x: nx,
                y: ny,
                radius2: p.radius2,
                bulge: p.bulge,
                banded: p.banded,
            }
        })
        .collect()
}

fn estimate_scrap_thickness(scrap_poly: &[Point2], chain_pts: &[[f64; 2]]) -> f64 {
    if scrap_poly.len() < 3 || chain_pts.len() < 2 {
        return 0.0;
    }
    let mut max_d = 0.0_f64;
    for sp in tessellate_loop(scrap_poly, 10.0) {
        let mut best = f64::INFINITY;
        for i in 0..(chain_pts.len() - 1) {
            let a = chain_pts[i];
            let b = chain_pts[i + 1];
            let vx = b[0] - a[0];
            let vy = b[1] - a[1];
            let l2 = vx * vx + vy * vy;
            let d = if l2 < 1e-9 {
                (sp[0] - a[0]).hypot(sp[1] - a[1])
            } else {
                let t = (((sp[0] - a[0]) * vx + (sp[1] - a[1]) * vy) / l2).clamp(0.0, 1.0);
                (sp[0] - (a[0] + t * vx)).hypot(sp[1] - (a[1] + t * vy))
            };
            best = best.min(d);
        }
        if best.is_finite() {
            max_d = max_d.max(best);
        }
    }
    max_d
}

fn max_inward_depth_from_bbox(pts: &[[f64; 2]], l: f64, w: f64) -> f64 {
    let mut best = 0.0_f64;
    for p in pts {
        let d_wall = p[0]
            .abs()
            .min((l - p[0]).abs())
            .min(p[1].abs())
            .min((w - p[1]).abs());
        best = best.max(d_wall);
    }
    best
}

pub fn polyline_length(pts: &[[f64; 2]]) -> f64 {
    let mut sum = 0.0;
    for w in pts.windows(2) {
        sum += (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]);
    }
    sum
}

/// Odsuwa otwartą polilinię o `shift` w LEWO względem kierunku posuwu (`n_L = (-ty, tx)`).
fn offset_open_polyline(pts: &[[f64; 2]], shift: f64) -> Vec<[f64; 2]> {
    if pts.len() < 2 || shift.abs() < 1e-5 {
        return pts.to_vec();
    }
    let mut clean: Vec<[f64; 2]> = Vec::with_capacity(pts.len());
    for &p in pts {
        if clean
            .last()
            .is_none_or(|q| (p[0] - q[0]).hypot(p[1] - q[1]) > 1e-4)
        {
            clean.push(p);
        }
    }
    let m = clean.len();
    if m < 2 {
        return clean;
    }

    let seg_normal = |a: [f64; 2], b: [f64; 2]| -> [f64; 2] {
        let dx = b[0] - a[0];
        let dy = b[1] - a[1];
        let l = dx.hypot(dy).max(1e-9);
        [-dy / l, dx / l]
    };

    let mut out: Vec<[f64; 2]> = Vec::with_capacity(m + 8);
    let n0 = seg_normal(clean[0], clean[1]);
    out.push([clean[0][0] + n0[0] * shift, clean[0][1] + n0[1] * shift]);

    for i in 1..(m - 1) {
        let n1 = seg_normal(clean[i - 1], clean[i]);
        let n2 = seg_normal(clean[i], clean[i + 1]);
        let dot = (n1[0] * n2[0] + n1[1] * n2[1]).clamp(-1.0, 1.0);
        let cross = n1[0] * n2[1] - n1[1] * n2[0];

        // Jeśli zewnętrzny narożnik (frez toczy się po łuku wokół wierzchołka):
        if cross * shift < -1e-3 && dot < 0.98 {
            let a0 = n1[1].atan2(n1[0]);
            let mut a1 = n2[1].atan2(n2[0]);
            let mut delta = a1 - a0;
            while delta <= -std::f64::consts::PI {
                delta += std::f64::consts::TAU;
            }
            while delta > std::f64::consts::PI {
                delta -= std::f64::consts::TAU;
            }
            a1 = a0 + delta;
            let steps = ((delta.abs() / 18.0_f64.to_radians()).ceil() as usize).clamp(2, 12);
            let r_abs = shift.abs();
            let sgn = shift.signum();
            for s in 0..=steps {
                let ang = a0 + (a1 - a0) * (s as f64 / steps as f64);
                out.push([
                    clean[i][0] + sgn * r_abs * ang.cos(),
                    clean[i][1] + sgn * r_abs * ang.sin(),
                ]);
            }
        } else {
            // Wewnętrzny narożnik (dwusieczna miter z ograniczeniem długości)
            let denom = (1.0 + dot).max(0.25);
            let bx = (n1[0] + n2[0]) / denom;
            let by = (n1[1] + n2[1]) / denom;
            out.push([clean[i][0] + bx * shift, clean[i][1] + by * shift]);
        }
    }

    let nl = seg_normal(clean[m - 2], clean[m - 1]);
    out.push([
        clean[m - 1][0] + nl[0] * shift,
        clean[m - 1][1] + nl[1] * shift,
    ]);
    out
}

fn offset_closed_polygon(pts: &[[f64; 2]], shift: f64) -> Vec<[f64; 2]> {
    let n = pts.len();
    if n < 3 || shift.abs() < 1e-5 {
        return pts.to_vec();
    }
    let seg_normal = |a: [f64; 2], b: [f64; 2]| -> [f64; 2] {
        let dx = b[0] - a[0];
        let dy = b[1] - a[1];
        let l = dx.hypot(dy).max(1e-9);
        [-dy / l, dx / l]
    };
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let prev = pts[(i + n - 1) % n];
        let cur = pts[i];
        let next = pts[(i + 1) % n];
        let n1 = seg_normal(prev, cur);
        let n2 = seg_normal(cur, next);
        let denom = (1.0 + (n1[0] * n2[0] + n1[1] * n2[1]).clamp(-0.85, 1.0)).max(0.2);
        out.push([
            cur[0] + ((n1[0] + n2[0]) / denom) * shift,
            cur[1] + ((n1[1] + n2[1]) / denom) * shift,
        ]);
    }
    out
}

fn find_sharpest_corner_s(pts: &[[f64; 2]]) -> Option<f64> {
    if pts.len() < 3 {
        return None;
    }
    let total = polyline_length(pts);
    let mut acc = 0.0;
    let mut best_cos = 0.85_f64; // szukamy zakrętu >= ~32°
    let mut best_s = None;
    for i in 1..(pts.len() - 1) {
        let d1x = pts[i][0] - pts[i - 1][0];
        let d1y = pts[i][1] - pts[i - 1][1];
        let l1 = d1x.hypot(d1y);
        acc += l1;
        let d2x = pts[i + 1][0] - pts[i][0];
        let d2y = pts[i + 1][1] - pts[i][1];
        let l2 = d2x.hypot(d2y);
        if l1 > 1e-4 && l2 > 1e-4 && acc > 4.0 && acc < total - 4.0 {
            let cos_a = (d1x * d2x + d1y * d2y) / (l1 * l2);
            if cos_a < best_cos {
                best_cos = cos_a;
                best_s = Some(acc);
            }
        }
    }
    best_s
}

fn trim_polyline_from_start(pts: &[[f64; 2]], target_len: f64) -> Vec<[f64; 2]> {
    if pts.is_empty() {
        return Vec::new();
    }
    let mut out = vec![pts[0]];
    let mut rem = target_len.max(0.0);
    for w in pts.windows(2) {
        let dx = w[1][0] - w[0][0];
        let dy = w[1][1] - w[0][1];
        let seg = dx.hypot(dy);
        if seg <= 1e-6 {
            continue;
        }
        if rem >= seg {
            out.push(w[1]);
            rem -= seg;
        } else {
            let t = rem / seg;
            out.push([w[0][0] + dx * t, w[0][1] + dy * t]);
            break;
        }
    }
    if out.len() == 1 && pts.len() >= 2 {
        out.push(pts[1]);
    }
    out
}

fn extend_polyline_start(pts: &mut Vec<[f64; 2]>, ext: f64) {
    if pts.len() < 2 || ext <= 1e-4 {
        return;
    }
    let dx = pts[1][0] - pts[0][0];
    let dy = pts[1][1] - pts[0][1];
    let l = dx.hypot(dy);
    if l > 1e-6 {
        pts[0][0] -= (dx / l) * ext;
        pts[0][1] -= (dy / l) * ext;
    }
}

fn extend_polyline_end(pts: &mut Vec<[f64; 2]>, ext: f64) {
    let n = pts.len();
    if n < 2 || ext <= 1e-4 {
        return;
    }
    let dx = pts[n - 1][0] - pts[n - 2][0];
    let dy = pts[n - 1][1] - pts[n - 2][1];
    let l = dx.hypot(dy);
    if l > 1e-6 {
        pts[n - 1][0] += (dx / l) * ext;
        pts[n - 1][1] += (dy / l) * ext;
    }
}

fn simplify_collinear(pts: &[[f64; 2]], tol: f64) -> Vec<[f64; 2]> {
    if pts.len() <= 2 {
        return pts.to_vec();
    }
    let mut out = vec![pts[0]];
    for i in 1..(pts.len() - 1) {
        let a = *out.last().unwrap();
        let b = pts[i];
        let c = pts[i + 1];
        let acx = c[0] - a[0];
        let acy = c[1] - a[1];
        let acl = acx.hypot(acy);
        if acl < 1e-6 {
            continue;
        }
        let dist = ((b[0] - a[0]) * acy - (b[1] - a[1]) * acx).abs() / acl;
        let dot = (b[0] - a[0]) * (c[0] - b[0]) + (b[1] - a[1]) * (c[1] - b[1]);
        if dist > tol || dot < 0.0 {
            out.push(b);
        }
    }
    out.push(*pts.last().unwrap());
    out
}
