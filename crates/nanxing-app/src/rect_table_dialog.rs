//! Okno dialogowe (`.dlg`) szybkiego wpisywania formatek prostokątnych (bez plików STEP/DXF)
//! z generowaniem wirtualnego pliku CSV w pamięci projektu.

use crate::theme::*;
use crate::ui_kit::{self, BtnSpec, BtnVariant, Icon, btn, icon_btn, show_modal_dlg};
use egui::{Color32, Frame, Id, Key, Margin, RichText, ScrollArea, Stroke, TextEdit, Vec2};
use nanxing_core::csv_edges::{ManualRectCsvRow, parse_manual_rect_clipboard};
use nanxing_core::model::GrainDirection;

#[derive(Debug, Clone)]
pub struct RectTableRow {
    pub uid: u64,
    pub name: String,
    pub length_str: String,
    pub width_str: String,
    pub qty_str: String,
    pub thickness_str: String,
    pub material: String,
    pub grain: GrainDirection,
    /// `[Dół (F1), Góra (F2), Lewo (F3), Prawo (F4)]` — przełącznik WŁ/WYŁ bez grubości.
    pub edges: [bool; 4],
}

impl RectTableRow {
    pub fn empty(uid: u64) -> Self {
        Self {
            uid,
            name: String::new(),
            length_str: String::new(),
            width_str: String::new(),
            qty_str: "1".to_string(),
            thickness_str: String::new(),
            material: String::new(),
            grain: GrainDirection::None,
            edges: [false; 4],
        }
    }

    pub fn from_csv_row(uid: u64, r: &ManualRectCsvRow) -> Self {
        let fmt_n = |v: f64| {
            if (v - v.round()).abs() < 1e-3 {
                format!("{}", v.round() as i64)
            } else {
                format!("{v:.1}")
            }
        };
        Self {
            uid,
            name: r.name.clone(),
            length_str: fmt_n(r.length),
            width_str: fmt_n(r.width),
            qty_str: r.quantity.max(1).to_string(),
            thickness_str: fmt_n(r.thickness),
            material: r.material.clone(),
            grain: r.grain,
            edges: r.edges,
        }
    }

    pub fn to_csv_row(&self, seq_1based: usize, def_mat: &str, def_thk: f64) -> Option<ManualRectCsvRow> {
        let l = self
            .length_str
            .trim()
            .replace(',', ".")
            .parse::<f64>()
            .ok()?;
        let w = self
            .width_str
            .trim()
            .replace(',', ".")
            .parse::<f64>()
            .ok()?;
        if l <= 1.0 || w <= 1.0 {
            return None;
        }
        let qty = self
            .qty_str
            .trim()
            .parse::<usize>()
            .unwrap_or(1)
            .max(1);
        let thk = self
            .thickness_str
            .trim()
            .replace(',', ".")
            .parse::<f64>()
            .ok()
            .filter(|&v| v > 0.5)
            .unwrap_or(def_thk);
        let name = if self.name.trim().is_empty() {
            format!("F{seq_1based:02}")
        } else {
            self.name.trim().to_string()
        };
        let mat = if self.material.trim().is_empty() {
            if def_mat.trim().is_empty() {
                "Płyta".to_string()
            } else {
                def_mat.trim().to_string()
            }
        } else {
            self.material.trim().to_string()
        };
        Some(ManualRectCsvRow {
            name,
            length: l,
            width: w,
            thickness: thk,
            quantity: qty,
            material: mat,
            grain: self.grain,
            edges: self.edges,
        })
    }
}

pub enum RectTableAction {
    None,
    Applied {
        client: String,
        rows: Vec<ManualRectCsvRow>,
    },
}

pub struct RectTableDialogState {
    pub open: bool,
    pub client: String,
    pub default_material: String,
    pub default_thickness: String,
    pub rows: Vec<RectTableRow>,
    next_uid: u64,
    focus_len_uid: Option<u64>,
    paste_open: bool,
    paste_buf: String,
}

impl Default for RectTableDialogState {
    fn default() -> Self {
        Self {
            open: false,
            client: String::new(),
            default_material: "Biały".to_string(),
            default_thickness: "18".to_string(),
            rows: Vec::new(),
            next_uid: 1,
            focus_len_uid: None,
            paste_open: false,
            paste_buf: String::new(),
        }
    }
}

