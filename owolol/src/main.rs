#![warn(clippy::all, rust_2018_idioms)]
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")] // hide console window on Windows in release

mod app;
mod device_run;
mod knob;
mod optional_sender;
mod selectable_label_full_width;

#[global_allocator]
static ALLOC: snmalloc_rs::SnMalloc = snmalloc_rs::SnMalloc;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_min_inner_size(egui::vec2(800.0, 400.0))
            .with_maximized(true),
        persist_window: false, // wait for egui to fix maximization not being persisted before setting this to true
        ..Default::default()
    };

    // The program was called owowon before: take its settings along once.
    if let (Some(new), Some(old)) = (eframe::storage_dir("owolol"), eframe::storage_dir("owowon")) {
        if !new.exists() && old.join("app.ron").exists() {
            // without them the program just starts with its defaults
            let _ = std::fs::create_dir_all(&new)
                .and_then(|()| std::fs::copy(old.join("app.ron"), new.join("app.ron")));
        }
    }

    eframe::run_native(
        "owolol",
        native_options,
        Box::new(|cc| Box::new(app::OwowonApp::new(cc))),
    )?;

    Ok(())
}
