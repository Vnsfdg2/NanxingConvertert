//! Natywny generator zestawu naklejek BiessePrint (`.xml` + `.mno` + `StdGrafic/DrwP*.jpg`).
//!
//! Generuje kompletną strukturę folderu `<PROJEKT>\OUT\` bezpośrednio z wyników nestingu
//! `NanxingConvertert` oraz wczytanego pliku `.csv` zamówienia (bez generowania `.bSolid`
//! i bez podglądów arkusza `Sch*.jpg`):
//! - `<PROJEKT>\OUT\<PROJEKT>.xml` (`<PROGETTO>`),
//! - `<PROJEKT>\OUT\<PROJEKT>.mno` (`<NESTING_RESULT>` ze wszystkimi płytami `<FOGLIO>`
//!   oraz wstrzykniętą geometrią DXF do podglądu wektorowego w BiessePrint),
//! - `<PROJEKT>\OUT\StdGrafic\DrwP1.jpg` … `DrwPN.jpg` (rysunek formatki z otworami,
//!   frezami, strzałką słoja i paskami obrzeży w orientacji z `NanxingConvertert`).

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::io::BufWriter;
use std::path::{Path, PathBuf};

use image::codecs::jpeg::JpegEncoder;
use image::{Rgb, RgbImage};

use crate::code_pattern::{detect_batch_code_pattern, normalize_equivalent_code};
use crate::config::AppConfig;
use crate::csv_edges::CsvTableDocument;
use crate::dxf_writer::{DxfEntity, tessellate_dxf_open_polyline, tessellate_dxf_polyline};
use crate::edge_code::{
    EdgeBandOrder, EdgeCodeResult, SegmentEdgeKind, classify_segment,
    default_part_edge_templates, format_edge_code, parse_edge_code_dominance,
};
use crate::model::{EdgeBanding, Point2};
use crate::nesting::{NestInputPart, NestedPartInstance, NestedSheet};

/// Parametry graficzne rysowania pasków obrzeży na obrazkach `DrwP*.jpg`.
#[derive(Debug, Clone, Copy)]
pub struct StickerGraphicParams {
    pub bar_thickness_px: i32,
    pub bar_offset_px: i32,
    pub corner_setback_px: f64,
    pub short_edge_thresh_mm: f64,
    pub margin_px: i32,
    pub drawer_order_dk: bool,
}

impl Default for StickerGraphicParams {
    fn default() -> Self {
        Self {
            bar_thickness_px: 12,
            bar_offset_px: 6,
            corner_setback_px: 32.0,
            short_edge_thresh_mm: 180.0,
            margin_px: 35,
            drawer_order_dk: true,
        }
    }
}

impl StickerGraphicParams {
    pub fn from_config(cfg: &AppConfig) -> Self {
        Self {
            bar_thickness_px: cfg.sticker_bar_thickness_px.clamp(4, 40),
            bar_offset_px: cfg.sticker_bar_offset_px.clamp(0, 30),
            corner_setback_px: cfg.sticker_corner_setback_px.clamp(0.0, 120.0),
            short_edge_thresh_mm: cfg.sticker_short_edge_thresh_mm.clamp(40.0, 600.0),
            margin_px: cfg.sticker_margin_px.clamp(10, 100),
            drawer_order_dk: cfg.sticker_drawer_order_dk,
        }
    }
}

/// Ręczne metadane zlecenia podawane w oknie eksportu, gdy generujemy naklejki bez pliku CSV.
#[derive(Debug, Clone, Default)]
pub struct BiesseManualMeta {
    pub client: String,
    pub order_no: String,
    pub material: String,
}

/// Opcje eksportu zestawu naklejek BiessePrint.
#[derive(Debug, Clone)]
pub struct BiesseLabelExportOptions {
    /// Nazwa projektu / folderu głównego (np. `TEST_ACRON_01`).
    pub project_name: String,
    /// Ścieżka bazowa na dysku maszyny Biesse (np. `C:\WNC\home\d_xnc\p_p\prog\bNest`),
    /// wpisywana do `LabelGraphicsFolderPath` / `<OUTPATH>` w plikach `.mno` i `.xml`.
    pub biesse_base_dir: String,
    /// Nazwa definicji etykiety w Biesse (domyślnie `ACRON_01`).
    pub label_name: String,
    /// Nazwa układu LEdit (domyślnie `ACRON_1`).
    pub layout_name: String,
    /// Szerokość etykiety w mm (domyślnie `100.0`).
    pub label_width_mm: f64,
    /// Wysokość etykiety w mm (domyślnie `80.0`).
    pub label_height_mm: f64,
    /// Metadane używane w trybie bez CSV (lub jako uzupełnienie pustych pól z CSV).
    pub manual_meta: BiesseManualMeta,
    /// Parametry graficzne rysowania pasków obrzeży i szablonów kolejności.
    pub gfx: StickerGraphicParams,
}

impl Default for BiesseLabelExportOptions {
    fn default() -> Self {
        Self {
            project_name: "NESTING".to_string(),
            biesse_base_dir: r"C:\WNC\home\d_xnc\p_p\prog\bNest".to_string(),
            label_name: "ACRON_01".to_string(),
            layout_name: "ACRON_1".to_string(),
            label_width_mm: 100.0,
            label_height_mm: 80.0,
            manual_meta: BiesseManualMeta::default(),
            gfx: StickerGraphicParams::default(),
        }
    }
}

/// Maksymalna długość pola tekstowego na naklejce BiessePrint.
pub const MAX_LABEL_FIELD_LEN: usize = 40;

/// Filtruje pole tekstowe na naklejkę:
/// - zamienia polskie znaki diakrytyczne na podstawowe ASCII (`ą->a`, `ł->l` itd.),
/// - zamienia znaki specjalne na `_` lub spację (zostawia `A-Z`, `a-z`, `0-9`, spację, `-`, `_`, `.`, `:`),
/// - skraca wynik do maksymalnie 40 znaków.
pub fn sanitize_label_field(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_LABEL_FIELD_LEN));
    let mut prev_space = false;
    let mut prev_under = false;

    for ch in raw.trim().chars() {
        let mapped: Option<char> = match ch {
            'ą' => Some('a'),
            'ć' => Some('c'),
            'ę' => Some('e'),
            'ł' => Some('l'),
            'ń' => Some('n'),
            'ó' => Some('o'),
            'ś' => Some('s'),
            'ź' | 'ż' => Some('z'),
            'Ą' => Some('A'),
            'Ć' => Some('C'),
            'Ę' => Some('E'),
            'Ł' => Some('L'),
            'Ń' => Some('N'),
            'Ó' => Some('O'),
            'Ś' => Some('S'),
            'Ź' | 'Ż' => Some('Z'),
            '×' => Some('x'),
            '–' | '—' => Some('-'),
            c if c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | ':') => Some(c),
            '_' => Some('_'),
            c if c.is_whitespace() => Some(' '),
            _ => Some('_'),
        };

        if let Some(c) = mapped {
            if c == ' ' {
                if prev_space || out.is_empty() {
                    continue;
                }
                prev_space = true;
                prev_under = false;
            } else if c == '_' {
                if prev_under {
                    continue;
                }
                prev_under = true;
                prev_space = false;
            } else {
                prev_space = false;
                prev_under = false;
            }
            out.push(c);
            if out.len() >= MAX_LABEL_FIELD_LEN {
                break;
            }
        }
    }

    out.trim_matches(|c: char| c == ' ' || c == '_').to_string()
}

/// Podsumowanie wygenerowanego zestawu naklejek BiessePrint.
#[derive(Debug, Clone)]
pub struct BiesseLabelExportStats {
    pub group_dir: PathBuf,
    pub lbl_xml_path: PathBuf,
    pub out_dir: PathBuf,
    pub mno_path: PathBuf,
    pub xml_path: PathBuf,
    pub graphics_dir: PathBuf,
    pub sheets_count: usize,
    pub parts_count: usize,
    pub unique_drwp_count: usize,
    pub matched_csv_count: usize,
}

#[derive(Debug, Clone, Default)]
struct CsvPartMeta {
    template_name: String,
    lpx: Option<f64>,
    lpy: Option<f64>,
    order_id: String,
    order_no: String,
    material_base: String,
    client: String,
    zakladka: String,
    actual_material: String,
    cabinet_no: String,
    file_name: String,
    edge_top: Option<bool>,
    edge_bottom: Option<bool>,
    edge_left: Option<bool>,
    edge_right: Option<bool>,
    stem_lower: String,
    code_norm: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct DrwpKey {
    part_id: u64,
    reflected: bool,
    csv_row_idx: Option<usize>,
}

struct DrwpEntry<'a> {
    drwp_id: usize,
    part: Option<&'a NestInputPart>,
    reflected: bool,
    length: f64,
    width: f64,
    thickness: f64,
    meta: CsvPartMeta,
    total_qty: usize,
}

struct PlacedForMno<'a> {
    drwp_id: usize,
    inst_num: usize,
    inst: &'a NestedPartInstance,
}

