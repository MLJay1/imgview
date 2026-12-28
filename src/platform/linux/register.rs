use std::fs;
use std::io::Cursor;
use std::path::PathBuf;
use std::process::{Command, Stdio};

const MIME_TYPES: &str = "\
image/jpeg;image/png;image/apng;image/webp;image/jxl;image/avif;image/avif-sequence;\
image/heic;image/heif;image/heif-sequence;image/gif;image/bmp;image/tiff;\
image/x-icon;image/vnd.microsoft.icon;image/x-win-bitmap;image/x-tga;image/qoi;\
image/vnd.adobe.photoshop;image/x-dds;image/vnd.radiance;\
image/x-portable-anymap;image/x-portable-pixmap;image/x-portable-graymap;image/x-portable-bitmap;\
image/x-canon-cr2;image/x-canon-cr3;image/x-canon-crw;image/x-nikon-nef;image/x-nikon-nrw;\
image/x-sony-arw;image/x-sony-sr2;image/x-sony-srf;image/x-adobe-dng;image/x-fuji-raf;\
image/x-olympus-orf;image/x-panasonic-rw2;image/x-pentax-pef;image/x-samsung-srw;\
image/x-kodak-dcr;image/x-kodak-kdc;image/x-minolta-mrw;image/x-epson-erf;\
image/x-hasselblad-3fr;image/x-phaseone-iiq;image/x-sigma-x3f;image/x-dcraw;";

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
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Escapes an argument placed inside `"..."` in a Desktop Entry `Exec=` value:
/// 1. Rejects NUL and newline characters.
/// 2. Escapes `Exec` quoted-arg specials (`"`, `` ` ``, `$`, `\`) and field-code `%` -> `%%`.
/// 3. Applies Desktop Entry `string` escaping (`\\`, `\t`) on top, since parsers unescape
///    string values before splitting/unquoting `Exec`.
fn escape_desktop_exec_arg(raw: &str) -> Result<String, String> {
    if raw.contains(['\0', '\n', '\r']) {
        return Err("Executable path contains invalid control characters".to_string());
    }
    let mut quoted = String::with_capacity(raw.len() + 8);
    for ch in raw.chars() {
        match ch {
            '\\' | '"' | '`' | '$' => {
                quoted.push('\\');
                quoted.push(ch);
            }
            '%' => quoted.push_str("%%"),
            _ => quoted.push(ch),
        }
    }
    let mut out = String::with_capacity(quoted.len() + 8);
    for ch in quoted.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            _ => out.push(ch),
        }
    }
    Ok(out)
}

/// Registers `imgview` in the current user's XDG applications directory (no sudo required).
pub fn register_default_app() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("Failed to locate imgview binary: {e}"))?;
    let exe_utf8 = exe
        .to_str()
        .ok_or_else(|| "imgview executable path is not valid UTF-8".to_string())?;
    let exe_str = escape_desktop_exec_arg(exe_utf8)?;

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

/// Runs `register_default_app` on a background thread so `update-desktop-database` never blocks the UI.
pub fn register_default_app_async<F>(on_done: F)
where
    F: FnOnce(Result<(), String>) + Send + 'static,
{
    let _ = std::thread::Builder::new()
        .name("imgview-desktop-reg".into())
        .spawn(move || on_done(register_default_app()));
}

/// Runs `unregister_default_app` on a background thread so `update-desktop-database` never blocks the UI.
pub fn unregister_default_app_async<F>(on_done: F)
where
    F: FnOnce(Result<(), String>) + Send + 'static,
{
    let _ = std::thread::Builder::new()
        .name("imgview-desktop-unreg".into())
        .spawn(move || on_done(unregister_default_app()));
}
