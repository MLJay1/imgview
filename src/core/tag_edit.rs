//! Renames, merges and deletes tags in all photos that have them. The tags are chosen in the Browse
//! panel; the user sees how many files change before anything is written.

use crate::core::albums::SearchTags;
use crate::core::app::{AppCore, MetaEventEffects};
use crate::core::catalog::{Selection, TaggedPhotos};
use crate::core::library::next_id;
use crate::core::library_folders::FolderMoves;
use crate::core::metadata::{supports_embedded_metadata, MetaEdit, MetadataWorker, WriteOutcome};
use crate::core::popup::PopupOutcome;
use crate::core::tags::{parse_tag_input, TagSet};
use crate::core::ui::truncate_middle;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const REPORT_INTERVAL: Duration = Duration::from_millis(500);
const BUSY: &str = "Tags are still being changed, try again in a moment";

fn same_tag(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

fn files(count: usize) -> String {
    format!("{count} file{}", if count == 1 { "" } else { "s" })
}

/// What happens to some tags and everything below them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagChange {
    from: Vec<String>,
    /// `None`: they are deleted.
    to: Option<String>,
}

impl TagChange {
    pub fn new(from: Vec<String>, to: Option<String>) -> Self {
        Self { from, to }
    }

    /// `None` if `tag` isn't concerned, otherwise what becomes of it.
    fn new_name(&self, tag: &str) -> Option<Option<String>> {
        let parts: Vec<&str> = tag.split('/').collect();
        let depth = |from: &String| {
            let n = from.split('/').count();
            (n <= parts.len() && same_tag(&parts[..n].join("/"), from)).then_some(n)
        };
        let deepest = self.from.iter().filter_map(depth).max()?;
        let renamed = |to: &String| {
            let below = parts[deepest..].iter().copied();
            std::iter::once(to.as_str()).chain(below).collect::<Vec<_>>().join("/")
        };
        Some(self.to.as_ref().map(renamed))
    }

    /// What turns `tags` into what they are to be, and back; `None` if nothing changes.
    fn edits(&self, tags: &TagSet) -> Option<(MetaEdit, MetaEdit)> {
        let new = tags.iter().filter_map(|tag| self.new_name(tag).unwrap_or_else(|| Some(tag.clone())));
        let new = TagSet::new(new);
        // The spelling counts here, unlike in `MetaEdit::between`.
        let missing_in = |have: &TagSet, all: &TagSet| -> Vec<String> {
            all.iter().filter(|t| !have.as_slice().contains(t)).cloned().collect()
        };
        let (gone, added) = (missing_in(&new, tags), missing_in(tags, &new));
        let edit = |remove_tags: &[String], add_tags: &[String]| MetaEdit {
            remove_tags: remove_tags.to_vec(),
            add_tags: add_tags.to_vec(),
            ..Default::default()
        };
        (new != *tags).then(|| (edit(&gone, &added), edit(&added, &gone)))
    }

    /// The same for a list of chosen tags; `None` if none of them is concerned. The old ones stay
    /// too if some files still have them.
    fn list(&self, tags: &[String], keep_old: bool) -> Option<Vec<String>> {
        let mut out: Vec<String> = Vec::new();
        for tag in tags {
            let new = self.new_name(tag);
            let old = (keep_old || new.is_none()).then(|| tag.clone());
            for tag in [old, new.flatten()].into_iter().flatten() {
                if !out.iter().any(|t| same_tag(t, &tag)) {
                    out.push(tag);
                }
            }
        }
        tags.iter().any(|t| self.new_name(t).is_some()).then_some(out)
    }

    fn verbs(&self) -> [&'static str; 3] {
        match (&self.to, self.from.len()) {
            (None, 1) => ["Delete the tag from", "Deleting the tag", "Deleted the tag from"],
            (None, _) => ["Delete the tags from", "Deleting the tags", "Deleted the tags from"],
            (Some(_), 1) => ["Rename the tag in", "Renaming the tag", "Renamed the tag in"],
            (Some(_), _) => ["Merge the tags in", "Merging the tags", "Merged the tags in"],
        }
    }

    fn describe(&self) -> String {
        let names: Vec<String> = self.from.iter().map(|t| truncate_middle(t, 30)).collect();
        match &self.to {
            Some(to) => format!("{} \u{2192} {}", names.join(", "), truncate_middle(to, 40)),
            None => names.join(", "),
        }
    }
}

/// A change that only waits for the user's yes.
#[derive(Debug, Clone)]
pub struct TagPlan {
    change: TagChange,
    /// With the edit and what takes it back.
    files: Vec<(PathBuf, MetaEdit, MetaEdit)>,
    /// Files that keep the old tags.
    left_out: usize,
}

/// A list of tags before and after the change.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Swap {
    before: Vec<String>,
    after: Vec<String>,
}

