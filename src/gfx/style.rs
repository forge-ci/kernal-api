//! Per-widget styling beyond the theme: button variants, label sizes and
//! which field takes the keyboard.

use super::{Frame, TextStyle};

/// How prominent a [`Frame::button_with`] is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum ButtonKind {
    /// The backend's ordinary button, as [`Frame::button`].
    #[default]
    Standard,
    /// The one action a view is for, filled with the theme accent, as
    /// [`Frame::primary_button`].
    Primary,
    /// A filled, bordered alternative to the primary action, as
    /// [`Frame::secondary_button`].
    Secondary,
    /// A soft fill and no border: present but quiet (a chip, a toolbar
    /// action next to content).
    Subtle,
    /// No fill and no border until hovered: for actions that should stay
    /// out of the way (a row's trailing action, an icon-like control).
    Ghost,
}

impl Frame<'_> {
    /// A button of the given prominence, sized to its text; `true` when
    /// clicked. `Primary` and `Secondary` keep the minimum size of
    /// [`Frame::primary_button`] and [`Frame::secondary_button`].
    pub fn button_with(&mut self, text: &str, kind: ButtonKind) -> bool {
        self.imp.button_with(text, kind)
    }

    /// [`Frame::styled_label`] at `size` logical pixels instead of the
    /// theme's body size: an 11 px section header, a 28 px display heading.
    /// `style.small` is ignored. Not selectable, like `styled_label`.
    pub fn sized_label(&mut self, text: &str, size: f32, style: TextStyle) {
        self.imp.sized_label(text, size, style);
    }

    /// Whether a text field, text area or secret field takes keyboard focus
    /// by itself when nothing has it. On by default, which suits a prompt
    /// window with one field; turn it off in an app with several fields and
    /// direct focus with [`Frame::focus_next_field`]. The setting lasts for
    /// the life of the window, so calling it once is enough.
    pub fn set_auto_focus(&mut self, auto_focus: bool) {
        self.imp.set_auto_focus(auto_focus);
    }

    /// Give keyboard focus to the next text field, text area or secret
    /// field drawn this frame, taking it from whichever widget has it.
    /// Nothing happens if no field is drawn after the call.
    ///
    /// ```no_run
    /// # use kernal_api::gfx::Frame;
    /// # fn ui(frame: &mut Frame<'_>, new_chat: bool, draft: &mut String) {
    /// if new_chat {
    ///     frame.focus_next_field();
    /// }
    /// frame.text_field(draft);
    /// # }
    /// ```
    pub fn focus_next_field(&mut self) {
        self.imp.focus_next_field();
    }
}
