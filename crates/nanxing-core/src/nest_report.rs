//! Generator samowystarczalnego raportu rozkroju `nest_raport.html` (A4 w poziomie).
//!
//! Każda płyta zajmuje dokładnie jedną stronę A4 w poziomie (`@page { size: A4 landscape }`):
//! - po lewej: ostry wektorowy rysunek SVG płyty z konturami, opcjonalnymi obróbkami
//!   wewnętrznymi oraz centralnym kodem każdej formatki obróconym wzdłuż jej dłuższego boku,
//! - po prawej: pionowa lista pełnych nazw plików obecnych na tej płycie (z eleganckim
//!   przycinaniem bardzo długich nazw wielokropkiem `…`).

use std::collections::HashMap;
use std::fmt::Write as _;

use crate::code_pattern::{BatchCodePattern, detect_batch_code_pattern};
use crate::dxf_writer::{
    DxfEntity, tessellate_dxf_open_polyline, tessellate_dxf_polyline, transform_dxf_entity_ex,
};
use crate::nesting::{NestInputPart, NestedPartInstance, NestedSheet};

/// Nazwa domyślnego pliku raportu zapisywanego w folderze eksportu DXF.
pub const NEST_REPORT_FILENAME: &str = "nest_raport.html";

/// Opcje generowania raportu HTML.
#[derive(Debug, Clone)]
pub struct NestReportOptions {
    /// Tytuł / prefiks zlecenia (np. nazwa prefiksu płyt `KUCHNIA`).
    pub job_title: String,
    /// Opcjonalna nazwa klienta (z tabelki ręcznych formatek lub CSV).
    pub client_name: Option<String>,
    /// Czy domyślnie pokazywać jasnoszare obróbki wewnętrzne (wiercenia, frezy).
    pub show_inner_ops: bool,
    /// Czy domyślnie włączyć tryb drukarki (czarno-biały, oszczędzający toner).
    pub print_bw_default: bool,
}

impl Default for NestReportOptions {
    fn default() -> Self {
        Self {
            job_title: "ARKUSZ".to_string(),
            client_name: None,
            show_inner_ops: true,
            print_bw_default: true,
        }
    }
}

/// Oblicza kąt obrotu etykiety SVG (w stopniach, oś Y w dół) wzdłuż dłuższego boku formatki,
/// z gwarancją, że napis nigdy nie będzie do góry nogami.
pub fn compute_label_svg_angle_deg(inst: &NestedPartInstance, part: Option<&NestInputPart>) -> f64 {
    let base_long_deg = if let Some(p) = part {
        if p.length >= p.width { 0.0 } else { 90.0 }
    } else if inst.bbox_w >= inst.bbox_h {
        0.0
    } else {
        90.0
    };

    let mut angle_dxf = (base_long_deg + inst.rotation_deg).rem_euclid(360.0);
    if angle_dxf > 180.0 {
        angle_dxf -= 360.0;
    }
    if angle_dxf > 90.0 {
        angle_dxf -= 180.0;
    }
    if angle_dxf <= -90.0 {
        angle_dxf += 180.0;
    }
    // W SVG oś Y skierowana jest w dół, więc kąt obrotu ma przeciwny znak niż w układzie DXF (Y w górę).
    let svg_deg = -angle_dxf;
    if svg_deg.abs() < 1e-6 { 0.0 } else { svg_deg }
}

/// Oblicza bezpieczny rozmiar czcionki (w jednostkach mm w `viewBox` SVG), aby kod zmieścił się
/// zarówno na szerokości (krótszy bok), jak i długości (dłuższy bok) formatki.
pub fn compute_label_font_size_mm(
    inst: &NestedPartInstance,
    part: Option<&NestInputPart>,
    label_text: &str,
) -> f64 {
    let (long_dim, short_dim) = if let Some(p) = part {
        (p.length.max(p.width), p.length.min(p.width))
    } else {
        (inst.bbox_w.max(inst.bbox_h), inst.bbox_w.min(inst.bbox_h))
    };

    let chars = label_text.chars().count().max(2) as f64;
    let max_by_short = short_dim * 0.44;
    let max_by_long = (long_dim * 0.80) / (chars * 0.62);
    max_by_short.min(max_by_long).clamp(14.0, 96.0)
}

