#![cfg_attr(not(test), windows_subsystem = "windows")]

mod core;
mod platform;

use std::path::PathBuf;

fn main() {
    let initial_path = std::env::args_os().nth(1).map(PathBuf::from);
    if let Err(err) = platform::windows::window::run(initial_path) {
        eprintln!("imgview error: {err:?}");
    }
}
