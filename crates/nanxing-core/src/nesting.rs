use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use jagua_rs::Instant as JaguaInstant;
use jagua_rs::collision_detection::hazards::filter::NoFilter;
use jagua_rs::entities::{Container, Item, Layout};
use jagua_rs::geometry::geo_traits::{Transformable, TransformableFrom};
use jagua_rs::geometry::primitives::{Rect, SPolygon};
use jagua_rs::geometry::shape_modification::{ShapeModifyConfig, ShapeModifyMode};
use jagua_rs::geometry::{DTransformation, OriginalShape, Transformation};
use jagua_rs::io::export::export_layout_snapshot;
use jagua_rs::io::ext_repr::{
    ExtContainer, ExtItem, ExtOrientation, ExtRotation, ExtSPolygon, ExtShape,
};
use jagua_rs::io::import::{Importer, ext_to_int_transformation};
use jagua_rs::probs::spp::entities::{SPInstance, SPSolution, Strip};
use rand::SeedableRng;
use rand::rngs::Xoshiro256PlusPlus;
use sparrow::config::{CompressionConfig, DEFAULT_SPARROW_CONFIG, ExplorationConfig};
use sparrow::eval::lbf_evaluator::LBFEvaluator;
use sparrow::eval::sample_eval::SampleEval;
use sparrow::optimizer::optimize;
use sparrow::sample::search::search_placement;
use sparrow::sample::uniform_sampler::allowed_poses;
use sparrow::util::listener::{OptimizationPhase, ReportType, SolutionListener};
use sparrow::util::terminator::Terminator;

use crate::LoadedStepPanel;
use crate::dxf_reader::{
    detect_asymmetric_ops, extract_through_holes, load_dxf_part_from_path, poly_bbox,
    polygon_unsigned_area,
};
use crate::dxf_writer::{
    ACI_GABARYT, DxfEntity, DxfExportOptions, DxfLayerDef, DxfScene, DxfVertex, build_dxf_scene,
    serialize_dxf_scene, tessellate_dxf_polyline, transform_dxf_entity_ex,
};
use crate::model::{GrainDirection, Operation};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NestRotationMode {
    /// Szanuje kierunek usłojenia (`Length` -> `0°/180°`, `Width` -> `90°/270°`, `None` -> co `5°` dla kształtów / `90°` dla prostokątów)
    RespectGrain,
    /// Kąty proste `0°, 90°, 180°, 270°` dla wszystkich elementów
    Step90,
    /// Obrót dyskretny co `5°` (`72` kąty) dla wszystkich elementów
    Step5,
    /// Ciągły dowolny kąt `0°..360°`
    Continuous,
}

impl NestRotationMode {
    pub fn as_ini_str(self) -> &'static str {
        match self {
            Self::RespectGrain => "grain",
            Self::Step90 => "step90",
            Self::Step5 => "step5",
            Self::Continuous => "free",
        }
    }

    pub fn from_ini_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "step90" | "90" => Self::Step90,
            "step5" | "5" => Self::Step5,
            "free" | "continuous" | "360" => Self::Continuous,
            _ => Self::RespectGrain,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::RespectGrain => "Szanuj słoje",
            Self::Step90 => "Co 90°",
            Self::Step5 => "Co 5°",
            Self::Continuous => "Ciągły 360°",
        }
    }
}

#[derive(Debug, Clone)]
pub struct NestConfig {
    pub sheet_length: f64,
    pub sheet_width: f64,
    pub trim_mm: f64,
    pub kerf_mm: f64,
    pub rotation_mode: NestRotationMode,
    pub time_limit_secs: u64,
    pub group_by_material: bool,

    // Blok A (Geometria i inteligencja układania)
    pub allow_mirror: bool,
    pub mirror_skip_asymmetric: bool,
    pub pair_slanted_parts: bool,
    pub pair_min_gain_pct: f64,
    pub fill_frame_holes: bool,
    pub min_hole_dim_mm: f64,

    // Zaawansowane parametry silnika sparrow + jagua-rs
    pub workers: usize,
    pub simplify_tolerance: f64,
    pub explore_pct: u64,
    pub rng_seed: u64,
}

