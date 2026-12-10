//! Optymalizator kolejności rozkroju i punktów wejścia dla Biesse CIX:
//! **State-Aware Multi-Start Iterative Local Search (ILS)** z symulacją stanu płyty.
//!
//! Wdrożone reguły fizyki rozkroju (opisane w `CIX_ILS_RULES.md`):
//! - **R1:** 4-poziomowe podparcie próbki (niewycięta formatka `1.0` > szeroki odpad `0.7` > wąski pasek brzegowy `0.25` > dziura `0.0`).
//! - **R2:** Ciągłość pasa, kara za bezsensowne długie skoki nad sąsiednimi formatkami oraz ruchy blokowe `Or-opt` w ILS.
//! - **R3:** Dynamiczne „uwolnienie kotwicy” — duża kotwica jest chroniona tylko dopóki przylegają do niej niewycięte mniejsze formatki.
//! - **R4:** Najbliższa krawędź wejścia dla dużych kotwic oraz ostatniej formatki na arkuszu.
//! - **R5:** Zakaz dziurawienia środka płyty (*Peel-from-Outside*) — wysoka kara za wycinanie formatki zamkniętej ze wszystkich stron.
//! - **R6:** Kierunek pasa w stronę kotwicy + silna kara za wejście od brzegu płyty dla drobnicy.
//! - **R7:** Preferencja krawędzi przylegającej do innej niewyciętej kotwicy zamiast zewnętrznego brzegu stołu.
//! - **R8:** Serpentyna rzędowa/kolumnowa w stronę kotwicy + lokalna kotwica małego elementu (twardy priorytet: mały przed swoją kotwicą).
//! - **R9:** Równoległe cokoły od zewnętrznego do wewnętrznego, mały element przy cokole tuż przed nim, front cięcia kontynuowany ze strony już otwartej.
//!
//! Układ współrzędnych: `CRN="2"` (lewy dolny róg płyty, `X` w prawo `0..LPX`, `Y` w górę `0..LPY`).
//! Kierunek konturów zewnętrznych rozkroju: zawsze **CCW** (przeciwnie do wskazówek zegara).

use std::collections::HashMap;

use crate::config::AppConfig;
use crate::nesting::{NestInputPart, NestedPartInstance, NestedSheet};

/// Klasa technologiczna formatki decydująca o wagach podparcia i strategii wejścia.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartCutClass {
    /// Drobnica (małe pole powierzchni — wysokie ryzyko przesunięcia przez podciśnienie).
    Small,
    /// Cokół / wąska listwa (offset wejścia ~100 mm od narożnika, by ostatni odcinek był najdłuższy).
    Plinth,
    /// Standardowa formatka średnia.
    Medium,
    /// Duża formatka („kotwica” usztywniająca arkusz — odkładana na koniec, dopóki podpiera mniejsze).
    Anchor,
}

impl PartCutClass {
    pub fn label(self) -> &'static str {
        match self {
            Self::Small => "Drobnica",
            Self::Plinth => "Cokół",
            Self::Medium => "Średnia",
            Self::Anchor => "Kotwica",
        }
    }

    pub fn short_tag(self) -> &'static str {
        match self {
            Self::Small => "DRB",
            Self::Plinth => "COK",
            Self::Medium => "ŚRD",
            Self::Anchor => "KOT",
        }
    }
}

/// Parametry planera ILS (zasilane z `AppConfig` i edytowalne w szufladzie UI).
#[derive(Debug, Clone, PartialEq)]
pub struct CixPlannerConfig {
    pub w_support: f64,
    pub w_anchor: f64,
    pub w_travel: f64,
    pub plinth_offset_mm: f64,
    pub plinth_max_width_mm: f64,
    pub plinth_min_aspect: f64,
    pub outer_edge_support: f64,
    pub ils_iterations: usize,
    pub rng_seed: u64,
    pub kerf_mm: f64,
}

impl Default for CixPlannerConfig {
    fn default() -> Self {
        Self {
            w_support: 1.0,
            w_anchor: 1.0,
            w_travel: 1.0,
            plinth_offset_mm: 100.0,
            plinth_max_width_mm: 160.0,
            plinth_min_aspect: 6.0,
            outer_edge_support: 0.25,
            ils_iterations: 360,
            rng_seed: 7,
            kerf_mm: 12.0,
        }
    }
}

impl CixPlannerConfig {
    pub fn from_app_config(cfg: &AppConfig) -> Self {
        Self {
            w_support: cfg.cix_ils_w_support.clamp(0.1, 5.0),
            w_anchor: cfg.cix_ils_w_anchor.clamp(0.0, 5.0),
            w_travel: cfg.cix_ils_w_travel.clamp(0.1, 5.0),
            plinth_offset_mm: cfg.cix_plinth_offset_mm.clamp(20.0, 400.0),
            plinth_max_width_mm: cfg.cix_plinth_max_width_mm.clamp(40.0, 300.0),
            plinth_min_aspect: cfg.cix_plinth_min_aspect.clamp(2.5, 25.0),
            outer_edge_support: cfg.cix_outer_edge_support.clamp(0.0, 0.5),
            ils_iterations: cfg.cix_ils_iterations.clamp(60, 1500),
            rng_seed: 7,
            kerf_mm: cfg.nest_kerf_mm.max(4.0),
        }
    }
}

/// Ręczne nadpisanie punktu wejścia dla konkretnej instancji formatki na arkuszu.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LeadInOverride {
    /// Indeks krawędzi w znormalizowanym konturze CCW formatki.
    pub edge_idx: usize,
    /// Pozycja `t ∈ [0.05..0.95]` wzdłuż krawędzi CCW (`A -> B`).
    pub t: f64,
}

/// Zbiór ręcznych korekt operatora dla jednego arkusza.
#[derive(Debug, Clone, Default)]
pub struct SheetCutOverrides {
    /// Mapa `instance_idx -> LeadInOverride`.
    pub lead_ins: HashMap<usize, LeadInOverride>,
}

/// Podparcie jednej krawędzi wielokąta (w stanie płyty z danego kroku).
#[derive(Debug, Clone)]
pub struct EdgeSupportInfo {
    pub edge_idx: usize,
    pub len_mm: f64,
    /// Średni współczynnik podparcia `0.0..=1.0`.
    pub support: f64,
    /// Czy ta krawędź styka się bezpośrednio z niewyciętą dużą kotwicą (`Anchor`) — R7.
    pub touches_uncut_anchor: bool,
    /// Czy ta krawędź skierowana jest ku zewnętrznemu brzegowi stołu (wąski odpad brzegowy) — R1/R6.
    pub faces_sheet_border: bool,
    /// Wartości podparcia kolejnych próbek wzdłuż krawędzi (`0.0` = dziura, `0.25` = brzeg, `0.70` = szeroki odpad, `1.0` = niewycięta formatka).
    pub samples: Vec<f64>,
    pub p0: [f64; 2],
    pub p1: [f64; 2],
}

/// Wyliczony punkt wejścia i zamknięta ścieżka rozkroju CCW.
#[derive(Debug, Clone)]
pub struct LeadInPath {
    pub edge_idx: usize,
    pub t: f64,
    pub start: [f64; 2],
    pub is_plinth_offset: bool,
    pub is_manual: bool,
    /// Kolejne wierzchołki ścieżki cięcia (dla prostokąta: 6 punktów = 5 odcinków; pierwszy == ostatni == `start`).
    pub path_pts: Vec<[f64; 2]>,
    pub seg_lengths: Vec<f64>,
    pub edge_support: f64,
}

/// Dane pojedynczego kroku rozkroju w wyliczonym planie arkusza.
#[derive(Debug, Clone)]
pub struct CixPartStep {
    /// Indeks w `NestedSheet::placed`.
    pub inst_idx: usize,
    pub part_id: u64,
    pub name: String,
    pub class: PartCutClass,
    pub bbox_min: [f64; 2],
    pub bbox_max: [f64; 2],
    pub bbox_w: f64,
    pub bbox_h: f64,
    pub area_m2: f64,
    pub is_rectangular: bool,
    pub ccw_contour: Vec<[f64; 2]>,
    pub edges_support: Vec<EdgeSupportInfo>,
    pub lead_in: LeadInPath,
    /// Udział niepodpartego obwodu `0.0..=1.0`.
    pub unsupported_ratio: f64,
    pub support_penalty: f64,
    pub anchor_penalty: f64,
    pub rapid_travel_mm: f64,
}

