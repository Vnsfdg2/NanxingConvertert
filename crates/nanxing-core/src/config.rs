use std::fs;
use std::path::Path;

use crate::dxf_writer::{DxfContourMode, DxfExportOptions};
use crate::model::{ConvertOptions, GrainDirection};

#[derive(Debug, Clone, PartialEq)]
pub struct CixDrillEntry {
    pub dia_mm: f64,
    pub tnm: String,
    pub ios: f64,
    pub wsp: f64,
}

impl CixDrillEntry {
    pub fn default_biesse_drills() -> Vec<Self> {
        vec![
            Self { dia_mm: 3.0, tnm: "WNP-3X18".to_string(), ios: 2500.0, wsp: 2500.0 },
            Self { dia_mm: 4.0, tnm: "WNP-4X30".to_string(), ios: 2500.0, wsp: 2500.0 },
            Self { dia_mm: 5.0, tnm: "WNP-5X30".to_string(), ios: 2500.0, wsp: 2500.0 },
            Self { dia_mm: 7.0, tnm: "WNP-7X35".to_string(), ios: 2500.0, wsp: 2500.0 },
            Self { dia_mm: 8.0, tnm: "WNP-8X35".to_string(), ios: 2500.0, wsp: 2500.0 },
            Self { dia_mm: 35.0, tnm: "PUSZKI_35".to_string(), ios: 2500.0, wsp: 2500.0 },
        ]
    }

    pub fn format_list(drills: &[Self]) -> String {
        drills
            .iter()
            .map(|d| format!("{}:{}:{}:{}", d.dia_mm, d.tnm.trim(), d.ios, d.wsp))
            .collect::<Vec<_>>()
            .join(";")
    }

