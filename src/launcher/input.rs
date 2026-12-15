//! Pure-Rust keyboard text input model with UTF-8/UTF-16 cursor, selection, and word navigation.

/// Result of handling an input edit or navigation action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputOutcome {
    /// Text content changed (triggers search in Phase 2+).
    pub text_changed: bool,
    /// Caret, selection, or text visually changed and requires repaint.
    pub needs_repaint: bool,
}

impl InputOutcome {
    const NONE: Self = Self {
        text_changed: false,
        needs_repaint: false,
    };
}

/// Text buffer and caret/selection state for the launcher search box.
///
/// Indices (`cursor`, `anchor`) are UTF-8 byte offsets guaranteed to stay on char boundaries.
#[derive(Debug, Clone, Default)]
pub struct SearchInput {
    text: String,
    cursor: usize,
    anchor: usize,
}

impl SearchInput {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Caret position in UTF-16 code units (for DirectWrite `HitTestTextPosition`).
    pub fn cursor_utf16(&self) -> u32 {
        self.text[..self.cursor].encode_utf16().count() as u32
    }

    /// Selection range in UTF-16 code units `(start, length)`, if non-empty.
    pub fn selection_utf16(&self) -> Option<(u32, u32)> {
        if self.cursor == self.anchor {
            return None;
        }
        let (start, end) = self.selection_byte_range();
        let start_u16 = self.text[..start].encode_utf16().count() as u32;
        let len_u16 = self.text[start..end].encode_utf16().count() as u32;
        Some((start_u16, len_u16))
    }

    /// Returns selected UTF-8 slice if a selection is active.
    pub fn selected_text(&self) -> Option<&str> {
        if self.cursor == self.anchor {
            None
        } else {
            let (start, end) = self.selection_byte_range();
            Some(&self.text[start..end])
        }
    }

    fn selection_byte_range(&self) -> (usize, usize) {
        if self.cursor <= self.anchor {
            (self.cursor, self.anchor)
        } else {
            (self.anchor, self.cursor)
        }
    }

    pub fn clear(&mut self) -> InputOutcome {
        if self.text.is_empty() && self.cursor == 0 && self.anchor == 0 {
            return InputOutcome::NONE;
        }
        self.text.clear();
        self.cursor = 0;
        self.anchor = 0;
        InputOutcome {
            text_changed: true,
            needs_repaint: true,
        }
    }

    pub fn select_all(&mut self) -> InputOutcome {
        let len = self.text.len();
        if self.anchor == 0 && self.cursor == len {
            return InputOutcome::NONE;
        }
        self.anchor = 0;
        self.cursor = len;
        InputOutcome {
            text_changed: false,
            needs_repaint: true,
        }
    }

    pub fn insert_char(&mut self, ch: char) -> InputOutcome {
        if ch.is_control() {
            return InputOutcome::NONE;
        }
        let mut buf = [0u8; 4];
        let s = ch.encode_utf8(&mut buf);
        self.insert_str(s)
    }

    pub fn insert_str(&mut self, s: &str) -> InputOutcome {
        // Strip line breaks so single-line search input stays clean on paste.
        let sanitized: String = s.chars().filter(|&c| c != '\r' && c != '\n').collect();
        if sanitized.is_empty() && self.cursor == self.anchor {
            return InputOutcome::NONE;
        }
        self.delete_selection_internal();
        self.text.insert_str(self.cursor, &sanitized);
        self.cursor += sanitized.len();
        self.anchor = self.cursor;
        InputOutcome {
            text_changed: true,
            needs_repaint: true,
        }
    }

    pub fn backspace(&mut self, whole_word: bool) -> InputOutcome {
        if self.cursor != self.anchor {
            self.delete_selection_internal();
            return InputOutcome {
                text_changed: true,
                needs_repaint: true,
            };
        }
        if self.cursor == 0 {
            return InputOutcome::NONE;
        }
        let new_pos = if whole_word {
            self.prev_word_boundary(self.cursor)
        } else {
            self.prev_char_boundary(self.cursor)
        };
        self.text.drain(new_pos..self.cursor);
        self.cursor = new_pos;
        self.anchor = new_pos;
        InputOutcome {
            text_changed: true,
            needs_repaint: true,
        }
    }

    pub fn delete(&mut self, whole_word: bool) -> InputOutcome {
        if self.cursor != self.anchor {
            self.delete_selection_internal();
            return InputOutcome {
                text_changed: true,
                needs_repaint: true,
            };
        }
        if self.cursor >= self.text.len() {
            return InputOutcome::NONE;
        }
        let end_pos = if whole_word {
            self.next_word_boundary(self.cursor)
        } else {
            self.next_char_boundary(self.cursor)
        };
        self.text.drain(self.cursor..end_pos);
        InputOutcome {
            text_changed: true,
            needs_repaint: true,
        }
    }

    pub fn move_left(&mut self, whole_word: bool, extend_selection: bool) -> InputOutcome {
        let new_pos = if !extend_selection && self.cursor != self.anchor {
            self.selection_byte_range().0
        } else if whole_word {
            self.prev_word_boundary(self.cursor)
        } else {
            self.prev_char_boundary(self.cursor)
        };
        self.set_cursor(new_pos, extend_selection)
    }

