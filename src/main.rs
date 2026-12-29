#![cfg_attr(all(target_os = "windows", not(test)), windows_subsystem = "windows")]

mod core;
mod platform;

use crate::core::config::{AppConfig, StartView};
use crate::core::folder::with_on_disk_name;
use std::path::PathBuf;

#[cfg(target_os = "windows")]
use crate::platform::windows::{pipe, register, window};

#[cfg(target_os = "linux")]
use crate::platform::linux::{pipe, register, window};

fn main() {
    let first_arg = std::env::args_os().nth(1).filter(|arg| !arg.is_empty());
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

    let config = AppConfig::default_config_path()
        .map(|p| AppConfig::load_or_default(&p))
        .unwrap_or_default();

    let open_library = first_arg.as_ref().is_some_and(|arg| arg == "--library");
    let initial_path = first_arg.filter(|_| !open_library).map(|raw| {
        let p = PathBuf::from(raw);
        let abs = std::path::absolute(&p).unwrap_or(p);
        if abs.is_dir() {
            window::first_image_in_folder(&abs, &config).unwrap_or(abs)
        } else {
            with_on_disk_name(abs)
        }
    });

    // Only attempt single-instance IPC when the user explicitly opted in (default is false -> 0 ms cost).
    if config.single_instance
        && !open_library
        && pipe::try_send_to_existing_instance(initial_path.as_deref()) {
        return;
    }

    // Kick off Priority-0 image decode immediately on a background thread
    // before DPI/COM/Win32/D3D11 or Wayland/X11/wgpu startup runs on the main thread!
    let early_decode = initial_path.map(window::start_early_decode);

    let start_view = if open_library {
        StartView::Library
    } else {
        config.start_view_for(early_decode.is_some())
    };
    if let Err(err) = window::run(config, early_decode, start_view) {
        eprintln!("imgview error: {err:?}");
    }
}