impl Default for NestConfig {
    fn default() -> Self {
        Self {
            sheet_length: 2800.0,
            sheet_width: 2070.0,
            trim_mm: 10.0,
            kerf_mm: 12.0,
            rotation_mode: NestRotationMode::RespectGrain,
            time_limit_secs: 15,
            group_by_material: true,
            allow_mirror: false,
            mirror_skip_asymmetric: true,
            pair_slanted_parts: true,
            pair_min_gain_pct: 8.0,
            fill_frame_holes: true,
            min_hole_dim_mm: 120.0,
            workers: 0,
            simplify_tolerance: 0.001,
            explore_pct: 78,
            rng_seed: 0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct NestInputPart {
    pub part_id: u64,
    pub name: String,
    pub material_group: String,
    pub length: f64,
    pub width: f64,
    pub thickness: f64,
    pub grain: GrainDirection,
    pub quantity: usize,
    pub outer_contour: Vec<[f64; 2]>,
    pub inner_holes: Vec<Vec<[f64; 2]>>,
    /// Powierzchnia netto materiału (obrys zewnętrzny minus przelotowe otwory wewnętrzne).
    pub area_mm2: f64,
    pub is_rectangular: bool,
    pub has_slanted_edge: bool,
    pub has_asymmetric_ops: bool,
    /// `None` = dziedzicz z globalnego `NestConfig::allow_mirror`, `Some(b)` = wymuszenie per formatka.
    pub mirror_override: Option<bool>,
    pub scene: DxfScene,
}

impl NestInputPart {
    pub fn from_step_panel(
        part_id: u64,
        loaded: &LoadedStepPanel,
        dxf_opts: &DxfExportOptions,
        quantity: usize,
        grain_override: Option<GrainDirection>,
    ) -> Self {
        let mut panel_copy = loaded.dxf_program.clone();
        if let Some(g) = grain_override {
            panel_copy.grain = g;
        }
        let mut scene = build_dxf_scene(&panel_copy, dxf_opts);
        let lyr_kon = if dxf_opts.layer_rozkroj.trim().is_empty() {
            "KONTUR"
        } else {
            dxf_opts.layer_rozkroj.trim()
        };
        let lyr_gab = if dxf_opts.layer_gabaryt.trim().is_empty() {
            "GABARYT"
        } else {
            dxf_opts.layer_gabaryt.trim()
        };

        let mut contour_opt: Option<Vec<[f64; 2]>> = None;
        for ent in &scene.entities {
            if ent.layer().eq_ignore_ascii_case(lyr_kon) {
                if let DxfEntity::ClosedPolyline { vertices, .. } = ent {
                    let poly = tessellate_dxf_polyline(vertices, 6.0);
                    if poly.len() >= 3 {
                        contour_opt = Some(poly);
                        break;
                    }
                }
            }
        }

        let has_kontur = scene
            .entities
            .iter()
            .any(|e| e.layer().eq_ignore_ascii_case(lyr_kon));
        if has_kontur {
            scene
                .entities
                .retain(|e| !e.layer().eq_ignore_ascii_case(lyr_gab));
            scene
                .layers
                .retain(|l| !l.name.eq_ignore_ascii_case(lyr_gab));
        }

        let outer_contour = contour_opt.unwrap_or_else(|| {
            vec![
                [0.0, 0.0],
                [scene.width_x.max(1.0), 0.0],
                [scene.width_x.max(1.0), scene.height_y.max(1.0)],
                [0.0, scene.height_y.max(1.0)],
            ]
        });

        let inner_holes = extract_through_holes(&scene.entities, &outer_contour);
        let holes_area: f64 = inner_holes.iter().map(|h| polygon_unsigned_area(h)).sum();
        let outer_area = polygon_unsigned_area(&outer_contour).max(1.0);
        let area_mm2 = (outer_area - holes_area).max(1.0);

        let bbox_area = (scene.width_x * scene.height_y).max(1.0);
        let is_rectangular = (outer_area - bbox_area).abs() <= bbox_area * 0.005;
        let has_slanted = detect_slanted_edges(&outer_contour);

        let has_asymmetric_ops = panel_copy.operations.iter().any(|op| match op {
            Operation::VerticalDrill { is_through, .. } => !*is_through,
            Operation::MillPocket {
                is_through,
                depth,
                ..
            } => !*is_through && *depth < panel_copy.thickness - 0.15,
            Operation::HorizontalDrill { .. }
            | Operation::LamelloP14 { .. }
            | Operation::LamelloCabineo { .. }
            | Operation::Groove { .. } => true,
            Operation::ContourCut { .. } => false,
        });

        let mat_str = panel_copy
            .material
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Płyta");
        let material_group = format!("{:.0}mm · {}", panel_copy.thickness.max(1.0), mat_str);

        Self {
            part_id,
            name: panel_copy.name.clone(),
            material_group,
            length: scene.width_x,
            width: scene.height_y,
            thickness: panel_copy.thickness,
            grain: panel_copy.grain,
            quantity: quantity.max(1),
            outer_contour,
            inner_holes,
            area_mm2,
            is_rectangular,
            has_slanted_edge: has_slanted,
            has_asymmetric_ops,
            mirror_override: None,
            scene,
        }
    }

    pub fn from_dxf_path(
        part_id: u64,
        path: &Path,
        quantity: usize,
        grain_override: Option<GrainDirection>,
    ) -> Result<Self> {
        let mut imp = load_dxf_part_from_path(path)?;
        let has_kontur = imp.scene.entities.iter().any(|e| {
            let up = e.layer().trim().to_ascii_uppercase();
            up == "KONTUR" || up == "ROZKROJ" || up == "OUTLINE"
        });
        if has_kontur {
            imp.scene
                .entities
                .retain(|e| !e.layer().eq_ignore_ascii_case("GABARYT"));
            imp.scene
                .layers
                .retain(|l| !l.name.eq_ignore_ascii_case("GABARYT"));
        }

        let holes_area: f64 = imp
            .inner_holes
            .iter()
            .map(|h| polygon_unsigned_area(h))
            .sum();
        let outer_area = polygon_unsigned_area(&imp.outer_contour).max(1.0);
        let area_mm2 = (outer_area - holes_area).max(1.0);
        let bbox_area = (imp.scene.width_x * imp.scene.height_y).max(1.0);
        let is_rectangular = (outer_area - bbox_area).abs() <= bbox_area * 0.005;
        let has_slanted = detect_slanted_edges(&imp.outer_contour);
        let has_asym = imp.has_asymmetric_ops || detect_asymmetric_ops(&imp.scene.entities);
        let grain = grain_override.unwrap_or(imp.detected_grain);

        Ok(Self {
            part_id,
            name: imp.name,
            material_group: "DXF · Rozkrój".to_string(),
            length: imp.scene.width_x,
            width: imp.scene.height_y,
            thickness: 18.0,
            grain,
            quantity: quantity.max(1),
            outer_contour: imp.outer_contour,
            inner_holes: imp.inner_holes,
            area_mm2,
            is_rectangular,
            has_slanted_edge: has_slanted,
            has_asymmetric_ops: has_asym,
            mirror_override: None,
            scene: imp.scene,
        })
    }

    pub fn effective_mirror_allowed(&self, cfg: &NestConfig) -> bool {
        if let Some(ov) = self.mirror_override {
            return ov;
        }
        if !cfg.allow_mirror {
            return false;
        }
        if cfg.mirror_skip_asymmetric && self.has_asymmetric_ops {
            return false;
        }
        true
    }
}

#[derive(Debug, Clone)]
pub struct NestedPartInstance {
    pub part_id: u64,
    pub copy_index: usize,
    pub name: String,
    pub reflected: bool,
    pub rotation_deg: f64,
    pub tx: f64,
    pub ty: f64,
    pub transformed_contour: Vec<[f64; 2]>,
    pub label_center: [f64; 2],
    pub bbox_w: f64,
    pub bbox_h: f64,
    pub area_mm2: f64,
    pub paired_slant: bool,
    pub inside_frame: bool,
    /// Czy formatka jest zamrożona na płycie (nie jest przestawiana przy kolejnym nestingu).
    pub frozen: bool,
}

/// Opis zamrożonej formatki, którą silnik ma pozostawić dokładnie na jej pozycji
/// i dopakować pozostałe wolne miejsce na tej płycie.
#[derive(Debug, Clone)]
pub struct FrozenPlacement {
    pub sheet_index: usize,
    pub material_group: String,
    pub instance: NestedPartInstance,
}

#[derive(Debug, Clone)]
pub struct NestedSheet {
    pub sheet_index: usize,
    pub material_group: String,
    pub sheet_length: f64,
    pub sheet_width: f64,
    pub trim_mm: f64,
    pub placed: Vec<NestedPartInstance>,
    pub used_area_mm2: f64,
    pub utilization_pct: f64,
    pub waste_m2: f64,
    pub paired_instances: usize,
    pub frame_nested_instances: usize,
    pub mirrored_instances: usize,
}

#[derive(Debug, Clone)]
pub struct UnplacedPart {
    pub part_id: u64,
    pub name: String,
    pub quantity: usize,
    pub reason: String,
}

#[derive(Debug, Clone)]
pub struct NestResult {
    pub sheets: Vec<NestedSheet>,
    pub unplaced: Vec<UnplacedPart>,
    pub total_utilization_pct: f64,
    pub total_waste_m2: f64,
    pub elapsed_secs: f64,
    pub phase_label: String,
    pub is_finished: bool,
}

/// Wewnętrzny element składowy jednostki kompozytowej (pojedyncza formatka, para skosów lub rama z wypełnionym otworem).
#[derive(Debug, Clone)]
struct SubMember {
    part_id: u64,
    local_transf: DTransformation,
    inside_frame: bool,
}

#[derive(Clone)]
struct CompositeUnit {
    unit_id: u64,
    name: String,
    ext_item: ExtItem,
    fallback_rect: (f32, f32),
    members: Vec<SubMember>,
    quantity: usize,
    net_area_mm2: f64,
    is_paired_slant: bool,
}

struct CancelableTerminator {
    cancel_flag: Arc<AtomicBool>,
    timeout: Option<JaguaInstant>,
}

impl CancelableTerminator {
    fn new(cancel_flag: Arc<AtomicBool>) -> Self {
        Self {
            cancel_flag,
            timeout: None,
        }
    }
}

impl Terminator for CancelableTerminator {
    fn kill(&self) -> bool {
        if self.cancel_flag.load(Ordering::Relaxed) {
            return true;
        }
        self.timeout.is_some_and(|t| JaguaInstant::now() > t)
    }

    fn new_timeout(&mut self, timeout: Duration) {
        self.timeout = Some(JaguaInstant::now() + timeout);
    }

    fn timeout_at(&self) -> Option<JaguaInstant> {
        self.timeout
    }
}

struct LiveSheetListener<'a, F: FnMut(NestResult)> {
    parts_map: &'a HashMap<u64, NestInputPart>,
    units_map: &'a HashMap<u64, CompositeUnit>,
    completed_sheets: &'a [NestedSheet],
    unplaced: &'a [UnplacedPart],
    material_group: &'a str,
    cfg: &'a NestConfig,
    container_w: f32,
    shift_x: f64,
    shift_y: f64,
    copy_counters_base: &'a HashMap<u64, usize>,
    start_instant: Instant,
    phase: OptimizationPhase,
    last_emit: Instant,
    best_strip_w: f32,
    on_progress: &'a mut F,
}

impl<F: FnMut(NestResult)> SolutionListener for LiveSheetListener<'_, F> {
    fn report_phase(&mut self, phase: OptimizationPhase) {
        self.phase = phase;
    }

    fn report(&mut self, report: ReportType, solution: &SPSolution) {
        let is_feasible = matches!(
            report,
            ReportType::ExplFeas | ReportType::CmprFeas | ReportType::Final
        );
        if !is_feasible {
            return;
        }
        let sw = solution.strip_width();
        if report != ReportType::Final {
            if sw >= self.best_strip_w - 0.05 && self.last_emit.elapsed() < Duration::from_millis(180)
            {
                return;
            }
            if self.last_emit.elapsed() < Duration::from_millis(90) {
                return;
            }
        }
        if sw < self.best_strip_w {
            self.best_strip_w = sw;
        }
        self.last_emit = Instant::now();

        let live_sheet = extract_sheet_from_snapshot(
            solution.layout_snapshot(),
            self.container_w,
            self.completed_sheets.len(),
            self.material_group,
            self.cfg,
            self.parts_map,
            self.units_map,
            self.copy_counters_base,
            self.shift_x,
            self.shift_y,
        );

        let mut all_sheets = self.completed_sheets.to_vec();
        if !live_sheet.placed.is_empty() {
            all_sheets.push(live_sheet);
        }

        let phase_str = match self.phase {
            OptimizationPhase::Exploration => {
                format!("Eksploracja · Arkusz {}", all_sheets.len().max(1))
            }
            OptimizationPhase::Compression => {
                format!("Kompresja · Arkusz {}", all_sheets.len().max(1))
            }
        };

        let res = finalize_nest_result(
            all_sheets,
            self.unplaced.to_vec(),
            self.start_instant.elapsed().as_secs_f64(),
            phase_str,
            false,
        );
        (self.on_progress)(res);
    }
}

/// Główna funkcja wieloarkuszowego nestingu 2D (`sparrow` + `jagua-rs`) z obsługą Bloku A.
pub fn run_nesting_with_progress<F>(
    parts: &[NestInputPart],
    cfg: &NestConfig,
    cancel_flag: Arc<AtomicBool>,
    on_progress: F,
) -> Result<NestResult>
where
    F: FnMut(NestResult),
{
    run_nesting_with_frozen(parts, cfg, &[], cancel_flag, on_progress)
}

/// Wieloarkuszowy nesting 2D z obsługą zamrożonych formatek (`frozen`).
/// Zamrożone formatki pozostają na swoich dokładnych współrzędnych jako przeszkody,
/// a silnik dopakowuje pozostałe wolne miejsce niezamrożonymi formatkami.
pub fn run_nesting_with_frozen<F>(
    parts: &[NestInputPart],
    cfg: &NestConfig,
    frozen: &[FrozenPlacement],
    cancel_flag: Arc<AtomicBool>,
    mut on_progress: F,
) -> Result<NestResult>
where
    F: FnMut(NestResult),
{
    let start_instant = Instant::now();

    let usable_len = cfg.sheet_length - 2.0 * cfg.trim_mm.max(0.0);
    let usable_wid = cfg.sheet_width - 2.0 * cfg.trim_mm.max(0.0);
    if usable_len <= 5.0 || usable_wid <= 5.0 {
        bail!("Wymiar użytkowy płyty po odjęciu obrzynu jest zbyt mały");
    }

    let active_parts: Vec<NestInputPart> = parts
        .iter()
        .filter(|p| p.quantity > 0)
        .cloned()
        .collect();
    if active_parts.is_empty() {
        bail!("Brak wybranych formatek do ułożenia na arkuszu");
    }

    let parts_map: HashMap<u64, NestInputPart> = active_parts
        .iter()
        .map(|p| (p.part_id, p.clone()))
        .collect();

    let mut groups: BTreeMap<String, Vec<NestInputPart>> = BTreeMap::new();
    for p in active_parts {
        let key = if cfg.group_by_material {
            p.material_group.clone()
        } else {
            "Wszystkie formatki".to_string()
        };
        groups.entry(key).or_default().push(p);
    }

    let sep = (cfg.kerf_mm.max(0.0)) as f32;
    let half_sep = f64::from(sep) * 0.5;
    let container_w = (usable_len as f32) + sep;
    let container_h = (usable_wid as f32) + sep;
    let shift_x = cfg.trim_mm.max(0.0) - half_sep;
    let shift_y = cfg.trim_mm.max(0.0) - half_sep;

    let mut completed_sheets: Vec<NestedSheet> = Vec::new();
    let mut unplaced: Vec<UnplacedPart> = Vec::new();
    let mut copy_counters: HashMap<u64, usize> = HashMap::new();

    let total_groups = groups.len().max(1);
    let total_budget_secs = cfg.time_limit_secs.clamp(2, 600) as f64;
    let total_area_all: f64 = groups
        .values()
        .flatten()
        .map(|p| p.area_mm2 * p.quantity as f64)
        .sum::<f64>()
        .max(1.0);

    for (group_name, group_parts) in groups {
        if cancel_flag.load(Ordering::Relaxed) {
            break;
        }
        let group_area: f64 = group_parts
            .iter()
            .map(|p| p.area_mm2 * p.quantity as f64)
            .sum();
        let group_budget = if total_groups == 1 {
            total_budget_secs
        } else {
            (total_budget_secs * (group_area / total_area_all)).max(2.0)
        };

        pack_material_group(
            &group_name,
            &group_parts,
            &parts_map,
            frozen,
            cfg,
            sep,
            container_w,
            container_h,
            shift_x,
            shift_y,
            group_budget,
            start_instant,
            &cancel_flag,
            &mut completed_sheets,
            &mut unplaced,
            &mut copy_counters,
            &mut on_progress,
        )?;
    }

    let final_msg = if cancel_flag.load(Ordering::Relaxed) {
        "Zatrzymano (zachowano najlepszy układ)".to_string()
    } else {
        "Zakończono optymalizację".to_string()
    };

    let final_res = finalize_nest_result(
        completed_sheets,
        unplaced,
        start_instant.elapsed().as_secs_f64(),
        final_msg,
        true,
    );
    on_progress(final_res.clone());
    Ok(final_res)
}

#[allow(clippy::too_many_arguments)]
fn pack_material_group<F: FnMut(NestResult)>(
    group_name: &str,
    group_parts: &[NestInputPart],
    parts_map: &HashMap<u64, NestInputPart>,
    frozen_all: &[FrozenPlacement],
    cfg: &NestConfig,
    sep: f32,
    container_w: f32,
    container_h: f32,
    shift_x: f64,
    shift_y: f64,
    group_budget_secs: f64,
    start_instant: Instant,
    cancel_flag: &Arc<AtomicBool>,
    completed_sheets: &mut Vec<NestedSheet>,
    unplaced: &mut Vec<UnplacedPart>,
    copy_counters: &mut HashMap<u64, usize>,
    on_progress: &mut F,
) -> Result<()> {
    let base_sparrow = DEFAULT_SPARROW_CONFIG;
    let simpl_tol = if cfg.simplify_tolerance <= 0.0 {
        None
    } else {
        Some((cfg.simplify_tolerance as f32).clamp(0.0001, 0.05))
    };
    let item_importer = Importer::new(base_sparrow.cde_config, simpl_tol, None)
        .with_min_item_separation(sep)?;

    let seed = if cfg.rng_seed != 0 {
        cfg.rng_seed
    } else {
        0x4E41_4E58_494E_4705
    };
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(seed);

    // 1. Weryfikacja pojedynczych części względem rozmiaru pustej płyty
    let mut part_demands: HashMap<u64, usize> = HashMap::new();
    let mut fit_parts: Vec<NestInputPart> = Vec::new();

    for p in group_parts {
        let single_ext = build_ext_item_for_part(p.part_id, p, cfg);
        let fits = match item_importer.import_item(&single_ext, 0) {
            Ok(it) => item_fits_empty_sheet(&it, container_w, container_h),
            Err(_) => {
                let fb = build_bbox_fallback_ext_item(p.part_id, p, cfg);
                item_importer
                    .import_item(&fb, 0)
                    .is_ok_and(|it2| item_fits_empty_sheet(&it2, container_w, container_h))
            }
        };
        if fits {
            part_demands.insert(p.part_id, p.quantity);
            fit_parts.push(p.clone());
        } else {
            unplaced.push(UnplacedPart {
                part_id: p.part_id,
                name: p.name.clone(),
                quantity: p.quantity,
                reason: "Przekracza wymiar użytkowy płyty (sprawdź słoje, obrót lub rozmiar arkusza)"
                    .to_string(),
            });
        }
    }

    if fit_parts.is_empty() {
        return Ok(());
    }

    // 1b. Wyodrębnij zamrożone formatki dla tej grupy materiałowej i odejmij je z zapotrzebowania
    let mut frozen_by_sheet: BTreeMap<usize, Vec<FrozenPlacement>> = BTreeMap::new();
    for fp in frozen_all {
        if fp.material_group != group_name {
            continue;
        }
        let Some(rem_q) = part_demands.get_mut(&fp.instance.part_id) else {
            continue;
        };
        if *rem_q == 0 {
            continue;
        }
        // Bezpieczeństwo: upewnij się, że zamrożona formatka mieści się w aktualnym wymiarze płyty
        let (min_x, min_y, max_x, max_y) = poly_bbox(&fp.instance.transformed_contour);
        if min_x < -1.0
            || min_y < -1.0
            || max_x > cfg.sheet_length + 1.0
            || max_y > cfg.sheet_width + 1.0
        {
            continue;
        }
        *rem_q -= 1;
        frozen_by_sheet
            .entry(fp.sheet_index)
            .or_default()
            .push(fp.clone());
    }

    // 2. Zbudowanie jednostek kompozytowych (Blok A: Wypełnianie otworów w ramach + Parowanie skosów)
    let mut next_unit_id: u64 = 1_000_000;
    let mut composite_units: Vec<CompositeUnit> = Vec::new();

    if cfg.fill_frame_holes {
        pack_frame_holes_prepass(
            &fit_parts,
            &mut part_demands,
            cfg,
            &item_importer,
            &mut rng,
            &mut next_unit_id,
            &mut composite_units,
        );
    }

    if cfg.pair_slanted_parts {
        pair_slanted_parts_prepass(
            &fit_parts,
            &mut part_demands,
            cfg,
            sep,
            container_w,
            container_h,
            &item_importer,
            &mut next_unit_id,
            &mut composite_units,
        );
    }

    // Pozostałe pojedyncze sztuki jako standardowe jednostki 1-elementowe
    for p in &fit_parts {
        let rem_q = part_demands.get(&p.part_id).copied().unwrap_or(0);
        if rem_q == 0 {
            continue;
        }
        let uid = next_unit_id;
        next_unit_id += 1;
        let ext_item = build_ext_item_for_part(uid, p, cfg);
        composite_units.push(CompositeUnit {
            unit_id: uid,
            name: p.name.clone(),
            ext_item,
            fallback_rect: (p.length.max(1.0) as f32, p.width.max(1.0) as f32),
            members: vec![SubMember {
                part_id: p.part_id,
                local_transf: DTransformation::empty(),
                inside_frame: false,
            }],
            quantity: rem_q,
            net_area_mm2: p.area_mm2,
            is_paired_slant: false,
        });
    }

    let units_map: HashMap<u64, CompositeUnit> = composite_units
        .iter()
        .map(|u| (u.unit_id, u.clone()))
        .collect();

    let mut remaining_units: Vec<(u64, usize)> = composite_units
        .iter()
        .map(|u| (u.unit_id, u.quantity))
        .collect();

    let usable_sheet_area = f64::from(container_w - sep) * f64::from(container_h - sep);
    let group_start = Instant::now();

    // 2b. Najpierw obsłuż płyty zawierające zamrożone formatki (zostają dokładnie na swoich miejscach,
    // a silnik dopakowuje pozostałe wolne miejsce niezamrożonymi jednostkami).
    const FROZEN_OBSTACLE_ID_BASE: u64 = 9_000_000_000;
    for (_orig_sheet_idx, frozen_list) in frozen_by_sheet {
        if cancel_flag.load(Ordering::Relaxed) {
            break;
        }
        let fixed_container =
            build_fixed_sheet_container(container_w, container_h, item_importer.cde_config)?;
        let mut base_layout = Layout::new(fixed_container);

        // Umieść zamrożone formatki jako nietykalne przeszkody (z kerfem!) na `base_layout`
        for (f_idx, fp) in frozen_list.iter().enumerate() {
            let Some(part) = parts_map.get(&fp.instance.part_id) else {
                continue;
            };
            let obs_id = FROZEN_OBSTACLE_ID_BASE + f_idx as u64;
            let obs_ext = build_ext_item_for_part(obs_id, part, cfg);
            let obs_item = match item_importer.import_item(&obs_ext, 900_000 + f_idx) {
                Ok(it) => it,
                Err(_) => {
                    let fb = build_bbox_fallback_ext_item(obs_id, part, cfg);
                    match item_importer.import_item(&fb, 900_000 + f_idx) {
                        Ok(it2) => it2,
                        Err(_) => continue,
                    }
                }
            };
            let ext_dt = DTransformation::new(
                fp.instance.rotation_deg.to_radians() as f32,
                (
                    (fp.instance.tx - shift_x) as f32,
                    (fp.instance.ty - shift_y) as f32,
                ),
            )
            .with_reflection(fp.instance.reflected);
            let int_dt = ext_to_int_transformation(&ext_dt, &obs_item.shape_orig().pre_transform);
            base_layout.place_item(&obs_item, int_dt);
        }

        // Przygotuj niezamrożone jednostki do dopakowania wokół przeszkód
        remaining_units.retain(|(_, q)| *q > 0);
        let mut cand_items: Vec<(Arc<Item>, usize, f32, f32)> =
            Vec::with_capacity(remaining_units.len());
        for (idx, (uid, qty)) in remaining_units.iter().enumerate() {
            let unit = &units_map[uid];
            let item = match item_importer.import_item(&unit.ext_item, idx) {
                Ok(it) => it,
                Err(_) => {
                    let fb = ExtItem {
                        id: *uid,
                        orientation: unit.ext_item.orientation.clone(),
                        shape: ExtShape::Rectangle {
                            x_min: 0.0,
                            y_min: 0.0,
                            width: unit.fallback_rect.0,
                            height: unit.fallback_rect.1,
                        },
                        min_quality: None,
                    };
                    item_importer.import_item(&fb, idx)?
                }
            };
            let bb = item.shape_cd().bbox();
            cand_items.push((item, *qty, bb.width(), bb.height()));
        }

        // Wieloprzebiegowe dopakowanie wokół zamrożonych formatek (różne strategie kolejności)
        let sample_cfg = base_sparrow.expl_cfg.separator_config.sample_config;
        let mut best_layout = base_layout.clone();
        let mut best_counts: HashMap<u64, usize> = HashMap::new();
        let mut best_added_area = 0.0_f64;

        if !cand_items.is_empty() {
            let n = cand_items.len();
            let mut strategies: Vec<Vec<usize>> = Vec::new();

            // 1. Największa powierzchnia najpierw
            let mut by_area: Vec<usize> = (0..n).collect();
            by_area.sort_by(|&a, &b| {
                cand_items[b]
                    .0
                    .shape_cd()
                    .area()
                    .total_cmp(&cand_items[a].0.shape_cd().area())
            });
            strategies.push(by_area.clone());

            // 2. Najdłuższy bok najpierw
            let mut by_max_dim: Vec<usize> = (0..n).collect();
            by_max_dim.sort_by(|&a, &b| {
                cand_items[b]
                    .2
                    .max(cand_items[b].3)
                    .total_cmp(&cand_items[a].2.max(cand_items[a].3))
            });
            strategies.push(by_max_dim);

            // 3. Najwyższy wymiar Y najpierw
            let mut by_h: Vec<usize> = (0..n).collect();
            by_h.sort_by(|&a, &b| cand_items[b].3.total_cmp(&cand_items[a].3));
            strategies.push(by_h);

            // 4. Przeplatane duże/małe (zig-zag)
            let mut zigzag = Vec::with_capacity(n);
            let mut lo = 0usize;
            let mut hi = n;
            while lo < hi {
                zigzag.push(by_area[lo]);
                lo += 1;
                if lo < hi {
                    hi -= 1;
                    zigzag.push(by_area[hi]);
                }
            }
            strategies.push(zigzag);

            // 5. Kolejne 2 przebiegi z `by_area` i innym losowaniem próbek `rng`
            strategies.push(by_area.clone());
            strategies.push(by_area);

            for order in strategies {
                if cancel_flag.load(Ordering::Relaxed) {
                    break;
                }
                let mut trial_layout = base_layout.clone();
                let mut trial_counts: HashMap<u64, usize> = HashMap::new();
                let mut trial_area = 0.0_f64;

                for &it_idx in &order {
                    let (ref item, qty, _, _) = cand_items[it_idx];
                    let uid = item.external_id();
                    let unit_net_area = units_map
                        .get(&uid)
                        .map(|u| u.net_area_mm2)
                        .unwrap_or(0.0);
                    for _ in 0..qty {
                        let evaluator = LBFEvaluator::new(&trial_layout, item);
                        let (best_sample, _) = search_placement(
                            &trial_layout,
                            item,
                            None,
                            evaluator,
                            sample_cfg,
                            &mut rng,
                        );
                        if let Some((d_transf, SampleEval::Clear { .. })) = best_sample {
                            trial_layout.place_item(item, d_transf);
                            *trial_counts.entry(uid).or_insert(0) += 1;
                            trial_area += unit_net_area;
                        } else {
                            break;
                        }
                    }
                }

                if trial_area > best_added_area {
                    best_added_area = trial_area;
                    best_layout = trial_layout;
                    best_counts = trial_counts;
                }
            }
        }

        // Wyciągnij nowo dopakowane formatki (przeszkody FROZEN_OBSTACLE_ID_BASE zostaną pominięte,
        // bo nie ma ich w `units_map`)
        let snap = best_layout.save();
        let mut sheet = extract_sheet_from_snapshot_advancing_counters(
            &snap,
            container_w,
            completed_sheets.len(),
            group_name,
            cfg,
            parts_map,
            &units_map,
            copy_counters,
            shift_x,
            shift_y,
        );

        // Dołącz zamrożone formatki w ich dokładnych oryginalnych pozycjach
        for fp in &frozen_list {
            let mut inst = fp.instance.clone();
            inst.frozen = true;
            let entry = copy_counters.entry(inst.part_id).or_insert(0);
            *entry += 1;
            inst.copy_index = *entry;
            sheet.used_area_mm2 += inst.area_mm2;
            if inst.reflected {
                sheet.mirrored_instances += 1;
            }
            if inst.paired_slant {
                sheet.paired_instances += 1;
            }
            if inst.inside_frame {
                sheet.frame_nested_instances += 1;
            }
            sheet.placed.push(inst);
        }

        let sheet_area_mm2 = (cfg.sheet_length * cfg.sheet_width).max(1.0);
        sheet.utilization_pct = (sheet.used_area_mm2 / sheet_area_mm2 * 100.0).min(100.0);
        sheet.waste_m2 = ((sheet_area_mm2 - sheet.used_area_mm2).max(0.0)) * 1e-6;
        sheet.placed.sort_by(|a, b| {
            a.label_center[0]
                .total_cmp(&b.label_center[0])
                .then_with(|| a.label_center[1].total_cmp(&b.label_center[1]))
        });

        for (uid, q) in &mut remaining_units {
            if let Some(&placed_q) = best_counts.get(uid) {
                *q = q.saturating_sub(placed_q);
            }
        }
        remaining_units.retain(|(_, q)| *q > 0);

        completed_sheets.push(sheet);

        let progress_res = finalize_nest_result(
            completed_sheets.clone(),
            unplaced.clone(),
            start_instant.elapsed().as_secs_f64(),
            format!("Dopakowano płytę {} wokół zamrożonych…", completed_sheets.len()),
            false,
        );
        on_progress(progress_res);
    }

    while remaining_units.iter().any(|(_, q)| *q > 0) {
        if cancel_flag.load(Ordering::Relaxed) {
            break;
        }
        remaining_units.retain(|(_, q)| *q > 0);
        if remaining_units.is_empty() {
            break;
        }

        let rem_area: f64 = remaining_units
            .iter()
            .filter_map(|(uid, q)| units_map.get(uid).map(|u| u.net_area_mm2 * (*q as f64)))
            .sum();
        let est_rem_sheets = ((rem_area / (usable_sheet_area * 0.78)).ceil() as usize).max(1);
        let elapsed_group = group_start.elapsed().as_secs_f64();
        let left_secs = (group_budget_secs - elapsed_group).max(1.5);
        let sheet_secs = (left_secs / est_rem_sheets as f64).clamp(1.2, group_budget_secs.max(1.5));

        let mut sp_items: Vec<(Arc<Item>, usize)> = Vec::with_capacity(remaining_units.len());
        for (idx, (uid, qty)) in remaining_units.iter().enumerate() {
            let unit = &units_map[uid];
            let item = match item_importer.import_item(&unit.ext_item, idx) {
                Ok(it) => it,
                Err(_) => {
                    let fb = ExtItem {
                        id: *uid,
                        orientation: unit.ext_item.orientation.clone(),
                        shape: ExtShape::Rectangle {
                            x_min: 0.0,
                            y_min: 0.0,
                            width: unit.fallback_rect.0,
                            height: unit.fallback_rect.1,
                        },
                        min_quality: None,
                    };
                    item_importer.import_item(&fb, idx)?
                }
            };
            sp_items.push((item, *qty));
        }

        let total_inflated_area: f32 = sp_items
            .iter()
            .map(|(it, q)| it.shape_cd().area() * (*q as f32))
            .sum();
        let init_width = (total_inflated_area / container_h).max(container_w * 0.5);

        let base_strip = Strip::new(
            container_h,
            base_sparrow.cde_config,
            ShapeModifyConfig::default(),
            init_width,
        )?;
        let instance = SPInstance::new(sp_items.clone(), base_strip);

        let n_workers = if cfg.workers > 0 {
            cfg.workers.clamp(1, 32)
        } else {
            std::thread::available_parallelism()
                .map(|n| n.get().clamp(1, 6))
                .unwrap_or(3)
        };
        let expl_ratio = (cfg.explore_pct.clamp(20, 95) as f64) / 100.0;
        let cmpr_ratio = 1.0 - expl_ratio;

        let mut expl_cfg: ExplorationConfig = base_sparrow.expl_cfg;
        expl_cfg.time_limit = Duration::from_secs_f64((sheet_secs * expl_ratio).max(0.6));
        expl_cfg.separator_config.n_workers = n_workers;

        let mut cmpr_cfg: CompressionConfig = base_sparrow.cmpr_cfg;
        cmpr_cfg.time_limit = Duration::from_secs_f64((sheet_secs * cmpr_ratio).max(0.3));
        cmpr_cfg.separator_config.n_workers = n_workers;

        let mut listener = LiveSheetListener {
            parts_map,
            units_map: &units_map,
            completed_sheets,
            unplaced,
            material_group: group_name,
            cfg,
            container_w,
            shift_x,
            shift_y,
            copy_counters_base: copy_counters,
            start_instant,
            phase: OptimizationPhase::Exploration,
            last_emit: Instant::now() - Duration::from_secs(1),
            best_strip_w: f32::INFINITY,
            on_progress,
        };
        let mut terminator = CancelableTerminator::new(Arc::clone(cancel_flag));

        let sol_res = optimize(
            instance,
            Xoshiro256PlusPlus::from_rng(&mut rng),
            &mut listener,
            &mut terminator,
            &expl_cfg,
            &cmpr_cfg,
            None,
        );

        let fixed_container =
            build_fixed_sheet_container(container_w, container_h, base_sparrow.cde_config)?;
        let mut sheet_layout = Layout::new(fixed_container);
        let mut placed_unit_counts: HashMap<u64, usize> = HashMap::new();

        if let Ok(sol) = sol_res {
            let fits_single_sheet = sol
                .layout_snapshot()
                .placed_items()
                .values()
                .all(|pi| pi.shape().bbox().x_max <= container_w + 1e-2);

            if fits_single_sheet {
                let sheet = extract_sheet_from_snapshot_advancing_counters(
                    sol.layout_snapshot(),
                    container_w + 1.0,
                    completed_sheets.len(),
                    group_name,
                    cfg,
                    parts_map,
                    &units_map,
                    copy_counters,
                    shift_x,
                    shift_y,
                );
                completed_sheets.push(sheet);
                remaining_units.clear();
                break;
            }

            let mut candidates: Vec<_> = sol
                .layout_snapshot()
                .placed_items()
                .values()
                .filter(|pi| {
                    let bb = pi.shape().bbox();
                    bb.x_min >= -1e-2
                        && bb.y_min >= -1e-2
                        && bb.x_max <= container_w + 1e-2
                        && bb.y_max <= container_h + 1e-2
                })
                .collect();
            candidates.sort_by(|a, b| a.shape().bbox().x_min.total_cmp(&b.shape().bbox().x_min));

            for pi in candidates {
                let uid = pi.item().external_id();
                let cand_poly = pi.item().shape_cd().transform_clone(&pi.d_transf().compose());
                if !sheet_layout.cde().detect_poly_collision(&cand_poly, &NoFilter) {
                    sheet_layout.place_item(pi.item(), pi.d_transf());
                    *placed_unit_counts.entry(uid).or_insert(0) += 1;
                }
            }
        }

        // Dopełnianie wolnych miejsc na stałym arkuszu
        let mut order_by_size: Vec<usize> = (0..sp_items.len()).collect();
        order_by_size.sort_by(|&a, &b| {
            sp_items[b]
                .0
                .shape_cd()
                .area()
                .total_cmp(&sp_items[a].0.shape_cd().area())
        });

        let sample_cfg = expl_cfg.separator_config.sample_config;
        for &it_idx in &order_by_size {
            let (ref item, total_qty) = sp_items[it_idx];
            let uid = item.external_id();
            let already = placed_unit_counts.get(&uid).copied().unwrap_or(0);
            let missing = total_qty.saturating_sub(already);
            for _ in 0..missing {
                let evaluator = LBFEvaluator::new(&sheet_layout, item);
                let (best_sample, _) = search_placement(
                    &sheet_layout,
                    item,
                    None,
                    evaluator,
                    sample_cfg,
                    &mut rng,
                );
                if let Some((d_transf, SampleEval::Clear { .. })) = best_sample {
                    sheet_layout.place_item(item, d_transf);
                    *placed_unit_counts.entry(uid).or_insert(0) += 1;
                } else {
                    break;
                }
            }
        }

        if placed_unit_counts.is_empty() {
            for (uid, qty) in remaining_units.drain(..) {
                if let Some(unit) = units_map.get(&uid) {
                    for sub in &unit.members {
                        let p_name = parts_map
                            .get(&sub.part_id)
                            .map(|p| p.name.clone())
                            .unwrap_or_else(|| unit.name.clone());
                        unplaced.push(UnplacedPart {
                            part_id: sub.part_id,
                            name: p_name,
                            quantity: qty,
                            reason: "Nie udało się znaleźć bezkolizyjnego położenia na arkuszu"
                                .to_string(),
                        });
                    }
                }
            }
            break;
        }

        for (uid, qty) in &mut remaining_units {
            if let Some(&used_q) = placed_unit_counts.get(uid) {
                *qty = qty.saturating_sub(used_q);
            }
        }

        let snap = sheet_layout.save();
        let sheet = extract_sheet_from_snapshot_advancing_counters(
            &snap,
            container_w + 1.0,
            completed_sheets.len(),
            group_name,
            cfg,
            parts_map,
            &units_map,
            copy_counters,
            shift_x,
            shift_y,
        );
        completed_sheets.push(sheet);

        let interim = finalize_nest_result(
            completed_sheets.clone(),
            unplaced.clone(),
            start_instant.elapsed().as_secs_f64(),
            format!("Ukończono Arkusz {}", completed_sheets.len()),
            false,
        );
        on_progress(interim);
    }

    Ok(())
}

/// Blok A.3: Sub-nesting mniejszych formatek wewnątrz dużych otworów przelotowych ram.
#[allow(clippy::too_many_arguments)]
fn pack_frame_holes_prepass(
    fit_parts: &[NestInputPart],
    part_demands: &mut HashMap<u64, usize>,
    cfg: &NestConfig,
    item_importer: &Importer,
    rng: &mut Xoshiro256PlusPlus,
    next_unit_id: &mut u64,
    out_units: &mut Vec<CompositeUnit>,
) {
    let min_dim = cfg.min_hole_dim_mm.max(40.0);
    let min_hole_area = (min_dim * min_dim * 0.5).max(1_600.0);

    // Wybierz formatki będące ramami z dużymi otworami (od największych)
    let mut frame_indices: Vec<usize> = fit_parts
        .iter()
        .enumerate()
        .filter(|(_, p)| {
            p.inner_holes.iter().any(|h| {
                let (x0, y0, x1, y1) = poly_bbox(h);
                (x1 - x0) >= min_dim && (y1 - y0) >= min_dim && polygon_unsigned_area(h) >= min_hole_area
            })
        })
        .map(|(i, _)| i)
        .collect();
    frame_indices.sort_by(|&a, &b| fit_parts[b].area_mm2.total_cmp(&fit_parts[a].area_mm2));

    if frame_indices.is_empty() {
        return;
    }

    // Kolejność mniejszych kandydatów (od największego mieszczącego się do najmniejszego)
    let mut child_indices: Vec<usize> = (0..fit_parts.len()).collect();
    child_indices.sort_by(|&a, &b| fit_parts[b].area_mm2.total_cmp(&fit_parts[a].area_mm2));

    let sample_cfg = DEFAULT_SPARROW_CONFIG.expl_cfg.separator_config.sample_config;

    for &f_idx in &frame_indices {
        let frame = &fit_parts[f_idx];
        let frame_qty = part_demands.get(&frame.part_id).copied().unwrap_or(0);
        if frame_qty == 0 {
            continue;
        }

        // Kąt bazowy ramy na arkuszu przy zachowaniu słojów
        let frame_base_deg: f32 = match (cfg.rotation_mode, frame.grain) {
            (NestRotationMode::RespectGrain, GrainDirection::Width) => 90.0,
            _ => 0.0,
        };

        for _copy in 0..frame_qty {
            if part_demands.get(&frame.part_id).copied().unwrap_or(0) == 0 {
                break;
            }

            let mut frame_members: Vec<SubMember> = vec![SubMember {
                part_id: frame.part_id,
                local_transf: DTransformation::empty(),
                inside_frame: false,
            }];
            let mut total_net_area = frame.area_mm2;
            let mut lock_frame_grain_axis = false;
            let mut forbid_frame_mirror = !frame.effective_mirror_allowed(cfg);
            let mut any_child_placed = false;

            for (h_i, hole_poly) in frame.inner_holes.iter().enumerate() {
                let (hx0, hy0, hx1, hy1) = poly_bbox(hole_poly);
                if (hx1 - hx0) < min_dim || (hy1 - hy0) < min_dim {
                    continue;
                }
                let hole_area = polygon_unsigned_area(hole_poly);
                if hole_area < min_hole_area {
                    continue;
                }

                let clean_hole = sanitize_polygon_for_jagua(hole_poly);
                if clean_hole.len() < 3 {
                    continue;
                }

                let ext_cont = ExtContainer {
                    id: h_i as u64,
                    shape: ExtShape::SimplePolygon(ExtSPolygon(clean_hole)),
                    zones: vec![],
                };
                // `item_importer` ma `offset = sep/2`: dla kontenera robi Deflate o sep/2,
                // a dla wkładanych detali Inflate o sep/2 -> dokładny odstęp `sep` od ścianki otworu!
                let Ok(hole_container) = item_importer.import_container(&ext_cont) else {
                    continue;
                };
                let mut hole_layout = Layout::new(hole_container);

                for &c_idx in &child_indices {
                    let child = &fit_parts[c_idx];
                    if child.part_id == frame.part_id || child.area_mm2 >= hole_area * 0.92 {
                        continue;
                    }
                    let mut avail = part_demands.get(&child.part_id).copied().unwrap_or(0);
                    if avail == 0 {
                        continue;
                    }

                    let child_rot =
                        resolve_child_rotation_in_frame(child, frame_base_deg, cfg.rotation_mode);
                    let child_mirror = child.effective_mirror_allowed(cfg);
                    let child_ext = ExtItem {
                        id: child.part_id,
                        orientation: ExtOrientation {
                            rotation: child_rot,
                            reflection_axes: if child_mirror { vec![0.0] } else { vec![] },
                        },
                        shape: build_part_ext_shape(child),
                        min_quality: None,
                    };
                    let Ok(child_item) = item_importer.import_item(&child_ext, 0) else {
                        continue;
                    };

                    while avail > 0 {
                        let evaluator = LBFEvaluator::new(&hole_layout, &child_item);
                        let (best, _) = search_placement(
                            &hole_layout,
                            &child_item,
                            None,
                            evaluator,
                            sample_cfg,
                            rng,
                        );
                        if let Some((dt, SampleEval::Clear { .. })) = best {
                            hole_layout.place_item(&child_item, dt);
                            avail -= 1;
                            *part_demands.get_mut(&child.part_id).unwrap() -= 1;
                            total_net_area += child.area_mm2;
                            any_child_placed = true;
                            if cfg.rotation_mode == NestRotationMode::RespectGrain
                                && child.grain != GrainDirection::None
                            {
                                lock_frame_grain_axis = true;
                            }
                            if !child_mirror {
                                forbid_frame_mirror = true;
                            }
                        } else {
                            break;
                        }
                    }
                }

                let ext_hole_sol = export_layout_snapshot(&hole_layout.save(), 0);
                for ext_pi in ext_hole_sol.placed_items {
                    frame_members.push(SubMember {
                        part_id: ext_pi.item_id,
                        local_transf: DTransformation::from(ext_pi.transformation),
                        inside_frame: true,
                    });
                }
            }

            if !any_child_placed {
                // Skoro do pierwszej pustej sztuki tej ramy nie zmieścił się żaden detal z puli,
                // pozostałe sztuki tej ramy idą jako zwykłe pojedyncze formatki.
                break;
            }

            *part_demands.get_mut(&frame.part_id).unwrap() -= 1;
            let uid = *next_unit_id;
            *next_unit_id += 1;

            let mut ext_item = build_ext_item_for_part(uid, frame, cfg);
            if lock_frame_grain_axis {
                ext_item.orientation.rotation = ExtRotation::Discrete {
                    angles: vec![frame_base_deg, (frame_base_deg + 180.0) % 360.0],
                };
            }
            if forbid_frame_mirror {
                ext_item.orientation.reflection_axes.clear();
            }

            out_units.push(CompositeUnit {
                unit_id: uid,
                name: format!("{} [+wnętrze]", frame.name),
                ext_item,
                fallback_rect: (frame.length.max(1.0) as f32, frame.width.max(1.0) as f32),
                members: frame_members,
                quantity: 1,
                net_area_mm2: total_net_area,
                is_paired_slant: false,
            });
        }
    }
}

fn resolve_child_rotation_in_frame(
    child: &NestInputPart,
    frame_base_deg: f32,
    rot_mode: NestRotationMode,
) -> ExtRotation {
    match rot_mode {
        NestRotationMode::RespectGrain => match child.grain {
            GrainDirection::Length => {
                let a = (360.0 - frame_base_deg).rem_euclid(180.0);
                ExtRotation::Discrete {
                    angles: vec![a, a + 180.0],
                }
            }
            GrainDirection::Width => {
                let a = (90.0 - frame_base_deg).rem_euclid(180.0);
                ExtRotation::Discrete {
                    angles: vec![a, a + 180.0],
                }
            }
            GrainDirection::None => {
                if child.is_rectangular {
                    ExtRotation::Stepped { step: 90.0 }
                } else {
                    ExtRotation::Stepped { step: 5.0 }
                }
            }
        },
        NestRotationMode::Step90 => ExtRotation::Stepped { step: 90.0 },
        NestRotationMode::Step5 => ExtRotation::Stepped { step: 5.0 },
        NestRotationMode::Continuous => ExtRotation::Continuous {},
    }
}

/// Blok A.2: Wstępne parowanie skośnych formatek (trójkąty, trapezy, skosy poddaszowe) w zwarte prostokąty.
#[allow(clippy::too_many_arguments)]
fn pair_slanted_parts_prepass(
    fit_parts: &[NestInputPart],
    part_demands: &mut HashMap<u64, usize>,
    cfg: &NestConfig,
    sep: f32,
    container_w: f32,
    container_h: f32,
    item_importer: &Importer,
    next_unit_id: &mut u64,
    out_units: &mut Vec<CompositeUnit>,
) {
    for part in fit_parts {
        if !part.has_slanted_edge || part.is_rectangular {
            continue;
        }
        let qty = part_demands.get(&part.part_id).copied().unwrap_or(0);
        if qty < 2 {
            continue;
        }

        if let Some((hull_pts, p1_dt, p2_dt, pair_orient)) =
            try_find_best_slant_pair(part, cfg, sep, container_w, container_h, item_importer)
        {
            let num_pairs = qty / 2;
            let leftover = qty % 2;
            part_demands.insert(part.part_id, leftover);

            let (hx0, hy0, hx1, hy1) = poly_bbox(&hull_pts);
            let uid = *next_unit_id;
            *next_unit_id += 1;

            let clean_hull: Vec<(f32, f32)> =
                hull_pts.iter().map(|p| (p[0] as f32, p[1] as f32)).collect();
            let ext_item = ExtItem {
                id: uid,
                orientation: pair_orient,
                shape: ExtShape::SimplePolygon(ExtSPolygon(clean_hull)),
                min_quality: None,
            };

            out_units.push(CompositeUnit {
                unit_id: uid,
                name: format!("{} [para ×2]", part.name),
                ext_item,
                fallback_rect: ((hx1 - hx0).max(1.0) as f32, (hy1 - hy0).max(1.0) as f32),
                members: vec![
                    SubMember {
                        part_id: part.part_id,
                        local_transf: p1_dt,
                        inside_frame: false,
                    },
                    SubMember {
                        part_id: part.part_id,
                        local_transf: p2_dt,
                        inside_frame: false,
                    },
                ],
                quantity: num_pairs,
                net_area_mm2: part.area_mm2 * 2.0,
                is_paired_slant: true,
            });
        }
    }
}

fn try_find_best_slant_pair(
    part: &NestInputPart,
    cfg: &NestConfig,
    sep: f32,
    container_w: f32,
    container_h: f32,
    item_importer: &Importer,
) -> Option<(Vec<[f64; 2]>, DTransformation, DTransformation, ExtOrientation)> {
    let base_ext = build_ext_item_for_part(part.part_id, part, cfg);
    let item = item_importer.import_item(&base_ext, 0).ok()?;

    // Zbuduj tymczasowy Layout z umieszczonym pierwszym egzemplarzem do ultraszybkiej detekcji kolizji CDEngine
    let pre = item.shape_orig().pre_transform;
    let p1_int_dt = ext_to_int_transformation(&DTransformation::empty(), &pre);
    let arena_r = (part.length.hypot(part.width) as f32 * 4.0 + sep * 4.0).max(500.0);
    let arena_cont = Container::new(
        OriginalShape {
            shape: SPolygon::try_from(Rect::try_new(-arena_r, -arena_r, arena_r, arena_r).ok()?).ok()?,
            pre_transform: DTransformation::empty(),
            modify_mode: ShapeModifyMode::Deflate,
            modify_config: ShapeModifyConfig::default(),
        },
        vec![],
        item_importer.cde_config,
    )
    .ok()?;
    let mut pair_layout = Layout::new(arena_cont);
    pair_layout.place_item(&item, p1_int_dt);

    // Znajdź najdłuższą skośną krawędź i jej normalną zewnętrzną
    let slant_edges = collect_slanted_edges(&part.outer_contour);
    if slant_edges.is_empty() {
        return None;
    }

    let mirror_ok = part.effective_mirror_allowed(cfg);
    let free_rot = matches!(
        cfg.rotation_mode,
        NestRotationMode::Step5 | NestRotationMode::Continuous
    ) || (cfg.rotation_mode == NestRotationMode::RespectGrain
        && part.grain == GrainDirection::None);

    // Kąty względne drugiego egzemplarza w układzie pierwszego egzemplarza:
    // obrót 180° ZAWSZE zachowuje oś usłojenia (zarówno dla Length jak i Width)!
    let mut cand_poses: Vec<(bool, f64)> = vec![(false, std::f64::consts::PI)];
    if mirror_ok {
        cand_poses.push((true, 0.0));
        cand_poses.push((true, std::f64::consts::PI));
    }
    if free_rot {
        for &(_, _, _, _, ang) in slant_edges.iter().take(2) {
            if mirror_ok {
                // Odbicie względem osi X + obrót o 2*ang daje odbicie symetryczne dokładnie wzdłuż krawędzi skośnej!
                cand_poses.push((true, 2.0 * ang));
                cand_poses.push((true, 2.0 * ang + std::f64::consts::PI));
            }
        }
    }

    let single_bbox_area = part.length * part.width;
    let min_gain_ratio = (cfg.pair_min_gain_pct.clamp(1.0, 60.0)) / 100.0;
    let target_bbox_ceiling = 2.0 * single_bbox_area * (1.0 - min_gain_ratio);
    let diag = part.length.hypot(part.width);
    let max_hull_area = (2.0 * part.area_mm2 + f64::from(sep) * diag) * 1.18;

    let mut best_pair: Option<(f64, Vec<[f64; 2]>, DTransformation)> = None;

    for (refl2, rot2) in cand_poses {
        for &(mx, my, nx, ny, _) in slant_edges.iter().take(3) {
            // Wyrównaj środki skośnych krawędzi obu egzemplarzy (gwarantuje idealne złożenie przeciwprostokątnych w prostokąt!)
            let m2_rot = transform_pt([mx, my], refl2, rot2, 0.0, 0.0);
            let tx_tangent = -ny;
            let ty_tangent = nx;

            for &slide in &[0.0_f64, -0.08 * diag, 0.08 * diag, -0.18 * diag, 0.18 * diag] {
                for &sign in &[1.0_f64, -1.0_f64] {
                    let dir_x = nx * sign;
                    let dir_y = ny * sign;

                    // Wyszukiwanie binarne minimalnego dystansu bezkolizyjnego wzdłuż normalnej krawędzi skośnej
                    let base_tx = mx - m2_rot[0] + tx_tangent * slide;
                    let base_ty = my - m2_rot[1] + ty_tangent * slide;

                    let collides_at = |dist: f64| -> bool {
                        let ext_dt = DTransformation::new(
                            rot2 as f32,
                            ((base_tx + dir_x * dist) as f32, (base_ty + dir_y * dist) as f32),
                        )
                        .with_reflection(refl2);
                        let int_dt = ext_to_int_transformation(&ext_dt, &pre);
                        let p2_cd = item.shape_cd().transform_clone(&int_dt.compose());
                        pair_layout.cde().detect_poly_collision(&p2_cd, &NoFilter)
                    };

                    let mut hi = diag * 1.5 + f64::from(sep) * 2.0;
                    if collides_at(hi) {
                        continue;
                    }
                    // Start z lekkim wejściem w głąb (-sep*2), żeby zawsze uchwycić styk obu przeciwprostokątnych!
                    let mut lo = -f64::from(sep) * 2.0 - 2.0;
                    if !collides_at(lo) {
                        lo = -diag * 0.25;
                        if !collides_at(lo) {
                            continue;
                        }
                    }
                    for _ in 0..20 {
                        let mid = 0.5 * (lo + hi);
                        if collides_at(mid) {
                            lo = mid;
                        } else {
                            hi = mid;
                        }
                    }
                    let safe_dist = hi + 0.05;
                    let cand_tx = base_tx + dir_x * safe_dist;
                    let cand_ty = base_ty + dir_y * safe_dist;

                    let p2_pts: Vec<[f64; 2]> = part
                        .outer_contour
                        .iter()
                        .map(|&p| transform_pt(p, refl2, rot2, cand_tx, cand_ty))
                        .collect();

                    let mut combined = Vec::with_capacity(part.outer_contour.len() + p2_pts.len());
                    combined.extend_from_slice(&part.outer_contour);
                    combined.extend_from_slice(&p2_pts);

                    let hull = convex_hull_2d(&combined);
                    if hull.len() < 3 {
                        continue;
                    }
                    let hull_area = polygon_unsigned_area(&hull);
                    if hull_area > max_hull_area {
                        continue;
                    }
                    let (bx0, by0, bx1, by1) = poly_bbox(&hull);
                    let bbox_area = (bx1 - bx0) * (by1 - by0);
                    if bbox_area > target_bbox_ceiling {
                        continue;
                    }

                    if best_pair.as_ref().is_none_or(|(best_b, _, _)| bbox_area < *best_b) {
                        let p2_dt =
                            DTransformation::new(rot2 as f32, (cand_tx as f32, cand_ty as f32))
                                .with_reflection(refl2);
                        best_pair = Some((bbox_area, hull, p2_dt));
                    }
                }
            }
        }
    }

    let (_, raw_hull, raw_p2_dt) = best_pair?;
    let (min_x, min_y, _, _) = poly_bbox(&raw_hull);
    let shifted_hull: Vec<[f64; 2]> = raw_hull
        .into_iter()
        .map(|p| [p[0] - min_x, p[1] - min_y])
        .collect();

    let shift_dt = DTransformation::new(0.0, (-min_x as f32, -min_y as f32));
    let p1_dt = shift_dt;
    let p2_dt = Transformation::from(raw_p2_dt)
        .transform(&Transformation::from(shift_dt))
        .decompose();

    let mut pair_orient = base_ext.orientation.clone();
    if raw_p2_dt.reflected && !mirror_ok {
        pair_orient.reflection_axes.clear();
    }

    // Upewnij się, że sparowany klocek nadal mieści się na pustym arkuszu!
    let test_ext = ExtItem {
        id: 999_999,
        orientation: pair_orient.clone(),
        shape: ExtShape::SimplePolygon(ExtSPolygon(
            shifted_hull.iter().map(|p| (p[0] as f32, p[1] as f32)).collect(),
        )),
        min_quality: None,
    };
    let test_item = item_importer.import_item(&test_ext, 0).ok()?;
    if !item_fits_empty_sheet(&test_item, container_w, container_h) {
        return None;
    }

    Some((shifted_hull, p1_dt, p2_dt, pair_orient))
}

fn detect_slanted_edges(pts: &[[f64; 2]]) -> bool {
    !collect_slanted_edges(pts).is_empty()
}

/// Zwraca listę `(mid_x, mid_y, nx, ny, angle_rad)` skośnych krawędzi posortowaną od najdłuższej.
fn collect_slanted_edges(pts: &[[f64; 2]]) -> Vec<(f64, f64, f64, f64, f64)> {
    let n = pts.len();
    if n < 3 {
        return Vec::new();
    }
    let mut edges: Vec<(f64, (f64, f64, f64, f64, f64))> = Vec::new();
    for i in 0..n {
        let a = pts[i];
        let b = pts[(i + 1) % n];
        let dx = b[0] - a[0];
        let dy = b[1] - a[1];
        let len = dx.hypot(dy);
        if len < 25.0 {
            continue;
        }
        let ux = dx / len;
        let uy = dy / len;
        // Krawędź skośna: odchylona od osi X i Y o co najmniej ~4°
        if ux.abs() > 0.07 && uy.abs() > 0.07 {
            let mx = 0.5 * (a[0] + b[0]);
            let my = 0.5 * (a[1] + b[1]);
            let nx = uy;
            let ny = -ux;
            let ang = dy.atan2(dx);
            edges.push((len, (mx, my, nx, ny, ang)));
        }
    }
    edges.sort_by(|a, b| b.0.total_cmp(&a.0));
    edges.into_iter().map(|(_, e)| e).collect()
}

fn transform_pt(pt: [f64; 2], reflected: bool, angle_rad: f64, tx: f64, ty: f64) -> [f64; 2] {
    let yr = if reflected { -pt[1] } else { pt[1] };
    let (s, c) = angle_rad.sin_cos();
    [pt[0] * c - yr * s + tx, pt[0] * s + yr * c + ty]
}

/// Otoczka wypukła 2D (algorytm Monotone Chain, wynik w porządku CCW).
fn convex_hull_2d(pts: &[[f64; 2]]) -> Vec<[f64; 2]> {
    let mut sorted = pts.to_vec();
    sorted.sort_by(|a, b| a[0].total_cmp(&b[0]).then_with(|| a[1].total_cmp(&b[1])));
    sorted.dedup_by(|a, b| (a[0] - b[0]).hypot(a[1] - b[1]) < 0.02);
    if sorted.len() < 3 {
        return sorted;
    }

    let cross = |o: [f64; 2], a: [f64; 2], b: [f64; 2]| -> f64 {
        (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])
    };

