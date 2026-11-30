//! Wspólny moduł wykrywania kodów formatek z puli nazw plików.
//!
//! Zamiast ręcznego przemianowywania plików albo sztywnego regexa pod jeden system,
//! analizuje całą pulę załadowanych nazw naraz względem tablicy szablonów (układy
//! liter i cyfr obok siebie), odrzuca wymiary (`18x500x700`) oraz stałe dekorów
//! (`DEKOR18`, `MDF18`), i wybiera wzorzec o najwyższym pokryciu i unikalności.

use std::collections::HashSet;

/// Klasa pojedynczego tokenu (fragmentu nazwy rozdzielonego separatorami `-`, `_`, `.`, spacja).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenKind {
    /// Same litery ASCII, np. `SZ`, `Bok`, `Front`, `Swspolne`
    Alpha,
    /// Same cyfry ASCII, np. `03`, `01`, `14`, `42`
    Num,
    /// Litery + cyfry (lub cyfry + litery), np. `S01`, `P15`, `M02`, `EL04`
    Alnum,
    /// Wymiar typu `18x500x700`, `720x400`, `18mm` — nigdy nie jest kodem formatki
    Dimension,
    /// Inny token (np. znaki specjalne / polskie słowa bez cyfr długie)
    Other,
}

#[derive(Debug, Clone)]
struct Token<'a> {
    text: &'a str,
    start: usize,
    end: usize,
    kind: TokenKind,
}

/// Identyfikator wbudowanego szablonu kodu formatki.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeTemplateId {
    /// `SZ-03-01`, `K-12-05`, `SZ_03_01` — prefiks literowy (1–4 litery) + 2 grupy cyfr
    AlphaNumNum,
    /// `S14_P15`, `S19-P50`, `P08_S13` — dwie sąsiednie grupy literowo-cyfrowe
    AlnumAlnum,
    /// `S01_03`, `M02-14`, `A3_12` — grupa literowo-cyfrowa + grupa cyfr
    AlnumNum,
    /// `Swspolne_P65`, `Wsp_12` — słowo kluczowe + numer/kod `Pxx`
    KeywordNum,
    /// `03-01`, `12_04` — dwie grupy cyfr rozdzielone `-` lub `_` na początku nazwy
    NumNumPrefix,
    /// `EL04`, `F12`, `P15` — pojedyncza krótka grupa literowo-cyfrowa
    AlnumSingle,
    /// `42_Front...` -> `42` — numer porządkowy na początku nazwy
    NumPrefix,
    /// Brak pasującego wzorca — pierwszy człon przed separatorem
    FallbackFirstToken,
}

impl CodeTemplateId {
    pub fn label(self) -> &'static str {
        match self {
            Self::AlphaNumNum => "Litery-Cyfry-Cyfry (np. SZ-03-01)",
            Self::AlnumAlnum => "Kod-Kod (np. S14_P15)",
            Self::AlnumNum => "Kod-Numer (np. S01_03)",
            Self::KeywordNum => "Słowo-Numer (np. SW_P65)",
            Self::NumNumPrefix => "Numer-Numer (np. 03-01)",
            Self::AlnumSingle => "Kod alfanumeryczny (np. P15)",
            Self::NumPrefix => "Numer początkowy (np. 42)",
            Self::FallbackFirstToken => "Pierwszy człon nazwy",
        }
    }

    fn specificity(self) -> f64 {
        match self {
            Self::AlphaNumNum => 1.38,
            Self::AlnumAlnum => 1.34,
            Self::AlnumNum => 1.28,
            Self::KeywordNum => 1.18,
            Self::NumNumPrefix => 1.14,
            Self::AlnumSingle => 0.92,
            Self::NumPrefix => 0.78,
            Self::FallbackFirstToken => 0.40,
        }
    }
}

/// Pozycja dopasowania szablonu w nazwie pliku.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchPosition {
    /// Na samym początku nazwy (token 0)
    StartOnly,
    /// Dowolne miejsce w nazwie (np. `14_Wieniec-polka_S14_P15`)
    Anywhere,
}

