//! The tag popover: type to find or create a tag, `Enter` to switch it on or off. It edits the
//! tags of the current image or of the selection in the overview.

use crate::core::app::AppCore;
use crate::core::config::Action;
use crate::core::metadata::MetadataWorker;
use crate::core::overview::RatingEdit;
use crate::core::paint::{Ink, Panel, Shape, TextStyle};
use crate::core::popup::PopupOutcome;
use crate::core::tags::{parse_tag_input, ColorLabel, TagSet};
use crate::core::ui::{DipRect, SearchBarState, TextKey, TOOLBAR_HEIGHT_DIP};
use std::collections::HashMap;
use std::path::PathBuf;

const CARD_W: f32 = 340.0;
const ROW_H: f32 = 26.0;
const VISIBLE_ROWS: usize = 9;
const MAX_RECENT_TAGS: usize = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RowState {
    Off,
    /// Only some of the selected images have it.
    Mixed,
    On,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TagRow {
    pub(crate) tag: String,
    pub(crate) state: RowState,
    /// Images in this folder that have the tag.
    pub(crate) count: usize,
    /// Offers to create what has been typed.
    pub(crate) is_new: bool,
}

/// Builds ranked tag suggestion rows (known tags + recent tags + optional "create new" row)
/// shared by both the `K` tag popover and the Properties panel.
pub(crate) fn build_tag_rows(
    all_items: &[PathBuf],
    targets: &[PathBuf],
    ratings: &HashMap<PathBuf, crate::core::metadata::ImageRatingMeta>,
    recent_tags: &[String],
    query: &str,
) -> Vec<TagRow> {
    let mut known: HashMap<String, (String, usize)> = HashMap::new();
    for path in all_items {
        for tag in ratings.get(path).into_iter().flat_map(|m| m.tags.iter()) {
            known.entry(tag.to_lowercase()).or_insert_with(|| (tag.clone(), 0)).1 += 1;
        }
    }
    for tag in recent_tags {
        known.entry(tag.to_lowercase()).or_insert_with(|| (tag.clone(), 0));
    }
    let target_tags: Vec<&TagSet> =
        targets.iter().filter_map(|p| ratings.get(p)).map(|m| &m.tags).collect();
    let state_of = |tag: &str| match target_tags.iter().filter(|t| t.contains(tag)).count() {
        0 => RowState::Off,
        n if n == targets.len() && !targets.is_empty() => RowState::On,
        _ => RowState::Mixed,
    };
    let typed = query.trim().to_lowercase();
    let recent: HashMap<String, usize> =
        recent_tags.iter().enumerate().map(|(i, t)| (t.to_lowercase(), i)).collect();
    let mut rows: Vec<((usize, usize, String), TagRow)> = known
        .iter()
        .filter_map(|(key, (tag, count))| {
            let rank = match_rank(key, &typed)?;
            let state = state_of(tag);
            let group = if typed.is_empty() { usize::from(state == RowState::Off) } else { rank };
            let recency = recent.get(key).copied().unwrap_or(usize::MAX);
            let row = TagRow { tag: tag.clone(), state, count: *count, is_new: false };
            Some(((group, recency, key.clone()), row))
        })
        .collect();
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    let mut rows: Vec<TagRow> = rows.into_iter().map(|(_, row)| row).collect();
    let new_tags = parse_tag_input(query);
    if new_tags.iter().any(|t| !known.contains_key(&t.to_lowercase())) {
        rows.push(TagRow {
            tag: new_tags.join(", "),
            state: RowState::Off,
            count: 0,
            is_new: true,
        });
    }
    rows
}

#[derive(Debug, Clone, Default)]
pub struct TagPickerState {
    pub open: bool,
    pub input: SearchBarState,
    rows: Vec<TagRow>,
    highlighted: usize,
    first_visible: usize,
    /// Images an edit applies to.
    targets: usize,
}

impl TagPickerState {
    pub fn close(&mut self) {
        *self = Self::default();
    }

    fn move_highlight(&mut self, delta: isize) {
        let last = self.rows.len().saturating_sub(1);
        self.highlighted = self.highlighted.saturating_add_signed(delta).min(last);
        self.keep_highlight_visible();
    }

    fn keep_highlight_visible(&mut self) {
        self.first_visible = self
            .first_visible
            .min(self.highlighted)
            .max((self.highlighted + 1).saturating_sub(VISIBLE_ROWS));
    }

    fn visible_rows(&self) -> impl Iterator<Item = (usize, &TagRow)> {
        self.rows.iter().enumerate().skip(self.first_visible).take(VISIBLE_ROWS)
    }

    /// Scrolls the list; `true` if it moved.
    pub fn scroll(&mut self, rows: isize) -> bool {
        let max = self.rows.len().saturating_sub(VISIBLE_ROWS);
        let next = self.first_visible.saturating_add_signed(rows).min(max);
        std::mem::replace(&mut self.first_visible, next) != next
    }
}

struct Layout {
    card: DipRect,
    title: DipRect,
    input: DipRect,
    rows_top: f32,
    footer: DipRect,
}

impl Layout {
    /// Colour label buttons at the right end of the title.
    fn swatches(&self) -> impl Iterator<Item = (DipRect, &'static ColorLabel)> {
        let right = self.title.right;
        let y = self.title.top;
        ColorLabel::ASSIGNABLE
            .iter()
            .enumerate()
            .map(move |(i, label)| (DipRect::new(right - 110.0 + i as f32 * 22.0, y, 22.0, 22.0), label))
    }

    fn row(&self, slot: usize) -> DipRect {
        let y = self.rows_top + slot as f32 * ROW_H;
        DipRect::new(self.card.left + 8.0, y, self.card.width() - 16.0, ROW_H)
    }
}

fn compute_layout(client_w_dip: f32, show_toolbar: bool) -> Layout {
    let w = CARD_W.min(client_w_dip - 16.0);
    let x = (client_w_dip - w) * 0.5;
    let top = if show_toolbar { TOOLBAR_HEIGHT_DIP + 10.0 } else { 14.0 };
    let title = DipRect::new(x + 14.0, top + 8.0, w - 28.0, 22.0);
    let input = DipRect::new(x + 12.0, title.bottom + 6.0, w - 24.0, 30.0);
    let rows_top = input.bottom + 8.0;
    // Always room for a full list, so that the card doesn't jump while typing.
    let footer = DipRect::new(x + 14.0, rows_top + VISIBLE_ROWS as f32 * ROW_H + 10.0, w - 28.0, 18.0);
    let card = DipRect::new(x, top, w, footer.bottom + 6.0 - top);
    Layout { card, title, input, rows_top, footer }
}

impl AppCore {
    /// Opens or closes the tag editor for the current image or the overview selection. Returns why
    /// if that isn't possible.
    pub fn toggle_tag_editor(&mut self, meta_worker: &MetadataWorker) -> Option<&'static str> {
        if self.tag_picker.open {
            self.tag_picker.close();
        } else if self.edits_selection()
            && let Err(message) = self.overview_targets_ready()
        {
            return Some(message);
        } else if self.overview.is_some() || self.edited_path().is_some() {
            self.open_tag_picker(meta_worker);
        }
        None
    }

    fn open_tag_picker(&mut self, meta_worker: &MetadataWorker) {
        self.close_menus();
        self.close_popups();
        self.tag_picker.open = true;
        self.tag_picker.input.open_and_focus();
        // For the suggestions. The list fills up as the files are read.
        self.prefetch_missing_folder_metadata(meta_worker);
        self.refresh_tag_picker();
    }

    /// The images whose tags are being edited.
    fn tag_targets(&self) -> Vec<PathBuf> {
        match &self.overview {
            Some(ov) if self.compare.is_none() => ov.ui.selected_paths(&self.folder_index.items),
            _ => self.edited_path().into_iter().collect(),
        }
    }

    /// Rebuilds the rows after typing, an edit, or newly read files.
    pub fn refresh_tag_picker(&mut self) {
        if !self.tag_picker.open {
            return;
        }
        let targets = self.tag_targets();
        let rows = build_tag_rows(
            &self.folder_index.all_items,
            &targets,
            &self.rating_cache,
            &self.config.recent_tags,
            &self.tag_picker.input.query,
        );
        let targets = targets.len();
        let picker = &mut self.tag_picker;
        picker.rows = rows;
        picker.targets = targets;
        picker.move_highlight(0);
        picker.scroll(0);
    }

    fn toggle_tag_row(&mut self, index: usize) -> PopupOutcome {
        let Some(row) = self.tag_picker.rows.get(index).cloned() else {
            return PopupOutcome::Redraw;
        };
        // Ready for the next tag.
        self.tag_picker.input.select_all = !self.tag_picker.input.query.is_empty();
        self.tag_picker.highlighted = index;
        if row.state == RowState::On {
            return PopupOutcome::Edit(RatingEdit::RemoveTag(row.tag));
        }
        PopupOutcome::Edit(RatingEdit::AddTags(parse_tag_input(&row.tag)))
    }

    /// Remembers tags for the suggestions in other folders.
    pub fn remember_tags(&mut self, edit: &RatingEdit) {
        let RatingEdit::AddTags(tags) = edit else { return };
        let mut recent = tags.clone();
        for old in std::mem::take(&mut self.config.recent_tags) {
            if !recent.iter().any(|t| t.to_lowercase() == old.to_lowercase()) {
                recent.push(old);
            }
        }
        recent.truncate(MAX_RECENT_TAGS);
        self.config.recent_tags = recent;
        self.save_config();
    }

    pub fn tag_picker_key(&mut self, key: &TextKey) -> PopupOutcome {
        match key {
            TextKey::Escape => {
                self.tag_picker.close();
                PopupOutcome::Redraw
            }
            TextKey::Up => {
                self.tag_picker.move_highlight(-1);
                PopupOutcome::Redraw
            }
            TextKey::Down => {
                self.tag_picker.move_highlight(1);
                PopupOutcome::Redraw
            }
            TextKey::Enter => self.toggle_tag_row(self.tag_picker.highlighted),
            _ => {
                if self.tag_picker.input.edit(key) {
                    self.tag_picker.highlighted = 0;
                    self.tag_picker.first_visible = 0;
                    self.refresh_tag_picker();
                }
                PopupOutcome::Redraw
            }
        }
    }

    pub fn tag_picker_contains(&self, client_w_dip: f32, x: f32, y: f32) -> bool {
        compute_layout(client_w_dip, self.is_toolbar_shown()).card.contains(x, y)
    }

    fn tag_row_at(&self, client_w_dip: f32, x: f32, y: f32) -> Option<usize> {
        let layout = compute_layout(client_w_dip, self.is_toolbar_shown());
        self.tag_picker
            .visible_rows()
            .enumerate()
            .find(|(slot, _)| layout.row(*slot).contains(x, y))
            .map(|(_, (index, _))| index)
    }

    pub fn tag_picker_click(&mut self, client_w_dip: f32, x: f32, y: f32) -> PopupOutcome {
        if let Some(index) = self.tag_row_at(client_w_dip, x, y) {
            return self.toggle_tag_row(index);
        }
        let layout = compute_layout(client_w_dip, self.is_toolbar_shown());
        if let Some((_, label)) = layout.swatches().find(|(rect, _)| rect.contains(x, y)) {
            return PopupOutcome::Edit(RatingEdit::Color(label.clone()));
        }
        if !self.tag_picker_contains(client_w_dip, x, y) {
            self.tag_picker.close();
        }
        PopupOutcome::Redraw
    }

    /// Lets the highlight follow the mouse; `true` if it moved.
    pub fn tag_picker_hover(&mut self, client_w_dip: f32, x: f32, y: f32) -> bool {
        match self.tag_row_at(client_w_dip, x, y) {
            Some(i) => std::mem::replace(&mut self.tag_picker.highlighted, i) != i,
            None => false,
        }
    }

    pub fn tag_picker_panel(&self, client_w_dip: f32) -> Panel {
        let layout = compute_layout(client_w_dip, self.is_toolbar_shown());
        let picker = &self.tag_picker;
        let mut p = Panel::new(layout.card);
        let title = match picker.targets {
            1 => "Tags & Label".to_string(),
            n => format!("Tags of {n} images"),
        };
        p.text(layout.title, title, TextStyle::Title, Ink::Text);
        let targets = self.tag_targets();
        for (rect, label) in layout.swatches() {
            let (cx, cy) = ((rect.left + rect.right) * 0.5, (rect.top + rect.bottom) * 0.5);
            let on = !targets.is_empty()
                && targets
                    .iter()
                    .all(|t| self.rating_cache.get(t).is_some_and(|m| m.color == *label));
            if on {
                p.dot(cx, cy, 8.5, Ink::Text, false);
            }
            p.dot(cx, cy, 5.5, Ink::Rgb(label.rgb().unwrap_or_default()), true);
        }
        p.boxed(layout.input, 6.0, Some(Ink::Pill), Some((Ink::AccentBorder, 1.2)));
        let i = layout.input;
        p.shapes.push(Shape::Input {
            rect: DipRect::new(i.left + 9.0, i.top, i.width() - 18.0, i.height()),
            text: picker.input.query.clone(),
            placeholder: "Find or add a tag, e.g. Places/Austria".to_string(),
            cursor: picker.input.cursor,
            select_all: picker.input.select_all,
            focused: true,
        });
        for (slot, (index, row)) in picker.visible_rows().enumerate() {
            let text = if row.is_new {
                format!("Add “{}”", row.tag)
            } else {
                row.tag.replace('/', " › ")
            };
            let state = (!row.is_new).then_some(row.state);
            check_row(&mut p, layout.row(slot), index == picker.highlighted, state, text, row.count);
        }
        if picker.rows.is_empty() {
            let text = "No tags yet, type to add one";
            p.text(layout.row(0), text, TextStyle::SmallCenter, Ink::Muted);
        }
        let undo = self
            .config
            .keybinds
            .get(&Action::UndoMetadata)
            .map(|c| format!("  •  {} undo", c.display()))
            .unwrap_or_default();
        p.footer(layout.footer, format!("↑↓ Enter toggle{undo}  •  Esc close"));
        p
    }
}

