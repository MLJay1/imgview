//! The settings dialog: 8 categories on the left, live search bar at the top, and schema-driven
//! settings on the right. Every setting is described once in `SETTINGS`, which drives category
//! pages, cross-category search results, modified-from-default reset dots, and field coverage tests.

use crate::core::app::AppCore;
use crate::core::config::{
    default_keybinds, default_panels, toggle_in, AccentColor, Action, AppConfig, BackgroundView,
    CanvasBackground, DateHeadings, DoubleClickAction, EscapeKey, ExcludeClick,
    FileManagerPreference, GridViews, KeyChord, PanelId, RemoveButton, ShowVideos, StartView,
    TitlebarField, ToolbarItem, TrackpadZoomModifier, WheelBehavior,
};
use crate::core::fit::LongNames;
use crate::core::menu::{MenuItem, HIDDEN_BY_DEFAULT, MENU_GROUPS};
use crate::core::paint::{Ink, Panel, Shape, TextStyle};
use crate::core::theme::{ColorPart, CustomColor, InterfaceTheme};
use crate::core::ui::{DipRect, SearchBarState, TextKey};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsTab {
    General,
    Appearance,
    ImageView,
    LibraryOverview,
    RatingsFiles,
    MouseKeys,
    ToolbarMenus,
    Backup,
}

impl SettingsTab {
    pub const ALL: [Self; 8] = [
        Self::General,
        Self::Appearance,
        Self::ImageView,
        Self::LibraryOverview,
        Self::RatingsFiles,
        Self::MouseKeys,
        Self::ToolbarMenus,
        Self::Backup,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Appearance => "Appearance",
            Self::ImageView => "Image view",
            Self::LibraryOverview => "Library & overview",
            Self::RatingsFiles => "Ratings & files",
            Self::MouseKeys => "Mouse & keys",
            Self::ToolbarMenus => "Toolbar & menus",
            Self::Backup => "Backup & reset",
        }
    }
}

/// Settings that are either on or off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Switch {
    SingleInstance,
    StartViewForImages,
    ClickDeselects,
    CtrlTabSkipCollapsed,
    AskRotations,
    Toasts,
    Checkerboard,
    Loop,
    AutoAdvance,
    TrackpadPan,
    GalleryStrip,
    GalleryNames,
    OverviewNames,
    LibraryNames,
    FillThumbnails,
    AcceptedBorder,
    DimRejected,
    HideRejectedViewing,
    HideRejectedOverview,
    HideRejectedLibrary,
    FlagDots,
    StarBadges,
    StackPairs,
    StackBursts,
    FoldersPanel,
    BrowsePanel,
    PropertiesPanel,
    ViewerPropertiesPanel,
    Toolbar,
    Sidecars,
    KeepFileDate,
}

impl Switch {
    fn is_on(self, c: &AppConfig) -> bool {
        match self {
            Self::SingleInstance => c.single_instance,
            Self::StartViewForImages => c.start_view_for_images,
            Self::ClickDeselects => c.library_click_deselects,
            Self::CtrlTabSkipCollapsed => c.ctrl_tab_skip_collapsed,
            Self::AskRotations => c.ask_to_save_rotations,
            Self::Toasts => c.show_toasts,
            Self::Checkerboard => c.checkerboard_transparency,
            Self::Loop => c.gallery_overflow,
            Self::AutoAdvance => c.auto_advance_on_rate,
            Self::TrackpadPan => c.trackpad_pan,
            Self::GalleryStrip => c.gallery_visible,
            Self::GalleryNames => c.gallery_filenames,
            Self::OverviewNames => c.grid_filenames(false),
            Self::LibraryNames => c.grid_filenames(true),
            Self::FillThumbnails => c.gallery_thumbnail_fill,
            Self::AcceptedBorder => c.gallery_accepted_border,
            Self::DimRejected => c.gallery_rejected_dim,
            Self::HideRejectedViewing => c.hide_rejected_viewing,
            Self::HideRejectedOverview => c.hide_rejected_overview,
            Self::HideRejectedLibrary => c.hide_rejected_library,
            Self::FlagDots => c.gallery_flag_dots,
            Self::StarBadges => c.gallery_star_badges,
            Self::StackPairs => c.stack_pairs,
            Self::StackBursts => c.stack_bursts,
            Self::FoldersPanel => c.panels.iter().any(|s| s.id == PanelId::Folders && s.shown),
            Self::BrowsePanel => c.panels.iter().any(|s| s.id == PanelId::Browse && s.shown),
            Self::PropertiesPanel => c.panels.iter().any(|s| s.id == PanelId::Properties && s.shown),
            Self::ViewerPropertiesPanel => c.viewer_properties_panel,
            Self::Toolbar => c.toolbar_visible,
            Self::Sidecars => c.enable_xmp_sidecars,
            Self::KeepFileDate => c.preserve_mtime_on_rate,
        }
    }

    fn set(self, c: &mut AppConfig, on: bool) {
        match self {
            Self::SingleInstance => c.single_instance = on,
            Self::StartViewForImages => c.start_view_for_images = on,
            Self::ClickDeselects => c.library_click_deselects = on,
            Self::CtrlTabSkipCollapsed => c.ctrl_tab_skip_collapsed = on,
            Self::AskRotations => c.ask_to_save_rotations = on,
            Self::Toasts => c.show_toasts = on,
            Self::Checkerboard => c.checkerboard_transparency = on,
            Self::Loop => c.gallery_overflow = on,
            Self::AutoAdvance => c.auto_advance_on_rate = on,
            Self::TrackpadPan => c.trackpad_pan = on,
            Self::GalleryStrip => c.gallery_visible = on,
            Self::GalleryNames => {
                // Those that followed the strip so far stay as they are.
                c.overview_filenames = Some(c.grid_filenames(false));
                c.library_filenames = Some(c.grid_filenames(true));
                c.gallery_filenames = on;
            }
            Self::OverviewNames => c.overview_filenames = Some(on),
            Self::LibraryNames => c.library_filenames = Some(on),
            Self::FillThumbnails => c.gallery_thumbnail_fill = on,
            Self::AcceptedBorder => c.gallery_accepted_border = on,
            Self::DimRejected => c.gallery_rejected_dim = on,
            Self::HideRejectedViewing => c.hide_rejected_viewing = on,
            Self::HideRejectedOverview => c.hide_rejected_overview = on,
            Self::HideRejectedLibrary => c.hide_rejected_library = on,
            Self::FlagDots => c.gallery_flag_dots = on,
            Self::StarBadges => c.gallery_star_badges = on,
            Self::StackPairs => c.stack_pairs = on,
            Self::StackBursts => c.stack_bursts = on,
            Self::FoldersPanel => {
                if let Some(slot) = c.panels.iter_mut().find(|s| s.id == PanelId::Folders) {
                    slot.shown = on;
                }
            }
            Self::BrowsePanel => {
                if let Some(slot) = c.panels.iter_mut().find(|s| s.id == PanelId::Browse) {
                    slot.shown = on;
                }
            }
            Self::PropertiesPanel => {
                if let Some(slot) = c.panels.iter_mut().find(|s| s.id == PanelId::Properties) {
                    slot.shown = on;
                }
            }
            Self::ViewerPropertiesPanel => c.viewer_properties_panel = on,
            Self::Toolbar => c.toolbar_visible = on,
            Self::Sidecars => c.enable_xmp_sidecars = on,
            Self::KeepFileDate => c.preserve_mtime_on_rate = on,
        }
    }
}

/// Every setting row or composite control in the dialog, defined once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingId {
    // 1. General
    StartView,
    StartViewForImages,
    SingleInstance,
    Toasts,
    DefaultApp,
    #[cfg(windows)]
    FileManager,
    // 2. Appearance
    Theme,
    Background,
    Accent,
    LongNames,
    // 3. Image view
    Loop,
    GalleryStrip,
    GalleryNames,
    Slideshow,
    Checkerboard,
    HideRejectedViewing,
    ViewerPropertiesPanel,
    // 4. Library & overview
    GridViews,
    FoldersPanel,
    BrowsePanel,
    PropertiesPanel,
    Videos,
    StackPairs,
    StackBursts,
    DateHeadings,
    LibraryRemoveButton,
    ClickDeselects,
    CtrlTabSkipCollapsed,
    OverviewNames,
    LibraryNames,
    HideRejectedOverview,
    HideRejectedLibrary,
    StarBadges,
    FlagDots,
    AcceptedBorder,
    DimRejected,
    FillThumbnails,
    // 5. Ratings & files
    Sidecars,
    KeepFileDate,
    AutoAdvance,
    AskRotations,
    // 6. Mouse & keys
    Wheel,
    DoubleClick,
    TrackpadPan,
    TrackpadZoom,
    EscapeKey,
    ExcludeClick,
    ResetKeybinds,
    // 7. Toolbar & menus
    Toolbar,
    ToolbarButtons,
    ContextMenu,
    TitlebarSeparator,
    TitlebarFields,
    // 8. Backup & reset
    BackupFile,
    ResetAll,
}

struct SettingSpec {
    id: SettingId,
    tab: SettingsTab,
    section: &'static str,
    name: &'static str,
    explanation: &'static str,
    keywords: &'static str,
    /// `AppConfig` JSON field names governed by this entry (checked by test).
    #[cfg_attr(not(test), allow(dead_code))]
    fields: &'static [&'static str],
    indented: bool,
}

