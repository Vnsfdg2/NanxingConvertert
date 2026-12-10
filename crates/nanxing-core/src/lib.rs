pub mod cix_planner;
pub mod cix_writer;
pub mod clamps;
pub mod code_pattern;
pub mod config;
pub mod csv_edges;
pub mod detector;
pub mod dxf_reader;
pub mod dxf_writer;
pub mod edge_code;
pub mod lamello_p14;
pub mod mill_planner;
pub mod model;
pub mod nest_report;
pub mod nesting;
pub mod parts_list_report;
pub mod rect_nesting;
pub mod scx_writer;
pub mod step_parser;
pub mod sticker_labels;
pub mod stock_sheets;
pub mod transforms;

use std::fs;
use std::path::{Path, PathBuf};

use crate::detector::detect_panel_program_raw;
use crate::dxf_writer::{DxfExportOptions, render_dxf};
use crate::model::{ConvertOptions, GrainDirection, PanelProgram};
use crate::scx_writer::render_scx_xml_full;
use crate::step_parser::{NormalizedStepSolid, parse_and_normalize_step};
use crate::transforms::{
    PanelTransform, ScxProgramPass, apply_panel_transform, auto_orient_in_z, build_scx_passes,
    push_simplified_transform,
};

pub const SCX_FOLDER_NAME: &str = "SCX";
pub const DXF_FOLDER_NAME: &str = "DXF";

/// Wyznacza parę katalogów wyjściowych `(<baza>\SCX, <baza>\DXF)` zgodnie z zasadą 3-literowych nazw bez dopisków.
/// Jeśli `base_dir` sam wskazuje już na podfolder `SCX`, `DXF`, `SCX_NANXING` lub `DXF_BSOLID`, pobiera jego rodzica.
pub fn resolve_export_dirs(base_dir: &Path) -> (PathBuf, PathBuf) {
    let is_known_sub = base_dir
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| {
            matches!(
                n.to_ascii_uppercase().as_str(),
                "SCX" | "DXF" | "SCX_NANXING" | "DXF_BSOLID"
            )
        })
        .unwrap_or(false);

    let root = if is_known_sub {
        base_dir.parent().unwrap_or(base_dir)
    } else {
        base_dir
    };
    (root.join(SCX_FOLDER_NAME), root.join(DXF_FOLDER_NAME))
}

/// Wczytany plik STEP gotowy do podglądu i wielokrotnego przeliczania po zmianie ustawień.
/// - `program`: program technologiczny na wiertarkę Nanxing (po auto-orientacji Z pod łapy oraz ręcznych obrotach/odbiciach).
/// - `dxf_program`: natywny układ 2D DXF stały względem formatki (nie zmienia osi ani strony Lewo/Prawo przy obracaniu pod łapy).
#[derive(Debug, Clone)]
pub struct LoadedStepPanel {
    pub source_path: Option<PathBuf>,
    pub file_stem: String,
    pub solid: Option<NormalizedStepSolid>,
    pub program: PanelProgram,
    pub dxf_program: PanelProgram,
    pub auto_z_rot_steps: usize,
    pub edge_manual: [bool; 4],
    pub user_transforms: Vec<PanelTransform>,
    pub manual_skip: bool,
}

impl LoadedStepPanel {
    /// Ponownie uruchamia silnik detekcji na zapisanej bryle B-Rep z nowymi opcjami,
    /// zachowując ręczne pominięcie, obrzeża, kierunek usłojenia oraz wykonane obroty/odbicia.
    pub fn redetect(&mut self, opts: &ConvertOptions) {
        if let Some(ref solid) = self.solid {
            let prev_edges = self.program.edges.clone();
            let prev_mat = self.program.material.clone();
            let prev_dxf_grain = self.dxf_program.grain;

            let mut raw_dxf = detect_panel_program_raw(solid, &self.file_stem, opts);
            if raw_dxf.material.is_none() {
                raw_dxf.material = prev_mat.clone();
            }
            raw_dxf.grain = prev_dxf_grain;

            let mut next = raw_dxf.clone();
            let auto_steps = if opts.auto_flip_top_bottom {
                auto_orient_in_z(&mut next, opts)
            } else {
                0
            };
            for &xf in &self.user_transforms {
                apply_panel_transform(&mut next, None, xf, opts);
            }
            let has_prev_edges = prev_edges.face1_bottom > 0.0
                || prev_edges.face2_top > 0.0
                || prev_edges.face3_left > 0.0
                || prev_edges.face4_right > 0.0;
            if has_prev_edges || self.edge_manual.iter().any(|&m| m) {
                next.edges = prev_edges;
            }

            self.dxf_program = raw_dxf;
            self.auto_z_rot_steps = auto_steps;
            self.program = next;
        }
    }

    /// Zwraca pełną listę transformacji ekranowych łączących stały układ `dxf_program` z aktualnym ułożeniem na ekranie.
    pub fn dxf_display_transforms(&self) -> Vec<PanelTransform> {
        let mut steps = Vec::with_capacity(self.auto_z_rot_steps + self.user_transforms.len());
        for _ in 0..self.auto_z_rot_steps {
            push_simplified_transform(&mut steps, PanelTransform::Rotate90Plus);
        }
        for &xf in &self.user_transforms {
            push_simplified_transform(&mut steps, xf);
        }
        steps
    }

    /// Ustawia kierunek strzałki usłojenia w stałym układzie DXF i synchronizuje `program` maszyny.
    pub fn set_dxf_grain(&mut self, dxf_grain: GrainDirection) {
        self.dxf_program.grain = dxf_grain;
        let rot90_cnt = self
            .dxf_display_transforms()
            .iter()
            .filter(|xf| matches!(xf, PanelTransform::Rotate90Plus | PanelTransform::Rotate90Minus))
            .count();
        self.program.grain = if rot90_cnt % 2 == 1 {
            match dxf_grain {
                GrainDirection::Length => GrainDirection::Width,
                GrainDirection::Width => GrainDirection::Length,
                GrainDirection::None => GrainDirection::None,
            }
        } else {
            dxf_grain
        };
    }

    /// Aplikuje obrót lub odbicie lustrzane na parametrach maszyny `PanelProgram` (DXF zostaje stały względem formatki).
    pub fn apply_transform(&mut self, xf: PanelTransform, opts: &ConvertOptions) {
        apply_panel_transform(&mut self.program, Some(&mut self.edge_manual), xf, opts);
        push_simplified_transform(&mut self.user_transforms, xf);
    }

    /// Cofa wszystkie ręczne obroty/odbicia do domyślnej orientacji wyznaczonej przez silnik (wraz z obrzeżami).
    pub fn reset_transforms(&mut self, opts: &ConvertOptions) {
        if self.user_transforms.is_empty() {
            return;
        }
        let inv_steps: Vec<PanelTransform> = self
            .user_transforms
            .iter()
            .rev()
            .map(|xf| xf.inverse())
            .collect();
        for inv in inv_steps {
            apply_panel_transform(&mut self.program, Some(&mut self.edge_manual), inv, opts);
        }
        self.user_transforms.clear();
    }
}