impl Swap {
    /// Leaves the list alone if it has been changed since. `true` if it is as before now.
    fn undo(&self, list: &mut Vec<String>) -> bool {
        let is_ours = self.before != self.after && *list == self.after;
        if is_ours {
            list.clone_from(&self.before);
        }
        is_ours
    }
}

#[derive(Debug)]
struct TagUndo {
    files: Vec<(PathBuf, MetaEdit)>,
    /// `AppCore::last_edit_id` at that time.
    edit_id: u64,
    recent: Swap,
    /// Of `chosen_tag_lists`.
    chosen: [Swap; 4],
    searches: Vec<SearchTags>,
}

#[derive(Debug)]
enum Planned {
    Change(TagPlan),
    Undo,
}

#[derive(Debug)]
enum Job {
    Change { change: TagChange, left_out: usize, back: Vec<(PathBuf, MetaEdit)>, chosen: [Vec<String>; 4] },
    Undo(TagUndo),
}

#[derive(Debug)]
struct Running {
    job: Job,
    waiting: HashSet<PathBuf>,
    total: usize,
    failed: Vec<(PathBuf, String)>,
    doing: &'static str,
    reported: Instant,
}

#[derive(Debug, Default)]
pub struct TagEdits {
    /// Asked the library for the photos of this change.
    looking: Option<(u64, TagChange)>,
    planned: Option<Planned>,
    running: Option<Running>,
    undo: Option<TagUndo>,
}

impl TagEdits {
    /// Whether the file still has to be written.
    pub fn is_waiting(&self, path: &Path) -> bool {
        self.running.as_ref().is_some_and(|r| r.waiting.contains(path))
    }

    pub(crate) fn files_moved(&mut self, new_place: impl Fn(&Path) -> Option<PathBuf>) {
        for (path, _) in self.undo.iter_mut().flat_map(|undo| &mut undo.files) {
            if let Some(place) = new_place(path) {
                *path = place;
            }
        }
    }

    pub(crate) fn folders_moved(&mut self, moves: &FolderMoves) {
        self.files_moved(|path| moves.new_place(path));
    }

    pub(crate) fn files_deleted(&mut self, gone: &HashSet<PathBuf>) {
        if let Some(undo) = &mut self.undo {
            undo.files.retain(|(path, _)| !gone.contains(path));
        }
    }
}

/// Splits a sentence into lines that fit into the question.
fn wrapped(text: &str) -> Vec<String> {
    const LINE: usize = 50;
    let mut lines = vec![String::new()];
    for word in text.split(' ') {
        let line = lines.last_mut().expect("there is always one");
        if line.is_empty() {
            line.push_str(word);
        } else if line.chars().count() + word.chars().count() < LINE {
            line.push(' ');
            line.push_str(word);
        } else {
            lines.push(word.to_string());
        }
    }
    lines
}

impl AppCore {
    /// The name typed for tags that are to be renamed or merged.
    pub(crate) fn tag_name_typed(&mut self, tags: &[String], name: &str) -> Result<PopupOutcome, String> {
        let mut names = parse_tag_input(name);
        let (Some(name), true) = (names.pop(), names.is_empty()) else {
            return Err("Type one name, without commas".into());
        };
        if tags.len() == 1 && tags[0] == name {
            return Err("That is its name already".into());
        }
        Ok(self.look_for_tags(TagChange::new(tags.to_vec(), Some(name))))
    }

    /// Finds out which files would change and asks the user.
    pub(crate) fn look_for_tags(&mut self, change: TagChange) -> PopupOutcome {
        if self.tag_edits.running.is_some() {
            return PopupOutcome::Toast(BUSY.into());
        }
        let wanted: Vec<String> = change.from.iter().chain(&change.to).cloned().collect();
        if let Some(library) = &self.library {
            let id = next_id();
            library.find_tagged(id, wanted);
            let note = "Looking for the photos\u{2026}".to_string();
            self.ask_about_tags(format!("{}\u{2026}", change.verbs()[1]), vec![note], None, change.from.clone());
            self.tag_edits.looking = Some((id, change));
            return PopupOutcome::Redraw;
        }
        if self.unread_ratings() > 0 {
            return PopupOutcome::Toast("Still reading the tags, try again in a moment".into());
        }
        let items = &self.folder_index.all_items;
        let unreadable = items.iter().filter(|p| self.unreadable_ratings.contains(*p)).count();
        self.plan_tag_change(change, TaggedPhotos { unreadable, ..Default::default() });
        PopupOutcome::Redraw
    }

    /// The answer of the library.
    pub(crate) fn tagged_photos_found(&mut self, found: TaggedPhotos) {
        let Some((_, change)) = self.tag_edits.looking.take_if(|(id, _)| *id == found.id) else { return };
        // Not if the user has given up on it.
        if self.is_asking_about_tags() {
            self.plan_tag_change(change, found);
        }
    }

