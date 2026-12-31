//! Dockable side panels: layout, narrow-window collapse, resizing, reordering across sides,
//! Tab hide/restore, mouse cursors, and keyboard focus.

use crate::core::app::AppCore;
use crate::core::config::{PanelId, PanelSide, PanelSlot, GRID_MIN_W, PANEL_MAX_W, PANEL_MIN_W};
use crate::core::fit::text_width;
use crate::core::overview::OVERVIEW_BAR_HEIGHT_DIP;
use crate::core::paint::{Ink, Panel, TextStyle};
use crate::core::ui::{DipRect, GALLERY_HEIGHT_DIP, TOOLBAR_HEIGHT_DIP};

pub const PANEL_TITLE_H: f32 = 36.0;
pub const PANEL_CLOSE_SIZE: f32 = 24.0;
pub const PANEL_RESIZE_W: f32 = 6.0;
pub const PANEL_DRAG_THRESHOLD: f32 = 6.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UiFocus {
    #[default]
    Grid,
    Panel(PanelId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CursorKind {
    #[default]
    Default,
    ResizeEw,
    Grab,
    Grabbing,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DockedPanel {
    pub id: PanelId,
    pub side: PanelSide,
    pub rect: DipRect,
    pub resize_edge: DipRect,
    pub title_rect: DipRect,
    pub close_rect: DipRect,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PanelLayout {
    pub panels: Vec<DockedPanel>,
    pub center: DipRect,
    pub left_edge: f32,
    pub right_edge: f32,
}

impl PanelLayout {
    pub fn empty(client_w: f32, top: f32, bottom: f32) -> Self {
        let bottom = bottom.max(top);
        Self {
            panels: Vec::new(),
            center: DipRect::new(0.0, top, client_w.max(0.0), bottom - top),
            left_edge: 0.0,
            right_edge: client_w.max(0.0),
        }
    }

    pub fn get(&self, id: PanelId) -> Option<&DockedPanel> {
        self.panels.iter().find(|p| p.id == id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PanelDropTarget {
    pub side: PanelSide,
    /// Place just outside/before this panel in outside-in order, or innermost if `None`.
    pub insert_before: Option<PanelId>,
    pub line_x: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PanelDrag {
    Resize { id: PanelId, side: PanelSide, start_x: f32, start_width: f32 },
    Move { id: PanelId, from: (f32, f32), at: (f32, f32), active: bool, target: Option<PanelDropTarget> },
}

#[derive(Debug, Clone, Default)]
pub struct PanelsState {
    /// Panels that were open before `Tab` hid them; never written to disk.
    pub tab_hidden: Option<Vec<PanelId>>,
    pub drag: Option<PanelDrag>,
    pub focus: UiFocus,
    pub close_hovered: Option<PanelId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelMouseOutcome {
    Outside,
    Handled,
    CaptureMouse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelReleaseOutcome {
    None,
    Handled,
    /// Released before the drag threshold: dispatch a normal click at the release position.
    ClickThrough,
}

/// Computes docked panel rects and the remaining center area.
///
/// Order inside `slots` is outside-in per side: left panels are placed from `x = 0` rightward,
/// right panels from `x = client_w` leftward. When the window is too narrow to keep the grid at
/// least `GRID_MIN_W` wide, `Properties` collapses before `Folders` without mutating `slots`.
pub fn compute_panel_layout(
    slots: &[PanelSlot],
    available: impl Fn(PanelId) -> bool,
    hidden_by_tab: bool,
    client_w: f32,
    client_h: f32,
    top: f32,
    bottom: f32,
) -> PanelLayout {
    let bottom = bottom.min(client_h).max(top);
    let height = bottom - top;
    let client_w = client_w.max(0.0);

    let mut visible: Vec<&PanelSlot> = if hidden_by_tab {
        Vec::new()
    } else {
        slots.iter().filter(|s| available(s.id) && s.shown).collect()
    };

    let max_total = (client_w - GRID_MIN_W).max(0.0);
    let total_w = |vs: &[&PanelSlot]| vs.iter().map(|s| s.width).sum::<f32>();
    for drop_id in [PanelId::Properties, PanelId::Browse, PanelId::Folders] {
        if total_w(&visible) <= max_total {
            break;
        }
        visible.retain(|s| s.id != drop_id);
    }

    let mut panels = Vec::with_capacity(visible.len());
    let mut left_edge = 0.0_f32;
    let mut right_edge = client_w;

    for slot in visible.iter().filter(|s| s.side == PanelSide::Left) {
        let w = slot.width.clamp(PANEL_MIN_W, PANEL_MAX_W);
        let rect = DipRect::new(left_edge, top, w, height);
        left_edge += w;
        panels.push(docked_panel(slot.id, slot.side, rect));
    }

    for slot in visible.iter().filter(|s| s.side == PanelSide::Right) {
        let w = slot.width.clamp(PANEL_MIN_W, PANEL_MAX_W);
        right_edge -= w;
        let rect = DipRect::new(right_edge, top, w, height);
        panels.push(docked_panel(slot.id, slot.side, rect));
    }

    PanelLayout {
        panels,
        center: DipRect::new(left_edge, top, (right_edge - left_edge).max(0.0), height),
        left_edge,
        right_edge,
    }
}

fn docked_panel(id: PanelId, side: PanelSide, rect: DipRect) -> DockedPanel {
    let half = PANEL_RESIZE_W * 0.5;
    let resize_x = match side {
        PanelSide::Left => rect.right - half,
        PanelSide::Right => rect.left - half,
    };
    let resize_edge = DipRect::new(resize_x, rect.top, PANEL_RESIZE_W, rect.height());
    let title_rect = DipRect::new(rect.left, rect.top, rect.width(), PANEL_TITLE_H.min(rect.height()));
    let close_rect = DipRect::new(
        rect.right - 28.0,
        rect.top + 6.0,
        PANEL_CLOSE_SIZE,
        PANEL_CLOSE_SIZE,
    );
    DockedPanel { id, side, rect, resize_edge, title_rect, close_rect }
}

/// Finds the nearest drop slot for `drag_id` when dragging the pointer to `x`.
pub fn compute_drop_target(
    layout: &PanelLayout,
    drag_id: PanelId,
    client_w: f32,
    x: f32,
) -> PanelDropTarget {
    let side = if x < client_w * 0.5 { PanelSide::Left } else { PanelSide::Right };
    let others: Vec<&DockedPanel> =
        layout.panels.iter().filter(|p| p.side == side && p.id != drag_id).collect();

    let mut candidates: Vec<(Option<PanelId>, f32)> = Vec::with_capacity(others.len() + 1);
    match side {
        PanelSide::Left => {
            let mut edge = 0.0_f32;
            for p in &others {
                candidates.push((Some(p.id), edge));
                edge += p.rect.width();
            }
            candidates.push((None, edge));
        }
        PanelSide::Right => {
            let mut edge = client_w.max(0.0);
            for p in &others {
                candidates.push((Some(p.id), edge));
                edge -= p.rect.width();
            }
            candidates.push((None, edge));
        }
    }

    let (insert_before, line_x) = candidates
        .into_iter()
        .min_by(|a, b| (a.1 - x).abs().total_cmp(&(b.1 - x).abs()))
        .unwrap_or((None, if side == PanelSide::Left { 0.0 } else { client_w.max(0.0) }));

    PanelDropTarget { side, insert_before, line_x }
}

/// Reorders and/or moves `id` inside `slots` according to `target`.
pub fn apply_panel_drop(slots: &mut Vec<PanelSlot>, id: PanelId, target: PanelDropTarget) {
    let Some(from_idx) = slots.iter().position(|s| s.id == id) else { return };
    let mut slot = slots.remove(from_idx);
    slot.side = target.side;
    let insert_idx = match target.insert_before {
        Some(before_id) => slots
            .iter()
            .position(|s| s.id == before_id)
            .unwrap_or(slots.len()),
        None => slots
            .iter()
            .rposition(|s| s.side == target.side)
            .map_or(slots.len(), |i| i + 1),
    };
    slots.insert(insert_idx, slot);
}

impl AppCore {
    /// Whether `id` can be shown in the current view.
    pub fn is_panel_available(&self, id: PanelId) -> bool {
        match id {
            PanelId::Folders => self.overview.is_some() && self.library.is_some(),
            PanelId::Browse => self.overview.is_some(),
            PanelId::Properties => self.overview.is_some() || self.config.viewer_properties_panel,
        }
    }

    pub fn any_panel_available(&self) -> bool {
        PanelId::ALL.into_iter().any(|id| self.is_panel_available(id))
    }

    pub fn panels_hidden_by_tab(&self) -> bool {
        self.panels.tab_hidden.is_some()
    }

    pub fn is_panel_visible(&self, id: PanelId) -> bool {
        if !self.is_panel_available(id) || self.panels_hidden_by_tab() {
            return false;
        }
        if id == PanelId::Properties && self.overview.is_none() {
            return self.config.viewer_properties_panel;
        }
        self.config.panels.iter().any(|s| s.id == id && s.shown)
    }

    pub fn is_dragging_panel(&self) -> bool {
        self.panels.drag.is_some()
    }

    fn panel_slot_mut(&mut self, id: PanelId) -> Option<&mut PanelSlot> {
        self.config.panels.iter_mut().find(|s| s.id == id)
    }

    fn panel_bounds_y(&self, client_h_dip: f32) -> (f32, f32) {
        let top = if self.is_toolbar_shown() { TOOLBAR_HEIGHT_DIP } else { 0.0 };
        let bottom_bar = if self.overview.is_some() {
            OVERVIEW_BAR_HEIGHT_DIP
        } else if self.has_gallery_strip() {
            GALLERY_HEIGHT_DIP
        } else {
            0.0
        };
        let bottom = (client_h_dip - bottom_bar).max(top);
        (top, bottom)
    }

    pub fn panel_layout(&self, client_w_dip: f32, client_h_dip: f32) -> PanelLayout {
        let (top, bottom) = self.panel_bounds_y(client_h_dip);
        if self.compare.is_some() {
            return PanelLayout::empty(client_w_dip, top, bottom);
        }
        let in_viewer = self.overview.is_none();
        compute_panel_layout(
            &self.config.panels,
            |id| {
                if in_viewer {
                    id == PanelId::Properties && self.config.viewer_properties_panel
                } else {
                    self.is_panel_available(id)
                }
            },
            self.panels_hidden_by_tab(),
            client_w_dip,
            client_h_dip,
            top,
            bottom,
        )
    }

    pub fn panel_rect(&self, id: PanelId, client_w_dip: f32, client_h_dip: f32) -> Option<DipRect> {
        self.panel_layout(client_w_dip, client_h_dip).get(id).map(|p| p.rect)
    }

    /// Free horizontal span `(left, right)` between docked panels.
    pub fn grid_center_bounds(&self, client_w_dip: f32, client_h_dip: f32) -> (f32, f32) {
        if self.compare.is_none() {
            let layout = self.panel_layout(client_w_dip, client_h_dip);
            (layout.left_edge, layout.right_edge)
        } else {
            (0.0, client_w_dip.max(0.0))
        }
    }

    /// Explicit show/hide for one panel. Clears any Tab-hide snapshot so state stays consistent.
    pub fn set_panel_shown(&mut self, id: PanelId, shown: bool) {
        if id == PanelId::Properties && self.overview.is_none() {
            self.panels.tab_hidden = None;
            self.config.viewer_properties_panel = shown;
            if shown && let Some(slot) = self.panel_slot_mut(PanelId::Properties) {
                slot.shown = true;
            }
            if !shown && self.panels.focus == UiFocus::Panel(PanelId::Properties) {
                self.panels.focus = UiFocus::Grid;
                self.properties.blur_tag_input();
            }
            self.save_config();
            if shown {
                self.properties.viewer_settled = true;
                self.properties.invalidate();
                self.sync_properties();
            }
            return;
        }
        if let Some(saved) = self.panels.tab_hidden.take() {
            for slot in &mut self.config.panels {
                if saved.contains(&slot.id) {
                    slot.shown = shown && slot.id == id;
                }
            }
        }
        if let Some(slot) = self.panel_slot_mut(id) {
            slot.shown = shown;
        }
        if !shown && self.panels.focus == UiFocus::Panel(id) {
            self.panels.focus = UiFocus::Grid;
            if id == PanelId::Properties {
                self.properties.blur_tag_input();
            }
        }
        self.save_config();
        if id == PanelId::Properties && shown {
            self.properties.invalidate();
            self.sync_properties();
        }
    }

    pub fn toggle_panel(&mut self, id: PanelId) {
        if id == PanelId::Properties && self.overview.is_none() {
            let show = if self.panels.tab_hidden.is_some() {
                true
            } else {
                !self.config.viewer_properties_panel
            };
            self.set_panel_shown(id, show);
            return;
        }
        let show = if self.panels.tab_hidden.is_some() {
            true
        } else {
            !self.config.panels.iter().any(|s| s.id == id && s.shown)
        };
        self.set_panel_shown(id, show);
    }

    /// `Tab` hides all open available panels without saving to disk; pressing it again restores
    /// only the panels that were open before.
    pub fn toggle_all_panels(&mut self) -> bool {
        if !self.any_panel_available() {
            return false;
        }
        if let Some(saved) = self.panels.tab_hidden.take() {
            for slot in &mut self.config.panels {
                if saved.contains(&slot.id) {
                    slot.shown = true;
                }
            }
            self.properties.invalidate();
            self.sync_properties();
            return true;
        }
        let open: Vec<PanelId> = self
            .config
            .panels
            .iter()
            .filter(|s| s.shown && self.is_panel_available(s.id))
            .map(|s| s.id)
            .collect();
        if open.is_empty() {
            return false;
        }
        self.panels.tab_hidden = Some(open);
        self.panels.focus = UiFocus::Grid;
        true
    }

    pub fn panel_mouse_down(
        &mut self,
        client_w_dip: f32,
        client_h_dip: f32,
        x: f32,
        y: f32,
        double: bool,
    ) -> PanelMouseOutcome {
        if self.settings.open || self.is_menu_open() || self.compare.is_some() {
            return PanelMouseOutcome::Outside;
        }
        let layout = self.panel_layout(client_w_dip, client_h_dip);
        if layout.panels.is_empty() {
            return PanelMouseOutcome::Outside;
        }

        // Resize edges take priority because they straddle panel borders.
        if let Some(p) = layout.panels.iter().find(|p| p.resize_edge.contains(x, y)) {
            if double {
                if let Some(slot) = self.panel_slot_mut(p.id) {
                    slot.width = p.id.default_width();
                }
                self.save_config();
                return PanelMouseOutcome::Handled;
            }
            self.panels.drag = Some(PanelDrag::Resize {
                id: p.id,
                side: p.side,
                start_x: x,
                start_width: p.rect.width(),
            });
            return PanelMouseOutcome::CaptureMouse;
        }

        if let Some(p) = layout.panels.iter().find(|p| p.close_rect.contains(x, y)) {
            self.set_panel_shown(p.id, false);
            return PanelMouseOutcome::Handled;
        }

        if let Some(p) = layout.panels.iter().find(|p| {
            p.title_rect.contains(x, y)
                && !self.is_panel_title_button(p.id, client_w_dip, client_h_dip, x, y)
        }) {
            self.panels.focus = UiFocus::Panel(p.id);
            self.panels.drag = Some(PanelDrag::Move {
                id: p.id,
                from: (x, y),
                at: (x, y),
                active: false,
                target: None,
            });
            return PanelMouseOutcome::CaptureMouse;
        }

        // Clicking anywhere inside a panel focuses it; clicking outside returns focus to the grid.
        if let Some(p) = layout.panels.iter().find(|p| p.rect.contains(x, y)) {
            self.panels.focus = UiFocus::Panel(p.id);
            if p.id != PanelId::Properties {
                self.properties.blur_tag_input();
            }
        } else if y >= layout.center.top && y < layout.center.bottom {
            self.panels.focus = UiFocus::Grid;
            self.properties.blur_tag_input();
        }

        PanelMouseOutcome::Outside
    }

    pub fn panel_mouse_move(
        &mut self,
        client_w_dip: f32,
        client_h_dip: f32,
        x: f32,
        y: f32,
    ) -> bool {
        if let Some(drag) = self.panels.drag.as_mut() {
            match drag {
                PanelDrag::Resize { id, side, start_x, start_width } => {
                    let (id, side, start_x, start_width) = (*id, *side, *start_x, *start_width);
                    let delta = match side {
                        PanelSide::Left => x - start_x,
                        PanelSide::Right => start_x - x,
                    };
                    let next_w = (start_width + delta).clamp(PANEL_MIN_W, PANEL_MAX_W);
                    if let Some(slot) = self.panel_slot_mut(id)
                        && (slot.width - next_w).abs() > f32::EPSILON
                    {
                        slot.width = next_w;
                        return true;
                    }
                    return false;
                }
                PanelDrag::Move { id, from, at, active, target } => {
                    let (id, from) = (*id, *from);
                    *at = (x, y);
                    let was_active = *active;
                    if !*active && (x - from.0).hypot(y - from.1) >= PANEL_DRAG_THRESHOLD {
                        *active = true;
                    }
                    if *active {
                        let layout = self.panel_layout(client_w_dip, client_h_dip);
                        let next_target = Some(compute_drop_target(&layout, id, client_w_dip, x));
                        if let Some(PanelDrag::Move { target, .. }) = self.panels.drag.as_mut() {
                            *target = next_target;
                        }
                        return true;
                    }
                    let _ = target;
                    return was_active;
                }
            }
        }

        let next_close = if self.settings.open || self.is_menu_open() || self.compare.is_some() {
            None
        } else {
            self.panel_layout(client_w_dip, client_h_dip)
                .panels
                .iter()
                .find(|p| p.close_rect.contains(x, y))
                .map(|p| p.id)
        };
        std::mem::replace(&mut self.panels.close_hovered, next_close) != next_close
    }

    pub fn panel_mouse_up(
        &mut self,
        client_w_dip: f32,
        client_h_dip: f32,
        x: f32,
        _y: f32,
    ) -> PanelReleaseOutcome {
        let Some(drag) = self.panels.drag.take() else {
            return PanelReleaseOutcome::None;
        };
        match drag {
            PanelDrag::Resize { id, start_width, .. } => {
                let changed = self
                    .config
                    .panels
                    .iter()
                    .find(|s| s.id == id)
                    .is_some_and(|s| (s.width - start_width).abs() > f32::EPSILON);
                if changed {
                    self.save_config();
                }
                PanelReleaseOutcome::Handled
            }
            PanelDrag::Move { id, active, target, .. } => {
                if !active {
                    return PanelReleaseOutcome::ClickThrough;
                }
                let target = target.unwrap_or_else(|| {
                    let layout = self.panel_layout(client_w_dip, client_h_dip);
                    compute_drop_target(&layout, id, client_w_dip, x)
                });
                let before = self.config.panels.clone();
                apply_panel_drop(&mut self.config.panels, id, target);
                if self.config.panels != before {
                    self.save_config();
                }
                PanelReleaseOutcome::Handled
            }
        }
    }

    pub fn cancel_panel_drag(&mut self) -> bool {
        let Some(drag) = self.panels.drag.take() else {
            return false;
        };
        if let PanelDrag::Resize { id, start_width, .. } = drag
            && let Some(slot) = self.panel_slot_mut(id)
        {
            slot.width = start_width;
        }
        true
    }

    /// Drop-zone line and floating title pill drawn while dragging a panel.
    pub(crate) fn panel_drag_overlays(&self, client_w_dip: f32, client_h_dip: f32) -> Vec<Panel> {
        let Some(PanelDrag::Move { id, at, active: true, target: Some(target), .. }) =
            &self.panels.drag
        else {
            return Vec::new();
        };
        let (top, bottom) = self.panel_bounds_y(client_h_dip);
        let line_x = (target.line_x - 1.5).clamp(0.0, (client_w_dip - 3.0).max(0.0));
        let line_rect = DipRect::new(line_x, top, 3.0, (bottom - top).max(0.0));
        let line = Panel {
            card: line_rect,
            shapes: vec![crate::core::paint::Shape::Box {
                rect: line_rect,
                radius: 1.5,
                fill: Some(Ink::AccentBorder),
                stroke: None,
            }],
        };

        let label = id.label();
        let pill_w = (text_width(label, TextStyle::SmallCenter) + 24.0).max(72.0);
        let pill_h = 26.0;
        let px = (at.0 + 14.0).clamp(0.0, (client_w_dip - pill_w).max(0.0));
        let py = (at.1 + 14.0).clamp(0.0, (client_h_dip - pill_h).max(0.0));
        let pill_rect = DipRect::new(px, py, pill_w, pill_h);
        let mut pill = Panel::new(pill_rect);
        pill.text(pill_rect, label, TextStyle::SmallCenter, Ink::Text);
        vec![line, pill]
    }

    pub fn cursor_at(&self, client_w_dip: f32, client_h_dip: f32, x: f32, y: f32) -> CursorKind {
        match &self.panels.drag {
            Some(PanelDrag::Resize { .. }) => return CursorKind::ResizeEw,
            Some(PanelDrag::Move { active: true, .. }) => return CursorKind::Grabbing,
            _ => {}
        }
        if self.settings.open
            || self.is_menu_open()
            || self.compare.is_some()
            || self.overview.is_none()
            || self.drag.is_some()
        {
            return CursorKind::Default;
        }
        let layout = self.panel_layout(client_w_dip, client_h_dip);
        if layout.panels.iter().any(|p| p.resize_edge.contains(x, y)) {
            return CursorKind::ResizeEw;
        }
        if let Some(p) = layout.panels.iter().find(|p| p.title_rect.contains(x, y))
            && !p.close_rect.contains(x, y)
            && !self.is_panel_title_button(p.id, client_w_dip, client_h_dip, x, y)
        {
            return CursorKind::Grab;
        }
        CursorKind::Default
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::app::OverviewCore;
    use crate::core::config::{default_panels, AppConfig};
    use crate::core::metadata::{MetadataWorker, RecentSelfWrite};
    use crate::core::overview::OverviewState;
    use crate::core::paint::Shape;
    use crate::core::thumbnails::ThumbnailScheduler;

    fn library_core() -> AppCore {
        let mut core = AppCore::new(AppConfig::default(), RecentSelfWrite::default(), None, false);
        let worker = MetadataWorker::new(RecentSelfWrite::default(), |_| {});
        core.open_library(&worker, crate::core::catalog::Selection::default(), |_| {});
        core.overview = Some(Box::new(OverviewCore {
            ui: OverviewState::default(),
            thumbs: ThumbnailScheduler::new(128, || {}),
            thumb_dim: 128,
            undo: Vec::new(),
            ratings_left: 0,
            rebuild_due: false,
        }));
        core
    }

    #[test]
    fn layout_supports_side_by_side_reorder_and_narrow_collapse() {
        let mut slots = vec![
            PanelSlot { id: PanelId::Folders, side: PanelSide::Left, width: 220.0, shown: true },
            PanelSlot { id: PanelId::Properties, side: PanelSide::Left, width: 260.0, shown: true },
        ];
        let layout = compute_panel_layout(&slots, |_| true, false, 1200.0, 800.0, 40.0, 756.0);
        assert_eq!(layout.panels[0].id, PanelId::Folders);
        assert_eq!(layout.panels[0].rect.left, 0.0);
        assert_eq!(layout.panels[0].rect.right, 220.0);
        assert_eq!(layout.panels[1].id, PanelId::Properties);
        assert_eq!(layout.panels[1].rect.left, 220.0);
        assert_eq!(layout.panels[1].rect.right, 480.0);
        assert_eq!(layout.left_edge, 480.0);
        assert_eq!(layout.right_edge, 1200.0);

        // Move Folders past Properties (innermost on left) -> [Properties, Folders].
        let target = compute_drop_target(&layout, PanelId::Folders, 1200.0, 470.0);
        assert_eq!(target.side, PanelSide::Left);
        assert_eq!(target.insert_before, None);
        apply_panel_drop(&mut slots, PanelId::Folders, target);
        assert_eq!(slots[0].id, PanelId::Properties);
        assert_eq!(slots[1].id, PanelId::Folders);

        // Move Properties to Right side.
        let layout = compute_panel_layout(&slots, |_| true, false, 1200.0, 800.0, 40.0, 756.0);
        let target = compute_drop_target(&layout, PanelId::Properties, 1200.0, 1180.0);
        assert_eq!(target.side, PanelSide::Right);
        assert_eq!(target.line_x, 1200.0);
        apply_panel_drop(&mut slots, PanelId::Properties, target);
        let layout = compute_panel_layout(&slots, |_| true, false, 1200.0, 800.0, 40.0, 756.0);
        assert_eq!(layout.left_edge, 220.0);
        assert_eq!(layout.right_edge, 940.0);
        assert_eq!(layout.center.width(), 720.0);

        // Narrow window collapses Properties first, then Folders, without mutating slots.
        let mid = compute_panel_layout(&slots, |_| true, false, 700.0, 800.0, 40.0, 756.0);
        assert_eq!(mid.panels.len(), 1);
        assert_eq!(mid.panels[0].id, PanelId::Folders);
        assert!(mid.center.width() >= GRID_MIN_W);

        let tiny = compute_panel_layout(&slots, |_| true, false, 500.0, 800.0, 40.0, 756.0);
        assert!(tiny.panels.is_empty());
        assert_eq!(tiny.center.width(), 500.0);
        assert!(slots.iter().all(|s| s.shown), "auto-collapse never mutates config");
    }

    #[test]
    fn resize_clamp_double_click_reset_cancel_and_title_threshold() {
        let mut core = library_core();
        let layout = core.panel_layout(1200.0, 800.0);
        let p = layout.get(PanelId::Folders).unwrap().clone();
        let edge_x = p.resize_edge.left + 3.0;
        let edge_y = p.rect.top + 100.0;

        // Resize beyond max clamps to 480.
        assert_eq!(core.panel_mouse_down(1200.0, 800.0, edge_x, edge_y, false), PanelMouseOutcome::CaptureMouse);
        assert!(core.panel_mouse_move(1200.0, 800.0, 900.0, edge_y));
        assert_eq!(core.panel_rect(PanelId::Folders, 1200.0, 800.0).unwrap().width(), PANEL_MAX_W);
        // Escape / cancel restores original width.
        assert!(core.cancel_panel_drag());
        assert_eq!(core.panel_rect(PanelId::Folders, 1200.0, 800.0).unwrap().width(), PanelId::Folders.default_width());

        // Resize below min clamps to 180 and commits on release.
        assert_eq!(core.panel_mouse_down(1200.0, 800.0, edge_x, edge_y, false), PanelMouseOutcome::CaptureMouse);
        assert!(core.panel_mouse_move(1200.0, 800.0, 50.0, edge_y));
        assert_eq!(core.panel_mouse_up(1200.0, 800.0, 50.0, edge_y), PanelReleaseOutcome::Handled);
        assert_eq!(core.panel_rect(PanelId::Folders, 1200.0, 800.0).unwrap().width(), PANEL_MIN_W);

        // Double-click resize edge resets to default width.
        let min_edge_x = core.panel_layout(1200.0, 800.0).get(PanelId::Folders).unwrap().resize_edge.left + 3.0;
        assert_eq!(core.panel_mouse_down(1200.0, 800.0, min_edge_x, edge_y, true), PanelMouseOutcome::Handled);
        assert_eq!(core.panel_rect(PanelId::Folders, 1200.0, 800.0).unwrap().width(), PanelId::Folders.default_width());

        // Title click under threshold does NOT start drag and returns ClickThrough.
        let title_x = p.title_rect.left + 20.0;
        let title_y = p.title_rect.top + 16.0;
        assert_eq!(core.panel_mouse_down(1200.0, 800.0, title_x, title_y, false), PanelMouseOutcome::CaptureMouse);
        assert!(!core.panel_mouse_move(1200.0, 800.0, title_x + 3.0, title_y));
        assert_eq!(core.cursor_at(1200.0, 800.0, title_x + 3.0, title_y), CursorKind::Grab);
        assert_eq!(core.panel_mouse_up(1200.0, 800.0, title_x + 3.0, title_y), PanelReleaseOutcome::ClickThrough);

        // Move drag past threshold shows overlay; cancel leaves side untouched.
        assert_eq!(core.panel_mouse_down(1200.0, 800.0, title_x, title_y, false), PanelMouseOutcome::CaptureMouse);
        assert!(core.panel_mouse_move(1200.0, 800.0, 900.0, title_y));
        assert_eq!(core.cursor_at(1200.0, 800.0, 900.0, title_y), CursorKind::Grabbing);
        assert!(!core.panel_drag_overlays(1200.0, 800.0).is_empty());
        assert!(core.cancel_panel_drag());
        assert_eq!(core.config.panels[0].side, PanelSide::Left);

        core.library = None;
    }

    #[test]
    fn tab_hides_and_restores_only_open_panels_and_explicit_toggle_clears_snapshot() {
        use crate::core::config::Action;
        assert!(Action::ToggleFoldersPanel.runs_directly_in_overview());
        assert!(Action::TogglePropertiesPanel.runs_directly_in_overview());
        assert!(Action::ToggleAllPanels.runs_directly_in_overview());

        let mut core = library_core();
        assert!(core.is_panel_visible(PanelId::Folders));
        assert!(core.is_panel_visible(PanelId::Properties));
        assert!(core.toggle_all_panels());
        assert!(!core.is_panel_visible(PanelId::Folders));
        assert!(!core.is_panel_visible(PanelId::Properties));
        assert!(core.config.panels.iter().find(|s| s.id == PanelId::Folders).unwrap().shown, "Tab does not edit config");

        assert!(core.toggle_all_panels());
        assert!(core.is_panel_visible(PanelId::Folders));
        assert!(core.is_panel_visible(PanelId::Properties));

        // Explicit toggle while Tab-hidden clears snapshot and shows only the toggled panel.
        assert!(core.toggle_all_panels());
        assert!(core.panels_hidden_by_tab());
        core.toggle_panel(PanelId::Folders);
        assert!(!core.panels_hidden_by_tab());
        assert!(core.is_panel_visible(PanelId::Folders));
        assert!(!core.is_panel_visible(PanelId::Properties));

        // Tab with only Folders open restores only Folders (Properties stays closed).
        assert!(core.toggle_all_panels());
        assert!(!core.is_panel_visible(PanelId::Folders));
        assert!(core.toggle_all_panels());
        assert!(core.is_panel_visible(PanelId::Folders));
        assert!(!core.is_panel_visible(PanelId::Properties));

        // Tab with no open available panels does nothing.
        core.set_panel_shown(PanelId::Folders, false);
        assert!(!core.toggle_all_panels());
        core.library = None;
    }

    #[test]
    fn multi_window_merge_preserves_independent_panel_edits() {
        let before = AppConfig { panels: default_panels(), ..Default::default() };
        let mut one = before.clone();
        let mut two = before.clone();
        one.panels.iter_mut().find(|s| s.id == PanelId::Folders).unwrap().width = 320.0;
        two.panels.iter_mut().find(|s| s.id == PanelId::Properties).unwrap().shown = false;
        let merged = two.merged_into(&one, &before);
        let folders = merged.panels.iter().find(|s| s.id == PanelId::Folders).unwrap();
        let props = merged.panels.iter().find(|s| s.id == PanelId::Properties).unwrap();
        assert_eq!(folders.width, 320.0);
        assert!(!props.shown);
    }

    #[test]
    fn folders_panel_header_does_not_overlap_at_min_width() {
        let mut core = library_core();
        core.panel_slot_mut(PanelId::Folders).unwrap().width = PANEL_MIN_W;
        let panel = core.sidebar_panel(1200.0, 800.0).unwrap();
        let find = |label: &str| {
            panel.shapes.iter().find_map(|s| match s {
                Shape::Text { rect, text, .. } if text == label => Some(*rect),
                _ => None,
            }).unwrap_or_else(|| panic!("missing {label}"))
        };
        let title = find("Library");
        let add = find("+ Add");
        let close = find("✕");
        let title_end = title.left + text_width("Library", crate::core::paint::TextStyle::Title);
        assert!(title_end <= add.left, "title {title_end} overlaps add {}", add.left);
        assert!(add.right <= close.left, "add {} overlaps close {}", add.right, close.left);
        assert!(close.right <= PANEL_MIN_W);
        core.library = None;
    }
}
