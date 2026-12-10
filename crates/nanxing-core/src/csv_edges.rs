//! Parser plików `.csv` z programów do rozkroju (parowanie obrzeży F1..F4 z formatkami).
//! Zgodny ze zweryfikowanym mapowaniem `<EdgeGroup>` w `NangXinPCDrillCAM`:
//! - Face 1: Dół (Y = 0)
//! - Face 2: Góra (Y = Width)
//! - Face 3: Lewo (X = 0)
//! - Face 4: Prawo (X = Length)

use crate::code_pattern::{detect_batch_code_pattern, normalize_equivalent_code};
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
struct PlacedInstanceCsv {
    sheet_no: usize,
    /// Współrzędna X lokalnego punktu (0, 0) formatki na płycie (Biesse .MNO: lewy dolny róg płyty, Y w górę)
    x_mno: f64,
    /// Współrzędna Y lokalnego punktu (0, 0) formatki na płycie (Biesse .MNO: lewy dolny róg płyty, Y w górę)
    y_mno: f64,
    /// Kąt obrotu CCW (przeciwnie do ruchu wskazówek zegara) względem rzeczywistej orientacji LPX × LPY w DXF
    deg_ccw: f64,
    /// Krótszy i dłuższy wymiar obwiedni formatki (do weryfikacji rozmiaru LPX × LPY z CSV)
    dim_min: f64,
    dim_max: f64,
    /// Czy formatka jest obrócona o wielokrotność 90° (dla kątów skośnych bbox jest szerszy niż LPX×LPY)
    is_axis_aligned: bool,
    stem_lower: String,
    code_norm: String,
}

/// Wczytuje plik `.csv`, paruje wiersze po symbolu/nazwie + wymiarach (`LPX × LPY`) + limicie ilości,
/// dopisuje od **kolumny 35** (`Nest_Plyta`, `Nest_X`, `Nest_Y`, `Nest_Obrot` — w bezpośrednim układzie
/// Biesse `.MNO`: lewy dolny róg `(0,0)`, Y w górę, `DEG` CCW) i zapisuje zaktualizowany plik na dysk.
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

/// Dzieli źródłowy plik `.csv` na osobne pliki CSV per płyta (o tych samych nazwach co wyeksportowane `.dxf`),
/// zawierające wyłącznie formatki ułożone na danej płycie wraz z ich pozycjami w kolumnach `35..38`.
/// Formatki z pierwotnego CSV nieużyte na żadnej płycie są pomijane.
/// Zwraca listę `(nazwa_pliku.csv, liczba_wierszy)` dla każdej wygenerowanej płyty.
pub fn export_split_csv_per_sheet_files(
    source_csv: &Path,
    out_dir: &Path,
    sheet_stems: &[String],
    sheets: &[NestedSheet],
) -> Result<Vec<(String, usize)>, String> {
    let bytes = fs::read(source_csv)
        .map_err(|e| format!("Nie można odczytać pliku CSV '{}': {e}", source_csv.display()))?;
    let (raw, enc) = decode_csv_bytes(&bytes);
    let per_sheet = split_csv_per_sheet_str(&raw, sheets)?;
    let mut written = Vec::with_capacity(per_sheet.len());
    for (idx, (csv_str, row_cnt)) in per_sheet.into_iter().enumerate() {
        let stem = sheet_stems
            .get(idx)
            .cloned()
            .unwrap_or_else(|| format!("ARKUSZ_{:02}", idx + 1));
        let fname = format!("{stem}.csv");
        let out_path = out_dir.join(&fname);
        let out_bytes = encode_csv_bytes(&csv_str, enc);
        fs::write(&out_path, out_bytes)
            .map_err(|e| format!("Nie można zapisać pliku CSV '{}': {e}", out_path.display()))?;
        written.push((fname, row_cnt));
    }
    Ok(written)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CsvEncoding {
    Utf8,
    Utf8Bom,
    Utf16LeBom,
    Utf16BeBom,
    Cp1250,
}

impl CsvEncoding {
    pub fn label(self) -> &'static str {
        match self {
            CsvEncoding::Utf8 => "UTF-8",
            CsvEncoding::Utf8Bom => "UTF-8 BOM",
            CsvEncoding::Utf16LeBom => "UTF-16 LE",
            CsvEncoding::Utf16BeBom => "UTF-16 BE",
            CsvEncoding::Cp1250 => "Windows-1250",
        }
    }
}

/// Pełny dokument tabeli CSV wczytany do podglądu, sortowania, grupowania i edycji.
/// Zachowuje oryginalne kodowanie (UTF-8/BOM/UTF-16/CP1250), separator (`;` / `,`) oraz końce linii (CRLF/LF).
#[derive(Debug, Clone)]
pub struct CsvTableDocument {
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub delimiter: u8,
    pub use_crlf: bool,
    pub encoding: CsvEncoding,
}

impl CsvTableDocument {
    /// Wczytuje plik `.csv` z dysku do struktury tabelarycznej.
    pub fn load_from_file(path: &Path) -> Result<Self, String> {
        let bytes = fs::read(path)
            .map_err(|e| format!("Nie można odczytać pliku CSV '{}': {e}", path.display()))?;
        let (raw, encoding) = decode_csv_bytes(&bytes);
        Self::parse_str(&raw, encoding)
    }

    /// Parsuje treść CSV do struktury tabelarycznej, wyrównując długość wszystkich wierszy do liczby kolumn.
    pub fn parse_str(csv_text: &str, encoding: CsvEncoding) -> Result<Self, String> {
        let body = csv_text.strip_prefix('\u{feff}').unwrap_or(csv_text);
        let use_crlf = body.contains("\r\n");
        let first_line = body.lines().next().unwrap_or("");
        let delimiter = if first_line.contains(';') { b';' } else { b',' };

        let mut rdr = csv::ReaderBuilder::new()
            .delimiter(delimiter)
            .flexible(true)
            .has_headers(false)
            .from_reader(body.as_bytes());

        let mut all_rows: Vec<Vec<String>> = Vec::new();
        for rec in rdr.records() {
            let rec = rec.map_err(|e| format!("Błąd parsowania CSV: {e}"))?;
            all_rows.push(rec.iter().map(|s| s.to_string()).collect());
        }

        if all_rows.is_empty() {
            return Err("Plik CSV jest pusty".to_string());
        }

        let max_cols = all_rows.iter().map(Vec::len).max().unwrap_or(0);
        let mut headers = all_rows.remove(0);
        if headers.len() < max_cols {
            let start = headers.len();
            for i in start..max_cols {
                headers.push(format!("Kolumna{}", i + 1));
            }
        }

        let mut rows = Vec::with_capacity(all_rows.len());
        for mut row in all_rows {
            if row.iter().all(|c| c.trim().is_empty()) {
                continue;
            }
            if row.len() < max_cols {
                row.resize(max_cols, String::new());
            }
            rows.push(row);
        }

        Ok(Self {
            headers,
            rows,
            delimiter,
            use_crlf,
            encoding,
        })
    }

