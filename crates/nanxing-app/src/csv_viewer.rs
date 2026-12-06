//! Okno podglądu, sortowania, grupowania i edycji pliku CSV zamówienia na bazie `egui_table`.

use crate::theme::*;
use crate::ui_kit::{self, BtnSpec, BtnVariant, Icon, draw_icon};
use egui::{
    Align, Align2, Color32, CornerRadius, FontId, Frame, Id, Key, Layout, Margin, Order, Pos2,
    Rangef, Rect, Sense, Stroke, StrokeKind, TextEdit, Ui, Vec2, pos2, vec2,
};
use egui_table::{CellInfo, Column, HeaderCellInfo, HeaderRow, Table, TableDelegate};
use nanxing_core::csv_edges::CsvTableDocument;
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CsvViewerAction {
    None,
    /// Użytkownik zapisał zmiany do bieżącego pliku CSV — należy odświeżyć obrzeża w projekcie.
    SavedCurrent(PathBuf),
    /// Użytkownik wyeksportował CSV pod nową ścieżkę.
    ExportedAs(PathBuf),
}

#[derive(Debug, Clone)]
enum DisplayRow {
    GroupHeader {
        group_value: String,
        row_count: usize,
        qty_sum: Option<f64>,
        collapsed: bool,
    },
    DataRow {
        source_idx: usize,
    },
}

pub struct CsvViewerModal {
    pub open: bool,
    file_path: Option<PathBuf>,
    doc: Option<CsvTableDocument>,
    original_snapshot: Option<CsvTableDocument>,
    dirty: bool,
    status_msg: Option<(String, bool)>,

    // Widok / filtrowanie / sortowanie / grupowanie
    search_query: String,
    hide_empty_cols: bool,
    sort_primary: Option<(usize, bool)>,   // (col_idx, ascending)
    sort_secondary: Option<(usize, bool)>, // (col_idx, ascending)
    group_by_col: Option<usize>,
    collapsed_groups: HashSet<String>,

    // Zaznaczenie i edycja inline
    selected_source_row: Option<usize>,
    editing_cell: Option<(usize, usize)>, // (source_row_idx, col_idx)
    editing_buffer: String,
    focus_edit_next: bool,
    table_version: u64,
}

impl Default for CsvViewerModal {
    fn default() -> Self {
        Self {
            open: false,
            file_path: None,
            doc: None,
            original_snapshot: None,
            dirty: false,
            status_msg: None,
            search_query: String::new(),
            hide_empty_cols: true,
            sort_primary: None,
            sort_secondary: None,
            group_by_col: None,
            collapsed_groups: HashSet::new(),
            selected_source_row: None,
            editing_cell: None,
            editing_buffer: String::new(),
            focus_edit_next: false,
            table_version: 0,
        }
    }
}

impl CsvViewerModal {
    pub fn open_file(&mut self, path: &Path) -> Result<(), String> {
        let doc = CsvTableDocument::load_from_file(path)?;
        self.file_path = Some(path.to_path_buf());
        self.original_snapshot = Some(doc.clone());
        self.doc = Some(doc);
        self.dirty = false;
        self.status_msg = None;
        self.search_query.clear();
        self.sort_primary = None;
        self.sort_secondary = None;
        self.group_by_col = None;
        self.collapsed_groups.clear();
        self.selected_source_row = None;
        self.editing_cell = None;
        self.editing_buffer.clear();
        self.focus_edit_next = false;
        self.table_version = self.table_version.wrapping_add(1);
        self.open = true;
        Ok(())
    }

    pub fn close(&mut self) {
        self.open = false;
        self.editing_cell = None;
    }

    fn visible_columns(&self, doc: &CsvTableDocument) -> Vec<usize> {
        let col_count = doc.headers.len();
        if !self.hide_empty_cols {
            return (0..col_count).collect();
        }
        let mut visible = Vec::with_capacity(col_count);
        for c in 0..col_count {
            let has_data = doc
                .rows
                .iter()
                .any(|r| r.get(c).is_some_and(|v| !v.trim().is_empty()));
            if has_data || self.group_by_col == Some(c)
                || self.sort_primary.is_some_and(|(sc, _)| sc == c)
                || self.sort_secondary.is_some_and(|(sc, _)| sc == c)
            {
                visible.push(c);
            }
        }
        if visible.is_empty() {
            (0..col_count).collect()
        } else {
            visible
        }
    }

    fn detect_column_by_names(headers: &[String], names: &[&str]) -> Option<usize> {
        for &target in names {
            if let Some((idx, _)) = headers
                .iter()
                .enumerate()
                .find(|(_, h)| h.trim().eq_ignore_ascii_case(target))
            {
                return Some(idx);
            }
        }
        for &target in names {
            let low_t = target.to_ascii_lowercase();
            if let Some((idx, _)) = headers
                .iter()
                .enumerate()
                .find(|(_, h)| h.trim().to_ascii_lowercase().contains(&low_t))
            {
                return Some(idx);
            }
        }
        None
    }

    fn build_display_rows(&self, doc: &CsvTableDocument) -> (Vec<DisplayRow>, usize) {
        let query = self.search_query.trim().to_ascii_lowercase();
        let mut filtered: Vec<usize> = (0..doc.rows.len())
            .filter(|&idx| {
                if query.is_empty() {
                    return true;
                }
                doc.rows[idx]
                    .iter()
                    .any(|cell| cell.to_ascii_lowercase().contains(&query))
            })
            .collect();

        let matched_count = filtered.len();

        // Sortowanie główne i pomocnicze
        let sort1 = self.sort_primary;
        let sort2 = self.sort_secondary;
        if sort1.is_some() || sort2.is_some() {
            filtered.sort_by(|&a, &b| {
                if let Some((c1, asc1)) = sort1 {
                    let ord = compare_cells(
                        doc.rows[a].get(c1).map(String::as_str).unwrap_or(""),
                        doc.rows[b].get(c1).map(String::as_str).unwrap_or(""),
                    );
                    let ord = if asc1 { ord } else { ord.reverse() };
                    if ord != Ordering::Equal {
                        return ord;
                    }
                }
                if let Some((c2, asc2)) = sort2 {
                    let ord = compare_cells(
                        doc.rows[a].get(c2).map(String::as_str).unwrap_or(""),
                        doc.rows[b].get(c2).map(String::as_str).unwrap_or(""),
                    );
                    let ord = if asc2 { ord } else { ord.reverse() };
                    if ord != Ordering::Equal {
                        return ord;
                    }
                }
                a.cmp(&b)
            });
        }

        // Grupowanie
        if let Some(g_col) = self.group_by_col {
            let qty_col = Self::detect_column_by_names(
                &doc.headers,
                &["ilosc", "ilość", "qty", "szt", "kolumna5"],
            );
            let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
            for idx in filtered {
                let raw = doc.rows[idx]
                    .get(g_col)
                    .map(|s| s.trim())
                    .unwrap_or("");
                let key = if raw.is_empty() {
                    "(brak wartości)".to_string()
                } else {
                    raw.to_string()
                };
                groups.entry(key).or_default().push(idx);
            }

            let mut out = Vec::with_capacity(matched_count + groups.len());
            for (group_value, indices) in groups {
                let collapsed = self.collapsed_groups.contains(&group_value);
                let qty_sum = qty_col.and_then(|qc| {
                    let mut sum = 0.0_f64;
                    let mut any = false;
                    for &r_idx in &indices {
                        if let Some(v) = doc.rows[r_idx]
                            .get(qc)
                            .and_then(|s| parse_num_cell(s))
                        {
                            sum += v;
                            any = true;
                        }
                    }
                    any.then_some(sum)
                });

                out.push(DisplayRow::GroupHeader {
                    group_value,
                    row_count: indices.len(),
                    qty_sum,
                    collapsed,
                });
                if !collapsed {
                    for source_idx in indices {
                        out.push(DisplayRow::DataRow { source_idx });
                    }
                }
            }
            (out, matched_count)
        } else {
            let out = filtered
                .into_iter()
                .map(|source_idx| DisplayRow::DataRow { source_idx })
                .collect();
            (out, matched_count)
        }
    }

