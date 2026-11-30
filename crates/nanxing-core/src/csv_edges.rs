//! Parser plików `.csv` z programów do rozkroju (parowanie obrzeży F1..F4 z formatkami).
//! Zgodny ze zweryfikowanym mapowaniem `<EdgeGroup>` w `NangXinPCDrillCAM`:
//! - Face 1: Dół (Y = 0)
//! - Face 2: Góra (Y = Width)
//! - Face 3: Lewo (X = 0)
//! - Face 4: Prawo (X = Length)

use crate::code_pattern::{detect_batch_code_pattern, normalize_equivalent_code};
use crate::dxf_reader::poly_bbox;
use crate::model::{EdgeBanding, PanelProgram};
use crate::nesting::NestedSheet;
use std::collections::HashMap;
use std::fs;
use std::path::Path;

pub fn apply_csv_edges_from_file(path: &Path, panels: &mut [PanelProgram]) -> Result<usize, String> {
    let bytes = fs::read(path)
        .map_err(|e| format!("Nie można odczytać pliku CSV '{}': {}", path.display(), e))?;
    let (raw, _enc) = decode_csv_bytes(&bytes);
    Ok(apply_csv_edges_from_str(&raw, panels))
}

pub fn apply_csv_edges_from_str(csv_text: &str, panels: &mut [PanelProgram]) -> usize {
    let delimiter = if csv_text.lines().next().unwrap_or("").contains(';') {
        b';'
    } else {
        b','
    };

    let mut rdr = csv::ReaderBuilder::new()
        .delimiter(delimiter)
        .flexible(true)
        .has_headers(false)
        .from_reader(csv_text.as_bytes());

    let mut map: HashMap<String, EdgeBanding> = HashMap::new();

    for record in rdr.records().flatten() {
        if record.len() < 5 {
            continue;
        }
        let name = record.get(0).unwrap_or("").trim().to_lowercase();
        if name.is_empty() || matches!(name.as_str(), "id" | "nazwa" | "name" | "formatka") {
            continue;
        }
        let offset = if record.len() >= 8 { 4 } else { 1 };
        let f1 = parse_edge_val(record.get(offset));
        let f2 = parse_edge_val(record.get(offset + 1));
        let f3 = parse_edge_val(record.get(offset + 2));
        let f4 = parse_edge_val(record.get(offset + 3));

        map.insert(
            name,
            EdgeBanding {
                face1_bottom: f1,
                face2_top: f2,
                face3_left: f3,
                face4_right: f4,
            },
        );
    }

    let mut matched = 0;
    for panel in panels.iter_mut() {
        let key_name = panel.name.to_lowercase();
        let key_id = panel.id.to_lowercase();
        if let Some(edges) = map
            .get(&key_name)
            .or_else(|| map.get(&key_id))
            .cloned()
            .or_else(|| {
                map.iter()
                    .find(|(k, _)| {
                        key_name.contains(k.as_str())
                            || k.contains(key_name.as_str())
                            || key_id == *k.as_str()
                    })
                    .map(|(_, v)| v.clone())
            })
        {
            panel.edges = edges;
            matched += 1;
        }
    }
    matched
}

fn parse_edge_val(cell: Option<&str>) -> f64 {
    let raw = cell.unwrap_or("0").trim();
    if raw.is_empty() {
        return 0.0;
    }
    // Obsługa wpisów w stylu "ABS 2.0", "ABS 0.8", "PCV 0.4" lub samej liczby "2.0" / "0,8"
    let cleaned = raw
        .split_whitespace()
        .last()
        .unwrap_or(raw)
        .replace(',', ".");
    cleaned.parse::<f64>().unwrap_or(0.0)
}

/// 0-based indeks kolumny 35 w pliku CSV (1-based kolumna 35 = indeks 34).
pub const CSV_NEST_START_COL_IDX: usize = 34;

/// Statystyki aktualizacji pliku CSV danymi z nestingu (kolumny 35..38).
#[derive(Debug, Clone, Copy, Default)]
pub struct CsvNestUpdateStats {
    pub total_rows: usize,
    pub matched_rows: usize,
    pub unmatched_rows: usize,
}

#[derive(Debug, Clone)]
struct PlacedCsvEntry {
    sheet_no: usize,
    x_tl: f64,
    y_tl: f64,
    rot_deg: f64,
}

