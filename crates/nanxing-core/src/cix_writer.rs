//! Generator natywnych, w pełni edytowalnych plików **Biesse `.CIX` (`CID3 REL=5.0`)** dla bSolid.
//!
//! Wzorzec parametrów zweryfikowany bezpośrednio na pliku `TEST.cix` z bSolid:
//! - Układ współrzędnych: jednolite `CRN="2"` (lewy dolny narożnik płyty, `X` w prawo, `Y` w górę), `ORLST="1"`.
//! - Wiercenia (`B_GEO`):
//!   - Formatki **wyłącznie z otworami pionowymi** (np. fronty pod zawiasy, bez `WIERCENIE_BOK` / `LAMELLO*` / `CABINEO`)
//!     dostają `GEO` + `CIRCLE_CR` + operację `B_GEO` (nazwa `ID` = średnica i głębokość, np. `FI35_G14`, `FI5_PRZELOT`, `FI8_PRZELOT`;
//!     przelot `THR=1 / DP=0` działa dla każdego wiertła — Ø5, Ø7, Ø8 itd.).
//!   - Dla pozostałych formatek (trafiających na wiertarkę Nanxing) otwory rysowane są jako **sama geometria `GEO`** bez operacji `B_GEO`.
//! - Rowki / frezowanie wewnętrzne: `GEO` + opcjonalnie `ROUTG` (`CRC=5`, kierunek **CW**, `TIN=4`, `AIN=45`).
//! - Rozkrój zewnętrzny: `GEO` (5-odcinkowy prostokąt lub wielokąt z `cix_planner`) + `ROUTG` (`CRC=6`, kierunek **CCW**, `THR=1`, `TIN=4`, `AIN=45`),
//!   gdzie `PARAM,NAME=ID` zawiera czysty **kod formatki** wyciągnięty przez `code_pattern`.

use std::collections::HashMap;
use std::fmt::Write as _;

use crate::cix_planner::{CixSheetPlan, polygon_signed_area};
use crate::code_pattern::detect_batch_code_pattern;
use crate::config::{AppConfig, CixDrillEntry};
use crate::dxf_writer::{DxfEntity, tessellate_dxf_polyline, transform_dxf_entity_ex};
use crate::nesting::{NestInputPart, NestedSheet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CixMaterialPreset {
    /// Płyta wiórowa (`ACRON_Z2`, `DP=0.3`, `RSP=22000`, `WSP=13000`, `GIN/GOU=1`).
    Chipboard,
    /// Płyta MDF (`ROZ-12X24-Z3`, `DP=0.15`, `RSP=20000`, `WSP=14000`, `GIN/GOU=0`).
    Mdf,
}

impl CixMaterialPreset {
    pub fn as_ini_str(self) -> &'static str {
        match self {
            Self::Chipboard => "chipboard",
            Self::Mdf => "mdf",
        }
    }

    pub fn from_ini_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "mdf" => Self::Mdf,
            _ => Self::Chipboard,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Chipboard => "Wiórowa",
            Self::Mdf => "MDF",
        }
    }
}

#[derive(Debug, Clone)]
pub struct CixRouterTool {
    pub tnm: String,
    pub dp: f64,
    pub rsp: f64,
    pub wsp: f64,
    pub ios: f64,
    pub dsp: f64,
    pub ims: f64,
    pub gin: f64,
    pub gou: f64,
}

#[derive(Debug, Clone)]
pub struct CixExportOptions {
    pub material_preset: CixMaterialPreset,
    /// Gdy `true`, generuje operacje `B_GEO` dla formatek wyłącznie z pionowymi otworami (pozostałe otwory trafiają jako sama geometria `GEO`).
    pub export_drills: bool,
    /// Gdy `true`, generuje operacje `ROUTG CRC=5 CW` dla rowków (gdy `false`, rowki trafiają jako sama geometria `GEO`).
    pub export_grooves: bool,
    pub chipboard_tool: CixRouterTool,
    pub mdf_tool: CixRouterTool,
    pub groove_tnm: String,
    pub groove_rsp: f64,
    pub groove_wsp: f64,
    pub groove_ios: f64,
    pub drills: Vec<CixDrillEntry>,
    pub layer_wiercenie: String,
    pub layer_wiercenie_bok: String,
    pub layer_lamello_bok: String,
    pub layer_lamello_pow: String,
    pub layer_cabineo: String,
    pub layer_nutowanie: String,
    pub layer_frezowanie: String,
    pub layer_rozkroj: String,
    pub layer_gabaryt: String,
}

impl CixExportOptions {
    pub fn from_app_config(cfg: &AppConfig) -> Self {
        Self {
            material_preset: CixMaterialPreset::from_ini_str(&cfg.cix_material_preset),
            export_drills: cfg.cix_export_drills,
            export_grooves: cfg.cix_export_grooves,
            chipboard_tool: CixRouterTool {
                tnm: cfg.cix_chip_tnm.clone(),
                dp: cfg.cix_chip_dp,
                rsp: cfg.cix_chip_rsp,
                wsp: cfg.cix_chip_wsp,
                ios: cfg.cix_chip_ios,
                dsp: cfg.cix_chip_dsp,
                ims: cfg.cix_chip_ims,
                gin: cfg.cix_chip_gin,
                gou: cfg.cix_chip_gou,
            },
            mdf_tool: CixRouterTool {
                tnm: cfg.cix_mdf_tnm.clone(),
                dp: cfg.cix_mdf_dp,
                rsp: cfg.cix_mdf_rsp,
                wsp: cfg.cix_mdf_wsp,
                ios: cfg.cix_mdf_ios,
                dsp: cfg.cix_mdf_dsp,
                ims: cfg.cix_mdf_ims,
                gin: cfg.cix_mdf_gin,
                gou: cfg.cix_mdf_gou,
            },
            groove_tnm: cfg.cix_groove_tnm.clone(),
            groove_rsp: cfg.cix_groove_rsp,
            groove_wsp: cfg.cix_groove_wsp,
            groove_ios: cfg.cix_groove_ios,
            drills: cfg.cix_drills.clone(),
            layer_wiercenie: cfg.dxf_layer_wiercenie.clone(),
            layer_wiercenie_bok: cfg.dxf_layer_wiercenie_bok.clone(),
            layer_lamello_bok: cfg.dxf_layer_lamello_bok.clone(),
            layer_lamello_pow: cfg.dxf_layer_lamello_pow.clone(),
            layer_cabineo: cfg.dxf_layer_cabineo.clone(),
            layer_nutowanie: cfg.dxf_layer_nutowanie.clone(),
            layer_frezowanie: cfg.dxf_layer_frezowanie.clone(),
            layer_rozkroj: cfg.dxf_layer_rozkroj.clone(),
            layer_gabaryt: cfg.dxf_layer_gabaryt.clone(),
        }
    }

