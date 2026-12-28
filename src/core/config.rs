use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// A config file exists but could not be read, so the settings in memory are not the user's.
static CONFIG_UNREAD: AtomicBool = AtomicBool::new(false);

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

/// Customizable buttons in the top toolbar (`Menu` is always kept visible so Settings stay reachable).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ToolbarItem {
    Prev,
    Next,
    RotateCcw,
    RotateCw,
    FlipH,
    FlipV,
    Fit,
    Zoom100,
    Checkerboard,
    RawDemosaic,
    Gallery,
    Filter,
    Sort,
    Overview,
    Reveal,
    OpenFile,
}

impl ToolbarItem {
    pub const ALL: [Self; 16] = [
        Self::Prev,
        Self::Next,
        Self::RotateCcw,
        Self::RotateCw,
        Self::FlipH,
        Self::FlipV,
        Self::Fit,
        Self::Zoom100,
        Self::Checkerboard,
        Self::RawDemosaic,
        Self::Gallery,
        Self::Filter,
        Self::Sort,
        Self::Overview,
        Self::Reveal,
        Self::OpenFile,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Prev => "Previous Image",
            Self::Next => "Next Image",
            Self::RotateCcw => "Rotate Left 90°",
            Self::RotateCw => "Rotate Right 90°",
            Self::FlipH => "Flip Horizontal",
            Self::FlipV => "Flip Vertical",
            Self::Fit => "Fit to Window",
            Self::Zoom100 => "Actual Size (100%)",
            Self::Checkerboard => "Checkerboard",
            Self::RawDemosaic => "RAW Demosaic",
            Self::Gallery => "Gallery Strip",
            Self::Filter => "Filter Gallery",
            Self::Sort => "Sort Gallery",
            Self::Overview => "Folder Overview",
            Self::Reveal => "Reveal in File Manager",
            Self::OpenFile => "Open File",
        }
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
    ToggleToolbar,
    ToggleSearch,
    ToggleFilterMenu,
    ClearFilters,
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
    // Keep new actions last: `action_for_chord` returns the first match in this order, so a chord
    // the user already assigned wins over the default of an action added later.
    #[serde(alias = "CycleSort")]
    ToggleSortMenu,
    ReverseSort,
    ToggleOverview,
    MoveToFolder,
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
            Self::ToggleToolbar => "Show / Hide Top Toolbar",
            Self::ToggleSearch => "Search Files in Folder",
            Self::ToggleFilterMenu => "Toggle Filter Dropdown",
            Self::ClearFilters => "Clear All Filters",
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
            Self::ToggleSortMenu => "Toggle Sort Dropdown",
            Self::ReverseSort => "Reverse Sort Order",
            Self::ToggleOverview => "Toggle Folder Overview",
            Self::MoveToFolder => "Move to Folder",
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

