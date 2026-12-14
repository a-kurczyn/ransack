mod ui;

fn main() -> eframe::Result {
    // Optional first argument: the folder to search in.
    let root = std::env::args_os().nth(1).map(std::path::PathBuf::from);
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("Ransack")
            .with_app_id("ransack")
            .with_inner_size([1280.0, 720.0])
            .with_min_inner_size([800.0, 450.0]),
        ..Default::default()
    };
    eframe::run_native(
        "ransack",
        options,
        Box::new(|cc| Ok(Box::new(ui::App::new(cc, root)))),
    )
}
