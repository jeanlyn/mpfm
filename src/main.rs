// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use log::info;
use multi_protocol_file_manager::gui;
use multi_protocol_file_manager::utils::logger;
use multi_protocol_file_manager::VERSION;

fn main() {
    if let Some(log_path) = logger::init(log::LevelFilter::Info) {
        info!("mpfm {VERSION} (GPUI) starting");
        info!("Log file: {}", log_path.display());
    }

    gui::run_desktop_app();
}
