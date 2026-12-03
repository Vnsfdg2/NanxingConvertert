# Przewodnik tworzenia GUI dla agentów AI (`nanxing-app`)

Ten dokument definiuje obowiązujące zasady projektowania i rozbudowy interfejsu użytkownika w `crates/nanxing-app`. Każdy agent AI modyfikujący lub dodający elementy GUI **musi** przestrzegać poniższych reguł, aby zachować 100% spójności wizualnej i interakcyjnej w całym programie.

---

## 1. Architektura modułów GUI

- **`src/theme.rs`** — jedyne źródło prawdy dla kolorów (`BG_*`, `TX_*`, `ACC*`, `OK*`, `WARN*`, `BAD*`, `DLG_*`, `MENU_*`), skali typografii (`FS_XS`..`FS_LG`), stałych wysokości kontrolek (`H_*`) oraz odstępów (`SP_*`).
- **`src/ui_kit.rs`** — wspólna biblioteka komponentów, wektorowych ikon, animacji, wąskiego menu kontekstowego PPM, okien dialogowych `.dlg`, szyny mikropodpowiedzi (`set_hint`) i powiadomień `Toast`.
- **`src/app.rs`** — główne okno, menu, górny pasek narzędzi, pasek stanu na samym dole, okno eksportu `.dlg`, historia `Undo/Redo`, obsługa `Drag & Drop`.
- **`src/viewport.rs`** — płótno 2D dla pojedynczej formatki (widok technologiczny maszyny oraz podgląd warstw DXF).
- **`src/nesting_ui.rs`** — lewy panel 5-pasowy, dolny pasek konfiguracji z uchwytem wysuwanej szuflady oraz płótno rozkroju płyt.
- **`src/settings.rs` / `src/mill_dialog.rs`** — okna modalne ustawień i edytora ścieżki frezowania.

---

## 2. Żelazne zasady stylu i ergonomii

1. **Zero znaków emoji / glifów Unicode jako ikon**:
   - **Zabronione**: `💾`, `▶`, `⏹`, `✕`, `✓`, `⚙`, `▲`, `▼`, `⟳`, `↺`, `👁`, `🔍`, itp. (wyglądają różnie zależnie od systemu i psują techniczny charakter CAD).
   - **Wymagane**: używaj `ui_kit::Icon` (`draw_icon`, `icon_widget`, `icon_btn` lub `.icon(Icon::...)` w `BtnSpec`). Jeśli potrzebujesz nowego symbolu, dodaj nowy wariant do `pub enum Icon` w `src/ui_kit.rs` i narysuj go wektorowo przez `egui::Painter` (grubość kreski `~1.2–1.5 px`).
2. **Ostre narożniki i brak zbędnych ramek**:
   - Wszystkie kontenery, pola i przyciski mają `CornerRadius::ZERO` i ramki `1.0 px`.
   - Wiersze list rysuj bez pełnych ramek wokół każdego elementu — stosuj wyłącznie dolny separator `1 px` (`LINE`) oraz lewy pasek zaznaczenia (`2–3 px`, `ACC_2`).
   - Przyciski poboczne i akcje w wierszach buduj w wariancie `BtnVariant::Ghost` (tło pojawia się dopiero przy najechaniu).
3. **Brak ekranów powitalnych i zbędnych list historii**:
   - Pusty obszar (gdy brak plików/formatek) **nie może** wyświetlać dużych kart powitalnych ani kafelków z przyciskami. Używaj `ui_kit::draw_subtle_empty_hint(...)` — krótkiego komunikatu w tle z informacją co zrobić oraz informacją o obsłudze **Drag & Drop** bezpośrednio w tym miejscu.
4. **Dolny pasek stanu (`#statusbar`) jako miejsce mikropodpowiedzi**:
   - Nie umieszczaj w dolnym pasku stanu stałych parametrów konfiguracyjnych (np. wymiarów Lamello).
   - Każdy element posiadający nieoczywistą interakcję (skrót klawiszowy, `Shift+klik`, `PPM`, kółko myszy, `R` do obrotu) zgłasza podczas najechania podpowiedź przez `ui_kit::set_hint(ui.ctx(), "...")`.