/// Wynik analizy całej puli nazw plików dla bieżącego zlecenia.
#[derive(Debug, Clone)]
pub struct BatchCodePattern {
    pub template: CodeTemplateId,
    pub position: MatchPosition,
    pub matched_count: usize,
    pub total_count: usize,
    pub unique_count: usize,
    pub sample_code: String,
}

impl BatchCodePattern {
    /// Wyciąga kod formatki z pojedynczej nazwy zgodnie z wykrytym wzorcem dla całej paczki.
    /// Jeśli pojedynczy plik jest wyjątkiem w paczce (np. `Swspolne_P65` w paczce `S14_P15`),
    /// przechodzi kontrolowany fallback przez pozostałe szablony.
    pub fn extract(&self, name: &str) -> String {
        let stem = strip_file_ext(name.trim());
        if stem.is_empty() {
            return String::new();
        }
        let tokens = tokenize(stem);

        if let Some(code) = match_template(stem, &tokens, self.template, self.position) {
            return code;
        }
        // Jeśli wzorzec był StartOnly, sprawdź ten sam szablon w dowolnym miejscu
        if self.position == MatchPosition::StartOnly {
            if let Some(code) = match_template(stem, &tokens, self.template, MatchPosition::Anywhere)
            {
                return code;
            }
        }

        // Kontrolowany fallback dla pojedynczych wyjątków w paczce
        const FALLBACK_ORDER: &[(CodeTemplateId, MatchPosition)] = &[
            (CodeTemplateId::AlphaNumNum, MatchPosition::Anywhere),
            (CodeTemplateId::AlnumAlnum, MatchPosition::Anywhere),
            (CodeTemplateId::AlnumNum, MatchPosition::Anywhere),
            (CodeTemplateId::KeywordNum, MatchPosition::Anywhere),
            (CodeTemplateId::NumNumPrefix, MatchPosition::StartOnly),
            (CodeTemplateId::AlnumSingle, MatchPosition::StartOnly),
            (CodeTemplateId::NumPrefix, MatchPosition::StartOnly),
        ];
        for &(tpl, pos) in FALLBACK_ORDER {
            if tpl == self.template {
                continue;
            }
            if let Some(code) = match_template(stem, &tokens, tpl, pos) {
                return code;
            }
        }

        // Ostateczny fallback: pierwszy sensowny token (max 14 znaków)
        if let Some(first) = tokens.first() {
            return truncate_chars(first.text, 14);
        }
        truncate_chars(stem, 14)
    }

    /// Krótki opis wykrytego wzorca do wyświetlenia w UI / nagłówku raportu.
    pub fn summary(&self) -> String {
        if self.sample_code.is_empty() {
            format!(
                "{} ({}/{})",
                self.template.label(),
                self.matched_count,
                self.total_count
            )
        } else {
            format!(
                "np. {} ({}/{})",
                self.sample_code, self.matched_count, self.total_count
            )
        }
    }
}