    let mut lower: Vec<[f64; 2]> = Vec::with_capacity(sorted.len());
    for &p in &sorted {
        while lower.len() >= 2 && cross(lower[lower.len() - 2], lower[lower.len() - 1], p) <= 0.0 {
            lower.pop();
        }
        lower.push(p);
    }

    let mut upper: Vec<[f64; 2]> = Vec::with_capacity(sorted.len());
    for &p in sorted.iter().rev() {
        while upper.len() >= 2 && cross(upper[upper.len() - 2], upper[upper.len() - 1], p) <= 0.0 {
            upper.pop();
        }
        upper.push(p);
    }

    lower.pop();
    upper.pop();
    lower.extend(upper);
    lower
}

fn build_fixed_sheet_container(
    container_w: f32,
    container_h: f32,
    cde_config: jagua_rs::collision_detection::CDEConfig,
) -> Result<Container> {
    Container::new(
        OriginalShape {
            shape: SPolygon::try_from(Rect::try_new(0.0, 0.0, container_w, container_h)?)?,
            pre_transform: DTransformation::empty(),
            modify_mode: ShapeModifyMode::Deflate,
            modify_config: ShapeModifyConfig::default(),
        },
        vec![],
        cde_config,
    )
}

fn item_fits_empty_sheet(item: &Item, container_w: f32, container_h: f32) -> bool {
    let mut buf = item.shape_cd().as_ref().clone();
    allowed_poses(item).any(|(reflected, rot)| {
        let pose = DTransformation::new(rot, (0.0, 0.0)).with_reflection(reflected);
        let bb = buf
            .transform_from(item.shape_cd().as_ref(), &pose.compose())
            .bbox();
        bb.width() <= container_w + 1e-3 && bb.height() <= container_h + 1e-3
    })
}

