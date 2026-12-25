#![cfg_attr(all(target_os = "windows", not(test)), windows_subsystem = "windows")]

mod core;
mod platform;

use crate::core::config::AppConfig;
use std::path::PathBuf;

#[cfg(target_os = "windows")]
use crate::platform::windows::{pipe, register, window};

#[cfg(target_os = "linux")]
use crate::platform::linux::{pipe, register, window};

fn main() {
    let first_arg = std::env::args_os().nth(1);
    if let Some(ref arg) = first_arg {
        if arg == "--register" {
            if let Err(err) = register::register_default_app() {
                eprintln!("imgview register failed: {err}");
                std::process::exit(1);
            }
            return;
        }
        if arg == "--unregister" {
            if let Err(err) = register::unregister_default_app() {
                eprintln!("imgview unregister failed: {err}");
                std::process::exit(1);
            }
            return;
        }
        if arg == "--migrate-config" {
            if let Some(path) = AppConfig::default_config_path()
                && let Err(err) = AppConfig::migrate_config_file(&path)
            {
                eprintln!("imgview config migration failed: {err}");
                std::process::exit(1);
            }
            return;
        }
    }

    let initial_path = first_arg.map(|raw| {
        let p = PathBuf::from(raw);
        let abs = std::path::absolute(&p).unwrap_or(p);
        if abs.is_dir() {
            #[cfg(target_os = "windows")]
            let first = crate::platform::windows::folder_watch::scan_folder_natural(&abs)
                .into_iter()
                .next();
            #[cfg(target_os = "linux")]
            let first = crate::platform::linux::folder_watch::scan_folder_natural(&abs)
                .into_iter()
                .next();
            first.unwrap_or(abs)
        } else {
            abs
        }
    });
    let config = AppConfig::default_config_path()
        .map(|p| AppConfig::load_or_default(&p))
        .unwrap_or_default();

    // Only attempt single-instance IPC when the user explicitly opted in (default is false -> 0 ms cost).
    if config.single_instance && pipe::try_send_to_existing_instance(initial_path.as_deref()) {
        return;
    }

    // Kick off Priority-0 image decode immediately on a background thread
    // before DPI/COM/Win32/D3D11 or Wayland/X11/wgpu startup runs on the main thread!
    let early_decode = initial_path.map(window::start_early_decode);

    if let Err(err) = window::run(config, early_decode) {
        eprintln!("imgview error: {err:?}");
    }
}
