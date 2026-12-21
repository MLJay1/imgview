use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Ordered metadata fields that can appear in the Windows 11 titlebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TitlebarField {
    Filename,
    Index,
    Zoom,
    Dimensions,
    FileSize,
    ColorSpace,
    Date,
    Rating,
    Flag,
    AppName,
}

impl TitlebarField {
    pub fn label(self) -> &'static str {
        match self {
            Self::Filename => "Filename",
            Self::Index => "Index (i/N)",
            Self::Zoom => "Zoom %",
            Self::Dimensions => "Dimensions",
            Self::FileSize => "File Size",
            Self::ColorSpace => "Color Space",
            Self::Date => "Date",
            Self::Rating => "Rating (Stars)",
            Self::Flag => "Accept / Reject",
            Self::AppName => "App Name",
        }
    }

    pub fn all() -> &'static [TitlebarField] {
        &[
            Self::Filename,
            Self::Index,
            Self::Zoom,
            Self::Dimensions,
            Self::FileSize,
            Self::ColorSpace,
            Self::Date,
            Self::Rating,
            Self::Flag,
            Self::AppName,
        ]
    }
}

/// All bindable user actions in imgview.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Action {
    NextImage,
    PrevImage,
    FirstImage,
    LastImage,
    StepBackBatch,
    StepForwardBatch,
    ZoomFit,
    Zoom100,
    ZoomIn,
    ZoomOut,
    RotateCcw,
    RotateCw,
    FlipHorizontal,
    FlipVertical,
    Rate1,
    Rate2,
    Rate3,
    Rate4,
    Rate5,
    ClearRating,
    ToggleAccept,
    ToggleReject,
    ToggleRawDemosaic,
    ToggleGallery,
    CycleGalleryFilter,
    ToggleCheckerboard,
    ToggleFullscreen,
    ToggleAlwaysOnTop,
    ToggleInfoHud,
    ToggleSlideshow,
    TogglePlayPause,
    CopyImage,
    CopyPath,
    DeleteToRecycleBin,
    FileProperties,
    RevealInExplorer,
    UndoMetadata,
    OpenFile,
    OpenSettings,
    CloseWindow,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Self::NextImage => "Next Image",
            Self::PrevImage => "Previous Image",
            Self::FirstImage => "First Image",
            Self::LastImage => "Last Image",
            Self::StepBackBatch => "Back 10 Images",
            Self::StepForwardBatch => "Forward 10 Images",
            Self::ZoomFit => "Fit to Window",
            Self::Zoom100 => "Zoom 100%",
            Self::ZoomIn => "Zoom In",
            Self::ZoomOut => "Zoom Out",
            Self::RotateCcw => "Rotate Left 90° (View)",
            Self::RotateCw => "Rotate Right 90° (View)",
            Self::FlipHorizontal => "Flip Horizontal (View)",
            Self::FlipVertical => "Flip Vertical (View)",
            Self::Rate1 => "Rate 1 Star",
            Self::Rate2 => "Rate 2 Stars",
            Self::Rate3 => "Rate 3 Stars",
            Self::Rate4 => "Rate 4 Stars",
            Self::Rate5 => "Rate 5 Stars",
            Self::ClearRating => "Clear Rating",
            Self::ToggleAccept => "Accept (DigiKam Pick)",
            Self::ToggleReject => "Reject (DigiKam Reject)",
            Self::ToggleRawDemosaic => "Toggle RAW Direct Demosaic",
            Self::ToggleGallery => "Toggle Gallery Strip",
            Self::CycleGalleryFilter => "Cycle Gallery Filter",
            Self::ToggleCheckerboard => "Toggle Transparency Checkerboard",
            Self::ToggleFullscreen => "Toggle Fullscreen",
            Self::ToggleAlwaysOnTop => "Always on Top",
            Self::ToggleInfoHud => "Toggle EXIF & Histogram HUD",
            Self::ToggleSlideshow => "Toggle Slideshow",
            Self::TogglePlayPause => "Pause / Resume Animation or Slideshow",
            Self::CopyImage => "Copy Image to Clipboard",
            Self::CopyPath => "Copy File Path",
            Self::DeleteToRecycleBin => "Move to Recycle Bin",
            Self::FileProperties => "File Properties (Metadata)",
            Self::RevealInExplorer => "Reveal in File Manager",
            Self::UndoMetadata => "Undo Metadata Edit",
            Self::OpenFile => "Open File",
            Self::OpenSettings => "Open Settings",
            Self::CloseWindow => "Close Window",
        }
    }
}

