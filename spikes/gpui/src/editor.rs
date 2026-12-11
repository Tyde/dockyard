//! Screen 3: YAML editor on a ropey buffer with incremental tree-sitter highlighting.

use std::ops::Range;
use std::time::{Duration, Instant};

use gpui::{
    App, Bounds, ClipboardItem, Context, ElementId, ElementInputHandler, Entity,
    EntityInputHandler, FocusHandle, Focusable, GlobalElementId, InspectorElementId,
    InteractiveElement, IntoElement, KeyBinding, LayoutId, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point, Render, ScrollEvent, ShapedLine,
    SharedString, Style, Styled, TextAlign, TextRun, UTF16Selection, UnderlineStyle, Window,
    actions, div, fill, font, point, px, quad, relative, size,
};
use ropey::Rope;
use spike_data::{ComposeDoc, Edit, ServiceHint, Underline};
use tree_sitter::{InputEdit, Node, Parser, Point as TsPoint, Tree};

use crate::theme::{c, theme};

pub const LINE_H: f32 = 19.0;
const GUTTER_NUM_RIGHT: f32 = 40.0;
const TEXT_X: f32 = 72.0;

actions!(
    editor,
    [
        Backspace,
        Delete,
        Enter,
        Left,
        Right,
        Up,
        Down,
        SelectLeft,
        SelectRight,
        SelectUp,
        SelectDown,
        Home,
        End,
        SelectAll,
        Copy,
        Cut,
        Paste,
    ]
);

pub fn bind_keys(cx: &mut App) {
    let ctx = Some("Editor");
    cx.bind_keys([
        KeyBinding::new("backspace", Backspace, ctx),
        KeyBinding::new("delete", Delete, ctx),
        KeyBinding::new("enter", Enter, ctx),
        KeyBinding::new("left", Left, ctx),
        KeyBinding::new("right", Right, ctx),
        KeyBinding::new("up", Up, ctx),
        KeyBinding::new("down", Down, ctx),
        KeyBinding::new("shift-left", SelectLeft, ctx),
        KeyBinding::new("shift-right", SelectRight, ctx),
        KeyBinding::new("shift-up", SelectUp, ctx),
        KeyBinding::new("shift-down", SelectDown, ctx),
        KeyBinding::new("home", Home, ctx),
        KeyBinding::new("end", End, ctx),
        KeyBinding::new("cmd-a", SelectAll, ctx),
        KeyBinding::new("cmd-c", Copy, ctx),
        KeyBinding::new("cmd-x", Cut, ctx),
        KeyBinding::new("cmd-v", Paste, ctx),
    ]);
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Key,
    Str,
    Num,
    Comment,
}

pub struct EditorView {
    rope: Rope,
    parser: Parser,
    tree: Tree,
    /// Selection anchor and head, in chars.
    anchor: usize,
    head: usize,
    marked: Option<Range<usize>>,
    scroll_y: f32,
    viewport: gpui::Size<Pixels>,
    hint_lines: Vec<usize>,
    hints: Vec<ServiceHint>,
    underline: Underline,
    run_lines: Vec<usize>,
    pub focus: FocusHandle,
    last_lines: Vec<(usize, ShapedLine)>,
    last_bounds: Option<Bounds<Pixels>>,
    selecting: bool,
    want_col: Option<usize>,
}

fn ts_point(rope: &Rope, byte: usize) -> TsPoint {
    let row = rope.byte_to_line(byte);
    TsPoint {
        row,
        column: byte - rope.line_to_byte(row),
    }
}

fn parse(parser: &mut Parser, rope: &Rope, old: Option<&Tree>) -> Tree {
    let len = rope.len_bytes();
    parser
        .parse_with_options(
            &mut |off, _| {
                if off >= len {
                    &[][..]
                } else {
                    let (chunk, start, _, _) = rope.chunk_at_byte(off);
                    &chunk.as_bytes()[off - start..]
                }
            },
            old,
            None,
        )
        .expect("yaml parse")
}