    fn plan_tag_change(&mut self, mut change: TagChange, found: TaggedPhotos) {
        let TaggedPhotos { mut photos, offline, unreadable, .. } = found;
        // What we know ourselves is at least as recent, and may not have been saved yet.
        let wanted: Vec<String> = change.from.iter().chain(&change.to).cloned().collect();
        let folders = self.config.library();
        let shown: HashSet<&PathBuf> = self.folder_index.all_items.iter().collect();
        for (path, meta) in &self.rating_cache {
            if !wanted.iter().any(|t| meta.tags.is_under(t)) {
                photos.remove(path);
            } else if photos.contains_key(path)
                || shown.contains(path)
                || (self.library.is_some() && path.parent().is_some_and(|dir| folders.contains(dir)))
            {
                photos.insert(path.clone(), meta.clone());
            }
        }
        let others = || photos.values().flat_map(|m| m.tags.iter()).filter(|t| change.new_name(t).is_none());
        let joins = change.to.as_ref().is_some_and(|to| {
            let below = |t: &String| TagSet::new([t.clone()]).is_under(to);
            others().any(below)
        });
        let known_spelling = change.to.as_ref().and_then(|to| others().find(|t| same_tag(t, to)).cloned());
        if known_spelling.is_some() {
            change.to = known_spelling;
        }

        let sidecars = self.config.enable_xmp_sidecars;
        let mut edits = Vec::new();
        let mut need_sidecar = 0;
        for (path, meta) in photos {
            let Some((edit, back)) = change.edits(&meta.tags) else { continue };
            if sidecars || supports_embedded_metadata(&path) {
                edits.push((path, edit, back));
            } else {
                need_sidecar += 1;
            }
        }
        // Folder by folder, as the disk likes it.
        edits.sort_by(|a, b| a.0.cmp(&b.0));

        let mut notes = vec![change.describe()];
        if joins && let Some(to) = &change.to {
            notes.push(format!("{} exists already. They become one.", truncate_middle(to, 24)));
        }
        if change.to.is_none() {
            notes.push("Tags below them are deleted too. The photos stay.".into());
        }
        if need_sidecar > 0 {
            notes.push(format!(
                "{} can't be changed: these types need XMP sidecars, which are turned off in Settings.",
                files(need_sidecar)
            ));
        }
        if offline > 0 {
            notes.push(format!("{} on drives that aren't connected keep the old tag.", files(offline)));
        }
        if unreadable > 0 {
            notes.push(format!("{} can't be read and are left alone.", files(unreadable)));
        }
        let count = files(edits.len());
        let question = match edits.len() {
            0 => "There is no file to change".to_string(),
            _ => format!("{} {count}?", change.verbs()[0]),
        };
        let verb = change.verbs()[0].split(' ').next().unwrap_or_default();
        let answer = (!edits.is_empty()).then(|| format!("{verb} in {count}").replace("Delete in", "Delete from"));
        let notes = notes.iter().flat_map(|n| wrapped(n)).collect();
        let plan = TagPlan { change: change.clone(), files: edits, left_out: need_sidecar + offline };
        self.ask_about_tags(question, notes, answer.map(|a| (a, plan)), change.from);
    }

    pub(crate) fn tag_change_confirmed(&mut self, plan: TagPlan) -> PopupOutcome {
        self.tag_edits.planned = Some(Planned::Change(plan));
        PopupOutcome::ChangeTags
    }

    /// Takes the last change back if nothing has been edited since, or nothing else is left to undo.
    pub fn undo_tags(&mut self) -> Option<PopupOutcome> {
        let undo = self.tag_edits.undo.as_ref()?;
        let nothing_else = self.overview.as_ref().is_some_and(|ov| ov.undo.is_empty());
        if self.compare.is_some() || !(undo.edit_id == self.last_edit_id || nothing_else) {
            return None;
        }
        self.plan_tag_undo()
    }

    pub(crate) fn plan_tag_undo(&mut self) -> Option<PopupOutcome> {
        self.tag_edits.undo.as_ref()?;
        self.tag_edits.planned = Some(Planned::Undo);
        Some(PopupOutcome::ChangeTags)
    }