const SETTINGS: &[SettingSpec] = &[
    // 1. General
    SettingSpec {
        id: SettingId::StartView,
        tab: SettingsTab::General,
        section: "Start",
        name: "Start with",
        explanation: "Which view opens when you launch imgview",
        keywords: "startup launch open home library overview image",
        fields: &["start_view"],
        indented: false,
    },
    SettingSpec {
        id: SettingId::StartViewForImages,
        tab: SettingsTab::General,
        section: "Start",
        name: "Also when opening an image",
        explanation: "Off: an image you double-click is always shown right away",
        keywords: "startup double click open file grid",
        fields: &["start_view_for_images"],
        indented: true,
    },
    SettingSpec {
        id: SettingId::SingleInstance,
        tab: SettingsTab::General,
        section: "Start",
        name: "Use one window",
        explanation: "Images you open next replace the one in the open window",
        keywords: "single instance window reuse",
        fields: &["single_instance"],
        indented: false,
    },
    SettingSpec {
        id: SettingId::Toasts,
        tab: SettingsTab::General,
        section: "Messages",
        name: "Show short messages at the bottom",
        explanation: "Confirm ratings, moves, and actions briefly at the bottom",
        keywords: "toast notifications messages banner undo",
        fields: &["show_toasts"],
        indented: false,
    },
    SettingSpec {
        id: SettingId::DefaultApp,
        tab: SettingsTab::General,
        section: "Default app",
        name: "Default image viewer",
        explanation: "Register imgview for image files in your system",
        keywords: "file association register unregister default app open with",
        fields: &[],
        indented: false,
    },
    #[cfg(windows)]
    SettingSpec {
        id: SettingId::FileManager,
        tab: SettingsTab::General,
        section: "File manager",
        name: "Reveal files in",
        explanation: "Which file manager opens when you reveal a photo or folder",
        keywords: "explorer rustyfiles reveal folder manager path",
        fields: &["file_manager", "rustyfiles_path"],
        indented: false,
    },
    // 2. Appearance
    SettingSpec {
        id: SettingId::Theme,
        tab: SettingsTab::Appearance,
        section: "Interface",
        name: "Theme",
        explanation: "Colour of bars, menus, and panels",
        keywords: "dark light black gray match background ui interface colour color",
        fields: &["interface_theme"],
        indented: false,
    },
    SettingSpec {
        id: SettingId::Background,
        tab: SettingsTab::Appearance,
        section: "Background",
        name: "Canvas background",
        explanation: "Separate colour for viewing, folder overview, and library",
        keywords: "dark gray mid grey black white accent custom colour color neutral canvas",
        fields: &[
            "canvas_background",
            "custom_background",
            "overview_background",
            "overview_custom_background",
            "library_background",
            "library_custom_background",
        ],
        indented: false,
    },
    SettingSpec {
        id: SettingId::Accent,
        tab: SettingsTab::Appearance,
        section: "Accent colour",
        name: "Accent colour",
        explanation: "Highlights selected photos, active buttons, and the Accent background",
        keywords: "blue emerald amber violet rose teal orange red silver custom color colour",
        fields: &["accent_color", "custom_accent"],
        indented: false,
    },
    SettingSpec {
        id: SettingId::LongNames,
        tab: SettingsTab::Appearance,
        section: "Long names",
        name: "Shorten long folder names and paths",
        explanation: "Point at any shortened name to see all of it",
        keywords: "truncate ellipsis middle start end path names",
        fields: &["long_names"],
        indented: false,
    },
    // 3. Image view
    SettingSpec {
        id: SettingId::Loop,
        tab: SettingsTab::ImageView,
        section: "Stepping",
        name: "Continue with the first image after the last",
        explanation: "Wrap around at the start and end of a folder",
        keywords: "loop wrap overflow cycle next previous",
        fields: &["gallery_overflow"],
        indented: false,
    },
    SettingSpec {
        id: SettingId::HideRejectedViewing,
        tab: SettingsTab::ImageView,
        section: "Stepping",
        name: "Hide rejected photos while viewing",
        explanation: "Hides 3 s after leaving a rejected photo; undo from the message",
        keywords: "reject cull hide auto viewing strip slideshow",
        fields: &["hide_rejected_viewing"],
        indented: false,
    },
    SettingSpec {
        id: SettingId::GalleryStrip,
        tab: SettingsTab::ImageView,
        section: "Gallery strip",
        name: "Show the strip below the image",
        explanation: "Quick thumbnail bar at the bottom while viewing",
        keywords: "filmstrip bottom thumbnails gallery",
        fields: &["gallery_visible"],
        indented: false,
    },
    SettingSpec {
        id: SettingId::GalleryNames,
        tab: SettingsTab::ImageView,
        section: "Gallery strip",
        name: "Show file names in the strip",
        explanation: "Display each photo's name below its strip thumbnail",
        keywords: "filenames labels filmstrip captions",
        fields: &["gallery_filenames"],
        indented: true,
    },
    SettingSpec {
        id: SettingId::Slideshow,
        tab: SettingsTab::ImageView,
        section: "Slideshow",
        name: "Slideshow interval",
        explanation: "Seconds each photo stays on screen during a slideshow",
        keywords: "play timer seconds interval presentation",
        fields: &["slideshow_interval_ms"],
        indented: false,
    },
    SettingSpec {
        id: SettingId::Checkerboard,
        tab: SettingsTab::ImageView,
        section: "Transparency",
        name: "Checkerboard behind transparent images",
        explanation: "Show a grid behind transparent PNG, WebP, or JXL areas",
        keywords: "alpha png transparent background grid",
        fields: &["checkerboard_transparency"],
        indented: false,
    },
    SettingSpec {
        id: SettingId::ViewerPropertiesPanel,
        tab: SettingsTab::ImageView,
        section: "Panels",
        name: "Show Properties panel while viewing",
        explanation: "Off by default; loads details only after stepping stops so stepping stays fast",
        keywords: "properties inspector panel viewer exif tags sidebar",
        fields: &["viewer_properties_panel"],
        indented: false,
    },
    // 4. Library & overview
    SettingSpec {
        id: SettingId::GridViews,
        tab: SettingsTab::LibraryOverview,
        section: "Views",
        name: "Offer",
        explanation: "Choose whether folder overview, library, or both are available",
        keywords: "grid overview library views both hide disable",
        fields: &["grid_views"],
        indented: false,
    },
    SettingSpec {
        id: SettingId::LibraryRemoveButton,
        tab: SettingsTab::LibraryOverview,
        section: "Views",
        name: "Library: ✕ to remove folders",
        explanation: "Takes a folder out of the library without touching files on disk",
        keywords: "sidebar remove folder x button delete",
        fields: &["library_remove_button"],
        indented: true,
    },
    SettingSpec {
        id: SettingId::ClickDeselects,
        tab: SettingsTab::LibraryOverview,
        section: "Views",
        name: "Library: click chosen folder to show all photos",
        explanation: "Off: only \"All photos\" clears the chosen folder",
        keywords: "sidebar folder click deselect all photos",
        fields: &["library_click_deselects"],
        indented: true,
    },
    SettingSpec {
        id: SettingId::CtrlTabSkipCollapsed,
        tab: SettingsTab::LibraryOverview,
        section: "Views",
        name: "Library: Ctrl+Tab skips collapsed folders",
        explanation: "Off: opens collapsed folders and steps into their subfolders too",
        keywords: "ctrl tab cycle folders collapsed expand subfolders switch sidebar",
        fields: &["ctrl_tab_skip_collapsed"],
        indented: true,
    },
    SettingSpec {
        id: SettingId::FoldersPanel,
        tab: SettingsTab::LibraryOverview,
        section: "Panels",
        name: "Show Folders panel in the library",
        explanation: "Drag its title to move sides or resize its inner edge",
        keywords: "sidebar folders panel dock left right",
        fields: &["panels"],
        indented: true,
    },
    SettingSpec {
        id: SettingId::BrowsePanel,
        tab: SettingsTab::LibraryOverview,
        section: "Panels",
        name: "Show Browse panel in grids",
        explanation: "Filter by tags, dates, and camera data from a dockable side panel",
        keywords: "browse tags dates camera sidebar panel dock left right",
        fields: &[],
        indented: false,
    },
    SettingSpec {
        id: SettingId::PropertiesPanel,
        tab: SettingsTab::LibraryOverview,
        section: "Panels",
        name: "Show Properties panel in grids",
        explanation: "Shows tags, ratings, and camera details for selected photos",
        keywords: "properties inspector panel tags exif sidebar",
        fields: &[],
        indented: false,
    },
    SettingSpec {
        id: SettingId::Videos,
        tab: SettingsTab::LibraryOverview,
        section: "Photos & grouping",
        name: "Videos",
        explanation: "Videos open in your video player and never appear while stepping",
        keywords: "mp4 mov movie video clips show hide",
        fields: &["videos"],
        indented: false,
    },
    SettingSpec {
        id: SettingId::StackPairs,
        tab: SettingsTab::LibraryOverview,
        section: "Photos & grouping",
        name: "Combine RAW+JPEG pairs",
        explanation: "Show a RAW file and its matching JPEG as one photo",
        keywords: "raw jpeg jpg pair stack combine group cr3 nef arw",
        fields: &["stack_pairs"],
        indented: false,
    },
    SettingSpec {
        id: SettingId::StackBursts,
        tab: SettingsTab::LibraryOverview,
        section: "Photos & grouping",
        name: "Stack bursts in the library",
        explanation: "Group rapid-fire photo series into collapsible stacks",
        keywords: "burst continuous series stack group library",
        fields: &["stack_bursts"],
        indented: true,
    },
    SettingSpec {
        id: SettingId::DateHeadings,
        tab: SettingsTab::LibraryOverview,
        section: "Photos & grouping",
        name: "Date headings when sorted by date",
        explanation: "Separate rows in the grid by day or month",
        keywords: "calendar day month group sort date headers",
        fields: &["date_headings"],
        indented: false,
    },
    SettingSpec {
        id: SettingId::HideRejectedOverview,
        tab: SettingsTab::LibraryOverview,
        section: "Rejected photos",
        name: "Hide rejected photos in folder overview",
        explanation: "Dims newly rejected cards and hides them 3 s after the last rating",
        keywords: "reject cull hide auto overview grid",
        fields: &["hide_rejected_overview"],
        indented: true,
    },
    SettingSpec {
        id: SettingId::HideRejectedLibrary,
        tab: SettingsTab::LibraryOverview,
        section: "Rejected photos",
        name: "Hide rejected photos in library",
        explanation: "Dims newly rejected cards and hides them 3 s after the last rating",
        keywords: "reject cull hide auto library grid",
        fields: &["hide_rejected_library"],
        indented: true,
    },
    SettingSpec {
        id: SettingId::OverviewNames,
        tab: SettingsTab::LibraryOverview,
        section: "Thumbnails",
        name: "Show file names in folder overview",
        explanation: "Display each photo's name below its card",
        keywords: "filenames captions labels overview",
        fields: &["overview_filenames"],
        indented: true,
    },
    SettingSpec {
        id: SettingId::LibraryNames,
        tab: SettingsTab::LibraryOverview,
        section: "Thumbnails",
        name: "Show file names in library",
        explanation: "Display each photo's name below its card",
        keywords: "filenames captions labels library",
        fields: &["library_filenames"],
        indented: true,
    },
    SettingSpec {
        id: SettingId::StarBadges,
        tab: SettingsTab::LibraryOverview,
        section: "Thumbnails",
        name: "Show star ratings on thumbnails",
        explanation: "Draw star badges on rated cards and strip thumbnails",
        keywords: "stars rating badges cards",
        fields: &["gallery_star_badges"],
        indented: false,
    },
    SettingSpec {
        id: SettingId::FlagDots,
        tab: SettingsTab::LibraryOverview,
        section: "Thumbnails",
        name: "Show dots for flags and colour labels",
        explanation: "Draw colour label and accept/reject indicators on cards",
        keywords: "dots flags colour color labels badges",
        fields: &["gallery_flag_dots"],
        indented: false,
    },
    SettingSpec {
        id: SettingId::AcceptedBorder,
        tab: SettingsTab::LibraryOverview,
        section: "Thumbnails",
        name: "Green border around accepted images",
        explanation: "Highlight accepted photos with a green outline",
        keywords: "pick accepted green outline border",
        fields: &["gallery_accepted_border"],
        indented: false,
    },
    SettingSpec {
        id: SettingId::DimRejected,
        tab: SettingsTab::LibraryOverview,
        section: "Thumbnails",
        name: "Dim rejected images",
        explanation: "Fade rejected thumbnails so keepers stand out",
        keywords: "rejected dim fade opacity cull",
        fields: &["gallery_rejected_dim"],
        indented: false,
    },
    SettingSpec {
        id: SettingId::FillThumbnails,
        tab: SettingsTab::LibraryOverview,
        section: "Thumbnails",
        name: "Crop thumbnails to fill their box",
        explanation: "Square-crop cards instead of fitting the full aspect ratio",
        keywords: "crop fill square aspect ratio thumbnails",
        fields: &["gallery_thumbnail_fill"],
        indented: false,
    },
    // 5. Ratings & files
    SettingSpec {
        id: SettingId::Sidecars,
        tab: SettingsTab::RatingsFiles,
        section: "Metadata",
        name: "Use .xmp sidecar files",
        explanation: "Allows rating and tagging RAW, HEIC, AVIF, and other formats",
        keywords: "raw heic avif xmp sidecar metadata tags ratings digikam",
        fields: &["enable_xmp_sidecars"],
        indented: false,
    },
    SettingSpec {
        id: SettingId::KeepFileDate,
        tab: SettingsTab::RatingsFiles,
        section: "Metadata",
        name: "Keep the file date when rating",
        explanation: "Otherwise a rated image counts as modified today",
        keywords: "mtime timestamp modified date preserve rating",
        fields: &["preserve_mtime_on_rate"],
        indented: false,
    },
    SettingSpec {
        id: SettingId::AutoAdvance,
        tab: SettingsTab::RatingsFiles,
        section: "Culling",
        name: "Go to the next image after rating",
        explanation: "Automatically step forward after assigning stars, flags, or labels",
        keywords: "auto advance next photo cull rate speed",
        fields: &["auto_advance_on_rate"],
        indented: false,
    },
    SettingSpec {
        id: SettingId::AskRotations,
        tab: SettingsTab::RatingsFiles,
        section: "Rotated images",
        name: "Ask to save rotations before closing",
        explanation: "Otherwise unsaved rotations are discarded on close",
        keywords: "rotate flip exif orientation save prompt close",
        fields: &["ask_to_save_rotations"],
        indented: false,
    },
    // 6. Mouse & keys
    SettingSpec {
        id: SettingId::Wheel,
        tab: SettingsTab::MouseKeys,
        section: "Mouse & trackpad",
        name: "Mouse wheel",
        explanation: "Ctrl and the wheel always zoom",
        keywords: "scroll wheel zoom next previous navigate",
        fields: &["wheel_behavior"],
        indented: false,
    },
    SettingSpec {
        id: SettingId::DoubleClick,
        tab: SettingsTab::MouseKeys,
        section: "Mouse & trackpad",
        name: "Double-click on image",
        explanation: "Action when double-clicking while viewing an image",
        keywords: "double click fullscreen zoom 100 fit",
        fields: &["double_click_action"],
        indented: false,
    },
    SettingSpec {
        id: SettingId::TrackpadPan,
        tab: SettingsTab::MouseKeys,
        section: "Mouse & trackpad",
        name: "Move the image with two fingers",
        explanation: "Pan zoomed images with two-finger trackpad scrolling",
        keywords: "touchpad trackpad pan gestures scroll",
        fields: &["trackpad_pan"],
        indented: false,
    },
    SettingSpec {
        id: SettingId::TrackpadZoom,
        tab: SettingsTab::MouseKeys,
        section: "Mouse & trackpad",
        name: "Trackpad zoom modifier",
        explanation: "Hold this key while scrolling on a trackpad to zoom",
        keywords: "touchpad trackpad zoom ctrl alt shift modifier",
        fields: &["trackpad_zoom_modifier"],
        indented: true,
    },
    SettingSpec {
        id: SettingId::EscapeKey,
        tab: SettingsTab::MouseKeys,
        section: "Keys",
        name: "Esc key",
        explanation: "One step back leaves fullscreen, then returns to the grid you came from",
        keywords: "escape esc back close fullscreen grid",
        fields: &["escape_key"],
        indented: false,
    },
    SettingSpec {
        id: SettingId::ExcludeClick,
        tab: SettingsTab::MouseKeys,
        section: "Keys",
        name: "Exclude with",
        explanation: "Hides matching photos when clicking in Browse, filters, or library folders",
        keywords: "exclude not alt ctrl shift middle click mouse filter browse",
        fields: &["exclude_click"],
        indented: false,
    },
    SettingSpec {
        id: SettingId::ResetKeybinds,
        tab: SettingsTab::MouseKeys,
        section: "Shortcuts",
        name: "Keyboard shortcuts",
        explanation: "Click a shortcut to rebind it, press Del or ✕ to clear, or click the dot to reset",
        keywords: "keybinds hotkeys keys shortcuts unbind clear reset",
        fields: &["keybinds"],
        indented: false,
    },
    // 7. Toolbar & menus
    SettingSpec {
        id: SettingId::Toolbar,
        tab: SettingsTab::ToolbarMenus,
        section: "Toolbar",
        name: "Show the toolbar",
        explanation: "Top action bar with view, filter, and sort buttons",
        keywords: "toolbar top bar buttons show hide",
        fields: &["toolbar_visible"],
        indented: false,
    },
    SettingSpec {
        id: SettingId::ToolbarButtons,
        tab: SettingsTab::ToolbarMenus,
        section: "Toolbar",
        name: "Toolbar buttons",
        explanation: "Choose which buttons appear in the top toolbar",
        keywords: "toolbar icons buttons customize show hide",
        fields: &["hidden_toolbar_items"],
        indented: true,
    },
    SettingSpec {
        id: SettingId::ContextMenu,
        tab: SettingsTab::ToolbarMenus,
        section: "Context menu",
        name: "Right-click menu entries",
        explanation: "Unneeded entries are omitted automatically; everything stays in menus or shortcuts",
        keywords: "context menu right click popup customize",
        fields: &["hidden_menu_items"],
        indented: false,
    },
    SettingSpec {
        id: SettingId::TitlebarSeparator,
        tab: SettingsTab::ToolbarMenus,
        section: "Title bar",
        name: "Title bar separator",
        explanation: "Character shown between fields in the window title",
        keywords: "titlebar separator divider pipe dot dash slash",
        fields: &["titlebar_separator"],
        indented: false,
    },
    SettingSpec {
        id: SettingId::TitlebarFields,
        tab: SettingsTab::ToolbarMenus,
        section: "Title bar",
        name: "Title bar content",
        explanation: "Click to show or hide fields; drag to reorder",
        keywords: "titlebar window title filename zoom exif dimensions reorder",
        fields: &["titlebar_fields", "titlebar_field_order"],
        indented: false,
    },
    // 8. Backup & reset
    SettingSpec {
        id: SettingId::BackupFile,
        tab: SettingsTab::Backup,
        section: "Settings file",
        name: "Export or import settings",
        explanation: "Save or load settings, shortcuts, library folders, albums, and saved searches",
        keywords: "backup export import json save restore transfer albums searches",
        fields: &[],
        indented: false,
    },
    SettingSpec {
        id: SettingId::ResetAll,
        tab: SettingsTab::Backup,
        section: "Reset",
        name: "Reset all settings",
        explanation: "Restores every setting to default; library folders and recent tags are kept",
        keywords: "reset defaults factory clear wipe",
        fields: &[],
        indented: false,
    },
];

impl SettingId {
    fn is_disabled(self, c: &AppConfig) -> bool {
        match self {
            Self::StartViewForImages => c.start_view_for(false) == StartView::Image,
            Self::GalleryNames => !c.gallery_visible,
            Self::LibraryRemoveButton
            | Self::ClickDeselects
            | Self::CtrlTabSkipCollapsed
            | Self::FoldersPanel
            | Self::StackBursts
            | Self::LibraryNames
            | Self::HideRejectedLibrary => !c.grid_views.has_library(),
            Self::OverviewNames | Self::HideRejectedOverview => !c.grid_views.has_overview(),
            Self::TrackpadZoom => !c.trackpad_pan,
            Self::ToolbarButtons => !c.toolbar_visible,
            _ => false,
        }
    }