/// Generuje kompletny zestaw naklejek BiessePrint w `<parent_dir>\<project_name>_GROUP\`:
/// - `<project_name>_lbl.xml` (wykaz dla `LPrint` do wklejenia do `progetti`)
/// - `<project_name>\OUT\<project_name>.xml`
/// - `<project_name>\OUT\<project_name>.mno`
/// - `<project_name>\OUT\StdGrafic\DrwP1.jpg` … `DrwPN.jpg`
///
/// Działa zarówno z wczytanym plikiem `.csv` (`Some(path)`), jak i w szybkim trybie
/// bez CSV (`None` — wtedy używa `opts.manual_meta` + nazw i wymiarów formatek).
pub fn export_biesse_labels_package(
    parent_dir: &Path,
    csv_path: Option<&Path>,
    sheets: &[NestedSheet],
    parts_map: &HashMap<u64, NestInputPart>,
    opts: &BiesseLabelExportOptions,
) -> Result<BiesseLabelExportStats, String> {
    if sheets.is_empty() {
        return Err("Brak ułożonych płyt do wygenerowania naklejek BiessePrint".to_string());
    }

    let csv_rows = if let Some(path) = csv_path {
        if !path.exists() {
            return Err(format!(
                "Nie znaleziono pliku CSV zamówienia '{}'",
                path.display()
            ));
        }
        let csv_doc = CsvTableDocument::load_from_file(path)?;
        parse_erp_csv_rows(&csv_doc)
    } else {
        Vec::new()
    };

    let project_name = sanitize_project_name(&opts.project_name);
    let group_folder_name = format!("{project_name}_GROUP");
    let group_dir = parent_dir.join(&group_folder_name);
    let out_dir = group_dir.join(&project_name).join("OUT");
    let graphics_dir = out_dir.join("StdGrafic");
    fs::create_dir_all(&graphics_dir).map_err(|e| {
        format!(
            "Nie można utworzyć folderu wyjściowego '{}': {e}",
            graphics_dir.display()
        )
    })?;

    // Wykryj wzorzec kodów w nazwach formatek z nestingu
    let nest_names: Vec<String> = sheets
        .iter()
        .flat_map(|s| s.placed.iter().map(|i| i.name.clone()))
        .collect();
    let nest_pattern = detect_batch_code_pattern(&nest_names);

    let templates = default_part_edge_templates(opts.gfx.drawer_order_dk);
    let has_project_edge_source = csv_rows.iter().any(|r| {
        !r.zakladka.trim().is_empty()
            || r.edge_top.is_some()
            || r.edge_bottom.is_some()
            || r.edge_left.is_some()
            || r.edge_right.is_some()
    }) || parts_map.values().any(|p| {
        p.edges.active_count() > 0 || p.banded_outline.iter().any(|pt| pt.banded)
    });

    // Zbuduj unikalną listę DrwP1..N oraz przypisania per płyta (z globalnym licznikiem instancji jak w bNest)
    let mut drwp_index: HashMap<DrwpKey, usize> = HashMap::new();
    let mut drwp_entries: Vec<DrwpEntry<'_>> = Vec::new();
    let mut per_sheet_placed: Vec<Vec<PlacedForMno<'_>>> = Vec::with_capacity(sheets.len());
    let mut global_drwp_inst_counter: HashMap<usize, usize> = HashMap::new();
    let mut total_parts = 0usize;
    let mut matched_csv_count = 0usize;

    for sheet in sheets {
        let mut sheet_list = Vec::with_capacity(sheet.placed.len());

        for inst in &sheet.placed {
            total_parts += 1;
            let part = parts_map.get(&inst.part_id);
            let (lpx, lpy, lpz) = if let Some(p) = part {
                (p.length.max(1.0), p.width.max(1.0), p.thickness.max(1.0))
            } else {
                (inst.bbox_w.max(1.0), inst.bbox_h.max(1.0), 18.0)
            };

            let csv_idx = if !csv_rows.is_empty() {
                match_instance_to_csv(inst, lpx, lpy, &nest_pattern, &csv_rows)
            } else {
                None
            };
            if csv_idx.is_some() {
                matched_csv_count += 1;
            }
            let mut meta = csv_idx
                .map(|idx| csv_rows[idx].clone())
                .unwrap_or_else(|| fallback_meta_from_part(inst, part, sheet, &opts.manual_meta));

            // Uzupełnij pełny kod formatki (np. S1_03, SZ-06-12, SZ2-50) w polu CUSTOM_DESCR_9 / MatEdgeL
            let stem_for_code = if !meta.file_name.trim().is_empty() {
                strip_known_ext(&meta.file_name)
            } else {
                strip_known_ext(&inst.name)
            };
            let extracted_full_code = nest_pattern.extract(stem_for_code);
            meta.cabinet_no = resolve_full_part_code(&meta.cabinet_no, &extracted_full_code);

            // Uzupełnij puste pola z manual_meta (przydatne w trybie bez CSV lub przy brakach w CSV)
            if meta.client.trim().is_empty() && !opts.manual_meta.client.trim().is_empty() {
                meta.client = opts.manual_meta.client.trim().to_string();
            }
            if meta.order_no.trim().is_empty() && !opts.manual_meta.order_no.trim().is_empty() {
                meta.order_no = opts.manual_meta.order_no.trim().to_string();
            }
            if meta.actual_material.trim().is_empty() && !opts.manual_meta.material.trim().is_empty() {
                meta.actual_material = opts.manual_meta.material.trim().to_string();
            }
            // Gdy brak Zakladka z CSV -> użyj modułu edge_code (obsługuje skosy 1S/2S, szablony K→D/D→K, BRAK vs 0D0K)
            if meta.zakladka.trim().is_empty() {
                let empty_outline: &[Point2] = &[];
                let outline_ref = part
                    .map(|p| p.banded_outline.as_slice())
                    .unwrap_or(empty_outline);
                let edges_ref = part.map(|p| &p.edges);
                let fallback_e = EdgeBanding::default();
                let ec = format_edge_code(
                    stem_for_code,
                    outline_ref,
                    edges_ref.unwrap_or(&fallback_e),
                    lpx,
                    lpy,
                    has_project_edge_source,
                    &templates,
                );
                meta.zakladka = ec.code;
            }

            let key = DrwpKey {
                part_id: inst.part_id,
                reflected: inst.reflected,
                csv_row_idx: csv_idx,
            };

            let drwp_id = if let Some(&existing_id) = drwp_index.get(&key) {
                drwp_entries[existing_id - 1].total_qty += 1;
                existing_id
            } else {
                let new_id = drwp_entries.len() + 1;
                drwp_index.insert(key, new_id);
                drwp_entries.push(DrwpEntry {
                    drwp_id: new_id,
                    part,
                    reflected: inst.reflected,
                    length: lpx,
                    width: lpy,
                    thickness: lpz,
                    meta,
                    total_qty: 1,
                });
                new_id
            };

            let inst_counter = global_drwp_inst_counter.entry(drwp_id).or_insert(0);
            *inst_counter += 1;
            sheet_list.push(PlacedForMno {
                drwp_id,
                inst_num: *inst_counter,
                inst,
            });
        }
        per_sheet_placed.push(sheet_list);
    }

    // 1. Wyrenderuj grafiki DrwP1.jpg .. DrwPN.jpg w <PROJEKT>_GROUP\<PROJEKT>\OUT\StdGrafic\
    for entry in &drwp_entries {
        let img_path = graphics_dir.join(format!("DrwP{}.jpg", entry.drwp_id));
        render_drwp_jpeg(entry, &opts.gfx, &img_path)?;
    }

    // Ścieżki widziane przez maszynę Biesse (LPrint):
    // Jeśli eksportujemy bezpośrednio na udział sieciowy UNC (\\...), używamy jego dokładnej ścieżki;
    // w przeciwnym razie składamy z konfigurowalnej ścieżki bazowej `biesse_base_dir`.
    let parent_str = parent_dir.to_string_lossy();
    let (biesse_out_path, biesse_graphics_path) = if parent_str.starts_with(r"\\") {
        let out_s = out_dir.to_string_lossy().to_string();
        let gr_s = graphics_dir.to_string_lossy().to_string();
        (out_s, gr_s)
    } else {
        let base_trimmed = opts
            .biesse_base_dir
            .trim()
            .trim_end_matches(['\\', '/']);
        if base_trimmed.is_empty() {
            (
                out_dir.to_string_lossy().to_string(),
                graphics_dir.to_string_lossy().to_string(),
            )
        } else {
            let out_s = format!(r"{base_trimmed}\{group_folder_name}\{project_name}\OUT");
            let gr_s = format!(r"{out_s}\StdGrafic");
            (out_s, gr_s)
        }
    };

    // 2. Zapisz <PROJEKT>_GROUP\<PROJEKT>\OUT\<PROJEKT>.xml (<PROGETTO>)
    let xml_content = build_progetto_xml(
        &project_name,
        &biesse_out_path,
        &biesse_graphics_path,
        opts,
        sheets,
        &drwp_entries,
    );
    let xml_path = out_dir.join(format!("{project_name}.xml"));
    fs::write(&xml_path, xml_content.as_bytes())
        .map_err(|e| format!("Błąd zapisu '{}': {e}", xml_path.display()))?;

    // 3. Zapisz <PROJEKT>_GROUP\<PROJEKT>\OUT\<PROJEKT>.mno (<NESTING_RESULT>)
    let mno_content = build_nesting_result_mno(
        &project_name,
        &biesse_out_path,
        &biesse_graphics_path,
        opts,
        sheets,
        &drwp_entries,
        &per_sheet_placed,
    );
    let mno_path = out_dir.join(format!("{project_name}.mno"));
    fs::write(&mno_path, mno_content.as_bytes())
        .map_err(|e| format!("Błąd zapisu '{}': {e}", mno_path.display()))?;

    // 4. Zapisz <PROJEKT>_GROUP\<PROJEKT>_lbl.xml (<CutList> dla LPrint -> progetti)
    let lbl_xml_content = build_cutlist_lbl_xml(
        &project_name,
        &biesse_graphics_path,
        opts,
        sheets,
        &drwp_entries,
        &per_sheet_placed,
    );
    let lbl_xml_path = group_dir.join(format!("{project_name}_lbl.xml"));
    fs::write(&lbl_xml_path, lbl_xml_content.as_bytes())
        .map_err(|e| format!("Błąd zapisu '{}': {e}", lbl_xml_path.display()))?;

    Ok(BiesseLabelExportStats {
        group_dir,
        lbl_xml_path,
        out_dir,
        mno_path,
        xml_path,
        graphics_dir,
        sheets_count: sheets.len(),
        parts_count: total_parts,
        unique_drwp_count: drwp_entries.len(),
        matched_csv_count,
    })
}

fn sanitize_project_name(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .take(MAX_LABEL_FIELD_LEN)
        .collect();
    let trimmed = cleaned.trim_matches('_');
    if trimmed.is_empty() {
        "NESTING".to_string()
    } else {
        trimmed.to_string()
    }
}

fn strip_known_ext(s: &str) -> &str {
    let trimmed = s.trim();
    for ext in [".dxf", ".DXF", ".step", ".STEP", ".stp", ".STP", ".scx", ".SCX"] {
        if let Some(stem) = trimmed.strip_suffix(ext) {
            return stem;
        }
    }
    trimmed
}

fn find_col(headers: &[String], names: &[&str], fallback: usize) -> usize {
    for target in names {
        for (i, h) in headers.iter().enumerate() {
            if h.trim().eq_ignore_ascii_case(target) {
                return i;
            }
        }
    }
    fallback
}

fn find_col_opt(headers: &[String], names: &[&str]) -> Option<usize> {
    for target in names {
        for (i, h) in headers.iter().enumerate() {
            if h.trim().eq_ignore_ascii_case(target) {
                return Some(i);
            }
        }
    }
    None
}

fn cell_str(row: &[String], idx: usize) -> String {
    row.get(idx).map(|s| s.trim().to_string()).unwrap_or_default()
}

fn parse_pos_f64(raw: &str) -> Option<f64> {
    let cleaned = raw.trim().replace(',', ".");
    if cleaned.is_empty() {
        return None;
    }
    cleaned.parse::<f64>().ok().filter(|v| v.is_finite() && *v > 0.0)
}

fn parse_edge_flag(raw: &str) -> Option<bool> {
    let u = raw.trim().to_ascii_uppercase();
    if u.is_empty() {
        return None;
    }
    Some(!matches!(u.as_str(), "0" | "BRAK" | "FALSE" | "NIE" | "N"))
}

fn parse_erp_csv_rows(doc: &CsvTableDocument) -> Vec<CsvPartMeta> {
    let h = &doc.headers;
    let idx_template = find_col(h, &["Kolumna1", "Szablon", "PartName"], 0);
    let idx_lpx = find_col(h, &["Kolumna2", "LPX", "Dlugosc", "Length"], 1);
    let idx_lpy = find_col(h, &["Kolumna3", "LPY", "Szerokosc", "Width"], 2);
    let idx_desc = find_col(h, &["Kolumna6", "Opis", "Description"], 5);
    let idx_order_id = find_col(h, &["Kolumna13", "ORDER_ID", "Uwagi"], 12);
    let idx_order_no = find_col(h, &["Kolumna14", "Nr_Zlecenia", "CUSTOM_DESCR_3"], 13);
    let idx_mat_base = find_col(h, &["Kolumna17", "Material"], 16);
    let idx_client = find_col(h, &["Kolumna18", "CLIENT", "Klient"], 17);
    let idx_zakladka = find_col(h, &["Zakladka", "Kolumna23", "CUSTOM_DESCR_10"], 22);
    let idx_act_mat = find_col(h, &["Faktyczny_Material", "Kolumna24", "CUSTOM_DESCR_7"], 23);
    let idx_cab = find_col(h, &["Nr_Szafki", "Kolumna25", "CUSTOM_DESCR_9"], 24);
    let idx_fname = find_col(h, &["Nazwa_Pliku", "Plik_DXF", "Kolumna28", "CUSTOM_DESCR_8"], 27);

    let idx_edge_g = find_col_opt(h, &["Obrzeze_Gora", "Obrzeze_F2"]);
    let idx_edge_d = find_col_opt(h, &["Obrzeze_Dol", "Obrzeze_F1"]);
    let idx_edge_l = find_col_opt(h, &["Obrzeze_Lewo", "Obrzeze_F3"]);
    let idx_edge_p = find_col_opt(h, &["Obrzeze_Prawo", "Obrzeze_F4"]);

    let raw_names: Vec<String> = doc
        .rows
        .iter()
        .map(|r| {
            let n = cell_str(r, idx_fname);
            if !n.is_empty() {
                n
            } else {
                cell_str(r, idx_desc)
            }
        })
        .filter(|s| !s.is_empty())
        .collect();
    let csv_pattern = detect_batch_code_pattern(&raw_names);

    let mut out = Vec::with_capacity(doc.rows.len());
    for r in &doc.rows {
        let file_name = cell_str(r, idx_fname);
        let desc = cell_str(r, idx_desc);
        let match_key = if !file_name.is_empty() {
            file_name.as_str()
        } else {
            desc.as_str()
        };
        let stem = strip_known_ext(match_key);
        let stem_lower = stem.to_ascii_lowercase();
        let code_norm = if stem.is_empty() {
            String::new()
        } else {
            normalize_equivalent_code(&csv_pattern.extract(stem))
        };

        out.push(CsvPartMeta {
            template_name: cell_str(r, idx_template),
            lpx: parse_pos_f64(&cell_str(r, idx_lpx)),
            lpy: parse_pos_f64(&cell_str(r, idx_lpy)),
            order_id: cell_str(r, idx_order_id),
            order_no: cell_str(r, idx_order_no),
            material_base: cell_str(r, idx_mat_base),
            client: cell_str(r, idx_client),
            zakladka: cell_str(r, idx_zakladka),
            actual_material: cell_str(r, idx_act_mat),
            cabinet_no: cell_str(r, idx_cab),
            file_name,
            edge_top: idx_edge_g.and_then(|i| parse_edge_flag(&cell_str(r, i))),
            edge_bottom: idx_edge_d.and_then(|i| parse_edge_flag(&cell_str(r, i))),
            edge_left: idx_edge_l.and_then(|i| parse_edge_flag(&cell_str(r, i))),
            edge_right: idx_edge_p.and_then(|i| parse_edge_flag(&cell_str(r, i))),
            stem_lower,
            code_norm,
        });
    }
    out
}

fn dims_close(a1: f64, a2: f64, b1: f64, b2: f64, tol: f64) -> bool {
    let (amin, amax) = (a1.min(a2), a1.max(a2));
    let (bmin, bmax) = (b1.min(b2), b1.max(b2));
    (amin - bmin).abs() <= tol && (amax - bmax).abs() <= tol
}

