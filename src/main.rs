#![cfg_attr(not(test), windows_subsystem = "windows")]

mod core;
mod platform;

use crate::core::config::AppConfig;
use std::path::PathBuf;

fn main() {
    let first_arg = std::env::args_os().nth(1);
    if let Some(ref arg) = first_arg {
        if arg == "--register" {
            if platform::windows::register::register_default_app().is_ok() {
                platform::windows::register::open_windows_default_apps_settings();
            }
            return;
        }
        if arg == "--unregister" {
            let _ = platform::windows::register::unregister_default_app();
            return;
        }
    }

    let initial_path = first_arg.map(PathBuf::from);
    let config = AppConfig::default_config_path()
        .map(|p| AppConfig::load_or_default(&p))
        .unwrap_or_default();

    // Only attempt single-instance IPC when the user explicitly opted in (default is false -> 0 ms cost).
    if config.single_instance
        && platform::windows::pipe::try_send_to_existing_instance(initial_path.as_deref())
    {
        return;
    }

    // Kick off Priority-0 image decode immediately on a background thread
    // before DPI/COM/Win32/D3D11 startup runs on the main thread!
    let early_decode = initial_path.map(platform::windows::window::start_early_decode);

    if let Err(err) = platform::windows::window::run(config, early_decode) {
        eprintln!("imgview error: {err:?}");
    }
}