impl EditorView {
    pub fn new(doc: ComposeDoc, cx: &mut Context<Self>) -> Self {
        let rope = Rope::from_str(&doc.text);
        let mut parser = Parser::new();
        parser
            .set_language(&tree_sitter_yaml::LANGUAGE.into())
            .expect("yaml language");
        let tree = parse(&mut parser, &rope, None);
        let hint_lines = doc.hints.iter().map(|h| h.line).collect();
        let mut run_lines: Vec<usize> = vec![0];
        run_lines.extend(doc.hints.iter().map(|h| h.line));
        Self {
            rope,
            parser,
            tree,
            anchor: 0,
            head: 0,
            marked: None,
            scroll_y: 0.0,
            viewport: size(px(0.), px(0.)),
            hint_lines,
            hints: doc.hints,
            underline: doc.underline,
            run_lines,
            focus: cx.focus_handle(),
            last_lines: Vec::new(),
            last_bounds: None,
            selecting: false,
            want_col: None,
        }
    }

    pub fn line_count(&self) -> usize {
        self.rope.len_lines()
    }

    pub fn viewport_lines(&self) -> usize {
        (f32::from(self.viewport.height) / LINE_H).floor() as usize
    }

    pub fn set_scroll_lines(&mut self, lines: f64, cx: &mut Context<Self>) {
        self.scroll_y = lines as f32 * LINE_H;
        self.clamp_scroll();
        cx.notify();
    }

    fn clamp_scroll(&mut self) {
        let max = (self.line_count() as f32 * LINE_H - f32::from(self.viewport.height)).max(0.0);
        self.scroll_y = self.scroll_y.clamp(0.0, max);
    }

    fn line_text(&self, l: usize) -> String {
        let mut s = self.rope.line(l).to_string();
        while s.ends_with('\n') || s.ends_with('\r') {
            s.pop();
        }
        s
    }

    fn line_col(&self, ch: usize) -> (usize, usize) {
        let l = self.rope.char_to_line(ch);
        (l, ch - self.rope.line_to_char(l))
    }

    fn line_len_chars(&self, l: usize) -> usize {
        self.line_text(l).chars().count()
    }

    /// Replaces the char range, edits the tree, reparses incrementally, returns the reparse time.
    pub fn replace_range(&mut self, range: Range<usize>, text: &str) -> Duration {
        let (start, end) = (range.start, range.end);
        let start_byte = self.rope.char_to_byte(start);
        let old_end_byte = self.rope.char_to_byte(end);
        let start_position = ts_point(&self.rope, start_byte);
        let old_end_position = ts_point(&self.rope, old_end_byte);
        let start_line = self.rope.char_to_line(start);
        let removed_nl = self
            .rope
            .slice(start..end)
            .chars()
            .filter(|&c| c == '\n')
            .count();
        self.rope.remove(start..end);
        self.rope.insert(start, text);
        let added_nl = text.chars().filter(|&c| c == '\n').count();
        let new_end_byte = start_byte + text.len();
        let new_end_position = ts_point(&self.rope, new_end_byte);
        self.tree.edit(&InputEdit {
            start_byte,
            old_end_byte,
            new_end_byte,
            start_position,
            old_end_position,
            new_end_position,
        });
        let t = Instant::now();
        self.tree = parse(&mut self.parser, &self.rope, Some(&self.tree));
        let dur = t.elapsed();
        if added_nl != removed_nl {
            let delta = added_nl as isize - removed_nl as isize;
            let shift = |l: &mut usize| {
                if *l > start_line {
                    *l = (*l as isize + delta).max(0) as usize;
                }
            };
            self.hint_lines.iter_mut().for_each(shift);
            self.run_lines.iter_mut().for_each(shift);
            shift(&mut self.underline.line);
        }
        let caret = start + text.chars().count();
        self.anchor = caret;
        self.head = caret;
        dur
    }

    /// Bench hook: applies one scripted edit at its position, scrolls to it, returns reparse time.
    pub fn apply_script_edit(&mut self, e: &Edit, cx: &mut Context<Self>) -> Duration {
        let start = self.rope.line_to_char(e.line) + e.col;
        let d = self.replace_range(start..start + e.delete, &e.insert);
        self.ensure_cursor_visible();
        cx.notify();
        d
    }

