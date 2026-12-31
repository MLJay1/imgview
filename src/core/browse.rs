//! What narrows down the images of a grid: the Browse panel for choosing tags, dates and camera
//! data, and the bar above the images that says which folder and which choices they come from.

use crate::core::app::AppCore;
use crate::core::catalog::{choose_nested, tag_nodes, Excluded, Facet, FacetNode, Selection};
use crate::core::config::{PanelId, PanelSide};
use crate::core::dates::date_text;
use crate::core::fit::{fit, fit_path, text_width};
use crate::core::folder::{not_label, FilterOption};
use crate::core::library::{section_of, visible_nodes, SidebarOutcome};
use crate::core::metadata::MetadataWorker;
use crate::core::overview::PAD;
use crate::core::paint::{Ink, Panel, TextStyle};
use crate::core::panels::{UiFocus, PANEL_TITLE_H};
use crate::core::popup::PopupOutcome;
use crate::core::shot::Setting;
use crate::core::tag_edit::TagChange;
use crate::core::tags::{tag_leaf, ColorLabel, UNTAGGED};
use crate::core::ui::{
    dropdown_origin, not_button, DipRect, TextKey, ToolbarIcon, TOOLBAR_HEIGHT_DIP,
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
const NUMBER_W: f32 = 38.0;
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

fn is_untagged(node: &FacetNode) -> bool {
    matches!(&node.facet, Facet::Tag(tag) if tag == UNTAGGED)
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
    /// Column the mouse is over (or keyboard-focused column).
    column: usize,
    /// Keyboard-focused row index within `self.column`.
    pub focused: Option<usize>,
    /// Last computed visible rows per column, used to keep keyboard focus scrolled into view.
    visible_rows: usize,
    /// Tags to be renamed, merged or deleted. `Some` while the panel is there for that.
    marked: Option<Vec<String>>,
    hovered: Option<BrowseHit>,
    bar_hovered: Option<BarHit>,
    /// Scroll offset (DIPs) when Browse is docked as a side panel in grids.
    panel_scroll: f32,
    /// Last rendered list height of the docked Browse side panel.
    panel_list_h: f32,
    /// Section indices (`0` = Tags, `1` = Dates, `2` = Camera) collapsed in docked Browse.
    panel_sections_folded: HashSet<usize>,
    /// Keyboard-focused row index in the docked Browse flat row list.
    panel_focused: Option<usize>,
}

impl BrowseState {
    pub fn close(&mut self) {
        self.open = false;
        self.nodes.clear();
        self.labels.clear();
        self.marked = None;
        self.hovered = None;
        self.focused = None;
        self.min_rows = 0;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum BrowseHit {
    /// Or "Done" while tags are being marked.
    Clear,
    EditTags,
    /// Whether images need all of the chosen tags.
    AllTags,
    /// Or merges them.
    RenameTags,
    DeleteTags,
    Node(Facet),
    /// The button at the end of its row.
    Exclude(Facet),
    Expander(Facet),
    Heading(&'static str),
    /// Collapsible top-level section header in docked Browse side panel (`0..3`).
    Section(usize),
}

/// What an entry does to the images that are shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mark {
    Off,
    Included,
    Excluded,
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
    ToggleRejected,
}

struct DockedBrowseLayout {
    card: DipRect,
    side: PanelSide,
    close: DipRect,
    clear: DipRect,
    edit: Option<DipRect>,
    all_tags: Option<DipRect>,
    buttons: Option<[DipRect; 2]>,
    list: DipRect,
    footer: DipRect,
}

#[derive(Debug, Clone, Copy)]
enum DockedBrowseRow<'a> {
    Section(usize, &'static str),
    Empty(&'static str),
    Heading(&'static str),
    Node(&'a FacetNode),
}

struct Layout {
    card: DipRect,
    clear: DipRect,
    /// The list of each column.
    lists: Vec<DipRect>,
    rows: usize,
    /// To the right of the heading of the tags.
    edit: Option<DipRect>,
    /// Beside it, with two or more tags.
    all_tags: Option<DipRect>,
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

/// Without the number at its end.
fn entry_part(row: DipRect) -> DipRect {
    DipRect::new(row.left, row.top, row.width() - NUMBER_W, row.height())
}

struct Chip {
    rect: DipRect,
    label: String,
    choice: Choice,
    is_excluded: bool,
}

struct ContextBar {
    rect: DipRect,
    title: (DipRect, String),
    chips: Vec<Chip>,
    /// "+2", if there is no room for all of them.
    more: Option<(DipRect, String)>,
    rejected: Option<(DipRect, String)>,
    clear: Option<DipRect>,
}

impl AppCore {
    /// Whether Browse is currently shown as a docked side panel (in Library or Folder Overview).
    pub fn is_browse_docked(&self) -> bool {
        self.overview.is_some() && self.is_panel_visible(PanelId::Browse)
    }

    /// Initializes expanded facets (newest year + parents of active choices) when Browse opens.
    fn init_browse_expansion(&mut self) {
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
        to_open.extend(chosen.tags.iter().chain(&chosen.not.tags).flat_map(|t| above(t)).map(Facet::Tag));
        to_open.extend(chosen.dates.iter().chain(&chosen.not.dates).flat_map(|d| above(d)).map(Facet::Date));
        for facet in to_open {
            self.browse.collapsed.remove(&facet);
            self.browse.expanded.insert(facet);
        }
    }

    /// Opens or closes Browse: docked side panel in grids, floating popover in single-image view.
    pub fn toggle_browse(&mut self, meta_worker: &MetadataWorker) {
        if self.overview.is_some() {
            let show = !self.is_panel_visible(PanelId::Browse);
            self.set_panel_shown(PanelId::Browse, show);
            if show {
                self.browse.marked = None;
                if self.library.is_none() {
                    self.prefetch_missing_folder_metadata(meta_worker);
                }
                self.refresh_browse();
                self.init_browse_expansion();
            } else {
                self.browse.marked = None;
                self.browse.hovered = None;
            }
            return;
        }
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
        self.init_browse_expansion();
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
        if self.overview.is_some() {
            self.set_panel_shown(PanelId::Browse, true);
        } else {
            self.browse.open = true;
        }
        self.browse.marked = Some(marked);
        self.browse.column = 0;
        self.refresh_browse();
    }

    /// Call after files were read or edited.
    pub(crate) fn refresh_tag_lists(&mut self) {
        self.refresh_tag_picker();
        self.refresh_browse();
        self.sync_properties();
    }

    /// Counts the tags of the folder and the colour labels again.
    pub(crate) fn refresh_browse(&mut self) {
        if !self.browse.open && !self.is_browse_docked() {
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
            let Facet::Label(n) = facet else { return false };
            let option = FilterOption::Label(*n);
            index.filter.is_checked(option) || index.filter.not.contains(&option)
        };
        self.browse.labels = labels.filter(|n| n.count > 0 || is_checked(&n.facet)).collect();
        if self.library.is_none() {
            self.browse.nodes = tag_nodes(read().map(|m| &m.tags), &self.chosen());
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
        let filter = &self.folder_index.filter;
        chosen.tags.extend(filter.tags.iter().cloned());
        chosen.not.tags.extend(filter.not_tags.iter().cloned());
        chosen.all_tags |= filter.all_tags;
        chosen
    }

    /// Whether anything is chosen in the panel.
    pub fn is_browse_active(&self) -> bool {
        self.folder_index.filter.has_tags_or_labels()
            || self.library.as_ref().is_some_and(|l| l.selection.is_narrowed())
    }

    fn browse_columns(&self) -> usize {
        if self.library.is_some() && self.browse.marked.is_none() { COLUMNS.len() } else { 1 }
    }

    /// Entries of a column whose parents are all expanded, below their headings.
    fn browse_rows(&self, column: usize) -> Vec<BrowseRow<'_>> {
        let labels: &[FacetNode] = if self.browse.marked.is_some() { &[] } else { &self.browse.labels };
        // First, as there are only a few.
        let is_editing = self.browse.marked.is_some();
        let own = labels.iter().chain(self.browse_nodes()).filter(|n| section_of(&n.facet) == column + 1);
        let own = own.filter(|n| !is_editing || !is_untagged(n));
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
        let has_tags = tags.iter().any(|n| !is_untagged(n));
        let edit = DipRect::new(x + PAD + column_w - 44.0, top + HEAD_H - 21.0, 44.0, 18.0);
        Layout {
            card,
            edit: (has_tags && !is_editing).then_some(edit),
            all_tags: (self.chosen().tags.len() > 1 && !is_editing)
                .then(|| DipRect::new(edit.left - 88.0, edit.top, 82.0, edit.height())),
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
        if layout.all_tags.is_some_and(|r| r.contains(x, y)) {
            return Some(BrowseHit::AllTags);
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
        let row = layout.row(column, slot);
        let on_arrow = x < check_left(row, node.depth) - 2.0;
        Some(if node.has_children && on_arrow {
            BrowseHit::Expander(node.facet.clone())
        } else if self.browse.marked.is_none() && not_button(entry_part(row)).contains(x, y) {
            BrowseHit::Exclude(node.facet.clone())
        } else {
            BrowseHit::Node(node.facet.clone())
        })
    }

    /// Updates what the mouse points at; `true` to redraw.
    pub fn browse_hover(&mut self, w: f32, h: f32, x: f32, y: f32) -> bool {
        let layout = self.browse_layout(w, h);
        self.browse.min_rows = layout.rows;
        self.browse.visible_rows = layout.rows;
        if let Some(column) = layout.lists.iter().position(|list| x < list.right + PAD * 0.5) {
            self.browse.column = column;
        }
        let hit = self.browse_hit(w, h, x, y);
        std::mem::replace(&mut self.browse.hovered, hit.clone()) != hit
    }

    /// Scrolls the column below the mouse.
    pub fn browse_scroll(&mut self, w: f32, h: f32, rows: isize) {
        let visible = self.browse_layout(w, h).rows;
        self.browse.visible_rows = visible;
        let column = self.browse.column.min(self.browse_columns() - 1);
        let max = self.browse_rows(column).len().saturating_sub(visible);
        let first = self.browse_first_row(column, visible);
        self.browse.first_rows[column] = first.saturating_add_signed(rows).min(max);
    }

    fn browse_reveal_focused(&mut self, column: usize, row: usize) {
        let visible = self.browse.visible_rows.max(MIN_ROWS);
        let total = self.browse_rows(column).len();
        let max = total.saturating_sub(visible);
        let mut first = self.browse.first_rows[column].min(max);
        if row < first {
            first = row;
        } else if row >= first + visible {
            first = row + 1 - visible;
        }
        self.browse.first_rows[column] = first.min(max);
    }

    pub fn browse_key(&mut self, key: &TextKey) -> PopupOutcome {
        let cols = self.browse_columns();
        let col = self.browse.column.min(cols.saturating_sub(1));
        self.browse.column = col;
        let len = self.browse_rows(col).len();
        match key {
            TextKey::Escape => {
                if self.browse.marked.take().is_none() {
                    self.browse.close();
                }
            }
            TextKey::Down => {
                if len > 0 {
                    let next = self.browse.focused.map_or(0, |i| (i + 1).min(len - 1));
                    self.browse.focused = Some(next);
                    self.browse_reveal_focused(col, next);
                }
            }
            TextKey::Up => {
                if len > 0 {
                    let next = self.browse.focused.map_or(0, |i| i.saturating_sub(1));
                    self.browse.focused = Some(next);
                    self.browse_reveal_focused(col, next);
                }
            }
            TextKey::Home => {
                if len > 0 {
                    self.browse.focused = Some(0);
                    self.browse_reveal_focused(col, 0);
                }
            }
            TextKey::End => {
                if len > 0 {
                    self.browse.focused = Some(len - 1);
                    self.browse_reveal_focused(col, len - 1);
                }
            }
            TextKey::Left if cols > 1 => {
                let next_col = col.saturating_sub(1);
                self.browse.column = next_col;
                let next_len = self.browse_rows(next_col).len();
                let next_row = self.browse.focused.unwrap_or(0).min(next_len.saturating_sub(1));
                self.browse.focused = (next_len > 0).then_some(next_row);
                if next_len > 0 {
                    self.browse_reveal_focused(next_col, next_row);
                }
            }
            TextKey::Right if cols > 1 => {
                let next_col = (col + 1).min(cols - 1);
                self.browse.column = next_col;
                let next_len = self.browse_rows(next_col).len();
                let next_row = self.browse.focused.unwrap_or(0).min(next_len.saturating_sub(1));
                self.browse.focused = (next_len > 0).then_some(next_row);
                if next_len > 0 {
                    self.browse_reveal_focused(next_col, next_row);
                }
            }
            TextKey::Enter => {
                if let Some(idx) = self.browse.focused {
                    enum Target { Node(Facet), Heading(&'static str) }
                    let target = self.browse_rows(col).get(idx).map(|r| match r {
                        BrowseRow::Node(n) => Target::Node(n.facet.clone()),
                        BrowseRow::Heading(h) => Target::Heading(h),
                    });
                    match target {
                        Some(Target::Node(facet)) => return self.choose(&facet, false),
                        Some(Target::Heading(heading)) => {
                            if !self.browse.folded.remove(heading) {
                                self.browse.folded.insert(heading);
                            }
                            let new_len = self.browse_rows(col).len();
                            self.browse.focused = (new_len > 0).then_some(idx.min(new_len - 1));
                        }
                        None => {}
                    }
                }
            }
            TextKey::Delete => return self.exclude_focused_in_browse(col),
            TextKey::Insert(s) if s == "-" => return self.exclude_focused_in_browse(col),
            _ => {}
        }
        PopupOutcome::Redraw
    }

    fn exclude_focused_in_browse(&mut self, col: usize) -> PopupOutcome {
        let Some(idx) = self.browse.focused else { return PopupOutcome::Redraw };
        let facet = match self.browse_rows(col).get(idx) {
            Some(BrowseRow::Node(n)) => n.facet.clone(),
            _ => return PopupOutcome::Redraw,
        };
        if self.browse.marked.is_some() {
            return PopupOutcome::Redraw;
        }
        self.choose(&facet, true)
    }

    pub fn browse_click(&mut self, w: f32, h: f32, x: f32, y: f32) -> PopupOutcome {
        let layout = self.browse_layout(w, h);
        self.browse.min_rows = layout.rows;
        self.browse.visible_rows = layout.rows;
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
                self.folder_index.filter.clear_tags_and_labels();
                self.clear_library_choices();
                self.refresh_browse();
                PopupOutcome::RebuildFilter
            }
            Some(BrowseHit::AllTags) => {
                if self.change_selection(|selection| selection.all_tags = !selection.all_tags) {
                    return PopupOutcome::Redraw;
                }
                let filter = &mut self.folder_index.filter;
                filter.all_tags = !filter.all_tags;
                self.refresh_browse();
                PopupOutcome::RebuildFilter
            }
            Some(BrowseHit::Node(facet)) => self.choose(&facet, false),
            Some(BrowseHit::Exclude(facet)) => self.choose(&facet, true),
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
            Some(BrowseHit::Section(_)) => PopupOutcome::Redraw,
            None => {
                if !self.browse_layout(w, h).card.contains(x, y) {
                    self.browse.close();
                }
                PopupOutcome::Redraw
            }
        }
    }

    /// See `AppCore::exclude_at`.
    pub(crate) fn exclude_in_browse(&mut self, w: f32, h: f32, x: f32, y: f32) -> bool {
        if self.browse.marked.is_some()
            || self.album_popup.is_some()
            || self.rename.is_none() == false
            || self.export.is_some()
            || self.import.is_some()
        {
            return false;
        }
        if self.is_browse_docked() {
            if let Some(BrowseHit::Node(facet) | BrowseHit::Exclude(facet)) =
                self.browse_docked_hit(w, h, x, y)
            {
                self.choose(&facet, true);
                return true;
            }
            return false;
        }
        if !self.browse.open {
            return false;
        }
        match self.browse_hit(w, h, x, y) {
            Some(BrowseHit::Node(facet) | BrowseHit::Exclude(facet)) => {
                self.browse.min_rows = self.browse_layout(w, h).rows;
                self.choose(&facet, true);
                true
            }
            _ => false,
        }
    }

    /// Includes or excludes a tag, date, camera and so on, or takes that back.
    fn choose(&mut self, facet: &Facet, exclude: bool) -> PopupOutcome {
        if let (Some(marked), Facet::Tag(tag)) = (&mut self.browse.marked, facet) {
            choose_nested(marked, &mut Vec::new(), tag, false);
            return PopupOutcome::Redraw;
        }
        if let Facet::Label(n) = facet {
            self.folder_index.filter.choose(FilterOption::Label(*n), exclude);
            self.refresh_browse();
            return PopupOutcome::RebuildFilter;
        }
        if self.change_selection(|s| if exclude { s.exclude(facet) } else { s.toggle(facet) }) {
            return PopupOutcome::Redraw;
        }
        if let Facet::Tag(tag) = facet {
            self.folder_index.filter.choose_tag(tag, exclude);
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
        if let Some(r) = layout.all_tags {
            let hovered = is_hovered(BrowseHit::AllTags);
            let all = self.chosen().all_tags;
            p.pill(r, all, hovered);
            let ink = if all || hovered { Ink::Text } else { Ink::Muted };
            p.text(r, if all { "All of these" } else { "Any of these" }, TextStyle::SmallCenter, ink);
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
                let is_focused =
                    column == self.browse.column && self.browse.focused == Some(first + slot);
                match row {
                    BrowseRow::Heading(heading) => {
                        self.browse_heading(&mut p, r, heading, is_focused);
                    }
                    BrowseRow::Node(node) => {
                        let filter = &self.folder_index.filter;
                        let state = match &node.facet {
                            Facet::Label(n) if filter.is_checked(FilterOption::Label(*n)) => Mark::Included,
                            Facet::Label(n) if filter.not.contains(&FilterOption::Label(*n)) => Mark::Excluded,
                            facet if chosen.contains(facet) => Mark::Included,
                            facet if chosen.excludes(facet) => Mark::Excluded,
                            _ => Mark::Off,
                        };
                        self.browse_entry(
                            &mut p,
                            r,
                            node,
                            state,
                            self.is_expanded(&node.facet, few_tags),
                            is_focused,
                        );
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
        let unknown = self.library.as_ref().map_or(0, |l| l.unknown);
        let hint = match &self.browse.hovered {
            _ if marked.is_some() => "A tag includes all tags below it".to_string(),
            Some(BrowseHit::AllTags) => "Click to choose between any and all of the tags".to_string(),
            Some(BrowseHit::Node(facet) | BrowseHit::Exclude(facet)) if !chosen.excludes(facet) => {
                format!("{} or \u{201c}not\u{201d} excludes it", self.config.exclude_click.label())
            }
            _ if unknown == 1 => "1 file that can't be read is left out".to_string(),
            _ if unknown > 1 => format!("{unknown} files that can't be read are left out"),
            _ if self.library.is_some() => {
                "Several of one kind add up; every other kind narrows down further".to_string()
            }
            _ => "For dates and camera data, open the library".to_string(),
        };
        p.footer(layout.footer, hint);
        p
    }

    fn browse_heading(&self, p: &mut Panel, r: DipRect, heading: &'static str, is_focused: bool) {
        let is_hovered = self.browse.hovered == Some(BrowseHit::Heading(heading));
        if is_hovered || is_focused {
            let fill = is_hovered.then_some(Ink::Hover);
            let stroke = is_focused.then_some((Ink::AccentBorder, 1.25));
            p.boxed(DipRect::new(r.left, r.top + 1.0, r.width(), ROW_H - 2.0), 5.0, fill, stroke);
        }
        let arrow = if self.browse.folded.contains(heading) { "▸" } else { "▾" };
        let ink = if is_hovered || is_focused { Ink::Text } else { Ink::Muted };
        p.text(DipRect::new(r.left + 2.0, r.top, 14.0, ROW_H), arrow, TextStyle::SmallCenter, ink);
        let text = DipRect::new(check_left(r, 0), r.top, r.width() - 18.0, ROW_H);
        p.text(text, heading, TextStyle::Small, Ink::Text);
    }

    fn browse_entry(
        &self,
        p: &mut Panel,
        r: DipRect,
        node: &FacetNode,
        mark: Mark,
        is_expanded: bool,
        is_focused: bool,
    ) {
        let hovered = &self.browse.hovered;
        let on_button = *hovered == Some(BrowseHit::Exclude(node.facet.clone()));
        let is_hovered = on_button || *hovered == Some(BrowseHit::Node(node.facet.clone()));
        if is_hovered || is_focused {
            let fill = is_hovered.then_some(Ink::Hover);
            let stroke = is_focused.then_some((Ink::AccentBorder, 1.25));
            p.boxed(DipRect::new(r.left, r.top + 1.0, r.width(), ROW_H - 2.0), 5.0, fill, stroke);
        }
        let left = check_left(r, node.depth);
        if node.has_children {
            let arrow = if is_expanded { "▾" } else { "▸" };
            let on_arrow = *hovered == Some(BrowseHit::Expander(node.facet.clone()));
            let ink = if on_arrow { Ink::Text } else { Ink::Muted };
            p.text(DipRect::new(left - 16.0, r.top, 14.0, ROW_H), arrow, TextStyle::SmallCenter, ink);
        }
        let check = DipRect::new(left, r.top + 5.0, 14.0, 14.0);
        match mark {
            Mark::Excluded => p.crossed_box(check),
            _ => p.checkbox(check, mark == Mark::Included),
        }
        let left = left + 21.0;
        let has_button = is_hovered && self.browse.marked.is_none();
        let entry = entry_part(r);
        let right = if has_button { not_button(entry).left - 2.0 } else { entry.right };
        let label = fit(&node.label, TextStyle::Small, right - left, self.config.long_names);
        if mark == Mark::Excluded {
            p.strike(DipRect::new(left, r.top, text_width(&label, TextStyle::Small), ROW_H));
        }
        let ink = if mark == Mark::Included || is_hovered { Ink::Text } else { Ink::Muted };
        p.text(DipRect::new(left, r.top, right - left, ROW_H), label, TextStyle::Small, ink);
        if has_button {
            p.not_button(entry, on_button);
        }
        let number = DipRect::new(entry.right, r.top, NUMBER_W, ROW_H);
        p.text(number, node.count.to_string(), TextStyle::SmallCenter, Ink::Dim);
    }

    // ------------------------------------------------------------------------
    // Docked Browse side panel (Library & Folder Overview)
    // ------------------------------------------------------------------------

    fn browse_docked_layout(&self, client_w_dip: f32, client_h_dip: f32) -> Option<DockedBrowseLayout> {
        if !self.is_browse_docked() {
            return None;
        }
        let docked = self.panel_layout(client_w_dip, client_h_dip).get(PanelId::Browse)?.clone();
        let r = docked.rect;
        let is_editing = self.browse.marked.is_some();
        let tags = self.library.as_ref().map_or(&self.browse.nodes, |l| &l.all_tags);
        let has_tags = tags.iter().any(|n| !is_untagged(n));
        let show_all_tags = self.chosen().tags.len() > 1 && !is_editing;
        let show_sub_bar = is_editing || has_tags || show_all_tags;
        let clear_w = 50.0;
        let clear = DipRect::new(docked.close_rect.left - clear_w - 4.0, r.top + 7.0, clear_w, 22.0);
        let sub_top = r.top + PANEL_TITLE_H;
        let sub_h = if show_sub_bar { 28.0 } else { 0.0 };
        let edit = (has_tags && !is_editing).then(|| DipRect::new(r.right - 52.0, sub_top + 4.0, 44.0, 20.0));
        let all_tags = show_all_tags.then(|| {
            let right = edit.map_or(r.right - 8.0, |e| e.left - 6.0);
            let w = (right - (r.left + 8.0)).min(84.0).max(40.0);
            DipRect::new(r.left + 8.0, sub_top + 4.0, w, 20.0)
        });
        let buttons = is_editing.then(|| {
            let bw = ((r.width() - 22.0) * 0.5).max(30.0);
            [
                DipRect::new(r.left + 8.0, sub_top + 2.0, bw, 24.0),
                DipRect::new(r.left + 14.0 + bw, sub_top + 2.0, bw, 24.0),
            ]
        });
        let foot_h = 24.0;
        let list_top = sub_top + sub_h;
        let list_h = (r.bottom - foot_h - list_top).max(0.0);
        let list = DipRect::new(r.left + 6.0, list_top, (r.width() - 12.0).max(20.0), list_h);
        let footer = DipRect::new(r.left + 10.0, r.bottom - foot_h, (r.width() - 20.0).max(20.0), foot_h);
        Some(DockedBrowseLayout {
            card: r,
            side: docked.side,
            close: docked.close_rect,
            clear,
            edit,
            all_tags,
            buttons,
            list,
            footer,
        })
    }

    pub(crate) fn is_browse_title_button(&self, w: f32, h: f32, x: f32, y: f32) -> bool {
        self.browse_docked_layout(w, h)
            .is_some_and(|l| l.clear.contains(x, y))
    }

    pub fn is_over_browse_panel(&self, w: f32, h: f32, x: f32, y: f32) -> bool {
        self.browse_docked_layout(w, h).is_some_and(|l| l.card.contains(x, y))
    }

    fn browse_docked_rows(&self) -> Vec<DockedBrowseRow<'_>> {
        let cols = self.browse_columns();
        let mut out = Vec::new();
        for col in 0..cols {
            let (caption, empty) = COLUMNS[col];
            out.push(DockedBrowseRow::Section(col, caption));
            if self.browse.panel_sections_folded.contains(&col) {
                continue;
            }
            let rows = self.browse_rows(col);
            if rows.is_empty() {
                out.push(DockedBrowseRow::Empty(empty));
            } else {
                for row in rows {
                    match row {
                        BrowseRow::Heading(h) => out.push(DockedBrowseRow::Heading(h)),
                        BrowseRow::Node(n) => out.push(DockedBrowseRow::Node(n)),
                    }
                }
            }
        }
        out
    }

    fn browse_docked_scroll_clamped(&self, layout: &DockedBrowseLayout, row_count: usize) -> f32 {
        let max = (row_count as f32 * ROW_H + 8.0 - layout.list.height()).max(0.0);
        self.browse.panel_scroll.clamp(0.0, max)
    }

    fn browse_docked_hit(&self, w: f32, h: f32, x: f32, y: f32) -> Option<BrowseHit> {
        let layout = self.browse_docked_layout(w, h)?;
        if !layout.card.contains(x, y) {
            return None;
        }
        if layout.clear.contains(x, y) {
            return Some(BrowseHit::Clear);
        }
        if layout.edit.is_some_and(|r| r.contains(x, y)) {
            return Some(BrowseHit::EditTags);
        }
        if layout.all_tags.is_some_and(|r| r.contains(x, y)) {
            return Some(BrowseHit::AllTags);
        }
        if let Some([rename, delete]) = layout.buttons {
            if rename.contains(x, y) {
                return Some(BrowseHit::RenameTags);
            }
            if delete.contains(x, y) {
                return Some(BrowseHit::DeleteTags);
            }
        }
        if !layout.list.contains(x, y) {
            return None;
        }
        let rows = self.browse_docked_rows();
        let scroll = self.browse_docked_scroll_clamped(&layout, rows.len());
        let idx = ((y - layout.list.top + scroll) / ROW_H).floor() as usize;
        let row_rect = DipRect::new(
            layout.list.left,
            layout.list.top + idx as f32 * ROW_H - scroll,
            layout.list.width(),
            ROW_H,
        );
        match *rows.get(idx)? {
            DockedBrowseRow::Section(col, _) => Some(BrowseHit::Section(col)),
            DockedBrowseRow::Empty(_) => None,
            DockedBrowseRow::Heading(heading) => Some(BrowseHit::Heading(heading)),
            DockedBrowseRow::Node(node) => {
                let on_arrow = x < check_left(row_rect, node.depth) - 2.0;
                Some(if node.has_children && on_arrow {
                    BrowseHit::Expander(node.facet.clone())
                } else if self.browse.marked.is_none() && not_button(entry_part(row_rect)).contains(x, y) {
                    BrowseHit::Exclude(node.facet.clone())
                } else {
                    BrowseHit::Node(node.facet.clone())
                })
            }
        }
    }

    pub fn browse_docked_hover(&mut self, w: f32, h: f32, x: f32, y: f32) -> bool {
        if !self.is_browse_docked() {
            return false;
        }
        let hit = self.browse_docked_hit(w, h, x, y);
        std::mem::replace(&mut self.browse.hovered, hit.clone()) != hit
    }

    pub fn browse_docked_scroll(&mut self, w: f32, h: f32, lines: f32) -> bool {
        let Some(layout) = self.browse_docked_layout(w, h) else {
            return false;
        };
        let count = self.browse_docked_rows().len();
        self.browse.panel_list_h = layout.list.height();
        let max = (count as f32 * ROW_H + 8.0 - layout.list.height()).max(0.0);
        let before = self.browse.panel_scroll;
        self.browse.panel_scroll = (self.browse.panel_scroll + lines * ROW_H).clamp(0.0, max);
        (self.browse.panel_scroll - before).abs() > 0.1
    }

    pub fn browse_docked_click(&mut self, w: f32, h: f32, x: f32, y: f32) -> Option<PopupOutcome> {
        let layout = self.browse_docked_layout(w, h)?;
        if !layout.card.contains(x, y) {
            return None;
        }
        self.panels.focus = UiFocus::Panel(PanelId::Browse);
        let outcome = match self.browse_docked_hit(w, h, x, y) {
            Some(BrowseHit::Clear) if self.browse.marked.is_some() => {
                self.browse.marked = None;
                PopupOutcome::Redraw
            }
            Some(BrowseHit::Clear) => {
                self.folder_index.filter.clear_tags_and_labels();
                self.clear_library_choices();
                self.refresh_browse();
                PopupOutcome::RebuildFilter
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
            Some(BrowseHit::AllTags) => {
                if self.change_selection(|selection| selection.all_tags = !selection.all_tags) {
                    PopupOutcome::Redraw
                } else {
                    let filter = &mut self.folder_index.filter;
                    filter.all_tags = !filter.all_tags;
                    self.refresh_browse();
                    PopupOutcome::RebuildFilter
                }
            }
            Some(BrowseHit::Node(facet)) => self.choose(&facet, false),
            Some(BrowseHit::Exclude(facet)) => self.choose(&facet, true),
            Some(BrowseHit::Expander(facet)) => {
                if self.is_expanded(&facet, self.has_few_tags()) {
                    self.browse.expanded.remove(&facet);
                    self.browse.collapsed.insert(facet);
                } else {
                    self.browse.collapsed.remove(&facet);
                    self.browse.expanded.insert(facet);
                }
                self.browse_docked_scroll(w, h, 0.0);
                PopupOutcome::Redraw
            }
            Some(BrowseHit::Heading(heading)) => {
                if !self.browse.folded.remove(heading) {
                    self.browse.folded.insert(heading);
                }
                self.browse_docked_scroll(w, h, 0.0);
                PopupOutcome::Redraw
            }
            Some(BrowseHit::Section(col)) => {
                if !self.browse.panel_sections_folded.remove(&col) {
                    self.browse.panel_sections_folded.insert(col);
                }
                self.browse_docked_scroll(w, h, 0.0);
                PopupOutcome::Redraw
            }
            None => PopupOutcome::Redraw,
        };
        Some(outcome)
    }

    /// Keyboard navigation while the docked Browse panel has focus.
    pub fn browse_docked_key(&mut self, key: &TextKey, w: f32, h: f32) -> PopupOutcome {
        let Some(layout) = self.browse_docked_layout(w, h) else {
            self.panels.focus = UiFocus::Grid;
            return PopupOutcome::Redraw;
        };
        let actionable: Vec<usize> = self
            .browse_docked_rows()
            .into_iter()
            .enumerate()
            .filter_map(|(i, row)| match row {
                DockedBrowseRow::Empty(_) => None,
                _ => Some(i),
            })
            .collect();
        let total = self.browse_docked_rows().len();
        let reveal = |browse: &mut BrowseState, idx: usize| {
            browse.panel_list_h = layout.list.height();
            let top = idx as f32 * ROW_H;
            let bottom = top + ROW_H;
            let max = (total as f32 * ROW_H + 8.0 - layout.list.height()).max(0.0);
            if top < browse.panel_scroll {
                browse.panel_scroll = top.clamp(0.0, max);
            } else if bottom > browse.panel_scroll + layout.list.height() {
                browse.panel_scroll = (bottom - layout.list.height()).clamp(0.0, max);
            }
        };
        match key {
            TextKey::Escape => {
                if self.browse.marked.take().is_none() {
                    self.panels.focus = UiFocus::Grid;
                }
            }
            TextKey::Down | TextKey::Up | TextKey::Home | TextKey::End => {
                if actionable.is_empty() {
                    self.browse.panel_focused = None;
                    return PopupOutcome::Redraw;
                }
                let cur = self
                    .browse
                    .panel_focused
                    .and_then(|r| actionable.iter().position(|&i| i == r));
                let next = match key {
                    TextKey::Home => actionable[0],
                    TextKey::End => actionable[actionable.len() - 1],
                    TextKey::Down => match cur {
                        Some(p) => actionable[(p + 1).min(actionable.len() - 1)],
                        None => actionable[0],
                    },
                    TextKey::Up => match cur {
                        Some(p) => actionable[p.saturating_sub(1)],
                        None => actionable[0],
                    },
                    _ => unreachable!(),
                };
                self.browse.panel_focused = Some(next);
                reveal(&mut self.browse, next);
            }
            TextKey::Enter => {
                if let Some(idx) = self.browse.panel_focused {
                    enum Target {
                        Section(usize),
                        Heading(&'static str),
                        Node(Facet),
                    }
                    let target = self.browse_docked_rows().get(idx).and_then(|r| match r {
                        DockedBrowseRow::Section(c, _) => Some(Target::Section(*c)),
                        DockedBrowseRow::Heading(h) => Some(Target::Heading(h)),
                        DockedBrowseRow::Node(n) => Some(Target::Node(n.facet.clone())),
                        DockedBrowseRow::Empty(_) => None,
                    });
                    match target {
                        Some(Target::Section(c)) => {
                            if !self.browse.panel_sections_folded.remove(&c) {
                                self.browse.panel_sections_folded.insert(c);
                            }
                        }
                        Some(Target::Heading(h)) => {
                            if !self.browse.folded.remove(h) {
                                self.browse.folded.insert(h);
                            }
                        }
                        Some(Target::Node(facet)) => return self.choose(&facet, false),
                        None => {}
                    }
                }
            }
            TextKey::Delete => {
                if let Some(idx) = self.browse.panel_focused
                    && self.browse.marked.is_none()
                {
                    let facet = match self.browse_docked_rows().get(idx) {
                        Some(DockedBrowseRow::Node(n)) => Some(n.facet.clone()),
                        _ => None,
                    };
                    if let Some(facet) = facet {
                        return self.choose(&facet, true);
                    }
                }
            }
            TextKey::Insert(s) if s == "-" => {
                if let Some(idx) = self.browse.panel_focused
                    && self.browse.marked.is_none()
                {
                    let facet = match self.browse_docked_rows().get(idx) {
                        Some(DockedBrowseRow::Node(n)) => Some(n.facet.clone()),
                        _ => None,
                    };
                    if let Some(facet) = facet {
                        return self.choose(&facet, true);
                    }
                }
            }
            _ => {}
        }
        PopupOutcome::Redraw
    }

    pub fn browse_docked_panel(&self, client_w_dip: f32, client_h_dip: f32) -> Option<Panel> {
        let layout = self.browse_docked_layout(client_w_dip, client_h_dip)?;
        let focused_panel = self.panels.focus == UiFocus::Panel(PanelId::Browse);
        let mut p = Panel { card: layout.card, shapes: Vec::with_capacity(140) };
        p.boxed(layout.card, 0.0, Some(Ink::Card), None);
        let is_hovered = |hit: BrowseHit| self.browse.hovered == Some(hit);
        let marked = self.browse.marked.as_ref();
        let chosen = match marked {
            Some(tags) => Selection { tags: tags.clone(), ..Default::default() },
            None => self.chosen(),
        };
        let few_tags = self.has_few_tags();
        let rows = self.browse_docked_rows();
        let scroll = self.browse_docked_scroll_clamped(&layout, rows.len());
        for (idx, row) in rows.iter().enumerate() {
            let r = DipRect::new(
                layout.list.left,
                layout.list.top + idx as f32 * ROW_H - scroll,
                layout.list.width(),
                ROW_H,
            );
            if r.bottom < layout.list.top || r.top > layout.list.bottom {
                continue;
            }
            let is_focused = focused_panel && self.browse.panel_focused == Some(idx);
            match row {
                DockedBrowseRow::Section(col, caption) => {
                    let hovered = is_hovered(BrowseHit::Section(*col));
                    if hovered || is_focused {
                        let fill = hovered.then_some(Ink::Hover);
                        let stroke = is_focused.then_some((Ink::AccentBorder, 1.0));
                        p.boxed(DipRect::new(r.left, r.top + 1.0, r.width(), ROW_H - 2.0), 4.0, fill, stroke);
                    }
                    let arrow = if self.browse.panel_sections_folded.contains(col) { "▸" } else { "▾" };
                    p.text(DipRect::new(r.left + 2.0, r.top, 14.0, ROW_H), arrow, TextStyle::SmallCenter, Ink::Muted);
                    p.text(DipRect::new(r.left + 16.0, r.top, r.width() - 20.0, ROW_H), *caption, TextStyle::Small, Ink::Dim);
                }
                DockedBrowseRow::Empty(msg) => {
                    p.text(DipRect::new(r.left + 16.0, r.top, r.width() - 20.0, ROW_H), *msg, TextStyle::Small, Ink::Dim);
                }
                DockedBrowseRow::Heading(heading) => {
                    self.browse_heading(&mut p, r, heading, is_focused);
                }
                DockedBrowseRow::Node(node) => {
                    let filter = &self.folder_index.filter;
                    let state = match &node.facet {
                        Facet::Label(n) if filter.is_checked(FilterOption::Label(*n)) => Mark::Included,
                        Facet::Label(n) if filter.not.contains(&FilterOption::Label(*n)) => Mark::Excluded,
                        facet if chosen.contains(facet) => Mark::Included,
                        facet if chosen.excludes(facet) => Mark::Excluded,
                        _ => Mark::Off,
                    };
                    self.browse_entry(
                        &mut p,
                        r,
                        node,
                        state,
                        self.is_expanded(&node.facet, few_tags),
                        is_focused,
                    );
                }
            }
        }
        // Scrollbar inside list
        let content_h = rows.len() as f32 * ROW_H + 8.0;
        if content_h > layout.list.height() && layout.list.height() > 20.0 {
            let max_s = (content_h - layout.list.height()).max(1.0);
            let share = (layout.list.height() / content_h).clamp(0.1, 1.0);
            let thumb_h = (layout.list.height() * share).max(20.0);
            let part = (scroll / max_s).clamp(0.0, 1.0);
            let ty = layout.list.top + (layout.list.height() - thumb_h) * part;
            p.boxed(DipRect::new(layout.card.right - 5.0, ty, 3.0, thumb_h), 1.5, Some(Ink::Border), None);
        }
        // Cover scrolled rows under title & sub-header & footer
        let head_h = layout.list.top - layout.card.top;
        p.boxed(DipRect::new(layout.card.left, layout.card.top, layout.card.width(), head_h), 0.0, Some(Ink::Card), None);
        let title_left = layout.card.left + 12.0;
        let title_w = (layout.clear.left - title_left - 6.0).max(20.0);
        let place = self.library.as_ref().and_then(|l| {
            let folder = l.selection.folder.as_ref().map(|f| folder_name(f));
            folder.or_else(|| l.selection.album.clone())
        });
        let title_text = match place {
            _ if marked.is_some() => "Edit tags".to_string(),
            Some(place) => format!("Browse: {place}"),
            None => "Browse".to_string(),
        };
        p.text(
            DipRect::new(title_left, layout.card.top + 6.0, title_w, 24.0),
            fit(&title_text, TextStyle::Title, title_w, self.config.long_names),
            TextStyle::Title,
            Ink::Text,
        );
        if marked.is_some() {
            p.pill(layout.clear, false, is_hovered(BrowseHit::Clear));
            p.text(layout.clear, "Done", TextStyle::SmallCenter, Ink::Text);
        } else {
            p.clear_button(layout.clear, self.is_browse_active(), is_hovered(BrowseHit::Clear));
        }
        let close_hov = self.panels.close_hovered == Some(PanelId::Browse);
        if close_hov {
            p.boxed(layout.close, 4.0, Some(Ink::Hover), None);
        }
        p.text(layout.close, "✕", TextStyle::SmallCenter, if close_hov { Ink::Text } else { Ink::Muted });
        if let Some(r) = layout.edit {
            let hovered = is_hovered(BrowseHit::EditTags);
            p.pill(r, false, hovered);
            p.text(r, "Edit", TextStyle::SmallCenter, if hovered { Ink::Text } else { Ink::Muted });
        }
        if let Some(r) = layout.all_tags {
            let hovered = is_hovered(BrowseHit::AllTags);
            let all = self.chosen().all_tags;
            p.pill(r, all, hovered);
            let ink = if all || hovered { Ink::Text } else { Ink::Muted };
            p.text(r, if all { "All of these" } else { "Any of these" }, TextStyle::SmallCenter, ink);
        }
        if let (Some([rename, delete]), Some(marked)) = (layout.buttons, marked) {
            let label = if marked.len() > 1 { "Merge…" } else { "Rename…" };
            for (r, label, hit) in [
                (rename, label, BrowseHit::RenameTags),
                (delete, "Delete…", BrowseHit::DeleteTags),
            ] {
                let is_on = !marked.is_empty();
                p.pill(r, false, is_on && is_hovered(hit));
                p.text(r, label, TextStyle::SmallCenter, if is_on { Ink::Text } else { Ink::Dim });
            }
        }
        p.boxed(
            DipRect::new(layout.card.left, layout.list.bottom, layout.card.width(), layout.card.bottom - layout.list.bottom),
            0.0,
            Some(Ink::Card),
            None,
        );
        let unknown = self.library.as_ref().map_or(0, |l| l.unknown);
        let hint = match &self.browse.hovered {
            _ if marked.is_some() => "Mark tags to rename, merge, or delete".to_string(),
            Some(BrowseHit::Node(facet) | BrowseHit::Exclude(facet)) if !chosen.excludes(facet) => {
                format!("{} or “not” excludes", self.config.exclude_click.label())
            }
            _ if unknown == 1 => "1 unreadable file left out".to_string(),
            _ if unknown > 1 => format!("{unknown} unreadable files left out"),
            _ => format!("{} excludes", self.config.exclude_click.label()),
        };
        p.text(
            layout.footer,
            fit(&hint, TextStyle::Small, layout.footer.width(), self.config.long_names),
            TextStyle::Small,
            Ink::Dim,
        );
        let edge_x = match layout.side {
            PanelSide::Left => layout.card.right - 1.0,
            PanelSide::Right => layout.card.left,
        };
        p.boxed(DipRect::new(edge_x, layout.card.top, 1.0, layout.card.height()), 0.0, Some(Ink::Border), None);
        if focused_panel {
            p.boxed(DipRect::new(layout.card.left, layout.card.top, layout.card.width(), 2.0), 0.0, Some(Ink::AccentBorder), None);
        }
        Some(p)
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

    /// What narrows down the images, and whether it is excluded.
    fn choices(&self) -> Vec<(String, Choice, bool)> {
        let chosen = self.chosen();
        let Selection { folder: _, album: _, without, tags, dates, cameras, lenses, ranges, all_tags, not } = chosen;
        let filter = &self.folder_index.filter;
        let mut out: Vec<(String, Choice, bool)> = Vec::new();
        out.extend(without.into_iter().map(|w| (without_label(&w), Choice::Facet(Facet::Without(w)), true)));
        let mut add = |entries: Excluded, options: Vec<FilterOption>, excluded: bool| {
            let Excluded { tags, dates, cameras, lenses, ranges } = entries;
            let facets = dates.into_iter().map(|d| (date_text(&d), Facet::Date(d)));
            let facets = facets.chain(cameras.into_iter().map(|c| (c.clone(), Facet::Camera(c))));
            let facets = facets.chain(lenses.into_iter().map(|l| (l.clone(), Facet::Lens(l))));
            let facets = facets.chain(ranges.into_iter().map(|r| (r.label(), Facet::Range(r))));
            // "+ Family": this one as well.
            let is_and = |i: usize| all_tags && !excluded && i > 0;
            let tag = |(i, t): (usize, String)| {
                (format!("{}{}", if is_and(i) { "+ " } else { "" }, tag_leaf(&t)), Facet::Tag(t))
            };
            let facets = facets.chain(tags.into_iter().enumerate().map(tag));
            let options = options.into_iter().map(|option| {
                let label = match option {
                    FilterOption::ModernFiles => "WebP, JXL, AVIF, HEIC",
                    FilterOption::OtherFiles => "Other file types",
                    _ => option.label(),
                };
                (label.to_string(), Choice::Option(option))
            });
            let all = facets.map(|(label, facet)| (label, Choice::Facet(facet))).chain(options);
            out.extend(all.map(|(label, choice)| {
                (if excluded { not_label(&label) } else { label }, choice, excluded)
            }));
        };
        add(Excluded { tags, dates, cameras, lenses, ranges }, filter.options().collect(), false);
        add(not, filter.not.clone(), true);
        if let Some(view) = &self.folder_index.duplicates {
            let label = if view.similar { "Similar images" } else { "Identical files" };
            out.push((label.to_string(), Choice::Duplicates, false));
        }
        out
    }

    fn context_bar(&self, client_w_dip: f32, client_h_dip: f32) -> Option<ContextBar> {
        const CHIP_H: f32 = 22.0;
        const GAP: f32 = 6.0;
        const CLEAR_W: f32 = 62.0;
        const MORE_W: f32 = 30.0;
        if self.overview.is_none() || self.compare.is_some() {
            return None;
        }
        let (left, right) = self.grid_center_bounds(client_w_dip, client_h_dip);
        let top = if self.is_toolbar_shown() { TOOLBAR_HEIGHT_DIP } else { 0.0 };
        let rect = DipRect::new(left, top, (right - left).max(1.0), CONTEXT_BAR_H);
        let choices = self.choices();
        let any = !choices.is_empty();
        let rejected_label = self.rejected_bar_label();
        let rejected_w = rejected_label
            .as_deref()
            .map_or(0.0, |label| text_width(label, TextStyle::Small) + 20.0);
        let right_controls =
            if any { CLEAR_W + GAP } else { 0.0 } + if rejected_label.is_some() { rejected_w + GAP } else { 0.0 };
        let end = rect.right - PAD - right_controls;
        // The folder may take half of the bar if there is anything else to show.
        let room = (end - left - PAD) * if any || rejected_label.is_some() { 0.5 } else { 1.0 };
        let room = room.max(20.0);
        let title =
            fit_path(&self.context_title(), TextStyle::Title, room - 4.0, self.config.long_names);
        let title_w = (text_width(&title, TextStyle::Title) + 4.0).min(room);
        let title_rect = DipRect::new(left + PAD, top, title_w, CONTEXT_BAR_H);
        let y = top + (CONTEXT_BAR_H - CHIP_H) * 0.5;
        let mut x = title_rect.right + GAP * 2.0;
        let mut chips: Vec<Chip> = Vec::new();
        let count = choices.len();
        for (i, (label, choice, is_excluded)) in choices.into_iter().enumerate() {
            let label = fit(&label, TextStyle::Small, 180.0, self.config.long_names);
            let w = text_width(&label, TextStyle::Small) + 32.0;
            let spare = if i + 1 < count { MORE_W } else { 0.0 };
            if x + w + spare > end {
                break;
            }
            chips.push(Chip { rect: DipRect::new(x, y, w, CHIP_H), label, choice, is_excluded });
            x += w + GAP;
        }
        let hidden = count - chips.len();
        let more =
            (hidden > 0).then(|| (DipRect::new(x, y, MORE_W - 4.0, CHIP_H), format!("+{hidden}")));
        let clear = any.then(|| DipRect::new(rect.right - PAD - CLEAR_W, y, CLEAR_W, CHIP_H));
        let rejected = rejected_label.map(|label| {
            let right = clear.map_or(rect.right - PAD, |c| c.left - GAP);
            (DipRect::new(right - rejected_w, y, rejected_w, CHIP_H), label)
        });
        Some(ContextBar { rect, title: (title_rect, title), chips, more, rejected, clear })
    }

    /// The whole path, if the bar shows only a part of it at this place.
    pub(crate) fn shortened_title(
        &self,
        client_w_dip: f32,
        client_h_dip: f32,
        x: f32,
        y: f32,
    ) -> Option<(Vec<String>, DipRect)> {
        let (rect, shown) = self.context_bar(client_w_dip, client_h_dip)?.title;
        let folders = self.context_title();
        (rect.contains(x, y) && folders.join(" / ") != shown).then_some((folders, rect))
    }

    fn bar_hit(&self, client_w_dip: f32, client_h_dip: f32, x: f32, y: f32) -> Option<BarHit> {
        let bar = self.context_bar(client_w_dip, client_h_dip)?;
        if bar.clear.is_some_and(|r| r.contains(x, y)) {
            return Some(BarHit::ClearAll);
        }
        if bar.rejected.as_ref().is_some_and(|(r, _)| r.contains(x, y)) {
            return Some(BarHit::ToggleRejected);
        }
        let chip = bar.chips.into_iter().find(|chip| chip.rect.contains(x, y))?;
        Some(BarHit::Remove(chip.choice))
    }

    /// Updates what the mouse points at; `true` to redraw.
    pub(crate) fn context_bar_hover(&mut self, client_w_dip: f32, client_h_dip: f32, x: f32, y: f32) -> bool {
        let hit = self.bar_hit(client_w_dip, client_h_dip, x, y);
        std::mem::replace(&mut self.browse.bar_hovered, hit.clone()) != hit
    }

    pub(crate) fn context_bar_click(&mut self, client_w_dip: f32, client_h_dip: f32, x: f32, y: f32) -> SidebarOutcome {
        match self.bar_hit(client_w_dip, client_h_dip, x, y) {
            Some(BarHit::ClearAll) => {
                self.clear_filters();
            }
            Some(BarHit::ToggleRejected) => {
                self.toggle_show_rejected();
                return SidebarOutcome::RebuildFilter;
            }
            Some(BarHit::Remove(Choice::Option(option))) => self.folder_index.filter.toggle(option),
            Some(BarHit::Remove(Choice::Duplicates)) => {
                self.folder_index.duplicates = None;
                self.duplicate_search = None;
            }
            Some(BarHit::Remove(Choice::Facet(facet))) => match &facet {
                Facet::Tag(tag)
                    if self.folder_index.filter.tags.contains(tag)
                        || self.folder_index.filter.not_tags.contains(tag) =>
                {
                    self.folder_index.filter.toggle_tag(tag);
                }
                _ => {
                    self.choose_in_library(&facet);
                }
            },
            None => {
                let over = self.context_bar(client_w_dip, client_h_dip).is_some_and(|b| b.rect.contains(x, y));
                return if over { SidebarOutcome::Redraw } else { SidebarOutcome::Outside };
            }
        }
        SidebarOutcome::RebuildFilter
    }

    /// The bar and the date headings between the images.
    pub(crate) fn context_panels(&self, client_w_dip: f32, client_h_dip: f32) -> Vec<Panel> {
        let (Some(bar), Some(ov)) = (self.context_bar(client_w_dip, client_h_dip), &self.overview) else {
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
        for Chip { rect: r, label, choice, is_excluded } in bar.chips {
            let hovered = self.browse.bar_hovered == Some(BarHit::Remove(choice));
            let fill = if hovered { Ink::Hover } else { Ink::Pill };
            let (border, text) = if is_excluded { (Ink::Red, Ink::Red) } else { (Ink::AccentBorder, Ink::Text) };
            p.boxed(r, 5.0, Some(fill), Some((border, 1.0)));
            p.text(DipRect::new(r.left + 9.0, r.top, r.width() - 28.0, r.height()), label, TextStyle::Small, text);
            let ink = if hovered { Ink::Red } else { Ink::Muted };
            p.text(DipRect::new(r.right - 20.0, r.top, 16.0, r.height()), "✕", TextStyle::SmallCenter, ink);
        }
        if let Some((r, text)) = bar.more {
            p.text(r, text, TextStyle::SmallCenter, Ink::Muted);
        }
        if let Some((r, label)) = bar.rejected {
            let hovered = self.browse.bar_hovered == Some(BarHit::ToggleRejected);
            let showing = self.rejected_hide.show_temp;
            let fill = if hovered { Ink::Hover } else if showing { Ink::Accent } else { Ink::Pill };
            let border = if showing { Ink::AccentBorder } else { Ink::Border };
            p.boxed(r, 5.0, Some(fill), Some((border, 1.0)));
            p.text(r, label, TextStyle::SmallCenter, if hovered || showing { Ink::Text } else { Ink::Muted });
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

    #[test]
    fn browse_keyboard_navigation_includes_and_excludes() {
        let worker = MetadataWorker::new(RecentSelfWrite::default(), |_| {});
        let mut core = AppCore::new(AppConfig::default(), RecentSelfWrite::default(), None, false);
        let files = [("a.jpg", "Owl"), ("b.jpg", "Alps")];
        for (name, tag) in files {
            let tags = TagSet::new([tag.to_string()]);
            core.rating_cache.insert(name.into(), ImageRatingMeta { tags, ..Default::default() });
        }
        let paths = files.map(|(name, _)| PathBuf::from(name)).to_vec();
        core.folder_index.set_items(PathBuf::from("."), paths, None);
        core.toggle_browse(&worker);

        // Down selects first row ("Alps"), Enter includes it.
        assert_eq!(core.popup_key(&TextKey::Down), PopupOutcome::Redraw);
        assert_eq!(core.browse.focused, Some(0));
        assert_eq!(core.popup_key(&TextKey::Enter), PopupOutcome::RebuildFilter);
        assert_eq!(core.folder_index.filter.tags, ["Alps"]);

        // Down moves to second row ("Owl"), '-' excludes it.
        assert_eq!(core.popup_key(&TextKey::Down), PopupOutcome::Redraw);
        assert_eq!(core.browse.focused, Some(1));
        assert_eq!(core.popup_key(&TextKey::Insert("-".into())), PopupOutcome::RebuildFilter);
        assert_eq!(core.folder_index.filter.not_tags, ["Owl"]);

        // Home/End jump cleanly.
        core.popup_key(&TextKey::Home);
        assert_eq!(core.browse.focused, Some(0));
        core.popup_key(&TextKey::End);
        assert_eq!(core.browse.focused, Some(1));

        // Delete toggles exclusion back off.
        assert_eq!(core.popup_key(&TextKey::Delete), PopupOutcome::RebuildFilter);
        assert!(core.folder_index.filter.not_tags.is_empty());

        // Focus highlight renders as an accented box.
        let panel = core.browse_panel(900.0, 600.0);
        assert!(panel.shapes.iter().any(|s| matches!(
            s,
            crate::core::paint::Shape::Box { stroke: Some((Ink::AccentBorder, _)), .. }
        )));
    }

    #[test]
    fn browse_docks_as_side_panel_in_grids_and_stays_open_for_filtering() {
        let worker = MetadataWorker::new(RecentSelfWrite::default(), |_| {});
        let mut core = AppCore::new(AppConfig::default(), RecentSelfWrite::default(), None, false);
        let files = [("a.jpg", "Owl"), ("b.jpg", "Alps")];
        for (name, tag) in files {
            let tags = TagSet::new([tag.to_string()]);
            core.rating_cache.insert(name.into(), ImageRatingMeta { tags, ..Default::default() });
        }
        let paths = files.map(|(name, _)| PathBuf::from(name)).to_vec();
        core.folder_index.set_items(PathBuf::from("."), paths, None);
        core.overview = Some(Box::new(crate::core::app::OverviewCore {
            ui: crate::core::overview::OverviewState::default(),
            thumbs: crate::core::thumbnails::ThumbnailScheduler::new(128, || {}),
            thumb_dim: 128,
            undo: Vec::new(),
            ratings_left: 0,
            rebuild_due: false,
        }));
        assert!(!core.is_browse_docked(), "Browse panel starts hidden by default");

        // Toggling Browse in a grid docks it as a side panel instead of a modal popup.
        core.toggle_browse(&worker);
        assert!(core.is_browse_docked());
        assert!(!core.is_popup_open(), "docked Browse does not block grid interactions");
        assert!(core.browse_docked_panel(1200.0, 800.0).is_some());

        // Keyboard navigation in docked Browse selects and excludes tags without closing the panel.
        core.panels.focus = UiFocus::Panel(PanelId::Browse);
        core.browse_docked_key(&TextKey::Down, 1200.0, 800.0); // TAGS section header
        core.browse_docked_key(&TextKey::Down, 1200.0, 800.0); // Alps
        assert_eq!(core.browse_docked_key(&TextKey::Enter, 1200.0, 800.0), PopupOutcome::RebuildFilter);
        assert_eq!(core.folder_index.filter.tags, ["Alps"]);
        assert!(core.is_browse_docked(), "stays docked after choosing a tag");

        core.browse_docked_key(&TextKey::Down, 1200.0, 800.0); // Owl
        assert_eq!(core.browse_docked_key(&TextKey::Delete, 1200.0, 800.0), PopupOutcome::RebuildFilter);
        assert_eq!(core.folder_index.filter.not_tags, ["Owl"]);

        // Esc returns focus to the grid without closing the docked panel.
        core.browse_docked_key(&TextKey::Escape, 1200.0, 800.0);
        assert_eq!(core.panels.focus, UiFocus::Grid);
        assert!(core.is_browse_docked());

        // Tab hides and restores Browse along with other panels.
        assert!(core.toggle_all_panels());
        assert!(!core.is_browse_docked());
        assert!(core.toggle_all_panels());
        assert!(core.is_browse_docked());
    }
}