impl RectTableDialogState {
    fn alloc_uid(&mut self) -> u64 {
        let u = self.next_uid;
        self.next_uid += 1;
        u
    }

    pub fn open_with_existing(&mut self, client: &str, existing: &[ManualRectCsvRow]) {
        self.open = true;
        self.paste_open = false;
        self.paste_buf.clear();
        if !client.trim().is_empty() {
            self.client = client.to_string();
        }
        if !existing.is_empty() {
            self.rows = existing
                .iter()
                .map(|r| {
                    let uid = self.alloc_uid();
                    RectTableRow::from_csv_row(uid, r)
                })
                .collect();
            if let Some(first) = existing.first() {
                if !first.material.trim().is_empty() {
                    self.default_material = first.material.clone();
                }
            }
            // Dopełnij do min. 10 wierszy dla wygody dopisywania jak w arkuszu
            while self.rows.len() < 10 {
                self.append_empty_row();
            }
        } else if self.rows.is_empty() {
            let first_uid = self.append_empty_row();
            for _ in 1..10 {
                self.append_empty_row();
            }
            self.focus_len_uid = Some(first_uid);
        }
    }

    fn append_empty_row(&mut self) -> u64 {
        let uid = self.alloc_uid();
        let row = RectTableRow::empty(uid);
        self.rows.push(row);
        uid
    }