    /// Serializuje tabelę i zapisuje na dysk w oryginalnym kodowaniu i formacie separatora.
    pub fn save_to_file(&self, path: &Path) -> Result<(), String> {
        let col_count = self.headers.len();
        let mut all = Vec::with_capacity(self.rows.len() + 1);
        all.push(self.headers.clone());
        for row in &self.rows {
            let mut r = row.clone();
            r.resize(col_count, String::new());
            all.push(r);
        }
        let text = serialize_csv_rows(&all, self.delimiter, self.use_crlf, false)?;
        let bytes = encode_csv_bytes(&text, self.encoding);
        fs::write(path, bytes)
            .map_err(|e| format!("Nie można zapisać pliku CSV '{}': {e}", path.display()))
    }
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

struct ParsedCsvJob {
    has_bom: bool,
    use_crlf: bool,
    delimiter: u8,
    header: Vec<String>,
    /// Dla każdego wiersza danych: `(wiersz_bazowy, dopasowane_indeksy_w_all_placed)`
    matched_rows: Vec<(Vec<String>, Vec<usize>)>,
    all_placed: Vec<PlacedInstanceCsv>,
    stats: CsvNestUpdateStats,
}

fn match_csv_rows_to_sheets(csv_text: &str, sheets: &[NestedSheet]) -> Result<ParsedCsvJob, String> {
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

    // 1. Wykryj kolumny: nazwa pliku, wymiary (LPX, LPY) oraz ilość (Kolumna5)
    let name_col = detect_csv_name_column(&rows[0]);
    let (lpx_col, lpy_col, qty_col) = detect_csv_dim_and_qty_columns(&rows[0]);

    // 2. Zbuduj płaską listę WSZYSTKICH ułożonych sztuk w docelowym układzie Biesse .MNO
    let part_names_pool: Vec<String> = sheets
        .iter()
        .flat_map(|s| s.placed.iter().map(|i| i.name.clone()))
        .collect();
    let nest_pattern = detect_batch_code_pattern(&part_names_pool);

    let mut all_placed: Vec<PlacedInstanceCsv> = Vec::with_capacity(part_names_pool.len());
    for (s_idx, sheet) in sheets.iter().enumerate() {
        for inst in &sheet.placed {
            let stem = strip_known_ext(inst.name.trim());
            let code_raw = nest_pattern.extract(stem);
            let deg_ccw = inst.rotation_deg.rem_euclid(360.0);
            let rem90 = deg_ccw % 90.0;
            let is_axis_aligned = rem90 < 0.5 || (90.0 - rem90) < 0.5;
            all_placed.push(PlacedInstanceCsv {
                sheet_no: s_idx + 1,
                x_mno: inst.tx,
                y_mno: inst.ty,
                deg_ccw,
                dim_min: inst.bbox_w.min(inst.bbox_h),
                dim_max: inst.bbox_w.max(inst.bbox_h),
                is_axis_aligned,
                stem_lower: stem.to_ascii_lowercase(),
                code_norm: normalize_equivalent_code(&code_raw),
            });
        }
    }
    all_placed.sort_by(|a, b| {
        a.sheet_no
            .cmp(&b.sheet_no)
            .then_with(|| a.x_mno.total_cmp(&b.x_mno))
            .then_with(|| a.y_mno.total_cmp(&b.y_mno))
    });
    let mut used = vec![false; all_placed.len()];

    let csv_names: Vec<String> = rows
        .iter()
        .skip(1)
        .filter_map(|r| r.get(name_col).map(|s| s.trim().to_string()))
        .filter(|s| !s.is_empty())
        .collect();
    let csv_pattern = detect_batch_code_pattern(&csv_names);

    let min_cols = CSV_NEST_START_COL_IDX + 4;
    let mut header = rows[0].clone();
    if header.len() < min_cols {
        header.resize(min_cols, String::new());
    }
    header[CSV_NEST_START_COL_IDX] = "Nest_Plyta".to_string();
    header[CSV_NEST_START_COL_IDX + 1] = "Nest_X".to_string();
    header[CSV_NEST_START_COL_IDX + 2] = "Nest_Y".to_string();
    header[CSV_NEST_START_COL_IDX + 3] = "Nest_Obrot".to_string();

    let mut matched_rows: Vec<(Vec<String>, Vec<usize>)> = Vec::with_capacity(rows.len());
    let mut stats = CsvNestUpdateStats::default();

    for mut row in rows.into_iter().skip(1) {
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

        let csv_lpx = parse_pos_f64(row.get(lpx_col).map(String::as_str));
        let csv_lpy = parse_pos_f64(row.get(lpy_col).map(String::as_str));
        let csv_dims = match (csv_lpx, csv_lpy) {
            (Some(a), Some(b)) if a > 1.0 && b > 1.0 => Some((a.min(b), a.max(b))),
            _ => None,
        };
        let max_qty = parse_pos_usize(row.get(qty_col).map(String::as_str));

        let indices = collect_matching_placed_indices(
            &all_placed,
            &used,
            &csv_lower,
            &csv_code_norm,
            csv_dims,
            max_qty,
        );
        if !indices.is_empty() {
            stats.matched_rows += 1;
            for &idx in &indices {
                used[idx] = true;
            }
        } else {
            stats.unmatched_rows += 1;
        }
        matched_rows.push((row, indices));
    }

    Ok(ParsedCsvJob {
        has_bom,
        use_crlf,
        delimiter,
        header,
        matched_rows,
        all_placed,
        stats,
    })
}

fn serialize_csv_rows(
    rows: &[Vec<String>],
    delimiter: u8,
    use_crlf: bool,
    has_bom: bool,
) -> Result<String, String> {
    let mut wtr = csv::WriterBuilder::new()
        .delimiter(delimiter)
        .terminator(if use_crlf {
            csv::Terminator::CRLF
        } else {
            csv::Terminator::Any(b'\n')
        })
        .from_writer(Vec::new());

    for row in rows {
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
    Ok(out)
}

fn fill_nest_columns(row: &mut [String], all_placed: &[PlacedInstanceCsv], indices: &[usize]) {
    if indices.is_empty() {
        row[CSV_NEST_START_COL_IDX].clear();
        row[CSV_NEST_START_COL_IDX + 1].clear();
        row[CSV_NEST_START_COL_IDX + 2].clear();
        row[CSV_NEST_START_COL_IDX + 3].clear();
    } else {
        row[CSV_NEST_START_COL_IDX] = indices
            .iter()
            .map(|&i| all_placed[i].sheet_no.to_string())
            .collect::<Vec<_>>()
            .join("|");
        row[CSV_NEST_START_COL_IDX + 1] = indices
            .iter()
            .map(|&i| format_csv_coord(all_placed[i].x_mno))
            .collect::<Vec<_>>()
            .join("|");
        row[CSV_NEST_START_COL_IDX + 2] = indices
            .iter()
            .map(|&i| format_csv_coord(all_placed[i].y_mno))
            .collect::<Vec<_>>()
            .join("|");
        row[CSV_NEST_START_COL_IDX + 3] = indices
            .iter()
            .map(|&i| format_csv_angle(all_placed[i].deg_ccw))
            .collect::<Vec<_>>()
            .join("|");
    }
}

/// Uzupełnia kolumnę 25 (`Nr_Szafki`, indeks 24) pełnym kodem formatki (np. `S1_03`, `SZ-06-12`, `SZ2-50`)
/// wyciągniętym z nazwy pliku (`Nazwa_Pliku`), zachowując niezmienioną pełną nazwę w kolumnie 28.
fn update_col25_full_part_code(
    header: &[String],
    row: &mut [String],
    name_col: usize,
    pattern: &crate::code_pattern::BatchCodePattern,
) {
    let col25_idx = header
        .iter()
        .position(|h| h.trim().eq_ignore_ascii_case("Nr_Szafki"))
        .or_else(|| if header.len() >= 28 { Some(24) } else { None });
    let Some(idx25) = col25_idx else {
        return;
    };
    if idx25 >= row.len() || name_col >= row.len() {
        return;
    }
    let stem = strip_known_ext(row[name_col].trim());
    if stem.is_empty() {
        return;
    }
    let extracted = pattern.extract(stem);
    let ex = extracted.trim();
    let cur = row[idx25].trim();
    let ex_has_sep = ex.contains('_') || ex.contains('-');
    let cur_has_sep = cur.contains('_') || cur.contains('-');
    if !ex.is_empty() && (ex_has_sep || cur.is_empty() || (!cur_has_sep && ex.len() > cur.len())) {
        row[idx25] = ex.to_string();
    }
}

/// Wersja operująca w pamięci na treści CSV (aktualizacja 1 wspólnego pliku CSV).
pub fn update_csv_with_nesting_str(
    csv_text: &str,
    sheets: &[NestedSheet],
) -> Result<(String, CsvNestUpdateStats), String> {
    let job = match_csv_rows_to_sheets(csv_text, sheets)?;
    let name_col = detect_csv_name_column(&job.header);
    let names_pool: Vec<String> = job
        .matched_rows
        .iter()
        .filter_map(|(r, _)| r.get(name_col).map(|s| s.trim().to_string()))
        .filter(|s| !s.is_empty())
        .collect();
    let csv_pat = detect_batch_code_pattern(&names_pool);

    let mut out_rows = Vec::with_capacity(job.matched_rows.len() + 1);
    let header_ref = job.header.clone();
    out_rows.push(job.header);
    for (mut row, indices) in job.matched_rows {
        update_col25_full_part_code(&header_ref, &mut row, name_col, &csv_pat);
        fill_nest_columns(&mut row, &job.all_placed, &indices);
        out_rows.push(row);
    }
    let out = serialize_csv_rows(&out_rows, job.delimiter, job.use_crlf, job.has_bom)?;
    Ok((out, job.stats))
}

/// Wersja operująca w pamięci: tnie CSV na osobne treści per płyta (1 plik = 1 płyta).
/// Zwraca wektor `(treść_csv, liczba_wierszy_formatek)` odpowiadający 1:1 tablicy `sheets`.
pub fn split_csv_per_sheet_str(
    csv_text: &str,
    sheets: &[NestedSheet],
) -> Result<Vec<(String, usize)>, String> {
    let job = match_csv_rows_to_sheets(csv_text, sheets)?;
    let name_col = detect_csv_name_column(&job.header);
    let names_pool: Vec<String> = job
        .matched_rows
        .iter()
        .filter_map(|(r, _)| r.get(name_col).map(|s| s.trim().to_string()))
        .filter(|s| !s.is_empty())
        .collect();
    let csv_pat = detect_batch_code_pattern(&names_pool);

    let mut result = Vec::with_capacity(sheets.len());

    for s_idx in 0..sheets.len() {
        let sheet_no = s_idx + 1;
        let mut sheet_rows: Vec<Vec<String>> = Vec::new();
        sheet_rows.push(job.header.clone());

        for (base_row, indices) in &job.matched_rows {
            let on_this_sheet: Vec<usize> = indices
                .iter()
                .copied()
                .filter(|&i| job.all_placed[i].sheet_no == sheet_no)
                .collect();
            if on_this_sheet.is_empty() {
                continue;
            }
            let mut r = base_row.clone();
            update_col25_full_part_code(&job.header, &mut r, name_col, &csv_pat);
            fill_nest_columns(&mut r, &job.all_placed, &on_this_sheet);
            sheet_rows.push(r);
        }

        let row_cnt = sheet_rows.len().saturating_sub(1);
        let csv_str =
            serialize_csv_rows(&sheet_rows, job.delimiter, job.use_crlf, job.has_bom)?;
        result.push((csv_str, row_cnt));
    }

    Ok(result)
}

/// Dane wejściowe pojedynczej formatki do wygenerowania produkcyjnego pliku CSV (28 kolumn ERP).
#[derive(Debug, Clone)]
pub struct ProductionCsvPartInput {
    pub file_name: String,
    pub length: f64,
    pub width: f64,
    pub thickness: f64,
    pub quantity: usize,
    pub material: String,
    pub has_drills: bool,
    pub edges: EdgeBanding,
    /// Kontur 2D panelu z flagami `Point2::banded` (z parsera STEP — wykrywa również skosy `1S`/`2S`).
    pub banded_outline: Vec<crate::model::Point2>,
}

/// Tworzy kompletny produkcyjny dokument CSV (28 kolumn ERP) z listy formatek STEP/DXF/ręcznych.
/// W kolumnie 25 (`Nr_Szafki`) zapisuje pełny kod formatki (np. `S1_03`, `SZ-06-12`, `SZ2-50`),
/// a w kolumnie 28 (`Nazwa_Pliku`) pełną nazwę pliku bez rozszerzenia.
pub fn build_production_csv_from_parts(
    parts: &[ProductionCsvPartInput],
    client: &str,
    order_no: &str,
) -> CsvTableDocument {
    let headers: Vec<String> = vec![
        "Kolumna1", "Kolumna2", "Kolumna3", "Kolumna4", "Kolumna5", "Kolumna6", "Kolumna7",
        "Kolumna8", "Kolumna9", "Kolumna10", "Kolumna11", "Kolumna12", "Kolumna13", "Kolumna14",
        "Kolumna15", "Kolumna16", "Kolumna17", "Kolumna18", "Kolumna19", "Kolumna20", "Kolumna21",
        "Kolumna22", "Zakladka", "Faktyczny_Material", "Nr_Szafki", "Wiercenia", "Obrot_Nesting",
        "Nazwa_Pliku",
    ]
    .into_iter()
    .map(String::from)
    .collect();

    let names_pool: Vec<String> = parts
        .iter()
        .map(|p| strip_known_ext(&p.file_name).to_string())
        .collect();
    let pat = detect_batch_code_pattern(&names_pool);
    let has_edge_source = parts.iter().any(|p| {
        p.edges.active_count() > 0 || p.banded_outline.iter().any(|pt| pt.banded)
    });
    let edge_templates = crate::edge_code::default_part_edge_templates(true);

    let mut rows: Vec<Vec<String>> = Vec::with_capacity(parts.len());
    for p in parts {
        if p.quantity == 0 || p.length <= 0.0 || p.width <= 0.0 {
            continue;
        }
        let stem = strip_known_ext(&p.file_name).to_string();
        let full_code = pat.extract(&stem);
        let mat_clean = p.material.trim();
        let mat_base = if mat_clean.to_ascii_uppercase().contains("MDF") {
            "MDF"
        } else {
            "WIOROWA"
        };
        let zakladka = crate::edge_code::format_edge_code(
            &stem,
            &p.banded_outline,
            &p.edges,
            p.length,
            p.width,
            has_edge_source,
            &edge_templates,
        )
        .code;

        let mut rec = vec![String::new(); 28];
        rec[0] = "FORMATKA_WIOR".to_string();
        rec[1] = fmt_csv_num_clean(p.length);
        rec[2] = fmt_csv_num_clean(p.width);
        rec[3] = fmt_csv_num_clean(p.thickness);
        rec[4] = p.quantity.to_string();
        rec[5] = stem.clone();
        rec[13] = order_no.trim().to_string();
        rec[16] = mat_base.to_string();
        rec[17] = client.trim().to_string();
        rec[21] = "0".to_string();
        rec[22] = zakladka;
        rec[23] = mat_clean.to_string();
        rec[24] = full_code; // Kolumna 25: Nr_Szafki = pełny kod formatki (S1_03, SZ-06-12...)
        rec[25] = if p.has_drills { "TAK" } else { "NIE" }.to_string();
        rec[26] = "0".to_string();
        rec[27] = stem; // Kolumna 28: Nazwa_Pliku (pełna nazwa bez zmian)
        rows.push(rec);
    }

    CsvTableDocument {
        headers,
        rows,
        delimiter: b';',
        use_crlf: true,
        encoding: CsvEncoding::Utf8Bom,
    }
}

/// Wiersz ręcznie wpisanej formatki prostokątnej (do syntezy wirtualnego CSV w pamięci).
#[derive(Debug, Clone)]
pub struct ManualRectCsvRow {
    pub name: String,
    pub length: f64,
    pub width: f64,
    pub thickness: f64,
    pub quantity: usize,
    pub material: String,
    pub grain: crate::model::GrainDirection,
    /// `[Dół (F1), Góra (F2), Lewo (F3), Prawo (F4)]` — prosty przełącznik WŁ/WYŁ bez grubości.
    pub edges: [bool; 4],
}

fn fmt_csv_num_clean(v: f64) -> String {
    if (v - v.round()).abs() < 1e-3 {
        format!("{}", v.round() as i64)
    } else {
        format!("{v:.1}")
    }
}

/// Buduje wirtualny CSV w pamięci zgodny z naszym formatem (kolumny z nazwą, wymiarami, obrzeżami
/// F1..F4, grubością, materiałem, słojem i klientem; dopełniony do 34 kolumn pod pozycje Biesse 35..38).
pub fn build_manual_order_csv_string(client: &str, rows: &[ManualRectCsvRow]) -> String {
    let mut out_rows: Vec<Vec<String>> = Vec::with_capacity(rows.len() + 1);
    let mut header = vec![
        "Nazwa".to_string(),
        "Dlugosc".to_string(),
        "Szerokosc".to_string(),
        "Ilosc".to_string(),
        "F1_Dol".to_string(),
        "F2_Gora".to_string(),
        "F3_Lewo".to_string(),
        "F4_Prawo".to_string(),
        "Grubosc".to_string(),
        "Material".to_string(),
        "Sloj".to_string(),
        "Klient".to_string(),
    ];
    while header.len() < CSV_NEST_START_COL_IDX {
        header.push(String::new());
    }
    out_rows.push(header);

    let client_clean = client.trim().to_string();
    for r in rows {
        if r.quantity == 0 || r.length <= 0.0 || r.width <= 0.0 {
            continue;
        }
        let grain_lbl = match r.grain {
            crate::model::GrainDirection::Length => "X",
            crate::model::GrainDirection::Width => "Y",
            crate::model::GrainDirection::None => "",
        };
        let mut rec = vec![
            r.name.trim().to_string(),
            fmt_csv_num_clean(r.length),
            fmt_csv_num_clean(r.width),
            r.quantity.to_string(),
            if r.edges[0] { "1".to_string() } else { String::new() },
            if r.edges[1] { "1".to_string() } else { String::new() },
            if r.edges[2] { "1".to_string() } else { String::new() },
            if r.edges[3] { "1".to_string() } else { String::new() },
            fmt_csv_num_clean(r.thickness),
            r.material.trim().to_string(),
            grain_lbl.to_string(),
            client_clean.clone(),
        ];
        while rec.len() < CSV_NEST_START_COL_IDX {
            rec.push(String::new());
        }
        out_rows.push(rec);
    }

    serialize_csv_rows(&out_rows, b';', true, true).unwrap_or_default()
}

/// Zapisuje wirtualny CSV z pamięci do folderu eksportu (uzupełniając kolumny 35..38 pozycjami
/// Biesse `.MNO` oraz opcjonalnie generując osobne pliki CSV per płyta).
pub fn export_in_memory_csv_with_nesting(
    csv_text: &str,
    output_dir: &Path,
    csv_filename: &str,
    sheet_stems: &[String],
    sheets: &[NestedSheet],
    split_per_sheet: bool,
) -> Result<(CsvNestUpdateStats, usize), String> {
    let (updated_csv, stats) = update_csv_with_nesting_str(csv_text, sheets)?;
    let main_path = output_dir.join(csv_filename);
    fs::write(&main_path, updated_csv.as_bytes())
        .map_err(|e| format!("Nie można zapisać CSV '{}': {e}", main_path.display()))?;

    let mut split_cnt = 0usize;
    if split_per_sheet {
        let per_sheet = split_csv_per_sheet_str(csv_text, sheets)?;
        for (idx, (sheet_csv, row_cnt)) in per_sheet.into_iter().enumerate() {
            if row_cnt == 0 {
                continue;
            }
            let stem = sheet_stems
                .get(idx)
                .cloned()
                .unwrap_or_else(|| format!("ARKUSZ_{:02}", idx + 1));
            let p = output_dir.join(format!("{stem}.csv"));
            fs::write(&p, sheet_csv.as_bytes())
                .map_err(|e| format!("Nie można zapisać płytowego CSV '{}': {e}", p.display()))?;
            split_cnt += 1;
        }
    }

    Ok((stats, split_cnt))
}

/// Parsuje wiersze wklejone ze schowka (Excel / LibreOffice Calc / prosty CSV) do tabelki formatek.
/// Obsługuje separator `\t` (Excel) lub `;` / `,` oraz formaty:
/// - `Długość; Szerokość [; Szt [; Nazwa]]`
/// - `Nazwa; Długość; Szerokość [; Szt [; D; G; L; P [; Materiał [; Grubość]]]]`
pub fn parse_manual_rect_clipboard(
    text: &str,
    default_material: &str,
    default_thickness: f64,
    start_seq: usize,
) -> Vec<ManualRectCsvRow> {
    let mut out = Vec::new();
    let parse_f = |s: &str| -> Option<f64> {
        let t = s.trim().replace(',', ".");
        if t.is_empty() {
            return None;
        }
        t.parse::<f64>().ok()
    };
    let parse_edge_bool = |s: Option<&str>| -> bool {
        let t = s.unwrap_or("").trim().to_ascii_lowercase();
        if t.is_empty() || t == "0" || t == "-" || t == "nie" || t == "false" || t == "brak" {
            return false;
        }
        if let Ok(v) = t.replace(',', ".").parse::<f64>() {
            return v > 0.01;
        }
        true
    };

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let delim = if trimmed.contains('\t') {
            '\t'
        } else if trimmed.contains(';') {
            ';'
        } else {
            ','
        };
        let cols: Vec<&str> = trimmed.split(delim).map(|s| s.trim()).collect();
        if cols.len() < 2 {
            continue;
        }

        // Pomiń wiersz nagłówkowy
        let c0_low = cols[0].to_ascii_lowercase();
        if matches!(
            c0_low.as_str(),
            "nazwa" | "name" | "id" | "kod" | "dlugosc" | "długość" | "l" | "x"
        ) {
            continue;
        }

        let seq = start_seq + out.len() + 1;
        // Wariant A: kolumna 0 i 1 to liczby (`Długość; Szerokość [; Szt [; Nazwa]]`)
        if let (Some(l), Some(w)) = (parse_f(cols[0]), parse_f(cols[1])) {
            if l > 1.0 && w > 1.0 {
                let qty = cols
                    .get(2)
                    .and_then(|s| s.parse::<usize>().ok())
                    .unwrap_or(1)
                    .max(1);
                let name = cols
                    .get(3)
                    .filter(|s| !s.is_empty())
                    .map(|s| (*s).to_string())
                    .unwrap_or_else(|| format!("F{seq:02}"));
                let edges = [
                    parse_edge_bool(cols.get(4).copied()),
                    parse_edge_bool(cols.get(5).copied()),
                    parse_edge_bool(cols.get(6).copied()),
                    parse_edge_bool(cols.get(7).copied()),
                ];
                let material = cols
                    .get(8)
                    .filter(|s| !s.is_empty())
                    .map(|s| (*s).to_string())
                    .unwrap_or_else(|| default_material.to_string());
                let thickness = cols
                    .get(9)
                    .and_then(|s| parse_f(s))
                    .filter(|&v| v > 0.5)
                    .unwrap_or(default_thickness);
                out.push(ManualRectCsvRow {
                    name,
                    length: l,
                    width: w,
                    thickness,
                    quantity: qty,
                    material,
                    grain: crate::model::GrainDirection::None,
                    edges,
                });
            }
            continue;
        }

        // Wariant B: kolumna 0 to Nazwa, kolumny 1 i 2 to Długość i Szerokość
        if cols.len() >= 3 {
            if let (Some(l), Some(w)) = (parse_f(cols[1]), parse_f(cols[2])) {
                if l > 1.0 && w > 1.0 {
                    let name = if cols[0].is_empty() {
                        format!("F{seq:02}")
                    } else {
                        cols[0].to_string()
                    };
                    let qty = cols
                        .get(3)
                        .and_then(|s| s.parse::<usize>().ok())
                        .unwrap_or(1)
                        .max(1);
                    let edges = [
                        parse_edge_bool(cols.get(4).copied()),
                        parse_edge_bool(cols.get(5).copied()),
                        parse_edge_bool(cols.get(6).copied()),
                        parse_edge_bool(cols.get(7).copied()),
                    ];
                    let material = cols
                        .get(8)
                        .filter(|s| !s.is_empty())
                        .map(|s| (*s).to_string())
                        .unwrap_or_else(|| default_material.to_string());
                    let thickness = cols
                        .get(9)
                        .and_then(|s| parse_f(s))
                        .filter(|&v| v > 0.5)
                        .unwrap_or(default_thickness);
                    out.push(ManualRectCsvRow {
                        name,
                        length: l,
                        width: w,
                        thickness,
                        quantity: qty,
                        material,
                        grain: crate::model::GrainDirection::None,
                        edges,
                    });
                }
            }
        }
    }

    out
}

/// Parsuje kod oklejania w stylu `2K1D`, `1D0K`, `2K2D`, `2D0K`, `0D0K`
/// na tablicę 4 krawędzi `[F1_Dół, F2_Góra, F3_Lewo, F4_Prawo]` z uwzględnieniem,
/// które boki formatki (`length × width`) są długie (`D`), a które krótkie (`K`).
fn parse_zakladka_edges(code: &str, length: f64, width: f64) -> [bool; 4] {
    let up = code.trim().to_ascii_uppercase();
    if up.is_empty() {
        return [false; 4];
    }
    let bytes = up.as_bytes();
    let mut n_d: usize = 0;
    let mut n_k: usize = 0;
    for i in 0..bytes.len() {
        if bytes[i].is_ascii_digit() && i + 1 < bytes.len() {
            let cnt = (bytes[i] - b'0') as usize;
            match bytes[i + 1] {
                b'D' => n_d = cnt.min(2),
                b'K' => n_k = cnt.min(2),
                _ => {}
            }
        }
    }
    let mut edges = [false; 4];
    let (long_pair, short_pair) = if length >= width {
        ([0usize, 1usize], [2usize, 3usize])
    } else {
        ([2usize, 3usize], [0usize, 1usize])
    };
    for &idx in long_pair.iter().take(n_d) {
        edges[idx] = true;
    }
    for &idx in short_pair.iter().take(n_k) {
        edges[idx] = true;
    }
    edges
}

/// Wczytuje prostokątne formatki bezpośrednio z pliku `.csv` (obsługuje zarówno standardowy
/// format produkcyjny typu `LUMENA_GARBARCZYK_pelny.csv` z kolumnami `Kolumna2..5`,
/// `Zakladka`, `Faktyczny_Material`, `Nazwa_Pliku`, jak i prosty CSV z naszej tabelki).
/// Zwraca `(wykryty_klient, lista_wierszy)`.
pub fn load_manual_rect_rows_from_csv_file(
    path: &Path,
) -> Result<(String, Vec<ManualRectCsvRow>), String> {
    let bytes = fs::read(path)
        .map_err(|e| format!("Nie można odczytać pliku CSV '{}': {e}", path.display()))?;
    let (raw, _enc) = decode_csv_bytes(&bytes);
    parse_manual_rect_rows_from_csv_str(&raw)
}

pub fn parse_manual_rect_rows_from_csv_str(
    csv_text: &str,
) -> Result<(String, Vec<ManualRectCsvRow>), String> {
    let first_line = csv_text.lines().next().unwrap_or("");
    let delimiter = if first_line.contains(';') {
        b';'
    } else if first_line.contains('\t') {
        b'\t'
    } else {
        b','
    };

    let mut rdr = csv::ReaderBuilder::new()
        .delimiter(delimiter)
        .flexible(true)
        .has_headers(false)
        .from_reader(csv_text.as_bytes());

    let records: Vec<csv::StringRecord> = rdr.records().flatten().collect();
    if records.len() < 2 {
        return Err("Plik CSV nie zawiera wierszy danych formatek".to_string());
    }

    let header: Vec<String> = records[0]
        .iter()
        .map(|s| s.trim().trim_start_matches('\u{feff}').to_string())
        .collect();
    let find_col = |names: &[&str]| -> Option<usize> {
        header.iter().position(|h| {
            let low = h.to_ascii_lowercase();
            names.iter().any(|&n| low == n)
        })
    };

    let parse_f = |s: Option<&str>| -> Option<f64> {
        let t = s?.trim().replace(',', ".");
        if t.is_empty() {
            return None;
        }
        t.parse::<f64>().ok()
    };
    let parse_edge_bool = |s: Option<&str>| -> bool {
        let t = s.unwrap_or("").trim().to_ascii_lowercase();
        if t.is_empty() || t == "0" || t == "-" || t == "nie" || t == "false" || t == "brak" {
            return false;
        }
        if let Ok(v) = t.replace(',', ".").parse::<f64>() {
            return v > 0.01;
        }
        true
    };

    // Wykryj układ kolumn (standardowy produkcyjny `Kolumna1..22;Zakladka;Faktyczny_Material;...;Nazwa_Pliku`
    // vs prosty CSV `Nazwa;Dlugosc;Szerokosc;Ilosc;F1_Dol...`).
    let is_standard_prod = find_col(&["kolumna2"]).is_some()
        && find_col(&["kolumna3"]).is_some()
        && (find_col(&["nazwa_pliku"]).is_some() || find_col(&["faktyczny_material"]).is_some());

    let col_len = find_col(&["dlugosc", "długość", "length", "lpx", "kolumna2"]).unwrap_or(1);
    let col_wid = find_col(&["szerokosc", "szerokość", "width", "lpy", "kolumna3"]).unwrap_or(2);
    let col_thk = find_col(&["grubosc", "grubość", "thickness", "lpz", "kolumna4"]);
    let col_qty = find_col(&["ilosc", "ilość", "szt", "qty", "quantity", "kolumna5"]);
    let col_name = find_col(&["nazwa_pliku", "nazwa", "name", "kod", "id"]).or_else(|| {
        if is_standard_prod {
            Some(5)
        } else {
            Some(0)
        }
    });
    let col_desc = if is_standard_prod { Some(5) } else { None };
    let col_mat = find_col(&["faktyczny_material", "material", "materiał", "dekor"]);
    let col_client = find_col(&["klient", "client", "projekt", "kolumna18"]);
    let col_zakladka = find_col(&["zakladka", "zakładka", "oklejanie"]);
    let col_grain = find_col(&["sloj", "słój", "grain", "uslojenie"]);
    let col_f1 = find_col(&["f1_dol", "f1", "dol", "dół"]);
    let col_f2 = find_col(&["f2_gora", "f2", "gora", "góra"]);
    let col_f3 = find_col(&["f3_lewo", "f3", "lewo"]);
    let col_f4 = find_col(&["f4_prawo", "f4", "prawo"]);

    let mut detected_client = String::new();
    let mut rows = Vec::new();

    for rec in records.iter().skip(1) {
        let Some(length) = parse_f(rec.get(col_len)) else {
            continue;
        };
        let Some(width) = parse_f(rec.get(col_wid)) else {
            continue;
        };
        if length <= 1.0 || width <= 1.0 {
            continue;
        }
        let thickness = col_thk
            .and_then(|c| parse_f(rec.get(c)))
            .filter(|&v| v > 0.5)
            .unwrap_or(18.0);
        let quantity = col_qty
            .and_then(|c| rec.get(c))
            .and_then(|s| s.trim().parse::<usize>().ok())
            .unwrap_or(1)
            .max(1);

        let raw_name = col_name
            .and_then(|c| rec.get(c))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| col_desc.and_then(|c| rec.get(c)).map(str::trim).filter(|s| !s.is_empty()))
            .map(str::to_string)
            .unwrap_or_else(|| format!("F{:02}", rows.len() + 1));

        let material = col_mat
            .and_then(|c| rec.get(c))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Płyta")
            .to_string();

        if detected_client.is_empty() {
            if let Some(cl) = col_client
                .and_then(|c| rec.get(c))
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                detected_client = cl.to_string();
            }
        }