/// Generuje kompletny, samowystarczalny plik HTML (`nest_raport.html`) dla zestawu płyt.
///
/// `sheet_filenames` to opcjonalna lista wygenerowanych nazw plików `.dxf` (1:1 z `sheets`),
/// pokazywana w nagłówku każdej strony raportu.
pub fn render_nesting_html_report(
    sheets: &[NestedSheet],
    parts_map: &HashMap<u64, NestInputPart>,
    sheet_filenames: &[String],
    opts: &NestReportOptions,
) -> String {
    // 1. Zbierz pulę unikalnych nazw wszystkich formatek z ułożonych płyt i automatycznie wykryj wzorzec kodu
    let mut unique_names: Vec<String> = Vec::new();
    let mut seen_ids = std::collections::HashSet::new();
    for sheet in sheets {
        for inst in &sheet.placed {
            if seen_ids.insert(inst.part_id) {
                unique_names.push(inst.name.clone());
            }
        }
    }
    let pattern: BatchCodePattern = detect_batch_code_pattern(&unique_names);

    let total_sheets = sheets.len();
    let total_parts: usize = sheets.iter().map(|s| s.placed.len()).sum();

    let mut html = String::with_capacity(64 * 1024);
    let body_class = if opts.print_bw_default { "bw-mode" } else { "" };

    let _ = write!(
        html,
        r#"<!DOCTYPE html>
<html lang="pl">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Raport rozkroju — {title}</title>
<style>
  @page {{
    size: A4 landscape;
    margin: 7mm;
  }}
  * {{
    box-sizing: border-box;
    margin: 0;
    padding: 0;
  }}
  body {{
    font-family: "Segoe UI", system-ui, -apple-system, Arial, sans-serif;
    background: #1e222a;
    color: #111827;
    -webkit-print-color-adjust: exact;
    print-color-adjust: exact;
  }}

  /* Górny pasek narzędzi (tylko na ekranie) */
  .toolbar {{
    position: sticky;
    top: 0;
    z-index: 100;
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 12px;
    padding: 10px 18px;
    background: #11161f;
    color: #e5e7eb;
    border-bottom: 1px solid #2d3748;
    font-size: 13px;
  }}
  .toolbar-title {{
    font-weight: 700;
    color: #f9fafb;
    margin-right: 4px;
  }}
  .toolbar-badge {{
    padding: 3px 8px;
    border-radius: 4px;
    background: #1f2937;
    border: 1px solid #374151;
    color: #93c5fd;
    font-family: Consolas, "Cascadia Mono", monospace;
    font-size: 12px;
  }}
  .btn-print {{
    padding: 6px 14px;
    border: none;
    border-radius: 5px;
    background: #2563eb;
    color: #ffffff;
    font-weight: 600;
    font-size: 13px;
    cursor: pointer;
  }}
  .btn-print:hover {{
    background: #1d4ed8;
  }}
  .toolbar label {{
    display: inline-flex;
    align-items: center;
    gap: 5px;
    cursor: pointer;
    user-select: none;
    color: #d1d5db;
  }}
  .toolbar-spacer {{
    flex: 1 1 auto;
  }}

  /* Kontener stron na ekranie */
  .pages {{
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 16px;
    padding: 16px;
  }}

  /* Pojedyncza strona A4 w poziomie (297mm x 210mm minus marginesy 2x7mm = 283mm x 196mm) */
  .sheet-page {{
    width: 283mm;
    height: 196mm;
    background: #ffffff;
    box-shadow: 0 8px 28px rgba(0, 0, 0, 0.45);
    padding: 4.5mm 5mm;
    display: flex;
    flex-direction: column;
    gap: 3mm;
    overflow: hidden;
    break-after: page;
    page-break-after: always;
  }}
  .sheet-page:last-child {{
    break-after: auto;
    page-break-after: auto;
  }}

  /* Nagłówek strony */
  .sheet-header {{
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    gap: 10px;
    padding-bottom: 2mm;
    border-bottom: 1.5px solid #111827;
    flex: 0 0 auto;
  }}
  .sheet-header-left {{
    display: flex;
    align-items: baseline;
    gap: 10px;
    min-width: 0;
  }}
  .sheet-num {{
    font-size: 14pt;
    font-weight: 800;
    letter-spacing: 0.3px;
    color: #111827;
    white-space: nowrap;
  }}
  .sheet-file {{
    font-family: Consolas, "Cascadia Mono", monospace;
    font-size: 10.5pt;
    font-weight: 600;
    color: #1f2937;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }}
  .sheet-meta {{
    font-size: 9pt;
    color: #374151;
    white-space: nowrap;
  }}
  .sheet-meta strong {{
    color: #111827;
  }}

  /* Układ 2-kolumnowy: SVG po lewej + pionowa lista nazw po prawej */
  .sheet-body {{
    display: flex;
    flex: 1 1 auto;
    min-height: 0;
    gap: 4.5mm;
  }}
  .sheet-svg-wrap {{
    flex: 1 1 auto;
    min-width: 0;
    min-height: 0;
    display: flex;
    align-items: center;
    justify-content: center;
  }}
  .sheet-svg-wrap svg {{
    width: 100%;
    height: 100%;
    max-width: 100%;
    max-height: 100%;
    display: block;
  }}

  /* Prawa pionowa lista pełnych nazw */
  .part-sidebar {{
    width: 68mm;
    flex: 0 0 68mm;
    border-left: 1px solid #cbd5e1;
    padding-left: 3.5mm;
    display: flex;
    flex-direction: column;
    min-height: 0;
    overflow: hidden;
  }}
  .sidebar-title {{
    font-size: 8.5pt;
    font-weight: 700;
    text-transform: uppercase;
    letter-spacing: 0.4px;
    color: #111827;
    padding-bottom: 1.5mm;
    border-bottom: 1px solid #e2e8f0;
    margin-bottom: 1.5mm;
    display: flex;
    justify-content: space-between;
    align-items: center;
    flex: 0 0 auto;
  }}
  .part-list {{
    list-style: none;
    display: flex;
    flex-direction: column;
    gap: 1.1mm;
    overflow: hidden;
    flex: 1 1 auto;
  }}
  .part-list.dense {{
    gap: 0.65mm;
  }}
  .part-list.ultra-dense {{
    gap: 0.35mm;
  }}
  .part-row {{
    display: flex;
    align-items: baseline;
    gap: 4px;
    font-size: 8pt;
    line-height: 1.25;
    padding-bottom: 0.6mm;
    border-bottom: 0.5px dotted #e2e8f0;
    min-width: 0;
  }}
  .part-list.dense .part-row {{
    font-size: 7.2pt;
    line-height: 1.15;
    padding-bottom: 0.35mm;
  }}
  .part-list.ultra-dense .part-row {{
    font-size: 6.4pt;
    line-height: 1.08;
    padding-bottom: 0.2mm;
  }}
  .part-code {{
    font-family: Consolas, "Cascadia Mono", monospace;
    font-weight: 700;
    color: #0f172a;
    flex: 0 0 auto;
    white-space: nowrap;
  }}
  .part-name {{
    color: #334155;
    flex: 1 1 auto;
    min-width: 0;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }}
  .part-qty {{
    font-family: Consolas, "Cascadia Mono", monospace;
    font-weight: 700;
    color: #0f172a;
    flex: 0 0 auto;
    white-space: nowrap;
    font-size: 0.92em;
  }}

  /* Style SVG (kolor vs tryb drukarki BW) */
  .sheet-bg {{ fill: #f8fafc; stroke: #0f172a; stroke-width: 5; }}
  .sheet-trim {{ fill: none; stroke: #94a3b8; stroke-width: 2.2; stroke-dasharray: 14 10; }}
  .part-poly {{ fill: #e0f2fe; stroke: #0f172a; stroke-width: 3.4; stroke-linejoin: round; }}
  .part-hole {{ fill: #ffffff; stroke: #475569; stroke-width: 2.2; }}
  .inner-ops {{ fill: none; stroke: #94a3b8; stroke-width: 1.6; }}
  .part-label {{
    font-family: Consolas, "Cascadia Mono", "Segoe UI", monospace;
    font-weight: 800;
    fill: #0f172a;
    text-anchor: middle;
    dominant-baseline: central;
  }}
  .part-dim {{
    font-family: "Segoe UI", Arial, sans-serif;
    font-weight: 600;
    fill: #475569;
    text-anchor: middle;
    dominant-baseline: central;
    display: none;
  }}
  .axis-text {{
    font-family: "Segoe UI", Arial, sans-serif;
    font-size: 38px;
    font-weight: 700;
    fill: #334155;
  }}
  .origin-mark {{
    fill: #dc2626;
  }}
  .remnant-poly {{
    fill: url(#remnant-hatch);
    stroke: #64748b;
    stroke-width: 3.2;
    stroke-dasharray: 18 10;
    stroke-linejoin: round;
  }}
  .remnant-badge {{
    fill: rgba(255, 255, 255, 0.9);
    stroke: #64748b;
    stroke-width: 2.0;
  }}
  .remnant-code {{
    font-family: Consolas, "Cascadia Mono", monospace;
    font-weight: 800;
    fill: #334155;
    text-anchor: middle;
    dominant-baseline: central;
  }}
  .remnant-dim {{
    font-family: "Segoe UI", Arial, sans-serif;
    font-weight: 600;
    fill: #475569;
    text-anchor: middle;
    dominant-baseline: central;
  }}

  /* Tryb drukarki czarno-biały */
  body.bw-mode .sheet-bg {{ fill: #ffffff; stroke: #000000; }}
  body.bw-mode .part-poly {{ fill: #ffffff; stroke: #000000; stroke-width: 3.6; }}
  body.bw-mode .inner-ops {{ stroke: #b0b7c3; }}
  body.bw-mode .part-label {{ fill: #000000; }}
  body.bw-mode .origin-mark {{ fill: #000000; }}

  /* Przełączniki widoczności */
  body.hide-ops .inner-ops {{ display: none; }}
  body.hide-sidebar .part-sidebar {{ display: none; }}
  body.show-dims .part-dim {{ display: inline; }}

  @media print {{
    body {{
      background: #ffffff;
    }}
    .no-print {{
      display: none !important;
    }}
    .pages {{
      display: block;
      padding: 0;
      gap: 0;
    }}
    .sheet-page {{
      width: 100%;
      height: 196mm;
      margin: 0;
      padding: 2mm 2mm;
      box-shadow: none;
    }}
  }}
</style>
</head>
<body class="{body_class}">
<div class="toolbar no-print">
  <span class="toolbar-title">Nanxing Converter — Raport rozkroju</span>
  <span class="toolbar-badge">Płyt: {total_sheets} · Formatek: {total_parts}</span>
  <span class="toolbar-badge" title="Automatycznie wykryty wzorzec kodów">Wykryty kod: {pattern_summary}</span>{client_badge}
  <button class="btn-print" onclick="window.print()">🖨 Drukuj (A4 poziomo)</button>
  <span class="toolbar-spacer"></span>
  <label><input type="checkbox" id="chk-bw" {bw_checked}> Tryb drukarki (czarno-biały)</label>
  <label><input type="checkbox" id="chk-ops" {ops_checked}> Obróbki wewnętrzne</label>
  <label><input type="checkbox" id="chk-sidebar" checked> Lista nazw po prawej</label>
  <label><input type="checkbox" id="chk-dims"> Wymiary pod kodem</label>
</div>
<div class="pages">
"#,
        title = escape_html(&opts.job_title),
        body_class = body_class,
        total_sheets = total_sheets,
        total_parts = total_parts,
        pattern_summary = escape_html(&pattern.summary()),
        client_badge = opts
            .client_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|c| format!(r#"<span class="toolbar-badge">Klient: {}</span>"#, escape_html(c)))
            .unwrap_or_default(),
        bw_checked = if opts.print_bw_default { "checked" } else { "" },
        ops_checked = if opts.show_inner_ops { "checked" } else { "" },
    );

    for (idx, sheet) in sheets.iter().enumerate() {
        let dxf_name = sheet_filenames
            .get(idx)
            .cloned()
            .unwrap_or_else(|| format!("{}_{:02}.dxf", opts.job_title, idx + 1));

        write_sheet_page(
            &mut html,
            idx,
            total_sheets,
            &dxf_name,
            sheet,
            parts_map,
            &pattern,
        );
    }

    let _ = write!(
        html,
        r#"</div>
<script>
  const b = document.body;
  const bindToggle = (id, cls, invert) => {{
    const el = document.getElementById(id);
    if (!el) return;
    const apply = () => {{
      const on = invert ? !el.checked : el.checked;
      b.classList.toggle(cls, on);
    }};
    el.addEventListener('change', apply);
    apply();
  }};
  bindToggle('chk-bw', 'bw-mode', false);
  bindToggle('chk-ops', 'hide-ops', true);
  bindToggle('chk-sidebar', 'hide-sidebar', true);
  bindToggle('chk-dims', 'show-dims', false);
</script>
</body>
</html>
"#
    );

    html
}

fn write_sheet_page(
    html: &mut String,
    idx: usize,
    total_sheets: usize,
    dxf_name: &str,
    sheet: &NestedSheet,
    parts_map: &HashMap<u64, NestInputPart>,
    pattern: &BatchCodePattern,
) {
    let w = sheet.sheet_length.max(1.0);
    let h = sheet.sheet_width.max(1.0);
    let pad_left = 105.0;
    let pad_bottom = 90.0;
    let pad_top = 30.0;
    let pad_right = 30.0;
    let vb_x = -pad_left;
    let vb_y = -pad_top;
    let vb_w = w + pad_left + pad_right;
    let vb_h = h + pad_top + pad_bottom;

    // Zbierz unikalne pozycje na tej płycie do prawej pionowej listy (kod + pełna nazwa + ilość)
    let mut grouped: HashMap<(String, String), usize> = HashMap::new();
    for inst in &sheet.placed {
        let code = pattern.extract(&inst.name);
        *grouped.entry((code, inst.name.clone())).or_insert(0) += 1;
    }
    let mut rows: Vec<(String, String, usize)> = grouped
        .into_iter()
        .map(|((code, name), qty)| (code, name, qty))
        .collect();
    rows.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let list_density_cls = if rows.len() > 38 {
        "part-list ultra-dense"
    } else if rows.len() > 24 {
        "part-list dense"
    } else {
        "part-list"
    };

    let mat_display = if let Some(ref st_name) = sheet.stock_sheet_name {
        format!("{} (baza: {st_name})", sheet.material_group)
    } else {
        sheet.material_group.clone()
    };

    let _ = write!(
        html,
        r##"  <section class="sheet-page">
    <header class="sheet-header">
      <div class="sheet-header-left">
        <span class="sheet-num">PŁYTA {num} / {total}</span>
        <span class="sheet-file">{file}</span>
      </div>
      <div class="sheet-meta">
        <strong>{mat}</strong> · {len:.0}×{wid:.0} mm · <strong>{pcs} szt.</strong> · Wyk. <strong>{util:.1}%</strong> · Odpad {waste:.2} m²
      </div>
    </header>
    <div class="sheet-body">
      <div class="sheet-svg-wrap">
        <svg viewBox="{vb_x:.1} {vb_y:.1} {vb_w:.1} {vb_h:.1}" preserveAspectRatio="xMidYMid meet" xmlns="http://www.w3.org/2000/svg">
          <defs>
            <pattern id="remnant-hatch" width="46" height="46" patternTransform="rotate(45)" patternUnits="userSpaceOnUse">
              <rect width="46" height="46" fill="#f1f5f9" fill-opacity="0.55" />
              <line x1="0" y1="0" x2="0" y2="46" stroke="#94a3b8" stroke-width="5.5" />
            </pattern>
          </defs>
"##,
        num = idx + 1,
        total = total_sheets,
        file = escape_html(dxf_name),
        mat = escape_html(&mat_display),
        len = w,
        wid = h,
        pcs = sheet.placed.len(),
        util = sheet.utilization_pct,
        waste = sheet.waste_m2,
        vb_x = vb_x,
        vb_y = vb_y,
        vb_w = vb_w,
        vb_h = vb_h,
    );

    if let Some(ref poly) = sheet.sheet_contour {
        let mut pts = String::new();
        for (i, p) in poly.iter().enumerate() {
            if i > 0 {
                pts.push(' ');
            }
            let _ = write!(pts, "{:.1},{:.1}", p[0], h - p[1]);
        }
        let _ = writeln!(html, r#"          <polygon class="sheet-bg" points="{pts}" />"#);
    } else {
        let _ = writeln!(
            html,
            r#"          <rect class="sheet-bg" x="0" y="0" width="{w:.1}" height="{h:.1}" />"#,
            w = w,
            h = h
        );
    }

    // Linia marginesu (obszar roboczy) dla arkuszy prostokątnych
    if sheet.sheet_contour.is_none()
        && sheet.trim_mm > 0.0
        && w > 2.0 * sheet.trim_mm
        && h > 2.0 * sheet.trim_mm
    {
        let t = sheet.trim_mm;
        let _ = writeln!(
            html,
            r#"          <rect class="sheet-trim" x="{t:.1}" y="{t:.1}" width="{tw:.1}" height="{th:.1}" />"#,
            t = t,
            tw = w - 2.0 * t,
            th = h - 2.0 * t,
        );
    }

    // Szare zakreskowane obszary resztek z krótką nazwą i wymiarem (do opisania krawędzi na maszynie)
    for rem in sheet.remnants.iter().filter(|r| !r.hidden && r.contour.len() >= 3) {
        let mut pts = String::new();
        for (i, p) in rem.contour.iter().enumerate() {
            if i > 0 {
                pts.push(' ');
            }
            let _ = write!(pts, "{:.1},{:.1}", p[0], h - p[1]);
        }
        let rcx = rem.label_center[0];
        let rcy = h - rem.label_center[1];
        let min_side = rem.bbox_w.min(rem.bbox_h).max(120.0);
        let code_fs = (min_side * 0.14).clamp(32.0, 82.0);
        let dim_fs = (code_fs * 0.62).clamp(22.0, 48.0);
        let dim_txt = format!("{:.0}×{:.0}", rem.bbox_w, rem.bbox_h);
        let bw = (dim_txt.len().max(rem.code.len()) as f64 * dim_fs * 0.68).max(code_fs * 3.0);
        let bh = code_fs + dim_fs + 32.0;

        let _ = writeln!(
            html,
            r#"          <g class="remnant-group">
            <polygon class="remnant-poly" points="{pts}" />
            <rect class="remnant-badge" x="{bx:.1}" y="{by:.1}" width="{bw:.1}" height="{bh:.1}" rx="8" />
            <text class="remnant-code" x="{rcx:.1}" y="{cy1:.1}" font-size="{cfs:.1}">{code}</text>
            <text class="remnant-dim" x="{rcx:.1}" y="{cy2:.1}" font-size="{dfs:.1}">{dim}</text>
          </g>"#,
            pts = pts,
            bx = rcx - bw * 0.5,
            by = rcy - bh * 0.5,
            bw = bw,
            bh = bh,
            rcx = rcx,
            cy1 = rcy - dim_fs * 0.48,
            cfs = code_fs,
            code = escape_html(&rem.code),
            cy2 = rcy + code_fs * 0.52,
            dfs = dim_fs,
            dim = escape_html(&dim_txt),
        );
    }

    // Wymiary osi X i Y oraz punkt bazowy (0,0) w lewym dolnym rogu (w SVG: x=0, y=h)
    let _ = writeln!(
        html,
        r#"          <circle class="origin-mark" cx="0" cy="{h:.1}" r="16" />
          <text class="axis-text" x="{cx:.1}" y="{by:.1}" text-anchor="middle">X = {w:.0} mm</text>
          <text class="axis-text" x="{lx:.1}" y="{cy:.1}" text-anchor="middle" transform="rotate(-90 {lx:.1} {cy:.1})">Y = {h:.0} mm</text>"#,
        h = h,
        w = w,
        cx = w * 0.5,
        by = h + 62.0,
        lx = -46.0,
        cy = h * 0.5,
    );

    // 1. Kontury i obróbki wewnętrzne wszystkich formatek
    for inst in &sheet.placed {
        let part = parts_map.get(&inst.part_id);
        write_svg_part_geometry(html, inst, part, h);
    }

    // 2. Napisy (warstwa wierzchnia — zawsze czytelne nad konturami/obróbkami)
    for inst in &sheet.placed {
        let part = parts_map.get(&inst.part_id);
        let mut code = pattern.extract(&inst.name);
        if inst.reflected {
            code.push_str(" ⇋");
        }
        let cx = inst.label_center[0];
        let cy = h - inst.label_center[1];
        let svg_angle = compute_label_svg_angle_deg(inst, part);
        let font_mm = compute_label_font_size_mm(inst, part, &code);

        let dim_str = if let Some(p) = part {
            format!("{:.0}×{:.0}", p.length, p.width)
        } else {
            format!("{:.0}×{:.0}", inst.bbox_w, inst.bbox_h)
        };
        let dim_font = (font_mm * 0.45).clamp(11.0, 36.0);
        let dim_dy = font_mm * 0.78;

        if svg_angle.abs() > 0.1 {
            let _ = writeln!(
                html,
                r#"          <g transform="translate({cx:.1} {cy:.1}) rotate({ang:.2})">
            <text class="part-label" x="0" y="0" font-size="{fs:.1}">{code}</text>
            <text class="part-dim" x="0" y="{dy:.1}" font-size="{dfs:.1}">{dim}</text>
          </g>"#,
                cx = cx,
                cy = cy,
                ang = svg_angle,
                fs = font_mm,
                code = escape_html(&code),
                dy = dim_dy,
                dfs = dim_font,
                dim = escape_html(&dim_str),
            );
        } else {
            let _ = writeln!(
                html,
                r#"          <g transform="translate({cx:.1} {cy:.1})">
            <text class="part-label" x="0" y="0" font-size="{fs:.1}">{code}</text>
            <text class="part-dim" x="0" y="{dy:.1}" font-size="{dfs:.1}">{dim}</text>
          </g>"#,
                cx = cx,
                cy = cy,
                fs = font_mm,
                code = escape_html(&code),
                dy = dim_dy,
                dfs = dim_font,
                dim = escape_html(&dim_str),
            );
        }
    }

    // Zamknięcie SVG + prawa pionowa lista pełnych nazw
    let _ = write!(
        html,
        r#"        </svg>
      </div>
      <aside class="part-sidebar">
        <div class="sidebar-title">
          <span>Formatki na płycie</span>
          <span>{pcs} szt.</span>
        </div>
        <ul class="{list_cls}">
"#,
        pcs = sheet.placed.len(),
        list_cls = list_density_cls,
    );

    for (_code, full_name, qty) in &rows {
        let qty_html = if *qty > 1 {
            format!(r#"<span class="part-qty">×{qty}</span>"#)
        } else {
            String::new()
        };
        let _ = writeln!(
            html,
            r#"          <li class="part-row" title="{title}"><span class="part-name">{name}</span>{qty}</li>"#,
            title = escape_html(full_name),
            name = escape_html(full_name),
            qty = qty_html,
        );
    }

    let _ = write!(
        html,
        r#"        </ul>
      </aside>
    </div>
  </section>
"#
    );
}

fn write_svg_part_geometry(
    html: &mut String,
    inst: &NestedPartInstance,
    part: Option<&NestInputPart>,
    sheet_h: f64,
) {
    if inst.transformed_contour.len() >= 3 {
        let mut pts = String::with_capacity(inst.transformed_contour.len() * 14);
        for (i, p) in inst.transformed_contour.iter().enumerate() {
            if i > 0 {
                pts.push(' ');
            }
            let _ = write!(pts, "{:.1},{:.1}", p[0], sheet_h - p[1]);
        }
        let _ = writeln!(html, r#"          <polygon class="part-poly" points="{pts}" />"#);
    }

    let Some(part) = part else {
        return;
    };

    // Obróbki wewnętrzne (wiercenia, frezowania, nuty) — jasnoszare, opcjonalne w toolbarze
    let mut ops_svg = String::new();
    for ent in &part.scene.entities {
        let lyr = ent.layer().trim().to_ascii_uppercase();
        if matches!(
            lyr.as_str(),
            "KONTUR" | "ROZKROJ" | "OUTLINE" | "GABARYT" | "STRZALKA" | "CIECIE_ZEWN" | "OUTER"
        ) {
            continue;
        }
        let tr = transform_dxf_entity_ex(ent, inst.reflected, inst.rotation_deg, inst.tx, inst.ty);
        match tr {
            DxfEntity::Circle { cx, cy, radius, .. } => {
                if radius > 0.3 {
                    let _ = writeln!(
                        ops_svg,
                        r#"            <circle cx="{:.1}" cy="{:.1}" r="{:.1}" />"#,
                        cx,
                        sheet_h - cy,
                        radius
                    );
                }
            }
            DxfEntity::ClosedPolyline { vertices, .. } => {
                let poly = tessellate_dxf_polyline(&vertices, 8.0);
                if poly.len() >= 3 {
                    let mut pts = String::new();
                    for (i, p) in poly.iter().enumerate() {
                        if i > 0 {
                            pts.push(' ');
                        }
                        let _ = write!(pts, "{:.1},{:.1}", p[0], sheet_h - p[1]);
                    }
                    let _ = writeln!(ops_svg, r#"            <polygon points="{pts}" />"#);
                }
            }
            DxfEntity::OpenPolyline { vertices, .. } => {
                let poly = tessellate_dxf_open_polyline(&vertices, 8.0);
                if poly.len() >= 2 {
                    let mut pts = String::new();
                    for (i, p) in poly.iter().enumerate() {
                        if i > 0 {
                            pts.push(' ');
                        }
                        let _ = write!(pts, "{:.1},{:.1}", p[0], sheet_h - p[1]);
                    }
                    let _ = writeln!(ops_svg, r#"            <polyline points="{pts}" />"#);
                }
            }
        }
    }

    if !ops_svg.is_empty() {
        let _ = writeln!(html, r#"          <g class="inner-ops">"#);
        html.push_str(&ops_svg);
        let _ = writeln!(html, r#"          </g>"#);
    }
}

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_inst(name: &str, rot: f64, bbox_w: f64, bbox_h: f64) -> NestedPartInstance {
        NestedPartInstance {
            part_id: 1,
            copy_index: 0,
            name: name.to_string(),
            reflected: false,
            rotation_deg: rot,
            tx: 100.0,
            ty: 100.0,
            transformed_contour: vec![
                [100.0, 100.0],
                [100.0 + bbox_w, 100.0],
                [100.0 + bbox_w, 100.0 + bbox_h],
                [100.0, 100.0 + bbox_h],
            ],
            label_center: [100.0 + bbox_w * 0.5, 100.0 + bbox_h * 0.5],
            bbox_w,
            bbox_h,
            area_mm2: bbox_w * bbox_h,
            paired_slant: false,
            inside_frame: false,
            frozen: false,
        }
    }

    #[test]
    fn label_angle_follows_longer_side_and_never_upside_down() {
        // Pozioma formatka 800x300 przy 0° -> 0°
        let inst0 = dummy_inst("SZ-03-01_Bok", 0.0, 800.0, 300.0);
        assert!((compute_label_svg_angle_deg(&inst0, None) - 0.0).abs() < 1e-6);

        // Pionowa formatka 300x800 przy 0° -> -90° (wzdłuż dłuższego boku 800)
        let inst_v = dummy_inst("SZ-03-02_Bok", 0.0, 300.0, 800.0);
        assert!((compute_label_svg_angle_deg(&inst_v, None) - (-90.0)).abs() < 1e-6);

        // Obrót o 180° nie może dać tekstu do góry nogami -> wraca na 0°
        let inst180 = dummy_inst("SZ-03-03_Bok", 180.0, 800.0, 300.0);
        assert!((compute_label_svg_angle_deg(&inst180, None) - 0.0).abs() < 1e-6);
    }

    #[test]
    fn renders_a4_landscape_report_with_detected_codes_and_sidebar() {
        let sheet = NestedSheet {
            sheet_index: 0,
            material_group: "18mm · Biały".to_string(),
            sheet_length: 2800.0,
            sheet_width: 2070.0,
            trim_mm: 10.0,
            placed: vec![
                dummy_inst("SZ-03-01_Bok_lewy_bardzo_dluga_nazwa_18x500x700", 0.0, 700.0, 500.0),
                NestedPartInstance {
                    part_id: 2,
                    ..dummy_inst("SZ-03-02_Wieniec_gorny_18x500x600", 90.0, 500.0, 600.0)
                },
            ],
            used_area_mm2: 650_000.0,
            utilization_pct: 68.4,
            waste_m2: 1.83,
            mirrored_instances: 0,
            paired_instances: 0,
            frame_nested_instances: 0,
            stock_sheet_id: None,
            stock_sheet_name: None,
            sheet_contour: None,
            remnants: vec![],
        };

        let html = render_nesting_html_report(
            &[sheet],
            &HashMap::new(),
            &["KUCHNIA_01.dxf".to_string()],
            &NestReportOptions {
                job_title: "KUCHNIA".to_string(),
                ..Default::default()
            },
        );

        assert!(html.contains("size: A4 landscape"));
        assert!(html.contains("KUCHNIA_01.dxf"));
        assert!(html.contains(">SZ-03-01<"));
        assert!(html.contains(">SZ-03-02<"));
        assert!(html.contains("SZ-03-01_Bok_lewy_bardzo_dluga_nazwa_18x500x700"));
        assert!(html.contains("part-sidebar"));
        assert!(html.contains("text-overflow: ellipsis"));
    }
}
