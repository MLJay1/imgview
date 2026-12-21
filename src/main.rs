#![cfg_attr(not(test), windows_subsystem = "windows")]

mod core;
mod platform;

use std::path::PathBuf;

fn main() {
    // Line 1: kick off Priority-0 image decode immediately on a background thread
    // before DPI/COM/config/Win32/D3D11 startup runs on the main thread!
    let early_decode = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .map(platform::windows::window::start_early_decode);

    if let Err(err) = platform::windows::window::run(early_decode) {
        eprintln!("imgview error: {err:?}");
    }
}