fn build_part_ext_shape(part: &NestInputPart) -> ExtShape {
    let clean_pts = sanitize_polygon_for_jagua(&part.outer_contour);
    if clean_pts.len() >= 3 {
        ExtShape::SimplePolygon(ExtSPolygon(clean_pts))
    } else {
        ExtShape::Rectangle {
            x_min: 0.0,
            y_min: 0.0,
            width: part.length.max(1.0) as f32,
            height: part.width.max(1.0) as f32,
        }
    }
}

fn build_ext_item_for_part(item_id: u64, part: &NestInputPart, cfg: &NestConfig) -> ExtItem {
    let mirror = part.effective_mirror_allowed(cfg);
    ExtItem {
        id: item_id,
        orientation: ExtOrientation {
            rotation: resolve_ext_rotation(part, cfg.rotation_mode),
            reflection_axes: if mirror { vec![0.0] } else { vec![] },
        },
        shape: build_part_ext_shape(part),
        min_quality: None,
    }
}

fn build_bbox_fallback_ext_item(item_id: u64, part: &NestInputPart, cfg: &NestConfig) -> ExtItem {
    let mirror = part.effective_mirror_allowed(cfg);
    ExtItem {
        id: item_id,
        orientation: ExtOrientation {
            rotation: resolve_ext_rotation(part, cfg.rotation_mode),
            reflection_axes: if mirror { vec![0.0] } else { vec![] },
        },
        shape: ExtShape::Rectangle {
            x_min: 0.0,
            y_min: 0.0,
            width: part.length.max(1.0) as f32,
            height: part.width.max(1.0) as f32,
        },
        min_quality: None,
    }
}