/// Analizuje całą pulę załadowanych nazw plików i automatycznie wybiera
/// najlepszy szablon kodu formatki dla tego zlecenia.
pub fn detect_batch_code_pattern<S: AsRef<str>>(names: &[S]) -> BatchCodePattern {
    let stems: Vec<&str> = names
        .iter()
        .map(|s| strip_file_ext(s.as_ref().trim()))
        .filter(|s| !s.is_empty())
        .collect();

    let total = stems.len();
    if total == 0 {
        return BatchCodePattern {
            template: CodeTemplateId::FallbackFirstToken,
            position: MatchPosition::StartOnly,
            matched_count: 0,
            total_count: 0,
            unique_count: 0,
            sample_code: String::new(),
        };
    }

    let tokenized: Vec<(&str, Vec<Token<'_>>)> =
        stems.iter().map(|&s| (s, tokenize(s))).collect();

    const CANDIDATES: &[(CodeTemplateId, MatchPosition, f64)] = &[
        (CodeTemplateId::AlphaNumNum, MatchPosition::StartOnly, 1.06),
        (CodeTemplateId::AlphaNumNum, MatchPosition::Anywhere, 1.00),
        (CodeTemplateId::AlnumAlnum, MatchPosition::StartOnly, 1.05),
        (CodeTemplateId::AlnumAlnum, MatchPosition::Anywhere, 1.00),
        (CodeTemplateId::AlnumNum, MatchPosition::StartOnly, 1.06),
        (CodeTemplateId::AlnumNum, MatchPosition::Anywhere, 0.98),
        (CodeTemplateId::NumNumPrefix, MatchPosition::StartOnly, 1.04),
        (CodeTemplateId::KeywordNum, MatchPosition::Anywhere, 0.95),
        (CodeTemplateId::AlnumSingle, MatchPosition::StartOnly, 1.04),
        (CodeTemplateId::AlnumSingle, MatchPosition::Anywhere, 0.85),
        (CodeTemplateId::NumPrefix, MatchPosition::StartOnly, 1.02),
    ];

    let mut best_score = 0.0_f64;
    let mut best: Option<BatchCodePattern> = None;

    for &(tpl, pos, pos_bonus) in CANDIDATES {
        let mut matched = 0usize;
        let mut uniq: HashSet<String> = HashSet::new();
        let mut first_sample = String::new();

        for (stem, toks) in &tokenized {
            if let Some(code) = match_template(stem, toks, tpl, pos) {
                matched += 1;
                if first_sample.is_empty() {
                    first_sample = code.clone();
                }
                uniq.insert(code.to_ascii_uppercase());
            }
        }

        if matched == 0 {
            continue;
        }

        // Odrzuć stały dekor/materiał powtarzający się identycznie w całej paczce (np. DEKOR18, MDF18)
        if matched >= 3 && uniq.len() == 1 {
            continue;
        }

        let coverage = matched as f64 / total as f64;
        let uniqueness = if matched <= 1 {
            1.0
        } else {
            uniq.len() as f64 / matched as f64
        };

        // Gdy paczka ma >= 4 pliki, a wzorzec daje prawie same duplikaty (np. 1–2 kody na 20 plików),
        // mocno go karzemy — to raczej numer grupy/szafki niż kod formatki.
        let dup_factor = if matched >= 4 && uniqueness < 0.25 {
            0.35
        } else {
            0.30 + 0.70 * uniqueness
        };

        let score = coverage * dup_factor * tpl.specificity() * pos_bonus;
        if score > best_score {
            best_score = score;
            best = Some(BatchCodePattern {
                template: tpl,
                position: pos,
                matched_count: matched,
                total_count: total,
                unique_count: uniq.len(),
                sample_code: first_sample,
            });
        }
    }

    best.unwrap_or_else(|| {
        let sample = tokenized
            .first()
            .and_then(|(_, t)| t.first())
            .map(|t| truncate_chars(t.text, 14))
            .unwrap_or_default();
        BatchCodePattern {
            template: CodeTemplateId::FallbackFirstToken,
            position: MatchPosition::StartOnly,
            matched_count: total,
            total_count: total,
            unique_count: total,
            sample_code: sample,
        }
    })
}

/// Opcjonalna normalizacja równoważnych kodów szafki/formatki do postaci kanonicznej
/// (np. `SZ-03-01` → `S3_01`, `S03_01` → `S3_01`). Przydatna do porównywania/parowania.
pub fn normalize_equivalent_code(code: &str) -> String {
    let toks = tokenize(code.trim());
    // SZ-03-01 / S-03-01 -> S3_01
    if toks.len() == 3
        && toks[0].kind == TokenKind::Alpha
        && toks[1].kind == TokenKind::Num
        && toks[2].kind == TokenKind::Num
    {
        let pfx = toks[0].text.to_ascii_uppercase();
        if pfx == "SZ" || pfx == "S" {
            let cab = toks[1].text.trim_start_matches('0');
            let cab = if cab.is_empty() { "0" } else { cab };
            return format!("S{cab}_{}", toks[2].text);
        }
    }
    // S03_01 / S03_P01 -> S3_01
    if toks.len() == 2 && toks[0].kind == TokenKind::Alnum {
        let up0 = toks[0].text.to_ascii_uppercase();
        if let Some(rest) = up0.strip_prefix('S') {
            if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()) {
                let cab = rest.trim_start_matches('0');
                let cab = if cab.is_empty() { "0" } else { cab };
                let up1 = toks[1].text.to_ascii_uppercase();
                let part = up1.strip_prefix('P').unwrap_or(&up1);
                if !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()) {
                    return format!("S{cab}_{part}");
                }
            }
        }
    }
    code.trim().to_ascii_uppercase()
}

