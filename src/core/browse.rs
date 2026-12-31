//! What narrows down the images of a grid: the Browse panel for choosing tags, dates and camera
//! data, and the bar above the images that says which folder and which choices they come from.

use crate::core::app::AppCore;
use crate::core::catalog::{tag_nodes, toggle_nested, Facet, FacetNode, Selection};
use crate::core::dates::date_text;
use crate::core::fit::{fit, fit_path, text_width};
use crate::core::folder::FilterOption;
use crate::core::library::{section_of, visible_nodes, SidebarOutcome};
use crate::core::metadata::MetadataWorker;
use crate::core::overview::PAD;
use crate::core::paint::{Ink, Panel, TextStyle};
use crate::core::popup::PopupOutcome;
use crate::core::shot::Setting;
use crate::core::tag_edit::TagChange;
use crate::core::tags::{tag_leaf, ColorLabel};
use crate::core::ui::{
    dropdown_origin, DipRect, TextKey, ToolbarIcon, TOOLBAR_HEIGHT_DIP,
};
use std::collections::HashSet;
use std::path::Path;

pub const CONTEXT_BAR_H: f32 = 34.0;

const COLUMN_W: f32 = 212.0;
const ROW_H: f32 = 24.0;
/// The panel is as high as its longest column, within these limits.
const MIN_ROWS: usize = 6;
const MAX_ROWS: usize = 15;
const INDENT: f32 = 12.0;
/// Title and column captions.
const HEAD_H: f32 = 56.0;
const FOOT_H: f32 = 34.0;
/// With buttons.
const EDIT_FOOT_H: f32 = 66.0;
/// Up to so many tags, those below others are shown without having to unfold anything.
const MAX_UNFOLDED: usize = 60;
/// Caption of each column, and what it says if there is nothing in it.
const COLUMNS: [(&str, &str); 3] =
    [("TAGS", "No tags yet"), ("DATES", "No dates"), ("CAMERA", "No camera data")];

pub(crate) fn without_label(folder: &Path) -> String {
    format!("Not in {}", folder_name(folder))
}

fn folder_name(folder: &Path) -> String {
    folder.file_name().unwrap_or(folder.as_os_str()).to_string_lossy().into_owned()
}

/// What the entries of the last column are listed under.
fn heading_of(facet: &Facet) -> Option<&'static str> {
    Some(match facet {
        Facet::Camera(_) => "Model",
        Facet::Lens(_) => "Lens",
        Facet::Range(range) => match range.setting {
            Setting::Iso => "ISO",
            Setting::Aperture => "Aperture",
            Setting::Shutter => "Shutter speed",
            Setting::FocalLength => "Focal length",
        },
        Facet::Label(_) => "Color label",
        Facet::Folder(_) | Facet::Without(_) | Facet::Tag(_) | Facet::Date(_) | Facet::Album(_) => return None,
    })
}