/// Wczytuje i analizuje pojedynczy plik `.step` / `.stp` bez zapisywania na dysk.
pub fn load_step_panel(
    input_path: &Path,
    opts: &ConvertOptions,
) -> Result<LoadedStepPanel, String> {
    let content = fs::read_to_string(input_path)
        .map_err(|e| format!("Błąd odczytu '{}': {}", input_path.display(), e))?;
    let stem = input_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("panel")
        .to_string();

    let solid = parse_and_normalize_step(&content)?;
    let dxf_program = detect_panel_program_raw(&solid, &stem, opts);
    let mut program = dxf_program.clone();
    let auto_z_rot_steps = if opts.auto_flip_top_bottom {
        auto_orient_in_z(&mut program, opts)
    } else {
        0
    };

    Ok(LoadedStepPanel {
        source_path: Some(input_path.to_path_buf()),
        file_stem: stem,
        solid: Some(solid),
        program,
        dxf_program,
        auto_z_rot_steps,
        edge_manual: [false; 4],
        user_transforms: Vec::new(),
        manual_skip: false,
    })
}

/// Zapisuje wygenerowany program `PanelProgram` do pliku (lub 2 plików: `<stem>.scx` + `<stem>_STR2.scx`
/// przy dwustronnym Lamello P14) w katalogu `output_dir`.
pub fn save_program_scx_passes(
    program: &PanelProgram,
    file_stem: &str,
    output_dir: &Path,
    opts: &ConvertOptions,
) -> Result<Vec<PathBuf>, String> {
    if opts.skip_empty_panels && program.operations.is_empty() {
        return Ok(Vec::new());
    }
    fs::create_dir_all(output_dir)
        .map_err(|e| format!("Błąd tworzenia folderu '{}': {}", output_dir.display(), e))?;

    let passes: Vec<ScxProgramPass> = build_scx_passes(program, opts);
    let mut written = Vec::with_capacity(passes.len());
    for pass in &passes {
        if opts.skip_empty_panels && pass.scx_program.operations.is_empty() {
            continue;
        }
        let out_path = output_dir.join(format!("{}{}.scx", file_stem, pass.file_suffix));
        let xml = render_scx_xml_full(
            &pass.scx_program,
            opts.saw_blade_thickness,
            opts.max_saw_groove_width,
            opts.top_router_dia,
            opts.bottom_spindle_dia,
        );
        fs::write(&out_path, xml.as_bytes())
            .map_err(|e| format!("Błąd zapisu '{}': {}", out_path.display(), e))?;
        written.push(out_path);
    }
    Ok(written)
}

/// Zapisuje wygenerowany program `PanelProgram` do pliku `.scx` (oraz automatycznie `_STR2.scx`, jeśli dwustronne Lamello).
/// Zwraca ścieżkę głównego pliku `.scx` lub `Ok(None)`, jeśli formatka jest pusta i `skip_empty_panels == true`.
pub fn save_program_scx(
    program: &PanelProgram,
    file_stem: &str,
    output_dir: &Path,
    skip_empty_panels: bool,
) -> Result<Option<PathBuf>, String> {
    let mut opts = ConvertOptions::default();
    opts.skip_empty_panels = skip_empty_panels;
    let paths = save_program_scx_passes(program, file_stem, output_dir, &opts)?;
    Ok(paths.into_iter().next())
}

/// Zapisuje płaski rysunek 2D DXF (pod bSolid / naklejki orientacyjne) w `output_dir`.
pub fn save_program_dxf(
    program: &PanelProgram,
    file_stem: &str,
    output_dir: &Path,
    opts: &DxfExportOptions,
) -> Result<PathBuf, String> {
    fs::create_dir_all(output_dir)
        .map_err(|e| format!("Błąd tworzenia folderu '{}': {}", output_dir.display(), e))?;
    let out_path = output_dir.join(format!("{}.dxf", file_stem));
    let dxf = render_dxf(program, opts);
    fs::write(&out_path, dxf.as_bytes())
        .map_err(|e| format!("Błąd zapisu '{}': {}", out_path.display(), e))?;
    Ok(out_path)
}

/// Jednoetapowa konwersja pliku `.step` → `.scx` (używana także przez CLI).
pub fn convert_step_file(
    input_path: &Path,
    output_dir: &Path,
    opts: &ConvertOptions,
) -> Result<Option<(PanelProgram, PathBuf)>, String> {
    let loaded = load_step_panel(input_path, opts)?;
    let paths = save_program_scx_passes(&loaded.program, &loaded.file_stem, output_dir, opts)?;
    match paths.into_iter().next() {
        Some(path) => Ok(Some((loaded.program, path))),
        None => Ok(None),
    }
}