#[derive(Debug, Clone)]
struct PlacedPartGroup {
    stem_lower: String,
    code_norm: String,
    placements: Vec<PlacedCsvEntry>,
}

/// Wczytuje plik `.csv`, paruje wiersze po nazwach formatek (także równoważne kody typu `S1_02` ⇔ `SZ-01-02`),
/// dopisuje od **kolumny 35** (`Nest_Plyta`, `Nest_X`, `Nest_Y`, `Nest_Obrot` — współrzędne względem
/// **górnego lewego rogu** płyty) i zapisuje zaktualizowany plik na dysk.
pub fn update_csv_with_nesting_file(
    path: &Path,
    sheets: &[NestedSheet],
) -> Result<CsvNestUpdateStats, String> {
    let bytes = fs::read(path)
        .map_err(|e| format!("Nie można odczytać pliku CSV '{}': {e}", path.display()))?;
    let (raw, enc) = decode_csv_bytes(&bytes);
    let (updated, stats) = update_csv_with_nesting_str(&raw, sheets)?;
    let out_bytes = encode_csv_bytes(&updated, enc);
    fs::write(path, out_bytes)
        .map_err(|e| format!("Nie można zapisać pliku CSV '{}': {e}", path.display()))?;
    Ok(stats)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CsvEncoding {
    Utf8,
    Utf8Bom,
    Utf16LeBom,
    Utf16BeBom,
    Cp1250,
}

/// Pełna tabela dekodowania Windows-1250 (CP1250) dla bajtów `0x80..=0xFF`
/// (polski Excel zapisuje pliki `.csv` w CP1250 lub UTF-16 LE z BOM).
const CP1250_HIGH: [char; 128] = [
    '\u{20AC}', '\u{FFFD}', '\u{201A}', '\u{FFFD}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}',
    '\u{FFFD}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{015A}', '\u{0164}', '\u{017D}', '\u{0179}',
    '\u{FFFD}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}', '\u{2014}',
    '\u{FFFD}', '\u{2122}', '\u{0161}', '\u{203A}', '\u{015B}', '\u{0165}', '\u{017E}', '\u{017A}',
    '\u{00A0}', '\u{02C7}', '\u{02D8}', '\u{0141}', '\u{00A4}', '\u{0104}', '\u{00A6}', '\u{00A7}',
    '\u{00A8}', '\u{00A9}', '\u{015E}', '\u{00AB}', '\u{00AC}', '\u{00AD}', '\u{00AE}', '\u{017B}',
    '\u{00B0}', '\u{00B1}', '\u{02DB}', '\u{0142}', '\u{00B4}', '\u{00B5}', '\u{00B6}', '\u{00B7}',
    '\u{00B8}', '\u{0105}', '\u{015F}', '\u{00BB}', '\u{013D}', '\u{02DD}', '\u{013E}', '\u{017C}',
    '\u{0154}', '\u{00C1}', '\u{00C2}', '\u{0102}', '\u{00C4}', '\u{0139}', '\u{0106}', '\u{00C7}',
    '\u{010C}', '\u{00C9}', '\u{0118}', '\u{00CB}', '\u{011A}', '\u{00CD}', '\u{00CE}', '\u{010E}',
    '\u{0110}', '\u{0143}', '\u{0147}', '\u{00D3}', '\u{00D4}', '\u{0150}', '\u{00D6}', '\u{00D7}',
    '\u{0158}', '\u{016E}', '\u{00DA}', '\u{0170}', '\u{00DC}', '\u{00DD}', '\u{0162}', '\u{00DF}',
    '\u{0155}', '\u{00E1}', '\u{00E2}', '\u{0103}', '\u{00E4}', '\u{013A}', '\u{0107}', '\u{00E7}',
    '\u{010D}', '\u{00E9}', '\u{0119}', '\u{00EB}', '\u{011B}', '\u{00ED}', '\u{00EE}', '\u{010F}',
    '\u{0111}', '\u{0144}', '\u{0148}', '\u{00F3}', '\u{00F4}', '\u{0151}', '\u{00F6}', '\u{00F7}',
    '\u{0159}', '\u{016F}', '\u{00FA}', '\u{0171}', '\u{00FC}', '\u{00FD}', '\u{0163}', '\u{02D9}',
];

fn decode_csv_bytes(bytes: &[u8]) -> (String, CsvEncoding) {
    // 1. UTF-16 LE BOM (FF FE)
    if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return (String::from_utf16_lossy(&units), CsvEncoding::Utf16LeBom);
    }
    // 2. UTF-16 BE BOM (FE FF)
    if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return (String::from_utf16_lossy(&units), CsvEncoding::Utf16BeBom);
    }
    // 3. UTF-8 BOM (EF BB BF)
    if bytes.len() >= 3 && bytes[0] == 0xEF && bytes[1] == 0xBB && bytes[2] == 0xBF {
        if let Ok(s) = std::str::from_utf8(&bytes[3..]) {
            return (s.to_string(), CsvEncoding::Utf8Bom);
        }
    }
    // 4. Czysty UTF-8
    if let Ok(s) = std::str::from_utf8(bytes) {
        return (s.to_string(), CsvEncoding::Utf8);
    }
    // 5. Fallback Windows-1250 (CP1250)
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        if b < 0x80 {
            out.push(b as char);
        } else {
            out.push(CP1250_HIGH[(b - 0x80) as usize]);
        }
    }
    (out, CsvEncoding::Cp1250)
}

