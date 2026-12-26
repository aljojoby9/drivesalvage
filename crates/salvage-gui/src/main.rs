#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod error;
mod format;
mod logging;
mod picker;
mod platform;
mod steps;
mod tasks;
mod theme;
mod update;
mod widgets;

use eframe::egui;

fn main() -> eframe::Result {
    let log_path = logging::init();
    log::info!("DriveSalvage {} starting", env!("CARGO_PKG_VERSION"));
    update::clean_up();
    // Lets "Open with" and drag-onto-icon open a disk image directly.
    let image_arg = std::env::args_os().nth(1).map(std::path::PathBuf::from);

    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../../../assets/icon.png"))
        .expect("the bundled icon is a valid PNG");
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("DriveSalvage")
            .with_icon(icon)
            .with_inner_size([1180.0, 760.0])
            .with_min_inner_size([1000.0, 680.0]),
        ..Default::default()
    };

    let result = eframe::run_native(
        "DriveSalvage",
        options,
        Box::new(move |cc| {
            theme::install(&cc.egui_ctx);
            let mut app = app::App::new(cc.egui_ctx.clone(), log_path);
            if let Some(path) = image_arg {
                app.open_image(path);
            }
            Ok(Box::new(app))
        }),
    );
    if let Err(e) = &result {
        log::error!("window loop ended with an error: {e}");
    }
    result
}