    fn ensure_cursor_visible(&mut self) {
        let (l, _) = self.line_col(self.head);
        let top = l as f32 * LINE_H;
        let h = f32::from(self.viewport.height);
        if h <= 0.0 {
            return;
        }
        if top < self.scroll_y {
            self.scroll_y = top;
        } else if top + LINE_H > self.scroll_y + h {
            self.scroll_y = top + LINE_H - h;
        }
        self.clamp_scroll();
    }

    // ---- highlighting ------------------------------------------------------------------

    fn walk(
        &self,
        node: Node,
        range: &Range<usize>,
        in_key: bool,
        out: &mut Vec<(usize, usize, Kind)>,
    ) {
        if node.end_byte() <= range.start || node.start_byte() >= range.end {
            return;
        }
        let (s, e) = (node.start_byte(), node.end_byte());
        match node.kind() {
            "comment" => {
                out.push((s, e, Kind::Comment));
                return;
            }
            "double_quote_scalar" | "single_quote_scalar" => {
                out.push((s, e, if in_key { Kind::Key } else { Kind::Str }));
                return;
            }
            "integer_scalar" | "float_scalar" => {
                out.push((s, e, if in_key { Kind::Key } else { Kind::Num }));
                return;
            }
            "string_scalar" => {
                let kind = if in_key {
                    Kind::Key
                } else {
                    let text = self.rope.byte_slice(s..e).to_string();
                    let numeric = text.starts_with(|c: char| c.is_ascii_digit())
                        && !text.contains([':', '/', '.', '-']);
                    if numeric { Kind::Num } else { Kind::Str }
                };
                out.push((s, e, kind));
                return;
            }
            _ => {}
        }
        let mut cur = node.walk();
        if cur.goto_first_child() {
            loop {
                let key = in_key || cur.field_name() == Some("key");
                self.walk(cur.node(), range, key, out);
                if !cur.goto_next_sibling() {
                    break;
                }
            }
        }
    }

    // ---- cursor / selection ------------------------------------------------------------

    fn move_to(&mut self, ch: usize, select: bool, keep_col: bool, cx: &mut Context<Self>) {
        let ch = ch.min(self.rope.len_chars());
        self.head = ch;
        if !select {
            self.anchor = ch;
        }
        if !keep_col {
            self.want_col = None;
        }
        self.ensure_cursor_visible();
        cx.notify();
    }

    fn move_horizontal(&mut self, delta: isize, select: bool, cx: &mut Context<Self>) {
        let target = if !select && self.anchor != self.head {
            if delta < 0 {
                self.anchor.min(self.head)
            } else {
                self.anchor.max(self.head)
            }
        } else {
            (self.head as isize + delta).clamp(0, self.rope.len_chars() as isize) as usize
        };
        self.move_to(target, select, false, cx);
    }

    fn move_vertical(&mut self, delta: isize, select: bool, cx: &mut Context<Self>) {
        let (l, col) = self.line_col(self.head);
        let want = *self.want_col.get_or_insert(col);
        let nl = (l as isize + delta).clamp(0, self.rope.len_lines() as isize - 1) as usize;
        let target = self.rope.line_to_char(nl) + want.min(self.line_len_chars(nl));
        self.move_to(target, select, true, cx);
    }

    fn selection(&self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }

    fn edit_selection(&mut self, text: &str, cx: &mut Context<Self>) {
        let r = self.selection();
        self.replace_range(r, text);
        self.want_col = None;
        self.ensure_cursor_visible();
        cx.notify();
    }

    fn pos_to_char(&self, p: Point<Pixels>) -> usize {
        let Some(b) = self.last_bounds else { return 0 };
        let y = f32::from(p.y - b.top()) + self.scroll_y;
        let line = ((y / LINE_H).floor().max(0.0) as usize).min(self.rope.len_lines() - 1);
        let col_chars = self
            .last_lines
            .iter()
            .find(|(l, _)| *l == line)
            .map_or(0, |(_, sl)| {
                let byte = sl.closest_index_for_x(p.x - b.left() - px(TEXT_X));
                sl.text[..byte.min(sl.text.len())].chars().count()
            });
        self.rope.line_to_char(line) + col_chars.min(self.line_len_chars(line))
    }

    // ---- utf16 helpers for the platform input handler ----------------------------------