        let edges = if let Some(cz) = col_zakladka {
            parse_zakladka_edges(rec.get(cz).unwrap_or(""), length, width)
        } else if col_f1.is_some() || col_f2.is_some() || col_f3.is_some() || col_f4.is_some() {
            [
                col_f1.is_some_and(|c| parse_edge_bool(rec.get(c))),
                col_f2.is_some_and(|c| parse_edge_bool(rec.get(c))),
                col_f3.is_some_and(|c| parse_edge_bool(rec.get(c))),
                col_f4.is_some_and(|c| parse_edge_bool(rec.get(c))),
            ]
        } else {
            [false; 4]
        };

        let grain = col_grain
            .and_then(|c| rec.get(c))
            .map(|s| match s.trim().to_ascii_uppercase().as_str() {
                "X" | "L" | "LENGTH" | "DLUGOSC" => crate::model::GrainDirection::Length,
                "Y" | "W" | "WIDTH" | "SZEROKOSC" => crate::model::GrainDirection::Width,
                _ => crate::model::GrainDirection::None,
            })
            .unwrap_or(crate::model::GrainDirection::None);

        rows.push(ManualRectCsvRow {
            name: raw_name,
            length,
            width,
            thickness,
            quantity,
            material,
            grain,
            edges,
        });
    }

    if rows.is_empty() {
        return Err("Nie znaleziono poprawnych wierszy formatek (Długość × Szerokość) w CSV".to_string());
    }

    Ok((detected_client, rows))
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