fn resolve_ext_rotation(part: &NestInputPart, rot_mode: NestRotationMode) -> ExtRotation {
    match rot_mode {
        NestRotationMode::RespectGrain => match part.grain {
            GrainDirection::Length => ExtRotation::Discrete {
                angles: vec![0.0, 180.0],
            },
            GrainDirection::Width => ExtRotation::Discrete {
                angles: vec![90.0, 270.0],
            },
            GrainDirection::None => {
                if part.is_rectangular {
                    ExtRotation::Stepped { step: 90.0 }
                } else {
                    ExtRotation::Stepped { step: 5.0 }
                }
            }
        },
        NestRotationMode::Step90 => ExtRotation::Stepped { step: 90.0 },
        NestRotationMode::Step5 => ExtRotation::Stepped { step: 5.0 },
        NestRotationMode::Continuous => ExtRotation::Continuous {},
    }
}

fn sanitize_polygon_for_jagua(pts: &[[f64; 2]]) -> Vec<(f32, f32)> {
    if pts.len() < 3 {
        return Vec::new();
    }
    let mut deduped: Vec<[f64; 2]> = Vec::with_capacity(pts.len());
    for &p in pts {
        if deduped
            .last()
            .is_none_or(|prev| (p[0] - prev[0]).hypot(p[1] - prev[1]) > 0.05)
        {
            deduped.push(p);
        }
    }
    if deduped.len() > 2 {
        let first = deduped[0];
        let last = deduped[deduped.len() - 1];
        if (first[0] - last[0]).hypot(first[1] - last[1]) <= 0.05 {
            deduped.pop();
        }
    }
    let mut cleaned: Vec<[f64; 2]> = Vec::with_capacity(deduped.len());
    let n = deduped.len();
    if n >= 3 {
        for i in 0..n {
            let prev = deduped[(i + n - 1) % n];
            let cur = deduped[i];
            let next = deduped[(i + 1) % n];
            let v1 = (cur[0] - prev[0], cur[1] - prev[1]);
            let v2 = (next[0] - cur[0], next[1] - cur[1]);
            let l1 = v1.0.hypot(v1.1);
            let l2 = v2.0.hypot(v2.1);
            if l1 > 0.05 && l2 > 0.05 {
                let cross = (v1.0 * v2.1 - v1.1 * v2.0).abs() / (l1 * l2);
                let dot = (v1.0 * v2.0 + v1.1 * v2.1) / (l1 * l2);
                if cross > 1e-4 || (dot > 0.0 && cross > 1e-6) {
                    cleaned.push(cur);
                }
            }
        }
    }
    let src = if cleaned.len() >= 3 { &cleaned } else { &deduped };
    src.iter().map(|p| (p[0] as f32, p[1] as f32)).collect()
}

