//! RAW+JPEG pairs shown as one image (`stack_pairs`, off by default). Edits and file operations
//! on the shown file include its hidden partner.
//!
//! A file is only ever hidden if it has no rating, flag, label or tags of its own, or the same as
//! the shown one. So whatever a filter or the overview shows is true for both, and a RAW that was
//! rated differently can't be deleted unseen along with its JPEG.

use crate::core::albums::{AlbumsBackup, BackupMerge};
use crate::core::app::AppCore;
use crate::core::config::{replace_file, AppConfig};
use crate::core::decode::is_raw_extension;
use crate::core::folder::FolderIndex;
use crate::core::metadata::{
    cached_or_read_rating, supports_embedded_metadata, ImageRatingMeta, UndoStep,
};
use crate::core::overview::{FileOp, FileOpKind, MAX_BLOCKING_RATING_READS};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Formats cameras write next to a RAW file.
fn is_camera_image(path: &Path) -> bool {
    path.extension().is_some_and(|e| {
        ["jpg", "jpeg", "jpe", "heic", "heif", "hif"].iter().any(|x| e.eq_ignore_ascii_case(x))
    })
}

/// Whether `hidden` may be represented by an image with the metadata `shown`.
pub fn may_hide(shown: &ImageRatingMeta, hidden: &ImageRatingMeta) -> bool {
    hidden == shown || *hidden == ImageRatingMeta::default()
}

/// Every RAW file with exactly one camera image of the same name next to it: places of
/// `(image, raw)` in the list.
pub fn find_pairs(items: &[PathBuf]) -> Vec<(usize, usize)> {
    #[derive(Default)]
    struct Group {
        images: Vec<usize>,
        raws: Vec<usize>,
    }
    let mut groups: HashMap<(&Path, String), Group> = HashMap::new();
    for (i, path) in items.iter().enumerate() {
        let is_raw = is_raw_extension(path);
        if !is_raw && !is_camera_image(path) {
            continue;
        }
        let (Some(folder), Some(stem)) = (path.parent(), path.file_stem()) else { continue };
        let stem = stem.to_string_lossy();
        let stem = if cfg!(windows) { stem.to_lowercase() } else { stem.into_owned() };
        let group = groups.entry((folder, stem)).or_default();
        if is_raw { group.raws.push(i) } else { group.images.push(i) }
    }
    groups
        .into_values()
        .filter_map(|g| match (&g.images[..], &g.raws[..]) {
            (&[image], &[raw]) => Some((image, raw)),
            _ => None,
        })
        .collect()
}

/// Which files to show for which hidden ones, as places in `items`; `pairs` are those found by
/// `find_pairs`. The image that is open is never the hidden one. If the list depends on metadata,
/// only pairs whose metadata is known are combined.
pub fn combine_pairs(
    items: &[PathBuf],
    pairs: &[(usize, usize)],
    ratings: &HashMap<PathBuf, ImageRatingMeta>,
    needs_metadata: bool,
    active: Option<&Path>,
) -> Vec<(usize, usize)> {
    let choose = |&(image, raw): &(usize, usize)| {
        let rating = |i: usize| ratings.get(&items[i]);
        let hideable = |shown, hidden| match (rating(shown), rating(hidden)) {
            (Some(shown), Some(hidden)) => may_hide(shown, hidden),
            _ => !needs_metadata,
        };
        // The image, unless only the RAW has been rated.
        let order = if active == Some(items[raw].as_path()) {
            [Some((raw, image)), None]
        } else if active == Some(items[image].as_path()) {
            [Some((image, raw)), None]
        } else {
            [Some((image, raw)), Some((raw, image))]
        };
        order.into_iter().flatten().find(|&(shown, hidden)| hideable(shown, hidden))
    };
    pairs.iter().filter_map(choose).collect()
}

/// File name for display; `IMG_1.JPG + CR3` for a pair.
pub fn display_name(path: &Path, partner: Option<&Path>) -> String {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    match partner.and_then(Path::extension) {
        Some(ext) => format!("{name} + {}", ext.to_string_lossy()),
        None => name.into_owned(),
    }
}