    /// For `PopupOutcome::ChangeTags`: starts writing. Returns what to tell the user.
    pub fn change_tags(&mut self, meta_worker: &MetadataWorker, file_op_busy: bool) -> String {
        let Some(planned) = self.tag_edits.planned.take() else { return BUSY.into() };
        if self.tag_edits.running.is_some() {
            return BUSY.into();
        }
        if self.edits_blocked(file_op_busy) {
            return "Files are being changed, try again in a moment".into();
        }
        let (job, edits, doing) = match planned {
            Planned::Change(TagPlan { change, files, left_out }) => {
                self.last_edit_id += 1;
                self.tag_edits.undo = None;
                let chosen = self.chosen_tag_lists();
                let (mut edits, mut back) = (Vec::new(), Vec::new());
                for (path, edit, undo) in files {
                    edits.push((path.clone(), edit));
                    back.push((path, undo));
                }
                let doing = change.verbs()[1];
                if change.to.is_some() {
                    // Until all files are written, both names are needed to see the photos.
                    self.change_chosen_tags(|_, tags| change.list(tags, true));
                }
                (Job::Change { change, left_out, back, chosen }, edits, doing)
            }
            Planned::Undo => {
                let Some(undo) = self.tag_edits.undo.take() else { return BUSY.into() };
                let edits = undo.files.clone();
                (Job::Undo(undo), edits, "Undoing the change")
            }
        };
        if edits.is_empty() {
            return "None of these files are left".into();
        }
        for (path, edit) in &edits {
            if let Some(meta) = self.rating_cache.get_mut(path) {
                *meta = edit.apply(meta);
            }
        }
        let total = edits.len();
        let waiting: HashSet<PathBuf> = edits.iter().map(|(path, _)| path.clone()).collect();
        let reported = Instant::now();
        self.tag_edits.running =
            Some(Running { job, waiting, total, failed: Vec::new(), doing, reported });
        let (sidecars, keep_date) = (self.config.enable_xmp_sidecars, self.config.preserve_mtime_on_rate);
        meta_worker.enqueue_writes_later(edits.into_iter(), sidecars, keep_date);
        self.refresh_tag_lists();
        format!("{doing} in {}\u{2026}", files(total))
    }

    /// Call for every file that was written. `false` if it has nothing to do with a change of tags.
    pub(crate) fn tag_written(
        &mut self,
        path: &Path,
        outcome: &Result<WriteOutcome, String>,
        fx: &mut MetaEventEffects,
    ) -> bool {
        let Some(running) = &mut self.tag_edits.running else { return false };
        if !running.waiting.remove(path) {
            return false;
        }
        match outcome {
            Ok(WriteOutcome::WrittenEmbedded | WriteOutcome::WrittenSidecar(_)) => {}
            Ok(WriteOutcome::SkippedSidecarsDisabled) => {
                running.failed.push((path.into(), "it needs an XMP sidecar".into()));
            }
            Err(error) => running.failed.push((path.into(), error.clone())),
        }
        if running.waiting.is_empty() {
            if let Some(running) = self.tag_edits.running.take() {
                self.finish_tag_change(running, fx);
            }
        } else if running.reported.elapsed() >= REPORT_INTERVAL {
            running.reported = Instant::now();
            let done = running.total - running.waiting.len();
            fx.toast = Some(format!("{}\u{2026} {done} of {}", running.doing, running.total));
        }
        true
    }

    fn finish_tag_change(&mut self, running: Running, fx: &mut MetaEventEffects) {
        let Running { job, total, failed, .. } = running;
        let changed = total - failed.len();
        let failed_files: HashSet<&PathBuf> = failed.iter().map(|(path, _)| path).collect();
        let mut warning = None;
        let is_undo = matches!(job, Job::Undo(_));
        let mut message = match job {
            Job::Change { change, left_out, mut back, chosen: before } => {
                back.retain(|(path, _)| !failed_files.contains(path));
                let keep_old = left_out + failed.len() > 0;
                if changed > 0 {
                    self.change_chosen_tags(|_, tags| change.list(tags, keep_old));
                    let recent = self.config.recent_tags.clone();
                    if let Some(tags) = change.list(&recent, false) {
                        self.config.recent_tags = tags;
                        self.save_config();
                    }
                    // A search without the deleted tag would show more than it was saved for.
                    let searches = if change.to.is_some() {
                        self.albums.change_search_tags(|s, i| change.list(s.what.tag_lists()[i], keep_old))
                    } else {
                        Ok(Vec::new())
                    };
                    let searches = searches.unwrap_or_else(|error| {
                        warning = Some(error);
                        Vec::new()
                    });
                    let [a, b, c, d] = self.chosen_tag_lists();
                    let [a0, b0, c0, d0] = before;
                    let chosen = [(a0, a), (b0, b), (c0, c), (d0, d)];
                    self.tag_edits.undo = Some(TagUndo {
                        files: back,
                        edit_id: self.last_edit_id,
                        recent: Swap { before: recent, after: self.config.recent_tags.clone() },
                        chosen: chosen.map(|(before, after)| Swap { before, after }),
                        searches,
                    });
                    // The button of the message is about this now.
                    self.folder_undo = None;
                }
                format!("{} {}", change.verbs()[2], files(changed))
            }
            Job::Undo(undo) => {
                if undo.recent.undo(&mut self.config.recent_tags) {
                    self.save_config();
                }
                self.change_chosen_tags(|list, tags| {
                    let mut tags = tags.to_vec();
                    undo.chosen[list].undo(&mut tags).then_some(tags)
                });
                let restored = self.albums.change_search_tags(|search, i| {
                    let mut ours = undo.searches.iter().filter(|c| c.name == search.name && c.list == i);
                    let ours = ours.find(|c| c.after == *search.what.tag_lists()[i]);
                    ours.map(|c| c.before.clone())
                });
                warning = restored.err();
                format!("Undone in {}", files(changed))
            }
        };
        if let Some((path, error)) = failed.first() {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let error = truncate_middle(error, 60);
            message.push_str(&format!(", {} not changed. {name}: {error}", failed.len()));
        }
        fx.warning = warning;
        if is_undo || changed == 0 {
            fx.toast = Some(message);
        } else {
            fx.undo_toast = Some(message);
        }
        if let Some(library) = &mut self.library {
            library.query(&self.config, &self.albums);
        }
        self.refresh_tag_lists();
        fx.rebuild_filter_now |= self.folder_index.needs_metadata();
        fx.update_title = true;
        fx.redraw = true;
    }