fn match_template(
    stem: &str,
    tokens: &[Token<'_>],
    tpl: CodeTemplateId,
    pos: MatchPosition,
) -> Option<String> {
    if tokens.is_empty() {
        return None;
    }
    let max_start = match pos {
        MatchPosition::StartOnly => 1.min(tokens.len()),
        MatchPosition::Anywhere => tokens.len(),
    };

    match tpl {
        CodeTemplateId::AlphaNumNum => {
            // [1..=4 litery] sep [1..=4 cyfry] sep [1..=4 cyfry], np. SZ-03-01, K_12_05
            for i in 0..max_start {
                if i + 2 >= tokens.len() {
                    break;
                }
                let (a, b, c) = (&tokens[i], &tokens[i + 1], &tokens[i + 2]);
                if a.kind == TokenKind::Alpha
                    && (1..=4).contains(&a.text.len())
                    && b.kind == TokenKind::Num
                    && (1..=4).contains(&b.text.len())
                    && c.kind == TokenKind::Num
                    && (1..=4).contains(&c.text.len())
                    && is_code_sep(stem, a.end, b.start)
                    && is_code_sep(stem, b.end, c.start)
                {
                    return Some(stem[a.start..c.end].to_string());
                }
            }
            None
        }
        CodeTemplateId::AlnumAlnum => {
            // [Alnum 2..=6] sep [Alnum 2..=6], np. S14_P15, S19-P50, P08_S13
            for i in 0..max_start {
                if i + 1 >= tokens.len() {
                    break;
                }
                let (a, b) = (&tokens[i], &tokens[i + 1]);
                if is_short_code_alnum(a)
                    && is_short_code_alnum(b)
                    && is_code_sep(stem, a.end, b.start)
                {
                    return Some(stem[a.start..b.end].to_string());
                }
            }
            None
        }
        CodeTemplateId::AlnumNum => {
            // [Alnum 2..=6] sep [Num 1..=4], np. S01_03, M02-14, A3_05
            for i in 0..max_start {
                if i + 1 >= tokens.len() {
                    break;
                }
                let (a, b) = (&tokens[i], &tokens[i + 1]);
                if is_short_code_alnum(a)
                    && b.kind == TokenKind::Num
                    && (1..=4).contains(&b.text.len())
                    && is_code_sep(stem, a.end, b.start)
                {
                    return Some(stem[a.start..b.end].to_string());
                }
            }
            None
        }
        CodeTemplateId::KeywordNum => {
            // np. Swspolne_P65 -> SW_P65, Wsp_12 -> Wsp_12
            for i in 0..max_start {
                if i + 1 >= tokens.len() {
                    break;
                }
                let (a, b) = (&tokens[i], &tokens[i + 1]);
                let up = a.text.to_ascii_uppercase();
                if matches!(up.as_str(), "SWSPOLNE" | "WSPOLNE" | "WSP" | "SW")
                    && (is_short_code_alnum(b)
                        || (b.kind == TokenKind::Num && (1..=4).contains(&b.text.len())))
                    && is_code_sep(stem, a.end, b.start)
                {
                    let short_kw = if up == "SWSPOLNE" || up == "WSPOLNE" {
                        "SW"
                    } else {
                        a.text
                    };
                    return Some(format!("{short_kw}_{}", b.text));
                }
            }
            None
        }
        CodeTemplateId::NumNumPrefix => {
            // [Num 1..=4] sep [Num 1..=4] na początku nazwy, np. 03-01, 12_04
            if tokens.len() >= 2 {
                let (a, b) = (&tokens[0], &tokens[1]);
                if a.kind == TokenKind::Num
                    && (1..=4).contains(&a.text.len())
                    && b.kind == TokenKind::Num
                    && (1..=4).contains(&b.text.len())
                    && is_code_sep(stem, a.end, b.start)
                {
                    return Some(stem[a.start..b.end].to_string());
                }
            }
            None
        }
        CodeTemplateId::AlnumSingle => {
            // Pojedynczy krótki kod literowo-cyfrowy (2..=7 znaków), np. P15, EL04, F12
            for i in 0..max_start {
                let a = &tokens[i];
                if is_short_code_alnum(a) {
                    return Some(a.text.to_string());
                }
            }
            None
        }
        CodeTemplateId::NumPrefix => {
            let a = &tokens[0];
            if a.kind == TokenKind::Num && (1..=4).contains(&a.text.len()) {
                return Some(a.text.to_string());
            }
            None
        }
        CodeTemplateId::FallbackFirstToken => {
            Some(truncate_chars(tokens[0].text, 14))
        }
    }
}

fn is_short_code_alnum(t: &Token<'_>) -> bool {
    if t.kind != TokenKind::Alnum || !(2..=7).contains(&t.text.len()) {
        return false;
    }
    // Odrzuć typowe nazwy grubości / materiałów typu `18MM`, `MDF18`, `HDF3`, `DEKOR18`
    let up = t.text.to_ascii_uppercase();
    if up.ends_with("MM")
        || up.starts_with("DEKOR")
        || up.starts_with("MDF")
        || up.starts_with("HDF")
        || up.starts_with("PLYTA")
    {
        return false;
    }
    true
}

/// Sprawdza, czy między dwoma tokenami znajduje się pojedynczy separator kodowy (`-`, `_`, `.`).
fn is_code_sep(stem: &str, end_a: usize, start_b: usize) -> bool {
    if start_b <= end_a || start_b - end_a > 2 {
        return false;
    }
    let sep = &stem[end_a..start_b];
    sep.chars().all(|c| c == '-' || c == '_' || c == '.')
}

fn tokenize(s: &str) -> Vec<Token<'_>> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;

    for (idx, ch) in s.char_indices() {
        let is_sep = ch == '_' || ch == '-' || ch == ' ' || ch == '.' || ch == '/' || ch == '\\';
        if is_sep {
            if let Some(st) = start.take() {
                let text = &s[st..idx];
                out.push(Token {
                    text,
                    start: st,
                    end: idx,
                    kind: classify_token(text),
                });
            }
        } else if start.is_none() {
            start = Some(idx);
        }
    }
    if let Some(st) = start {
        let text = &s[st..];
        out.push(Token {
            text,
            start: st,
            end: s.len(),
            kind: classify_token(text),
        });
    }
    out
}

