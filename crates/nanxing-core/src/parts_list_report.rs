//! Generator samowystarczalnego spisu formatek do druku na A4 (`spis_formatek.html`).
//!
//! - Działa zarówno z wczytanym plikiem `.csv` zamówienia (wzbogaca o materiał, obrzeża, opis,
//!   nr zlecenia i klienta), jak i **bez pliku CSV** (dzieli wyłącznie po grubości / wykrytym
//!   materiale z formatek).
//! - Zgodny z zatwierdzoną makietą produkcyjną:
//!   - orientacja A4 pionowo (z przełącznikiem Pion / Poziom i przyciskiem „Drukuj A4”),
//!   - osobna tabela per grupa (Grubość + Materiał) z powtarzalnym `<thead>` przy łamaniu stron,
//!   - wyraźna duża grubość (`18 mm`) bez prostokątnego chipa w tle,
//!   - nazwy programów/formatek bez rozszerzenia `.step` / `.dxf`,
//!   - kolumna **Nesting**: kratki `5,2 mm` do stawiania `+` długopisem (maks. 5 w rzędzie, zawijane),
//!   - kolumna **Pakowanie**: 1 zbiorcza kratka `6,2 mm` na całą pozycję.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::Path;

use crate::code_pattern::{detect_batch_code_pattern, normalize_equivalent_code};
use crate::csv_edges::CsvTableDocument;
use crate::edge_code::{PartEdgeTemplate, default_part_edge_templates, format_edge_code};
use crate::nesting::{NestInputPart, NestedPartInstance, NestedSheet};

/// Domyślna nazwa pliku spisu formatek zapisywanego w folderze eksportu.
pub const PARTS_LIST_FILENAME: &str = "spis_formatek.html";

/// Opcje generowania spisu formatek HTML A4.
#[derive(Debug, Clone)]
pub struct PartsListReportOptions {
    /// Nazwa / prefiks zlecenia (np. `TEST_ACRON_01` lub `ARKUSZ`).
    pub job_title: String,
    /// Czy domyślnie włączyć tryb drukarki (czarno-biały).
    pub print_bw_default: bool,
}

impl Default for PartsListReportOptions {
    fn default() -> Self {
        Self {
            job_title: "ARKUSZ".to_string(),
            print_bw_default: true,
        }
    }
}

#[derive(Debug, Clone, Default)]
struct CsvLookupRow {
    lpx: Option<f64>,
    lpy: Option<f64>,
    lpz: Option<f64>,
    desc: String,
    order_no: String,
    client: String,
    zakladka: String,
    actual_material: String,
    stem_lower: String,
    code_norm: String,
}

#[derive(Debug, Clone)]
struct AggregatedPart {
    name: String,
    desc: String,
    lpx: f64,
    lpy: f64,
    thickness: f64,
    material: String,
    edge_label: String,
    qty: usize,
}

