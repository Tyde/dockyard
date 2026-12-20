//! The native editor owns shaping, selection, clipboard and viewport state per tab.
mod drop_zone;
pub(crate) mod find;
mod hover;
mod overlay;
pub(crate) mod splits;
mod tags;
mod yaml;
use crate::{
    T, color, font_code, font_ui_medium, font_ui_semibold, ghost_button_style, h_divider,
    link_button_style, secondary_button_style, tooltip_box,
};
use dockyard_core::{BackendId, ResourceId, ResourceKind, Store};
use dockyard_editor::lsp;
use dockyard_editor::{Decorations, DiffEntry, Document, Mapping, Provider};
use dockyard_editor::{EXAMPLES, History, Language, Syntax, Token};
use iced::widget::{canvas, operation, responsive, scrollable, stack};
use iced::{
    Center, Element, Fill, Font, Length,
    advanced::text::{Highlighter, highlighter::Format},
    keyboard::{Key, key::Named},
    widget::{Space, button, column, container, row, text, text_editor, tooltip},
};
use iced::{Size, Task, widget::pane_grid::Pane};
use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::{ops::Range, sync::Arc};

static NEXT_EDITOR_ID: AtomicU64 = AtomicU64::new(1);

const U: f32 = T.sizes.unit;
const GUTTER: f32 = U * 16.5;
const PAD: f32 = U * 3.;
const ROW: f32 = T.sizes.log_row;
// JetBrains Mono advances 600 units per em.
const CELL: f32 = T.fonts.code_size * 0.6;
pub(crate) const INPUT_ID: &str = "editor-input";
const SCROLL_ID: &str = "editor-scroll";

pub(crate) type Span = (Range<usize>, Token);

#[derive(Clone)]
pub(crate) struct Highlights(pub(crate) Arc<Vec<Vec<Span>>>);

impl PartialEq for Highlights {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

pub(crate) struct Lines {
    spans: Highlights,
    next: usize,
}

impl Highlighter for Lines {
    type Settings = Highlights;
    type Highlight = Token;
    type Iterator<'a> = std::iter::Cloned<std::slice::Iter<'a, Span>>;

    fn new(settings: &Highlights) -> Self {
        Self {
            spans: settings.clone(),
            next: 0,
        }
    }
    fn update(&mut self, settings: &Highlights) {
        *self = Self::new(settings);
    }
    fn change_line(&mut self, line: usize) {
        self.next = self.next.min(line);
    }
    fn current_line(&self) -> usize {
        self.next
    }
    fn highlight_line(&mut self, _: &str) -> Self::Iterator<'_> {
        let line = self.next;
        self.next += 1;
        self.spans
            .0
            .get(line)
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .cloned()
    }
}

pub(crate) fn format_token(token: &Token, _: &iced::Theme) -> Format<Font> {
    Format {
        color: Some(color(match token {
            Token::Key => T.syntax.key,
            Token::String => T.syntax.string,
            Token::Number => T.syntax.number,
            Token::Comment => T.syntax.comment,
        })),
        font: None,
    }
}

struct ResolvedCache {
    content: text_editor::Content,
    source: String,
    spans: Highlights,
    resolved_count: usize,
    unresolved_count: usize,
}

#[derive(Clone, PartialEq)]
pub(crate) struct ServiceBlock {
    pub name: String,
    pub target: Option<ResourceId>,
    pub range: Range<usize>,
    pub yaml: String,
    pub line: usize,
    editor_id: u64,
    document: String,
    tab: usize,
    file: String,
    pub writable: bool,
}

struct Tab {
    name: String,
    content: text_editor::Content,
    history: History<text_editor::Cursor>,
    syntax: Syntax,
    source: String,
    spans: Highlights,
    mappings: Vec<Mapping>,
    decorations: Decorations,
    scroll: operation::AbsoluteOffset,
    viewport: Cell<Size>,
    problem: usize,
    show_diff: bool,
    show_resolved: bool,
    resolved: Option<ResolvedCache>,
    /// Bumped whenever `source` changes, so find matches know when to recompute.
    revision: u64,
}

impl Tab {
    fn new((name, language, source): (&str, Language, &str)) -> Self {
        let content = text_editor::Content::with_text(source);
        let source = content.text();
        let mut syntax = Syntax::new(language);
        Self {
            name: name.into(),
            content,
            history: History::new(&source),
            spans: Highlights(Arc::new(syntax.highlight(&source))),
            mappings: syntax.mappings(&source),
            decorations: Decorations::default(),
            scroll: operation::AbsoluteOffset::default(),
            viewport: Cell::new(Size::ZERO),
            problem: 0,
            show_diff: false,
            show_resolved: false,
            resolved: None,
            revision: 0,
            syntax,
            source,
        }
    }

    fn rebuild_resolved(&mut self, env: &dockyard_editor::EnvMap) {
        if self.syntax.language() != Language::Yaml {
            self.resolved = None;
            return;
        }
        let (source, resolved_count, unresolved_count) =
            dockyard_editor::interpolate_yaml_document(&self.source, env);
        let mut syntax = Syntax::new(Language::Yaml);
        let spans = Highlights(Arc::new(syntax.highlight(&source)));
        let content = text_editor::Content::with_text(&source);
        self.resolved = Some(ResolvedCache {
            content,
            source,
            spans,
            resolved_count,
            unresolved_count,
        });
    }

    fn perform(&mut self, action: text_editor::Action) {
        let before = self.content.cursor();
        let edit = action.is_edit();
        self.content.perform(action);
        if edit {
            let source = self.content.text();
            if self.history.record(&source, before) {
                self.reparse(source);
            }
        }
    }

    fn reparse(&mut self, source: String) {
        self.spans = Highlights(Arc::new(self.syntax.highlight(&source)));
        self.mappings = self.syntax.mappings(&source);
        self.source = source;
        self.problem = 0;
        self.revision += 1;
    }

    /// Replaces the whole document as a single undo step (used by Replace All).
    fn replace_source(&mut self, source: String) {
        let cursor = self.content.cursor();
        if self.history.record(&source, cursor) {
            self.content = text_editor::Content::with_text(&source);
            self.content.move_to(cursor);
            self.reparse(source);
        }
    }

    /// Selects `range` (byte offsets) with the caret at its end.
    fn select_bytes(&mut self, range: Range<usize>) {
        let start = find::position_at(&self.source, range.start);
        let end = find::position_at(&self.source, range.end);
        let selection = (range.start != range.end).then_some(start);
        self.content.move_to(text_editor::Cursor {
            position: end,
            selection,
        });
    }

    fn replace(&mut self, range: Range<usize>, replacement: &str) {
        if self.source.get(range.clone()).is_none() {
            return;
        }
        let mut source = self.source.clone();
        let end = range.start + replacement.len();
        source.replace_range(range, replacement);
        if self.history.record(&source, self.content.cursor()) {
            self.content = text_editor::Content::with_text(&source);
            self.reparse(source);
        }
        self.jump(end);
    }

    fn jump(&mut self, byte: usize) {
        let prefix = &self.source[..byte];
        let line = prefix.bytes().filter(|b| *b == b'\n').count();
        let column = prefix.rsplit('\n').next().unwrap_or_default().len();
        self.content.move_to(text_editor::Cursor {
            position: text_editor::Position { line, column },
            selection: None,
        });
    }

    fn jump_line(&mut self, line: usize) {
        let line = line.min(self.content.line_count().saturating_sub(1));
        self.content.move_to(text_editor::Cursor {
            position: text_editor::Position { line, column: 0 },
            selection: None,
        });
    }

    fn reveal(&mut self) -> Task<Message> {
        let pos = self.content.cursor().position;
        let size = self.viewport.get();
        let column = self
            .content
            .line(pos.line)
            .and_then(|line| line.text.get(..pos.column).map(|s| s.chars().count()))
            .unwrap_or(0);
        let x = GUTTER + column as f32 * CELL;
        let y = PAD + pos.line as f32 * ROW;
        self.scroll.x = if size.width > GUTTER + PAD * 2. {
            self.scroll.x.min(x - GUTTER).max(x + PAD * 2. - size.width)
        } else {
            (x - GUTTER).max(0.)
        };
        self.scroll.y = if size.height > ROW + PAD * 2. {
            self.scroll
                .y
                .min(y - PAD)
                .max(y + ROW + PAD * 2. - size.height)
        } else {
            (y - PAD).max(0.)
        };
        operation::scroll_to(SCROLL_ID, self.scroll)
    }

    fn restore(&mut self, redo: bool) {
        let cursor = self.content.cursor();
        let change = if redo {
            self.history.redo(cursor)
        } else {
            self.history.undo(cursor)
        };
        if let Some((source, cursor)) = change {
            self.content = text_editor::Content::with_text(&source);
            self.content.move_to(cursor);
            self.reparse(source);
        }
    }
}

/// Tab strip styling shared with the remote stack tabs.
pub(crate) fn tab_underline<'a, M: 'a>(active: bool) -> Element<'a, M> {
    container(Space::new())
        .width(Fill)
        .height(U / 2.)
        .style(move |_| {
            container::Style::default().background(color(if active {
                T.border.accent
            } else {
                T.bg.panel
            }))
        })
        .into()
}