    fn is_modified(self, c: &AppConfig, d: &AppConfig) -> bool {
        match self {
            Self::StartView => c.start_view != d.start_view,
            Self::StartViewForImages => c.start_view_for_images != d.start_view_for_images,
            Self::SingleInstance => c.single_instance != d.single_instance,
            Self::Toasts => c.show_toasts != d.show_toasts,
            Self::DefaultApp | Self::BackupFile | Self::ResetAll | Self::ResetKeybinds => false,
            #[cfg(windows)]
            Self::FileManager => c.file_manager != d.file_manager,
            Self::Theme => c.interface_theme != d.interface_theme,
            Self::Background => {
                c.canvas_background != d.canvas_background
                    || (c.canvas_background == CanvasBackground::Custom
                        && c.custom_background != d.custom_background)
                    || c.overview_background != d.overview_background
                    || c.library_background != d.library_background
            }
            Self::Accent => {
                c.accent_color != d.accent_color
                    || (c.accent_color == AccentColor::Custom && c.custom_accent != d.custom_accent)
            }
            Self::LongNames => c.long_names != d.long_names,
            Self::Loop => c.gallery_overflow != d.gallery_overflow,
            Self::HideRejectedViewing => c.hide_rejected_viewing != d.hide_rejected_viewing,
            Self::GalleryStrip => c.gallery_visible != d.gallery_visible,
            Self::GalleryNames => c.gallery_filenames != d.gallery_filenames,
            Self::Slideshow => c.slideshow_interval_ms != d.slideshow_interval_ms,
            Self::Checkerboard => c.checkerboard_transparency != d.checkerboard_transparency,
            Self::ViewerPropertiesPanel => c.viewer_properties_panel != d.viewer_properties_panel,
            Self::GridViews => c.grid_views != d.grid_views,
            Self::LibraryRemoveButton => c.library_remove_button != d.library_remove_button,
            Self::ClickDeselects => c.library_click_deselects != d.library_click_deselects,
            Self::CtrlTabSkipCollapsed => c.ctrl_tab_skip_collapsed != d.ctrl_tab_skip_collapsed,
            Self::FoldersPanel => {
                Switch::FoldersPanel.is_on(c) != Switch::FoldersPanel.is_on(d)
            }
            Self::BrowsePanel => {
                Switch::BrowsePanel.is_on(c) != Switch::BrowsePanel.is_on(d)
            }
            Self::PropertiesPanel => {
                Switch::PropertiesPanel.is_on(c) != Switch::PropertiesPanel.is_on(d)
            }
            Self::Videos => c.videos != d.videos,
            Self::StackPairs => c.stack_pairs != d.stack_pairs,
            Self::StackBursts => c.stack_bursts != d.stack_bursts,
            Self::DateHeadings => c.date_headings != d.date_headings,
            Self::HideRejectedOverview => c.hide_rejected_overview != d.hide_rejected_overview,
            Self::HideRejectedLibrary => c.hide_rejected_library != d.hide_rejected_library,
            Self::OverviewNames => c.grid_filenames(false) != d.grid_filenames(false),
            Self::LibraryNames => c.grid_filenames(true) != d.grid_filenames(true),
            Self::StarBadges => c.gallery_star_badges != d.gallery_star_badges,
            Self::FlagDots => c.gallery_flag_dots != d.gallery_flag_dots,
            Self::AcceptedBorder => c.gallery_accepted_border != d.gallery_accepted_border,
            Self::DimRejected => c.gallery_rejected_dim != d.gallery_rejected_dim,
            Self::FillThumbnails => c.gallery_thumbnail_fill != d.gallery_thumbnail_fill,
            Self::Sidecars => c.enable_xmp_sidecars != d.enable_xmp_sidecars,
            Self::KeepFileDate => c.preserve_mtime_on_rate != d.preserve_mtime_on_rate,
            Self::AutoAdvance => c.auto_advance_on_rate != d.auto_advance_on_rate,
            Self::AskRotations => c.ask_to_save_rotations != d.ask_to_save_rotations,
            Self::Wheel => c.wheel_behavior != d.wheel_behavior,
            Self::DoubleClick => c.double_click_action != d.double_click_action,
            Self::TrackpadPan => c.trackpad_pan != d.trackpad_pan,
            Self::TrackpadZoom => c.trackpad_zoom_modifier != d.trackpad_zoom_modifier,
            Self::EscapeKey => c.escape_key != d.escape_key,
            Self::ExcludeClick => c.exclude_click != d.exclude_click,
            Self::Toolbar => c.toolbar_visible != d.toolbar_visible,
            Self::ToolbarButtons => c.hidden_toolbar_items != d.hidden_toolbar_items,
            Self::ContextMenu => c.hidden_menu_items != d.hidden_menu_items,
            Self::TitlebarSeparator => c.titlebar_separator != d.titlebar_separator,
            Self::TitlebarFields => {
                c.titlebar_fields != d.titlebar_fields
                    || c.titlebar_field_order != d.titlebar_field_order
            }
        }
    }

    fn reset(self, core: &mut AppCore, out: &mut SettingsOutcome) {
        let d = AppConfig::default();
        let c = &mut core.config;
        match self {
            Self::StartView => c.start_view = d.start_view,
            Self::StartViewForImages => c.start_view_for_images = d.start_view_for_images,
            Self::SingleInstance => {
                c.single_instance = d.single_instance;
                out.sync_single_instance = true;
            }
            Self::Toasts => c.show_toasts = d.show_toasts,
            Self::DefaultApp | Self::BackupFile | Self::ResetAll | Self::ResetKeybinds => {}
            #[cfg(windows)]
            Self::FileManager => {
                c.file_manager = d.file_manager;
                c.rustyfiles_path = d.rustyfiles_path;
            }
            Self::Theme => c.interface_theme = d.interface_theme,
            Self::Background => {
                c.canvas_background = d.canvas_background;
                c.custom_background = d.custom_background;
                c.overview_background = d.overview_background;
                c.overview_custom_background = d.overview_custom_background;
                c.library_background = d.library_background;
                c.library_custom_background = d.library_custom_background;
            }
            Self::Accent => {
                c.accent_color = d.accent_color;
                c.custom_accent = d.custom_accent;
            }
            Self::LongNames => c.long_names = d.long_names,
            Self::Loop => {
                c.gallery_overflow = d.gallery_overflow;
                out.reschedule_prefetch = true;
            }
            Self::HideRejectedViewing => {
                c.hide_rejected_viewing = d.hide_rejected_viewing;
                core.rejected_hide_setting_changed();
                out.rebuild_filter = true;
                out.update_title = true;
            }
            Self::GalleryStrip => {
                c.gallery_visible = d.gallery_visible;
                out.refit = true;
                out.sync_gallery = true;
                out.update_title = true;
            }
            Self::GalleryNames => c.gallery_filenames = d.gallery_filenames,
            Self::Slideshow => {
                c.slideshow_interval_ms = d.slideshow_interval_ms;
                out.update_slideshow_timer = true;
            }
            Self::Checkerboard => c.checkerboard_transparency = d.checkerboard_transparency,
            Self::ViewerPropertiesPanel => {
                c.viewer_properties_panel = d.viewer_properties_panel;
                out.refit = true;
            }
            Self::GridViews => c.grid_views = d.grid_views,
            Self::LibraryRemoveButton => c.library_remove_button = d.library_remove_button,
            Self::ClickDeselects => c.library_click_deselects = d.library_click_deselects,
            Self::CtrlTabSkipCollapsed => c.ctrl_tab_skip_collapsed = d.ctrl_tab_skip_collapsed,
            Self::FoldersPanel => {
                if let Some(slot) = c.panels.iter_mut().find(|s| s.id == PanelId::Folders) {
                    slot.shown = default_panels().iter().any(|s| s.id == PanelId::Folders && s.shown);
                }
                out.relayout_overview = true;
            }
            Self::BrowsePanel => {
                if let Some(slot) = c.panels.iter_mut().find(|s| s.id == PanelId::Browse) {
                    slot.shown = default_panels().iter().any(|s| s.id == PanelId::Browse && s.shown);
                }
                out.relayout_overview = true;
            }
            Self::PropertiesPanel => {
                if let Some(slot) = c.panels.iter_mut().find(|s| s.id == PanelId::Properties) {
                    slot.shown =
                        default_panels().iter().any(|s| s.id == PanelId::Properties && s.shown);
                }
                core.properties.invalidate();
                core.sync_properties();
                out.relayout_overview = true;
            }
            Self::Videos => {
                c.videos = d.videos;
                core.sync_library_folders();
                out.rescan_folder = core.library.is_none();
            }
            Self::StackPairs => {
                c.stack_pairs = d.stack_pairs;
                core.folder_index.follow_config(&core.config);
                core.resort_shown();
                out.rebuild_filter = true;
                out.relayout_overview = true;
            }
            Self::StackBursts => {
                c.stack_bursts = d.stack_bursts;
                core.resort_library();
                out.relayout_overview = true;
            }
            Self::DateHeadings => {
                c.date_headings = d.date_headings;
                core.folder_index.follow_config(&core.config);
                core.resort_shown();
                out.relayout_overview = true;
            }
            Self::HideRejectedOverview => {
                c.hide_rejected_overview = d.hide_rejected_overview;
                core.rejected_hide_setting_changed();
                out.rebuild_filter = true;
                out.relayout_overview = true;
                out.update_title = true;
            }
            Self::HideRejectedLibrary => {
                c.hide_rejected_library = d.hide_rejected_library;
                core.rejected_hide_setting_changed();
                out.rebuild_filter = true;
                out.relayout_overview = true;
                out.update_title = true;
            }
            Self::OverviewNames => c.overview_filenames = d.overview_filenames,
            Self::LibraryNames => c.library_filenames = d.library_filenames,
            Self::StarBadges => c.gallery_star_badges = d.gallery_star_badges,
            Self::FlagDots => c.gallery_flag_dots = d.gallery_flag_dots,
            Self::AcceptedBorder => c.gallery_accepted_border = d.gallery_accepted_border,
            Self::DimRejected => c.gallery_rejected_dim = d.gallery_rejected_dim,
            Self::FillThumbnails => c.gallery_thumbnail_fill = d.gallery_thumbnail_fill,
            Self::Sidecars => {
                c.enable_xmp_sidecars = d.enable_xmp_sidecars;
                core.properties.invalidate();
                core.sync_properties();
            }
            Self::KeepFileDate => c.preserve_mtime_on_rate = d.preserve_mtime_on_rate,
            Self::AutoAdvance => c.auto_advance_on_rate = d.auto_advance_on_rate,
            Self::AskRotations => c.ask_to_save_rotations = d.ask_to_save_rotations,
            Self::Wheel => c.wheel_behavior = d.wheel_behavior,
            Self::DoubleClick => c.double_click_action = d.double_click_action,
            Self::TrackpadPan => c.trackpad_pan = d.trackpad_pan,
            Self::TrackpadZoom => c.trackpad_zoom_modifier = d.trackpad_zoom_modifier,
            Self::EscapeKey => c.escape_key = d.escape_key,
            Self::ExcludeClick => c.exclude_click = d.exclude_click,
            Self::Toolbar => {
                c.toolbar_visible = d.toolbar_visible;
                out.refit = true;
                out.relayout_overview = true;
                out.update_title = true;
            }
            Self::ToolbarButtons => c.hidden_toolbar_items = d.hidden_toolbar_items,
            Self::ContextMenu => c.hidden_menu_items = d.hidden_menu_items,
            Self::TitlebarSeparator => {
                c.titlebar_separator = d.titlebar_separator;
                out.update_title = true;
            }
            Self::TitlebarFields => {
                c.titlebar_fields = d.titlebar_fields;
                c.titlebar_field_order = d.titlebar_field_order;
                out.update_title = true;
            }
        }
    }
}

/// Which custom colour a slider changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorTarget {
    Background(BackgroundView),
    Accent,
}

