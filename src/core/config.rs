use crate::core::export::ExportOptions;
use crate::core::fit::LongNames;
use crate::core::library_folders::{merge_changes, LibraryFolders};
use crate::core::menu::{MenuItem, HIDDEN_BY_DEFAULT};
use crate::core::theme::{CustomColor, InterfaceTheme};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// A config file exists but could not be read, so the settings in memory are not the user's.
static CONFIG_UNREAD: AtomicBool = AtomicBool::new(false);

pub const PANEL_MIN_W: f32 = 180.0;
pub const PANEL_MAX_W: f32 = 480.0;
pub const GRID_MIN_W: f32 = 380.0;

/// Side of the window a dockable panel sits on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PanelSide {
    Left,
    Right,
}

/// Dockable side panels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PanelId {
    Folders,
    Browse,
    Properties,
}

impl PanelId {
    pub const ALL: [Self; 3] = [Self::Folders, Self::Browse, Self::Properties];

    pub fn label(self) -> &'static str {
        match self {
            Self::Folders => "Folders",
            Self::Browse => "Browse",
            Self::Properties => "Properties",
        }
    }

    pub fn default_side(self) -> PanelSide {
        match self {
            Self::Folders | Self::Browse => PanelSide::Left,
            Self::Properties => PanelSide::Right,
        }
    }

    pub fn default_width(self) -> f32 {
        match self {
            Self::Folders => 236.0,
            Self::Browse => 244.0,
            Self::Properties => 280.0,
        }
    }

    pub fn default_shown(self) -> bool {
        !matches!(self, Self::Browse)
    }
}

/// Saved placement and visibility of one dockable panel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PanelSlot {
    pub id: PanelId,
    pub side: PanelSide,
    pub width: f32,
    pub shown: bool,
}

impl PanelSlot {
    pub fn default_for(id: PanelId) -> Self {
        Self { id, side: id.default_side(), width: id.default_width(), shown: id.default_shown() }
    }
}

pub fn default_panels() -> Vec<PanelSlot> {
    PanelId::ALL.into_iter().map(PanelSlot::default_for).collect()
}

pub fn normalize_panels(panels: &mut Vec<PanelSlot>) {
    let mut kept: Vec<PanelSlot> = Vec::with_capacity(PanelId::ALL.len());
    for mut slot in panels.drain(..) {
        if kept.iter().any(|s| s.id == slot.id) {
            continue;
        }
        slot.width = if slot.width.is_finite() {
            slot.width.clamp(PANEL_MIN_W, PANEL_MAX_W)
        } else {
            slot.id.default_width()
        };
        kept.push(slot);
    }
    for id in PanelId::ALL {
        if !kept.iter().any(|s| s.id == id) {
            kept.push(PanelSlot::default_for(id));
        }
    }
    *panels = kept;
}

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
    Browse,
    Filter,
    Sort,
    Overview,
    Library,
    Reveal,
    OpenFile,
}

impl ToolbarItem {
    pub const ALL: [Self; 18] = [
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
        Self::Browse,
        Self::Filter,
        Self::Sort,
        Self::Overview,
        Self::Library,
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
            Self::Browse => "Browse Tags, Dates and Cameras",
            Self::Filter => "Filter Gallery",
            Self::Sort => "Sort Gallery",
            Self::Overview => "Folder Overview",
            Self::Library => "Library",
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
    ToggleBrowse,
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
    ToggleLibrary,
    MoveToFolder,
    EditTags,
    LabelRed,
    LabelYellow,
    LabelGreen,
    LabelBlue,
    LabelPurple,
    TogglePairs,
    RenameFiles,
    FindIdentical,
    FindSimilar,
    SelectExtraCopies,
    Compare,
    Export,
    AddToAlbum,
    ImportPhotos,
    ToggleBursts,
    ToggleStack,
    SaveRotations,
    ToggleShowRejected,
    ToggleFoldersPanel,
    ToggleAllPanels,
    TogglePropertiesPanel,
    NextFolder,
    PrevFolder,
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
            Self::RotateCcw => "Rotate Left 90°",
            Self::RotateCw => "Rotate Right 90°",
            Self::FlipHorizontal => "Flip Horizontal",
            Self::FlipVertical => "Flip Vertical",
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
            Self::ToggleBrowse => "Browse Tags, Dates and Cameras",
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
            Self::ToggleLibrary => "Toggle Library",
            Self::MoveToFolder => "Move to Folder",
            Self::EditTags => "Edit Tags",
            Self::LabelRed => "Label Red",
            Self::LabelYellow => "Label Yellow",
            Self::LabelGreen => "Label Green",
            Self::LabelBlue => "Label Blue",
            Self::LabelPurple => "Label Purple",
            Self::TogglePairs => "Combine RAW+JPEG Pairs",
            Self::RenameFiles => "Rename Files",
            Self::FindIdentical => "Find Identical Files",
            Self::Compare => "Compare Side by Side",
            Self::Export => "Export Images",
            Self::FindSimilar => "Find Similar Images",
            Self::SelectExtraCopies => "Select Extra Copies",
            Self::AddToAlbum => "Add to Album",
            Self::ImportPhotos => "Import from Memory Card",
            Self::ToggleBursts => "Stack Bursts (Library)",
            Self::ToggleStack => "Open / Close Burst Stack",
            Self::SaveRotations => "Save Rotations into the Files",
            Self::ToggleShowRejected => "Show Rejected",
            Self::ToggleFoldersPanel => "Folders Panel",
            Self::ToggleAllPanels => "Hide/Show Panels",
            Self::TogglePropertiesPanel => "Properties Panel",
            Self::NextFolder => "Next Folder / Settings Category",
            Self::PrevFolder => "Previous Folder / Settings Category",
        }
    }
}