fn encode_csv_bytes(text: &str, enc: CsvEncoding) -> Vec<u8> {
    let clean = text.strip_prefix('\u{feff}').unwrap_or(text);
    match enc {
        CsvEncoding::Utf8 => clean.as_bytes().to_vec(),
        CsvEncoding::Utf8Bom => {
            let mut out = Vec::with_capacity(3 + clean.len());
            out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
            out.extend_from_slice(clean.as_bytes());
            out
        }
        CsvEncoding::Utf16LeBom => {
            let mut out = Vec::with_capacity(2 + clean.len() * 2);
            out.extend_from_slice(&[0xFF, 0xFE]);
            for u in clean.encode_utf16() {
                out.extend_from_slice(&u.to_le_bytes());
            }
            out
        }
        CsvEncoding::Utf16BeBom => {
            let mut out = Vec::with_capacity(2 + clean.len() * 2);
            out.extend_from_slice(&[0xFE, 0xFF]);
            for u in clean.encode_utf16() {
                out.extend_from_slice(&u.to_be_bytes());
            }
            out
        }
        CsvEncoding::Cp1250 => {
            let mut out = Vec::with_capacity(clean.len());
            for ch in clean.chars() {
                if (ch as u32) < 0x80 {
                    out.push(ch as u8);
                } else if let Some(idx) = CP1250_HIGH.iter().position(|&c| c == ch) {
                    out.push(0x80 + idx as u8);
                } else {
                    out.push(b'?');
                }
            }
            out
        }
    }
}

