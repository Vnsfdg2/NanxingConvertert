//! Moduł tłumaczący obrzeża (z czerwonych ścian STEP `Point2::banded` oraz z `EdgeBanding`)
//! na stolarski system oznaczeń `2K2D` / `2D2K` + trzeci człon `1S` / `2S` dla boków skośnych i łukowych.
//!
//! Kluczowe zasady:
//! - `D` = bok równoległy do dłuższego wymiaru gabarytu (`max(L, W)`),
//! - `K` = bok równoległy do krótszego wymiaru gabarytu (`min(L, W)`),
//! - `S` = bok skośny lub łukowy (`bulge != 0` albo nieosiowy),
//! - Ostatnia litera w parze `K`/`D` oznacza bok oklejany NA KOŃCU (DOMINUJĄCY / przykrywający narożniki):
//!   - `2K2D`: najpierw krótkie, potem długie (długie wystają za róg),
//!   - `2D2K`: najpierw długie, potem krótkie (krótkie wystają za róg — np. szuflady).
//! - **Zabezpieczenie agregatów zaoblających**: gdy oklejony jest tylko jeden typ boku (`cnt_d == 0` lub
//!   `cnt_k == 0`), aktywny bok ZAWSZE stoi na pierwszym miejscu (`1D0K`, `2D0K`, `1K0D`, `2K0D` — nigdy `0K1D`).
//! - **Rozróżnienie `BRAK` vs `0D0K`**:
//!   - `BRAK` — gdy w projekcie brak jakiegokolwiek źródła danych o obrzeżach (`has_edge_source == false`),
//!   - `0D0K` — gdy projekt ma źródło danych o obrzeżach, a ta konkretna formatka celowo nie ma okleiny.

use crate::model::{EdgeBanding, Point2};

/// Kolejność oklejania boków prostych (określa również, który bok dominuje na narożniku).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeBandOrder {
    /// Krótkie → Długie (`K` przed `D`, np. `2K2D`, `2K1D`) — dłuższy bok dominuje.
    ShortThenLong,
    /// Długie → Krótkie (`D` przed `K`, np. `2D2K`, `2D1K`) — krótszy bok dominuje.
    LongThenShort,
}

impl EdgeBandOrder {
    pub fn label(self) -> &'static str {
        match self {
            Self::ShortThenLong => "K→D (długi dominuje, np. 2K2D)",
            Self::LongThenShort => "D→K (krótki dominuje, np. 2D2K)",
        }
    }
}

/// Szablon dopasowania typu formatki po słowach kluczowych w nazwie pliku.
#[derive(Debug, Clone)]
pub struct PartEdgeTemplate {
    pub name: String,
    pub keywords: Vec<String>,
    pub order: EdgeBandOrder,
}

/// Domyślne szablony typów formatek: wszędzie `K→D`, a dla Szuflad `D→K` (z możliwością przełączenia).
pub fn default_part_edge_templates(drawer_long_then_short: bool) -> Vec<PartEdgeTemplate> {
    let drawer_order = if drawer_long_then_short {
        EdgeBandOrder::LongThenShort
    } else {
        EdgeBandOrder::ShortThenLong
    };
    vec![
        // Szuflada przed Front/Bok, aby nazwy typu „Szuflada_front” / „Szuflada_bok” trafiały do Szuflady!
        PartEdgeTemplate {
            name: "Szuflada".to_string(),
            keywords: vec!["szuflad".into(), "szuf".into()],
            order: drawer_order,
        },
        PartEdgeTemplate {
            name: "Front / Drzwi".to_string(),
            keywords: vec![
                "front".into(),
                "drzwi".into(),
                "klapa".into(),
                "czolo".into(),
            ],
            order: EdgeBandOrder::ShortThenLong,
        },
        PartEdgeTemplate {
            name: "Bok / Przegroda".to_string(),
            keywords: vec!["bok".into(), "przegrod".into(), "sciank".into()],
            order: EdgeBandOrder::ShortThenLong,
        },
        PartEdgeTemplate {
            name: "Wieniec / Półka / Blat".to_string(),
            keywords: vec![
                "wieniec".into(),
                "polk".into(),
                "dno".into(),
                "blat".into(),
                "cokol".into(),
            ],
            order: EdgeBandOrder::ShortThenLong,
        },
        PartEdgeTemplate {
            name: "Listwa / Panel / Blenda".to_string(),
            keywords: vec![
                "listw".into(),
                "panel".into(),
                "blend".into(),
                "pas".into(),
            ],
            order: EdgeBandOrder::ShortThenLong,
        },
    ]
}

