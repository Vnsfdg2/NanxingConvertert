use std::collections::BTreeMap;
use std::f64::consts::PI;

use crate::model::{Point2, Vec3, loop_signed_area_2d, reverse_loop_same_coords};

#[derive(Debug, Clone)]
pub struct StepCircleEdge {
    pub center: Vec3,
    pub axis: Vec3,
    pub radius: f64,
    pub v_start: Vec3,
    pub v_end: Vec3,
    pub is_full_circle: bool,
    pub sweep_deg: f64,
}

#[derive(Debug, Clone)]
pub struct StepCylinderFace {
    pub face_id: u32,
    pub origin: Vec3,
    pub axis: Vec3,
    pub radius: f64,
    pub vertices: Vec<Vec3>,
    pub circle_edges: Vec<StepCircleEdge>,
    /// Czy ściana ma przypisane obrzeże w STEP (`STYLED_ITEM` / kolor `COLOUR_RGB`, np. `'PCV'`).
    pub has_edge_banding: bool,
}

/// Zamknięta pętla 2D na poziomej ścianie `PLANE` (`Z = const`), zorientowana CCW w układzie `(x, y)` bryły.
#[derive(Debug, Clone)]
pub struct StepLoop2D {
    pub points: Vec<Point2>,
    pub is_full_circle: bool,
    pub circle_center_radius: Option<(f64, f64, f64)>,
    pub has_arcs: bool,
    pub area_abs: f64,
    pub bbox: (f64, f64, f64, f64), // (min_x, min_y, max_x, max_y)
}

#[derive(Debug, Clone)]
pub struct StepPlaneFace {
    pub face_id: u32,
    pub origin: Vec3,
    pub normal: Vec3,
    /// Wektor normalny skierowany na zewnątrz materiału bryły (`ADVANCED_FACE.same_sense ? normal : -normal`).
    pub outward_normal: Vec3,
    pub vertices: Vec<Vec3>,
    /// Pętla zewnętrzna `FACE_OUTER_BOUND` (wypełniona dla poziomych ścian `|normal.z| > 0.99`).
    pub outer_loop_2d: Option<StepLoop2D>,
    /// Pętle wewnętrzne `FACE_BOUND` (np. wycięcia przelotowe i otwory na ścianach głównych `Z=0` i `Z=T`).
    pub inner_loops_2d: Vec<StepLoop2D>,
    /// Czy ściana ma przypisane obrzeże w STEP (`STYLED_ITEM` / kolor `COLOUR_RGB`, np. `'PCV'`).
    pub has_edge_banding: bool,
}

#[derive(Debug, Clone)]
pub struct NormalizedStepSolid {
    pub product_name: Option<String>,
    pub length: f64,
    pub width: f64,
    pub thickness: f64,
    pub outline: Vec<Point2>,
    pub cylinders: Vec<StepCylinderFace>,
    pub planes: Vec<StepPlaneFace>,
}

struct StepDoc {
    entities: BTreeMap<u32, (String, String)>,
}

impl StepDoc {
    fn parse(content: &str) -> Result<Self, String> {
        let mut entities = BTreeMap::new();
        let data_start = content.find("DATA;").map(|i| i + 5).unwrap_or(0);
        let data_end = content[data_start..]
            .find("ENDSEC;")
            .map(|i| data_start + i)
            .unwrap_or(content.len());
        let slice = &content[data_start..data_end];

        // Remove /* ... */ comments and split by ';' outside single quotes
        let bytes = slice.as_bytes();
        let mut clean = String::with_capacity(slice.len());
        let mut i = 0;
        let mut in_quote = false;
        while i < bytes.len() {
            if !in_quote && i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i += 2;
                continue;
            }
            let ch = bytes[i] as char;
            if ch == '\'' {
                in_quote = !in_quote;
            }
            if ch == ';' && !in_quote {
                Self::parse_statement(&clean, &mut entities);
                clean.clear();
            } else if ch != '\r' && ch != '\n' {
                clean.push(ch);
            }
            i += 1;
        }
        if !clean.trim().is_empty() {
            Self::parse_statement(&clean, &mut entities);
        }