impl FolderIndex {
    pub fn new(config: &AppConfig) -> Self {
        let mut index = Self::default();
        index.follow_config(config);
        index
    }

    pub fn partner(&self, path: &Path) -> Option<&Path> {
        self.pairs.get(path).map(PathBuf::as_path)
    }

    /// Images in the folder, before filtering. Pairs and closed stacks count once.
    pub fn total(&self) -> usize {
        self.all_items
            .len()
            .saturating_sub(self.pairs.len())
            .saturating_sub(self.stacks.hidden_count())
            .saturating_sub(self.hidden_videos)
            .saturating_sub(self.hidden_rejected)
    }

    /// How many of `total` are videos.
    pub fn total_videos(&self) -> usize {
        self.all_items.videos() - self.hidden_videos
    }
}

fn format_import_toast(summary: BackupMerge) -> String {
    let mut parts = Vec::new();
    let albums = summary.albums_added + summary.albums_updated;
    if albums > 0 {
        parts.push(if albums == 1 { "1 album".to_string() } else { format!("{albums} albums") });
    }
    if summary.searches_added > 0 {
        parts.push(if summary.searches_added == 1 {
            "1 saved search".to_string()
        } else {
            format!("{} saved searches", summary.searches_added)
        });
    }
    match parts.as_slice() {
        [] => "Imported settings".to_string(),
        [one] => format!("Imported settings and {one}"),
        [a, b] => format!("Imported settings, {a} and {b}"),
        _ => "Imported settings".to_string(),
    }
}

impl AppCore {
    /// Uses other settings, e.g. imported ones. The visible list has to be rebuilt afterwards.
    /// Settings from a file that doesn't mention any library folders leave the present ones alone.
    /// Returns whether the open folder has to be scanned again.
    #[must_use]
    pub fn replace_config(&mut self, mut config: AppConfig) -> bool {
        if config.library_folders.is_empty() {
            config.set_library(self.config.library());
        }
        let relist = config.sort_order() != self.config.sort_order()
            || config.videos != self.config.videos;
        self.config = config;
        self.folder_index.follow_config(&self.config);
        self.sync_library_folders();
        relist && !self.resort_library()
    }