/// Wersja operująca w pamięci na treści CSV (ułatwia testy jednostkowe).
pub fn update_csv_with_nesting_str(
    csv_text: &str,
    sheets: &[NestedSheet],
) -> Result<(String, CsvNestUpdateStats), String> {
    let has_bom = csv_text.starts_with('\u{feff}');
    let body = csv_text.strip_prefix('\u{feff}').unwrap_or(csv_text);
    let use_crlf = body.contains("\r\n");

    let first_line = body.lines().next().unwrap_or("");
    let delimiter = if first_line.contains(';') { b';' } else { b',' };

    let mut rdr = csv::ReaderBuilder::new()
        .delimiter(delimiter)
        .flexible(true)
        .has_headers(false)
        .from_reader(body.as_bytes());

    let mut rows: Vec<Vec<String>> = Vec::new();
    for rec in rdr.records() {
        let rec = rec.map_err(|e| format!("Błąd parsowania CSV: {e}"))?;
        rows.push(rec.iter().map(|s| s.to_string()).collect());
    }

    if rows.is_empty() {
        return Err("Plik CSV jest pusty".to_string());
    }

    // 1. Znajdź kolumnę z nazwą pliku (np. `Nazwa_Pliku` w kol. 28)
    let name_col = detect_csv_name_column(&rows[0]);

    // 2. Zbuduj zgrupowaną listę ułożonych formatek (współrzędne od górnego lewego rogu płyty!)
    let mut part_names_pool: Vec<String> = Vec::new();
    let mut grouped_by_id: HashMap<u64, (String, Vec<PlacedCsvEntry>)> = HashMap::new();
    for (s_idx, sheet) in sheets.iter().enumerate() {
        for inst in &sheet.placed {
            let (min_x, _min_y, _max_x, max_y) = poly_bbox(&inst.transformed_contour);
            let x_tl = min_x.max(0.0);
            let y_tl = (sheet.sheet_width - max_y).max(0.0);
            let rot_deg = inst.rotation_deg.rem_euclid(360.0);

            let entry = grouped_by_id.entry(inst.part_id).or_insert_with(|| {
                part_names_pool.push(inst.name.clone());
                (inst.name.clone(), Vec::new())
            });
            entry.1.push(PlacedCsvEntry {
                sheet_no: s_idx + 1,
                x_tl,
                y_tl,
                rot_deg,
            });
        }
    }

    let nest_pattern = detect_batch_code_pattern(&part_names_pool);
    let mut placed_groups: Vec<PlacedPartGroup> = grouped_by_id
        .into_values()
        .map(|(name, mut placements)| {
            placements.sort_by(|a, b| {
                a.sheet_no
                    .cmp(&b.sheet_no)
                    .then_with(|| a.x_tl.total_cmp(&b.x_tl))
                    .then_with(|| a.y_tl.total_cmp(&b.y_tl))
            });
            let stem = strip_known_ext(name.trim());
            let code_raw = nest_pattern.extract(stem);
            PlacedPartGroup {
                stem_lower: stem.to_ascii_lowercase(),
                code_norm: normalize_equivalent_code(&code_raw),
                placements,
            }
        })
        .collect();
    placed_groups.sort_by(|a, b| a.stem_lower.cmp(&b.stem_lower));

    // Wykryj też wzorzec kodów w kolumnie nazw CSV
    let csv_names: Vec<String> = rows
        .iter()
        .skip(1)
        .filter_map(|r| r.get(name_col).map(|s| s.trim().to_string()))
        .filter(|s| !s.is_empty())
        .collect();
    let csv_pattern = detect_batch_code_pattern(&csv_names);

    // 3. Nagłówek: dopisz nazwy kolumn od 35. kolumny (indeksy 34..=37)
    let min_cols = CSV_NEST_START_COL_IDX + 4;
    if rows[0].len() < min_cols {
        rows[0].resize(min_cols, String::new());
    }
    rows[0][CSV_NEST_START_COL_IDX] = "Nest_Plyta".to_string();
    rows[0][CSV_NEST_START_COL_IDX + 1] = "Nest_X".to_string();
    rows[0][CSV_NEST_START_COL_IDX + 2] = "Nest_Y".to_string();
    rows[0][CSV_NEST_START_COL_IDX + 3] = "Nest_Obrot".to_string();

    // 4. Wiersze danych: parowanie po nazwach i wpisanie kolumn 35..38
    let mut stats = CsvNestUpdateStats::default();
    for row in rows.iter_mut().skip(1) {
        if row.iter().all(|c| c.trim().is_empty()) {
            continue;
        }
        stats.total_rows += 1;
        if row.len() < min_cols {
            row.resize(min_cols, String::new());
        }

        let csv_name_raw = row.get(name_col).map(|s| s.trim()).unwrap_or("");
        let csv_stem = strip_known_ext(csv_name_raw);
        let csv_lower = csv_stem.to_ascii_lowercase();
        let csv_code_norm = if csv_stem.is_empty() {
            String::new()
        } else {
            normalize_equivalent_code(&csv_pattern.extract(csv_stem))
        };

        let matched_group = find_matching_placed_group(&placed_groups, &csv_lower, &csv_code_norm);
        if let Some(grp) = matched_group {
            stats.matched_rows += 1;
            let sheets_str = grp
                .placements
                .iter()
                .map(|p| p.sheet_no.to_string())
                .collect::<Vec<_>>()
                .join(" | ");
            let xs_str = grp
                .placements
                .iter()
                .map(|p| format_csv_coord(p.x_tl))
                .collect::<Vec<_>>()
                .join(" | ");
            let ys_str = grp
                .placements
                .iter()
                .map(|p| format_csv_coord(p.y_tl))
                .collect::<Vec<_>>()
                .join(" | ");
            let rots_str = grp
                .placements
                .iter()
                .map(|p| format_csv_angle(p.rot_deg))
                .collect::<Vec<_>>()
                .join(" | ");

            row[CSV_NEST_START_COL_IDX] = sheets_str;
            row[CSV_NEST_START_COL_IDX + 1] = xs_str;
            row[CSV_NEST_START_COL_IDX + 2] = ys_str;
            row[CSV_NEST_START_COL_IDX + 3] = rots_str;
        } else {
            stats.unmatched_rows += 1;
            row[CSV_NEST_START_COL_IDX].clear();
            row[CSV_NEST_START_COL_IDX + 1].clear();
            row[CSV_NEST_START_COL_IDX + 2].clear();
            row[CSV_NEST_START_COL_IDX + 3].clear();
        }
    }

    // 5. Serializacja z zachowaniem separatora `;` / `,`, cudzysłowów i końców linii
    let mut wtr = csv::WriterBuilder::new()
        .delimiter(delimiter)
        .terminator(if use_crlf {
            csv::Terminator::CRLF
        } else {
            csv::Terminator::Any(b'\n')
        })
        .from_writer(Vec::new());

    for row in &rows {
        wtr.write_record(row)
            .map_err(|e| format!("Błąd zapisu rekordu CSV: {e}"))?;
    }
    let bytes = wtr
        .into_inner()
        .map_err(|e| format!("Błąd finalizacji CSV: {e}"))?;
    let mut out = String::from_utf8(bytes)
        .map_err(|e| format!("Błąd kodowania UTF-8 w CSV: {e}"))?;
    if has_bom {
        out.insert(0, '\u{feff}');
    }

    Ok((out, stats))
}