        if entities.is_empty() {
            return Err("Nie znaleziono encji STEP w sekcji DATA.".to_string());
        }
        Ok(Self { entities })
    }

    fn parse_statement(stmt: &str, out: &mut BTreeMap<u32, (String, String)>) {
        let s = stmt.trim();
        if !s.starts_with('#') {
            return;
        }
        let Some(eq_pos) = s.find('=') else { return };
        let id_str = s[1..eq_pos].trim();
        let Ok(id) = id_str.parse::<u32>() else { return };
        let rhs = s[eq_pos + 1..].trim();
        let Some(paren_pos) = rhs.find('(') else { return };
        let type_name = rhs[..paren_pos].trim().to_ascii_uppercase();
        if !rhs.ends_with(')') {
            return;
        }
        let args = rhs[paren_pos + 1..rhs.len() - 1].trim().to_string();
        out.insert(id, (type_name, args));
    }

    fn split_top_level(s: &str) -> Vec<String> {
        let mut res = Vec::new();
        let mut depth = 0i32;
        let mut in_quote = false;
        let mut start = 0usize;
        let bytes = s.as_bytes();
        for (i, &b) in bytes.iter().enumerate() {
            match b {
                b'\'' => in_quote = !in_quote,
                b'(' if !in_quote => depth += 1,
                b')' if !in_quote => depth -= 1,
                b',' if !in_quote && depth == 0 => {
                    res.push(s[start..i].trim().to_string());
                    start = i + 1;
                }
                _ => {}
            }
        }
        res.push(s[start..].trim().to_string());
        res
    }

    fn parse_ref(tok: &str) -> Option<u32> {
        let t = tok.trim();
        t.strip_prefix('#')?.parse::<u32>().ok()
    }

    fn parse_ref_list(tok: &str) -> Vec<u32> {
        let t = tok.trim();
        let inner = t
            .strip_prefix('(')
            .and_then(|x| x.strip_suffix(')'))
            .unwrap_or(t);
        inner.split(',').filter_map(Self::parse_ref).collect()
    }

    fn parse_f64_tuple(tok: &str) -> Option<Vec3> {
        let t = tok.trim();
        let inner = t.strip_prefix('(')?.strip_suffix(')')?;
        let nums: Vec<f64> = inner
            .split(',')
            .filter_map(|x| x.trim().parse::<f64>().ok())
            .collect();
        if nums.len() == 3 {
            Some(Vec3::new(nums[0], nums[1], nums[2]))
        } else {
            None
        }
    }

    fn get_point(&self, id: u32) -> Option<Vec3> {
        let (ty, args) = self.entities.get(&id)?;
        if ty != "CARTESIAN_POINT" {
            return None;
        }
        let parts = Self::split_top_level(args);
        Self::parse_f64_tuple(parts.get(1)?)
    }

    fn get_direction(&self, id: u32) -> Option<Vec3> {
        let (ty, args) = self.entities.get(&id)?;
        if ty != "DIRECTION" {
            return None;
        }
        let parts = Self::split_top_level(args);
        Some(Self::parse_f64_tuple(parts.get(1)?)?.normalized())
    }

    fn get_axis2(&self, id: u32) -> Option<(Vec3, Vec3, Vec3)> {
        let (ty, args) = self.entities.get(&id)?;
        if ty != "AXIS2_PLACEMENT_3D" {
            return None;
        }
        let parts = Self::split_top_level(args);
        let origin = self.get_point(Self::parse_ref(parts.get(1)?)?)?;
        let z_dir = parts
            .get(2)
            .and_then(|s| Self::parse_ref(s))
            .and_then(|r| self.get_direction(r))
            .unwrap_or(Vec3::new(0.0, 0.0, 1.0));
        let x_dir = parts
            .get(3)
            .and_then(|s| Self::parse_ref(s))
            .and_then(|r| self.get_direction(r))
            .unwrap_or(Vec3::new(1.0, 0.0, 0.0));
        Some((origin, z_dir, x_dir))
    }

    fn get_vertex(&self, id: u32) -> Option<Vec3> {
        let (ty, args) = self.entities.get(&id)?;
        if ty != "VERTEX_POINT" {
            return None;
        }
        let parts = Self::split_top_level(args);
        self.get_point(Self::parse_ref(parts.get(1)?)?)
    }

    /// Odpakowuje encje pośrednie AP242 (`SURFACE_CURVE`, `SEAM_CURVE`, `TRIMMED_CURVE`) do bazowej krzywej 3D (`CIRCLE`, `LINE`).
    fn unwrap_curve_id(&self, mut id: u32) -> u32 {
        for _ in 0..5 {
            let Some((ty, args)) = self.entities.get(&id) else {
                break;
            };
            if ty == "SURFACE_CURVE" || ty == "SEAM_CURVE" || ty == "TRIMMED_CURVE" {
                let parts = Self::split_top_level(args);
                if let Some(inner) = parts.get(1).and_then(|s| Self::parse_ref(s)) {
                    id = inner;
                    continue;
                }
            }
            break;
        }
        id
    }

    /// Zwraca uporządkowaną listę `(ec_id, traverse_v1_to_v2)` wzdłuż obiegu pętli `FACE_OUTER_BOUND` / `FACE_BOUND`.
    fn get_bound_edges(&self, bound_id: u32) -> Vec<(u32, bool)> {
        let Some((ty, args)) = self.entities.get(&bound_id) else {
            return Vec::new();
        };
        if ty != "FACE_OUTER_BOUND" && ty != "FACE_BOUND" {
            return Vec::new();
        }
        let parts = Self::split_top_level(args);
        let Some(loop_id) = parts.get(1).and_then(|s| Self::parse_ref(s)) else {
            return Vec::new();
        };
        let bound_sense = parts.get(2).map(|s| s.contains(".T.")).unwrap_or(true);
        let Some((lty, largs)) = self.entities.get(&loop_id) else {
            return Vec::new();
        };
        if lty != "EDGE_LOOP" {
            return Vec::new();
        }
        let lparts = Self::split_top_level(largs);
        let Some(oe_list) = lparts.get(1) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for oe_id in Self::parse_ref_list(oe_list) {
            if let Some((oty, oargs)) = self.entities.get(&oe_id) {
                if oty == "ORIENTED_EDGE" {
                    let op = Self::split_top_level(oargs);
                    if let Some(ec_id) = op.get(3).and_then(|s| Self::parse_ref(s)) {
                        let oe_sense = op.get(4).map(|s| s.contains(".T.")).unwrap_or(true);
                        out.push((ec_id, bound_sense == oe_sense));
                    }
                }
            }
        }
        if !bound_sense {
            out.reverse();
        }
        out
    }

    fn get_edge_curve(&self, ec_id: u32) -> Option<(Vec3, Vec3, u32, bool)> {
        let (ty, args) = self.entities.get(&ec_id)?;
        if ty != "EDGE_CURVE" {
            return None;
        }
        let parts = Self::split_top_level(args);
        let v1 = self.get_vertex(Self::parse_ref(parts.get(1)?)?)?;
        let v2 = self.get_vertex(Self::parse_ref(parts.get(2)?)?)?;
        let raw_geom_id = Self::parse_ref(parts.get(3)?)?;
        let geom_id = self.unwrap_curve_id(raw_geom_id);
        let same_sense = parts.get(4).map(|s| s.contains(".T.")).unwrap_or(true);
        Some((v1, v2, geom_id, same_sense))
    }

    fn get_circle(&self, raw_geom_id: u32) -> Option<(Vec3, Vec3, Vec3, f64)> {
        let geom_id = self.unwrap_curve_id(raw_geom_id);
        let (ty, args) = self.entities.get(&geom_id)?;
        if ty != "CIRCLE" {
            return None;
        }
        let parts = Self::split_top_level(args);
        let (origin, axis, ref_dir) = self.get_axis2(Self::parse_ref(parts.get(1)?)?)?;
        let radius = parts.get(2)?.trim().parse::<f64>().ok()?;
        Some((origin, axis, ref_dir, radius))
    }
}