fn detect_csv_dim_and_qty_columns(header: &[String]) -> (usize, usize, usize) {
    let find = |names: &[&str], fallback: usize| -> usize {
        for &n in names {
            if let Some((idx, _)) = header
                .iter()
                .enumerate()
                .find(|(_, h)| h.trim().eq_ignore_ascii_case(n))
            {
                return idx;
            }
        }
        fallback
    };
    let lpx = find(&["lpx", "dlugosc", "długość", "kolumna2"], 1);
    let lpy = find(&["lpy", "szerokosc", "szerokość", "kolumna3"], 2);
    let qty = find(&["ilosc", "ilość", "qty", "szt", "kolumna5"], 4);
    (lpx, lpy, qty)
}

fn parse_pos_f64(cell: Option<&str>) -> Option<f64> {
    let s = cell?.trim().replace(',', ".");
    if s.is_empty() {
        return None;
    }
    s.parse::<f64>().ok().filter(|v| v.is_finite() && *v > 0.0)
}

fn parse_pos_usize(cell: Option<&str>) -> Option<usize> {
    let v = parse_pos_f64(cell)?;
    let n = v.round() as usize;
    if n >= 1 { Some(n) } else { None }
}

fn dims_match(p: &PlacedInstanceCsv, csv_dims: Option<(f64, f64)>) -> bool {
    let Some((c_min, c_max)) = csv_dims else {
        return true;
    };
    if !p.is_axis_aligned || p.dim_min <= 1.0 || p.dim_max <= 1.0 {
        // Dla kątów skośnych (np. 30°) bbox po obrocie jest większy niż LPX×LPY — nie odrzucamy fałszywie
        return true;
    }
    const TOL_MM: f64 = 1.5;
    (p.dim_min - c_min).abs() <= TOL_MM && (p.dim_max - c_max).abs() <= TOL_MM
}