    pub fn draw(&mut self, ctx: &egui::Context, has_external_csv: bool) -> RectTableAction {
        if !self.open {
            return RectTableAction::None;
        }

        let mut action = RectTableAction::None;
        let mut close_now = false;
        let mut apply_now = false;
        let mut clear_all = false;
        let mut add_row = false;
        let mut dup_idx: Option<usize> = None;
        let mut del_idx: Option<usize> = None;
        let mut apply_paste = false;

        let def_thk_val = self
            .default_thickness
            .trim()
            .replace(',', ".")
            .parse::<f64>()
            .ok()
            .filter(|&v| v > 0.5)
            .unwrap_or(18.0);

        // Policz podsumowanie na żywo
        let mut valid_rows_cnt = 0usize;
        let mut total_pcs = 0usize;
        let mut total_area_m2 = 0.0_f64;
        for (i, r) in self.rows.iter().enumerate() {
            if let Some(parsed) = r.to_csv_row(i + 1, &self.default_material, def_thk_val) {
                valid_rows_cnt += 1;
                total_pcs += parsed.quantity;
                total_area_m2 += (parsed.length * parsed.width * parsed.quantity as f64) * 1e-6;
            }
        }

        let screen_w = ctx.screen_rect().width();
        let dlg_w = (screen_w - 48.0).clamp(680.0, 960.0);

        let closed_by_chrome = show_modal_dlg(
            ctx,
            "nx_rect_table_modal",
            "Formatki prostokątne — szybka tabelka (CSV w pamięci)",
            dlg_w,
            |ui| {
                ui.spacing_mut().item_spacing.y = 8.0_f32;

                // ── 1. Nagłówek zlecenia (Klient, Domyślny materiał, Grubość) ──
                Frame::NONE
                    .fill(BG_2)
                    .stroke(Stroke::new(1.0_f32, LINE))
                    .inner_margin(Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0_f32;

                            ui.label(RichText::new("Klient:").size(FS_SM).color(TX_2));
                            ui.add(
                                TextEdit::singleline(&mut self.client)
                                    .desired_width(170.0)
                                    .hint_text("np. Kowalski — Kuchnia"),
                            );

                            ui.label(RichText::new("Materiał:").size(FS_SM).color(TX_2));
                            ui.add(
                                TextEdit::singleline(&mut self.default_material)
                                    .desired_width(135.0)
                                    .hint_text("np. Biały W980"),
                            );

                            ui.label(RichText::new("Grub.:").size(FS_SM).color(TX_2));
                            ui.add(
                                TextEdit::singleline(&mut self.default_thickness)
                                    .desired_width(42.0)
                                    .hint_text("18"),
                            );
                            ui.scope(|ui| {
                                ui.spacing_mut().item_spacing.x = 2.0_f32;
                                for preset in ["18", "16", "3"] {
                                    let on = self.default_thickness.trim() == preset;
                                    if btn(
                                        ui,
                                        BtnSpec::new(
                                            match preset {
                                                "18" => "rt_thk_18",
                                                "16" => "rt_thk_16",
                                                _ => "rt_thk_3",
                                            },
                                            preset,
                                        )
                                        .height(24.0)
                                        .min_width(28.0)
                                        .active(on),
                                    )
                                    .clicked()
                                    {
                                        self.default_thickness = preset.to_string();
                                    }
                                }
                            });

                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.spacing_mut().item_spacing.x = 6.0_f32;
                                if btn(
                                    ui,
                                    BtnSpec::primary("rt_add_row_btn", "+ Wiersz")
                                        .height(26.0)
                                        .hint("Dodaj nowy wiersz (lub naciśnij Enter w polu wymiaru)"),
                                )
                                .clicked()
                                {
                                    add_row = true;
                                }
                                if btn(
                                    ui,
                                    BtnSpec::new("rt_paste_toggle", "Wklej z Excela")
                                        .icon(Icon::Clipboard)
                                        .height(26.0)
                                        .active(self.paste_open)
                                        .hint("Wklej wiersze z Excela / Calc (Tab lub średnik)"),
                                )
                                .clicked()
                                {
                                    self.paste_open = !self.paste_open;
                                }
                            });
                        });
                    });

                // ── 1b. Ostrzeżenie gdy już wczytano zewnętrzny CSV ──
                if has_external_csv {
                    Frame::NONE
                        .fill(WARN_BG)
                        .stroke(Stroke::new(1.0_f32, WARN_BORDER))
                        .inner_margin(Margin::symmetric(10, 5))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                RichText::new(
                                    "W projekcie jest już wczytany zewnętrzny plik CSV — tabelka nie nadpisze go; przy eksporcie zapisze się jako osobny plik CSV.",
                                )
                                .size(FS_SM)
                                .color(WARN),
                            );
                        });
                }

                // ── 1c. Szybkie wklejanie z Excela / Calc ──
                if self.paste_open {
                    Frame::NONE
                        .fill(BG_0)
                        .stroke(Stroke::new(1.0_f32, ACC))
                        .inner_margin(Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(
                                        "Wklej wiersze z Excela (Nazwa · Dł · Szer · Szt · D · G · L · P lub Dł · Szer · Szt):",
                                    )
                                    .size(FS_SM)
                                    .color(ACC_2),
                                );
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if btn(
                                        ui,
                                        BtnSpec::primary("rt_paste_apply", "Dodaj wklejone")
                                            .height(24.0)
                                            .enabled(!self.paste_buf.trim().is_empty()),
                                    )
                                    .clicked()
                                    {
                                        apply_paste = true;
                                    }
                                });
                            });
                            ui.add_space(4.0);
                            ScrollArea::vertical()
                                .id_salt("rt_paste_scroll")
                                .max_height(88.0)
                                .show(ui, |ui| {
                                    ui.add(
                                        TextEdit::multiline(&mut self.paste_buf)
                                            .desired_width(ui.available_width())
                                            .desired_rows(4)
                                            .font(egui::TextStyle::Monospace)
                                            .hint_text("BOK_L\t720\t560\t2\t1\t0\t1\t0\nPOLKA\t564\t520\t4\t1\t0\t0\t0"),
                                    );
                                });
                        });
                }

                // ── 2. Nagłówek kolumn tabelki ──
                const W_IDX: f32 = 24.0;
                const W_NAME: f32 = 132.0;
                const W_LEN: f32 = 74.0;
                const W_WID: f32 = 74.0;
                const W_QTY: f32 = 44.0;
                const W_GRAIN: f32 = 34.0;
                const W_EDGES: f32 = 122.0;
                const W_THK: f32 = 48.0;
                const W_ACT: f32 = 52.0;
                let w_mat = (dlg_w - 48.0
                    - (W_IDX + W_NAME + W_LEN + W_WID + W_QTY + W_GRAIN + W_EDGES + W_THK + W_ACT + 64.0))
                    .max(96.0);

                Frame::NONE
                    .fill(BG_2)
                    .stroke(Stroke::new(1.0_f32, LINE))
                    .inner_margin(Margin::symmetric(8, 5))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0_f32;
                            hdr_cell(ui, "#", W_IDX);
                            hdr_cell(ui, "NAZWA", W_NAME);
                            hdr_cell(ui, "DŁUG. X", W_LEN);
                            hdr_cell(ui, "SZER. Y", W_WID);
                            hdr_cell(ui, "SZT.", W_QTY);
                            hdr_cell(ui, "SŁÓJ", W_GRAIN);
                            hdr_cell(ui, "OBRZEŻA (D·G·L·P)", W_EDGES);
                            hdr_cell(ui, "MATERIAŁ", w_mat);
                            hdr_cell(ui, "GRUB.", W_THK);
                            hdr_cell(ui, "", W_ACT);
                        });
                    });

                // ── 3. Wiersze tabelki ──
                let mut enter_on_last = false;
                let row_count = self.rows.len();
                let def_mat_hint = self.default_material.clone();
                let def_thk_hint = self.default_thickness.clone();
                ScrollArea::vertical()
                    .id_salt("rt_rows_scroll")
                    .max_height(350.0)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing = Vec2::ZERO;
                        for (idx, row) in self.rows.iter_mut().enumerate() {
                            let row_bg = if idx % 2 == 0 { BG_1 } else { BG_0 };
                            let uid = row.uid;
                            Frame::NONE
                                .fill(row_bg)
                                .inner_margin(Margin::symmetric(8, 4))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 6.0_f32;

                                        ui.allocate_ui_with_layout(
                                            Vec2::new(W_IDX, 24.0),
                                            egui::Layout::left_to_right(egui::Align::Center),
                                            |ui| {
                                                ui.label(
                                                    RichText::new(format!("{:>2}", idx + 1))
                                                        .monospace()
                                                        .size(FS_SM)
                                                        .color(TX_3),
                                                );
                                            },
                                        );

                                        let auto_hint = format!("F{:02}", idx + 1);
                                        let r_name = ui.add(
                                            TextEdit::singleline(&mut row.name)
                                                .id(Id::new(("rt_name", uid)))
                                                .desired_width(W_NAME)
                                                .hint_text(auto_hint),
                                        );

                                        let r_len = ui.add(
                                            TextEdit::singleline(&mut row.length_str)
                                                .id(Id::new(("rt_len", uid)))
                                                .desired_width(W_LEN)
                                                .font(egui::TextStyle::Monospace)
                                                .hint_text("mm"),
                                        );
                                        if self.focus_len_uid == Some(uid) {
                                            r_len.request_focus();
                                            self.focus_len_uid = None;
                                        }

                                        let r_wid = ui.add(
                                            TextEdit::singleline(&mut row.width_str)
                                                .id(Id::new(("rt_wid", uid)))
                                                .desired_width(W_WID)
                                                .font(egui::TextStyle::Monospace)
                                                .hint_text("mm"),
                                        );

                                        let r_qty = ui.add(
                                            TextEdit::singleline(&mut row.qty_str)
                                                .id(Id::new(("rt_qty", uid)))
                                                .desired_width(W_QTY)
                                                .font(egui::TextStyle::Monospace),
                                        );

                                        if idx + 1 == row_count
                                            && (r_name.has_focus()
                                                || r_len.has_focus()
                                                || r_wid.has_focus()
                                                || r_qty.has_focus())
                                            && ui.input(|i| i.key_pressed(Key::Enter))
                                        {
                                            enter_on_last = true;
                                        }

                                        // Słój: 1-klik (Brak -> X -> Y)
                                        let (g_ico, g_active, g_hint) = match row.grain {
                                            GrainDirection::Length => (
                                                Icon::GrainX,
                                                true,
                                                "Słój wzdłuż X (klik: zmień na Y)",
                                            ),
                                            GrainDirection::Width => (
                                                Icon::GrainY,
                                                true,
                                                "Słój wzdłuż Y (klik: brak słoja)",
                                            ),
                                            GrainDirection::None => (
                                                Icon::NoGrain,
                                                false,
                                                "Brak słoja (klik: ustaw wzdłuż X)",
                                            ),
                                        };
                                        if btn(
                                            ui,
                                            BtnSpec::new("rt_gr", "")
                                                .icon(g_ico)
                                                .height(24.0)
                                                .min_width(W_GRAIN)
                                                .active(g_active)
                                                .hint(g_hint),
                                        )
                                        .clicked()
                                        {
                                            row.grain = match row.grain {
                                                GrainDirection::None => GrainDirection::Length,
                                                GrainDirection::Length => GrainDirection::Width,
                                                GrainDirection::Width => GrainDirection::None,
                                            };
                                        }

                                        // 4 proste przełączniki obrzeży D · G · L · P (WŁ/WYŁ bez grubości)
                                        ui.allocate_ui_with_layout(
                                            Vec2::new(W_EDGES, 24.0),
                                            egui::Layout::left_to_right(egui::Align::Center),
                                            |ui| {
                                                ui.spacing_mut().item_spacing.x = 2.0_f32;
                                                for (ei, (lbl, tip)) in [
                                                    ("D", "Obrzeże Dół (F1) · WŁ/WYŁ"),
                                                    ("G", "Obrzeże Góra (F2) · WŁ/WYŁ"),
                                                    ("L", "Obrzeże Lewo (F3) · WŁ/WYŁ"),
                                                    ("P", "Obrzeże Prawo (F4) · WŁ/WYŁ"),
                                                ]
                                                .into_iter()
                                                .enumerate()
                                                {
                                                    let on = row.edges[ei];
                                                    let resp = ui.push_id((uid, ei), |ui| {
                                                        btn(
                                                            ui,
                                                            BtnSpec::new("rt_ed", lbl)
                                                                .height(24.0)
                                                                .min_width(28.0)
                                                                .active(on)
                                                                .hint(tip),
                                                        )
                                                    });
                                                    if resp.inner.clicked() {
                                                        row.edges[ei] = !row.edges[ei];
                                                    }
                                                }
                                            },
                                        );

                                        ui.add(
                                            TextEdit::singleline(&mut row.material)
                                                .id(Id::new(("rt_mat", uid)))
                                                .desired_width(w_mat)
                                                .hint_text(&def_mat_hint),
                                        );

                                        ui.add(
                                            TextEdit::singleline(&mut row.thickness_str)
                                                .id(Id::new(("rt_thk", uid)))
                                                .desired_width(W_THK)
                                                .font(egui::TextStyle::Monospace)
                                                .hint_text(&def_thk_hint),
                                        );

                                        // Duplikuj / Usuń
                                        ui.allocate_ui_with_layout(
                                            Vec2::new(W_ACT, 24.0),
                                            egui::Layout::left_to_right(egui::Align::Center),
                                            |ui| {
                                                ui.spacing_mut().item_spacing.x = 2.0_f32;
                                                let d_resp = ui.push_id(("rt_dup", uid), |ui| {
                                                    icon_btn(
                                                        ui,
                                                        "dup",
                                                        Icon::Duplicate,
                                                        24.0,
                                                        false,
                                                        true,
                                                        Some("Duplikuj wiersz"),
                                                    )
                                                });
                                                if d_resp.inner.clicked() {
                                                    dup_idx = Some(idx);
                                                }
                                                let x_resp = ui.push_id(("rt_del", uid), |ui| {
                                                    icon_btn(
                                                        ui,
                                                        "del",
                                                        Icon::Trash,
                                                        24.0,
                                                        false,
                                                        row_count > 1,
                                                        Some("Usuń wiersz"),
                                                    )
                                                });
                                                if x_resp.inner.clicked() {
                                                    del_idx = Some(idx);
                                                }
                                            },
                                        );
                                    });
                                });
                            // Cienka linia oddzielająca wiersze
                            let lr = ui.available_rect_before_wrap();
                            ui.painter().line_segment(
                                [lr.left_top(), lr.right_top()],
                                Stroke::new(1.0_f32, Color32::from_rgb(26, 26, 26)),
                            );
                        }
                    });

                if enter_on_last {
                    add_row = true;
                }
            },
            |ui| {
                // Stopka `.df`: podsumowanie po lewej, akcje po prawej
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "{valid_rows_cnt} poz. · {total_pcs} szt. · {total_area_m2:.2} m²"
                        ))
                        .monospace()
                        .size(FS_MD)
                        .color(if valid_rows_cnt > 0 { TX } else { TX_3 }),
                    );
                    ui.label(
                        RichText::new("  ·  Tab: następne pole · Enter: nowy wiersz")
                            .size(FS_XS)
                            .color(TX_3),
                    );

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0_f32;
                        if btn(
                            ui,
                            BtnSpec::new("rt_apply_btn", "Zastosuj do nestingu")
                                .variant(BtnVariant::Violet)
                                .icon(Icon::Check)
                                .height(H_DLG_BTN)
                                .enabled(valid_rows_cnt > 0)
                                .disabled_reason("Wpisz co najmniej jedną poprawną formatkę (Długość i Szerokość > 1 mm)")
                                .hint("Dodaje formatki do nestingu i tworzy wirtualny CSV w pamięci"),
                        )
                        .clicked()
                        {
                            apply_now = true;
                        }
                        if btn(
                            ui,
                            BtnSpec::new("rt_cancel_btn", "Anuluj").height(H_DLG_BTN),
                        )
                        .clicked()
                        {
                            close_now = true;
                        }
                        if btn(
                            ui,
                            BtnSpec::ghost("rt_clear_btn", "Wyczyść")
                                .variant(BtnVariant::Danger)
                                .height(H_DLG_BTN),
                        )
                        .clicked()
                        {
                            clear_all = true;
                        }
                    });
                });
            },
        );

        if apply_paste {
            let parsed = parse_manual_rect_clipboard(
                &self.paste_buf,
                &self.default_material,
                def_thk_val,
                self.rows
                    .iter()
                    .filter(|r| !r.length_str.trim().is_empty() || !r.width_str.trim().is_empty())
                    .count(),
            );
            if !parsed.is_empty() {
                // Usuń końcowe puste wiersze przed dopisaniem wklejonych
                while self
                    .rows
                    .last()
                    .is_some_and(|r| r.length_str.trim().is_empty() && r.width_str.trim().is_empty())
                {
                    self.rows.pop();
                }
                for r in parsed {
                    let uid = self.alloc_uid();
                    self.rows.push(RectTableRow::from_csv_row(uid, &r));
                }
                while self.rows.len() < 10 {
                    self.append_empty_row();
                }
                self.paste_buf.clear();
                self.paste_open = false;
            }
        }

        if let Some(i) = dup_idx {
            if let Some(src) = self.rows.get(i).cloned() {
                let mut copy = src;
                copy.uid = self.alloc_uid();
                self.rows.insert(i + 1, copy);
            }
        }
        if let Some(i) = del_idx {
            if self.rows.len() > 1 && i < self.rows.len() {
                self.rows.remove(i);
            }
        }
        if add_row {
            let uid = self.append_empty_row();
            self.focus_len_uid = Some(uid);
        }
        if clear_all {
            self.rows.clear();
            let first_uid = self.append_empty_row();
            for _ in 1..10 {
                self.append_empty_row();
            }
            self.focus_len_uid = Some(first_uid);
        }

        if apply_now {
            let mut out_rows = Vec::new();
            for (i, r) in self.rows.iter().enumerate() {
                if let Some(parsed) = r.to_csv_row(i + 1, &self.default_material, def_thk_val) {
                    out_rows.push(parsed);
                }
            }
            if !out_rows.is_empty() {
                action = RectTableAction::Applied {
                    client: self.client.trim().to_string(),
                    rows: out_rows,
                };
                self.open = false;
            }
        } else if close_now || closed_by_chrome {
            self.open = false;
            let _ = ui_kit::ToastKind::Info;
        }

        action
    }
}

fn hdr_cell(ui: &mut egui::Ui, label: &str, width: f32) {
    ui.allocate_ui_with_layout(
        Vec2::new(width, 16.0),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.label(
                RichText::new(label)
                    .monospace()
                    .size(FS_XS)
                    .strong()
                    .color(TX_3),
            );
        },
    );
}