fn match_instance_to_csv(
    inst: &NestedPartInstance,
    lpx: f64,
    lpy: f64,
    nest_pattern: &crate::code_pattern::BatchCodePattern,
    csv_rows: &[CsvPartMeta],
) -> Option<usize> {
    let stem = strip_known_ext(inst.name.trim());
    let stem_lower = stem.to_ascii_lowercase();
    let code_norm = normalize_equivalent_code(&nest_pattern.extract(stem));

    let row_dims_ok = |row: &CsvPartMeta| -> bool {
        match (row.lpx, row.lpy) {
            (Some(rl), Some(rw)) => dims_close(lpx, lpy, rl, rw, 2.5),
            _ => true,
        }
    };

    // 1. Dokładne dopasowanie nazwy pliku + wymiarów
    if let Some((idx, _)) = csv_rows
        .iter()
        .enumerate()
        .find(|(_, r)| !r.stem_lower.is_empty() && r.stem_lower == stem_lower && row_dims_ok(r))
    {
        return Some(idx);
    }

    // 2. Dopasowanie znormalizowanego kodu (np. SZ-01-08 == S1_08) + wymiarów
    if !code_norm.is_empty() {
        if let Some((idx, _)) = csv_rows
            .iter()
            .enumerate()
            .find(|(_, r)| !r.code_norm.is_empty() && r.code_norm == code_norm && row_dims_ok(r))
        {
            return Some(idx);
        }
    }

    // 3. Zawieranie nazwy + wymiarów
    if let Some((idx, _)) = csv_rows.iter().enumerate().find(|(_, r)| {
        !r.stem_lower.is_empty()
            && (stem_lower.contains(&r.stem_lower) || r.stem_lower.contains(&stem_lower))
            && row_dims_ok(r)
    }) {
        return Some(idx);
    }

    // 4. Fallback bez weryfikacji wymiarów (gdy formatka ma np. naddatek lub skos)
    if !code_norm.is_empty() {
        if let Some((idx, _)) = csv_rows
            .iter()
            .enumerate()
            .find(|(_, r)| !r.code_norm.is_empty() && r.code_norm == code_norm)
        {
            return Some(idx);
        }
    }

    None
}

fn fallback_meta_from_part(
    inst: &NestedPartInstance,
    part: Option<&NestInputPart>,
    sheet: &NestedSheet,
    manual: &BiesseManualMeta,
) -> CsvPartMeta {
    let mat = if !manual.material.trim().is_empty() {
        manual.material.trim().to_string()
    } else {
        part.map(|p| p.material_group.clone())
            .unwrap_or_else(|| sheet.material_group.clone())
    };
    let mat_base = if mat.to_ascii_uppercase().contains("MDF") {
        "MDF".to_string()
    } else {
        "WIOROWA".to_string()
    };
    CsvPartMeta {
        template_name: "FORMATKA_WIOR".to_string(),
        material_base: mat_base,
        client: manual.client.trim().to_string(),
        order_no: manual.order_no.trim().to_string(),
        actual_material: mat,
        file_name: strip_known_ext(&inst.name).to_string(),
        ..Default::default()
    }
}

/// Zwraca pełny kod formatki (np. `S1_03`, `SZ-06-12`, `SZ2-50`) do pola `CUSTOM_DESCR_9` / `MatEdgeL`.
/// Jeśli `extracted` zawiera pełny kod (np. zawiera separator `_`/`-` lub 2 grupy cyfr), ma pierwszeństwo
/// nad skróconym numerem szafki z CSV (`S1`, `SZ1`).
fn resolve_full_part_code(csv_cabinet: &str, extracted: &str) -> String {
    let ex = extracted.trim();
    let cv = csv_cabinet.trim();
    let ex_has_sep = ex.contains('_') || ex.contains('-');
    let cv_has_sep = cv.contains('_') || cv.contains('-');
    if !ex.is_empty() && (ex_has_sep || cv.is_empty() || (!cv_has_sep && ex.len() > cv.len())) {
        ex.to_string()
    } else if !cv.is_empty() {
        cv.to_string()
    } else {
        ex.to_string()
    }
}

// ============================================================================
//  RENDEROWANIE GRAFIK DrwP*.jpg (ORIENTACJA OBRZEŻY Z NANXING CONVERTERA)
// ============================================================================

#[derive(Debug, Clone, Copy, Default)]
struct FourEdges {
    top: bool,    // Góra  (Face 2 w NanxingConvertert, Y = Width)
    bottom: bool, // Dół   (Face 1 w NanxingConvertert, Y = 0)
    left: bool,   // Lewo  (Face 3 w NanxingConvertert, X = 0)
    right: bool,  // Prawo (Face 4 w NanxingConvertert, X = Length)
}

fn resolve_edges_for_drwp(
    part_edges: EdgeBanding,
    meta: &CsvPartMeta,
    w: f64,
    h: f64,
    reflected: bool,
) -> (FourEdges, String) {
    let zak_raw = meta.zakladka.trim().to_ascii_uppercase();
    let (zak_clean, edge_rot_180) = if let Some(stripped) = zak_raw.strip_suffix('*') {
        (stripped.trim().to_string(), true)
    } else {
        (zak_raw.clone(), false)
    };

    let mut edges = if part_edges.active_count() > 0 {
        // Bezpośrednia orientacja z NanxingConvertert: F2=Góra, F1=Dół, F3=Lewo, F4=Prawo
        FourEdges {
            top: part_edges.face2_top > 0.01,
            bottom: part_edges.face1_bottom > 0.01,
            left: part_edges.face3_left > 0.01,
            right: part_edges.face4_right > 0.01,
        }
    } else if meta.edge_top.is_some()
        || meta.edge_bottom.is_some()
        || meta.edge_left.is_some()
        || meta.edge_right.is_some()
    {
        FourEdges {
            top: meta.edge_top.unwrap_or(false),
            bottom: meta.edge_bottom.unwrap_or(false),
            left: meta.edge_left.unwrap_or(false),
            right: meta.edge_right.unwrap_or(false),
        }
    } else if !zak_clean.is_empty() {
        decode_zakladka_to_edges(&zak_clean, w, h)
    } else {
        FourEdges::default()
    };

    if edge_rot_180 && part_edges.active_count() == 0 {
        edges = FourEdges {
            top: edges.bottom,
            bottom: edges.top,
            left: edges.right,
            right: edges.left,
        };
    }

    if reflected {
        std::mem::swap(&mut edges.left, &mut edges.right);
    }

    (edges, zak_clean)
}

fn decode_zakladka_to_edges(zak: &str, w: f64, h: f64) -> FourEdges {
    let mut cnt_d = 0usize;
    let mut cnt_k = 0usize;
    let chars: Vec<char> = zak.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_ascii_digit() {
            let start = i;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            let num: usize = zak[start..i].parse().unwrap_or(1);
            while i < chars.len() && chars[i].is_whitespace() {
                i += 1;
            }
            if i < chars.len() {
                match chars[i] {
                    'D' => cnt_d = num,
                    'K' => cnt_k = num,
                    _ => {}
                }
                i += 1;
            }
        } else {
            i += 1;
        }
    }

    let d_top = cnt_d >= 2;
    let d_bot = cnt_d >= 1;
    let k_left = cnt_k >= 1;
    let k_right = cnt_k >= 2;

    if w >= h {
        FourEdges {
            top: d_top,
            bottom: d_bot,
            left: k_left,
            right: k_right,
        }
    } else {
        FourEdges {
            top: k_left,
            bottom: k_right,
            left: d_bot,
            right: d_top,
        }
    }
}

fn calc_effective_setback(edge_len: f64, base_setback: f64, threshold: f64) -> i32 {
    if edge_len >= threshold {
        return base_setback.round() as i32;
    }
    let ratio = (edge_len / threshold).clamp(0.0, 1.0);
    (base_setback * ratio).round().max(4.0) as i32
}

/// Renderuje na żywo podgląd grafiki `DrwP` w pamięci (RGB) wraz z wyliczonym kodem obrzeży
/// — używane w okienku podglądu z menu `…` w lewym panelu Nestingu.
pub fn render_part_sticker_preview_rgb(
    part: &NestInputPart,
    has_edge_source: bool,
    gfx: &StickerGraphicParams,
) -> (RgbImage, EdgeCodeResult) {
    let templates = default_part_edge_templates(gfx.drawer_order_dk);
    let ec = format_edge_code(
        strip_known_ext(&part.name),
        &part.banded_outline,
        &part.edges,
        part.length,
        part.width,
        has_edge_source,
        &templates,
    );
    let meta = CsvPartMeta {
        zakladka: ec.code.clone(),
        file_name: strip_known_ext(&part.name).to_string(),
        ..Default::default()
    };
    let entry = DrwpEntry {
        drwp_id: 1,
        part: Some(part),
        reflected: false,
        length: part.length.max(10.0),
        width: part.width.max(10.0),
        thickness: part.thickness.max(1.0),
        meta,
        total_qty: part.quantity.max(1),
    };
    let img = render_drwp_image(&entry, gfx);
    (img, ec)
}

fn render_drwp_jpeg(
    entry: &DrwpEntry<'_>,
    gfx: &StickerGraphicParams,
    out_path: &Path,
) -> Result<(), String> {
    let img = render_drwp_image(entry, gfx);
    let file = fs::File::create(out_path)
        .map_err(|e| format!("Nie można utworzyć '{}': {e}", out_path.display()))?;
    let mut writer = BufWriter::new(file);
    let mut enc = JpegEncoder::new_with_quality(&mut writer, 95);
    enc.encode(
        img.as_raw(),
        img.width(),
        img.height(),
        image::ExtendedColorType::Rgb8,
    )
    .map_err(|e| format!("Błąd kodowania JPEG '{}': {e}", out_path.display()))?;
    Ok(())
}