    /// Exports settings together with albums and saved searches into a single JSON backup file.
    pub fn export_backup_to_path(&mut self, path: &std::path::Path) -> Result<String, String> {
        let mut value = serde_json::to_value(&self.config)
            .map_err(|e| format!("Failed to serialize settings: {e}"))?;
        let albums_note = match self.albums.export_backup() {
            Ok(backup) => {
                if let Some(obj) = value.as_object_mut() {
                    obj.insert(
                        "albums_backup".to_string(),
                        serde_json::to_value(&backup)
                            .map_err(|e| format!("Failed to serialize albums: {e}"))?,
                    );
                }
                None
            }
            Err(err) => Some(err),
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let json = serde_json::to_string_pretty(&value)
            .map_err(|e| format!("Failed to format backup JSON: {e}"))?;
        replace_file(path, json.as_bytes()).map_err(|e| e.to_string())?;
        Ok(match albums_note {
            None => "Exported settings and albums".to_string(),
            Some(err) => format!("Exported settings, but albums were skipped ({err})"),
        })
    }

    /// Imports settings from a JSON backup file and merges any included albums and saved searches
    /// into the existing ones instead of replacing them.
    /// Returns `(rescan_folder, toast_message)`.
    pub fn import_backup_from_path(&mut self, path: &std::path::Path) -> Result<(bool, String), String> {
        let raw = std::fs::read_to_string(path).map_err(|e| format!("Failed to read config: {e}"))?;
        let cfg = AppConfig::parse_resilient(&raw)?;
        let trimmed = raw.trim_start_matches('\u{feff}');
        let albums_backup = serde_json::from_str::<serde_json::Value>(trimmed)
            .ok()
            .and_then(|v| v.get("albums_backup").cloned())
            .map(serde_json::from_value::<AlbumsBackup>);
        let rescan = self.replace_config(cfg);
        let toast = match albums_backup {
            None => "Imported settings".to_string(),
            Some(Err(e)) => format!("Imported settings, but albums couldn't be read ({e})"),
            Some(Ok(backup)) => match self.albums.merge_backup(backup) {
                Ok(summary) => {
                    if summary.any() {
                        self.albums_changed();
                    }
                    format_import_toast(summary)
                }
                Err(e) => format!("Imported settings, but albums weren't imported ({e})"),
            },
        };
        Ok((rescan, toast))
    }

    /// Whether the visible list has to be rebuilt when more ratings have been read.
    pub fn list_follows_metadata(&self) -> bool {
        self.folder_index.wants_ratings()
            || (self.config.stack_pairs && self.overview.is_some())
            || (self.config.hide_rejected_in(self.active_view())
                && !self.rejected_hide.show_temp
                && !self.folder_index.filter.rejected)
    }

    /// Turns pairs on or off and returns what to tell the user. The visible list has to be
    /// rebuilt afterwards.
    pub fn toggle_pairs(&mut self) -> &'static str {
        self.config.stack_pairs = !self.config.stack_pairs;
        self.folder_index.stack_pairs = self.config.stack_pairs;
        self.save_config();
        match (self.config.stack_pairs, self.config.enable_xmp_sidecars) {
            (false, _) => "RAW and JPEG files are shown separately",
            (true, true) => "RAW+JPEG pairs are shown as one image",
            (true, false) => {
                "RAW+JPEG pairs are shown as one image. Ratings only go into the JPEG until XMP sidecars are enabled in Settings"
            }
        }
    }

    /// The metadata of the hidden partner of `path`, if an edit of `path` (which had the metadata
    /// `shown` before) is to be applied to it as well.
    pub(crate) fn partner_to_edit(
        &mut self,
        path: &Path,
        shown: &ImageRatingMeta,
    ) -> Option<(PathBuf, ImageRatingMeta)> {
        let partner = self.folder_index.partner(path)?.to_path_buf();
        if !supports_embedded_metadata(&partner) && !self.config.enable_xmp_sidecars {
            return None;
        }
        let meta = cached_or_read_rating(&mut self.rating_cache, &partner)?;
        may_hide(shown, &meta).then_some((partner, meta))
    }

