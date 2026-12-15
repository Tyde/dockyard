use ropey::Rope;

/// A bounded, snapshot based undo history for editor text.
///
/// Rope snapshots share their backing storage, so keeping prior versions does
/// not require copying the entire document for each edit.
pub struct History<C: Copy> {
    original: Rope,
    text: Rope,
    undo: Vec<(Rope, C)>,
    redo: Vec<(Rope, C)>,
}

const HISTORY_LIMIT: usize = 100;

impl<C: Copy> History<C> {
    pub fn new(source: &str) -> Self {
        let text = Rope::from_str(source);
        Self {
            original: text.clone(),
            text,
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }

    /// Record the post-edit text, retaining `before` as the cursor to restore
    /// when this edit is undone. Returns false when the text did not change.
    pub fn record(&mut self, source: &str, before: C) -> bool {
        // Match whole Unicode scalars at both ends. Only the replacement
        // needs to be copied into the shared rope.
        let prefix = self
            .text
            .chars()
            .zip(source.chars())
            .take_while(|(a, b)| a == b)
            .count();
        let start = self.text.char_to_byte(prefix);
        let len = self.text.len_chars();
        if prefix == len && start == source.len() {
            return false;
        }
        let suffix = self
            .text
            .chars_at(len)
            .reversed()
            .take(len - prefix)
            .zip(source[start..].chars().rev())
            .take_while(|(a, b)| a == b)
            .count();
        let end = len - suffix;
        let suffix_bytes = self.text.len_bytes() - self.text.char_to_byte(end);
        let mut updated = self.text.clone();
        updated.remove(prefix..end);
        updated.insert(prefix, &source[start..source.len() - suffix_bytes]);

        self.undo.push((self.text.clone(), before));
        if self.undo.len() > HISTORY_LIMIT {
            self.undo.remove(0);
        }
        self.redo.clear();
        self.text = updated;
        true
    }

    pub fn undo(&mut self, current: C) -> Option<(String, C)> {
        let (text, cursor) = self.undo.pop()?;
        self.redo.push((self.text.clone(), current));
        self.text = text;
        Some((self.text.to_string(), cursor))
    }

    pub fn redo(&mut self, current: C) -> Option<(String, C)> {
        let (text, cursor) = self.redo.pop()?;
        self.undo.push((self.text.clone(), current));
        self.text = text;
        Some((self.text.to_string(), cursor))
    }

    pub fn is_dirty(&self) -> bool {
        self.text != self.original
    }

    /// Record the current text as the saved baseline without clearing undo/redo history.
    pub fn mark_saved(&mut self) {
        self.original = self.text.clone();
    }
}

#[cfg(test)]
mod tests {
    use super::History;

    #[test]
    fn undo_redo_restores_text_and_cursor() {
        let mut history = History::new("hello");
        assert!(history.record("hello!", 5));
        assert_eq!(history.undo(6), Some(("hello".into(), 5)));
        assert_eq!(history.redo(5), Some(("hello!".into(), 6)));
    }

    #[test]
    fn unicode_edits_and_dirty_state() {
        let mut history = History::new("a🦀z");
        assert!(history.record("a🐟z", 2));
        assert!(history.is_dirty());
        assert_eq!(history.undo(2), Some(("a🦀z".into(), 2)));
        assert!(!history.is_dirty());
    }

    #[test]
    fn identical_edit_does_not_change_history() {
        let mut history = History::new("same");
        assert!(!history.record("same", 4));
        assert_eq!(history.undo(4), None);
    }

    #[test]
    fn mark_saved_clears_dirty_and_preserves_undo() {
        let mut history = History::new("a");
        assert!(history.record("ab", 1));
        assert!(history.is_dirty());
        history.mark_saved();
        assert!(!history.is_dirty());
        assert_eq!(history.undo(2), Some(("a".into(), 1)));
        assert!(history.is_dirty());
        assert_eq!(history.redo(1), Some(("ab".into(), 2)));
        assert!(!history.is_dirty());
    }
}
