//! Platform-independent viewer state and business logic shared by the Windows (Win32/Direct2D)
//! and Linux (winit/wgpu) backends. Keeping ratings, metadata events, folder filtering, overview
//! batch edits, settings mutations, keybind capture, and file-op bookkeeping in one place ensures
//! both platforms behave identically and fixes never drift between ports.

use crate::core::album_popup::AlbumPopup;
use crate::core::albums::{path_key, AlbumStore};
use crate::core::browse::{BrowseState, CONTEXT_BAR_H};
use crate::core::catalog::Selection;
use crate::core::cache::{CacheKey, DecodedRamCache, DEFAULT_RAM_CACHE_BYTES};
use crate::core::canvas::{CanvasCamera, ViewTransform, ViewportRect};
use crate::core::compare::{CompareState, LABEL_H};
use crate::core::config::{Action, AppConfig, BackgroundView, EscapeKey, ExcludeClick, KeyChord, ShowVideos, StartView};
use crate::core::drag::PhotoDrag;
use crate::core::decode::{
    has_fast_scrub_preview, is_cr3_extension, is_raw_extension, DecodedAnimation, DecodeMode, ImageMeta,
};
use crate::core::duplicates::DuplicateSearch;
use crate::core::export::{ExportJob, ExportState};
use crate::core::import::{ImportJob, ImportPopup};
use crate::core::folder::FolderIndex;
use crate::core::histogram::HistogramData;
use crate::core::library::LibraryCore;
use crate::core::library_folders::LibraryFolders;
use crate::core::toast::ToastState;
use crate::core::turns::{can_store_turn, TurnsBeingSaved};
use crate::core::metadata::{
    cached_or_read_rating, record_self_write, supports_embedded_metadata, ImageRatingMeta,
    MetaEdit, MetadataEvent, MetadataWorker, RecentSelfWrite, UndoStep, WriteOutcome,
};
use crate::core::folder_ops::FolderTask;
use crate::core::overview::{
    status_text, FileOp, FileOpKind, OverviewBar, OverviewFrame, OverviewGrid, OverviewHit, OverviewState, RatingEdit,
    MAX_BLOCKING_RATING_READS, OVERVIEW_BAR_HEIGHT_DIP, OVERVIEW_CARD_WIDTHS,
};
use crate::core::paint::{filter_menu_panel, sort_menu_panel, Ink, Panel};
use crate::core::panels::{PanelsState, UiFocus};
use crate::core::popup::TaskSender;
use crate::core::properties::PropertiesState;
use crate::core::rejected_hide::RejectedHideState;
use crate::core::rename::RenameState;
use crate::core::settings::SettingsState;
use crate::core::tag_picker::TagPickerState;
use crate::core::tag_edit::TagEdits;
use crate::core::tags::ColorLabel;
use crate::core::thumbnails::ThumbnailScheduler;
use crate::core::video::is_video;
use crate::core::ui::{
    compute_filter_menu_layout, compute_overview_toolbar_layout, compute_search_bar_layout_in,
    compute_sort_menu_layout, compute_toolbar_layout, format_titlebar, hit_test_filter_menu,
    hit_test_sort_menu, FilterMenuHit, FilterMenuLayout, FilterMenuState, GalleryDragState,
    GalleryState, SearchBarLayout, SearchBarState, SortMenuLayout, SortMenuState, TextKey,
    ToolbarIcon, ToolbarLayout, TooltipState, GALLERY_HEIGHT_DIP, TOOLBAR_HEIGHT_DIP,
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const SETTLE_HQ_DELAY_MS: u64 = 60;
pub const PREFETCH_PROMOTE_DELAY_MS: u64 = 50;
/// Steps closer together than this only show previews, like a key held down. Someone tapping the key
/// is slower, and then two images can be loaded completely in advance.
pub const RAPID_SCRUB_WINDOW_MS: u64 = 70;
/// The mouse has to rest on an image of the strip for this long before it is loaded in advance.
pub const HOVER_LOAD_DELAY_MS: u64 = 50;
/// Steps closer together than this are likely to go on.
const QUICK_STEP: Duration = Duration::from_millis(450);
pub const TOOLTIP_DELAY_MS: u64 = 450;
pub const TITLEBAR_THROTTLE_MS: u64 = 50;
/// How often the overview catches up with ratings still being read from disk.
pub const OVERVIEW_REBUILD_DELAY_MS: u64 = 200;
pub const MAX_CACHED_HISTOGRAMS: usize = 16;
pub const PREFETCH_AHEAD: usize = 6;
pub const MAX_UNDO_PER_IMAGE: usize = 64;
pub const UNREADABLE_RATING: &str = "Nothing changed: the current rating could not be read";

/// Exists only while the folder overview is open so normal viewing pays zero memory/CPU cost.
pub struct OverviewCore {
    pub ui: OverviewState,
    /// Its own workers and queue, so the gallery strip's thumbnails are left alone.
    pub thumbs: ThumbnailScheduler,
    pub thumb_dim: u32,
    /// Images changed by each rating edit made here, for Ctrl+Z.
    pub undo: Vec<Vec<PathBuf>>,
    /// Ratings the active filter still waits for.
    pub ratings_left: usize,
    pub rebuild_due: bool,
}

impl OverviewCore {
    fn remember_edit(&mut self, changed: Vec<PathBuf>) {
        if self.undo.len() >= MAX_UNDO_PER_IMAGE {
            self.undo.remove(0);
        }
        self.undo.push(changed);
    }

    /// The newest edit of `path` has been taken back on its own, on the light table.
    pub(crate) fn forget_edit(&mut self, path: &Path) {
        if let Some(changed) = self.undo.iter_mut().rev().find(|c| c.iter().any(|p| p == path)) {
            changed.retain(|p| p != path);
        }
        self.undo.retain(|changed| !changed.is_empty());
    }
}

/// What the window has to do after a key in the focused search bar.
#[derive(Debug, PartialEq, Eq)]
pub enum SearchKeyOutcome {
    Redraw,
    RebuildFilter,
    /// Enter: the results no longer contain the image on screen.
    Open(PathBuf),
    /// Up / Down step through the matching images without leaving the search.
    Step(Action),
    /// Up / Down in the overview: leave the text field for the results.
    ToResults,
}

/// Confirmation of an edit of the image on screen.
#[derive(Debug, PartialEq, Eq)]
pub struct EditToast {
    pub text: String,
    /// The title bar already shows the new value (stars and flag).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub in_title: bool,
}

impl EditToast {
    fn new(prefix: &str, from: &ImageRatingMeta, to: &ImageRatingMeta) -> Self {
        let edit = MetaEdit::between(from, to);
        if let Some(color) = edit.color {
            let text = match color {
                ColorLabel::None => format!("{prefix}No label"),
                color => format!("{prefix}Label {}", color.name()),
            };
            return Self { text, in_title: false };
        }
        if !edit.add_tags.is_empty() || !edit.remove_tags.is_empty() {
            let text = match (edit.add_tags.as_slice(), edit.remove_tags.as_slice()) {
                ([], removed) => format!("{prefix}Removed tag {}", removed.join(", ")),
                (added, _) => format!("{prefix}Added tag {}", added.join(", ")),
            };
            return Self { text, in_title: false };
        }
        let stars = match to.rating {
            0 => "Unrated".to_string(),
            n => "★".repeat(usize::from(n)),
        };
        let flag = to.format_flag().map(|f| format!(" · {f}")).unwrap_or_default();
        Self { text: format!("{prefix}{stars}{flag}"), in_title: true }
    }
}

/// Outcome of `AppCore::apply_single_rating_edit`.
#[derive(Debug)]
pub enum SingleRatingOutcome {
    NoChange,
    Toast(&'static str),
    Warning(&'static str),
    Applied {
        toast: EditToast,
        rebuild_filter: bool,
        auto_advance: bool,
    },
}

/// Outcome of `AppCore::undo_single_rating`.
#[derive(Debug)]
pub enum UndoSingleOutcome {
    NoChange,
    Undone {
        toast: EditToast,
        rebuild_filter: bool,
    },
}

/// Outcome of `AppCore::rate_overview_selection`.
#[derive(Debug)]
pub enum OverviewRatingOutcome {
    NoChange,
    Toast(String),
    Warning(&'static str),
    Applied {
        message: String,
        rebuild_filter: bool,
    },
}

/// Outcome of `AppCore::undo_overview_rating`.
#[derive(Debug)]
pub enum OverviewUndoOutcome {
    NoChange,
    Undone {
        message: String,
        rebuild_filter: bool,
    },
}

/// Side effects of handling a `MetadataEvent`.
#[derive(Debug, Default)]
pub struct MetaEventEffects {
    pub schedule_overview_rebuild: bool,
    pub schedule_strip_rebuild: bool,
    pub rebuild_filter_now: bool,
    pub redraw: bool,
    pub update_title: bool,
    pub toast: Option<String>,
    /// Shown with a button for `AppCore::undo_from_toast`.
    pub undo_toast: Option<String>,
    pub warning: Option<String>,
    pub start_pending_file_op: Option<FileOp>,
    /// This image file has been turned: turn what the renderer has of it, and get a new thumbnail.
    pub turned: Option<(PathBuf, ViewTransform)>,
    /// Everything is saved that the window was waiting for before closing.
    pub close: bool,
}

/// Side effects of processing externally changed files reported by `FolderWatcher`.
#[derive(Debug, Default)]
pub struct ChangedFilesEffects {
    pub evict_paths: Vec<PathBuf>,
    pub reload_current: Option<PathBuf>,
    pub need_folder_rescan: bool,
    pub redraw: bool,
}

/// Shared viewer state composed into both the Windows and Linux window structs.
pub struct AppCore {
    pub ram_cache: DecodedRamCache,
    pub folder_index: FolderIndex,
    pub recent_self_write: RecentSelfWrite,
    pub config: AppConfig,
    pub camera: CanvasCamera,
    pub current_path: Option<PathBuf>,
    pub current_meta: Option<ImageMeta>,
    /// Cached star rating & digiKam pick label per image path.
    pub rating_cache: HashMap<PathBuf, ImageRatingMeta>,
    /// Files whose metadata read failed (e.g. locked/inaccessible). Excluded from `rating_cache`
    /// so edits still refuse them and filters never misclassify them as unrated, while letting
    /// folder-wide rating scans finish instead of waiting on them forever.
    pub unreadable_ratings: HashSet<PathBuf>,
    /// Per-image `Ctrl+Z` history: the edits that take the last ones back.
    pub undo_stacks: HashMap<PathBuf, Vec<UndoStep>>,
    /// Per-image view-only rotations & flips remembered within this folder session.
    /// See `UndoStep::id`.
    pub(crate) last_edit_id: u64,
    /// How images are turned on the screen, on top of what their files say.
    pub user_transforms: HashMap<PathBuf, ViewTransform>,
    pub turns_being_saved: TurnsBeingSaved,
    pub tag_edits: TagEdits,
    /// Per-image RAW direct demosaic toggles remembered within this folder session.
    pub raw_demosaic_toggled: HashSet<PathBuf>,
    /// True while an async `D` RAW demosaic is actively running for the current image.
    pub demosaicing_current: bool,
    /// Last folder navigation direction (`+1` forward, `-1` backward) for directional prefetching.
    pub last_nav_dir: i8,
    /// Timestamp of the last `open_path` switch (used to detect rapid arrow-key scrubbing).
    pub last_open_time: Instant,
    /// Time between the last two images.
    step_gap: Duration,
    /// Loaded because the mouse is on it in the strip.
    pub hover_load: Option<CacheKey>,
    /// True while dispatching an auto-repeating key press.
    pub key_auto_repeat: bool,
    pub decode_generation: u64,
    pub loading_initial: bool,
    pub status_hint: Option<String>,
    pub hovered_toolbar: Option<ToolbarIcon>,
    pub gallery_state: GalleryState,
    pub gallery_drag: Option<GalleryDragState>,
    pub last_synced_gallery_index: Option<usize>,
    pub filter_menu: FilterMenuState,
    pub sort_menu: SortMenuState,
    pub search_bar: SearchBarState,
    pub tag_picker: TagPickerState,
    pub browse: BrowseState,
    pub rename: Option<Box<RenameState>>,
    pub albums: AlbumStore,
    pub album_popup: Option<Box<AlbumPopup>>,
    /// The user was asked whether to delete the files or only take them out of the album.
    pub(crate) delete_confirmed: bool,
    /// The renamed files, and `last_edit_id` at that time.
    pub(crate) last_rename: Option<(u64, Vec<Vec<(PathBuf, PathBuf)>>)>,
    pub(crate) last_move: Option<crate::core::rename::LastMove>,
    pub duplicate_search: Option<DuplicateSearch>,
    pub export: Option<Box<ExportState>>,
    pub import: Option<Box<ImportPopup>>,
    pub running_export: Option<Arc<ExportJob>>,
    pub running_import: Option<Arc<ImportJob>>,
    /// The light table; covers everything else while it is open.
    pub compare: Option<Box<CompareState>>,
    /// Files are being renamed, so what the disk looks like at the moment doesn't count.
    pub renaming: bool,
    /// Brings results of background work into the window's event queue.
    pub tasks: Option<TaskSender>,
    pub settings: SettingsState,
    pub info_hud_visible: bool,
    pub cached_histogram: Option<(PathBuf, HistogramData)>,
    /// Recently computed histograms, so returning to an image needs no GPU readback.
    pub recent_histograms: VecDeque<(CacheKey, HistogramData)>,
    pub fullscreen: bool,
    pub fullscreen_gallery_override: bool,
    /// The toolbar was asked for while viewing an image in fullscreen.
    pub fullscreen_toolbar_override: bool,
    pub always_on_top: bool,
    pub slideshow_active: bool,
    pub slideshow_paused: bool,
    pub active_anim: Option<DecodedAnimation>,
    pub anim_frame_idx: usize,
    pub anim_paused: bool,
    pub folder_scan_gen: u64,
    pub folder_scan_in_flight: bool,
    pub folder_scan_pending: bool,
    pub toast: Option<ToastState>,
    pub rejected_hide: RejectedHideState,
    /// The library before a folder was removed, and the folder that was chosen in it.
    pub(crate) folder_undo: Option<(LibraryFolders, Selection)>,
    pub pending_tooltip: Option<TooltipState>,
    pub active_tooltip: Option<TooltipState>,
    pub dragging: bool,
    pub interactive_motion: bool,
    pub last_titlebar_update: Instant,
    pub titlebar_dirty: bool,
    pub overview: Option<Box<OverviewCore>>,
    /// The image was picked in a grid, or there was none to begin with: Esc leads back to the grid,
    /// not to the image.
    pub grid_is_home: bool,
    /// Replaces the folder as the source of images while it is open.
    pub library: Option<Box<LibraryCore>>,
    pub panels: PanelsState,
    pub properties: PropertiesState,
    /// Monotonic counter bumped whenever `rating_cache` or `unreadable_ratings` changes.
    pub rating_gen: u64,
    pub(crate) drag: Option<PhotoDrag>,
    /// Waits until changed ratings are saved before starting a batch file operation.
    pub pending_file_op: Option<Box<FileOp>>,
    /// Images with an edit that couldn't be saved, until their metadata is read again.
    failed_writes: HashSet<PathBuf>,
    /// The settings as this window last loaded or saved them.
    saved_config: AppConfig,
    pub last_transfer_dir: Option<PathBuf>,
    pub last_export_dir: Option<PathBuf>,
}

impl AppCore {
    pub fn new(
        config: AppConfig,
        recent_self_write: RecentSelfWrite,
        initial_path: Option<PathBuf>,
        loading_initial: bool,
    ) -> Self {
        let grid_is_home = initial_path.is_none();
        Self {
            ram_cache: DecodedRamCache::new(DEFAULT_RAM_CACHE_BYTES),
            folder_index: FolderIndex::new(&config),
            recent_self_write,
            saved_config: config.clone(),
            config,
            camera: CanvasCamera::default(),
            current_path: initial_path,
            current_meta: None,
            rating_cache: HashMap::new(),
            unreadable_ratings: HashSet::new(),
            undo_stacks: HashMap::new(),
            last_edit_id: 0,
            user_transforms: HashMap::new(),
            turns_being_saved: TurnsBeingSaved::default(),
            tag_edits: TagEdits::default(),
            raw_demosaic_toggled: HashSet::new(),
            demosaicing_current: false,
            last_nav_dir: 1,
            last_open_time: Instant::now() - Duration::from_secs(10),
            step_gap: Duration::from_secs(10),
            hover_load: None,
            key_auto_repeat: false,
            decode_generation: 1,
            loading_initial,
            status_hint: None,
            hovered_toolbar: None,
            gallery_state: GalleryState::default(),
            gallery_drag: None,
            last_synced_gallery_index: None,
            filter_menu: FilterMenuState::default(),
            sort_menu: SortMenuState::default(),
            search_bar: SearchBarState::default(),
            tag_picker: TagPickerState::default(),
            browse: BrowseState::default(),
            rename: None,
            albums: AlbumStore::default(),
            album_popup: None,
            delete_confirmed: false,
            last_rename: None,
            last_move: None,
            renaming: false,
            duplicate_search: None,
            export: None,
            running_export: None,
            running_import: None,
            import: None,
            compare: None,
            tasks: None,
            settings: SettingsState::default(),
            info_hud_visible: false,
            cached_histogram: None,
            recent_histograms: VecDeque::new(),
            fullscreen: false,
            fullscreen_gallery_override: false,
            fullscreen_toolbar_override: false,
            always_on_top: false,
            slideshow_active: false,
            slideshow_paused: false,
            active_anim: None,
            anim_frame_idx: 0,
            anim_paused: false,
            folder_scan_gen: 0,
            folder_scan_in_flight: false,
            folder_scan_pending: false,
            toast: None,
            rejected_hide: RejectedHideState::default(),
            folder_undo: None,
            pending_tooltip: None,
            active_tooltip: None,
            dragging: false,
            interactive_motion: false,
            last_titlebar_update: Instant::now(),
            titlebar_dirty: false,
            overview: None,
            grid_is_home,
            library: None,
            panels: PanelsState::default(),
            properties: PropertiesState::default(),
            rating_gen: 0,
            pending_file_op: None,
            failed_writes: HashSet::new(),
            drag: None,
            last_transfer_dir: None,
            last_export_dir: None,
        }
    }

    /// In fullscreen, an image is shown without the toolbar until it is asked for. The grids keep
    /// it: they are for working, not for looking at one image.
    pub fn is_toolbar_shown(&self) -> bool {
        let visible = if self.fullscreen && self.overview.is_none() {
            self.fullscreen_toolbar_override
        } else {
            self.config.toolbar_visible
        };
        visible && self.compare.is_none()
    }

    /// The window has to be laid out again afterwards.
    pub fn toggle_toolbar(&mut self) {
        if self.fullscreen && self.overview.is_none() {
            self.fullscreen_toolbar_override = !self.fullscreen_toolbar_override;
        } else {
            self.config.toolbar_visible = !self.config.toolbar_visible;
            self.save_config();
        }
        if !self.is_toolbar_shown() {
            self.close_menus();
        }
    }

    /// Enters or leaves fullscreen, which starts with nothing but the image.
    pub fn toggle_fullscreen(&mut self) {
        self.fullscreen = !self.fullscreen;
        self.fullscreen_gallery_override = false;
        self.fullscreen_toolbar_override = false;
    }

    /// The underlying content view (`Viewing`, `Overview`, or `Library`), ignoring Compare overlay.
    /// `self.library` stays `Some` while viewing an image opened from the library so `Esc` can
    /// return to it; the Library grid is only on screen when `self.overview` is also `Some`.
    pub fn content_view(&self) -> BackgroundView {
        if self.overview.is_none() {
            BackgroundView::Viewing
        } else if self.library.is_some() {
            BackgroundView::Library
        } else {
            BackgroundView::Overview
        }
    }

    pub fn active_view(&self) -> BackgroundView {
        if self.compare.is_some() {
            BackgroundView::Viewing
        } else {
            self.content_view()
        }
    }

    pub fn is_gallery_shown(&self) -> bool {
        !self.is_image_covered() && self.has_gallery_strip()
    }

    /// Whether normal viewing shows the strip, even if the overview covers it right now.
    pub fn has_gallery_strip(&self) -> bool {
        let visible = if self.fullscreen {
            self.fullscreen_gallery_override || self.search_bar.open
        } else {
            self.config.gallery_visible || self.search_bar.open
        };
        visible
            && (!self.folder_index.items.is_empty()
                || (!self.folder_index.all_items.is_empty()
                    && (self.folder_index.has_active_filter_or_search() || self.search_bar.open)))
    }

    /// Height of whatever sits below the floating search bar.
    pub fn bottom_bar_h_dip(&self) -> f32 {
        if self.compare.is_some() {
            LABEL_H
        } else if self.overview.is_some() {
            OVERVIEW_BAR_HEIGHT_DIP
        } else if self.is_gallery_shown() {
            GALLERY_HEIGHT_DIP
        } else {
            0.0
        }
    }

    pub fn current_is_raw(&self) -> bool {
        self.current_path.as_deref().is_some_and(is_raw_extension)
    }

    pub fn current_raw_demosaiced(&self) -> bool {
        self.current_path
            .as_ref()
            .is_some_and(|p| self.raw_demosaic_toggled.contains(p))
    }

    pub fn current_rating_meta(&self) -> ImageRatingMeta {
        self.current_path
            .as_ref()
            .and_then(|p| self.rating_cache.get(p).cloned())
            .unwrap_or_default()
    }

    pub fn can_undo_current_meta(&self) -> bool {
        self.current_path
            .as_ref()
            .and_then(|p| self.undo_stacks.get(p))
            .is_some_and(|s| !s.is_empty())
    }

    pub fn decode_mode_for(&self, path: &Path) -> DecodeMode {
        if is_raw_extension(path) && self.raw_demosaic_toggled.contains(path) {
            DecodeMode::RawDemosaic
        } else {
            DecodeMode::FastPreview
        }
    }

    pub fn current_cache_key(&self) -> Option<CacheKey> {
        let p = self.current_path.as_ref()?;
        Some(CacheKey::new(p.clone(), self.decode_mode_for(p)))
    }

    pub fn user_transform(&self) -> ViewTransform {
        self.current_path
            .as_ref()
            .and_then(|p| self.user_transforms.get(p).copied())
            .unwrap_or(ViewTransform::IDENTITY)
    }

    pub fn combined_transform(&self) -> ViewTransform {
        let base = self
            .current_meta
            .as_ref()
            .map_or(ViewTransform::IDENTITY, |m| m.base_orientation);
        base.then(self.user_transform())
    }

    pub fn effective_texture_size(&self) -> Option<(u32, u32)> {
        let meta = self.current_meta.as_ref()?;
        Some(
            self.combined_transform()
                .effective_dimensions(meta.texture_width, meta.texture_height),
        )
    }

    /// 1-based `(current_frame, total_frames)` for the active animation, if any.
    pub fn anim_frame_info(&self) -> Option<(usize, usize)> {
        self.active_anim
            .as_ref()
            .map(|a| (self.anim_frame_idx + 1, a.frames.len()))
    }

    /// The title of the window, with a `*` while there is something to save.
    pub fn format_current_title(&self) -> String {
        let title = self.plain_title();
        if self.unsaved_turns() > 0 { format!("*{title}") } else { title }
    }

    fn plain_title(&self) -> String {
        if let Some(compare) = &self.compare {
            return format!("Comparing {} images", compare.count());
        }
        if self.overview.is_some() {
            let title = self.library_title().unwrap_or_else(|| {
                let folder = self.folder_index.folder.as_deref().unwrap_or(Path::new(""));
                let name = folder.file_name().map_or(folder.as_os_str(), |n| n);
                format!("{}  —  Folder Overview", name.to_string_lossy())
            });
            return match &self.folder_index.duplicates {
                Some(view) if view.similar => format!("{title}  —  Similar Images"),
                Some(_) => format!("{title}  —  Identical Files"),
                None => title,
            };
        }
        let mut title = format_titlebar(
            &self.config,
            self.current_path.as_deref(),
            self.current_path.as_deref().and_then(|p| self.folder_index.partner(p)),
            self.folder_index.display_position(),
            self.current_meta.as_ref(),
            &self.current_rating_meta(),
            self.combined_transform(),
            self.camera.zoom,
        );
        if self.demosaicing_current {
            title.push_str("  —  Demosaicing RAW…");
        }
        title
    }

    pub fn toolbar_layout(&self, client_w_dip: f32) -> ToolbarLayout {
        let mut layout = self.base_toolbar_layout(client_w_dip);
        for button in layout.buttons.iter_mut().filter(|b| b.icon == ToolbarIcon::Browse) {
            button.active = self.browse.open || self.is_browse_active();
        }
        layout
    }

    fn base_toolbar_layout(&self, client_w_dip: f32) -> ToolbarLayout {
        let filter_active =
            self.filter_menu.open || self.folder_index.filter.has_options();
        if self.overview.is_some() {
            return compute_overview_toolbar_layout(
                client_w_dip,
                self.library.is_some(),
                filter_active,
                self.sort_menu.open,
                &self.config.absent_toolbar_items(),
            );
        }
        let zoom_100 = !self.camera.fit_mode && (self.camera.zoom - 1.0).abs() < 0.005;
        let can_prev = self.folder_index.can_step(-1, self.config.gallery_overflow);
        let can_next = self.folder_index.can_step(1, self.config.gallery_overflow);
        compute_toolbar_layout(
            client_w_dip,
            can_prev,
            can_next,
            self.camera.fit_mode,
            zoom_100,
            self.config.checkerboard_transparency,
            self.current_is_raw(),
            self.current_raw_demosaiced(),
            self.config.gallery_visible,
            filter_active,
            self.sort_menu.open,
            &self.config.absent_toolbar_items(),
        )
    }

    pub fn sort_menu_layout(&self, client_w_dip: f32, client_h_dip: f32) -> SortMenuLayout {
        compute_sort_menu_layout(
            &self.toolbar_layout(client_w_dip),
            client_w_dip,
            client_h_dip,
            self.is_toolbar_shown(),
        )
    }

    /// Closes the dropdowns and takes the focus from the search bar.
    pub fn close_menus(&mut self) {
        self.filter_menu.open = false;
        self.filter_menu.hovered_hit = None;
        self.sort_menu.close();
        self.search_bar.focused = false;
        self.search_bar.select_all = false;
        self.properties.blur_tag_input();
    }

    pub fn filter_menu_layout(&self, client_w_dip: f32, client_h_dip: f32) -> FilterMenuLayout {
        compute_filter_menu_layout(
            &self.toolbar_layout(client_w_dip),
            client_w_dip,
            client_h_dip,
            self.is_toolbar_shown(),
        )
    }

    pub fn search_bar_key(&mut self, key: &TextKey) -> SearchKeyOutcome {
        let leave = |bar: &mut SearchBarState| {
            bar.focused = false;
            bar.select_all = false;
        };
        match key {
            TextKey::Escape => {
                self.close_search();
                SearchKeyOutcome::RebuildFilter
            }
            TextKey::Enter => {
                leave(&mut self.search_bar);
                match self.folder_index.items.first() {
                    Some(first)
                        if self.overview.is_none() && self.folder_index.current_index.is_none() =>
                    {
                        SearchKeyOutcome::Open(first.clone())
                    }
                    _ => SearchKeyOutcome::Redraw,
                }
            }
            TextKey::Up | TextKey::Down if self.overview.is_some() => {
                leave(&mut self.search_bar);
                SearchKeyOutcome::ToResults
            }
            TextKey::Up => SearchKeyOutcome::Step(Action::PrevImage),
            TextKey::Down => SearchKeyOutcome::Step(Action::NextImage),
            _ => {
                if !self.search_bar.edit(key) {
                    return SearchKeyOutcome::Redraw;
                }
                self.folder_index.search_query = self.search_bar.query.clone();
                SearchKeyOutcome::RebuildFilter
            }
        }
    }

    /// Shows all images again. `false` if they were already; the list has to be rebuilt.
    pub fn clear_filters(&mut self) -> bool {
        let had_any = self.is_list_narrowed() || self.search_bar.open;
        self.clear_library_choices();
        self.folder_index.filter.clear();
        self.folder_index.duplicates = None;
        self.duplicate_search = None;
        self.close_search();
        had_any
    }

    /// Whether some images are left out, apart from those of other folders.
    pub fn is_list_narrowed(&self) -> bool {
        self.folder_index.has_active_filter_or_search() || self.is_browse_active()
    }

    /// Changes the order. The folder has to be scanned again afterwards, or the library asked.
    pub fn set_sort_order(&mut self, change: impl FnOnce(&mut AppConfig)) {
        change(&mut self.config);
        self.folder_index.follow_config(&self.config);
        self.save_config();
    }

    pub(crate) fn bump_rating_gen(&mut self) {
        self.rating_gen = self.rating_gen.wrapping_add(1);
    }

    /// Brings the visible list up to date after a setting has changed, or before a grid opens:
    /// ratings changed in the meantime don't move an image while it is viewed.
    pub fn resort_shown(&mut self) {
        self.sync_rejected_hide_to_index();
        let active = self.current_path.clone();
        self.folder_index.rebuild_filtered_items(&self.rating_cache, active.as_deref());
    }

    /// Call before a grid is laid out.
    pub fn grid_opening(&mut self) {
        self.rejected_hide.reset_for_view_change();
        self.folder_index.show_videos = true;
        self.resort_shown();
        self.properties.invalidate();
        self.sync_properties();
    }

    /// Whether Esc closes the open grid. Otherwise it leaves fullscreen.
    pub fn escape_closes_grid(&self) -> bool {
        match self.config.escape_key {
            EscapeKey::StepBack => !self.grid_is_home && !self.fullscreen,
            EscapeKey::ToImage => true,
            EscapeKey::Off => false,
        }
    }

    /// Whether Esc leads from the image back to the grid it was picked in.
    pub fn escape_opens_grid(&self) -> bool {
        self.config.escape_key == EscapeKey::StepBack
            && self.grid_is_home
            && self.overview.is_none()
            && (self.library.is_some()
                || self.folder_index.folder.is_some() && self.config.grid_views.has_overview())
    }

    /// Call as soon as a grid is closed.
    pub fn grid_closed(&mut self) {
        self.rejected_hide.reset_for_view_change();
        self.properties.clear_overview_cache();
        self.folder_index.show_videos = false;
        self.resort_shown();
    }

    pub fn close_search(&mut self) {
        self.search_bar.close_and_clear();
        self.folder_index.search_query.clear();
    }

    /// The open popups, described for the renderer.
    pub fn panels(&self, client_w_dip: f32, client_h_dip: f32) -> Vec<Panel> {
        let mut panels = self.context_panels(client_w_dip, client_h_dip);
        panels.extend(self.marquee_panel(client_w_dip, client_h_dip));
        if let Some(compare) = self.compare_panel(client_w_dip, client_h_dip) {
            panels.push(compare);
        } else {
            panels.extend(self.sidebar_panel(client_w_dip, client_h_dip));
            panels.extend(self.browse_docked_panel(client_w_dip, client_h_dip));
            panels.extend(self.properties_panel(client_w_dip, client_h_dip));
        }
        if self.filter_menu.open {
            panels.push(filter_menu_panel(
                &self.filter_menu_layout(client_w_dip, client_h_dip),
                &self.folder_index.filter,
                &self.filter_menu,
                &self.config,
                (self.folder_index.items.len(), self.folder_index.total()),
            ));
        }
        if self.sort_menu.open {
            panels.push(sort_menu_panel(
                &self.sort_menu_layout(client_w_dip, client_h_dip),
                &self.sort_menu,
                &self.config,
            ));
        }
        if self.browse.open && self.overview.is_none() {
            panels.push(self.browse_panel(client_w_dip, client_h_dip));
        }
        if self.tag_picker.open {
            panels.push(self.tag_picker_panel(client_w_dip));
        }
        panels.extend(self.album_popup_panel(client_w_dip));
        panels.extend(self.rename_panel(client_w_dip));
        panels.extend(self.export_panel(client_w_dip));
        panels.extend(self.import_panel(client_w_dip));
        panels.extend(self.preset_panel(client_w_dip, client_h_dip));
        if self.settings.open {
            panels.extend(self.settings_view(client_w_dip, client_h_dip).panels);
        }
        panels.extend(self.toast_panel(client_w_dip, client_h_dip));
        panels.extend(self.empty_show_rejected_panel(client_w_dip, client_h_dip));
        panels.extend(self.drag_panel(client_w_dip, client_h_dip));
        panels.extend(self.panel_drag_overlays(client_w_dip, client_h_dip));
        panels
    }

    pub fn search_bar_layout(&self, client_w_dip: f32, client_h_dip: f32) -> SearchBarLayout {
        let (left, right) = self.grid_center_bounds(client_w_dip, client_h_dip);
        compute_search_bar_layout_in(left, right, client_h_dip, self.bottom_bar_h_dip())
    }

    /// Whether the mouse belongs to a popup or the search bar instead of what is below.
    pub fn is_over_popup(&self, client_w_dip: f32, client_h_dip: f32, x: f32, y: f32) -> bool {
        self.filter_menu.open
            || self.sort_menu.open
            || self.is_popup_open()
            || self.is_over_toast(client_w_dip, client_h_dip, x, y)
            || (self.search_bar.open
                && self
                    .search_bar_layout(client_w_dip, client_h_dip)
                    .bar_rect
                    .contains(x, y))
    }

    /// Updates what the mouse points at in the open popups; `true` to redraw.
    pub fn hover_popups(&mut self, client_w_dip: f32, client_h_dip: f32, x: f32, y: f32) -> bool {
        let mut changed = self.toast_hover(client_w_dip, client_h_dip, x, y);
        changed |= self.empty_show_rejected_hover(client_w_dip, client_h_dip, x, y);
        changed |= self.properties_hover(client_w_dip, client_h_dip, x, y);
        changed |= self.browse_docked_hover(client_w_dip, client_h_dip, x, y);
        if self.sort_menu.open {
            let hit = hit_test_sort_menu(&self.sort_menu_layout(client_w_dip, client_h_dip), x, y);
            changed |= std::mem::replace(&mut self.sort_menu.hovered_hit, hit) != hit;
        }
        if self.filter_menu.open {
            let hit =
                hit_test_filter_menu(&self.filter_menu_layout(client_w_dip, client_h_dip), x, y);
            changed |= std::mem::replace(&mut self.filter_menu.hovered_hit, hit) != hit;
        }
        if self.browse.open && self.overview.is_none() {
            changed |= self.browse_hover(client_w_dip, client_h_dip, x, y);
        }
        if self.tag_picker.open {
            changed |= self.tag_picker_hover(client_w_dip, x, y);
        }
        if self.album_popup.is_some() {
            changed |= self.album_popup_hover(client_w_dip, x, y);
        }
        if self.import.is_some() {
            changed |= self.import_hover(client_w_dip, client_h_dip, x, y);
        }
        if self.export.is_some() {
            changed |= self.export_hover(client_w_dip, x, y);
        }
        if self.search_bar.open {
            let bar = self.search_bar_layout(client_w_dip, client_h_dip);
            let over = bar.close_rect.contains(x, y);
            changed |= std::mem::replace(&mut self.search_bar.close_hovered, over) != over;
        }
        changed
    }

    /// Whether a click with these keys held down excludes something; see `exclude_at`.
    pub fn is_exclude_click(&self, alt: bool, ctrl: bool, shift: bool) -> bool {
        match self.config.exclude_click {
            ExcludeClick::Alt => alt,
            ExcludeClick::Ctrl => ctrl,
            ExcludeClick::Shift => shift,
            ExcludeClick::Middle => false,
        }
    }

    /// Excludes what is at this place, or takes that back. `true` if the visible images change;
    /// `false` if there is nothing, and the click means what it does otherwise.
    pub fn exclude_at(&mut self, client_w_dip: f32, client_h_dip: f32, x: f32, y: f32) -> bool {
        if self.settings.open || self.sort_menu.open || self.compare.is_some() {
            return false;
        }
        if self.is_popup_open() {
            return self.exclude_in_browse(client_w_dip, client_h_dip, x, y);
        }
        if self.filter_menu.open {
            let layout = self.filter_menu_layout(client_w_dip, client_h_dip);
            let hit = hit_test_filter_menu(&layout, x, y);
            let Some(FilterMenuHit::Toggle(option) | FilterMenuHit::Exclude(option)) = hit else {
                return false;
            };
            self.folder_index.filter.choose(option, true);
            return true;
        }
        self.overview.is_some()
            && (self.exclude_in_sidebar(client_w_dip, client_h_dip, x, y)
                || self.exclude_in_browse(client_w_dip, client_h_dip, x, y))
    }

    /// Handles a click while the filter dropdown is open; `true` if the visible images change.
    pub fn filter_menu_click(
        &mut self,
        client_w_dip: f32,
        client_h_dip: f32,
        x: f32,
        y: f32,
    ) -> bool {
        let layout = self.filter_menu_layout(client_w_dip, client_h_dip);
        match hit_test_filter_menu(&layout, x, y) {
            Some(FilterMenuHit::Toggle(option)) => self.folder_index.filter.toggle(option),
            Some(FilterMenuHit::Exclude(option)) => self.folder_index.filter.choose(option, true),
            Some(FilterMenuHit::ClearAll) => self.folder_index.filter.clear_options(),
            None => {
                if !layout.card_rect.contains(x, y) {
                    self.close_menus();
                }
                return false;
            }
        }
        true
    }

    pub fn overview_grid(&self, client_w_dip: f32, client_h_dip: f32) -> OverviewGrid {
        let toolbar_h = if self.is_toolbar_shown() {
            TOOLBAR_HEIGHT_DIP
        } else {
            0.0
        };
        let (left, right) = self.grid_center_bounds(client_w_dip, client_h_dip);
        OverviewGrid::new(
            left,
            right,
            client_h_dip,
            toolbar_h + CONTEXT_BAR_H,
            self.config.overview_card_size,
            self.folder_index.items.len(),
            self.search_bar.open,
        )
        .with_sections(&self.folder_index.sections)
    }

    /// Call after the list of shown images changed.
    pub fn sync_overview_items(&mut self, client_w_dip: f32, client_h_dip: f32) {
        let ratings_left =
            if self.folder_index.wants_ratings() { self.unread_ratings() } else { 0 };
        let grid = self.overview_grid(client_w_dip, client_h_dip);
        let index = &self.folder_index;
        if let Some(ov) = self.overview.as_mut() {
            ov.ratings_left = ratings_left;
            ov.ui.sync_items(&index.items, &index.filter, &index.search_query, ratings_left > 0);
            ov.ui.go_to_awaited(&index.items, index.current_index, &grid);
        }
        self.sync_properties();
    }

    pub fn overview_bar(&self, client_w_dip: f32, client_h_dip: f32, selected: usize) -> OverviewBar {
        OverviewBar::new(
            client_w_dip,
            client_h_dip,
            selected,
            self.folder_index.items.len(),
            self.config.overview_card_size,
        )
    }

    pub fn is_marquee_selecting(&self) -> bool {
        self.overview.as_ref().is_some_and(|ov| ov.ui.marquee.is_some())
    }

    /// Updates an active rubber-band selection drag. Returns `(redraw, needs_auto_scroll)`.
    pub fn update_marquee(
        &mut self,
        client_w_dip: f32,
        client_h_dip: f32,
        x_dip: f32,
        y_dip: f32,
    ) -> (bool, bool) {
        let grid = self.overview_grid(client_w_dip, client_h_dip);
        let items = &self.folder_index.items;
        let Some(ov) = self.overview.as_mut() else {
            return (false, false);
        };
        let res = ov.ui.update_marquee(items, &grid, x_dip, y_dip);
        if res.0 {
            self.sync_properties();
        }
        res
    }

    /// Advances marquee auto-scroll while pointer is held near the top or bottom edge.
    pub fn marquee_tick(&mut self, client_w_dip: f32, client_h_dip: f32) -> bool {
        let grid = self.overview_grid(client_w_dip, client_h_dip);
        let items = &self.folder_index.items;
        let Some(ov) = self.overview.as_mut() else {
            return false;
        };
        let changed = ov.ui.tick_marquee(items, &grid);
        if changed {
            self.sync_properties();
        }
        changed
    }

    pub fn finish_marquee(&mut self) -> bool {
        let finished = self.overview.as_mut().is_some_and(|ov| ov.ui.finish_marquee());
        if finished {
            self.sync_properties();
        }
        finished
    }

    pub fn cancel_marquee(&mut self) -> bool {
        let cancelled = self.overview.as_mut().is_some_and(|ov| ov.ui.cancel_marquee());
        if cancelled {
            self.sync_properties();
        }
        cancelled
    }

    fn marquee_panel(&self, client_w_dip: f32, client_h_dip: f32) -> Option<Panel> {
        let ov = self.overview.as_ref()?;
        let marquee = ov.ui.marquee.as_ref()?;
        let grid = self.overview_grid(client_w_dip, client_h_dip);
        let rect = marquee.screen_rect(&grid, ov.ui.scroll_y_dip)?;
        let mut p = Panel { card: grid.area, shapes: Vec::with_capacity(1) };
        p.boxed(rect, 2.0, Some(Ink::Accent), Some((Ink::AccentBorder, 1.25)));
        Some(p)
    }

    /// What the mouse points at in the grid.
    pub fn overview_hit(&self, client_w_dip: f32, client_h_dip: f32, x: f32, y: f32) -> Option<OverviewHit> {
        let ov = self.overview.as_ref()?;
        let grid = self.overview_grid(client_w_dip, client_h_dip);
        let bar = self.overview_bar(client_w_dip, client_h_dip, ov.ui.selected_count());
        let hit = ov.ui.hit_test(&grid, &bar, x, y)?;
        if let OverviewHit::Card { index, .. } = hit
            && let Some(path) = self.folder_index.items.get(index)
            && let Some((badge, _)) = self.folder_index.stack_badge(&grid.card(index, ov.ui.scroll_y_dip), path)
            && badge.contains(x, y)
        {
            return Some(OverviewHit::Stack(index));
        }
        Some(hit)
    }

    fn stacked_behind_selection(&self) -> usize {
        let Some(ov) = self.overview.as_ref().filter(|ov| ov.ui.selected_count() > 0) else { return 0 };
        self.folder_index.stacks.hidden_behind(|p| ov.ui.is_selected(p))
    }

    pub fn overview_frame(&self, client_w_dip: f32, client_h_dip: f32) -> Option<OverviewFrame<'_>> {
        let ov = self.overview.as_ref()?;
        Some(OverviewFrame {
            state: &ov.ui,
            grid: self.overview_grid(client_w_dip, client_h_dip),
            bar: self.overview_bar(client_w_dip, client_h_dip, ov.ui.selected_count()),
            status: status_text(
                (ov.ui.selected_count(), self.stacked_behind_selection()),
                self.folder_index.items.len(),
                (self.folder_index.total(), self.folder_index.total_videos()),
                ov.ratings_left,
            ),
            empty_text: self.overview_empty_text(),
            show_names: self.config.grid_filenames(self.library.is_some()),
            dim_all_rejected: self.should_dim_all_rejected_in_grid(),
        })
    }

    pub fn save_config(&mut self) {
        // Tests must not touch the settings of the installed app.
        if cfg!(test) {
            return;
        }
        if let Some(path) = AppConfig::default_config_path() {
            // Another window may have changed settings since, so only what was changed here is
            // applied.
            let saved = AppConfig::update(&path, |latest| match latest {
                Some(latest) => self.config.merged_into(&latest, &self.saved_config),
                None => self.config.clone(),
            });
            if saved.is_ok() {
                self.saved_config = self.config.clone();
            }
        }
    }

    /// Saves updated window bounds without clobbering settings edited in another instance.
    pub fn save_config_with_geometry(
        &mut self,
        x: Option<i32>,
        y: Option<i32>,
        w: u32,
        h: u32,
        maximized: bool,
    ) {
        if x.is_some() && y.is_some() {
            self.config.window_x = x;
            self.config.window_y = y;
        }
        self.config.window_width = w;
        self.config.window_height = h;
        self.config.window_maximized = maximized;
        if let Some(path) = AppConfig::default_config_path() {
            let _ = AppConfig::update(&path, |latest| {
                let mut latest = latest.unwrap_or_else(|| self.config.clone());
                if x.is_some() && y.is_some() {
                    latest.window_x = x;
                    latest.window_y = y;
                }
                latest.window_width = w;
                latest.window_height = h;
                latest.window_maximized = maximized;
                latest.last_folder = self.folder_to_remember(&latest);
                latest
            });
        }
    }

    /// The folder to come back to. Not worth recording for anyone who never asked for that.
    fn folder_to_remember(&self, saved: &AppConfig) -> Option<PathBuf> {
        if saved.start_view != StartView::Overview {
            return None;
        }
        match &self.current_path {
            Some(image) => image.parent().map(Path::to_path_buf),
            None => self.folder_index.folder.clone().or_else(|| saved.last_folder.clone()),
        }
    }

    pub fn remember_histogram(&mut self, key: CacheKey, hist: HistogramData) {
        self.recent_histograms.retain(|(k, _)| k != &key);
        self.recent_histograms.push_front((key, hist));
        self.recent_histograms.truncate(MAX_CACHED_HISTOGRAMS);
    }

    pub fn lookup_histogram(&self, key: Option<&CacheKey>) -> Option<HistogramData> {
        let key = key?;
        self.recent_histograms
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, h)| h.clone())
    }

    pub fn refit_if_needed(&mut self, viewport_px: ViewportRect) {
        if self.camera.fit_mode
            && let Some((ew, eh)) = self.effective_texture_size()
        {
            self.camera.fit_to_viewport(ew, eh, viewport_px);
        }
    }

    pub fn apply_camera_after_switch(
        &mut self,
        prev_effective_w: Option<u32>,
        viewport_px: ViewportRect,
    ) {
        let Some((ew, eh)) = self.effective_texture_size() else {
            return;
        };
        if let Some(old_w) = prev_effective_w
            && !self.camera.fit_mode
            && old_w > 0
            && ew > 0
        {
            let ratio = f64::from(old_w) / f64::from(ew);
            self.camera.zoom =
                (self.camera.zoom * ratio).clamp(CanvasCamera::MIN_ZOOM, CanvasCamera::MAX_ZOOM);
            self.camera.center_x /= ratio;
            self.camera.center_y /= ratio;
        } else {
            self.camera.fit_to_viewport(ew, eh, viewport_px);
        }
    }

    /// Call when another image is opened. Returns whether they pass by too quickly to load them
    /// completely.
    pub fn note_step(&mut self) -> bool {
        self.step_gap = std::mem::replace(&mut self.last_open_time, Instant::now()).elapsed();
        self.key_auto_repeat || self.step_gap < Duration::from_millis(RAPID_SCRUB_WINDOW_MS)
    }

    /// The mouse rests on an image in the strip: a click will most likely follow, and then it should
    /// be there at once. Returns what to load for that.
    pub fn hovered_to_load(&mut self) -> Option<CacheKey> {
        let path = self.folder_index.items.get(self.gallery_state.hovered_index?)?;
        let key = CacheKey::new(path.clone(), self.decode_mode_for(path));
        if key.mode != DecodeMode::FastPreview
            || is_video(path)
            || self.current_path.as_ref() == Some(path)
            || self.ram_cache.contains_full(&key)
        {
            return None;
        }
        self.hover_load = Some(key.clone());
        Some(key)
    }

    /// The mouse has left that image again.
    pub fn forget_hovered(&mut self) {
        let Some(key) = self.hover_load.take() else { return };
        let near = self.folder_index.prefetch_neighbors_directional(
            PREFETCH_AHEAD,
            self.last_nav_dir,
            self.config.gallery_overflow,
        );
        if !near.contains(&key.path) {
            self.ram_cache.take(&key);
        }
    }

    /// Whether a small preview is enough for the neighbour at place `rank` in the order of
    /// `prefetch_neighbors_directional`: the next one, the one before, and those further ahead.
    pub fn preloads_preview(&self, path: &Path, mode: DecodeMode, rank: usize, rapid_scrub: bool) -> bool {
        let is_far = match rank {
            0 => false,
            // Large, and mostly still in the memory of the graphics card.
            1 => is_cr3_extension(path),
            2 => self.step_gap >= QUICK_STEP,
            _ => true,
        };
        mode == DecodeMode::FastPreview && (rapid_scrub || is_far) && has_fast_scrub_preview(path)
    }

    /// Clears per-folder caches on folder switch so memory never grows unboundedly and returning
    /// to an earlier folder never applies stale ratings over external edits.
    pub fn clear_per_folder_state(&mut self, meta_worker: &MetadataWorker) {
        self.rating_cache
            .retain(|p, _| meta_worker.has_pending_write_for(p));
        self.unreadable_ratings.clear();
        self.undo_stacks.clear();
        // Those that can be saved are still waiting for that.
        self.user_transforms.retain(|path, turn| !turn.is_identity() && can_store_turn(path));
        self.raw_demosaic_toggled.clear();
        self.recent_histograms.clear();
        self.ram_cache.clear_folder_history();
        self.properties.clear_overview_cache();
        self.bump_rating_gen();
        self.clear_filters();
        self.rejected_hide.reset_for_view_change();
        self.close_menus();
        self.close_popups();
        self.panels.drag = None;
        self.panels.focus = UiFocus::Grid;
        self.last_rename = None;
        if let Some(last) = &mut self.last_move {
            last.edit_id = None;
        }
        self.gallery_state.scroll_x_dip = 0.0;
        self.gallery_state.hovered_index = None;
        self.last_synced_gallery_index = None;
    }

    /// Images whose stars and flag have not been read yet (excluding files that failed to read).
    pub fn unread_ratings(&self) -> usize {
        self.folder_index
            .all_items
            .iter()
            .filter(|p| {
                !self.rating_cache.contains_key(*p) && !self.unreadable_ratings.contains(*p)
            })
            .count()
    }

    pub fn prefetch_missing_folder_metadata(&self, meta_worker: &MetadataWorker) {
        // Avoid re-scanning & locking the queue every 200 ms while a batch is already queued,
        // while topping up automatically for huge (>4096-image) folders as earlier reads finish.
        if meta_worker.pending_read_count() >= 2048 {
            return;
        }
        let missing: Vec<PathBuf> = self
            .folder_index
            .all_items
            .iter()
            .filter(|p| {
                !self.rating_cache.contains_key(*p) && !self.unreadable_ratings.contains(*p)
            })
            .take(4096)
            .cloned()
            .collect();
        if !missing.is_empty() {
            meta_worker.request_read_batch(missing);
        }
    }

    pub fn request_metadata_if_needed(&self, meta_worker: &MetadataWorker, path: &Path) {
        if !self.rating_cache.contains_key(path) {
            meta_worker.request_read(path.to_path_buf());
        }
    }

    /// Records `prev` -> `next` for `path` and gives a hidden RAW/JPEG partner the same metadata.
    /// Returns the files that change.
    pub(crate) fn commit_edit(
        &mut self,
        meta_worker: &MetadataWorker,
        path: &Path,
        prev: &ImageRatingMeta,
        next: &ImageRatingMeta,
    ) -> Vec<PathBuf> {
        self.last_edit_id += 1;
        let mut changed = vec![path.to_path_buf()];
        if let Some((partner, partner_prev)) = self.partner_to_edit(path, prev)
            && partner_prev != *next
        {
            self.commit_file_edit(meta_worker, &partner, &partner_prev, next);
            changed.push(partner);
        }
        self.commit_file_edit(meta_worker, path, prev, next);
        changed
    }

    /// Shown at once, undoable, written in the background.
    fn commit_file_edit(
        &mut self,
        meta_worker: &MetadataWorker,
        path: &Path,
        prev: &ImageRatingMeta,
        next: &ImageRatingMeta,
    ) {
        let stack = self.undo_stacks.entry(path.to_path_buf()).or_default();
        if stack.len() >= MAX_UNDO_PER_IMAGE {
            stack.remove(0);
        }
        stack.push(UndoStep { id: self.last_edit_id, edit: MetaEdit::between(next, prev) });
        self.save_edit(meta_worker, path, MetaEdit::between(prev, next), next.clone());
    }

    fn save_edit(
        &mut self,
        meta_worker: &MetadataWorker,
        path: &Path,
        edit: MetaEdit,
        next: ImageRatingMeta,
    ) {
        self.rating_cache.insert(path.to_path_buf(), next);
        self.bump_rating_gen();
        if let Some(fname) = path.file_name().map(|n| n.to_string_lossy().into_owned()) {
            record_self_write(&self.recent_self_write, &fname);
        }
        meta_worker.enqueue_write(
            path.to_path_buf(),
            edit,
            self.config.enable_xmp_sidecars,
            self.config.preserve_mtime_on_rate,
        );
    }

    /// Takes back the last edit of `path`. Returns its metadata before and after that.
    pub(crate) fn undo_edit(
        &mut self,
        meta_worker: &MetadataWorker,
        path: &Path,
    ) -> Option<(ImageRatingMeta, ImageRatingMeta)> {
        let now = self.rating_cache.get(path)?.clone();
        let edit = self.undo_stacks.get_mut(path)?.pop()?.edit;
        let back = edit.apply(&now);
        self.save_edit(meta_worker, path, edit, back.clone());
        Some((now, back))
    }

    /// Whether the files must be left alone at the moment. Exports and imports only read them.
    pub(crate) fn edits_blocked(&self, file_op_busy: bool) -> bool {
        let only_reads = self.running_export.is_some() || self.running_import.is_some();
        (file_op_busy && !only_reads) || self.pending_file_op.is_some()
    }

    /// Before the window closes. What is finished already stays.
    pub fn cancel_background_jobs(&self) {
        if let Some(export) = &self.running_export {
            export.cancel();
        }
        self.cancel_import();
    }

    pub fn apply_single_rating_edit(
        &mut self,
        meta_worker: &MetadataWorker,
        edit: RatingEdit,
        file_op_busy: bool,
    ) -> SingleRatingOutcome {
        let Some(path) = self.edited_path() else {
            return SingleRatingOutcome::NoChange;
        };
        if self.edits_blocked(file_op_busy) {
            return SingleRatingOutcome::NoChange;
        }
        if !supports_embedded_metadata(&path) && !self.config.enable_xmp_sidecars {
            return SingleRatingOutcome::Toast(
                "Cannot embed metadata in this format — enable XMP sidecars in Settings",
            );
        }
        let Some(prev) = cached_or_read_rating(&mut self.rating_cache, &path) else {
            return SingleRatingOutcome::Warning(UNREADABLE_RATING);
        };
        self.unreadable_ratings.remove(&path);
        let edit = edit.resolve(std::slice::from_ref(&prev));
        let next = edit.apply(&prev);
        if next == prev {
            return SingleRatingOutcome::NoChange;
        }
        let changed = self.commit_edit(meta_worker, &path, &prev, &next);
        self.note_rejected_rating_edit(&changed, Instant::now());
        if let Some(ov) = self.overview.as_mut() {
            ov.remember_edit(changed);
        }
        self.remember_tags(&edit);
        self.refresh_tag_lists();
        SingleRatingOutcome::Applied {
            toast: EditToast::new("", &prev, &next),
            rebuild_filter: self.folder_index.needs_metadata()
                || self.is_hiding_rejected()
                || self.rejected_bar_label().is_some(),
            auto_advance: self.config.auto_advance_on_rate
                && self.compare.is_none()
                && matches!(edit, RatingEdit::Stars(_) | RatingEdit::Flag(_)),
        }
    }

    pub fn undo_single_rating(
        &mut self,
        meta_worker: &MetadataWorker,
        file_op_busy: bool,
    ) -> UndoSingleOutcome {
        let Some(path) = self.edited_path() else {
            return UndoSingleOutcome::NoChange;
        };
        if self.edits_blocked(file_op_busy) {
            return UndoSingleOutcome::NoChange;
        }
        let mut undone = None;
        let mut undone_files = Vec::new();
        for file in self.edited_together(&path) {
            let result = self.undo_edit(meta_worker, &file);
            if result.is_some() {
                undone_files.push(file.clone());
            }
            undone = undone.or(result);
            if let Some(ov) = self.overview.as_mut() {
                ov.forget_edit(&file);
            }
        }
        let Some((before, after)) = undone else {
            return UndoSingleOutcome::NoChange;
        };
        self.note_rejected_rating_edit(&undone_files, Instant::now());
        self.refresh_tag_lists();
        UndoSingleOutcome::Undone {
            toast: EditToast::new("Undone: ", &before, &after),
            rebuild_filter: self.folder_index.needs_metadata()
                || self.is_hiding_rejected()
                || self.rejected_bar_label().is_some(),
        }
    }

    /// Returns the overview selection once metadata filtering (if active) has finished reading.
    pub fn overview_targets_ready(&self) -> Result<Vec<PathBuf>, &'static str> {
        if self.folder_index.needs_metadata() && self.unread_ratings() > 0 {
            return Err("Still reading ratings, try again in a moment");
        }
        let Some(ov) = self.overview.as_ref() else {
            return Err("No images selected");
        };
        let paths = ov.ui.selected_paths(&self.folder_index.items);
        if paths.is_empty() {
            return Err("No images selected");
        }
        if self.is_library_choice_unsafe(&paths) {
            return Err("Still checking these files for changes, try again in a moment");
        }
        Ok(paths)
    }

    /// The single selected image, or else the one under the keyboard cursor.
    pub fn overview_focused_path(&self) -> Option<PathBuf> {
        let ov = self.overview.as_ref()?;
        if ov.ui.selected_count() == 1 {
            return ov.ui.selected_paths(&self.folder_index.items).pop();
        }
        self.folder_index.items.get(ov.ui.cursor()?).cloned()
    }

    pub fn change_overview_card_size(&mut self, delta: i8) -> bool {
        let last = OVERVIEW_CARD_WIDTHS.len() as u8 - 1;
        let step = self.config.overview_card_size.min(last);
        let next = step.saturating_add_signed(delta).min(last);
        if next != step {
            self.config.overview_card_size = next;
            self.save_config();
            true
        } else {
            false
        }
    }

    pub fn rate_overview_selection(
        &mut self,
        meta_worker: &MetadataWorker,
        edit: RatingEdit,
        file_op_busy: bool,
    ) -> OverviewRatingOutcome {
        if self.edits_blocked(file_op_busy) {
            return OverviewRatingOutcome::NoChange;
        }
        let mut paths = match self.overview_targets_ready() {
            Ok(p) => p,
            Err(msg) => return OverviewRatingOutcome::Toast(msg.to_string()),
        };
        let selected = paths.len();
        if !self.config.enable_xmp_sidecars {
            paths.retain(|p| supports_embedded_metadata(p));
        }
        if paths.is_empty() {
            return OverviewRatingOutcome::Toast(
                "Cannot embed metadata in this format — enable XMP sidecars in Settings".to_string(),
            );
        }
        let unread = paths
            .iter()
            .flat_map(|p| [Some(p.as_path()), self.folder_index.partner(p)])
            .flatten()
            .filter(|p| !self.rating_cache.contains_key(*p))
            .count();
        if unread > MAX_BLOCKING_RATING_READS {
            self.prefetch_missing_folder_metadata(meta_worker);
            return OverviewRatingOutcome::Toast(
                "Still reading ratings, try again in a moment".to_string(),
            );
        }
        let before: Option<Vec<ImageRatingMeta>> = paths
            .iter()
            .map(|p| cached_or_read_rating(&mut self.rating_cache, p))
            .collect();
        let Some(before) = before else {
            return OverviewRatingOutcome::Warning(UNREADABLE_RATING);
        };
        for p in &paths {
            self.unreadable_ratings.remove(p);
        }
        let edit = edit.resolve(&before);
        let mut changed = Vec::new();
        for (path, prev) in paths.iter().zip(&before) {
            let next = edit.apply(prev);
            if next == *prev {
                continue;
            }
            changed.extend(self.commit_edit(meta_worker, path, prev, &next));
        }
        self.remember_tags(&edit);
        self.refresh_tag_lists();
        if !changed.is_empty() {
            self.note_rejected_rating_edit(&changed, Instant::now());
            if let Some(ov) = self.overview.as_mut() {
                ov.remember_edit(changed);
            }
        }
        let mut message = edit.describe(paths.len());
        if paths.len() < selected {
            message.push_str(&format!(
                ", {} skipped (enable XMP sidecars in Settings)",
                selected - paths.len()
            ));
        }
        OverviewRatingOutcome::Applied {
            message,
            rebuild_filter: self.folder_index.wants_ratings()
                || self.is_hiding_rejected()
                || self.rejected_bar_label().is_some(),
        }
    }

    pub fn undo_overview_rating(
        &mut self,
        meta_worker: &MetadataWorker,
        file_op_busy: bool,
    ) -> OverviewUndoOutcome {
        if self.edits_blocked(file_op_busy) {
            return OverviewUndoOutcome::NoChange;
        }
        let Some(paths) = self.overview.as_mut().and_then(|ov| ov.undo.pop()) else {
            return OverviewUndoOutcome::NoChange;
        };
        let mut count = 0;
        let mut undone_files = Vec::new();
        for path in &paths {
            let is_hidden = self.folder_index.pairs.values().any(|hidden| hidden == path);
            if self.undo_edit(meta_worker, path).is_some() {
                undone_files.push(path.clone());
                if !is_hidden {
                    count += 1;
                }
            }
        }
        if !undone_files.is_empty() {
            self.note_rejected_rating_edit(&undone_files, Instant::now());
        }
        self.refresh_tag_lists();
        OverviewUndoOutcome::Undone {
            message: format!("Undone for {count} image{}", if count == 1 { "" } else { "s" }),
            rebuild_filter: self.folder_index.wants_ratings()
                || self.is_hiding_rejected()
                || self.rejected_bar_label().is_some(),
        }
    }

    /// Unified handler for all `MetadataEvent` variants (`Read`, `ReadFailed`, `Written`).
    pub fn handle_metadata_event(
        &mut self,
        meta_worker: &MetadataWorker,
        event: MetadataEvent,
    ) -> MetaEventEffects {
        let mut fx = MetaEventEffects::default();
        match event {
            MetadataEvent::Read { path, meta } => {
                self.unreadable_ratings.remove(&path);
                let inserted = !self.rating_cache.contains_key(&path);
                let shown = meta != ImageRatingMeta::default();
                self.rating_cache.entry(path.clone()).or_insert(meta);
                if inserted {
                    self.bump_rating_gen();
                }
                if (self.tag_picker.open || self.browse.open)
                    && meta_worker.pending_read_count() % 64 == 0
                {
                    self.refresh_tag_lists();
                    fx.redraw = true;
                }
                if inserted
                    && self.is_panel_visible(crate::core::config::PanelId::Properties)
                    && (meta_worker.pending_read_count() == 0
                        || meta_worker.pending_read_count() % 32 == 0)
                {
                    self.sync_properties();
                    fx.redraw = true;
                }
                if let Some(ov) = self.overview.as_mut()
                    && inserted
                {
                    if !std::mem::replace(&mut ov.rebuild_due, true) {
                        fx.schedule_overview_rebuild = true;
                    }
                } else if self.list_follows_metadata() && inserted {
                    fx.schedule_strip_rebuild = true;
                }
                if inserted
                    && shown
                    && (self.is_gallery_shown() || self.info_hud_visible || self.compare.is_some())
                {
                    fx.redraw = true;
                }
                if self.current_path.as_ref() == Some(&path) {
                    fx.update_title = true;
                    if self.info_hud_visible {
                        fx.redraw = true;
                    }
                }
            }
            MetadataEvent::ReadFailed { path } => {
                if self.unreadable_ratings.insert(path) {
                    self.bump_rating_gen();
                    if self.is_panel_visible(crate::core::config::PanelId::Properties)
                        && (meta_worker.pending_read_count() == 0
                            || meta_worker.pending_read_count() % 32 == 0)
                    {
                        self.sync_properties();
                        fx.redraw = true;
                    }
                    if let Some(ov) = self.overview.as_mut() {
                        if !std::mem::replace(&mut ov.rebuild_due, true) {
                            fx.schedule_overview_rebuild = true;
                        }
                    } else if self.list_follows_metadata() {
                        fx.schedule_strip_rebuild = true;
                    }
                }
            }
            MetadataEvent::Written { path, outcome } => {
                let saved = matches!(
                    outcome,
                    Ok(WriteOutcome::WrittenEmbedded | WriteOutcome::WrittenSidecar(_))
                );
                if saved {
                    self.library_file_written(&path);
                } else {
                    self.failed_writes.insert(path.clone());
                }
                // A later edit may have been saved without this one, so look at the file again.
                if !meta_worker.has_pending_write_for(&path) && self.failed_writes.remove(&path) {
                    self.rating_cache.remove(&path);
                    self.undo_stacks.remove(&path);
                    meta_worker.request_read(path.clone());
                    if self.folder_index.needs_metadata() {
                        fx.rebuild_filter_now = true;
                    }
                    fx.redraw = true;
                    fx.update_title = self.current_path.as_ref() == Some(&path);
                }
                let stops_file_op =
                    outcome.is_err() && self.pending_file_op.as_ref().is_some_and(|op| op.paths.contains(&path));
                // A change of many files reports its problems at the end.
                let is_reported = self.tag_written(&path, &outcome, &mut fx);
                match &outcome {
                    _ if is_reported && !stops_file_op => {}
                    Ok(WriteOutcome::SkippedSidecarsDisabled) => {
                        fx.toast = Some(
                            "Cannot embed metadata in this format — enable XMP sidecars in Settings"
                                .to_string(),
                        );
                    }
                    Err(err) => {
                        if stops_file_op {
                            self.pending_file_op = None;
                            fx.warning = Some(format!(
                                "File operation cancelled — rating not saved: {err}"
                            ));
                        } else {
                            fx.warning = Some(format!("Rating not saved: {err}"));
                        }
                    }
                    Ok(WriteOutcome::WrittenEmbedded | WriteOutcome::WrittenSidecar(_)) => {}
                }
            }
            MetadataEvent::Turned { path, turn, result } => {
                self.turn_written(path, turn, result, &mut fx);
            }
        }
        if self.pending_file_op.is_some()
            && !meta_worker.has_pending_writes()
            && let Some(op) = self.pending_file_op.take()
        {
            fx.start_pending_file_op = Some(*op);
        }
        fx
    }

    /// Processes externally modified files reported by `FolderWatcher`. External `.xmp` sidecar
    /// changes refresh cached ratings without evicting decoded pixels or triggering a folder scan.
    pub fn process_changed_files(
        &mut self,
        meta_worker: &MetadataWorker,
        changed: &[PathBuf],
    ) -> ChangedFilesEffects {
        let mut fx = ChangedFilesEffects::default();
        if changed.is_empty() {
            fx.need_folder_rescan = true;
            return fx;
        }
        let mut current_changed = false;
        let mut meta_to_reread: Vec<PathBuf> = Vec::new();
        let want_bg_meta = self.overview.is_some() || self.folder_index.wants_ratings();

        for path in changed {
            let is_xmp = path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("xmp"));
            if is_xmp {
                let Some(xmp_stem) = path.file_stem().map(|s| s.to_string_lossy().to_lowercase())
                else {
                    continue;
                };
                for item in &self.folder_index.all_items {
                    let matches_name = item
                        .file_name()
                        .is_some_and(|n| n.to_string_lossy().to_lowercase() == xmp_stem);
                    let matches_stem = item
                        .file_stem()
                        .is_some_and(|s| s.to_string_lossy().to_lowercase() == xmp_stem);
                    let is_beside = || item.parent().map(path_key) == path.parent().map(path_key);
                    if (matches_name || matches_stem) && is_beside() && !meta_worker.has_pending_write_for(item) {
                        self.rating_cache.remove(item);
                        self.unreadable_ratings.remove(item);
                        self.undo_stacks.remove(item);
                        if want_bg_meta || self.current_path.as_ref() == Some(item) {
                            meta_to_reread.push(item.clone());
                        }
                    }
                }
                continue;
            }

            if is_video(path) && self.config.videos != ShowVideos::Everywhere {
                continue;
            }
            fx.need_folder_rescan = true;
            self.ram_cache.remove_path(path);
            fx.evict_paths.push(path.clone());
            self.recent_histograms.retain(|(k, _)| &k.path != path);
            if !meta_worker.has_pending_write_for(path) {
                self.rating_cache.remove(path);
                self.unreadable_ratings.remove(path);
                self.undo_stacks.remove(path);
                if want_bg_meta {
                    meta_to_reread.push(path.clone());
                }
            }
            if self.current_path.as_ref() == Some(path) {
                current_changed = true;
            }
        }

        if !meta_to_reread.is_empty() {
            meta_worker.request_read_batch(meta_to_reread);
            fx.redraw = true;
        }
        if current_changed
            && let Some(current) = self.current_path.clone()
            && current.is_file()
        {
            self.cached_histogram = None;
            fx.reload_current = Some(current);
        }
        self.reload_compared_files(&fx.evict_paths);
        fx
    }

    /// Removes moved/deleted paths from all in-memory caches and returns the next path to show
    /// if the currently viewed image was among them.
    pub fn apply_file_op_removals(&mut self, removed: &HashSet<PathBuf>) -> (bool, Option<PathBuf>) {
        self.last_rename = None;
        self.rejected_hide.remove_paths(removed);
        for path in removed {
            self.ram_cache.remove_path(path);
            self.rating_cache.remove(path);
            self.unreadable_ratings.remove(path);
            self.undo_stacks.remove(path);
            self.user_transforms.remove(path);
            self.raw_demosaic_toggled.remove(path);
        }
        if let Some(ov) = self.overview.as_mut() {
            for entry in &mut ov.undo {
                entry.retain(|p| !removed.contains(p));
            }
            ov.undo.retain(|entry| !entry.is_empty());
        }
        self.recent_histograms
            .retain(|(k, _)| !removed.contains(&k.path));
        let next = self.folder_index.remove_paths(removed);
        let current_removed = self
            .current_path
            .as_ref()
            .is_some_and(|p| removed.contains(p));
        (current_removed, next)
    }

    /// Binds `new_chord` to `target_action`, swapping with or clearing any conflicting action so
    /// two actions can never share the same chord. Returns the toast confirmation message.
    pub fn apply_keybind_capture(&mut self, target_action: Action, new_chord: KeyChord) -> String {
        let old_chord = self.config.bound_chord(target_action).cloned();
        let conflicting = self
            .config
            .keybinds
            .iter()
            .find(|(a, c)| **a != target_action && !c.is_none() && **c == new_chord)
            .map(|(&a, _)| a);
        let msg = match (conflicting, old_chord) {
            (Some(other_action), Some(prev_chord)) => {
                self.config.keybinds.insert(other_action, prev_chord);
                self.config.keybinds.insert(target_action, new_chord.clone());
                format!(
                    "Bound {} (swapped with {})",
                    new_chord.display(),
                    other_action.label()
                )
            }
            (Some(other_action), None) => {
                self.config.keybinds.insert(other_action, KeyChord::none());
                self.config.keybinds.insert(target_action, new_chord.clone());
                format!(
                    "Bound {} (cleared {})",
                    new_chord.display(),
                    other_action.label()
                )
            }
            (None, _) => {
                self.config.keybinds.insert(target_action, new_chord.clone());
                format!("{} bound to {}", target_action.label(), new_chord.display())
            }
        };
        self.settings.capturing_action = None;
        self.save_config();
        msg
    }

    /// Clears the shortcut of `target_action` (for example by pressing `Del` while capturing).
    pub fn clear_captured_keybind(&mut self, target_action: Action) -> String {
        self.config.keybinds.insert(target_action, KeyChord::none());
        self.settings.capturing_action = None;
        self.save_config();
        format!("Cleared shortcut for {}", target_action.label())
    }

    /// Where the dialog that asks for the destination of `op` starts.
    pub fn destination_to_offer(&self, op: &FileOp) -> Option<PathBuf> {
        let last = match op.kind {
            FileOpKind::Export(_) => &self.last_export_dir,
            _ => &self.last_transfer_dir,
        };
        last.clone().or_else(|| self.folder_index.folder.clone())
    }

    /// `op` with the destination the user has chosen for it.
    pub fn with_destination(&mut self, op: FileOp, dest: PathBuf) -> Result<FileOp, &'static str> {
        let (kind, paths) = match op.kind {
            FileOpKind::Export(job) => {
                self.last_export_dir = Some(dest.clone());
                return Ok(FileOp { kind: FileOpKind::Export(job.with_folder(dest)), ..op });
            }
            FileOpKind::Move(_) => {
                (FileOpKind::Move(dest.clone()), Self::outside_folder(op.paths, &dest))
            }
            _ => (FileOpKind::Copy(dest.clone()), op.paths),
        };
        if paths.is_empty() {
            return Err("The images already are in that folder");
        }
        self.last_transfer_dir = Some(dest);
        Ok(self.file_op(kind, paths))
    }

    /// Call when `op` begins to run.
    pub fn file_op_started(&mut self, op: &FileOp) {
        self.renaming = matches!(op.kind, FileOpKind::Rename(_) | FileOpKind::Folder(FolderTask::Move { .. }));
        if let FileOpKind::Export(job) = &op.kind {
            self.running_export = Some(Arc::clone(job));
        }
        if let FileOpKind::Import(job) = &op.kind {
            self.running_import = Some(Arc::clone(job));
        }
    }

    /// Images that moving to `dest` would really move. The library may show some that are there.
    fn outside_folder(mut paths: Vec<PathBuf>, dest: &Path) -> Vec<PathBuf> {
        let real_dest = dest.canonicalize().ok();
        let mut is_dest: HashMap<PathBuf, bool> = HashMap::new();
        paths.retain(|p| {
            let Some(dir) = p.parent() else { return true };
            !*is_dest.entry(dir.to_path_buf()).or_insert_with(|| {
                dir == dest || (real_dest.is_some() && dir.canonicalize().ok() == real_dest)
            })
        });
        paths
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fullscreen_keeps_the_toolbar_in_the_grids_and_shows_it_for_an_image_when_asked() {
        let mut core = crate::core::bursts::tests::grid();
        core.toggle_fullscreen();
        assert!(core.is_toolbar_shown());
        core.overview = None;
        assert!(!core.is_toolbar_shown());
        core.toggle_toolbar();
        assert!(core.is_toolbar_shown() && core.config.toolbar_visible);
        core.toggle_toolbar();
        assert!(!core.is_toolbar_shown() && core.config.toolbar_visible);
        core.toggle_toolbar();
        core.toggle_fullscreen();
        core.toggle_fullscreen();
        assert!(!core.is_toolbar_shown(), "hidden again the next time");
    }

    #[test]
    fn keybind_capture_clears_conflicting_binding_when_target_was_unbound() {
        let mut core = AppCore::new(AppConfig::default(), RecentSelfWrite::default(), None, false);
        core.config.keybinds.remove(&Action::ZoomFit);
        let msg = core.apply_keybind_capture(Action::ZoomFit, KeyChord::new("Z"));
        assert!(msg.contains("cleared"));
        assert_eq!(core.config.bound_chord(Action::ZoomFit), Some(&KeyChord::new("Z")));
        assert_eq!(core.config.bound_chord(Action::Zoom100), None);
        assert_eq!(core.config.keybinds.get(&Action::Zoom100), Some(&KeyChord::none()));
    }

    #[test]
    fn keybind_capture_swaps_when_target_had_existing_chord() {
        let mut core = AppCore::new(AppConfig::default(), RecentSelfWrite::default(), None, false);
        let msg = core.apply_keybind_capture(Action::ZoomFit, KeyChord::new("Z"));
        assert!(msg.contains("swapped"));
        assert_eq!(core.config.keybinds.get(&Action::ZoomFit), Some(&KeyChord::new("Z")));
        assert_eq!(core.config.keybinds.get(&Action::Zoom100), Some(&KeyChord::new("F")));
    }

    #[test]
    fn last_folder_is_only_recorded_for_those_who_start_there() {
        let mut core = AppCore::new(AppConfig::default(), RecentSelfWrite::default(), None, false);
        let mut saved = AppConfig { last_folder: Some("old".into()), ..Default::default() };
        core.current_path = Some(Path::new("photos").join("a.jpg"));
        for view in [StartView::Image, StartView::Library] {
            saved.start_view = view;
            assert_eq!(core.folder_to_remember(&saved), None);
        }
        saved.start_view = StartView::Overview;
        assert_eq!(core.folder_to_remember(&saved), Some("photos".into()));
        core.current_path = None;
        assert_eq!(core.folder_to_remember(&saved), Some("old".into()), "nothing was opened");
        core.folder_index.folder = Some("empty".into());
        assert_eq!(core.folder_to_remember(&saved), Some("empty".into()));
    }

    #[test]
    fn anim_frame_info_is_one_based() {
        let mut core = AppCore::new(AppConfig::default(), RecentSelfWrite::default(), None, false);
        core.active_anim = Some(DecodedAnimation {
            path: PathBuf::from("a.gif"),
            width: 1,
            height: 1,
            frames: vec![
                crate::core::decode::AnimFrame {
                    bgra: vec![0; 4],
                    delay_ms: 50,
                    has_alpha: false,
                };
                4
            ],
        });
        assert_eq!(core.anim_frame_info(), Some((1, 4)));
        core.anim_frame_idx = 3;
        assert_eq!(core.anim_frame_info(), Some((4, 4)));
    }
}
