//! Context menus and the main menu. What they contain is decided here; the platforms only show
//! the finished list of entries.

use crate::core::app::AppCore;
use crate::core::compare::MAX_COMPARED;
use crate::core::config::{Action, AppConfig, PanelId};
use crate::core::library::LibraryCommand;
use crate::core::metadata::{PICK_ACCEPTED, PICK_NONE, PICK_REJECTED};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuCommand {
    Action(Action),
    /// Asks which program to open the viewed image with.
    OpenWith,
    /// The following act on the selection in a grid.
    OpenSelected,
    SelectAll,
    CopyTo,
    /// For `AppCore::library_command`.
    Library(LibraryCommand),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuEntry {
    Item {
        label: String,
        shortcut: String,
        command: MenuCommand,
        checked: bool,
        enabled: bool,
    },
    Separator,
}

/// Everything a context menu can contain, in this order. Each item can be hidden in the settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MenuItem {
    Open,
    SelectAll,
    Compare,
    SelectExtraCopies,
    ShowAll,
    FindIdentical,
    FindSimilar,

    Fit,
    ActualSize,
    Fullscreen,
    InfoHud,
    Slideshow,
    RawDemosaic,

    RotateLeft,
    RotateRight,
    FlipHorizontal,
    FlipVertical,
    SaveRotations,

    Accept,
    Reject,
    ShowRejected,
    ClearRating,
    Tags,
    AddToAlbum,
    RemoveFromAlbum,
    Undo,

    FolderOverview,
    Library,
    NextImage,
    PreviousImage,
    Search,
    Browse,
    Filter,
    Sort,
    Pairs,
    Bursts,
    Stack,

    CopyImage,
    CopyPath,
    OpenWith,
    Reveal,
    Properties,

    Rename,
    MoveTo,
    CopyTo,
    Export,
    Delete,

    GalleryStrip,
    Toolbar,
    FoldersPanel,
    PropertiesPanel,
    ToggleAllPanels,
    Checkerboard,
    AlwaysOnTop,
    Settings,
}

/// Name of a group and its items.
pub type MenuGroup = (&'static str, &'static [MenuItem]);

pub const MENU_GROUPS: [MenuGroup; 8] = {
    use MenuItem::*;
    [
        (
            "Selection",
            &[Open, SelectAll, Compare, SelectExtraCopies, ShowAll, FindIdentical, FindSimilar],
        ),
        ("View", &[Fit, ActualSize, Fullscreen, InfoHud, Slideshow, RawDemosaic]),
        ("Rotate and flip", &[RotateLeft, RotateRight, FlipHorizontal, FlipVertical, SaveRotations]),
        ("Rating and tags", &[Accept, Reject, ShowRejected, ClearRating, Tags, AddToAlbum, RemoveFromAlbum, Undo]),
        (
            "Browse",
            &[
                FolderOverview, Library, NextImage, PreviousImage, Search, Browse, Filter, Sort,
                Pairs, Bursts, Stack,
            ],
        ),
        ("File", &[CopyImage, CopyPath, OpenWith, Reveal, Properties]),
        ("Organize", &[Rename, MoveTo, CopyTo, Export, Delete]),
        ("Window", &[GalleryStrip, Toolbar, FoldersPanel, PropertiesPanel, ToggleAllPanels, Checkerboard, AlwaysOnTop, Settings]),
    ]
};

/// Hidden until the user asks for them: all of these are in the toolbar or the main menu.
pub const HIDDEN_BY_DEFAULT: [MenuItem; 18] = {
    use MenuItem::*;
    [
        Slideshow,
        FlipHorizontal,
        FlipVertical,
        NextImage,
        PreviousImage,
        Search,
        Browse,
        Filter,
        Sort,
        Pairs,
        Bursts,
        GalleryStrip,
        Toolbar,
        FoldersPanel,
        PropertiesPanel,
        ToggleAllPanels,
        Checkerboard,
        AlwaysOnTop,
    ]
};

