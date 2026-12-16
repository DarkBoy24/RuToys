//! Pure selection/scroll state for the launcher result list.
//!
//! Kept independent from Win32 so keyboard navigation and mouse selection can be
//! unit tested without creating a window.

use crate::launcher::renderer::MAX_VISIBLE_RESULTS;

/// Selection and scroll offset over a dynamically updated result list.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ResultSelection {
    selected: usize,
    scroll_offset: usize,
}

impl ResultSelection {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn selected(&self) -> usize {
        self.selected
    }

    #[inline]
    pub fn scroll_offset(&self) -> usize {
        self.scroll_offset
    }

    pub fn reset(&mut self) {
        self.selected = 0;
        self.scroll_offset = 0;
    }

    /// Sets the selected row directly (for example from a mouse hit-test).
    pub fn select(&mut self, index: usize, len: usize) {
        if len == 0 {
            self.reset();
            return;
        }
        self.selected = index.min(len - 1);
        self.ensure_visible(len);
    }

    /// Moves selection up one row, wrapping to the last row from the first.
    pub fn move_up(&mut self, len: usize) {
        if len == 0 {
            self.reset();
            return;
        }
        if self.selected == 0 {
            self.selected = len - 1;
        } else {
            self.selected -= 1;
        }
        self.ensure_visible(len);
    }

    /// Moves selection down one row, wrapping to the first row from the last.
    pub fn move_down(&mut self, len: usize) {
        if len == 0 {
            self.reset();
            return;
        }
        if self.selected + 1 >= len {
            self.selected = 0;
        } else {
            self.selected += 1;
        }
        self.ensure_visible(len);
    }

    /// Re-validates selection and scroll after the result count changed.
    pub fn sync_len(&mut self, len: usize) {
        if len == 0 {
            self.reset();
            return;
        }
        if self.selected >= len {
            self.selected = len - 1;
        }
        self.ensure_visible(len);
    }

    /// Adjusts `scroll_offset` so the selected row stays inside the visible window.
    pub fn ensure_visible(&mut self, len: usize) {
        if len == 0 {
            self.reset();
            return;
        }
        let visible = MAX_VISIBLE_RESULTS;
        if self.selected < self.scroll_offset {
            self.scroll_offset = self.selected;
        } else if self.selected >= self.scroll_offset + visible {
            self.scroll_offset = self.selected + 1 - visible;
        }
        let max_offset = len.saturating_sub(visible);
        if self.scroll_offset > max_offset {
            self.scroll_offset = max_offset;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigation_wraps_and_tracks_bounds() {
        let mut sel = ResultSelection::new();
        sel.move_up(0);
        assert_eq!(sel.selected(), 0);

        sel.move_down(3);
        assert_eq!(sel.selected(), 1);
        sel.move_down(3);
        assert_eq!(sel.selected(), 2);
        sel.move_down(3);
        assert_eq!(sel.selected(), 0);
        sel.move_up(3);
        assert_eq!(sel.selected(), 2);

        sel.select(99, 3);
        assert_eq!(sel.selected(), 2);
        sel.select(1, 3);
        assert_eq!(sel.selected(), 1);
    }

    #[test]
    fn scrolling_keeps_selected_row_visible() {
        let total = MAX_VISIBLE_RESULTS + 4;
        let mut sel = ResultSelection::new();
        for _ in 0..MAX_VISIBLE_RESULTS {
            sel.move_down(total);
        }
        assert_eq!(sel.selected(), MAX_VISIBLE_RESULTS);
        assert_eq!(sel.scroll_offset(), 1);
        assert!(sel.selected() < sel.scroll_offset() + MAX_VISIBLE_RESULTS);

        // Wrap to the first row scrolls back to the top.
        sel.select(0, total);
        assert_eq!(sel.scroll_offset(), 0);

        // Jump to the last row scrolls to the bottom window.
        sel.select(total - 1, total);
        assert_eq!(sel.scroll_offset(), total - MAX_VISIBLE_RESULTS);
        assert!(sel.selected() < sel.scroll_offset() + MAX_VISIBLE_RESULTS);

        // Shrinking the list clamps selection and scroll.
        sel.sync_len(2);
        assert_eq!(sel.selected(), 1);
        assert_eq!(sel.scroll_offset(), 0);
        sel.sync_len(0);
        assert_eq!((sel.selected(), sel.scroll_offset()), (0, 0));
    }
}
