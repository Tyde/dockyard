//! Screen 3 (model): rope buffer, tree-sitter-yaml highlighting with incremental reparse,
//! cursor / selection logic. Rendering is in `editor_view.rs`.

use std::time::Instant;

use dockyard_core::HealthClass;
use ropey::Rope;
use spike_data::{ComposeDoc, Edit, Underline};
use tree_sitter::{InputEdit, Node, Parser, Point, Query, QueryCursor, StreamingIterator, Tree};

use crate::ui::Viewport;

pub const LINE_H: f32 = 20.0;

pub struct Hint {
    pub line: usize,
    pub status_text: String,
    pub class: HealthClass,
}

/// Highlight classes stored per byte.
pub const C_DEFAULT: u8 = 0;
pub const C_STRING: u8 = 1;
pub const C_NUMBER: u8 = 2;
pub const C_COMMENT: u8 = 3;
pub const C_KEY: u8 = 4;

pub struct Editor {
    pub rope: Rope,
    parser: Parser,
    tree: Option<Tree>,
    query: Query,
    class_of_capture: Vec<u8>,
    /// Cursor and selection anchor as char indices.
    pub cursor: usize,
    pub anchor: usize,
    pub goal_col: usize,
    pub dragging: bool,
    pub scroll: f32,
    pub hints: Vec<Hint>,
    /// Lines that get a run icon: line 0 (`services:`) and every service line.
    pub run_lines: Vec<usize>,
    pub underline: Underline,
    pub viewport: Viewport,
    pub last_reparse_ms: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
}

impl Editor {
    pub fn new(doc: &ComposeDoc, viewport: Viewport) -> Self {
        let rope = Rope::from_str(&doc.text);
        let lang: tree_sitter::Language = tree_sitter_yaml::LANGUAGE.into();
        let mut parser = Parser::new();
        parser.set_language(&lang).expect("yaml language");
        let query = Query::new(&lang, tree_sitter_yaml::HIGHLIGHTS_QUERY).expect("query");
        let class_of_capture = query
            .capture_names()
            .iter()
            .map(|n| match *n {
                "string" => C_STRING,
                "number" => C_NUMBER,
                "comment" => C_COMMENT,
                "property" => C_KEY,
                _ => C_DEFAULT,
            })
            .collect();
        let mut ed = Self {
            rope,
            parser,
            tree: None,
            query,
            class_of_capture,
            cursor: 0,
            anchor: 0,
            goal_col: 0,
            dragging: false,
            scroll: 0.0,
            hints: doc
                .hints
                .iter()
                .map(|h| Hint {
                    line: h.line,
                    status_text: h.status_text.clone(),
                    class: h.health_class,
                })
                .collect(),
            run_lines: std::iter::once(0)
                .chain(doc.hints.iter().map(|h| h.line))
                .collect(),
            underline: doc.underline.clone(),
            viewport,
            last_reparse_ms: 0.0,
        };
        ed.reparse();
        ed
    }

    fn reparse(&mut self) -> f64 {
        let t = Instant::now();
        let rope = &self.rope;
        let new = self.parser.parse_with_options(
            &mut |byte, _| {
                if byte >= rope.len_bytes() {
                    return &[][..];
                }
                let (chunk, start, _, _) = rope.chunk_at_byte(byte);
                &chunk.as_bytes()[byte - start..]
            },
            self.tree.as_ref(),
            None,
        );
        self.tree = new;
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        self.last_reparse_ms = ms;
        ms
    }

    pub fn line_count(&self) -> usize {
        self.rope.len_lines()
    }

    /// Chars in `line` without the line break.
    pub fn line_len(&self, line: usize) -> usize {
        if line >= self.rope.len_lines() {
            return 0;
        }
        let l = self.rope.line(line);
        let n = l.len_chars();
        if n > 0 && l.char(n - 1) == '\n' {
            n - 1
        } else {
            n
        }
    }

    pub fn line_text(&self, line: usize) -> String {
        let mut s = self.rope.line(line).to_string();
        while s.ends_with(['\n', '\r']) {
            s.pop();
        }
        s
    }

    pub fn pos(&self, idx: usize) -> (usize, usize) {
        let line = self.rope.char_to_line(idx);
        (line, idx - self.rope.line_to_char(line))
    }

    pub fn idx(&self, line: usize, col: usize) -> usize {
        let line = line.min(self.rope.len_lines().saturating_sub(1));
        self.rope.line_to_char(line) + col.min(self.line_len(line))
    }

    pub fn selection(&self) -> Option<(usize, usize)> {
        (self.anchor != self.cursor)
            .then(|| (self.anchor.min(self.cursor), self.anchor.max(self.cursor)))
    }

    pub fn max_scroll(&self) -> f32 {
        (self.line_count() as f32 * LINE_H - self.viewport.get().height).max(0.0)
    }