5. **Wąskie, zgrabne menu PPM**:
   - Wszystkie menu kontekstowe pod prawym przyciskiem myszy buduj wyłącznie przez `ui_kit::show_context_menu(...)` (`MENU_W = 192 px`, wysokość wiersza `23 px`, ikona po lewej, skrót monospace po prawej).
6. **Zawsze wyjaśniaj nieaktywne przyciski (`disabled`)**:
   - Korzystając z `BtnSpec`, przy `.enabled(false)` zawsze podaj `.disabled_reason("...")`, aby użytkownik po najechaniu wiedział, co musi najpierw zrobić.

---

## 3. Jak dodawać typowe elementy GUI (przykłady użycia `ui_kit`)

### Przycisk główny lub poboczny
```rust
use crate::ui_kit::{BtnSpec, BtnVariant, Icon, btn};

if btn(
    ui,
    BtnSpec::primary("my_export_btn", "Eksportuj")
        .icon(Icon::Export)
        .enabled(has_panels)
        .disabled_reason("Najpierw wczytaj pliki STEP lub DXF")
        .hint("Ctrl+S szybki zapis · otwiera podgląd eksportu"),
).clicked() {
    // akcja
}
```

### Pole liczbowe bez przycisków `±` (przeciąganie + kółko + dwuklik)
```rust
use crate::ui_kit::num_field_f64;

if num_field_f64(
    ui,
    "kerf_mm_field",
    &mut cfg.nest_kerf_mm,
    0.0..=80.0,
    0.5,
    1,
    "mm",
    Some(default_cfg.nest_kerf_mm),
    68.0,
    26.0,
    !is_running,
) {
    cfg_changed = true;
}
```

### Okno modalne w stylu `.dlg` (`nanxing-makieta.html`)
```rust
use crate::ui_kit::{BtnSpec, btn, show_modal_dlg};

let closed = show_modal_dlg(
    ctx,
    "my_custom_dlg",
    "Tytuł okna",
    580.0,
    |ui| {
        // Ciało okna (.db)
    },
    |ui| {
        // Stopka (.df) — układ right_to_left: najpierw główny przycisk po prawej, potem Anuluj
        if btn(ui, BtnSpec::primary("dlg_ok", "Zatwierdź")).clicked() { /* ... */ }
        if btn(ui, BtnSpec::new("dlg_cancel", "Anuluj")).clicked() { /* ... */ }
    },
);
```

### Wąskie menu kontekstowe PPM
```rust
use crate::ui_kit::{Icon, show_context_menu};

show_context_menu(ctx, "part_ppm", &mut self.ctx_menu_pos, |m| {
    if m.item(Some(Icon::RotateCw), "Obróć 90°", "R", true) { /* ... */ }
    m.separator();
    if m.danger_item(Some(Icon::Trash), "Usuń", "Del", true) { /* ... */ }
});
```

---

## 4. Nawigacja w każdym nowym płótnie 2D (Canvas / Viewport)

Każdy obszar roboczy rysujący geometrię 2D musi zachowywać ten sam standard sterowania:
- **Kółko myszy**: Zoom do kursora (punkt pod wskaźnikiem myszy pozostaje nieruchomy na ekranie).
- **ŚPM (wciśnięte kółko) lub `Spacja + LPM`**: Przesuwanie widoku (Pan).
- **Dwuklik ŚPM lub klawisz `F`**: Dopasowanie widoku do ekranu (`reset_camera` / `Fit`).
- **PPM (klik bez przeciągnięcia)**: Wąskie menu kontekstowe elementu pod kursorem lub płótna.

---

## 5. Lista kontrolna przed zakończeniem zmian

- [ ] Brak jakichkolwiek nowych znaków emoji w kodzie `.rs`.
- [ ] Wszystkie kolory i rozmiary pochodzą z `theme.rs`.
- [ ] Nieaktywne akcje mają ustawiony `disabled_reason`.
- [ ] Elementy z ukrytymi skrótami (`Shift`, `R`, `PPM`) wywołują `ui_kit::set_hint(...)`.
- [ ] `cargo check --workspace` kompiluje się bez ostrzeżeń.