pub(crate) fn tab_style(
    active: bool,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + Copy {
    move |_, status| button::Style {
        background: Some(
            color(if active {
                T.bg.editor
            } else if status == button::Status::Hovered {
                T.bg.hover
            } else {
                T.bg.panel
            })
            .into(),
        ),
        text_color: color(if active {
            T.text.on_accent
        } else {
            T.text.secondary
        }),
        ..Default::default()
    }
}

pub struct Editor {
    id: u64,
    tabs: Vec<Tab>,
    active: usize,
    splits: splits::Grid<usize>,
    providers: Vec<Arc<dyn Provider>>,
    env: dockyard_editor::EnvMap,
    yaml: yaml::Yaml,
    hover: hover::HoverState,
    tags_panel: Option<tags::TagsPanel>,
    read_only: bool,
    external_tabs: bool,
    find: find::State,
}

#[derive(Clone, Debug)]
pub enum Message {
    Find(find::Msg),
    Layout(splits::Event<usize>),
    InPane(Pane, Box<Message>),
    BackgroundScroll(usize, operation::AbsoluteOffset),
    Server(lsp::Event),
    Complete,
    Cycle(isize),
    Accept,
    Dismiss,
    Select(usize),
    Inspect(ResourceId),
    Scrolled(operation::AbsoluteOffset),
    Problem(usize),
    Explain(usize, String),
    Apply(usize),
    ToggleDiff,
    ToggleResolved,
    ResolvedAction(text_editor::Action),
    OpenFile(String, usize),
    JumpLine(usize),
    RevertDiff(usize),
    Action(text_editor::Action),
    Save,
    Undo,
    Redo,
    HoverAt {
        line: usize,
        col: usize,
    },
    HoverAtCaret,
    HoverLeaveCode,
    HoverEnterPopup,
    HoverExitPopup,
    HoverShow(u64),
    HoverHide(u64),
    HoverDismiss,
    HoverNoop,
    HoverReplace(Range<usize>, String),
    UpdateEnvVar {
        file: String,
        line: usize,
        var_name: String,
        value: String,
    },
    HoverCopy(String),
    ImageVersions(String, Box<dockyard_editor::ImageUpdateInfo>),
    OpenImageTags(Box<dockyard_editor::ImageQuery>),
    CloseImageTags,
    ImageTagsFilter(String),
    ImageTagsCategory(tags::CategoryFilter),
    ImageTagsVariant(Option<String>),
    ImageTagsRefresh,
    ImageTagsApply(String),
    ImageTagsCopy(String),
}

fn binding(
    key: text_editor::KeyPress,
    yaml: bool,
    completing: bool,
    hover_open: bool,
) -> Option<text_editor::Binding<Message>> {
    use text_editor::{Binding, Status};
    if matches!(key.status, Status::Focused { .. }) {
        if yaml && key.modifiers.control() && key.key == Key::Named(Named::Space) {
            return Some(Binding::Custom(Message::Complete));
        }
        if key.key == Key::Named(Named::F1) && key.modifiers.is_empty()
            || (key.modifiers.control() && key.key.to_latin(key.physical_key) == Some('q'))
        {
            return Some(Binding::Custom(Message::HoverAtCaret));
        }
        if completing {
            match key.key {
                Key::Named(Named::ArrowUp) => return Some(Binding::Custom(Message::Cycle(-1))),
                Key::Named(Named::ArrowDown) => return Some(Binding::Custom(Message::Cycle(1))),
                Key::Named(Named::Tab | Named::Enter) => {
                    return Some(Binding::Custom(Message::Accept));
                }
                Key::Named(Named::Escape) => return Some(Binding::Custom(Message::Dismiss)),
                _ => {}
            }
        } else if hover_open && key.key == Key::Named(Named::Escape) {
            return Some(Binding::Custom(Message::HoverDismiss));
        }
        if key.modifiers.command() && key.key.to_latin(key.physical_key) == Some('s') {
            return Some(Binding::Custom(Message::Save));
        }
        if key.modifiers.command() && key.key.to_latin(key.physical_key) == Some('z') {
            return Some(Binding::Custom(if key.modifiers.shift() {
                Message::Redo
            } else {
                Message::Undo
            }));
        }
        if key.key == Key::Named(Named::Tab) && key.modifiers.is_empty() {
            return Some(Binding::Custom(Message::Action(text_editor::Action::Edit(
                text_editor::Edit::Paste(Arc::new(" ".repeat(crate::prefs::indent()))),
            ))));
        }
    }
    Binding::from_key_press(key)
}

impl Editor {
    pub fn examples(providers: Vec<Arc<dyn Provider>>) -> Self {
        Self {
            id: NEXT_EDITOR_ID.fetch_add(1, Ordering::Relaxed),
            tabs: EXAMPLES.map(Tab::new).into(),
            active: 0,
            splits: Default::default(),
            providers,
            env: Default::default(),
            yaml: Default::default(),
            hover: Default::default(),
            tags_panel: None,
            read_only: false,
            external_tabs: false,
            find: Default::default(),
        }
    }

    #[cfg(test)]
    pub fn compose(name: &str, source: &str, providers: Vec<Arc<dyn Provider>>) -> Self {
        Self::local_files(vec![(name.into(), source.into())], providers)
    }

    /// Builds a local workspace with syntax selected from each filename.
    pub fn local_files(files: Vec<(String, String)>, providers: Vec<Arc<dyn Provider>>) -> Self {
        assert!(!files.is_empty(), "local editor requires at least one file");
        let tabs: Vec<Tab> = files
            .into_iter()
            .map(|(name, source)| {
                let lang = dockyard_editor::language_for_path(&name);
                Tab::new((&name, lang, &source))
            })
            .collect();
        let env = build_env_from_tabs(&tabs);
        Self {
            id: NEXT_EDITOR_ID.fetch_add(1, Ordering::Relaxed),
            tabs,
            active: 0,
            splits: Default::default(),
            providers,
            env,
            yaml: Default::default(),
            hover: Default::default(),
            tags_panel: None,
            read_only: false,
            external_tabs: false,
            find: Default::default(),
        }
    }

    /// Builds a multi-file editor whose tabs are rendered by the outer host strip.
    pub fn remote(files: Vec<(String, String)>, providers: Vec<Arc<dyn Provider>>) -> Self {
        assert!(
            !files.is_empty(),
            "remote editor requires at least one file"
        );
        let tabs: Vec<Tab> = files
            .into_iter()
            .map(|(name, source)| {
                let lang = dockyard_editor::language_for_path(&name);
                Tab::new((&name, lang, &source))
            })
            .collect();
        let env = build_env_from_tabs(&tabs);
        Self {
            id: NEXT_EDITOR_ID.fetch_add(1, Ordering::Relaxed),
            tabs,
            active: 0,
            splits: Default::default(),
            providers,
            env,
            yaml: Default::default(),
            hover: Default::default(),
            tags_panel: None,
            read_only: false,
            external_tabs: true,
            find: Default::default(),
        }
    }

    /// File names of every tab, in order.
    pub(crate) fn tab_names(&self) -> Vec<String> {
        self.tabs.iter().map(|t| t.name.clone()).collect()
    }

    pub(crate) fn active_tab(&self) -> usize {
        self.active
    }

    #[cfg(test)]
    pub fn dirty(&self) -> bool {
        self.tabs[0].history.is_dirty()
    }

    pub fn active_dirty(&self) -> bool {
        self.tabs[self.active].history.is_dirty()
    }

    pub fn any_dirty(&self) -> bool {
        self.tabs.iter().any(|t| t.history.is_dirty())
    }

    pub fn tab_dirty(&self, index: usize) -> bool {
        self.tabs.get(index).is_some_and(|t| t.history.is_dirty())
    }

    pub fn active_name(&self) -> &str {
        &self.tabs[self.active].name
    }

    pub fn active_text(&self) -> &str {
        &self.tabs[self.active].source
    }

    pub fn mark_tab_saved(&mut self, index: usize) {
        if let Some(tab) = self.tabs.get_mut(index) {
            tab.history.mark_saved();
        }
    }

    pub(crate) fn local_dockerfile(&self) -> Option<&str> {
        let tab = &self.tabs[self.active];
        (tab.syntax.language() == Language::Dockerfile
            && std::path::Path::new(&tab.name).is_absolute())
        .then_some(tab.name.as_str())
    }

    /// Returns false when the host should drop the entire editor.
    pub(crate) fn remove_active_tab(&mut self) -> bool {
        if self.tabs.len() == 1 {
            return false;
        }
        self.splits.remove_tab(self.active);
        self.tabs.remove(self.active);
        self.find = Default::default();
        self.activate_file(self.active.min(self.tabs.len() - 1));
        true
    }

    pub fn add_tab(
        &mut self,
        name: String,
        source: String,
        store: &Store,
        backend: &BackendId,
    ) -> usize {
        let lang = dockyard_editor::language_for_path(&name);
        self.tabs.push(Tab::new((&name, lang, &source)));
        let idx = self.tabs.len() - 1;
        self.activate_file(idx);
        self.sync_find();
        self.rebuild_env();
        self.refresh(store, backend);
        idx
    }

    pub fn select_tab_matching(&mut self, pred: impl Fn(&str) -> bool) -> Option<usize> {
        let idx = self.tabs.iter().position(|t| pred(&t.name))?;
        self.active = idx;
        Some(idx)
    }

    pub fn diagnostics_count(&self) -> usize {
        self.tabs[self.active].decorations.diagnostics.len()
    }

    pub fn diff_count(&self) -> usize {
        self.tabs[self.active].decorations.diffs.len()
    }

    pub fn showing_diff(&self) -> bool {
        self.tabs[self.active].show_diff
    }

    pub fn has_interpolations(&self) -> bool {
        let tab = &self.tabs[self.active];
        tab.syntax.language() == Language::Yaml && dockyard_editor::has_interpolations(&tab.source)
    }

    pub fn showing_resolved(&self) -> bool {
        self.tabs[self.active].show_resolved
    }

    fn rebuild_env(&mut self) {
        self.env = build_env_from_tabs(&self.tabs);
    }

    fn find_tab(&self, path: &str) -> Option<usize> {
        let normalized = path.strip_prefix("./").unwrap_or(path);
        let needle_base = normalized.rsplit('/').next().unwrap_or(normalized);
        self.tabs
            .iter()
            .position(|t| t.name == path || t.name == normalized)
            .or_else(|| {
                self.tabs
                    .iter()
                    .position(|t| t.name.ends_with(&format!("/{normalized}")))
            })
            .or_else(|| {
                self.tabs
                    .iter()
                    .position(|t| t.name.rsplit('/').next() == Some(needle_base))
            })
    }

    pub fn problem_index(&self) -> usize {
        self.tabs[self.active].problem
    }

    /// Index of the active tab's diagnostic that carries a quick fix and whose
    /// message starts with `prefix`. Read-only previews never offer fixes.
    pub fn fix_index(&self, prefix: &str) -> Option<usize> {
        if self.read_only {
            return None;
        }
        self.tabs[self.active]
            .decorations
            .diagnostics
            .iter()
            .position(|d| d.fix.is_some() && d.message.starts_with(prefix))
    }

    /// Select the diagnostic found by [`Self::fix_index`] and move the caret to it.
    pub fn focus_diagnostic(
        &mut self,
        prefix: &str,
        store: &Store,
        backend: &BackendId,
    ) -> Option<Task<Message>> {
        let index = self.fix_index(prefix)?;
        Some(self.update(Message::Problem(index), store, backend))
    }

    fn find_definition(&self, target: &ResourceId) -> Option<(usize, usize)> {
        let search = |index: usize| {
            self.tabs[index]
                .decorations
                .gutters
                .iter()
                .find(|g| &g.target == target)
                .map(|g| (index, g.line))
        };
        search(self.active).or_else(|| {
            (0..self.tabs.len())
                .filter(|&i| i != self.active)
                .find_map(search)
        })
    }

    pub fn diagnostic_service(&self, index: usize, detail: &str) -> Option<ServiceBlock> {
        let tab = &self.tabs[self.active];
        let diag = tab.decorations.diagnostics.get(index)?;
        if diag.message != detail {
            return None;
        }
        let line = tab
            .source
            .get(..diag.range.start)?
            .bytes()
            .filter(|b| *b == b'\n')
            .count();
        let mapping = tab
            .mappings
            .iter()
            .filter(|m| m.line <= line && m.path.len() <= 2)
            .max_by_key(|m| m.line)?;
        if mapping.path.len() != 2 || mapping.path[0] != "services" {
            return None;
        }
        self.service_block(self.active, mapping.line)
    }
    pub fn service_for_target(&self, target: &ResourceId) -> Option<ServiceBlock> {
        let (index, line) = self.find_definition(target)?;
        self.service_block(index, line)
    }
    pub fn current_block(&self, block: &ServiceBlock) -> bool {
        self.id == block.editor_id
            && self.active == block.tab
            && self.tabs[self.active].name == block.file
            && self.active_text() == block.document
            && !self.read_only
            && !self.tabs[self.active].show_resolved
            && !self.tabs[self.active].show_diff
    }
    fn service_block(&self, index: usize, line: usize) -> Option<ServiceBlock> {
        let tab = &self.tabs[index];
        let mapping = tab
            .mappings
            .iter()
            .find(|m| m.line == line && m.path.len() == 2 && m.path[0] == "services")?;
        let name = mapping.path[1].clone();
        let start = tab
            .source
            .split_inclusive('\n')
            .take(line)
            .map(str::len)
            .sum::<usize>();
        let mut lines = tab.source.get(start..)?.split_inclusive('\n');
        let header = lines.next()?;
        if header
            .trim()
            .split('#')
            .next()?
            .trim()
            .strip_suffix(':')?
            .trim_matches(['\'', '"'])
            != name
        {
            return None;
        }
        let indent = header.len() - header.trim_start().len();
        let mut end = start + header.len();
        for row in lines {
            if !row.trim().is_empty() && row.len() - row.trim_start().len() <= indent {
                break;
            }
            end += row.len();
        }
        let target = tab
            .decorations
            .gutters
            .iter()
            .find(|g| {
                g.line == line && g.target.kind == dockyard_core::ResourceKind::ComposeService
            })
            .map(|g| g.target.clone());
        Some(ServiceBlock {
            name,
            target,
            range: start..end,
            yaml: tab.source[start..end].into(),
            line,
            editor_id: self.id,
            document: tab.source.clone(),
            file: tab.name.clone(),
            tab: index,
            writable: !self.read_only,
        })
    }
    pub fn assistant_limit(&self, target: &ResourceId) -> Option<String> {
        let (index, _) = self.find_definition(target)?;
        let tab = &self.tabs[index];
        let service = target.key.rsplit('/').next()?;
        let mapping = tab
            .mappings
            .iter()
            .find(|m| m.path == ["services", service, "mem_limit"])?;
        let raw = tab.source.get(mapping.value.clone()?)?;
        let bytes = dockyard_diagnostics::memory_limit_bytes(raw)?;
        Some(format!(
            "Line {} · mem_limit {} bytes",
            mapping.line + 1,
            bytes
        ))
    }
    pub fn has_definition(&self, target: &ResourceId) -> bool {
        self.find_definition(target).is_some()
    }

    /// Switch to the tab defining `target` and move the caret to its Compose line.
    pub fn focus_definition(&mut self, target: &ResourceId) -> Option<Task<Message>> {
        let (index, line) = self.find_definition(target)?;
        self.yaml.dismiss();
        self.hover.dismiss();
        self.tags_panel = None;
        self.active = index;
        self.tabs[index].show_diff = false;
        self.tabs[index].jump_line(line);
        Some(Task::batch([
            self.tabs[index].reveal(),
            operation::focus(INPUT_ID),
        ]))
    }

    pub fn hover_open(&self) -> bool {
        self.hover.is_open()
    }

    pub fn tags_open(&self) -> bool {
        self.tags_panel.is_some()
    }

    pub(crate) fn can_apply_service_image(&self, service: &str, project: Option<&str>) -> bool {
        self.find_service_image_edit(service, project).is_some()
    }

    pub(crate) fn apply_service_image_tag(
        &mut self,
        service: &str,
        project: Option<&str>,
        new_tag: &str,
        store: &Store,
        backend: &BackendId,
    ) -> Option<(String, Task<Message>)> {
        let edit = self.find_service_image_edit(service, project)?;
        self.yaml.dismiss();
        self.hover.dismiss();
        self.tags_panel = None;
        let (target_tab, range, replacement, updated_ref) = match edit {
            ServiceImageEdit::Scalar { tab_idx, query } => {
                let replacement = query.replacement_for_tag(new_tag);
                let updated_ref = query.unquoted_ref_for_tag(new_tag);
                (tab_idx, query.value_range, replacement, updated_ref)
            }
            ServiceImageEdit::EnvVar {
                env_tab_idx,
                query,
                line,
                var_name,
            } => {
                let new_val = query.env_value_for_tag(new_tag);
                let (range, replacement) = replace_dotenv_var_value(
                    &self.tabs[env_tab_idx].source,
                    line,
                    &var_name,
                    &new_val,
                )?;
                let updated_ref = query.unquoted_ref_for_tag(new_tag);
                (env_tab_idx, range, replacement, updated_ref)
            }
        };

        self.active = target_tab;
        let tab = &mut self.tabs[target_tab];
        tab.show_diff = false;
        tab.show_resolved = false;
        tab.replace(range, &replacement);
        if target_tab == 0 && tab.syntax.language() == Language::Yaml {
            self.yaml.change(&tab.source);
        }
        self.refresh(store, backend);
        let task = Task::batch([self.tabs[target_tab].reveal(), operation::focus(INPUT_ID)]);
        let msg = format!("Updated {service} to {updated_ref} — Save & Recreate to apply.");
        Some((msg, task))
    }

    pub(crate) fn image_lookup_with_context(
        &self,
    ) -> Option<dockyard_editor::ImageContextLookupFn> {
        self.providers
            .iter()
            .find_map(|p| p.image_lookup_with_context())
    }

    pub(crate) fn open_standalone_image_tags(
        &mut self,
        image_ref: String,
        local_context: Option<dockyard_editor::LocalImageContext>,
        store: &Store,
        backend: &BackendId,
    ) -> Task<Message> {
        self.hover.dismiss();
        let query = dockyard_editor::ImageQuery {
            image_ref: image_ref.clone(),
            value_range: 0..0,
            quote: None,
            editable: false,
            env_target: None,
            local_context,
        };
        let cache_key = query.cache_key();
        let local_tags = tags::collect_local_tags(store, backend, &image_ref);
        let (info, fetch_task) = match self.hover.cached_image(&cache_key) {
            Some(cached) => (cached, Task::none()),
            None => (
                dockyard_editor::ImageUpdateInfo::loading(&image_ref, ""),
                self.hover.fetch_image(
                    cache_key,
                    image_ref,
                    query.local_context.clone(),
                    &self.providers,
                ),
            ),
        };
        self.tags_panel = Some(tags::TagsPanel::new(
            self.active,
            query,
            String::new(),
            info,
            local_tags,
        ));
        Task::batch([fetch_task, operation::focus(tags::FILTER_ID)])
    }

    fn find_service_image_edit(
        &self,
        service: &str,
        project: Option<&str>,
    ) -> Option<ServiceImageEdit> {
        if self.read_only {
            return None;
        }
        let matches_project = |tab: &Tab| {
            let Some(proj) = project else {
                return true;
            };
            let proj_gutters: Vec<&str> = tab
                .decorations
                .gutters
                .iter()
                .filter(|g| g.target.kind == ResourceKind::ComposeProject)
                .map(|g| g.target.key.as_str())
                .collect();
            if proj_gutters.is_empty() {
                true
            } else {
                proj_gutters.contains(&proj)
            }
        };
        let find_in_tab = |tab_idx: usize| -> Option<ServiceImageEdit> {
            let tab = &self.tabs[tab_idx];
            if tab.syntax.language() != Language::Yaml || !matches_project(tab) {
                return None;
            }
            let mapping = tab.mappings.iter().find(|m| {
                m.path.len() == 3
                    && m.path[0] == "services"
                    && m.path[1] == service
                    && m.path[2] == "image"
            })?;
            let range = mapping.value.clone()?;
            let raw = tab.source.get(range.clone())?;
            let (unquoted, quote) = strip_yaml_quotes(raw);
            if unquoted.contains("${") || unquoted.contains('$') {
                let interp = dockyard_editor::interpolate(unquoted, &self.env);
                if interp.has_unresolved || interp.refs.len() != 1 {
                    return None;
                }
                let r = &interp.refs[0].range;
                let whole_image = *r == (0..unquoted.len());
                let tag_only = r.end == unquoted.len() && unquoted[..r.start].ends_with(':');
                if !whole_image && !tag_only {
                    return None;
                }
                let (file, line) = interp.refs[0].source.clone()?;
                let env_tab_idx = self.find_tab(&file)?;
                let query = dockyard_editor::ImageQuery {
                    image_ref: interp.value,
                    value_range: range,
                    quote,
                    editable: false,
                    env_target: Some(dockyard_editor::EnvVarTarget {
                        var_name: interp.refs[0].name.clone(),
                        file,
                        line,
                        whole_image,
                    }),
                    local_context: None,
                };
                return Some(ServiceImageEdit::EnvVar {
                    env_tab_idx,
                    query,
                    line,
                    var_name: interp.refs[0].name.clone(),
                });
            }
            let query = dockyard_editor::ImageQuery {
                image_ref: unquoted.to_owned(),
                value_range: range,
                quote,
                editable: true,
                env_target: None,
                local_context: None,
            };
            Some(ServiceImageEdit::Scalar { tab_idx, query })
        };

        find_in_tab(self.active).or_else(|| {
            (0..self.tabs.len())
                .filter(|&i| i != self.active)
                .find_map(find_in_tab)
        })
    }

    pub fn dismiss_hover(&mut self) {
        self.hover.dismiss();
        self.tags_panel = None;
    }

    pub fn scroll_to_active(&self) -> Task<Message> {
        operation::scroll_to(SCROLL_ID, self.tabs[self.active].scroll)
    }

    pub fn has_diff_context(&self) -> bool {
        let tab = &self.tabs[self.active];
        !tab.decorations.gutters.is_empty() || !tab.decorations.diffs.is_empty()
    }

    pub fn diffs_for(&self, target: &ResourceId) -> Vec<DiffEntry> {
        match target.kind {
            ResourceKind::ComposeProject => {
                let mut out = Vec::new();
                for tab in &self.tabs {
                    if tab.decorations.gutters.iter().any(|g| &g.target == target) {
                        out.extend(tab.decorations.diffs.iter().cloned());
                    }
                }
                out
            }
            ResourceKind::ComposeService => self
                .tabs
                .iter()
                .flat_map(|tab| tab.decorations.diffs.iter())
                .filter(|d| d.target.as_ref() == Some(target))
                .cloned()
                .collect(),
            _ => Vec::new(),
        }
    }

    pub fn open_diff(&mut self, target: Option<&ResourceId>) -> bool {
        if let Some(target) = target {
            let matches_diff = |i: usize| {
                self.tabs[i]
                    .decorations
                    .diffs
                    .iter()
                    .any(|d| d.target.as_ref() == Some(target))
            };
            let matches_gutter = |i: usize| {
                self.tabs[i]
                    .decorations
                    .gutters
                    .iter()
                    .any(|g| &g.target == target)
            };
            let found = if matches_diff(self.active) || matches_gutter(self.active) {
                Some(self.active)
            } else {
                (0..self.tabs.len())
                    .find(|&i| i != self.active && matches_diff(i))
                    .or_else(|| {
                        (0..self.tabs.len()).find(|&i| i != self.active && matches_gutter(i))
                    })
            };
            if let Some(index) = found {
                self.yaml.dismiss();
                self.active = index;
                self.tabs[index].show_resolved = false;
                self.tabs[index].show_diff = true;
                return true;
            }
            return false;
        }
        if self.has_diff_context() {
            self.yaml.dismiss();
            self.tabs[self.active].show_resolved = false;
            self.tabs[self.active].show_diff = true;
            true
        } else {
            false
        }
    }

    pub fn toggle_diff(&mut self) -> bool {
        if self.has_diff_context() {
            self.yaml.dismiss();
            let next = !self.tabs[self.active].show_diff;
            self.tabs[self.active].show_diff = next;
            if next {
                self.tabs[self.active].show_resolved = false;
            }
            true
        } else {
            false
        }
    }

    /// The active local tab's name and its diagnostics as (1-based line, message).
    /// Read-only previews have none.
    pub fn issues(&self) -> Option<(String, Vec<(usize, String)>)> {
        if self.read_only {
            return None;
        }
        let tab = &self.tabs[self.active];
        Some((
            tab.name.clone(),
            tab.decorations
                .diagnostics
                .iter()
                .map(|d| {
                    let end = d.range.start.min(tab.source.len());
                    let line = tab.source.as_bytes()[..end]
                        .iter()
                        .filter(|b| **b == b'\n')
                        .count()
                        + 1;
                    (line, d.message.clone())
                })
                .collect(),
        ))
    }

    pub fn start_yaml(&mut self) -> Task<Message> {
        if self.read_only || self.external_tabs || self.tabs[0].syntax.language() != Language::Yaml
        {
            return Task::none();
        }
        self.yaml.start(self.tabs[0].source.clone())
    }

    pub fn refresh(&mut self, store: &Store, backend: &BackendId) {
        self.rebuild_env();
        for (index, tab) in self.tabs.iter_mut().enumerate() {
            if tab.syntax.language() != Language::Yaml {
                tab.decorations = Decorations::default();
                tab.problem = 0;
                tab.resolved = None;
                continue;
            }
            let doc = Document {
                source: &tab.source,
                mappings: &tab.mappings,
                env: &self.env,
                store,
                backend,
            };
            tab.decorations = Decorations::collect(&doc, self.providers.iter().map(Arc::as_ref));
            if index == 0 {
                tab.decorations
                    .diagnostics
                    .extend(self.yaml.diagnostics.iter().cloned());
                tab.decorations.diagnostics.sort_by_key(|d| d.range.start);
            }
            tab.problem = tab
                .problem
                .min(tab.decorations.diagnostics.len().saturating_sub(1));
            if tab.show_resolved {
                tab.rebuild_resolved(&self.env);
            }
        }
        self.apply_image_watch_inlays();
        self.hover.refresh_active(
            self.active,
            &self.tabs[self.active],
            hover::HoverContext {
                providers: &self.providers,
                env: &self.env,
                store,
                backend,
            },
        );
    }

    pub(crate) fn check_latest_images(&mut self) -> Task<Message> {
        let Some(tab) = self.tabs.get(self.active) else {
            return Task::none();
        };
        if tab.syntax.language() != Language::Yaml {
            return Task::none();
        }
        let watches = tab.decorations.image_watches.clone();
        let mut tasks = Vec::new();
        for watch in watches.into_iter().take(8) {
            let cache_key =
                dockyard_editor::image_cache_key(&watch.image_ref, watch.local_context.as_ref());
            if self.hover.cached_image(&cache_key).is_some()
                || self.hover.is_in_flight(&cache_key)
                || self.hover.is_failed(&cache_key)
            {
                continue;
            }
            tasks.push(self.hover.fetch_image(
                cache_key,
                watch.image_ref,
                watch.local_context,
                &self.providers,
            ));
        }
        Task::batch(tasks)
    }

    fn apply_image_watch_inlays(&mut self) {
        use dockyard_core::HealthClass;
        use dockyard_editor::{ImageUpdateStatus, Inlay, InlayKind, VersionMatchKind};

        for tab in &mut self.tabs {
            if tab.syntax.language() != Language::Yaml {
                continue;
            }
            let watches = tab.decorations.image_watches.clone();
            for watch in watches {
                if tab.decorations.inlays.iter().any(|i| i.line == watch.line) {
                    continue;
                }
                let cache_key = dockyard_editor::image_cache_key(
                    &watch.image_ref,
                    watch.local_context.as_ref(),
                );
                let Some(info) = self.hover.cached_image(&cache_key) else {
                    continue;
                };
                let (text, health) = match info.status {
                    ImageUpdateStatus::UpdateAvailable => {
                        let running = info.closest_version.as_ref().map(|cv| {
                            let prefix = if cv.kind == VersionMatchKind::BuildDate {
                                "~"
                            } else {
                                ""
                            };
                            format!("{prefix}{}", cv.tag)
                        });
                        let remote = info
                            .remote_tag
                            .as_ref()
                            .and_then(|r| r.remote_version.as_deref());
                        let label = match (running, remote) {
                            (Some(run), Some(rv)) => format!("{run} · update → {rv}"),
                            (Some(run), None) => format!("{run} · update available"),
                            (None, Some(rv)) => format!("update → {rv}"),
                            (None, None) => "update available".to_owned(),
                        };
                        (label, HealthClass::Warn)
                    }
                    ImageUpdateStatus::UpToDate => {
                        let tag = info
                            .closest_version
                            .as_ref()
                            .map(|cv| {
                                let prefix = if cv.kind == VersionMatchKind::BuildDate {
                                    "~"
                                } else {
                                    ""
                                };
                                format!("{prefix}{}", cv.tag)
                            })
                            .or_else(|| {
                                info.remote_tag
                                    .as_ref()
                                    .and_then(|r| r.remote_version.clone())
                            });
                        let label = match tag {
                            Some(t) => format!("{t} · up to date"),
                            None => "up to date".to_owned(),
                        };
                        (label, HealthClass::Ok)
                    }
                    ImageUpdateStatus::MutableTag => {
                        let Some(rv) = info
                            .remote_tag
                            .as_ref()
                            .and_then(|r| r.remote_version.as_deref())
                        else {
                            continue;
                        };
                        (format!("latest → {rv}"), HealthClass::Neutral)
                    }
                    ImageUpdateStatus::Loading | ImageUpdateStatus::Unavailable => continue,
                };
                tab.decorations.inlays.push(Inlay {
                    line: watch.line,
                    text,
                    kind: InlayKind::Status(health),
                });
            }
        }
    }

    pub fn update(
        &mut self,
        message: Message,
        store: &Store,
        backend: &BackendId,
    ) -> Task<Message> {
        let task = self.update_message(message, store, backend);
        self.sync_find();
        task
    }

    fn update_message(
        &mut self,
        message: Message,
        store: &Store,
        backend: &BackendId,
    ) -> Task<Message> {
        if let Message::Find(msg) = message {
            return self.update_find(msg);
        }
        match message {
            Message::Layout(event) => {
                let alternate = if let splits::Event::Split(_, key, _) = event {
                    self.splits.alternate(self.active, key, 0..self.tabs.len())
                } else {
                    None
                };
                if let Some(index) = self.splits.update(event, self.active, alternate) {
                    let select = self.update(Message::Select(index), store, backend);
                    return Task::batch([select, operation::focus(INPUT_ID)]);
                }
                return Task::none();
            }
            Message::InPane(pane, inner) => {
                self.focus_pane(pane);
                return self.update(*inner, store, backend);
            }
            Message::BackgroundScroll(index, offset) => {
                self.tabs[index].scroll = offset;
                return Task::none();
            }
            _ => {}
        }
        if self.read_only {
            match &message {
                Message::Action(action) if !action.is_edit() => {}
                Message::ResolvedAction(action) if !action.is_edit() => {}
                Message::Select(_)
                | Message::Problem(_)
                | Message::Scrolled(_)
                | Message::ToggleDiff
                | Message::ToggleResolved
                | Message::OpenFile(..)
                | Message::JumpLine(_)
                | Message::HoverAt { .. }
                | Message::HoverAtCaret
                | Message::HoverLeaveCode
                | Message::HoverEnterPopup
                | Message::HoverExitPopup
                | Message::HoverShow(_)
                | Message::HoverHide(_)
                | Message::HoverDismiss
                | Message::HoverNoop
                | Message::HoverCopy(_)
                | Message::ImageVersions(..)
                | Message::OpenImageTags(..)
                | Message::CloseImageTags
                | Message::ImageTagsFilter(_)
                | Message::ImageTagsCategory(_)
                | Message::ImageTagsVariant(_)
                | Message::ImageTagsRefresh
                | Message::ImageTagsCopy(_) => {}
                _ => return Task::none(),
            }
        }
        match message {
            Message::HoverAt { line, col } => {
                return self.hover.on_move(
                    self.active,
                    &self.tabs[self.active],
                    line,
                    col,
                    hover::HoverContext {
                        providers: &self.providers,
                        env: &self.env,
                        store,
                        backend,
                    },
                );
            }
            Message::HoverAtCaret => {
                let tab = &self.tabs[self.active];
                let pos = tab.content.cursor().position;
                let col = tab
                    .content
                    .line(pos.line)
                    .and_then(|l| l.text.get(..pos.column).map(|s| s.chars().count()))
                    .unwrap_or(0);
                return self.hover.show_immediate(
                    self.active,
                    tab,
                    pos.line,
                    col,
                    hover::HoverContext {
                        providers: &self.providers,
                        env: &self.env,
                        store,
                        backend,
                    },
                );
            }
            Message::OpenFile(path, line) => {
                self.yaml.dismiss();
                self.hover.dismiss();
                self.tags_panel = None;
                if let Some(index) = self.find_tab(&path) {
                    self.active = index;
                    self.tabs[index].show_diff = false;
                    self.tabs[index].show_resolved = false;
                    self.tabs[index].jump_line(line);
                    self.refresh(store, backend);
                    return Task::batch([self.tabs[index].reveal(), operation::focus(INPUT_ID)]);
                }
                return Task::none();
            }
            Message::HoverLeaveCode => return self.hover.on_leave_code(),
            Message::HoverEnterPopup => {
                self.hover.on_enter_popup();
                return Task::none();
            }
            Message::HoverExitPopup => return self.hover.on_exit_popup(),
            Message::HoverShow(generation) => {
                return self.hover.on_show(generation, &self.providers);
            }
            Message::HoverHide(generation) => {
                self.hover.on_hide(generation);
                return Task::none();
            }
            Message::HoverDismiss => {
                self.hover.dismiss();
                return Task::none();
            }
            Message::HoverNoop => return Task::none(),
            Message::HoverCopy(value) => {
                self.hover.mark_copied(value.clone());
                return iced::clipboard::write(value);
            }
            Message::ImageVersions(cache_key, info) => {
                let info = *info;
                self.hover
                    .on_image_versions(cache_key.clone(), info.clone());
                if let Some(panel) = &mut self.tags_panel
                    && panel.query.cache_key() == cache_key
                {
                    panel.set_info(info);
                }
                self.apply_image_watch_inlays();
                return Task::none();
            }
            Message::OpenImageTags(query) => {
                let query = *query;
                self.hover.dismiss();
                let tab = &self.tabs[self.active];
                let original_scalar = tab
                    .source
                    .get(query.value_range.clone())
                    .unwrap_or_default()
                    .to_owned();
                let cache_key = query.cache_key();
                let local_tags = tags::collect_local_tags(store, backend, &query.image_ref);
                let (info, fetch_task) = match self.hover.cached_image(&cache_key) {
                    Some(cached) => (cached, Task::none()),
                    None => (
                        dockyard_editor::ImageUpdateInfo::loading(&query.image_ref, ""),
                        self.hover.fetch_image(
                            cache_key,
                            query.image_ref.clone(),
                            query.local_context.clone(),
                            &self.providers,
                        ),
                    ),
                };
                self.tags_panel = Some(tags::TagsPanel::new(
                    self.active,
                    query,
                    original_scalar,
                    info,
                    local_tags,
                ));
                return Task::batch([fetch_task, operation::focus(tags::FILTER_ID)]);
            }
            Message::CloseImageTags => {
                self.tags_panel = None;
                return operation::focus(INPUT_ID);
            }
            Message::ImageTagsFilter(filter) => {
                if let Some(panel) = &mut self.tags_panel {
                    panel.filter = filter;
                }
                return Task::none();
            }
            Message::ImageTagsCategory(cat) => {
                if let Some(panel) = &mut self.tags_panel {
                    panel.category = cat;
                }
                return Task::none();
            }
            Message::ImageTagsVariant(variant) => {
                if let Some(panel) = &mut self.tags_panel {
                    panel.variant = variant;
                }
                return Task::none();
            }
            Message::ImageTagsRefresh => {
                if let Some(panel) = &mut self.tags_panel {
                    let cache_key = panel.query.cache_key();
                    let image_ref = panel.query.image_ref.clone();
                    let local_ctx = panel.query.local_context.clone();
                    self.hover.invalidate_image(&cache_key);
                    panel.set_info(dockyard_editor::ImageUpdateInfo::loading(&image_ref, ""));
                    return self.hover.fetch_image(
                        cache_key,
                        image_ref,
                        local_ctx,
                        &self.providers,
                    );
                }
                return Task::none();
            }
            Message::ImageTagsCopy(value) => {
                if let Some(panel) = &mut self.tags_panel {
                    panel.mark_copied(value.clone());
                }
                return iced::clipboard::write(value);
            }
            Message::UpdateEnvVar {
                file,
                line,
                var_name,
                value,
            } => {
                if !self.read_only
                    && let Some(env_idx) = self.find_tab(&file)
                    && let Some((range, replacement)) = replace_dotenv_var_value(
                        &self.tabs[env_idx].source,
                        line,
                        &var_name,
                        &value,
                    )
                {
                    self.hover.dismiss();
                    self.tags_panel = None;
                    self.tabs[env_idx].replace(range, &replacement);
                    self.refresh(store, backend);
                    return operation::focus(INPUT_ID);
                }
                return Task::none();
            }
            Message::ImageTagsApply(tag) => {
                if !self.read_only
                    && let Some(panel) = self.tags_panel.take()
                    && panel.tab == self.active
                {
                    let active_tab = &mut self.tabs[self.active];
                    if panel.query.editable
                        && active_tab.source.get(panel.query.value_range.clone())
                            == Some(panel.original_scalar.as_str())
                    {
                        self.hover.dismiss();
                        let replacement = panel.query.replacement_for_tag(&tag);
                        active_tab.replace(panel.query.value_range, &replacement);
                        if self.active == 0 && active_tab.syntax.language() == Language::Yaml {
                            self.yaml.change(&active_tab.source);
                        }
                        self.refresh(store, backend);
                        return Task::batch([
                            self.tabs[self.active].reveal(),
                            operation::focus(INPUT_ID),
                        ]);
                    } else if let Some(env_target) = panel.query.env_target.clone()
                        && let Some(env_idx) = self.find_tab(&env_target.file)
                    {
                        let new_val = panel.query.env_value_for_tag(&tag);
                        if let Some((range, replacement)) = replace_dotenv_var_value(
                            &self.tabs[env_idx].source,
                            env_target.line,
                            &env_target.var_name,
                            &new_val,
                        ) {
                            self.hover.dismiss();
                            self.tabs[env_idx].replace(range, &replacement);
                            self.refresh(store, backend);
                            return operation::focus(INPUT_ID);
                        }
                    }
                } else {
                    self.tags_panel = None;
                }
                return Task::none();
            }
            _ => {}
        }
        let tab = &mut self.tabs[self.active];
        let applying = matches!(
            message,
            Message::Apply(_) | Message::Accept | Message::HoverReplace(..)
        );
        let old = tab.spans.clone();
        let cursor = tab.content.cursor();
        match message {
            Message::Layout(_) | Message::InPane(..) | Message::BackgroundScroll(..) => {
                unreachable!()
            }
            Message::Server(event) => {
                self.yaml.receive(event);
                if self.active == 0 {
                    self.refresh(store, backend);
                }
                return Task::none();
            }
            Message::Complete => {
                self.hover.dismiss();
                return if !self.external_tabs && self.active == 0 {
                    self.yaml.request(tab)
                } else {
                    Task::none()
                };
            }
            Message::Cycle(delta) => {
                self.yaml.move_by(delta);
                return operation::focus(INPUT_ID);
            }
            Message::Dismiss => {
                self.yaml.dismiss();
                return operation::focus(INPUT_ID);
            }
            Message::Accept => {
                self.hover.dismiss();
                if self.active == 0
                    && let Some(item) = self.yaml.take()
                {
                    tab.replace(item.range, &item.replacement);
                }
            }
            Message::Inspect(_) => {
                self.hover.dismiss();
                self.tags_panel = None;
                return Task::none();
            }
            Message::Save => return Task::none(), // handled by the shell
            Message::Scrolled(offset) => {
                tab.scroll = offset;
                self.hover.dismiss();
                return Task::none();
            }
            Message::Select(index) => {
                self.yaml.dismiss();
                self.hover.dismiss();
                self.tags_panel = None;
                self.active = index;
                self.refresh(store, backend);
                return operation::scroll_to(SCROLL_ID, self.tabs[index].scroll);
            }
            Message::Problem(index) => {
                if let Some(d) = tab.decorations.diagnostics.get(index) {
                    tab.show_diff = false;
                    tab.show_resolved = false;
                    self.yaml.dismiss();
                    self.hover.dismiss();
                    self.tags_panel = None;
                    tab.problem = index;
                    tab.jump(d.range.start);
                    return Task::batch([tab.reveal(), operation::focus(INPUT_ID)]);
                }
            }
            Message::Apply(index) => {
                if let Some(d) = tab.decorations.diagnostics.get(index)
                    && let Some(fix) = &d.fix
                {
                    self.hover.dismiss();
                    self.tags_panel = None;
                    tab.replace(d.range.clone(), &fix.replacement.clone());
                }
            }
            Message::HoverReplace(range, replacement) => {
                self.hover.dismiss();
                self.tags_panel = None;
                tab.replace(range, &replacement);
            }
            Message::ToggleDiff => {
                tab.show_diff = !tab.show_diff;
                if tab.show_diff {
                    tab.show_resolved = false;
                }
                self.yaml.dismiss();
                self.hover.dismiss();
                self.tags_panel = None;
                return Task::none();
            }
            Message::ToggleResolved => {
                tab.show_resolved = !tab.show_resolved;
                if tab.show_resolved {
                    tab.show_diff = false;
                    tab.rebuild_resolved(&self.env);
                }
                self.yaml.dismiss();
                self.hover.dismiss();
                self.tags_panel = None;
                return Task::none();
            }
            Message::ResolvedAction(action) => {
                if !action.is_edit()
                    && let Some(resolved) = &mut tab.resolved
                {
                    resolved.content.perform(action);
                }
                return Task::none();
            }
            Message::JumpLine(line) => {
                tab.show_diff = false;
                tab.show_resolved = false;
                self.yaml.dismiss();
                self.hover.dismiss();
                self.tags_panel = None;
                tab.jump_line(line);
                return Task::batch([tab.reveal(), operation::focus(INPUT_ID)]);
            }
            Message::RevertDiff(index) => {
                if let Some((range, replacement)) = tab
                    .decorations
                    .diffs
                    .get(index)
                    .and_then(|d| d.revert.clone())
                {
                    self.hover.dismiss();
                    self.tags_panel = None;
                    tab.replace(range, &replacement);
                }
            }
            Message::Action(action) => {
                if action.is_edit() {
                    self.hover.dismiss();
                    self.tags_panel = None;
                }
                tab.perform(action);
            }
            Message::Undo => {
                self.hover.dismiss();
                self.tags_panel = None;
                tab.restore(false);
            }
            Message::Redo => {
                self.hover.dismiss();
                self.tags_panel = None;
                tab.restore(true);
            }
            Message::HoverAt { .. }
            | Message::HoverAtCaret
            | Message::HoverLeaveCode
            | Message::HoverEnterPopup
            | Message::HoverExitPopup
            | Message::HoverShow(_)
            | Message::HoverHide(_)
            | Message::HoverDismiss
            | Message::Explain(..)
            | Message::HoverNoop
            | Message::HoverCopy(_)
            | Message::UpdateEnvVar { .. }
            | Message::OpenFile(..)
            | Message::ImageVersions(..)
            | Message::OpenImageTags(..)
            | Message::CloseImageTags
            | Message::ImageTagsFilter(_)
            | Message::ImageTagsCategory(_)
            | Message::ImageTagsVariant(_)
            | Message::ImageTagsRefresh
            | Message::ImageTagsApply(_)
            | Message::ImageTagsCopy(_)
            | Message::Find(_) => {}
        }
        let changed = old != tab.spans;
        let task = if changed || cursor != tab.content.cursor() {
            tab.reveal()
        } else {
            Task::none()
        };
        if changed || cursor != tab.content.cursor() {
            self.yaml.dismiss();
        }
        if changed {
            if self.active == 0 && tab.syntax.language() == Language::Yaml {
                self.yaml.change(&tab.source);
            }
            self.refresh(store, backend);
        }
        if applying && changed {
            Task::batch([task, operation::focus(INPUT_ID)])
        } else {
            task
        }
    }

    fn focus_pane(&mut self, pane: Pane) {
        if let Some(index) = self
            .splits
            .update(splits::Event::Focus(pane), self.active, None)
        {
            self.activate_file(index);
        }
    }

    pub(crate) fn activate_file(&mut self, index: usize) {
        self.yaml.dismiss();
        self.dismiss_hover();
        self.active = index;
    }

    pub fn view(&self) -> Element<'_, Message> {
        self.splits
            .view(self.active, Message::Layout, |pane, index, focused| {
                self.pane_view(pane, index, focused)
                    .map(move |msg| match msg {
                        Message::Layout(_)
                        | Message::Inspect(_)
                        | Message::Explain(..)
                        | Message::Save
                        | Message::BackgroundScroll(..)
                        | Message::HoverNoop => msg,
                        _ if focused => msg,
                        _ => Message::InPane(pane, Box::new(msg)),
                    })
            })
    }

    pub(crate) fn pane_view(
        &self,
        pane: Pane,
        selected: usize,
        focused: bool,
    ) -> Element<'_, Message> {
        let mut tabs = row![].height(T.sizes.panel_header).align_y(Center);
        for (index, tab) in self.tabs.iter().enumerate().filter(|(index, _)| {
            !self.read_only
                && !self.external_tabs
                && self.splits.show_tab(*index, selected, self.active)
        }) {
            let active = index == selected;
            let basename = tab.name.rsplit('/').next().unwrap_or(&tab.name);
            let duplicate =
                self.tabs.iter().enumerate().any(|(i, other)| {
                    i != index && other.name.rsplit('/').next() == Some(basename)
                });
            let title = format!(
                "{}{}",
                if duplicate { &tab.name } else { basename },
                if tab.history.is_dirty() { "  •" } else { "" }
            );
            let file_dot = if tab.name.ends_with(".yml") || tab.name.ends_with(".yaml") {
                T.syntax.key
            } else {
                T.syntax.number
            };
            let label = column![
                container(
                    row![
                        container(Space::new())
                            .width(U * 1.5)
                            .height(U * 1.5)
                            .style(move |_| container::Style {
                                background: Some(color(file_dot).into()),
                                border: iced::border::rounded(U),
                                ..Default::default()
                            }),
                        text(title).size(T.fonts.ui_size),
                    ]
                    .spacing(U * 1.5)
                    .align_y(Center),
                )
                .padding([0., U * 3.])
                .center_y(T.sizes.panel_header - U / 2.),
                tab_underline(active && focused)
            ]
            .width(Length::Shrink);
            let select = splits::tab(
                button(label).padding(0).style(tab_style(active)),
                pane,
                index,
                Message::Layout,
            );
            tabs = if basename != tab.name && !duplicate {
                tabs.push(tooltip(
                    select,
                    tooltip_box(&tab.name),
                    tooltip::Position::Bottom,
                ))
            } else {
                tabs.push(select)
            };
        }
        let tab = &self.tabs[selected];
        let diagnostics = &tab.decorations.diagnostics;
        let diff_count = tab.decorations.diffs.len();
        let show_diff_btn = diff_count > 0 || tab.show_diff;
        let show_resolved_btn = (tab.syntax.language() == Language::Yaml
            && dockyard_editor::has_interpolations(&tab.source))
            || tab.show_resolved;
        // In a narrow split the controls must not squeeze the file tabs out
        // of the row. Scroll the whole row together in that case.
        let mut tabs = if self.splits.multiple() {
            tabs
        } else {
            let files = scrollable(tabs)
                .direction(scrollable::Direction::Horizontal(Default::default()))
                .width(Fill)
                .height(T.sizes.panel_header);
            row![files].height(T.sizes.panel_header).align_y(Center)
        };
        let yaml = !self.read_only && !self.external_tabs && selected == 0 && self.yaml.started();
        let completing = focused && yaml && self.yaml.active();
        if yaml {
            tabs = tabs.push(self.yaml.control());
        }
        if show_resolved_btn {
            tabs = tabs.push(tooltip(
                button(
                    text("Resolved")
                        .size(T.fonts.log_size)
                        .font(font_ui_medium())
                        .color(color(if tab.show_resolved {
                            T.text.on_accent
                        } else {
                            T.text.link_on_panel
                        })),
                )
                .padding([U, U * 2.])
                .style(ghost_button_style(tab.show_resolved))
                .on_press(Message::ToggleResolved),
                tooltip_box("Preview Compose file with env values virtually inserted"),
                tooltip::Position::Bottom,
            ));
        }
        if show_diff_btn {
            let diff_label = if diff_count > 0 {
                format!("Live diff · {diff_count}")
            } else {
                "Live diff".to_owned()
            };
            let diff_color = if tab.show_diff {
                T.text.on_accent
            } else if diff_count > 0 {
                T.status.warn
            } else {
                T.text.secondary
            };
            tabs = tabs.push(tooltip(
                button(
                    text(diff_label)
                        .size(T.fonts.log_size)
                        .font(font_ui_medium())
                        .color(color(diff_color)),
                )
                .padding([U, U * 2.])
                .style(ghost_button_style(tab.show_diff))
                .on_press(Message::ToggleDiff),
                tooltip_box("Compare Compose file against deployed containers"),
                tooltip::Position::Bottom,
            ));
        }
        if !diagnostics.is_empty() {
            tabs = tabs.push(tooltip(
                button(
                    text(format!("▲ {}", diagnostics.len()))
                        .size(T.fonts.log_size)
                        .font(font_ui_medium())
                        .color(color(T.status.warn)),
                )
                .padding([U, U * 2.])
                .style(ghost_button_style(false))
                .on_press(Message::Problem(tab.problem)),
                tooltip_box("Jump to next issue"),
                tooltip::Position::Bottom,
            ));
        }
        if !self.read_only {
            tabs = tabs.push(Space::new().width(U * 2.));
        }
        let tabs: Element<'_, Message> = if self.external_tabs || self.read_only {
            // Remote files keep one outer stack tab row; never add a second bar here.
            Space::new().height(0).into()
        } else if self.splits.multiple() {
            column![
                scrollable(tabs)
                    .direction(scrollable::Direction::Horizontal(Default::default()))
                    .width(Fill)
                    .height(T.sizes.panel_header),
                h_divider()
            ]
            .into()
        } else {
            column![tabs, h_divider()].into()
        };
        let read_only = self.read_only;
        let highlights = self.find_highlights(selected, focused);
        let hover_open = focused && self.hover.is_open();
        let hovered_range = focused
            .then(|| self.hover.highlighted_range(selected))
            .flatten();
        let editor = responsive(move |size| {
            if focused || selected != self.active {
                tab.viewport.set(size);
            }
            let columns = tab
                .source
                .lines()
                .enumerate()
                .map(|(index, line)| {
                    let hint = tab
                        .decorations
                        .inlays
                        .iter()
                        .find(|hint| hint.line == index);
                    line.chars().count() + hint.map_or(0, |h| h.text.chars().count() + 4)
                })
                .max()
                .unwrap_or_default();
            let width = size.width.max(GUTTER + PAD * 2. + CELL * columns as f32);
            // The scrollable owns both axes. Paint annotations over the unwrapped
            // document so that text, hit testing and warnings scroll together.
            let input = text_editor(&tab.content);
            let input = if focused { input.id(INPUT_ID) } else { input };
            let input = input
                .width(width)
                .wrapping(text::Wrapping::None)
                .padding(iced::Padding::new(PAD).left(GUTTER))
                .font(font_code())
                .size(T.fonts.code_size)
                .line_height(iced::widget::text::LineHeight::Absolute(
                    T.sizes.log_row.into(),
                ))
                .highlight_with::<Lines>(tab.spans.clone(), format_token)
                .style(|_, _| text_editor::Style {
                    background: color(T.bg.editor).into(),
                    border: Default::default(),
                    placeholder: color(T.text.muted),
                    value: color(T.text.editor),
                    selection: color(T.bg.selection),
                })
                .key_binding(move |key| {
                    use text_editor::Binding;
                    binding(key, yaml, completing, hover_open).filter(|b| {
                        !read_only
                            || matches!(
                                b,
                                Binding::Unfocus
                                    | Binding::Copy
                                    | Binding::Move(_)
                                    | Binding::Select(_)
                                    | Binding::SelectAll
                                    | Binding::SelectWord
                                    | Binding::SelectLine
                            )
                    })
                })
                .on_action(Message::Action);
            let doc_key = (self.id, selected);
            let no_matches: &[Range<usize>] = &[];
            let layer = canvas(overlay::Overlay {
                doc_key,
                source: &tab.source,
                decorations: &tab.decorations,
                current: tab.content.cursor().position.line,
                hovered_range: hovered_range.clone(),
                matches: highlights.map_or(no_matches, |(matches, _)| matches),
                current_match: highlights.map(|(_, current)| current),
            })
            .width(Fill)
            .height(Fill);
            let scroll_view = scrollable(stack![input, layer].width(width))
                .direction(scrollable::Direction::Both {
                    horizontal: Default::default(),
                    vertical: Default::default(),
                })
                .width(Fill)
                .height(Fill)
                .on_scroll(move |v| {
                    if focused {
                        Message::Scrolled(v.absolute_offset())
                    } else {
                        Message::BackgroundScroll(selected, v.absolute_offset())
                    }
                });
            let scroll_view = if focused {
                scroll_view.id(SCROLL_ID)
            } else {
                scroll_view
            };
            // Always keep the same 2-child stack structure so Scrollable & Canvas preserve widget state.
            let overlay_layer: Element<'_, Message> = if !focused {
                Space::new().into()
            } else if let Some(panel) = &self.tags_panel {
                panel.view(size, read_only)
            } else if let Some(popup) = self.hover.view(selected, size, tab.scroll, read_only) {
                popup
            } else {
                Space::new().width(0).height(0).into()
            };
            stack![scroll_view, overlay_layer]
                .width(Fill)
                .height(Fill)
                .into()
        });
        let pos = tab.content.cursor().position;
        let path = tab.syntax.breadcrumb(&tab.source, pos.line, pos.column);
        let segments: Vec<String> = if path.is_empty() {
            vec![tab.name.clone()]
        } else {
            path
        };
        let mut crumbs = row![].spacing(U * 1.5).align_y(Center);
        for (i, segment) in segments.iter().enumerate() {
            if i > 0 {
                crumbs = crumbs.push(
                    text("›")
                        .size(T.fonts.log_size)
                        .color(color(T.text.line_number)),
                );
            }
            let is_last = i + 1 == segments.len();
            crumbs = crumbs.push(
                text(segment.clone())
                    .size(T.fonts.log_size)
                    .color(color(if is_last {
                        T.text.primary
                    } else {
                        T.text.secondary
                    }))
                    .wrapping(text::Wrapping::None),
            );
        }
        let column = tab
            .content
            .line(pos.line)
            .and_then(|line| line.text.get(..pos.column).map(|s| s.chars().count()))
            .unwrap_or(0);
        let footer = container(
            row![
                crumbs,
                Space::new().width(Fill),
                text(format!("Ln {}, Col {}", pos.line + 1, column + 1))
                    .size(T.fonts.log_size)
                    .color(color(T.text.muted)),
            ]
            .spacing(U * 2.)
            .padding([0., U * 3.])
            .height(T.sizes.status_bar)
            .align_y(Center),
        )
        .width(Fill)
        .style(|_| container::Style::default().background(color(T.bg.editor)));
        let mut body = if tab.show_diff {
            column![tabs, diff_view(tab, self.read_only)]
        } else if tab.show_resolved {
            column![tabs, resolved_view(tab, &self.env)]
        } else {
            let mut code_body = column![tabs];
            if focused && self.find.open {
                code_body = code_body
                    .push(find::bar(&self.find, self.read_only).map(Message::Find))
                    .push(h_divider());
            }
            let mut code_body = code_body.push(
                container(editor)
                    .height(Fill)
                    .width(Fill)
                    .style(|_| container::Style::default().background(color(T.bg.editor))),
            );
            if completing {
                code_body = code_body.push(h_divider()).push(self.yaml.choices());
            } else if let Some(d) = diagnostics.get(tab.problem) {
                let mut warning = row![
                    text("▲").size(T.fonts.log_size).color(color(T.status.warn)),
                    button(
                        text(&d.message)
                            .size(T.fonts.log_size)
                            .color(color(T.text.warn_card_text))
                            .wrapping(text::Wrapping::WordOrGlyph)
                            .width(Fill)
                    )
                    .width(Fill)
                    .padding(0)
                    .style(link_button_style(T.text.warn_card_text))
                    .on_press(Message::Problem(tab.problem)),
                ]
                .align_y(Center)
                .spacing(U * 1.5);
                warning = warning.push(
                    button(text("Explain").size(T.fonts.log_size))
                        .style(link_button_style(T.text.warn_card_title))
                        .padding([U * 0.75, U * 1.5])
                        .on_press(Message::Explain(tab.problem, d.message.clone())),
                );
                if diagnostics.len() > 1 {
                    warning = warning
                        .push(
                            text(format!("{}/{}", tab.problem + 1, diagnostics.len()))
                                .size(T.fonts.log_size)
                                .color(color(T.text.warn_card_text)),
                        )
                        .push(
                            button(text("Next").size(T.fonts.log_size))
                                .padding([U * 0.75, U * 2.])
                                .style(secondary_button_style)
                                .on_press(Message::Problem((tab.problem + 1) % diagnostics.len())),
                        );
                }
                if !self.read_only
                    && let Some(fix) = &d.fix
                {
                    warning = warning.push(
                        container(
                            button(
                                text(&fix.title)
                                    .size(T.fonts.log_size)
                                    .font(font_ui_medium())
                                    .wrapping(text::Wrapping::WordOrGlyph),
                            )
                            .padding([U * 0.75, U * 2.])
                            .style(link_button_style(T.text.warn_card_title))
                            .on_press(Message::Apply(tab.problem)),
                        )
                        .max_width(240.0),
                    );
                }
                code_body = code_body.push(h_divider()).push(
                    container(warning)
                        .padding([U * 1.5, U * 3.])
                        .width(Fill)
                        .clip(true)
                        .style(|_| container::Style::default().background(color(T.bg.warn))),
                );
            }
            code_body
        };
        body = body.push(h_divider()).push(footer).height(Fill);
        let body: Element<'_, Message> = container(body)
            .width(Fill)
            .height(Fill)
            .clip(true)
            .style(|_| container::Style::default().background(color(T.bg.panel)))
            .into();
        if focused {
            body
        } else {
            body.map(|msg| match msg {
                Message::HoverAt { .. } | Message::HoverLeaveCode | Message::HoverDismiss => {
                    Message::HoverNoop
                }
                other => other,
            })
        }
    }
}