    pub fn set_scroll(&mut self, px: f32) {
        self.scroll = px.clamp(0.0, self.max_scroll());
    }

    pub fn viewport_lines(&self) -> usize {
        (self.viewport.get().height / LINE_H) as usize
    }

    pub fn ensure_cursor_visible(&mut self) {
        let (line, _) = self.pos(self.cursor);
        let top = line as f32 * LINE_H;
        let h = self.viewport.get().height;
        if top < self.scroll {
            self.scroll = top;
        } else if top + LINE_H > self.scroll + h {
            self.scroll = top + LINE_H - h;
        }
        self.scroll = self.scroll.clamp(0.0, self.max_scroll());
    }

    /// Replaces `del` chars at char index `start` with `ins`; incremental reparse; returns the
    /// reparse time in ms.
    pub fn replace(&mut self, start: usize, del: usize, ins: &str) -> f64 {
        let end = (start + del).min(self.rope.len_chars());
        let (sl, sc) = self.pos(start);
        let start_byte = self.rope.char_to_byte(start);
        let old_end_byte = self.rope.char_to_byte(end);
        let (el, _) = self.pos(end);
        let old_end_col = old_end_byte - self.rope.line_to_byte(el);
        let start_pos = Point::new(sl, start_byte - self.rope.line_to_byte(sl));
        let old_end_pos = Point::new(el, old_end_col);
        let removed_nl = el - sl;
        if end > start {
            self.rope.remove(start..end);
        }
        if !ins.is_empty() {
            self.rope.insert(start, ins);
        }
        let new_end_byte = start_byte + ins.len();
        let nl = line_breaks(ins);
        let nel = self.rope.byte_to_line(new_end_byte);
        let new_end_pos = Point::new(nel, new_end_byte - self.rope.line_to_byte(nel));
        if let Some(tree) = self.tree.as_mut() {
            tree.edit(&InputEdit {
                start_byte,
                old_end_byte,
                new_end_byte,
                start_position: start_pos,
                old_end_position: old_end_pos,
                new_end_position: new_end_pos,
            });
        }
        self.shift_lines(sl, sc, removed_nl, nl);
        self.reparse()
    }

    fn shift_lines(&mut self, line: usize, col: usize, removed: usize, added: usize) {
        let adj = |l: &mut usize| {
            if *l > line {
                *l = (*l + added).saturating_sub(removed.min(*l - line));
            } else if *l == line && col == 0 && added > 0 {
                *l += added;
            }
        };
        if removed == 0 && added == 0 {
            return;
        }
        for h in &mut self.hints {
            adj(&mut h.line);
        }
        for l in &mut self.run_lines {
            adj(l);
        }
        adj(&mut self.underline.line);
    }

    pub fn insert_text(&mut self, s: &str) -> f64 {
        let (start, del) = match self.selection() {
            Some((a, b)) => (a, b - a),
            None => (self.cursor, 0),
        };
        let ms = self.replace(start, del, s);
        self.cursor = start + s.chars().count();
        self.anchor = self.cursor;
        self.update_goal();
        self.ensure_cursor_visible();
        ms
    }

    pub fn backspace(&mut self) -> f64 {
        if let Some((a, b)) = self.selection() {
            let ms = self.replace(a, b - a, "");
            self.cursor = a;
            self.anchor = a;
            self.update_goal();
            return ms;
        }
        if self.cursor == 0 {
            return 0.0;
        }
        let ms = self.replace(self.cursor - 1, 1, "");
        self.cursor -= 1;
        self.anchor = self.cursor;
        self.update_goal();
        self.ensure_cursor_visible();
        ms
    }

    pub fn delete(&mut self) -> f64 {
        if self.selection().is_some() {
            return self.backspace();
        }
        if self.cursor >= self.rope.len_chars() {
            return 0.0;
        }
        self.replace(self.cursor, 1, "")
    }

    fn update_goal(&mut self) {
        self.goal_col = self.pos(self.cursor).1;
    }

    pub fn move_cursor(&mut self, dir: Dir, shift: bool) {
        let (line, col) = self.pos(self.cursor);
        let page = self.viewport_lines().max(1);
        let mut keep_goal = false;
        let new = match dir {
            Dir::Left => match (self.selection(), shift) {
                (Some((a, _)), false) => a,
                _ => self.cursor.saturating_sub(1),
            },
            Dir::Right => match (self.selection(), shift) {
                (Some((_, b)), false) => b,
                _ => (self.cursor + 1).min(self.rope.len_chars()),
            },
            Dir::Up | Dir::Down | Dir::PageUp | Dir::PageDown => {
                keep_goal = true;
                let target = match dir {
                    Dir::Up => line.saturating_sub(1),
                    Dir::Down => (line + 1).min(self.line_count() - 1),
                    Dir::PageUp => line.saturating_sub(page),
                    _ => (line + page).min(self.line_count() - 1),
                };
                self.idx(target, self.goal_col)
            }
            Dir::Home => self.idx(line, 0),
            Dir::End => self.idx(line, self.line_len(line)),
        };
        let _ = col;
        self.cursor = new;
        if !shift {
            self.anchor = new;
        }
        if !keep_goal {
            self.update_goal();
        }
        self.ensure_cursor_visible();
    }