impl ColorTarget {
    fn color(self, config: &mut AppConfig) -> &mut CustomColor {
        match self {
            Self::Background(view) => config.custom_background_mut(view),
            Self::Accent => &mut config.custom_accent,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SettingsHit {
    Backdrop,
    Close,
    SearchInput,
    ClearSearch,
    Tab(SettingsTab),
    ResetSetting(SettingId),
    Switch(Switch),
    SetGridViews(GridViews),
    SetStartView(StartView),
    SetDateHeadings(DateHeadings),
    SetVideos(ShowVideos),
    SetRemoveButton(RemoveButton),
    SetLongNames(LongNames),
    SetEscapeKey(EscapeKey),
    SetExcludeClick(ExcludeClick),
    SetTheme(InterfaceTheme),
    SetBgView(BackgroundView),
    SetBgSameAsViewing(BackgroundView),
    SetBackground(CanvasBackground),
    SetAccent(AccentColor),
    ColorSlider { target: ColorTarget, part: ColorPart, track: DipRect },
    ToolbarItem(ToolbarItem),
    ShowAllToolbarItems,
    MenuItem(MenuItem),
    ShowAllMenuItems,
    DefaultMenuItems,
    SetDoubleClick(DoubleClickAction),
    SetWheel(WheelBehavior),
    SetTrackpadZoom(TrackpadZoomModifier),
    SetSlideshowInterval(u32),
    #[cfg_attr(not(windows), allow(dead_code))]
    SetFileManager(FileManagerPreference),
    #[cfg_attr(not(windows), allow(dead_code))]
    PickRustyFilesPath,
    RegisterDefaultApp,
    UnregisterDefaultApp,
    TitlebarRow { field: TitlebarField, index: usize },
    SetSeparator(&'static str),
    CaptureKeybind(Action),
    ClearKeybind(Action),
    ResetKeybind(Action),
    ResetKeybinds,
    ExportConfig,
    ImportConfig,
    ResetAll,
}

/// Something in the dialog that follows the mouse while the button is down.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SettingsDrag {
    TitlebarRow { field: TitlebarField, from: usize, start_y: f32, y: f32, insert: usize, moved: bool },
    Color { target: ColorTarget, part: ColorPart, track: DipRect },
}

#[derive(Debug, Clone)]
pub struct SettingsState {
    pub open: bool,
    pub tab: SettingsTab,
    pub bg_view: BackgroundView,
    pub search: SearchBarState,
    pub scroll_y_dip: f32,
    pub capturing_action: Option<Action>,
    pub drag: Option<SettingsDrag>,
    hovered: Option<SettingsHit>,
    /// "Reset all settings" was clicked once.
    confirm_reset: bool,
}

impl Default for SettingsState {
    fn default() -> Self {
        Self {
            open: false,
            tab: SettingsTab::General,
            bg_view: BackgroundView::Viewing,
            search: SearchBarState::default(),
            scroll_y_dip: 0.0,
            capturing_action: None,
            drag: None,
            hovered: None,
            confirm_reset: false,
        }
    }
}

/// What the window has to do after a click in the settings.
#[derive(Debug, Default)]
pub struct SettingsOutcome {
    pub sync_single_instance: bool,
    pub refit: bool,
    pub sync_gallery: bool,
    pub relayout_overview: bool,
    pub rescan_folder: bool,
    pub rebuild_filter: bool,
    pub reschedule_prefetch: bool,
    pub update_slideshow_timer: bool,
    pub update_title: bool,
    pub capture_mouse: bool,
    pub toast: Option<&'static str>,
    /// Needs a dialog or the system: done by the window itself.
    pub platform_hit: Option<SettingsHit>,
}

const SEPARATORS: [(&str, &str); 4] =
    [("  |  ", "|"), ("  •  ", "•"), ("  -  ", "-"), ("  /  ", "/")];

const HEADER_H: f32 = 54.0;
const ROW_H: f32 = 36.0;
const ROW_GAP: f32 = 4.0;
const TAB_H: f32 = 32.0;
const INDENT_W: f32 = 16.0;
/// Distance between the draggable rows of the title bar.
const DRAG_PITCH: f32 = ROW_H + ROW_GAP;

/// Rough width of `text`, enough to size a button.
fn text_w(text: &str) -> f32 {
    text.chars().count() as f32 * 6.8
}

/// Returns whether all whitespace-separated words in `query` appear in the haystack.
fn matches_query(query: &str, fields: &[&str]) -> bool {
    let words: Vec<String> = query
        .split_whitespace()
        .map(|w| w.to_lowercase())
        .collect();
    if words.is_empty() {
        return true;
    }
    let hay = fields.join(" ").to_lowercase();
    words.iter().all(|w| hay.contains(w.as_str()))
}

/// Places controls from top to bottom.
struct Page<'a> {
    panel: Panel,
    hits: Vec<(DipRect, SettingsHit)>,
    hovered: Option<&'a SettingsHit>,
    left: f32,
    width: f32,
    y: f32,
    indent: f32,
    disabled: bool,
    titlebar_top: f32,
}

impl Page<'_> {
    fn row_left(&self) -> f32 {
        self.left + self.indent
    }

    fn row_width(&self) -> f32 {
        (self.width - self.indent).max(60.0)
    }

    fn row(&self, height: f32) -> DipRect {
        DipRect::new(self.row_left(), self.y, self.row_width(), height)
    }

    fn is_hovered(&self, hit: &SettingsHit) -> bool {
        self.hovered == Some(hit)
    }

    /// Draws the clickable modified-from-default dot in the left margin of a row.
    fn reset_dot(&mut self, cy: f32, hit: SettingsHit) {
        let dot_x = self.left - 10.0;
        let area = DipRect::new(dot_x - 8.0, cy - 8.0, 16.0, 16.0);
        if self.is_hovered(&hit) {
            self.panel.dot(dot_x, cy, 6.0, Ink::Hover, true);
            self.panel.dot(dot_x, cy, 4.0, Ink::AccentBorder, true);
        } else {
            self.panel.dot(dot_x, cy, 3.2, Ink::AccentBorder, true);
        }
        self.hits.push((area, hit));
    }

    /// Row background; returns whether the mouse is on it.
    fn card(&mut self, rect: DipRect, hit: Option<&SettingsHit>) -> bool {
        let hovered = !self.disabled && hit.is_some_and(|hit| self.is_hovered(hit));
        let fill = if hovered { Ink::Hover } else { Ink::Pill };
        self.panel.boxed(rect, 6.0, Some(fill), None);
        if self.indent > 0.0 {
            let guide = DipRect::new(self.left + 6.0, rect.top + 4.0, 1.5, (rect.height() - 8.0).max(2.0));
            self.panel.boxed(guide, 0.75, Some(Ink::Border), None);
        }
        hovered
    }

    fn heading(&mut self, text: &str) {
        self.y += 10.0;
        let rect = DipRect::new(self.left, self.y, self.width, 20.0);
        self.panel.text(rect, text, TextStyle::Title, Ink::Text);
        self.y += 26.0;
    }

    fn note(&mut self, text: &str) {
        let w = self.row_width();
        let per_line = ((w / 5.9) as usize).max(12);
        let mut line = String::new();
        let mut words = text.split(' ').peekable();
        while let Some(word) = words.next() {
            line.push_str(word);
            let len = line.chars().count();
            if words.peek().is_some_and(|next| len + 1 + next.chars().count() <= per_line) {
                line.push(' ');
                continue;
            }
            let rect = DipRect::new(self.row_left() + 2.0, self.y, (w - 2.0).max(20.0), 16.0);
            let ink = if self.disabled { Ink::Dim } else { Ink::Muted };
            self.panel.text(rect, std::mem::take(&mut line), TextStyle::Small, ink);
            self.y += 18.0;
        }
        self.y += 4.0;
    }

    fn switch_row(
        &mut self,
        config: &AppConfig,
        switch: Switch,
        label: &str,
        hint: &str,
        reset: Option<SettingsHit>,
    ) {
        let height = if hint.is_empty() { ROW_H } else { ROW_H + 12.0 };
        let row = self.row(height);
        let hit = SettingsHit::Switch(switch);
        self.card(row, Some(&hit));
        let text = DipRect::new(row.left + 12.0, row.top, (row.width() - 72.0).max(20.0), height);
        let title_ink = if self.disabled { Ink::Dim } else { Ink::Text };
        let hint_ink = if self.disabled { Ink::Dim } else { Ink::Muted };
        if hint.is_empty() {
            self.panel.text(text, label, TextStyle::Body, title_ink);
        } else {
            let (top, below) = (text.top + 5.0, text.top + 24.0);
            self.panel.text(DipRect::new(text.left, top, text.width(), 20.0), label, TextStyle::Body, title_ink);
            self.panel.text(DipRect::new(text.left, below, text.width(), 16.0), hint, TextStyle::Small, hint_ink);
        }
        let cy = (row.top + row.bottom) * 0.5;
        let track = DipRect::new(row.right - 48.0, cy - 9.0, 36.0, 18.0);
        if switch.is_on(config) && !self.disabled {
            self.panel.boxed(track, 9.0, Some(Ink::AccentBorder), None);
            self.panel.dot(track.right - 9.0, cy, 5.5, Ink::Knob, true);
        } else if switch.is_on(config) {
            self.panel.boxed(track, 9.0, Some(Ink::Border), None);
            self.panel.dot(track.right - 9.0, cy, 5.0, Ink::Dim, true);
        } else {
            let stroke = if self.disabled { Ink::Border } else { Ink::Muted };
            self.panel.boxed(track, 9.0, None, Some((stroke, 1.25)));
            self.panel.dot(track.left + 9.0, cy, 4.5, stroke, true);
        }
        if !self.disabled {
            self.hits.push((row, hit));
        }
        if let Some(reset_hit) = reset {
            self.reset_dot(cy, reset_hit);
        }
        self.y += height + ROW_GAP;
    }

    fn button_at(&mut self, rect: DipRect, label: &str, active: bool, hit: SettingsHit) {
        let (fill, stroke, text_ink) = if self.disabled {
            (Some(Ink::Card), Ink::Border, Ink::Dim)
        } else if active {
            (Some(Ink::Accent), Ink::AccentBorder, Ink::Text)
        } else if self.is_hovered(&hit) {
            (Some(Ink::Hover), Ink::Border, Ink::Text)
        } else {
            (Some(Ink::Card), Ink::Border, Ink::Text)
        };
        self.panel.boxed(rect, 5.0, fill, Some((stroke, 1.0)));
        self.panel.text(rect, label, TextStyle::BodyCenter, text_ink);
        if !self.disabled {
            self.hits.push((rect, hit));
        }
    }

    /// Label + optional explanation with choice buttons on the right (or below where narrow).
    fn choice_row(
        &mut self,
        label: &str,
        hint: &str,
        options: Vec<(&str, bool, SettingsHit)>,
        reset: Option<SettingsHit>,
    ) {
        const GAP: f32 = 6.0;
        let rw = self.row_width();
        let widths: Vec<f32> =
            options.iter().map(|(text, ..)| (text_w(text) + 22.0).max(44.0)).collect();
        let total = widths.iter().sum::<f32>() + GAP * (widths.len().max(1) - 1) as f32;
        let one_line = text_w(label) + total + 40.0 <= rw;
        let scale = ((rw - 24.0) / total.max(1.0)).min(1.0);
        let top_h = if hint.is_empty() { ROW_H } else { ROW_H + 10.0 };
        let height = if one_line { top_h } else { top_h + 30.0 };
        let row = self.row(height);
        self.card(row, None);
        let title_ink = if self.disabled { Ink::Dim } else { Ink::Text };
        let hint_ink = if self.disabled { Ink::Dim } else { Ink::Muted };
        let label_w = if one_line {
            (row.width() - total - 28.0).max(40.0)
        } else {
            (row.width() - 24.0).max(40.0)
        };
        if hint.is_empty() {
            self.panel.text(
                DipRect::new(row.left + 12.0, row.top, label_w, ROW_H),
                label,
                TextStyle::Body,
                title_ink,
            );
        } else {
            self.panel.text(
                DipRect::new(row.left + 12.0, row.top + 5.0, label_w, 20.0),
                label,
                TextStyle::Body,
                title_ink,
            );
            self.panel.text(
                DipRect::new(row.left + 12.0, row.top + 24.0, label_w, 16.0),
                hint,
                TextStyle::Small,
                hint_ink,
            );
        }
        let (mut x, y) = if one_line {
            (row.right - 8.0 - total, row.top + (top_h - (ROW_H - 10.0)) * 0.5)
        } else {
            (row.left + 12.0, row.top + top_h - 2.0)
        };
        for ((text, active, hit), w) in options.into_iter().zip(widths) {
            let gap = GAP * scale;
            self.button_at(DipRect::new(x, y, w * scale, ROW_H - 10.0), text, active, hit);
            x += w * scale + gap;
        }
        if let Some(reset_hit) = reset {
            self.reset_dot(row.top + top_h * 0.5, reset_hit);
        }
        self.y += height + ROW_GAP;
    }

    fn buttons(&mut self, buttons: Vec<(&str, bool, SettingsHit)>) {
        let mut x = self.row_left();
        let right = self.row_left() + self.row_width();
        for (label, active, hit) in buttons {
            let w = (text_w(label) + 28.0).min(self.row_width());
            if x > self.row_left() && x + w > right {
                x = self.row_left();
                self.y += 36.0;
            }
            self.button_at(DipRect::new(x, self.y, w, 30.0), label, active, hit);
            x += w + 8.0;
        }
        self.y += 38.0;
    }

    /// Check boxes in two columns.
    fn checks(&mut self, items: Vec<(&str, bool, SettingsHit)>) {
        const GAP: f32 = 4.0;
        const H: f32 = 28.0;
        let rw = self.row_width();
        let columns = if rw >= 380.0 { 2 } else { 1 };
        let w = (rw - GAP * (columns - 1) as f32) / columns as f32;
        let rows = items.len().div_ceil(columns);
        for (i, (label, on, hit)) in items.into_iter().enumerate() {
            let rect = DipRect::new(
                self.row_left() + (i % columns) as f32 * (w + GAP),
                self.y + (i / columns) as f32 * (H + GAP),
                w,
                H,
            );
            self.card(rect, Some(&hit));
            let mark = DipRect::new(rect.left + 10.0, rect.top + 7.0, 14.0, 14.0);
            self.panel.checkbox(mark, on);
            let text = DipRect::new(rect.left + 32.0, rect.top, (rect.width() - 38.0).max(16.0), H);
            let ink = if self.disabled {
                Ink::Dim
            } else if on {
                Ink::Text
            } else {
                Ink::Muted
            };
            self.panel.text(text, label, TextStyle::Body, ink);
            if !self.disabled {
                self.hits.push((rect, hit));
            }
        }
        self.y += rows as f32 * (H + GAP) + 2.0;
    }

    /// Colours to choose from.
    fn swatches(&mut self, items: Vec<(&str, [f32; 4], bool, SettingsHit)>) {
        const W: f32 = 78.0;
        const GAP: f32 = 8.0;
        const PITCH: f32 = 60.0;
        let rw = self.row_width();
        let columns = (((rw + GAP) / (W + GAP)).floor() as usize).max(1);
        let rows = items.len().div_ceil(columns);
        for (i, (label, [r, g, b, _], active, hit)) in items.into_iter().enumerate() {
            let x = self.row_left() + (i % columns) as f32 * (W + GAP);
            let y = self.y + (i / columns) as f32 * PITCH;
            let color = DipRect::new(x + 2.0, y + 2.0, W - 4.0, 32.0);
            let stroke = match (active, self.is_hovered(&hit)) {
                (true, _) => (Ink::AccentBorder, 2.5),
                (_, true) => (Ink::Muted, 1.5),
                _ => (Ink::Border, 1.0),
            };
            self.panel.boxed(color, 6.0, Some(Ink::Rgb([r, g, b])), Some(stroke));
            let ink = if active { Ink::Text } else { Ink::Muted };
            let name = DipRect::new(x, y + 37.0, W, 16.0);
            self.panel.text(name, label, TextStyle::SmallCenter, ink);
            self.hits.push((DipRect::new(x, y, W, 54.0), hit));
        }
        self.y += rows as f32 * PITCH + 2.0;
    }

    fn color_sliders(&mut self, target: ColorTarget, color: CustomColor) {
        const STEPS: usize = 36;
        for part in ColorPart::ALL {
            let row = self.row(26.0);
            let label = DipRect::new(row.left + 2.0, row.top, 84.0, row.height());
            self.panel.text(label, part.label(), TextStyle::Small, Ink::Muted);
            let track =
                DipRect::new(row.left + 92.0, row.top + 8.0, (row.width() - 104.0).max(40.0), 10.0);
            let step_w = track.width() / STEPS as f32;
            for i in 0..STEPS {
                let [r, g, b, _] =
                    color.with_part(part, i as f32 / (STEPS - 1) as f32).rgba();
                let x = track.left + i as f32 * step_w;
                let w = (step_w + 0.6).min(track.right - x);
                let step = DipRect::new(x, track.top, w, track.height());
                self.panel.boxed(step, 0.0, Some(Ink::Rgb([r, g, b])), None);
            }
            self.panel.boxed(track, 2.0, None, Some((Ink::Border, 1.0)));
            let x = track.left + track.width() * color.part(part);
            self.panel.dot(x, row.top + 13.0, 7.0, Ink::Knob, true);
            self.panel.dot(x, row.top + 13.0, 7.0, Ink::Rgb([0.25; 3]), false);
            let hit = SettingsHit::ColorSlider { target, part, track };
            let area = DipRect::new(track.left - 8.0, row.top, track.width() + 16.0, row.height());
            self.hits.push((area, hit));
            self.y += 28.0;
        }
        self.y += 4.0;
    }

    fn shortcut_row(
        &mut self,
        action: Action,
        chord: &KeyChord,
        default_chord: Option<&KeyChord>,
        capturing: bool,
    ) {
        let row = self.row(32.0);
        let clear_w = if !chord.is_none() && !capturing { 24.0 } else { 0.0 };
        let badge_w = ((row.width() - clear_w) * 0.46).clamp(72.0, 140.0);
        self.card(row, None);
        let label = DipRect::new(
            row.left + 12.0,
            row.top,
            (row.width() - badge_w - clear_w - 22.0).max(40.0),
            32.0,
        );
        self.panel.text(label, action.label(), TextStyle::Body, Ink::Text);

        let badge_right = row.right - 4.0 - if clear_w > 0.0 { clear_w + 4.0 } else { 0.0 };
        let badge = DipRect::new(badge_right - badge_w, row.top + 3.0, badge_w, 26.0);
        let (text, text_ink) = if capturing {
            ("Press keys…".to_string(), Ink::Text)
        } else if chord.is_none() {
            ("None".to_string(), Ink::Dim)
        } else {
            (chord.display(), Ink::Text)
        };
        let cap_hit = SettingsHit::CaptureKeybind(action);
        let (fill, stroke) = if capturing {
            (Some(Ink::Accent), Ink::AccentBorder)
        } else if self.is_hovered(&cap_hit) {
            (Some(Ink::Hover), Ink::Border)
        } else {
            (Some(Ink::Card), Ink::Border)
        };
        self.panel.boxed(badge, 5.0, fill, Some((stroke, 1.0)));
        self.panel.text(badge, text, TextStyle::BodyCenter, text_ink);
        self.hits.push((badge, cap_hit));

        if clear_w > 0.0 {
            let clr = DipRect::new(row.right - clear_w - 4.0, row.top + 4.0, clear_w, 24.0);
            let clr_hit = SettingsHit::ClearKeybind(action);
            let hov = self.is_hovered(&clr_hit);
            if hov {
                self.panel.boxed(clr, 4.0, Some(Ink::Hover), None);
            }
            self.panel.text(clr, "✕", TextStyle::SmallCenter, if hov { Ink::Red } else { Ink::Dim });
            self.hits.push((clr, clr_hit));
        }

        let is_modified = default_chord.is_some_and(|d| d != chord);
        if is_modified {
            self.reset_dot(row.top + 16.0, SettingsHit::ResetKeybind(action));
        }
        self.y += 32.0 + ROW_GAP;
    }

    fn render_entry(
        &mut self,
        spec: &SettingSpec,
        state: &SettingsState,
        c: &AppConfig,
        defaults: &AppConfig,
        in_search: bool,
    ) {
        use SettingsHit as Hit;
        let prev_indent = self.indent;
        let prev_disabled = self.disabled;
        self.indent = if spec.indented && !in_search { INDENT_W } else { 0.0 };
        self.disabled = spec.id.is_disabled(c);
        let reset = spec.id.is_modified(c, defaults).then_some(Hit::ResetSetting(spec.id));

        match spec.id {
            SettingId::StartView => {
                let effective = c.start_view_for(false);
                let views = [
                    ("Image", StartView::Image, true),
                    ("Overview", StartView::Overview, c.grid_views.has_overview()),
                    ("Library", StartView::Library, c.grid_views.has_library()),
                ];
                let opts = views
                    .into_iter()
                    .filter(|(.., offered)| *offered)
                    .map(|(l, v, _)| (l, effective == v, Hit::SetStartView(v)))
                    .collect();
                self.choice_row(spec.name, spec.explanation, opts, reset);
            }
            SettingId::StartViewForImages => {
                self.switch_row(c, Switch::StartViewForImages, spec.name, spec.explanation, reset);
            }
            SettingId::SingleInstance => {
                self.switch_row(c, Switch::SingleInstance, spec.name, spec.explanation, reset);
            }
            SettingId::Toasts => {
                self.switch_row(c, Switch::Toasts, spec.name, spec.explanation, reset);
            }
            SettingId::DefaultApp => {
                self.note(spec.explanation);
                let register =
                    if cfg!(windows) { "Register and Open Default Apps" } else { "Register" };
                self.buttons(vec![
                    (register, false, Hit::RegisterDefaultApp),
                    ("Unregister", false, Hit::UnregisterDefaultApp),
                ]);
            }
            #[cfg(windows)]
            SettingId::FileManager => {
                let managers = [
                    ("Automatic", FileManagerPreference::Auto),
                    ("RustyFiles", FileManagerPreference::RustyFiles),
                    ("Explorer", FileManagerPreference::WindowsExplorer),
                ];
                self.choice_row(
                    spec.name,
                    spec.explanation,
                    managers.map(|(l, v)| (l, c.file_manager == v, Hit::SetFileManager(v))).to_vec(),
                    reset,
                );
                let path = if c.rustyfiles_path.is_empty() {
                    "RustyFiles: not found".to_string()
                } else {
                    format!("RustyFiles: {}", c.rustyfiles_path)
                };
                self.note(&path);
                self.buttons(vec![("Choose rustyfiles.exe…", false, Hit::PickRustyFilesPath)]);
            }
            SettingId::Theme => {
                self.choice_row(
                    spec.name,
                    spec.explanation,
                    InterfaceTheme::ALL
                        .map(|t| (t.label(), c.interface_theme == t, Hit::SetTheme(t)))
                        .to_vec(),
                    reset,
                );
            }
            SettingId::Background => {
                let bg_view = state.bg_view;
                self.choice_row(
                    "For",
                    spec.explanation,
                    BackgroundView::ALL
                        .map(|v| (v.label(), bg_view == v, Hit::SetBgView(v)))
                        .to_vec(),
                    reset,
                );
                let own = c.view_background_override(bg_view);
                if bg_view != BackgroundView::Viewing {
                    self.choice_row(
                        "Use",
                        "",
                        vec![("Same as viewing", own.is_none(), Hit::SetBgSameAsViewing(bg_view))],
                        None,
                    );
                }
                self.swatches(
                    CanvasBackground::ALL
                        .map(|b| {
                            let rgba = match b {
                                CanvasBackground::Custom => c.custom_background_for(bg_view).rgba(),
                                CanvasBackground::Accent => c.accent_background_rgba(),
                                preset => preset.rgba(),
                            };
                            (b.label(), rgba, own == Some(b), Hit::SetBackground(b))
                        })
                        .to_vec(),
                );
                if own == Some(CanvasBackground::Custom) {
                    self.color_sliders(
                        ColorTarget::Background(bg_view),
                        c.custom_background_for(bg_view),
                    );
                }
            }
            SettingId::Accent => {
                if let Some(reset_hit) = reset {
                    self.reset_dot(self.y + 18.0, reset_hit);
                }
                self.swatches(
                    AccentColor::ALL
                        .map(|a| {
                            let rgba = match a {
                                AccentColor::Custom => c.custom_accent.rgba(),
                                preset => preset.border_rgba(),
                            };
                            (a.label(), rgba, c.accent_color == a, Hit::SetAccent(a))
                        })
                        .to_vec(),
                );
                if c.accent_color == AccentColor::Custom {
                    self.color_sliders(ColorTarget::Accent, c.custom_accent);
                }
            }
            SettingId::LongNames => {
                let shorten = [
                    ("Middle", LongNames::Middle),
                    ("Start", LongNames::Start),
                    ("End", LongNames::End),
                    ("Each", LongNames::EachFolder),
                ];
                let hint = match c.long_names {
                    LongNames::Middle => "Photos / … / Day 1 — point to see all",
                    LongNames::Start => "… / Italy / Day 1 — point to see all",
                    LongNames::End => "Photos / 2026 / Ita… — point to see all",
                    LongNames::EachFolder => "Pho…s / 2026 / Hol…aly / Day 1",
                };
                self.choice_row(
                    spec.name,
                    hint,
                    shorten.map(|(l, v)| (l, c.long_names == v, Hit::SetLongNames(v))).to_vec(),
                    reset,
                );
            }
            SettingId::Loop => self.switch_row(c, Switch::Loop, spec.name, spec.explanation, reset),
            SettingId::HideRejectedViewing => {
                self.switch_row(c, Switch::HideRejectedViewing, spec.name, spec.explanation, reset);
            }
            SettingId::GalleryStrip => {
                self.switch_row(c, Switch::GalleryStrip, spec.name, spec.explanation, reset);
            }
            SettingId::GalleryNames => {
                self.switch_row(c, Switch::GalleryNames, spec.name, spec.explanation, reset);
            }
            SettingId::Slideshow => {
                self.choice_row(
                    spec.name,
                    spec.explanation,
                    [2u32, 3, 5, 10]
                        .iter()
                        .zip(["2 s", "3 s", "5 s", "10 s"])
                        .map(|(s, label)| {
                            let ms = s * 1000;
                            (label, c.slideshow_interval_ms == ms, Hit::SetSlideshowInterval(ms))
                        })
                        .collect(),
                    reset,
                );
            }
            SettingId::Checkerboard => {
                self.switch_row(c, Switch::Checkerboard, spec.name, spec.explanation, reset);
            }
            SettingId::ViewerPropertiesPanel => {
                self.switch_row(
                    c,
                    Switch::ViewerPropertiesPanel,
                    spec.name,
                    spec.explanation,
                    reset,
                );
            }
            SettingId::GridViews => {
                let views = [
                    ("Both", GridViews::Both),
                    ("Only overview", GridViews::OverviewOnly),
                    ("Only library", GridViews::LibraryOnly),
                ];
                self.choice_row(
                    spec.name,
                    spec.explanation,
                    views.map(|(l, v)| (l, c.grid_views == v, Hit::SetGridViews(v))).to_vec(),
                    reset,
                );
            }
            SettingId::LibraryRemoveButton => {
                let when = [
                    ("Always", RemoveButton::Always),
                    ("Hover", RemoveButton::Hover),
                    ("Never", RemoveButton::Off),
                ];
                let shown = c.library_remove_button;
                self.choice_row(
                    spec.name,
                    spec.explanation,
                    when.map(|(l, v)| (l, shown == v, Hit::SetRemoveButton(v))).to_vec(),
                    reset,
                );
            }
            SettingId::ClickDeselects => {
                self.switch_row(c, Switch::ClickDeselects, spec.name, spec.explanation, reset);
            }
            SettingId::CtrlTabSkipCollapsed => {
                self.switch_row(
                    c,
                    Switch::CtrlTabSkipCollapsed,
                    spec.name,
                    spec.explanation,
                    reset,
                );
            }
            SettingId::FoldersPanel => {
                self.switch_row(c, Switch::FoldersPanel, spec.name, spec.explanation, reset);
            }
            SettingId::BrowsePanel => {
                self.switch_row(c, Switch::BrowsePanel, spec.name, spec.explanation, reset);
            }
            SettingId::PropertiesPanel => {
                self.switch_row(c, Switch::PropertiesPanel, spec.name, spec.explanation, reset);
            }
            SettingId::Videos => {
                let videos = [
                    ("Hide", ShowVideos::Off),
                    ("Library", ShowVideos::Library),
                    ("Everywhere", ShowVideos::Everywhere),
                ];
                self.choice_row(
                    spec.name,
                    spec.explanation,
                    videos.map(|(l, v)| (l, c.videos == v, Hit::SetVideos(v))).to_vec(),
                    reset,
                );
            }
            SettingId::StackPairs => {
                self.switch_row(c, Switch::StackPairs, spec.name, spec.explanation, reset);
            }
            SettingId::StackBursts => {
                self.switch_row(c, Switch::StackBursts, spec.name, spec.explanation, reset);
            }
            SettingId::DateHeadings => {
                let headings = [
                    ("Day", DateHeadings::Day),
                    ("Month", DateHeadings::Month),
                    ("None", DateHeadings::Off),
                ];
                self.choice_row(
                    spec.name,
                    spec.explanation,
                    headings.map(|(l, v)| (l, c.date_headings == v, Hit::SetDateHeadings(v))).to_vec(),
                    reset,
                );
            }
            SettingId::HideRejectedOverview => {
                self.switch_row(c, Switch::HideRejectedOverview, spec.name, spec.explanation, reset);
            }
            SettingId::HideRejectedLibrary => {
                self.switch_row(c, Switch::HideRejectedLibrary, spec.name, spec.explanation, reset);
            }
            SettingId::OverviewNames => {
                self.switch_row(c, Switch::OverviewNames, spec.name, spec.explanation, reset);
            }
            SettingId::LibraryNames => {
                self.switch_row(c, Switch::LibraryNames, spec.name, spec.explanation, reset);
            }
            SettingId::StarBadges => {
                self.switch_row(c, Switch::StarBadges, spec.name, spec.explanation, reset);
            }
            SettingId::FlagDots => {
                self.switch_row(c, Switch::FlagDots, spec.name, spec.explanation, reset);
            }
            SettingId::AcceptedBorder => {
                self.switch_row(c, Switch::AcceptedBorder, spec.name, spec.explanation, reset);
            }
            SettingId::DimRejected => {
                self.switch_row(c, Switch::DimRejected, spec.name, spec.explanation, reset);
            }
            SettingId::FillThumbnails => {
                self.switch_row(c, Switch::FillThumbnails, spec.name, spec.explanation, reset);
            }
            SettingId::Sidecars => {
                self.switch_row(c, Switch::Sidecars, spec.name, spec.explanation, reset);
            }
            SettingId::KeepFileDate => {
                self.switch_row(c, Switch::KeepFileDate, spec.name, spec.explanation, reset);
            }
            SettingId::AutoAdvance => {
                self.switch_row(c, Switch::AutoAdvance, spec.name, spec.explanation, reset);
            }
            SettingId::AskRotations => {
                self.switch_row(c, Switch::AskRotations, spec.name, spec.explanation, reset);
            }
            SettingId::Wheel => {
                let wheel = [
                    ("Zoom", WheelBehavior::Zoom),
                    ("Prev / next", WheelBehavior::Navigate),
                ];
                self.choice_row(
                    spec.name,
                    spec.explanation,
                    wheel.map(|(l, v)| (l, c.wheel_behavior == v, Hit::SetWheel(v))).to_vec(),
                    reset,
                );
            }
            SettingId::DoubleClick => {
                let double = [
                    ("Fullscreen", DoubleClickAction::ToggleFullscreen),
                    ("Fit / 100%", DoubleClickAction::ToggleZoomFit100),
                    ("Nothing", DoubleClickAction::None),
                ];
                self.choice_row(
                    spec.name,
                    spec.explanation,
                    double.map(|(l, v)| (l, c.double_click_action == v, Hit::SetDoubleClick(v))).to_vec(),
                    reset,
                );
            }
            SettingId::TrackpadPan => {
                self.switch_row(c, Switch::TrackpadPan, spec.name, spec.explanation, reset);
            }
            SettingId::TrackpadZoom => {
                let modifiers = [
                    TrackpadZoomModifier::Ctrl,
                    TrackpadZoomModifier::Alt,
                    TrackpadZoomModifier::Shift,
                ];
                self.choice_row(
                    spec.name,
                    spec.explanation,
                    modifiers
                        .map(|m| (m.label(), c.trackpad_zoom_modifier == m, Hit::SetTrackpadZoom(m)))
                        .to_vec(),
                    reset,
                );
            }
            SettingId::EscapeKey => {
                let escape = [
                    ("Step back", EscapeKey::StepBack),
                    ("To image", EscapeKey::ToImage),
                    ("Nothing", EscapeKey::Off),
                ];
                self.choice_row(
                    spec.name,
                    spec.explanation,
                    escape.map(|(l, v)| (l, c.escape_key == v, Hit::SetEscapeKey(v))).to_vec(),
                    reset,
                );
            }
            SettingId::ExcludeClick => {
                let clicks = [
                    ExcludeClick::Alt,
                    ExcludeClick::Ctrl,
                    ExcludeClick::Shift,
                    ExcludeClick::Middle,
                ];
                self.choice_row(
                    spec.name,
                    spec.explanation,
                    clicks.map(|v| (v.label(), c.exclude_click == v, Hit::SetExcludeClick(v))).to_vec(),
                    reset,
                );
            }
            SettingId::ResetKeybinds => {
                self.note(spec.explanation);
                self.buttons(vec![("Reset All Shortcuts", false, Hit::ResetKeybinds)]);
            }
            SettingId::Toolbar => {
                self.switch_row(c, Switch::Toolbar, spec.name, spec.explanation, reset);
            }
            SettingId::ToolbarButtons => {
                if let Some(reset_hit) = reset {
                    self.reset_dot(self.y + 14.0, reset_hit);
                }
                self.checks(
                    ToolbarItem::ALL
                        .into_iter()
                        .filter(|item| match item {
                            ToolbarItem::Overview => c.grid_views.has_overview(),
                            ToolbarItem::Library => c.grid_views.has_library(),
                            _ => true,
                        })
                        .map(|item| {
                            let on = !c.hidden_toolbar_items.contains(&item);
                            (item.label(), on, Hit::ToolbarItem(item))
                        })
                        .collect(),
                );
                self.y += 4.0;
                self.buttons(vec![("Show All", false, Hit::ShowAllToolbarItems)]);
            }
            SettingId::ContextMenu => {
                if let Some(reset_hit) = reset {
                    self.reset_dot(self.y + 14.0, reset_hit);
                }
                self.note(spec.explanation);
                self.buttons(vec![
                    ("Default Selection", false, Hit::DefaultMenuItems),
                    ("Show All", false, Hit::ShowAllMenuItems),
                ]);
                for (name, items) in MENU_GROUPS {
                    self.note(name);
                    self.checks(
                        items
                            .iter()
                            .map(|&item| {
                                let on = !c.hidden_menu_items.contains(&item);
                                (item.label(), on, Hit::MenuItem(item))
                            })
                            .collect(),
                    );
                }
            }
            SettingId::TitlebarSeparator => {
                self.choice_row(
                    spec.name,
                    spec.explanation,
                    SEPARATORS
                        .iter()
                        .map(|&(s, l)| (l, c.titlebar_separator == s, Hit::SetSeparator(s)))
                        .collect(),
                    reset,
                );
            }
            SettingId::TitlebarFields => {
                if let Some(reset_hit) = reset {
                    self.reset_dot(self.y + 14.0, reset_hit);
                }
                self.note(spec.explanation);
                self.titlebar_top = self.titlebar_rows(state, c);
            }
            SettingId::BackupFile => {
                self.note(spec.explanation);
                self.buttons(vec![
                    ("Export…", false, Hit::ExportConfig),
                    ("Import…", false, Hit::ImportConfig),
                ]);
            }
            SettingId::ResetAll => {
                self.note(spec.explanation);
                let label =
                    if state.confirm_reset { "Click Again to Reset" } else { "Reset All Settings" };
                self.buttons(vec![(label, state.confirm_reset, Hit::ResetAll)]);
            }
        }

        self.indent = prev_indent;
        self.disabled = prev_disabled;
    }

    /// Renders either the active category or cross-category search results from `SETTINGS`.
    fn fill(&mut self, state: &SettingsState, config: &AppConfig) {
        let defaults = AppConfig::default();
        let default_keys = default_keybinds();
        let query = state.search.query.trim();

        if !query.is_empty() {
            let mut any = false;
            for tab in SettingsTab::ALL {
                let matched: Vec<&SettingSpec> = SETTINGS
                    .iter()
                    .filter(|s| s.tab == tab)
                    .filter(|s| {
                        matches_query(
                            query,
                            &[s.name, s.explanation, s.keywords, s.section, tab.label()],
                        )
                    })
                    .collect();
                if !matched.is_empty() {
                    any = true;
                    self.heading(tab.label());
                    for spec in matched {
                        self.render_entry(spec, state, config, &defaults, true);
                    }
                }
            }
            let matched_keys: Vec<(Action, &KeyChord)> = config
                .keybinds
                .iter()
                .filter(|(action, chord)| {
                    let key_str = if chord.is_none() { "none unbound" } else { "" };
                    let display = chord.display();
                    matches_query(
                        query,
                        &[action.label(), action.group(), &display, key_str, "shortcut keybind"],
                    )
                })
                .map(|(&a, c)| (a, c))
                .collect();
            if !matched_keys.is_empty() {
                any = true;
                self.heading("Shortcuts");
                for (action, chord) in matched_keys {
                    self.shortcut_row(
                        action,
                        chord,
                        default_keys.get(&action),
                        state.capturing_action == Some(action),
                    );
                }
            }
            if !any {
                self.y += 12.0;
                self.note("No matching settings or shortcuts.");
            }
            return;
        }

        let mut last_section = "";
        for spec in SETTINGS.iter().filter(|s| s.tab == state.tab) {
            if spec.section != last_section {
                self.heading(spec.section);
                last_section = spec.section;
            }
            self.render_entry(spec, state, config, &defaults, false);
        }

        if state.tab == SettingsTab::MouseKeys {
            for group in Action::GROUPS {
                self.heading(group);
                for (&action, chord) in config.keybinds.iter().filter(|(a, _)| a.group() == group) {
                    self.shortcut_row(
                        action,
                        chord,
                        default_keys.get(&action),
                        state.capturing_action == Some(action),
                    );
                }
            }
        }
    }

    fn titlebar_rows(&mut self, state: &SettingsState, config: &AppConfig) -> f32 {
        let top = self.y;
        let shown = |field: TitlebarField| config.titlebar_fields.contains(&field);
        let dragged = match state.drag {
            Some(SettingsDrag::TitlebarRow { field, from, y, insert, moved: true, .. }) => {
                Some((field, from, y, insert))
            }
            _ => None,
        };
        for (index, &field) in config.titlebar_field_order.iter().enumerate() {
            let row = self.row(ROW_H);
            let hit = SettingsHit::TitlebarRow { field, index };
            if dragged.is_some_and(|(_, from, ..)| from == index) {
                self.panel.boxed(row, 6.0, None, Some((Ink::Border, 1.0)));
            } else {
                self.card(row, Some(&hit));
                self.titlebar_row(row, field, shown(field));
            }
            self.hits.push((row, hit));
            self.y += DRAG_PITCH;
        }
        if let Some((field, _, y, insert)) = dragged {
            let line_y = top + insert as f32 * DRAG_PITCH - ROW_GAP * 0.5 - 1.0;
            let line = DipRect::new(self.row_left(), line_y, self.row_width(), 2.0);
            self.panel.boxed(line, 1.0, Some(Ink::AccentBorder), None);
            let ghost = DipRect::new(
                self.row_left() + 3.0,
                y - ROW_H * 0.5,
                self.row_width() - 6.0,
                ROW_H,
            );
            self.panel.boxed(ghost, 6.0, Some(Ink::Card), Some((Ink::AccentBorder, 1.2)));
            self.titlebar_row(ghost, field, shown(field));
        }
        top
    }

    fn titlebar_row(&mut self, row: DipRect, field: TitlebarField, shown: bool) {
        let cy = (row.top + row.bottom) * 0.5;
        for dx in [0.0, 4.5] {
            for dy in [-4.5, 0.0, 4.5] {
                self.panel.dot(row.left + 12.0 + dx, cy + dy, 1.2, Ink::Muted, true);
            }
        }
        self.panel.checkbox(DipRect::new(row.left + 30.0, cy - 7.0, 14.0, 14.0), shown);
        let text = DipRect::new(row.left + 54.0, row.top, (row.width() - 60.0).max(20.0), row.height());
        let ink = if shown { Ink::Text } else { Ink::Muted };
        self.panel.text(text, field.label(), TextStyle::Body, ink);
    }
}

/// The dialog, laid out for one window size.
pub struct SettingsView {
    card: DipRect,
    content: DipRect,
    fixed_hits: Vec<(DipRect, SettingsHit)>,
    hits: Vec<(DipRect, SettingsHit)>,
    max_scroll: f32,
    /// Top of the draggable rows of the title bar.
    list_top: f32,
    pub panels: Vec<Panel>,
}

impl SettingsView {
    pub fn new(w: f32, h: f32, state: &SettingsState, config: &AppConfig) -> Self {
        let card_w = (w - 32.0).clamp(280.0, 860.0);
        let card_h = (h - 32.0).clamp(200.0, 640.0);
        let card = DipRect::new(
            ((w - card_w) * 0.5).max(0.0),
            ((h - card_h) * 0.5).max(0.0),
            card_w,
            card_h,
        );
        let side_w = match card_w {
            w if w >= 600.0 => 182.0,
            w if w >= 400.0 => 128.0,
            _ => 98.0,
        };
        let hovered = state.hovered.as_ref();

        let window = DipRect::new(0.0, 0.0, w, h);
        let mut frame = Panel { card: window, shapes: Vec::with_capacity(48) };
        frame.boxed(window, 0.0, Some(Ink::Backdrop), None);
        frame.boxed(card, 10.0, Some(Ink::Card), Some((Ink::Border, 1.0)));
        let line = DipRect::new(card.left + side_w, card.top + 1.0, 1.0, card.height() - 2.0);
        frame.boxed(line, 0.0, Some(Ink::Border), None);
        let title = DipRect::new(card.left + 18.0, card.top + 9.0, side_w - 22.0, 36.0);
        frame.text(title, "Settings", TextStyle::Title, Ink::Text);

        let mut fixed_hits = Vec::with_capacity(SettingsTab::ALL.len() + 3);
        let searching = !state.search.query.trim().is_empty();
        let pitch =
            ((card.height() - HEADER_H - 8.0) / SettingsTab::ALL.len() as f32).min(TAB_H + 3.0);
        for (i, tab) in SettingsTab::ALL.into_iter().enumerate() {
            let y = card.top + HEADER_H + i as f32 * pitch;
            let rect = DipRect::new(card.left + 10.0, y, side_w - 20.0, pitch - 3.0);
            let hit = SettingsHit::Tab(tab);
            let active = !searching && state.tab == tab;
            if active {
                frame.boxed(rect, 6.0, Some(Ink::Accent), None);
            } else if hovered == Some(&hit) {
                frame.boxed(rect, 6.0, Some(Ink::Hover), None);
            }
            let text = DipRect::new(rect.left + 10.0, rect.top, rect.width() - 12.0, rect.height());
            let ink = if active { Ink::Text } else { Ink::Muted };
            frame.text(text, tab.label(), TextStyle::Body, ink);
            fixed_hits.push((rect, hit));
        }

        let content = DipRect::new(
            card.left + side_w + 1.0,
            card.top + HEADER_H,
            card_w - side_w - 2.0,
            card_h - HEADER_H - 10.0,
        );

        // Search input at the top of the right pane, left of the close button.
        let close = DipRect::new(card.right - 38.0, card.top + 13.0, 28.0, 28.0);
        let search_rect = DipRect::new(
            content.left + 22.0,
            card.top + 12.0,
            (close.left - content.left - 32.0).max(40.0),
            30.0,
        );
        let search_focused = state.search.focused && state.capturing_action.is_none();
        let search_border = if search_focused {
            (Ink::AccentBorder, 1.2)
        } else if hovered == Some(&SettingsHit::SearchInput) {
            (Ink::Muted, 1.0)
        } else {
            (Ink::Border, 1.0)
        };
        frame.boxed(search_rect, 6.0, Some(Ink::Pill), Some(search_border));
        let has_query = !state.search.query.is_empty();
        let clear_w = if has_query { 24.0 } else { 0.0 };
        frame.shapes.push(Shape::Input {
            rect: DipRect::new(
                search_rect.left + 9.0,
                search_rect.top,
                (search_rect.width() - 16.0 - clear_w).max(16.0),
                search_rect.height(),
            ),
            text: state.search.query.clone(),
            placeholder: "Search settings and shortcuts…".to_string(),
            cursor: state.search.cursor,
            select_all: state.search.select_all,
            focused: search_focused,
        });
        if has_query {
            let clear_rect = DipRect::new(
                search_rect.right - clear_w - 2.0,
                search_rect.top + 3.0,
                clear_w,
                24.0,
            );
            if hovered == Some(&SettingsHit::ClearSearch) {
                frame.boxed(clear_rect, 4.0, Some(Ink::Hover), None);
            }
            frame.text(clear_rect, "✕", TextStyle::SmallCenter, Ink::Muted);
            // Push ClearSearch before SearchInput so it gets hit priority, and keep rects disjoint.
            fixed_hits.push((clear_rect, SettingsHit::ClearSearch));
            fixed_hits.push((
                DipRect::new(
                    search_rect.left,
                    search_rect.top,
                    (clear_rect.left - search_rect.left).max(1.0),
                    search_rect.height(),
                ),
                SettingsHit::SearchInput,
            ));
        } else {
            fixed_hits.push((search_rect, SettingsHit::SearchInput));
        }

        if hovered == Some(&SettingsHit::Close) {
            frame.boxed(close, 5.0, Some(Ink::Hover), None);
        }
        frame.text(close, "✕", TextStyle::BodyCenter, Ink::Text);
        fixed_hits.push((close, SettingsHit::Close));

        let top = content.top - state.scroll_y_dip;
        let mut page = Page {
            panel: Panel { card: content, shapes: Vec::with_capacity(200) },
            hits: Vec::with_capacity(96),
            hovered,
            left: content.left + 22.0,
            width: (content.width() - 40.0).max(80.0),
            y: top,
            indent: 0.0,
            disabled: false,
            titlebar_top: top,
        };
        page.fill(state, config);
        let list_top = page.titlebar_top;
        let max_scroll = (page.y - top + 6.0 - content.height()).max(0.0);
        if max_scroll > 0.0 {
            let h = content.height();
            let thumb = (h * h / (h + max_scroll)).max(24.0);
            let y = content.top + (h - thumb) * (state.scroll_y_dip / max_scroll).clamp(0.0, 1.0);
            let bar = DipRect::new(content.right - 8.0, y, 4.0, thumb);
            page.panel.boxed(bar, 2.0, Some(Ink::Border), None);
        }
        // Long pages are mostly out of sight.
        page.panel.shapes.retain(|shape| {
            let (Shape::Box { rect, .. }
            | Shape::Check { rect, .. }
            | Shape::Text { rect, .. }
            | Shape::Input { rect, .. }) = shape;
            rect.bottom >= content.top && rect.top <= content.bottom
        });
        Self {
            card,
            content,
            fixed_hits,
            hits: page.hits,
            max_scroll,
            list_top,
            panels: vec![frame, page.panel],
        }
    }