    /// Adds the hidden partners to `paths` for a file operation. A partner that turns out to be
    /// rated differently is left alone.
    pub fn with_partners(&mut self, paths: Vec<PathBuf>) -> Result<Vec<PathBuf>, &'static str> {
        let pairs: Vec<(PathBuf, PathBuf)> = paths
            .iter()
            .filter_map(|p| Some((p.clone(), self.folder_index.partner(p)?.to_path_buf())))
            .collect();
        let unread = pairs
            .iter()
            .flat_map(|(shown, hidden)| [shown, hidden])
            .filter(|p| !self.rating_cache.contains_key(*p))
            .count();
        if unread > MAX_BLOCKING_RATING_READS {
            return Err("Still reading ratings, try again in a moment");
        }
        let mut out = paths;
        for (shown, hidden) in pairs {
            let read = |core: &mut Self, p: &Path| cached_or_read_rating(&mut core.rating_cache, p);
            let (Some(a), Some(b)) = (read(self, &shown), read(self, &hidden)) else {
                return Err("Nothing done: the rating of a RAW+JPEG pair could not be read");
            };
            if may_hide(&a, &b) {
                out.push(hidden);
            }
        }
        Ok(out)
    }

    /// Everything a file operation on the current image or the overview selection affects.
    pub fn file_op_targets(&mut self) -> Result<Vec<PathBuf>, &'static str> {
        let paths = match (&self.overview, &self.current_path) {
            (Some(_), _) => self.chosen_with_stacked()?,
            (None, Some(path)) => vec![path.clone()],
            (None, None) => return Err("No image open"),
        };
        self.with_partners(paths)
    }

    pub fn file_op(&self, kind: FileOpKind, paths: Vec<PathBuf>) -> FileOp {
        let all: HashSet<&Path> = paths.iter().map(PathBuf::as_path).collect();
        let pairs = paths
            .iter()
            .filter(|p| self.folder_index.partner(p).is_some_and(|hidden| all.contains(hidden)))
            .count();
        FileOp { kind, paths, pairs }
    }

    /// `path` and the partner that was changed by the newest edit of `path`, if any.
    pub(crate) fn edited_together(&self, path: &Path) -> Vec<PathBuf> {
        let Some(&UndoStep { id, .. }) = self.undo_stacks.get(path).and_then(|s| s.last()) else {
            return Vec::new();
        };
        let mut out = vec![path.to_path_buf()];
        out.extend(
            self.undo_stacks
                .iter()
                .filter(|(p, steps)| *p != path && steps.last().is_some_and(|s| s.id == id))
                .map(|(p, _)| p.clone()),
        );
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::folder::FilterOption;
    use crate::core::metadata::{read_image_metadata, MetadataWorker, RecentSelfWrite};
    use crate::core::overview::RatingEdit;
    use std::fs;
    use std::time::{Duration, Instant};

    fn stars(rating: u8) -> ImageRatingMeta {
        ImageRatingMeta { rating, ..Default::default() }
    }

    fn core_with(dir: &Path, files: &[&str]) -> AppCore {
        let config = AppConfig { stack_pairs: true, enable_xmp_sidecars: true, ..Default::default() };
        let mut core = AppCore::new(config, RecentSelfWrite::default(), None, false);
        core.folder_index.all_items = files.iter().map(|f| dir.join(f)).collect();
        core.folder_index.rebuild_filtered_items(&core.rating_cache, None);
        core
    }

    fn shown(core: &AppCore) -> Vec<String> {
        core.folder_index
            .items
            .iter()
            .map(|p| display_name(p, core.folder_index.partner(p)))
            .collect()
    }

    fn rebuild(core: &mut AppCore, active: Option<&Path>) {
        core.folder_index.rebuild_filtered_items(&core.rating_cache, active);
    }

    #[test]
    fn only_clear_pairs_with_compatible_ratings_become_one_image() {
        let dir = Path::new("x");
        let files = ["a.CR3", "a.JPG", "b.jpg", "c.nef", "d.dng", "d.jpg", "d.jpeg", "e.cr3", "e.png"];
        let mut core = core_with(dir, &files);
        assert_eq!(shown(&core)[..2], ["a.JPG + CR3", "b.jpg"]);
        assert_eq!((core.folder_index.items.len(), core.folder_index.total()), (8, 8));
        // What is known about the list is found out again when it changes.
        core.folder_index.all_items.push(dir.join("b.cr3"));
        rebuild(&mut core, None);
        assert_eq!(shown(&core)[1], "b.jpg + cr3");

        let (jpg, raw) = (dir.join("a.JPG"), dir.join("a.CR3"));
        for (jpg_stars, raw_stars, expect) in [
            (3, 0, &["a.JPG + CR3"][..]),
            (3, 3, &["a.JPG + CR3"]),
            (0, 3, &["a.CR3 + JPG"]),
            (1, 5, &["a.CR3", "a.JPG"]),
        ] {
            core.rating_cache.insert(jpg.clone(), stars(jpg_stars));
            core.rating_cache.insert(raw.clone(), stars(raw_stars));
            rebuild(&mut core, None);
            assert_eq!(shown(&core)[..expect.len()], *expect);
        }
    }

    #[test]
    fn filters_never_judge_a_pair_by_its_hidden_file() {
        let dir = Path::new("x");
        let mut core = core_with(dir, &["a.cr3", "a.jpg", "b.cr3", "b.jpg"]);
        core.rating_cache.insert(dir.join("a.jpg"), stars(5));
        core.rating_cache.insert(dir.join("a.cr3"), stars(0));
        core.rating_cache.insert(dir.join("b.jpg"), stars(0));
        core.folder_index.filter.toggle(FilterOption::Unrated);
        rebuild(&mut core, None);
        assert_eq!(shown(&core), ["b.jpg"], "the RAW of b is not known yet, a has five stars");
        core.rating_cache.insert(dir.join("b.cr3"), stars(0));
        rebuild(&mut core, None);
        assert_eq!(shown(&core), ["b.jpg + cr3"]);

        core.folder_index.filter.clear();
        core.folder_index.search_query = "cr3".into();
        rebuild(&mut core, None);
        assert_eq!(shown(&core).len(), 2, "found by the name of either file");
    }

    #[test]
    fn opening_the_hidden_file_shows_that_one() {
        let dir = Path::new("x");
        let raw = dir.join("a.cr3");
        let mut core = core_with(dir, &["a.cr3", "a.jpg", "b.jpg"]);
        core.folder_index.set_active_path(&raw);
        assert_eq!(core.folder_index.current_index, Some(0));
        assert_eq!(shown(&core), ["a.cr3 + jpg", "b.jpg"]);
        rebuild(&mut core, Some(&raw));
        assert_eq!(shown(&core), ["a.cr3 + jpg", "b.jpg"]);
        rebuild(&mut core, None);
        assert_eq!(shown(&core), ["a.jpg + cr3", "b.jpg"]);
    }

    #[test]
    fn edits_and_file_operations_include_both_files() {
        let dir = std::env::temp_dir().join(format!("imgview_pairs_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let (jpg, raw) = (dir.join("a.jpg"), dir.join("a.cr3"));
        image::RgbImage::new(8, 8).save(&jpg).unwrap();
        fs::write(&raw, b"raw data").unwrap();
        let mut core = core_with(&dir, &["a.cr3", "a.jpg"]);
        core.current_path = Some(jpg.clone());
        let worker = MetadataWorker::new(RecentSelfWrite::default(), |_| {});
        let wait = || {
            let start = Instant::now();
            while worker.has_pending_writes() && start.elapsed() < Duration::from_secs(10) {
                std::thread::sleep(Duration::from_millis(5));
            }
        };

        let owl = RatingEdit::AddTags(vec!["Owl".into()]);
        for edit in [RatingEdit::Stars(4), owl] {
            core.apply_single_rating_edit(&worker, edit, false);
        }
        wait();
        let both = [read_image_metadata(&jpg).unwrap(), read_image_metadata(&raw).unwrap()];
        assert_eq!((both[0].rating, both[0].tags.as_slice().len()), (4, 1));
        assert_eq!(both[0], both[1]);
        assert_eq!(fs::read(&raw).unwrap(), b"raw data");

        core.undo_single_rating(&worker, false);
        wait();
        assert_eq!(read_image_metadata(&jpg).unwrap(), stars(4));
        assert_eq!(read_image_metadata(&raw).unwrap(), stars(4));

        let paths = core.file_op_targets().unwrap();
        assert_eq!(paths, [jpg.clone(), raw.clone()]);
        let op = core.file_op(FileOpKind::Recycle, paths);
        assert_eq!((op.image_count(), op.describe_files().as_str()), (1, "1 image (2 files)"));

        // Rated differently in the meantime: the RAW stays, whatever the list still shows.
        core.rating_cache.insert(raw.clone(), stars(5));
        assert_eq!(core.file_op_targets().unwrap(), [jpg.clone()]);
        let edit = RatingEdit::Stars(1);
        core.apply_single_rating_edit(&worker, edit, false);
        assert_eq!(core.rating_cache[&raw], stars(5));
        core.undo_single_rating(&worker, false);
        assert_eq!((&core.rating_cache[&jpg], &core.rating_cache[&raw]), (&stars(4), &stars(5)));
        wait();
        let _ = fs::remove_dir_all(&dir);
    }
}
