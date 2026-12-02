//! Biblioteka arkuszy i trwała baza resztek (`Arkusze` w lewym panelu Nestingu v0.6.0).
//!
//! Obsługuje zarówno arkusze prostokątne o wpisanym wymiarze, arkusze zaimportowane z `.dxf`,
//! jak i resztki (także połączone kształty `L` z dwóch stykających się prostokątów) dodane
//! z ułożonych płyt. Zapis i odczyt odbywa się w czytelnym pliku tekstowym UTF-8 (`nanxing_sheets.tsv`).

use std::fs;
use std::path::Path;

use anyhow::Result;

use crate::dxf_reader::{load_dxf_part_from_path, polygon_unsigned_area};

#[derive(Debug, Clone)]
pub struct StockSheetEntry {
    pub id: u64,
    pub name: String,
    pub length: f64,
    pub width: f64,
    /// Zamknięty kontur zewnętrzny w mm (wierzchołki względem `(0, 0)` w lewym dolnym rogu obwiedni).
    pub contour: Vec<[f64; 2]>,
    pub area_mm2: f64,
    pub is_rectangular: bool,
    /// Czy zaznaczony do wykorzystania w najbliższym nestingu.
    pub selected: bool,
    /// Czy resztka została już wykorzystana i wyeksportowana (zgaszony wygląd na liście).
    pub used: bool,
}

impl StockSheetEntry {
    pub fn new_rectangle(id: u64, name: String, length: f64, width: f64, selected: bool) -> Self {
        let l = length.max(10.0);
        let w = width.max(10.0);
        let contour = vec![[0.0, 0.0], [l, 0.0], [l, w], [0.0, w]];
        Self {
            id,
            name,
            length: l,
            width: w,
            contour,
            area_mm2: l * w,
            is_rectangular: true,
            selected,
            used: false,
        }
    }

    pub fn from_contour(id: u64, name: String, raw_contour: &[[f64; 2]], selected: bool) -> Self {
        if raw_contour.len() < 3 {
            return Self::new_rectangle(id, name, 1000.0, 1000.0, selected);
        }
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for p in raw_contour {
            min_x = min_x.min(p[0]);
            min_y = min_y.min(p[1]);
            max_x = max_x.max(p[0]);
            max_y = max_y.max(p[1]);
        }
        let l = (max_x - min_x).max(1.0);
        let w = (max_y - min_y).max(1.0);
        let contour: Vec<[f64; 2]> = raw_contour
            .iter()
            .map(|p| [p[0] - min_x, p[1] - min_y])
            .collect();
        let area_mm2 = polygon_unsigned_area(&contour).max(1.0);
        let bbox_area = (l * w).max(1.0);
        let is_rectangular = contour.len() == 4 && (area_mm2 - bbox_area).abs() <= bbox_area * 0.005;

        Self {
            id,
            name,
            length: l,
            width: w,
            contour,
            area_mm2,
            is_rectangular,
            selected,
            used: false,
        }
    }

    pub fn from_dxf_path(id: u64, path: &Path, selected: bool) -> Result<Self> {
        let imp = load_dxf_part_from_path(path)?;
        Ok(Self::from_contour(id, imp.name, &imp.outer_contour, selected))
    }
}

/// Generuje kolejny krótki, prosty do napisania markerem na krawędzi kod resztki (`R01`, `R02`, …).
pub fn next_remnant_code(existing: &[StockSheetEntry], extra_codes: &[String]) -> String {
    let mut max_num = 0u32;
    for name in existing
        .iter()
        .map(|e| e.name.as_str())
        .chain(extra_codes.iter().map(String::as_str))
    {
        let trimmed = name.trim();
        let token = trimmed
            .split(|c: char| c == ' ' || c == '_' || c == '-' || c == '·')
            .next()
            .unwrap_or(trimmed);
        if let Some(rest) = token.strip_prefix('R').or_else(|| token.strip_prefix('r')) {
            if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()) {
                if let Ok(n) = rest.parse::<u32>() {
                    max_num = max_num.max(n);
                }
            }
        }
    }
    format!("R{:02}", max_num + 1)
}