    fn apply_current_order_permanently(&mut self) {
        let Some(doc) = self.doc.as_ref() else {
            return;
        };
        // Zbuduj pełną kolejność (ignorując tymczasowe zwinięcie grup i filtr wyszukiwania)
        let mut order: Vec<usize> = (0..doc.rows.len()).collect();
        let g_col = self.group_by_col;
        let sort1 = self.sort_primary;
        let sort2 = self.sort_secondary;

        order.sort_by(|&a, &b| {
            if let Some(gc) = g_col {
                let ord = compare_cells(
                    doc.rows[a].get(gc).map(String::as_str).unwrap_or(""),
                    doc.rows[b].get(gc).map(String::as_str).unwrap_or(""),
                );
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            if let Some((c1, asc1)) = sort1 {
                let ord = compare_cells(
                    doc.rows[a].get(c1).map(String::as_str).unwrap_or(""),
                    doc.rows[b].get(c1).map(String::as_str).unwrap_or(""),
                );
                let ord = if asc1 { ord } else { ord.reverse() };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            if let Some((c2, asc2)) = sort2 {
                let ord = compare_cells(
                    doc.rows[a].get(c2).map(String::as_str).unwrap_or(""),
                    doc.rows[b].get(c2).map(String::as_str).unwrap_or(""),
                );
                let ord = if asc2 { ord } else { ord.reverse() };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            a.cmp(&b)
        });

        let already_ordered = order.iter().enumerate().all(|(i, &orig)| i == orig);
        if already_ordered {
            self.status_msg = Some(("Wiersze są już w tej kolejności".to_string(), false));
            return;
        }

        if let Some(doc_mut) = self.doc.as_mut() {
            let new_rows: Vec<Vec<String>> = order
                .into_iter()
                .map(|idx| doc_mut.rows[idx].clone())
                .collect();
            doc_mut.rows = new_rows;
            self.dirty = true;
            self.selected_source_row = None;
            self.editing_cell = None;
            self.status_msg = Some((
                "Utrwalono kolejność wierszy w dokumencie (pamiętaj o zapisie CSV)".to_string(),
                false,
            ));
        }
    }

    fn commit_edit(&mut self) {
        if let Some((r_idx, c_idx)) = self.editing_cell.take() {
            if let Some(doc) = self.doc.as_mut() {
                if let Some(row) = doc.rows.get_mut(r_idx) {
                    if c_idx >= row.len() {
                        row.resize(c_idx + 1, String::new());
                    }
                    if row[c_idx] != self.editing_buffer {
                        row[c_idx] = self.editing_buffer.clone();
                        self.dirty = true;
                    }
                }
            }
        }
        self.focus_edit_next = false;
    }

    fn cancel_edit(&mut self) {
        self.editing_cell = None;
        self.focus_edit_next = false;
    }

    pub fn draw(&mut self, ctx: &egui::Context) -> CsvViewerAction {
        if !self.open {
            return CsvViewerAction::None;
        }
        if self.doc.is_none() {
            self.open = false;
            return CsvViewerAction::None;
        }

        let mut action = CsvViewerAction::None;

        // Obsługa klawisza Escape: najpierw anuluj edycję komórki, dopiero potem zamknij okno
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            if self.editing_cell.is_some() {
                self.cancel_edit();
            } else {
                self.close();
                return CsvViewerAction::None;
            }
        }

        // Ctrl+S zapisuje bezpośrednio CSV gdy okno jest otwarte
        let ctrl_s = ctx.input(|i| i.modifiers.command && i.key_pressed(Key::S));

        let screen = ctx.screen_rect();
        let mut backdrop_click_pos: Option<Pos2> = None;

        egui::Area::new(Id::new("csv_viewer_backdrop"))
            .order(Order::Middle)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (r, resp) = ui.allocate_exact_size(screen.size(), Sense::click());
                ui.painter()
                    .rect_filled(r, 0.0_f32, Color32::from_rgba_unmultiplied(0, 0, 0, 165));
                if resp.clicked() {
                    backdrop_click_pos = resp.interact_pointer_pos();
                }
            });

        let dlg_w = (screen.width() * 0.92).clamp(760.0, 1520.0);
        let dlg_h = (screen.height() * 0.86).clamp(480.0, 960.0);
        let mut close_clicked = false;
        let mut do_save_current = ctrl_s;
        let mut do_save_as = false;
        let mut do_revert = false;
        let mut do_add_row = false;
        let mut do_dup_row = false;
        let mut do_del_row = false;
        let mut do_move_up = false;
        let mut do_move_down = false;
        let mut do_apply_order = false;

        let file_label = self
            .file_path
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("plik.csv")
            .to_string();

        let (total_rows, total_cols, enc_label, delim_char, headers_snapshot) = {
            let d = self.doc.as_ref().unwrap();
            (
                d.rows.len(),
                d.headers.len(),
                d.encoding.label(),
                d.delimiter as char,
                d.headers.clone(),
            )
        };

        let mat_col = Self::detect_column_by_names(
            &headers_snapshot,
            &["faktyczny_material", "material", "materiał", "plyta", "płyta"],
        );
        let lpx_col = Self::detect_column_by_names(
            &headers_snapshot,
            &["lpx", "dlugosc", "długość", "kolumna2"],
        );
        let lpy_col = Self::detect_column_by_names(
            &headers_snapshot,
            &["lpy", "szerokosc", "szerokość", "kolumna3"],
        );
        let name_col = Self::detect_column_by_names(
            &headers_snapshot,
            &["nazwa_pliku", "nazwa pliku", "nazwa", "name", "kolumna6"],
        );

        let area_resp = egui::Area::new(Id::new("csv_viewer_window"))
            .order(Order::Foreground)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                Frame::NONE
                    .fill(DLG_BG)
                    .stroke(Stroke::new(1.0_f32, DLG_BORDER))
                    .corner_radius(CornerRadius::ZERO)
                    .show(ui, |ui| {
                        ui.set_width(dlg_w);
                        ui.set_height(dlg_h);
                        ui.spacing_mut().item_spacing = Vec2::ZERO;

                        // ── 1. Nagłówek .dh ──
                        let (hdr_r, _) =
                            ui.allocate_exact_size(vec2(dlg_w, H_DLG_HDR), Sense::hover());
                        ui.painter().rect_filled(hdr_r, 0.0_f32, DLG_HDR_BG);
                        ui.painter().line_segment(
                            [hdr_r.left_bottom(), hdr_r.right_bottom()],
                            Stroke::new(1.0_f32, LINE),
                        );

                        let ico_r = Rect::from_center_size(
                            pos2(hdr_r.left() + 18.0, hdr_r.center().y),
                            vec2(14.0, 14.0),
                        );
                        draw_icon(ui.painter(), Icon::Csv, ico_r, VIO_DOT);

                        let dirty_mark = if self.dirty { " *" } else { "" };
                        let title = format!("Podgląd i edycja CSV — {file_label}{dirty_mark}");
                        ui.painter().text(
                            pos2(hdr_r.left() + 32.0, hdr_r.center().y),
                            Align2::LEFT_CENTER,
                            title,
                            FontId::proportional(FS_LG),
                            TX,
                        );

                        let meta = format!(
                            "{total_rows} wierszy · {total_cols} kolumn · {enc_label} · sep '{delim_char}'"
                        );
                        ui.painter().text(
                            pos2(hdr_r.right() - 42.0, hdr_r.center().y),
                            Align2::RIGHT_CENTER,
                            meta,
                            FontId::monospace(FS_SM),
                            TX_2,
                        );

                        let close_r = Rect::from_min_size(
                            pos2(hdr_r.right() - 32.0, hdr_r.top() + 3.0),
                            vec2(28.0, 26.0),
                        );
                        let close_resp =
                            ui.interact(close_r, Id::new("csv_viewer_close_x"), Sense::click());
                        if close_resp.hovered() {
                            ui.painter().rect_filled(close_r, 0.0_f32, DLG_CLOSE_HOV);
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        draw_icon(
                            ui.painter(),
                            Icon::Close,
                            Rect::from_center_size(close_r.center(), vec2(11.0, 11.0)),
                            if close_resp.hovered() {
                                Color32::WHITE
                            } else {
                                TX_2
                            },
                        );
                        if close_resp.clicked() {
                            close_clicked = true;
                        }

                        // ── 2. Pasek narzędzi (2 kompaktowe wiersze) ──
                        let toolbar_h = 74.0_f32;
                        Frame::NONE
                            .fill(BG_2)
                            .inner_margin(Margin::symmetric(12, 8))
                            .show(ui, |ui| {
                                ui.set_width(dlg_w - 24.0);
                                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);

                                // Wiersz 1: Szukaj · Grupuj · Sortuj 1 · Sortuj 2
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new("Filtr:")
                                            .size(FS_SM)
                                            .color(TX_2),
                                    );
                                    let search_resp = ui.add(
                                        TextEdit::singleline(&mut self.search_query)
                                            .desired_width(170.0)
                                            .hint_text("Szukaj w całym CSV…")
                                            .font(FontId::proportional(FS_MD)),
                                    );
                                    if search_resp.hovered() {
                                        ui_kit::set_hint(
                                            ctx,
                                            "Filtruje wiersze zawierające wpisany tekst w dowolnej kolumnie",
                                        );
                                    }
                                    if !self.search_query.is_empty()
                                        && ui_kit::btn(
                                            ui,
                                            BtnSpec::ghost("csv_clr_q", "")
                                                .icon(Icon::Close)
                                                .height(H_ROW),
                                        )
                                        .clicked()
                                    {
                                        self.search_query.clear();
                                    }

                                    ui.add_space(6.0);
                                    ui.label(
                                        egui::RichText::new("Grupuj:")
                                            .size(FS_SM)
                                            .color(TX_2),
                                    );
                                    let grp_label = self
                                        .group_by_col
                                        .and_then(|c| headers_snapshot.get(c))
                                        .map(String::as_str)
                                        .unwrap_or("Brak");
                                    egui::ComboBox::from_id_salt("csv_group_combo")
                                        .width(145.0)
                                        .selected_text(truncate_label(grp_label, 18))
                                        .show_ui(ui, |ui| {
                                            if ui
                                                .selectable_value(&mut self.group_by_col, None, "Brak")
                                                .clicked()
                                            {
                                                self.collapsed_groups.clear();
                                            }
                                            for (idx, h) in headers_snapshot.iter().enumerate() {
                                                let lbl = format!("{}. {}", idx + 1, h);
                                                if ui
                                                    .selectable_value(
                                                        &mut self.group_by_col,
                                                        Some(idx),
                                                        lbl,
                                                    )
                                                    .clicked()
                                                {
                                                    self.collapsed_groups.clear();
                                                }
                                            }
                                        });

                                    ui.add_space(6.0);
                                    ui.label(
                                        egui::RichText::new("Sortuj 1:")
                                            .size(FS_SM)
                                            .color(TX_2),
                                    );
                                    let mut s1_col = self.sort_primary.map(|(c, _)| c);
                                    let s1_asc = self.sort_primary.map(|(_, a)| a).unwrap_or(true);
                                    let s1_label = s1_col
                                        .and_then(|c| headers_snapshot.get(c))
                                        .map(String::as_str)
                                        .unwrap_or("Brak");
                                    egui::ComboBox::from_id_salt("csv_sort1_combo")
                                        .width(135.0)
                                        .selected_text(truncate_label(s1_label, 16))
                                        .show_ui(ui, |ui| {
                                            if ui.selectable_value(&mut s1_col, None, "Brak").clicked() {
                                                self.sort_primary = None;
                                            }
                                            for (idx, h) in headers_snapshot.iter().enumerate() {
                                                let lbl = format!("{}. {}", idx + 1, h);
                                                if ui
                                                    .selectable_value(&mut s1_col, Some(idx), lbl)
                                                    .clicked()
                                                {
                                                    self.sort_primary = Some((idx, s1_asc));
                                                }
                                            }
                                        });
                                    if let Some((c1, asc1)) = self.sort_primary {
                                        if ui_kit::btn(
                                            ui,
                                            BtnSpec::new(
                                                "csv_s1_dir",
                                                if asc1 { "A-Z" } else { "Z-A" },
                                            )
                                            .icon(if asc1 {
                                                Icon::ChevronUp
                                            } else {
                                                Icon::ChevronDown
                                            })
                                            .height(H_ROW),
                                        )
                                        .clicked()
                                        {
                                            self.sort_primary = Some((c1, !asc1));
                                        }
                                    }

                                    ui.add_space(4.0);
                                    ui.label(
                                        egui::RichText::new("Następnie:")
                                            .size(FS_SM)
                                            .color(TX_2),
                                    );
                                    let mut s2_col = self.sort_secondary.map(|(c, _)| c);
                                    let s2_asc =
                                        self.sort_secondary.map(|(_, a)| a).unwrap_or(true);
                                    let s2_label = s2_col
                                        .and_then(|c| headers_snapshot.get(c))
                                        .map(String::as_str)
                                        .unwrap_or("Brak");
                                    egui::ComboBox::from_id_salt("csv_sort2_combo")
                                        .width(130.0)
                                        .selected_text(truncate_label(s2_label, 15))
                                        .show_ui(ui, |ui| {
                                            if ui.selectable_value(&mut s2_col, None, "Brak").clicked() {
                                                self.sort_secondary = None;
                                            }
                                            for (idx, h) in headers_snapshot.iter().enumerate() {
                                                let lbl = format!("{}. {}", idx + 1, h);
                                                if ui
                                                    .selectable_value(&mut s2_col, Some(idx), lbl)
                                                    .clicked()
                                                {
                                                    self.sort_secondary = Some((idx, s2_asc));
                                                }
                                            }
                                        });
                                    if let Some((c2, asc2)) = self.sort_secondary {
                                        if ui_kit::btn(
                                            ui,
                                            BtnSpec::new(
                                                "csv_s2_dir",
                                                if asc2 { "A-Z" } else { "Z-A" },
                                            )
                                            .icon(if asc2 {
                                                Icon::ChevronUp
                                            } else {
                                                Icon::ChevronDown
                                            })
                                            .height(H_ROW),
                                        )
                                        .clicked()
                                        {
                                            self.sort_secondary = Some((c2, !asc2));
                                        }
                                    }
                                });

                                // Wiersz 2: Szybkie sortowanie + Utrwal kolejność + Operacje na wierszach + Ukryj puste
                                ui.horizontal(|ui| {
                                    if let Some(mc) = mat_col {
                                        if ui_kit::btn(
                                            ui,
                                            BtnSpec::new("csv_preset_mat", "Po materiale")
                                                .height(H_ROW)
                                                .active(
                                                    self.group_by_col == Some(mc)
                                                        || self.sort_primary == Some((mc, true)),
                                                )
                                                .hint("Grupuj po materiale i sortuj po wymiarze/nazwie"),
                                        )
                                        .clicked()
                                        {
                                            self.group_by_col = Some(mc);
                                            self.sort_primary = lpx_col.or(name_col).map(|c| (c, false));
                                            self.sort_secondary = lpy_col.map(|c| (c, false));
                                            self.collapsed_groups.clear();
                                        }
                                    }
                                    if let Some(lc) = lpx_col {
                                        if ui_kit::btn(
                                            ui,
                                            BtnSpec::new("csv_preset_dim", "Po wymiarach")
                                                .height(H_ROW)
                                                .active(
                                                    self.group_by_col.is_none()
                                                        && self.sort_primary == Some((lc, false)),
                                                )
                                                .hint("Sortuj malejąco po LPX, a następnie po LPY"),
                                        )
                                        .clicked()
                                        {
                                            self.group_by_col = None;
                                            self.sort_primary = Some((lc, false));
                                            self.sort_secondary = lpy_col.map(|c| (c, false));
                                        }
                                    }
                                    if let Some(nc) = name_col {
                                        if ui_kit::btn(
                                            ui,
                                            BtnSpec::new("csv_preset_name", "Po nazwie")
                                                .height(H_ROW)
                                                .active(
                                                    self.group_by_col.is_none()
                                                        && self.sort_primary == Some((nc, true)),
                                                )
                                                .hint("Sortuj alfabetycznie po nazwie pliku / elementu"),
                                        )
                                        .clicked()
                                        {
                                            self.group_by_col = None;
                                            self.sort_primary = Some((nc, true));
                                            self.sort_secondary = None;
                                        }
                                    }

                                    let has_view_order = self.group_by_col.is_some()
                                        || self.sort_primary.is_some()
                                        || self.sort_secondary.is_some();
                                    if has_view_order {
                                        if ui_kit::btn(
                                            ui,
                                            BtnSpec::ghost("csv_reset_sort", "Reset widoku")
                                                .icon(Icon::Reset)
                                                .height(H_ROW),
                                        )
                                        .clicked()
                                        {
                                            self.group_by_col = None;
                                            self.sort_primary = None;
                                            self.sort_secondary = None;
                                            self.collapsed_groups.clear();
                                        }

                                        if ui_kit::btn(
                                            ui,
                                            BtnSpec::primary("csv_apply_order", "Utrwal kolejność")
                                                .icon(Icon::Check)
                                                .height(H_ROW)
                                                .hint("Zastosuj aktualne sortowanie/grupowanie fizycznie do wierszy CSV przed zapisem"),
                                        )
                                        .clicked()
                                        {
                                            do_apply_order = true;
                                        }
                                    }

                                    ui.add_space(8.0);
                                    if ui_kit::btn(
                                        ui,
                                        BtnSpec::new("csv_add_row", "Dodaj wiersz")
                                            .icon(Icon::Plus)
                                            .height(H_ROW),
                                    )
                                    .clicked()
                                    {
                                        do_add_row = true;
                                    }

                                    let has_sel = self.selected_source_row.is_some();
                                    if ui_kit::btn(
                                        ui,
                                        BtnSpec::new("csv_dup_row", "Duplikuj")
                                            .icon(Icon::Duplicate)
                                            .height(H_ROW)
                                            .enabled(has_sel)
                                            .disabled_reason("Najpierw kliknij wiersz w tabeli"),
                                    )
                                    .clicked()
                                    {
                                        do_dup_row = true;
                                    }

                                    if ui_kit::btn(
                                        ui,
                                        BtnSpec::new("csv_del_row", "Usuń")
                                            .icon(Icon::Trash)
                                            .variant(BtnVariant::Danger)
                                            .height(H_ROW)
                                            .enabled(has_sel)
                                            .disabled_reason("Najpierw kliknij wiersz w tabeli"),
                                    )
                                    .clicked()
                                    {
                                        do_del_row = true;
                                    }

                                    let can_reorder_manual =
                                        has_sel && !has_view_order && self.search_query.trim().is_empty();
                                    if ui_kit::btn(
                                        ui,
                                        BtnSpec::new("csv_move_up", "")
                                            .icon(Icon::ChevronUp)
                                            .height(H_ROW)
                                            .enabled(can_reorder_manual)
                                            .disabled_reason(
                                                "Zaznacz wiersz (przy wyłączonym sortowaniu i filtrze)",
                                            )
                                            .hint("Przesuń zaznaczony wiersz o jedną pozycję w górę"),
                                    )
                                    .clicked()
                                    {
                                        do_move_up = true;
                                    }
                                    if ui_kit::btn(
                                        ui,
                                        BtnSpec::new("csv_move_dn", "")
                                            .icon(Icon::ChevronDown)
                                            .height(H_ROW)
                                            .enabled(can_reorder_manual)
                                            .disabled_reason(
                                                "Zaznacz wiersz (przy wyłączonym sortowaniu i filtrze)",
                                            )
                                            .hint("Przesuń zaznaczony wiersz o jedną pozycję w dół"),
                                    )
                                    .clicked()
                                    {
                                        do_move_down = true;
                                    }

                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if ui
                                            .checkbox(&mut self.hide_empty_cols, "Ukryj puste kolumny")
                                            .changed()
                                        {
                                            self.table_version = self.table_version.wrapping_add(1);
                                        }
                                    });
                                });
                            });

                        // Linia pod paskiem narzędzi
                        let (sep_r, _) = ui.allocate_exact_size(vec2(dlg_w, 1.0), Sense::hover());
                        ui.painter().rect_filled(sep_r, 0.0_f32, LINE);

                        // ── 3. Tabela egui_table ──
                        let footer_h = 46.0_f32;
                        let table_h = (dlg_h - H_DLG_HDR - toolbar_h - footer_h - 2.0).max(160.0);

                        let (display_rows, matched_count, visible_cols) = {
                            let d = self.doc.as_ref().unwrap();
                            let (dr, mc) = self.build_display_rows(d);
                            let vc = self.visible_columns(d);
                            (dr, mc, vc)
                        };

                        let mut clicked_header_col: Option<(usize, bool)> = None;
                        let mut toggled_group: Option<String> = None;
                        let mut start_edit_cell: Option<(usize, usize)> = None;
                        let mut select_row: Option<usize> = None;
                        let mut commit_now = false;
                        let mut cancel_now = false;

                        Frame::NONE.fill(BG_1).show(ui, |ui| {
                            ui.set_width(dlg_w);
                            ui.set_height(table_h);

                            let mut columns = Vec::with_capacity(visible_cols.len() + 1);
                            // Kolumna 0 (sticky): numer wiersza
                            columns.push(
                                Column::new(46.0)
                                    .range(Rangef::new(40.0, 72.0))
                                    .resizable(false)
                                    .id(Id::new("csv_col_rownum")),
                            );
                            for &col_idx in &visible_cols {
                                let hdr_len = headers_snapshot
                                    .get(col_idx)
                                    .map(|s| s.chars().count())
                                    .unwrap_or(6);
                                let sample_len = self
                                    .doc
                                    .as_ref()
                                    .unwrap()
                                    .rows
                                    .iter()
                                    .take(40)
                                    .filter_map(|r| r.get(col_idx))
                                    .map(|s| s.chars().count())
                                    .max()
                                    .unwrap_or(4);
                                let est_w = ((hdr_len.max(sample_len) as f32) * 7.2 + 28.0)
                                    .clamp(68.0, 260.0);
                                columns.push(
                                    Column::new(est_w)
                                        .range(Rangef::new(48.0, 480.0))
                                        .resizable(true)
                                        .id(Id::new(("csv_col", col_idx))),
                                );
                            }

                            let mut delegate = CsvTableDelegate {
                                doc: self.doc.as_ref().unwrap(),
                                visible_cols: &visible_cols,
                                display_rows: &display_rows,
                                sort_primary: self.sort_primary,
                                sort_secondary: self.sort_secondary,
                                group_by_col: self.group_by_col,
                                selected_source_row: self.selected_source_row,
                                editing_cell: self.editing_cell,
                                editing_buffer: &mut self.editing_buffer,
                                focus_edit_next: &mut self.focus_edit_next,
                                clicked_header_col: &mut clicked_header_col,
                                toggled_group: &mut toggled_group,
                                start_edit_cell: &mut start_edit_cell,
                                select_row: &mut select_row,
                                commit_now: &mut commit_now,
                                cancel_now: &mut cancel_now,
                            };

                            Table::new()
                                .id_salt(("csv_egui_table", self.table_version))
                                .num_rows(display_rows.len() as u64)
                                .columns(columns)
                                .num_sticky_cols(1)
                                .headers([HeaderRow::new(28.0)])
                                .show(ui, &mut delegate);
                        });

                        // Obsługa interakcji z tabeli
                        if cancel_now {
                            self.cancel_edit();
                        } else if commit_now {
                            self.commit_edit();
                        }
                        if let Some(grp) = toggled_group {
                            if !self.collapsed_groups.remove(&grp) {
                                self.collapsed_groups.insert(grp);
                            }
                        }
                        if let Some((col_idx, shift_held)) = clicked_header_col {
                            self.commit_edit();
                            if shift_held {
                                self.sort_secondary = match self.sort_secondary {
                                    Some((c, asc)) if c == col_idx => Some((c, !asc)),
                                    _ => Some((col_idx, true)),
                                };
                            } else {
                                self.sort_primary = match self.sort_primary {
                                    Some((c, asc)) if c == col_idx => {
                                        if asc {
                                            Some((c, false))
                                        } else {
                                            None
                                        }
                                    }
                                    _ => Some((col_idx, true)),
                                };
                            }
                        }
                        if let Some(sr) = select_row {
                            if self.editing_cell.is_some_and(|(er, _)| er != sr) {
                                self.commit_edit();
                            }
                            self.selected_source_row = Some(sr);
                        }
                        if let Some((r_idx, c_idx)) = start_edit_cell {
                            if self.editing_cell != Some((r_idx, c_idx)) {
                                self.commit_edit();
                                let cur_val = self
                                    .doc
                                    .as_ref()
                                    .and_then(|d| d.rows.get(r_idx))
                                    .and_then(|r| r.get(c_idx))
                                    .cloned()
                                    .unwrap_or_default();
                                self.selected_source_row = Some(r_idx);
                                self.editing_cell = Some((r_idx, c_idx));
                                self.editing_buffer = cur_val;
                                self.focus_edit_next = true;
                            }
                        }

                        // ── 4. Stopka .df ──
                        Frame::NONE
                            .fill(DLG_FOOT_BG)
                            .inner_margin(Margin::symmetric(14, 9))
                            .show(ui, |ui| {
                                ui.set_width(dlg_w - 28.0);
                                ui.painter().line_segment(
                                    [
                                        pos2(ui.max_rect().left() - 14.0, ui.max_rect().top() - 9.0),
                                        pos2(
                                            ui.max_rect().right() + 14.0,
                                            ui.max_rect().top() - 9.0,
                                        ),
                                    ],
                                    Stroke::new(1.0_f32, LINE),
                                );

                                ui.horizontal(|ui| {
                                    // Lewa strona: status / podpowiedź
                                    let (info_text, info_col) = if let Some((ref msg, is_err)) =
                                        self.status_msg
                                    {
                                        (msg.clone(), if is_err { BAD } else { OK })
                                    } else {
                                        (
                                            format!(
                                                "Widoczne: {matched_count}/{total_rows} wierszy · Klik nagłówka: sortuj (Shift+klik: 2. pole) · Dwuklik komórki: edytuj"
                                            ),
                                            TX_2,
                                        )
                                    };
                                    ui.label(
                                        egui::RichText::new(info_text)
                                            .size(FS_SM)
                                            .color(info_col),
                                    );

                                    // Prawa strona: przyciski akcji
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        ui.spacing_mut().item_spacing.x = 8.0;

                                        if ui_kit::btn(
                                            ui,
                                            BtnSpec::new("csv_btn_save", "Zapisz CSV")
                                                .icon(Icon::Check)
                                                .variant(if self.dirty {
                                                    BtnVariant::Violet
                                                } else {
                                                    BtnVariant::Primary
                                                })
                                                .height(H_DLG_BTN)
                                                .hint("Nadpisuje wczytany plik CSV i odświeża obrzeża w projekcie (Ctrl+S)"),
                                        )
                                        .clicked()
                                        {
                                            do_save_current = true;
                                        }

                                        if ui_kit::btn(
                                            ui,
                                            BtnSpec::new("csv_btn_save_as", "Zapisz jako…")
                                                .icon(Icon::Export)
                                                .height(H_DLG_BTN)
                                                .hint("Zapisz posortowany / zedytowany CSV pod nową nazwą"),
                                        )
                                        .clicked()
                                        {
                                            do_save_as = true;
                                        }

                                        if self.dirty
                                            && ui_kit::btn(
                                                ui,
                                                BtnSpec::ghost("csv_btn_revert", "Cofnij zmiany")
                                                    .icon(Icon::Undo)
                                                    .height(H_DLG_BTN),
                                            )
                                            .clicked()
                                        {
                                            do_revert = true;
                                        }

                                        if ui_kit::btn(
                                            ui,
                                            BtnSpec::new("csv_btn_close", "Zamknij")
                                                .height(H_DLG_BTN),
                                        )
                                        .clicked()
                                        {
                                            close_clicked = true;
                                        }
                                    });
                                });
                            });
                    });
            });

        // Wykonanie odroczonych akcji modyfikujących dokument
        if do_apply_order {
            self.commit_edit();
            self.apply_current_order_permanently();
        }
        if do_add_row {
            self.commit_edit();
            if let Some(doc) = self.doc.as_mut() {
                let col_n = doc.headers.len();
                let new_idx = doc.rows.len();
                doc.rows.push(vec![String::new(); col_n]);
                self.selected_source_row = Some(new_idx);
                self.dirty = true;
                self.status_msg = Some((format!("Dodano nowy wiersz #{}", new_idx + 1), false));
            }
        }
        if do_dup_row {
            self.commit_edit();
            if let (Some(sel), Some(doc)) = (self.selected_source_row, self.doc.as_mut()) {
                if let Some(row_clone) = doc.rows.get(sel).cloned() {
                    let insert_at = sel + 1;
                    doc.rows.insert(insert_at, row_clone);
                    self.selected_source_row = Some(insert_at);
                    self.dirty = true;
                    self.status_msg = Some((format!("Zduplikowano wiersz #{}", sel + 1), false));
                }
            }
        }
        if do_del_row {
            self.cancel_edit();
            if let (Some(sel), Some(doc)) = (self.selected_source_row, self.doc.as_mut()) {
                if sel < doc.rows.len() {
                    doc.rows.remove(sel);
                    self.selected_source_row = if doc.rows.is_empty() {
                        None
                    } else {
                        Some(sel.min(doc.rows.len() - 1))
                    };
                    self.dirty = true;
                    self.status_msg = Some((format!("Usunięto wiersz #{}", sel + 1), false));
                }
            }
        }
        if do_move_up {
            self.commit_edit();
            if let (Some(sel), Some(doc)) = (self.selected_source_row, self.doc.as_mut()) {
                if sel > 0 && sel < doc.rows.len() {
                    doc.rows.swap(sel - 1, sel);
                    self.selected_source_row = Some(sel - 1);
                    self.dirty = true;
                }
            }
        }
        if do_move_down {
            self.commit_edit();
            if let (Some(sel), Some(doc)) = (self.selected_source_row, self.doc.as_mut()) {
                if sel + 1 < doc.rows.len() {
                    doc.rows.swap(sel, sel + 1);
                    self.selected_source_row = Some(sel + 1);
                    self.dirty = true;
                }
            }
        }
        if do_revert {
            self.cancel_edit();
            if let Some(orig) = self.original_snapshot.clone() {
                self.doc = Some(orig);
                self.dirty = false;
                self.selected_source_row = None;
                self.status_msg = Some(("Przywrócono stan pliku z dysku".to_string(), false));
            }
        }
        if do_save_current {
            self.commit_edit();
            if let (Some(path), Some(doc)) = (self.file_path.clone(), self.doc.as_ref()) {
                match doc.save_to_file(&path) {
                    Ok(()) => {
                        self.original_snapshot = Some(doc.clone());
                        self.dirty = false;
                        self.status_msg =
                            Some((format!("Zapisano zmiany do {}", file_label), false));
                        action = CsvViewerAction::SavedCurrent(path);
                    }
                    Err(e) => {
                        self.status_msg = Some((e, true));
                    }
                }
            }
        }
        if do_save_as {
            self.commit_edit();
            let mut dlg = rfd::FileDialog::new()
                .set_title("Zapisz plik CSV jako…")
                .add_filter("CSV (*.csv)", &["csv", "CSV"])
                .set_file_name(&file_label);
            if let Some(parent) = self.file_path.as_ref().and_then(|p| p.parent()) {
                if parent.is_dir() {
                    dlg = dlg.set_directory(parent);
                }
            }
            if let Some(target_path) = dlg.save_file() {
                if let Some(doc) = self.doc.as_ref() {
                    match doc.save_to_file(&target_path) {
                        Ok(()) => {
                            let fname = target_path
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("plik.csv");
                            self.status_msg =
                                Some((format!("Wyeksportowano CSV do {fname}"), false));
                            action = CsvViewerAction::ExportedAs(target_path);
                        }
                        Err(e) => {
                            self.status_msg = Some((e, true));
                        }
                    }
                }
            }
        }

        if let Some(click_pt) = backdrop_click_pos {
            if !area_resp.response.rect.contains(click_pt) {
                close_clicked = true;
            }
        }
        if close_clicked {
            self.commit_edit();
            self.close();
        }

        action
    }
}