/// One line of a list to switch things on and off; without a state it offers to add something.
pub(crate) fn check_row(
    p: &mut Panel,
    r: DipRect,
    highlighted: bool,
    state: Option<RowState>,
    text: String,
    count: usize,
) {
    if highlighted {
        p.boxed(r, 5.0, Some(Ink::Hover), None);
    }
    let cy = (r.top + r.bottom) * 0.5;
    let check = DipRect::new(r.left + 7.0, cy - 7.0, 14.0, 14.0);
    let mut right = r.right - 8.0;
    match state {
        None => p.text(check, "+", TextStyle::SmallCenter, Ink::Text),
        Some(state) => p.checkbox(check, state == RowState::On),
    }
    if state == Some(RowState::Mixed) {
        p.boxed(DipRect::new(check.left + 3.5, cy - 1.0, 7.0, 2.0), 1.0, Some(Ink::Text), None);
    }
    if count > 0 {
        right -= 38.0;
        let rect = DipRect::new(right, r.top, 38.0, r.height());
        p.text(rect, count.to_string(), TextStyle::SmallCenter, Ink::Dim);
    }
    let on = matches!(state, Some(RowState::On | RowState::Mixed));
    let left = check.right + 9.0;
    let ink = if on { Ink::Text } else { Ink::Muted };
    p.text(DipRect::new(left, r.top, right - left, r.height()), text, TextStyle::Small, ink);
}