    pub fn hit(&self, x: f32, y: f32) -> Option<SettingsHit> {
        if !self.card.contains(x, y) {
            return Some(SettingsHit::Backdrop);
        }
        let find = |hits: &[(DipRect, SettingsHit)]| {
            hits.iter().find(|(rect, _)| rect.contains(x, y)).map(|(_, hit)| hit.clone())
        };
        find(&self.fixed_hits)
            .or_else(|| self.content.contains(x, y).then(|| find(&self.hits)).flatten())
    }
}

impl AppCore {
    pub fn settings_view(&self, w: f32, h: f32) -> SettingsView {
        SettingsView::new(w, h, &self.settings, &self.config)
    }

    /// Opens or closes the dialog. Focuses the search bar right away when opening.
    pub fn toggle_settings(&mut self) {
        self.settings_cancel_drag();
        let open = !self.settings.open;
        let bg_view = if open { self.active_view() } else { self.settings.bg_view };
        let mut search = SearchBarState::default();
        if open {
            search.open_and_focus();
        }
        self.settings = SettingsState {
            open,
            tab: self.settings.tab,
            bg_view,
            search,
            ..SettingsState::default()
        };
    }

    /// Whether the Settings search field currently owns text typing.
    pub fn has_settings_search_focus(&self) -> bool {
        self.settings.open && self.settings.capturing_action.is_none() && self.settings.search.focused
    }