    /// The tags included and excluded in the library, then those in the folder.
    fn chosen_tag_lists(&self) -> [Vec<String>; 4] {
        let Selection { tags, not, .. } = self.library.as_ref().map(|l| l.selection.clone()).unwrap_or_default();
        let filter = &self.folder_index.filter;
        [tags, not.tags, filter.tags.clone(), filter.not_tags.clone()]
    }

    fn change_chosen_tags(&mut self, new: impl Fn(usize, &[String]) -> Option<Vec<String>>) {
        let change = |i: usize, tags: &mut Vec<String>| {
            let new = new(i, tags);
            new.map(|new| *tags = new).is_some()
        };
        if let Some(library) = &mut self.library {
            let Selection { tags, not, .. } = &mut library.selection;
            let changed = [change(0, tags), change(1, &mut not.tags)];
            if changed.contains(&true) {
                library.query(&self.config, &self.albums);
            }
        }
        let filter = &mut self.folder_index.filter;
        change(2, &mut filter.tags);
        change(3, &mut filter.not_tags);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::albums::SearchFor;
    use crate::core::config::AppConfig;
    use crate::core::library::LibraryMessage;
    use crate::core::metadata::{read_image_metadata, write_image_metadata, ImageRatingMeta, MetadataEvent, RecentSelfWrite};
    use crate::core::overview::RatingEdit;
    use crate::core::paint::Shape;
    use crate::core::tags::ColorLabel;
    use crate::core::ui::TextKey;
    use std::sync::mpsc::{channel, Receiver};

    const W: f32 = 1200.0;
    const H: f32 = 800.0;

    struct Window {
        core: AppCore,
        worker: MetadataWorker,
        written: Receiver<MetadataEvent>,
        library: Receiver<LibraryMessage>,
        dir: PathBuf,
    }

    impl Window {
        /// With these files and their tags, as a folder or as the library.
        fn new(name: &str, files: &[(&str, &[&str])], in_library: bool) -> Self {
            let dir = std::env::temp_dir().join(format!("imgview_tags_{name}_{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let (send, written) = channel();
            let worker = MetadataWorker::new(RecentSelfWrite::default(), move |e| drop(send.send(e)));
            let config = AppConfig { library_folders: vec![dir.clone()], ..Default::default() };
            let mut core = AppCore::new(config, RecentSelfWrite::default(), None, false);
            let mut paths = Vec::new();
            for (file, tags) in files {
                let path = dir.join(file);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                image::RgbImage::from_pixel(8, 8, image::Rgb([90; 3]))
                    .save_with_format(&path, image::ImageFormat::Jpeg)
                    .unwrap();
                let add_tags = tags.iter().map(|t| t.to_string()).collect();
                let edit = MetaEdit { rating: Some(3), add_tags, ..Default::default() };
                write_image_metadata(&path, &edit, true, true).unwrap();
                paths.push(path);
            }
            let (send, library) = channel();
            if in_library {
                core.open_library(&worker, Selection::default(), move |m| drop(send.send(m)));
            } else {
                for path in &paths {
                    core.rating_cache.insert(path.clone(), read_image_metadata(path).unwrap());
                }
                core.folder_index.set_items(dir.clone(), paths, None);
            }
            let mut w = Self { core, worker, written, library, dir };
            w.settle();
            w
        }

        fn settle(&mut self) {
            while let Ok(m) = self.library.recv_timeout(Duration::from_millis(300)) {
                self.core.handle_library_message(&self.worker, m);
            }
        }

        fn tags(&self, file: &str) -> Vec<String> {
            let meta = read_image_metadata(&self.dir.join(file)).unwrap();
            assert_eq!(meta.rating, 3, "ratings are left alone");
            meta.tags.as_slice().to_vec()
        }

        fn texts(&self) -> Vec<(String, f32, f32)> {
            let panel = self.core.album_popup_panel(W).unwrap_or_else(|| self.core.browse_panel(W, H));
            let texts = panel.shapes.into_iter().filter_map(|s| match s {
                Shape::Text { rect, text, .. } => Some((text, rect.left + 2.0, rect.top + 5.0)),
                _ => None,
            });
            texts.collect()
        }

        fn says(&self, text: &str) -> bool {
            self.texts().iter().map(|(t, ..)| t.as_str()).collect::<Vec<_>>().join(" ").contains(text)
        }

        fn click(&mut self, text: &str) -> PopupOutcome {
            let texts = self.texts();
            let hit = texts.iter().find(|(t, ..)| t == text).unwrap_or_else(|| panic!("{text}: {texts:?}"));
            self.core.popup_click(W, H, hit.1, hit.2)
        }

        /// Marks tags in the Browse panel and gives them a name, up to the question.
        fn rename(&mut self, marked: &[&str], name: &str) {
            self.core.edit_tags(marked.iter().map(|t| t.to_string()).collect());
            assert_eq!(self.click(if marked.len() > 1 { "Merge…" } else { "Rename…" }), PopupOutcome::Redraw);
            assert_eq!(self.core.popup_key(&TextKey::Insert(name.into())), PopupOutcome::Redraw);
            assert_eq!(self.core.popup_key(&TextKey::Enter), PopupOutcome::Redraw);
            self.settle();
        }

        /// Lets the change run. Returns the last message and whether it can be undone.
        fn run(&mut self, outcome: PopupOutcome) -> (String, bool) {
            assert_eq!(outcome, PopupOutcome::ChangeTags);
            assert!(self.core.change_tags(&self.worker, false).contains('…'));
            loop {
                let event = self.written.recv_timeout(Duration::from_secs(20)).expect("an answer");
                let fx = self.core.handle_metadata_event(&self.worker, event);
                if self.core.tag_edits.running.is_none() {
                    self.settle();
                    let undo = fx.undo_toast.is_some();
                    return (fx.undo_toast.or(fx.toast).expect("a message"), undo);
                }
            }
        }
    }

    impl Drop for Window {
        fn drop(&mut self) {
            self.core.library = None;
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn set(tags: &[&str]) -> TagSet {
        TagSet::new(tags.iter().map(|t| t.to_string()))
    }

    #[test]
    fn a_change_reaches_everything_below_and_can_be_taken_back() {
        let change = |from: &[&str], to: Option<&str>| {
            TagChange::new(from.iter().map(|t| t.to_string()).collect(), to.map(str::to_string))
        };
        let cases: [(&[&str], Option<&str>, &[&str], &[&str]); 8] = [
            (&["places"], Some("Travel"), &["Places/Europe/Alps", "Owl"], &["Owl", "Travel/Europe/Alps"]),
            (&["Places"], Some("Places/World"), &["Places/Europe"], &["Places/World/Europe"]),
            (&["Owl", "Eule"], Some("Animals/Owl"), &["Eule", "Snow"], &["Animals/Owl", "Snow"]),
            (&["Owl", "Eule"], Some("Owl"), &["Eule", "Owl"], &["Owl"]),
            (&["Places", "Places/Europe"], Some("X"), &["Places/Europe/Alps", "Places/Asia"], &["X/Alps", "X/Asia"]),
            (&["owl"], Some("Owl"), &["owl"], &["Owl"]),
            (&["Places"], None, &["Places/Europe", "Owl"], &["Owl"]),
            (&["Ärger"], None, &["ärger/x"], &[]),
        ];
        for (from, to, before, after) in cases {
            let before = ImageRatingMeta { tags: set(before), ..Default::default() };
            let (edit, back) = change(from, to).edits(&before.tags).unwrap();
            let changed = edit.apply(&before);
            assert_eq!(changed.tags, set(after), "{from:?} {to:?}");
            assert_eq!(back.apply(&changed), before);
        }
        // Only the beginning of the word, or below it: not the same tag.
        assert!(change(&["Place", "Places/Europe"], None).edits(&set(&["Places/Asia"])).is_none());
        let list = ["Owl".to_string(), "Snow".to_string()];
        assert_eq!(change(&["owl"], Some("Snow")).list(&list, false).unwrap(), ["Snow"]);
        assert_eq!(change(&["owl"], Some("Bird")).list(&list, true).unwrap(), ["Owl", "Bird", "Snow"]);
        assert_eq!(change(&["Bird"], None).list(&list, false), None);
    }

    #[test]
    fn tags_of_a_folder_are_renamed_and_undone() {
        let files: [(&str, &[&str]); 4] =
            [("a.jpg", &["owl"]), ("b.jpg", &["Places/Austria", "Eule"]), ("c.jpg", &["Snow"]), ("d.cr2", &["Eule"])];
        let mut w = Window::new("folder", &files, false);
        w.core.config.enable_xmp_sidecars = false;
        w.core.config.recent_tags = vec!["Eule".into(), "Snow".into()];
        w.core.folder_index.filter.tags = vec!["Eule".into()];
        w.rename(&["Eule", "owl"], "Animals/Owl");
        assert!(w.says("Merge the tags in 2 files?") && w.says("1 file can't be changed"), "{:?}", w.texts());
        let outcome = w.click("Merge in 2 files");
        let (message, undo) = w.run(outcome);
        assert!(undo && message == "Merged the tags in 2 files", "{message}");
        assert_eq!((w.tags("a.jpg"), w.tags("c.jpg")), (vec!["Animals/Owl".to_string()], vec!["Snow".to_string()]));
        assert_eq!(w.tags("b.jpg"), ["Animals/Owl", "Places/Austria"]);
        assert_eq!(w.core.config.recent_tags, ["Animals/Owl", "Snow"]);
        // The RAW file still has the old one.
        assert_eq!(w.core.folder_index.filter.tags, ["Eule", "Animals/Owl"]);

        let outcome = w.core.undo_tags().expect("nothing was edited since");
        assert_eq!(w.run(outcome), ("Undone in 2 files".to_string(), false));
        assert_eq!((w.tags("a.jpg"), w.tags("b.jpg")), (vec!["owl".to_string()], vec!["Eule".to_string(), "Places/Austria".to_string()]));
        assert_eq!(w.core.config.recent_tags, ["Eule", "Snow"]);
        assert_eq!(w.core.folder_index.filter.tags, ["Eule"]);
        assert!(w.core.undo_tags().is_none());
    }

    #[test]
    fn a_different_spelling_reaches_the_file() {
        let mut w = Window::new("spelling", &[("a.jpg", &["tiere/vögel", "Snow"]), ("b.jpg", &["Owl"])], false);
        w.rename(&["tiere/vögel"], "Tiere/Vögel");
        assert!(!w.says("exists already"));
        let outcome = w.click("Rename in 1 file");
        w.run(outcome);
        assert_eq!(w.tags("a.jpg"), ["Snow", "Tiere/Vögel"]);
        let bytes = std::fs::read(w.dir.join("a.jpg")).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains("vögel") && text.contains("<rdf:li>Vögel</rdf:li>"));
        // A name that is there already keeps its spelling.
        w.rename(&["Snow"], "OWL");
        assert!(w.says("Owl exists already"), "{:?}", w.texts());
        let outcome = w.click("Rename in 1 file");
        w.run(outcome);
        assert_eq!(w.tags("a.jpg"), ["Owl", "Tiere/Vögel"]);
    }

    #[test]
    fn a_file_that_cannot_be_written_is_named_and_the_rest_can_be_undone() {
        let mut w = Window::new("failure", &[("a.jpg", &["Owl"]), ("b.jpg", &["Owl"])], false);
        w.core.edit_tags(vec!["Owl".into()]);
        w.click("Delete…");
        // By another program.
        std::fs::remove_file(w.dir.join("b.jpg")).unwrap();
        let outcome = w.click("Delete from 2 files");
        let (message, undo) = w.run(outcome);
        assert!(undo && message.starts_with("Deleted the tag from 1 file, 1 not changed. b.jpg: "), "{message}");
        assert!(w.tags("a.jpg").is_empty());
        assert!(!w.dir.join("b.jpg").exists() && !w.dir.join("b.xmp").exists());
        let outcome = w.core.undo_tags().unwrap();
        assert_eq!(w.run(outcome).0, "Undone in 1 file");
        assert_eq!(w.tags("a.jpg"), ["Owl"]);
    }

    #[test]
    fn new_tags_and_labels_are_in_sight() {
        let files: [(&str, &[&str]); 2] = [("one/a.jpg", &["Owl"]), ("two/b.jpg", &["Places/Alps"])];
        let mut w = Window::new("new", &files, true);
        w.core.choose_in_library(&crate::core::catalog::Facet::Folder(w.dir.join("one")));
        w.settle();
        w.core.current_path = Some(w.dir.join("one/a.jpg"));
        w.core.toggle_browse(&w.worker);
        assert!(w.says("Browse in one") && w.says("Owl") && !w.says("Alps") && !w.says("Color label"));
        for edit in [RatingEdit::AddTags(vec!["Places/Rome".into()]), RatingEdit::Color(ColorLabel::Red)] {
            w.core.apply_single_rating_edit(&w.worker, edit, false);
        }
        assert!(w.says("Color label Red"), "at once: {:?}", w.texts());
        while let Ok(event) = w.written.recv_timeout(Duration::from_secs(1)) {
            w.core.handle_metadata_event(&w.worker, event);
        }
        assert!(!w.worker.has_pending_writes());
        w.settle();
        assert!(w.says("Places 1 Rome 1"), "{:?}", w.texts());
        // Excluding, and all of the tags instead of any.
        let shown = |w: &Window| w.core.folder_index.items.len();
        let exclude = |w: &mut Window, text: &str| {
            let hit = w.texts().into_iter().find(|(t, ..)| t == text).unwrap();
            assert!(w.core.exclude_at(W, H, hit.1, hit.2));
            w.settle();
        };
        exclude(&mut w, "Owl");
        assert!(shown(&w) == 0 && w.core.chosen().not.tags == ["Owl"]);
        assert!(!w.core.exclude_at(W, H, 5.0, H - 5.0), "an ordinary click");
        w.click("Owl");
        w.settle();
        assert!(shown(&w) == 1 && w.core.chosen() == Selection { folder: Some(w.dir.join("one")), ..Default::default() });
        w.click("Owl");
        w.click("Rome");
        w.settle();
        w.click("Any of these");
        w.settle();
        assert!(shown(&w) == 1 && w.core.chosen().all_tags && w.says("All of these"));
        w.click("Rome");
        w.settle();
        assert!(shown(&w) == 1 && !w.core.chosen().all_tags && !w.says("of these"));
        w.click("Clear");
        exclude(&mut w, "Red");
        assert_eq!(w.core.folder_index.filter.not, [crate::core::folder::FilterOption::Label(1)]);
        w.click("Clear");
        assert!(!w.core.is_list_narrowed());
        w.settle();
        w.click("Edit");
        // These concern the whole library.
        assert!(w.says("Alps") && w.says("Rome") && !w.says("Red"), "{:?}", w.texts());
    }

    #[test]
    fn the_whole_library_changes_whatever_is_shown() {
        let files: [(&str, &[&str]); 3] = [("a.jpg", &["Places/Alps"]), ("b.jpg", &["Places", "Owl"]), ("c.jpg", &["Owl"])];
        let mut w = Window::new("library", &files, true);
        let what = SearchFor { tags: vec!["Places/Alps".into()], ..Default::default() };
        w.core.albums.save_search("Mountains", what).unwrap();
        let mut what = SearchFor::default();
        what.not.tags = vec!["Places".into()];
        w.core.albums.save_search("At home", what).unwrap();
        // Only one photo is shown.
        let library = w.core.library.as_mut().unwrap();
        library.selection.tags = vec!["Places/Alps".into()];
        library.selection.not.tags = vec!["Owl".into(), "Places/Sea".into()];
        library.query(&w.core.config, &w.core.albums);
        w.settle();
        assert_eq!(w.core.folder_index.items.len(), 1);
        w.rename(&["Places"], "Travel");
        assert!(w.says("Rename the tag in 2 files?"), "{:?}", w.texts());
        // "Cancel" leads back to the marks.
        w.click("Cancel");
        assert!(w.says("Edit tags") && w.core.tag_edits.running.is_none());
        w.rename(&["Places"], "Travel");
        let outcome = w.click("Rename in 2 files");
        assert!(w.run(outcome).1);
        assert_eq!((w.tags("a.jpg"), w.tags("b.jpg")), (vec!["Travel/Alps".to_string()], vec!["Owl".to_string(), "Travel".to_string()]));
        assert_eq!(w.core.albums.search("Mountains").unwrap().what.tags, ["Travel/Alps"]);
        assert_eq!(w.core.chosen().tags, ["Travel/Alps"]);
        assert_eq!(w.core.chosen().not.tags, ["Owl", "Travel/Sea"]);
        assert_eq!(w.core.albums.search("At home").unwrap().what.not.tags, ["Travel"]);
        assert_eq!(w.core.folder_index.items.len(), 1, "the photo is still shown");
        for path in &*w.core.folder_index.all_items {
            assert!(w.core.rating_cache.get(path).is_none_or(|m| m.tags.is_under("Travel")));
        }
        let outcome = w.core.undo_tags().unwrap();
        w.run(outcome);
        assert_eq!((w.tags("a.jpg"), w.tags("b.jpg")), (vec!["Places/Alps".to_string()], vec!["Owl".to_string(), "Places".to_string()]));
        assert_eq!(w.core.albums.search("Mountains").unwrap().what.tags, ["Places/Alps"]);
        assert_eq!(w.core.chosen().tags, ["Places/Alps"]);
        assert_eq!(w.core.chosen().not.tags, ["Owl", "Places/Sea"]);
        assert_eq!(w.core.albums.search("At home").unwrap().what.not.tags, ["Places"]);
        // An answer that comes after the user has given up opens nothing.
        w.core.edit_tags(vec!["Owl".into()]);
        w.click("Delete…");
        w.core.close_popups();
        w.settle();
        assert!(!w.core.is_popup_open());
    }
}