fn diff_view<'a>(tab: &'a Tab, read_only: bool) -> Element<'a, Message> {
    let diffs = &tab.decorations.diffs;
    let summary = match diffs.len() {
        0 => "All comparable fields match deployed containers".to_owned(),
        1 => "1 difference between file and deployed containers".to_owned(),
        n => format!("{n} differences between file and deployed containers"),
    };
    let header = container(
        row![
            text("Live vs. file")
                .size(T.fonts.ui_size)
                .font(font_ui_semibold())
                .color(color(T.text.primary)),
            text(summary)
                .size(T.fonts.log_size)
                .color(color(if diffs.is_empty() {
                    T.text.muted
                } else {
                    T.status.warn
                })),
            Space::new().width(Fill),
            button(text("Back to editor").size(T.fonts.log_size))
                .padding([U * 0.75, U * 2.])
                .style(secondary_button_style)
                .on_press(Message::ToggleDiff),
        ]
        .spacing(U * 2.)
        .align_y(Center),
    )
    .padding([U * 1.5, U * 3.])
    .width(Fill)
    .style(|_| container::Style::default().background(color(T.bg.panel)));

    let content: Element<'a, Message> = if diffs.is_empty() {
        container(
            text("No differences found between this Compose file and deployed containers.")
                .size(T.fonts.log_size)
                .color(color(T.text.muted)),
        )
        .center(Fill)
        .into()
    } else {
        struct ServiceDiffGroup<'a> {
            service: &'a str,
            target: Option<&'a ResourceId>,
            first_line: usize,
            entries: Vec<(usize, &'a DiffEntry)>,
        }
        let mut groups: Vec<ServiceDiffGroup<'a>> = Vec::new();
        for (idx, entry) in diffs.iter().enumerate() {
            if let Some(group) = groups.iter_mut().find(|g| g.service == entry.service) {
                group.entries.push((idx, entry));
            } else {
                groups.push(ServiceDiffGroup {
                    service: entry.service.as_str(),
                    target: entry.target.as_ref(),
                    first_line: entry.line,
                    entries: vec![(idx, entry)],
                });
            }
        }
        let mut list = column![].spacing(U * 3.).padding(U * 3.).width(Fill);
        for ServiceDiffGroup {
            service,
            target,
            first_line,
            entries,
        } in groups
        {
            let mut group_head = row![
                text(service)
                    .size(T.fonts.ui_size)
                    .font(font_ui_semibold())
                    .color(color(T.text.primary)),
                Space::new().width(Fill),
            ]
            .spacing(U * 2.)
            .align_y(Center);
            if let Some(target) = target {
                group_head = group_head.push(
                    button(text("Inspect").size(T.fonts.log_size))
                        .padding([U * 0.5, U * 1.5])
                        .style(link_button_style(T.text.link_on_panel))
                        .on_press(Message::Inspect(target.clone())),
                );
            }
            group_head = group_head.push(
                button(text(format!("Line {} ↗", first_line + 1)).size(T.fonts.log_size))
                    .padding([U * 0.5, U * 1.5])
                    .style(link_button_style(T.text.link_on_panel))
                    .on_press(Message::JumpLine(first_line)),
            );

            let mut group_col = column![group_head].spacing(U * 1.5).width(Fill);
            for (idx, entry) in entries {
                let mut card_head = row![
                    text(&entry.field)
                        .size(T.fonts.log_size)
                        .font(font_code())
                        .color(color(T.syntax.key)),
                    Space::new().width(Fill),
                    button(text(format!("Line {}", entry.line + 1)).size(T.fonts.log_size))
                        .padding([U * 0.5, U * 1.5])
                        .style(link_button_style(T.text.secondary))
                        .on_press(Message::JumpLine(entry.line)),
                ]
                .spacing(U * 1.5)
                .align_y(Center);
                if !read_only && entry.revert.is_some() {
                    card_head = card_head.push(
                        button(text("Use deployed").size(T.fonts.log_size))
                            .padding([U * 0.75, U * 2.])
                            .style(secondary_button_style)
                            .on_press(Message::RevertDiff(idx)),
                    );
                }
                let live_row = container(
                    row![
                        text("- live")
                            .size(T.fonts.log_size)
                            .font(font_code())
                            .color(color(T.text.error)),
                        text(entry.live.as_deref().unwrap_or("not deployed"))
                            .size(T.fonts.log_size)
                            .font(font_code())
                            .color(color(T.text.primary))
                            .wrapping(text::Wrapping::WordOrGlyph)
                            .width(Fill),
                    ]
                    .spacing(U * 2.)
                    .align_y(iced::Alignment::Start),
                )
                .padding([U, U * 2.])
                .width(Fill)
                .style(|_| container::Style {
                    background: Some(color(T.bg.error).into()),
                    border: iced::border::rounded(U),
                    ..Default::default()
                });
                let file_row = container(
                    row![
                        text("+ file")
                            .size(T.fonts.log_size)
                            .font(font_code())
                            .color(color(T.status.ok)),
                        text(&entry.file)
                            .size(T.fonts.log_size)
                            .font(font_code())
                            .color(color(T.text.primary))
                            .wrapping(text::Wrapping::WordOrGlyph)
                            .width(Fill),
                    ]
                    .spacing(U * 2.)
                    .align_y(iced::Alignment::Start),
                )
                .padding([U, U * 2.])
                .width(Fill)
                .style(|_| container::Style {
                    background: Some(color(T.bg.ok).into()),
                    border: iced::border::rounded(U),
                    ..Default::default()
                });
                group_col = group_col.push(
                    container(column![card_head, live_row, file_row].spacing(U))
                        .padding(U * 2.)
                        .width(Fill)
                        .style(|_| container::Style {
                            background: Some(color(T.bg.panel).into()),
                            border: iced::Border {
                                color: color(T.border.divider),
                                width: 1.0,
                                radius: (U * 1.5).into(),
                            },
                            ..Default::default()
                        }),
                );
            }
            list = list.push(group_col);
        }
        scrollable(list).height(Fill).width(Fill).into()
    };

    column![
        header,
        h_divider(),
        container(content)
            .height(Fill)
            .width(Fill)
            .style(|_| container::Style::default().background(color(T.bg.editor))),
    ]
    .height(Fill)
    .width(Fill)
    .into()
}