struct CsvTableDelegate<'a> {
    doc: &'a CsvTableDocument,
    visible_cols: &'a [usize],
    display_rows: &'a [DisplayRow],
    sort_primary: Option<(usize, bool)>,
    sort_secondary: Option<(usize, bool)>,
    group_by_col: Option<usize>,
    selected_source_row: Option<usize>,
    editing_cell: Option<(usize, usize)>,
    editing_buffer: &'a mut String,
    focus_edit_next: &'a mut bool,

    // Sygnały zwrotne
    clicked_header_col: &'a mut Option<(usize, bool)>,
    toggled_group: &'a mut Option<String>,
    start_edit_cell: &'a mut Option<(usize, usize)>,
    select_row: &'a mut Option<usize>,
    commit_now: &'a mut bool,
    cancel_now: &'a mut bool,
}

impl<'a> TableDelegate for CsvTableDelegate<'a> {
    fn default_row_height(&self) -> f32 {
        H_ROW + 2.0
    }

    fn header_cell_ui(&mut self, ui: &mut Ui, cell: &HeaderCellInfo) {
        let rect = ui.max_rect();
        let p = ui.painter();

        let table_col = cell.col_range.start;
        if table_col == 0 {
            p.rect_filled(rect, 0.0_f32, DLG_HDR_BG);
            p.line_segment(
                [rect.left_bottom(), rect.right_bottom()],
                Stroke::new(1.0_f32, LINE_2),
            );
            p.line_segment(
                [rect.right_top(), rect.right_bottom()],
                Stroke::new(1.0_f32, LINE_2),
            );
            p.text(
                rect.center(),
                Align2::CENTER_CENTER,
                "#",
                FontId::monospace(FS_SM),
                TX_3,
            );
            return;
        }

        let Some(&col_idx) = self.visible_cols.get(table_col - 1) else {
            return;
        };
        let header_text = self
            .doc
            .headers
            .get(col_idx)
            .map(String::as_str)
            .unwrap_or("");

        let is_s1 = self.sort_primary.is_some_and(|(c, _)| c == col_idx);
        let is_s2 = self.sort_secondary.is_some_and(|(c, _)| c == col_idx);
        let is_grp = self.group_by_col == Some(col_idx);

        let resp = ui.interact(
            rect,
            cell.table_id.with(("hdr", col_idx)),
            Sense::click(),
        );

        let bg = if resp.hovered() {
            BG_SEC_HOV
        } else if is_s1 {
            BG_SEL
        } else {
            DLG_HDR_BG
        };
        p.rect_filled(rect, 0.0_f32, bg);
        p.line_segment(
            [rect.left_bottom(), rect.right_bottom()],
            Stroke::new(1.0_f32, if is_s1 { ACC } else { LINE_2 }),
        );
        p.line_segment(
            [rect.right_top(), rect.right_bottom()],
            Stroke::new(1.0_f32, LINE),
        );

        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            ui_kit::set_hint(
                ui.ctx(),
                format!(
                    "Kolumna {} ({header_text}) · Klik: sortuj · Shift+klik: 2. pole sortowania",
                    col_idx + 1
                ),
            );
        }