pub fn save_stock_sheets(path: &Path, entries: &[StockSheetEntry]) -> Result<(), String> {
    let mut out = String::from("# Nanxing Converter v0.6.0 — baza arkuszy i resztek\n");
    for e in entries {
        let safe_name = e.name.replace(['\t', '\r', '\n'], " ");
        let pts_str: String = e
            .contour
            .iter()
            .map(|p| format!("{:.2},{:.2}", p[0], p[1]))
            .collect::<Vec<_>>()
            .join(";");
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\t{:.2}\t{:.2}\t{}\n",
            e.id,
            if e.selected { 1 } else { 0 },
            if e.used { 1 } else { 0 },
            safe_name.trim(),
            e.length,
            e.width,
            pts_str,
        ));
    }
    fs::write(path, out.as_bytes())
        .map_err(|err| format!("Nie można zapisać bazy arkuszy '{}': {err}", path.display()))
}

pub fn load_stock_sheets(path: &Path) -> Vec<StockSheetEntry> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    parse_stock_sheets_str(&text)
}

pub fn parse_stock_sheets_str(text: &str) -> Vec<StockSheetEntry> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 7 {
            continue;
        }
        let Ok(id) = cols[0].parse::<u64>() else {
            continue;
        };
        let selected = cols[1].trim() == "1" || cols[1].trim().eq_ignore_ascii_case("true");
        let used = cols[2].trim() == "1" || cols[2].trim().eq_ignore_ascii_case("true");
        let name = cols[3].trim().to_string();
        let length = cols[4].parse::<f64>().unwrap_or(1000.0);
        let width = cols[5].parse::<f64>().unwrap_or(1000.0);

        let mut pts = Vec::new();
        for pair in cols[6].split(';') {
            let mut it = pair.split(',');
            if let (Some(xs), Some(ys)) = (it.next(), it.next()) {
                if let (Ok(x), Ok(y)) = (xs.trim().parse::<f64>(), ys.trim().parse::<f64>()) {
                    pts.push([x, y]);
                }
            }
        }
        let mut entry = if pts.len() >= 3 {
            StockSheetEntry::from_contour(id, name, &pts, selected)
        } else {
            StockSheetEntry::new_rectangle(id, name, length, width, selected)
        };
        entry.used = used;
        out.push(entry);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stock_sheets_roundtrip_and_remnant_code_sequence() {
        let l_poly = vec![
            [0.0, 0.0],
            [1200.0, 0.0],
            [1200.0, 900.0],
            [600.0, 900.0],
            [600.0, 2070.0],
            [0.0, 2070.0],
        ];
        let e1 = StockSheetEntry::new_rectangle(1, "R01".to_string(), 1100.0, 2070.0, true);
        let mut e2 = StockSheetEntry::from_contour(2, "R03 · L-kształt".to_string(), &l_poly, false);
        e2.used = true;

        let list = vec![e1, e2];
        assert_eq!(next_remnant_code(&list, &[]), "R04");

        let mut buf = String::new();
        for e in &list {
            let pts_str: String = e
                .contour
                .iter()
                .map(|p| format!("{:.2},{:.2}", p[0], p[1]))
                .collect::<Vec<_>>()
                .join(";");
            buf.push_str(&format!(
                "{}\t{}\t{}\t{}\t{:.2}\t{:.2}\t{}\n",
                e.id,
                if e.selected { 1 } else { 0 },
                if e.used { 1 } else { 0 },
                e.name,
                e.length,
                e.width,
                pts_str
            ));
        }

        let parsed = parse_stock_sheets_str(&buf);
        assert_eq!(parsed.len(), 2);
        assert!(parsed[0].is_rectangular);
        assert!(parsed[0].selected);
        assert!(!parsed[0].used);
        assert!(!parsed[1].is_rectangular);
        assert!(parsed[1].used);
        assert_eq!(parsed[1].contour.len(), 6);
    }
}