struct PanelFrame {
    origin: Vec3,
    ex: Vec3,
    ey: Vec3,
    ez: Vec3,
}

impl PanelFrame {
    fn to_local_pt(&self, p: Vec3) -> Vec3 {
        let d = p.sub(self.origin);
        Vec3::new(d.dot(self.ex), d.dot(self.ey), d.dot(self.ez))
    }

    fn to_local_dir(&self, d: Vec3) -> Vec3 {
        Vec3::new(d.dot(self.ex), d.dot(self.ey), d.dot(self.ez)).normalized()
    }
}

pub fn parse_and_normalize_step(content: &str) -> Result<NormalizedStepSolid, String> {
    let doc = StepDoc::parse(content)?;
    let banded_face_ids = extract_banded_face_ids(&doc);

    // 1. Collect all vertices and raw planar faces to compute a true 3D Oriented Bounding Box (AutoAlign)
    let mut all_verts = Vec::new();
    for (&id, (ty, _)) in &doc.entities {
        if ty == "VERTEX_POINT" {
            if let Some(p) = doc.get_vertex(id) {
                all_verts.push(p);
            }
        }
    }
    if all_verts.len() < 6 {
        return Err("Za mało wierzchołków w pliku STEP, aby zidentyfikować formatkę.".to_string());
    }

    struct RawPlaneInfo {
        normal: Vec3,
        offset: f64,
        area: f64,
        outer_edges: Vec<(Vec3, Vec3)>,
    }

    let mut raw_planes: Vec<RawPlaneInfo> = Vec::new();
    for (ty, args) in doc.entities.values() {
        if ty != "ADVANCED_FACE" {
            continue;
        }
        let parts = StepDoc::split_top_level(args);
        let Some(bounds_tok) = parts.get(1) else {
            continue;
        };
        let Some(surf_id) = parts.get(2).and_then(|s| StepDoc::parse_ref(s)) else {
            continue;
        };
        let Some((sty, sargs)) = doc.entities.get(&surf_id) else {
            continue;
        };
        if sty != "PLANE" {
            continue;
        }
        let sp = StepDoc::split_top_level(sargs);
        let Some(ax_id) = sp.get(1).and_then(|s| StepDoc::parse_ref(s)) else {
            continue;
        };
        let Some((raw_orig, raw_norm, _)) = doc.get_axis2(ax_id) else {
            continue;
        };
        let normal = raw_norm.normalized();
        if normal.len() < 0.5 {
            continue;
        }

        let bound_ids = StepDoc::parse_ref_list(bounds_tok);
        let outer_bid = bound_ids
            .iter()
            .copied()
            .find(|&bid| {
                doc.entities
                    .get(&bid)
                    .map(|(bty, _)| bty == "FACE_OUTER_BOUND")
                    .unwrap_or(false)
            })
            .or_else(|| bound_ids.first().copied());

        let mut outer_pts = Vec::new();
        let mut outer_edges = Vec::new();
        if let Some(bid) = outer_bid {
            for (ec_id, traverse_fwd) in doc.get_bound_edges(bid) {
                if let Some((v1, v2, _, _)) = doc.get_edge_curve(ec_id) {
                    let (a, b) = if traverse_fwd { (v1, v2) } else { (v2, v1) };
                    outer_pts.push(a);
                    outer_edges.push((a, b));
                }
            }
        }
        if outer_pts.len() < 3 {
            continue;
        }
        let area = polygon_area_3d(&outer_pts, normal);
        if area < 1e-3 {
            continue;
        }
        raw_planes.push(RawPlaneInfo {
            normal,
            offset: raw_orig.dot(normal),
            area,
            outer_edges,
        });
    }

    // 1a. Find true panel thickness axis `ez`:
    let mut candidate_normals: Vec<Vec3> = Vec::new();
    for rp in &raw_planes {
        let cn = canonical_dir(rp.normal);
        if !candidate_normals.iter().any(|e| e.dot(cn).abs() > 0.998) {
            candidate_normals.push(cn);
        }
    }

    let mut best_ez: Option<Vec3> = None;
    let mut best_skin_score = -1.0f64;
    let mut best_skin_span = f64::INFINITY;

    for &u in &candidate_normals {
        let (mut p_min, mut p_max) = (f64::INFINITY, f64::NEG_INFINITY);
        for &v in &all_verts {
            let p = v.dot(u);
            p_min = p_min.min(p);
            p_max = p_max.max(p);
        }
        let span = p_max - p_min;
        if span < 1.5 {
            continue;
        }

        let mut area_bot = 0.0f64;
        let mut area_top = 0.0f64;
        for rp in &raw_planes {
            let dot = rp.normal.dot(u);
            if dot.abs() <= 0.998 {
                continue;
            }
            let signed_off = if dot >= 0.0 { rp.offset } else { -rp.offset };
            if (signed_off - p_min).abs() < 0.45 {
                area_bot += rp.area;
            } else if (signed_off - p_max).abs() < 0.45 {
                area_top += rp.area;
            }
        }

        if area_bot < 10.0 || area_top < 10.0 {
            continue;
        }

        let combined_area = area_bot + area_top;
        let better = combined_area > best_skin_score * 1.02
            || ((combined_area - best_skin_score).abs() <= best_skin_score * 0.02
                && span < best_skin_span);
        if better {
            best_skin_score = combined_area;
            best_skin_span = span;
            best_ez = Some(u);
        }
    }

    let ez_raw = best_ez.unwrap_or_else(|| {
        let (mut min_x, mut max_x) = (f64::INFINITY, f64::NEG_INFINITY);
        let (mut min_y, mut max_y) = (f64::INFINITY, f64::NEG_INFINITY);
        let (mut min_z, mut max_z) = (f64::INFINITY, f64::NEG_INFINITY);
        for v in &all_verts {
            min_x = min_x.min(v.x);
            max_x = max_x.max(v.x);
            min_y = min_y.min(v.y);
            max_y = max_y.max(v.y);
            min_z = min_z.min(v.z);
            max_z = max_z.max(v.z);
        }
        let dims = [
            (max_x - min_x, Vec3::new(1.0, 0.0, 0.0)),
            (max_y - min_y, Vec3::new(0.0, 1.0, 0.0)),
            (max_z - min_z, Vec3::new(0.0, 0.0, 1.0)),
        ];
        dims.iter()
            .min_by(|a, b| a.0.partial_cmp(&b.0).unwrap())
            .map(|d| d.1)
            .unwrap_or(Vec3::new(0.0, 0.0, 1.0))
    });

    // 1b. Find optimal in-plane axes (ex, ey) perpendicular to ez_raw via minimum-area 2D OBB
    let mut top_bot_edges: Vec<(Vec3, f64)> = Vec::new();
    let mut candidate_dirs: Vec<Vec3> = Vec::new();
    for rp in &raw_planes {
        if rp.normal.dot(ez_raw).abs() > 0.995 {
            for &(a, b) in &rp.outer_edges {
                let d_raw = b.sub(a);
                let proj = d_raw.sub(scale_v(ez_raw, d_raw.dot(ez_raw)));
                let len = proj.len();
                if len < 5.0 {
                    continue;
                }
                let dir = proj.normalized();
                top_bot_edges.push((dir, len));
                if !candidate_dirs
                    .iter()
                    .any(|e| e.dot(dir).abs() > 0.9995 || e.cross(dir).len() < 0.03)
                {
                    candidate_dirs.push(dir);
                }
            }
        }
    }
    for w in [
        Vec3::new(1.0, 0.0, 0.0),
        Vec3::new(0.0, 1.0, 0.0),
        Vec3::new(0.0, 0.0, 1.0),
    ] {
        let proj = w.sub(scale_v(ez_raw, w.dot(ez_raw)));
        if proj.len() > 0.1 {
            candidate_dirs.push(proj.normalized());
        }
    }

    let mut best_ex = Vec3::new(1.0, 0.0, 0.0);
    let mut best_ey = Vec3::new(0.0, 1.0, 0.0);
    let mut best_obb_area = f64::INFINITY;
    let mut best_ortho_support = -1.0f64;

    for dir in candidate_dirs {
        let u = dir.normalized();
        let v = ez_raw.cross(u).normalized();
        if v.len() < 0.5 {
            continue;
        }
        let (mut u0, mut u1) = (f64::INFINITY, f64::NEG_INFINITY);
        let (mut v0, mut v1) = (f64::INFINITY, f64::NEG_INFINITY);
        for &pt in &all_verts {
            let pu = pt.dot(u);
            let pv = pt.dot(v);
            u0 = u0.min(pu);
            u1 = u1.max(pu);
            v0 = v0.min(pv);
            v1 = v1.max(pv);
        }
        let su = u1 - u0;
        let sv = v1 - v0;
        let area = su * sv;

        let ortho_support: f64 = top_bot_edges
            .iter()
            .filter(|(ed, _)| ed.dot(u).abs() > 0.999 || ed.dot(v).abs() > 0.999)
            .map(|(_, l)| *l)
            .sum();

        let better = area < best_obb_area * 0.998
            || ((area - best_obb_area).abs() <= best_obb_area * 0.002
                && ortho_support > best_ortho_support);
        if better {
            best_obb_area = area;
            best_ortho_support = ortho_support;
            if su >= sv {
                best_ex = u;
                best_ey = v;
            } else {
                best_ex = v;
                best_ey = Vec3::new(-u.x, -u.y, -u.z);
            }
        }
    }

    let mut ex_raw = best_ex.normalized();
    let ey_raw = best_ey.normalized();
    if ex_raw.cross(ey_raw).dot(ez_raw) < 0.0 {
        ex_raw = Vec3::new(-ex_raw.x, -ex_raw.y, -ex_raw.z);
    }

    let temp_frame = PanelFrame {
        origin: Vec3::new(0.0, 0.0, 0.0),
        ex: ex_raw,
        ey: ey_raw,
        ez: ez_raw,
    };
    let (mut lx_min, mut lx_max) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut ly_min, mut ly_max) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut lz_min, mut lz_max) = (f64::INFINITY, f64::NEG_INFINITY);
    for &v in &all_verts {
        let p = temp_frame.to_local_pt(v);
        lx_min = lx_min.min(p.x);
        lx_max = lx_max.max(p.x);
        ly_min = ly_min.min(p.y);
        ly_max = ly_max.max(p.y);
        lz_min = lz_min.min(p.z);
        lz_max = lz_max.max(p.z);
    }

    let origin = Vec3::new(
        ex_raw.x * lx_min + ey_raw.x * ly_min + ez_raw.x * lz_min,
        ex_raw.y * lx_min + ey_raw.y * ly_min + ez_raw.y * lz_min,
        ex_raw.z * lx_min + ey_raw.z * ly_min + ez_raw.z * lz_min,
    );
    let frame = PanelFrame {
        origin,
        ex: ex_raw,
        ey: ey_raw,
        ez: ez_raw,
    };

    let length = (lx_max - lx_min).abs();
    let width = (ly_max - ly_min).abs();
    let thickness = (lz_max - lz_min).abs();

    // 2. Extract all CYLINDRICAL_SURFACE and PLANE advanced faces
    let mut cylinders = Vec::new();
    let mut planes = Vec::new();
    let mut best_skin_outline: Option<Vec<Point2>> = None;
    let mut best_skin_area = 0.0f64;

    for (&face_id, (ty, args)) in &doc.entities {
        if ty != "ADVANCED_FACE" {
            continue;
        }
        let parts = StepDoc::split_top_level(args);
        let Some(bounds_tok) = parts.get(1) else {
            continue;
        };
        let Some(surf_id) = parts.get(2).and_then(|s| StepDoc::parse_ref(s)) else {
            continue;
        };
        let face_same_sense = parts.get(3).map(|s| s.contains(".T.")).unwrap_or(true);
        let Some((sty, sargs)) = doc.entities.get(&surf_id) else {
            continue;
        };
        let bound_ids = StepDoc::parse_ref_list(bounds_tok);

        if sty == "CYLINDRICAL_SURFACE" {
            let sp = StepDoc::split_top_level(sargs);
            let Some(ax_id) = sp.get(1).and_then(|s| StepDoc::parse_ref(s)) else {
                continue;
            };
            let Some(radius) = sp.get(2).and_then(|s| s.trim().parse::<f64>().ok()) else {
                continue;
            };
            let Some((raw_orig, raw_axis, _)) = doc.get_axis2(ax_id) else {
                continue;
            };
            let origin_l = frame.to_local_pt(raw_orig);
            let axis_l = frame.to_local_dir(raw_axis);

            let mut verts = Vec::new();
            let mut circle_edges = Vec::new();
            for &bid in &bound_ids {
                for (ec_id, _traverse_fwd) in doc.get_bound_edges(bid) {
                    if let Some((v1, v2, geom_id, esense)) = doc.get_edge_curve(ec_id) {
                        let lv1 = frame.to_local_pt(v1);
                        let lv2 = frame.to_local_pt(v2);
                        verts.push(lv1);
                        verts.push(lv2);

                        if let Some((c_orig, c_axis, c_ref, c_rad)) = doc.get_circle(geom_id) {
                            let lc = frame.to_local_pt(c_orig);
                            let la = frame.to_local_dir(c_axis);
                            let dist_ends = lv1.sub(lv2).len();
                            let is_full = dist_ends < 1e-3;
                            let sweep_deg = if is_full {
                                360.0
                            } else {
                                let ca = c_axis.normalized();
                                let u = c_ref.sub(scale_v(ca, c_ref.dot(ca))).normalized();
                                let v = ca.cross(u).normalized();
                                if u.len() > 0.5 && v.len() > 0.5 {
                                    let d1 = v1.sub(c_orig);
                                    let d2 = v2.sub(c_orig);
                                    let t1 = d1.dot(v).atan2(d1.dot(u));
                                    let t2 = d2.dot(v).atan2(d2.dot(u));
                                    let dt = if esense {
                                        (t2 - t1).rem_euclid(2.0 * PI)
                                    } else {
                                        (t1 - t2).rem_euclid(2.0 * PI)
                                    };
                                    dt * 180.0 / PI
                                } else {
                                    let r1 = lv1.sub(lc).normalized();
                                    let r2 = lv2.sub(lc).normalized();
                                    r1.dot(r2).clamp(-1.0, 1.0).acos() * 180.0 / PI
                                }
                            };
                            circle_edges.push(StepCircleEdge {
                                center: lc,
                                axis: la,
                                radius: c_rad,
                                v_start: lv1,
                                v_end: lv2,
                                is_full_circle: is_full,
                                sweep_deg,
                            });
                        }
                    }
                }
            }

            cylinders.push(StepCylinderFace {
                face_id,
                origin: origin_l,
                axis: axis_l,
                radius,
                vertices: verts,
                circle_edges,
                has_edge_banding: banded_face_ids.contains(&face_id),
            });
        } else if sty == "PLANE" {
            let sp = StepDoc::split_top_level(sargs);
            let Some(ax_id) = sp.get(1).and_then(|s| StepDoc::parse_ref(s)) else {
                continue;
            };
            let Some((raw_orig, raw_norm, _)) = doc.get_axis2(ax_id) else {
                continue;
            };
            let origin_l = frame.to_local_pt(raw_orig);
            let normal_l = frame.to_local_dir(raw_norm);
            let outward_normal = if face_same_sense {
                normal_l
            } else {
                Vec3::new(-normal_l.x, -normal_l.y, -normal_l.z)
            };

            let is_horiz = normal_l.z.abs() > 0.99;
            let mut verts = Vec::new();
            let mut outer_loop_2d: Option<StepLoop2D> = None;
            let mut inner_loops_2d: Vec<StepLoop2D> = Vec::new();

            for (b_idx, &bid) in bound_ids.iter().enumerate() {
                let is_outer = doc
                    .entities
                    .get(&bid)
                    .map(|(bty, _)| bty == "FACE_OUTER_BOUND")
                    .unwrap_or(b_idx == 0);

                for (ec_id, _) in doc.get_bound_edges(bid) {
                    if let Some((v1, v2, _, _)) = doc.get_edge_curve(ec_id) {
                        verts.push(frame.to_local_pt(v1));
                        verts.push(frame.to_local_pt(v2));
                    }
                }

                if is_horiz {
                    if let Some(lp) = extract_horizontal_loop_2d(&doc, &frame, bid) {
                        if is_outer && outer_loop_2d.is_none() {
                            outer_loop_2d = Some(lp);
                        } else {
                            inner_loops_2d.push(lp);
                        }
                    }
                }
            }

            // Niektóre systemy CAD (np. TopSolid'Wood) zapisują nawet kontur zewnętrzny jako `FACE_BOUND`
            // zamiast `FACE_OUTER_BOUND`. W takim przypadku pętla o największym polu to kontur zewnętrzny ściany.
            if is_horiz && outer_loop_2d.is_none() && !inner_loops_2d.is_empty() {
                if let Some((max_idx, _)) = inner_loops_2d
                    .iter()
                    .enumerate()
                    .max_by(|(_, a), (_, b)| a.area_abs.total_cmp(&b.area_abs))
                {
                    outer_loop_2d = Some(inner_loops_2d.remove(max_idx));
                }
            }

            // Pick the skin face (Z ≈ 0 or Z ≈ T) with the largest actual 2D polygon area of FACE_OUTER_BOUND.
            // When one skin has blind edge pockets (Cabineo / Wręg) and the opposite skin is intact,
            // the intact skin has strictly larger area and gives the clean through-thickness panel silhouette!
            if is_horiz && ((origin_l.z - thickness).abs() < 0.35 || origin_l.z.abs() < 0.35) {
                if let Some(ref lp) = outer_loop_2d {
                    if lp.area_abs > best_skin_area + 1.0 {
                        best_skin_area = lp.area_abs;
                        best_skin_outline = Some(lp.points.clone());
                    }
                }
            }

            planes.push(StepPlaneFace {
                face_id,
                origin: origin_l,
                normal: normal_l,
                outward_normal,
                vertices: verts,
                outer_loop_2d,
                inner_loops_2d,
                has_edge_banding: banded_face_ids.contains(&face_id),
            });
        }
    }

    let mut outline = best_skin_outline.unwrap_or_else(|| {
        vec![
            Point2::new(length, 0.0),
            Point2::new(length, width),
            Point2::new(0.0, width),
            Point2::new(0.0, 0.0),
        ]
    });
    mark_banded_outline_segments(&mut outline, &planes);

    // Extract internal STEP PRODUCT name (if present) for ID parsing fallback
    let product_name = doc
        .entities
        .values()
        .find(|(ty, _)| ty == "PRODUCT")
        .and_then(|(_, args)| {
            let parts = StepDoc::split_top_level(args);
            parts.first().map(|s| s.trim().trim_matches('\'').to_string())
        })
        .filter(|s| !s.is_empty());

    Ok(NormalizedStepSolid {
        product_name,
        length,
        width,
        thickness,
        outline,
        cylinders,
        planes,
    })
}