#[allow(clippy::too_many_arguments)]
fn extract_sheet_from_snapshot(
    snapshot: &jagua_rs::entities::LayoutSnapshot,
    max_container_x: f32,
    sheet_index: usize,
    material_group: &str,
    cfg: &NestConfig,
    parts_map: &HashMap<u64, NestInputPart>,
    units_map: &HashMap<u64, CompositeUnit>,
    copy_counters_base: &HashMap<u64, usize>,
    shift_x: f64,
    shift_y: f64,
) -> NestedSheet {
    let mut local_counters = copy_counters_base.clone();
    extract_sheet_from_snapshot_advancing_counters(
        snapshot,
        max_container_x,
        sheet_index,
        material_group,
        cfg,
        parts_map,
        units_map,
        &mut local_counters,
        shift_x,
        shift_y,
    )
}

#[allow(clippy::too_many_arguments)]
fn extract_sheet_from_snapshot_advancing_counters(
    snapshot: &jagua_rs::entities::LayoutSnapshot,
    max_container_x: f32,
    sheet_index: usize,
    material_group: &str,
    cfg: &NestConfig,
    parts_map: &HashMap<u64, NestInputPart>,
    units_map: &HashMap<u64, CompositeUnit>,
    copy_counters: &mut HashMap<u64, usize>,
    shift_x: f64,
    shift_y: f64,
) -> NestedSheet {
    let valid_keys: std::collections::HashSet<_> = snapshot
        .placed_items()
        .iter()
        .filter(|(_, pi)| pi.shape().bbox().x_max <= max_container_x + 1e-2)
        .map(|(k, _)| k)
        .collect();

    let ext_layout = export_layout_snapshot(snapshot, sheet_index as u64);

    let mut placed: Vec<NestedPartInstance> = Vec::new();
    let mut used_area_mm2 = 0.0_f64;
    let mut paired_instances = 0usize;
    let mut frame_nested_instances = 0usize;
    let mut mirrored_instances = 0usize;

    for ((pk, _pi), ext_pi) in snapshot
        .placed_items()
        .iter()
        .zip(ext_layout.placed_items.into_iter())
    {
        if !valid_keys.contains(&pk) {
            continue;
        }
        let Some(unit) = units_map.get(&ext_pi.item_id) else {
            continue;
        };
        let unit_transf = DTransformation::from(ext_pi.transformation);

        for sub in &unit.members {
            let Some(part) = parts_map.get(&sub.part_id) else {
                continue;
            };
            let composed = Transformation::from(sub.local_transf)
                .transform(&Transformation::from(unit_transf))
                .decompose();

            let reflected = composed.reflected;
            let rot_rad = f64::from(composed.rotation());
            let rot_deg = rot_rad.to_degrees().rem_euclid(360.0);
            let tx = f64::from(composed.translation().0) + shift_x;
            let ty = f64::from(composed.translation().1) + shift_y;

            let transformed_contour: Vec<[f64; 2]> = part
                .outer_contour
                .iter()
                .map(|&p| transform_pt(p, reflected, rot_rad, tx, ty))
                .collect();

            let (min_x, min_y, max_x, max_y) = poly_bbox(&transformed_contour);
            let label_center =
                polygon_visual_center(&transformed_contour, min_x, min_y, max_x, max_y);

            let entry = copy_counters.entry(part.part_id).or_insert(0);
            *entry += 1;
            let copy_index = *entry;

            used_area_mm2 += part.area_mm2;
            if unit.is_paired_slant {
                paired_instances += 1;
            }
            if sub.inside_frame {
                frame_nested_instances += 1;
            }
            if reflected {
                mirrored_instances += 1;
            }

            placed.push(NestedPartInstance {
                part_id: part.part_id,
                copy_index,
                name: part.name.clone(),
                reflected,
                rotation_deg: rot_deg,
                tx,
                ty,
                transformed_contour,
                label_center,
                bbox_w: (max_x - min_x).max(0.0),
                bbox_h: (max_y - min_y).max(0.0),
                area_mm2: part.area_mm2,
                paired_slant: unit.is_paired_slant,
                inside_frame: sub.inside_frame,
                frozen: false,
            });
        }
    }

    placed.sort_by(|a, b| {
        a.label_center[0]
            .total_cmp(&b.label_center[0])
            .then_with(|| a.label_center[1].total_cmp(&b.label_center[1]))
    });

    let gross_area_mm2 = (cfg.sheet_length * cfg.sheet_width).max(1.0);
    let utilization_pct = ((used_area_mm2 / gross_area_mm2) * 100.0).clamp(0.0, 100.0);
    let waste_m2 = ((gross_area_mm2 - used_area_mm2).max(0.0)) * 1e-6;

    NestedSheet {
        sheet_index,
        material_group: material_group.to_string(),
        sheet_length: cfg.sheet_length,
        sheet_width: cfg.sheet_width,
        trim_mm: cfg.trim_mm,
        placed,
        used_area_mm2,
        utilization_pct,
        waste_m2,
        paired_instances,
        frame_nested_instances,
        mirrored_instances,
    }
}