/// Rozbicie kosztu całej sekwencji rozkroju.
#[derive(Debug, Clone, Default)]
pub struct CixCostBreakdown {
    pub total: f64,
    pub pen_small: f64,
    pub pen_plinth: f64,
    pub pen_medium: f64,
    pub pen_anchor_support: f64,
    pub pen_anchor_early: f64,
    pub pen_travel: f64,
    pub total_travel_mm: f64,
}

/// Kompletny plan rozkroju dla jednego arkusza `NestedSheet`.
#[derive(Debug, Clone)]
pub struct CixSheetPlan {
    pub sheet_index: usize,
    pub sheet_length: f64,
    pub sheet_width: f64,
    /// Kolejność indeksów z `NestedSheet::placed`.
    pub order: Vec<usize>,
    /// Szczegółowe kroki w dokładnie tej samej kolejności co `order`.
    pub steps: Vec<CixPartStep>,
    pub cost: CixCostBreakdown,
    pub start_cost: f64,
    pub worst_start_cost: f64,
    pub winning_start_name: String,
    pub accepted_moves: usize,
    pub total_iterations: usize,
    pub compute_ms: f64,
}

// ─────────────────────────────────────────────────────────────────────────────
// Wewnętrzna reprezentacja formatki dla szybkiej pętli ILS
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct EvalPart {
    inst_idx: usize,
    part_id: u64,
    name: String,
    class: PartCutClass,
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
    w: f64,
    h: f64,
    cx: f64,
    cy: f64,
    area_m2: f64,
    is_rectangular: bool,
    ccw_contour: Vec<[f64; 2]>,
    /// Bezpośredni fizyczni sąsiedzi na arkuszu (w promieniu `kerf + 28 mm`).
    neighbors: Vec<usize>,
    /// Czy formatka przylega co najmniej jedną stroną do zewnętrznego brzegu arkusza (bez innej formatki po drodze) — R5.
    touches_sheet_edge: bool,
    /// Największy bezpośredni sąsiad pełniący rolę lokalnej kotwicy (dla `Small` i `Plinth`) — R3/R8/R9.
    local_anchor: Option<usize>,
}

/// Prosty deterministyczny generator liczb pseudolosowych (SplitMix64).
struct SplitMix64(u64);

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_add(0x9E37_79B9_7F4A_7C15))
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        if bound <= 1 {
            return 0;
        }
        (self.next_u64() as usize) % bound
    }

    fn next_f64(&mut self) -> f64 {
        ((self.next_u64() >> 11) as f64) / ((1u64 << 53) as f64)
    }
}

pub fn polygon_signed_area(pts: &[[f64; 2]]) -> f64 {
    if pts.len() < 3 {
        return 0.0;
    }
    let mut s = 0.0;
    for i in 0..pts.len() {
        let a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        s += a[0] * b[1] - b[0] * a[1];
    }
    0.5 * s
}

fn ensure_ccw(mut pts: Vec<[f64; 2]>) -> Vec<[f64; 2]> {
    while pts.len() > 1 {
        let f = pts[0];
        let l = *pts.last().unwrap();
        if (f[0] - l[0]).hypot(f[1] - l[1]) < 1e-4 {
            pts.pop();
        } else {
            break;
        }
    }
    if polygon_signed_area(&pts) < 0.0 {
        pts.reverse();
    }
    pts
}

fn classify_part(w: f64, h: f64, area_m2: f64, cfg: &CixPlannerConfig) -> PartCutClass {
    let min_dim = w.min(h).max(1.0);
    let max_dim = w.max(h);
    let aspect = max_dim / min_dim;
    if area_m2 >= 0.50 {
        PartCutClass::Anchor
    } else if min_dim <= cfg.plinth_max_width_mm && aspect >= cfg.plinth_min_aspect {
        PartCutClass::Plinth
    } else if area_m2 < 0.10 {
        PartCutClass::Small
    } else {
        PartCutClass::Medium
    }
}

fn bboxes_adjacent(a: &EvalPart, b: &EvalPart, gap: f64) -> bool {
    let x_ov = (a.max_x.min(b.max_x) - a.min_x.max(b.min_x)) >= -gap;
    let y_ov = (a.max_y.min(b.max_y) - a.min_y.max(b.min_y)) >= -gap;
    if !x_ov || !y_ov {
        return false;
    }
    // Wymagaj faktycznego zachodzenia na siebie wzdłuż jednej z osi (nie tylko sam narożnik)
    let x_span = a.max_x.min(b.max_x) - a.min_x.max(b.min_x);
    let y_span = a.max_y.min(b.max_y) - a.min_y.max(b.min_y);
    x_span > 15.0 || y_span > 15.0
}

