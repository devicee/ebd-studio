//! EBD-USB Studio — native single-executable desktop app.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;

fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("ebd-studio {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("EBD-USB Studio {} — native desktop monitor for the ZKETECH EBD-USB+ load", env!("CARGO_PKG_VERSION"));
        println!();
        println!("USAGE: ebd-studio [--version] [--help]");
        println!();
        println!("Pick a USB serial port (or the Demo simulator) in the app and press Connect.");
        println!("Export CSV opens a native Save dialog (defaulting to ~/Downloads with a timestamped filename).");
        return Ok(());
    }

    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("EBD-USB Studio")
            .with_app_id("ebd-usb-studio")
            .with_inner_size([1360.0, 960.0])
            .with_min_inner_size([940.0, 680.0]),
        centered: true,
        ..Default::default()
    };
    eframe::run_native(
        "EBD-USB Studio",
        options,
        Box::new(|cc| Ok(Box::new(app::StudioApp::new(cc)))),
    )
}