fn polygon_visual_center(
    pts: &[[f64; 2]],
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
) -> [f64; 2] {
    if pts.len() < 3 {
        return [(min_x + max_x) * 0.5, (min_y + max_y) * 0.5];
    }
    let mut signed_area2 = 0.0;
    let mut cx = 0.0;
    let mut cy = 0.0;
    for i in 0..pts.len() {
        let a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        let cross = a[0] * b[1] - b[0] * a[1];
        signed_area2 += cross;
        cx += (a[0] + b[0]) * cross;
        cy += (a[1] + b[1]) * cross;
    }
    if signed_area2.abs() > 1e-3 {
        let inv = 1.0 / (3.0 * signed_area2);
        let cand = [cx * inv, cy * inv];
        if point_in_polygon(cand, pts) {
            return cand;
        }
    }
    let bbox_c = [(min_x + max_x) * 0.5, (min_y + max_y) * 0.5];
    if point_in_polygon(bbox_c, pts) {
        return bbox_c;
    }
    let mid_y = (min_y + max_y) * 0.5;
    let mut xs: Vec<f64> = Vec::new();
    for i in 0..pts.len() {
        let a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        if (a[1] <= mid_y && b[1] > mid_y) || (b[1] <= mid_y && a[1] > mid_y) {
            let t = (mid_y - a[1]) / (b[1] - a[1]);
            xs.push(a[0] + t * (b[0] - a[0]));
        }
    }
    xs.sort_by(f64::total_cmp);
    if xs.len() >= 2 {
        return [(xs[0] + xs[1]) * 0.5, mid_y];
    }
    pts[0]
}