        if resp.clicked() {
            let shift = ui.input(|i| i.modifiers.shift);
            *self.clicked_header_col = Some((col_idx, shift));
        }

        let right_pad = if is_s1 || is_s2 { 22.0 } else { 6.0 };
        let text_clip = Rect::from_min_max(
            pos2(rect.left() + 6.0, rect.top()),
            pos2((rect.right() - right_pad).max(rect.left() + 8.0), rect.bottom()),
        );
        let title_col = if is_s1 || is_grp {
            PRI_TX
        } else if is_s2 {
            ACC_2
        } else {
            TX
        };
        let label = if is_grp {
            format!("[G] {header_text}")
        } else {
            header_text.to_string()
        };
        p.with_clip_rect(text_clip).text(
            pos2(text_clip.left(), rect.center().y),
            Align2::LEFT_CENTER,
            label,
            FontId::proportional(FS_SM),
            title_col,
        );

        if let Some((_, asc)) = self.sort_primary.filter(|(c, _)| *c == col_idx) {
            let ir = Rect::from_center_size(
                pos2(rect.right() - 11.0, rect.center().y),
                vec2(10.0, 10.0),
            );
            draw_icon(
                p,
                if asc {
                    Icon::ChevronUp
                } else {
                    Icon::ChevronDown
                },
                ir,
                ACC_2,
            );
        } else if let Some((_, asc)) = self.sort_secondary.filter(|(c, _)| *c == col_idx) {
            let ir = Rect::from_center_size(
                pos2(rect.right() - 11.0, rect.center().y),
                vec2(9.0, 9.0),
            );
            draw_icon(
                p,
                if asc {
                    Icon::ChevronUp
                } else {
                    Icon::ChevronDown
                },
                ir,
                TX_2,
            );
        }
    }

    fn cell_ui(&mut self, ui: &mut Ui, cell: &CellInfo) {
        let rect = ui.max_rect();
        let p = ui.painter();
        let row_idx = cell.row_nr as usize;
        let Some(display_row) = self.display_rows.get(row_idx) else {
            return;
        };

        match display_row {
            DisplayRow::GroupHeader {
                group_value,
                row_count,
                qty_sum,
                collapsed,
            } => {
                p.rect_filled(rect, 0.0_f32, BG_3);
                p.line_segment(
                    [rect.left_bottom(), rect.right_bottom()],
                    Stroke::new(1.0_f32, LINE_2),
                );
                let resp = ui.interact(
                    rect,
                    cell.table_id.with(("grp", row_idx, cell.col_nr)),
                    Sense::click(),
                );
                if resp.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                if resp.clicked() {
                    *self.toggled_group = Some(group_value.clone());
                }

                if cell.col_nr == 0 {
                    p.rect_filled(
                        Rect::from_min_size(rect.min, vec2(3.0, rect.height())),
                        0.0_f32,
                        ACC,
                    );
                    let ir = Rect::from_center_size(rect.center(), vec2(11.0, 11.0));
                    draw_icon(
                        p,
                        if *collapsed {
                            Icon::ChevronRight
                        } else {
                            Icon::ChevronDown
                        },
                        ir,
                        ACC_2,
                    );
                } else if cell.col_nr == 1 {
                    let summary = if let Some(qs) = qty_sum {
                        format!(
                            "{group_value}  ({row_count} poz., {:.0} szt.)",
                            qs
                        )
                    } else {
                        format!("{group_value}  ({row_count} poz.)")
                    };
                    p.text(
                        pos2(rect.left() + 6.0, rect.center().y),
                        Align2::LEFT_CENTER,
                        summary,
                        FontId::proportional(FS_MD),
                        PRI_TX,
                    );
                }
            }
            DisplayRow::DataRow { source_idx } => {
                let is_selected = self.selected_source_row == Some(*source_idx);
                let base_bg = if is_selected {
                    BG_SEL
                } else if row_idx % 2 == 0 {
                    BG_1
                } else {
                    BG_2
                };

                p.rect_filled(rect, 0.0_f32, base_bg);
                p.line_segment(
                    [rect.left_bottom(), rect.right_bottom()],
                    Stroke::new(1.0_f32, LINE),
                );
                p.line_segment(
                    [rect.right_top(), rect.right_bottom()],
                    Stroke::new(1.0_f32, if cell.col_nr == 0 { LINE_2 } else { LINE }),
                );

                if cell.col_nr == 0 {
                    if is_selected {
                        p.rect_filled(
                            Rect::from_min_size(rect.min, vec2(2.0, rect.height())),
                            0.0_f32,
                            ACC_2,
                        );
                    }
                    let resp = ui.interact(
                        rect,
                        cell.table_id.with(("rnum", *source_idx)),
                        Sense::click(),
                    );
                    if resp.clicked() {
                        *self.select_row = Some(*source_idx);
                    }
                    p.text(
                        pos2(rect.right() - 8.0, rect.center().y),
                        Align2::RIGHT_CENTER,
                        format!("{}", source_idx + 1),
                        FontId::monospace(FS_SM),
                        if is_selected { PRI_TX } else { TX_3 },
                    );
                    return;
                }

                let Some(&col_idx) = self.visible_cols.get(cell.col_nr - 1) else {
                    return;
                };

                let is_editing = self.editing_cell == Some((*source_idx, col_idx));
                if is_editing {
                    p.rect_stroke(
                        rect.shrink(0.5),
                        0.0_f32,
                        Stroke::new(1.0_f32, ACC_2),
                        StrokeKind::Inside,
                    );
                    let edit_id = cell.table_id.with(("edit", *source_idx, col_idx));
                    let inner = rect.shrink2(vec2(3.0, 1.0));
                    let mut child_ui = ui.new_child(egui::UiBuilder::new().max_rect(inner));
                    let te_resp = child_ui.add(
                        TextEdit::singleline(self.editing_buffer)
                            .id(edit_id)
                            .frame(false)
                            .desired_width(inner.width())
                            .font(FontId::monospace(FS_SM)),
                    );
                    if *self.focus_edit_next {
                        te_resp.request_focus();
                        *self.focus_edit_next = false;
                    }
                    if te_resp.lost_focus() {
                        if ui.input(|i| i.key_pressed(Key::Escape)) {
                            *self.cancel_now = true;
                        } else {
                            *self.commit_now = true;
                        }
                    } else if ui.input(|i| i.key_pressed(Key::Enter)) {
                        *self.commit_now = true;
                    }
                    return;
                }

                let val = self
                    .doc
                    .rows
                    .get(*source_idx)
                    .and_then(|r| r.get(col_idx))
                    .map(String::as_str)
                    .unwrap_or("");

                let resp = ui.interact(
                    rect,
                    cell.table_id.with(("cell", *source_idx, col_idx)),
                    Sense::click(),
                );
                if resp.hovered() && !is_selected {
                    p.rect_filled(rect, 0.0_f32, ui_kit::with_alpha(BG_SEC_HOV, 0.55));
                }
                if resp.double_clicked() {
                    *self.start_edit_cell = Some((*source_idx, col_idx));
                } else if resp.clicked() {
                    *self.select_row = Some(*source_idx);
                }

                let is_num = parse_num_cell(val).is_some();
                let text_clip = rect.shrink2(vec2(6.0, 0.0));
                if is_num {
                    p.with_clip_rect(text_clip).text(
                        pos2(text_clip.right(), rect.center().y),
                        Align2::RIGHT_CENTER,
                        val,
                        FontId::monospace(FS_SM),
                        TX,
                    );
                } else {
                    p.with_clip_rect(text_clip).text(
                        pos2(text_clip.left(), rect.center().y),
                        Align2::LEFT_CENTER,
                        val,
                        FontId::proportional(FS_SM),
                        TX,
                    );
                }
            }
        }
    }
}

fn parse_num_cell(s: &str) -> Option<f64> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    t.replace(',', ".").parse::<f64>().ok().filter(|v| v.is_finite())
}

fn compare_cells(a: &str, b: &str) -> Ordering {
    let at = a.trim();
    let bt = b.trim();
    if at.is_empty() && bt.is_empty() {
        return Ordering::Equal;
    }
    if at.is_empty() {
        return Ordering::Greater;
    }
    if bt.is_empty() {
        return Ordering::Less;
    }
    if let (Some(na), Some(nb)) = (parse_num_cell(at), parse_num_cell(bt)) {
        return na.total_cmp(&nb);
    }
    at.to_lowercase().cmp(&bt.to_lowercase())
}

fn truncate_label(s: &str, max_chars: usize) -> String {
    if s.chars().count() > max_chars {
        let cut: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{cut}…")
    } else {
        s.to_string()
    }
}
