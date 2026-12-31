//! The short message at the bottom, on request with a button to undo what it says.

use crate::core::app::AppCore;
use crate::core::paint::{Ink, Panel, TextStyle};
use crate::core::popup::PopupOutcome;
use crate::core::ui::{DipRect, SEARCH_BAR_HEIGHT_DIP, TOOLBAR_HEIGHT_DIP};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const HEIGHT: f32 = 32.0;
const BUTTON_W: f32 = 58.0;
const SHOWN_FOR: Duration = Duration::from_millis(2400);
/// Long enough to notice the mistake and get there with the mouse.
const UNDO_SHOWN_FOR: Duration = Duration::from_secs(8);

#[derive(Debug, Clone, Default)]
pub enum ToastUndo {
    #[default]
    None,
    /// Tag edit or folder removal.
    Default,
    /// Moves files back.
    Move,
    /// Reverts the Rejected flag on auto-hidden photos.
    HiddenRejected(Vec<PathBuf>),
}

#[derive(Debug, Clone)]
pub struct ToastState {
    message: String,
    expires_at: Instant,
    undo: ToastUndo,
    undo_hovered: bool,
}

impl ToastState {
    pub fn show(message: impl Into<String>) -> Self {
        let expires_at = Instant::now() + SHOWN_FOR;
        Self { message: message.into(), expires_at, undo: ToastUndo::None, undo_hovered: false }
    }

    pub fn with_undo(message: impl Into<String>) -> Self {
        let expires_at = Instant::now() + UNDO_SHOWN_FOR;
        Self { expires_at, undo: ToastUndo::Default, ..Self::show(message) }
    }

    pub fn for_move(message: impl Into<String>) -> Self {
        Self { undo: ToastUndo::Move, ..Self::with_undo(message) }
    }

    pub fn for_hidden_rejected(message: impl Into<String>, paths: Vec<PathBuf>) -> Self {
        let expires_at = Instant::now() + UNDO_SHOWN_FOR;
        Self {
            expires_at,
            undo: ToastUndo::HiddenRejected(paths),
            ..Self::show(message)
        }
    }

    pub fn has_undo(&self) -> bool {
        !matches!(self.undo, ToastUndo::None)
    }

    pub fn is_active(&self) -> bool {
        Instant::now() < self.expires_at
    }

    /// When the window has to look at it again.
    pub fn timer(&self) -> Duration {
        self.expires_at.saturating_duration_since(Instant::now()) + Duration::from_millis(50)
    }
}

impl AppCore {
    fn active_toast(&self) -> Option<&ToastState> {
        self.toast.as_ref().filter(|t| t.is_active())
    }

    pub fn has_undo_toast(&self) -> bool {
        self.active_toast().is_some_and(ToastState::has_undo)
    }

    /// The message and its button.
    fn toast_rects(&self, client_w_dip: f32, client_h_dip: f32) -> Option<(DipRect, Option<DipRect>)> {
        let toast = self.active_toast()?;
        let has_undo = toast.has_undo();
        let button_w = if has_undo { BUTTON_W } else { 0.0 };
        let text_w = toast.message.chars().count() as f32 * 7.2 + 32.0;
        let w = (text_w.max(160.0) + button_w).min((client_w_dip - 40.0).max(160.0));
        let bar_h = self.bottom_bar_h_dip();
        let search_h = if self.search_bar.open { SEARCH_BAR_HEIGHT_DIP + 10.0 } else { 0.0 };
        let margin = search_h + if bar_h > 0.0 { bar_h + 16.0 } else { 20.0 };
        let top = (client_h_dip - margin - HEIGHT).max(TOOLBAR_HEIGHT_DIP + 10.0);
        let rect = DipRect::new((client_w_dip - w) * 0.5, top, w, HEIGHT);
        let button = DipRect::new(rect.right - BUTTON_W - 5.0, top + 5.0, BUTTON_W, HEIGHT - 10.0);
        Some((rect, has_undo.then_some(button)))
    }

    /// Whether the mouse is on a message that can be clicked.
    pub(crate) fn is_over_toast(&self, client_w_dip: f32, client_h_dip: f32, x: f32, y: f32) -> bool {
        self.has_undo_toast()
            && self.toast_rects(client_w_dip, client_h_dip).is_some_and(|(rect, _)| rect.contains(x, y))
    }

    pub(crate) fn toast_hover(&mut self, client_w_dip: f32, client_h_dip: f32, x: f32, y: f32) -> bool {
        let rects = self.toast_rects(client_w_dip, client_h_dip);
        let over = rects.and_then(|(_, button)| button).is_some_and(|b| b.contains(x, y));
        self.toast.as_mut().is_some_and(|t| std::mem::replace(&mut t.undo_hovered, over) != over)
    }

    /// Takes back what the message says, if it has a button for that.
    pub fn undo_from_toast(&mut self) -> Option<PopupOutcome> {
        let undo = self.active_toast().map(|t| t.undo.clone())?;
        match undo {
            ToastUndo::None => None,
            ToastUndo::Move => Some(self.undo_move_from_toast()),
            ToastUndo::HiddenRejected(paths) => Some(PopupOutcome::UndoHiddenRejected(paths)),
            ToastUndo::Default => {
                if let Some(undone) = self.undo_folder_removal() {
                    return Some(undone);
                }
                self.plan_tag_undo()
            }
        }
    }

    /// Call before a click goes anywhere else; `None` if it wasn't meant for the message.
    pub fn toast_click(
        &mut self,
        client_w_dip: f32,
        client_h_dip: f32,
        x: f32,
        y: f32,
    ) -> Option<PopupOutcome> {
        if !self.is_over_toast(client_w_dip, client_h_dip, x, y) {
            return None;
        }
        let (_, button) = self.toast_rects(client_w_dip, client_h_dip)?;
        let undone = button.filter(|b| b.contains(x, y)).and_then(|_| self.undo_from_toast());
        Some(undone.unwrap_or_default())
    }

    pub(crate) fn toast_panel(&self, client_w_dip: f32, client_h_dip: f32) -> Option<Panel> {
        let (rect, button) = self.toast_rects(client_w_dip, client_h_dip)?;
        let toast = self.active_toast()?;
        let mut p = Panel { card: rect, shapes: Vec::with_capacity(4) };
        p.boxed(rect, HEIGHT * 0.5, Some(Ink::Toast), Some((Ink::Border, 1.0)));
        let right = button.map_or(rect.right, |b| b.left);
        let text = DipRect::new(rect.left, rect.top, right - rect.left, HEIGHT);
        p.text(text, toast.message.clone(), TextStyle::BodyCenter, Ink::Text);
        if let Some(button) = button {
            let fill = if toast.undo_hovered { Ink::Accent } else { Ink::Pill };
            p.boxed(button, 11.0, Some(fill), Some((Ink::AccentBorder, 1.0)));
            p.text(button, "Undo", TextStyle::SmallCenter, Ink::Text);
        }
        Some(p)
    }
}
