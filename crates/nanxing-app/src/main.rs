#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod cix_ui;
mod csv_viewer;
mod mill_dialog;
mod nesting_ui;
mod rect_table_dialog;
mod settings;
mod theme;
mod ui_kit;
mod viewport;

use app::NanxingStudioApp;

fn main() -> eframe::Result<()> {
    let title = format!("Nanxing Converter v{}", env!("CARGO_PKG_VERSION"));
    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(&title)
            .with_inner_size([1440.0, 860.0])
            .with_min_inner_size([1180.0, 640.0]),
        ..Default::default()
    };

    eframe::run_native(
        &title,
        native_options,
        Box::new(|cc| Ok(Box::new(NanxingStudioApp::new(cc)))),
    )
}