/// Generuje kompletny, samowystarczalny plik HTML (`spis_formatek.html`) dla ułożonych arkuszy.
/// `csv_path` jest opcjonalne — gdy brak pliku CSV, spis grupuje po grubości (oraz materiale,
/// jeśli formatki posiadają konkretną nazwę materiału).
pub fn render_parts_list_html_report(
    sheets: &[NestedSheet],
    parts_map: &HashMap<u64, NestInputPart>,
    csv_path: Option<&Path>,
    opts: &PartsListReportOptions,
) -> String {
    let csv_doc = csv_path.and_then(|p| CsvTableDocument::load_from_file(p).ok());
    let csv_rows: Vec<CsvLookupRow> = csv_doc
        .as_ref()
        .map(parse_csv_lookup_rows)
        .unwrap_or_default();

    let csv_filename = csv_path
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .map(str::to_string);

    let nest_names: Vec<String> = sheets
        .iter()
        .flat_map(|s| s.placed.iter().map(|i| i.name.clone()))
        .collect();
    let nest_pattern = detect_batch_code_pattern(&nest_names);

    let mut detected_client = String::new();
    let mut detected_order_no = String::new();

    let has_edge_source = csv_rows.iter().any(|r| {
        let z = r.zakladka.trim();
        !z.is_empty() && !z.eq_ignore_ascii_case("BRAK")
    }) || parts_map.values().any(|p| {
        p.edges.active_count() > 0 || p.banded_outline.iter().any(|pt| pt.banded)
    });
    let edge_templates = default_part_edge_templates(true);

    // Agregacja identycznych formatek z całego nestingu (sumowanie sztuk)
    let mut agg_order: Vec<String> = Vec::new();
    let mut agg_map: HashMap<String, AggregatedPart> = HashMap::new();

    for sheet in sheets {
        for inst in &sheet.placed {
            let part = parts_map.get(&inst.part_id);
            let (lpx, lpy, base_thk) = if let Some(p) = part {
                (p.length.max(1.0), p.width.max(1.0), p.thickness.max(1.0))
            } else {
                (inst.bbox_w.max(1.0), inst.bbox_h.max(1.0), 18.0)
            };

            let matched_csv = if !csv_rows.is_empty() {
                match_instance_to_csv(inst, lpx, lpy, &nest_pattern, &csv_rows)
                    .map(|idx| &csv_rows[idx])
            } else {
                None
            };

            if let Some(cm) = matched_csv {
                if detected_client.is_empty() && !cm.client.is_empty() {
                    detected_client = cm.client.clone();
                }
                if detected_order_no.is_empty() && !cm.order_no.is_empty() {
                    detected_order_no = cm.order_no.clone();
                }
            }

            let thickness = matched_csv
                .and_then(|c| c.lpz)
                .filter(|v| *v > 0.5)
                .unwrap_or(base_thk);

            let material = resolve_material_label(matched_csv, part);
            let clean_name = strip_known_ext(&inst.name).to_string();
            let desc = matched_csv.map(|c| c.desc.clone()).unwrap_or_default();
            let edge_label = resolve_edge_label(
                matched_csv,
                part,
                &clean_name,
                lpx,
                lpy,
                has_edge_source,
                &edge_templates,
            );

            let key = format!(
                "{}|{}|{}|{:.1}|{:.1}|{}",
                (thickness * 10.0).round() as i64,
                material.to_ascii_uppercase(),
                clean_name.to_ascii_uppercase(),
                lpx,
                lpy,
                edge_label.to_ascii_uppercase()
            );

            if let Some(existing) = agg_map.get_mut(&key) {
                existing.qty += 1;
            } else {
                agg_order.push(key.clone());
                agg_map.insert(
                    key,
                    AggregatedPart {
                        name: clean_name,
                        desc,
                        lpx,
                        lpy,
                        thickness,
                        material,
                        edge_label,
                        qty: 1,
                    },
                );
            }
        }
    }

    // Grupowanie dwupoziomowe: (grubość_w_dziesiątych_mm, nazwa_materiału)
    let mut groups: BTreeMap<(i64, String), Vec<AggregatedPart>> = BTreeMap::new();
    for key in agg_order {
        if let Some(item) = agg_map.remove(&key) {
            let thk_key = (item.thickness * 10.0).round() as i64;
            let mat_key = item.material.clone();
            groups.entry((thk_key, mat_key)).or_default().push(item);
        }
    }

    // Sortuj pozycje w obrębie każdej grupy po nazwie
    for items in groups.values_mut() {
        items.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));
    }

    let total_groups = groups.len();
    let total_items: usize = groups.values().map(Vec::len).sum();
    let total_qty: usize = groups
        .values()
        .flat_map(|v| v.iter())
        .map(|it| it.qty)
        .sum();
    let total_area_m2: f64 = groups
        .values()
        .flat_map(|v| v.iter())
        .map(|it| (it.lpx * it.lpy * it.qty as f64) / 1_000_000.0)
        .sum();

    let title_esc = html_escape(&opts.job_title);
    let bw_class = if opts.print_bw_default { "bw-mode" } else { "" };
    let bw_checked = if opts.print_bw_default { "checked" } else { "" };

    let mut meta_parts: Vec<String> = Vec::new();
    if !detected_order_no.is_empty() {
        meta_parts.push(format!(
            "<strong>Zlecenie:</strong> <span class=\"mono\">#{}</span>",
            html_escape(&detected_order_no)
        ));
    } else {
        meta_parts.push(format!(
            "<strong>Projekt:</strong> <span class=\"mono\">{title_esc}</span>"
        ));
    }
    if !detected_client.is_empty() {
        meta_parts.push(format!(
            "<strong>Klient:</strong> {}",
            html_escape(&detected_client)
        ));
    }
    if let Some(ref fname) = csv_filename {
        meta_parts.push(format!(
            "<strong>CSV:</strong> <span class=\"mono\">{}</span>",
            html_escape(fname)
        ));
    }
    let meta_line = meta_parts.join(" &nbsp;|&nbsp; ");

    let mut html = String::with_capacity(32 * 1024);
    let _ = write!(
        html,
        r#"<!DOCTYPE html>
<html lang="pl">
<head>
  <meta charset="UTF-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1.0" />
  <title>Spis formatek — {title_esc}</title>
  <style id="page-orient-style">
    @page {{
      size: A4 portrait;
      margin: 10mm;
    }}
  </style>
  <style>
    * {{ box-sizing: border-box; margin: 0; padding: 0; }}
    body {{
      font-family: "Segoe UI", system-ui, -apple-system, Arial, sans-serif;
      background: #1e222a;
      color: #e5e7eb;
      -webkit-print-color-adjust: exact;
      print-color-adjust: exact;
    }}
    .toolbar {{
      position: sticky;
      top: 0;
      z-index: 100;
      display: flex;
      flex-wrap: wrap;
      align-items: center;
      justify-content: space-between;
      gap: 10px;
      padding: 10px 18px;
      background: #11161f;
      border-bottom: 1px solid #2d3748;
      font-size: 13px;
    }}
    .toolbar-left, .toolbar-right {{
      display: flex;
      flex-wrap: wrap;
      align-items: center;
      gap: 10px;
    }}
    .toolbar-title {{
      font-weight: 700;
      color: #f9fafb;
    }}
    .seg-group {{
      display: inline-flex;
      border: 1px solid #374151;
      border-radius: 5px;
      overflow: hidden;
    }}
    .seg-btn {{
      padding: 5px 10px;
      border: none;
      background: #1f2937;
      color: #d1d5db;
      font-size: 12px;
      font-weight: 600;
      cursor: pointer;
    }}
    .seg-btn.active {{
      background: #2563eb;
      color: #ffffff;
    }}
    .toolbar label {{
      display: inline-flex;
      align-items: center;
      gap: 5px;
      cursor: pointer;
      user-select: none;
      color: #d1d5db;
      font-size: 12px;
    }}
    .btn-sec {{
      padding: 6px 12px;
      border: 1px solid #374151;
      border-radius: 5px;
      background: #1f2937;
      color: #e5e7eb;
      font-size: 12px;
      font-weight: 600;
      cursor: pointer;
    }}
    .btn-sec:hover {{ background: #2b3544; }}
    .btn-print {{
      padding: 6px 14px;
      border: none;
      border-radius: 5px;
      background: #2563eb;
      color: #ffffff;
      font-size: 13px;
      font-weight: 700;
      cursor: pointer;
    }}
    .btn-print:hover {{ background: #1d4ed8; }}
    .preview-stage {{
      padding: 18px 14px;
      display: flex;
      justify-content: center;
      overflow-x: auto;
    }}
    .a4-sheet {{
      width: 210mm;
      max-width: 100%;
      min-height: 297mm;
      background: #ffffff;
      color: #111111;
      padding: 10mm;
      box-shadow: 0 10px 30px rgba(0, 0, 0, 0.35);
      border: 1px solid #d1d5db;
      transition: width 0.2s ease;
    }}
    .a4-sheet.landscape {{
      width: 297mm;
      min-height: 210mm;
    }}
    .doc-header {{
      display: flex;
      justify-content: space-between;
      align-items: flex-start;
      border-bottom: 2px solid #111111;
      padding-bottom: 3mm;
      margin-bottom: 4.5mm;
      gap: 6mm;
    }}
    .doc-title {{
      font-size: 14pt;
      font-weight: 800;
      letter-spacing: 0.01em;
    }}
    .doc-meta {{
      font-size: 9.5pt;
      margin-top: 1mm;
    }}
    .doc-right {{
      text-align: right;
      font-size: 8.5pt;
      line-height: 1.45;
      white-space: nowrap;
    }}
    .group-table {{
      width: 100%;
      border-collapse: collapse;
      margin-bottom: 6mm;
      font-size: 9.5pt;
      line-height: 1.25;
      color: #111111;
    }}
    .group-table thead {{ display: table-header-group; }}
    .group-table tr {{
      break-inside: avoid;
      page-break-inside: avoid;
    }}
    .group-table.break-before {{
      break-before: page;
      page-break-before: always;
    }}
    .group-table.break-before:first-of-type {{
      break-before: auto;
      page-break-before: auto;
    }}
    .group-banner th {{
      background: #1f2937;
      color: #ffffff;
      text-align: left;
      padding: 2.2mm 3mm;
      border: 1px solid #111111;
      font-weight: 700;
    }}
    .bw-mode .group-banner th {{
      background: #e5e7eb;
      color: #111111;
      border: 1.5px solid #111111;
    }}
    .banner-flex {{
      display: flex;
      justify-content: space-between;
      align-items: baseline;
      gap: 4mm;
    }}
    .thk-label {{
      display: inline-block;
      font-family: Consolas, "Cascadia Mono", monospace;
      font-size: 13pt;
      font-weight: 800;
      letter-spacing: -0.01em;
      margin-right: 3mm;
      vertical-align: baseline;
    }}
    .mat-label {{
      font-size: 10.5pt;
      font-weight: 700;
      vertical-align: baseline;
    }}
    .col-headers th {{
      background: #f3f4f6;
      color: #111111;
      font-weight: 700;
      font-size: 8.5pt;
      text-transform: uppercase;
      letter-spacing: 0.02em;
      padding: 1.8mm 2mm;
      border: 1px solid #4b5563;
      text-align: left;
      vertical-align: middle;
    }}
    .group-table tbody td {{
      padding: 1.8mm 2mm;
      border: 1px solid #6b7280;
      vertical-align: middle;
    }}
    .group-table tbody tr:nth-child(even) td {{
      background: #fafafa;
    }}
    .bw-mode .group-table tbody tr:nth-child(even) td {{
      background: #f7f7f7;
    }}
    .group-subtotal td {{
      background: #f3f4f6 !important;
      font-weight: 700;
      font-size: 8.8pt;
      border: 1px solid #374151;
      padding: 1.6mm 2mm;
    }}
    .nest-grid {{
      display: grid;
      grid-template-columns: repeat(5, 5.2mm);
      gap: 1.3mm;
      align-items: center;
      justify-content: start;
    }}
    .pen-box {{
      width: 5.2mm;
      height: 5.2mm;
      border: 1.3px solid #111111;
      background: #ffffff;
      border-radius: 0.6mm;
      display: inline-flex;
      align-items: center;
      justify-content: center;
      cursor: pointer;
      user-select: none;
      font-weight: 700;
      font-size: 11pt;
      line-height: 1;
      color: #1d4ed8;
    }}
    .pen-box.pack-box {{
      width: 6.2mm;
      height: 6.2mm;
      border-width: 1.5px;
    }}
    .pen-box:hover {{ background: #eff6ff; }}
    .bw-mode .pen-box {{ color: #111111; }}
    .pen-box.checked::after {{
      content: "+";
      transform: translateY(-0.2mm);
    }}
    .edge-badge {{
      display: inline-block;
      padding: 0.4mm 1.5mm;
      border: 1px solid #4b5563;
      border-radius: 2px;
      font-family: Consolas, "Cascadia Mono", monospace;
      font-size: 8.2pt;
      font-weight: 700;
      background: #eff6ff;
      color: #1e3a8a;
    }}
    .bw-mode .edge-badge {{
      background: #ffffff;
      color: #111111;
      border-color: #111111;
    }}
    .mono {{ font-family: Consolas, "Cascadia Mono", monospace; }}
    .step-name {{
      word-break: break-word;
      font-weight: 600;
      font-size: 9pt;
    }}
    .step-sub {{
      font-size: 7.8pt;
      color: #4b5563;
    }}
    .doc-footer {{
      margin-top: 6mm;
      padding-top: 3mm;
      border-top: 1.5px solid #111111;
      display: grid;
      grid-template-columns: 1fr 1fr 180px;
      gap: 8mm;
      font-size: 8.5pt;
      break-inside: avoid;
    }}
    .sig-lbl {{ color: #4b5563; margin-bottom: 5mm; }}
    .sig-line {{ border-bottom: 1px solid #111111; }}
    @media print {{
      body {{ background: #ffffff !important; }}
      .no-print {{ display: none !important; }}
      .preview-stage {{ padding: 0 !important; background: #ffffff !important; }}
      .a4-sheet, .a4-sheet.landscape {{
        width: 100% !important;
        max-width: 100% !important;
        min-height: auto !important;
        padding: 0 !important;
        margin: 0 !important;
        border: none !important;
        box-shadow: none !important;
      }}
      .pen-box:hover {{ background: #ffffff !important; }}
    }}
  </style>
</head>
<body>
  <header class="toolbar no-print">
    <div class="toolbar-left">
      <span class="toolbar-title">Spis formatek — {title_esc}</span>
      <div class="seg-group">
        <button id="btn-portrait" type="button" class="seg-btn active" onclick="setOrientation('portrait')">A4 Pionowo</button>
        <button id="btn-landscape" type="button" class="seg-btn" onclick="setOrientation('landscape')">A4 Poziomo</button>
      </div>
      <label>
        <input id="chk-break" type="checkbox" onchange="toggleGroupBreak(this.checked)" />
        Nowa strona per grupa
      </label>
      <label>
        <input id="chk-bw" type="checkbox" {bw_checked} onchange="toggleBw(this.checked)" />
        Tryb drukarki (Cz-B)
      </label>
    </div>
    <div class="toolbar-right">
      <button type="button" class="btn-sec" onclick="clearChecks()">Wyczyść podgląd (+)</button>
      <button type="button" class="btn-print" onclick="window.print()">Drukuj A4</button>
    </div>
  </header>

  <main class="preview-stage">
    <div id="sheet" class="a4-sheet {bw_class}">
      <div class="doc-header">
        <div>
          <div class="doc-title">SPIS FORMATEK DO PRODUKCJI</div>
          <div class="doc-meta">{meta_line}</div>
        </div>
        <div class="doc-right">
          <div><strong>Data wydruku:</strong> <span id="print-date" class="mono"></span></div>
          <div><strong>Podsumowanie:</strong> <span class="mono">{total_groups} gr. · {total_items} poz. · {total_qty} szt. · {total_area_m2:.2} m²</span></div>
        </div>
      </div>
"#
    );

    let mut global_lp = 0usize;
    for ((thk_tenths, material), items) in &groups {
        let thk_str = format_thickness(*thk_tenths as f64 / 10.0);
        let group_qty: usize = items.iter().map(|it| it.qty).sum();
        let group_area: f64 = items
            .iter()
            .map(|it| (it.lpx * it.lpy * it.qty as f64) / 1_000_000.0)
            .sum();

        let mat_html = if material.is_empty() {
            String::new()
        } else {
            format!("<span class=\"mat-label\">{}</span>", html_escape(material))
        };
        let subtotal_label = if material.is_empty() {
            format!("Razem {thk_str} mm:")
        } else {
            format!("Razem {thk_str} mm · {}:", html_escape(material))
        };

        let _ = write!(
            html,
            r#"      <table class="group-table">
        <colgroup>
          <col style="width: 8mm;" />
          <col />
          <col style="width: 26mm;" />
          <col style="width: 17mm;" />
          <col style="width: 11mm;" />
          <col style="width: 36mm;" />
          <col style="width: 16mm;" />
        </colgroup>
        <thead>
          <tr class="group-banner">
            <th colspan="7">
              <div class="banner-flex">
                <div><span class="thk-label">{thk_str} mm</span>{mat_html}</div>
                <div class="mono" style="font-size: 8.5pt; font-weight: 600;">{} poz. · {group_qty} szt. · {group_area:.2} m²</div>
              </div>
            </th>
          </tr>
          <tr class="col-headers">
            <th style="text-align:center;">Lp.</th>
            <th>Nazwa programu / STEP</th>
            <th style="text-align:right;">Wymiar (mm)</th>
            <th style="text-align:center;">Obrzeże</th>
            <th style="text-align:center;">Szt.</th>
            <th>Nesting (max 5/rząd)</th>
            <th style="text-align:center;">Pakow.</th>
          </tr>
        </thead>
        <tbody>
"#,
            items.len()
        );

        for item in items {
            global_lp += 1;
            let mut nest_boxes = String::with_capacity(item.qty * 64);
            for i in 0..item.qty {
                let _ = write!(
                    nest_boxes,
                    "<span class=\"pen-box\" onclick=\"this.classList.toggle('checked')\" title=\"Sztuka {} z {}\"></span>",
                    i + 1,
                    item.qty
                );
            }
            let edge_html = if item.edge_label.is_empty() {
                "<span style=\"color:#6b7280; font-size:8pt;\">—</span>".to_string()
            } else {
                format!(
                    "<span class=\"edge-badge\">{}</span>",
                    html_escape(&item.edge_label)
                )
            };
            let desc_html = if item.desc.is_empty() {
                String::new()
            } else {
                format!("<div class=\"step-sub\">{}</div>", html_escape(&item.desc))
            };

            let _ = write!(
                html,
                r#"          <tr>
            <td class="mono" style="text-align:center; font-weight:600;">{global_lp}</td>
            <td><div class="step-name mono">{}</div>{desc_html}</td>
            <td class="mono" style="text-align:right; white-space:nowrap;">{} × {}</td>
            <td style="text-align:center;">{edge_html}</td>
            <td class="mono" style="text-align:center; font-weight:800; font-size:10pt;">{}</td>
            <td><div class="nest-grid">{nest_boxes}</div></td>
            <td style="text-align:center;"><span class="pen-box pack-box" onclick="this.classList.toggle('checked')" title="Spakowano całość ({} szt.)"></span></td>
          </tr>
"#,
                html_escape(&item.name),
                fmt_dim(item.lpx),
                fmt_dim(item.lpy),
                item.qty,
                item.qty
            );
        }

        let _ = write!(
            html,
            r#"          <tr class="group-subtotal">
            <td colspan="4" style="text-align:right;">{subtotal_label}</td>
            <td class="mono" style="text-align:center;">{group_qty}</td>
            <td colspan="2" class="mono" style="text-align:right;">{group_area:.2} m²</td>
          </tr>
        </tbody>
      </table>
"#
        );
    }

    html.push_str(
        r#"      <div class="doc-footer">
        <div>
          <div class="sig-lbl">Zejście z nestingu (podpis):</div>
          <div class="sig-line"></div>
        </div>
        <div>
          <div class="sig-lbl">Kontrola i pakowanie (podpis):</div>
          <div class="sig-line"></div>
        </div>
        <div>
          <div class="sig-lbl">Data zakończenia:</div>
          <div class="sig-line"></div>
        </div>
      </div>
    </div>
  </main>

  <script>
    (function() {
      const now = new Date();
      const el = document.getElementById("print-date");
      if (el) {
        el.textContent = now.toLocaleDateString("pl-PL") + " " +
          now.toLocaleTimeString("pl-PL", { hour: "2-digit", minute: "2-digit" });
      }
    })();

    function setOrientation(mode) {
      const sheet = document.getElementById("sheet");
      const styleEl = document.getElementById("page-orient-style");
      const btnP = document.getElementById("btn-portrait");
      const btnL = document.getElementById("btn-landscape");
      if (mode === "landscape") {
        sheet.classList.add("landscape");
        styleEl.textContent = "@page { size: A4 landscape; margin: 10mm; }";
        btnL.classList.add("active");
        btnP.classList.remove("active");
      } else {
        sheet.classList.remove("landscape");
        styleEl.textContent = "@page { size: A4 portrait; margin: 10mm; }";
        btnP.classList.add("active");
        btnL.classList.remove("active");
      }
    }

    function toggleGroupBreak(enabled) {
      document.querySelectorAll(".group-table").forEach(function(tbl) {
        tbl.classList.toggle("break-before", enabled);
      });
    }

    function toggleBw(enabled) {
      document.getElementById("sheet").classList.toggle("bw-mode", enabled);
    }

    function clearChecks() {
      document.querySelectorAll(".pen-box.checked").forEach(function(el) {
        el.classList.remove("checked");
      });
    }
  </script>
</body>
</html>
"#,
    );

    html
}

fn resolve_material_label(csv: Option<&CsvLookupRow>, part: Option<&NestInputPart>) -> String {
    if let Some(c) = csv {
        if !c.actual_material.trim().is_empty() {
            return c.actual_material.trim().to_string();
        }
    }
    if let Some(p) = part {
        let mg = p.material_group.trim();
        // Odrzuć generyczne placeholdery z importu DXF/STEP, gdy brak informacji o materiale
        if !mg.is_empty()
            && !mg.eq_ignore_ascii_case("DXF · Rozkrój")
            && !mg.eq_ignore_ascii_case("Płyta")
        {
            if let Some((_, rest)) = mg.split_once('·') {
                let r = rest.trim();
                if !r.is_empty() && !r.eq_ignore_ascii_case("Płyta") && !r.eq_ignore_ascii_case("Rozkrój") {
                    return r.to_string();
                }
            } else {
                return mg.to_string();
            }
        }
    }
    String::new()
}

fn resolve_edge_label(
    csv: Option<&CsvLookupRow>,
    part: Option<&NestInputPart>,
    clean_name: &str,
    lpx: f64,
    lpy: f64,
    has_edge_source: bool,
    templates: &[PartEdgeTemplate],
) -> String {
    if let Some(c) = csv {
        let z = c.zakladka.trim();
        if !z.is_empty() && !z.eq_ignore_ascii_case("BRAK") && z != "0" {
            return z.to_string();
        }
    }
    let outline = part.map(|p| p.banded_outline.as_slice()).unwrap_or(&[]);
    let default_edges = crate::model::EdgeBanding::default();
    let edges = part.map(|p| &p.edges).unwrap_or(&default_edges);
    let res = format_edge_code(clean_name, outline, edges, lpx, lpy, has_edge_source, templates);
    if res.code == "BRAK" {
        String::new()
    } else {
        res.code
    }
}

fn strip_known_ext(s: &str) -> &str {
    let trimmed = s.trim();
    for ext in [".step", ".STEP", ".stp", ".STP", ".dxf", ".DXF", ".scx", ".SCX"] {
        if let Some(stem) = trimmed.strip_suffix(ext) {
            return stem;
        }
    }
    trimmed
}

fn format_thickness(v: f64) -> String {
    if (v - v.round()).abs() < 0.05 {
        format!("{}", v.round() as i64)
    } else {
        format!("{v:.1}")
    }
}

fn fmt_dim(v: f64) -> String {
    if (v - v.round()).abs() < 0.05 {
        format!("{}", v.round() as i64)
    } else {
        format!("{v:.1}")
    }
}

fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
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

fn parse_csv_lookup_rows(doc: &CsvTableDocument) -> Vec<CsvLookupRow> {
    let h = &doc.headers;
    let idx_lpx = find_col(h, &["Kolumna2", "LPX", "Dlugosc", "Length"], 1);
    let idx_lpy = find_col(h, &["Kolumna3", "LPY", "Szerokosc", "Width"], 2);
    let idx_lpz = find_col(h, &["Kolumna4", "LPZ", "Grubosc", "Thickness"], 3);
    let idx_desc = find_col(h, &["Kolumna6", "Opis", "Description"], 5);
    let idx_order_no = find_col(h, &["Kolumna14", "Nr_Zlecenia", "CUSTOM_DESCR_3"], 13);
    let idx_client = find_col(h, &["Kolumna18", "CLIENT", "Klient"], 17);
    let idx_zakladka = find_col(h, &["Zakladka", "Kolumna23", "CUSTOM_DESCR_10"], 22);
    let idx_act_mat = find_col(h, &["Faktyczny_Material", "Kolumna24", "CUSTOM_DESCR_7"], 23);
    let idx_fname = find_col(h, &["Nazwa_Pliku", "Plik_DXF", "Kolumna28", "CUSTOM_DESCR_8"], 27);

    let raw_names: Vec<String> = doc
        .rows
        .iter()
        .map(|r| {
            let n = cell_str(r, idx_fname);
            if !n.is_empty() { n } else { cell_str(r, idx_desc) }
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

        out.push(CsvLookupRow {
            lpx: parse_pos_f64(&cell_str(r, idx_lpx)),
            lpy: parse_pos_f64(&cell_str(r, idx_lpy)),
            lpz: parse_pos_f64(&cell_str(r, idx_lpz)),
            desc,
            order_no: cell_str(r, idx_order_no),
            client: cell_str(r, idx_client),
            zakladka: cell_str(r, idx_zakladka),
            actual_material: cell_str(r, idx_act_mat),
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
    csv_rows: &[CsvLookupRow],
) -> Option<usize> {
    let stem = strip_known_ext(inst.name.trim());
    let stem_lower = stem.to_ascii_lowercase();
    let code_norm = normalize_equivalent_code(&nest_pattern.extract(stem));

    let row_dims_ok = |row: &CsvLookupRow| -> bool {
        match (row.lpx, row.lpy) {
            (Some(rl), Some(rw)) => dims_close(lpx, lpy, rl, rw, 2.5),
            _ => true,
        }
    };

    if let Some((idx, _)) = csv_rows
        .iter()
        .enumerate()
        .find(|(_, r)| !r.stem_lower.is_empty() && r.stem_lower == stem_lower && row_dims_ok(r))
    {
        return Some(idx);
    }
    if !code_norm.is_empty() {
        if let Some((idx, _)) = csv_rows
            .iter()
            .enumerate()
            .find(|(_, r)| !r.code_norm.is_empty() && r.code_norm == code_norm && row_dims_ok(r))
        {
            return Some(idx);
        }
    }
    if let Some((idx, _)) = csv_rows.iter().enumerate().find(|(_, r)| {
        !r.stem_lower.is_empty()
            && (stem_lower.contains(&r.stem_lower) || r.stem_lower.contains(&stem_lower))
            && row_dims_ok(r)
    }) {
        return Some(idx);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dxf_writer::DxfScene;
    use crate::model::{EdgeBanding, GrainDirection};

    #[test]
    fn renders_parts_list_without_csv_grouped_by_thickness_and_strips_step_ext() {
        let mut parts_map = HashMap::new();
        parts_map.insert(
            1,
            NestInputPart {
                part_id: 1,
                name: "S1_05_Wieniec.step".to_string(),
                material_group: "DXF · Rozkrój".to_string(),
                length: 784.0,
                width: 482.0,
                thickness: 18.0,
                grain: GrainDirection::None,
                quantity: 2,
                outer_contour: vec![],
                inner_holes: vec![],
                area_mm2: 377_888.0,
                is_rectangular: true,
                has_slanted_edge: false,
                has_asymmetric_ops: false,
                mirror_override: None,
                rotation_90_override: None,
                edges: EdgeBanding::default(),
                banded_outline: vec![],
                scene: DxfScene {
                    width_x: 784.0,
                    height_y: 482.0,
                    layers: vec![],
                    entities: vec![],
                },
            },
        );
        parts_map.insert(
            2,
            NestInputPart {
                part_id: 2,
                name: "F1_01_Front.STEP".to_string(),
                material_group: "19mm · Płyta".to_string(),
                length: 716.0,
                width: 447.0,
                thickness: 19.0,
                grain: GrainDirection::None,
                quantity: 1,
                outer_contour: vec![],
                inner_holes: vec![],
                area_mm2: 320_052.0,
                is_rectangular: true,
                has_slanted_edge: false,
                has_asymmetric_ops: false,
                mirror_override: None,
                rotation_90_override: None,
                edges: EdgeBanding::default(),
                banded_outline: vec![],
                scene: DxfScene {
                    width_x: 716.0,
                    height_y: 447.0,
                    layers: vec![],
                    entities: vec![],
                },
            },
        );

        let make_inst = |part_id, copy_index, name: &str| NestedPartInstance {
            part_id,
            copy_index,
            name: name.to_string(),
            reflected: false,
            rotation_deg: 0.0,
            tx: 0.0,
            ty: 0.0,
            transformed_contour: vec![],
            label_center: [0.0, 0.0],
            bbox_w: 100.0,
            bbox_h: 100.0,
            area_mm2: 10_000.0,
            paired_slant: false,
            inside_frame: false,
            frozen: false,
        };

        let sheets = vec![NestedSheet {
            sheet_index: 0,
            material_group: "DXF · Rozkrój".to_string(),
            sheet_length: 2800.0,
            sheet_width: 2070.0,
            trim_mm: 10.0,
            placed: vec![
                make_inst(1, 1, "S1_05_Wieniec.step"),
                make_inst(1, 2, "S1_05_Wieniec.step"),
                make_inst(2, 1, "F1_01_Front.STEP"),
            ],
            used_area_mm2: 100_000.0,
            utilization_pct: 10.0,
            waste_m2: 5.0,
            mirrored_instances: 0,
            paired_instances: 0,
            frame_nested_instances: 0,
            stock_sheet_id: None,
            stock_sheet_name: None,
            sheet_contour: None,
            remnants: vec![],
        }];

        let html = render_parts_list_html_report(
            &sheets,
            &parts_map,
            None,
            &PartsListReportOptions {
                job_title: "TEST_BEZ_CSV".to_string(),
                print_bw_default: true,
            },
        );

        assert!(html.contains("18 mm"));
        assert!(html.contains("19 mm"));
        assert!(html.contains("S1_05_Wieniec"));
        assert!(!html.contains("S1_05_Wieniec.step"));
        assert!(html.contains("F1_01_Front"));
        assert!(!html.contains("F1_01_Front.STEP"));
        assert!(html.contains("Drukuj A4"));
        assert!(html.contains("Sztuka 2 z 2"));
        assert!(html.contains("Spakowano całość (2 szt.)"));
    }
}