impl MenuItem {
    pub fn label(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::SelectAll => "Select All",
            Self::Compare => "Compare Side by Side",
            Self::SelectExtraCopies => "Select All but the First of Each Group",
            Self::ShowAll => "Show All Images Again",
            Self::FindIdentical => "Find Identical Files",
            Self::FindSimilar => "Find Similar Images",
            Self::Fit => "Fit to Window",
            Self::ActualSize => "Actual Size (100%)",
            Self::Fullscreen => "Fullscreen",
            Self::InfoHud => "EXIF and Histogram",
            Self::Slideshow => "Slideshow",
            Self::RawDemosaic => "Direct RAW Demosaic",
            Self::RotateLeft => "Rotate Left",
            Self::RotateRight => "Rotate Right",
            Self::FlipHorizontal => "Flip Horizontal",
            Self::FlipVertical => "Flip Vertical",
            Self::SaveRotations => "Save Rotations",
            Self::Accept => "Accept",
            Self::Reject => "Reject",
            Self::ShowRejected => "Show Rejected",
            Self::ClearRating => "Clear Star Rating",
            Self::Tags => "Tags and Label…",
            Self::AddToAlbum => "Add to Album…",
            Self::RemoveFromAlbum => "Remove from Album",
            Self::Undo => "Undo Last Change",
            Self::FolderOverview => "Folder Overview",
            Self::Library => "Library",
            Self::NextImage => "Next Image",
            Self::PreviousImage => "Previous Image",
            Self::Search => "Search…",
            Self::Browse => "Tags, Dates and Cameras…",
            Self::Filter => "Filter…",
            Self::Sort => "Sort…",
            Self::Pairs => "Combine RAW+JPEG Pairs",
            Self::Bursts => "Stack Bursts",
            Self::Stack => "Show All Photos of the Burst",
            Self::CopyImage => "Copy Image",
            Self::CopyPath => "Copy File Path",
            Self::OpenWith => "Open with…",
            Self::Reveal => "Reveal in File Manager",
            Self::Properties => "Properties…",
            Self::Rename => "Rename…",
            Self::MoveTo => "Move to Folder…",
            Self::CopyTo => "Copy to Folder…",
            Self::Export => "Export…",
            Self::Delete if cfg!(windows) => "Move to Recycle Bin",
            Self::Delete => "Move to Trash",
            Self::GalleryStrip => "Gallery Strip",
            Self::Toolbar => "Toolbar",
            Self::FoldersPanel => "Folders Panel",
            Self::PropertiesPanel => "Properties Panel",
            Self::ToggleAllPanels => "Hide/Show Panels",
            Self::Checkerboard => "Transparency Checkerboard",
            Self::AlwaysOnTop => "Always on Top",
            Self::Settings => "Settings…",
        }
    }

    fn command(self) -> MenuCommand {
        MenuCommand::Action(match self {
            Self::Open => return MenuCommand::OpenSelected,
            Self::SelectAll => return MenuCommand::SelectAll,
            Self::OpenWith => return MenuCommand::OpenWith,
            Self::CopyTo => return MenuCommand::CopyTo,
            Self::RemoveFromAlbum => return MenuCommand::Library(LibraryCommand::TakeOut),
            Self::Compare => Action::Compare,
            Self::SelectExtraCopies => Action::SelectExtraCopies,
            Self::ShowAll => Action::ClearFilters,
            Self::FindIdentical => Action::FindIdentical,
            Self::FindSimilar => Action::FindSimilar,
            Self::Fit => Action::ZoomFit,
            Self::ActualSize => Action::Zoom100,
            Self::Fullscreen => Action::ToggleFullscreen,
            Self::InfoHud => Action::ToggleInfoHud,
            Self::Slideshow => Action::ToggleSlideshow,
            Self::RawDemosaic => Action::ToggleRawDemosaic,
            Self::RotateLeft => Action::RotateCcw,
            Self::RotateRight => Action::RotateCw,
            Self::FlipHorizontal => Action::FlipHorizontal,
            Self::FlipVertical => Action::FlipVertical,
            Self::SaveRotations => Action::SaveRotations,
            Self::Accept => Action::ToggleAccept,
            Self::Reject => Action::ToggleReject,
            Self::ShowRejected => Action::ToggleShowRejected,
            Self::ClearRating => Action::ClearRating,
            Self::Tags => Action::EditTags,
            Self::AddToAlbum => Action::AddToAlbum,
            Self::Undo => Action::UndoMetadata,
            Self::FolderOverview => Action::ToggleOverview,
            Self::Library => Action::ToggleLibrary,
            Self::NextImage => Action::NextImage,
            Self::PreviousImage => Action::PrevImage,
            Self::Search => Action::ToggleSearch,
            Self::Browse => Action::ToggleBrowse,
            Self::Filter => Action::ToggleFilterMenu,
            Self::Sort => Action::ToggleSortMenu,
            Self::Pairs => Action::TogglePairs,
            Self::Bursts => Action::ToggleBursts,
            Self::Stack => Action::ToggleStack,
            Self::CopyImage => Action::CopyImage,
            Self::CopyPath => Action::CopyPath,
            Self::Reveal => Action::RevealInExplorer,
            Self::Properties => Action::FileProperties,
            Self::Rename => Action::RenameFiles,
            Self::MoveTo => Action::MoveToFolder,
            Self::Export => Action::Export,
            Self::Delete => Action::DeleteToRecycleBin,
            Self::GalleryStrip => Action::ToggleGallery,
            Self::Toolbar => Action::ToggleToolbar,
            Self::FoldersPanel => Action::ToggleFoldersPanel,
            Self::PropertiesPanel => Action::TogglePropertiesPanel,
            Self::ToggleAllPanels => Action::ToggleAllPanels,
            Self::Checkerboard => Action::ToggleCheckerboard,
            Self::AlwaysOnTop => Action::ToggleAlwaysOnTop,
            Self::Settings => Action::OpenSettings,
        })
    }
}

