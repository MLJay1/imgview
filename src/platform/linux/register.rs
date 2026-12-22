use std::fs;
use std::io::Cursor;
use std::path::PathBuf;
use std::process::Command;

const MIME_TYPES: &str = "\
image/jpeg;image/png;image/webp;image/jxl;image/avif;image/heic;image/heif;\
image/gif;image/bmp;image/tiff;image/x-icon;image/x-tga;image/qoi;\
image/x-canon-cr2;image/x-canon-cr3;image/x-nikon-nef;image/x-sony-arw;\
image/x-adobe-dng;image/x-fuji-raf;image/x-olympus-orf;image/x-panasonic-rw2;\
image/x-pentax-pef;image/x-samsung-srw;";

fn xdg_data_home() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("XDG_DATA_HOME")
        && !dir.is_empty()
    {
        return Some(PathBuf::from(dir));
    }
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local").join("share"))
}

fn desktop_file_path() -> Option<PathBuf> {
    xdg_data_home().map(|d| d.join("applications").join("imgview.desktop"))
}

fn icon_file_path() -> Option<PathBuf> {
    xdg_data_home().map(|d| {
        d.join("icons")
            .join("hicolor")
            .join("256x256")
            .join("apps")
            .join("imgview.png")
    })
}

fn run_update_desktop_database() {
    if let Some(apps_dir) = xdg_data_home().map(|d| d.join("applications")) {
        let _ = Command::new("update-desktop-database")
            .arg(apps_dir)
            .output();
    }
}

/// Registers `imgview` in the current user's XDG applications directory (no sudo required).
pub fn register_default_app() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("Failed to locate imgview binary: {e}"))?;
    let exe_str = exe.to_string_lossy().replace('"', "\\\"");

    let desktop_path = desktop_file_path()
        .ok_or_else(|| "Could not determine XDG_DATA_HOME / HOME directory".to_string())?;
    if let Some(parent) = desktop_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create applications directory: {e}"))?;
    }

    let desktop_entry = format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=imgview\n\
         Comment=Fast, lightweight image viewer with JXL, AVIF, HEIC, and metadata rating support\n\
         Exec=\"{exe_str}\" %f\n\
         Icon=imgview\n\
         Terminal=false\n\
         Categories=Graphics;Viewer;Photography;\n\
         MimeType={MIME_TYPES}\n\
         StartupWMClass=imgview\n"
    );
    fs::write(&desktop_path, desktop_entry)
        .map_err(|e| format!("Failed to write {}: {e}", desktop_path.display()))?;

    // Extract embedded ICO into a 256x256 PNG icon best-effort.
    if let Some(icon_path) = icon_file_path()
        && let Some(parent) = icon_path.parent()
        && fs::create_dir_all(parent).is_ok()
    {
        let ico_bytes = include_bytes!("../../../assets/imgview.ico");
        if let Ok(img) = image::load_from_memory_with_format(ico_bytes, image::ImageFormat::Ico) {
            let mut png_bytes = Vec::new();
            if img
                .write_to(&mut Cursor::new(&mut png_bytes), image::ImageFormat::Png)
                .is_ok()
            {
                let _ = fs::write(&icon_path, png_bytes);
            }
        }
    }

    run_update_desktop_database();
    Ok(())
}

/// Removes `imgview.desktop` and installed user icon.
pub fn unregister_default_app() -> Result<(), String> {
    if let Some(p) = desktop_file_path()
        && p.exists()
    {
        fs::remove_file(&p).map_err(|e| format!("Failed to remove {}: {e}", p.display()))?;
    }
    if let Some(p) = icon_file_path()
        && p.exists()
    {
        let _ = fs::remove_file(&p);
    }
    run_update_desktop_database();
    Ok(())
}