fn detect_csv_name_column(header: &[String]) -> usize {
    for (idx, h) in header.iter().enumerate() {
        let low = h.trim().to_ascii_lowercase();
        if matches!(
            low.as_str(),
            "nazwa_pliku" | "nazwa pliku" | "plik" | "file" | "filename" | "file_name"
        ) {
            return idx;
        }
    }
    for (idx, h) in header.iter().enumerate() {
        let low = h.trim().to_ascii_lowercase();
        if low.contains("nazwa_pliku") || low.contains("filename") || low == "nazwa" || low == "name"
        {
            return idx;
        }
    }
    0
}

fn find_matching_placed_group<'a>(
    groups: &'a [PlacedPartGroup],
    csv_lower: &str,
    csv_code_norm: &str,
) -> Option<&'a PlacedPartGroup> {
    if csv_lower.is_empty() {
        return None;
    }
    // 1. Dokładne dopasowanie nazwy (bez rozszerzenia)
    if let Some(g) = groups.iter().find(|g| g.stem_lower == csv_lower) {
        return Some(g);
    }
    // 2. Dopasowanie po znormalizowanym kodzie (np. `S1_02` ⇔ `SZ-01-02`)
    if !csv_code_norm.is_empty() {
        if let Some(g) = groups.iter().find(|g| g.code_norm == csv_code_norm) {
            return Some(g);
        }
    }
    // 3. Dopasowanie podciągiem (np. nazwa DXF ma dopisane wymiary `_1900x482`)
    groups
        .iter()
        .find(|g| g.stem_lower.contains(csv_lower) || csv_lower.contains(g.stem_lower.as_str()))
}

fn strip_known_ext(s: &str) -> &str {
    for ext in [".dxf", ".DXF", ".step", ".STEP", ".stp", ".STP", ".scx", ".SCX"] {
        if let Some(stripped) = s.strip_suffix(ext) {
            return stripped;
        }
    }
    s
}

fn format_csv_coord(v: f64) -> String {
    let rounded = (v * 10.0).round() / 10.0;
    if (rounded - rounded.round()).abs() < 1e-6 {
        format!("{:.0}", rounded)
    } else {
        format!("{:.1}", rounded)
    }
}