fn render_drwp_image(entry: &DrwpEntry<'_>, gfx: &StickerGraphicParams) -> RgbImage {
    let w = entry.length.max(10.0);
    let h = entry.width.max(10.0);

    // Skalowanie do sensownego rozmiaru pikseli (1 px = 1 mm dla typowych formatek,
    // ograniczenie do 2200 px po dłuższym boku żeby obrazki nie były gigantyczne)
    let max_dim = w.max(h);
    let scale = if max_dim > 2200.0 {
        2200.0 / max_dim
    } else {
        1.0
    };

    let pw = (w * scale).round().max(20.0) as i32;
    let ph = (h * scale).round().max(20.0) as i32;
    let margin: i32 = gfx.margin_px.clamp(10, 100);

    let min_dim = w.min(h);
    let (bar_th, bar_offset): (i32, i32) = if min_dim < 60.0 {
        (
            ((gfx.bar_thickness_px as f64) * 0.75).round().max(4.0) as i32,
            ((gfx.bar_offset_px as f64) * 0.75).round().max(2.0) as i32,
        )
    } else {
        (gfx.bar_thickness_px.max(4), gfx.bar_offset_px.max(0))
    };
    let base_corner_setback = gfx.corner_setback_px.max(0.0) * scale;
    let short_edge_thresh = gfx.short_edge_thresh_mm.max(40.0);

    let img_w = (pw + 2 * margin) as u32;
    let img_h = (ph + 2 * margin) as u32;
    let mut img = RgbImage::from_pixel(img_w, img_h, Rgb([255, 255, 255]));
    let black = Rgb([0, 0, 0]);

    let px0 = margin;
    let py0 = margin;
    let px1 = margin + pw;
    let py1 = margin + ph;

    let map_pt_f = |x: f64, y: f64| -> (f64, f64) {
        let lx = if entry.reflected { w - x } else { x };
        let ix = px0 as f64 + lx * scale;
        let iy = py0 as f64 + (h - y) * scale;
        (ix, iy)
    };
    let map_pt = |x: f64, y: f64| -> (i32, i32) {
        let (fx, fy) = map_pt_f(x, y);
        (fx.round() as i32, fy.round() as i32)
    };

    // 1. Kontur zewnętrzny i geometria wewnętrzna ze sceny DXF
    if let Some(part) = entry.part {
        let mut drew_outline = false;
        for ent in &part.scene.entities {
            let lyr = ent.layer().trim().to_ascii_uppercase();
            if lyr == "GABARYT" {
                continue;
            }
            let is_outline = lyr.contains("ROZKROJ") || lyr.contains("KONTUR") || lyr == "OUTLINE";
            if is_outline {
                drew_outline = true;
            }
            match ent {
                DxfEntity::ClosedPolyline { vertices, .. } => {
                    let pts = tessellate_dxf_polyline(vertices, 16.0);
                    if pts.len() >= 2 {
                        for k in 0..pts.len() {
                            let a = map_pt(pts[k][0], pts[k][1]);
                            let b = map_pt(pts[(k + 1) % pts.len()][0], pts[(k + 1) % pts.len()][1]);
                            draw_thick_line(&mut img, a.0, a.1, b.0, b.1, 2, black);
                        }
                    }
                }
                DxfEntity::OpenPolyline { vertices, .. } => {
                    let pts = tessellate_dxf_open_polyline(vertices, 16.0);
                    for pair in pts.windows(2) {
                        let a = map_pt(pair[0][0], pair[0][1]);
                        let b = map_pt(pair[1][0], pair[1][1]);
                        draw_thick_line(&mut img, a.0, a.1, b.0, b.1, 2, black);
                    }
                }
                DxfEntity::Circle { cx, cy, radius, .. } => {
                    let c = map_pt(*cx, *cy);
                    let r_px = (*radius * scale).round().max(2.0) as i32;
                    draw_circle_outline(&mut img, c.0, c.1, r_px, 2, black);
                }
            }
        }
        if !drew_outline {
            if part.outer_contour.len() >= 3 {
                for k in 0..part.outer_contour.len() {
                    let p0 = part.outer_contour[k];
                    let p1 = part.outer_contour[(k + 1) % part.outer_contour.len()];
                    let a = map_pt(p0[0], p0[1]);
                    let b = map_pt(p1[0], p1[1]);
                    draw_thick_line(&mut img, a.0, a.1, b.0, b.1, 2, black);
                }
            } else {
                draw_rect_outline(&mut img, px0, py0, px1, py1, 2, black);
            }
        }
    } else {
        draw_rect_outline(&mut img, px0, py0, px1, py1, 2, black);
    }

    // 2. Paski obrzeży:
    // Jeśli formatka ma pełny kontur `banded_outline` ze STEP (w tym skosy, 5. bok, łuki) -> rysuj wektorowo!
    let has_poly_banded = entry
        .part
        .is_some_and(|p| p.banded_outline.len() >= 3 && p.banded_outline.iter().any(|pt| pt.banded));

    let dom_order = parse_edge_code_dominance(&entry.meta.zakladka, EdgeBandOrder::ShortThenLong);

    if has_poly_banded {
        if let Some(part) = entry.part {
            draw_polygon_edge_bars(
                &mut img,
                &part.banded_outline,
                w,
                h,
                entry.reflected,
                dom_order,
                bar_th as f64,
                bar_offset as f64,
                base_corner_setback,
                short_edge_thresh,
                &map_pt_f,
                black,
            );
        }
        return img;
    }

    // Fallback 4-krawędziowy (dla formatek DXF bez STEP lub z ręcznego CSV)
    let part_edges = entry.part.map(|p| p.edges.clone()).unwrap_or_default();
    let (edges, _zakladka) = resolve_edges_for_drwp(part_edges, &entry.meta, w, h, entry.reflected);

    let (dom_tb, dom_lr) = match dom_order {
        EdgeBandOrder::ShortThenLong => {
            if w >= h {
                (true, false)
            } else {
                (false, true)
            }
        }
        EdgeBandOrder::LongThenShort => {
            if w >= h {
                (false, true)
            } else {
                (true, false)
            }
        }
    };

    let ext = bar_th + bar_offset;
    let setback_tb = calc_effective_setback(w, base_corner_setback, short_edge_thresh);
    let setback_lr = calc_effective_setback(h, base_corner_setback, short_edge_thresh);

    // GÓRA (Face 2 w NanxingConvertert -> Y = Width -> py0)
    if edges.top {
        let gy1 = py0 - bar_offset;
        let gy0 = gy1 - bar_th;
        let (gx0, gx1) = if dom_tb {
            (
                px0 - if edges.left { ext } else { 0 },
                px1 + if edges.right { ext } else { 0 },
            )
        } else {
            (
                px0 + if edges.left { setback_tb } else { 0 },
                px1 - if edges.right { setback_tb } else { 0 },
            )
        };
        if gx1 > gx0 {
            fill_rect(&mut img, gx0, gy0, gx1, gy1, black);
        }
    }

    // DÓŁ (Face 1 w NanxingConvertert -> Y = 0 -> py1)
    if edges.bottom {
        let dy0 = py1 + bar_offset;
        let dy1 = dy0 + bar_th;
        let (dx0, dx1) = if dom_tb {
            (
                px0 - if edges.left { ext } else { 0 },
                px1 + if edges.right { ext } else { 0 },
            )
        } else {
            (
                px0 + if edges.left { setback_tb } else { 0 },
                px1 - if edges.right { setback_tb } else { 0 },
            )
        };
        if dx1 > dx0 {
            fill_rect(&mut img, dx0, dy0, dx1, dy1, black);
        }
    }

    // LEWO (Face 3 w NanxingConvertert -> X = 0 -> px0)
    if edges.left {
        let lx1 = px0 - bar_offset;
        let lx0 = lx1 - bar_th;
        let (ly0, ly1) = if dom_lr {
            (
                py0 - if edges.top { ext } else { 0 },
                py1 + if edges.bottom { ext } else { 0 },
            )
        } else {
            (
                py0 + if edges.top { setback_lr } else { 0 },
                py1 - if edges.bottom { setback_lr } else { 0 },
            )
        };
        if ly1 > ly0 {
            fill_rect(&mut img, lx0, ly0, lx1, ly1, black);
        }
    }

    // PRAWO (Face 4 w NanxingConvertert -> X = Length -> px1)
    if edges.right {
        let rx0 = px1 + bar_offset;
        let rx1 = rx0 + bar_th;
        let (ry0, ry1) = if dom_lr {
            (
                py0 - if edges.top { ext } else { 0 },
                py1 + if edges.bottom { ext } else { 0 },
            )
        } else {
            (
                py0 + if edges.top { setback_lr } else { 0 },
                py1 - if edges.bottom { setback_lr } else { 0 },
            )
        };
        if ry1 > ry0 {
            fill_rect(&mut img, rx0, ry0, rx1, ry1, black);
        }
    }

    img
}

/// Rysuje wektorowe, pełne czarne paski obrzeży równolegle do KAŻDEGO oklejonego odcinka
/// wielokąta (`Point2::banded == true`) — działa dla boków prostych, skośnych (`S`) oraz łuków,
/// z zakładką narożników sterowaną przez `dom_order` (`K→D` vs `D→K`).
#[allow(clippy::too_many_arguments)]
fn draw_polygon_edge_bars<F>(
    img: &mut RgbImage,
    outline: &[Point2],
    w: f64,
    h: f64,
    reflected: bool,
    dom_order: EdgeBandOrder,
    bar_th: f64,
    bar_offset: f64,
    base_corner_setback: f64,
    short_edge_thresh: f64,
    map_pt_f: &F,
    color: Rgb<u8>,
) where
    F: Fn(f64, f64) -> (f64, f64),
{
    let n = outline.len();
    if n < 3 {
        return;
    }

    // Wyznacz orientację pętli w przestrzeni pikseli (Y w dół!) za pomocą pola ze znakiem
    let pix_pts: Vec<(f64, f64)> = outline.iter().map(|p| map_pt_f(p.x, p.y)).collect();
    let mut area2 = 0.0_f64;
    for i in 0..n {
        let (x0, y0) = pix_pts[i];
        let (x1, y1) = pix_pts[(i + 1) % n];
        area2 += x0 * y1 - x1 * y0;
    }
    // W układzie Y-w-dół: area2 > 0 oznacza kolejność CW (na zewnątrz po LEWEJ stronie wektora A->B, czyli (dy, -dx)),
    // a area2 < 0 oznacza CCW (na zewnątrz po PRAWEJ stronie wektora A->B, czyli (-dy, dx)).
    let out_sign = if area2 >= 0.0 { 1.0 } else { -1.0 };
    let _ = reflected;

    let ext = bar_th + bar_offset;

    for i in 0..n {
        let a = outline[i];
        if !a.banded {
            continue;
        }
        let b = outline[(i + 1) % n];
        let seg_len_mm = (b.x - a.x).hypot(b.y - a.y);
        if seg_len_mm < 1.0 {
            continue;
        }

        let kind = classify_segment(a, b, w, h);
        let is_dominant = match (dom_order, kind) {
            (EdgeBandOrder::ShortThenLong, SegmentEdgeKind::Long) => true,
            (EdgeBandOrder::LongThenShort, SegmentEdgeKind::Short) => true,
            _ => false,
        };

        let prev_banded = outline[(i + n - 1) % n].banded;
        let next_banded = outline[(i + 1) % n].banded;

        let setback = calc_effective_setback(seg_len_mm, base_corner_setback, short_edge_thresh) as f64;
        let start_delta = if prev_banded {
            if is_dominant { -ext } else { setback }
        } else {
            0.0
        };
        let end_delta = if next_banded {
            if is_dominant { ext } else { -setback }
        } else {
            0.0
        };

        let (ax, ay) = pix_pts[i];
        let (bx, by) = pix_pts[(i + 1) % n];
        let dx = bx - ax;
        let dy = by - ay;
        let len_px = dx.hypot(dy);
        if len_px < 1.0 {
            continue;
        }
        let ux = dx / len_px;
        let uy = dy / len_px;
        let nx = out_sign * uy;
        let ny = out_sign * (-ux);

        // Zabezpieczenie przed odwróceniem odcinka przy bardzo krótkim boku
        let max_trim = (len_px * 0.42).max(0.0);
        let s_shift = start_delta.clamp(-ext, max_trim);
        let e_shift = end_delta.clamp(-max_trim, ext);

        let sx = ax + ux * s_shift;
        let sy = ay + uy * s_shift;
        let ex = bx + ux * e_shift;
        let ey = by + uy * e_shift;

        let p0 = (sx + nx * bar_offset, sy + ny * bar_offset);
        let p1 = (ex + nx * bar_offset, ey + ny * bar_offset);
        let p2 = (ex + nx * (bar_offset + bar_th), ey + ny * (bar_offset + bar_th));
        let p3 = (sx + nx * (bar_offset + bar_th), sy + ny * (bar_offset + bar_th));

        fill_convex_quad(img, [p0, p1, p2, p3], color);
    }
}

/// Wypełnia dowolny wypukły czworokąt (np. równoległy pasek obrzeża na boku skośnym) w `RgbImage`.
fn fill_convex_quad(img: &mut RgbImage, quad: [(f64, f64); 4], color: Rgb<u8>) {
    let min_x = quad
        .iter()
        .map(|p| p.0)
        .fold(f64::INFINITY, f64::min)
        .floor()
        .max(0.0) as i32;
    let max_x = quad
        .iter()
        .map(|p| p.0)
        .fold(f64::NEG_INFINITY, f64::max)
        .ceil()
        .min(img.width() as f64 - 1.0) as i32;
    let min_y = quad
        .iter()
        .map(|p| p.1)
        .fold(f64::INFINITY, f64::min)
        .floor()
        .max(0.0) as i32;
    let max_y = quad
        .iter()
        .map(|p| p.1)
        .fold(f64::NEG_INFINITY, f64::max)
        .ceil()
        .min(img.height() as f64 - 1.0) as i32;

    if min_x > max_x || min_y > max_y {
        return;
    }

    for y in min_y..=max_y {
        let py = y as f64 + 0.5;
        for x in min_x..=max_x {
            let px = x as f64 + 0.5;
            let mut pos = false;
            let mut neg = false;
            for k in 0..4 {
                let (x0, y0) = quad[k];
                let (x1, y1) = quad[(k + 1) % 4];
                let cross = (x1 - x0) * (py - y0) - (y1 - y0) * (px - x0);
                if cross > 1e-6 {
                    pos = true;
                } else if cross < -1e-6 {
                    neg = true;
                }
            }
            if !(pos && neg) {
                img.put_pixel(x as u32, y as u32, color);
            }
        }
    }
}

fn put_px(img: &mut RgbImage, x: i32, y: i32, color: Rgb<u8>) {
    if x >= 0 && y >= 0 && (x as u32) < img.width() && (y as u32) < img.height() {
        img.put_pixel(x as u32, y as u32, color);
    }
}

fn fill_rect(img: &mut RgbImage, x0: i32, y0: i32, x1: i32, y1: i32, color: Rgb<u8>) {
    let lx = x0.min(x1).max(0);
    let rx = x0.max(x1).min(img.width() as i32 - 1);
    let ty = y0.min(y1).max(0);
    let by = y0.max(y1).min(img.height() as i32 - 1);
    for y in ty..=by {
        for x in lx..=rx {
            img.put_pixel(x as u32, y as u32, color);
        }
    }
}

fn draw_rect_outline(
    img: &mut RgbImage,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    thickness: i32,
    color: Rgb<u8>,
) {
    draw_thick_line(img, x0, y0, x1, y0, thickness, color);
    draw_thick_line(img, x1, y0, x1, y1, thickness, color);
    draw_thick_line(img, x1, y1, x0, y1, thickness, color);
    draw_thick_line(img, x0, y1, x0, y0, thickness, color);
}

fn draw_thick_line(
    img: &mut RgbImage,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    thickness: i32,
    color: Rgb<u8>,
) {
    let dx = (x1 - x0).abs();
    let dy = (y1 - y0).abs();
    let steps = dx.max(dy).max(1);
    let r = (thickness - 1).max(0) / 2;
    for i in 0..=steps {
        let t = i as f64 / steps as f64;
        let cx = (x0 as f64 + (x1 - x0) as f64 * t).round() as i32;
        let cy = (y0 as f64 + (y1 - y0) as f64 * t).round() as i32;
        for oy in -r..=r {
            for ox in -r..=r {
                put_px(img, cx + ox, cy + oy, color);
            }
        }
    }
}

fn draw_circle_outline(
    img: &mut RgbImage,
    cx: i32,
    cy: i32,
    radius: i32,
    thickness: i32,
    color: Rgb<u8>,
) {
    let segs = ((radius as f64 * 2.0 * std::f64::consts::PI) / 3.0)
        .ceil()
        .clamp(16.0, 128.0) as usize;
    let mut prev: Option<(i32, i32)> = None;
    for i in 0..=segs {
        let a = (i as f64 / segs as f64) * 2.0 * std::f64::consts::PI;
        let px = cx + (radius as f64 * a.cos()).round() as i32;
        let py = cy + (radius as f64 * a.sin()).round() as i32;
        if let Some((x0, y0)) = prev {
            draw_thick_line(img, x0, y0, px, py, thickness, color);
        }
        prev = Some((px, py));
    }
}

// ============================================================================
//  GENEROWANIE PLIKÓW XML (<PROGETTO>) ORAZ MNO (<NESTING_RESULT>)
// ============================================================================

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