impl Action {
    /// Sections of the shortcut settings.
    pub const GROUPS: [&'static str; 5] =
        ["Browsing", "Image", "Rating and tags", "Files", "Views and window"];

    pub fn group(self) -> &'static str {
        use Action::*;
        match self {
            NextImage | PrevImage | FirstImage | LastImage | StepBackBatch | StepForwardBatch
            | NextFolder | PrevFolder
            | ToggleSearch | ToggleBrowse | ToggleFilterMenu | ClearFilters | ToggleSortMenu | ReverseSort
            | TogglePairs | ToggleBursts | ToggleStack | FindIdentical | FindSimilar | SelectExtraCopies
            | ToggleShowRejected => Self::GROUPS[0],
            ZoomFit | Zoom100 | ZoomIn | ZoomOut | RotateCcw | RotateCw | FlipHorizontal
            | FlipVertical | SaveRotations | ToggleRawDemosaic | ToggleCheckerboard | ToggleInfoHud
            | ToggleSlideshow | TogglePlayPause => Self::GROUPS[1],
            Rate1 | Rate2 | Rate3 | Rate4 | Rate5 | ClearRating | ToggleAccept | ToggleReject
            | EditTags | AddToAlbum | LabelRed | LabelYellow | LabelGreen | LabelBlue | LabelPurple
            | UndoMetadata => Self::GROUPS[2],
            CopyImage | CopyPath | DeleteToRecycleBin | FileProperties | RevealInExplorer
            | OpenFile | MoveToFolder | RenameFiles | Export | ImportPhotos => Self::GROUPS[3],
            ToggleGallery | ToggleToolbar | ToggleOverview | ToggleLibrary | ToggleFoldersPanel
            | TogglePropertiesPanel | ToggleAllPanels | Compare | ToggleFullscreen
            | ToggleAlwaysOnTop | OpenSettings | CloseWindow => Self::GROUPS[4],
        }
    }

    /// Whether this action behaves the same when a grid (Overview / Library) is open as it does
    /// in the top-level action handler, rather than being handled or ignored as a single-image action.
    pub fn runs_directly_in_overview(self) -> bool {
        use Action::*;
        matches!(
            self,
            ToggleOverview
                | ToggleLibrary
                | ToggleFoldersPanel
                | TogglePropertiesPanel
                | ToggleAllPanels
                | NextFolder
                | PrevFolder
                | Compare
                | MoveToFolder
                | EditTags
                | AddToAlbum
                | TogglePairs
                | ToggleBursts
                | ToggleStack
                | ToggleShowRejected
                | RenameFiles
                | Export
                | ImportPhotos
                | FindIdentical
                | FindSimilar
                | SelectExtraCopies
                | ToggleToolbar
                | ToggleSearch
                | ToggleBrowse
                | ToggleFilterMenu
                | ClearFilters
                | ToggleSortMenu
                | ReverseSort
                | ToggleFullscreen
                | ToggleAlwaysOnTop
                | OpenFile
                | OpenSettings
                | SaveRotations
                | CloseWindow
        )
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

    pub fn shift(key: &str) -> Self {
        Self {
            ctrl: false,
            shift: true,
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

    pub fn none() -> Self {
        Self {
            ctrl: false,
            shift: false,
            alt: false,
            key: String::new(),
        }
    }

    pub fn is_none(&self) -> bool {
        self.key.is_empty()
    }

    pub fn display(&self) -> String {
        if self.is_none() {
            return String::new();
        }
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

/// Where Esc leads once there is no menu, selection or fullscreen left to close.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum EscapeKey {
    /// From an image to the grid it was opened from, and from a grid to the image before it.
    #[default]
    StepBack,
    /// From a grid to the image.
    ToImage,
    Off,
}

/// Which click on a tag, a filter or a folder excludes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ExcludeClick {
    #[default]
    Alt,
    Ctrl,
    Shift,
    Middle,
}

impl ExcludeClick {
    pub fn label(self) -> &'static str {
        match self {
            Self::Alt => "Alt+click",
            Self::Ctrl => "Ctrl+click",
            Self::Shift => "Shift+click",
            Self::Middle => "Middle click",
        }
    }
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
    DateTaken,
    DateModified,
    Size,
    Rating,
}

impl SortKey {
    pub const ALL: [Self; 5] =
        [Self::Name, Self::DateTaken, Self::DateModified, Self::Size, Self::Rating];

    pub fn label(self) -> &'static str {
        match self {
            Self::Name => "Name",
            Self::DateTaken => "Date taken",
            Self::DateModified => "Date modified",
            Self::Size => "Size",
            Self::Rating => "Rating",
        }
    }

    pub fn direction_label(self, descending: bool) -> &'static str {
        match (self, descending) {
            (Self::Name, false) => "A–Z",
            (Self::Name, true) => "Z–A",
            (Self::DateTaken | Self::DateModified, false) => "Oldest first",
            (Self::DateTaken | Self::DateModified, true) => "Newest first",
            (Self::Size, false) => "Smallest first",
            (Self::Size, true) => "Largest first",
            (Self::Rating, false) => "Lowest first",
            (Self::Rating, true) => "Highest first",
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
            (SortKey::DateTaken, false) => "Date taken (oldest first)",
            (SortKey::DateTaken, true) => "Date taken (newest first)",
            (SortKey::DateModified, false) => "Date modified (oldest first)",
            (SortKey::DateModified, true) => "Date modified (newest first)",
            (SortKey::Size, false) => "Size (smallest first)",
            (SortKey::Size, true) => "Size (largest first)",
            (SortKey::Rating, false) => "Rating (lowest first)",
            (SortKey::Rating, true) => "Rating (highest first)",
        }
    }
}

/// Headings in the grids while they are sorted by date.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DateHeadings {
    Off,
    #[default]
    Day,
    Month,
}

/// Which grids list videos.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ShowVideos {
    Off,
    #[default]
    Library,
    Everywhere,
}

/// When the folders in the sidebar of the library have a button to remove them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum RemoveButton {
    Always,
    #[default]
    Hover,
    Off,
}

/// Which of the two grids are offered. The shortcut of the other one opens the one that is left.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum GridViews {
    #[default]
    Both,
    OverviewOnly,
    LibraryOnly,
}

impl GridViews {
    pub fn has_overview(self) -> bool {
        self != Self::LibraryOnly
    }

    pub fn has_library(self) -> bool {
        self != Self::OverviewOnly
    }
}

/// What the window shows first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum StartView {
    #[default]
    Image,
    Overview,
    Library,
}