fn format_csv_angle(deg: f64) -> String {
    let norm = deg.rem_euclid(360.0);
    let rounded = (norm * 10.0).round() / 10.0;
    let rounded = if (rounded - 360.0).abs() < 1e-6 {
        0.0
    } else {
        rounded
    };
    if (rounded - rounded.round()).abs() < 1e-6 {
        format!("{:.0}", rounded)
    } else {
        format!("{:.1}", rounded)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nesting::NestedPartInstance;

    #[test]
    fn updates_csv_columns_35_to_38_with_top_left_coords_and_equivalent_codes() {
        let sample_csv = "\
Kolumna1;Kolumna2;Kolumna3;Kolumna4;Kolumna5;Kolumna6;Kolumna7;Kolumna8;Kolumna9;Kolumna10;Kolumna11;Kolumna12;Kolumna13;Kolumna14;Kolumna15;Kolumna16;Kolumna17;Kolumna18;Kolumna19;Kolumna20;Kolumna21;Kolumna22;Zakladka;Faktyczny_Material;Nr_Szafki;Wiercenia;Obrot_Nesting;Nazwa_Pliku\r\n\
FORMATKA_WIOR;1900;482;18;1;Bok lewy;;;;;;;\"PCV; obie\";6950;;;WIOROWA;LUMENA;;;;0;2K1D;BIALA 18;S1;NIE;0;S1_02_Bok_lewy\r\n\
FORMATKA_WIOR;784;482;18;1;Wieniec dolny;;;;;;;;6950;;;WIOROWA;LUMENA;;;;0;1D0K;BIALA 18;S1;NIE;0;S1_05_Wieniec_dolny\r\n";

        // Płyta 2800 × 2070: formatka SZ-01-02_Bok_lewy_1900x482 leży w górnym lewym rogu (min_x=10, max_y=2060)
        // -> od górnego lewego rogu: X=10, Y=2070-2060=10, Obrot=0, Plyta=1
        let sheet = NestedSheet {
            sheet_index: 0,
            material_group: "BIALA 18".to_string(),
            sheet_length: 2800.0,
            sheet_width: 2070.0,
            trim_mm: 10.0,
            placed: vec![NestedPartInstance {
                part_id: 101,
                copy_index: 1,
                name: "SZ-01-02_Bok_lewy_1900x482".to_string(),
                reflected: false,
                rotation_deg: 90.0,
                tx: 10.0,
                ty: 1578.0,
                transformed_contour: vec![
                    [10.0, 1578.0],
                    [1910.0, 1578.0],
                    [1910.0, 2060.0],
                    [10.0, 2060.0],
                ],
                label_center: [960.0, 1819.0],
                bbox_w: 1900.0,
                bbox_h: 482.0,
                area_mm2: 1900.0 * 482.0,
                paired_slant: false,
                inside_frame: false,
                frozen: false,
            }],
            used_area_mm2: 1900.0 * 482.0,
            utilization_pct: 15.8,
            waste_m2: 4.88,
            mirrored_instances: 0,
            paired_instances: 0,
            frame_nested_instances: 0,
        };

        let (out, stats) = update_csv_with_nesting_str(sample_csv, &[sheet]).unwrap();
        assert_eq!(stats.total_rows, 2);
        assert_eq!(stats.matched_rows, 1);
        assert_eq!(stats.unmatched_rows, 1);

        let mut rdr = csv::ReaderBuilder::new()
            .delimiter(b';')
            .flexible(true)
            .has_headers(false)
            .from_reader(out.as_bytes());
        let recs: Vec<_> = rdr.records().map(|r| r.unwrap()).collect();
        assert_eq!(recs[0].get(34), Some("Nest_Plyta"));
        assert_eq!(recs[0].get(35), Some("Nest_X"));
        assert_eq!(recs[0].get(36), Some("Nest_Y"));
        assert_eq!(recs[0].get(37), Some("Nest_Obrot"));

        // Wiersz 1 sparowany przez równoważny kod S1_02 ⇔ SZ-01-02
        assert_eq!(recs[1].get(12), Some("PCV; obie"));
        assert_eq!(recs[1].get(34), Some("1"));
        assert_eq!(recs[1].get(35), Some("10"));
        assert_eq!(recs[1].get(36), Some("10"));
        assert_eq!(recs[1].get(37), Some("90"));

        // Wiersz 2 niesparowany -> puste kolumny 35..38
        assert_eq!(recs[2].get(34), Some(""));
    }
}