    pub fn move_right(&mut self, whole_word: bool, extend_selection: bool) -> InputOutcome {
        let new_pos = if !extend_selection && self.cursor != self.anchor {
            self.selection_byte_range().1
        } else if whole_word {
            self.next_word_boundary(self.cursor)
        } else {
            self.next_char_boundary(self.cursor)
        };
        self.set_cursor(new_pos, extend_selection)
    }

    pub fn move_home(&mut self, extend_selection: bool) -> InputOutcome {
        self.set_cursor(0, extend_selection)
    }

    pub fn move_end(&mut self, extend_selection: bool) -> InputOutcome {
        self.set_cursor(self.text.len(), extend_selection)
    }

    /// Sets the caret from a DirectWrite UTF-16 hit-test offset.
    pub fn set_cursor_utf16(&mut self, utf16_offset: u32, extend_selection: bool) -> InputOutcome {
        let byte_pos = self.utf16_to_byte_offset(utf16_offset);
        self.set_cursor(byte_pos, extend_selection)
    }

    fn set_cursor(&mut self, new_pos: usize, extend_selection: bool) -> InputOutcome {
        let prev_cursor = self.cursor;
        let prev_anchor = self.anchor;
        self.cursor = new_pos;
        if !extend_selection {
            self.anchor = new_pos;
        }
        InputOutcome {
            text_changed: false,
            needs_repaint: self.cursor != prev_cursor || self.anchor != prev_anchor,
        }
    }

    fn delete_selection_internal(&mut self) -> bool {
        if self.cursor == self.anchor {
            return false;
        }
        let (start, end) = self.selection_byte_range();
        self.text.drain(start..end);
        self.cursor = start;
        self.anchor = start;
        true
    }

    fn prev_char_boundary(&self, pos: usize) -> usize {
        if pos == 0 {
            return 0;
        }
        let mut idx = pos - 1;
        while idx > 0 && !self.text.is_char_boundary(idx) {
            idx -= 1;
        }
        idx
    }

    fn next_char_boundary(&self, pos: usize) -> usize {
        if pos >= self.text.len() {
            return self.text.len();
        }
        let mut idx = pos + 1;
        while idx < self.text.len() && !self.text.is_char_boundary(idx) {
            idx += 1;
        }
        idx
    }

    fn prev_word_boundary(&self, pos: usize) -> usize {
        let slice = &self.text[..pos];
        let mut chars = slice.char_indices().rev().peekable();
        while let Some(&(_, ch)) = chars.peek() {
            if !ch.is_whitespace() {
                break;
            }
            chars.next();
        }
        let mut target = 0;
        for (idx, ch) in chars {
            if ch.is_whitespace() {
                target = idx + ch.len_utf8();
                break;
            }
        }
        target
    }

    fn next_word_boundary(&self, pos: usize) -> usize {
        let slice = &self.text[pos..];
        let mut chars = slice.char_indices().peekable();
        while let Some(&(_, ch)) = chars.peek() {
            if ch.is_whitespace() {
                break;
            }
            chars.next();
        }
        while let Some(&(_, ch)) = chars.peek() {
            if !ch.is_whitespace() {
                break;
            }
            chars.next();
        }
        match chars.peek() {
            Some(&(rel_idx, _)) => pos + rel_idx,
            None => self.text.len(),
        }
    }

    fn utf16_to_byte_offset(&self, utf16_offset: u32) -> usize {
        let mut seen = 0u32;
        for (byte_idx, ch) in self.text.char_indices() {
            if seen >= utf16_offset {
                return byte_idx;
            }
            seen += ch.len_utf16() as u32;
        }
        self.text.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insert_backspace_and_unicode_handling() {
        let mut input = SearchInput::new();
        input.insert_str("hello 🚀");
        assert_eq!(input.text(), "hello 🚀");
        // Emoji 🚀 takes 2 UTF-16 code units.
        assert_eq!(input.cursor_utf16(), 8);

        let out = input.backspace(false);
        assert!(out.text_changed);
        assert_eq!(input.text(), "hello ");

        input.insert_str("world");
        let out = input.backspace(true);
        assert!(out.text_changed);
        assert_eq!(input.text(), "hello ");
    }

    #[test]
    fn selection_and_clipboard_sanitization() {
        let mut input = SearchInput::new();
        input.insert_str("alpha\r\nbeta");
        assert_eq!(input.text(), "alphabeta");

        input.select_all();
        assert_eq!(input.selected_text(), Some("alphabeta"));
        assert_eq!(input.selection_utf16(), Some((0, 9)));

        input.insert_str("gamma");
        assert_eq!(input.text(), "gamma");
        assert_eq!(input.selected_text(), None);
    }

    #[test]
    fn word_navigation_and_selection_extend() {
        let mut input = SearchInput::new();
        input.insert_str("one two three");
        input.move_left(true, true);
        assert_eq!(input.selected_text(), Some("three"));
        input.move_home(false);
        assert_eq!(input.cursor_utf16(), 0);
        input.move_right(true, false);
        assert_eq!(input.cursor_utf16(), 4);
    }
}