    /// Switches to the next or previous Settings category (`Ctrl+Tab` / `Ctrl+Shift+Tab`),
    /// working even while the search field has focus.
    pub fn cycle_settings_tab(&mut self, forward: bool) {
        if !self.settings.open {
            return;
        }
        let len = SettingsTab::ALL.len();
        let cur = SettingsTab::ALL
            .iter()
            .position(|&t| t == self.settings.tab)
            .unwrap_or(0);
        let next = if forward { (cur + 1) % len } else { (cur + len - 1) % len };
        self.settings.tab = SettingsTab::ALL[next];
        self.settings.search.query.clear();
        self.settings.search.cursor = 0;
        self.settings.search.select_all = false;
        self.settings.scroll_y_dip = 0.0;
        self.settings.confirm_reset = false;
    }

    /// Focuses and selects the Settings search field (`Ctrl+F`).
    pub fn focus_settings_search(&mut self) {
        if self.settings.open {
            self.settings.capturing_action = None;
            self.settings.search.open = true;
            self.settings.search.focused = true;
            self.settings.search.select_all = !self.settings.search.query.is_empty();
            self.settings.search.cursor = self.settings.search.query.chars().count();
        }
    }

    /// Handles a key while Settings is open (not capturing a keybind).
    /// Returns `true` if handled (Settings stays open), or `false` when `Esc` should close Settings.
    pub fn settings_key(&mut self, key: &TextKey) -> bool {
        if matches!(key, TextKey::Escape) {
            if !self.settings.search.query.is_empty() {
                self.settings.search.query.clear();
                self.settings.search.cursor = 0;
                self.settings.search.select_all = false;
                self.settings.scroll_y_dip = 0.0;
                return true;
            }
            return false;
        }
        if self.has_settings_search_focus() && self.settings.search.edit(key) {
            self.settings.scroll_y_dip = 0.0;
            return true;
        }
        false
    }