fn strip_yaml_quotes(raw: &str) -> (&str, Option<char>) {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 {
        let bytes = trimmed.as_bytes();
        let first = bytes[0] as char;
        let last = bytes[trimmed.len() - 1] as char;
        if (first == '\'' || first == '"') && first == last {
            return (&trimmed[1..trimmed.len() - 1], Some(first));
        }
    }
    (trimmed, None)
}

enum ServiceImageEdit {
    Scalar {
        tab_idx: usize,
        query: dockyard_editor::ImageQuery,
    },
    EnvVar {
        env_tab_idx: usize,
        query: dockyard_editor::ImageQuery,
        line: usize,
        var_name: String,
    },
}

fn replace_dotenv_var_value(
    source: &str,
    preferred_line: usize,
    var_name: &str,
    new_val: &str,
) -> Option<(Range<usize>, String)> {
    let mut lines: Vec<(usize, &str)> = Vec::new();
    let mut offset = 0usize;
    for chunk in source.split_inclusive('\n') {
        let stripped = chunk
            .strip_suffix("\r\n")
            .or_else(|| chunk.strip_suffix('\n'))
            .unwrap_or(chunk);
        lines.push((offset, stripped));
        offset += chunk.len();
    }
    if source.ends_with('\n') {
        lines.push((offset, ""));
    }

    let find_on_line = |line_start: usize, line: &str| -> Option<(Range<usize>, String)> {
        let lead = line.len() - line.trim_start().len();
        let trimmed = &line[lead..];
        if trimmed.is_empty() || trimmed.starts_with('#') {
            return None;
        }
        let body_offset = if let Some(after) = trimmed
            .strip_prefix("export ")
            .or_else(|| trimmed.strip_prefix("export\t"))
        {
            lead + 7 + (after.len() - after.trim_start().len())
        } else {
            lead
        };
        let body = &line[body_offset..];
        let eq = body.find('=')?;
        if body[..eq].trim() != var_name {
            return None;
        }
        let after_eq = body_offset + eq + 1;
        let val_ws = line[after_eq..].len() - line[after_eq..].trim_start().len();
        let val_start = after_eq + val_ws;
        let val_raw = &line[val_start..];
        let (val_end, quote) = if let Some(rest) = val_raw.strip_prefix('\'') {
            if let Some(end) = rest.find('\'') {
                (val_start + 1 + end + 1, Some('\''))
            } else {
                (line.len(), None)
            }
        } else if let Some(rest) = val_raw.strip_prefix('"') {
            let mut escaped = false;
            let mut end_rel = None;
            for (idx, ch) in rest.char_indices() {
                if escaped {
                    escaped = false;
                    continue;
                }
                if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    end_rel = Some(idx);
                    break;
                }
            }
            if let Some(end) = end_rel {
                (val_start + 1 + end + 1, Some('"'))
            } else {
                (line.len(), None)
            }
        } else {
            let bytes = val_raw.as_bytes();
            let comment_rel = bytes.iter().enumerate().find_map(|(idx, &b)| {
                (b == b'#' && idx > 0 && bytes[idx - 1].is_ascii_whitespace()).then_some(idx)
            });
            let code_end = val_start + comment_rel.unwrap_or(val_raw.len());
            let trimmed_end = line[val_start..code_end].trim_end().len() + val_start;
            (trimmed_end, None)
        };
        let replacement = match quote {
            Some(q) => format!("{q}{new_val}{q}"),
            None => new_val.to_owned(),
        };
        Some((line_start + val_start..line_start + val_end, replacement))
    };

    if let Some(&(start, line)) = lines.get(preferred_line)
        && let Some(hit) = find_on_line(start, line)
    {
        return Some(hit);
    }
    lines
        .into_iter()
        .find_map(|(start, line)| find_on_line(start, line))
}