    pub fn parse_list(s: &str) -> Vec<Self> {
        let mut out = Vec::new();
        for item in s.split(';') {
            let parts: Vec<&str> = item.trim().split(':').collect();
            if parts.len() >= 2 {
                if let Ok(dia_mm) = parts[0].trim().replace(',', ".").parse::<f64>() {
                    let tnm = parts[1].trim().to_string();
                    if !tnm.is_empty() && dia_mm > 0.0 {
                        let ios = parts.get(2).and_then(|v| v.trim().parse().ok()).unwrap_or(2500.0);
                        let wsp = parts.get(3).and_then(|v| v.trim().parse().ok()).unwrap_or(2500.0);
                        out.push(Self { dia_mm, tnm, ios, wsp });
                    }
                }
            }
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AppConfig {
    // [Paths]
    pub default_open_dir: String,
    pub default_save_dir: String,
    pub default_csv_dir: String,
    pub output_subfolder: String,

    // [Dxf]
    pub dxf_contour_mode: DxfContourMode,
    pub dxf_hide_grain_arrow: bool,
    pub dxf_split_drill_and_mill: bool,
    pub dxf_depth_layers: bool,
    pub dxf_draw_drills: bool,
    pub dxf_draw_side_holes: bool,
    pub dxf_draw_milling: bool,
    pub dxf_include_bottom_ops: bool,
    pub dxf_drill_max_dia_mm: f64,
    pub dxf_arrow_scale_large: f64,
    pub dxf_arrow_scale_small: f64,
    pub dxf_layer_gabaryt: String,
    pub dxf_layer_rozkroj: String,
    pub dxf_layer_wiercenie: String,
    pub dxf_layer_frezowanie: String,
    pub dxf_layer_nutowanie: String,
    pub dxf_layer_wiercenie_bok: String,
    pub dxf_layer_lamello_bok: String,
    pub dxf_layer_lamello_pow: String,
    pub dxf_layer_cabineo: String,
    pub dxf_layer_widmo: String,
    pub dxf_layer_strzalka: String,

    // [LamelloP14]
    pub lamello_surface_width: f64,
    pub lamello_surface_depth: f64,
    pub lamello_edge_width: f64,
    pub lamello_edge_depth: f64,
    pub lamello_slot_length: f64,
    pub lamello_imbus_diameter: f64,
    pub lamello_imbus_edge_offset: f64,

    // [Drilling]
    pub include_partial_holes: bool,
    pub swap_d11_to_d12: bool,
    pub auto_flip_top_bottom: bool,
    pub skip_empty_panels: bool,
    pub compensate_drill_cone: bool,
    pub limit_side_drill: bool,
    pub max_side_drill_depth: f64,
    pub horizontal_no_bottom_allowance: f64,
    pub drill_tip_118_max_dia: f64,

    // [Machine]
    pub min_panel_width: f64,
    pub anti_pinch_warning_width: f64,
    pub saw_blade_thickness: f64,
    pub max_saw_groove_width: f64,
    pub rabbet_x_use_saw: bool,
    pub default_groove_width: f64,
    pub top_router_dia: f64,
    pub bottom_spindle_dia: f64,
    pub mill_lead_ext_mm: f64,
    pub detect_contour_undercuts: bool,

    // [Clamping]
    pub claw_pos_pct: f64,
    pub claw_width_pct: f64,
    pub claw_min_mm: f64,
    pub claw_max_mm: f64,
    pub claw_grip_mm: f64,
    pub claw_depth_mm: f64,
    pub pin_dx_mm: f64,
    pub pin_dy_mm: f64,
    pub pin_dia_mm: f64,

    // [Viewport]
    pub grid_step_mm: f64,

    // [Nesting]
    pub nest_sheet_length: f64,
    pub nest_sheet_width: f64,
    pub nest_trim_mm: f64,
    pub nest_kerf_mm: f64,
    pub nest_time_secs: u64,
    pub nest_engine_mode: String,
    pub nest_rotation_mode: String,
    pub nest_group_by_material: bool,
    pub nest_allow_mirror: bool,
    pub nest_mirror_skip_asymmetric: bool,
    pub nest_pair_slanted: bool,
    pub nest_pair_min_gain_pct: f64,
    pub nest_fill_frame_holes: bool,
    pub nest_min_hole_dim_mm: f64,
    pub nest_workers: usize,
    pub nest_simplify_tol: f64,
    pub nest_explore_pct: u64,
    pub nest_rng_seed: u64,
    pub nest_export_prefix: String,
    pub nest_export_html_report: bool,
    pub nest_export_parts_list: bool,
    pub nest_open_html_report: bool,
    pub nest_split_csv_per_sheet: bool,
    pub nest_detect_remnants: bool,
    pub nest_min_remnant_dim_mm: f64,
    pub nest_export_biesse_labels: bool,
    pub nest_biesse_base_dir: String,
    pub nest_biesse_label_name: String,
    pub nest_biesse_layout_name: String,
    pub sticker_bar_thickness_px: i32,
    pub sticker_bar_offset_px: i32,
    pub sticker_corner_setback_px: f64,
    pub sticker_short_edge_thresh_mm: f64,
    pub sticker_margin_px: i32,
    pub sticker_drawer_order_dk: bool,

    // [BiesseCix]
    pub cix_material_preset: String,
    pub cix_chip_tnm: String,
    pub cix_chip_dp: f64,
    pub cix_chip_rsp: f64,
    pub cix_chip_wsp: f64,
    pub cix_chip_ios: f64,
    pub cix_chip_dsp: f64,
    pub cix_chip_ims: f64,
    pub cix_chip_gin: f64,
    pub cix_chip_gou: f64,
    pub cix_mdf_tnm: String,
    pub cix_mdf_dp: f64,
    pub cix_mdf_rsp: f64,
    pub cix_mdf_wsp: f64,
    pub cix_mdf_ios: f64,
    pub cix_mdf_dsp: f64,
    pub cix_mdf_ims: f64,
    pub cix_mdf_gin: f64,
    pub cix_mdf_gou: f64,
    pub cix_groove_tnm: String,
    pub cix_groove_rsp: f64,
    pub cix_groove_wsp: f64,
    pub cix_groove_ios: f64,
    pub cix_drills: Vec<CixDrillEntry>,
    pub cix_plinth_offset_mm: f64,
    pub cix_plinth_max_width_mm: f64,
    pub cix_plinth_min_aspect: f64,
    pub cix_ils_w_support: f64,
    pub cix_ils_w_anchor: f64,
    pub cix_ils_w_travel: f64,
    pub cix_ils_iterations: usize,
    pub cix_outer_edge_support: f64,
    pub cix_export_drills: bool,
    pub cix_export_grooves: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            default_open_dir: r"D:\WorkerResource\ALKATRAS_BSOLID".to_string(),
            default_save_dir: String::new(),
            default_csv_dir: r"D:\WorkerResource\ALKATRAS_BSOLID".to_string(),
            output_subfolder: "SCX".to_string(),

            dxf_contour_mode: DxfContourMode::RectFormat,
            dxf_hide_grain_arrow: false,
            dxf_split_drill_and_mill: true,
            dxf_depth_layers: true,
            dxf_draw_drills: true,
            dxf_draw_side_holes: true,
            dxf_draw_milling: true,
            dxf_include_bottom_ops: true,
            dxf_drill_max_dia_mm: 36.0,
            dxf_arrow_scale_large: 0.40,
            dxf_arrow_scale_small: 0.85,
            dxf_layer_gabaryt: "GABARYT".to_string(),
            dxf_layer_rozkroj: "KONTUR".to_string(),
            dxf_layer_wiercenie: "WIERCENIE".to_string(),
            dxf_layer_frezowanie: "FREZOWANIE".to_string(),
            dxf_layer_nutowanie: "NUTOWANIE".to_string(),
            dxf_layer_wiercenie_bok: "WIERCENIE_BOK".to_string(),
            dxf_layer_lamello_bok: "LAMELLO_BOK".to_string(),
            dxf_layer_lamello_pow: "LAMELLO_POW".to_string(),
            dxf_layer_cabineo: "CABINEO".to_string(),
            dxf_layer_widmo: "INSETS D 1.0".to_string(),
            dxf_layer_strzalka: "STRZALKA".to_string(),

            lamello_surface_width: 9.8,
            lamello_surface_depth: 14.0,
            lamello_edge_width: 10.15,
            lamello_edge_depth: 14.0,
            lamello_slot_length: 66.0,
            lamello_imbus_diameter: 6.0,
            lamello_imbus_edge_offset: 7.5,

            include_partial_holes: false,
            swap_d11_to_d12: false,
            auto_flip_top_bottom: true,
            skip_empty_panels: true,
            compensate_drill_cone: true,
            limit_side_drill: true,
            max_side_drill_depth: 50.0,
            horizontal_no_bottom_allowance: 2.0,
            drill_tip_118_max_dia: 12.5,

            min_panel_width: 45.0,
            anti_pinch_warning_width: 100.0,
            saw_blade_thickness: 4.0,
            max_saw_groove_width: 12.0,
            rabbet_x_use_saw: true,
            default_groove_width: 6.0,
            top_router_dia: 12.0,
            bottom_spindle_dia: 12.0,
            mill_lead_ext_mm: 8.0,
            detect_contour_undercuts: true,

            claw_pos_pct: 20.0,
            claw_width_pct: 16.0,
            claw_min_mm: 36.0,
            claw_max_mm: 130.0,
            claw_grip_mm: 8.0,
            claw_depth_mm: 36.0,
            pin_dx_mm: 20.0,
            pin_dy_mm: 32.0,
            pin_dia_mm: 14.0,

            grid_step_mm: 100.0,

            nest_sheet_length: 2800.0,
            nest_sheet_width: 2070.0,
            nest_trim_mm: 10.0,
            nest_kerf_mm: 12.0,
            nest_time_secs: 15,
            nest_engine_mode: "sparrow".to_string(),
            nest_rotation_mode: "grain".to_string(),
            nest_group_by_material: true,
            nest_allow_mirror: false,
            nest_mirror_skip_asymmetric: true,
            nest_pair_slanted: true,
            nest_pair_min_gain_pct: 8.0,
            nest_fill_frame_holes: true,
            nest_min_hole_dim_mm: 120.0,
            nest_workers: 0,
            nest_simplify_tol: 0.001,
            nest_explore_pct: 78,
            nest_rng_seed: 0,
            nest_export_prefix: "ARKUSZ".to_string(),
            nest_export_html_report: true,
            nest_export_parts_list: true,
            nest_open_html_report: true,
            nest_split_csv_per_sheet: true,
            nest_detect_remnants: true,
            nest_min_remnant_dim_mm: 350.0,
            nest_export_biesse_labels: true,
            nest_biesse_base_dir: r"C:\WNC\home\d_xnc\p_p\prog\bNest".to_string(),
            nest_biesse_label_name: "ACRON_01".to_string(),
            nest_biesse_layout_name: "ACRON_1".to_string(),
            sticker_bar_thickness_px: 12,
            sticker_bar_offset_px: 6,
            sticker_corner_setback_px: 32.0,
            sticker_short_edge_thresh_mm: 180.0,
            sticker_margin_px: 35,
            sticker_drawer_order_dk: true,

            cix_material_preset: "chipboard".to_string(),
            cix_chip_tnm: "ACRON_Z2".to_string(),
            cix_chip_dp: 0.3,
            cix_chip_rsp: 22000.0,
            cix_chip_wsp: 13000.0,
            cix_chip_ios: 7000.0,
            cix_chip_dsp: 7000.0,
            cix_chip_ims: 7000.0,
            cix_chip_gin: 1.0,
            cix_chip_gou: 1.0,
            cix_mdf_tnm: "ROZ-12X24-Z3".to_string(),
            cix_mdf_dp: 0.15,
            cix_mdf_rsp: 20000.0,
            cix_mdf_wsp: 14000.0,
            cix_mdf_ios: 9000.0,
            cix_mdf_dsp: 9000.0,
            cix_mdf_ims: 7500.0,
            cix_mdf_gin: 0.0,
            cix_mdf_gou: 0.0,
            cix_groove_tnm: "ACRON_Z2".to_string(),
            cix_groove_rsp: 22000.0,
            cix_groove_wsp: 7000.0,
            cix_groove_ios: 7000.0,
            cix_drills: CixDrillEntry::default_biesse_drills(),
            cix_plinth_offset_mm: 100.0,
            cix_plinth_max_width_mm: 160.0,
            cix_plinth_min_aspect: 6.0,
            cix_ils_w_support: 1.0,
            cix_ils_w_anchor: 1.0,
            cix_ils_w_travel: 1.0,
            cix_ils_iterations: 360,
            cix_outer_edge_support: 0.25,
            cix_export_drills: true,
            cix_export_grooves: false,
        }
    }
}

impl AppConfig {
    pub fn load_or_create(path: &Path) -> Self {
        if let Ok(text) = fs::read_to_string(path) {
            Self::parse_ini(&text)
        } else {
            let cfg = Self::default();
            let _ = cfg.save(path);
            cfg
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let content = self.to_ini();
        fs::write(path, content.as_bytes())
            .map_err(|e| format!("Błąd zapisu konfiguracji '{}': {}", path.display(), e))
    }

    pub fn to_convert_options(&self) -> ConvertOptions {
        ConvertOptions {
            include_partial_holes: self.include_partial_holes,
            swap_d11_to_d12: self.swap_d11_to_d12,
            auto_flip_top_bottom: self.auto_flip_top_bottom,
            skip_empty_panels: self.skip_empty_panels,
            max_side_drill_depth: if self.limit_side_drill {
                self.max_side_drill_depth
            } else {
                9999.0
            },
            horizontal_no_bottom_allowance: self.horizontal_no_bottom_allowance,
            drill_tip_118_max_dia: if self.compensate_drill_cone {
                self.drill_tip_118_max_dia
            } else {
                0.0
            },
            max_drill_diameter: self.dxf_drill_max_dia_mm,
            saw_blade_thickness: self.saw_blade_thickness,
            max_saw_groove_width: self.max_saw_groove_width,
            rabbet_x_use_saw: self.rabbet_x_use_saw,
            top_router_dia: self.top_router_dia,
            bottom_spindle_dia: self.bottom_spindle_dia,
            mill_lead_ext_mm: self.mill_lead_ext_mm,
            detect_contour_undercuts: self.detect_contour_undercuts,
            lamello_surface_width: self.lamello_surface_width,
            lamello_surface_depth: self.lamello_surface_depth,
            lamello_edge_width: self.lamello_edge_width,
            lamello_edge_depth: self.lamello_edge_depth,
            lamello_slot_length: self.lamello_slot_length,
            lamello_imbus_diameter: self.lamello_imbus_diameter,
            lamello_imbus_edge_offset: self.lamello_imbus_edge_offset,
            min_panel_width: self.min_panel_width,
            anti_pinch_warning_width: self.anti_pinch_warning_width,
            material: None,
            grain: GrainDirection::Length,
        }
    }

    pub fn to_dxf_options(&self) -> DxfExportOptions {
        DxfExportOptions {
            contour_mode: self.dxf_contour_mode,
            hide_grain_arrow: self.dxf_hide_grain_arrow,
            split_drill_and_mill: self.dxf_split_drill_and_mill,
            depth_layers: self.dxf_depth_layers,
            draw_drills: self.dxf_draw_drills,
            draw_side_holes: self.dxf_draw_side_holes,
            draw_milling: self.dxf_draw_milling,
            include_bottom_ops: self.dxf_include_bottom_ops,
            drill_max_dia_mm: self.dxf_drill_max_dia_mm,
            arrow_scale_large: self.dxf_arrow_scale_large,
            arrow_scale_small: self.dxf_arrow_scale_small,
            layer_gabaryt: self.dxf_layer_gabaryt.clone(),
            layer_rozkroj: self.dxf_layer_rozkroj.clone(),
            layer_wiercenie: self.dxf_layer_wiercenie.clone(),
            layer_frezowanie: self.dxf_layer_frezowanie.clone(),
            layer_nutowanie: self.dxf_layer_nutowanie.clone(),
            layer_wiercenie_bok: self.dxf_layer_wiercenie_bok.clone(),
            layer_lamello_bok: self.dxf_layer_lamello_bok.clone(),
            layer_lamello_pow: self.dxf_layer_lamello_pow.clone(),
            layer_cabineo: self.dxf_layer_cabineo.clone(),
            layer_widmo: self.dxf_layer_widmo.clone(),
            layer_strzalka: self.dxf_layer_strzalka.clone(),
        }
    }

    pub fn to_ini(&self) -> String {
        format!(
            "# NanxingConvertert — plik konfiguracyjny\r\n\
             [Paths]\r\n\
             default_open_dir = {}\r\n\
             default_save_dir = {}\r\n\
             default_csv_dir = {}\r\n\
             output_subfolder = {}\r\n\
             \r\n\
             [Dxf]\r\n\
             dxf_contour_mode = {}\r\n\
             dxf_hide_grain_arrow = {}\r\n\
             dxf_split_drill_and_mill = {}\r\n\
             dxf_depth_layers_v2 = {}\r\n\
             dxf_draw_drills = {}\r\n\
             dxf_draw_side_holes = {}\r\n\
             dxf_draw_milling = {}\r\n\
             dxf_include_bottom_ops = {}\r\n\
             dxf_drill_max_dia_mm = {}\r\n\
             dxf_arrow_scale_large = {}\r\n\
             dxf_arrow_scale_small = {}\r\n\
             dxf_layer_gabaryt = {}\r\n\
             dxf_layer_rozkroj = {}\r\n\
             dxf_layer_wiercenie = {}\r\n\
             dxf_layer_frezowanie = {}\r\n\
             dxf_layer_nutowanie = {}\r\n\
             dxf_layer_wiercenie_bok = {}\r\n\
             dxf_layer_lamello_bok = {}\r\n\
             dxf_layer_lamello_pow = {}\r\n\
             dxf_layer_cabineo = {}\r\n\
             dxf_layer_widmo = {}\r\n\
             dxf_layer_strzalka = {}\r\n\
             \r\n\
             [LamelloP14]\r\n\
             surface_width = {}\r\n\
             surface_depth = {}\r\n\
             edge_width = {}\r\n\
             edge_depth = {}\r\n\
             slot_length = {}\r\n\
             imbus_diameter = {}\r\n\
             imbus_edge_offset = {}\r\n\
             \r\n\
             [Drilling]\r\n\
             include_partial_holes = {}\r\n\
             swap_d11_to_d12 = {}\r\n\
             auto_flip_top_bottom = {}\r\n\
             skip_empty_panels = {}\r\n\
             compensate_drill_cone = {}\r\n\
             limit_side_drill = {}\r\n\
             max_side_drill_depth = {}\r\n\
             horizontal_no_bottom_allowance = {}\r\n\
             drill_tip_118_max_dia = {}\r\n\
             \r\n\
             [Machine]\r\n\
             min_panel_width = {}\r\n\
             anti_pinch_warning_width = {}\r\n\
             saw_blade_thickness = {}\r\n\
             max_saw_groove_width = {}\r\n\
             rabbet_x_use_saw = {}\r\n\
             default_groove_width = {}\r\n\
             top_router_dia = {}\r\n\
             bottom_spindle_dia = {}\r\n\
             mill_lead_ext_mm = {}\r\n\
             detect_contour_undercuts = {}\r\n\
             \r\n\
             [Clamping]\r\n\
             claw_pos_pct = {}\r\n\
             claw_width_pct = {}\r\n\
             claw_min_mm = {}\r\n\
             claw_max_mm = {}\r\n\
             claw_grip_mm = {}\r\n\
             claw_depth_mm = {}\r\n\
             pin_dx_mm = {}\r\n\
             pin_dy_mm = {}\r\n\
             pin_dia_mm = {}\r\n\
             \r\n\
             [Viewport]\r\n\
             grid_step_mm = {}\r\n\
             \r\n\
             [Nesting]\r\n\
             nest_sheet_length = {}\r\n\
             nest_sheet_width = {}\r\n\
             nest_trim_mm = {}\r\n\
             nest_kerf_mm = {}\r\n\
             nest_time_secs = {}\r\n\
             nest_engine_mode = {}\r\n\
             nest_rotation_mode = {}\r\n\
             nest_group_by_material = {}\r\n\
             nest_allow_mirror = {}\r\n\
             nest_mirror_skip_asymmetric = {}\r\n\
             nest_pair_slanted = {}\r\n\
             nest_pair_min_gain_pct = {}\r\n\
             nest_fill_frame_holes = {}\r\n\
             nest_min_hole_dim_mm = {}\r\n\
             nest_workers = {}\r\n\
             nest_simplify_tol = {}\r\n\
             nest_explore_pct = {}\r\n\
             nest_rng_seed = {}\r\n\
             nest_export_prefix = {}\r\n\
             nest_export_html_report = {}\r\n\
             nest_export_parts_list = {}\r\n\
             nest_open_html_report = {}\r\n\
             nest_split_csv_per_sheet = {}\r\n\
             nest_detect_remnants = {}\r\n\
             nest_min_remnant_dim_mm = {}\r\n\
             nest_export_biesse_labels = {}\r\n\
             nest_biesse_base_dir = {}\r\n\
             nest_biesse_label_name = {}\r\n\
             nest_biesse_layout_name = {}\r\n\
             sticker_bar_thickness_px = {}\r\n\
             sticker_bar_offset_px = {}\r\n\
             sticker_corner_setback_px = {}\r\n\
             sticker_short_edge_thresh_mm = {}\r\n\
             sticker_margin_px = {}\r\n\
             sticker_drawer_order_dk = {}\r\n\
             \r\n\
             [BiesseCix]\r\n\
             cix_material_preset = {}\r\n\
             cix_chip_tnm = {}\r\n\
             cix_chip_dp = {}\r\n\
             cix_chip_rsp = {}\r\n\
             cix_chip_wsp = {}\r\n\
             cix_chip_ios = {}\r\n\
             cix_chip_dsp = {}\r\n\
             cix_chip_ims = {}\r\n\
             cix_chip_gin = {}\r\n\
             cix_chip_gou = {}\r\n\
             cix_mdf_tnm = {}\r\n\
             cix_mdf_dp = {}\r\n\
             cix_mdf_rsp = {}\r\n\
             cix_mdf_wsp = {}\r\n\
             cix_mdf_ios = {}\r\n\
             cix_mdf_dsp = {}\r\n\
             cix_mdf_ims = {}\r\n\
             cix_mdf_gin = {}\r\n\
             cix_mdf_gou = {}\r\n\
             cix_groove_tnm = {}\r\n\
             cix_groove_rsp = {}\r\n\
             cix_groove_wsp = {}\r\n\
             cix_groove_ios = {}\r\n\
             cix_drills = {}\r\n\
             cix_plinth_offset_mm = {}\r\n\
             cix_plinth_max_width_mm = {}\r\n\
             cix_plinth_min_aspect = {}\r\n\
             cix_ils_w_support = {}\r\n\
             cix_ils_w_anchor = {}\r\n\
             cix_ils_w_travel = {}\r\n\
             cix_ils_iterations = {}\r\n\
             cix_outer_edge_support = {}\r\n\
             cix_export_drills = {}\r\n\
             cix_export_grooves = {}\r\n",
            self.default_open_dir,
            self.default_save_dir,
            self.default_csv_dir,
            self.output_subfolder,
            self.dxf_contour_mode.as_ini_str(),
            self.dxf_hide_grain_arrow,
            self.dxf_split_drill_and_mill,
            self.dxf_depth_layers,
            self.dxf_draw_drills,
            self.dxf_draw_side_holes,
            self.dxf_draw_milling,
            self.dxf_include_bottom_ops,
            self.dxf_drill_max_dia_mm,
            self.dxf_arrow_scale_large,
            self.dxf_arrow_scale_small,
            self.dxf_layer_gabaryt,
            self.dxf_layer_rozkroj,
            self.dxf_layer_wiercenie,
            self.dxf_layer_frezowanie,
            self.dxf_layer_nutowanie,
            self.dxf_layer_wiercenie_bok,
            self.dxf_layer_lamello_bok,
            self.dxf_layer_lamello_pow,
            self.dxf_layer_cabineo,
            self.dxf_layer_widmo,
            self.dxf_layer_strzalka,
            self.lamello_surface_width,
            self.lamello_surface_depth,
            self.lamello_edge_width,
            self.lamello_edge_depth,
            self.lamello_slot_length,
            self.lamello_imbus_diameter,
            self.lamello_imbus_edge_offset,
            self.include_partial_holes,
            self.swap_d11_to_d12,
            self.auto_flip_top_bottom,
            self.skip_empty_panels,
            self.compensate_drill_cone,
            self.limit_side_drill,
            self.max_side_drill_depth,
            self.horizontal_no_bottom_allowance,
            self.drill_tip_118_max_dia,
            self.min_panel_width,
            self.anti_pinch_warning_width,
            self.saw_blade_thickness,
            self.max_saw_groove_width,
            self.rabbet_x_use_saw,
            self.default_groove_width,
            self.top_router_dia,
            self.bottom_spindle_dia,
            self.mill_lead_ext_mm,
            self.detect_contour_undercuts,
            self.claw_pos_pct,
            self.claw_width_pct,
            self.claw_min_mm,
            self.claw_max_mm,
            self.claw_grip_mm,
            self.claw_depth_mm,
            self.pin_dx_mm,
            self.pin_dy_mm,
            self.pin_dia_mm,
            self.grid_step_mm,
            self.nest_sheet_length,
            self.nest_sheet_width,
            self.nest_trim_mm,
            self.nest_kerf_mm,
            self.nest_time_secs,
            self.nest_engine_mode,
            self.nest_rotation_mode,
            self.nest_group_by_material,
            self.nest_allow_mirror,
            self.nest_mirror_skip_asymmetric,
            self.nest_pair_slanted,
            self.nest_pair_min_gain_pct,
            self.nest_fill_frame_holes,
            self.nest_min_hole_dim_mm,
            self.nest_workers,
            self.nest_simplify_tol,
            self.nest_explore_pct,
            self.nest_rng_seed,
            self.nest_export_prefix,
            self.nest_export_html_report,
            self.nest_export_parts_list,
            self.nest_open_html_report,
            self.nest_split_csv_per_sheet,
            self.nest_detect_remnants,
            self.nest_min_remnant_dim_mm,
            self.nest_export_biesse_labels,
            self.nest_biesse_base_dir,
            self.nest_biesse_label_name,
            self.nest_biesse_layout_name,
            self.sticker_bar_thickness_px,
            self.sticker_bar_offset_px,
            self.sticker_corner_setback_px,
            self.sticker_short_edge_thresh_mm,
            self.sticker_margin_px,
            self.sticker_drawer_order_dk,
            self.cix_material_preset,
            self.cix_chip_tnm,
            self.cix_chip_dp,
            self.cix_chip_rsp,
            self.cix_chip_wsp,
            self.cix_chip_ios,
            self.cix_chip_dsp,
            self.cix_chip_ims,
            self.cix_chip_gin,
            self.cix_chip_gou,
            self.cix_mdf_tnm,
            self.cix_mdf_dp,
            self.cix_mdf_rsp,
            self.cix_mdf_wsp,
            self.cix_mdf_ios,
            self.cix_mdf_dsp,
            self.cix_mdf_ims,
            self.cix_mdf_gin,
            self.cix_mdf_gou,
            self.cix_groove_tnm,
            self.cix_groove_rsp,
            self.cix_groove_wsp,
            self.cix_groove_ios,
            CixDrillEntry::format_list(&self.cix_drills),
            self.cix_plinth_offset_mm,
            self.cix_plinth_max_width_mm,
            self.cix_plinth_min_aspect,
            self.cix_ils_w_support,
            self.cix_ils_w_anchor,
            self.cix_ils_w_travel,
            self.cix_ils_iterations,
            self.cix_outer_edge_support,
            self.cix_export_drills,
            self.cix_export_grooves,
        )
    }

    pub fn from_ini(text: &str) -> Self {
        Self::parse_ini(text)
    }

    fn parse_ini(text: &str) -> Self {
        let mut cfg = Self::default();
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty()
                || line.starts_with('#')
                || line.starts_with(';')
                || line.starts_with('[')
            {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let key = k.trim();
            let val = v.trim();
            match key {
                "default_open_dir" => cfg.default_open_dir = val.to_string(),
                "default_save_dir" => cfg.default_save_dir = val.to_string(),
                "default_csv_dir" => cfg.default_csv_dir = val.to_string(),
                "output_subfolder" => {
                    cfg.output_subfolder =
                        if val.eq_ignore_ascii_case("SCX_NANXING") || val.is_empty() {
                            "SCX".to_string()
                        } else {
                            val.to_string()
                        };
                }
                "dxf_contour_mode" => cfg.dxf_contour_mode = DxfContourMode::from_ini_str(val),
                "dxf_hide_grain_arrow" => {
                    if let Ok(b) = val.parse() {
                        cfg.dxf_hide_grain_arrow = b;
                    }
                }
                "dxf_split_drill_and_mill" => {
                    if let Ok(b) = val.parse() {
                        cfg.dxf_split_drill_and_mill = b;
                    }
                }
                "dxf_depth_layers_v2" => {
                    if let Ok(b) = val.parse() {
                        cfg.dxf_depth_layers = b;
                    }
                }
                "dxf_depth_layers" => {
                    // Starsze pliki INI z v0.1.x miały domyślnie false — przyjmujemy tylko true,
                    // natomiast jawny wybór użytkownika zapisuje się w dxf_depth_layers_v2 (domyślnie true).
                    if val.eq_ignore_ascii_case("true") {
                        cfg.dxf_depth_layers = true;
                    }
                }
                "dxf_draw_drills" => {
                    if let Ok(b) = val.parse() {
                        cfg.dxf_draw_drills = b;
                    }
                }
                "dxf_draw_side_holes" => {
                    if let Ok(b) = val.parse() {
                        cfg.dxf_draw_side_holes = b;
                    }
                }
                "dxf_draw_milling" => {
                    if let Ok(b) = val.parse() {
                        cfg.dxf_draw_milling = b;
                    }
                }
                "dxf_include_bottom_ops" => {
                    if let Ok(b) = val.parse() {
                        cfg.dxf_include_bottom_ops = b;
                    }
                }
                "dxf_drill_max_dia_mm" => {
                    if let Ok(n) = val.parse() {
                        cfg.dxf_drill_max_dia_mm = n;
                    }
                }
                "dxf_arrow_scale_large" => {
                    if let Ok(n) = val.parse() {
                        cfg.dxf_arrow_scale_large = n;
                    }
                }
                "dxf_arrow_scale_small" => {
                    if let Ok(n) = val.parse() {
                        cfg.dxf_arrow_scale_small = n;
                    }
                }
                "dxf_layer_gabaryt" => {
                    if !val.is_empty() {
                        cfg.dxf_layer_gabaryt = val.to_string();
                    }
                }
                "dxf_layer_rozkroj" => {
                    if !val.is_empty() {
                        // Migracja starej domyślnej nazwy ROZKROJ -> KONTUR, z zachowaniem niestandardowych nazw
                        cfg.dxf_layer_rozkroj = if val.eq_ignore_ascii_case("ROZKROJ") {
                            "KONTUR".to_string()
                        } else {
                            val.to_string()
                        };
                    }
                }
                "dxf_layer_wiercenie" => {
                    if !val.is_empty() {
                        cfg.dxf_layer_wiercenie = val.to_string();
                    }
                }
                "dxf_layer_frezowanie" => {
                    if !val.is_empty() {
                        cfg.dxf_layer_frezowanie = val.to_string();
                    }
                }
                "dxf_layer_nutowanie" => {
                    if !val.is_empty() {
                        cfg.dxf_layer_nutowanie = val.to_string();
                    }
                }
                "dxf_layer_wiercenie_bok" => {
                    if !val.is_empty() {
                        cfg.dxf_layer_wiercenie_bok = val.to_string();
                    }
                }
                "dxf_layer_lamello_bok" => {
                    if !val.is_empty() {
                        cfg.dxf_layer_lamello_bok = val.to_string();
                    }
                }
                "dxf_layer_lamello_pow" => {
                    if !val.is_empty() {
                        cfg.dxf_layer_lamello_pow = val.to_string();
                    }
                }
                "dxf_layer_cabineo" => {
                    if !val.is_empty() {
                        cfg.dxf_layer_cabineo = val.to_string();
                    }
                }
                "dxf_layer_widmo" => {
                    if !val.is_empty() {
                        cfg.dxf_layer_widmo = val.to_string();
                    }
                }
                "dxf_layer_strzalka" => {
                    if !val.is_empty() {
                        cfg.dxf_layer_strzalka = val.to_string();
                    }
                }
                "surface_width" => {
                    if let Ok(n) = val.parse() {
                        cfg.lamello_surface_width = n;
                    }
                }
                "surface_depth" => {
                    if let Ok(n) = val.parse() {
                        cfg.lamello_surface_depth = n;
                    }
                }
                "edge_width" => {
                    if let Ok(n) = val.parse() {
                        cfg.lamello_edge_width = n;
                    }
                }
                "edge_depth" => {
                    if let Ok(n) = val.parse() {
                        cfg.lamello_edge_depth = n;
                    }
                }
                "slot_length" => {
                    if let Ok(n) = val.parse() {
                        cfg.lamello_slot_length = n;
                    }
                }
                "imbus_diameter" => {
                    if let Ok(n) = val.parse() {
                        cfg.lamello_imbus_diameter = n;
                    }
                }
                "imbus_edge_offset" => {
                    if let Ok(n) = val.parse() {
                        cfg.lamello_imbus_edge_offset = n;
                    }
                }
                "include_partial_holes" => {
                    if let Ok(b) = val.parse() {
                        cfg.include_partial_holes = b;
                    }
                }
                "swap_d11_to_d12" => {
                    if let Ok(b) = val.parse() {
                        cfg.swap_d11_to_d12 = b;
                    }
                }
                "auto_flip_top_bottom" => {
                    if let Ok(b) = val.parse() {
                        cfg.auto_flip_top_bottom = b;
                    }
                }
                "skip_empty_panels" => {
                    if let Ok(b) = val.parse() {
                        cfg.skip_empty_panels = b;
                    }
                }
                "compensate_drill_cone" => {
                    if let Ok(b) = val.parse() {
                        cfg.compensate_drill_cone = b;
                    }
                }
                "limit_side_drill" => {
                    if let Ok(b) = val.parse() {
                        cfg.limit_side_drill = b;
                    }
                }
                "max_side_drill_depth" => {
                    if let Ok(n) = val.parse() {
                        cfg.max_side_drill_depth = n;
                    }
                }
                "horizontal_no_bottom_allowance" => {
                    if let Ok(n) = val.parse() {
                        cfg.horizontal_no_bottom_allowance = n;
                    }
                }
                "drill_tip_118_max_dia" => {
                    if let Ok(n) = val.parse() {
                        cfg.drill_tip_118_max_dia = n;
                    }
                }
                "min_panel_width" => {
                    if let Ok(n) = val.parse() {
                        cfg.min_panel_width = n;
                    }
                }
                "anti_pinch_warning_width" => {
                    if let Ok(n) = val.parse() {
                        cfg.anti_pinch_warning_width = n;
                    }
                }
                "saw_blade_thickness" => {
                    if let Ok(n) = val.parse() {
                        cfg.saw_blade_thickness = n;
                    }
                }
                "max_saw_groove_width" => {
                    if let Ok(n) = val.parse() {
                        cfg.max_saw_groove_width = n;
                    }
                }
                "rabbet_x_use_saw" => {
                    if let Ok(b) = val.parse() {
                        cfg.rabbet_x_use_saw = b;
                    }
                }
                "default_groove_width" => {
                    if let Ok(n) = val.parse() {
                        cfg.default_groove_width = n;
                    }
                }
                "top_router_dia" => {
                    if let Ok(n) = val.parse() {
                        cfg.top_router_dia = n;
                    }
                }
                "mill_lead_ext_mm" => {
                    if let Ok(n) = val.parse() {
                        cfg.mill_lead_ext_mm = n;
                    }
                }
                "detect_contour_undercuts" => {
                    if let Ok(b) = val.parse() {
                        cfg.detect_contour_undercuts = b;
                    }
                }
                "bottom_spindle_dia" => {
                    if let Ok(n) = val.parse() {
                        cfg.bottom_spindle_dia = n;
                    }
                }
                "claw_pos_pct" => {
                    if let Ok(n) = val.parse() {
                        cfg.claw_pos_pct = n;
                    }
                }
                "claw_width_pct" => {
                    if let Ok(n) = val.parse() {
                        cfg.claw_width_pct = n;
                    }
                }
                "claw_min_mm" => {
                    if let Ok(n) = val.parse() {
                        cfg.claw_min_mm = n;
                    }
                }
                "claw_max_mm" => {
                    if let Ok(n) = val.parse() {
                        cfg.claw_max_mm = n;
                    }
                }
                "claw_grip_mm" => {
                    if let Ok(n) = val.parse() {
                        cfg.claw_grip_mm = n;
                    }
                }
                "claw_depth_mm" => {
                    if let Ok(n) = val.parse() {
                        cfg.claw_depth_mm = n;
                    }
                }
                "pin_dx_mm" => {
                    if let Ok(n) = val.parse() {
                        cfg.pin_dx_mm = n;
                    }
                }
                "pin_dy_mm" => {
                    if let Ok(n) = val.parse() {
                        cfg.pin_dy_mm = n;
                    }
                }
                "pin_dia_mm" => {
                    if let Ok(n) = val.parse() {
                        cfg.pin_dia_mm = n;
                    }
                }
                "grid_step_mm" => {
                    if let Ok(n) = val.parse() {
                        cfg.grid_step_mm = n;
                    }
                }
                "nest_sheet_length" => {
                    if let Ok(n) = val.parse() {
                        cfg.nest_sheet_length = n;
                    }
                }
                "nest_sheet_width" => {
                    if let Ok(n) = val.parse() {
                        cfg.nest_sheet_width = n;
                    }
                }
                "nest_trim_mm" => {
                    if let Ok(n) = val.parse() {
                        cfg.nest_trim_mm = n;
                    }
                }
                "nest_kerf_mm" => {
                    if let Ok(n) = val.parse() {
                        cfg.nest_kerf_mm = n;
                    }
                }
                "nest_time_secs" => {
                    if let Ok(n) = val.parse() {
                        cfg.nest_time_secs = n;
                    }
                }
                "nest_engine_mode" => {
                    if !val.is_empty() {
                        cfg.nest_engine_mode = val.to_string();
                    }
                }
                "nest_rotation_mode" => {
                    if !val.is_empty() {
                        cfg.nest_rotation_mode = val.to_string();
                    }
                }
                "nest_group_by_material" => {
                    if let Ok(b) = val.parse() {
                        cfg.nest_group_by_material = b;
                    }
                }
                "nest_allow_mirror" => {
                    if let Ok(b) = val.parse() {
                        cfg.nest_allow_mirror = b;
                    }
                }
                "nest_mirror_skip_asymmetric" => {
                    if let Ok(b) = val.parse() {
                        cfg.nest_mirror_skip_asymmetric = b;
                    }
                }
                "nest_pair_slanted" => {
                    if let Ok(b) = val.parse() {
                        cfg.nest_pair_slanted = b;
                    }
                }
                "nest_pair_min_gain_pct" => {
                    if let Ok(n) = val.parse() {
                        cfg.nest_pair_min_gain_pct = n;
                    }
                }
                "nest_fill_frame_holes" => {
                    if let Ok(b) = val.parse() {
                        cfg.nest_fill_frame_holes = b;
                    }
                }
                "nest_min_hole_dim_mm" => {
                    if let Ok(n) = val.parse() {
                        cfg.nest_min_hole_dim_mm = n;
                    }
                }
                "nest_workers" => {
                    if let Ok(n) = val.parse() {
                        cfg.nest_workers = n;
                    }
                }
                "nest_simplify_tol" => {
                    if let Ok(n) = val.parse() {
                        cfg.nest_simplify_tol = n;
                    }
                }
                "nest_explore_pct" => {
                    if let Ok(n) = val.parse() {
                        cfg.nest_explore_pct = n;
                    }
                }
                "nest_rng_seed" => {
                    if let Ok(n) = val.parse() {
                        cfg.nest_rng_seed = n;
                    }
                }
                "nest_export_prefix" => {
                    if !val.trim().is_empty() {
                        cfg.nest_export_prefix = val.trim().to_string();
                    }
                }
                "nest_export_html_report" => {
                    if let Ok(b) = val.parse() {
                        cfg.nest_export_html_report = b;
                    }
                }
                "nest_export_parts_list" => {
                    if let Ok(b) = val.parse() {
                        cfg.nest_export_parts_list = b;
                    }
                }
                "nest_open_html_report" => {
                    if let Ok(b) = val.parse() {
                        cfg.nest_open_html_report = b;
                    }
                }
                "nest_split_csv_per_sheet" => {
                    if let Ok(b) = val.parse() {
                        cfg.nest_split_csv_per_sheet = b;
                    }
                }
                "nest_detect_remnants" => {
                    if let Ok(b) = val.parse() {
                        cfg.nest_detect_remnants = b;
                    }
                }
                "nest_min_remnant_dim_mm" => {
                    if let Ok(n) = val.parse() {
                        cfg.nest_min_remnant_dim_mm = n;
                    }
                }
                "nest_export_biesse_labels" => {
                    if let Ok(b) = val.parse() {
                        cfg.nest_export_biesse_labels = b;
                    }
                }
                "nest_biesse_base_dir" => {
                    if !val.trim().is_empty() {
                        cfg.nest_biesse_base_dir = val.trim().to_string();
                    }
                }
                "nest_biesse_label_name" => {
                    if !val.trim().is_empty() {
                        cfg.nest_biesse_label_name = val.trim().to_string();
                    }
                }
                "nest_biesse_layout_name" => {
                    if !val.trim().is_empty() {
                        cfg.nest_biesse_layout_name = val.trim().to_string();
                    }
                }
                "sticker_bar_thickness_px" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.sticker_bar_thickness_px = n.clamp(4, 40);
                    }
                }
                "sticker_bar_offset_px" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.sticker_bar_offset_px = n.clamp(0, 30);
                    }
                }
                "sticker_corner_setback_px" => {
                    if let Ok(n) = val.parse::<f64>() {
                        cfg.sticker_corner_setback_px = n.clamp(0.0, 120.0);
                    }
                }
                "sticker_short_edge_thresh_mm" => {
                    if let Ok(n) = val.parse::<f64>() {
                        cfg.sticker_short_edge_thresh_mm = n.clamp(40.0, 600.0);
                    }
                }
                "sticker_margin_px" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.sticker_margin_px = n.clamp(10, 100);
                    }
                }
                "sticker_drawer_order_dk" => {
                    if let Ok(b) = val.parse() {
                        cfg.sticker_drawer_order_dk = b;
                    }
                }
                "cix_material_preset" => {
                    if !val.trim().is_empty() {
                        cfg.cix_material_preset = val.trim().to_string();
                    }
                }
                "cix_chip_tnm" => {
                    if !val.trim().is_empty() {
                        cfg.cix_chip_tnm = val.trim().to_string();
                    }
                }
                "cix_chip_dp" => {
                    if let Ok(n) = val.parse() { cfg.cix_chip_dp = n; }
                }
                "cix_chip_rsp" => {
                    if let Ok(n) = val.parse() { cfg.cix_chip_rsp = n; }
                }
                "cix_chip_wsp" => {
                    if let Ok(n) = val.parse() { cfg.cix_chip_wsp = n; }
                }
                "cix_chip_ios" => {
                    if let Ok(n) = val.parse() { cfg.cix_chip_ios = n; }
                }
                "cix_chip_dsp" => {
                    if let Ok(n) = val.parse() { cfg.cix_chip_dsp = n; }
                }
                "cix_chip_ims" => {
                    if let Ok(n) = val.parse() { cfg.cix_chip_ims = n; }
                }
                "cix_chip_gin" => {
                    if let Ok(n) = val.parse() { cfg.cix_chip_gin = n; }
                }
                "cix_chip_gou" => {
                    if let Ok(n) = val.parse() { cfg.cix_chip_gou = n; }
                }
                "cix_mdf_tnm" => {
                    if !val.trim().is_empty() {
                        cfg.cix_mdf_tnm = val.trim().to_string();
                    }
                }
                "cix_mdf_dp" => {
                    if let Ok(n) = val.parse() { cfg.cix_mdf_dp = n; }
                }
                "cix_mdf_rsp" => {
                    if let Ok(n) = val.parse() { cfg.cix_mdf_rsp = n; }
                }
                "cix_mdf_wsp" => {
                    if let Ok(n) = val.parse() { cfg.cix_mdf_wsp = n; }
                }
                "cix_mdf_ios" => {
                    if let Ok(n) = val.parse() { cfg.cix_mdf_ios = n; }
                }
                "cix_mdf_dsp" => {
                    if let Ok(n) = val.parse() { cfg.cix_mdf_dsp = n; }
                }
                "cix_mdf_ims" => {
                    if let Ok(n) = val.parse() { cfg.cix_mdf_ims = n; }
                }
                "cix_mdf_gin" => {
                    if let Ok(n) = val.parse() { cfg.cix_mdf_gin = n; }
                }
                "cix_mdf_gou" => {
                    if let Ok(n) = val.parse() { cfg.cix_mdf_gou = n; }
                }
                "cix_groove_tnm" => {
                    if !val.trim().is_empty() {
                        cfg.cix_groove_tnm = val.trim().to_string();
                    }
                }
                "cix_groove_rsp" => {
                    if let Ok(n) = val.parse() { cfg.cix_groove_rsp = n; }
                }
                "cix_groove_wsp" => {
                    if let Ok(n) = val.parse() { cfg.cix_groove_wsp = n; }
                }
                "cix_groove_ios" => {
                    if let Ok(n) = val.parse() { cfg.cix_groove_ios = n; }
                }
                "cix_drills" => {
                    let parsed = CixDrillEntry::parse_list(val);
                    if !parsed.is_empty() {
                        cfg.cix_drills = parsed;
                    }
                }
                "cix_plinth_offset_mm" => {
                    if let Ok(n) = val.parse() { cfg.cix_plinth_offset_mm = n; }
                }
                "cix_plinth_max_width_mm" => {
                    if let Ok(n) = val.parse() { cfg.cix_plinth_max_width_mm = n; }
                }
                "cix_plinth_min_aspect" => {
                    if let Ok(n) = val.parse() { cfg.cix_plinth_min_aspect = n; }
                }
                "cix_ils_w_support" => {
                    if let Ok(n) = val.parse() { cfg.cix_ils_w_support = n; }
                }
                "cix_ils_w_anchor" => {
                    if let Ok(n) = val.parse() { cfg.cix_ils_w_anchor = n; }
                }
                "cix_ils_w_travel" => {
                    if let Ok(n) = val.parse() { cfg.cix_ils_w_travel = n; }
                }
                "cix_ils_iterations" => {
                    if let Ok(n) = val.parse() { cfg.cix_ils_iterations = n; }
                }
                "cix_outer_edge_support" => {
                    if let Ok(n) = val.parse() { cfg.cix_outer_edge_support = n; }
                }
                "cix_export_drills" => {
                    if let Ok(b) = val.parse() { cfg.cix_export_drills = b; }
                }
                "cix_export_grooves" => {
                    if let Ok(b) = val.parse() { cfg.cix_export_grooves = b; }
                }
                _ => {}
            }
        }
        cfg
    }
}