/// Wyciąga dokładną pętlę 2D `(x, y, bulge)` z `FACE_OUTER_BOUND` / `FACE_BOUND` na płaszczyźnie poziomej `Z = const`.
/// Dzieli łuki `> 90°` (np. półkola `180°` fasolek i łuki `263°` Cabineo) na pod-łuki `<= 90°` o dokładnym `bulge`,
/// a na końcu normalizuje kierunek pętli do CCW (`signed_area > 0`) w układzie `(x, y)`.
fn extract_horizontal_loop_2d(
    doc: &StepDoc,
    frame: &PanelFrame,
    bound_id: u32,
) -> Option<StepLoop2D> {
    let edges = doc.get_bound_edges(bound_id);
    if edges.is_empty() {
        return None;
    }

    // Check single-edge or two-edge full 360° circle loop first (e.g. drill hole or Ø60 hole)
    let mut single_circle: Option<(f64, f64, f64)> = None;
    let mut total_circle_sweep = 0.0f64;
    let mut all_same_circle = true;

    for &(ec_id, _) in &edges {
        if let Some((v1_raw, v2_raw, geom_id, esense)) = doc.get_edge_curve(ec_id) {
            if let Some((c_raw, a_raw, ref_raw, c_rad)) = doc.get_circle(geom_id) {
                let c = frame.to_local_pt(c_raw);
                let a = frame.to_local_dir(a_raw);
                if a.z.abs() > 0.95 && c_rad > 0.4 {
                    if let Some((cx, cy, cr)) = single_circle {
                        if (cx - c.x).hypot(cy - c.y) > 0.25 || (cr - c_rad).abs() > 0.25 {
                            all_same_circle = false;
                        }
                    } else {
                        single_circle = Some((c.x, c.y, c_rad));
                    }
                    let lv1 = frame.to_local_pt(v1_raw);
                    let lv2 = frame.to_local_pt(v2_raw);
                    if lv1.sub(lv2).len() < 1e-3 {
                        total_circle_sweep += 360.0;
                    } else {
                        let ca = a_raw.normalized();
                        let u = ref_raw.sub(scale_v(ca, ref_raw.dot(ca))).normalized();
                        let v = ca.cross(u).normalized();
                        let d1 = v1_raw.sub(c_raw);
                        let d2 = v2_raw.sub(c_raw);
                        let t1 = d1.dot(v).atan2(d1.dot(u));
                        let t2 = d2.dot(v).atan2(d2.dot(u));
                        let dt = if esense {
                            (t2 - t1).rem_euclid(2.0 * PI)
                        } else {
                            (t1 - t2).rem_euclid(2.0 * PI)
                        };
                        total_circle_sweep += dt * 180.0 / PI;
                    }
                } else {
                    all_same_circle = false;
                }
            } else {
                all_same_circle = false;
            }
        } else {
            all_same_circle = false;
        }
    }

    if all_same_circle && total_circle_sweep >= 355.0 {
        if let Some((cx, cy, r)) = single_circle {
            let pts = crate::model::make_circle_loop(cx, cy, r);
            return Some(StepLoop2D {
                points: pts,
                is_full_circle: true,
                circle_center_radius: Some((cx, cy, r)),
                has_arcs: true,
                area_abs: PI * r * r,
                bbox: (cx - r, cy - r, cx + r, cy + r),
            });
        }
    }

    let mut pts: Vec<Point2> = Vec::new();
    let mut has_arcs = false;

    for (ec_id, traverse_v1_to_v2) in edges {
        let Some((v1_raw, v2_raw, geom_id, esense)) = doc.get_edge_curve(ec_id) else {
            continue;
        };
        let (p_start, p_end) = if traverse_v1_to_v2 {
            (frame.to_local_pt(v1_raw), frame.to_local_pt(v2_raw))
        } else {
            (frame.to_local_pt(v2_raw), frame.to_local_pt(v1_raw))
        };

        if p_start.sub(p_end).len() < 1e-4 {
            continue;
        }

        if let Some((c_raw, a_raw, _ref_raw, c_rad)) = doc.get_circle(geom_id) {
            let c = frame.to_local_pt(c_raw);
            let a = frame.to_local_dir(a_raw);
            if a.z.abs() > 0.95 && c_rad > 0.4 {
                has_arcs = true;
                let a0 = (p_start.y - c.y).atan2(p_start.x - c.x);
                let a1 = (p_end.y - c.y).atan2(p_end.x - c.x);
                let is_ccw_xy = (traverse_v1_to_v2 == esense) == (a.z > 0.0);
                let da = if is_ccw_xy {
                    let mut d = (a1 - a0).rem_euclid(2.0 * PI);
                    if d < 1e-5 {
                        d = 2.0 * PI;
                    }
                    d
                } else {
                    let mut d = (a0 - a1).rem_euclid(2.0 * PI);
                    if d < 1e-5 {
                        d = 2.0 * PI;
                    }
                    -d
                };

                // Split arcs > 95° into sub-arcs <= 90° so every DXF / Syntec CAM arc is unambiguous
                let sub_cnt = ((da.abs() / (PI * 0.52)).ceil() as usize).clamp(1, 6);
                let sub_da = da / (sub_cnt as f64);
                let sub_bulge = (sub_da * 0.25).tan();
                for s in 0..sub_cnt {
                    let ang = a0 + sub_da * (s as f64);
                    let px = if s == 0 {
                        p_start.x
                    } else {
                        c.x + c_rad * ang.cos()
                    };
                    let py = if s == 0 {
                        p_start.y
                    } else {
                        c.y + c_rad * ang.sin()
                    };
                    push_loop_pt(&mut pts, Point2::with_bulge(px, py, sub_bulge));
                }
                continue;
            }
        }

        push_loop_pt(&mut pts, Point2::new(p_start.x, p_start.y));
    }

    // If first and last point coincide within 1e-3, drop duplicate last
    if pts.len() >= 3 {
        let first = pts[0];
        let last = *pts.last().unwrap();
        if (first.x - last.x).hypot(first.y - last.y) < 1e-3 {
            pts.pop();
        }
    }

    // Merge collinear consecutive straight segments (e.g. split edges along X=0 or Y=0)
    simplify_collinear_straight_edges(&mut pts);

    if pts.len() < 2 {
        return None;
    }

    let signed_area = loop_signed_area_2d(&pts);
    if signed_area.abs() < 1e-2 {
        return None;
    }
    if signed_area < 0.0 {
        reverse_loop_same_coords(&mut pts);
    }

    let mut x0 = f64::INFINITY;
    let mut y0 = f64::INFINITY;
    let mut x1 = f64::NEG_INFINITY;
    let mut y1 = f64::NEG_INFINITY;
    for q in crate::model::tessellate_loop(&pts, 10.0) {
        x0 = x0.min(q[0]);
        y0 = y0.min(q[1]);
        x1 = x1.max(q[0]);
        y1 = y1.max(q[1]);
    }

    Some(StepLoop2D {
        points: pts,
        is_full_circle: false,
        circle_center_radius: None,
        has_arcs,
        area_abs: signed_area.abs(),
        bbox: (x0, y0, x1, y1),
    })
}