/// Rodzaj pojedynczego odcinka konturu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SegmentEdgeKind {
    /// Bok równoległy do dłuższego wymiaru gabarytu (`D`).
    Long,
    /// Bok równoległy do krótszego wymiaru gabarytu (`K`).
    Short,
    /// Bok skośny lub łukowy (`S`).
    Slant,
}

/// Zliczone oklejone boki formatki.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClassifiedEdgeCounts {
    pub long_count: usize,
    pub short_count: usize,
    pub slant_count: usize,
}

impl ClassifiedEdgeCounts {
    pub fn total(self) -> usize {
        self.long_count + self.short_count + self.slant_count
    }
}

/// Wynik tłumaczenia obrzeży na kod oklejania.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EdgeCodeResult {
    pub code: String,
    pub counts: ClassifiedEdgeCounts,
    pub order: EdgeBandOrder,
    pub matched_template: Option<String>,
}

/// Klasyfikuje pojedynczy odcinek `a -> b` jako `Long` (`D`), `Short` (`K`) lub `Slant` (`S`).
pub fn classify_segment(a: Point2, b: Point2, length: f64, width: f64) -> SegmentEdgeKind {
    if a.bulge.abs() > 1e-4 {
        return SegmentEdgeKind::Slant;
    }
    let dx = (b.x - a.x).abs();
    let dy = (b.y - a.y).abs();
    let len = dx.hypot(dy);
    let axis_tol = (len * 0.02).clamp(0.5, 2.0);
    if dy <= axis_tol && dx > axis_tol {
        // Odcinek poziomy (oś X -> długość `length`)
        if length >= width {
            SegmentEdgeKind::Long
        } else {
            SegmentEdgeKind::Short
        }
    } else if dx <= axis_tol && dy > axis_tol {
        // Odcinek pionowy (oś Y -> szerokość `width`)
        if width > length {
            SegmentEdgeKind::Long
        } else {
            SegmentEdgeKind::Short
        }
    } else {
        SegmentEdgeKind::Slant
    }
}

/// Zlicza oklejone boki (`D`, `K`, `S`) z konturu `Point2` (z flagą `banded`).
pub fn classify_outline_edges(
    outline: &[Point2],
    length: f64,
    width: f64,
) -> ClassifiedEdgeCounts {
    let mut counts = ClassifiedEdgeCounts::default();
    let n = outline.len();
    if n < 3 {
        return counts;
    }
    for i in 0..n {
        let a = outline[i];
        if !a.banded {
            continue;
        }
        let b = outline[(i + 1) % n];
        if (b.x - a.x).hypot(b.y - a.y) < 1.0 {
            continue;
        }
        match classify_segment(a, b, length, width) {
            SegmentEdgeKind::Long => counts.long_count += 1,
            SegmentEdgeKind::Short => counts.short_count += 1,
            SegmentEdgeKind::Slant => counts.slant_count += 1,
        }
    }
    counts
}

/// Zlicza oklejone boki (`D`, `K`) z 4-stronnego `EdgeBanding` (`F1..F4`).
pub fn classify_rect_edges(
    edges: &EdgeBanding,
    length: f64,
    width: f64,
) -> ClassifiedEdgeCounts {
    let horiz = usize::from(edges.face1_bottom > 0.01) + usize::from(edges.face2_top > 0.01);
    let vert = usize::from(edges.face3_left > 0.01) + usize::from(edges.face4_right > 0.01);
    let (long_count, short_count) = if length >= width {
        (horiz, vert)
    } else {
        (vert, horiz)
    };
    ClassifiedEdgeCounts {
        long_count,
        short_count,
        slant_count: 0,
    }
}

/// Dopasowuje szablon kolejności oklejania po nazwie formatki (case-insensitive, bez polskich znaków).
pub fn match_part_edge_template<'a>(
    part_name: &str,
    templates: &'a [PartEdgeTemplate],
) -> Option<&'a PartEdgeTemplate> {
    let norm = normalize_pl_lower(part_name);
    templates
        .iter()
        .find(|t| t.keywords.iter().any(|kw| !kw.is_empty() && norm.contains(kw)))
}

