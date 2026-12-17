//! Deleter: быстрое удаление файлов и папок для Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod delete;
mod i18n;
mod preview;
mod safety;
mod scan;
mod ui;

fn main() -> anyhow::Result<()> {
    let config = config::load();
    let viewport = eframe::egui::ViewportBuilder::default()
        .with_title("Deleter")
        .with_icon(ui::theme::window_icon())
        .with_inner_size(config.window)
        .with_maximized(config.maximized)
        .with_min_inner_size([960.0, 560.0]);
    eframe::run_native(
        "Deleter",
        eframe::NativeOptions { viewport, centered: true, ..Default::default() },
        Box::new(|cc| Ok(Box::new(ui::App::new(cc, config)))),
    )
    .map_err(|e| anyhow::anyhow!("could not open the window: {e}"))
}