fn entry(config: &AppConfig, item: MenuItem, checked: bool, enabled: bool) -> MenuEntry {
    let command = item.command();
    let shortcut = match command {
        MenuCommand::Action(action) => config.bound_chord(action).map(|c| c.display()),
        MenuCommand::OpenSelected => Some("Enter".to_string()),
        MenuCommand::SelectAll => Some("Ctrl+A".to_string()),
        MenuCommand::OpenWith | MenuCommand::CopyTo | MenuCommand::Library(_) => None,
    };
    let label = item.label().to_string();
    MenuEntry::Item { label, shortcut: shortcut.unwrap_or_default(), command, checked, enabled }
}

/// How the grid's context menu sees the selection.
struct SelectionInfo {
    count: usize,
    /// The flag all of them have.
    pick: Option<u8>,
    any_rated: bool,
}

impl AppCore {
    fn selection_info(&self) -> Option<SelectionInfo> {
        let ov = self.overview.as_ref()?;
        let mut picks = Vec::new();
        let mut any_rated = false;
        for path in self.folder_index.items.iter().filter(|p| ov.ui.is_selected(p)) {
            let meta = self.rating_cache.get(path);
            picks.push(meta.map_or(PICK_NONE, |m| m.pick_label));
            any_rated |= meta.is_some_and(|m| m.rating > 0);
        }
        let first = picks.first().copied();
        let pick = first.filter(|f| picks.iter().all(|p| p == f));
        Some(SelectionInfo { count: ov.ui.selected_count(), pick, any_rated })
    }