    pub fn settings_scroll_by(&mut self, w: f32, h: f32, delta: f32) {
        let max = self.settings_view(w, h).max_scroll;
        self.settings.scroll_y_dip = (self.settings.scroll_y_dip + delta).clamp(0.0, max);
    }

    /// Mouse button pressed anywhere while the dialog is open.
    pub fn settings_press(&mut self, w: f32, h: f32, x: f32, y: f32) -> SettingsOutcome {
        match self.settings_view(w, h).hit(x, y) {
            Some(hit) => self.apply_settings_hit(hit, x, y),
            None => {
                self.settings.confirm_reset = false;
                self.settings.search.focused = false;
                self.settings.search.select_all = false;
                SettingsOutcome::default()
            }
        }
    }

    /// Returns whether to redraw.
    pub fn settings_mouse_move(&mut self, w: f32, h: f32, x: f32, y: f32) -> bool {
        match self.settings.drag {
            Some(SettingsDrag::Color { target, part, track }) => {
                self.set_color_part(target, part, track, x);
                true
            }
            Some(SettingsDrag::TitlebarRow { field, from, start_y, insert, moved, .. }) => {
                let moved = moved || (y - start_y).abs() > 5.0;
                let mut insert = insert;
                if moved {
                    let content = self.settings_view(w, h).content;
                    if y < content.top + 24.0 {
                        self.settings_scroll_by(w, h, -10.0);
                    } else if y > content.bottom - 24.0 {
                        self.settings_scroll_by(w, h, 10.0);
                    }
                    let rows = (y - self.settings_view(w, h).list_top) / DRAG_PITCH;
                    insert = (rows.round().max(0.0) as usize).min(TitlebarField::all().len());
                }
                self.settings.drag =
                    Some(SettingsDrag::TitlebarRow { field, from, start_y, y, insert, moved });
                moved
            }
            None => {
                let hit = self.settings_view(w, h).hit(x, y);
                let changed = self.settings.hovered != hit;
                self.settings.hovered = hit;
                changed
            }
        }
    }

    /// Mouse button released. `None` if nothing was dragged, else whether the title changed.
    pub fn settings_release(&mut self) -> Option<bool> {
        let title_changed = match self.settings.drag.take()? {
            SettingsDrag::Color { .. } => false,
            SettingsDrag::TitlebarRow { from, insert, moved: true, .. } => {
                if !self.config.move_titlebar_field(from, insert) {
                    return Some(false);
                }
                true
            }
            SettingsDrag::TitlebarRow { field, .. } => {
                self.config.toggle_titlebar_field(field);
                true
            }
        };
        self.save_config();
        Some(title_changed)
    }

    /// The mouse was taken away. A row returns to its place, a colour stays as it is.
    pub fn settings_cancel_drag(&mut self) -> bool {
        let drag = self.settings.drag.take();
        if matches!(drag, Some(SettingsDrag::Color { .. })) {
            self.save_config();
        }
        drag.is_some()
    }

    fn set_color_part(&mut self, target: ColorTarget, part: ColorPart, track: DipRect, x: f32) {
        let value = (x - track.left) / track.width().max(1.0);
        let color = target.color(&mut self.config);
        *color = color.with_part(part, value);
    }