fn build_eval_parts(
    sheet: &NestedSheet,
    inputs: &[NestInputPart],
    cfg: &CixPlannerConfig,
) -> Vec<EvalPart> {
    let mut out = Vec::with_capacity(sheet.placed.len());
    for (inst_idx, inst) in sheet.placed.iter().enumerate() {
        let input_rect = inputs
            .iter()
            .find(|p| p.part_id == inst.part_id)
            .map(|p| p.is_rectangular)
            .unwrap_or(false);

        let (min_x, min_y, max_x, max_y) = contour_bbox(&inst.transformed_contour);
        let w = (max_x - min_x).max(1.0);
        let h = (max_y - min_y).max(1.0);
        let area_m2 = (inst.area_mm2.max(w * h)) / 1_000_000.0;

        let rot_mod = inst.rotation_deg.rem_euclid(90.0);
        let axis_aligned = rot_mod < 0.5 || (90.0 - rot_mod) < 0.5;
        let is_rect = input_rect && axis_aligned;

        let ccw_contour = if is_rect {
            vec![[min_x, min_y], [max_x, min_y], [max_x, max_y], [min_x, max_y]]
        } else {
            let clean = ensure_ccw(inst.transformed_contour.clone());
            if clean.len() >= 3 {
                clean
            } else {
                vec![[min_x, min_y], [max_x, min_y], [max_x, max_y], [min_x, max_y]]
            }
        };

        let class = classify_part(w, h, area_m2, cfg);
        out.push(EvalPart {
            inst_idx,
            part_id: inst.part_id,
            name: inst.name.clone(),
            class,
            min_x,
            min_y,
            max_x,
            max_y,
            w,
            h,
            cx: 0.5 * (min_x + max_x),
            cy: 0.5 * (min_y + max_y),
            area_m2,
            is_rectangular: is_rect,
            ccw_contour,
            neighbors: Vec::new(),
            touches_sheet_edge: false,
            local_anchor: None,
        });
    }

    // Wyznacz sąsiadów, kontakt z brzegiem płyty (R5) oraz lokalną kotwicę dla małych elementów (R3/R8/R9)
    let n = out.len();
    let adj_gap = cfg.kerf_mm + 26.0;
    let mut neigh_lists: Vec<Vec<usize>> = vec![Vec::new(); n];
    for i in 0..n {
        for j in (i + 1)..n {
            if bboxes_adjacent(&out[i], &out[j], adj_gap) {
                neigh_lists[i].push(j);
                neigh_lists[j].push(i);
            }
        }
    }

    let edge_band = sheet.trim_mm.max(0.0) + 90.0;
    for i in 0..n {
        let p = &out[i];
        // Sprawdź, czy jakakolwiek z 4 stron jest otwarta ku brzegowi arkusza bez zasłaniającego sąsiada
        let open_left = p.min_x <= edge_band
            && !neigh_lists[i]
                .iter()
                .any(|&j| out[j].max_x <= p.min_x + 5.0 && (out[j].max_y.min(p.max_y) - out[j].min_y.max(p.min_y)) > 20.0);
        let open_right = p.max_x >= sheet.sheet_length - edge_band
            && !neigh_lists[i]
                .iter()
                .any(|&j| out[j].min_x >= p.max_x - 5.0 && (out[j].max_y.min(p.max_y) - out[j].min_y.max(p.min_y)) > 20.0);
        let open_bottom = p.min_y <= edge_band
            && !neigh_lists[i]
                .iter()
                .any(|&j| out[j].max_y <= p.min_y + 5.0 && (out[j].max_x.min(p.max_x) - out[j].min_x.max(p.min_x)) > 20.0);
        let open_top = p.max_y >= sheet.sheet_width - edge_band
            && !neigh_lists[i]
                .iter()
                .any(|&j| out[j].min_y >= p.max_y - 5.0 && (out[j].max_x.min(p.max_x) - out[j].min_x.max(p.min_x)) > 20.0);

        out[i].touches_sheet_edge = open_left || open_right || open_bottom || open_top;

        // Lokalna kotwica dla Small (największy bezpośredni sąsiad — w tym także Medium lub Plinth!)
        if out[i].class == PartCutClass::Small {
            out[i].local_anchor = neigh_lists[i]
                .iter()
                .copied()
                .filter(|&j| out[j].area_m2 > out[i].area_m2 * 1.25)
                .max_by(|&a, &b| {
                    out[a]
                        .area_m2
                        .partial_cmp(&out[b].area_m2)
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
        }
        out[i].neighbors = std::mem::take(&mut neigh_lists[i]);
    }

    out
}

fn contour_bbox(pts: &[[f64; 2]]) -> (f64, f64, f64, f64) {
    if pts.is_empty() {
        return (0.0, 0.0, 0.0, 0.0);
    }
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for &[x, y] in pts {
        if x < min_x { min_x = x; }
        if y < min_y { min_y = y; }
        if x > max_x { max_x = x; }
        if y > max_y { max_y = y; }
    }
    (min_x, min_y, max_x, max_y)
}

fn point_in_part(p: &EvalPart, x: f64, y: f64) -> bool {
    if x < p.min_x || x > p.max_x || y < p.min_y || y > p.max_y {
        return false;
    }
    if p.is_rectangular {
        return true;
    }
    let pts = &p.ccw_contour;
    let n = pts.len();
    if n < 3 {
        return true;
    }
    let mut inside = false;
    let mut j = n - 1;
    for i in 0..n {
        let (xi, yi) = (pts[i][0], pts[i][1]);
        let (xj, yj) = (pts[j][0], pts[j][1]);
        let intersects = ((yi > y) != (yj > y))
            && (x < (xj - xi) * (y - yi) / (yj - yi + 1e-12) + xi);
        if intersects {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// R1: 4-poziomowe podparcie każdej krawędzi konturu CCW w bieżącym stanie płyty (`cut_mask`):
/// - `1.00`: próbka trafia w sąsiednią **niewyciętą formatkę**,
/// - `0.70`: próbka trafia w szeroki, pełny odpad wewnątrz płyty (`>= 75 mm` od krawędzi stołu),
/// - `outer_edge_support` (~`0.25`): próbka w wąskim pasku odpadu przy krawędzi arkusza (`< 75 mm`) lub poza płytą,
/// - `0.00`: próbka trafia w dziurę po już wyciętej formatce.
fn compute_edge_support(
    parts: &[EvalPart],
    part_idx: usize,
    cut_mask: &[bool],
    sheet_len: f64,
    sheet_wid: f64,
    trim_mm: f64,
    cfg: &CixPlannerConfig,
) -> Vec<EdgeSupportInfo> {
    let part = &parts[part_idx];
    let n_edges = part.ccw_contour.len();
    let probe_dist = cfg.kerf_mm + 4.0;
    let samples_per_edge: usize = if n_edges <= 4 { 10 } else { 6 };
    let border_band = trim_mm.max(0.0) + 75.0;
    let mut out = Vec::with_capacity(n_edges);

    for e in 0..n_edges {
        let p0 = part.ccw_contour[e];
        let p1 = part.ccw_contour[(e + 1) % n_edges];
        let dx = p1[0] - p0[0];
        let dy = p1[1] - p0[1];
        let len = dx.hypot(dy);
        if len < 1e-4 {
            out.push(EdgeSupportInfo {
                edge_idx: e,
                len_mm: 0.0,
                support: 0.0,
                touches_uncut_anchor: false,
                faces_sheet_border: false,
                samples: Vec::new(),
                p0,
                p1,
            });
            continue;
        }
        // Dla konturu CCW wektor normalny na zewnątrz to (dy/len, -dx/len)
        let nx = dy / len;
        let ny = -dx / len;

        let mut sum = 0.0;
        let mut anchor_hits = 0usize;
        let mut border_hits = 0usize;
        let mut samples = Vec::with_capacity(samples_per_edge);

        for k in 0..samples_per_edge {
            let t = (k as f64 + 0.5) / (samples_per_edge as f64);
            let px = p0[0] + dx * t + nx * probe_dist;
            let py = p0[1] + dy * t + ny * probe_dist;

            // Sprawdź sąsiednie formatki (szybkie O(deg))
            let mut hit_part: Option<usize> = None;
            for &nb in &part.neighbors {
                if point_in_part(&parts[nb], px, py) {
                    hit_part = Some(nb);
                    break;
                }
            }

            let val = if let Some(nb) = hit_part {
                if cut_mask[nb] {
                    0.0
                } else {
                    if parts[nb].class == PartCutClass::Anchor {
                        anchor_hits += 1;
                    }
                    1.0
                }
            } else if px < border_band
                || px > sheet_len - border_band
                || py < border_band
                || py > sheet_wid - border_band
            {
                // Wąski pasek odpadu przy krawędzi arkusza lub poza krawędzią
                border_hits += 1;
                cfg.outer_edge_support
            } else {
                // Szeroki, lity odpad wewnątrz płyty (bez sąsiedniej formatki)
                0.70
            };

            sum += val;
            samples.push(val);
        }

        out.push(EdgeSupportInfo {
            edge_idx: e,
            len_mm: len,
            support: sum / (samples_per_edge as f64),
            touches_uncut_anchor: anchor_hits * 2 >= samples_per_edge,
            faces_sheet_border: border_hits * 2 >= samples_per_edge,
            samples,
            p0,
            p1,
        });
    }
    out
}

fn edge_midpoint(e: &EdgeSupportInfo) -> [f64; 2] {
    [0.5 * (e.p0[0] + e.p1[0]), 0.5 * (e.p0[1] + e.p1[1])]
}

fn dist_pt(a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

/// Wyznacza punkt wejścia `START_POINT` i ścieżkę CCW (dla prostokąta zawsze 5 odcinków).
/// Uwzględnia R1 (podparcie 4-poziomowe), R4 (najbliższa krawędź dla kotwic/ostatniej), R6 (zakaz brzegu dla drobnicy) i R7 (kotwica przy kotwicy).
fn compute_lead_in(
    part: &EvalPart,
    edges_sup: &[EdgeSupportInfo],
    prev_pos: [f64; 2],
    is_last: bool,
    cfg: &CixPlannerConfig,
    manual: Option<LeadInOverride>,
) -> LeadInPath {
    let n = part.ccw_contour.len().max(1);
    let max_edge_len = edges_sup.iter().map(|e| e.len_mm).fold(0.0_f64, f64::max);
    let is_plinth = part.class == PartCutClass::Plinth;

    let (edge_idx, t, is_plinth_offset, is_manual) = if let Some(ov) = manual {
        let e = ov.edge_idx.min(n - 1);
        (e, ov.t.clamp(0.05, 0.95), false, true)
    } else if is_plinth && part.is_rectangular {
        // Cokół: najlepiej podparta długa krawędź (R1 gwarantuje stronę pełnej płyty zamiast brzegu stołu!)
        let best_e = edges_sup
            .iter()
            .filter(|e| e.len_mm >= max_edge_len * 0.95)
            .max_by(|a, b| {
                a.support
                    .partial_cmp(&b.support)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .map(|e| e.edge_idx)
            .unwrap_or(0);
        let len = edges_sup[best_e].len_mm.max(1.0);
        // Stały kierunek CCW: odcinek 1 = offset (100 mm), ostatni odcinek 5 = L - 100 mm
        let t_val = if len > cfg.plinth_offset_mm * 2.0 {
            (1.0 - cfg.plinth_offset_mm / len).clamp(0.5, 0.985)
        } else {
            0.5
        };
        (best_e, t_val, true, false)
    } else if is_last {
        // R4: Ostatnia formatka na arkuszu — wybierz krawędź najbliżej aktualnej pozycji freza!
        let best_e = edges_sup
            .iter()
            .filter(|e| e.len_mm > 5.0)
            .min_by(|a, b| {
                let da = dist_pt(edge_midpoint(a), prev_pos);
                let db = dist_pt(edge_midpoint(b), prev_pos);
                da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
            })
            .map(|e| e.edge_idx)
            .unwrap_or(0);
        (best_e, 0.5, false, false)
    } else if part.class == PartCutClass::Anchor {
        // R7 + R4: Dla dużej kotwicy preferuj krawędź przylegającą do innej niewyciętej kotwicy (unikaj brzegu stołu),
        // a wśród porównywalnych / gdy brak innej kotwicy wybierz najbliższą aktualnej pozycji freza.
        let anchor_edges: Vec<&EdgeSupportInfo> = edges_sup
            .iter()
            .filter(|e| e.len_mm > 5.0 && e.touches_uncut_anchor && !e.faces_sheet_border)
            .collect();
        let best_e = if !anchor_edges.is_empty() {
            anchor_edges
                .into_iter()
                .min_by(|a, b| {
                    let da = dist_pt(edge_midpoint(a), prev_pos);
                    let db = dist_pt(edge_midpoint(b), prev_pos);
                    da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
                })
                .map(|e| e.edge_idx)
                .unwrap_or(0)
        } else {
            let non_border: Vec<&EdgeSupportInfo> = edges_sup
                .iter()
                .filter(|e| e.len_mm > 5.0 && !e.faces_sheet_border)
                .collect();
            let pool: Vec<&EdgeSupportInfo> = if !non_border.is_empty() {
                non_border
            } else {
                edges_sup.iter().filter(|e| e.len_mm > 5.0).collect()
            };
            pool.into_iter()
                .min_by(|a, b| {
                    let da = dist_pt(edge_midpoint(a), prev_pos);
                    let db = dist_pt(edge_midpoint(b), prev_pos);
                    da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
                })
                .map(|e| e.edge_idx)
                .unwrap_or(0)
        };
        (best_e, 0.5, false, false)
    } else {
        // Small / Medium (R1 + R6): najwyższe podparcie (niewycięta formatka 1.0 > odpad 0.7 > brzeg 0.25 > dziura 0.0),
        // przy remisie wybierz krawędź przy kotwicy albo bliższą aktualnej pozycji freza.
        let best_sup = edges_sup
            .iter()
            .filter(|e| e.len_mm > 5.0)
            .map(|e| e.support)
            .fold(0.0_f64, f64::max);
        let best_e = edges_sup
            .iter()
            .filter(|e| e.len_mm > 5.0 && e.support >= best_sup - 0.04)
            .min_by(|a, b| {
                // Preferuj krawędź przy kotwicy, a potem bliższą prev_pos
                let anc_a = if a.touches_uncut_anchor { 0 } else { 1 };
                let anc_b = if b.touches_uncut_anchor { 0 } else { 1 };
                anc_a.cmp(&anc_b).then_with(|| {
                    let da = dist_pt(edge_midpoint(a), prev_pos);
                    let db = dist_pt(edge_midpoint(b), prev_pos);
                    da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
                })
            })
            .map(|e| e.edge_idx)
            .unwrap_or(0);
        (best_e, 0.5, false, false)
    };

    let p0 = part.ccw_contour[edge_idx];
    let p1 = part.ccw_contour[(edge_idx + 1) % n];
    let start = [p0[0] + (p1[0] - p0[0]) * t, p0[1] + (p1[1] - p0[1]) * t];

    // Zamknięta ścieżka CCW: start -> p1 -> kolejne wierzchołki -> p0 -> start
    let mut path_pts = Vec::with_capacity(n + 2);
    path_pts.push(start);
    for step in 1..=n {
        path_pts.push(part.ccw_contour[(edge_idx + step) % n]);
    }
    path_pts.push(start);

    let mut seg_lengths = Vec::with_capacity(path_pts.len() - 1);
    for w in path_pts.windows(2) {
        seg_lengths.push((w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]));
    }

    let edge_support = edges_sup.get(edge_idx).map(|e| e.support).unwrap_or(1.0);

    LeadInPath {
        edge_idx,
        t,
        start,
        is_plinth_offset,
        is_manual,
        path_pts,
        seg_lengths,
        edge_support,
    }
}

fn class_weight(cls: PartCutClass, cfg: &CixPlannerConfig) -> f64 {
    let base = match cls {
        PartCutClass::Small => 65.0,
        PartCutClass::Plinth => 85.0,
        PartCutClass::Medium => 16.0,
        PartCutClass::Anchor => 4.0,
    };
    base * cfg.w_support
}

fn evaluate_order(
    parts: &[EvalPart],
    order: &[usize],
    sheet_len: f64,
    sheet_wid: f64,
    trim_mm: f64,
    cfg: &CixPlannerConfig,
    overrides: &SheetCutOverrides,
    collect_steps: bool,
) -> (CixCostBreakdown, Vec<CixPartStep>) {
    let n = order.len();
    let mut cut_mask = vec![false; parts.len()];
    let mut pos = [0.0_f64, 0.0_f64];
    let mut cost = CixCostBreakdown::default();
    let mut steps = if collect_steps {
        Vec::with_capacity(n)
    } else {
        Vec::new()
    };

    for (k, &idx) in order.iter().enumerate() {
        let part = &parts[idx];
        let is_last = k + 1 == n;
        let sup = compute_edge_support(parts, idx, &cut_mask, sheet_len, sheet_wid, trim_mm, cfg);
        let manual = overrides.lead_ins.get(&part.inst_idx).copied();
        let li = compute_lead_in(part, &sup, pos, is_last, cfg, manual);

        let perim: f64 = sup.iter().map(|e| e.len_mm).sum::<f64>().max(1.0);
        let un: f64 = sup
            .iter()
            .map(|e| e.len_mm * (1.0 - e.support))
            .sum::<f64>()
            / perim;

        let cw = class_weight(part.class, cfg);
        let mut pen = cw * un * (1.0 + un);

        // R6: Silna kara za wejście od brzegu płyty dla drobnicy / cokołów, gdy mają niewyciętego sąsiada
        if matches!(part.class, PartCutClass::Small | PartCutClass::Plinth) {
            if let Some(le) = sup.get(li.edge_idx) {
                if le.faces_sheet_border && part.neighbors.iter().any(|&nb| !cut_mask[nb]) {
                    pen += cw * 1.4;
                }
            }
            if li.edge_support < 0.5 {
                pen += cw * 0.55;
            }
            // Kara za izolowanie drobnicy bez żadnego dobrze podpartego boku
            if !sup.iter().any(|e| e.support >= 0.65) {
                pen += cw * 0.80;
            }
        } else if li.edge_support < 0.45 && !is_last {
            pen += cw * 0.35;
        }

        // Dodatkowa kara dla cokołu, gdy obie długie krawędzie są słabo podparte
        if part.class == PartCutClass::Plinth {
            let max_l = sup.iter().map(|e| e.len_mm).fold(0.0_f64, f64::max);
            let long_edges_weak = sup
                .iter()
                .filter(|e| e.len_mm >= max_l * 0.9)
                .all(|e| e.support < 0.55);
            if long_edges_weak {
                pen += cw * 0.90;
            }
        }

        // R5: Zakaz dziurawienia środka płyty (Peel-from-Outside)
        // Jeśli formatka nie dotyka brzegu płyty i ŻADEN jej sąsiad nie został jeszcze wycięty -> duża kara!
        if !part.touches_sheet_edge && !part.neighbors.iter().any(|&nb| cut_mask[nb]) {
            pen += 75.0 * cfg.w_support;
        }

        // R3 & R8: Dynamiczne uwalnianie kotwic + twardy priorytet lokalnej kotwicy małego elementu
        let mut anch = 0.0;
        // 1) Twarda kara, jeśli wycinamy formatkę będącą lokalną kotwicą jakiegoś wciąż niewyciętego Small
        let blocks_uncut_small = part
            .neighbors
            .iter()
            .any(|&nb| !cut_mask[nb] && parts[nb].local_anchor == Some(idx));
        if blocks_uncut_small {
            anch += 120.0 * cfg.w_support;
        }
        // 2) Dynamiczna kara dla Anchor (R3): tylko gdy przylegają do niej niewycięte mniejsze formatki
        if part.class == PartCutClass::Anchor && n > 1 {
            let has_uncut_smaller_neighbor = part.neighbors.iter().any(|&nb| {
                !cut_mask[nb] && parts[nb].class != PartCutClass::Anchor
            });
            if has_uncut_smaller_neighbor {
                anch += 42.0 * cfg.w_anchor * part.area_m2 * ((n - 1 - k) as f64 / (n - 1) as f64);
            }
            // Gdy wokół kotwicy zostały już tylko inne kotwice lub puste miejsca -> kotwica UWOLNIONA (anch == 0)!
        }

        // R10: Kara za wycięcie krótszego cokołu brzegowego przed dłuższym cokołem brzegowym
        if part.class == PartCutClass::Plinth && part.touches_sheet_edge {
            let my_len = part.w.max(part.h);
            let longer_uncut_border_plinth = parts.iter().enumerate().any(|(j, q)| {
                j != idx
                    && !cut_mask[j]
                    && q.class == PartCutClass::Plinth
                    && q.touches_sheet_edge
                    && q.w.max(q.h) > my_len + 150.0
            });
            if longer_uncut_border_plinth {
                pen += 55.0 * cfg.w_support;
            }
        }

        // R2 & R11: Jazda jałowa zaczyna się od 1. formatki + progresywna (kwadratowa) kara za odległość od obecnego końca
        let travel = if k == 0 { 0.0 } else { dist_pt(li.start, pos) };
        cost.total_travel_mm += travel;
        if k > 0 {
            if travel > 380.0 {
                let excess = (travel - 380.0) / 500.0;
                cost.pen_travel += 14.0 * excess * excess * cfg.w_travel;
            }
            if travel > 650.0 {
                let skipped_nearby_front = parts.iter().enumerate().any(|(j, q)| {
                    j != idx
                        && !cut_mask[j]
                        && q.class == part.class
                        && dist_pt([q.cx, q.cy], pos) < 480.0
                        && (q.touches_sheet_edge || q.neighbors.iter().any(|&nb| cut_mask[nb]))
                });
                if skipped_nearby_front {
                    cost.pen_travel += (travel - 650.0) * 0.030 * cfg.w_travel;
                }
            }
        }
        pos = li.start;

        match part.class {
            PartCutClass::Small => cost.pen_small += pen,
            PartCutClass::Plinth => cost.pen_plinth += pen,
            PartCutClass::Medium => cost.pen_medium += pen,
            PartCutClass::Anchor => cost.pen_anchor_support += pen,
        }
        cost.pen_anchor_early += anch;

        if collect_steps {
            steps.push(CixPartStep {
                inst_idx: part.inst_idx,
                part_id: part.part_id,
                name: part.name.clone(),
                class: part.class,
                bbox_min: [part.min_x, part.min_y],
                bbox_max: [part.max_x, part.max_y],
                bbox_w: part.w,
                bbox_h: part.h,
                area_m2: part.area_m2,
                is_rectangular: part.is_rectangular,
                ccw_contour: part.ccw_contour.clone(),
                edges_support: sup,
                lead_in: li,
                unsupported_ratio: un,
                support_penalty: pen,
                anchor_penalty: anch,
                rapid_travel_mm: travel,
            });
        }

        cut_mask[idx] = true;
    }

    cost.pen_travel += cost.total_travel_mm * 0.008 * cfg.w_travel;
    cost.total = cost.pen_small
        + cost.pen_plinth
        + cost.pen_medium
        + cost.pen_anchor_support
        + cost.pen_anchor_early
        + cost.pen_travel;
    (cost, steps)
}

// ─────────────────────────────────────────────────────────────────────────────
// Heurystyki startowe (Multi-Start: R8 serpentyny + R9 cokoły od brzegu)
// ─────────────────────────────────────────────────────────────────────────────

/// Buduje kolejność cokołów od najbardziej zewnętrznego + dołącza małe elementy przy ich brzegu (R9),
/// a następnie układa pozostałe formatki adaptacyjnymi pasami/serpentyną w zadanym kierunku.
fn build_peel_serpentine(
    parts: &[EvalPart],
    axis_rows: bool,
    descending_primary: bool,
    plinths_first: bool,
    sheet_len: f64,
    sheet_wid: f64,
) -> Vec<usize> {
    let n = parts.len();
    let mut used = vec![false; n];
    let mut out = Vec::with_capacity(n);

    // 1. Opcjonalnie: najpierw zewnętrzne cokoły — R10: od najdłuższego do najkrótszego
    //    (przy zbliżonej długości: od najbardziej zewnętrznego do wewnętrznego — R9) + małe elementy przy nich
    if plinths_first {
        let mut plinths: Vec<usize> = (0..n)
            .filter(|&i| parts[i].class == PartCutClass::Plinth && parts[i].touches_sheet_edge)
            .collect();
        plinths.sort_by(|&a, &b| {
            let la = parts[a].w.max(parts[a].h);
            let lb = parts[b].w.max(parts[b].h);
            if (la - lb).abs() > 150.0 {
                lb.partial_cmp(&la).unwrap_or(std::cmp::Ordering::Equal)
            } else {
                let da = dist_to_nearest_border(&parts[a], sheet_len, sheet_wid);
                let db = dist_to_nearest_border(&parts[b], sheet_len, sheet_wid);
                da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
            }
        });
        for pi in plinths {
            if used[pi] {
                continue;
            }
            // Jeśli przy tym cokole leży mała formatka przy brzegu płyty (np. #3 przy #4), wytnij ją tuż przed cokołem!
            for &nb in &parts[pi].neighbors {
                if !used[nb] && parts[nb].class == PartCutClass::Small && parts[nb].touches_sheet_edge {
                    used[nb] = true;
                    out.push(nb);
                }
            }
            used[pi] = true;
            out.push(pi);
        }
    }

    // 2. Adaptacyjne grupowanie pozostałych formatek w rzędy (po Y) lub kolumny (po X)
    let mut rem: Vec<usize> = (0..n).filter(|&i| !used[i]).collect();
    if rem.is_empty() {
        return out;
    }

    // Wyznacz kolejność główną
    rem.sort_by(|&a, &b| {
        let va = if axis_rows { parts[a].cy } else { parts[a].cx };
        let vb = if axis_rows { parts[b].cy } else { parts[b].cx };
        if descending_primary {
            vb.partial_cmp(&va).unwrap_or(std::cmp::Ordering::Equal)
        } else {
            va.partial_cmp(&vb).unwrap_or(std::cmp::Ordering::Equal)
        }
    });

    // Grupuj w pasy po nakładaniu się przedziałów na osi głównej
    let mut bands: Vec<Vec<usize>> = Vec::new();
    for idx in rem {
        let (p0, p1) = if axis_rows {
            (parts[idx].min_y, parts[idx].max_y)
        } else {
            (parts[idx].min_x, parts[idx].max_x)
        };
        let mut placed_band = false;
        if let Some(last_band) = bands.last_mut() {
            // Sprawdź, czy środek nowej formatki leży w średnim przedziale ostatniego pasa
            let b_min = last_band
                .iter()
                .map(|&j| if axis_rows { parts[j].min_y } else { parts[j].min_x })
                .fold(f64::INFINITY, f64::min);
            let b_max = last_band
                .iter()
                .map(|&j| if axis_rows { parts[j].max_y } else { parts[j].max_x })
                .fold(f64::NEG_INFINITY, f64::max);
            let center = 0.5 * (p0 + p1);
            let ov = (p1.min(b_max) - p0.max(b_min)).max(0.0);
            let min_span = (p1 - p0).min(b_max - b_min).max(1.0);
            if (center >= b_min && center <= b_max) || ov / min_span >= 0.45 {
                last_band.push(idx);
                placed_band = true;
            }
        }
        if !placed_band {
            bands.push(vec![idx]);
        }
    }

    // Serpentyna w ramach pasów (R8)
    let mut cur_sec = out
        .last()
        .map(|&i| if axis_rows { parts[i].cx } else { parts[i].cy })
        .unwrap_or(0.0);

    for mut band in bands {
        band.sort_by(|&a, &b| {
            let va = if axis_rows { parts[a].cx } else { parts[a].cy };
            let vb = if axis_rows { parts[b].cx } else { parts[b].cy };
            va.partial_cmp(&vb).unwrap_or(std::cmp::Ordering::Equal)
        });
        // Wybierz kierunek pasa bliższy aktualnej pozycji freza (serpentyna!)
        let first_v = if axis_rows { parts[band[0]].cx } else { parts[band[0]].cy };
        let last_v = if axis_rows {
            parts[*band.last().unwrap()].cx
        } else {
            parts[*band.last().unwrap()].cy
        };
        if (last_v - cur_sec).abs() < (first_v - cur_sec).abs() {
            band.reverse();
        }
        if let Some(&last_i) = band.last() {
            cur_sec = if axis_rows { parts[last_i].cx } else { parts[last_i].cy };
        }
        out.extend(band);
    }

    out
}

fn dist_to_nearest_border(p: &EvalPart, sheet_len: f64, sheet_wid: f64) -> f64 {
    p.min_x
        .min(sheet_len - p.max_x)
        .min(p.min_y)
        .min(sheet_wid - p.max_y)
        .max(0.0)
}

/// R12: Konstrukcja startowa „Fala od frontu” (Nearest-Front Peeling):
/// 1) Cokoły brzegowe od najdłuższego do najkrótszego (R10) + równoległe od zewnątrz (R9).
/// 2) Następnie krok po kroku najbliższa bezpieczna formatka leżąca na aktualnym froncie cięcia
///    (z preferencją dla drobnicy w pobliżu i poszanowaniem lokalnych kotwic R3/R8).
fn build_nearest_front_peel(
    parts: &[EvalPart],
    sheet_len: f64,
    sheet_wid: f64,
) -> Vec<usize> {
    let n = parts.len();
    let mut used = vec![false; n];
    let mut out = Vec::with_capacity(n);

    let mut plinths: Vec<usize> = (0..n)
        .filter(|&i| parts[i].class == PartCutClass::Plinth && parts[i].touches_sheet_edge)
        .collect();
    plinths.sort_by(|&a, &b| {
        let la = parts[a].w.max(parts[a].h);
        let lb = parts[b].w.max(parts[b].h);
        if (la - lb).abs() > 150.0 {
            lb.partial_cmp(&la).unwrap_or(std::cmp::Ordering::Equal)
        } else {
            let da = dist_to_nearest_border(&parts[a], sheet_len, sheet_wid);
            let db = dist_to_nearest_border(&parts[b], sheet_len, sheet_wid);
            da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
        }
    });
    for pi in plinths {
        if used[pi] {
            continue;
        }
        for &nb in &parts[pi].neighbors {
            if !used[nb] && parts[nb].class == PartCutClass::Small && parts[nb].touches_sheet_edge {
                used[nb] = true;
                out.push(nb);
            }
        }
        used[pi] = true;
        out.push(pi);
    }

    let mut cur_pos = out
        .last()
        .map(|&i| [parts[i].cx, parts[i].cy])
        .unwrap_or([sheet_len, sheet_wid]);

    while out.len() < n {
        let mut best_i: Option<usize> = None;
        let mut best_score = f64::INFINITY;
        for i in 0..n {
            if used[i] {
                continue;
            }
            let p = &parts[i];
            let on_front = p.touches_sheet_edge || p.neighbors.iter().any(|&nb| used[nb]);
            let blocks_small = p
                .neighbors
                .iter()
                .any(|&nb| !used[nb] && parts[nb].local_anchor == Some(i));
            let active_anchor = p.class == PartCutClass::Anchor
                && p.neighbors
                    .iter()
                    .any(|&nb| !used[nb] && parts[nb].class != PartCutClass::Anchor);

            let d = dist_pt([p.cx, p.cy], cur_pos);
            let mut score = d;
            if !on_front {
                score += 1800.0;
            }
            if blocks_small {
                score += 2400.0;
            }
            if active_anchor {
                score += 1400.0;
            }
            if p.class == PartCutClass::Small && on_front {
                score -= 220.0; // lekki bonus dla drobnicy leżącej w pobliżu frontu
            }
            if score < best_score {
                best_score = score;
                best_i = Some(i);
            }
        }
        if let Some(chosen) = best_i {
            used[chosen] = true;
            cur_pos = [parts[chosen].cx, parts[chosen].cy];
            out.push(chosen);
        } else {
            break;
        }
    }
    out
}

fn build_starts(
    parts: &[EvalPart],
    sheet_len: f64,
    sheet_wid: f64,
    trim_mm: f64,
    cfg: &CixPlannerConfig,
    overrides: &SheetCutOverrides,
) -> Vec<(&'static str, Vec<usize>)> {
    let n = parts.len();
    let mut starts = vec![
        (
            "Fala od frontu (nearest-front)",
            build_nearest_front_peel(parts, sheet_len, sheet_wid),
        ),
        (
            "Serpentyna góra → dół",
            build_peel_serpentine(parts, true, true, true, sheet_len, sheet_wid),
        ),
        (
            "Serpentyna dół → góra",
            build_peel_serpentine(parts, true, false, true, sheet_len, sheet_wid),
        ),
        (
            "Serpentyna prawa → lewa",
            build_peel_serpentine(parts, false, true, true, sheet_len, sheet_wid),
        ),
        (
            "Serpentyna lewa → prawa",
            build_peel_serpentine(parts, false, false, true, sheet_len, sheet_wid),
        ),
        (
            "Rzędy góra → dół (bez cokołów)",
            build_peel_serpentine(parts, true, true, false, sheet_len, sheet_wid),
        ),
        (
            "Kolumny prawa → lewa (bez cokołów)",
            build_peel_serpentine(parts, false, true, false, sheet_len, sheet_wid),
        ),
    ];

    // Zachłanna ze stanem (dla arkuszy <= 40 formatek)
    if n <= 40 {
        let mut greedy = Vec::with_capacity(n);
        let mut rest: Vec<usize> = (0..n).collect();
        while !rest.is_empty() {
            let mut best_j = 0;
            let mut best_c = f64::INFINITY;
            for (j, &cand_i) in rest.iter().enumerate() {
                let mut probe = Vec::with_capacity(n);
                probe.extend_from_slice(&greedy);
                probe.push(cand_i);
                for &r in &rest {
                    if r != cand_i {
                        probe.push(r);
                    }
                }
                let (c, _) =
                    evaluate_order(parts, &probe, sheet_len, sheet_wid, trim_mm, cfg, overrides, false);
                if c.total < best_c {
                    best_c = c.total;
                    best_j = j;
                }
            }
            greedy.push(rest.remove(best_j));
        }
        starts.push(("Zachłanna ze stanem", greedy));
    }

    starts
}

/// Ruchy sąsiedztwa ILS: `Relocate`, `Swap`, `2-opt` oraz `Or-opt` (przeniesienie bloku 2–3 formatek — R2).
fn apply_move(order: &[usize], rng: &mut SplitMix64, kind: usize) -> Vec<usize> {
    let n = order.len();
    let mut out = order.to_vec();
    if n < 2 {
        return out;
    }
    let mut a = rng.next_usize(n);
    let mut b = rng.next_usize(n);
    while b == a {
        b = rng.next_usize(n);
    }
    match kind % 4 {
        0 => {
            // Relocate pojedynczej formatki
            let x = out.remove(a);
            out.insert(b, x);
        }
        1 => {
            // Swap dwóch formatek
            out.swap(a, b);
        }
        2 => {
            // 2-opt odwrócenie podciągu
            if a > b {
                std::mem::swap(&mut a, &mut b);
            }
            out[a..=b].reverse();
        }
        _ => {
            // Or-opt: przeniesienie spójnego bloku 2..=3 formatek (R2)
            if n >= 4 {
                let blk_len = if rng.next_f64() < 0.65 { 2 } else { 3 };
                let start = rng.next_usize(n - blk_len + 1);
                let blk: Vec<usize> = out.drain(start..(start + blk_len)).collect();
                let ins = rng.next_usize(out.len() + 1);
                for (offset, val) in blk.into_iter().enumerate() {
                    out.insert(ins + offset, val);
                }
            } else {
                out.swap(a, b);
            }
        }
    }
    out
}

fn kick_order(order: &[usize], rng: &mut SplitMix64) -> Vec<usize> {
    let mut out = order.to_vec();
    for _ in 0..3 {
        let kind = if rng.next_f64() < 0.5 { 1 } else { 0 };
        out = apply_move(&out, rng, kind);
    }
    out
}

/// Główna funkcja optymalizacji kolejności cięcia i wejść (State-Aware Multi-Start ILS z regułami R1–R9).
pub fn plan_sheet_cix_cut(
    sheet: &NestedSheet,
    inputs: &[NestInputPart],
    cfg: &CixPlannerConfig,
    overrides: &SheetCutOverrides,
) -> CixSheetPlan {
    let t0 = std::time::Instant::now();
    let parts = build_eval_parts(sheet, inputs, cfg);
    let n = parts.len();
    if n == 0 {
        return CixSheetPlan {
            sheet_index: sheet.sheet_index,
            sheet_length: sheet.sheet_length,
            sheet_width: sheet.sheet_width,
            order: Vec::new(),
            steps: Vec::new(),
            cost: CixCostBreakdown::default(),
            start_cost: 0.0,
            worst_start_cost: 0.0,
            winning_start_name: "Brak formatek".to_string(),
            accepted_moves: 0,
            total_iterations: 0,
            compute_ms: 0.0,
        };
    }

    let mut rng = SplitMix64::new(cfg.rng_seed);
    let starts = build_starts(
        &parts,
        sheet.sheet_length,
        sheet.sheet_width,
        sheet.trim_mm,
        cfg,
        overrides,
    );

    let mut best_start_name = starts[0].0;
    let mut best_start_order = starts[0].1.clone();
    let mut best_start_cost = f64::INFINITY;
    let mut worst_start_cost = 0.0_f64;

    for (name, mut ord) in starts {
        let (mut c, _) = evaluate_order(
            &parts,
            &ord,
            sheet.sheet_length,
            sheet.sheet_width,
            sheet.trim_mm,
            cfg,
            overrides,
            false,
        );
        if n >= 2 {
            for t in 0..16 {
                let cand = apply_move(&ord, &mut rng, t);
                let (ce, _) = evaluate_order(
                    &parts,
                    &cand,
                    sheet.sheet_length,
                    sheet.sheet_width,
                    sheet.trim_mm,
                    cfg,
                    overrides,
                    false,
                );
                if ce.total < c.total - 1e-9 {
                    c = ce;
                    ord = cand;
                }
            }
        }
        if c.total > worst_start_cost {
            worst_start_cost = c.total;
        }
        if c.total < best_start_cost {
            best_start_cost = c.total;
            best_start_order = ord;
            best_start_name = name;
        }
    }

    let mut cur = best_start_order.clone();
    let mut cur_cost = best_start_cost;
    let mut best = cur.clone();
    let mut best_cost = cur_cost;
    let mut stall = 0usize;
    let mut accepted = 0usize;
    let stag_limit = 40usize;

    if n >= 2 {
        for it in 0..cfg.ils_iterations {
            if stall >= stag_limit {
                let mut cand = kick_order(&best, &mut rng);
                let (mut ce, _) = evaluate_order(
                    &parts,
                    &cand,
                    sheet.sheet_length,
                    sheet.sheet_width,
                    sheet.trim_mm,
                    cfg,
                    overrides,
                    false,
                );
                for t in 0..14 {
                    let m = apply_move(&cand, &mut rng, t);
                    let (e2, _) = evaluate_order(
                        &parts,
                        &m,
                        sheet.sheet_length,
                        sheet.sheet_width,
                        sheet.trim_mm,
                        cfg,
                        overrides,
                        false,
                    );
                    if e2.total < ce.total - 1e-9 {
                        ce = e2;
                        cand = m;
                    }
                }
                if ce.total < best_cost - 1e-9 {
                    best = cand.clone();
                    best_cost = ce.total;
                    cur = cand;
                    cur_cost = ce.total;
                    accepted += 1;
                } else {
                    cur = best.clone();
                    cur_cost = best_cost;
                }
                stall = 0;
                continue;
            }

            let cand = apply_move(&cur, &mut rng, it);
            let (ce, _) = evaluate_order(
                &parts,
                &cand,
                sheet.sheet_length,
                sheet.sheet_width,
                sheet.trim_mm,
                cfg,
                overrides,
                false,
            );
            if ce.total < cur_cost - 1e-9 {
                cur = cand;
                cur_cost = ce.total;
                stall = 0;
                accepted += 1;
                if cur_cost < best_cost - 1e-9 {
                    best = cur.clone();
                    best_cost = cur_cost;
                }
            } else {
                stall += 1;
            }
        }
    }

    let (final_cost, steps) = evaluate_order(
        &parts,
        &best,
        sheet.sheet_length,
        sheet.sheet_width,
        sheet.trim_mm,
        cfg,
        overrides,
        true,
    );

    CixSheetPlan {
        sheet_index: sheet.sheet_index,
        sheet_length: sheet.sheet_length,
        sheet_width: sheet.sheet_width,
        order: best,
        steps,
        cost: final_cost,
        start_cost: best_start_cost,
        worst_start_cost,
        winning_start_name: best_start_name.to_string(),
        accepted_moves: accepted,
        total_iterations: cfg.ils_iterations,
        compute_ms: t0.elapsed().as_secs_f64() * 1000.0,
    }
}

/// Przelicza podparcie, wejścia i koszt dla już zadanej kolejności (np. po ręcznej zmianie kolejności lub wejścia).
pub fn reevaluate_sheet_plan(
    sheet: &NestedSheet,
    inputs: &[NestInputPart],
    existing_order: &[usize],
    cfg: &CixPlannerConfig,
    overrides: &SheetCutOverrides,
) -> CixSheetPlan {
    let t0 = std::time::Instant::now();
    let parts = build_eval_parts(sheet, inputs, cfg);
    let n = parts.len();
    let mut order: Vec<usize> = existing_order
        .iter()
        .copied()
        .filter(|&i| i < n)
        .collect();
    for i in 0..n {
        if !order.contains(&i) {
            order.push(i);
        }
    }
    let (cost, steps) = evaluate_order(
        &parts,
        &order,
        sheet.sheet_length,
        sheet.sheet_width,
        sheet.trim_mm,
        cfg,
        overrides,
        true,
    );
    CixSheetPlan {
        sheet_index: sheet.sheet_index,
        sheet_length: sheet.sheet_length,
        sheet_width: sheet.sheet_width,
        order,
        steps,
        start_cost: cost.total,
        worst_start_cost: cost.total,
        cost,
        winning_start_name: "Ręczna korekta".to_string(),
        accepted_moves: 0,
        total_iterations: 0,
        compute_ms: t0.elapsed().as_secs_f64() * 1000.0,
    }
}

/// Rzutuje punkt kursora `(wx, wy)` (w mm arkusza) na najbliższą krawędź konturu CCW danej formatki,
/// z przyciąganiem do środka krawędzi (`t=0.5`) oraz `plinth_offset_mm` od narożnika CCW.
pub fn project_cursor_to_lead_in(
    step: &CixPartStep,
    wx: f64,
    wy: f64,
    plinth_offset_mm: f64,
) -> Option<LeadInOverride> {
    let pts = &step.ccw_contour;
    let n = pts.len();
    if n < 3 {
        return None;
    }
    let mut best_e = 0usize;
    let mut best_t = 0.5_f64;
    let mut best_d2 = f64::INFINITY;
    let mut best_len = 1.0_f64;

    for e in 0..n {
        let a = pts[e];
        let b = pts[(e + 1) % n];
        let dx = b[0] - a[0];
        let dy = b[1] - a[1];
        let len2 = dx * dx + dy * dy;
        if len2 < 1e-4 {
            continue;
        }
        let t = (((wx - a[0]) * dx + (wy - a[1]) * dy) / len2).clamp(0.05, 0.95);
        let px = a[0] + dx * t;
        let py = a[1] + dy * t;
        let d2 = (wx - px).powi(2) + (wy - py).powi(2);
        if d2 < best_d2 {
            best_d2 = d2;
            best_e = e;
            best_t = t;
            best_len = len2.sqrt();
        }
    }

    let snap_t = 20.0 / best_len.max(1.0);
    if (best_t - 0.5).abs() < snap_t {
        best_t = 0.5;
    } else if best_len > plinth_offset_mm * 2.0 {
        let t_off = (1.0 - plinth_offset_mm / best_len).clamp(0.05, 0.95);
        if (best_t - t_off).abs() < snap_t {
            best_t = t_off;
        }
    }

    Some(LeadInOverride {
        edge_idx: best_e,
        t: best_t,
    })
}

pub fn instance_by_step<'a>(
    sheet: &'a NestedSheet,
    step: &CixPartStep,
) -> Option<&'a NestedPartInstance> {
    sheet.placed.get(step.inst_idx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dxf_writer::DxfScene;
    use crate::model::{EdgeBanding, GrainDirection};

    fn mk_input(id: u64, name: &str, w: f64, h: f64) -> NestInputPart {
        NestInputPart {
            part_id: id,
            name: name.to_string(),
            material_group: "18mm".to_string(),
            length: w,
            width: h,
            thickness: 18.0,
            grain: GrainDirection::None,
            quantity: 1,
            outer_contour: vec![[0.0, 0.0], [w, 0.0], [w, h], [0.0, h]],
            inner_holes: Vec::new(),
            area_mm2: w * h,
            is_rectangular: true,
            has_slanted_edge: false,
            has_asymmetric_ops: false,
            mirror_override: None,
            rotation_90_override: None,
            edges: EdgeBanding::default(),
            banded_outline: Vec::new(),
            scene: DxfScene {
                width_x: w,
                height_y: h,
                layers: Vec::new(),
                entities: Vec::new(),
            },
        }
    }

    fn mk_inst(id: u64, name: &str, x: f64, y: f64, w: f64, h: f64) -> NestedPartInstance {
        NestedPartInstance {
            part_id: id,
            copy_index: 0,
            name: name.to_string(),
            reflected: false,
            rotation_deg: 0.0,
            tx: x,
            ty: y,
            transformed_contour: vec![[x, y], [x + w, y], [x + w, y + h], [x, y + h]],
            label_center: [x + w * 0.5, y + h * 0.5],
            bbox_w: w,
            bbox_h: h,
            area_mm2: w * h,
            paired_slant: false,
            inside_frame: false,
            frozen: false,
        }
    }

    fn mk_sheet(placed: Vec<NestedPartInstance>) -> NestedSheet {
        NestedSheet {
            sheet_index: 0,
            material_group: "18mm".to_string(),
            sheet_length: 2800.0,
            sheet_width: 2070.0,
            trim_mm: 10.0,
            placed,
            used_area_mm2: 0.0,
            utilization_pct: 0.0,
            waste_m2: 0.0,
            paired_instances: 0,
            frame_nested_instances: 0,
            mirrored_instances: 0,
            stock_sheet_id: None,
            stock_sheet_name: None,
            sheet_contour: None,
            remnants: Vec::new(),
        }
    }

    #[test]
    fn r1_top_edge_part_enters_from_bottom_interior_not_narrow_waste() {
        // Formatka u góry ma 30 mm pustego odpadu nad sobą, a pod sobą wielką formatkę -> wejście MUSI być na dolnej krawędzi (edge 0)!
        let inputs = vec![
            mk_input(1, "Gorna", 1400.0, 260.0),
            mk_input(2, "DolnaDuza", 1800.0, 500.0),
        ];
        let sheet = mk_sheet(vec![
            mk_inst(1, "Gorna", 20.0, 1780.0, 1400.0, 260.0), // 30 mm od górnego brzegu 2070
            mk_inst(2, "DolnaDuza", 20.0, 1266.0, 1800.0, 500.0),
        ]);
        let plan = plan_sheet_cix_cut(
            &sheet,
            &inputs,
            &CixPlannerConfig::default(),
            &SheetCutOverrides::default(),
        );
        let gorna = plan.steps.iter().find(|s| s.name == "Gorna").unwrap();
        assert_eq!(
            gorna.lead_in.edge_idx, 0,
            "R1: Formatka przy górnej krawędzi musi mieć wejście na dolnym boku (edge 0), nie od brzegu płyty"
        );
    }

    #[test]
    fn r5_internal_small_part_is_not_cut_first_and_precedes_its_local_anchor() {
        // Mała formatka zamknięta w środku między 4 dużymi -> nie powinna być #1 (R5), ale musi być przed swoją lokalną kotwicą (R8)!
        let inputs = vec![
            mk_input(1, "SrodekMala", 180.0, 350.0),
            mk_input(2, "LewaKotwica", 800.0, 900.0),
            mk_input(3, "PrawaKotwica", 800.0, 900.0),
            mk_input(4, "GornaSrednia", 600.0, 400.0),
            mk_input(5, "DolnaKotwica", 1600.0, 450.0),
        ];
        let sheet = mk_sheet(vec![
            mk_inst(1, "SrodekMala", 834.0, 484.0, 180.0, 350.0),
            mk_inst(2, "LewaKotwica", 20.0, 484.0, 800.0, 900.0),
            mk_inst(3, "PrawaKotwica", 1028.0, 484.0, 800.0, 900.0),
            mk_inst(4, "GornaSrednia", 650.0, 848.0, 600.0, 400.0),
            mk_inst(5, "DolnaKotwica", 20.0, 20.0, 1600.0, 450.0),
        ]);
        let plan = plan_sheet_cix_cut(
            &sheet,
            &inputs,
            &CixPlannerConfig::default(),
            &SheetCutOverrides::default(),
        );
        assert_ne!(
            plan.steps[0].name, "SrodekMala",
            "R5: Mała formatka w środku pełnej płyty nie powinna być wycinana jako pierwsza"
        );
        let pos_mala = plan.steps.iter().position(|s| s.name == "SrodekMala").unwrap();
        let pos_dolna = plan.steps.iter().position(|s| s.name == "DolnaKotwica").unwrap();
        let pos_lewa = plan.steps.iter().position(|s| s.name == "LewaKotwica").unwrap();
        let pos_prawa = plan.steps.iter().position(|s| s.name == "PrawaKotwica").unwrap();
        assert!(
            pos_mala < pos_dolna || pos_mala < pos_lewa || pos_mala < pos_prawa,
            "R8: Mała formatka musi być wycięta przed swoją lokalną kotwicą"
        );
    }

    #[test]
    fn r4_last_anchor_picks_nearest_edge_to_previous_part() {
        // Dwie duże płyty obok siebie: #1 (prawa) -> #2 (lewa ostatnia) powinna wejść na prawej krawędzi (edge 1), najbliżej #1!
        let inputs = vec![
            mk_input(1, "LewaOstatnia", 900.0, 1800.0),
            mk_input(2, "PrawaWczesniejsza", 900.0, 1800.0),
        ];
        let sheet = mk_sheet(vec![
            mk_inst(1, "LewaOstatnia", 20.0, 100.0, 900.0, 1800.0),
            mk_inst(2, "PrawaWczesniejsza", 934.0, 100.0, 900.0, 1800.0),
        ]);
        // Wymuś kolejność: najpierw PrawaWczesniejsza (idx 1), potem LewaOstatnia (idx 0)
        let plan = reevaluate_sheet_plan(
            &sheet,
            &inputs,
            &[1, 0],
            &CixPlannerConfig::default(),
            &SheetCutOverrides::default(),
        );
        let last = &plan.steps[1];
        assert_eq!(last.name, "LewaOstatnia");
        assert_eq!(
            last.lead_in.edge_idx, 1,
            "R4: Ostatnia formatka powinna wejść na krawędzi najbliższej poprzedniej pozycji freza (prawa krawędź = edge 1)"
        );
    }

    #[test]
    fn r10_longer_border_plinths_are_cut_before_shorter_ones() {
        let inputs = vec![
            mk_input(1, "CokolDlugi", 2700.0, 100.0),
            mk_input(2, "TrawersKrotki", 764.0, 100.0),
            mk_input(3, "Srednia", 700.0, 500.0),
        ];
        let sheet = mk_sheet(vec![
            mk_inst(1, "CokolDlugi", 20.0, 20.0, 2700.0, 100.0),
            mk_inst(2, "TrawersKrotki", 20.0, 1950.0, 764.0, 100.0),
            mk_inst(3, "Srednia", 20.0, 140.0, 700.0, 500.0),
        ]);
        let plan = plan_sheet_cix_cut(
            &sheet,
            &inputs,
            &CixPlannerConfig::default(),
            &SheetCutOverrides::default(),
        );
        let pos_long = plan.steps.iter().position(|s| s.name == "CokolDlugi").unwrap();
        let pos_short = plan.steps.iter().position(|s| s.name == "TrawersKrotki").unwrap();
        assert!(
            pos_long < pos_short,
            "R10: Dłuższy cokół brzegowy (2700 mm) powinien być cięty przed krótszym (764 mm)"
        );
    }
}