/// Portable keybinding representation (modifiers + normalized key name).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct KeyChord {
    #[serde(default)]
    pub ctrl: bool,
    #[serde(default)]
    pub shift: bool,
    #[serde(default)]
    pub alt: bool,
    pub key: String,
}

impl KeyChord {
    pub fn new(key: &str) -> Self {
        Self {
            ctrl: false,
            shift: false,
            alt: false,
            key: key.to_string(),
        }
    }

    pub fn ctrl(key: &str) -> Self {
        Self {
            ctrl: true,
            shift: false,
            alt: false,
            key: key.to_string(),
        }
    }

    pub fn display(&self) -> String {
        let mut parts = Vec::new();
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.shift {
            parts.push("Shift");
        }
        parts.push(&self.key);
        parts.join("+")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileManagerPreference {
    Auto,
    RustyFiles,
    WindowsExplorer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DoubleClickAction {
    #[default]
    ToggleFullscreen,
    ToggleZoomFit100,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum WheelBehavior {
    #[default]
    Zoom,
    Navigate,
}

pub fn default_rustyfiles_path() -> String {
    std::env::var_os("LOCALAPPDATA")
        .map(|base| {
            PathBuf::from(base)
                .join("rustyfiles")
                .join("current")
                .join("rustyfiles.exe")
                .to_string_lossy()
                .into_owned()
        })
        .unwrap_or_default()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub single_instance: bool,
    pub gallery_visible: bool,
    pub gallery_overflow: bool,
    pub toolbar_visible: bool,
    pub checkerboard_transparency: bool,
    pub enable_xmp_sidecars: bool,
    pub preserve_mtime_on_rate: bool,
    pub auto_advance_on_rate: bool,
    pub double_click_action: DoubleClickAction,
    pub wheel_behavior: WheelBehavior,
    pub slideshow_interval_ms: u32,
    pub window_x: Option<i32>,
    pub window_y: Option<i32>,
    pub window_width: u32,
    pub window_height: u32,
    pub window_maximized: bool,
    pub file_manager: FileManagerPreference,
    pub rustyfiles_path: String,
    pub titlebar_separator: String,
    pub titlebar_fields: Vec<TitlebarField>,
    pub titlebar_field_order: Vec<TitlebarField>,
    pub keybinds: BTreeMap<Action, KeyChord>,
}

impl Default for AppConfig {
    fn default() -> Self {
        let all_fields = TitlebarField::all().to_vec();
        Self {
            single_instance: false,
            gallery_visible: true,
            gallery_overflow: true,
            toolbar_visible: true,
            checkerboard_transparency: true,
            enable_xmp_sidecars: false,
            preserve_mtime_on_rate: true,
            auto_advance_on_rate: false,
            double_click_action: DoubleClickAction::ToggleFullscreen,
            wheel_behavior: WheelBehavior::Zoom,
            slideshow_interval_ms: 3000,
            window_x: None,
            window_y: None,
            window_width: 1280,
            window_height: 820,
            window_maximized: false,
            file_manager: FileManagerPreference::Auto,
            rustyfiles_path: default_rustyfiles_path(),
            titlebar_separator: String::from("  |  "),
            titlebar_fields: all_fields.clone(),
            titlebar_field_order: all_fields,
            keybinds: default_keybinds(),
        }
    }
}

pub fn default_keybinds() -> BTreeMap<Action, KeyChord> {
    let mut map = BTreeMap::new();
    map.insert(Action::NextImage, KeyChord::new("Right"));
    map.insert(Action::PrevImage, KeyChord::new("Left"));
    map.insert(Action::FirstImage, KeyChord::new("Home"));
    map.insert(Action::LastImage, KeyChord::new("End"));
    map.insert(Action::StepBackBatch, KeyChord::new("PageUp"));
    map.insert(Action::StepForwardBatch, KeyChord::new("PageDown"));
    map.insert(Action::ZoomFit, KeyChord::new("F"));
    map.insert(Action::Zoom100, KeyChord::new("Z"));
    map.insert(Action::ZoomIn, KeyChord::new("="));
    map.insert(Action::ZoomOut, KeyChord::new("-"));
    map.insert(Action::RotateCcw, KeyChord::new("Q"));
    map.insert(Action::RotateCw, KeyChord::new("E"));
    map.insert(Action::FlipHorizontal, KeyChord::new("H"));
    map.insert(Action::FlipVertical, KeyChord::new("V"));
    map.insert(Action::Rate1, KeyChord::new("1"));
    map.insert(Action::Rate2, KeyChord::new("2"));
    map.insert(Action::Rate3, KeyChord::new("3"));
    map.insert(Action::Rate4, KeyChord::new("4"));
    map.insert(Action::Rate5, KeyChord::new("5"));
    map.insert(Action::ClearRating, KeyChord::new("0"));
    map.insert(Action::ToggleAccept, KeyChord::new("A"));
    map.insert(Action::ToggleReject, KeyChord::new("R"));
    map.insert(Action::ToggleRawDemosaic, KeyChord::new("D"));
    map.insert(Action::ToggleGallery, KeyChord::new("G"));
    map.insert(Action::CycleGalleryFilter, KeyChord::ctrl("F"));
    map.insert(Action::ToggleCheckerboard, KeyChord::new("B"));
    map.insert(Action::ToggleFullscreen, KeyChord::new("F11"));
    map.insert(Action::ToggleAlwaysOnTop, KeyChord::new("T"));
    map.insert(Action::ToggleInfoHud, KeyChord::new("I"));
    map.insert(Action::ToggleSlideshow, KeyChord::new("S"));
    map.insert(Action::TogglePlayPause, KeyChord::new("Space"));
    map.insert(Action::CopyImage, KeyChord::ctrl("C"));
    map.insert(
        Action::CopyPath,
        KeyChord {
            ctrl: true,
            shift: true,
            alt: false,
            key: "C".to_string(),
        },
    );
    map.insert(Action::DeleteToRecycleBin, KeyChord::new("Delete"));
    map.insert(
        Action::FileProperties,
        KeyChord {
            ctrl: false,
            shift: false,
            alt: true,
            key: "Enter".to_string(),
        },
    );
    map.insert(Action::RevealInExplorer, KeyChord::new("L"));
    map.insert(Action::UndoMetadata, KeyChord::ctrl("Z"));
    map.insert(Action::OpenFile, KeyChord::ctrl("O"));
    map.insert(Action::OpenSettings, KeyChord::ctrl(","));
    map.insert(Action::CloseWindow, KeyChord::ctrl("W"));
    map
}

impl AppConfig {
    pub fn reset_keybinds(&mut self) {
        self.keybinds = default_keybinds();
    }

    /// Ensures `titlebar_field_order` contains every field exactly once (migrating older configs
    /// seamlessly) and keeps `titlebar_fields` ordered to match `titlebar_field_order`.
    pub fn normalize_titlebar_order(&mut self) {
        let mut dedup = Vec::with_capacity(TitlebarField::all().len());
        let seed = if self.titlebar_field_order.is_empty() {
            &self.titlebar_fields
        } else {
            &self.titlebar_field_order
        };
        for &f in seed {
            if !dedup.contains(&f) {
                dedup.push(f);
            }
        }
        for &f in TitlebarField::all() {
            if !dedup.contains(&f) {
                dedup.push(f);
            }
        }
        self.titlebar_field_order = dedup;
        self.titlebar_fields = self
            .titlebar_field_order
            .iter()
            .copied()
            .filter(|f| self.titlebar_fields.contains(f))
            .collect();
    }

    /// Toggles `field` active/inactive WITHOUT changing its position in `titlebar_field_order`.
    pub fn toggle_titlebar_field(&mut self, field: TitlebarField) {
        self.normalize_titlebar_order();
        if let Some(pos) = self.titlebar_fields.iter().position(|f| *f == field) {
            self.titlebar_fields.remove(pos);
        } else {
            self.titlebar_fields.push(field);
            self.titlebar_fields = self
                .titlebar_field_order
                .iter()
                .copied()
                .filter(|f| self.titlebar_fields.contains(f))
                .collect();
        }
    }

    /// Reorders a titlebar field from `from_idx` to gap `insert_before_idx` (`0..=len`).
    pub fn move_titlebar_field(&mut self, from_idx: usize, insert_before_idx: usize) -> bool {
        self.normalize_titlebar_order();
        let len = self.titlebar_field_order.len();
        if from_idx >= len || insert_before_idx > len {
            return false;
        }
        let target = if insert_before_idx > from_idx {
            insert_before_idx - 1
        } else {
            insert_before_idx
        };
        if target == from_idx {
            return false;
        }
        let item = self.titlebar_field_order.remove(from_idx);
        self.titlebar_field_order.insert(target, item);
        self.titlebar_fields = self
            .titlebar_field_order
            .iter()
            .copied()
            .filter(|f| self.titlebar_fields.contains(f))
            .collect();
        true
    }

    pub fn action_for_chord(&self, chord: &KeyChord) -> Option<Action> {
        if let Some((action, _)) = self.keybinds.iter().find(|(_, bound)| *bound == chord) {
            return Some(*action);
        }
        // Built-in ergonomic aliases if unbound elsewhere.
        if chord.ctrl && !chord.shift && !chord.alt && chord.key == "0" {
            return Some(Action::Zoom100);
        }
        if !chord.ctrl && !chord.alt && (chord.key == "NumpadAdd" || (chord.shift && chord.key == "=")) {
            return Some(Action::ZoomIn);
        }
        if !chord.ctrl && !chord.shift && !chord.alt && chord.key == "NumpadSubtract" {
            return Some(Action::ZoomOut);
        }
        None
    }

    pub fn default_config_path() -> Option<PathBuf> {
        std::env::var_os("APPDATA").map(|dir| PathBuf::from(dir).join("imgview").join("config.json"))
    }

    pub fn load_or_default(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        let mut cfg: Self = serde_json::from_str(&raw).unwrap_or_default();
        for (action, chord) in default_keybinds() {
            cfg.keybinds.entry(action).or_insert(chord);
        }
        if cfg.rustyfiles_path.is_empty() {
            cfg.rustyfiles_path = default_rustyfiles_path();
        }
        cfg.normalize_titlebar_order();
        cfg
    }

    pub fn save_to_path(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        fs::write(path, json)
    }

    pub fn import_from_path(path: &Path) -> Result<Self, String> {
        let raw = fs::read_to_string(path).map_err(|e| format!("Failed to read config: {e}"))?;
        let mut cfg: Self =
            serde_json::from_str(&raw).map_err(|e| format!("Invalid config JSON: {e}"))?;
        for (action, chord) in default_keybinds() {
            cfg.keybinds.entry(action).or_insert(chord);
        }
        cfg.normalize_titlebar_order();
        Ok(cfg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_keybinds_have_no_collisions() {
        let defaults = default_keybinds();
        let mut seen = std::collections::HashSet::new();
        for (action, chord) in &defaults {
            assert!(
                seen.insert(chord.clone()),
                "Duplicate default keybind {:?} on {:?}",
                chord,
                action
            );
        }
    }

    #[test]
    fn ctrl_zero_aliases_to_zoom_100() {
        let cfg = AppConfig::default();
        assert_eq!(cfg.action_for_chord(&KeyChord::ctrl("0")), Some(Action::Zoom100));
        assert_eq!(cfg.action_for_chord(&KeyChord::new("Z")), Some(Action::Zoom100));
    }

    #[test]
    fn config_round_trip_and_reset_work() {
        let mut cfg = AppConfig::default();
        assert!(cfg.gallery_overflow);
        cfg.gallery_overflow = false;
        cfg.keybinds.insert(Action::RotateCw, KeyChord::new("K"));
        cfg.single_instance = true;
        let json = serde_json::to_string_pretty(&cfg).unwrap();
        let mut parsed: AppConfig = serde_json::from_str(&json).unwrap();
        assert!(parsed.single_instance);
        assert!(!parsed.gallery_overflow);
        assert_eq!(parsed.keybinds[&Action::RotateCw], KeyChord::new("K"));

        parsed.reset_keybinds();
        assert_eq!(parsed.keybinds[&Action::RotateCw], KeyChord::new("E"));
    }

    #[test]
    fn legacy_config_defaults_gallery_overflow_to_true() {
        let parsed: AppConfig = serde_json::from_str("{}").unwrap();
        assert!(parsed.gallery_overflow);
        assert_eq!(parsed.window_width, 1280);
        assert_eq!(parsed.window_height, 820);
        assert_eq!(parsed.slideshow_interval_ms, 3000);
        assert!(!parsed.auto_advance_on_rate);
    }

    #[test]
    fn titlebar_toggle_keeps_position_and_drag_reorders_cleanly() {
        let mut cfg = AppConfig::default();
        let zoom_idx = cfg
            .titlebar_field_order
            .iter()
            .position(|&f| f == TitlebarField::Zoom)
            .unwrap();
        assert_eq!(zoom_idx, 2);

        // Unchecking Zoom keeps it at index 2 in titlebar_field_order!
        cfg.toggle_titlebar_field(TitlebarField::Zoom);
        assert_eq!(cfg.titlebar_field_order[2], TitlebarField::Zoom);
        assert!(!cfg.titlebar_fields.contains(&TitlebarField::Zoom));

        // Re-checking Zoom restores it right back at index 2 in titlebar_fields!
        cfg.toggle_titlebar_field(TitlebarField::Zoom);
        assert_eq!(cfg.titlebar_fields[2], TitlebarField::Zoom);

        // Dragging Zoom (index 2) to the very top (gap 0)
        assert!(cfg.move_titlebar_field(2, 0));
        assert_eq!(cfg.titlebar_field_order[0], TitlebarField::Zoom);
        assert_eq!(cfg.titlebar_fields[0], TitlebarField::Zoom);
    }
}