    pub fn ctrl_shift(key: &str) -> Self {
        Self {
            ctrl: true,
            shift: true,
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
    #[serde(alias = "Disabled", alias = "Off")]
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum WheelBehavior {
    #[default]
    Zoom,
    Navigate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TrackpadZoomModifier {
    #[default]
    Ctrl,
    Alt,
    Shift,
}

impl TrackpadZoomModifier {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ctrl => "Ctrl",
            Self::Alt => "Alt",
            Self::Shift => "Shift",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SortKey {
    #[default]
    Name,
    DateModified,
    Size,
}

impl SortKey {
    pub const ALL: [Self; 3] = [Self::Name, Self::DateModified, Self::Size];

    pub fn label(self) -> &'static str {
        match self {
            Self::Name => "Name",
            Self::DateModified => "Date modified",
            Self::Size => "Size",
        }
    }

    pub fn direction_label(self, descending: bool) -> &'static str {
        match (self, descending) {
            (Self::Name, false) => "A–Z",
            (Self::Name, true) => "Z–A",
            (Self::DateModified, false) => "Oldest first",
            (Self::DateModified, true) => "Newest first",
            (Self::Size, false) => "Smallest first",
            (Self::Size, true) => "Largest first",
        }
    }
}

/// Folder sort order: key plus direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SortOrder {
    pub key: SortKey,
    pub descending: bool,
}

impl SortOrder {
    pub fn label(self) -> &'static str {
        match (self.key, self.descending) {
            (SortKey::Name, false) => "Name (A–Z)",
            (SortKey::Name, true) => "Name (Z–A)",
            (SortKey::DateModified, false) => "Date modified (oldest first)",
            (SortKey::DateModified, true) => "Date modified (newest first)",
            (SortKey::Size, false) => "Size (smallest first)",
            (SortKey::Size, true) => "Size (largest first)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CanvasBackground {
    PureBlack,
    #[default]
    Dark,
    NeutralGray,
    MidGray,
}

impl CanvasBackground {
    pub const ALL: [Self; 4] = [
        Self::PureBlack,
        Self::Dark,
        Self::NeutralGray,
        Self::MidGray,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::PureBlack => "Pure Black",
            Self::Dark => "Dark",
            Self::NeutralGray => "Neutral Gray",
            Self::MidGray => "Mid Gray",
        }
    }

    pub fn rgba(self) -> [f32; 4] {
        match self {
            Self::PureBlack => [0.0, 0.0, 0.0, 1.0],
            Self::Dark => [0.118, 0.120, 0.135, 1.0],
            Self::NeutralGray => [0.22, 0.22, 0.23, 1.0],
            Self::MidGray => [0.46, 0.46, 0.46, 1.0],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AccentColor {
    #[default]
    Blue,
    Emerald,
    Amber,
    Violet,
    Rose,
}

impl AccentColor {
    pub const ALL: [Self; 5] = [
        Self::Blue,
        Self::Emerald,
        Self::Amber,
        Self::Violet,
        Self::Rose,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Blue => "Blue",
            Self::Emerald => "Emerald",
            Self::Amber => "Amber",
            Self::Violet => "Violet",
            Self::Rose => "Rose",
        }
    }

    pub fn fill_rgba(self) -> [f32; 4] {
        match self {
            Self::Blue => [0.14, 0.33, 0.52, 0.85],
            Self::Emerald => [0.11, 0.39, 0.28, 0.85],
            Self::Amber => [0.46, 0.32, 0.10, 0.85],
            Self::Violet => [0.30, 0.20, 0.50, 0.85],
            Self::Rose => [0.48, 0.16, 0.26, 0.85],
        }
    }

    pub fn border_rgba(self) -> [f32; 4] {
        match self {
            Self::Blue => [0.28, 0.58, 0.88, 1.0],
            Self::Emerald => [0.22, 0.76, 0.50, 1.0],
            Self::Amber => [0.92, 0.66, 0.20, 1.0],
            Self::Violet => [0.62, 0.44, 0.94, 1.0],
            Self::Rose => [0.92, 0.34, 0.48, 1.0],
        }
    }
}

pub fn default_rustyfiles_path() -> String {
    #[cfg(windows)]
    {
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
    #[cfg(not(windows))]
    {
        String::new()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub single_instance: bool,
    pub gallery_visible: bool,
    pub gallery_overflow: bool,
    pub toolbar_visible: bool,
    pub hidden_toolbar_items: Vec<ToolbarItem>,
    pub checkerboard_transparency: bool,
    pub gallery_accepted_border: bool,
    pub gallery_rejected_dim: bool,
    pub gallery_flag_dots: bool,
    pub gallery_star_badges: bool,
    pub gallery_filenames: bool,
    pub gallery_thumbnail_fill: bool,
    /// Card size step of the folder overview (index into `OVERVIEW_CARD_WIDTHS`).
    pub overview_card_size: u8,
    pub show_toasts: bool,
    pub canvas_background: CanvasBackground,
    pub accent_color: AccentColor,
    pub enable_xmp_sidecars: bool,
    pub preserve_mtime_on_rate: bool,
    pub auto_advance_on_rate: bool,
    pub double_click_action: DoubleClickAction,
    pub wheel_behavior: WheelBehavior,
    pub trackpad_pan: bool,
    pub trackpad_zoom_modifier: TrackpadZoomModifier,
    pub slideshow_interval_ms: u32,
    pub sort_key: SortKey,
    pub sort_descending: bool,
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
            hidden_toolbar_items: Vec::new(),
            checkerboard_transparency: true,
            gallery_accepted_border: true,
            gallery_rejected_dim: true,
            gallery_flag_dots: true,
            gallery_star_badges: true,
            gallery_filenames: true,
            gallery_thumbnail_fill: false,
            overview_card_size: 1,
            show_toasts: true,
            canvas_background: CanvasBackground::Dark,
            accent_color: AccentColor::Blue,
            enable_xmp_sidecars: false,
            preserve_mtime_on_rate: true,
            auto_advance_on_rate: false,
            double_click_action: DoubleClickAction::ToggleFullscreen,
            wheel_behavior: WheelBehavior::Zoom,
            trackpad_pan: true,
            trackpad_zoom_modifier: TrackpadZoomModifier::Ctrl,
            slideshow_interval_ms: 3000,
            sort_key: SortKey::Name,
            sort_descending: false,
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
    map.insert(Action::ToggleToolbar, KeyChord::ctrl("T"));
    map.insert(Action::ToggleSearch, KeyChord::ctrl("F"));
    map.insert(Action::ToggleFilterMenu, KeyChord::ctrl_shift("F"));
    map.insert(Action::ClearFilters, KeyChord::ctrl_shift("X"));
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
    map.insert(Action::ToggleSortMenu, KeyChord::new("O"));
    map.insert(
        Action::ReverseSort,
        KeyChord {
            ctrl: false,
            shift: true,
            alt: false,
            key: "O".to_string(),
        },
    );
    map.insert(
        Action::ToggleOverview,
        KeyChord {
            ctrl: false,
            shift: true,
            alt: false,
            key: "G".to_string(),
        },
    );
    map.insert(Action::MoveToFolder, KeyChord::new("M"));
    map
}

impl AppConfig {
    pub fn sort_order(&self) -> SortOrder {
        SortOrder {
            key: self.sort_key,
            descending: self.sort_descending,
        }
    }

    pub fn reset_keybinds(&mut self) {
        self.keybinds = default_keybinds();
    }

    pub fn is_toolbar_item_visible(&self, item: ToolbarItem) -> bool {
        !self.hidden_toolbar_items.contains(&item)
    }

    pub fn toggle_toolbar_item(&mut self, item: ToolbarItem) {
        if let Some(pos) = self.hidden_toolbar_items.iter().position(|&x| x == item) {
            self.hidden_toolbar_items.remove(pos);
        } else {
            self.hidden_toolbar_items.push(item);
        }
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
        // Numpad digits act like the top-row digits (star ratings by default).
        if let Some(digit) = chord.key.strip_prefix("Numpad")
            && digit.len() == 1
            && digit.as_bytes()[0].is_ascii_digit()
        {
            return self.action_for_chord(&KeyChord {
                key: digit.to_string(),
                ..chord.clone()
            });
        }
        None
    }

    pub fn default_config_path() -> Option<PathBuf> {
        #[cfg(windows)]
        {
            std::env::var_os("APPDATA")
                .map(|dir| PathBuf::from(dir).join("imgview").join("config.json"))
        }
        #[cfg(not(windows))]
        {
            if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME")
                && !xdg.is_empty()
            {
                return Some(PathBuf::from(xdg).join("imgview").join("config.json"));
            }
            std::env::var_os("HOME")
                .map(|home| PathBuf::from(home).join(".config").join("imgview").join("config.json"))
        }
    }

    fn apply_post_load_fixups(&mut self) {
        for (action, chord) in default_keybinds() {
            self.keybinds.entry(action).or_insert(chord);
        }
        if self.rustyfiles_path.is_empty() {
            self.rustyfiles_path = default_rustyfiles_path();
        }
        let mut dedup_hidden = Vec::with_capacity(self.hidden_toolbar_items.len());
        for &item in &self.hidden_toolbar_items {
            if !dedup_hidden.contains(&item) {
                dedup_hidden.push(item);
            }
        }
        self.hidden_toolbar_items = dedup_hidden;
        self.normalize_titlebar_order();
    }

    /// Parses a JSON config string resiliently:
    /// - Strips UTF-8 BOM if present.
    /// - Fast-paths full `AppConfig` deserialization.
    /// - If any individual field, enum variant, titlebar entry, or keybind fails to deserialize
    ///   (for example after an upgrade that renamed/removed a variant), merges every valid field
    ///   individually onto `AppConfig::default()` so no valid user settings are ever lost.
    pub fn parse_resilient(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim_start_matches('\u{feff}');
        if let Ok(mut cfg) = serde_json::from_str::<Self>(trimmed) {
            cfg.apply_post_load_fixups();
            return Ok(cfg);
        }

        let value: serde_json::Value =
            serde_json::from_str(trimmed).map_err(|e| format!("Invalid config JSON: {e}"))?;
        let Some(map) = value.as_object() else {
            return Err("Invalid config JSON: root value must be an object".to_string());
        };

        // Merge field by field onto the defaults. Driven by the serialized schema rather than a
        // hand-written list, so newly added settings are covered automatically.
        let mut merged = serde_json::to_value(Self::default())
            .map_err(|e| format!("Failed to build default config: {e}"))?;
        for (key, val) in map {
            let Some(previous) = merged.get(key).cloned() else {
                continue; // not a known setting
            };
            merged[key.as_str()] = val.clone();
            if serde_json::from_value::<Self>(merged.clone()).is_err() {
                merged[key.as_str()] = previous;
            }
        }
        let mut cfg: Self =
            serde_json::from_value(merged).map_err(|e| format!("Invalid config: {e}"))?;

        if let Some(arr) = map.get("hidden_toolbar_items").and_then(|v| v.as_array()) {
            cfg.hidden_toolbar_items = arr
                .iter()
                .filter_map(|v| serde_json::from_value::<ToolbarItem>(v.clone()).ok())
                .collect();
        }
        if let Some(arr) = map.get("titlebar_fields").and_then(|v| v.as_array()) {
            cfg.titlebar_fields = arr
                .iter()
                .filter_map(|v| serde_json::from_value::<TitlebarField>(v.clone()).ok())
                .collect();
        }
        if let Some(arr) = map.get("titlebar_field_order").and_then(|v| v.as_array()) {
            cfg.titlebar_field_order = arr
                .iter()
                .filter_map(|v| serde_json::from_value::<TitlebarField>(v.clone()).ok())
                .collect();
        }
        if let Some(obj) = map.get("keybinds").and_then(|v| v.as_object()) {
            let mut parsed_binds = BTreeMap::new();
            for (k, v) in obj {
                if let (Ok(action), Ok(chord)) = (
                    serde_json::from_value::<Action>(serde_json::Value::String(k.clone())),
                    serde_json::from_value::<KeyChord>(v.clone()),
                ) {
                    parsed_binds.insert(action, chord);
                }
            }
            if !parsed_binds.is_empty() {
                cfg.keybinds = parsed_binds;
            }
        }

        cfg.apply_post_load_fixups();
        Ok(cfg)
    }

    /// Reads the config, or `None` if it can't be read or parsed right now.
    pub fn try_load(path: &Path) -> Option<Self> {
        Self::parse_resilient(&fs::read_to_string(path).ok()?).ok()
    }

    pub fn load_or_default(path: &Path) -> Self {
        let mut read = fs::read_to_string(path);
        for _ in 0..5 {
            // Another instance or a backup program may be busy with it for a moment.
            if !read.as_ref().is_err_and(|e| e.kind() != std::io::ErrorKind::NotFound) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            read = fs::read_to_string(path);
        }
        let raw = match read {
            Ok(raw) => raw,
            Err(e) => {
                // The settings exist but can't be read. Saving later must not replace them with
                // these defaults without keeping a copy.
                if e.kind() != std::io::ErrorKind::NotFound {
                    CONFIG_UNREAD.store(true, Ordering::Relaxed);
                }
                return Self::default();
            }
        };
        match Self::parse_resilient(&raw) {
            Ok(cfg) => cfg,
            Err(_) => {
                // Preserve the unreadable file so we never silently destroy user data.
                let backup = path.with_extension("json.corrupt.bak");
                let _ = fs::copy(path, backup);
                Self::default()
            }
        }
    }

    pub fn save_to_path(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        if CONFIG_UNREAD.load(Ordering::Relaxed) {
            if path.exists() {
                fs::copy(path, path.with_extension("json.unread.bak"))?;
            }
            CONFIG_UNREAD.store(false, Ordering::Relaxed);
        }
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("config.json");
        let tmp_path = path.with_file_name(format!("{file_name}.{}.tmp", std::process::id()));
        // Flush before the rename, or a power cut can leave an empty config behind.
        let written = fs::File::create(&tmp_path)
            .and_then(|mut f| f.write_all(json.as_bytes()).and_then(|()| f.sync_all()));
        if let Err(err) = written.and_then(|()| fs::rename(&tmp_path, path)) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
        Ok(())
    }

    /// Loads an existing config file with resilient migration and atomically writes the
    /// upgraded schema back to disk. Returns `Ok(false)` if no config file exists yet.
    pub fn migrate_config_file(path: &Path) -> Result<bool, String> {
        if !path.is_file() {
            return Ok(false);
        }
        let raw = fs::read_to_string(path).map_err(|e| format!("Failed to read config: {e}"))?;
        let cfg = Self::parse_resilient(&raw)?;
        cfg.save_to_path(path)
            .map_err(|e| format!("Failed to save migrated config: {e}"))?;
        Ok(true)
    }

    pub fn import_from_path(path: &Path) -> Result<Self, String> {
        let raw = fs::read_to_string(path).map_err(|e| format!("Failed to read config: {e}"))?;
        Self::parse_resilient(&raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sort_shortcut_saved_under_its_old_name_is_kept() {
        let action: Action = serde_json::from_str("\"CycleSort\"").unwrap();
        assert_eq!(action, Action::ToggleSortMenu);
    }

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

    #[test]
    fn double_click_action_none_round_trips_and_aliases() {
        let mut cfg = AppConfig::default();
        cfg.double_click_action = DoubleClickAction::None;
        let json = serde_json::to_string_pretty(&cfg).unwrap();
        let parsed = AppConfig::parse_resilient(&json).unwrap();
        assert_eq!(parsed.double_click_action, DoubleClickAction::None);

        let from_alias =
            AppConfig::parse_resilient(r#"{"double_click_action": "Disabled"}"#).unwrap();
        assert_eq!(from_alias.double_click_action, DoubleClickAction::None);
    }

    #[test]
    fn resilient_parse_preserves_valid_settings_across_schema_changes_and_bom() {
        let raw = "\u{feff}{\
            \"single_instance\": true,\
            \"gallery_overflow\": false,\
            \"double_click_action\": \"UnknownFutureVariant\",\
            \"titlebar_fields\": [\"Filename\", \"RemovedLegacyField\", \"Zoom\"],\
            \"keybinds\": {\
                \"RotateCw\": {\"ctrl\": false, \"shift\": false, \"alt\": false, \"key\": \"K\"},\
                \"RemovedLegacyAction\": {\"ctrl\": false, \"shift\": false, \"alt\": false, \"key\": \"X\"}\
            }\
        }";
        let parsed = AppConfig::parse_resilient(raw).unwrap();
        assert!(parsed.single_instance);
        assert!(!parsed.gallery_overflow);
        // Invalid enum falls back to default while all other settings survive.
        assert_eq!(parsed.double_click_action, DoubleClickAction::ToggleFullscreen);
        assert_eq!(parsed.titlebar_fields, vec![TitlebarField::Filename, TitlebarField::Zoom]);
        assert_eq!(parsed.keybinds[&Action::RotateCw], KeyChord::new("K"));
        // Missing default keybinds are still backfilled.
        assert_eq!(parsed.keybinds[&Action::ToggleFullscreen], KeyChord::new("F11"));
    }

    #[test]
    fn one_bad_field_never_resets_any_other_setting() {
        let custom = AppConfig {
            gallery_accepted_border: false,
            gallery_rejected_dim: false,
            gallery_flag_dots: false,
            gallery_star_badges: false,
            gallery_filenames: false,
            gallery_thumbnail_fill: true,
            overview_card_size: 3,
            show_toasts: false,
            canvas_background: CanvasBackground::MidGray,
            accent_color: AccentColor::Rose,
            sort_key: SortKey::Size,
            sort_descending: true,
            slideshow_interval_ms: 7000,
            ..AppConfig::default()
        };
        let mut value = serde_json::to_value(&custom).unwrap();
        value["wheel_behavior"] = "NotAVariant".into();
        let parsed = AppConfig::parse_resilient(&value.to_string()).unwrap();
        let mut expected = serde_json::to_value(&custom).unwrap();
        expected["wheel_behavior"] = "Zoom".into();
        assert_eq!(serde_json::to_value(&parsed).unwrap(), expected);
    }

    #[test]
    fn numpad_digits_rate_like_top_row_digits() {
        let cfg = AppConfig::default();
        assert_eq!(cfg.action_for_chord(&KeyChord::new("Numpad3")), Some(Action::Rate3));
        assert_eq!(cfg.action_for_chord(&KeyChord::new("Numpad0")), Some(Action::ClearRating));
        assert_eq!(cfg.action_for_chord(&KeyChord::new("Numpad9")), None);
    }

    #[test]
    fn migrate_config_file_preserves_settings_atomically() {
        let dir = std::env::temp_dir().join(format!("imgview_cfg_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");

        fs::write(&path, r#"{"single_instance": true, "double_click_action": "None"}"#).unwrap();
        assert!(AppConfig::migrate_config_file(&path).unwrap());

        let reloaded = AppConfig::load_or_default(&path);
        assert!(reloaded.single_instance);
        assert_eq!(reloaded.double_click_action, DoubleClickAction::None);
        assert_eq!(reloaded.keybinds[&Action::ToggleFullscreen], KeyChord::new("F11"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn trackpad_config_defaults_round_trip_and_resilient_fallback() {
        let defaults = AppConfig::default();
        assert!(defaults.trackpad_pan);
        assert_eq!(defaults.trackpad_zoom_modifier, TrackpadZoomModifier::Ctrl);

        let mut custom = defaults.clone();
        custom.trackpad_pan = false;
        custom.trackpad_zoom_modifier = TrackpadZoomModifier::Shift;
        let json = serde_json::to_string_pretty(&custom).unwrap();
        let parsed = AppConfig::parse_resilient(&json).unwrap();
        assert!(!parsed.trackpad_pan);
        assert_eq!(parsed.trackpad_zoom_modifier, TrackpadZoomModifier::Shift);

        let fallback = AppConfig::parse_resilient(
            r#"{"trackpad_pan": false, "trackpad_zoom_modifier": "UnknownMod"}"#,
        )
        .unwrap();
        assert!(!fallback.trackpad_pan);
        assert_eq!(fallback.trackpad_zoom_modifier, TrackpadZoomModifier::Ctrl);
    }

    #[test]
    fn hidden_toolbar_items_toggle_round_trip_and_resilient_parse() {
        let mut cfg = AppConfig::default();
        assert!(cfg.is_toolbar_item_visible(ToolbarItem::FlipH));
        cfg.toggle_toolbar_item(ToolbarItem::FlipH);
        cfg.toggle_toolbar_item(ToolbarItem::Reveal);
        assert!(!cfg.is_toolbar_item_visible(ToolbarItem::FlipH));
        assert!(!cfg.is_toolbar_item_visible(ToolbarItem::Reveal));

        let json = serde_json::to_string_pretty(&cfg).unwrap();
        let parsed = AppConfig::parse_resilient(&json).unwrap();
        assert_eq!(parsed.hidden_toolbar_items, vec![ToolbarItem::FlipH, ToolbarItem::Reveal]);

        // Toggle back restores visibility.
        let mut toggled = parsed;
        toggled.toggle_toolbar_item(ToolbarItem::FlipH);
        assert!(toggled.is_toolbar_item_visible(ToolbarItem::FlipH));
        assert!(!toggled.is_toolbar_item_visible(ToolbarItem::Reveal));

        // Unknown future/removed toolbar items are ignored without losing valid ones.
        let resilient = AppConfig::parse_resilient(
            r#"{"hidden_toolbar_items": ["FlipV", "FutureRemovedButton", "FlipV", "OpenFile"]}"#,
        )
        .unwrap();
        assert_eq!(
            resilient.hidden_toolbar_items,
            vec![ToolbarItem::FlipV, ToolbarItem::OpenFile]
        );
    }
}