pub fn format_num(v: f64) -> String {
    let clean = if v.abs() < 1e-6 { 0.0 } else { v };
    let s = format!("{:.4}", clean);
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-0" {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use crate::config::AppConfig;

    #[test]
    fn test_default_lamello_config_values() {
        let cfg = AppConfig::default();
        assert_eq!(cfg.lamello_surface_width, 9.8);
        assert_eq!(cfg.lamello_surface_depth, 14.0);
        assert_eq!(cfg.lamello_edge_width, 10.15);
        assert_eq!(cfg.lamello_edge_depth, 14.0);
        assert_eq!(cfg.max_side_drill_depth, 50.0);
        assert_eq!(cfg.min_panel_width, 45.0);
        assert_eq!(cfg.anti_pinch_warning_width, 100.0);
    }

    #[test]
    fn test_ini_roundtrip() {
        let mut cfg = AppConfig::default();
        cfg.default_open_dir = r"C:\Projekty\Test\STEP".into();
        cfg.default_save_dir = r"C:\Projekty\Test".into();
        cfg.lamello_surface_depth = 14.1;
        cfg.dxf_depth_layers = false;
        cfg.dxf_layer_rozkroj = "CUT".into();
        cfg.dxf_layer_cabineo = "CAB_LAYER".into();
        cfg.rabbet_x_use_saw = false;
        cfg.max_saw_groove_width = 10.0;
        let ini = cfg.to_ini();
        let parsed = AppConfig::from_ini(&ini);
        assert_eq!(parsed.default_open_dir, r"C:\Projekty\Test\STEP");
        assert_eq!(parsed.default_save_dir, r"C:\Projekty\Test");
        assert_eq!(parsed.lamello_surface_depth, 14.1);
        assert!(!parsed.dxf_depth_layers);
        assert_eq!(parsed.dxf_layer_rozkroj, "CUT");
        assert_eq!(parsed.dxf_layer_cabineo, "CAB_LAYER");
        assert!(!parsed.rabbet_x_use_saw);
        assert_eq!(parsed.max_saw_groove_width, 10.0);
    }

    #[test]
    fn test_resolve_export_dirs_always_three_letters() {
        use std::path::Path;
        let (scx1, dxf1) = super::resolve_export_dirs(Path::new(r"D:\Job1\STEP"));
        assert_eq!(scx1, Path::new(r"D:\Job1\STEP\SCX"));
        assert_eq!(dxf1, Path::new(r"D:\Job1\STEP\DXF"));

        // Gdy użytkownik wskazał podfolder SCX lub stary SCX_NANXING / DXF_BSOLID — wraca do rodzica:
        let (scx2, dxf2) = super::resolve_export_dirs(Path::new(r"D:\Job1\SCX_NANXING"));
        assert_eq!(scx2, Path::new(r"D:\Job1\SCX"));
        assert_eq!(dxf2, Path::new(r"D:\Job1\DXF"));

        let (scx3, dxf3) = super::resolve_export_dirs(Path::new(r"D:\Job1\DXF"));
        assert_eq!(scx3, Path::new(r"D:\Job1\SCX"));
        assert_eq!(dxf3, Path::new(r"D:\Job1\DXF"));
    }

    #[test]
    fn test_dual_surface_lamello_splits_into_two_scx_passes() {
        use crate::model::{ConvertOptions, EdgeBanding, GrainDirection, Operation, PanelProgram, Point2};
        use crate::transforms::build_scx_passes;

        let panel = PanelProgram {
            id: "S6_25".into(),
            name: "S6_25_DOLNY".into(),
            length: 1582.0,
            width: 290.0,
            thickness: 19.0,
            material: None,
            grain: GrainDirection::Length,
            outline: vec![
                Point2::new(1582.0, 0.0),
                Point2::new(0.0, 0.0),
                Point2::new(0.0, 290.0),
                Point2::new(1582.0, 290.0),
            ],
            operations: vec![
                Operation::LamelloP14 {
                    face: 4,
                    direction: 'Y',
                    x: 0.0,
                    y: 70.0,
                    z: 9.5,
                    length: 66.0,
                    width: 10.15,
                    max_depth: 14.0,
                },
                Operation::LamelloP14 {
                    face: 5,
                    direction: 'Y',
                    x: 524.1667,
                    y: 70.0,
                    z: 19.0,
                    length: 66.0,
                    width: 9.8,
                    max_depth: 14.0,
                },
                Operation::LamelloP14 {
                    face: 6,
                    direction: 'Y',
                    x: 71.5,
                    y: 226.0,
                    z: 0.0,
                    length: 66.0,
                    width: 9.8,
                    max_depth: 14.0,
                },
            ],
            edges: EdgeBanding::default(),
            warnings: vec![],
            flipped_top_bottom: false,
        };

        let passes = build_scx_passes(&panel, &ConvertOptions::default());
        assert_eq!(passes.len(), 2);

        // Pass 1: ma gniazdo krawędziowe i górne (2 op.), a dolne jest duchem (1 ghost)
        assert_eq!(passes[0].file_suffix, "");
        assert_eq!(passes[0].scx_program.operations.len(), 2);
        assert_eq!(passes[0].ghost_operations.len(), 1);
        assert!(
            !passes[0]
                .scx_program
                .operations
                .iter()
                .any(|o| matches!(o, Operation::LamelloP14 { face: 6, .. }))
        );

        // Pass 2 (_STR2): obrót 180° wokół dłuższego boku (1582 mm -> X bez zmian = 71.5, Y = 290 - 226 = 64.0, Face = 5, Z = 19)
        assert_eq!(passes[1].file_suffix, "_STR2");
        assert_eq!(passes[1].scx_program.id, "S6_25_2");
        assert_eq!(passes[1].scx_program.name, "S6_25_DOLNY_STR2");
        assert_eq!(passes[1].scx_program.operations.len(), 1);
        assert_eq!(passes[1].ghost_operations.len(), 2);
        if let Operation::LamelloP14 { face, x, y, z, .. } = passes[1].scx_program.operations[0] {
            assert_eq!(face, 5);
            assert!((x - 71.5).abs() < 1e-4);
            assert!((y - 64.0).abs() < 1e-4);
            assert!((z - 19.0).abs() < 1e-4);
        } else {
            panic!("Oczekiwano LamelloP14 w Pass 2");
        }

        // Sprawdzenie zapisu kropek dziesiętnych w Width="9.8" oraz Width="10.15" dla CAM wiertarki Nanxing:
        let xml1 = crate::scx_writer::render_scx_xml(&passes[0].scx_program);
        assert!(xml1.contains("Width=\"10.15\""));
        assert!(xml1.contains("Width=\"9.8\""));
        let xml2 = crate::scx_writer::render_scx_xml(&passes[1].scx_program);
        assert!(xml2.contains("Width=\"9.8\""));
    }

    #[test]
    fn test_short_id_extraction_any_order() {
        use crate::detector::extract_short_id;
        assert_eq!(extract_short_id("S01_03_18x364x400", None), "S01_03");
        assert_eq!(extract_short_id("14_Wieniec-polka_S14_P15", None), "S14_15");
        assert_eq!(extract_short_id("14_Wieniec-polka_S14_P16", None), "S14_16");
        assert_eq!(extract_short_id("02_Wieniec-polka_S12_P01", None), "S12_01");
        assert_eq!(extract_short_id("P08_S13_POZIOMA_DEKOR18", None), "S13_08");
        assert_eq!(
            extract_short_id("52_Listwa-pasa-skosnego-Minifix_Swspolne_P65", None),
            "SW_65"
        );
        assert_eq!(
            extract_short_id("custom_name", Some("P17_S14_SKOS_DEKOR18")),
            "S14_17"
        );
        assert_eq!(
            extract_short_id("formatka frez p14", None),
            "formatka frez p14"
        );
    }

    #[test]
    fn test_edge_lamello_tenso_vs_clamex_hole() {
        use crate::detector::detect_panel_program;
        use crate::model::{ConvertOptions, Operation, Point2, Vec3};
        use crate::step_parser::{NormalizedStepSolid, StepCircleEdge, StepCylinderFace};

        // 1. Tenso P-14: samo gniazdo krawędziowe R=50.2 na Y=0 (Face 2), bez otworu pionowego -> brak wiercenia
        let lam_cyl = StepCylinderFace {
            face_id: 1,
            origin: Vec3::new(150.0, -36.2, 4.0),
            axis: Vec3::new(0.0, 0.0, 1.0),
            radius: 50.2,
            vertices: vec![
                Vec3::new(115.0, 0.0, 4.0),
                Vec3::new(185.0, 0.0, 14.0),
                Vec3::new(150.0, 14.0, 9.0),
            ],
            circle_edges: vec![],
            has_edge_banding: false,
        };
        let solid_tenso = NormalizedStepSolid {
            product_name: None,
            length: 400.0,
            width: 300.0,
            thickness: 18.0,
            outline: vec![
                Point2::new(400.0, 300.0),
                Point2::new(0.0, 300.0),
                Point2::new(0.0, 0.0),
                Point2::new(400.0, 0.0),
            ],
            cylinders: vec![lam_cyl.clone()],
            planes: vec![],
        };
        let prog_tenso =
            detect_panel_program(&solid_tenso, "S01_03_tenso", &ConvertOptions::default());
        assert_eq!(prog_tenso.operations.len(), 1);
        // Auto-orientacja w osi Z obraca formatkę o 180°, aby gniazdo boczne było naprzeciw łap (Face 1 zamiast Face 2)!
        assert!(matches!(
            prog_tenso.operations[0],
            Operation::LamelloP14 { face: 1, .. }
        ));

        // 2. Clamex P-14: to samo gniazdo + płytki otwór Ø6 z góry w obrębie gniazda -> dodane wiercenie Face 5 do osi gniazda (9 mm)
        let clamex_hole = StepCylinderFace {
            face_id: 2,
            origin: Vec3::new(150.0, 7.5, 18.0),
            axis: Vec3::new(0.0, 0.0, 1.0),
            radius: 3.0,
            vertices: vec![Vec3::new(147.0, 7.5, 14.0), Vec3::new(153.0, 7.5, 18.0)],
            circle_edges: vec![StepCircleEdge {
                center: Vec3::new(150.0, 7.5, 18.0),
                axis: Vec3::new(0.0, 0.0, 1.0),
                radius: 3.0,
                v_start: Vec3::new(153.0, 7.5, 18.0),
                v_end: Vec3::new(153.0, 7.5, 18.0),
                is_full_circle: true,
                sweep_deg: 360.0,
            }],
            has_edge_banding: false,
        };
        let solid_clamex = NormalizedStepSolid {
            cylinders: vec![lam_cyl, clamex_hole],
            ..solid_tenso
        };
        let prog_clamex =
            detect_panel_program(&solid_clamex, "S01_04_clamex", &ConvertOptions::default());
        assert_eq!(prog_clamex.operations.len(), 2);
        let vdrill = prog_clamex
            .operations
            .iter()
            .find(|o| matches!(o, Operation::VerticalDrill { .. }))
            .expect("Clamex powinien zawierać wiercenie od góry");
        if let Operation::VerticalDrill {
            face,
            diameter,
            depth,
            ..
        } = *vdrill
        {
            assert_eq!(face, 5);
            assert!((diameter - 6.0).abs() < 1e-4);
            assert!((depth - 9.0).abs() < 1e-4);
        }
    }

    #[test]
    fn test_transforms_and_smart_auto_orient() {
        use crate::model::{ConvertOptions, EdgeBanding, GrainDirection, Operation, PanelProgram, Point2};
        use crate::transforms::{PanelTransform, apply_panel_transform, auto_orient_in_z};

        let opts = ConvertOptions::default();

        // 1. Przewrót do góry nogami: otwór przy łapach (Y = 20, Face 5) przechodzi na przeciwny bok (Y = 280) i jest wiercony od dołu (Face 6)
        let mut p = PanelProgram {
            id: "T1".into(),
            name: "T1".into(),
            length: 500.0,
            width: 300.0,
            thickness: 18.0,
            material: None,
            grain: GrainDirection::Length,
            outline: vec![
                Point2::new(500.0, 300.0),
                Point2::new(0.0, 300.0),
                Point2::new(0.0, 0.0),
                Point2::new(500.0, 0.0),
            ],
            operations: vec![Operation::VerticalDrill {
                face: 5,
                x: 100.0,
                y: 20.0,
                diameter: 8.0,
                depth: 12.0,
                is_through: false,
            }],
            edges: EdgeBanding {
                face1_bottom: 0.0,
                face2_top: 2.0,
                face3_left: 0.8,
                face4_right: 0.0,
            },
            warnings: vec![],
            flipped_top_bottom: false,
        };

        apply_panel_transform(&mut p, None, PanelTransform::FlipUpsideDown, &opts);
        if let Operation::VerticalDrill { face, x, y, .. } = p.operations[0] {
            assert_eq!(face, 6);
            assert!((x - 100.0).abs() < 1e-4);
            assert!((y - 280.0).abs() < 1e-4);
        } else {
            panic!("Oczekiwano VerticalDrill");
        }
        assert!((p.edges.face1_bottom - 2.0).abs() < 1e-4);

        // +90° i −90° wracają dokładnie do stanu wyjściowego
        let snap = p.clone();
        apply_panel_transform(&mut p, None, PanelTransform::Rotate90Plus, &opts);
        assert!((p.length - 300.0).abs() < 1e-4 && (p.width - 500.0).abs() < 1e-4);
        apply_panel_transform(&mut p, None, PanelTransform::Rotate90Minus, &opts);
        assert!((p.length - snap.length).abs() < 1e-4 && (p.width - snap.width).abs() < 1e-4);

        // 2. Formatka 500×120 z 3 otworami bocznymi od strony łap (Face 2) -> obraca się o 180°, nigdy bokiem 120 do łap!
        let mut narrow = PanelProgram {
            id: "N1".into(),
            name: "N1".into(),
            length: 500.0,
            width: 120.0,
            thickness: 18.0,
            material: None,
            grain: GrainDirection::None,
            outline: vec![
                Point2::new(500.0, 120.0),
                Point2::new(0.0, 120.0),
                Point2::new(0.0, 0.0),
                Point2::new(500.0, 0.0),
            ],
            operations: vec![Operation::HorizontalDrill {
                face: 2,
                x: 250.0,
                y: 0.0,
                z: 9.0,
                diameter: 8.0,
                depth: 30.0,
            }],
            edges: EdgeBanding::default(),
            warnings: vec![],
            flipped_top_bottom: false,
        };
        auto_orient_in_z(&mut narrow, &opts);
        assert!((narrow.length - 500.0).abs() < 1e-4);
        assert!((narrow.width - 120.0).abs() < 1e-4);
        assert!(matches!(narrow.operations[0], Operation::HorizontalDrill { face: 1, .. }));

        // 3. Formatka w kształcie L z wycięciem u góry po lewej (brak oparcia dla lewej łapy na Y=0):
        //    auto_orient_in_z obraca ją tak, aby pełny prosty bok 600 mm był u góry przy łapach (Y=0) i miał kąt prosty w (0,0)!
        let mut l_panel = PanelProgram {
            id: "L1".into(),
            name: "L1".into(),
            length: 600.0,
            width: 600.0,
            thickness: 18.0,
            material: None,
            grain: GrainDirection::None,
            outline: vec![
                Point2::new(0.0, 0.0),
                Point2::new(300.0, 0.0),
                Point2::new(300.0, 250.0),
                Point2::new(600.0, 250.0),
                Point2::new(600.0, 600.0),
                Point2::new(0.0, 600.0),
            ],
            operations: vec![],
            edges: EdgeBanding::default(),
            warnings: vec![],
            flipped_top_bottom: false,
        };
        auto_orient_in_z(&mut l_panel, &opts);
        // Po obrocie pełna krawędź 600 mm leży na Y=0 (od X=0 do X=600) i prawa krawędź 600 mm leży na X=0!
        let has_origin = l_panel
            .outline
            .iter()
            .any(|pt| pt.x.abs() < 0.5 && pt.y.abs() < 0.5);
        let has_top_left = l_panel
            .outline
            .iter()
            .any(|pt| (pt.x - 600.0).abs() < 0.5 && pt.y.abs() < 0.5);
        assert!(has_origin && has_top_left);
    }

    #[test]
    fn test_saw_groove_and_rabbet_width_rules() {
        use crate::model::{
            ConvertOptions, EdgeBanding, GrainDirection, Operation, PanelProgram, Point2,
            groove_saw_passes, groove_uses_saw_blade,
        };
        use crate::scx_writer::render_scx_xml_with_saw_limits;
        use crate::transforms::recompute_panel_warnings;

        // 1. 3 mm (< 4 mm tarczy) -> tarcza nie wykona, przełącza na frez ATC + ostrzeżenie
        assert!(!groove_uses_saw_blade(5, 10.0, 10.0, 3.0, false, true, 4.0, 12.0));
        // 2. 4 mm -> 1 przejście tarczy
        assert!(groove_uses_saw_blade(5, 10.0, 10.0, 4.0, false, true, 4.0, 12.0));
        assert_eq!(groove_saw_passes(4.0, 4.0), 1);
        // 3. 6 mm / 12 mm -> 2 / 3 przejścia tarczy
        assert_eq!(groove_saw_passes(6.0, 4.0), 2);
        assert_eq!(groove_saw_passes(12.0, 4.0), 3);
        assert!(groove_uses_saw_blade(5, 10.0, 10.0, 12.0, true, true, 4.0, 12.0));
        // 4. > 12 mm (np. 14 mm) -> wyłącznie frezowanie ATC
        assert!(!groove_uses_saw_blade(5, 10.0, 10.0, 14.0, true, true, 4.0, 12.0));
        assert!(!groove_uses_saw_blade(5, 10.0, 10.0, 14.0, false, true, 4.0, 12.0));
        // 5. Wręg w osi X (6 mm) z wyłączonym prefer_saw -> frez ATC Type="3"
        assert!(!groove_uses_saw_blade(5, 3.0, 3.0, 6.0, true, false, 4.0, 12.0));

        let mut p = PanelProgram {
            id: "WR1".into(),
            name: "WR1".into(),
            length: 600.0,
            width: 400.0,
            thickness: 18.0,
            material: None,
            grain: GrainDirection::None,
            outline: vec![
                Point2::new(600.0, 400.0),
                Point2::new(0.0, 400.0),
                Point2::new(0.0, 0.0),
                Point2::new(600.0, 0.0),
            ],
            operations: vec![
                Operation::Groove {
                    face: 5,
                    x: 0.0,
                    y: 3.0,
                    z: 18.0,
                    end_x: 600.0,
                    end_y: 3.0,
                    end_z: 18.0,
                    depth: 10.0,
                    width: 6.0,
                    tool_offset: "中".into(),
                    is_rabbet: true,
                    prefer_saw: false,
                    mill_config: Default::default(),
                },
                Operation::Groove {
                    face: 5,
                    x: 0.0,
                    y: 50.0,
                    z: 18.0,
                    end_x: 600.0,
                    end_y: 50.0,
                    end_z: 18.0,
                    depth: 8.0,
                    width: 3.0,
                    tool_offset: "中".into(),
                    is_rabbet: false,
                    prefer_saw: true,
                    mill_config: Default::default(),
                },
            ],
            edges: EdgeBanding::default(),
            warnings: vec![],
            flipped_top_bottom: false,
        };
        recompute_panel_warnings(&mut p, &ConvertOptions::default());
        assert!(p.warnings.iter().any(|w| w.contains("węższa niż tarcza")));
        let xml = render_scx_xml_with_saw_limits(&p, 4.0, 12.0);
        assert!(!xml.contains("Type=\"4\""));
        assert_eq!(xml.matches("Type=\"3\"").count(), 2);
    }

    #[test]
    fn test_five_solidcraft_ap242_sample_panels() {
        use crate::dxf_writer::{DxfExportOptions, render_dxf};
        use crate::model::{ConvertOptions, Operation};
        use crate::scx_writer::render_scx_xml;
        use std::path::PathBuf;

        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|p| p.parent())
            .unwrap()
            .join("Formatki testowe");
        if !dir.is_dir() {
            return;
        }

        let opts = ConvertOptions::default();
        let dxf_opts = DxfExportOptions::default();

        // 1. OTWOR W BRZEGU 75mm.step -> 3 otwory boczne (75 mm obcięte do 50 mm) + podcięcie narożne R20 (ContourCut F6+F5)
        let p_edge = super::load_step_panel(&dir.join("OTWOR W BRZEGU 75mm.step"), &opts).unwrap();
        assert_eq!(p_edge.program.operations.len(), 4);
        assert!(p_edge.program.operations.iter().any(|o| matches!(
            o,
            Operation::HorizontalDrill { depth, diameter, .. }
                if (*diameter - 5.0).abs() < 0.1 && (*depth - 50.0).abs() < 0.01
        )));
        assert!(p_edge.program.operations.iter().any(|o| matches!(
            o,
            Operation::ContourCut { .. }
        )));
        let scx_edge = render_scx_xml(&p_edge.program);
        assert!(scx_edge.contains("Face=\"6\"") && scx_edge.contains("Face=\"5\""));
        assert!(scx_edge.contains("Pocket=\"0\" Closed=\"0\""));
        let dxf_edge = render_dxf(&p_edge.program, &dxf_opts);
        assert!(dxf_edge.contains("42\r\n-0.4142\r\n"));
        assert!(dxf_edge.contains("\r\nWIERCENIE_BOK\r\n"));

        // 2. OTWORY_PRZELOTOWE.step -> duży okrąg Ø60 + okienko przelotowe 15×200 + podcięcie narożne R20 (ContourCut)
        let p_thru = super::load_step_panel(&dir.join("OTWORY_PRZELOTOWE.step"), &opts).unwrap();
        assert_eq!(p_thru.program.operations.len(), 3);
        let scx_thru = render_scx_xml(&p_thru.program);
        assert!(scx_thru.matches("Type=\"3\"").count() >= 4); // Ø60 Pocket + 15×200 Pocket + podcięcie R20 (trociny + F6 + F5)
        assert!(scx_thru.contains("Depth=\"18.1\""));
        assert!(scx_thru.contains("Angle=\"-90\""));
        let dxf_thru = render_dxf(&p_thru.program, &dxf_opts);
        assert!(dxf_thru.contains("0\r\nCIRCLE\r\n8\r\nFREZOWANIE\r\n"));

        // 3. Wreg_Nut.step -> Nuta 4×8 (1 przejście Type="4") + Wręg 6×10 (2 przejścia Type="4" tarczą 4 mm) + podcięcie narożne R20 (ContourCut)
        let p_wn = super::load_step_panel(&dir.join("Wreg_Nut.step"), &opts).unwrap();
        assert_eq!(p_wn.program.operations.len(), 3);
        let scx_wn = render_scx_xml(&p_wn.program);
        assert_eq!(scx_wn.matches("Type=\"4\"").count(), 3);
        let dxf_wn = render_dxf(&p_wn.dxf_program, &dxf_opts);
        assert!(dxf_wn.contains("\r\nNutowanie GF8\r\n"));
        assert!(dxf_wn.contains("\r\nFrezowanie GF10\r\n"));

        // 4. GNIAZDA_ GORA DOL.step -> 3 fasolki R10 u góry (Face 5) + 1 prostokąt od spodu (Face 6 -> DASHED w DXF) + podcięcie R20
        let p_pock = super::load_step_panel(&dir.join("GNIAZDA_ GORA DOL.step"), &opts).unwrap();
        assert_eq!(p_pock.program.operations.len(), 5);
        let dxf_pock = render_dxf(&p_pock.program, &dxf_opts);
        assert!(dxf_pock.contains("0\r\nPOLYLINE\r\n8\r\nFrezowanie GF5\r\n6\r\nDASHED\r\n"));
        assert!(dxf_pock.contains("\r\nFrezowanie GF10\r\n"));

        // 5. LAMELO_CABINEO.step -> 5 wierceń pionowych + 2 złączki Lamello Cabineo + podcięcie narożne R20
        let p_cab = super::load_step_panel(&dir.join("LAMELO_CABINEO.step"), &opts).unwrap();
        assert_eq!(p_cab.program.operations.len(), 8);
        let cab_cnt = p_cab
            .program
            .operations
            .iter()
            .filter(|o| matches!(o, Operation::LamelloCabineo { .. }))
            .count();
        assert_eq!(cab_cnt, 2);
        let scx_cab = render_scx_xml(&p_cab.program);
        // 5 zwykłych wierceń + 2×3 = 6 wierceń Ø15 pod Cabineo = 11 operacji Type="2" oraz kołnierz Type="3" Depth="1" + podcięcie R20
        assert_eq!(scx_cab.matches("Type=\"2\"").count(), 11);
        assert_eq!(scx_cab.matches("Diameter=\"15\" Depth=\"10\"").count(), 6);
        assert!(scx_cab.matches("Type=\"3\"").count() >= 3);
        assert!(scx_cab.contains("Depth=\"1\""));
        let dxf_cab = render_dxf(&p_cab.dxf_program, &dxf_opts);
        assert!(dxf_cab.contains("\r\nCABINEO GF10\r\n"));
        assert!(dxf_cab.contains("\r\nCABINEO GF1\r\n"));
        assert!(dxf_cab.contains("\r\nSTRZALKA\r\n"));

        // 6. TopSolid pełna geometria 3D gniazd T-slot Lamello P14 w krawędziach -> ZERO fałszywych kieszeni MillPocket!
        let p_ts_dwu =
            super::load_step_panel(&dir.join("LAMELO_TENSO_FREZ_DWUSTRONIE.STEP"), &opts).unwrap();
        assert_eq!(
            p_ts_dwu
                .program
                .operations
                .iter()
                .filter(|o| matches!(o, Operation::MillPocket { .. }))
                .count(),
            0
        );
        assert_eq!(p_ts_dwu.program.operations.len(), 13); // 12× Lamello P14 + 1× Wręg/Nuta

        let p_ts_tar =
            super::load_step_panel(&dir.join("LAMELO_TENSO_TARCZA.STEP"), &opts).unwrap();
        assert_eq!(
            p_ts_tar
                .program
                .operations
                .iter()
                .filter(|o| matches!(o, Operation::MillPocket { .. }))
                .count(),
            0
        );
        assert_eq!(p_ts_tar.program.operations.len(), 5); // 4× Lamello P14 w krawędziach + 1× Wręg/Nuta
    }

    #[test]
    fn test_dxf_stays_fixed_relative_to_panel_under_rotations_and_mirrors() {
        use crate::dxf_writer::{DxfExportOptions, render_dxf};
        use crate::model::{ConvertOptions, EdgeBanding, GrainDirection, Operation, PanelProgram, Point2};
        use crate::transforms::{PanelTransform, ensure_saw_grooves_on_top};

        let opts = ConvertOptions::default();
        let dxf_opts = DxfExportOptions::default();

        let base_prog = PanelProgram {
            id: "FRONT_L".into(),
            name: "FRONT_LEWY".into(),
            length: 716.0,
            width: 396.0,
            thickness: 18.0,
            material: None,
            grain: GrainDirection::Length,
            outline: vec![
                Point2::new(716.0, 396.0),
                Point2::new(0.0, 396.0),
                Point2::new(0.0, 0.0),
                Point2::new(716.0, 0.0),
            ],
            operations: vec![
                // Puszki zawiasów przy krawędzi Y = 22 (od strony łap w układzie początkowym)
                Operation::VerticalDrill {
                    face: 5,
                    x: 100.0,
                    y: 22.0,
                    diameter: 35.0,
                    depth: 13.0,
                    is_through: false,
                },
                Operation::VerticalDrill {
                    face: 5,
                    x: 616.0,
                    y: 22.0,
                    diameter: 35.0,
                    depth: 13.0,
                    is_through: false,
                },
            ],
            edges: EdgeBanding::default(),
            warnings: vec![],
            flipped_top_bottom: false,
        };

        let mut loaded = super::LoadedStepPanel {
            source_path: None,
            file_stem: "FRONT_LEWY".into(),
            solid: None,
            program: base_prog.clone(),
            dxf_program: base_prog,
            auto_z_rot_steps: 0,
            edge_manual: [false; 4],
            user_transforms: Vec::new(),
            manual_skip: false,
        };

        let dxf_before = render_dxf(&loaded.dxf_program, &dxf_opts);

        // Operator obraca formatkę o 180° (+90° dwa razy), aby puszki były naprzeciw łap w maszynie:
        loaded.apply_transform(PanelTransform::Rotate90Plus, &opts);
        loaded.apply_transform(PanelTransform::Rotate90Plus, &opts);
        if let Operation::VerticalDrill { y, .. } = loaded.program.operations[0] {
            assert!((y - 374.0).abs() < 1e-4);
        }
        // Natomiast DXF pozostaje stały względem formatki (nie zamienia lewej w prawą!):
        let dxf_after_180 = render_dxf(&loaded.dxf_program, &dxf_opts);
        assert_eq!(dxf_before, dxf_after_180);

        // Nawet po obrocie +90° lub odbiciu lustrzanym na maszynie — DXF dalej jest stały względem formatki:
        loaded.apply_transform(PanelTransform::Rotate90Plus, &opts);
        loaded.apply_transform(PanelTransform::MirrorLeftRight, &opts);
        assert_eq!(dxf_before, render_dxf(&loaded.dxf_program, &dxf_opts));

        // Nutowanie wybrane tarczą na spodzie (Face 6) automatycznie obraca formatkę tarczą do góry (Face 5):
        let mut groove_panel = loaded.dxf_program.clone();
        groove_panel.operations.push(Operation::Groove {
            face: 6,
            x: 716.0,
            y: 50.0,
            z: 0.0,
            end_x: 0.0,
            end_y: 50.0,
            end_z: 0.0,
            depth: 8.0,
            width: 4.0,
            tool_offset: "中".into(),
            is_rabbet: false,
            prefer_saw: true,
            mill_config: Default::default(),
        });
        assert!(ensure_saw_grooves_on_top(&mut groove_panel, None, &opts));
        assert!(groove_panel.operations.iter().any(|o| matches!(
            o,
            Operation::Groove { face: 5, prefer_saw: true, .. }
        )));
    }

    #[test]
    fn test_mill_planner_rabbet_pocket_and_dual_spindle_undercut() {
        use crate::mill_planner::{detect_contour_undercuts, plan_operation_passes};
        use crate::model::{
            EdgeBanding, GrainDirection, MillPathConfig, Operation, PanelProgram, Point2,
        };
        use crate::scx_writer::render_scx_xml_full;

        // Kontur z wycięciem narożnym L (60×60 mm w lewym dolnym narożniku X=600, Y=400), CW na ekranie:
        let outline = vec![
            Point2::new(0.0, 0.0),
            Point2::new(0.0, 400.0),
            Point2::new(540.0, 400.0),
            Point2::new(540.0, 340.0),
            Point2::new(600.0, 340.0),
            Point2::new(600.0, 0.0),
        ];
        let undercuts = detect_contour_undercuts(&outline, 600.0, 400.0, 8.0);
        assert_eq!(undercuts.len(), 1);

        let rabbet_op = Operation::Groove {
            face: 5,
            x: 0.0,
            y: 3.0,
            z: 18.0,
            end_x: 600.0,
            end_y: 3.0,
            end_z: 18.0,
            depth: 10.0,
            width: 6.0,
            tool_offset: "中".into(),
            is_rabbet: true,
            prefer_saw: false,
            mill_config: MillPathConfig::with_lead(8.0),
        };

        let pocket_op = Operation::MillPocket {
            face: 5,
            depth: 8.0,
            is_through: false,
            circle: None,
            contour: vec![
                Point2::new(200.0, 150.0),
                Point2::new(300.0, 150.0),
                Point2::new(300.0, 200.0),
                Point2::new(200.0, 200.0),
            ],
            mill_config: MillPathConfig::with_lead(8.0),
        };

        let panel = PanelProgram {
            id: "MP_1".into(),
            name: "MILL_PLAN_TEST".into(),
            length: 600.0,
            width: 400.0,
            thickness: 18.0,
            material: None,
            grain: GrainDirection::Length,
            outline,
            operations: vec![rabbet_op.clone(), pocket_op.clone(), undercuts[0].clone()],
            edges: EdgeBanding {
                face1_bottom: 2.0,
                face2_top: 2.0,
                face3_left: 2.0,
                face4_right: 2.0,
            },
            warnings: vec![],
            flipped_top_bottom: false,
        };

        // 1. Wręg 6 mm frezem Ø12 -> 1 otwarta linia (Pocket=0, Closed=0), środek freza na Y = 6 - 6 = 0.0 mm (krawędź freza idealnie na progu wręgu Y=6!)
        let rabbet_passes = plan_operation_passes(&rabbet_op, &panel, 12.0, 12.0, 4.0, 12.0);
        assert_eq!(rabbet_passes.len(), 1);
        assert!(!rabbet_passes[0].pocket && !rabbet_passes[0].closed);
        assert_eq!(rabbet_passes[0].scx_vertices.len(), 2);
        assert!((rabbet_passes[0].scx_vertices[0].y - 0.0).abs() < 1e-4);
        assert!(rabbet_passes[0].scx_vertices[0].x <= -7.9 || rabbet_passes[0].scx_vertices[1].x <= -7.9);

        // 2. Gniazdo wewnętrzne -> zawsze Pocket=1, Closed=1 (na trociny)
        let pocket_passes = plan_operation_passes(&pocket_op, &panel, 12.0, 12.0, 4.0, 12.0);
        assert_eq!(pocket_passes.len(), 1);
        assert!(pocket_passes[0].pocket && pocket_passes[0].closed);

        // 3. Wycięcie narożne L 60×60 mm z oklejonymi krawędziami -> rozbicie klocka na trociny + wejście F6 (lewa) + wejście F5 (prawa)
        let uc_passes = plan_operation_passes(&undercuts[0], &panel, 12.0, 12.0, 4.0, 12.0);
        assert!(uc_passes.len() >= 2);
        assert!(uc_passes.iter().any(|p| p.face == 6 && !p.closed));
        assert!(uc_passes.iter().any(|p| p.face == 5 && !p.closed));
        assert!(uc_passes.iter().any(|p| p.pocket && p.closed));

        let xml = render_scx_xml_full(&panel, 4.0, 12.0, 12.0, 12.0);
        assert!(xml.contains("Pocket=\"1\" Closed=\"1\""));
        assert!(xml.contains("Pocket=\"0\" Closed=\"0\""));
    }

    #[test]
    fn test_multipass_rabbet_saw_and_auto_orient_away_from_clamps() {
        use crate::model::{
            ConvertOptions, EdgeBanding, GrainDirection, MillPathConfig, Operation, PanelProgram,
            Point2, rabbet_saw_pass_offsets_from_edge, rabbet_saw_pass_y_coords,
        };
        use crate::scx_writer::render_scx_xml_full;
        use crate::transforms::auto_orient_in_z;

        // 1. Przejścia tarczy 4 mm z 1 mm wystawaniem poza formatkę i 1 mm zakładką:
        //    - Wręg 6 mm -> [1.0, 4.0] (1. przejście: [-1..3], 2. przejście: [2..6])
        let off6 = rabbet_saw_pass_offsets_from_edge(6.0, 4.0);
        assert_eq!(off6.len(), 2);
        assert!((off6[0] - 1.0).abs() < 1e-6);
        assert!((off6[1] - 4.0).abs() < 1e-6);

        //    - Wręg 10 mm -> [1.0, 4.0, 7.0, 8.0]
        let off10 = rabbet_saw_pass_offsets_from_edge(10.0, 4.0);
        assert_eq!(off10.len(), 4);
        assert!((off10[0] - 1.0).abs() < 1e-6);
        assert!((off10[1] - 4.0).abs() < 1e-6);
        assert!((off10[2] - 7.0).abs() < 1e-6);
        assert!((off10[3] - 8.0).abs() < 1e-6);

        // 2. Auto-orientacja wręgu pod tarczę: wręg na Y=0 (przy łapach) musi obrócić się o 180° na Y=W (przeciwny bok)
        let mut panel = PanelProgram {
            id: "R1".into(),
            name: "WREG_TARCZA".into(),
            length: 700.0,
            width: 300.0,
            thickness: 18.0,
            material: None,
            grain: GrainDirection::Length,
            outline: vec![
                Point2::new(700.0, 0.0),
                Point2::new(0.0, 0.0),
                Point2::new(0.0, 300.0),
                Point2::new(700.0, 300.0),
            ],
            operations: vec![Operation::Groove {
                face: 5,
                x: 0.0,
                y: 3.0, // wręg 6 mm przy krawędzi Y=0 (od strony łap!)
                z: 18.0,
                end_x: 700.0,
                end_y: 3.0,
                end_z: 18.0,
                depth: 10.0,
                width: 6.0,
                tool_offset: "中".into(),
                is_rabbet: true,
                prefer_saw: true,
                mill_config: MillPathConfig::default(),
            }],
            edges: EdgeBanding::default(),
            warnings: vec![],
            flipped_top_bottom: false,
        };

        let opts = ConvertOptions::default();
        auto_orient_in_z(&mut panel, &opts);

        // Po auto-orientacji wręg musi być na przeciwnej krawędzi (Y = 297.0, czyli W - 3.0)
        if let Operation::Groove { y, end_y, .. } = panel.operations[0] {
            assert!((y - 297.0).abs() < 1e-4, "Oczekiwano wręgu po stronie przeciwnej do łap (Y=297), było Y={y}");
            assert!((end_y - 297.0).abs() < 1e-4);
        } else {
            panic!("Oczekiwano Operation::Groove");
        }

        // Współrzędne Y przejść na dolnej krawędzi W=300: 299.0 oraz 296.0
        let ys = rabbet_saw_pass_y_coords(297.0, 6.0, 300.0, 4.0);
        assert_eq!(ys.len(), 2);
        assert!((ys[0] - 299.0).abs() < 1e-6);
        assert!((ys[1] - 296.0).abs() < 1e-6);

        // SCX musi wygenerować 2 osobne operacje Type="4" z Width="4", Y="299" i Y="296"
        let xml = render_scx_xml_full(&panel, 4.0, 12.0, 12.0, 12.0);
        assert!(xml.contains("Type=\"4\" IsGenCode=\"2\" Face=\"5\" X=\"700\" Y=\"299\" Z=\"18\" EndX=\"0\" EndY=\"299\" EndZ=\"18\" Depth=\"10\" Width=\"4\" ToolOffset=\"中\"")
            || xml.contains("Type=\"4\" IsGenCode=\"2\" Face=\"5\" X=\"0\" Y=\"299\" Z=\"18\" EndX=\"700\" EndY=\"299\" EndZ=\"18\" Depth=\"10\" Width=\"4\" ToolOffset=\"中\""));
        assert!(xml.contains("Type=\"4\" IsGenCode=\"2\" Face=\"5\" X=\"700\" Y=\"296\" Z=\"18\" EndX=\"0\" EndY=\"296\" EndZ=\"18\" Depth=\"10\" Width=\"4\" ToolOffset=\"中\"")
            || xml.contains("Type=\"4\" IsGenCode=\"2\" Face=\"5\" X=\"0\" Y=\"296\" Z=\"18\" EndX=\"700\" EndY=\"296\" EndZ=\"18\" Depth=\"10\" Width=\"4\" ToolOffset=\"中\""));
    }

    #[test]
    fn test_step_edge_banding_real_topsolid_files() {
        use crate::detector::detect_panel_program_raw;
        use crate::model::ConvertOptions;
        use crate::step_parser::parse_and_normalize_step;
        use std::fs;
        use std::path::Path;

        let p_rect = Path::new(
            r"d:\WorkerResource\zamkio\paczka_WikiCNC_v5_c\2_STEP\SZ-00-05_Panel_100x2260.step",
        );
        if p_rect.exists() {
            let content = fs::read_to_string(p_rect).expect("read SZ-00-05");
            let solid = parse_and_normalize_step(&content).expect("parse SZ-00-05");
            let banded_cnt = solid.outline.iter().filter(|p| p.banded).count();
            assert_eq!(
                banded_cnt,
                solid.outline.len(),
                "SZ-00-05 powinien mieć wszystkie 4 boki okleinowane, wykryto {banded_cnt}/{}",
                solid.outline.len()
            );
            let prog = detect_panel_program_raw(&solid, "SZ-00-05", &ConvertOptions::default());
            assert!(prog.edges.face1_bottom > 0.0, "F1 Dół");
            assert!(prog.edges.face2_top > 0.0, "F2 Góra");
            assert!(prog.edges.face3_left > 0.0, "F3 Lewo");
            assert!(prog.edges.face4_right > 0.0, "F4 Prawo");
        }

        let p_tri = Path::new(
            r"d:\WorkerResource\zamkio\paczka_WikiCNC_v5_c\2_STEP\SZ-00-02_Panel_174,3x230,6.step",
        );
        if p_tri.exists() {
            let content = fs::read_to_string(p_tri).expect("read SZ-00-02");
            let solid = parse_and_normalize_step(&content).expect("parse SZ-00-02");
            assert_eq!(solid.outline.len(), 3, "Trójkąt powinien mieć 3 boki w konturze");
            assert!(
                solid.outline.iter().all(|p| p.banded),
                "Wszystkie 3 boki trójkąta SZ-00-02 (w tym skośny) powinny być okleinowane: {:?}",
                solid.outline
            );
            let prog = detect_panel_program_raw(&solid, "SZ-00-02", &ConvertOptions::default());
            // Sprawdzamy czy przynajmniej jeden segment okleinowany jest skośny (nie równoległy do osi X ani Y)
            let n = prog.outline.len();
            let slanted_banded = (0..n).any(|i| {
                let a = &prog.outline[i];
                let b = &prog.outline[(i + 1) % n];
                a.banded && (b.x - a.x).abs() > 1.0 && (b.y - a.y).abs() > 1.0
            });
            assert!(slanted_banded, "Skośny bok trójkąta musi mieć banded=true");
            // Dwa boki proste muszą trafić do EdgeBanding
            let straight_faces = [
                prog.edges.face1_bottom > 0.0,
                prog.edges.face2_top > 0.0,
                prog.edges.face3_left > 0.0,
                prog.edges.face4_right > 0.0,
            ]
            .into_iter()
            .filter(|&b| b)
            .count();
            assert_eq!(straight_faces, 2, "Trójkąt powinien zmapować 2 proste boki na F1..F4");
        }
    }

    #[test]
    fn test_five_sided_chamfered_panel_banding_survives_transforms() {
        use crate::detector::detect_panel_program_raw;
        use crate::model::{ConvertOptions, Point2};
        use crate::step_parser::NormalizedStepSolid;
        use crate::transforms::{PanelTransform, apply_panel_transform};

        let mut outline = vec![
            Point2::new(0.0, 0.0),     // -> (600, 0) F2 Góra
            Point2::new(600.0, 0.0),   // -> (600, 300) F3 Lewo
            Point2::new(600.0, 300.0), // -> (500, 400) 5. bok skośny (ścięty narożnik)
            Point2::new(500.0, 400.0), // -> (0, 400) F1 Dół
            Point2::new(0.0, 400.0),   // -> (0, 0) F4 Prawo
        ];
        for p in &mut outline {
            p.banded = true;
        }
        let solid = NormalizedStepSolid {
            product_name: None,
            length: 600.0,
            width: 400.0,
            thickness: 18.0,
            outline,
            cylinders: vec![],
            planes: vec![],
        };
        let opts = ConvertOptions::default();
        let mut prog = detect_panel_program_raw(&solid, "P5_CHAMFER", &opts);
        assert!(prog.edges.face1_bottom > 0.0);
        assert!(prog.edges.face2_top > 0.0);
        assert!(prog.edges.face3_left > 0.0);
        assert!(prog.edges.face4_right > 0.0);
        assert_eq!(prog.outline.iter().filter(|p| p.banded).count(), 5);

        // Po obrocie 90° i odbiciu lustrzanym wszystkie 5 boków (w tym 5. skośny) nadal muszą mieć banded=true
        apply_panel_transform(&mut prog, None, PanelTransform::Rotate90Plus, &opts);
        apply_panel_transform(&mut prog, None, PanelTransform::MirrorLeftRight, &opts);
        assert_eq!(prog.outline.iter().filter(|p| p.banded).count(), 5);
        let n = prog.outline.len();
        let has_slanted = (0..n).any(|i| {
            let a = &prog.outline[i];
            let b = &prog.outline[(i + 1) % n];
            a.banded && (b.x - a.x).abs() > 1.0 && (b.y - a.y).abs() > 1.0
        });
        assert!(has_slanted, "5. skośny bok musi przetrwać obrót i odbicie lustrzane");
    }
}