pub fn point_in_polygon(pt: [f64; 2], poly: &[[f64; 2]]) -> bool {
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

fn finalize_nest_result(
    sheets: Vec<NestedSheet>,
    unplaced: Vec<UnplacedPart>,
    elapsed_secs: f64,
    phase_label: String,
    is_finished: bool,
) -> NestResult {
    let total_used_mm2: f64 = sheets.iter().map(|s| s.used_area_mm2).sum();
    let total_gross_mm2: f64 = sheets
        .iter()
        .map(|s| s.sheet_length * s.sheet_width)
        .sum();
    let total_utilization_pct = if total_gross_mm2 > 1.0 {
        ((total_used_mm2 / total_gross_mm2) * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    };
    let total_waste_m2: f64 = sheets.iter().map(|s| s.waste_m2).sum();

    NestResult {
        sheets,
        unplaced,
        total_utilization_pct,
        total_waste_m2,
        elapsed_secs,
        phase_label,
        is_finished,
    }
}

/// Buduje kompletną scenę `DxfScene` dla pojedynczego ułożonego arkusza (z obsługą odbić lustrzanych, par i wnętrz ram).
pub fn build_nested_sheet_dxf_scene(
    sheet: &NestedSheet,
    parts_map: &HashMap<u64, NestInputPart>,
) -> DxfScene {
    let mut layers: Vec<DxfLayerDef> = vec![DxfLayerDef {
        name: "ARKUSZ".to_string(),
        color_aci: ACI_GABARYT,
    }];
    let mut entities: Vec<DxfEntity> = Vec::new();

    let sl = sheet.sheet_length;
    let sw = sheet.sheet_width;

    entities.push(DxfEntity::ClosedPolyline {
        layer: "ARKUSZ".to_string(),
        color_aci: Some(ACI_GABARYT),
        linetype: None,
        vertices: vec![
            DxfVertex::plain(0.0, 0.0),
            DxfVertex::plain(sl, 0.0),
            DxfVertex::plain(sl, sw),
            DxfVertex::plain(0.0, sw),
        ],
    });

    if sheet.trim_mm > 0.05 && sl > 2.0 * sheet.trim_mm && sw > 2.0 * sheet.trim_mm {
        let tr = sheet.trim_mm;
        layers.push(DxfLayerDef {
            name: "OBRZYN".to_string(),
            color_aci: 9,
        });
        entities.push(DxfEntity::ClosedPolyline {
            layer: "OBRZYN".to_string(),
            color_aci: Some(9),
            linetype: Some("DASHED"),
            vertices: vec![
                DxfVertex::plain(tr, tr),
                DxfVertex::plain(sl - tr, tr),
                DxfVertex::plain(sl - tr, sw - tr),
                DxfVertex::plain(tr, sw - tr),
            ],
        });
    }

    for inst in &sheet.placed {
        let Some(part) = parts_map.get(&inst.part_id) else {
            continue;
        };
        for lyr in &part.scene.layers {
            if !layers
                .iter()
                .any(|existing| existing.name.eq_ignore_ascii_case(&lyr.name))
            {
                layers.push(lyr.clone());
            }
        }
        let rot_rad = inst.rotation_deg.to_radians();
        for ent in &part.scene.entities {
            entities.push(transform_dxf_entity_ex(
                ent,
                inst.reflected,
                rot_rad,
                inst.tx,
                inst.ty,
            ));
        }
    }

    DxfScene {
        width_x: sl,
        height_y: sw,
        layers,
        entities,
    }
}

/// Generuje gotowy plik ASCII DXF (`AC1009`) dla ułożonego arkusza.
pub fn export_nested_sheet_dxf(
    sheet: &NestedSheet,
    parts_map: &HashMap<u64, NestInputPart>,
) -> String {
    let scene = build_nested_sheet_dxf_scene(sheet, parts_map);
    serialize_dxf_scene(&scene)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dxf_reader::parse_dxf_part_str;
    use crate::model::{EdgeBanding, Operation, PanelProgram, Point2};

    fn make_rect_part(
        id: u64,
        name: &str,
        l: f64,
        w: f64,
        qty: usize,
        grain: GrainDirection,
    ) -> NestInputPart {
        let prog = PanelProgram {
            id: format!("P{id}"),
            name: name.to_string(),
            length: l,
            width: w,
            thickness: 18.0,
            material: Some("TEST_18".to_string()),
            grain,
            outline: vec![
                Point2::new(l, w),
                Point2::new(0.0, w),
                Point2::new(0.0, 0.0),
                Point2::new(l, 0.0),
            ],
            operations: vec![Operation::VerticalDrill {
                face: 5,
                x: 50.0,
                y: 50.0,
                diameter: 8.0,
                depth: 14.0,
                is_through: false,
            }],
            edges: EdgeBanding::default(),
            warnings: vec![],
            flipped_top_bottom: false,
        };
        let loaded = LoadedStepPanel {
            source_path: None,
            file_stem: name.to_string(),
            solid: None,
            program: prog.clone(),
            dxf_program: prog,
            auto_z_rot_steps: 0,
            edge_manual: [false; 4],
            user_transforms: vec![],
            manual_skip: false,
        };
        NestInputPart::from_step_panel(id, &loaded, &DxfExportOptions::default(), qty, None)
    }

    #[test]
    fn nests_parts_and_exports_valid_dxf() {
        let parts = vec![
            make_rect_part(1, "Bok", 720.0, 560.0, 4, GrainDirection::Length),
            make_rect_part(2, "Wieniec", 564.0, 520.0, 4, GrainDirection::Width),
        ];
        let cfg = NestConfig {
            time_limit_secs: 2,
            ..NestConfig::default()
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let res = run_nesting_with_progress(&parts, &cfg, cancel, |_| {}).expect("nesting succeeds");
        assert_eq!(res.sheets.len(), 1);
        assert_eq!(res.sheets[0].placed.len(), 8);
        assert!(res.unplaced.is_empty());

        for inst in &res.sheets[0].placed {
            let (min_x, min_y, max_x, max_y) = poly_bbox(&inst.transformed_contour);
            assert!(min_x >= 9.9, "min_x={min_x}");
            assert!(min_y >= 9.9, "min_y={min_y}");
            assert!(max_x <= 2790.1, "max_x={max_x}");
            assert!(max_y <= 2060.1, "max_y={max_y}");
        }

        let map: HashMap<u64, NestInputPart> = parts.into_iter().map(|p| (p.part_id, p)).collect();
        let dxf_str = export_nested_sheet_dxf(&res.sheets[0], &map);
        assert!(dxf_str.contains("ARKUSZ"));
        assert!(dxf_str.contains("2800.0"));
        assert!(dxf_str.contains("2070.0"));
        let reparsed =
            parse_dxf_part_str(&dxf_str, "Arkusz_01").expect("exported DXF parses cleanly");
        let kontur_cnt = reparsed
            .scene
            .entities
            .iter()
            .filter(|e| e.layer().eq_ignore_ascii_case("KONTUR"))
            .count();
        assert_eq!(kontur_cnt, 8);
    }

    #[test]
    fn splits_across_multiple_fixed_sheets_cleanly() {
        let parts = vec![
            make_rect_part(1, "Bok_Szafy", 2100.0, 600.0, 6, GrainDirection::Length),
            make_rect_part(2, "Polka", 900.0, 560.0, 8, GrainDirection::Length),
        ];
        let cfg = NestConfig {
            time_limit_secs: 3,
            ..NestConfig::default()
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let res =
            run_nesting_with_progress(&parts, &cfg, cancel, |_| {}).expect("multi-sheet succeeds");
        assert!(res.sheets.len() >= 2);
        let total_placed: usize = res.sheets.iter().map(|s| s.placed.len()).sum();
        assert_eq!(total_placed, 14);
        assert!(res.unplaced.is_empty());
    }

    #[test]
    fn blok_a_pairs_slanted_triangles_and_nests_inside_frame_hole() {
        // 1. Duża rama 1000 x 800 z wyciętym oknem przelotowym 600 x 500 w środku
        let frame_prog = PanelProgram {
            id: "RAMA_1".into(),
            name: "Rama_Stelaz".into(),
            length: 1000.0,
            width: 800.0,
            thickness: 18.0,
            material: Some("OSB_18".into()),
            grain: GrainDirection::None,
            outline: vec![
                Point2::new(1000.0, 800.0),
                Point2::new(0.0, 800.0),
                Point2::new(0.0, 0.0),
                Point2::new(1000.0, 0.0),
            ],
            operations: vec![Operation::MillPocket {
                face: 5,
                depth: 18.0,
                is_through: true,
                circle: None,
                contour: vec![
                    Point2::new(800.0, 650.0),
                    Point2::new(200.0, 650.0),
                    Point2::new(200.0, 150.0),
                    Point2::new(800.0, 150.0),
                ],
                mill_config: Default::default(),
            }],
            edges: EdgeBanding::default(),
            warnings: vec![],
            flipped_top_bottom: false,
        };
        let frame_loaded = LoadedStepPanel {
            source_path: None,
            file_stem: "Rama_Stelaz".into(),
            solid: None,
            program: frame_prog.clone(),
            dxf_program: frame_prog,
            auto_z_rot_steps: 0,
            edge_manual: [false; 4],
            user_transforms: vec![],
            manual_skip: false,
        };
        let frame_part = NestInputPart::from_step_panel(
            10,
            &frame_loaded,
            &DxfExportOptions::default(),
            1,
            Some(GrainDirection::None),
        );
        assert_eq!(frame_part.inner_holes.len(), 1, "should detect 1 through-hole");

        // 2. Dwie mniejsze formatki 260 x 220 mieszczące się obok siebie wewnątrz okna ramy 600 x 500 (z luzem 10 mm)
        let mut small_part = make_rect_part(11, "Wkladka", 260.0, 220.0, 2, GrainDirection::None);
        small_part.material_group = frame_part.material_group.clone();
        small_part.has_asymmetric_ops = false;

        // 3. Skośne trójkąty stelaża 600 x 400 (x4 -> 2 pary prostokątne!)
        let tri_prog = PanelProgram {
            id: "SKOS_1".into(),
            name: "Zebro_Skos".into(),
            length: 600.0,
            width: 400.0,
            thickness: 18.0,
            material: Some("OSB_18".into()),
            grain: GrainDirection::None,
            outline: vec![
                Point2::new(600.0, 400.0),
                Point2::new(0.0, 400.0),
                Point2::new(600.0, 0.0),
            ],
            operations: vec![],
            edges: EdgeBanding::default(),
            warnings: vec![],
            flipped_top_bottom: false,
        };
        let tri_loaded = LoadedStepPanel {
            source_path: None,
            file_stem: "Zebro_Skos".into(),
            solid: None,
            program: tri_prog.clone(),
            dxf_program: tri_prog,
            auto_z_rot_steps: 0,
            edge_manual: [false; 4],
            user_transforms: vec![],
            manual_skip: false,
        };
        let tri_part = NestInputPart::from_step_panel(
            12,
            &tri_loaded,
            &DxfExportOptions::default(),
            4,
            Some(GrainDirection::None),
        );
        assert!(tri_part.has_slanted_edge);

        let parts = vec![frame_part, small_part, tri_part];
        let cfg = NestConfig {
            sheet_length: 1850.0,
            sheet_width: 950.0,
            trim_mm: 10.0,
            kerf_mm: 10.0,
            rotation_mode: NestRotationMode::Step90,
            time_limit_secs: 3,
            group_by_material: true,
            allow_mirror: true,
            mirror_skip_asymmetric: true,
            pair_slanted_parts: true,
            pair_min_gain_pct: 8.0,
            fill_frame_holes: true,
            min_hole_dim_mm: 120.0,
            workers: 2,
            rng_seed: 42,
            ..NestConfig::default()
        };

        let cancel = Arc::new(AtomicBool::new(false));
        let res = run_nesting_with_progress(&parts, &cfg, cancel, |_| {})
            .expect("Blok A nesting succeeds");

        // Bez wypełnienia ramy i sparowania trójkątów elementy nie zmieściłyby się na małej płycie 1700x900!
        assert_eq!(res.sheets.len(), 1);
        assert_eq!(res.sheets[0].placed.len(), 7);
        assert!(res.sheets[0].frame_nested_instances >= 1);
        assert_eq!(res.sheets[0].paired_instances, 4);
    }

    #[test]
    fn mirror_dxf_arc_bulge_transforms_accurately() {
        let arc_ent = DxfEntity::ClosedPolyline {
            layer: "KONTUR".into(),
            color_aci: None,
            linetype: None,
            vertices: vec![
                DxfVertex::with_bulge(0.0, 0.0, 1.0),
                DxfVertex::plain(100.0, 0.0),
                DxfVertex::plain(100.0, 50.0),
                DxfVertex::plain(0.0, 50.0),
            ],
        };
        let orig_pts = match &arc_ent {
            DxfEntity::ClosedPolyline { vertices, .. } => tessellate_dxf_polyline(vertices, 10.0),
            _ => unreachable!(),
        };
        let mirrored_ent = transform_dxf_entity_ex(&arc_ent, true, 0.0, 0.0, 200.0);
        let mir_pts = match &mirrored_ent {
            DxfEntity::ClosedPolyline { vertices, .. } => tessellate_dxf_polyline(vertices, 10.0),
            _ => unreachable!(),
        };
        assert_eq!(orig_pts.len(), mir_pts.len());
        for (p, mp) in orig_pts.iter().zip(mir_pts.iter()) {
            assert!((p[0] - mp[0]).abs() < 1e-4);
            assert!(((-p[1] + 200.0) - mp[1]).abs() < 1e-4);
        }
    }

    #[test]
    fn parses_thin_low_area_ratio_s_shape_dxf_without_rect_fallback() {
        // Cienka litera S na warstwie CIECIE_ZEWN o polu < 25% bounding-boxa (nie może wpaść w fallback prostokąta!)
        let dxf = "0\r\nSECTION\r\n2\r\nENTITIES\r\n\
            0\r\nLWPOLYLINE\r\n8\r\nCIECIE_ZEWN\r\n70\r\n1\r\n\
            10\r\n0.0\r\n20\r\n0.0\r\n\
            10\r\n1000.0\r\n20\r\n0.0\r\n\
            10\r\n1000.0\r\n20\r\n300.0\r\n\
            10\r\n20.0\r\n20\r\n300.0\r\n\
            10\r\n20.0\r\n20\r\n580.0\r\n\
            10\r\n1000.0\r\n20\r\n580.0\r\n\
            10\r\n1000.0\r\n20\r\n600.0\r\n\
            10\r\n0.0\r\n20\r\n600.0\r\n\
            10\r\n0.0\r\n20\r\n280.0\r\n\
            10\r\n980.0\r\n20\r\n280.0\r\n\
            10\r\n980.0\r\n20\r\n20.0\r\n\
            10\r\n0.0\r\n20\r\n20.0\r\n\
            0\r\nENDSEC\r\n0\r\nEOF\r\n";
        let parsed = crate::dxf_reader::parse_dxf_part_str(dxf, "ThinS").expect("parse thin S");
        assert_eq!(parsed.outer_contour.len(), 12);
        let area = polygon_unsigned_area(&parsed.outer_contour);
        assert!(area < 100_000.0, "expected thin S area < 100k, got {area}");
    }

    #[test]
    fn nests_real_sample_dxf_files_from_workspace() {
        let sample_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|p| p.parent())
            .map(|root| root.join("Formatki testowe").join("DXF"));
        let Some(dir) = sample_dir.filter(|d| d.is_dir()) else {
            return;
        };

        let mut parts = Vec::new();
        let mut id = 1u64;
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let p = entry.path();
            if p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("dxf"))
            {
                let part = NestInputPart::from_dxf_path(id, &p, 2, None)
                    .unwrap_or_else(|e| panic!("failed parsing {}: {e}", p.display()));
                parts.push(part);
                id += 1;
            }
        }
        assert!(!parts.is_empty());

        let expected_pcs: usize = parts.iter().map(|p| p.quantity).sum();
        let cfg = NestConfig {
            rotation_mode: NestRotationMode::Step5,
            time_limit_secs: 2,
            group_by_material: false,
            allow_mirror: true,
            ..NestConfig::default()
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let res = run_nesting_with_progress(&parts, &cfg, cancel, |_| {})
            .expect("real DXF nesting succeeds");
        let placed_pcs: usize = res.sheets.iter().map(|s| s.placed.len()).sum();
        assert_eq!(placed_pcs, expected_pcs);
        assert!(res.unplaced.is_empty());
    }
}