#[derive(Debug, Clone, Copy)]
enum BrowseRow<'a> {
    Heading(&'static str),
    Node(&'a FacetNode),
}

#[derive(Debug, Default)]
pub struct BrowseState {
    pub open: bool,
    /// Tags of the folder; the library has its own list.
    nodes: Vec<FacetNode>,
    /// Colour labels of the images shown.
    labels: Vec<FacetNode>,
    /// What the user has opened and closed; see `is_expanded`.
    expanded: HashSet<Facet>,
    collapsed: HashSet<Facet>,
    /// Headings whose entries are hidden.
    folded: HashSet<&'static str>,
    /// First visible row of every column.
    first_rows: [usize; 3],
    /// The panel doesn't get smaller while it is open: choices make entries of other columns
    /// disappear, and it would shrink away from below the mouse.
    min_rows: usize,
    /// Column the mouse is over.
    column: usize,
    /// Tags to be renamed, merged or deleted. `Some` while the panel is there for that.
    marked: Option<Vec<String>>,
    hovered: Option<BrowseHit>,
    bar_hovered: Option<BarHit>,
}

impl BrowseState {
    pub fn close(&mut self) {
        self.open = false;
        self.nodes.clear();
        self.labels.clear();
        self.marked = None;
        self.hovered = None;
        self.min_rows = 0;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum BrowseHit {
    /// Or "Done" while tags are being marked.
    Clear,
    EditTags,
    /// Or merges them.
    RenameTags,
    DeleteTags,
    Node(Facet),
    Expander(Facet),
    Heading(&'static str),
}

/// Something the bar shows as narrowing down the images.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Choice {
    Facet(Facet),
    Option(FilterOption),
    Duplicates,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum BarHit {
    Remove(Choice),
    ClearAll,
}

struct Layout {
    card: DipRect,
    clear: DipRect,
    /// The list of each column.
    lists: Vec<DipRect>,
    rows: usize,
    /// To the right of the heading of the tags.
    edit: Option<DipRect>,
    /// Rename and delete, while tags are being marked.
    buttons: Option<[DipRect; 2]>,
    footer: DipRect,
}

impl Layout {
    fn row(&self, column: usize, slot: usize) -> DipRect {
        let list = self.lists[column];
        DipRect::new(list.left, list.top + slot as f32 * ROW_H, list.width(), ROW_H)
    }
}

/// Left edge of the check box of an entry; the arrow is before it.
fn check_left(row: DipRect, depth: u8) -> f32 {
    row.left + 18.0 + f32::from(depth.min(8)) * INDENT
}

struct ContextBar {
    rect: DipRect,
    title: (DipRect, String),
    chips: Vec<(DipRect, String, Choice)>,
    /// "+2", if there is no room for all of them.
    more: Option<(DipRect, String)>,
    clear: Option<DipRect>,
}

impl AppCore {
    /// Opens or closes the panel.
    pub fn toggle_browse(&mut self, meta_worker: &MetadataWorker) {
        if self.browse.open {
            return self.browse.close();
        }
        self.close_menus();
        self.close_popups();
        self.browse.open = true;
        self.browse.column = 0;
        if self.library.is_none() {
            // The list fills up as the files are read.
            self.prefetch_missing_folder_metadata(meta_worker);
        }
        self.refresh_browse();
        let newest_year = self
            .browse_nodes()
            .iter()
            .find(|n| matches!(n.facet, Facet::Date(_)))
            .map(|n| n.facet.clone())
            .filter(|_| self.browse.expanded.is_empty() && self.browse.collapsed.is_empty());
        let chosen = self.chosen();
        let above = |name: &str| -> Vec<String> {
            name.match_indices('/').map(|(i, _)| name[..i].to_string()).collect()
        };
        let mut to_open: Vec<Facet> = newest_year.into_iter().collect();
        to_open.extend(chosen.tags.iter().flat_map(|t| above(t)).map(Facet::Tag));
        to_open.extend(chosen.dates.iter().flat_map(|d| above(d)).map(Facet::Date));
        for facet in to_open {
            self.browse.collapsed.remove(&facet);
            self.browse.expanded.insert(facet);
        }
    }

    /// Whether the entries below `facet` are shown. Tags that would be out of sight look as if they
    /// were missing, so they are only folded if there are many.
    fn is_expanded(&self, facet: &Facet, few_tags: bool) -> bool {
        self.browse.expanded.contains(facet)
            || few_tags && matches!(facet, Facet::Tag(_)) && !self.browse.collapsed.contains(facet)
    }

    fn has_few_tags(&self) -> bool {
        let tags = self.browse_nodes().iter().filter(|n| matches!(n.facet, Facet::Tag(_)));
        tags.take(MAX_UNFOLDED + 1).count() <= MAX_UNFOLDED
    }

    /// Shows the tags to choose which ones to rename, merge or delete.
    pub(crate) fn edit_tags(&mut self, marked: Vec<String>) {
        self.close_popups();
        self.browse.open = true;
        self.browse.marked = Some(marked);
        self.browse.column = 0;
        self.refresh_browse();
    }

    /// Call after files were read or edited.
    pub(crate) fn refresh_tag_lists(&mut self) {
        self.refresh_tag_picker();
        self.refresh_browse();
    }

    /// Counts the tags of the folder and the colour labels again.
    fn refresh_browse(&mut self) {
        if !self.browse.open {
            return;
        }
        let index = &self.folder_index;
        let read = || index.all_items.iter().filter_map(|p| self.rating_cache.get(p));
        let mut labels = [0; ColorLabel::ASSIGNABLE.len()];
        for meta in read().filter(|m| !m.color.is_none()) {
            if let Some(i) = ColorLabel::ASSIGNABLE.iter().position(|label| *label == meta.color) {
                labels[i] += 1;
            }
        }
        let labels = labels.into_iter().zip(1..).map(|(count, n)| FacetNode {
            facet: Facet::Label(n),
            label: FilterOption::Label(n).label().to_string(),
            depth: 0,
            has_children: false,
            count,
            offline: false,
        });
        let is_checked = |facet: &Facet| {
            matches!(facet, Facet::Label(n) if index.filter.is_checked(FilterOption::Label(*n)))
        };
        self.browse.labels = labels.filter(|n| n.count > 0 || is_checked(&n.facet)).collect();
        if self.library.is_none() {
            self.browse.nodes = tag_nodes(read().map(|m| &m.tags), &index.filter.tags);
        }
    }

    /// What there is to choose from. Tags are edited in the whole library, so then it is all of them.
    fn browse_nodes(&self) -> &[FacetNode] {
        match &self.library {
            None => &self.browse.nodes,
            Some(library) if self.browse.marked.is_some() => &library.all_tags,
            Some(library) => &library.nodes,
        }
    }

    /// Tags, dates and camera data in use.
    pub(crate) fn chosen(&self) -> Selection {
        let mut chosen =
            self.library.as_ref().map(|l| l.selection.clone()).unwrap_or_default();
        chosen.tags.extend(self.folder_index.filter.tags.iter().cloned());
        chosen
    }

    /// Whether anything is chosen in the panel.
    pub fn is_browse_active(&self) -> bool {
        let filter = &self.folder_index.filter;
        !filter.tags.is_empty()
            || filter.labels.contains(&true)
            || self.library.as_ref().is_some_and(|l| l.selection.is_narrowed())
    }

    fn browse_columns(&self) -> usize {
        if self.library.is_some() && self.browse.marked.is_none() { COLUMNS.len() } else { 1 }
    }

    /// Entries of a column whose parents are all expanded, below their headings.
    fn browse_rows(&self, column: usize) -> Vec<BrowseRow<'_>> {
        let labels: &[FacetNode] = if self.browse.marked.is_some() { &[] } else { &self.browse.labels };
        // First, as there are only a few.
        let own = labels.iter().chain(self.browse_nodes()).filter(|n| section_of(&n.facet) == column + 1);
        let few_tags = self.has_few_tags();
        let mut rows = Vec::new();
        let mut last = None;
        for node in visible_nodes(own, |f| self.is_expanded(f, few_tags)) {
            let of_tag = (column == 0 && !labels.is_empty()).then_some("Tag");
            let heading = heading_of(&node.facet).or(of_tag);
            if heading != last {
                rows.extend(heading.map(BrowseRow::Heading));
                last = heading;
            }
            if heading.is_none_or(|h| !self.browse.folded.contains(h)) {
                rows.push(BrowseRow::Node(node));
            }
        }
        rows
    }

    fn browse_layout(&self, client_w_dip: f32, client_h_dip: f32) -> Layout {
        let columns = self.browse_columns();
        let wanted = columns as f32 * (COLUMN_W + PAD) + PAD;
        let w = wanted.max(300.0).min(client_w_dip - 16.0);
        let toolbar = self.toolbar_layout(client_w_dip);
        let (x, top) =
            dropdown_origin(&toolbar, ToolbarIcon::Browse, w, client_w_dip, self.is_toolbar_shown());
        let foot_h = if self.browse.marked.is_some() { EDIT_FOOT_H } else { FOOT_H };
        let room = (client_h_dip - top - HEAD_H - foot_h - 8.0) / ROW_H;
        let longest = (0..columns).map(|c| self.browse_rows(c).len()).max().unwrap_or(0);
        let rows = (room.max(3.0) as usize).min(longest.clamp(MIN_ROWS.max(self.browse.min_rows), MAX_ROWS));
        let list_h = rows as f32 * ROW_H;
        let column_w = (w - PAD) / columns as f32 - PAD;
        let lists = (0..columns)
            .map(|i| {
                let left = x + PAD + i as f32 * (column_w + PAD);
                DipRect::new(left, top + HEAD_H, column_w, list_h)
            })
            .collect();
        let is_editing = self.browse.marked.is_some();
        let card = DipRect::new(x, top, w, HEAD_H + list_h + if is_editing { EDIT_FOOT_H } else { FOOT_H });
        let button = |i: f32| {
            let button_w = (w - PAD * 3.0) * 0.5;
            DipRect::new(x + PAD + i * (button_w + PAD), card.bottom - 61.0, button_w, 26.0)
        };
        let tags = self.library.as_ref().map_or(&self.browse.nodes, |l| &l.all_tags);
        Layout {
            card,
            edit: (!tags.is_empty() && !is_editing)
                .then(|| DipRect::new(x + PAD + column_w - 44.0, top + HEAD_H - 21.0, 44.0, 18.0)),
            buttons: is_editing.then(|| [button(0.0), button(1.0)]),
            clear: DipRect::new(card.right - PAD - 58.0, top + 8.0, 58.0, 22.0),
            lists,
            rows,
            footer: DipRect::new(x + PAD, card.bottom - 23.0, w - PAD * 2.0, 18.0),
        }
    }

    /// First row shown in a column; the list may have become shorter since it was scrolled.
    fn browse_first_row(&self, column: usize, visible: usize) -> usize {
        let max = self.browse_rows(column).len().saturating_sub(visible);
        self.browse.first_rows[column].min(max)
    }

    fn browse_hit(&self, w: f32, h: f32, x: f32, y: f32) -> Option<BrowseHit> {
        let layout = self.browse_layout(w, h);
        if layout.clear.contains(x, y) {
            return Some(BrowseHit::Clear);
        }
        if layout.edit.is_some_and(|r| r.contains(x, y)) {
            return Some(BrowseHit::EditTags);
        }
        if let Some([rename, delete]) = layout.buttons {
            if rename.contains(x, y) {
                return Some(BrowseHit::RenameTags);
            }
            if delete.contains(x, y) {
                return Some(BrowseHit::DeleteTags);
            }
        }
        let column = layout.lists.iter().position(|list| list.contains(x, y))?;
        let slot = ((y - layout.lists[column].top) / ROW_H) as usize;
        let rows = self.browse_rows(column);
        let node = match *rows.get(self.browse_first_row(column, layout.rows) + slot)? {
            BrowseRow::Heading(heading) => return Some(BrowseHit::Heading(heading)),
            BrowseRow::Node(node) => node,
        };
        let on_arrow = x < check_left(layout.row(column, slot), node.depth) - 2.0;
        Some(if node.has_children && on_arrow {
            BrowseHit::Expander(node.facet.clone())
        } else {
            BrowseHit::Node(node.facet.clone())
        })
    }

    /// Updates what the mouse points at; `true` to redraw.
    pub fn browse_hover(&mut self, w: f32, h: f32, x: f32, y: f32) -> bool {
        let layout = self.browse_layout(w, h);
        self.browse.min_rows = layout.rows;
        if let Some(column) = layout.lists.iter().position(|list| x < list.right + PAD * 0.5) {
            self.browse.column = column;
        }
        let hit = self.browse_hit(w, h, x, y);
        std::mem::replace(&mut self.browse.hovered, hit.clone()) != hit
    }

    /// Scrolls the column below the mouse.
    pub fn browse_scroll(&mut self, w: f32, h: f32, rows: isize) {
        let visible = self.browse_layout(w, h).rows;
        let column = self.browse.column.min(self.browse_columns() - 1);
        let max = self.browse_rows(column).len().saturating_sub(visible);
        let first = self.browse_first_row(column, visible);
        self.browse.first_rows[column] = first.saturating_add_signed(rows).min(max);
    }

    pub fn browse_key(&mut self, key: &TextKey) -> PopupOutcome {
        if *key == TextKey::Escape && self.browse.marked.take().is_none() {
            self.browse.close();
        }
        PopupOutcome::Redraw
    }

    pub fn browse_click(&mut self, w: f32, h: f32, x: f32, y: f32) -> PopupOutcome {
        self.browse.min_rows = self.browse_layout(w, h).rows;
        match self.browse_hit(w, h, x, y) {
            Some(BrowseHit::Clear) if self.browse.marked.is_some() => {
                self.browse.marked = None;
                PopupOutcome::Redraw
            }
            Some(BrowseHit::EditTags) => {
                self.browse.marked = Some(Vec::new());
                PopupOutcome::Redraw
            }
            Some(BrowseHit::RenameTags) => {
                let tags = self.browse.marked.clone().unwrap_or_default();
                if !tags.is_empty() {
                    self.ask_for_tag_name(tags);
                }
                PopupOutcome::Redraw
            }
            Some(BrowseHit::DeleteTags) => match self.browse.marked.clone() {
                Some(tags) if !tags.is_empty() => self.look_for_tags(TagChange::new(tags, None)),
                _ => PopupOutcome::Redraw,
            },
            Some(BrowseHit::Clear) => {
                self.folder_index.filter.tags.clear();
                self.folder_index.filter.labels = Default::default();
                self.clear_library_choices();
                self.refresh_browse();
                PopupOutcome::RebuildFilter
            }
            Some(BrowseHit::Node(facet)) => self.choose(&facet),
            Some(BrowseHit::Expander(facet)) => {
                if self.is_expanded(&facet, self.has_few_tags()) {
                    self.browse.expanded.remove(&facet);
                    self.browse.collapsed.insert(facet);
                } else {
                    self.browse.collapsed.remove(&facet);
                    self.browse.expanded.insert(facet);
                }
                self.browse_scroll(w, h, 0);
                PopupOutcome::Redraw
            }
            Some(BrowseHit::Heading(heading)) => {
                if !self.browse.folded.remove(heading) {
                    self.browse.folded.insert(heading);
                }
                self.browse_scroll(w, h, 0);
                PopupOutcome::Redraw
            }
            None => {
                if !self.browse_layout(w, h).card.contains(x, y) {
                    self.browse.close();
                }
                PopupOutcome::Redraw
            }
        }
    }

    /// Adds a tag, date, camera and so on to what is shown, or takes it back.
    fn choose(&mut self, facet: &Facet) -> PopupOutcome {
        if let (Some(marked), Facet::Tag(tag)) = (&mut self.browse.marked, facet) {
            toggle_nested(marked, tag);
            return PopupOutcome::Redraw;
        }
        if let Facet::Label(n) = facet {
            self.folder_index.filter.toggle(FilterOption::Label(*n));
            self.refresh_browse();
            return PopupOutcome::RebuildFilter;
        }
        if self.choose_in_library(facet) {
            return PopupOutcome::Redraw;
        }
        if let Facet::Tag(tag) = facet {
            self.folder_index.filter.toggle_tag(tag);
            self.refresh_browse();
        }
        PopupOutcome::RebuildFilter
    }

    pub fn browse_panel(&self, client_w_dip: f32, client_h_dip: f32) -> Panel {
        let layout = self.browse_layout(client_w_dip, client_h_dip);
        let mut p = Panel::new(layout.card);
        let left = layout.card.left + PAD;
        let title = DipRect::new(left, layout.clear.top, layout.clear.left - PAD - left, 22.0);
        let is_hovered = |hit: BrowseHit| self.browse.hovered == Some(hit);
        let marked = self.browse.marked.as_ref();
        let place = self.library.as_ref().and_then(|l| {
            let folder = l.selection.folder.as_ref().map(|f| folder_name(f));
            folder.or_else(|| l.selection.album.clone())
        });
        // Or tags of other folders seem to be missing.
        let text = match place {
            _ if marked.is_some() => "Edit tags".to_string(),
            Some(place) => format!("Browse in {place}"),
            None => "Browse".to_string(),
        };
        p.text(title, fit(&text, TextStyle::Title, title.width(), self.config.long_names), TextStyle::Title, Ink::Text);
        if marked.is_some() {
            p.pill(layout.clear, false, is_hovered(BrowseHit::Clear));
            p.text(layout.clear, "Done", TextStyle::SmallCenter, Ink::Text);
        } else {
            p.clear_button(layout.clear, self.is_browse_active(), is_hovered(BrowseHit::Clear));
        }
        if let Some(r) = layout.edit {
            let hovered = is_hovered(BrowseHit::EditTags);
            p.pill(r, false, hovered);
            p.text(r, "Edit", TextStyle::SmallCenter, if hovered { Ink::Text } else { Ink::Muted });
        }
        if let (Some([rename, delete]), Some(marked)) = (layout.buttons, marked) {
            let label = if marked.len() > 1 { "Merge\u{2026}" } else { "Rename\u{2026}" };
            for (r, label, hit) in
                [(rename, label, BrowseHit::RenameTags), (delete, "Delete\u{2026}", BrowseHit::DeleteTags)]
            {
                let is_on = !marked.is_empty();
                p.pill(r, false, is_on && is_hovered(hit));
                p.text(r, label, TextStyle::SmallCenter, if is_on { Ink::Text } else { Ink::Dim });
            }
        }
        let chosen = match marked {
            Some(tags) => Selection { tags: tags.clone(), ..Default::default() },
            None => self.chosen(),
        };
        let few_tags = self.has_few_tags();
        for (column, list) in layout.lists.iter().enumerate() {
            let (caption, nothing) = match COLUMNS[column] {
                (caption, _) if column == 0 && layout.edit.is_some() => (caption, "No tags here"),
                texts => texts,
            };
            let rect = DipRect::new(list.left, list.top - 18.0, list.width(), 14.0);
            p.text(rect, caption, TextStyle::Small, Ink::Muted);
            if column > 0 {
                let line = DipRect::new(list.left - PAD * 0.5, list.top - 18.0, 0.8, list.height() + 16.0);
                p.boxed(line, 0.0, Some(Ink::Border), None);
            }
            let rows = self.browse_rows(column);
            if rows.is_empty() {
                p.text(layout.row(column, 0), nothing, TextStyle::Small, Ink::Dim);
            }
            let first = self.browse_first_row(column, layout.rows);
            for (slot, row) in rows.iter().skip(first).take(layout.rows).enumerate() {
                let r = layout.row(column, slot);
                match row {
                    BrowseRow::Heading(heading) => self.browse_heading(&mut p, r, heading),
                    BrowseRow::Node(node) => {
                        let on = match &node.facet {
                            Facet::Label(n) => self.folder_index.filter.is_checked(FilterOption::Label(*n)),
                            facet => chosen.contains(facet),
                        };
                        self.browse_entry(&mut p, r, node, on, self.is_expanded(&node.facet, few_tags));
                    }
                }
            }
            if rows.len() > layout.rows {
                let share = layout.rows as f32 / rows.len() as f32;
                let thumb = (list.height() * share).max(20.0);
                let part = first as f32 / (rows.len() - layout.rows) as f32;
                let y = list.top + (list.height() - thumb) * part;
                p.boxed(DipRect::new(list.right + 1.0, y, 3.0, thumb), 1.5, Some(Ink::Border), None);
            }
        }
        let hint = if marked.is_some() {
            "A tag includes all tags below it"
        } else if self.library.is_some() {
            "Several of one kind add up; every other kind narrows down further"
        } else {
            "For dates and camera data, open the library"
        };
        p.footer(layout.footer, hint);
        p
    }

    fn browse_heading(&self, p: &mut Panel, r: DipRect, heading: &'static str) {
        let is_hovered = self.browse.hovered == Some(BrowseHit::Heading(heading));
        if is_hovered {
            p.boxed(DipRect::new(r.left, r.top + 1.0, r.width(), ROW_H - 2.0), 5.0, Some(Ink::Hover), None);
        }
        let arrow = if self.browse.folded.contains(heading) { "▸" } else { "▾" };
        let ink = if is_hovered { Ink::Text } else { Ink::Muted };
        p.text(DipRect::new(r.left + 2.0, r.top, 14.0, ROW_H), arrow, TextStyle::SmallCenter, ink);
        let text = DipRect::new(check_left(r, 0), r.top, r.width() - 18.0, ROW_H);
        p.text(text, heading, TextStyle::Small, Ink::Text);
    }

    fn browse_entry(&self, p: &mut Panel, r: DipRect, node: &FacetNode, on: bool, is_expanded: bool) {
        let hovered = &self.browse.hovered;
        let is_hovered = *hovered == Some(BrowseHit::Node(node.facet.clone()));
        if is_hovered {
            p.boxed(DipRect::new(r.left, r.top + 1.0, r.width(), ROW_H - 2.0), 5.0, Some(Ink::Hover), None);
        }
        let left = check_left(r, node.depth);
        if node.has_children {
            let arrow = if is_expanded { "▾" } else { "▸" };
            let on_arrow = *hovered == Some(BrowseHit::Expander(node.facet.clone()));
            let ink = if on_arrow { Ink::Text } else { Ink::Muted };
            p.text(DipRect::new(left - 16.0, r.top, 14.0, ROW_H), arrow, TextStyle::SmallCenter, ink);
        }
        p.checkbox(DipRect::new(left, r.top + 5.0, 14.0, 14.0), on);
        let left = left + 21.0;
        let right = r.right - 38.0;
        let label = fit(&node.label, TextStyle::Small, right - left, self.config.long_names);
        let ink = if on || is_hovered { Ink::Text } else { Ink::Muted };
        p.text(DipRect::new(left, r.top, right - left, ROW_H), label, TextStyle::Small, ink);
        let number = DipRect::new(right, r.top, 38.0, ROW_H);
        p.text(number, node.count.to_string(), TextStyle::SmallCenter, Ink::Dim);
    }

    // ------------------------------------------------------------------------
    // Bar above the images
    // ------------------------------------------------------------------------

    /// The folder the images come from, below the ones it is in.
    fn context_title(&self) -> Vec<String> {
        if self.library.is_none() {
            return self.folder_index.folder.as_deref().map(folder_name).into_iter().collect();
        }
        if let Some(album) = self.chosen().album {
            return vec![match self.missing_in_album() {
                Some((_, missing)) => format!("Album: {album} ({} not found)", missing.len()),
                None => format!("Album: {album}"),
            }];
        }
        let chosen = self.chosen().folder;
        let Some(folder) = chosen else { return vec!["All photos".to_string()] };
        let root = self.config.library_folders.iter().find(|root| folder.starts_with(root));
        let mut parts: Vec<String> = folder
            .ancestors()
            .take_while(|f| root.is_some_and(|root| f.starts_with(root)))
            .map(folder_name)
            .collect();
        parts.reverse();
        parts
    }

    fn choices(&self) -> Vec<(String, Choice)> {
        let Selection { folder: _, album: _, without, tags, dates, cameras, lenses, ranges } = self.chosen();
        let mut out: Vec<(String, Choice)> = Vec::new();
        out.extend(without.into_iter().map(|w| (without_label(&w), Choice::Facet(Facet::Without(w)))));
        out.extend(dates.into_iter().map(|d| (date_text(&d), Choice::Facet(Facet::Date(d)))));
        out.extend(cameras.into_iter().map(|c| (c.clone(), Choice::Facet(Facet::Camera(c)))));
        out.extend(lenses.into_iter().map(|l| (l.clone(), Choice::Facet(Facet::Lens(l)))));
        out.extend(ranges.into_iter().map(|r| (r.label(), Choice::Facet(Facet::Range(r)))));
        let tag = |t: String| (tag_leaf(&t).to_string(), Choice::Facet(Facet::Tag(t)));
        out.extend(tags.into_iter().map(tag));
        out.extend(self.folder_index.filter.options().map(|option| {
            let label = match option {
                FilterOption::ModernFiles => "WebP, JXL, AVIF, HEIC",
                FilterOption::OtherFiles => "Other file types",
                _ => option.label(),
            };
            (label.to_string(), Choice::Option(option))
        }));
        if let Some(view) = &self.folder_index.duplicates {
            let label = if view.similar { "Similar images" } else { "Identical files" };
            out.push((label.to_string(), Choice::Duplicates));
        }
        out
    }

    fn context_bar(&self, client_w_dip: f32) -> Option<ContextBar> {
        const CHIP_H: f32 = 22.0;
        const GAP: f32 = 6.0;
        const CLEAR_W: f32 = 62.0;
        const MORE_W: f32 = 30.0;
        if self.overview.is_none() || self.compare.is_some() {
            return None;
        }
        let left = self.library_sidebar_w(client_w_dip);
        let top = if self.is_toolbar_shown() { TOOLBAR_HEIGHT_DIP } else { 0.0 };
        let rect = DipRect::new(left, top, (client_w_dip - left).max(1.0), CONTEXT_BAR_H);
        let choices = self.choices();
        let any = !choices.is_empty();
        let end = rect.right - PAD - if any { CLEAR_W + GAP } else { 0.0 };
        // The folder may take half of the bar if there is anything else to show.
        let room = (end - left - PAD) * if any { 0.5 } else { 1.0 };
        let room = room.max(20.0);
        let title =
            fit_path(&self.context_title(), TextStyle::Title, room - 4.0, self.config.long_names);
        let title_w = (text_width(&title, TextStyle::Title) + 4.0).min(room);
        let title_rect = DipRect::new(left + PAD, top, title_w, CONTEXT_BAR_H);
        let y = top + (CONTEXT_BAR_H - CHIP_H) * 0.5;
        let mut x = title_rect.right + GAP * 2.0;
        let mut chips: Vec<(DipRect, String, Choice)> = Vec::new();
        let count = choices.len();
        for (i, (label, choice)) in choices.into_iter().enumerate() {
            let label = fit(&label, TextStyle::Small, 180.0, self.config.long_names);
            let w = text_width(&label, TextStyle::Small) + 32.0;
            let spare = if i + 1 < count { MORE_W } else { 0.0 };
            if x + w + spare > end {
                break;
            }
            chips.push((DipRect::new(x, y, w, CHIP_H), label, choice));
            x += w + GAP;
        }
        let hidden = count - chips.len();
        let more =
            (hidden > 0).then(|| (DipRect::new(x, y, MORE_W - 4.0, CHIP_H), format!("+{hidden}")));
        let clear = any.then(|| DipRect::new(rect.right - PAD - CLEAR_W, y, CLEAR_W, CHIP_H));
        Some(ContextBar { rect, title: (title_rect, title), chips, more, clear })
    }

    /// The whole path, if the bar shows only a part of it at this place.
    pub(crate) fn shortened_title(&self, client_w_dip: f32, x: f32, y: f32) -> Option<(Vec<String>, DipRect)> {
        let (rect, shown) = self.context_bar(client_w_dip)?.title;
        let folders = self.context_title();
        (rect.contains(x, y) && folders.join(" / ") != shown).then_some((folders, rect))
    }

    fn bar_hit(&self, client_w_dip: f32, x: f32, y: f32) -> Option<BarHit> {
        let bar = self.context_bar(client_w_dip)?;
        if bar.clear.is_some_and(|r| r.contains(x, y)) {
            return Some(BarHit::ClearAll);
        }
        let (.., choice) = bar.chips.into_iter().find(|(r, ..)| r.contains(x, y))?;
        Some(BarHit::Remove(choice))
    }

    /// Updates what the mouse points at; `true` to redraw.
    pub(crate) fn context_bar_hover(&mut self, client_w_dip: f32, x: f32, y: f32) -> bool {
        let hit = self.bar_hit(client_w_dip, x, y);
        std::mem::replace(&mut self.browse.bar_hovered, hit.clone()) != hit
    }

    pub(crate) fn context_bar_click(&mut self, client_w_dip: f32, x: f32, y: f32) -> SidebarOutcome {
        match self.bar_hit(client_w_dip, x, y) {
            Some(BarHit::ClearAll) => {
                self.clear_filters();
            }
            Some(BarHit::Remove(Choice::Option(option))) => self.folder_index.filter.toggle(option),
            Some(BarHit::Remove(Choice::Duplicates)) => {
                self.folder_index.duplicates = None;
                self.duplicate_search = None;
            }
            Some(BarHit::Remove(Choice::Facet(facet))) => match &facet {
                Facet::Tag(tag) if self.folder_index.filter.tags.contains(tag) => {
                    self.folder_index.filter.toggle_tag(tag);
                }
                _ => {
                    self.choose_in_library(&facet);
                }
            },
            None => {
                let over = self.context_bar(client_w_dip).is_some_and(|b| b.rect.contains(x, y));
                return if over { SidebarOutcome::Redraw } else { SidebarOutcome::Outside };
            }
        }
        SidebarOutcome::RebuildFilter
    }

    /// The bar and the date headings between the images.
    pub(crate) fn context_panels(&self, client_w_dip: f32, client_h_dip: f32) -> Vec<Panel> {
        let (Some(bar), Some(ov)) = (self.context_bar(client_w_dip), &self.overview) else {
            return Vec::new();
        };
        let mut panels = Vec::new();
        if !self.folder_index.sections.is_empty() {
            let grid = self.overview_grid(client_w_dip, client_h_dip);
            let mut p = Panel { card: grid.area, shapes: Vec::new() };
            for (rect, section) in grid.headings(ov.ui.scroll_y_dip) {
                p.text(rect, section.title(), TextStyle::Title, Ink::Canvas);
            }
            panels.push(p);
        }
        let mut p = Panel { card: bar.rect, shapes: Vec::new() };
        p.boxed(bar.rect, 0.0, Some(Ink::Card), None);
        let line = DipRect::new(bar.rect.left, bar.rect.bottom - 1.0, bar.rect.width(), 1.0);
        p.boxed(line, 0.0, Some(Ink::Border), None);
        p.text(bar.title.0, bar.title.1, TextStyle::Title, Ink::Text);
        for (r, label, choice) in bar.chips {
            let hovered = self.browse.bar_hovered == Some(BarHit::Remove(choice));
            let fill = if hovered { Ink::Hover } else { Ink::Pill };
            p.boxed(r, 5.0, Some(fill), Some((Ink::AccentBorder, 1.0)));
            p.text(DipRect::new(r.left + 9.0, r.top, r.width() - 28.0, r.height()), label, TextStyle::Small, Ink::Text);
            let ink = if hovered { Ink::Red } else { Ink::Muted };
            p.text(DipRect::new(r.right - 20.0, r.top, 16.0, r.height()), "✕", TextStyle::SmallCenter, ink);
        }
        if let Some((r, text)) = bar.more {
            p.text(r, text, TextStyle::SmallCenter, Ink::Muted);
        }
        if let Some(r) = bar.clear {
            let hovered = self.browse.bar_hovered == Some(BarHit::ClearAll);
            p.boxed(r, 5.0, Some(if hovered { Ink::Hover } else { Ink::Card }), None);
            p.text(r, "Clear all", TextStyle::SmallCenter, if hovered { Ink::Text } else { Ink::Muted });
        }
        panels.push(p);
        panels
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::config::AppConfig;
    use crate::core::metadata::{ImageRatingMeta, RecentSelfWrite};
    use crate::core::tags::TagSet;
    use std::path::PathBuf;

    #[test]
    fn tags_of_a_folder_are_chosen_in_the_panel() {
        let worker = MetadataWorker::new(RecentSelfWrite::default(), |_| {});
        let mut core = AppCore::new(AppConfig::default(), RecentSelfWrite::default(), None, false);
        let files = [("a.jpg", "Owl"), ("b.jpg", "Places/Austria"), ("c.jpg", "places/Italy")];
        for (name, tag) in files {
            let tags = TagSet::new([tag.to_string()]);
            core.rating_cache.insert(name.into(), ImageRatingMeta { tags, ..Default::default() });
        }
        let paths = files.map(|(name, _)| PathBuf::from(name)).to_vec();
        core.folder_index.set_items(PathBuf::from("."), paths, None);
        core.toggle_browse(&worker);
        let labels = |core: &AppCore| -> Vec<(String, usize)> {
            let nodes = core.browse_rows(0).into_iter().filter_map(|row| match row {
                BrowseRow::Node(node) => Some((node.label.clone(), node.count)),
                BrowseRow::Heading(_) => None,
            });
            nodes.collect()
        };
        assert_eq!(labels(&core).len(), 4, "tags below others are in sight");
        let layout = core.browse_layout(900.0, 600.0);
        assert_eq!(layout.lists.len(), 1, "dates and cameras need the library");
        assert!(layout.card.bottom <= 600.0);
        let row = layout.row(0, 1);
        let y = row.top + 5.0;
        assert_eq!(core.popup_click(900.0, 600.0, row.left + 5.0, y), PopupOutcome::Redraw);
        assert_eq!(labels(&core), [("Owl".into(), 1), ("Places".into(), 2)], "folded");
        core.popup_click(900.0, 600.0, row.left + 5.0, y);
        assert_eq!(labels(&core).len(), 4, "unfolded");
        assert_eq!(core.popup_click(900.0, 600.0, row.left + 60.0, y), PopupOutcome::RebuildFilter);
        assert_eq!(core.folder_index.filter.tags, ["Places"]);
        // A tag below replaces the one above it.
        let y = layout.row(0, 2).top + 5.0;
        core.popup_click(900.0, 600.0, row.left + 60.0, y);
        assert_eq!(core.folder_index.filter.tags, ["Places/Austria"]);
        core.folder_index.filter.clear_options();
        assert!(core.is_browse_active(), "the filter menu leaves the tags alone");
        assert_eq!(core.popup_key(&TextKey::Escape), PopupOutcome::Redraw);
        assert!(!core.is_popup_open());
        assert!(core.clear_filters() && !core.is_browse_active());
    }
}