fn fmt_coord(v: f64) -> String {
    let v = if v.abs() < 1e-6 { 0.0 } else { v };
    if (v - v.round()).abs() < 1e-5 {
        format!("{}", v.round() as i64)
    } else {
        let s = format!("{v:.4}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

fn write_labeling_block(
    out: &mut String,
    indent: &str,
    opts: &BiesseLabelExportOptions,
    biesse_out_path: &str,
    biesse_graphics_path: &str,
) {
    let hx = fmt_coord(opts.label_width_mm * 0.5);
    let hy = fmt_coord(opts.label_height_mm * 0.5);
    let _ = writeln!(out, "{indent}<Labeling Mode=\"Manual\">");
    let _ = writeln!(
        out,
        "{indent}  <Label LabelName=\"{}\" LayoutName=\"{}\">",
        xml_escape(&opts.label_name),
        xml_escape(&opts.layout_name)
    );
    let _ = writeln!(out, "{indent}    <DRW>");
    let _ = writeln!(out, "{indent}      <GeometryContainer Consider=\"Now\">");
    let _ = writeln!(
        out,
        "{indent}        <Original minX=\"-{hx}\" maxX=\"{hx}\" minY=\"-{hy}\" maxY=\"{hy}\">"
    );
    let _ = writeln!(
        out,
        "{indent}          <LINE xs=\"-{hx}\" ys=\"-{hy}\" xe=\"-{hx}\" ye=\"{hy}\" th=\"0\" />"
    );
    let _ = writeln!(
        out,
        "{indent}          <LINE xs=\"-{hx}\" ys=\"{hy}\" xe=\"{hx}\" ye=\"{hy}\" th=\"0\" />"
    );
    let _ = writeln!(
        out,
        "{indent}          <LINE xs=\"{hx}\" ys=\"{hy}\" xe=\"{hx}\" ye=\"-{hy}\" th=\"0\" />"
    );
    let _ = writeln!(
        out,
        "{indent}          <LINE xs=\"{hx}\" ys=\"-{hy}\" xe=\"-{hx}\" ye=\"-{hy}\" th=\"0\" />"
    );
    let _ = writeln!(out, "{indent}        </Original>");
    let _ = writeln!(out, "{indent}      </GeometryContainer>");
    let _ = writeln!(out, "{indent}    </DRW>");
    let _ = writeln!(out, "{indent}  </Label>");
    let _ = writeln!(
        out,
        "{indent}  <Placement Mode=\"Percentage\" LockOnX=\"False\" LockOnY=\"False\" StartingRotation=\"0\" RotativeStep=\"90\" OnFailureChangeRotation=\"True\" OnFailureNoApply=\"False\">"
    );
    let _ = writeln!(
        out,
        "{indent}    <PercentageMode PercentOnX=\"50\" PercentOnY=\"50\" />"
    );
    let _ = writeln!(
        out,
        "{indent}    <StartingPointMode StartingX=\"0\" StartingY=\"0\" StartingRefCorner=\"BottomLeft\" />"
    );
    let _ = writeln!(out, "{indent}  </Placement>");
    let _ = writeln!(
        out,
        "{indent}  <LabelingWorkList CustomInfoNameForCaptions=\"CLIENT\" CleanPreviousGraphics=\"True\" LabelWorkListFreeName=\"False\" LabelGraphicsFolderPath=\"{}\" LabelGraphicsSubFolderName=\"\" LabelWorkListTargetFolderPath=\"{}\" />",
        xml_escape(biesse_graphics_path),
        xml_escape(biesse_out_path)
    );
    let _ = writeln!(out, "{indent}</Labeling>");
}

fn write_custom_info_xml(out: &mut String, meta: &CsvPartMeta, inline: bool) {
    let tmpl = if meta.template_name.is_empty() {
        "FORMATKA_WIOR"
    } else {
        meta.template_name.as_str()
    };
    let pairs = [
        ("CLIENT", sanitize_label_field(&meta.client)),
        ("ORDER_ID", sanitize_label_field(&meta.order_id)),
        ("CUSTOM_DESCR_4", sanitize_label_field(tmpl)),
        ("CUSTOM_DESCR_3", sanitize_label_field(&meta.order_no)),
        ("CUSTOM_DESCR_5", String::new()),
        ("CUSTOM_DESCR_7", sanitize_label_field(&meta.actual_material)),
        ("CUSTOM_DESCR_8", sanitize_label_field(&meta.file_name)),
        ("CUSTOM_DESCR_9", sanitize_label_field(&meta.cabinet_no)),
        ("CUSTOM_DESCR_10", sanitize_label_field(&meta.zakladka)),
    ];
    if inline {
        out.push_str("<INFO>");
        for (k, v) in &pairs {
            let _ = write!(
                out,
                "<CUSTOM_INFO name=\"{}\" value=\"{}\" />",
                k,
                xml_escape(v)
            );
        }
        out.push_str("</INFO>");
    } else {
        out.push_str("    <INFO>\r\n");
        for (k, v) in &pairs {
            let _ = write!(
                out,
                "      <CUSTOM_INFO name=\"{}\" value=\"{}\" />\r\n",
                k,
                xml_escape(v)
            );
        }
        out.push_str("    </INFO>\r\n");
    }
}

fn write_part_outer_drw(out: &mut String, entry: &DrwpEntry<'_>, include_internals: bool) {
    let w = entry.length;
    let h = entry.width;
    let pts: Vec<[f64; 2]> = if let Some(part) = entry.part {
        if part.outer_contour.len() >= 3 {
            part.outer_contour
                .iter()
                .map(|&[x, y]| [if entry.reflected { w - x } else { x }, y])
                .collect()
        } else {
            vec![[0.0, h], [0.0, 0.0], [w, 0.0], [w, h]]
        }
    } else {
        vec![[0.0, h], [0.0, 0.0], [w, 0.0], [w, h]]
    };

    let (min_x, max_x, min_y, max_y) = pts.iter().fold(
        (f64::INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::NEG_INFINITY),
        |(mnx, mxx, mny, mxy), &[x, y]| (mnx.min(x), mxx.max(x), mny.min(y), mxy.max(y)),
    );

    out.push_str("<DRW><GeometryContainer Consider=\"Now\">");
    let _ = write!(
        out,
        "<Original minX=\"{}\" maxX=\"{}\" minY=\"{}\" maxY=\"{}\">",
        fmt_coord(min_x),
        fmt_coord(max_x),
        fmt_coord(min_y),
        fmt_coord(max_y)
    );
    if include_internals && !pts.is_empty() {
        let _ = write!(
            out,
            "<POINT x=\"{}\" y=\"{}\" th=\"0\" />",
            fmt_coord(pts[0][0]),
            fmt_coord(pts[0][1])
        );
    }
    for k in 0..pts.len() {
        let a = pts[k];
        let b = pts[(k + 1) % pts.len()];
        let _ = write!(
            out,
            "<LINE xs=\"{}\" ys=\"{}\" xe=\"{}\" ye=\"{}\" th=\"0\" />",
            fmt_coord(a[0]),
            fmt_coord(a[1]),
            fmt_coord(b[0]),
            fmt_coord(b[1])
        );
    }
    out.push_str("</Original>");

    // <Computed> wymagany przez parser BiessePrint
    let _ = write!(
        out,
        "<Computed passThrough=\"1\" minX=\"{}\" maxX=\"{}\" minY=\"{}\" maxY=\"{}\">",
        fmt_coord(min_x),
        fmt_coord(max_x),
        fmt_coord(min_y),
        fmt_coord(max_y)
    );
    for k in 0..pts.len() {
        let a = pts[k];
        let b = pts[(k + 1) % pts.len()];
        let _ = write!(
            out,
            "<LINE xs=\"{}\" ys=\"{}\" xe=\"{}\" ye=\"{}\" th=\"0\" />",
            fmt_coord(a[0]),
            fmt_coord(a[1]),
            fmt_coord(b[0]),
            fmt_coord(b[1])
        );
    }
    out.push_str("</Computed></GeometryContainer>");

    // Wstrzyknięcie geometrii wewnętrznej (otwory, frezy) do .MNO dla wektorowego podglądu BiessePrint
    if include_internals {
        if let Some(part) = entry.part {
            for ent in &part.scene.entities {
                let lyr = ent.layer().trim().to_ascii_uppercase();
                if lyr == "GABARYT"
                    || lyr.contains("ROZKROJ")
                    || lyr.contains("KONTUR")
                    || lyr == "OUTLINE"
                    || lyr.contains("STRZALKA")
                    || lyr.contains("ARROW")
                {
                    continue;
                }
                match ent {
                    DxfEntity::Circle { cx, cy, radius, .. } => {
                        let lx = if entry.reflected { w - *cx } else { *cx };
                        let r = *radius;
                        if r < 0.25 {
                            continue;
                        }
                        let x0 = lx - r;
                        let x1 = lx + r;
                        let y0 = cy - r;
                        let y1 = cy + r;
                        let _ = write!(
                            out,
                            "<Geometry Consider=\"Now\">\
                             <Original minX=\"{x0:.3}\" maxX=\"{x1:.3}\" minY=\"{y0:.3}\" maxY=\"{y1:.3}\">\
                             <POINT x=\"{x0:.3}\" y=\"{cy:.3}\" th=\"0\" />\
                             <ARC xs=\"{x0:.3}\" ys=\"{cy:.3}\" xe=\"{x1:.3}\" ye=\"{cy:.3}\" xc=\"{lx:.3}\" yc=\"{cy:.3}\" dir=\"CCW\" th=\"0\" />\
                             <ARC xs=\"{x1:.3}\" ys=\"{cy:.3}\" xe=\"{x0:.3}\" ye=\"{cy:.3}\" xc=\"{lx:.3}\" yc=\"{cy:.3}\" dir=\"CCW\" th=\"0\" />\
                             </Original>\
                             <Computed minX=\"{x0:.3}\" maxX=\"{x1:.3}\" minY=\"{y0:.3}\" maxY=\"{y1:.3}\">\
                             <POINT x=\"{x0:.3}\" y=\"{cy:.3}\" th=\"3\" />\
                             <ARC xs=\"{x0:.3}\" ys=\"{cy:.3}\" xe=\"{x1:.3}\" ye=\"{cy:.3}\" xc=\"{lx:.3}\" yc=\"{cy:.3}\" dir=\"CCW\" th=\"3\" />\
                             <ARC xs=\"{x1:.3}\" ys=\"{cy:.3}\" xe=\"{x0:.3}\" ye=\"{cy:.3}\" xc=\"{lx:.3}\" yc=\"{cy:.3}\" dir=\"CCW\" th=\"3\" />\
                             </Computed></Geometry>"
                        );
                    }
                    DxfEntity::ClosedPolyline { vertices, .. } => {
                        let poly = tessellate_dxf_polyline(vertices, 12.0);
                        if poly.len() >= 2 {
                            write_polyline_geometry(out, &poly, true, w, entry.reflected);
                        }
                    }
                    DxfEntity::OpenPolyline { vertices, .. } => {
                        let poly = tessellate_dxf_open_polyline(vertices, 12.0);
                        if poly.len() >= 2 {
                            write_polyline_geometry(out, &poly, false, w, entry.reflected);
                        }
                    }
                }
            }
        }
    }

    out.push_str("</DRW>");
}

fn write_polyline_geometry(
    out: &mut String,
    poly: &[[f64; 2]],
    closed: bool,
    w: f64,
    reflected: bool,
) {
    let pts: Vec<[f64; 2]> = poly
        .iter()
        .map(|&[x, y]| [if reflected { w - x } else { x }, y])
        .collect();
    let (mnx, mxx, mny, mxy) = pts.iter().fold(
        (f64::INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::NEG_INFINITY),
        |(a, b, c, d), &[x, y]| (a.min(x), b.max(x), c.min(y), d.max(y)),
    );
    let segs = if closed { pts.len() } else { pts.len() - 1 };
    let _ = write!(
        out,
        "<Geometry Consider=\"Now\"><Original minX=\"{mnx:.3}\" maxX=\"{mxx:.3}\" minY=\"{mny:.3}\" maxY=\"{mxy:.3}\"><POINT x=\"{:.3}\" y=\"{:.3}\" th=\"0\" />",
        pts[0][0], pts[0][1]
    );
    for k in 0..segs {
        let a = pts[k];
        let b = pts[(k + 1) % pts.len()];
        let _ = write!(
            out,
            "<LINE xs=\"{:.3}\" ys=\"{:.3}\" xe=\"{:.3}\" ye=\"{:.3}\" th=\"0\" />",
            a[0], a[1], b[0], b[1]
        );
    }
    let _ = write!(
        out,
        "</Original><Computed minX=\"{mnx:.3}\" maxX=\"{mxx:.3}\" minY=\"{mny:.3}\" maxY=\"{mxy:.3}\"><POINT x=\"{:.3}\" y=\"{:.3}\" th=\"3\" />",
        pts[0][0], pts[0][1]
    );
    for k in 0..segs {
        let a = pts[k];
        let b = pts[(k + 1) % pts.len()];
        let _ = write!(
            out,
            "<LINE xs=\"{:.3}\" ys=\"{:.3}\" xe=\"{:.3}\" ye=\"{:.3}\" th=\"3\" />",
            a[0], a[1], b[0], b[1]
        );
    }
    out.push_str("</Computed></Geometry>");
}

fn build_progetto_xml(
    project_name: &str,
    biesse_out_path: &str,
    biesse_graphics_path: &str,
    opts: &BiesseLabelExportOptions,
    sheets: &[NestedSheet],
    drwp_entries: &[DrwpEntry<'_>],
) -> String {
    let mut xml = String::with_capacity(32 * 1024);
    let first_sheet = &sheets[0];
    let thickness = drwp_entries.first().map(|e| e.thickness).unwrap_or(18.0);
    let mat_code_raw = drwp_entries
        .first()
        .map(|e| {
            if e.meta.material_base.is_empty() {
                "WIOROWA"
            } else {
                e.meta.material_base.as_str()
            }
        })
        .unwrap_or("WIOROWA");
    let mat_code = sanitize_label_field(mat_code_raw);
    let mat_code = if mat_code.is_empty() { "WIOROWA" } else { mat_code.as_str() };

    xml.push_str("<PROGETTO RETT=\"0\" INTERNI=\"1\">\r\n");
    let _ = writeln!(
        xml,
        "  <DESCR>{} ; NanxingConverter ; {}</DESCR>",
        xml_escape(project_name),
        xml_escape(mat_code)
    );
    let _ = writeln!(xml, "  <OUTPATH>{}</OUTPATH>", xml_escape(biesse_out_path));
    xml.push_str("  <Params>\r\n");
    xml.push_str("    <Placement>\r\n");
    xml.push_str("      <NestDirection value=\"X\" />\r\n");
    xml.push_str("      <StartingCorner value=\"4\" />\r\n");
    xml.push_str("    </Placement>\r\n");
    xml.push_str("    <ResultGeneration>\r\n");
    xml.push_str("      <PanelsGeneration>\r\n");
    xml.push_str("        <PanelsOrientation SheetsMode=\"AsDefined\" ReusedWastesMode=\"LongestSideOnBase\" />\r\n");
    xml.push_str("        <PanelsOrigin OriginList=\"1\" UniqueOrigin=\"True\" />\r\n");
    xml.push_str("      </PanelsGeneration>\r\n");
    write_labeling_block(&mut xml, "      ", opts, biesse_out_path, biesse_graphics_path);
    xml.push_str("    </ResultGeneration>\r\n");
    xml.push_str("  </Params>\r\n");

    for entry in drwp_entries {
        let tmpl = if entry.meta.template_name.is_empty() {
            "FORMATKA_WIOR"
        } else {
            entry.meta.template_name.as_str()
        };
        let mat = if entry.meta.material_base.is_empty() {
            mat_code
        } else {
            entry.meta.material_base.as_str()
        };
        xml.push_str("  <BPRT>\r\n");
        let _ = writeln!(xml, "    <PATH>{}.bSolid</PATH>", xml_escape(tmpl));
        let _ = writeln!(
            xml,
            "    <VARIABILE NAME=\"LPX\" MEASURE=\"True\">{}</VARIABILE>",
            fmt_coord(entry.length)
        );
        let _ = writeln!(
            xml,
            "    <VARIABILE NAME=\"LPY\" MEASURE=\"True\">{}</VARIABILE>",
            fmt_coord(entry.width)
        );
        let _ = writeln!(
            xml,
            "    <VARIABILE NAME=\"LPZ\" MEASURE=\"True\">{}</VARIABILE>",
            fmt_coord(entry.thickness)
        );
        write_custom_info_xml(&mut xml, &entry.meta, false);
        let _ = write!(
            xml,
            "    <PROFILO>{tmpl}_bSolid({}).bnt\
             <OptimizedSourceName>{tmpl}.bSolid</OptimizedSourceName>\
             <PartName>{tmpl}</PartName>\
             <UserCustomId>{:012}</UserCustomId>\
             <UserCustomName>{tmpl}_({})</UserCustomName>\
             <OFFSET>2</OFFSET><HOLESOFFSET>0</HOLESOFFSET><ROT>90</ROT>\
             <Priority>0</Priority><GridFitType>False</GridFitType><IfRectangular>False</IfRectangular>\
             <QTOT>{}</QTOT><GrainDirection>N</GrainDirection><LabelApplicationMode>1</LabelApplicationMode>\
             <Material>{}</Material><DimZ>{}</DimZ><ConsiderInternals>True</ConsiderInternals>",
            entry.drwp_id,
            300000 + entry.drwp_id,
            entry.drwp_id,
            entry.total_qty,
            xml_escape(mat),
            fmt_coord(entry.thickness)
        );
        write_part_outer_drw(&mut xml, entry, false);
        xml.push_str("</PROFILO>\r\n");
        xml.push_str("  </BPRT>\r\n");
    }

    let sheet_code_raw = first_sheet
        .stock_sheet_name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("WIOR_18");
    let sheet_code_s = sanitize_label_field(sheet_code_raw);
    let sheet_code = if sheet_code_s.is_empty() { "WIOR_18" } else { sheet_code_s.as_str() };
    let trim = fmt_coord(first_sheet.trim_mm);
    xml.push_str("  <BCNT>\r\n");
    let _ = writeln!(xml, "    <PATH>{}</PATH>", xml_escape(sheet_code));
    xml.push_str("    <QTOT>-1</QTOT>\r\n");
    let _ = writeln!(
        xml,
        "    <RectCOW Left=\"{trim}\" Top=\"{trim}\" Right=\"{trim}\" Bottom=\"{trim}\" />"
    );
    xml.push_str("    <GrainDirection>N</GrainDirection>\r\n");
    xml.push_str("    <IfRectangular>True</IfRectangular>\r\n");
    let _ = writeln!(
        xml,
        "    <SheetInfo Name=\"{}\" DX=\"{}\" DY=\"{}\" DZ=\"{}\" GrainDirection=\"N\" Materiale=\"{}\" Resto=\"0\">",
        xml_escape(sheet_code),
        fmt_coord(first_sheet.sheet_length),
        fmt_coord(first_sheet.sheet_width),
        fmt_coord(thickness),
        xml_escape(mat_code)
    );
    xml.push_str("      <INFO>\r\n");
    let _ = writeln!(
        xml,
        "        <CUSTOM_INFO name=\"Waste.Thickness\" value=\"{:.2}\" />",
        thickness
    );
    let _ = writeln!(
        xml,
        "        <CUSTOM_INFO name=\"Waste.ProjectName\" value=\"{}\" />",
        xml_escape(project_name)
    );
    let _ = writeln!(
        xml,
        "        <CUSTOM_INFO name=\"Sheet.Code\" value=\"{}\" />",
        xml_escape(sheet_code)
    );
    let _ = writeln!(
        xml,
        "        <CUSTOM_INFO name=\"Material.Code\" value=\"{}\" />",
        xml_escape(mat_code)
    );
    xml.push_str("      </INFO>\r\n");
    xml.push_str("    </SheetInfo>\r\n");
    xml.push_str("  </BCNT>\r\n");
    xml.push_str("</PROGETTO>\r\n");
    xml
}

fn build_nesting_result_mno(
    project_name: &str,
    biesse_out_path: &str,
    biesse_graphics_path: &str,
    opts: &BiesseLabelExportOptions,
    sheets: &[NestedSheet],
    drwp_entries: &[DrwpEntry<'_>],
    per_sheet_placed: &[Vec<PlacedForMno<'_>>],
) -> String {
    let mut mno = String::with_capacity(64 * 1024);
    let thickness = drwp_entries.first().map(|e| e.thickness).unwrap_or(18.0);
    let mat_code_raw = drwp_entries
        .first()
        .map(|e| {
            if e.meta.material_base.is_empty() {
                "WIOROWA"
            } else {
                e.meta.material_base.as_str()
            }
        })
        .unwrap_or("WIOROWA");
    let mat_code = sanitize_label_field(mat_code_raw);
    let mat_code = if mat_code.is_empty() { "WIOROWA" } else { mat_code.as_str() };

    mno.push_str("<NESTING_RESULT CARDINALITA_PEZZI=\"0\" MAXDIAMETER=\"109\" CUTTER_DIA=\"0\" RESOLUTION=\"0\" CLEARANCE=\"0\" ORDINE=\"0\" INTERNI=\"1\" RETT=\"0\" NOMI_UNIVOCI=\"0\" GEOM=\"0\">\r\n");
    mno.push_str("  <COMMESSA>\r\n");
    let _ = writeln!(
        mno,
        "    <DESCR>{} ; NanxingConverter ; {}</DESCR>",
        xml_escape(project_name),
        xml_escape(mat_code)
    );
    mno.push_str("  </COMMESSA>\r\n");
    mno.push_str("  <Computation Mode=\"BiesseNestQuickOpti\">\r\n");
    mno.push_str("    <Params>\r\n");
    mno.push_str("      <Placement>\r\n");
    mno.push_str("        <NestDirection value=\"X\" />\r\n");
    mno.push_str("        <StartingCorner value=\"4\" />\r\n");
    mno.push_str("      </Placement>\r\n");
    mno.push_str("      <ResultGeneration>\r\n");
    mno.push_str("        <PanelsGeneration>\r\n");
    mno.push_str("          <PanelsOrientation SheetsMode=\"AsDefined\" ReusedWastesMode=\"LongestSideOnBase\" />\r\n");
    mno.push_str("          <PanelsOrigin OriginList=\"1\" UniqueOrigin=\"True\" />\r\n");
    mno.push_str("        </PanelsGeneration>\r\n");
    write_labeling_block(&mut mno, "        ", opts, biesse_out_path, biesse_graphics_path);
    mno.push_str("      </ResultGeneration>\r\n");
    mno.push_str("    </Params>\r\n");
    mno.push_str("  </Computation>\r\n");

    let hx = fmt_coord(opts.label_width_mm * 0.5);
    let hy = fmt_coord(opts.label_height_mm * 0.5);

    for (s_idx, sheet) in sheets.iter().enumerate() {
        let sheet_no = s_idx + 1;
        let sheet_code_raw = sheet
            .stock_sheet_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("WIOR_18");
        let sheet_code_s = sanitize_label_field(sheet_code_raw);
        let sheet_code = if sheet_code_s.is_empty() { "WIOR_18" } else { sheet_code_s.as_str() };
        let dx = sheet.sheet_length;
        let dy = sheet.sheet_width;
        let trim = sheet.trim_mm;
        let foglio_path = format!("{project_name}_{sheet_no:04}(1).bSolid");

        let _ = writeln!(
            mno,
            "  <FOGLIO PATH=\"{}\" OffsetPart=\"0\" QTY=\"1\" PanelBookingCode=\"\" NAME=\"{}.xml\" ID=\"{sheet_no}\" PACK=\"1\" RepRecognitionId=\"{sheet_no}\">",
            xml_escape(&foglio_path),
            xml_escape(sheet_code)
        );
        let _ = writeln!(
            mno,
            "    <SheetInfo Name=\"{}\" DX=\"{}\" DY=\"{}\" DZ=\"{}\" GrainDirection=\"N\" Materiale=\"{}\" Resto=\"0\">",
            xml_escape(sheet_code),
            fmt_coord(dx),
            fmt_coord(dy),
            fmt_coord(thickness),
            xml_escape(mat_code)
        );
        mno.push_str("      <INFO>\r\n");
        let _ = writeln!(
            mno,
            "        <CUSTOM_INFO name=\"Waste.Thickness\" value=\"{:.2}\" />",
            thickness
        );
        let _ = writeln!(
            mno,
            "        <CUSTOM_INFO name=\"Waste.ProjectName\" value=\"{}\" />",
            xml_escape(project_name)
        );
        let _ = writeln!(
            mno,
            "        <CUSTOM_INFO name=\"Sheet.Code\" value=\"{}\" />",
            xml_escape(sheet_code)
        );
        let _ = writeln!(
            mno,
            "        <CUSTOM_INFO name=\"Material.Code\" value=\"{}\" />",
            xml_escape(mat_code)
        );
        mno.push_str("      </INFO>\r\n");
        mno.push_str("    </SheetInfo>\r\n");

        // SheetCollar (obszar roboczy po odjęciu trim_mm)
        let x0 = fmt_coord(trim);
        let y0 = fmt_coord(trim);
        let x1 = fmt_coord((dx - trim).max(trim));
        let y1 = fmt_coord((dy - trim).max(trim));
        mno.push_str("    <SheetCollar>\r\n      <DRW>\r\n        <GeometryContainer Consider=\"Now\">\r\n");
        let _ = writeln!(
            mno,
            "          <Original minX=\"{x0}\" maxX=\"{x1}\" minY=\"{y0}\" maxY=\"{y1}\">"
        );
        let _ = writeln!(mno, "            <LINE xs=\"{x0}\" ys=\"{y0}\" xe=\"{x0}\" ye=\"{y1}\" th=\"0\" />");
        let _ = writeln!(mno, "            <LINE xs=\"{x0}\" ys=\"{y1}\" xe=\"{x1}\" ye=\"{y1}\" th=\"0\" />");
        let _ = writeln!(mno, "            <LINE xs=\"{x1}\" ys=\"{y1}\" xe=\"{x1}\" ye=\"{y0}\" th=\"0\" />");
        let _ = writeln!(mno, "            <LINE xs=\"{x1}\" ys=\"{y0}\" xe=\"{x0}\" ye=\"{y0}\" th=\"0\" />");
        mno.push_str("          </Original>\r\n        </GeometryContainer>\r\n      </DRW>\r\n    </SheetCollar>\r\n");

        let _ = writeln!(
            mno,
            "    <StatisticInfo PartUsedArea=\"{}\" />",
            sheet.used_area_mm2.round() as i64
        );

        let placed_list = &per_sheet_placed[s_idx];
        let first_tmpl = placed_list
            .first()
            .map(|p| {
                let t = drwp_entries[p.drwp_id - 1].meta.template_name.as_str();
                if t.is_empty() { "FORMATKA_WIOR" } else { t }
            })
            .unwrap_or("FORMATKA_WIOR");
        let _ = write!(mno, "    <NOME>{}.bSolid", xml_escape(first_tmpl));

        for placed in placed_list {
            let entry = &drwp_entries[placed.drwp_id - 1];
            let tmpl = if entry.meta.template_name.is_empty() {
                "FORMATKA_WIOR"
            } else {
                entry.meta.template_name.as_str()
            };
            let _ = write!(
                mno,
                "<PROFILO LabelApplicationMode=\"0\">{tmpl}_bSolid({}).bnt\
                 <OptimizedSourceName Value=\"{tmpl}.bSolid\" />\
                 <PartName Value=\"{tmpl}\" />\
                 <UserCustomId Value=\"{:012}\" />\
                 <UserCustomName Value=\"{tmpl}_({})\" />\
                 <ComputationInfo><RequestInfo Min=\"1\" Max=\"1\" /><OffsetInfo External=\"2\" Holes=\"0\" /><RotationalInfo RotationalStep=\"90\" GrainDirection=\"N\" /></ComputationInfo>\
                 <VARIABILE NAME=\"LPX\" MEASURE=\"True\">{}</VARIABILE>\
                 <VARIABILE NAME=\"LPY\" MEASURE=\"True\">{}</VARIABILE>\
                 <VARIABILE NAME=\"LPZ\" MEASURE=\"True\">{}</VARIABILE>",
                entry.drwp_id,
                300000 + entry.drwp_id,
                entry.drwp_id,
                fmt_coord(entry.length),
                fmt_coord(entry.width),
                fmt_coord(entry.thickness)
            );
            write_custom_info_xml(&mut mno, &entry.meta, true);
            write_part_outer_drw(&mut mno, entry, true);

            let deg = placed.inst.rotation_deg.rem_euclid(360.0);
            let lx = placed.inst.label_center[0];
            let ly = placed.inst.label_center[1];
            let label_data = format!(
                "{project_name};{};{};{sheet_no}",
                placed.inst_num, entry.drwp_id
            );

            let _ = write!(
                mno,
                "<POS ID=\"1\" LabelApplicationMode=\"0\">\
                 <X>{}</X><Y>{}</Y><DEG>{}</DEG>\
                 <Production MinRequested=\"1\" MaxRequested=\"1\" MinInstanceNum=\"1\" MaxInstanceNum=\"1\" />\
                 <LABEL data=\"{}\" labelName=\"{}\" labelrot=\"{}\" X=\"{}\" Y=\"{}\" Intersect=\"false\" />\
                 </POS></PROFILO>",
                fmt_coord(placed.inst.tx),
                fmt_coord(placed.inst.ty),
                fmt_coord(deg),
                xml_escape(&label_data),
                xml_escape(&opts.label_name),
                fmt_coord(deg),
                fmt_coord(lx),
                fmt_coord(ly)
            );
        }
        mno.push_str("</NOME>\r\n");

        mno.push_str("    <FOGLIO.PartsLabelInfo>\r\n      <DRW>\r\n        <GeometryContainer Consider=\"Now\">\r\n");
        let _ = writeln!(
            mno,
            "          <Original minX=\"-{hx}\" maxX=\"{hx}\" minY=\"-{hy}\" maxY=\"{hy}\">"
        );
        let _ = writeln!(mno, "            <LINE xs=\"-{hx}\" ys=\"-{hy}\" xe=\"-{hx}\" ye=\"{hy}\" th=\"0\" />");
        let _ = writeln!(mno, "            <LINE xs=\"-{hx}\" ys=\"{hy}\" xe=\"{hx}\" ye=\"{hy}\" th=\"0\" />");
        let _ = writeln!(mno, "            <LINE xs=\"{hx}\" ys=\"{hy}\" xe=\"{hx}\" ye=\"-{hy}\" th=\"0\" />");
        let _ = writeln!(mno, "            <LINE xs=\"{hx}\" ys=\"-{hy}\" xe=\"-{hx}\" ye=\"-{hy}\" th=\"0\" />");
        mno.push_str("          </Original>\r\n        </GeometryContainer>\r\n      </DRW>\r\n    </FOGLIO.PartsLabelInfo>\r\n");
        mno.push_str("    <EditingModes ByCad=\"True\" Manually=\"True\" />\r\n");
        mno.push_str("    <FOGLIO.Programs>\r\n      <PanelDefinitionProgram>\r\n        <Program Name=\"PanelDefinition\">\r\n          <Program.Statements>\r\n            <Statement Name=\"PanelData\">\r\n              <Statement.Assignments>\r\n");
        let _ = writeln!(mno, "                <Assignment Name=\"LPX\" Value=\"{}\" />", fmt_coord(dx));
        let _ = writeln!(mno, "                <Assignment Name=\"LPY\" Value=\"{}\" />", fmt_coord(dy));
        let _ = writeln!(mno, "                <Assignment Name=\"LPZ\" Value=\"{}\" />", fmt_coord(thickness));
        mno.push_str("                <Assignment Name=\"OriginList\" Value=\"1\" />\r\n");
        mno.push_str("                <Assignment Name=\"UniqueOrigin\" Value=\"True\" />\r\n");
        mno.push_str("                <Assignment Name=\"SubprogramMerge\" Value=\"1\" />\r\n");
        mno.push_str("              </Statement.Assignments>\r\n            </Statement>\r\n          </Program.Statements>\r\n        </Program>\r\n      </PanelDefinitionProgram>\r\n    </FOGLIO.Programs>\r\n");
        mno.push_str("  </FOGLIO>\r\n");
    }

    mno.push_str("</NESTING_RESULT>\r\n");
    mno
}

/// Generuje plik wykazu etykiet `<PROJEKT>_lbl.xml` (`<CutList>`) dla programu Biesse `LPrint`.
/// Wskazuje bezpośrednio na grafiki `DrwP1.jpg`..`DrwPN.jpg` przez pełną ścieżkę `biesse_graphics_path`.
fn build_cutlist_lbl_xml(
    project_name: &str,
    biesse_graphics_path: &str,
    opts: &BiesseLabelExportOptions,
    sheets: &[NestedSheet],
    drwp_entries: &[DrwpEntry<'_>],
    per_sheet_placed: &[Vec<PlacedForMno<'_>>],
) -> String {
    let mut xml = String::with_capacity(32 * 1024);
    let default_mat = drwp_entries
        .first()
        .map(|e| {
            if e.meta.material_base.is_empty() {
                "WIOROWA"
            } else {
                e.meta.material_base.as_str()
            }
        })
        .unwrap_or("WIOROWA");

    xml.push_str("<CutList>\r\n");

    // 1. <Part id="P1" ... /> dla każdej unikalnej formatki DrwP1..N
    for entry in drwp_entries {
        let id = entry.drwp_id;
        let tmpl = if entry.meta.template_name.is_empty() {
            "FORMATKA_WIOR"
        } else {
            entry.meta.template_name.as_str()
        };
        let mat = if entry.meta.material_base.is_empty() {
            default_mat
        } else {
            entry.meta.material_base.as_str()
        };
        let draw1 = format!(r"{biesse_graphics_path}\DrwP{id}.jpg");
        let info2 = format!(
            "LPX={} LPY={} LPZ={}",
            fmt_coord(entry.length),
            fmt_coord(entry.width),
            fmt_coord(entry.thickness)
        );
        let _ = write!(
            xml,
            "  <Part id=\"P{id}\" qMin=\"{}\" L=\"{}\" W=\"{}\" MatNo=\"1\" Material=\"{}\" \
             Draw_1=\"{}\" Draw_2=\"\" IDesc=\"P{id}\" InfoDraw_1=\"{}\" InfoDraw_2=\"{}\" \
             ClientNest=\"{}\" JobNest=\"{}\" CabInfo=\"{}\" CabCode=\"{}\" StackingLayout=\"\" \
             MatEdgeUp=\"{}\" MatEdgeLo=\"{}\" MatEdgeL=\"{}\" MatEdgeR=\"{}\" ComplPrgName01=\"\" />\r\n",
            entry.total_qty,
            fmt_coord(entry.length),
            fmt_coord(entry.width),
            xml_escape(&sanitize_label_field(mat)),
            xml_escape(&draw1),
            xml_escape(&sanitize_label_field(tmpl)),
            xml_escape(&sanitize_label_field(&info2)),
            xml_escape(&sanitize_label_field(&entry.meta.client)),
            xml_escape(&sanitize_label_field(&entry.meta.order_id)),
            xml_escape(&sanitize_label_field(tmpl)),
            xml_escape(&sanitize_label_field(&entry.meta.order_no)),
            xml_escape(&sanitize_label_field(&entry.meta.actual_material)),
            xml_escape(&sanitize_label_field(&entry.meta.file_name)),
            xml_escape(&sanitize_label_field(&entry.meta.cabinet_no)),
            xml_escape(&sanitize_label_field(&entry.meta.zakladka)),
        );
    }

    // 2. <Board id="B1..BN" ... /> z faktyczną grubością z danej płyty
    for (s_idx, sheet) in sheets.iter().enumerate() {
        let sheet_no = s_idx + 1;
        let sheet_thk = per_sheet_placed
            .get(s_idx)
            .and_then(|list| list.first())
            .map(|p| drwp_entries[p.drwp_id - 1].thickness)
            .unwrap_or(18.0);
        let _ = write!(
            xml,
            "  <Board id=\"B{sheet_no}\" L=\"{}\" W=\"{}\" Thickness=\"{}\" MatNo=\"1\" />\r\n",
            fmt_coord(sheet.sheet_length),
            fmt_coord(sheet.sheet_width),
            fmt_coord(sheet_thk)
        );
    }

    let first_thk = drwp_entries.first().map(|e| e.thickness).unwrap_or(18.0);
    let _ = write!(
        xml,
        "  <Material Code=\"{}\" Thickness=\"{}\" id=\"1\" />\r\n",
        xml_escape(&sanitize_label_field(default_mat)),
        fmt_coord(first_thk)
    );

    // 3. <Solution NPatterns="..."> z <Pattern> per płyta oraz <Piece> per DrwP
    let _ = write!(xml, "  <Solution NPatterns=\"{}\">\r\n", sheets.len());
    let mut part_sheets: HashMap<usize, Vec<usize>> = HashMap::new();

    for (s_idx, sheet) in sheets.iter().enumerate() {
        let sheet_no = s_idx + 1;
        let descr_schema = format!("{project_name}_{sheet_no:04}(1)");
        let draw_layout = format!(r"{biesse_graphics_path}\Sch{descr_schema}.jpg");
        let ul = (sheet.sheet_width * 100.0).round() as i64;
        let uw = (sheet.sheet_length * 100.0).round() as i64;

        let mut seq_nums: Vec<String> = Vec::new();
        if let Some(placed_list) = per_sheet_placed.get(s_idx) {
            for p in placed_list {
                seq_nums.push(p.drwp_id.to_string());
                let entry_sheets = part_sheets.entry(p.drwp_id).or_default();
                if !entry_sheets.contains(&sheet_no) {
                    entry_sheets.push(sheet_no);
                }
            }
        }
        let str_seq = format!("L(Y,{})", seq_nums.join(","));

        let _ = write!(
            xml,
            "    <Pattern id=\"S{sheet_no}\" DescrSchema=\"{}\" Draw_Layout=\"{}\" \
             PartInSheet=\"\" Rep=\"1\" BrdNo=\"B{sheet_no}\" UL=\"{ul}\" UW=\"{uw}\" Str=\"{str_seq}\" />\r\n",
            xml_escape(&descr_schema),
            xml_escape(&draw_layout),
        );
    }

    for entry in drwp_entries {
        let id = entry.drwp_id;
        let _ = write!(
            xml,
            "    <Piece N=\"{id}\" L=\"{}\" W=\"{}\" Q=\"{}\">\r\n",
            fmt_coord(entry.length),
            fmt_coord(entry.width),
            entry.total_qty
        );
        let _ = write!(xml, "      <Pid id=\"P{id}\" />\r\n");
        if let Some(s_list) = part_sheets.get(&id) {
            for sn in s_list {
                let _ = write!(xml, "      <Sid id=\"S{sn}\" />\r\n");
            }
        }
        xml.push_str("    </Piece>\r\n");
    }

    xml.push_str("  </Solution>\r\n");
    let _ = write!(
        xml,
        "  <Labeling LabelLayout=\"{}\" PrintDrop=\"0\" PrintPattern=\"0\" />\r\n",
        xml_escape(&opts.layout_name)
    );
    xml.push_str("</CutList>");
    xml
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dxf_writer::{DxfScene, DxfVertex};
    use crate::model::GrainDirection;

    #[test]
    fn generates_biesse_out_folder_with_mno_xml_and_drwp_jpegs_no_bsolid_no_sch() {
        let tmp = std::env::temp_dir().join(format!(
            "nanxing_biesse_labels_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let csv_path = tmp.join("zlecenie.csv");
        let csv_content = "\
Kolumna1;Kolumna2;Kolumna3;Kolumna4;Kolumna5;Kolumna6;Kolumna7;Kolumna8;Kolumna9;Kolumna10;Kolumna11;Kolumna12;Kolumna13;Kolumna14;Kolumna15;Kolumna16;Kolumna17;Kolumna18;Kolumna19;Kolumna20;Kolumna21;Kolumna22;Zakladka;Faktyczny_Material;Nr_Szafki;Wiercenia;Obrot_Nesting;Nazwa_Pliku\r\n\
FORMATKA_WIOR;800;400;18;1;Bok prawy;;;;;;;PCV krótka: obie;6950;;;WIOROWA;LUMENA_GARBARCZYK;;;;0;2K1D;BIALA 18;S1;TAK;0;S1_03_Bok_prawy\r\n\
FORMATKA_WIOR;600;300;18;1;Półka;;;;;;;PCV przód;6950;;;WIOROWA;LUMENA_GARBARCZYK;;;;0;1D0K;BIALA 18;S1;NIE;0;S1_17_Polka\r\n";
        fs::write(&csv_path, csv_content).unwrap();

        let mut parts_map = HashMap::new();
        parts_map.insert(
            1,
            NestInputPart {
                part_id: 1,
                name: "S1_03_Bok_prawy".to_string(),
                material_group: "BIALA 18".to_string(),
                length: 800.0,
                width: 400.0,
                thickness: 18.0,
                grain: GrainDirection::None,
                quantity: 1,
                outer_contour: vec![[0.0, 0.0], [800.0, 0.0], [800.0, 400.0], [0.0, 400.0]],
                inner_holes: vec![],
                area_mm2: 320_000.0,
                is_rectangular: true,
                has_slanted_edge: false,
                has_asymmetric_ops: false,
                mirror_override: None,
                rotation_90_override: None,
                edges: EdgeBanding {
                    face1_bottom: 0.8,
                    face2_top: 0.0,
                    face3_left: 0.8,
                    face4_right: 0.8,
                },
                banded_outline: vec![],
                scene: DxfScene {
                    width_x: 800.0,
                    height_y: 400.0,
                    layers: vec![],
                    entities: vec![
                        DxfEntity::ClosedPolyline {
                            layer: "KONTUR".to_string(),
                            color_aci: Some(1),
                            linetype: None,
                            vertices: vec![
                                DxfVertex::plain(0.0, 0.0),
                                DxfVertex::plain(800.0, 0.0),
                                DxfVertex::plain(800.0, 400.0),
                                DxfVertex::plain(0.0, 400.0),
                            ],
                        },
                        DxfEntity::Circle {
                            layer: "WIERCENIE".to_string(),
                            color_aci: Some(4),
                            linetype: None,
                            cx: 100.0,
                            cy: 50.0,
                            radius: 17.5,
                        },
                    ],
                },
            },
        );
        parts_map.insert(
            2,
            NestInputPart {
                part_id: 2,
                name: "S1_17_Polka".to_string(),
                material_group: "BIALA 18".to_string(),
                length: 600.0,
                width: 300.0,
                thickness: 18.0,
                grain: GrainDirection::None,
                quantity: 1,
                outer_contour: vec![[0.0, 0.0], [600.0, 0.0], [600.0, 300.0], [0.0, 300.0]],
                inner_holes: vec![],
                area_mm2: 180_000.0,
                is_rectangular: true,
                has_slanted_edge: false,
                has_asymmetric_ops: false,
                mirror_override: None,
                rotation_90_override: None,
                edges: EdgeBanding::default(),
                banded_outline: vec![],
                scene: DxfScene {
                    width_x: 600.0,
                    height_y: 300.0,
                    layers: vec![],
                    entities: vec![],
                },
            },
        );

        let sheets = vec![
            NestedSheet {
                sheet_index: 0,
                material_group: "BIALA 18".to_string(),
                sheet_length: 2800.0,
                sheet_width: 2100.0,
                trim_mm: 15.0,
                placed: vec![NestedPartInstance {
                    part_id: 1,
                    copy_index: 1,
                    name: "S1_03_Bok_prawy".to_string(),
                    reflected: false,
                    rotation_deg: 90.0,
                    tx: 415.0,
                    ty: 15.0,
                    transformed_contour: vec![],
                    label_center: [215.0, 415.0],
                    bbox_w: 400.0,
                    bbox_h: 800.0,
                    area_mm2: 320_000.0,
                    paired_slant: false,
                    inside_frame: false,
                    frozen: false,
                }],
                used_area_mm2: 320_000.0,
                utilization_pct: 5.4,
                waste_m2: 5.5,
                mirrored_instances: 0,
                paired_instances: 0,
                frame_nested_instances: 0,
                stock_sheet_id: None,
                stock_sheet_name: Some("WIOR_18__02".to_string()),
                sheet_contour: None,
                remnants: vec![],
            },
            NestedSheet {
                sheet_index: 1,
                material_group: "BIALA 18".to_string(),
                sheet_length: 2800.0,
                sheet_width: 2100.0,
                trim_mm: 15.0,
                placed: vec![NestedPartInstance {
                    part_id: 2,
                    copy_index: 1,
                    name: "S1_17_Polka".to_string(),
                    reflected: false,
                    rotation_deg: 0.0,
                    tx: 15.0,
                    ty: 15.0,
                    transformed_contour: vec![],
                    label_center: [315.0, 165.0],
                    bbox_w: 600.0,
                    bbox_h: 300.0,
                    area_mm2: 180_000.0,
                    paired_slant: false,
                    inside_frame: false,
                    frozen: false,
                }],
                used_area_mm2: 180_000.0,
                utilization_pct: 3.0,
                waste_m2: 5.7,
                mirrored_instances: 0,
                paired_instances: 0,
                frame_nested_instances: 0,
                stock_sheet_id: None,
                stock_sheet_name: Some("WIOR_18__02".to_string()),
                sheet_contour: None,
                remnants: vec![],
            },
        ];

        let opts = BiesseLabelExportOptions {
            project_name: "TEST_ACRON_01".to_string(),
            biesse_base_dir: r"C:\WNC\home\d_xnc\p_p\prog\bNest".to_string(),
            label_name: "ACRON_01".to_string(),
            layout_name: "ACRON_1".to_string(),
            label_width_mm: 100.0,
            label_height_mm: 80.0,
            manual_meta: BiesseManualMeta::default(),
            gfx: StickerGraphicParams::default(),
        };

        let stats = export_biesse_labels_package(&tmp, Some(&csv_path), &sheets, &parts_map, &opts)
            .expect("export should succeed");

        assert_eq!(stats.sheets_count, 2);
        assert_eq!(stats.parts_count, 2);
        assert_eq!(stats.unique_drwp_count, 2);
        assert_eq!(stats.matched_csv_count, 2);
        assert!(stats.group_dir.ends_with("TEST_ACRON_01_GROUP"));
        assert!(stats.lbl_xml_path.exists());
        assert!(stats.mno_path.exists());
        assert!(stats.xml_path.exists());
        assert!(stats.graphics_dir.join("DrwP1.jpg").exists());
        assert!(stats.graphics_dir.join("DrwP2.jpg").exists());

        // Sprawdź brak .bSolid i brak Sch*.jpg
        for entry in fs::read_dir(&stats.out_dir).unwrap().flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            assert!(!name.ends_with(".bSolid"), "Nie powinno być .bSolid: {name}");
        }
        for entry in fs::read_dir(&stats.graphics_dir).unwrap().flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            assert!(!name.starts_with("Sch"), "Nie powinno być Sch*.jpg: {name}");
        }

        // Sprawdź nagłówek JPEG
        let jpg_bytes = fs::read(stats.graphics_dir.join("DrwP1.jpg")).unwrap();
        assert!(jpg_bytes.len() > 100);
        assert_eq!(&jpg_bytes[0..3], &[0xFF, 0xD8, 0xFF]);

        // Sprawdź treść .mno
        let mno = fs::read_to_string(&stats.mno_path).unwrap();
        assert!(mno.contains(r#"LabelGraphicsFolderPath="C:\WNC\home\d_xnc\p_p\prog\bNest\TEST_ACRON_01_GROUP\TEST_ACRON_01\OUT\StdGrafic""#));
        assert!(mno.contains(r#"LabelGraphicsSubFolderName="""#));
        assert!(mno.contains(r#"data="TEST_ACRON_01;1;1;1""#));
        assert!(mno.contains(r#"data="TEST_ACRON_01;1;2;2""#));
        assert!(mno.contains(r#"name="CLIENT" value="LUMENA_GARBARCZYK""#));
        assert!(mno.contains(r#"name="CUSTOM_DESCR_8" value="S1_03_Bok_prawy""#));
        assert!(mno.contains(r#"name="CUSTOM_DESCR_10" value="2K1D""#));
        assert!(mno.contains("<ARC "));

        // Sprawdź treść _lbl.xml
        let lbl = fs::read_to_string(&stats.lbl_xml_path).unwrap();
        assert!(lbl.contains("<CutList>"));
        assert!(lbl.contains(r#"<Part id="P1""#));
        assert!(lbl.contains(r#"Draw_1="C:\WNC\home\d_xnc\p_p\prog\bNest\TEST_ACRON_01_GROUP\TEST_ACRON_01\OUT\StdGrafic\DrwP1.jpg""#));
        assert!(lbl.contains(r#"MatEdgeLo="S1_03_Bok_prawy""#));
        assert!(lbl.contains(r#"MatEdgeL="S1_03""#));
        assert!(lbl.contains(r#"<Solution NPatterns="2">"#));
        assert!(lbl.contains(r#"<Labeling LabelLayout="ACRON_1" PrintDrop="0" PrintPattern="0" />"#));

        // Test sanityzacji 40 znaków i znaków specjalnych
        let san = sanitize_label_field("wycięcie 170 × 225 mm – otwór/kabli (bardzo długi opis testowy)");
        assert!(san.len() <= 40);
        assert!(san.is_ascii());
        assert!(san.starts_with("wyciecie 170 x 225 mm - otwor_kabli"));

        // Test trybu bez CSV (manual_meta)
        let tmp_no_csv = tmp.join("no_csv_out");
        let opts_no_csv = BiesseLabelExportOptions {
            project_name: "DOROBKA_01".to_string(),
            manual_meta: BiesseManualMeta {
                client: "KLIENT_TEST".to_string(),
                order_no: "7777".to_string(),
                material: "DAB HALIFAX 18".to_string(),
            },
            ..opts
        };
        let stats2 = export_biesse_labels_package(&tmp_no_csv, None, &sheets, &parts_map, &opts_no_csv)
            .expect("no-csv export should succeed");
        let lbl2 = fs::read_to_string(&stats2.lbl_xml_path).unwrap();
        assert!(lbl2.contains(r#"ClientNest="KLIENT_TEST""#));
        assert!(lbl2.contains(r#"CabCode="7777""#));
        assert!(lbl2.contains(r#"MatEdgeUp="DAB HALIFAX 18""#));
        assert!(lbl2.contains(r#"MatEdgeL="S1_03""#));
        assert!(lbl2.contains(r#"MatEdgeR="2K1D""#));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn renders_slanted_edge_bar_on_drwp_preview() {
        let mut tri = vec![
            Point2::new(0.0, 0.0),
            Point2::new(300.0, 0.0),
            Point2::new(0.0, 200.0),
        ];
        for p in &mut tri {
            p.banded = true;
        }
        let part = NestInputPart {
            part_id: 1,
            name: "SZ-00-02_Panel_skos".to_string(),
            material_group: "BIALA 18".to_string(),
            length: 300.0,
            width: 200.0,
            thickness: 18.0,
            grain: GrainDirection::None,
            quantity: 1,
            outer_contour: vec![[0.0, 0.0], [300.0, 0.0], [0.0, 200.0]],
            inner_holes: vec![],
            area_mm2: 30_000.0,
            is_rectangular: false,
            has_slanted_edge: true,
            has_asymmetric_ops: false,
            mirror_override: None,
            rotation_90_override: None,
            edges: EdgeBanding::default(),
            banded_outline: tri,
            scene: DxfScene {
                width_x: 300.0,
                height_y: 200.0,
                layers: vec![],
                entities: vec![],
            },
        };
        let (img, ec) = render_part_sticker_preview_rgb(&part, true, &StickerGraphicParams::default());
        assert_eq!(ec.code, "1K1D1S");
        // Środek przeciwprostokątnej (150, 100) w układzie pikseli (margin=35):
        // x = 35 + 150 = 185, y = 35 + (200 - 100) = 135; normalna zewnętrzna w prawo-górę (+2, -3)
        // Na zewnątrz w odległości ~12px (ok. x=192, y=125) powinien być czarny piksel paska obrzeża!
        let mut found_black = false;
        for dy in -4i32..=4 {
            for dx in -4i32..=4 {
                let px = (192 + dx) as u32;
                let py = (125 + dy) as u32;
                if img.get_pixel(px, py).0 == [0, 0, 0] {
                    found_black = true;
                }
            }
        }
        assert!(found_black, "Powinien narysować czarny pasek równoległy do skośnego boku!");
    }
}