    pub fn active_cutout_tool(&self) -> &CixRouterTool {
        match self.material_preset {
            CixMaterialPreset::Chipboard => &self.chipboard_tool,
            CixMaterialPreset::Mdf => &self.mdf_tool,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CixDrillOp {
    pub op_id: String,
    pub part_name: String,
    pub x: f64,
    pub y: f64,
    pub dia_mm: f64,
    pub depth_mm: f64,
    pub through: bool,
    pub tnm: String,
    pub ios: f64,
    pub wsp: f64,
}

#[derive(Debug, Clone)]
pub struct CixGrooveOp {
    pub part_name: String,
    pub layer: String,
    /// Zamknięta pętla w kierunku **CW** (zgodnie ze wskazówkami zegara).
    pub cw_points: Vec<[f64; 2]>,
    pub depth_mm: f64,
    pub tnm: String,
}

/// Geometria pomocnicza rysowana w `.CIX` (`GEO`) bez operacji obróbczej (np. otwory formatek idących na wiertarkę Nanxing).
#[derive(Debug, Clone)]
pub enum CixRefGeom {
    Circle { cx: f64, cy: f64, radius: f64 },
    ClosedPolyline { points: Vec<[f64; 2]> },
}

#[derive(Debug, Clone)]
pub struct CixCutoutOp {
    pub order_idx: usize,
    pub inst_idx: usize,
    pub part_code: String,
    pub part_name: String,
    /// Zamknięta ścieżka rozkroju w kierunku **CCW** (pierwszy punkt == ostatni == `START_POINT`).
    pub ccw_path: Vec<[f64; 2]>,
    pub tnm: String,
    pub dp: f64,
}

#[derive(Debug, Clone, Default)]
pub struct CixSheetOpsSummary {
    pub thickness_mm: f64,
    pub drills: Vec<CixDrillOp>,
    pub grooves: Vec<CixGrooveOp>,
    pub cutouts: Vec<CixCutoutOp>,
    pub ref_geoms: Vec<CixRefGeom>,
    pub warnings: Vec<String>,
}

/// Wyciąga głębokość z nazwy warstwy DXF, np. `WIERCENIE GW12` -> `Some(12.0)`, `FREZOWANIE GF6.5` -> `Some(6.5)`, `NUTOWANIE_8` -> `Some(8.0)`.
fn parse_depth_from_layer(layer: &str) -> Option<f64> {
    let up = layer.trim().to_ascii_uppercase();
    for marker in ["GW", "GF", "GN", "DP", "G", "D"] {
        if let Some(pos) = up.rfind(marker) {
            let tail = &up[pos + marker.len()..];
            let num_str: String = tail
                .trim_start_matches(|c: char| c == ' ' || c == '_' || c == '=')
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == ',')
                .collect();
            if !num_str.is_empty() {
                if let Ok(v) = num_str.replace(',', ".").parse::<f64>() {
                    if v > 0.0 && v < 200.0 {
                        return Some(v);
                    }
                }
            }
        }
    }
    None
}

fn find_drill_for_dia<'a>(drills: &'a [CixDrillEntry], dia_mm: f64) -> Option<&'a CixDrillEntry> {
    drills
        .iter()
        .min_by(|a, b| {
            (a.dia_mm - dia_mm)
                .abs()
                .partial_cmp(&(b.dia_mm - dia_mm).abs())
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .filter(|d| (d.dia_mm - dia_mm).abs() <= 0.15)
}

fn ensure_cw_loop(mut pts: Vec<[f64; 2]>) -> Vec<[f64; 2]> {
    while pts.len() > 1 {
        let f = pts[0];
        let l = *pts.last().unwrap();
        if (f[0] - l[0]).hypot(f[1] - l[1]) < 1e-4 {
            pts.pop();
        } else {
            break;
        }
    }
    if polygon_signed_area(&pts) > 0.0 {
        pts.reverse();
    }
    pts
}

fn is_layer_prefix(layer: &str, prefix: &str) -> bool {
    let l = layer.trim().to_ascii_uppercase();
    let p = prefix.trim().to_ascii_uppercase();
    !p.is_empty() && (l == p || l.starts_with(&format!("{p} ")) || l.starts_with(&format!("{p}_")))
}

/// Bezpieczny identyfikator ASCII dla `PARAM,NAME=ID,VALUE="..."` w bSolid `.CIX`.
fn sanitize_cix_id(raw: &str, fallback: &str) -> String {
    let mut s: String = raw
        .trim()
        .chars()
        .map(|c| match c {
            'ą' | 'Ą' => 'A',
            'ć' | 'Ć' => 'C',
            'ę' | 'Ę' => 'E',
            'ł' | 'Ł' => 'L',
            'ń' | 'Ń' => 'N',
            'ó' | 'Ó' => 'O',
            'ś' | 'Ś' => 'S',
            'ź' | 'Ź' | 'ż' | 'Ż' => 'Z',
            c if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' => c,
            ' ' => '_',
            _ => '_',
        })
        .collect();
    while s.contains("__") {
        s = s.replace("__", "_");
    }
    let s = s.trim_matches('_').to_string();
    if s.is_empty() {
        fallback.to_string()
    } else if s.len() > 32 {
        s[..32].to_string()
    } else {
        s
    }
}

/// Sprawdza, czy formatka ma WYŁĄCZNIE otwory pionowe (jak front pod zawiasy — brak otworów bocznych/Lamello/Cabineo).
fn is_vertical_drills_only_part(part: &NestInputPart, opts: &CixExportOptions) -> bool {
    let mut has_vertical = false;
    for ent in &part.scene.entities {
        let layer = ent.layer();
        if is_layer_prefix(layer, &opts.layer_wiercenie_bok)
            || is_layer_prefix(layer, &opts.layer_lamello_bok)
            || is_layer_prefix(layer, &opts.layer_lamello_pow)
            || is_layer_prefix(layer, &opts.layer_cabineo)
        {
            return false;
        }
        if is_layer_prefix(layer, &opts.layer_wiercenie) {
            if matches!(ent, DxfEntity::Circle { .. }) {
                has_vertical = true;
            }
        }
    }
    has_vertical
}

fn format_drill_op_id(dia_mm: f64, depth_mm: f64, through: bool) -> String {
    let d_str = fmt_num(dia_mm);
    if through {
        format!("FI{d_str}_PRZELOT")
    } else {
        format!("FI{d_str}_G{}", fmt_num(depth_mm))
    }
}

/// Buduje pełną listę operacji CIX (wiercenia, rowki, rozkrój) + geometrie pomocnicze i ostrzeżenia dla arkusza.
pub fn extract_sheet_cix_ops(
    sheet: &NestedSheet,
    inputs: &[NestInputPart],
    plan: &CixSheetPlan,
    opts: &CixExportOptions,
) -> CixSheetOpsSummary {
    let parts_map: HashMap<u64, &NestInputPart> = inputs.iter().map(|p| (p.part_id, p)).collect();

    let thickness_mm = sheet
        .placed
        .iter()
        .filter_map(|inst| parts_map.get(&inst.part_id).map(|p| p.thickness))
        .find(|&t| t > 0.5)
        .unwrap_or(18.0);

    // Wykryj wzorzec kodów formatek z całej puli nazw na arkuszu (np. `SZ-04-44`, `S14_P15`, `03-01`)
    let all_names: Vec<&str> = if !inputs.is_empty() {
        inputs.iter().map(|p| p.name.as_str()).collect()
    } else {
        plan.steps.iter().map(|s| s.name.as_str()).collect()
    };
    let code_pattern = detect_batch_code_pattern(&all_names);

    let mut summary = CixSheetOpsSummary {
        thickness_mm,
        ..Default::default()
    };

    // 1. Otwory wiercone (`B_GEO` dla formatek tylko-pionowych, sama geometria `GEO` dla pozostałych) oraz rowki
    for step in &plan.steps {
        let Some(inst) = sheet.placed.get(step.inst_idx) else {
            continue;
        };
        let Some(part) = parts_map.get(&inst.part_id) else {
            continue;
        };
        let vertical_only = is_vertical_drills_only_part(part, opts);
        let rot_rad = inst.rotation_deg.to_radians();

        for ent in &part.scene.entities {
            let layer = ent.layer();
            let transformed = transform_dxf_entity_ex(ent, inst.reflected, rot_rad, inst.tx, inst.ty);

            // A) Otwory pionowe na warstwie WIERCENIE* (z wyłączeniem WIERCENIE_BOK!)
            if is_layer_prefix(layer, &opts.layer_wiercenie)
                && !is_layer_prefix(layer, &opts.layer_wiercenie_bok)
            {
                if let DxfEntity::Circle { cx, cy, radius, .. } = transformed {
                    let dia = radius * 2.0;
                    if opts.export_drills && vertical_only {
                        if let Some(drill) = find_drill_for_dia(&opts.drills, dia) {
                            let parsed_dp = parse_depth_from_layer(layer);
                            let (through, depth_mm) = match parsed_dp {
                                Some(dp) if dp < thickness_mm - 0.1 => (false, dp),
                                _ => (true, 0.0),
                            };
                            summary.drills.push(CixDrillOp {
                                op_id: format_drill_op_id(dia, depth_mm, through),
                                part_name: inst.name.clone(),
                                x: cx,
                                y: cy,
                                dia_mm: dia,
                                depth_mm,
                                through,
                                tnm: drill.tnm.clone(),
                                ios: drill.ios,
                                wsp: drill.wsp,
                            });
                        } else {
                            // Brak pasującego wiertła -> rysujemy jako samą geometrię GEO + ostrzeżenie
                            summary.ref_geoms.push(CixRefGeom::Circle { cx, cy, radius });
                            summary.warnings.push(format!(
                                "Brak wiertła Ø{:.1} mm w tabeli Biesse (formatka '{}', warstwa '{}') — zapisano jako samą geometrię GEO",
                                dia, inst.name, layer
                            ));
                        }
                    } else {
                        // Formatka z otworami bocznymi / Lamello (idzie na wiertarkę) lub wyłączone wiercenia:
                        // zapisujemy wyłącznie czystą geometrię GEO bez operacji B_GEO
                        summary.ref_geoms.push(CixRefGeom::Circle { cx, cy, radius });
                    }
                }
                continue;
            }

            // B) Rowki / frezowania wewnętrzne: zamknięte polilinie na NUTOWANIE* / FREZOWANIE*
            if is_layer_prefix(layer, &opts.layer_nutowanie)
                || is_layer_prefix(layer, &opts.layer_frezowanie)
            {
                if let DxfEntity::ClosedPolyline { vertices, .. } = transformed {
                    let poly = tessellate_dxf_polyline(&vertices, 8.0);
                    if poly.len() >= 3 {
                        let cw = ensure_cw_loop(poly);
                        if opts.export_grooves {
                            let dp = parse_depth_from_layer(layer)
                                .unwrap_or_else(|| (thickness_mm * 0.5).clamp(4.0, 12.0));
                            summary.grooves.push(CixGrooveOp {
                                part_name: inst.name.clone(),
                                layer: layer.to_string(),
                                cw_points: cw,
                                depth_mm: dp,
                                tnm: opts.groove_tnm.clone(),
                            });
                        } else {
                            summary.ref_geoms.push(CixRefGeom::ClosedPolyline { points: cw });
                        }
                    }
                }
            }
        }
    }

    // 2. Rozkrój zewnętrzny (ROUTG CRC=6 CCW) w dokładnej kolejności z planu ILS; ID = sam kod formatki
    let cutout_tool = opts.active_cutout_tool();
    for (order_idx, step) in plan.steps.iter().enumerate() {
        if step.lead_in.path_pts.len() >= 4 {
            let extracted = code_pattern.extract(&step.name);
            let part_code = sanitize_cix_id(&extracted, &format!("FREZ_{}", order_idx + 1));
            summary.cutouts.push(CixCutoutOp {
                order_idx: order_idx + 1,
                inst_idx: step.inst_idx,
                part_code,
                part_name: step.name.clone(),
                ccw_path: step.lead_in.path_pts.clone(),
                tnm: cutout_tool.tnm.clone(),
                dp: cutout_tool.dp,
            });
        }
    }

    summary
}

fn fmt_num(v: f64) -> String {
    if (v - v.round()).abs() < 1e-6 {
        format!("{}", v.round() as i64)
    } else {
        let s = format!("{:.4}", v);
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// Renderuje kompletny plik Biesse `.CIX` (`CID3 REL=5.0`) oraz zwraca jego podsumowanie operacji.
pub fn render_sheet_cix(
    sheet: &NestedSheet,
    inputs: &[NestInputPart],
    plan: &CixSheetPlan,
    opts: &CixExportOptions,
) -> (String, CixSheetOpsSummary) {
    let summary = extract_sheet_cix_ops(sheet, inputs, plan, opts);
    let mut out = String::with_capacity(16 * 1024);

    // 1. Nagłówek CID3 + MAINDATA (zgodny z bSolid TEST.cix)
    let _ = writeln!(out, "BEGIN ID CID3\r");
    let _ = writeln!(out, "\tREL=5.0\r");
    let _ = writeln!(out, "END ID\r");
    let _ = writeln!(out, "\r");
    let _ = writeln!(out, "\r");
    let _ = writeln!(out, "BEGIN MAINDATA\r");
    let _ = writeln!(out, "\t'xml':<?xml version=\"1.0\" encoding=\"utf-8\" ?>\r");
    let _ = writeln!(out, "\t'xml':<!-- Created by NanxingConvertert for bSolid -->\r");
    let _ = writeln!(out, "\t'xml':<bSolid>\r");
    let _ = writeln!(out, "\t'xml':\t<Settings \r");
    let _ = writeln!(out, "\t'xml':\t\tMultiPanelEnabled=\"0\"\r");
    let _ = writeln!(out, "\t'xml':\t\tMultiPanelOrigin=\"1\"\r");
    let _ = writeln!(out, "\t'xml':\t/>\r");
    let _ = writeln!(out, "\t'xml':\t<Panel>\r");
    let _ = writeln!(out, "\t'xml':\t\t<MachinePosition \r");
    let _ = writeln!(out, "\t'xml':\t\t\tEXORIGIN=\"1\"\r");
    let _ = writeln!(out, "\t'xml':\t\t\tEXREFCORNER=\"1\"\r");
    let _ = writeln!(out, "\t'xml':\t\t\tEXOFFSETX=\"0\"\r");
    let _ = writeln!(out, "\t'xml':\t\t\tEXOFFSETY=\"0\"\r");
    let _ = writeln!(out, "\t'xml':\t\t\tEXOFFSETZ=\"0\"\r");
    let _ = writeln!(out, "\t'xml':\t\t\tEXROTX=\"0\"\r");
    let _ = writeln!(out, "\t'xml':\t\t\tEXROTY=\"0\"\r");
    let _ = writeln!(out, "\t'xml':\t\t\tEXROTZ=\"0\"\r");
    let _ = writeln!(out, "\t'xml':\t\t\tEXMIRRORX=\"0\"\r");
    let _ = writeln!(out, "\t'xml':\t\t\tEXMIRRORY=\"0\"\r");
    let _ = writeln!(out, "\t'xml':\t\t/>\r");
    let _ = writeln!(out, "\t'xml':\t</Panel>\r");
    let _ = writeln!(out, "\t'xml':</bSolid>\r");
    let _ = writeln!(out, "\tLPX={}\r", fmt_num(sheet.sheet_length));
    let _ = writeln!(out, "\tLPY={}\r", fmt_num(sheet.sheet_width));
    let _ = writeln!(out, "\tLPZ={}\r", fmt_num(summary.thickness_mm));
    let _ = writeln!(out, "\tORLST=\"1\"\r");
    let _ = writeln!(out, "\tSIMMETRY=0\r");
    let _ = writeln!(out, "\tTLCHK=0\r");
    let _ = writeln!(out, "\tTOOLING=\"\"\r");
    let _ = writeln!(out, "\tCUSTSTR=\"\"\r");
    let _ = writeln!(out, "\tFCN=1\r");
    let _ = writeln!(out, "\tXCUT=0\r");
    let _ = writeln!(out, "\tYCUT=0\r");
    let _ = writeln!(out, "\tJIGTH=0\r");
    let _ = writeln!(out, "\tCKOP=0\r");
    let _ = writeln!(out, "\tUNIQUE=0\r");
    let _ = writeln!(out, "\tMATERIAL=\"\"\r");
    let _ = writeln!(out, "\tPUTLST=\"\"\r");
    let _ = writeln!(out, "\tOPPWKRS=0\r");
    let _ = writeln!(out, "\tUNICLAMP=0\r");
    let _ = writeln!(out, "\tWTPIANI=0\r");
    let _ = writeln!(out, "\tCOLLTOOL=0\r");
    let _ = writeln!(out, "\tCALCEDTH=0\r");
    let _ = writeln!(out, "\tENABLELABEL=0\r");
    let _ = writeln!(out, "\tLOCKWASTE=0\r");
    let _ = writeln!(out, "\tLOADEDGEOPT=0\r");
    let _ = writeln!(out, "\tITLTYPE=0\r");
    let _ = writeln!(out, "\tRUNPAV=0\r");
    let _ = writeln!(out, "\tFLIPEND=0\r");
    let _ = writeln!(out, "\tENABLEMACHLINKS=0\r");
    let _ = writeln!(out, "\tENABLEPURSUITS=0\r");
    let _ = writeln!(out, "\tENABLEFASTVERTBORINGS=0\r");
    let _ = writeln!(out, "\tFASTVERTBORINGSVALUE=0\r");
    let _ = writeln!(out, "END MAINDATA\r");
    let _ = writeln!(out, "\r");
    let _ = writeln!(out, "\r");
    let _ = writeln!(out, "BEGIN PUBLICVARS\r");
    let _ = writeln!(out, "END PUBLICVARS\r");

    let mut geo_seq = 1001u32;
    let mut drill_gids: Vec<String> = Vec::with_capacity(summary.drills.len());
    let mut groove_gids: Vec<String> = Vec::with_capacity(summary.grooves.len());
    let mut cutout_gids: Vec<String> = Vec::with_capacity(summary.cutouts.len());

    // 2. Definicje geometrii (GEO) — wszystkie na SIDE=0, CRN="2"
    for d in &summary.drills {
        let gid = format!("G1001.{geo_seq}");
        geo_seq += 1;
        write_geo_header(&mut out, &gid);
        write_circle_macro(&mut out, d.x, d.y, d.dia_mm * 0.5);
        write_endpath(&mut out);
        drill_gids.push(gid);
    }

    for g in &summary.grooves {
        let gid = format!("G1001.{geo_seq}");
        geo_seq += 1;
        write_geo_header(&mut out, &gid);
        let mut closed = g.cw_points.clone();
        if let Some(&first) = closed.first() {
            closed.push(first);
        }
        write_polyline_path(&mut out, &closed);
        write_endpath(&mut out);
        groove_gids.push(gid);
    }

    // Geometrie pomocnicze bez operacji (np. otwory formatek idących na wiertarkę Nanxing)
    for rg in &summary.ref_geoms {
        let gid = format!("G1001.{geo_seq}");
        geo_seq += 1;
        write_geo_header(&mut out, &gid);
        match rg {
            CixRefGeom::Circle { cx, cy, radius } => {
                write_circle_macro(&mut out, *cx, *cy, *radius);
            }
            CixRefGeom::ClosedPolyline { points } => {
                let mut closed = points.clone();
                if let Some(&first) = closed.first() {
                    closed.push(first);
                }
                write_polyline_path(&mut out, &closed);
            }
        }
        write_endpath(&mut out);
    }

    for c in &summary.cutouts {
        let gid = format!("G1001.{geo_seq}");
        geo_seq += 1;
        write_geo_header(&mut out, &gid);
        write_polyline_path(&mut out, &c.ccw_path);
        write_endpath(&mut out);
        cutout_gids.push(gid);
    }

    // 3. Operacje obróbcze w kolejności: Wiercenia (B_GEO) -> Rowki (CRC=5) -> Rozkrój (CRC=6 wg kolejności ILS)
    for (d, gid) in summary.drills.iter().zip(drill_gids.iter()) {
        let _ = writeln!(out, "\r");
        let _ = writeln!(out, "\r");
        let _ = writeln!(out, "BEGIN MACRO\r");
        let _ = writeln!(out, "\tNAME=B_GEO\r");
        let _ = writeln!(out, "\tPARAM,NAME=LAY,VALUE=\"Layer 0\"\r");
        let _ = writeln!(out, "\tPARAM,NAME=ID,VALUE=\"{}\"\r", d.op_id);
        let _ = writeln!(out, "\tPARAM,NAME=GID,VALUE=\"{gid}\"\r");
        let _ = writeln!(out, "\tPARAM,NAME=SIL,VALUE=\"\"\r");
        let _ = writeln!(out, "\tPARAM,NAME=DP,VALUE={}\r", fmt_num(d.depth_mm));
        let _ = writeln!(out, "\tPARAM,NAME=TNM,VALUE=\"{}\"\r", d.tnm);
        let _ = writeln!(out, "\tPARAM,NAME=DIA,VALUE=0\r");
        let _ = writeln!(out, "\tPARAM,NAME=THR,VALUE={}\r", if d.through { 1 } else { 0 });
        let _ = writeln!(out, "\tPARAM,NAME=CKA,VALUE=3\r");
        let _ = writeln!(out, "\tPARAM,NAME=AZ,VALUE=0\r");
        let _ = writeln!(out, "\tPARAM,NAME=AR,VALUE=0\r");
        let _ = writeln!(out, "\tPARAM,NAME=OPT,VALUE=1\r");
        let _ = writeln!(out, "\tPARAM,NAME=RSP,VALUE=0\r");
        let _ = writeln!(out, "\tPARAM,NAME=IOS,VALUE={}\r", fmt_num(d.ios));
        let _ = writeln!(out, "\tPARAM,NAME=WSP,VALUE={}\r", fmt_num(d.wsp));
        let _ = writeln!(out, "\tPARAM,NAME=DDS,VALUE=0\r");
        let _ = writeln!(out, "\tPARAM,NAME=DSP,VALUE=0\r");
        let _ = writeln!(out, "\tPARAM,NAME=RMD,VALUE=1\r");
        let _ = writeln!(out, "\tPARAM,NAME=DQT,VALUE=0\r");
        let _ = writeln!(out, "\tPARAM,NAME=ERDW,VALUE=0\r");
        let _ = writeln!(out, "\tPARAM,NAME=DFW,VALUE=0\r");
        let _ = writeln!(out, "\tPARAM,NAME=TOS,VALUE=1\r");
        let _ = writeln!(out, "\tPARAM,NAME=VTR,VALUE=0\r");
        let _ = writeln!(out, "\tPARAM,NAME=TTP,VALUE=0\r");
        let _ = writeln!(out, "\tPARAM,NAME=SPI,VALUE=\"\"\r");
        let _ = writeln!(out, "\tPARAM,NAME=BFC,VALUE=0\r");
        let _ = writeln!(out, "\tPARAM,NAME=PRS,VALUE=0\r");
        let _ = writeln!(out, "\tPARAM,NAME=SHT,VALUE=0\r");
        let _ = writeln!(out, "\tPARAM,NAME=SHP,VALUE=0\r");
        let _ = writeln!(out, "\tPARAM,NAME=SHD,VALUE=0\r");
        let _ = writeln!(out, "\tPARAM,NAME=COPRES,VALUE=0\r");
        let _ = writeln!(out, "END MACRO\r");
    }

    for (g, gid) in summary.grooves.iter().zip(groove_gids.iter()) {
        let groove_tool = CixRouterTool {
            tnm: g.tnm.clone(),
            dp: g.depth_mm,
            rsp: opts.groove_rsp,
            wsp: opts.groove_wsp,
            ios: opts.groove_ios,
            dsp: opts.groove_ios,
            ims: opts.groove_ios,
            gin: 0.0,
            gou: 0.0,
        };
        write_routg(&mut out, "ROWKI", gid, 5, false, &groove_tool);
    }

    let cutout_tool = opts.active_cutout_tool();
    for (c, gid) in summary.cutouts.iter().zip(cutout_gids.iter()) {
        write_routg(&mut out, &c.part_code, gid, 6, true, cutout_tool);
    }

    (out, summary)
}

fn write_geo_header(out: &mut String, gid: &str) {
    let _ = writeln!(out, "\r");
    let _ = writeln!(out, "\r");
    let _ = writeln!(out, "BEGIN MACRO\r");
    let _ = writeln!(out, "\tNAME=GEO\r");
    let _ = writeln!(out, "\tPARAM,NAME=LAY,VALUE=\"Layer 0\"\r");
    let _ = writeln!(out, "\tPARAM,NAME=ID,VALUE=\"{gid}\"\r");
    let _ = writeln!(out, "\tPARAM,NAME=SIDE,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=CRN,VALUE=\"2\"\r");
    let _ = writeln!(out, "\tPARAM,NAME=DP,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=RTY,VALUE=2\r");
    let _ = writeln!(out, "\tPARAM,NAME=NRP,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=DX,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=DY,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=RV,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=COW,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=CRC,VALUE=0\r");
    let _ = writeln!(out, "END MACRO\r");
}

fn write_circle_macro(out: &mut String, cx: f64, cy: f64, radius: f64) {
    let _ = writeln!(out, "\r");
    let _ = writeln!(out, "\r");
    let _ = writeln!(out, "BEGIN MACRO\r");
    let _ = writeln!(out, "\tNAME=CIRCLE_CR\r");
    let _ = writeln!(out, "\tPARAM,NAME=LAY,VALUE=\"Layer 0\"\r");
    let _ = writeln!(out, "\tPARAM,NAME=XC,VALUE={}\r", fmt_num(cx));
    let _ = writeln!(out, "\tPARAM,NAME=YC,VALUE={}\r", fmt_num(cy));
    let _ = writeln!(out, "\tPARAM,NAME=R,VALUE={}\r", fmt_num(radius));
    let _ = writeln!(out, "\tPARAM,NAME=AS,VALUE=90\r");
    let _ = writeln!(out, "\tPARAM,NAME=DIR,VALUE=2\r");
    let _ = writeln!(out, "\tPARAM,NAME=FD,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=SP,VALUE=0\r");
    let _ = writeln!(out, "END MACRO\r");
}

fn write_polyline_path(out: &mut String, pts: &[[f64; 2]]) {
    if pts.len() < 2 {
        return;
    }
    let _ = writeln!(out, "\r");
    let _ = writeln!(out, "\r");
    let _ = writeln!(out, "BEGIN MACRO\r");
    let _ = writeln!(out, "\tNAME=START_POINT\r");
    let _ = writeln!(out, "\tPARAM,NAME=LAY,VALUE=\"Layer 0\"\r");
    let _ = writeln!(out, "\tPARAM,NAME=X,VALUE={}\r", fmt_num(pts[0][0]));
    let _ = writeln!(out, "\tPARAM,NAME=Y,VALUE={}\r", fmt_num(pts[0][1]));
    let _ = writeln!(out, "END MACRO\r");

    for (idx, p) in pts.iter().skip(1).enumerate() {
        let _ = writeln!(out, "\r");
        let _ = writeln!(out, "\r");
        let _ = writeln!(out, "BEGIN MACRO\r");
        let _ = writeln!(out, "\tNAME=LINE_EP\r");
        let _ = writeln!(out, "\tPARAM,NAME=LAY,VALUE=\"Layer 0\"\r");
        let _ = writeln!(out, "\tPARAM,NAME=ID,VALUE={}\r", 100 + idx);
        let _ = writeln!(out, "\tPARAM,NAME=XE,VALUE={}\r", fmt_num(p[0]));
        let _ = writeln!(out, "\tPARAM,NAME=YE,VALUE={}\r", fmt_num(p[1]));
        let _ = writeln!(out, "\tPARAM,NAME=ZS,VALUE=0\r");
        let _ = writeln!(out, "\tPARAM,NAME=ZE,VALUE=0\r");
        let _ = writeln!(out, "\tPARAM,NAME=FD,VALUE=0\r");
        let _ = writeln!(out, "\tPARAM,NAME=SP,VALUE=0\r");
        let _ = writeln!(out, "\tPARAM,NAME=MVT,VALUE=0\r");
        let _ = writeln!(out, "END MACRO\r");
    }
}

fn write_endpath(out: &mut String) {
    let _ = writeln!(out, "\r");
    let _ = writeln!(out, "\r");
    let _ = writeln!(out, "BEGIN MACRO\r");
    let _ = writeln!(out, "\tNAME=ENDPATH\r");
    let _ = writeln!(out, "END MACRO\r");
}

fn write_routg(
    out: &mut String,
    op_id: &str,
    gid: &str,
    crc: u8,
    through: bool,
    tool: &CixRouterTool,
) {
    let _ = writeln!(out, "\r");
    let _ = writeln!(out, "\r");
    let _ = writeln!(out, "BEGIN MACRO\r");
    let _ = writeln!(out, "\tNAME=ROUTG\r");
    let _ = writeln!(out, "\tPARAM,NAME=LAY,VALUE=\"Layer 0\"\r");
    let _ = writeln!(out, "\tPARAM,NAME=ID,VALUE=\"{op_id}\"\r");
    let _ = writeln!(out, "\tPARAM,NAME=GID,VALUE=\"{gid}\"\r");
    let _ = writeln!(out, "\tPARAM,NAME=SIL,VALUE=\"\"\r");
    let _ = writeln!(out, "\tPARAM,NAME=Z,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=DP,VALUE={}\r", fmt_num(tool.dp));
    let _ = writeln!(out, "\tPARAM,NAME=DIA,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=THR,VALUE={}\r", if through { 1 } else { 0 });
    let _ = writeln!(out, "\tPARAM,NAME=RV,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=CRC,VALUE={crc}\r");
    let _ = writeln!(out, "\tPARAM,NAME=CKA,VALUE=3\r");
    let _ = writeln!(out, "\tPARAM,NAME=AZ,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=AR,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=OPT,VALUE=1\r");
    let _ = writeln!(out, "\tPARAM,NAME=RSP,VALUE={}\r", fmt_num(tool.rsp));
    let _ = writeln!(out, "\tPARAM,NAME=IOS,VALUE={}\r", fmt_num(tool.ios));
    let _ = writeln!(out, "\tPARAM,NAME=WSP,VALUE={}\r", fmt_num(tool.wsp));
    let _ = writeln!(out, "\tPARAM,NAME=DSP,VALUE={}\r", fmt_num(tool.dsp));
    let _ = writeln!(out, "\tPARAM,NAME=IMS,VALUE={}\r", fmt_num(tool.ims));
    let _ = writeln!(out, "\tPARAM,NAME=VTR,VALUE=1\r");
    let _ = writeln!(out, "\tPARAM,NAME=DVR,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=INCSTP,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=OTR,VALUE=1\r");
    let _ = writeln!(out, "\tPARAM,NAME=SVR,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=COF,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=DOF,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=TIN,VALUE=4\r");
    let _ = writeln!(out, "\tPARAM,NAME=CIN,VALUE=1\r");
    let _ = writeln!(out, "\tPARAM,NAME=AIN,VALUE=45\r");
    let _ = writeln!(out, "\tPARAM,NAME=GIN,VALUE={}\r", fmt_num(tool.gin));
    let _ = writeln!(out, "\tPARAM,NAME=TLI,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=TQI,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=TBI,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=DIN,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=TOU,VALUE=4\r");
    let _ = writeln!(out, "\tPARAM,NAME=COU,VALUE=1\r");
    let _ = writeln!(out, "\tPARAM,NAME=AOU,VALUE=45\r");
    let _ = writeln!(out, "\tPARAM,NAME=GOU,VALUE={}\r", fmt_num(tool.gou));
    let _ = writeln!(out, "\tPARAM,NAME=TBO,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=TLO,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=TQO,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=DOU,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=PRP,VALUE=100\r");
    let _ = writeln!(out, "\tPARAM,NAME=SDS,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=SDSF,VALUE=2000\r");
    let _ = writeln!(out, "\tPARAM,NAME=UDT,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=TDT,VALUE=\"\"\r");
    let _ = writeln!(out, "\tPARAM,NAME=DDT,VALUE=5\r");
    let _ = writeln!(out, "\tPARAM,NAME=SDT,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=IDT,VALUE=20\r");
    let _ = writeln!(out, "\tPARAM,NAME=FDT,VALUE=80\r");
    let _ = writeln!(out, "\tPARAM,NAME=RDT,VALUE=60\r");
    let _ = writeln!(out, "\tPARAM,NAME=CRR,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=GIP,VALUE=1\r");
    let _ = writeln!(out, "\tPARAM,NAME=OVM,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=SWI,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=BLW,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=TOS,VALUE=1\r");
    let _ = writeln!(out, "\tPARAM,NAME=TNM,VALUE=\"{}\"\r", tool.tnm);
    let _ = writeln!(out, "\tPARAM,NAME=TTP,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=SPI,VALUE=\"\"\r");
    let _ = writeln!(out, "\tPARAM,NAME=BFC,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=SHT,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=SHP,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=SHD,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=PRS,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=NEBS,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=ETB,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=FXD,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=FXDA,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=KDT,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=EML,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=CKT,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=ETG,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=ETGT,VALUE=0.1\r");
    let _ = writeln!(out, "\tPARAM,NAME=AJT,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=ION,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=LUBMNZ,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=LPR,VALUE=1\r");
    let _ = writeln!(out, "\tPARAM,NAME=LNG,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=ZS,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=ZE,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=RDIN,VALUE=0\r");
    let _ = writeln!(out, "\tPARAM,NAME=COPRES,VALUE=0\r");
    let _ = writeln!(out, "END MACRO\r");
    write_endpath(out);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cix_planner::{
        CixPlannerConfig, PartCutClass, SheetCutOverrides, plan_sheet_cix_cut,
    };
    use crate::dxf_writer::{DxfScene, DxfVertex};
    use crate::model::{EdgeBanding, GrainDirection};
    use crate::nesting::NestedPartInstance;

    fn make_rect_part(
        part_id: u64,
        name: &str,
        w: f64,
        h: f64,
        entities: Vec<DxfEntity>,
    ) -> NestInputPart {
        NestInputPart {
            part_id,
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
                entities,
            },
        }
    }

    fn place_rect(part_id: u64, name: &str, x: f64, y: f64, w: f64, h: f64) -> NestedPartInstance {
        NestedPartInstance {
            part_id,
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

    #[test]
    fn plinth_uses_ccw_and_longest_final_segment() {
        let inputs = vec![
            make_rect_part(1, "Cokol", 2700.0, 100.0, vec![]),
            make_rect_part(2, "Bok", 1600.0, 600.0, vec![]),
            make_rect_part(3, "Drobnica", 200.0, 200.0, vec![]),
        ];
        let sheet = NestedSheet {
            sheet_index: 0,
            material_group: "18mm".to_string(),
            sheet_length: 2800.0,
            sheet_width: 2070.0,
            trim_mm: 10.0,
            placed: vec![
                place_rect(1, "Cokol", 20.0, 20.0, 2700.0, 100.0),
                place_rect(2, "Bok", 20.0, 140.0, 1600.0, 600.0),
                place_rect(3, "Drobnica", 1650.0, 140.0, 200.0, 200.0),
            ],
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
        };

        let cfg = CixPlannerConfig::default();
        let plan1 = plan_sheet_cix_cut(&sheet, &inputs, &cfg, &SheetCutOverrides::default());
        let plan2 = plan_sheet_cix_cut(&sheet, &inputs, &cfg, &SheetCutOverrides::default());
        assert_eq!(plan1.order, plan2.order, "ILS musi być deterministyczny");

        let plinth = plan1
            .steps
            .iter()
            .find(|s| s.class == PartCutClass::Plinth)
            .expect("Cokół powinien być sklasyfikowany jako Plinth");
        assert_eq!(plinth.lead_in.seg_lengths.len(), 5);
        assert!((plinth.lead_in.seg_lengths[0] - 100.0).abs() < 1e-3);
        assert!((plinth.lead_in.seg_lengths[4] - 2600.0).abs() < 1e-3);
        assert!(polygon_signed_area(&plinth.ccw_contour) > 0.0);
        assert_eq!(plan1.steps.last().unwrap().class, PartCutClass::Anchor);
    }

    #[test]
    fn cix_writer_uses_part_code_id_and_splits_vertical_only_vs_side_drilled_parts() {
        // 1) Front WYŁĄCZNIE z otworami pionowymi (Ø5 przelotowy + Ø35 GW14 + Ø12 nieznany)
        let front_entities = vec![
            DxfEntity::Circle {
                layer: "WIERCENIE".to_string(),
                color_aci: Some(4),
                linetype: None,
                cx: 50.0,
                cy: 50.0,
                radius: 2.5, // Ø5 przelotowe -> WNP-5X30, THR=1, DP=0, ID="FI5_PRZELOT"
            },
            DxfEntity::Circle {
                layer: "WIERCENIE GW14".to_string(),
                color_aci: Some(4),
                linetype: None,
                cx: 150.0,
                cy: 50.0,
                radius: 17.5, // Ø35 GW14 -> PUSZKI_35, THR=0, DP=14, ID="FI35_G14"
            },
            DxfEntity::Circle {
                layer: "WIERCENIE GW10".to_string(),
                color_aci: Some(4),
                linetype: None,
                cx: 200.0,
                cy: 50.0,
                radius: 6.0, // Ø12 -> brak wiertła -> sama GEO + ostrzeżenie
            },
            DxfEntity::ClosedPolyline {
                layer: "NUTOWANIE GN8".to_string(),
                color_aci: Some(5),
                linetype: None,
                vertices: vec![
                    DxfVertex::plain(20.0, 100.0),
                    DxfVertex::plain(300.0, 100.0),
                    DxfVertex::plain(300.0, 110.0),
                    DxfVertex::plain(20.0, 110.0),
                ],
            },
        ];

        // 2) Bok z otworem bocznym WIERCENIE_BOK (idzie na wiertarkę Nanxing) -> pionowy Ø8 tylko jako GEO, BEZ B_GEO!
        let bok_entities = vec![
            DxfEntity::Circle {
                layer: "WIERCENIE".to_string(),
                color_aci: Some(4),
                linetype: None,
                cx: 80.0,
                cy: 80.0,
                radius: 4.0, // Ø8 -> sama GEO (bo formatka ma WIERCENIE_BOK!)
            },
            DxfEntity::Circle {
                layer: "WIERCENIE_BOK".to_string(),
                color_aci: Some(3),
                linetype: None,
                cx: 0.0,
                cy: 50.0,
                radius: 4.0,
            },
        ];

        let inputs = vec![
            make_rect_part(1, "SZ-04-44_Front_500x300", 500.0, 300.0, front_entities),
            make_rect_part(2, "SZ-04-45_Bok_400x300", 400.0, 300.0, bok_entities),
        ];
        let sheet = NestedSheet {
            sheet_index: 0,
            material_group: "18mm".to_string(),
            sheet_length: 1000.0,
            sheet_width: 500.0,
            trim_mm: 10.0,
            placed: vec![
                place_rect(1, "SZ-04-44_Front_500x300", 20.0, 20.0, 500.0, 300.0),
                place_rect(2, "SZ-04-45_Bok_400x300", 540.0, 20.0, 400.0, 300.0),
            ],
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
        };

        let app_cfg = AppConfig::default();
        let planner_cfg = CixPlannerConfig::from_app_config(&app_cfg);
        let plan = plan_sheet_cix_cut(&sheet, &inputs, &planner_cfg, &SheetCutOverrides::default());
        let mut opts = CixExportOptions::from_app_config(&app_cfg);
        opts.export_drills = true;
        opts.export_grooves = true;
        let (cix, summary) = render_sheet_cix(&sheet, &inputs, &plan, &opts);

        // Tylko 2 wiercenia B_GEO (oba z Frontu: Ø5 przelot i Ø35 GW14), Ø8 z Boku NIE dostał B_GEO!
        assert_eq!(summary.drills.len(), 2);
        assert_eq!(summary.ref_geoms.len(), 2); // Ø12 nieznany z Frontu + Ø8 z Boku jako czyste GEO
        assert_eq!(summary.grooves.len(), 1);
        assert_eq!(summary.cutouts.len(), 2);
        assert_eq!(summary.warnings.len(), 1);

        // Nazwy operacji B_GEO: średnica + głębokość/przelot
        assert!(cix.contains("PARAM,NAME=ID,VALUE=\"FI5_PRZELOT\""));
        assert!(cix.contains("PARAM,NAME=ID,VALUE=\"FI35_G14\""));
        assert!(cix.contains("PARAM,NAME=TNM,VALUE=\"WNP-5X30\""));
        assert!(cix.contains("PARAM,NAME=TNM,VALUE=\"PUSZKI_35\""));
        // Nazwy operacji ROUTG: czyste kody formatek!
        assert!(cix.contains("PARAM,NAME=ID,VALUE=\"SZ-04-44\""));
        assert!(cix.contains("PARAM,NAME=ID,VALUE=\"SZ-04-45\""));
        // Rowek CW, rozkrój CCW
        assert!(polygon_signed_area(&summary.grooves[0].cw_points) < 0.0);
        let cutout_loop = &summary.cutouts[0].ccw_path[..summary.cutouts[0].ccw_path.len() - 1];
        assert!(polygon_signed_area(cutout_loop) > 0.0);
    }
}