/// How well a lower-case tag path fits what has been typed (0 is best), or `None` if it doesn't.
pub(crate) fn match_rank(tag: &str, typed: &str) -> Option<usize> {
    if typed.is_empty() {
        return Some(0);
    }
    let leaf = tag.rsplit('/').next().unwrap_or(tag);
    if leaf == typed || tag == typed {
        Some(0)
    } else if leaf.starts_with(typed) {
        Some(1)
    } else if tag.split(['/', ' ']).any(|word| word.starts_with(typed)) {
        Some(2)
    } else if tag.contains(typed) {
        Some(3)
    } else {
        let mut chars = tag.chars();
        typed.chars().all(|c| chars.any(|t| t == c)).then_some(4)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::config::AppConfig;
    use crate::core::metadata::{ImageRatingMeta, RecentSelfWrite};

    fn core_with(files: &[(&str, &[&str])]) -> (AppCore, MetadataWorker) {
        let worker = MetadataWorker::new(RecentSelfWrite::default(), |_| {});
        let mut core = AppCore::new(AppConfig::default(), RecentSelfWrite::default(), None, false);
        let paths: Vec<PathBuf> = files.iter().map(|(name, _)| PathBuf::from(name)).collect();
        for (path, (_, tags)) in paths.iter().zip(files) {
            let tags = TagSet::new(tags.iter().map(|t| t.to_string()));
            core.rating_cache.insert(path.clone(), ImageRatingMeta { tags, ..Default::default() });
        }
        core.current_path = paths.first().cloned();
        core.folder_index.set_items(PathBuf::from("."), paths, None);
        (core, worker)
    }

    fn type_text(core: &mut AppCore, text: &str) {
        for c in text.chars() {
            core.tag_picker_key(&TextKey::Insert(c.to_string()));
        }
    }

    fn tags_of(core: &AppCore) -> Vec<&str> {
        core.tag_picker.rows.iter().map(|r| r.tag.as_str()).collect()
    }

    #[test]
    fn typing_finds_known_tags_and_offers_new_ones() {
        let (mut core, worker) =
            core_with(&[("a.jpg", &["Owl"]), ("b.jpg", &["Places/Austria", "Owl"]), ("c.jpg", &["Aust"])]);
        assert_eq!(core.toggle_tag_editor(&worker), None);
        assert_eq!(tags_of(&core), ["Owl", "Aust", "Places/Austria"], "own tags first");
        assert_eq!((core.tag_picker.rows[0].state, core.tag_picker.rows[0].count), (RowState::On, 2));
        assert_eq!(
            core.tag_picker_key(&TextKey::Enter),
            PopupOutcome::Edit(RatingEdit::RemoveTag("Owl".into()))
        );

        type_text(&mut core, "austria");
        assert_eq!(tags_of(&core), ["Places/Austria", "austria"]);
        assert_eq!(
            core.tag_picker_key(&TextKey::Enter),
            PopupOutcome::Edit(RatingEdit::AddTags(vec!["Places/Austria".into()]))
        );
        // The text is selected now, so the next word replaces it.
        type_text(&mut core, "x/y, z");
        assert_eq!(tags_of(&core), ["x/y, z"]);
        assert_eq!(
            core.tag_picker_key(&TextKey::Enter),
            PopupOutcome::Edit(RatingEdit::AddTags(vec!["x/y".into(), "z".into()]))
        );
        core.tag_picker_key(&TextKey::Escape);
        assert!(!core.tag_picker.open);
    }

    #[test]
    fn long_lists_scroll_with_the_highlight_and_clicks_hit_the_visible_row() {
        let names: Vec<String> = (0..30).map(|i| format!("t{i:02}")).collect();
        let all: Vec<&str> = names.iter().map(String::as_str).collect();
        let (mut core, worker) = core_with(&[("a.jpg", &[]), ("b.jpg", &all)]);
        core.toggle_tag_editor(&worker);
        for _ in 0..50 {
            core.tag_picker_key(&TextKey::Down);
        }
        assert_eq!((core.tag_picker.highlighted, core.tag_picker.first_visible), (29, 30 - VISIBLE_ROWS));
        let row = compute_layout(1000.0, core.is_toolbar_shown()).row(0);
        let outcome = core.tag_picker_click(1000.0, row.left + 30.0, row.top + 5.0);
        assert_eq!(outcome, PopupOutcome::Edit(RatingEdit::AddTags(vec!["t21".into()])));
        core.tag_picker_click(1000.0, 5.0, 700.0);
        assert!(!core.tag_picker.open, "a click outside closes it");
    }

    #[test]
    fn undo_returns_one_edit_at_a_time() {
        let (mut core, worker) = core_with(&[("missing-dir/a.jpg", &["Owl"])]);
        let path = core.current_path.clone().unwrap();
        core.apply_single_rating_edit(&worker, RatingEdit::AddTags(vec!["Fox".into()]), false);
        core.apply_single_rating_edit(&worker, RatingEdit::Color(ColorLabel::Green), false);
        let now = core.rating_cache[&path].clone();
        assert_eq!((now.tags.as_slice().len(), now.color), (2, ColorLabel::Green));
        core.undo_single_rating(&worker, false);
        core.undo_single_rating(&worker, false);
        let now = core.rating_cache[&path].clone();
        assert_eq!((now.tags.as_slice(), now.color), (&["Owl".to_string()][..], ColorLabel::None));
    }
}