fn push_loop_pt(pts: &mut Vec<Point2>, p: Point2) {
    if let Some(last) = pts.last_mut() {
        if (last.x - p.x).hypot(last.y - p.y) < 1e-3 {
            // Overwrite zero-length previous vertex with incoming vertex's outgoing bulge
            *last = p;
            return;
        }
    }
    pts.push(p);
}

fn simplify_collinear_straight_edges(pts: &mut Vec<Point2>) {
    let mut changed = true;
    while changed && pts.len() > 3 {
        changed = false;
        let n = pts.len();
        for i in 0..n {
            let prev = pts[(i + n - 1) % n];
            let cur = pts[i];
            let next = pts[(i + 1) % n];
            if prev.bulge.abs() > 1e-6 || cur.bulge.abs() > 1e-6 || cur.radius2.is_some() {
                continue;
            }
            let ux = cur.x - prev.x;
            let uy = cur.y - prev.y;
            let vx = next.x - cur.x;
            let vy = next.y - cur.y;
            let lu = ux.hypot(uy);
            let lv = vx.hypot(vy);
            if lu < 1e-4 || lv < 1e-4 {
                pts.remove(i);
                changed = true;
                break;
            }
            let cross = (ux * vy - uy * vx).abs() / (lu * lv);
            let dot = (ux * vx + uy * vy) / (lu * lv);
            if cross < 1e-4 && dot > 0.999 {
                pts.remove(i);
                changed = true;
                break;
            }
        }
    }
}