fn classify_token(text: &str) -> TokenKind {
    if is_dimension_token(text) {
        return TokenKind::Dimension;
    }
    let has_alpha = text.chars().any(|c| c.is_ascii_alphabetic());
    let has_digit = text.chars().any(|c| c.is_ascii_digit());
    let all_ascii_alnum = text.chars().all(|c| c.is_ascii_alphanumeric());

    if all_ascii_alnum {
        if has_alpha && has_digit {
            TokenKind::Alnum
        } else if has_digit {
            TokenKind::Num
        } else if has_alpha {
            TokenKind::Alpha
        } else {
            TokenKind::Other
        }
    } else {
        TokenKind::Other
    }
}

/// Wykrywa wymiary typu `18x500x700`, `720x400`, `2800X2070`, `18mm`.
fn is_dimension_token(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if let Some(num) = lower.strip_suffix("mm") {
        if !num.is_empty() && num.chars().all(|c| c.is_ascii_digit() || c == ',' || c == '.') {
            return true;
        }
    }
    if lower.contains('x') {
        let parts: Vec<&str> = lower.split('x').collect();
        if parts.len() >= 2
            && parts
                .iter()
                .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
        {
            return true;
        }
    }
    false
}

fn strip_file_ext(name: &str) -> &str {
    for ext in [".dxf", ".DXF", ".step", ".STEP", ".stp", ".STP", ".scx", ".SCX"] {
        if let Some(s) = name.strip_suffix(ext) {
            return s;
        }
    }
    name
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i >= max_chars {
            break;
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_sz_dash_format_and_preserves_exact_code() {
        let names = [
            "SZ-03-01_Bok_lewy_18x500x700.dxf",
            "SZ-03-02_Bok_prawy_18x500x700.dxf",
            "SZ-03-03_Wieniec_18x500x600.dxf",
            "SZ-04-01_Front_DEKOR18.dxf",
        ];
        let pat = detect_batch_code_pattern(&names);
        assert_eq!(pat.template, CodeTemplateId::AlphaNumNum);
        assert_eq!(pat.extract(names[0]), "SZ-03-01");
        assert_eq!(pat.extract(names[3]), "SZ-04-01");
        assert_eq!(normalize_equivalent_code("SZ-03-01"), "S3_01");
        assert_eq!(normalize_equivalent_code("S03_01"), "S3_01");
    }

    #[test]
    fn detects_s01_03_prefix_format() {
        let names = [
            "S01_03_18x364x400",
            "S01_04_18x364x400",
            "S02_01_18x500x700",
            "S02_02_18x500x700",
        ];
        let pat = detect_batch_code_pattern(&names);
        assert_eq!(pat.template, CodeTemplateId::AlnumNum);
        assert_eq!(pat.extract(names[0]), "S01_03");
        assert_eq!(pat.extract(names[2]), "S02_01");
    }

    #[test]
    fn detects_s14_p15_anywhere_even_with_leading_group_number() {
        let names = [
            "14_Wieniec-polka_S14_P15",
            "14_Wieniec-polka_S14_P16",
            "02_Wieniec-polka_S12_P01",
            "42_Front_S19_P50",
            "52_Listwa-pasa-skosnego-Minifix_Swspolne_P65",
        ];
        let pat = detect_batch_code_pattern(&names);
        assert_eq!(pat.template, CodeTemplateId::AlnumAlnum);
        assert_eq!(pat.extract(names[0]), "S14_P15");
        assert_eq!(pat.extract(names[1]), "S14_P16");
        assert_eq!(pat.extract(names[3]), "S19_P50");
        // Fallback dla Swspolne_P65 w paczce Sxx_Pxx
        assert_eq!(pat.extract(names[4]), "SW_P65");
    }

    #[test]
    fn rejects_constant_decor_token_and_picks_unique_prefix() {
        let names = [
            "06_Bok_H1180_ST37",
            "08_Plecy_H1180_ST37",
            "09_Wieniec_H1180_ST37",
            "12_Front_H1180_ST37",
        ];
        let pat = detect_batch_code_pattern(&names);
        assert_eq!(pat.template, CodeTemplateId::NumPrefix);
        assert_eq!(pat.extract(names[0]), "06");
        assert_eq!(pat.extract(names[3]), "12");
    }

    #[test]
    fn detects_numeric_pair_prefix() {
        let names = [
            "03-01_Front_MDF18",
            "03-02_Bok_MDF18",
            "04-01_Wieniec_MDF18",
        ];
        let pat = detect_batch_code_pattern(&names);
        assert_eq!(pat.template, CodeTemplateId::NumNumPrefix);
        assert_eq!(pat.extract(names[0]), "03-01");
        assert_eq!(pat.extract(names[2]), "04-01");
    }
}