    /// Whether `item` makes sense for the viewed image, and has a check mark.
    fn canvas_item(&self, item: MenuItem) -> Option<bool> {
        use MenuItem::*;
        let has_path = self.current_path.is_some();
        let has_image = has_path || self.current_meta.is_some();
        let can_step = |by| has_path && self.folder_index.can_step(by, self.config.gallery_overflow);
        let meta = self.current_rating_meta();
        let stack = self.focused_stack();
        let (applies, checked) = match item {
            Open | SelectAll | SelectExtraCopies | FindIdentical | FindSimilar => (false, false),
            ShowAll => (self.is_list_narrowed(), false),
            Compare | NextImage => (can_step(1), false),
            PreviousImage => (can_step(-1), false),
            Fit => (has_image, self.camera.fit_mode),
            ActualSize | RotateLeft | RotateRight | FlipHorizontal | FlipVertical | CopyImage => {
                (has_image, false)
            }
            SaveRotations => (self.unsaved_turns() > 0, false),
            Fullscreen => (true, self.fullscreen),
            InfoHud => (has_image, self.info_hud_visible),
            Slideshow => (has_path, self.slideshow_active),
            RawDemosaic => (self.current_is_raw(), self.current_raw_demosaiced()),
            Accept => (has_path, meta.pick_label == PICK_ACCEPTED),
            Reject => (has_path, meta.pick_label == PICK_REJECTED),
            ShowRejected => (self.can_toggle_show_rejected(), self.rejected_hide.show_temp),
            ClearRating => (has_path && meta.rating > 0, false),
            Undo => (self.can_undo_current_meta() || self.can_undo_file_op(), false),
            FolderOverview => (has_path && self.config.grid_views.has_overview(), false),
            Library => (self.config.grid_views.has_library(), false),
            Search | Browse | Filter | Sort => (has_path, false),
            Pairs => (true, self.config.stack_pairs),
            Bursts => (self.library.is_some(), self.config.stack_bursts),
            Stack => (stack.is_some(), stack.is_some_and(|p| self.folder_index.stacks.is_open(&p))),
            RemoveFromAlbum => (has_path && self.chosen().album.is_some(), false),
            Tags | AddToAlbum | CopyPath | OpenWith | Reveal | Properties | Rename | MoveTo | CopyTo | Export
            | Delete => (has_path, false),
            GalleryStrip => (true, self.config.gallery_visible),
            Toolbar => (true, self.is_toolbar_shown()),
            FoldersPanel => (false, false),
            PropertiesPanel => (has_path, self.is_panel_visible(PanelId::Properties)),
            ToggleAllPanels => (self.any_panel_available(), false),
            Checkerboard => (true, self.config.checkerboard_transparency),
            AlwaysOnTop => (true, self.always_on_top),
            Settings => (true, false),
        };
        applies.then_some(checked)
    }

    /// The same for the images selected in a grid.
    fn grid_item(&self, item: MenuItem, selection: &SelectionInfo) -> Option<bool> {
        use MenuItem::*;
        let any = selection.count > 0;
        let one = selection.count == 1;
        let several_shown = self.folder_index.items.len() > 1;
        let duplicates = self.folder_index.duplicates.is_some();
        let undo = self.overview.as_ref().is_some_and(|ov| !ov.undo.is_empty());
        let stack = self.focused_stack();
        let (applies, checked) = match item {
            Open | Reveal | Properties => (one, false),
            SelectAll => (several_shown, false),
            Compare => (several_shown && any && selection.count <= MAX_COMPARED, false),
            SelectExtraCopies => (duplicates, false),
            ShowAll => (self.is_list_narrowed(), false),
            FindIdentical | FindSimilar => (several_shown && !duplicates, false),
            Accept => (any, selection.pick == Some(PICK_ACCEPTED)),
            Reject => (any, selection.pick == Some(PICK_REJECTED)),
            ShowRejected => (self.can_toggle_show_rejected(), self.rejected_hide.show_temp),
            ClearRating => (any && selection.any_rated, false),
            Undo => (undo || self.can_undo_file_op(), false),
            // Only from one grid to the other.
            FolderOverview => {
                (one && self.library.is_some() && self.config.grid_views.has_overview(), false)
            }
            Library => (self.library.is_none() && self.config.grid_views.has_library(), false),
            RemoveFromAlbum => (any && self.chosen().album.is_some(), false),
            Tags | AddToAlbum | CopyPath | Rename | MoveTo | CopyTo | Export | Delete => (any, false),
            Pairs => (true, self.config.stack_pairs),
            Bursts => (self.library.is_some(), self.config.stack_bursts),
            Stack => (stack.is_some(), stack.is_some_and(|p| self.folder_index.stacks.is_open(&p))),
            Search | Filter | Sort | Settings => (true, false),
            Browse => (true, self.is_panel_visible(PanelId::Browse)),
            SaveRotations => (self.unsaved_turns() > 0, false),
            Fullscreen => (true, self.fullscreen),
            Toolbar => (true, self.is_toolbar_shown()),
            FoldersPanel => (self.is_panel_available(PanelId::Folders), self.is_panel_visible(PanelId::Folders)),
            PropertiesPanel => (self.is_panel_available(PanelId::Properties), self.is_panel_visible(PanelId::Properties)),
            ToggleAllPanels => (self.any_panel_available(), false),
            AlwaysOnTop => (true, self.always_on_top),
            Fit | ActualSize | InfoHud | Slideshow | RawDemosaic | RotateLeft | RotateRight
            | FlipHorizontal | FlipVertical | NextImage | PreviousImage | CopyImage | OpenWith
            | GalleryStrip | Checkerboard => (false, false),
        };
        applies.then_some(checked)
    }