fn collect_matching_placed_indices(
    all_placed: &[PlacedInstanceCsv],
    used: &[bool],
    csv_lower: &str,
    csv_code_norm: &str,
    csv_dims: Option<(f64, f64)>,
    max_qty: Option<usize>,
) -> Vec<usize> {
    if csv_lower.is_empty() {
        return Vec::new();
    }

    let cap = |mut v: Vec<usize>| -> Vec<usize> {
        if let Some(limit) = max_qty {
            v.truncate(limit);
        }
        v
    };

    // 1. Dokładna nazwa + weryfikacja wymiarów LPX × LPY (±1.5 mm)
    let exact: Vec<usize> = all_placed
        .iter()
        .enumerate()
        .filter(|&(i, p)| !used[i] && p.stem_lower == csv_lower && dims_match(p, csv_dims))
        .map(|(i, _)| i)
        .collect();
    if !exact.is_empty() {
        return cap(exact);
    }

    // 2. Znormalizowany kod (np. `S1_17` ⇔ `SZ-01-17`) + weryfikacja wymiarów LPX × LPY
    if !csv_code_norm.is_empty() {
        let by_code: Vec<usize> = all_placed
            .iter()
            .enumerate()
            .filter(|&(i, p)| !used[i] && p.code_norm == csv_code_norm && dims_match(p, csv_dims))
            .map(|(i, _)| i)
            .collect();
        if !by_code.is_empty() {
            return cap(by_code);
        }
    }

    // 3. Podciąg nazwy + weryfikacja wymiarów LPX × LPY
    let by_sub: Vec<usize> = all_placed
        .iter()
        .enumerate()
        .filter(|&(i, p)| {
            !used[i]
                && (p.stem_lower.contains(csv_lower) || csv_lower.contains(p.stem_lower.as_str()))
                && dims_match(p, csv_dims)
        })
        .map(|(i, _)| i)
        .collect();
    if !by_sub.is_empty() {
        return cap(by_sub);
    }

    Vec::new()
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
    fn updates_csv_columns_35_to_38_with_biesse_mno_pose_and_multi_piece_rows() {
        let sample_csv = "\
Kolumna1;Kolumna2;Kolumna3;Kolumna4;Kolumna5;Kolumna6;Kolumna7;Kolumna8;Kolumna9;Kolumna10;Kolumna11;Kolumna12;Kolumna13;Kolumna14;Kolumna15;Kolumna16;Kolumna17;Kolumna18;Kolumna19;Kolumna20;Kolumna21;Kolumna22;Zakladka;Faktyczny_Material;Nr_Szafki;Wiercenia;Obrot_Nesting;Nazwa_Pliku\r\n\
FORMATKA_WIOR;1900;482;18;1;Bok lewy;;;;;;;\"PCV; obie\";6950;;;WIOROWA;LUMENA;;;;0;2K1D;BIALA 18;S1;NIE;0;S1_02_Bok_lewy\r\n\
FORMATKA_WIOR;382;477;18;2;Półka regulowana;;;;;;;;6950;;;WIOROWA;LUMENA;;;;0;1D0K;BIALA 18;S1;NIE;0;S1_17_Polka_regulowana\r\n\
FORMATKA_WIOR;784;482;18;1;Wieniec dolny;;;;;;;;6950;;;WIOROWA;LUMENA;;;;0;1D0K;BIALA 18;S1;NIE;0;S1_05_Wieniec_dolny\r\n";

        let make_inst = |part_id, copy_index, name: &str, rot, tx, ty, bw, bh| NestedPartInstance {
            part_id,
            copy_index,
            name: name.to_string(),
            reflected: false,
            rotation_deg: rot,
            tx,
            ty,
            transformed_contour: vec![[tx, ty], [tx + bw, ty], [tx + bw, ty + bh]],
            label_center: [tx + bw * 0.5, ty + bh * 0.5],
            bbox_w: bw,
            bbox_h: bh,
            area_mm2: bw * bh,
            paired_slant: false,
            inside_frame: false,
            frozen: false,
        };

        // Płyta 1 (2800 × 2070) i Płyta 2 (2800 × 2070) — układ Biesse .MNO
        // Symulujemy 2 osobne pliki STEP (part_id 102 i 103) dla 1 wiersza CSV `S1_17` (382×477, ilość=2)
        // rozłożone na dwóch różnych płytach, plus 1 sztukę z błędnym rozmiarem (999×999) do odrzucenia!
        let sheet1 = NestedSheet {
            sheet_index: 0,
            material_group: "BIALA 18".to_string(),
            sheet_length: 2800.0,
            sheet_width: 2070.0,
            trim_mm: 10.0,
            placed: vec![
                make_inst(101, 1, "SZ-01-02_Bok_lewy_1900x482", 90.0, 492.0, 10.0, 482.0, 1900.0),
                make_inst(102, 1, "SZ-01-17_Polka_regulowana_1", 0.0, 510.0, 10.0, 382.0, 477.0),
                // Fałszywy rozmiar dla tego samego symbolu — weryfikacja LPX×LPY musi go odrzucić!
                make_inst(199, 1, "SZ-01-17_Polka_zly_rozmiar", 0.0, 1200.0, 10.0, 999.0, 999.0),
            ],
            used_area_mm2: 30_000.0,
            utilization_pct: 15.8,
            waste_m2: 4.88,
            mirrored_instances: 0,
            paired_instances: 0,
            frame_nested_instances: 0,
            stock_sheet_id: None,
            stock_sheet_name: None,
            sheet_contour: None,
            remnants: vec![],
        };
        let sheet2 = NestedSheet {
            sheet_index: 1,
            material_group: "BIALA 18".to_string(),
            sheet_length: 2800.0,
            sheet_width: 2070.0,
            trim_mm: 10.0,
            placed: vec![make_inst(
                103,
                1,
                "SZ-01-17_Polka_regulowana_2",
                270.0,
                510.0,
                900.0,
                477.0,
                382.0,
            )],
            used_area_mm2: 18_000.0,
            utilization_pct: 8.0,
            waste_m2: 5.3,
            mirrored_instances: 0,
            paired_instances: 0,
            frame_nested_instances: 0,
            stock_sheet_id: None,
            stock_sheet_name: None,
            sheet_contour: None,
            remnants: vec![],
        };

        let sheets = [sheet1, sheet2];
        let (out, stats) = update_csv_with_nesting_str(sample_csv, &sheets).unwrap();
        assert_eq!(stats.total_rows, 3);
        assert_eq!(stats.matched_rows, 2);
        assert_eq!(stats.unmatched_rows, 1);

        let mut rdr = csv::ReaderBuilder::new()
            .delimiter(b';')
            .flexible(true)
            .has_headers(false)
            .from_reader(out.as_bytes());
        let recs: Vec<_> = rdr.records().map(|r| r.unwrap()).collect();
        assert_eq!(recs.len(), 4);
        assert_eq!(recs[0].get(34), Some("Nest_Plyta"));
        assert_eq!(recs[0].get(35), Some("Nest_X"));
        assert_eq!(recs[0].get(36), Some("Nest_Y"));
        assert_eq!(recs[0].get(37), Some("Nest_Obrot"));

        // S1_02 (1 sztuka -> czyste liczby)
        assert_eq!(recs[1].get(12), Some("PCV; obie"));
        assert_eq!(recs[1].get(34), Some("1"));
        assert_eq!(recs[1].get(35), Some("492"));
        assert_eq!(recs[1].get(36), Some("10"));
        assert_eq!(recs[1].get(37), Some("90"));

        // S1_17 (2 poprawne sztuki z Płyty 1 i Płyty 2; 3. sztuka 999×999 została odrzucona!)
        assert_eq!(recs[2].get(34), Some("1|2"));
        assert_eq!(recs[2].get(35), Some("510|510"));
        assert_eq!(recs[2].get(36), Some("10|900"));
        assert_eq!(recs[2].get(37), Some("0|270"));

        // S1_05 niesparowany -> puste kolumny 35..38
        assert_eq!(recs[3].get(34), Some(""));

        // Test cięcia CSV na osobne pliki per płyta (2 płyty -> 2 pliki CSV, bez nieużytego S1_05!)
        let split = split_csv_per_sheet_str(sample_csv, &sheets).unwrap();
        assert_eq!(split.len(), 2);
        // Płyta 1: ma S1_02 oraz 1. sztukę S1_17 (razem 2 wiersze danych, bez S1_05)
        assert_eq!(split[0].1, 2);
        let r1: Vec<_> = csv::ReaderBuilder::new()
            .delimiter(b';')
            .flexible(true)
            .has_headers(false)
            .from_reader(split[0].0.as_bytes())
            .records()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(r1.len(), 3); // nagłówek + 2 wiersze
        assert_eq!(r1[2].get(27), Some("S1_17_Polka_regulowana"));
        assert_eq!(r1[2].get(34), Some("1"));
        assert_eq!(r1[2].get(35), Some("510"));
        assert_eq!(r1[2].get(36), Some("10"));
        assert_eq!(r1[2].get(37), Some("0"));

        // Płyta 2: ma WYŁĄCZNIE 2. sztukę S1_17 (1 wiersz danych!)
        assert_eq!(split[1].1, 1);
        let r2: Vec<_> = csv::ReaderBuilder::new()
            .delimiter(b';')
            .flexible(true)
            .has_headers(false)
            .from_reader(split[1].0.as_bytes())
            .records()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(r2.len(), 2); // nagłówek + 1 wiersz
        assert_eq!(r2[1].get(27), Some("S1_17_Polka_regulowana"));
        assert_eq!(r2[1].get(34), Some("2"));
        assert_eq!(r2[1].get(35), Some("510"));
        assert_eq!(r2[1].get(36), Some("900"));
        assert_eq!(r2[1].get(37), Some("270"));

        // UTF-16 LE BOM round-trip (polskie znaki + średniki)
        let encoded_u16 = encode_csv_bytes(&out, CsvEncoding::Utf16LeBom);
        assert_eq!(&encoded_u16[..2], &[0xFF, 0xFE]);
        let (decoded_u16, enc) = decode_csv_bytes(&encoded_u16);
        assert_eq!(enc, CsvEncoding::Utf16LeBom);
        assert_eq!(decoded_u16, out);
    }

    #[test]
    fn manual_rect_clipboard_and_in_memory_csv_nesting_roundtrip() {
        use crate::dxf_writer::DxfExportOptions;
        use crate::model::GrainDirection;
        use crate::nesting::{NestConfig, NestEngineMode, NestInputPart};
        use crate::rect_nesting::pack_rectangular_sheet_with_demands;

        let pasted = "Nazwa\tDł\tSzer\tSzt\tD\tG\tL\tP\nBOK_L\t720\t560\t2\t1\t0\t1\t0\n564\t520\t2\tPOLKA\t1\t0\t0\t0\n";
        let rows = parse_manual_rect_clipboard(pasted, "Biały W980", 18.0, 0);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].name, "BOK_L");
        assert_eq!(rows[0].edges, [true, false, true, false]);
        assert_eq!(rows[1].name, "POLKA");
        assert_eq!(rows[1].quantity, 2);

        let csv_mem = build_manual_order_csv_string("Kowalski", &rows);
        assert!(csv_mem.contains("Kowalski"));
        assert!(csv_mem.contains("Biały W980"));

        let dxf_opts = DxfExportOptions::default();
        let parts: Vec<NestInputPart> = rows
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let edges = EdgeBanding {
                    face1_bottom: if r.edges[0] { 1.0 } else { 0.0 },
                    face2_top: if r.edges[1] { 1.0 } else { 0.0 },
                    face3_left: if r.edges[2] { 1.0 } else { 0.0 },
                    face4_right: if r.edges[3] { 1.0 } else { 0.0 },
                };
                NestInputPart::from_manual_rect(
                    200_000 + i as u64,
                    r.name.clone(),
                    &r.material,
                    r.length,
                    r.width,
                    r.thickness,
                    r.quantity,
                    GrainDirection::Length,
                    edges,
                    &dxf_opts,
                )
            })
            .collect();
        // Każda ręczna formatka ma warstwę KONTUR oraz STRZALKA (gdy słój != None)
        assert!(parts[0].scene.layers.iter().any(|l| l.name == "KONTUR"));
        assert!(parts[0].scene.layers.iter().any(|l| l.name == "STRZALKA"));
        assert_eq!(parts[0].material_group, "18mm · Biały W980");

        let mut demands: HashMap<u64, usize> = parts.iter().map(|p| (p.part_id, p.quantity)).collect();
        let mut counters = HashMap::new();
        let cfg = NestConfig {
            engine_mode: NestEngineMode::MaxRects,
            ..NestConfig::default()
        };
        let sheet = pack_rectangular_sheet_with_demands(
            0,
            "18mm · Biały W980",
            2800.0,
            2070.0,
            None,
            &[],
            &parts,
            &mut demands,
            &mut counters,
            &cfg,
        )
        .expect("sheet packed");
        assert_eq!(sheet.placed.len(), 4);

        let (updated_csv, stats) = update_csv_with_nesting_str(&csv_mem, &[sheet.clone()]).unwrap();
        assert_eq!(stats.matched_rows, 2);
        assert!(updated_csv.contains("Nest_Plyta"));

        let split = split_csv_per_sheet_str(&csv_mem, &[sheet]).unwrap();
        assert_eq!(split.len(), 1);
        assert_eq!(split[0].1, 2);
    }

    #[test]
    fn parses_standard_production_csv_into_manual_rect_rows() {
        let sample = "\
Kolumna1;Kolumna2;Kolumna3;Kolumna4;Kolumna5;Kolumna6;Kolumna7;Kolumna8;Kolumna9;Kolumna10;Kolumna11;Kolumna12;Kolumna13;Kolumna14;Kolumna15;Kolumna16;Kolumna17;Kolumna18;Kolumna19;Kolumna20;Kolumna21;Kolumna22;Zakladka;Faktyczny_Material;Nr_Szafki;Wiercenia;Obrot_Nesting;Nazwa_Pliku;;;;;;;Nest_Plyta;Nest_X;Nest_Y;Nest_Obrot
FORMATKA_WIOR;1900;482;18;1;Bok lewy;;;;;;;PCV krótka: obie;6950;;;WIOROWA;LUMENA_GARBARCZYK;;;;0;2K1D;BIALA 18;S1;NIE;0;S1_02_Bok_lewy;;;;;;;1;2160;132;90
FORMATKA_WIOR;340;298;18;2;Szuflada – dno;;;;;;;dno;6950;;;WIOROWA;LUMENA_GARBARCZYK;;;;0;0D0K;BIALA 18;S1;NIE;0;S1_12_Szuflada_dno;;;;;;;3;18;1704;0
FORMATKA_WIOR;1897;407;18;1;Drzwi;;;;;;;;6950;;;WIOROWA;LUMENA_GARBARCZYK;;;;0;2K2D;BIALA 18;S1;NIE;0;S1_08_Drzwi;;;;;;;2;2757;18;90
";
        let (client, rows) = parse_manual_rect_rows_from_csv_str(sample).expect("parse prod csv");
        assert_eq!(client, "LUMENA_GARBARCZYK");
        assert_eq!(rows.len(), 3);

        assert_eq!(rows[0].name, "S1_02_Bok_lewy");
        assert_eq!(rows[0].length, 1900.0);
        assert_eq!(rows[0].width, 482.0);
        assert_eq!(rows[0].thickness, 18.0);
        assert_eq!(rows[0].quantity, 1);
        assert_eq!(rows[0].material, "BIALA 18");
        // 2K1D przy length=1900 > width=482: 1 długa (F1) + 2 krótkie (F3, F4)
        assert_eq!(rows[0].edges, [true, false, true, true]);

        assert_eq!(rows[1].name, "S1_12_Szuflada_dno");
        assert_eq!(rows[1].quantity, 2);
        assert_eq!(rows[1].edges, [false, false, false, false]);

        assert_eq!(rows[2].name, "S1_08_Drzwi");
        assert_eq!(rows[2].edges, [true, true, true, true]);
    }
}