/// Formatuje kod oklejania (`2K2D`, `2D2K`, `1D0K`, `1K1D1S`, `2K2D2S`, `0D0K`, `BRAK`)
/// zgodnie z twardą regułą bezpieczeństwa agregatów zaoblających oraz rozróżnieniem `BRAK` vs `0D0K`.
pub fn format_edge_code(
    part_name: &str,
    outline: &[Point2],
    fallback_edges: &EdgeBanding,
    length: f64,
    width: f64,
    has_edge_source: bool,
    templates: &[PartEdgeTemplate],
) -> EdgeCodeResult {
    let matched = match_part_edge_template(part_name, templates);
    let order = matched
        .map(|t| t.order)
        .unwrap_or(EdgeBandOrder::ShortThenLong);
    let matched_template = matched.map(|t| t.name.clone());

    let counts = if outline.iter().any(|p| p.banded) {
        classify_outline_edges(outline, length, width)
    } else if fallback_edges.active_count() > 0 {
        classify_rect_edges(fallback_edges, length, width)
    } else {
        ClassifiedEdgeCounts::default()
    };

    let d = counts.long_count;
    let k = counts.short_count;
    let s = counts.slant_count;

    let code = if d == 0 && k == 0 && s == 0 {
        if has_edge_source {
            "0D0K".to_string()
        } else {
            "BRAK".to_string()
        }
    } else {
        let base = if d > 0 && k == 0 {
            // Twarda reguła: aktywny bok zawsze pierwszy (nigdy 0K1D!)
            format!("{d}D0K")
        } else if k > 0 && d == 0 {
            // Twarda reguła: aktywny bok zawsze pierwszy (nigdy 0D1K!)
            format!("{k}K0D")
        } else if d == 0 && k == 0 {
            // Tylko boki skośne
            "0D0K".to_string()
        } else {
            // Oba typy boków obecne -> kolejność z szablonu
            match order {
                EdgeBandOrder::ShortThenLong => format!("{k}K{d}D"),
                EdgeBandOrder::LongThenShort => format!("{d}D{k}K"),
            }
        };

        if s > 0 {
            format!("{base}{s}S")
        } else {
            base
        }
    };

    EdgeCodeResult {
        code,
        counts,
        order,
        matched_template,
    }
}

/// Odczytuje z gotowego kodu tekstowego (np. `2K2D`, `2D2K`, `2K1D1S`, `GD`, `LP`),
/// która grupa boków dominuje na narożnikach (`D` czy `K`).
pub fn parse_edge_code_dominance(code: &str, fallback: EdgeBandOrder) -> EdgeBandOrder {
    let up = code.trim().trim_end_matches('*').trim().to_ascii_uppercase();
    if up.is_empty() || up == "BRAK" || up == "0" || up == "0D0K" || up == "0K0D" {
        return fallback;
    }
    if up == "GD" {
        return EdgeBandOrder::ShortThenLong;
    }
    if up == "LP" {
        return EdgeBandOrder::LongThenShort;
    }
    // Usuń końcowy człon skośny (np. "1S", "2S"), aby sprawdzić ostatnią literę z pary D/K
    let pos_d = up.rfind('D');
    let pos_k = up.rfind('K');
    match (pos_d, pos_k) {
        (Some(pd), Some(pk)) => {
            if pd > pk {
                EdgeBandOrder::ShortThenLong // D na końcu -> D dominuje (K→D)
            } else {
                EdgeBandOrder::LongThenShort // K na końcu -> K dominuje (D→K)
            }
        }
        (Some(_), None) => EdgeBandOrder::ShortThenLong,
        (None, Some(_)) => EdgeBandOrder::LongThenShort,
        (None, None) => fallback,
    }
}