fn scale_v(v: Vec3, s: f64) -> Vec3 {
    Vec3::new(v.x * s, v.y * s, v.z * s)
}

fn canonical_dir(v: Vec3) -> Vec3 {
    let n = v.normalized();
    if n.z < -1e-6
        || (n.z.abs() <= 1e-6 && n.y < -1e-6)
        || (n.z.abs() <= 1e-6 && n.y.abs() <= 1e-6 && n.x < 0.0)
    {
        Vec3::new(-n.x, -n.y, -n.z)
    } else {
        n
    }
}

fn polygon_area_3d(pts: &[Vec3], normal: Vec3) -> f64 {
    if pts.len() < 3 {
        return 0.0;
    }
    let p0 = pts[0];
    let mut sum = Vec3::new(0.0, 0.0, 0.0);
    for i in 1..pts.len() - 1 {
        let a = pts[i].sub(p0);
        let b = pts[i + 1].sub(p0);
        let c = a.cross(b);
        sum = Vec3::new(sum.x + c.x, sum.y + c.y, sum.z + c.z);
    }
    0.5 * sum.dot(normal).abs()
}

/// Wykrywa identyfikatory ścian `ADVANCED_FACE`, które w pliku STEP mają przypisane obrzeże
/// (np. TopSolid'Wood: `STYLED_ITEM('PCV', (#364), #237)` + `COLOUR_RGB('PCV', 1.0, 0.0, 0.0)`
/// lub inny nasycony kolor dla innej grubości obrzeża).
fn extract_banded_face_ids(doc: &StepDoc) -> std::collections::HashSet<u32> {
    use std::collections::{HashMap, HashSet};

    // 1. Zbierz wszystkie `COLOUR_RGB ( 'nazwa', r, g, b )`
    let mut colours: HashMap<u32, (String, f64, f64, f64)> = HashMap::new();
    for (&id, (ty, args)) in &doc.entities {
        if ty == "COLOUR_RGB" {
            let parts = StepDoc::split_top_level(args);
            if parts.len() >= 4 {
                let name = parts[0].trim().trim_matches('\'').to_ascii_uppercase();
                let r = parts[1].trim().parse::<f64>().unwrap_or(0.0);
                let g = parts[2].trim().parse::<f64>().unwrap_or(0.0);
                let b = parts[3].trim().parse::<f64>().unwrap_or(0.0);
                colours.insert(id, (name, r, g, b));
            }
        }
    }

    let is_banding_name = |name: &str| -> bool {
        let up = name.trim().to_ascii_uppercase();
        if up.is_empty() || up.contains("PLYTA") || up.contains("BOARD") || up.contains("PANEL") {
            return false;
        }
        up.contains("PCV")
            || up.contains("PVC")
            || up.contains("ABS")
            || up.contains("OBRZEZ")
            || up.contains("OKLEIN")
            || up.contains("EDGE")
            || up.contains("BAND")
    };

    let is_saturated_edge_color = |r: f64, g: f64, b: f64| -> bool {
        let max_c = r.max(g).max(b);
        let min_c = r.min(g).min(b);
        (max_c - min_c) > 0.20
    };

    // Rekurencyjne szukanie `COLOUR_RGB` w grafie stylów (`PRESENTATION_STYLE_ASSIGNMENT` -> `SURFACE_STYLE_USAGE` -> ...)
    fn extract_all_refs(s: &str) -> Vec<u32> {
        let mut refs = Vec::new();
        let bytes = s.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'#' {
                let start = i + 1;
                let mut end = start;
                while end < bytes.len() && bytes[end].is_ascii_digit() {
                    end += 1;
                }
                if end > start {
                    if let Ok(id) = s[start..end].parse::<u32>() {
                        refs.push(id);
                    }
                }
                i = end;
            } else {
                i += 1;
            }
        }
        refs
    }

    fn collect_colours(
        doc: &StepDoc,
        colours: &HashMap<u32, (String, f64, f64, f64)>,
        ref_id: u32,
        depth: usize,
        out: &mut Vec<(String, f64, f64, f64)>,
    ) {
        if depth > 8 {
            return;
        }
        if let Some(c) = colours.get(&ref_id) {
            out.push(c.clone());
            return;
        }
        if let Some((_ty, args)) = doc.entities.get(&ref_id) {
            for r in extract_all_refs(args) {
                collect_colours(doc, colours, r, depth + 1, out);
            }
        }
    }

    let mut banded = HashSet::new();
    for (_id, (ty, args)) in &doc.entities {
        if ty != "STYLED_ITEM" {
            continue;
        }
        let parts = StepDoc::split_top_level(args);
        if parts.len() < 3 {
            continue;
        }
        let style_name = parts[0].trim().trim_matches('\'').to_string();
        let Some(target_id) = StepDoc::parse_ref(&parts[2]) else {
            continue;
        };
        // Interesują nas wyłącznie style przypięte bezpośrednio do ściany `ADVANCED_FACE` (nie do całej bryły `MANIFOLD_SOLID_BREP`)
        let is_face = doc
            .entities
            .get(&target_id)
            .is_some_and(|(t, _)| t == "ADVANCED_FACE");
        if !is_face {
            continue;
        }

        let mut matched = is_banding_name(&style_name);
        if !matched {
            let mut found_cols = Vec::new();
            for sref in extract_all_refs(&parts[1]) {
                collect_colours(doc, &colours, sref, 0, &mut found_cols);
            }
            for (cname, r, g, b) in found_cols {
                if is_banding_name(&cname) || is_saturated_edge_color(r, g, b) {
                    matched = true;
                    break;
                }
            }
        }

        if matched {
            banded.insert(target_id);
        }
    }

    banded
}