    fn range_from_utf16(&self, r: &Range<usize>) -> Range<usize> {
        let n = self.rope.len_utf16_cu();
        self.rope.utf16_cu_to_char(r.start.min(n))..self.rope.utf16_cu_to_char(r.end.min(n))
    }

    fn range_to_utf16(&self, r: &Range<usize>) -> Range<usize> {
        self.rope.char_to_utf16_cu(r.start)..self.rope.char_to_utf16_cu(r.end)
    }
}

impl Focusable for EditorView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl EntityInputHandler for EditorView {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let r = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&r));
        Some(self.rope.slice(r).to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selection()),
            reversed: self.head < self.anchor,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked.as_ref().map(|r| self.range_to_utf16(r))
    }

    fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        self.marked = None;
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let r = range_utf16
            .map(|r| self.range_from_utf16(&r))
            .or(self.marked.clone())
            .unwrap_or_else(|| self.selection());
        self.replace_range(r, new_text);
        self.marked = None;
        self.want_col = None;
        self.ensure_cursor_visible();
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let r = range_utf16
            .map(|r| self.range_from_utf16(&r))
            .or(self.marked.clone())
            .unwrap_or_else(|| self.selection());
        let start = r.start;
        self.replace_range(r, new_text);
        let n = new_text.chars().count();
        self.marked = (n > 0).then_some(start..start + n);
        if let Some(sel) = new_selected_range_utf16 {
            let base = self.rope.char_to_utf16_cu(start);
            let r = self.range_from_utf16(&(base + sel.start..base + sel.end));
            self.anchor = r.start;
            self.head = r.end;
        }
        self.ensure_cursor_visible();
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        _element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let b = self.last_bounds?;
        let r = self.range_from_utf16(&range_utf16);
        let (l, col) = self.line_col(r.start);
        let (_, sl) = self.last_lines.iter().find(|(x, _)| *x == l)?;
        let byte = self
            .line_text(l)
            .char_indices()
            .nth(col)
            .map_or(sl.text.len(), |(i, _)| i);
        let x = b.left() + px(TEXT_X) + sl.x_for_index(byte);
        let y = b.top() + px(l as f32 * LINE_H - self.scroll_y);
        Some(Bounds::new(point(x, y), size(px(8.), px(LINE_H))))
    }

    fn character_index_for_point(
        &mut self,
        p: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let ch = self.pos_to_char(p);
        Some(self.rope.char_to_utf16_cu(ch))
    }
}

// ---- element ---------------------------------------------------------------------------

struct EditorElement {
    editor: Entity<EditorView>,
}

struct Prepaint {
    lines: Vec<(usize, ShapedLine)>,
    first_line: usize,
}