impl StartView {
    pub fn background_view(self) -> BackgroundView {
        match self {
            Self::Image => BackgroundView::Viewing,
            Self::Overview => BackgroundView::Overview,
            Self::Library => BackgroundView::Library,
        }
    }
}

/// Which view a canvas background belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BackgroundView {
    #[default]
    Viewing,
    Overview,
    Library,
}

impl BackgroundView {
    pub const ALL: [Self; 3] = [Self::Viewing, Self::Overview, Self::Library];

    pub fn label(self) -> &'static str {
        match self {
            Self::Viewing => "Viewing",
            Self::Overview => "Folder overview",
            Self::Library => "Library",
        }
    }

    pub fn index(self) -> usize {
        match self {
            Self::Viewing => 0,
            Self::Overview => 1,
            Self::Library => 2,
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
    LightGray,
    White,
    Paper,
    Slate,
    Midnight,
    Forest,
    Burgundy,
    Aubergine,
    Espresso,
    /// Dark shade derived from the current accent colour.
    Accent,
    /// View's custom background colour.
    Custom,
}

impl CanvasBackground {
    pub const ALL: [Self; 15] = [
        Self::PureBlack,
        Self::Dark,
        Self::NeutralGray,
        Self::MidGray,
        Self::LightGray,
        Self::White,
        Self::Paper,
        Self::Slate,
        Self::Midnight,
        Self::Forest,
        Self::Burgundy,
        Self::Aubergine,
        Self::Espresso,
        Self::Accent,
        Self::Custom,
    ];

    /// Dark shade of the resolved accent border colour so white text and selected cards remain readable.
    pub fn accent_rgba(accent_border: [f32; 4]) -> [f32; 4] {
        let mut c = CustomColor::from_rgb([accent_border[0], accent_border[1], accent_border[2]]);
        c.saturation = c.saturation.min(42);
        c.lightness = 13;
        c.rgba()
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::PureBlack => "Black",
            Self::Dark => "Dark",
            Self::NeutralGray => "Dark gray",
            Self::MidGray => "Mid gray",
            Self::LightGray => "Light gray",
            Self::White => "White",
            Self::Paper => "Paper",
            Self::Slate => "Slate",
            Self::Midnight => "Midnight",
            Self::Forest => "Forest",
            Self::Burgundy => "Burgundy",
            Self::Aubergine => "Aubergine",
            Self::Espresso => "Espresso",
            Self::Accent => "Accent",
            Self::Custom => "Custom",
        }
    }

    pub fn rgba(self) -> [f32; 4] {
        match self {
            Self::PureBlack => [0.0, 0.0, 0.0, 1.0],
            Self::Dark => [0.118, 0.120, 0.135, 1.0],
            Self::NeutralGray => [0.22, 0.22, 0.22, 1.0],
            Self::MidGray => [0.46, 0.46, 0.46, 1.0],
            Self::LightGray => [0.80, 0.80, 0.81, 1.0],
            Self::White => [1.0, 1.0, 1.0, 1.0],
            Self::Paper => [0.955, 0.935, 0.89, 1.0],
            Self::Slate => [0.165, 0.195, 0.235, 1.0],
            Self::Midnight => [0.055, 0.078, 0.150, 1.0],
            Self::Forest => [0.055, 0.120, 0.090, 1.0],
            Self::Burgundy => [0.160, 0.060, 0.080, 1.0],
            Self::Aubergine => [0.120, 0.075, 0.160, 1.0],
            Self::Espresso => [0.135, 0.105, 0.085, 1.0],
            Self::Accent | Self::Custom => [0.0, 0.0, 0.0, 1.0],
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
    Teal,
    Orange,
    Red,
    Silver,
    /// `AppConfig::custom_accent`.
    Custom,
}

impl AccentColor {
    pub const ALL: [Self; 10] = [
        Self::Blue,
        Self::Teal,
        Self::Emerald,
        Self::Amber,
        Self::Orange,
        Self::Red,
        Self::Rose,
        Self::Violet,
        Self::Silver,
        Self::Custom,
    ];

    /// Background of selected things for an accent colour, for dark themes.
    pub fn fill_for(border: [f32; 4]) -> [f32; 4] {
        [border[0] * 0.48, border[1] * 0.48, border[2] * 0.48, 0.85]
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Blue => "Blue",
            Self::Emerald => "Emerald",
            Self::Amber => "Amber",
            Self::Violet => "Violet",
            Self::Rose => "Rose",
            Self::Teal => "Teal",
            Self::Orange => "Orange",
            Self::Red => "Red",
            Self::Silver => "Silver",
            Self::Custom => "Custom",
        }
    }

    pub fn fill_rgba(self) -> [f32; 4] {
        match self {
            Self::Blue => [0.14, 0.33, 0.52, 0.85],
            Self::Emerald => [0.11, 0.39, 0.28, 0.85],
            Self::Amber => [0.46, 0.32, 0.10, 0.85],
            Self::Violet => [0.30, 0.20, 0.50, 0.85],
            Self::Rose => [0.48, 0.16, 0.26, 0.85],
            other => Self::fill_for(other.border_rgba()),
        }
    }

    pub fn border_rgba(self) -> [f32; 4] {
        match self {
            Self::Blue => [0.28, 0.58, 0.88, 1.0],
            Self::Emerald => [0.22, 0.76, 0.50, 1.0],
            Self::Amber => [0.92, 0.66, 0.20, 1.0],
            Self::Violet => [0.62, 0.44, 0.94, 1.0],
            Self::Rose => [0.92, 0.34, 0.48, 1.0],
            Self::Teal => [0.16, 0.72, 0.74, 1.0],
            Self::Orange => [0.95, 0.50, 0.20, 1.0],
            Self::Red => [0.90, 0.26, 0.24, 1.0],
            Self::Silver => [0.66, 0.69, 0.74, 1.0],
            Self::Custom => [0.5, 0.5, 0.5, 1.0],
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
    pub grid_views: GridViews,
    pub start_view: StartView,
    /// Use `start_view` even if imgview was started to show an image.
    pub start_view_for_images: bool,
    /// Folder viewed last. Only kept for starting with the folder overview.
    pub last_folder: Option<PathBuf>,
    pub gallery_visible: bool,
    pub gallery_overflow: bool,
    pub toolbar_visible: bool,
    pub hidden_toolbar_items: Vec<ToolbarItem>,
    pub hidden_menu_items: Vec<MenuItem>,
    pub checkerboard_transparency: bool,
    pub gallery_accepted_border: bool,
    pub gallery_rejected_dim: bool,
    pub hide_rejected_viewing: bool,
    pub hide_rejected_overview: bool,
    pub hide_rejected_library: bool,
    pub gallery_flag_dots: bool,
    pub gallery_star_badges: bool,
    pub gallery_filenames: bool,
    /// Like in the strip until the user chooses.
    pub overview_filenames: Option<bool>,
    pub library_filenames: Option<bool>,
    pub gallery_thumbnail_fill: bool,
    /// Card size step of the folder overview (index into `OVERVIEW_CARD_WIDTHS`).
    pub overview_card_size: u8,
    pub show_toasts: bool,
    pub interface_theme: InterfaceTheme,
    pub canvas_background: CanvasBackground,
    pub custom_background: CustomColor,
    pub overview_background: Option<CanvasBackground>,
    pub overview_custom_background: CustomColor,
    pub library_background: Option<CanvasBackground>,
    pub library_custom_background: CustomColor,
    pub accent_color: AccentColor,
    pub custom_accent: CustomColor,
    pub enable_xmp_sidecars: bool,
    pub preserve_mtime_on_rate: bool,
    pub auto_advance_on_rate: bool,
    pub double_click_action: DoubleClickAction,
    pub escape_key: EscapeKey,
    pub exclude_click: ExcludeClick,
    pub wheel_behavior: WheelBehavior,
    pub trackpad_pan: bool,
    pub trackpad_zoom_modifier: TrackpadZoomModifier,
    pub slideshow_interval_ms: u32,
    pub sort_key: SortKey,
    pub sort_descending: bool,
    pub date_headings: DateHeadings,
    pub videos: ShowVideos,
    /// Show a RAW file and the JPEG next to it as one image.
    pub stack_pairs: bool,
    /// Show the photos of a burst as one image in the library.
    pub stack_bursts: bool,
    /// Used last for renaming.
    pub rename_pattern: String,
    /// Used last for exporting.
    pub export: ExportOptions,
    /// Used last for importing.
    pub import_folder: Option<PathBuf>,
    pub import_pattern: String,
    /// Tags assigned last, newest first; offered in every folder.
    pub recent_tags: Vec<String>,
    /// Folders shown in the library, including everything below them.
    pub library_folders: Vec<PathBuf>,
    /// Folders inside them that were taken out of the library.
    pub library_hidden_folders: Vec<PathBuf>,
    pub library_remove_button: RemoveButton,
    /// Placement, width, and visibility of dockable side panels (list order is outside-in per side).
    pub panels: Vec<PanelSlot>,
    /// Show the Properties side panel in single-image viewing mode (off by default).
    pub viewer_properties_panel: bool,
    /// How folder names and paths are shortened in the views.
    pub long_names: LongNames,
    /// A click on the chosen folder or album takes the choice back.
    pub library_click_deselects: bool,
    /// Whether Ctrl+Tab in the library skips folders inside collapsed parents.
    pub ctrl_tab_skip_collapsed: bool,
    /// Set on load when an unmodified legacy shortcut map was upgraded to the new defaults.
    #[serde(skip)]
    pub keybinds_migrated: bool,
    /// Before closing with images that are turned on the screen, but not in their files.
    pub ask_to_save_rotations: bool,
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
            grid_views: GridViews::Both,
            start_view: StartView::Image,
            start_view_for_images: false,
            last_folder: None,
            gallery_visible: true,
            gallery_overflow: true,
            toolbar_visible: true,
            hidden_toolbar_items: Vec::new(),
            hidden_menu_items: HIDDEN_BY_DEFAULT.to_vec(),
            checkerboard_transparency: true,
            gallery_accepted_border: true,
            gallery_rejected_dim: true,
            hide_rejected_viewing: false,
            hide_rejected_overview: false,
            hide_rejected_library: false,
            gallery_flag_dots: true,
            gallery_star_badges: true,
            gallery_filenames: true,
            overview_filenames: None,
            library_filenames: None,
            gallery_thumbnail_fill: false,
            overview_card_size: 1,
            show_toasts: true,
            interface_theme: InterfaceTheme::Dark,
            canvas_background: CanvasBackground::Dark,
            custom_background: CustomColor::new(210, 30, 20),
            overview_background: None,
            overview_custom_background: CustomColor::new(210, 30, 20),
            library_background: None,
            library_custom_background: CustomColor::new(210, 30, 20),
            accent_color: AccentColor::Blue,
            custom_accent: CustomColor::new(280, 60, 60),
            enable_xmp_sidecars: false,
            preserve_mtime_on_rate: true,
            auto_advance_on_rate: false,
            double_click_action: DoubleClickAction::ToggleFullscreen,
            escape_key: EscapeKey::StepBack,
            exclude_click: ExcludeClick::Alt,
            wheel_behavior: WheelBehavior::Zoom,
            trackpad_pan: true,
            trackpad_zoom_modifier: TrackpadZoomModifier::Ctrl,
            slideshow_interval_ms: 3000,
            sort_key: SortKey::Name,
            sort_descending: false,
            date_headings: DateHeadings::Day,
            videos: ShowVideos::Library,
            stack_pairs: false,
            stack_bursts: false,
            rename_pattern: crate::core::rename::DEFAULT_RENAME_PATTERN.to_string(),
            export: ExportOptions::default(),
            import_folder: None,
            import_pattern: crate::core::import::DEFAULT_IMPORT_PATTERN.to_string(),
            recent_tags: Vec::new(),
            library_folders: Vec::new(),
            library_hidden_folders: Vec::new(),
            library_remove_button: RemoveButton::default(),
            panels: default_panels(),
            viewer_properties_panel: false,
            long_names: LongNames::default(),
            library_click_deselects: false,
            ctrl_tab_skip_collapsed: true,
            keybinds_migrated: false,
            ask_to_save_rotations: true,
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

/// Adds `item` to the list or takes it out.
pub fn toggle_in<T: PartialEq>(list: &mut Vec<T>, item: T) {
    match list.iter().position(|x| *x == item) {
        Some(pos) => {
            list.remove(pos);
        }
        None => list.push(item),
    }
}

fn remove_repeated<T: PartialEq + Copy>(list: &mut Vec<T>) {
    let mut kept: Vec<T> = Vec::with_capacity(list.len());
    for &item in list.iter() {
        if !kept.contains(&item) {
            kept.push(item);
        }
    }
    *list = kept;
}

/// The entries of a saved list that this version knows.
fn keep_known<T: serde::de::DeserializeOwned>(saved: Option<&serde_json::Value>, list: &mut Vec<T>) {
    if let Some(saved) = saved.and_then(|v| v.as_array()) {
        *list = saved.iter().filter_map(|v| serde_json::from_value(v.clone()).ok()).collect();
    }
}

/// Writes a file so that at any time either the old or the new content is there.
pub fn replace_file(path: &Path, content: &[u8]) -> std::io::Result<()> {
    replace_file_with(path, content, true)
}

/// Like `replace_file`. `durable`: also survives a power cut. Without, it is faster and just right
/// for what can be made again.
pub fn replace_file_with(path: &Path, content: &[u8], durable: bool) -> std::io::Result<()> {
    // Several threads may be writing the same file.
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let id = format!("{}-{}", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed));
    let file_name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp_path = path.with_file_name(format!("{file_name}.{id}.tmp"));
    // Flush before the rename, or a power cut can leave an empty file behind.
    let written = fs::File::create(&tmp_path).and_then(|mut f| {
        f.write_all(content)?;
        if durable { f.sync_all() } else { Ok(()) }
    });
    if let Err(err) = written.and_then(|()| fs::rename(&tmp_path, path)) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(())
}

/// Keeps other windows from changing `file` between reading and writing it.
pub fn lock_file(file: &Path) -> std::io::Result<fs::File> {
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut options = fs::OpenOptions::new();
    let lock = options.create(true).truncate(false).write(true).open(file.with_extension("lock"))?;
    for _ in 0..50 {
        match lock.try_lock() {
            Err(fs::TryLockError::WouldBlock) => std::thread::sleep(std::time::Duration::from_millis(20)),
            // Some network folders can't lock files. That's no reason not to save.
            Ok(()) | Err(fs::TryLockError::Error(_)) => return Ok(lock),
        }
    }
    Err(std::io::ErrorKind::WouldBlock.into())
}

pub fn default_keybinds() -> BTreeMap<Action, KeyChord> {
    let mut map = BTreeMap::new();
    map.insert(Action::NextImage, KeyChord::new("Right"));
    map.insert(Action::PrevImage, KeyChord::new("Left"));
    map.insert(Action::FirstImage, KeyChord::new("Home"));
    map.insert(Action::LastImage, KeyChord::new("End"));
    map.insert(Action::StepBackBatch, KeyChord::new("PageUp"));
    map.insert(Action::StepForwardBatch, KeyChord::new("PageDown"));
    map.insert(Action::NextFolder, KeyChord::ctrl("Tab"));
    map.insert(Action::PrevFolder, KeyChord::ctrl_shift("Tab"));
    map.insert(Action::ZoomFit, KeyChord::new("F"));
    map.insert(Action::Zoom100, KeyChord::new("Z"));
    map.insert(Action::ZoomIn, KeyChord::new("="));
    map.insert(Action::ZoomOut, KeyChord::new("-"));
    map.insert(Action::RotateCcw, KeyChord::new("Q"));
    map.insert(Action::RotateCw, KeyChord::new("E"));
    map.insert(Action::FlipHorizontal, KeyChord::none());
    map.insert(Action::FlipVertical, KeyChord::none());
    map.insert(Action::Rate1, KeyChord::new("1"));
    map.insert(Action::Rate2, KeyChord::new("2"));
    map.insert(Action::Rate3, KeyChord::new("3"));
    map.insert(Action::Rate4, KeyChord::new("4"));
    map.insert(Action::Rate5, KeyChord::new("5"));
    map.insert(Action::ClearRating, KeyChord::none());
    map.insert(Action::ToggleAccept, KeyChord::new("A"));
    map.insert(Action::ToggleReject, KeyChord::new("R"));
    map.insert(Action::ToggleShowRejected, KeyChord::shift("R"));
    map.insert(Action::ToggleRawDemosaic, KeyChord::new("D"));
    map.insert(Action::ToggleGallery, KeyChord::shift("G"));
    map.insert(Action::ToggleToolbar, KeyChord::shift("T"));
    map.insert(Action::ToggleSearch, KeyChord::ctrl("F"));
    map.insert(Action::ToggleLibrary, KeyChord::ctrl("L"));
    map.insert(Action::ToggleFoldersPanel, KeyChord::ctrl_shift("L"));
    map.insert(Action::TogglePropertiesPanel, KeyChord::ctrl("P"));
    map.insert(Action::ToggleAllPanels, KeyChord::new("Tab"));
    map.insert(Action::ToggleBrowse, KeyChord::ctrl("B"));
    map.insert(Action::ToggleFilterMenu, KeyChord::none());
    map.insert(Action::ClearFilters, KeyChord::none());
    map.insert(Action::ToggleCheckerboard, KeyChord::none());
    map.insert(Action::ToggleFullscreen, KeyChord::new("F11"));
    map.insert(Action::ToggleAlwaysOnTop, KeyChord::none());
    map.insert(Action::ToggleInfoHud, KeyChord::new("I"));
    map.insert(Action::ToggleSlideshow, KeyChord::none());
    map.insert(Action::TogglePlayPause, KeyChord::new("Space"));
    map.insert(Action::CopyImage, KeyChord::ctrl("C"));
    map.insert(Action::CopyPath, KeyChord::ctrl_shift("C"));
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
    map.insert(Action::ToggleSortMenu, KeyChord::none());
    map.insert(Action::ReverseSort, KeyChord::none());
    map.insert(Action::ToggleOverview, KeyChord::new("G"));
    map.insert(Action::MoveToFolder, KeyChord::new("M"));
    map.insert(Action::EditTags, KeyChord::new("T"));
    map.insert(Action::AddToAlbum, KeyChord::none());
    map.insert(Action::RenameFiles, KeyChord::new("F2"));
    map.insert(Action::TogglePairs, KeyChord::none());
    map.insert(Action::Compare, KeyChord::new("C"));
    map.insert(Action::Export, KeyChord::ctrl("E"));
    map.insert(Action::ImportPhotos, KeyChord::none());
    map.insert(Action::ToggleBursts, KeyChord::none());
    map.insert(Action::ToggleStack, KeyChord::none());
    map.insert(Action::SaveRotations, KeyChord::ctrl("S"));
    map.insert(Action::FindIdentical, KeyChord::none());
    map.insert(Action::FindSimilar, KeyChord::none());
    map.insert(Action::SelectExtraCopies, KeyChord::none());
    // The digits after the star ratings, like in Lightroom.
    map.insert(Action::LabelRed, KeyChord::new("6"));
    map.insert(Action::LabelYellow, KeyChord::new("7"));
    map.insert(Action::LabelGreen, KeyChord::new("8"));
    map.insert(Action::LabelBlue, KeyChord::new("9"));
    map.insert(Action::LabelPurple, KeyChord::none());
    map
}

/// The default shortcuts before the simpler default set, used to upgrade unmodified configs once.
fn legacy_default_keybinds() -> BTreeMap<Action, KeyChord> {
    let mut map = default_keybinds();
    map.insert(Action::FlipHorizontal, KeyChord::new("H"));
    map.insert(Action::FlipVertical, KeyChord::new("V"));
    map.insert(Action::ClearRating, KeyChord::new("0"));
    map.insert(Action::ToggleGallery, KeyChord::new("G"));
    map.insert(Action::ToggleToolbar, KeyChord::ctrl("T"));
    map.insert(Action::ToggleFilterMenu, KeyChord::ctrl_shift("F"));
    map.insert(Action::ClearFilters, KeyChord::ctrl_shift("X"));
    map.insert(Action::ToggleCheckerboard, KeyChord::new("B"));
    map.insert(Action::ToggleAlwaysOnTop, KeyChord::new("T"));
    map.insert(Action::ToggleSlideshow, KeyChord::new("S"));
    map.insert(Action::ToggleSortMenu, KeyChord::new("O"));
    map.insert(Action::ReverseSort, KeyChord::shift("O"));
    map.insert(Action::ToggleOverview, KeyChord::shift("G"));
    map.insert(Action::EditTags, KeyChord::new("K"));
    map.insert(Action::AddToAlbum, KeyChord::new("J"));
    map.insert(Action::TogglePairs, KeyChord::ctrl("J"));
    map.insert(Action::ImportPhotos, KeyChord::ctrl("I"));
    map.insert(Action::ToggleBursts, KeyChord::ctrl("U"));
    map.insert(Action::ToggleStack, KeyChord::new("U"));
    map.insert(Action::FindIdentical, KeyChord::ctrl("D"));
    map.insert(Action::FindSimilar, KeyChord::ctrl_shift("D"));
    map.insert(Action::SelectExtraCopies, KeyChord::ctrl_shift("A"));
    map.insert(Action::LabelPurple, KeyChord::new("P"));
    map
}

impl AppConfig {
    /// What to show first when starting with or without an image to open.
    pub fn start_view_for(&self, has_image: bool) -> StartView {
        if has_image && !self.start_view_for_images {
            return StartView::Image;
        }
        match self.start_view {
            StartView::Overview if !self.grid_views.has_overview() => StartView::Library,
            StartView::Library if !self.grid_views.has_library() => StartView::Overview,
            view => view,
        }
    }

    pub fn library(&self) -> LibraryFolders {
        let (shown, hidden) = (&self.library_folders, &self.library_hidden_folders);
        LibraryFolders {
            shown: shown.clone(),
            hidden: hidden.clone(),
            videos: self.videos != ShowVideos::Off,
        }
    }

    pub fn set_library(&mut self, folders: LibraryFolders) {
        (self.library_folders, self.library_hidden_folders) = (folders.shown, folders.hidden);
    }

    pub fn sort_order(&self) -> SortOrder {
        SortOrder {
            key: self.sort_key,
            descending: self.sort_descending,
        }
    }

    pub fn reset_keybinds(&mut self) {
        self.keybinds = default_keybinds();
    }

    pub fn accent_border_rgba(&self) -> [f32; 4] {
        match self.accent_color {
            AccentColor::Custom => self.custom_accent.rgba(),
            preset => preset.border_rgba(),
        }
    }

    pub fn accent_background_rgba(&self) -> [f32; 4] {
        CanvasBackground::accent_rgba(self.accent_border_rgba())
    }

    pub fn hide_rejected_in(&self, view: BackgroundView) -> bool {
        match view {
            BackgroundView::Viewing => self.hide_rejected_viewing,
            BackgroundView::Overview => self.hide_rejected_overview,
            BackgroundView::Library => self.hide_rejected_library,
        }
    }

    pub fn view_background_override(&self, view: BackgroundView) -> Option<CanvasBackground> {
        match view {
            BackgroundView::Viewing => Some(self.canvas_background),
            BackgroundView::Overview => self.overview_background,
            BackgroundView::Library => self.library_background,
        }
    }

    pub fn custom_background_for(&self, view: BackgroundView) -> CustomColor {
        match view {
            BackgroundView::Viewing => self.custom_background,
            BackgroundView::Overview => self.overview_custom_background,
            BackgroundView::Library => self.library_custom_background,
        }
    }

    pub fn custom_background_mut(&mut self, view: BackgroundView) -> &mut CustomColor {
        match view {
            BackgroundView::Viewing => &mut self.custom_background,
            BackgroundView::Overview => &mut self.overview_custom_background,
            BackgroundView::Library => &mut self.library_custom_background,
        }
    }

    pub fn resolved_background(&self, view: BackgroundView) -> (CanvasBackground, CustomColor) {
        match self.view_background_override(view) {
            Some(bg) => (bg, self.custom_background_for(view)),
            None => (self.canvas_background, self.custom_background),
        }
    }

    pub fn background_rgba(&self, view: BackgroundView) -> [f32; 4] {
        let (bg, custom) = self.resolved_background(view);
        match bg {
            CanvasBackground::Custom => custom.rgba(),
            CanvasBackground::Accent => self.accent_background_rgba(),
            preset => preset.rgba(),
        }
    }

    /// Whether the images of a grid have their names below them.
    pub fn grid_filenames(&self, library: bool) -> bool {
        let own = if library { self.library_filenames } else { self.overview_filenames };
        own.unwrap_or(self.gallery_filenames)
    }

    /// Toolbar buttons that are not shown, including those of a view that is switched off.
    pub fn absent_toolbar_items(&self) -> Vec<ToolbarItem> {
        let mut absent = self.hidden_toolbar_items.clone();
        if !self.grid_views.has_overview() {
            absent.push(ToolbarItem::Overview);
        }
        if !self.grid_views.has_library() {
            absent.push(ToolbarItem::Library);
        }
        absent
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

    /// The active shortcut for `action`, or `None` if unbound.
    pub fn bound_chord(&self, action: Action) -> Option<&KeyChord> {
        self.keybinds.get(&action).filter(|c| !c.is_none())
    }

    pub fn action_for_chord(&self, chord: &KeyChord) -> Option<Action> {
        if chord.is_none() {
            return None;
        }
        if let Some((action, _)) = self
            .keybinds
            .iter()
            .find(|(_, bound)| !bound.is_none() && *bound == chord)
        {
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
        let defaults = default_keybinds();
        let legacy = legacy_default_keybinds();
        let is_unmodified_legacy = self.keybinds.len() >= 20
            && self.keybinds.iter().all(|(a, c)| legacy.get(a) == Some(c))
            && self.keybinds.iter().any(|(a, c)| defaults.get(a) != Some(c));
        if is_unmodified_legacy {
            self.keybinds = defaults;
            self.hidden_menu_items.retain(|&item| item != MenuItem::ClearRating);
            self.keybinds_migrated = true;
        } else {
            let mut used: std::collections::HashSet<KeyChord> = self
                .keybinds
                .values()
                .filter(|c| !c.is_none())
                .cloned()
                .collect();
            for (action, chord) in defaults {
                self.keybinds.entry(action).or_insert_with(|| {
                    if !chord.is_none() && used.contains(&chord) {
                        KeyChord::none()
                    } else {
                        if !chord.is_none() {
                            used.insert(chord.clone());
                        }
                        chord
                    }
                });
            }
        }
        if self.rustyfiles_path.is_empty() {
            self.rustyfiles_path = default_rustyfiles_path();
        }
        remove_repeated(&mut self.hidden_toolbar_items);
        remove_repeated(&mut self.hidden_menu_items);
        normalize_panels(&mut self.panels);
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

        keep_known(map.get("hidden_toolbar_items"), &mut cfg.hidden_toolbar_items);
        keep_known(map.get("hidden_menu_items"), &mut cfg.hidden_menu_items);
        keep_known(map.get("panels"), &mut cfg.panels);
        keep_known(map.get("titlebar_fields"), &mut cfg.titlebar_fields);
        keep_known(map.get("titlebar_field_order"), &mut cfg.titlebar_field_order);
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

    fn read(path: &Path) -> std::io::Result<String> {
        let mut read = fs::read_to_string(path);
        for _ in 0..5 {
            // Another instance or a backup program may be busy with it for a moment.
            if !read.as_ref().is_err_and(|e| e.kind() != std::io::ErrorKind::NotFound) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            read = fs::read_to_string(path);
        }
        read
    }

    /// Changes the settings on disk. Other windows change them too, so `change` gets what is there
    /// now; it is `None` if there is nothing yet.
    pub fn update(path: &Path, change: impl FnOnce(Option<Self>) -> Self) -> std::io::Result<()> {
        // Better without a lock than not at all.
        let _lock = lock_file(path);
        let latest = match Self::read(path) {
            Ok(raw) => Self::parse_resilient(&raw).ok(),
            Err(_) => None,
        };
        if latest.is_none() && path.exists() {
            // Damaged or locked. `save_to_path` keeps a copy.
            CONFIG_UNREAD.store(true, Ordering::Relaxed);
        }
        change(latest).save_to_path(path)
    }

    /// `latest` with everything that is different here than in `before`.
    pub fn merged_into(&self, latest: &Self, before: &Self) -> Self {
        let fields = |config: &Self| match serde_json::to_value(config) {
            Ok(serde_json::Value::Object(fields)) => fields,
            _ => Default::default(),
        };
        let (mut merged, before_fields) = (fields(latest), fields(before));
        for (name, value) in fields(self) {
            if before_fields.get(&name) != Some(&value) {
                merged.insert(name, value);
            }
        }
        let Ok(mut merged) = serde_json::from_value::<Self>(merged.into()) else { return self.clone() };
        merged.library_folders =
            merge_changes(latest.library_folders.clone(), &self.library_folders, &before.library_folders);
        merged.library_hidden_folders = merge_changes(
            latest.library_hidden_folders.clone(),
            &self.library_hidden_folders,
            &before.library_hidden_folders,
        );
        if self.panels != before.panels {
            let mut panels = latest.panels.clone();
            normalize_panels(&mut panels);
            for slot in &self.panels {
                let prev = before.panels.iter().find(|s| s.id == slot.id);
                if prev != Some(slot) {
                    if let Some(target) = panels.iter_mut().find(|s| s.id == slot.id) {
                        *target = slot.clone();
                    } else {
                        panels.push(slot.clone());
                    }
                }
            }
            let self_order: Vec<PanelId> = self.panels.iter().map(|s| s.id).collect();
            let before_order: Vec<PanelId> = before.panels.iter().map(|s| s.id).collect();
            if self_order != before_order {
                let mut reordered = Vec::with_capacity(panels.len());
                for id in self_order {
                    if let Some(pos) = panels.iter().position(|s| s.id == id) {
                        reordered.push(panels.remove(pos));
                    }
                }
                reordered.extend(panels);
                panels = reordered;
            }
            merged.panels = panels;
        } else {
            merged.panels = latest.panels.clone();
        }
        merged
    }

    pub fn load_or_default(path: &Path) -> Self {
        let raw = match Self::read(path) {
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
        replace_file(path, json.as_bytes())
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_do_not_undo_each_others_settings() {
        let dir = std::env::temp_dir().join(format!("imgview_config_windows_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("config.json");
        let before = AppConfig { library_folders: vec!["a".into()], ..Default::default() };
        let (mut one, mut two) = (before.clone(), before.clone());
        let save = |ours: &AppConfig| {
            AppConfig::update(&path, |latest| match latest {
                Some(latest) => ours.merged_into(&latest, &before),
                None => ours.clone(),
            })
        };
        one.slideshow_interval_ms += 1000;
        one.library_folders.push("b".into());
        two.rename_pattern = "{YYYY}".into();
        two.library_folders = vec!["c".into()];
        save(&one).unwrap();
        save(&two).unwrap();
        let saved = AppConfig::load_or_default(&path);
        assert_eq!(saved.slideshow_interval_ms, one.slideshow_interval_ms);
        assert_eq!(saved.rename_pattern, "{YYYY}");
        assert_eq!(saved.library_folders, [PathBuf::from("b"), "c".into()]);

        // Damaged settings are replaced, but not without a copy.
        fs::write(&path, "{ damaged").unwrap();
        save(&two).unwrap();
        assert_eq!(fs::read_to_string(path.with_extension("json.unread.bak")).unwrap(), "{ damaged");
        assert_eq!(AppConfig::load_or_default(&path).library_folders, two.library_folders);
        let _ = fs::remove_dir_all(&dir);
    }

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
            if chord.is_none() {
                continue;
            }
            assert!(
                seen.insert(chord.clone()),
                "Duplicate default keybind {:?} on {:?}",
                chord,
                action
            );
        }
    }

    #[test]
    fn legacy_keybinds_migrate_safely_without_stealing_custom_keys() {
        // 1. Unmodified legacy defaults upgrade once and unhide ClearRating in context menus.
        let mut legacy = AppConfig::default();
        legacy.keybinds = legacy_default_keybinds();
        legacy.hidden_menu_items.push(MenuItem::ClearRating);
        let raw = serde_json::to_string(&legacy).unwrap();
        let upgraded = AppConfig::parse_resilient(&raw).unwrap();
        assert!(upgraded.keybinds_migrated);
        assert_eq!(upgraded.keybinds, default_keybinds());
        assert_eq!(upgraded.bound_chord(Action::EditTags), Some(&KeyChord::new("T")));
        assert_eq!(upgraded.bound_chord(Action::ToggleOverview), Some(&KeyChord::new("G")));
        assert_eq!(upgraded.bound_chord(Action::ToggleGallery), Some(&KeyChord::shift("G")));
        assert_eq!(upgraded.bound_chord(Action::ToggleToolbar), Some(&KeyChord::shift("T")));
        assert_eq!(upgraded.bound_chord(Action::RevealInExplorer), Some(&KeyChord::new("L")));
        assert_eq!(upgraded.bound_chord(Action::NextFolder), Some(&KeyChord::ctrl("Tab")));
        assert_eq!(upgraded.bound_chord(Action::PrevFolder), Some(&KeyChord::ctrl_shift("Tab")));
        assert!(upgraded.bound_chord(Action::ClearRating).is_none());
        assert!(!upgraded.hidden_menu_items.contains(&MenuItem::ClearRating));

        // Reloading the migrated config does not migrate or announce again.
        let again = AppConfig::parse_resilient(&serde_json::to_string(&upgraded).unwrap()).unwrap();
        assert!(!again.keybinds_migrated);
        assert_eq!(again.keybinds, default_keybinds());

        // 2. Any customization keeps all user keybinds and never steals a chord for a new action.
        let mut custom = AppConfig::default();
        custom.keybinds = legacy_default_keybinds();
        custom.keybinds.remove(&Action::NextFolder);
        custom.keybinds.remove(&Action::PrevFolder);
        custom.keybinds.insert(Action::ToggleInfoHud, KeyChord::ctrl("Tab"));
        let kept = AppConfig::parse_resilient(&serde_json::to_string(&custom).unwrap()).unwrap();
        assert!(!kept.keybinds_migrated);
        assert_eq!(kept.bound_chord(Action::EditTags), Some(&KeyChord::new("K")));
        assert_eq!(kept.bound_chord(Action::ToggleInfoHud), Some(&KeyChord::ctrl("Tab")));
        // NextFolder's default Ctrl+Tab collided with ToggleInfoHud, so it is left unbound.
        assert!(kept.bound_chord(Action::NextFolder).is_none());
        // PrevFolder had no collision, so it receives its default.
        assert_eq!(kept.bound_chord(Action::PrevFolder), Some(&KeyChord::ctrl_shift("Tab")));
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
        let mut cfg = AppConfig::default();
        assert_eq!(cfg.action_for_chord(&KeyChord::new("Numpad3")), Some(Action::Rate3));
        assert_eq!(cfg.action_for_chord(&KeyChord::new("Numpad0")), None);
        assert_eq!(cfg.action_for_chord(&KeyChord::new("Numpad9")), Some(Action::LabelBlue));
        cfg.keybinds.insert(Action::ClearRating, KeyChord::new("0"));
        assert_eq!(cfg.action_for_chord(&KeyChord::new("Numpad0")), Some(Action::ClearRating));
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
        toggle_in(&mut cfg.hidden_toolbar_items, ToolbarItem::FlipH);
        toggle_in(&mut cfg.hidden_toolbar_items, ToolbarItem::Reveal);

        let json = serde_json::to_string_pretty(&cfg).unwrap();
        let parsed = AppConfig::parse_resilient(&json).unwrap();
        assert_eq!(parsed.hidden_toolbar_items, vec![ToolbarItem::FlipH, ToolbarItem::Reveal]);

        // Toggle back restores visibility.
        let mut toggled = parsed;
        toggle_in(&mut toggled.hidden_toolbar_items, ToolbarItem::FlipH);
        assert_eq!(toggled.hidden_toolbar_items, vec![ToolbarItem::Reveal]);
        toggled.grid_views = GridViews::OverviewOnly;
        assert_eq!(toggled.absent_toolbar_items(), [ToolbarItem::Reveal, ToolbarItem::Library]);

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
