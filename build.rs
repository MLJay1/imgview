use std::env;
use std::fs;
use std::path::PathBuf;

/// Compiles `assets/imgview.ico` (RT_ICON + RT_GROUP_ICON, resource ID 1) and the Windows 10/11
/// application manifest (RT_MANIFEST, resource ID 1) into a standard Win32 `.res` object in pure
/// Rust—zero external crates and zero dependency on `rc.exe` being on PATH.
const APP_MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity version="1.0.0.0" processorArchitecture="*" name="imgview" type="win32"/>
  <description>imgview image viewer</description>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
    </application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2, PerMonitor</dpiAwareness>
      <longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware>
    </windowsSettings>
  </application>
</assembly>
"#;

fn main() {
    println!("cargo:rerun-if-changed=assets/imgview.ico");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let mut res = Vec::with_capacity(4096);
    // Standard 32-byte empty Win32 .res header record
    res.extend_from_slice(&[
        0x00, 0x00, 0x00, 0x00, // DataSize = 0
        0x20, 0x00, 0x00, 0x00, // HeaderSize = 32
        0xFF, 0xFF, 0x00, 0x00, // Type = 0
        0xFF, 0xFF, 0x00, 0x00, // Name = 0
        0x00, 0x00, 0x00, 0x00, // DataVersion
        0x00, 0x00, // MemoryFlags
        0x00, 0x00, // LanguageId
        0x00, 0x00, 0x00, 0x00, // Version
        0x00, 0x00, 0x00, 0x00, // Characteristics
    ]);

    // RT_MANIFEST = 24, CREATEPROCESS_MANIFEST_RESOURCE_ID = 1
    push_res_record(&mut res, 24, 1, APP_MANIFEST.as_bytes());

    let ico_path = PathBuf::from("assets").join("imgview.ico");
    if let Ok(ico) = fs::read(&ico_path)
        && ico.len() >= 6
    {
        let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
        if count > 0 && ico.len() >= 6 + count * 16 {
            let mut grp = Vec::with_capacity(6 + count * 14);
            grp.extend_from_slice(&0u16.to_le_bytes()); // reserved
            grp.extend_from_slice(&1u16.to_le_bytes()); // type = icon
            grp.extend_from_slice(&(count as u16).to_le_bytes());

            let mut valid = true;
            for i in 0..count {
                let entry = &ico[6 + i * 16..6 + (i + 1) * 16];
                let bytes_in_res =
                    u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]) as usize;
                let image_offset =
                    u32::from_le_bytes([entry[12], entry[13], entry[14], entry[15]]) as usize;
                if image_offset + bytes_in_res > ico.len() {
                    valid = false;
                    break;
                }
                let icon_id = (i + 1) as u16;
                let data = &ico[image_offset..image_offset + bytes_in_res];
                // RT_ICON = 3
                push_res_record(&mut res, 3, icon_id, data);

                // GRPICONDIRENTRY (14 bytes): first 12 bytes match ICONDIRENTRY + 2-byte resource ID
                grp.extend_from_slice(&entry[0..12]);
                grp.extend_from_slice(&icon_id.to_le_bytes());
            }

            if valid {
                // RT_GROUP_ICON = 14, resource ID = 1 (primary application icon)
                push_res_record(&mut res, 14, 1, &grp);
            }
        }
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR set"));
    let res_path = out_dir.join("imgview.res");
    fs::write(&res_path, &res).expect("write imgview.res");
    println!("cargo:rustc-link-arg-bins={}", res_path.display());
}

fn push_res_record(out: &mut Vec<u8>, res_type: u16, res_name: u16, data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_le_bytes()); // DataSize
    out.extend_from_slice(&32u32.to_le_bytes()); // HeaderSize = 32
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&res_type.to_le_bytes());
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&res_name.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    out.extend_from_slice(&0x1030u16.to_le_bytes()); // MemoryFlags (MOVEABLE | PURE | DISCARDABLE)
    out.extend_from_slice(&0x0409u16.to_le_bytes()); // LanguageId (en-US)
    out.extend_from_slice(&0u32.to_le_bytes()); // Version
    out.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    out.extend_from_slice(data);
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}