    fn apply_settings_hit(&mut self, hit: SettingsHit, x: f32, y: f32) -> SettingsOutcome {
        let mut out = SettingsOutcome::default();
        if !matches!(hit, SettingsHit::CaptureKeybind(_)) {
            self.settings.capturing_action = None;
        }
        if !matches!(hit, SettingsHit::SearchInput | SettingsHit::ClearSearch) {
            self.settings.search.focused = false;
            self.settings.search.select_all = false;
        }
        let confirmed = std::mem::take(&mut self.settings.confirm_reset);
        match hit {
            SettingsHit::Backdrop | SettingsHit::Close => {
                self.toggle_settings();
                return out;
            }
            SettingsHit::SearchInput => {
                self.settings.search.focused = true;
                self.settings.search.cursor = self.settings.search.query.chars().count();
                self.settings.search.select_all = false;
                return out;
            }
            SettingsHit::ClearSearch => {
                self.settings.search.query.clear();
                self.settings.search.cursor = 0;
                self.settings.search.select_all = false;
                self.settings.search.focused = true;
                self.settings.scroll_y_dip = 0.0;
                return out;
            }
            SettingsHit::Tab(tab) => {
                self.settings.tab = tab;
                self.settings.search.query.clear();
                self.settings.search.cursor = 0;
                self.settings.scroll_y_dip = 0.0;
                return out;
            }
            SettingsHit::ResetSetting(id) => {
                id.reset(self, &mut out);
            }
            SettingsHit::Switch(switch) => {
                let next = !switch.is_on(&self.config);
                switch.set(&mut self.config, next);
                match switch {
                    Switch::SingleInstance => out.sync_single_instance = true,
                    Switch::GalleryStrip => {
                        out.refit = true;
                        out.sync_gallery = true;
                        out.update_title = true;
                    }
                    Switch::Toolbar => {
                        out.refit = true;
                        out.relayout_overview = true;
                        out.update_title = true;
                    }
                    Switch::Loop => out.reschedule_prefetch = true,
                    Switch::StackPairs => {
                        self.folder_index.follow_config(&self.config);
                        self.resort_shown();
                        out.rebuild_filter = true;
                        out.relayout_overview = true;
                    }
                    Switch::StackBursts => {
                        self.resort_library();
                        out.relayout_overview = true;
                    }
                    Switch::FoldersPanel | Switch::BrowsePanel | Switch::PropertiesPanel => {
                        if switch == Switch::PropertiesPanel {
                            self.properties.invalidate();
                            self.sync_properties();
                        } else if switch == Switch::BrowsePanel && next {
                            self.refresh_browse();
                        }
                        out.relayout_overview = true;
                    }
                    Switch::ViewerPropertiesPanel => {
                        if next {
                            if let Some(slot) =
                                self.config.panels.iter_mut().find(|s| s.id == PanelId::Properties)
                            {
                                slot.shown = true;
                            }
                            self.properties.viewer_settled = true;
                            self.properties.invalidate();
                            self.sync_properties();
                        }
                        out.refit = true;
                    }
                    Switch::Sidecars => {
                        self.properties.invalidate();
                        self.sync_properties();
                    }
                    Switch::HideRejectedViewing
                    | Switch::HideRejectedOverview
                    | Switch::HideRejectedLibrary => {
                        self.rejected_hide_setting_changed();
                        out.rebuild_filter = true;
                        out.relayout_overview = true;
                        out.update_title = true;
                    }
                    Switch::Toasts if !self.config.show_toasts => self.toast = None,
                    _ => {}
                }
            }
            SettingsHit::SetGridViews(views) => self.config.grid_views = views,
            SettingsHit::SetStartView(view) => self.config.start_view = view,
            SettingsHit::SetRemoveButton(when) => self.config.library_remove_button = when,
            SettingsHit::SetLongNames(how) => self.config.long_names = how,
            SettingsHit::SetEscapeKey(escape) => self.config.escape_key = escape,
            SettingsHit::SetExcludeClick(click) => self.config.exclude_click = click,
            SettingsHit::SetDateHeadings(headings) => {
                self.config.date_headings = headings;
                self.folder_index.follow_config(&self.config);
                self.resort_shown();
                out.relayout_overview = true;
            }
            SettingsHit::SetVideos(videos) => {
                self.config.videos = videos;
                self.sync_library_folders();
                out.rescan_folder = self.library.is_none();
            }
            SettingsHit::SetTheme(theme) => self.config.interface_theme = theme,
            SettingsHit::SetBgView(view) => {
                self.settings.bg_view = view;
                return out;
            }
            SettingsHit::SetBgSameAsViewing(view) => match view {
                BackgroundView::Viewing => {}
                BackgroundView::Overview => self.config.overview_background = None,
                BackgroundView::Library => self.config.library_background = None,
            },
            SettingsHit::SetBackground(background) => {
                let view = self.settings.bg_view;
                if background == CanvasBackground::Custom
                    && self.config.view_background_override(view) != Some(CanvasBackground::Custom)
                {
                    let [r, g, b, _] = self.config.background_rgba(view);
                    *self.config.custom_background_mut(view) = CustomColor::from_rgb([r, g, b]);
                }
                match view {
                    BackgroundView::Viewing => self.config.canvas_background = background,
                    BackgroundView::Overview => self.config.overview_background = Some(background),
                    BackgroundView::Library => self.config.library_background = Some(background),
                }
            }
            SettingsHit::SetAccent(accent) => {
                if accent == AccentColor::Custom && self.config.accent_color != AccentColor::Custom {
                    let [r, g, b, _] = self.config.accent_color.border_rgba();
                    self.config.custom_accent = CustomColor::from_rgb([r, g, b]);
                }
                self.config.accent_color = accent;
            }
            SettingsHit::ColorSlider { target, part, track } => {
                self.set_color_part(target, part, track, x);
                self.settings.drag = Some(SettingsDrag::Color { target, part, track });
                out.capture_mouse = true;
                return out;
            }
            SettingsHit::ToolbarItem(item) => toggle_in(&mut self.config.hidden_toolbar_items, item),
            SettingsHit::ShowAllToolbarItems => self.config.hidden_toolbar_items.clear(),
            SettingsHit::MenuItem(item) => toggle_in(&mut self.config.hidden_menu_items, item),
            SettingsHit::ShowAllMenuItems => self.config.hidden_menu_items.clear(),
            SettingsHit::DefaultMenuItems => self.config.hidden_menu_items = HIDDEN_BY_DEFAULT.to_vec(),
            SettingsHit::SetDoubleClick(action) => self.config.double_click_action = action,
            SettingsHit::SetWheel(behavior) => self.config.wheel_behavior = behavior,
            SettingsHit::SetTrackpadZoom(modifier) => self.config.trackpad_zoom_modifier = modifier,
            SettingsHit::SetSlideshowInterval(ms) => {
                self.config.slideshow_interval_ms = ms;
                out.update_slideshow_timer = true;
            }
            SettingsHit::SetFileManager(manager) => self.config.file_manager = manager,
            SettingsHit::TitlebarRow { field, index } => {
                self.settings.drag = Some(SettingsDrag::TitlebarRow {
                    field,
                    from: index,
                    start_y: y,
                    y,
                    insert: index,
                    moved: false,
                });
                out.capture_mouse = true;
                return out;
            }
            SettingsHit::SetSeparator(separator) => {
                self.config.titlebar_separator = separator.to_string();
                out.update_title = true;
            }
            SettingsHit::CaptureKeybind(action) => {
                let capturing = self.settings.capturing_action == Some(action);
                self.settings.capturing_action = (!capturing).then_some(action);
                return out;
            }
            SettingsHit::ClearKeybind(action) => {
                self.config.keybinds.insert(action, KeyChord::none());
            }
            SettingsHit::ResetKeybind(action) => {
                if let Some(default) = default_keybinds().remove(&action) {
                    self.config.keybinds.insert(action, default);
                }
            }
            SettingsHit::ResetKeybinds => {
                self.config.reset_keybinds();
                out.toast = Some("Shortcuts reset");
            }
            SettingsHit::ResetAll if !confirmed => {
                self.settings.confirm_reset = true;
                return out;
            }
            SettingsHit::ResetAll => {
                let defaults = AppConfig {
                    library_folders: std::mem::take(&mut self.config.library_folders),
                    library_hidden_folders: std::mem::take(&mut self.config.library_hidden_folders),
                    recent_tags: std::mem::take(&mut self.config.recent_tags),
                    ..AppConfig::default()
                };
                out.rescan_folder = self.replace_config(defaults);
                out.sync_single_instance = true;
                out.refit = true;
                out.sync_gallery = true;
                out.relayout_overview = true;
                out.rebuild_filter = true;
                out.update_slideshow_timer = true;
                out.update_title = true;
                out.toast = Some("All settings reset");
            }
            platform @ (SettingsHit::PickRustyFilesPath
            | SettingsHit::RegisterDefaultApp
            | SettingsHit::UnregisterDefaultApp
            | SettingsHit::ExportConfig
            | SettingsHit::ImportConfig) => {
                out.platform_hit = Some(platform);
                return out;
            }
        }
        self.save_config();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::metadata::RecentSelfWrite;
    use std::collections::HashSet;

    fn core() -> AppCore {
        let mut core = AppCore::new(AppConfig::default(), RecentSelfWrite::default(), None, false);
        core.toggle_settings();
        core
    }

    fn overlaps(a: DipRect, b: DipRect) -> bool {
        let i = a.intersection(b);
        i.width() > 0.5 && i.height() > 0.5
    }

    fn click(core: &mut AppCore, w: f32, h: f32, wanted: &SettingsHit) -> SettingsOutcome {
        let view = core.settings_view(w, h);
        let (rect, _) = view
            .fixed_hits
            .iter()
            .chain(&view.hits)
            .find(|(_, hit)| hit == wanted)
            .unwrap_or_else(|| panic!("{wanted:?} not found"))
            .clone();
        if !view.fixed_hits.iter().any(|(_, hit)| hit == wanted)
            && !view.content.contains(rect.left + 2.0, rect.top + 2.0)
        {
            core.settings_scroll_by(w, h, rect.top - view.content.top - 10.0);
            return click(core, w, h, wanted);
        }
        core.settings_press(w, h, rect.left + 2.0, rect.top + 2.0)
    }

    #[test]
    fn every_config_field_has_a_setting_or_is_exempt() {
        // Runtime, session, and window-geometry fields intentionally not exposed in Settings.
        #[cfg_attr(windows, allow(unused_mut))]
        let mut exempt: HashSet<&str> = [
            "last_folder",
            "overview_card_size",
            "sort_key",
            "sort_descending",
            "rename_pattern",
            "export",
            "import_folder",
            "import_pattern",
            "recent_tags",
            "library_folders",
            "library_hidden_folders",
            "window_x",
            "window_y",
            "window_width",
            "window_height",
            "window_maximized",
        ]
        .into_iter()
        .collect();
        #[cfg(not(windows))]
        {
            exempt.insert("file_manager");
            exempt.insert("rustyfiles_path");
        }
        let covered: HashSet<&str> = SETTINGS.iter().flat_map(|s| s.fields.iter().copied()).collect();
        let value = serde_json::to_value(AppConfig::default()).unwrap();
        let map = value.as_object().unwrap();
        for key in map.keys() {
            assert!(
                covered.contains(key.as_str()) || exempt.contains(key.as_str()),
                "AppConfig field `{key}` has no entry in SETTINGS and is not listed as exempt"
            );
        }
    }

    #[test]
    fn controls_of_every_category_stay_apart_in_every_window_size() {
        for (w, h) in [(1280.0, 800.0), (700.0, 500.0), (400.0, 300.0), (320.0, 240.0)] {
            for tab in SettingsTab::ALL {
                let mut core = core();
                core.settings.tab = tab;
                core.config.canvas_background = CanvasBackground::Custom;
                core.config.accent_color = AccentColor::Custom;
                core.config.start_view = StartView::Library;
                core.config.show_toasts = false; // exercise modified reset dot
                if tab == SettingsTab::Appearance {
                    core.settings.bg_view = BackgroundView::Overview;
                    core.config.overview_background = Some(CanvasBackground::Custom);
                }
                let view = core.settings_view(w, h);
                for (i, (a, hit)) in view.hits.iter().enumerate() {
                    assert!(a.left >= view.content.left, "{hit:?} {w}");
                    assert!(a.right <= view.content.right + 1.0, "{hit:?} {w}");
                    for (b, other) in &view.hits[i + 1..] {
                        assert!(!overlaps(*a, *b), "{hit:?} and {other:?} at {w}×{h}");
                    }
                }
                for (i, (a, hit)) in view.fixed_hits.iter().enumerate() {
                    assert!(a.bottom <= view.card.bottom, "{hit:?} {h}");
                    for (b, other) in &view.fixed_hits[i + 1..] {
                        assert!(!overlaps(*a, *b), "{hit:?} and {other:?} at {w}×{h}");
                    }
                }
            }
        }
    }

    #[test]
    fn nothing_scrolled_out_of_sight_can_be_clicked() {
        let mut core = core();
        core.settings.tab = SettingsTab::MouseKeys;
        core.settings_scroll_by(900.0, 600.0, 400.0);
        let view = core.settings_view(900.0, 600.0);
        assert!(view.max_scroll > 400.0);
        for (rect, _) in view.hits.iter().filter(|(r, _)| r.bottom < view.content.top) {
            let hit = view.hit((rect.left + rect.right) * 0.5, (rect.top + rect.bottom) * 0.5);
            assert!(!matches!(hit, Some(SettingsHit::CaptureKeybind(_))));
        }
    }

    #[test]
    fn switches_change_what_they_say() {
        let all = [
            (SettingsTab::General, vec![Switch::SingleInstance, Switch::Toasts]),
            (
                SettingsTab::ImageView,
                vec![
                    Switch::Loop,
                    Switch::HideRejectedViewing,
                    Switch::GalleryStrip,
                    Switch::GalleryNames,
                    Switch::Checkerboard,
                    Switch::ViewerPropertiesPanel,
                ],
            ),
            (
                SettingsTab::LibraryOverview,
                vec![
                    Switch::ClickDeselects,
                    Switch::CtrlTabSkipCollapsed,
                    Switch::FoldersPanel,
                    Switch::BrowsePanel,
                    Switch::PropertiesPanel,
                    Switch::StackPairs,
                    Switch::StackBursts,
                    Switch::HideRejectedOverview,
                    Switch::HideRejectedLibrary,
                    Switch::OverviewNames,
                    Switch::LibraryNames,
                    Switch::StarBadges,
                    Switch::FlagDots,
                    Switch::AcceptedBorder,
                    Switch::DimRejected,
                    Switch::FillThumbnails,
                ],
            ),
            (
                SettingsTab::RatingsFiles,
                vec![Switch::Sidecars, Switch::KeepFileDate, Switch::AutoAdvance, Switch::AskRotations],
            ),
            (SettingsTab::MouseKeys, vec![Switch::TrackpadPan]),
            (SettingsTab::ToolbarMenus, vec![Switch::Toolbar]),
        ];
        for (tab, switches) in all {
            for switch in switches {
                let mut core = core();
                click(&mut core, 900.0, 600.0, &SettingsHit::Tab(tab));
                let before = switch.is_on(&core.config);
                click(&mut core, 900.0, 600.0, &SettingsHit::Switch(switch));
                assert_ne!(switch.is_on(&core.config), before, "{switch:?}");
            }
        }
    }

    #[test]
    fn search_finds_settings_synonyms_and_shortcuts_and_esc_clears_first() {
        let mut core = core();
        assert!(core.has_settings_search_focus(), "search focused on open");

        // Search synonym "raw" finds Sidecars and lets the user toggle it directly.
        for ch in "raw".chars() {
            assert!(core.settings_key(&TextKey::Insert(ch.to_string())));
        }
        assert!(!core.config.enable_xmp_sidecars);
        click(&mut core, 900.0, 600.0, &SettingsHit::Switch(Switch::Sidecars));
        assert!(core.config.enable_xmp_sidecars);

        // First Esc clears the query instead of closing; second Esc returns false (close).
        assert!(core.settings_key(&TextKey::Escape));
        assert!(core.settings.search.query.is_empty());
        assert!(!core.settings_key(&TextKey::Escape));

        // Search by shortcut key "ctrl+e" finds Export.
        core.focus_settings_search();
        for ch in "ctrl+e".chars() {
            assert!(core.settings_key(&TextKey::Insert(ch.to_string())));
        }
        let view = core.settings_view(900.0, 600.0);
        assert!(view.hits.iter().any(|(_, h)| *h == SettingsHit::CaptureKeybind(Action::Export)));

        // Search "dark" finds Theme and Background.
        core.settings.search.query = "dark".to_string();
        let view = core.settings_view(900.0, 600.0);
        assert!(view.hits.iter().any(|(_, h)| *h == SettingsHit::SetTheme(InterfaceTheme::Dark)));
    }

    #[test]
    fn modified_dot_resets_single_setting_and_dependent_settings_stay_greyed_out() {
        let mut core = core();
        // StartView defaults to Image, so StartViewForImages is present (indented) but disabled.
        let view = core.settings_view(900.0, 600.0);
        assert!(!view.hits.iter().any(|(_, h)| *h == SettingsHit::Switch(Switch::StartViewForImages)));
        // Switching StartView to Library enables StartViewForImages and adds a reset dot on StartView.
        click(&mut core, 900.0, 600.0, &SettingsHit::SetStartView(StartView::Library));
        let view = core.settings_view(900.0, 600.0);
        assert!(view.hits.iter().any(|(_, h)| *h == SettingsHit::Switch(Switch::StartViewForImages)));
        assert!(view.hits.iter().any(|(_, h)| *h == SettingsHit::ResetSetting(SettingId::StartView)));
        // Clicking the reset dot restores StartView without touching other settings.
        core.config.show_toasts = false;
        click(&mut core, 900.0, 600.0, &SettingsHit::ResetSetting(SettingId::StartView));
        assert_eq!(core.config.start_view, StartView::Image);
        assert!(!core.config.show_toasts);
    }

    #[test]
    fn shortcut_can_be_unbound_persisted_and_restored() {
        let mut core = core();
        click(&mut core, 900.0, 600.0, &SettingsHit::Tab(SettingsTab::MouseKeys));
        assert!(core.config.bound_chord(Action::ToggleInfoHud).is_some());
        assert!(core.config.bound_chord(Action::ToggleSlideshow).is_none());

        // Clear shortcut via X button.
        click(&mut core, 900.0, 600.0, &SettingsHit::ClearKeybind(Action::ToggleInfoHud));
        assert!(core.config.bound_chord(Action::ToggleInfoHud).is_none());
        assert_eq!(core.config.action_for_chord(&KeyChord::new("I")), None);

        // Unbound shortcut survives save/reload through parse_resilient.
        let json = serde_json::to_string(&core.config).unwrap();
        let reloaded = AppConfig::parse_resilient(&json).unwrap();
        assert!(reloaded.bound_chord(Action::ToggleInfoHud).is_none());

        // Clicking its reset dot restores default "I".
        click(&mut core, 900.0, 600.0, &SettingsHit::ResetKeybind(Action::ToggleInfoHud));
        assert_eq!(core.config.bound_chord(Action::ToggleInfoHud), Some(&KeyChord::new("I")));

        // Ctrl+Tab / Ctrl+Shift+Tab cycles categories even while search is focused and clears query.
        core.focus_settings_search();
        core.settings.search.query = "slideshow".to_string();
        core.settings.tab = SettingsTab::General;
        core.cycle_settings_tab(true);
        assert_eq!(core.settings.tab, SettingsTab::Appearance);
        assert!(core.settings.search.query.is_empty());
        assert!(core.has_settings_search_focus());
        core.cycle_settings_tab(false);
        assert_eq!(core.settings.tab, SettingsTab::General);
        core.cycle_settings_tab(false);
        assert_eq!(core.settings.tab, SettingsTab::Backup);
    }

    #[test]
    fn file_names_are_separate_for_each_view() {
        let mut core = core();
        core.config.gallery_filenames = false;
        assert!(!core.config.grid_filenames(false) && !core.config.grid_filenames(true));
        Switch::LibraryNames.set(&mut core.config, true);
        assert!(!core.config.grid_filenames(false) && core.config.grid_filenames(true));
        Switch::GalleryNames.set(&mut core.config, true);
        assert!(!core.config.grid_filenames(false), "changing the strip changed the overview");
    }

    #[test]
    fn color_slider_follows_the_mouse_until_released() {
        let mut core = core();
        core.settings.tab = SettingsTab::Appearance;
        core.config.canvas_background = CanvasBackground::Custom;
        core.config.custom_background = CustomColor::new(0, 50, 50);
        let view = core.settings_view(900.0, 700.0);
        let track = view
            .hits
            .iter()
            .find_map(|(_, hit)| match hit {
                SettingsHit::ColorSlider { part: ColorPart::Hue, track, .. } => Some(*track),
                _ => None,
            })
            .unwrap();
        let out = core.settings_press(900.0, 700.0, track.left + track.width() * 0.5, track.top + 2.0);
        assert!(out.capture_mouse);
        assert_eq!(core.config.custom_background.hue, 180);
        assert!(core.settings_mouse_move(900.0, 700.0, track.right + 500.0, 0.0));
        assert_eq!(core.config.custom_background.hue, 360);
        assert_eq!(core.settings_release(), Some(false));
        core.settings_mouse_move(900.0, 700.0, track.left, track.top);
        assert_eq!(core.config.custom_background.hue, 360);
    }

    #[test]
    fn per_view_background_overrides_and_reverts() {
        let mut core = core();
        core.settings.tab = SettingsTab::Appearance;
        core.config.canvas_background = CanvasBackground::Custom;
        core.config.custom_background = CustomColor::new(120, 40, 20);
        click(&mut core, 900.0, 700.0, &SettingsHit::SetBgView(BackgroundView::Overview));
        assert_eq!(core.config.overview_background, None);
        click(&mut core, 900.0, 700.0, &SettingsHit::SetBackground(CanvasBackground::Custom));
        assert_eq!(core.config.overview_background, Some(CanvasBackground::Custom));
        assert_eq!(core.config.overview_custom_background, CustomColor::new(120, 40, 20));
        click(&mut core, 900.0, 700.0, &SettingsHit::SetBgSameAsViewing(BackgroundView::Overview));
        assert_eq!(core.config.overview_background, None);
        assert_eq!(
            core.config.resolved_background(BackgroundView::Overview),
            (CanvasBackground::Custom, CustomColor::new(120, 40, 20))
        );
        core.config.accent_color = AccentColor::Emerald;
        click(&mut core, 900.0, 700.0, &SettingsHit::SetBackground(CanvasBackground::Accent));
        assert_eq!(
            core.config.background_rgba(BackgroundView::Overview),
            CanvasBackground::accent_rgba(AccentColor::Emerald.border_rgba())
        );
    }

    #[test]
    fn title_bar_rows_toggle_and_reorder() {
        let mut core = core();
        core.settings.tab = SettingsTab::ToolbarMenus;
        let order = core.config.titlebar_field_order.clone();
        let row = |i: usize| SettingsHit::TitlebarRow { field: order[i], index: i };
        click(&mut core, 900.0, 700.0, &row(1));
        assert_eq!(core.settings_release(), Some(true));
        assert!(!core.config.titlebar_fields.contains(&order[1]));

        click(&mut core, 900.0, 700.0, &row(0));
        let top = core.settings_view(900.0, 700.0).list_top;
        core.settings_mouse_move(900.0, 700.0, 500.0, top + DRAG_PITCH * 3.0);
        assert_eq!(core.settings_release(), Some(true));
        assert_eq!(core.config.titlebar_field_order[2], order[0]);
    }

    #[test]
    fn resetting_asks_first_and_keeps_the_library() {
        let mut core = core();
        core.settings.tab = SettingsTab::Backup;
        core.config.library_folders = vec!["/photos".into()];
        core.config.recent_tags = vec!["owl".into()];
        core.config.show_toasts = false;
        core.config.videos = ShowVideos::Everywhere;
        click(&mut core, 900.0, 600.0, &SettingsHit::ResetAll);
        assert!(!core.config.show_toasts, "reset without asking");
        let out = click(&mut core, 900.0, 600.0, &SettingsHit::ResetAll);
        assert!(core.config.show_toasts);
        assert!(out.rescan_folder, "the folder still lists the videos");
        assert_eq!(core.config.library_folders.len(), 1);
        assert_eq!(core.config.recent_tags, ["owl"]);

        core.config.show_toasts = false;
        click(&mut core, 900.0, 600.0, &SettingsHit::ResetAll);
        click(&mut core, 900.0, 600.0, &SettingsHit::Tab(SettingsTab::General));
        click(&mut core, 900.0, 600.0, &SettingsHit::Tab(SettingsTab::Backup));
        click(&mut core, 900.0, 600.0, &SettingsHit::ResetAll);
        assert!(!core.config.show_toasts, "the first click was remembered too long");
    }

    #[test]
    fn a_hidden_view_is_not_offered_for_starting() {
        let mut config = AppConfig { start_view: StartView::Library, ..AppConfig::default() };
        assert_eq!(config.start_view_for(false), StartView::Library);
        assert_eq!(config.start_view_for(true), StartView::Image);
        config.start_view_for_images = true;
        assert_eq!(config.start_view_for(true), StartView::Library);
        config.grid_views = GridViews::OverviewOnly;
        assert_eq!(config.start_view_for(false), StartView::Overview);
    }
}