/// Mapuje oklejone pionowe ściany płaskie (`StepPlaneFace` z `has_edge_banding == true`)
/// na konkretne proste odcinki pętli `outline` (`Point2::banded = true`) — działa dla 3, 4, 5 i dowolnej liczby boków,
/// w tym dla skosów (trójkąt, ścięty narożnik). Krawędzie łukowe są pomijane.
fn mark_banded_outline_segments(
    outline: &mut [Point2],
    planes: &[StepPlaneFace],
) {
    let n = outline.len();
    if n < 3 {
        return;
    }

    for i in 0..n {
        let a = outline[i];
        if a.bulge.abs() > 1e-4 {
            continue;
        }
        let b = outline[(i + 1) % n];
        let dx = b.x - a.x;
        let dy = b.y - a.y;
        let len = dx.hypot(dy);
        if len < 0.5 {
            continue;
        }
        let mx = 0.5 * (a.x + b.x);
        let my = 0.5 * (a.y + b.y);
        let ux = dx / len;
        let uy = dy / len;
        let hit = planes.iter().any(|pl| {
            if !pl.has_edge_banding || pl.normal.z.abs() > 0.25 {
                return false;
            }
            let n2_len = pl.normal.x.hypot(pl.normal.y);
            if n2_len < 1e-6 {
                return false;
            }
            let nx = pl.normal.x / n2_len;
            let ny = pl.normal.y / n2_len;
            // Odcinek musi być równoległy do ściany (prostopadły do normalnej)
            if (ux * nx + uy * ny).abs() > 0.12 {
                return false;
            }
            // Odległość punktu środkowego odcinka od płaszczyzny ściany
            let dist = ((mx - pl.origin.x) * nx + (my - pl.origin.y) * ny).abs();
            if dist > 1.2 {
                return false;
            }
            // Sprawdź, czy środek odcinka mieści się w 2D bbox wierzchołków ściany
            if pl.vertices.is_empty() {
                return true;
            }
            let (mut min_x, mut min_y, mut max_x, mut max_y) =
                (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
            for v in &pl.vertices {
                if v.x < min_x { min_x = v.x; }
                if v.y < min_y { min_y = v.y; }
                if v.x > max_x { max_x = v.x; }
                if v.y > max_y { max_y = v.y; }
            }
            mx >= min_x - 4.0 && mx <= max_x + 4.0 && my >= min_y - 4.0 && my <= max_y + 4.0
        });
        if hit {
            outline[i].banded = true;
        }
    }
}