    /// The right-click menu for the viewed image or, if a grid is open, for what is selected there.
    pub fn context_menu(&self) -> Vec<MenuEntry> {
        let selection = self.selection_info();
        let mut entries = Vec::with_capacity(40);
        for (_, items) in MENU_GROUPS {
            let shown = items
                .iter()
                .filter(|item| !self.config.hidden_menu_items.contains(item))
                .filter_map(|&item| {
                    let checked = match &selection {
                        Some(selection) => self.grid_item(item, selection),
                        None => self.canvas_item(item),
                    }?;
                    Some(entry(&self.config, item, checked, true))
                });
            let start = entries.len();
            entries.extend(shown);
            if start > 0 && entries.len() > start {
                entries.insert(start, MenuEntry::Separator);
            }
        }
        if entries.is_empty() {
            // Everything is hidden: offer the way back.
            entries.push(entry(&self.config, MenuItem::Settings, false, true));
        }
        entries
    }

    /// The menu behind the button in the top right corner. Always has the same entries, so that
    /// everything stays where it was.
    pub fn main_menu(&self) -> Vec<MenuEntry> {
        use MenuItem::*;
        let config = &self.config;
        let grid = self.overview.is_some();
        let action = |label: &str, action: Action| MenuEntry::Item {
            label: label.to_string(),
            shortcut: config.bound_chord(action).map(|c| c.display()).unwrap_or_default(),
            command: MenuCommand::Action(action),
            checked: false,
            enabled: true,
        };
        let on_canvas = |item, checked| entry(config, item, checked, !grid);
        let filtered = self.is_list_narrowed();
        let several = self.folder_index.items.len() > 1;
        let mut m = vec![action("Open File…", Action::OpenFile)];
        if config.grid_views.has_library() {
            m.push(action("Import from Memory Card…", Action::ImportPhotos));
        }
        m.push(entry(config, SaveRotations, false, self.unsaved_turns() > 0));
        m.push(MenuEntry::Separator);
        if config.grid_views.has_overview() {
            m.push(entry(config, FolderOverview, grid && self.library.is_none(), true));
        }
        if config.grid_views.has_library() {
            m.push(entry(config, Library, grid && self.library.is_some(), true));
        }
        m.extend([
            on_canvas(GalleryStrip, config.gallery_visible),
            MenuEntry::Separator,
            entry(
                config,
                FoldersPanel,
                self.is_panel_visible(PanelId::Folders),
                self.is_panel_available(PanelId::Folders),
            ),
            entry(
                config,
                PropertiesPanel,
                self.is_panel_visible(PanelId::Properties),
                grid || self.current_path.is_some(),
            ),
            MenuEntry::Item {
                label: if self.panels_hidden_by_tab() {
                    "Show Panels".to_string()
                } else {
                    "Hide Panels".to_string()
                },
                shortcut: config
                    .bound_chord(Action::ToggleAllPanels)
                    .map(|c| c.display())
                    .unwrap_or_default(),
                command: MenuCommand::Action(Action::ToggleAllPanels),
                checked: false,
                enabled: self.any_panel_available(),
            },
            MenuEntry::Separator,
            entry(config, Search, false, true),
            entry(config, Browse, self.is_panel_visible(PanelId::Browse) || (self.browse.open && !grid), true),
            entry(config, Filter, false, true),
            entry(config, ShowAll, false, filtered),
            entry(config, ShowRejected, self.rejected_hide.show_temp, self.can_toggle_show_rejected()),
            entry(config, Sort, false, true),
            entry(config, Pairs, config.stack_pairs, true),
            entry(config, Bursts, config.stack_bursts, true),
            entry(config, FindIdentical, false, several),
            entry(config, FindSimilar, false, several),
            MenuEntry::Separator,
            on_canvas(InfoHud, self.info_hud_visible),
            on_canvas(Slideshow, self.slideshow_active),
            entry(config, Fullscreen, self.fullscreen, true),
            entry(config, AlwaysOnTop, self.always_on_top, true),
            entry(config, Toolbar, self.is_toolbar_shown(), true),
            MenuEntry::Separator,
            entry(config, Settings, false, true),
            action("Close Window", Action::CloseWindow),
        ]);
        m
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::metadata::RecentSelfWrite;
    use std::collections::HashSet;
    use std::path::PathBuf;

    fn core_with(files: &[&str], config: AppConfig) -> AppCore {
        let mut core = AppCore::new(config, RecentSelfWrite::default(), None, false);
        core.folder_index.clear(PathBuf::from("/photos"));
        core.folder_index.all_items = files.iter().map(|f| PathBuf::from("/photos").join(f)).collect();
        core.folder_index.items = core.folder_index.all_items.clone();
        core.current_path = core.folder_index.items.first().cloned();
        core
    }

    fn labels(entries: &[MenuEntry]) -> Vec<&str> {
        entries
            .iter()
            .map(|e| match e {
                MenuEntry::Item { label, .. } => label.as_str(),
                MenuEntry::Separator => "-",
            })
            .collect()
    }

    fn assert_tidy(entries: &[MenuEntry]) {
        let labels = labels(entries);
        assert_ne!(labels.first(), Some(&"-"));
        assert_ne!(labels.last(), Some(&"-"));
        assert!(labels.windows(2).all(|w| w != ["-", "-"]), "{labels:?}");
    }

    #[test]
    fn every_item_is_in_exactly_one_group() {
        let mut seen = HashSet::new();
        for item in MENU_GROUPS.iter().flat_map(|(_, items)| items.iter()) {
            assert!(seen.insert(item), "{item:?} twice");
        }
        assert_eq!(seen.len(), MenuItem::Settings as usize + 1);
    }

    #[test]
    fn only_what_applies_is_offered() {
        let core = core_with(&["a.jpg", "b.jpg"], AppConfig::default());
        let menu = core.context_menu();
        assert_tidy(&menu);
        let menu = labels(&menu);
        assert!(menu.len() < 32, "{}", menu.len());
        assert!(menu.contains(&"Rename…") && menu.contains(&"Library"));
        for absent in ["Direct RAW Demosaic", "Undo Last Change", "Select All", "Next Image"] {
            assert!(!menu.contains(&absent), "{absent}");
        }
        let empty = core_with(&[], AppConfig::default());
        let menu = empty.context_menu();
        assert_tidy(&menu);
        assert!(!labels(&menu).contains(&"Move to Folder…"));

        // Clear Star Rating is visible by default once `0` is unbound.
        assert!(!HIDDEN_BY_DEFAULT.contains(&MenuItem::ClearRating));
        let mut rated = core_with(&["a.jpg"], AppConfig::default());
        rated.rating_cache.insert(
            PathBuf::from("/photos/a.jpg"),
            crate::core::metadata::ImageRatingMeta { rating: 3, ..Default::default() },
        );
        assert!(labels(&rated.context_menu()).contains(&"Clear Star Rating"));
    }

    #[test]
    fn hidden_items_stay_away_and_settings_remain_reachable() {
        let all: Vec<MenuItem> =
            MENU_GROUPS.iter().flat_map(|(_, items)| items.iter().copied()).collect();
        let config = AppConfig { hidden_menu_items: all, ..AppConfig::default() };
        let core = core_with(&["a.jpg"], config);
        assert_eq!(labels(&core.context_menu()), ["Settings…"]);

        let config = AppConfig { hidden_menu_items: Vec::new(), ..AppConfig::default() };
        let core = core_with(&["a.cr3", "b.jpg"], config);
        let menu = core.context_menu();
        assert_tidy(&menu);
        assert!(labels(&menu).contains(&"Direct RAW Demosaic"));
    }

    #[test]
    fn main_menu_keeps_its_shape() {
        let mut core = core_with(&["a.jpg", "b.jpg"], AppConfig::default());
        let before = labels(&core.main_menu()).len();
        core.folder_index.search_query = "x".into();
        core.info_hud_visible = true;
        assert_eq!(labels(&core.main_menu()).len(), before);
        assert_tidy(&core.main_menu());
    }
}