fn normalize_pl_lower(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'ą' | 'Ą' => 'a',
            'ć' | 'Ć' => 'c',
            'ę' | 'Ę' => 'e',
            'ł' | 'Ł' => 'l',
            'ń' | 'Ń' => 'n',
            'ó' | 'Ó' => 'o',
            'ś' | 'Ś' => 's',
            'ź' | 'Ź' | 'ż' | 'Ż' => 'z',
            other => other.to_ascii_lowercase(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ConvertOptions;
    use crate::step_parser::parse_and_normalize_step;
    use std::path::Path;

    #[test]
    fn enforces_active_side_first_rule_and_brak_vs_0d0k() {
        let templates = default_part_edge_templates(true);

        // Brak źródła danych o obrzeżach -> BRAK
        let r_brak = format_edge_code(
            "S1_07_Plecy",
            &[],
            &EdgeBanding::default(),
            800.0,
            400.0,
            false,
            &templates,
        );
        assert_eq!(r_brak.code, "BRAK");

        // Jest źródło danych, ale 0 boków oklejonych -> 0D0K
        let r_zero = format_edge_code(
            "S1_07_Plecy",
            &[],
            &EdgeBanding::default(),
            800.0,
            400.0,
            true,
            &templates,
        );
        assert_eq!(r_zero.code, "0D0K");

        // 1 długi, 0 krótkich -> ZAWSZE 1D0K (nigdy 0K1D!)
        let e1d = EdgeBanding {
            face1_bottom: 0.8,
            face2_top: 0.0,
            face3_left: 0.0,
            face4_right: 0.0,
        };
        let r_1d = format_edge_code("S1_17_Polka", &[], &e1d, 600.0, 300.0, true, &templates);
        assert_eq!(r_1d.code, "1D0K");

        // 1 krótki, 0 długich -> ZAWSZE 1K0D
        let e1k = EdgeBanding {
            face1_bottom: 0.0,
            face2_top: 0.0,
            face3_left: 0.8,
            face4_right: 0.0,
        };
        let r_1k = format_edge_code("S1_17_Polka", &[], &e1k, 600.0, 300.0, true, &templates);
        assert_eq!(r_1k.code, "1K0D");
    }

    #[test]
    fn applies_part_type_templates_for_front_and_drawer_and_slants() {
        let templates = default_part_edge_templates(true);
        let all4 = EdgeBanding {
            face1_bottom: 0.8,
            face2_top: 0.8,
            face3_left: 0.8,
            face4_right: 0.8,
        };

        // Front / Drzwi -> K→D (2K2D)
        let r_front = format_edge_code("S1_08_Drzwi", &[], &all4, 1897.0, 407.0, true, &templates);
        assert_eq!(r_front.code, "2K2D");
        assert_eq!(r_front.order, EdgeBandOrder::ShortThenLong);
        assert_eq!(parse_edge_code_dominance(&r_front.code, EdgeBandOrder::LongThenShort), EdgeBandOrder::ShortThenLong);

        // Szuflada -> D→K (2D2K)
        let r_szuf = format_edge_code("S1_13_Szuflada_front", &[], &all4, 500.0, 200.0, true, &templates);
        assert_eq!(r_szuf.code, "2D2K");
        assert_eq!(r_szuf.order, EdgeBandOrder::LongThenShort);
        assert_eq!(parse_edge_code_dominance(&r_szuf.code, EdgeBandOrder::ShortThenLong), EdgeBandOrder::LongThenShort);

        // 5-bok ze ściętym narożnikiem (2 długie, 2 krótkie, 1 skos) -> 2K2D1S
        let mut pent = vec![
            Point2::new(0.0, 0.0),
            Point2::new(600.0, 0.0),
            Point2::new(600.0, 200.0),
            Point2::new(500.0, 300.0),
            Point2::new(0.0, 300.0),
        ];
        for p in &mut pent {
            p.banded = true;
        }
        let r_pent = format_edge_code("S3_01_Blat_skos", &pent, &EdgeBanding::default(), 600.0, 300.0, true, &templates);
        assert_eq!(r_pent.code, "2K2D1S");
        assert_eq!(r_pent.counts.slant_count, 1);
    }

    #[test]
    fn classifies_real_step_slanted_and_rect_edges_when_present() {
        let templates = default_part_edge_templates(true);
        let p_tri = Path::new(r"d:\WorkerResource\zamkio\paczka_WikiCNC_v5_c\2_STEP\SZ-00-02_Panel_174,3x230,6.step");
        if p_tri.exists() {
            let txt = std::fs::read_to_string(p_tri).expect("read triangle STEP");
            let solid = parse_and_normalize_step(&txt).expect("parse triangle STEP");
            let prog = crate::detector::detect_panel_program_raw(
                &solid,
                "SZ-00-02_Panel_174,3x230,6",
                &ConvertOptions::default(),
            );
            let res = format_edge_code(
                &prog.name,
                &prog.outline,
                &prog.edges,
                prog.length,
                prog.width,
                true,
                &templates,
            );
            assert!(res.counts.slant_count >= 1, "Powinien wykryć min. 1 bok skośny: {res:?}");
            assert!(res.code.ends_with('S'), "Kod powinien kończyć się członem S: {}", res.code);
        }

        let p_rect = Path::new(r"d:\WorkerResource\zamkio\paczka_WikiCNC_v5_c\2_STEP\SZ-00-05_Panel_100x2260.step");
        if p_rect.exists() {
            let txt = std::fs::read_to_string(p_rect).expect("read panel STEP");
            let solid = parse_and_normalize_step(&txt).expect("parse panel STEP");
            let prog = crate::detector::detect_panel_program_raw(
                &solid,
                "SZ-00-05_Panel_100x2260",
                &ConvertOptions::default(),
            );
            let res = format_edge_code(
                &prog.name,
                &prog.outline,
                &prog.edges,
                prog.length,
                prog.width,
                true,
                &templates,
            );
            assert!(res.counts.total() >= 3, "Powinien wykryć oklejone boki ze STEP: {res:?}");
        }
    }
}
