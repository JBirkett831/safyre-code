//! Keyboard shortcuts. In the editor both Ctrl and Super work; inside
//! terminals (and the Claude panel) Ctrl belongs to the terminal and app
//! shortcuts work with Super only.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shortcut {
    Save,
    Find,
    Replace,
    ProjectSearch,
    FileJump,
    ToggleFiles,
    ToggleTerminal,
    ToggleClaude,
    CloseTab,
    NextTab,
    PrevTab,
}

/// Modifier keys held, without GTK types (so the table is testable).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Mods {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    /// Super (or Meta, which some keyboards report instead).
    pub sup: bool,
}

impl Mods {
    pub fn from_gdk(state: gtk::gdk::ModifierType) -> Mods {
        use gtk::gdk::ModifierType as M;
        Mods {
            ctrl: state.contains(M::CONTROL_MASK),
            shift: state.contains(M::SHIFT_MASK),
            alt: state.contains(M::ALT_MASK),
            sup: state.intersects(M::SUPER_MASK | M::META_MASK),
        }
    }
}

/// `key` is the GDK key name (any case). Returns None when the key isn't
/// an app shortcut here and should go to the focused widget.
pub fn route(in_terminal: bool, key: &str, mods: Mods) -> Option<Shortcut> {
    use Shortcut::*;
    let primary = if in_terminal { mods.sup && !mods.ctrl } else { mods.sup || mods.ctrl };
    if !primary || mods.alt {
        return None;
    }
    Some(match (mods.shift, key.to_lowercase().as_str()) {
        (false, "s") => Save,
        (false, "f") => Find,
        (false, "h") => Replace,
        (true, "f") => ProjectSearch,
        (false, "p") => FileJump,
        (false, "b") => ToggleFiles,
        (false, "j") => ToggleTerminal,
        (false, "l") => ToggleClaude,
        (false, "w") => CloseTab,
        (false, "page_down") => NextTab,
        (false, "page_up") => PrevTab,
        _ => return None,
    })
}

/// Text editing that Super does as well as Ctrl (Mac style, as SafNet).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextEdit {
    SelectAll,
    Copy,
    Cut,
    Paste,
    Undo,
    Redo,
}

/// Super+A/C/X/V/Z and Super+Shift+Z, with no Ctrl or Alt.
pub fn text_edit(key: &str, mods: Mods) -> Option<TextEdit> {
    if !mods.sup || mods.ctrl || mods.alt {
        return None;
    }
    Some(match (mods.shift, key.to_lowercase().as_str()) {
        (false, "a") => TextEdit::SelectAll,
        (false, "c") => TextEdit::Copy,
        (false, "x") => TextEdit::Cut,
        (false, "v") => TextEdit::Paste,
        (false, "z") => TextEdit::Undo,
        (true, "z") => TextEdit::Redo,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::Shortcut::*;
    use super::*;

    const CTRL: Mods = Mods { ctrl: true, shift: false, alt: false, sup: false };
    const SUPER: Mods = Mods { ctrl: false, shift: false, alt: false, sup: true };
    const SUPER_SHIFT: Mods = Mods { ctrl: false, shift: true, alt: false, sup: true };
    const CTRL_SHIFT: Mods = Mods { ctrl: true, shift: true, alt: false, sup: false };

    #[test]
    fn route_ctrl_l_in_terminal_goes_to_terminal() {
        assert_eq!(route(true, "l", CTRL), None);
        assert_eq!(route(true, "c", CTRL), None);
        assert_eq!(route(true, "s", CTRL), None);
        assert_eq!(route(true, "F", CTRL_SHIFT), None);
        // in the editor Ctrl works too
        assert_eq!(route(false, "l", CTRL), Some(ToggleClaude));
        assert_eq!(route(false, "s", CTRL), Some(Save));
        assert_eq!(route(false, "F", CTRL_SHIFT), Some(ProjectSearch));
        assert_eq!(route(false, "f", CTRL), Some(Find));
        assert_eq!(route(false, "h", CTRL), Some(Replace));
        assert_eq!(route(false, "p", CTRL), Some(FileJump));
        // plain typing is never a shortcut
        assert_eq!(route(false, "l", Mods::default()), None);
        assert_eq!(route(false, "l", Mods { alt: true, ..CTRL }), None);
    }

    #[test]
    fn route_super_l_toggles_claude_everywhere() {
        for t in [false, true] {
            assert_eq!(route(t, "l", SUPER), Some(ToggleClaude));
            assert_eq!(route(t, "L", SUPER), Some(ToggleClaude));
            assert_eq!(route(t, "b", SUPER), Some(ToggleFiles));
            assert_eq!(route(t, "j", SUPER), Some(ToggleTerminal));
            assert_eq!(route(t, "p", SUPER), Some(FileJump));
            assert_eq!(route(t, "f", SUPER), Some(Find));
            assert_eq!(route(t, "h", SUPER), Some(Replace));
            assert_eq!(route(t, "F", SUPER_SHIFT), Some(ProjectSearch));
            assert_eq!(route(t, "s", SUPER), Some(Save));
            assert_eq!(route(t, "w", SUPER), Some(CloseTab));
            assert_eq!(route(t, "Page_Down", SUPER), Some(NextTab));
            assert_eq!(route(t, "Page_Up", SUPER), Some(PrevTab));
            assert_eq!(route(t, "q", SUPER), None);
        }
    }

    #[test]
    fn super_edits_text() {
        assert_eq!(text_edit("a", SUPER), Some(TextEdit::SelectAll));
        assert_eq!(text_edit("c", SUPER), Some(TextEdit::Copy));
        assert_eq!(text_edit("x", SUPER), Some(TextEdit::Cut));
        assert_eq!(text_edit("v", SUPER), Some(TextEdit::Paste));
        assert_eq!(text_edit("z", SUPER), Some(TextEdit::Undo));
        assert_eq!(text_edit("Z", SUPER_SHIFT), Some(TextEdit::Redo));
        assert_eq!(text_edit("c", CTRL), None, "Ctrl+C is handled by the widget itself");
        assert_eq!(text_edit("c", SUPER_SHIFT), None);
        assert_eq!(text_edit("t", SUPER), None);
    }
}