fn build_env_from_tabs(tabs: &[Tab]) -> dockyard_editor::EnvMap {
    let mut non_dot_env = Vec::new();
    let mut dot_env = Vec::new();
    for tab in tabs {
        if tab.syntax.language() != Language::Dotenv {
            continue;
        }
        let base = tab.name.rsplit('/').next().unwrap_or(&tab.name);
        if base == ".env" {
            dot_env.push((tab.name.clone(), tab.source.clone()));
        } else {
            non_dot_env.push((tab.name.clone(), tab.source.clone()));
        }
    }
    non_dot_env.extend(dot_env);
    dockyard_editor::EnvMap::from_files(&non_dot_env)
}

fn resolved_view<'a>(tab: &'a Tab, env: &'a dockyard_editor::EnvMap) -> Element<'a, Message> {
    static EMPTY_DECORATIONS: Decorations = Decorations {
        gutters: Vec::new(),
        inlays: Vec::new(),
        diagnostics: Vec::new(),
        diffs: Vec::new(),
        image_watches: Vec::new(),
    };
    let Some(cache) = &tab.resolved else {
        return container(
            text("Resolved preview is only available for YAML Compose files.")
                .size(T.fonts.log_size)
                .color(color(T.text.muted)),
        )
        .center(Fill)
        .into();
    };
    let summary = match (cache.resolved_count, cache.unresolved_count) {
        (0, 0) => "No variable references · Secrets masked".to_owned(),
        (r, 0) => format!(
            "{r} variable{} inserted · Secrets masked",
            if r == 1 { "" } else { "s" }
        ),
        (r, u) => format!("{r} inserted · {u} unset · Secrets masked"),
    };
    let mut head = row![
        text("Resolved preview")
            .size(T.fonts.ui_size)
            .font(font_ui_semibold())
            .color(color(T.text.primary)),
        text(summary)
            .size(T.fonts.log_size)
            .color(color(if cache.unresolved_count > 0 {
                T.status.warn
            } else {
                T.text.muted
            })),
        Space::new().width(Fill),
    ]
    .spacing(U * 2.)
    .align_y(Center);
    if let Some(first_env) = env.file_names().first().copied() {
        let base = first_env.rsplit('/').next().unwrap_or(first_env);
        head = head.push(
            button(text(format!("Edit {base}")).size(T.fonts.log_size))
                .padding([U * 0.75, U * 2.])
                .style(link_button_style(T.text.link_on_panel))
                .on_press(Message::OpenFile(first_env.to_owned(), 0)),
        );
    }
    head = head.push(
        button(text("Back to editor").size(T.fonts.log_size))
            .padding([U * 0.75, U * 2.])
            .style(secondary_button_style)
            .on_press(Message::ToggleResolved),
    );
    let header = container(head)
        .padding([U * 1.5, U * 3.])
        .width(Fill)
        .style(|_| container::Style::default().background(color(T.bg.panel)));

    let doc_key = (0, 0);
    let editor = responsive(move |size| {
        let columns = cache
            .source
            .lines()
            .map(|line| line.chars().count())
            .max()
            .unwrap_or_default();
        let width = size.width.max(GUTTER + PAD * 2. + CELL * columns as f32);
        let input = text_editor(&cache.content)
            .width(width)
            .wrapping(text::Wrapping::None)
            .padding(iced::Padding::new(PAD).left(GUTTER))
            .font(font_code())
            .size(T.fonts.code_size)
            .line_height(iced::widget::text::LineHeight::Absolute(
                T.sizes.log_row.into(),
            ))
            .highlight_with::<Lines>(cache.spans.clone(), format_token)
            .style(|_, _| text_editor::Style {
                background: color(T.bg.editor).into(),
                border: Default::default(),
                placeholder: color(T.text.muted),
                value: color(T.text.editor),
                selection: color(T.bg.selection),
            })
            .key_binding(move |key| {
                use text_editor::Binding;
                binding(key, false, false, false).filter(|b| {
                    matches!(
                        b,
                        Binding::Unfocus
                            | Binding::Copy
                            | Binding::Move(_)
                            | Binding::Select(_)
                            | Binding::SelectAll
                            | Binding::SelectWord
                            | Binding::SelectLine
                    )
                })
            })
            .on_action(Message::ResolvedAction);
        let layer = canvas(overlay::Overlay {
            doc_key,
            source: &cache.source,
            decorations: &EMPTY_DECORATIONS,
            current: usize::MAX,
            hovered_range: None,
            matches: &[],
            current_match: None,
        })
        .width(Fill)
        .height(Fill);
        scrollable(stack![input, layer].width(width))
            .direction(scrollable::Direction::Both {
                horizontal: Default::default(),
                vertical: Default::default(),
            })
            .width(Fill)
            .height(Fill)
            .into()
    });

    column![
        header,
        h_divider(),
        container(editor)
            .height(Fill)
            .width(Fill)
            .style(|_| container::Style::default().background(color(T.bg.editor))),
    ]
    .height(Fill)
    .width(Fill)
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use text_editor::{Action, Edit};

    #[test]
    fn local_file_tracks_only_the_selected_project_and_loses_removed_links() {
        use dockyard_core::{Backend, BackendEvent, FakeBackend};
        let fake = FakeBackend::mockup(Default::default()).remove(0);
        let store = Store::new(Default::default());
        let backend = fake.id();
        let source = "name: different\nservices:\n  api: {}\n  absent: {}\n";
        let services = dockyard_compose::Services::new(Some("dev-stack".into()), None);
        let mut editor = Editor::compose("local.yaml", source, vec![Arc::new(services)]);
        editor.refresh(&store, &backend);
        assert!(editor.tabs[0].decorations.gutters.is_empty());
        for resource in &fake.data().resources {
            store.apply(BackendEvent::Upsert(resource.clone()));
        }
        editor.refresh(&store, &backend);
        assert_eq!(editor.tabs.len(), 1);
        assert_eq!(editor.tabs[0].name, "local.yaml");
        assert!(!editor.yaml.started());
        let decorations = &editor.tabs[0].decorations;
        assert_eq!(decorations.gutters.len(), 2);
        assert_eq!(decorations.inlays.len(), 1);
        let api = &decorations.gutters[1];
        assert_eq!(api.line, 2);
        assert_eq!(store.get(&api.target).unwrap().name, "api");
        store.apply(BackendEvent::Removed(api.target.clone()));
        editor.refresh(&store, &backend);
        assert_eq!(editor.tabs[0].decorations.gutters.len(), 1);
        assert!(editor.tabs[0].decorations.inlays.is_empty());
    }

    #[test]
    fn focus_diagnostic_selects_the_fix_for_a_service() {
        use dockyard_core::{Backend, BackendEvent, FakeBackend};
        let fake = FakeBackend::mockup(Default::default()).remove(0);
        let store = Store::new(Default::default());
        let backend = fake.id();
        let mut editor = Editor::examples(vec![Arc::new(dockyard_compose::DemoServices)]);
        for resource in &fake.data().resources {
            store.apply(BackendEvent::Upsert(resource.clone()));
        }
        for stats in &fake.data().stats {
            for sample in &stats.samples {
                store.apply(BackendEvent::Stats(stats.resource.clone(), sample.clone()));
            }
        }
        editor.refresh(&store, &backend);
        assert_eq!(editor.fix_index("api · "), None);
        assert!(
            editor
                .focus_diagnostic("api · ", &store, &backend)
                .is_none()
        );
        let index = editor.fix_index("redis · ").unwrap();
        assert!(
            editor
                .focus_diagnostic("redis · ", &store, &backend)
                .is_some()
        );
        let tab = &editor.tabs[0];
        assert_eq!(tab.problem, index);
        let range = &tab.decorations.diagnostics[index].range;
        assert_eq!(
            tab.content.cursor().position.line,
            tab.source[..range.start].matches('\n').count()
        );
    }

    #[test]
    fn demo_warning_tracks_edits_fixes_and_undo() {
        use dockyard_core::{Backend, BackendEvent, FakeBackend};
        let fake = FakeBackend::mockup(Default::default()).remove(0);
        let store = Store::new(Default::default());
        let backend = fake.id();
        let mut editor = Editor::examples(vec![Arc::new(dockyard_compose::DemoServices)]);
        for resource in &fake.data().resources {
            store.apply(BackendEvent::Upsert(resource.clone()));
        }
        editor.refresh(&store, &backend);
        let early = &editor.tabs[0].decorations.diagnostics;
        assert_eq!(early.len(), 1);
        assert!(!early[0].message.contains("peak"));
        for stats in &fake.data().stats {
            for sample in &stats.samples {
                store.apply(BackendEvent::Stats(stats.resource.clone(), sample.clone()));
            }
        }
        editor.refresh(&store, &backend);
        let original = editor.tabs[0].source.clone();
        let send = |editor: &mut Editor, message| {
            let _ = editor.update(message, &store, &backend);
        };
        send(
            &mut editor,
            Message::Action(Action::Edit(Edit::Paste(Arc::new("# café\n".into())))),
        );
        send(&mut editor, Message::Problem(0));
        let pos = editor.tabs[0].content.cursor().position;
        assert_eq!(
            pos.line,
            original
                .lines()
                .position(|line| line.contains("mem_limit"))
                .unwrap()
                + 1
        );
        send(&mut editor, Message::Apply(0));
        let expected = format!("# café\n{original}");
        assert_eq!(editor.tabs[0].source, expected.replace("64m", "256m"));
        assert_eq!(editor.tabs[0].decorations.diagnostics.len(), 1);
        assert!(
            editor.tabs[0].decorations.diagnostics[0]
                .message
                .starts_with("redis drift · ")
        );
        assert_eq!(editor.tabs[0].decorations.diffs.len(), 1);
        send(&mut editor, Message::Undo);
        assert_eq!(editor.tabs[0].source, expected);
        assert_eq!(editor.tabs[0].decorations.diagnostics.len(), 1);
        assert!(
            editor.tabs[0].decorations.diagnostics[0]
                .message
                .starts_with("redis · Docker reported an OOM kill")
        );
        assert!(editor.tabs[0].decorations.diffs.is_empty());
        send(&mut editor, Message::Select(1));
        assert!(editor.tabs[1].decorations.gutters.is_empty());
        assert!(editor.tabs[1].decorations.diagnostics.is_empty());
        send(&mut editor, Message::Select(0));
        send(&mut editor, Message::Redo);
        assert_eq!(editor.tabs[0].decorations.diagnostics.len(), 1);
        assert!(
            editor.tabs[0].decorations.diagnostics[0]
                .message
                .starts_with("redis drift · ")
        );
        assert_eq!(editor.tabs[0].decorations.diffs.len(), 1);
    }

    #[test]
    fn tabs_preserve_edits_selection_and_history() {
        let mut editor = Editor::examples(vec![]);
        let store = Store::new(Default::default());
        let backend = BackendId("demo".into());
        macro_rules! send {
            ($msg:expr) => {
                let _ = editor.update($msg, &store, &backend);
            };
        }
        let yaml = editor.tabs[0].source.clone();
        send!(Message::Action(Action::SelectAll));
        send!(Message::Action(Action::Edit(Edit::Paste(Arc::new(
            "app: café".into(),
        )))));
        assert_eq!(editor.tabs[0].source, "app: café");
        assert!(editor.tabs[0].history.is_dirty());
        let cursor = editor.tabs[0].content.cursor();
        send!(Message::Select(1));
        assert!(editor.tabs[1].source.starts_with("FROM"));
        send!(Message::Undo);
        assert!(!editor.tabs[1].history.is_dirty());
        send!(Message::Select(0));
        assert_eq!(editor.tabs[0].content.cursor(), cursor);
        send!(Message::Undo);
        assert_eq!(editor.tabs[0].source, yaml);
        assert!(!editor.tabs[0].history.is_dirty());
        send!(Message::Redo);
        assert_eq!(editor.tabs[0].content.text(), "app: café");
        assert_eq!(editor.tabs[0].content.cursor(), cursor);
    }

    #[test]
    fn remote_files_keep_selection_support_edits_and_never_start_lsp() {
        let files = vec![
            (
                "/cluster/very/long/path/config.yaml".into(),
                "name: remote\n".into(),
            ),
            ("/cluster/other.yaml".into(), "kind: Pod\n".into()),
        ];
        let mut editor = Editor::remote(files, vec![]);
        let store = Store::new(Default::default());
        let backend = BackendId("remote".into());
        let original = editor.tabs[0].source.clone();
        let _ = editor.start_yaml();
        assert!(!editor.yaml.started());
        let _ = editor.update(Message::Action(Action::SelectAll), &store, &backend);
        let _ = editor.update(
            Message::Action(Action::Edit(Edit::Paste(Arc::new("changed".into())))),
            &store,
            &backend,
        );
        assert_eq!(editor.active_text(), "changed");
        assert!(editor.tab_dirty(0));
        assert!(editor.any_dirty());
        editor.mark_tab_saved(0);
        assert!(!editor.tab_dirty(0));
        let _ = editor.update(Message::Undo, &store, &backend);
        assert_eq!(editor.tabs[0].source, original);
        assert!(editor.tab_dirty(0));
        let _ = editor.update(Message::Redo, &store, &backend);
        assert_eq!(editor.tabs[0].source, "changed");
        let _ = editor.update(Message::Select(1), &store, &backend);
        assert_eq!(editor.tabs[1].name, "/cluster/other.yaml");
    }

    #[test]
    fn focus_definition_switches_tab_and_jumps_to_service_line() {
        use dockyard_core::{Backend, BackendEvent, FakeBackend, ResourceKind};
        let fake = FakeBackend::mockup(Default::default()).remove(0);
        let store = Store::new(Default::default());
        let backend = fake.id();
        for resource in &fake.data().resources {
            store.apply(BackendEvent::Upsert(resource.clone()));
        }
        let mut editor = Editor::examples(vec![Arc::new(dockyard_compose::DemoServices)]);
        editor.refresh(&store, &backend);
        let _ = editor.update(Message::Select(1), &store, &backend);
        assert_eq!(editor.active_tab(), 1);

        let redis = ResourceId::new(&backend, ResourceKind::ComposeService, "dev-stack/redis");
        assert!(editor.has_definition(&redis));
        assert!(editor.focus_definition(&redis).is_some());
        assert_eq!(editor.active_tab(), 0);
        let line = editor.tabs[0].content.cursor().position.line;
        assert_eq!(editor.tabs[0].scroll.x, 0.0);
        assert_eq!(editor.tabs[0].scroll.y, line as f32 * ROW);
        assert!(
            editor.tabs[0]
                .source
                .lines()
                .nth(line)
                .unwrap()
                .trim_start()
                .starts_with("redis:")
        );

        let missing = ResourceId::new(&backend, ResourceKind::Image, "sha256:nope");
        assert!(!editor.has_definition(&missing));
        assert!(editor.focus_definition(&missing).is_none());
    }

    #[test]
    fn toggle_diff_reverts_field_on_local_and_remote_editors() {
        use dockyard_core::{Backend, BackendEvent, FakeBackend};
        let fake = FakeBackend::mockup(Default::default()).remove(0);
        let store = Store::new(Default::default());
        let backend = fake.id();
        for resource in &fake.data().resources {
            store.apply(BackendEvent::Upsert(resource.clone()));
        }
        let mut editor = Editor::examples(vec![Arc::new(dockyard_compose::DemoServices)]);
        editor.refresh(&store, &backend);
        assert!(editor.has_diff_context());
        assert!(editor.tabs[0].decorations.diffs.is_empty());

        let _ = editor.update(Message::Apply(0), &store, &backend);
        assert_eq!(editor.tabs[0].decorations.diffs.len(), 1);
        assert!(editor.toggle_diff());
        assert!(editor.tabs[0].show_diff);

        let _ = editor.update(Message::RevertDiff(0), &store, &backend);
        assert!(editor.tabs[0].decorations.diffs.is_empty());
        assert!(editor.tabs[0].show_diff);
        let _ = editor.update(Message::Undo, &store, &backend);
        assert_eq!(editor.tabs[0].decorations.diffs.len(), 1);

        let mut remote = Editor::remote(
            vec![("/app/compose.yml".into(), editor.tabs[0].source.clone())],
            vec![Arc::new(dockyard_compose::DemoServices)],
        );
        remote.refresh(&store, &backend);
        assert_eq!(remote.tabs[0].decorations.diffs.len(), 1);
        let _ = remote.update(Message::ToggleDiff, &store, &backend);
        assert!(remote.tabs[0].show_diff);
        let _ = remote.update(Message::RevertDiff(0), &store, &backend);
        assert!(remote.tabs[0].decorations.diffs.is_empty());
        let _ = remote.update(Message::Undo, &store, &backend);
        assert_eq!(remote.tabs[0].decorations.diffs.len(), 1);
        let _ = remote.update(Message::JumpLine(2), &store, &backend);
        assert!(!remote.tabs[0].show_diff);
    }

    #[test]
    fn hover_image_update_replaces_tag_and_supports_undo() {
        use dockyard_core::{Backend, BackendEvent, FakeBackend};
        use dockyard_editor::{ImageUpdateInfo, ImageUpdateStatus};

        let fake = FakeBackend::mockup(Default::default()).remove(0);
        let store = Store::new(Default::default());
        let backend = fake.id();
        for resource in &fake.data().resources {
            store.apply(BackendEvent::Upsert(resource.clone()));
        }
        let mut editor = Editor::examples(vec![Arc::new(dockyard_compose::DemoServices)]);
        editor.refresh(&store, &backend);

        let line = editor.tabs[0]
            .source
            .lines()
            .position(|l| l.contains("image: redis:7.4"))
            .unwrap();
        let col = editor.tabs[0]
            .source
            .lines()
            .nth(line)
            .unwrap()
            .find("redis:7.4")
            .unwrap();

        let _ = editor.update(Message::HoverAt { line, col }, &store, &backend);
        let _ = editor.update(Message::HoverShow(1), &store, &backend);
        assert!(editor.hover_open());
        let range = editor.hover.highlighted_range(0).unwrap();
        assert_eq!(&editor.tabs[0].source[range.clone()], "redis:7.4");

        let _ = editor.update(
            Message::ImageVersions(
                "redis:7.4".into(),
                Box::new(ImageUpdateInfo {
                    status: ImageUpdateStatus::UpdateAvailable,
                    registry: "docker.io".into(),
                    repository: "redis".into(),
                    current_tag: "7.4".into(),
                    recommended: Some("7.4.3".into()),
                    newer_versions: vec!["7.4.3".into(), "8.0.0".into()],
                    all_tags: Vec::new(),
                    closest_version: None,
                    remote_tag: None,
                    note: None,
                }),
            ),
            &store,
            &backend,
        );

        let _ = editor.update(
            Message::HoverReplace(range, "redis:7.4.3".into()),
            &store,
            &backend,
        );
        assert!(!editor.hover_open());
        assert!(editor.tabs[0].source.contains("image: redis:7.4.3"));
        assert!(
            editor.tabs[0]
                .decorations
                .diffs
                .iter()
                .any(|d| d.service == "redis" && d.field == "image")
        );

        let _ = editor.update(Message::Undo, &store, &backend);
        assert!(
            editor.tabs[0]
                .source
                .lines()
                .any(|line| line.trim() == "image: redis:7.4")
        );
        assert!(
            !editor.tabs[0]
                .decorations
                .diffs
                .iter()
                .any(|d| d.service == "redis" && d.field == "image")
        );
    }

    #[test]
    fn hover_mem_limit_and_caret_quick_doc_surface_diagnostics() {
        use dockyard_core::{Backend, BackendEvent, FakeBackend};

        let fake = FakeBackend::mockup(Default::default()).remove(0);
        let store = Store::new(Default::default());
        let backend = fake.id();
        for resource in &fake.data().resources {
            store.apply(BackendEvent::Upsert(resource.clone()));
        }
        let mut editor = Editor::examples(vec![Arc::new(dockyard_compose::DemoServices)]);
        editor.refresh(&store, &backend);

        let line = editor.tabs[0]
            .source
            .lines()
            .position(|l| l.contains("mem_limit: 64m"))
            .unwrap();
        let col = editor.tabs[0]
            .source
            .lines()
            .nth(line)
            .unwrap()
            .find("64m")
            .unwrap();
        editor.tabs[0].content.move_to(text_editor::Cursor {
            position: text_editor::Position { line, column: col },
            selection: None,
        });

        let _ = editor.update(Message::HoverAtCaret, &store, &backend);
        assert!(editor.hover_open());
        let _ = editor.update(Message::HoverDismiss, &store, &backend);
        assert!(!editor.hover_open());
    }

    #[test]
    fn image_tags_panel_opens_filters_and_applies_with_undo() {
        use dockyard_core::{Backend, BackendEvent, FakeBackend};
        use dockyard_editor::{
            ImageQuery, ImageTagEntry, ImageUpdateInfo, ImageUpdateStatus, TagCategory,
        };

        let fake = FakeBackend::mockup(Default::default()).remove(0);
        let store = Store::new(Default::default());
        let backend = fake.id();
        for resource in &fake.data().resources {
            store.apply(BackendEvent::Upsert(resource.clone()));
        }
        let mut editor = Editor::examples(vec![Arc::new(dockyard_compose::DemoServices)]);
        editor.refresh(&store, &backend);

        let start = editor.tabs[0].source.find("redis:7.4").unwrap();
        let query = ImageQuery {
            image_ref: "redis:7.4".into(),
            value_range: start..start + "redis:7.4".len(),
            quote: None,
            editable: true,
            env_target: None,
            local_context: None,
        };
        let _ = editor.update(Message::OpenImageTags(Box::new(query)), &store, &backend);
        assert!(editor.tags_open());
        assert!(!editor.hover_open());

        let _ = editor.update(
            Message::ImageVersions(
                "redis:7.4".into(),
                Box::new(ImageUpdateInfo {
                    status: ImageUpdateStatus::UpdateAvailable,
                    registry: "docker.io".into(),
                    repository: "redis".into(),
                    current_tag: "7.4".into(),
                    recommended: Some("7.4.3".into()),
                    newer_versions: vec!["7.4.3".into(), "8.0.0".into()],
                    all_tags: vec![
                        ImageTagEntry {
                            tag: "8.0.0".into(),
                            category: TagCategory::Newer,
                            variant: None,
                            major: Some(8),
                            updated: None,
                            size_bytes: None,
                        },
                        ImageTagEntry {
                            tag: "7.4.3".into(),
                            category: TagCategory::Recommended,
                            variant: None,
                            major: Some(7),
                            updated: None,
                            size_bytes: None,
                        },
                        ImageTagEntry {
                            tag: "7.4".into(),
                            category: TagCategory::Current,
                            variant: None,
                            major: Some(7),
                            updated: None,
                            size_bytes: None,
                        },
                    ],
                    closest_version: None,
                    remote_tag: None,
                    note: None,
                }),
            ),
            &store,
            &backend,
        );

        let _ = editor.update(Message::ImageTagsFilter("7.4.3".into()), &store, &backend);
        let panel = editor.tags_panel.as_ref().unwrap();
        assert_eq!(panel.filtered_entries().len(), 1);

        let _ = editor.update(Message::ImageTagsApply("7.4.3".into()), &store, &backend);
        assert!(!editor.tags_open());
        assert!(editor.tabs[0].source.contains("image: redis:7.4.3"));

        let _ = editor.update(Message::Undo, &store, &backend);
        assert!(
            editor.tabs[0]
                .source
                .lines()
                .any(|line| line.trim() == "image: redis:7.4")
        );
    }

    #[test]
    fn env_tab_edits_update_yaml_inlays_resolved_preview_and_open_file_jumps() {
        use dockyard_core::{Backend, BackendEvent, FakeBackend};
        use dockyard_editor::InlayKind;

        let fake = FakeBackend::mockup(Default::default()).remove(0);
        let store = Store::new(Default::default());
        let backend = fake.id();
        for resource in &fake.data().resources {
            store.apply(BackendEvent::Upsert(resource.clone()));
        }

        let compose = concat!(
            "name: dev-stack\n",
            "services:\n",
            "  api:\n",
            "    image: shop/api:${API_TAG}\n",
            "    environment:\n",
            "      DB_PASSWORD: ${DB_PASSWORD}\n",
        );
        let env_src = "API_TAG=1.14.2\nDB_PASSWORD=top-secret\n";
        let mut editor = Editor::local_files(
            vec![
                ("/stack/compose.yaml".into(), compose.into()),
                ("/stack/.env".into(), env_src.into()),
            ],
            vec![Arc::new(dockyard_compose::DemoServices)],
        );
        editor.refresh(&store, &backend);
        assert_eq!(editor.tabs[1].syntax.language(), Language::Dotenv);
        assert!(editor.has_interpolations());
        assert!(
            editor.tabs[0]
                .decorations
                .inlays
                .iter()
                .any(|i| i.text == "→ shop/api:1.14.2")
        );
        assert!(
            editor.tabs[0]
                .decorations
                .inlays
                .iter()
                .any(|i| i.text == "→ ••••"
                    && i.kind == InlayKind::VirtualValue { unresolved: false })
        );

        // Toggle Resolved preview and verify secret masking + read-only behavior.
        let _ = editor.update(Message::ToggleResolved, &store, &backend);
        assert!(editor.showing_resolved());
        let resolved = editor.tabs[0].resolved.as_ref().unwrap();
        assert!(resolved.source.contains("image: shop/api:1.14.2"));
        assert!(resolved.source.contains("DB_PASSWORD: ••••"));
        assert!(!resolved.source.contains("top-secret"));
        let _ = editor.update(
            Message::ResolvedAction(Action::Edit(Edit::Insert('X'))),
            &store,
            &backend,
        );
        assert!(
            !editor.tabs[0]
                .resolved
                .as_ref()
                .unwrap()
                .source
                .contains('X')
        );

        // OpenFile jumps to line 1 of .env and clears show_resolved.
        let _ = editor.update(Message::OpenFile("/stack/.env".into(), 1), &store, &backend);
        assert_eq!(editor.active_tab(), 1);
        assert!(!editor.tabs[0].show_diff);
        assert_eq!(editor.tabs[1].content.cursor().position.line, 1);

        // Edit .env tab live and verify YAML inlays and drift update immediately.
        let _ = editor.update(Message::Action(Action::SelectAll), &store, &backend);
        let _ = editor.update(
            Message::Action(Action::Edit(Edit::Paste(Arc::new(
                "API_TAG=2.0.0\nDB_PASSWORD=top-secret\n".into(),
            )))),
            &store,
            &backend,
        );
        assert!(
            editor.tabs[0]
                .decorations
                .inlays
                .iter()
                .any(|i| i.text == "→ shop/api:2.0.0")
        );
        assert!(
            editor.tabs[0]
                .decorations
                .diffs
                .iter()
                .any(|d| d.service == "api" && d.field == "image")
        );

        // Switch back to YAML tab and verify ToggleDiff vs ToggleResolved mutual exclusion.
        let _ = editor.update(Message::Select(0), &store, &backend);
        assert!(
            editor.tabs[0]
                .resolved
                .as_ref()
                .unwrap()
                .source
                .contains("2.0.0")
        );
        let _ = editor.update(Message::ToggleDiff, &store, &backend);
        assert!(editor.showing_diff());
        assert!(!editor.showing_resolved());
    }

    #[test]
    fn closest_version_updates_backing_env_var_and_refreshes_compose_inlays() {
        use dockyard_core::{Backend, BackendEvent, FakeBackend};
        use dockyard_editor::{EnvVarTarget, ImageQuery, ImageUpdateInfo, ImageUpdateStatus};

        let fake = FakeBackend::mockup(Default::default()).remove(0);
        let store = Store::new(Default::default());
        let backend = fake.id();
        for resource in &fake.data().resources {
            store.apply(BackendEvent::Upsert(resource.clone()));
        }

        let compose = concat!(
            "name: dev-stack\n",
            "services:\n",
            "  app:\n",
            "    image: ${APP_IMAGE}\n",
        );
        let env_src =
            "# pin commit\nAPP_IMAGE=\"ghcr.io/bookorbit/bookorbit@sha256:1534bc\" # keep\n";
        let mut editor = Editor::local_files(
            vec![
                ("/stack/compose.yaml".into(), compose.into()),
                ("/stack/.env".into(), env_src.into()),
            ],
            vec![Arc::new(dockyard_compose::DemoServices)],
        );
        editor.refresh(&store, &backend);

        // UpdateEnvVar preserves quotes & trailing comments and refreshes compose.yaml virtual inlays.
        let _ = editor.update(
            Message::UpdateEnvVar {
                file: "/stack/.env".into(),
                line: 1,
                var_name: "APP_IMAGE".into(),
                value: "ghcr.io/bookorbit/bookorbit:v1.3.1".into(),
            },
            &store,
            &backend,
        );
        assert_eq!(
            editor.tabs[1].source,
            "# pin commit\nAPP_IMAGE=\"ghcr.io/bookorbit/bookorbit:v1.3.1\" # keep\n"
        );
        assert!(editor.tab_dirty(1));
        assert!(
            editor.tabs[0]
                .decorations
                .inlays
                .iter()
                .any(|i| i.text == "→ ghcr.io/bookorbit/bookorbit:v1.3.1")
        );

        // ImageTagsApply on an env-backed ImageQuery also writes directly to .env.
        let start = editor.tabs[0].source.find("${APP_IMAGE}").unwrap();
        let query = ImageQuery {
            image_ref: "ghcr.io/bookorbit/bookorbit:v1.3.1".into(),
            value_range: start..start + "${APP_IMAGE}".len(),
            quote: None,
            editable: false,
            env_target: Some(EnvVarTarget {
                var_name: "APP_IMAGE".into(),
                file: "/stack/.env".into(),
                line: 1,
                whole_image: true,
            }),
            local_context: None,
        };
        let _ = editor.update(Message::OpenImageTags(Box::new(query)), &store, &backend);
        let _ = editor.update(
            Message::ImageVersions(
                "ghcr.io/bookorbit/bookorbit:v1.3.1".into(),
                Box::new(ImageUpdateInfo {
                    status: ImageUpdateStatus::UpdateAvailable,
                    registry: "ghcr.io".into(),
                    repository: "bookorbit/bookorbit".into(),
                    current_tag: "v1.3.1".into(),
                    recommended: Some("v1.4.0".into()),
                    newer_versions: vec!["v1.4.0".into()],
                    all_tags: Vec::new(),
                    closest_version: None,
                    remote_tag: None,
                    note: None,
                }),
            ),
            &store,
            &backend,
        );
        let _ = editor.update(Message::ImageTagsApply("v1.4.0".into()), &store, &backend);
        assert!(!editor.tags_open());
        assert!(
            editor.tabs[1]
                .source
                .contains("APP_IMAGE=\"ghcr.io/bookorbit/bookorbit:v1.4.0\" # keep")
        );
        assert!(
            editor.tabs[0]
                .decorations
                .inlays
                .iter()
                .any(|i| i.text == "→ ghcr.io/bookorbit/bookorbit:v1.4.0")
        );
    }

    #[test]
    fn apply_service_image_tag_updates_yaml_and_dotenv_with_undo() {
        use dockyard_core::{Backend, BackendEvent, FakeBackend};

        let fake = FakeBackend::mockup(Default::default()).remove(0);
        let store = Store::new(Default::default());
        for r in &fake.data().resources {
            store.apply(BackendEvent::Upsert(r.clone()));
        }
        let backend = fake.id();

        let compose = "services:\n  postgres:\n    image: 'postgres:16-alpine'\n  api:\n    image: ${API_IMAGE}\n";
        let dotenv = "API_IMAGE=shop/api:1.14.2 # comment\n";
        let mut editor = Editor::local_files(
            vec![
                ("compose.yaml".into(), compose.into()),
                (".env".into(), dotenv.into()),
            ],
            vec![Arc::new(dockyard_compose::DemoServices)],
        );
        editor.refresh(&store, &backend);

        assert!(editor.can_apply_service_image("postgres", Some("dev-stack")));
        assert!(editor.can_apply_service_image("api", Some("dev-stack")));
        assert!(!editor.can_apply_service_image("missing", Some("dev-stack")));

        let (msg, _) = editor
            .apply_service_image_tag(
                "postgres",
                Some("dev-stack"),
                "16.8-alpine",
                &store,
                &backend,
            )
            .unwrap();
        assert!(msg.contains("postgres:16.8-alpine"));
        assert!(editor.tabs[0].source.contains("'postgres:16.8-alpine'"));

        // Undo reverts the YAML scalar change cleanly.
        let _ = editor.update(Message::Undo, &store, &backend);
        assert!(editor.tabs[0].source.contains("'postgres:16-alpine'"));

        // Env-backed service image updates the .env tab.
        let (msg, _) = editor
            .apply_service_image_tag("api", Some("dev-stack"), "1.14.5", &store, &backend)
            .unwrap();
        assert!(msg.contains("shop/api:1.14.5"));
        assert!(
            editor.tabs[1]
                .source
                .contains("API_IMAGE=shop/api:1.14.5 # comment")
        );
    }

    #[test]
    fn latest_image_watch_adds_status_inlay_without_clobbering_virtual_inlays() {
        use dockyard_core::{BackendEvent, Health, ResourceSnapshot};
        use dockyard_editor::{
            ClosestVersion, ImageUpdateInfo, ImageUpdateStatus, InlayKind, RemoteTagStatus,
            VersionMatchKind,
        };

        let store = Store::new(Default::default());
        let backend = BackendId("docker:local".into());
        let proj_id = ResourceId::new(&backend, ResourceKind::ComposeProject, "mystack");
        let svc_id = ResourceId::new(&backend, ResourceKind::ComposeService, "mystack/web");
        let cont_id = ResourceId::new(&backend, ResourceKind::Container, "c1");
        store.apply(BackendEvent::Upsert(ResourceSnapshot {
            id: proj_id.clone(),
            parent: None,
            name: "mystack".into(),
            health: Health::Running,
            labels: Default::default(),
            detail: serde_json::json!({}),
        }));
        store.apply(BackendEvent::Upsert(ResourceSnapshot {
            id: svc_id.clone(),
            parent: Some(proj_id),
            name: "web".into(),
            health: Health::Running,
            labels: Default::default(),
            detail: serde_json::json!({"image": "nginx:latest"}),
        }));
        store.apply(BackendEvent::Upsert(ResourceSnapshot {
            id: cont_id,
            parent: Some(svc_id),
            name: "mystack-web-1".into(),
            health: Health::Running,
            labels: Default::default(),
            detail: serde_json::json!({
                "image": "nginx:latest",
                "image_digest": "sha256:old1234567890ab",
            }),
        }));

        let compose = concat!(
            "name: mystack\n",
            "services:\n",
            "  web:\n",
            "    image: nginx:latest\n",
            "  envapp:\n",
            "    image: ${ENV_IMG}\n",
        );
        let dotenv = "ENV_IMG=nginx:latest\n";
        let mut editor = Editor::local_files(
            vec![
                ("compose.yaml".into(), compose.into()),
                (".env".into(), dotenv.into()),
            ],
            vec![Arc::new(dockyard_compose::DemoServices)],
        );
        editor.refresh(&store, &backend);

        assert_eq!(editor.tabs[0].decorations.image_watches.len(), 2);
        let web_watch = &editor.tabs[0].decorations.image_watches[0];
        let web_key = dockyard_editor::image_cache_key(
            &web_watch.image_ref,
            web_watch.local_context.as_ref(),
        );
        let env_watch = &editor.tabs[0].decorations.image_watches[1];
        let env_key = dockyard_editor::image_cache_key(
            &env_watch.image_ref,
            env_watch.local_context.as_ref(),
        );
        let env_line = env_watch.line;

        let _ = editor.update(
            Message::ImageVersions(
                web_key,
                Box::new(ImageUpdateInfo {
                    status: ImageUpdateStatus::UpdateAvailable,
                    registry: "docker.io".into(),
                    repository: "nginx".into(),
                    current_tag: "latest".into(),
                    recommended: Some("1.27.4".into()),
                    newer_versions: vec!["1.27.4".into()],
                    all_tags: Vec::new(),
                    closest_version: Some(ClosestVersion {
                        tag: "1.26.3".into(),
                        kind: VersionMatchKind::BuildDate,
                        reason: "Built 3d before running image".into(),
                        previous: None,
                        next: Some("1.27.4".into()),
                        image_created: None,
                        revision: None,
                    }),
                    remote_tag: Some(RemoteTagStatus {
                        tag: "latest".into(),
                        remote_digest: Some("sha256:new".into()),
                        remote_updated: None,
                        remote_version: Some("1.27.4".into()),
                        update_available: Some(true),
                    }),
                    note: None,
                }),
            ),
            &store,
            &backend,
        );
        let _ = editor.update(
            Message::ImageVersions(
                env_key,
                Box::new(ImageUpdateInfo {
                    status: ImageUpdateStatus::UpToDate,
                    registry: "docker.io".into(),
                    repository: "nginx".into(),
                    current_tag: "latest".into(),
                    recommended: Some("1.27.4".into()),
                    newer_versions: Vec::new(),
                    all_tags: Vec::new(),
                    closest_version: None,
                    remote_tag: Some(RemoteTagStatus {
                        tag: "latest".into(),
                        remote_digest: Some("sha256:new".into()),
                        remote_updated: None,
                        remote_version: Some("1.27.4".into()),
                        update_available: Some(false),
                    }),
                    note: None,
                }),
            ),
            &store,
            &backend,
        );

        assert!(editor.tabs[0].decorations.inlays.iter().any(|i| {
            i.line == 3
                && i.text == "~1.26.3 · update → 1.27.4"
                && i.kind == InlayKind::Status(dockyard_core::HealthClass::Warn)
        }));
        assert!(editor.tabs[0].decorations.inlays.iter().any(|i| {
            i.line == env_line
                && i.text == "→ nginx:latest"
                && i.kind == InlayKind::VirtualValue { unresolved: false }
        }));
        assert_eq!(
            editor.tabs[0]
                .decorations
                .inlays
                .iter()
                .filter(|i| i.line == env_line)
                .count(),
            1
        );
    }
}