impl gpui::Element for EditorElement {
    type RequestLayoutState = ();
    type PrepaintState = Prepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _rl: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Prepaint {
        let t = theme();
        let ed = self.editor.read(cx);
        let total = ed.rope.len_lines();
        let first = ((ed.scroll_y / LINE_H).floor() as usize).min(total.saturating_sub(1));
        let visible = (f32::from(bounds.size.height) / LINE_H).ceil() as usize + 1;
        let last = (first + visible).min(total);
        let b0 = ed.rope.line_to_byte(first);
        let b1 = if last >= total {
            ed.rope.len_bytes()
        } else {
            ed.rope.line_to_byte(last)
        };
        let mut spans = Vec::new();
        ed.walk(ed.tree.root_node(), &(b0..b1), false, &mut spans);

        let code = font(t.fonts.code_family);
        let size_px = px(t.fonts.code_size);
        let mut si = 0;
        let mut lines = Vec::with_capacity(last - first);
        for l in first..last {
            let text = ed.line_text(l);
            let ls = ed.rope.line_to_byte(l);
            let le = ls + text.len();
            while si < spans.len() && spans[si].1 <= ls {
                si += 1;
            }
            let mk = |len: usize, color: gpui::Hsla| TextRun {
                len,
                font: code.clone(),
                color,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            // Underline range as byte offsets within the line.
            let ul = (l == ed.underline.line).then(|| {
                let bi = |col: usize| text.char_indices().nth(col).map_or(text.len(), |(i, _)| i);
                bi(ed.underline.start_col)..bi(ed.underline.end_col)
            });
            // Segments: (start, end, colour) covering the whole line.
            let mut segs: Vec<(usize, usize, gpui::Hsla)> = Vec::new();
            let mut pos = ls;
            for &(s, e, k) in &spans[si..] {
                if s >= le {
                    break;
                }
                let (s, e) = (s.max(ls), e.min(le));
                if s > pos {
                    segs.push((pos, s, c(t.text.editor)));
                }
                let col = match k {
                    Kind::Key => t.syntax.key,
                    Kind::Str => t.syntax.string,
                    Kind::Num => t.syntax.number,
                    Kind::Comment => t.syntax.comment,
                };
                segs.push((s, e, c(col)));
                pos = e;
            }
            if pos < le {
                segs.push((pos, le, c(t.text.editor)));
            }
            let mut runs: Vec<TextRun> = Vec::new();
            for (s, e, col) in segs {
                let (s, e) = (s - ls, e - ls);
                match &ul {
                    Some(u) if u.start < e && u.end > s => {
                        let (a, b) = (u.start.max(s), u.end.min(e));
                        if a > s {
                            runs.push(mk(a - s, col));
                        }
                        let mut r = mk(b - a, col);
                        r.underline = Some(UnderlineStyle {
                            color: Some(c(t.status.error)),
                            thickness: px(1.),
                            wavy: true,
                        });
                        runs.push(r);
                        if e > b {
                            runs.push(mk(e - b, col));
                        }
                    }
                    _ => runs.push(mk(e - s, col)),
                }
            }
            let shaped =
                window
                    .text_system()
                    .shape_line(SharedString::from(text), size_px, &runs, None);
            lines.push((l, shaped));
        }
        Prepaint {
            lines,
            first_line: first,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _rl: &mut (),
        pre: &mut Prepaint,
        window: &mut Window,
        cx: &mut App,
    ) {
        let t = theme();
        let (focus, scroll_y, head, sel, hint_lines, run_lines, underline, hints, rope) = {
            let ed = self.editor.read(cx);
            (
                ed.focus.clone(),
                ed.scroll_y,
                ed.head,
                ed.selection(),
                ed.hint_lines.clone(),
                ed.run_lines.clone(),
                ed.underline.clone(),
                ed.hints.clone(),
                ed.rope.clone(),
            )
        };
        window.handle_input(
            &focus,
            ElementInputHandler::new(bounds, self.editor.clone()),
            cx,
        );
        window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
            let head_line = rope.char_to_line(head);
            let line_h = px(LINE_H);
            let ui = font(t.fonts.ui_family);
            let code = font(t.fonts.code_family);
            let y_of = |l: usize| bounds.top() + px(l as f32 * LINE_H - scroll_y);
            let text_x = bounds.left() + px(TEXT_X);
            // current line background
            window.paint_quad(fill(
                Bounds::new(
                    point(bounds.left(), y_of(head_line)),
                    size(bounds.size.width, line_h),
                ),
                c(t.bg.current_line),
            ));
            // selection
            if !sel.is_empty() {
                let sl = rope.char_to_line(sel.start);
                let el = rope.char_to_line(sel.end);
                for (l, sh) in pre.lines.iter().filter(|(l, _)| (sl..=el).contains(l)) {
                    let text = &sh.text;
                    let ls = rope.line_to_char(*l);
                    let to_byte =
                        |ch: usize| text.char_indices().nth(ch).map_or(text.len(), |(i, _)| i);
                    let a = if *l == sl { to_byte(sel.start - ls) } else { 0 };
                    let b = if *l == el {
                        to_byte(sel.end - ls)
                    } else {
                        text.len()
                    };
                    let mut x1 = sh.x_for_index(b);
                    if *l != el {
                        x1 += px(6.);
                    }
                    window.paint_quad(fill(
                        Bounds::new(
                            point(text_x + sh.x_for_index(a), y_of(*l)),
                            size(x1 - sh.x_for_index(a), line_h),
                        ),
                        c(t.bg.selection),
                    ));
                }
            }
            // lines, gutter, hints
            let num_size = px(t.fonts.code_size);
            for (l, sh) in &pre.lines {
                let y = y_of(*l);
                sh.paint(point(text_x, y), line_h, TextAlign::Left, None, window, cx)
                    .ok();
                // line number
                let label = (l + 1).to_string();
                let col = if *l == head_line {
                    t.text.secondary
                } else {
                    t.text.line_number
                };
                let run = TextRun {
                    len: label.len(),
                    font: code.clone(),
                    color: c(col),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let ns = window
                    .text_system()
                    .shape_line(label.into(), num_size, &[run], None);
                ns.paint(
                    point(bounds.left() + px(GUTTER_NUM_RIGHT) - ns.width(), y),
                    line_h,
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                )
                .ok();
                // run icon
                let is_underline = *l == underline.line && !underline.message.is_empty();
                if run_lines.binary_search(l).is_ok() {
                    let r = TextRun {
                        len: "▶".len(),
                        font: ui.clone(),
                        color: c(t.status.ok),
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    let ic = window
                        .text_system()
                        .shape_line("▶".into(), px(10.), &[r], None);
                    ic.paint(
                        point(
                            bounds.left() + px(44.) + (px(22.) - ic.width()) / 2.,
                            y + px(2.),
                        ),
                        line_h,
                        TextAlign::Left,
                        None,
                        window,
                        cx,
                    )
                    .ok();
                }
                // inline hint pill
                let hint = hint_lines
                    .binary_search(l)
                    .ok()
                    .map(|i| (hints[i].status_text.clone(), Some(hints[i].health_class)))
                    .or_else(|| is_underline.then(|| (underline.message.clone(), None)));
                if let Some((text, class)) = hint {
                    let fg = if class.is_none() {
                        t.text.error
                    } else {
                        t.text.secondary
                    };
                    let r = TextRun {
                        len: text.len(),
                        font: ui.clone(),
                        color: c(fg),
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    let hs = window
                        .text_system()
                        .shape_line(text.into(), px(11.), &[r], None);
                    let has_dot = class.is_some();
                    let w = px(6.) * 2. + hs.width() + if has_dot { px(11.) } else { px(0.) };
                    let x = text_x + sh.width() + px(14.);
                    let hb = Bounds::new(point(x, y + px(1.5)), size(w, px(16.)));
                    let exited = hint_exited(class, &hs.text);
                    let border = if class.is_none() || exited {
                        t.border.error_hint
                    } else {
                        t.border.divider
                    };
                    window.paint_quad(quad(
                        hb,
                        px(4.),
                        c(t.bg.panel),
                        px(1.),
                        c(border),
                        gpui::BorderStyle::Solid,
                    ));
                    let mut tx = x + px(6.);
                    if let Some(cl) = class {
                        let dot_b =
                            Bounds::new(point(tx, y + px(1.5) + px(5.)), size(px(6.), px(6.)));
                        let col = match cl {
                            dockyard_core::HealthClass::Ok => t.status.ok,
                            dockyard_core::HealthClass::Warn => t.status.warn,
                            dockyard_core::HealthClass::Error => t.status.error,
                            dockyard_core::HealthClass::Neutral => t.text.muted,
                        };
                        if exited {
                            window.paint_quad(quad(
                                dot_b,
                                px(3.),
                                gpui::transparent_black(),
                                px(1.5),
                                c(t.status.error),
                                gpui::BorderStyle::Solid,
                            ));
                        } else {
                            window.paint_quad(fill(dot_b, c(col)).corner_radii(px(3.)));
                        }
                        tx += px(11.);
                    }
                    hs.paint(
                        point(tx, y + px(1.5) + px(1.)),
                        px(14.),
                        TextAlign::Left,
                        None,
                        window,
                        cx,
                    )
                    .ok();
                }
            }
            // gutter divider-less; caret
            if focus.is_focused(window)
                && let Some((_, sh)) = pre.lines.iter().find(|(l, _)| *l == head_line)
            {
                let ls = rope.line_to_char(head_line);
                let col = head - ls;
                let byte = sh
                    .text
                    .char_indices()
                    .nth(col)
                    .map_or(sh.text.len(), |(i, _)| i);
                window.paint_quad(fill(
                    Bounds::new(
                        point(text_x + sh.x_for_index(byte), y_of(head_line)),
                        size(px(2.), line_h),
                    ),
                    c(t.text.primary),
                ));
            }
        });
        let _ = pre.first_line;
        let lines = std::mem::take(&mut pre.lines);
        self.editor.update(cx, |ed, _| {
            ed.last_lines = lines;
            ed.last_bounds = Some(bounds);
            ed.viewport = bounds.size;
        });
    }
}

fn hint_exited(class: Option<dockyard_core::HealthClass>, text: &str) -> bool {
    class.is_some() && text.starts_with("exited")
}

impl Render for EditorView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme();
        div()
            .id("editor")
            .key_context("Editor")
            .track_focus(&self.focus)
            .size_full()
            .bg(c(t.bg.editor))
            .cursor(gpui::CursorStyle::IBeam)
            .on_action(cx.listener(|this, _: &Backspace, _, cx| {
                if this.selection().is_empty() {
                    let h = this.head;
                    if h > 0 {
                        this.replace_range(h - 1..h, "");
                    }
                } else {
                    let r = this.selection();
                    this.replace_range(r, "");
                }
                this.ensure_cursor_visible();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Delete, _, cx| {
                if this.selection().is_empty() {
                    let h = this.head;
                    if h < this.rope.len_chars() {
                        this.replace_range(h..h + 1, "");
                    }
                } else {
                    let r = this.selection();
                    this.replace_range(r, "");
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Enter, _, cx| {
                let (l, _) = this.line_col(this.selection().start);
                let indent: String = this
                    .line_text(l)
                    .chars()
                    .take_while(|c| *c == ' ')
                    .collect();
                this.edit_selection(&format!("\n{indent}"), cx);
            }))
            .on_action(cx.listener(|this, _: &Left, _, cx| this.move_horizontal(-1, false, cx)))
            .on_action(cx.listener(|this, _: &Right, _, cx| this.move_horizontal(1, false, cx)))
            .on_action(cx.listener(|this, _: &Up, _, cx| this.move_vertical(-1, false, cx)))
            .on_action(cx.listener(|this, _: &Down, _, cx| this.move_vertical(1, false, cx)))
            .on_action(
                cx.listener(|this, _: &SelectLeft, _, cx| this.move_horizontal(-1, true, cx)),
            )
            .on_action(
                cx.listener(|this, _: &SelectRight, _, cx| this.move_horizontal(1, true, cx)),
            )
            .on_action(cx.listener(|this, _: &SelectUp, _, cx| this.move_vertical(-1, true, cx)))
            .on_action(cx.listener(|this, _: &SelectDown, _, cx| this.move_vertical(1, true, cx)))
            .on_action(cx.listener(|this, _: &Home, _, cx| {
                let (l, _) = this.line_col(this.head);
                let p = this.rope.line_to_char(l);
                this.move_to(p, false, false, cx);
            }))
            .on_action(cx.listener(|this, _: &End, _, cx| {
                let (l, _) = this.line_col(this.head);
                let p = this.rope.line_to_char(l) + this.line_len_chars(l);
                this.move_to(p, false, false, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| {
                this.anchor = 0;
                this.head = this.rope.len_chars();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Copy, _, cx| {
                let r = this.selection();
                if !r.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(
                        this.rope.slice(r).to_string(),
                    ));
                }
            }))
            .on_action(cx.listener(|this, _: &Cut, _, cx| {
                let r = this.selection();
                if !r.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(
                        this.rope.slice(r).to_string(),
                    ));
                    this.edit_selection("", cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Paste, _, cx| {
                if let Some(text) = cx.read_from_clipboard().and_then(|i| i.text()) {
                    this.edit_selection(&text, cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus, cx);
                    let p = this.pos_to_char(ev.position);
                    this.selecting = true;
                    this.move_to(p, ev.modifiers.shift, false, cx);
                }),
            )
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                if this.selecting {
                    let p = this.pos_to_char(ev.position);
                    this.move_to(p, true, false, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, _| this.selecting = false),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, _| this.selecting = false),
            )
            .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| {
                let dy = f32::from(ev.delta.pixel_delta(px(LINE_H)).y);
                this.scroll_y -= dy;
                this.clamp_scroll();
                cx.notify();
            }))
            .child(EditorElement {
                editor: cx.entity(),
            })
    }
}