    pub fn click(&mut self, line: usize, col: usize, shift: bool) {
        self.cursor = self.idx(line, col);
        if !shift {
            self.anchor = self.cursor;
        }
        self.dragging = true;
        self.update_goal();
    }

    pub fn drag(&mut self, line: usize, col: usize) {
        self.cursor = self.idx(line, col);
        self.update_goal();
    }

    /// Applies one scripted edit at its position and puts the cursor after the inserted text.
    pub fn apply_script_edit(&mut self, e: &Edit) -> f64 {
        let start = self.idx(e.line, e.col);
        let ms = self.replace(start, e.delete, &e.insert);
        self.cursor = start + e.insert.chars().count();
        self.anchor = self.cursor;
        self.update_goal();
        self.ensure_cursor_visible();
        ms
    }

    /// Per-byte highlight classes for lines `first..=last` (one `Vec<u8>` per line).
    pub fn highlight(&self, first: usize, last: usize) -> Vec<Vec<u8>> {
        let last = last.min(self.line_count().saturating_sub(1));
        let mut out: Vec<Vec<u8>> = (first..=last)
            .map(|l| vec![C_DEFAULT; self.rope.line(l).len_bytes()])
            .collect();
        let Some(tree) = &self.tree else { return out };
        let start_byte = self.rope.line_to_byte(first);
        let end_byte = if last + 1 < self.line_count() {
            self.rope.line_to_byte(last + 1)
        } else {
            self.rope.len_bytes()
        };
        let mut qc = QueryCursor::new();
        qc.set_byte_range(start_byte..end_byte);
        let rope = &self.rope;
        let mut caps = qc.captures(&self.query, tree.root_node(), |n: Node| {
            rope.byte_slice(n.byte_range()).chunks().map(str::as_bytes)
        });
        while let Some((m, ci)) = caps.next() {
            let cap = m.captures()[*ci];
            let class = self.class_of_capture[cap.index as usize];
            if class == C_DEFAULT {
                continue;
            }
            let r = cap.node.byte_range();
            let (sl, el) = (
                cap.node.start_position().row.max(first),
                cap.node.end_position().row.min(last),
            );
            for l in sl..=el {
                let ls = self.rope.line_to_byte(l);
                let arr = &mut out[l - first];
                let a = r.start.saturating_sub(ls).min(arr.len());
                let b = r.end.saturating_sub(ls).min(arr.len());
                for slot in &mut arr[a..b] {
                    if *slot != C_KEY {
                        *slot = class;
                    }
                }
            }
        }
        out
    }
}

fn line_breaks(s: &str) -> usize {
    s.bytes().filter(|b| *b == b'\n').count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::new_viewport;

    #[test]
    fn incremental_matches_fresh_parse_and_hints_shift() {
        let doc = spike_data::compose_doc(250);
        let mut ed = Editor::new(&doc, new_viewport());
        let hint_before = ed.hints.last().unwrap().line;
        let script = spike_data::yaml::typing_script(&doc);
        for e in &script {
            ed.apply_script_edit(e);
        }
        let mut fresh = Parser::new();
        fresh
            .set_language(&tree_sitter_yaml::LANGUAGE.into())
            .unwrap();
        let text = ed.rope.to_string();
        let t = fresh.parse(&text, None).unwrap();
        assert_eq!(
            ed.tree.as_ref().unwrap().root_node().to_sexp(),
            t.root_node().to_sexp()
        );
        // five lines were inserted before service #101 (index 100 and below shift by 5 or less)
        let lines: Vec<&str> = text.split('\n').collect();
        for h in &ed.hints {
            assert!(lines[h.line].starts_with("  ") && lines[h.line].ends_with(':'));
        }
        assert!(ed.hints.last().unwrap().line >= hint_before + 5);
        let ul = &ed.underline;
        assert!(lines[ul.line].contains("mem_limit"));
    }

    #[test]
    fn typing_and_selection() {
        let doc = spike_data::compose_doc(3);
        let mut ed = Editor::new(&doc, new_viewport());
        ed.insert_text("# hi");
        assert!(ed.line_text(0).starts_with("# hi"));
        ed.move_cursor(Dir::Left, true);
        assert_eq!(ed.selection(), Some((3, 4)));
        ed.backspace();
        assert!(ed.line_text(0).starts_with("# h"));
        let hl = ed.highlight(0, 1);
        assert_eq!(hl[0][0], C_COMMENT);
    }
}
