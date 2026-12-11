//! Dockyard framework spike, iced 0.14 (see `../SPEC.md`, `NOTES.md`).

mod bench;
mod editor;
mod editor_view;
mod logs_view;
mod timing;
mod tree_view;
mod ui;

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use dockyard_core::{Store, StoreChange};
use dockyard_ui::theme::{FONT_FILES, Theme};
use iced::widget::{button, column, container, row, text, text_input};
use iced::{Background, Border, Element, Length, Size, Subscription, Task, window};
use spike_data::{DataConfig, LogModel, TreeModel};
use tokio::runtime::Runtime;
use tokio::sync::broadcast::{self, error::TryRecvError};

use crate::bench::Bench;
use crate::editor::Editor;
use crate::editor_view::{EditorMsg, EditorView};
use crate::logs_view::{LogsView, ROW_H};
use crate::tree_view::{TreeMsg, TreeView};
use crate::ui::{INTER, INTER_MEDIUM, Viewport, color, new_viewport};

pub static T0: OnceLock<Instant> = OnceLock::new();
static RT: OnceLock<Runtime> = OnceLock::new();
static CONFIG: OnceLock<Config> = OnceLock::new();

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Tree,
    Logs,
    Editor,
}

impl Screen {
    pub fn name(self) -> &'static str {
        match self {
            Screen::Tree => "tree",
            Screen::Logs => "logs",
            Screen::Editor => "editor",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "tree" => Some(Screen::Tree),
            "logs" => Some(Screen::Logs),
            "editor" => Some(Screen::Editor),
            _ => None,
        }
    }
}

struct Config {
    screen: Screen,
    bench: bool,
}

#[derive(Debug, Clone)]
pub enum Msg {
    Screen(Screen),
    Frame(Instant),
    Tree(TreeMsg),
    LogsScroll(f32),
    Filter(String),
    Chip(usize),
    Follow,
    /// Sent once at boot so the first redraw cycle starts even before any window event.
    Kick,
    Editor(EditorMsg),
}

pub struct App {
    theme: Theme,
    screen: Screen,
    store: Store,
    // tree
    tree: TreeModel,
    tree_off: f32,
    tree_vp: Viewport,
    // logs
    logs: LogModel,
    hits: Vec<u32>,
    query: String,
    filter_ms: f64,
    logs_off: f32,
    logs_vp: Viewport,
    follow: bool,
    feed: Option<tokio::task::JoinHandle<()>>,
    rx: Option<broadcast::Receiver<StoreChange>>,
    // editor
    editor: Editor,
    bench: Option<Bench>,
}

fn main() -> iced::Result {
    let t0 = Instant::now();
    let _ = T0.set(t0);
    let mut screen = Screen::Tree;
    let mut bench = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--bench" {
            bench = true;
            if let Some(s) = args.next().as_deref().and_then(Screen::parse) {
                screen = s;
            }
        } else if let Some(s) = Screen::parse(&a) {
            screen = s;
        }
    }
    let _ = CONFIG.set(Config { screen, bench });
    let _ = RT.set(Runtime::new().expect("tokio runtime"));

    let mut app = iced::application(App::new, App::update, App::view)
        .title("Dockyard spike (iced)")
        .subscription(App::subscription)
        .theme(|_: &App| iced::Theme::Dark)
        .style(|app: &App, _: &iced::Theme| iced::theme::Style {
            background_color: color(app.theme.bg.editor),
            text_color: color(app.theme.text.primary),
        })
        .default_font(INTER)
        .window_size(Size::new(1440.0, 900.0))
        .centered();
    let font_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts");
    for f in FONT_FILES {
        let bytes = std::fs::read(font_dir.join(f)).expect("font file");
        app = app.font(&*Box::leak(bytes.into_boxed_slice()));
    }
    app.run()
}

impl App {
    fn new() -> (Self, Task<Msg>) {
        let cfg = CONFIG.get().expect("config");
        let t_data = Instant::now();
        let store = spike_data::build_store(&DataConfig::default());
        let mut tree = TreeModel::from_store(&store);
        let logs = LogModel::from_store(&store);
        let hits = logs.filter("");
        let doc = spike_data::compose_doc(250);
        let editor_vp = new_viewport();
        let editor = Editor::new(&doc, editor_vp);
        if cfg.bench {
            tree.expand_all();
        }
        let data_ms = t_data.elapsed().as_secs_f64() * 1000.0;
        let bench = cfg.bench.then(|| Bench::new(cfg.screen, data_ms, &doc));
        let app = App {
            theme: Theme::dark(),
            screen: cfg.screen,
            store,
            tree,
            tree_off: 0.0,
            tree_vp: new_viewport(),
            logs,
            hits,
            query: String::new(),
            filter_ms: 0.0,
            logs_off: 0.0,
            logs_vp: new_viewport(),
            follow: false,
            feed: None,
            rx: None,
            editor,
            bench,
        };
        (app, Task::done(Msg::Kick))
    }

    fn subscription(&self) -> Subscription<Msg> {
        if self.bench.is_some() || self.follow {
            window::frames().map(Msg::Frame)
        } else {
            Subscription::none()
        }
    }

    // ---- helpers -------------------------------------------------------------------------

    fn tree_max(&self) -> f32 {
        let rh = self.theme.sizes.tree_row;
        (self.tree.visible_rows().len() as f32 * rh - self.tree_vp.get().height).max(0.0)
    }

    fn logs_max(&self) -> f32 {
        (self.hits.len() as f32 * ROW_H - self.logs_vp.get().height).max(0.0)
    }

    fn tree_ensure_selected_visible(&mut self) {
        let rh = self.theme.sizes.tree_row;
        if let Some(i) = self.tree.selected_index() {
            let top = i as f32 * rh;
            let h = self.tree_vp.get().height;
            if top < self.tree_off {
                self.tree_off = top;
            } else if top + rh > self.tree_off + h {
                self.tree_off = top + rh - h;
            }
        }
        self.tree_off = self.tree_off.clamp(0.0, self.tree_max());
    }

    pub fn run_filter(&mut self) -> f64 {
        let t = Instant::now();
        self.hits = self.logs.filter(&self.query);
        self.filter_ms = t.elapsed().as_secs_f64() * 1000.0;
        self.logs_off = self.logs_off.clamp(0.0, self.logs_max());
        self.filter_ms
    }

    pub fn set_follow(&mut self, on: bool) {
        if on == self.follow {
            return;
        }
        self.follow = on;
        if on {
            let rt = RT.get().expect("runtime");
            let _g = rt.enter();
            self.rx = Some(self.store.subscribe());
            self.feed = Some(spike_data::spawn_live_feed(self.store.clone(), 1000));
        } else {
            if let Some(h) = self.feed.take() {
                h.abort();
            }
            self.rx = None;
        }
    }

    /// Pulls new lines (at most once per frame) and sticks to the bottom while following.
    fn sync_follow(&mut self) {
        let Some(rx) = self.rx.as_mut() else { return };
        let mut changed = [false; 6];
        loop {
            match rx.try_recv() {
                Ok(StoreChange::Logs(id)) => {
                    if let Some(i) = spike_data::logs::service_index(&id) {
                        changed[i] = true;
                    }
                }
                Ok(_) => {}
                Err(TryRecvError::Lagged(_)) => changed = [true; 6],
                Err(_) => break,
            }
        }
        let svcs: Vec<usize> = (0..6).filter(|i| changed[*i]).collect();
        if !svcs.is_empty() {
            let old = self.logs.len();
            let from = self.logs.sync_changed(&self.store, &svcs);
            if from < old {
                self.hits = self.logs.filter(&self.query);
            } else {
                let more = self.logs.filter_from(&self.query, old);
                self.hits.extend(more);
            }
        }
        self.logs_off = self.logs_max();
    }

    // ---- update --------------------------------------------------------------------------

    fn update(&mut self, msg: Msg) -> Task<Msg> {
        let t = Instant::now();
        let rh = self.theme.sizes.tree_row;
        match msg {
            Msg::Screen(s) => self.screen = s,
            Msg::Frame(at) => {
                if self.follow {
                    self.sync_follow();
                }
                if let Some(mut b) = self.bench.take() {
                    b.on_frame(self, at);
                    self.bench = Some(b);
                }
            }
            Msg::Tree(m) => {
                match m {
                    TreeMsg::Click { index, chevron } => {
                        if let Some(row) = self.tree.visible_rows().get(index) {
                            let key = row.key;
                            self.tree.select(key);
                            if chevron {
                                self.tree.toggle(key);
                            }
                        }
                    }
                    TreeMsg::Scroll(d) => self.tree_off += d,
                    TreeMsg::Up => self.tree.select_prev(),
                    TreeMsg::Down => self.tree.select_next(),
                    TreeMsg::Left => self.tree.select_parent(),
                    TreeMsg::Right => self.tree.expand_or_child(),
                }
                if !matches!(m, TreeMsg::Scroll(_)) {
                    self.tree_ensure_selected_visible();
                }
                self.tree_off = self.tree_off.clamp(0.0, self.tree_max());
            }
            Msg::LogsScroll(d) => {
                self.logs_off = (self.logs_off + d).clamp(0.0, self.logs_max());
                if d < 0.0 && self.follow {
                    self.set_follow(false);
                }
            }
            Msg::Filter(q) => {
                self.query = q;
                self.run_filter();
            }
            Msg::Chip(i) => {
                let on = self.logs.service_enabled(i);
                self.logs.set_service_enabled(i, !on);
                self.run_filter();
            }
            Msg::Follow => {
                let on = !self.follow;
                self.set_follow(on);
            }
            Msg::Kick => {}
            Msg::Editor(m) => self.editor_msg(m),
        }
        let _ = rh;
        timing::add(t.elapsed());
        Task::none()
    }

    fn editor_msg(&mut self, m: EditorMsg) {
        let ed = &mut self.editor;
        match m {
            EditorMsg::Text(s) => {
                ed.insert_text(&s);
            }
            EditorMsg::Enter => {
                ed.insert_text("\n");
            }
            EditorMsg::Tab => {
                ed.insert_text("  ");
            }
            EditorMsg::Backspace => {
                ed.backspace();
            }
            EditorMsg::Delete => {
                ed.delete();
            }
            EditorMsg::Move(d, shift) => ed.move_cursor(d, shift),
            EditorMsg::Click { line, col, shift } => ed.click(line, col, shift),
            EditorMsg::Drag { line, col } => ed.drag(line, col),
            EditorMsg::Release => ed.dragging = false,
            EditorMsg::Scroll(d) => {
                let s = ed.scroll + d;
                ed.set_scroll(s);
            }
        }
    }

    // ---- view ----------------------------------------------------------------------------

    fn view(&self) -> Element<'_, Msg> {
        let t0 = Instant::now();
        let t = self.theme;
        let tab = |label: &'static str, s: Screen| {
            let active = self.screen == s;
            button(
                text(label)
                    .size(13)
                    .font(if active { INTER_MEDIUM } else { INTER }),
            )
            .padding([6, 14])
            .on_press(Msg::Screen(s))
            .style(move |_, _| button::Style {
                background: active.then(|| Background::Color(color(t.bg.active))),
                text_color: color(if active {
                    t.text.primary
                } else {
                    t.text.secondary
                }),
                border: Border {
                    radius: 4.0.into(),
                    ..Border::default()
                },
                ..button::Style::default()
            })
        };
        let tabs = container(
            row![
                tab("Tree", Screen::Tree),
                tab("Logs", Screen::Logs),
                tab("Editor", Screen::Editor)
            ]
            .spacing(4),
        )
        .padding([4, 8])
        .width(Length::Fill)
        .style(move |_| container::Style {
            background: Some(Background::Color(color(t.bg.panel))),
            ..container::Style::default()
        });
        let body: Element<'_, Msg> = match self.screen {
            Screen::Tree => TreeView {
                rows: self.tree.visible_rows(),
                selected: self.tree.selected_index(),
                offset: self.tree_off,
                theme: t,
                viewport: self.tree_vp.clone(),
            }
            .into(),
            Screen::Logs => column![
                self.logs_bar(),
                LogsView {
                    model: &self.logs,
                    hits: &self.hits,
                    offset: self.logs_off,
                    theme: t,
                    viewport: self.logs_vp.clone(),
                }
            ]
            .into(),
            Screen::Editor => EditorView {
                editor: &self.editor,
                theme: t,
            }
            .into(),
        };
        let out = timing::Timed::new(column![tabs, body]).into();
        timing::add(t0.elapsed());
        out
    }

    fn logs_bar(&self) -> Element<'_, Msg> {
        let t = self.theme;
        let input = text_input("Filter (service or message)", &self.query)
            .on_input(Msg::Filter)
            .size(13)
            .padding(5)
            .width(300)
            .style(move |_, _| text_input::Style {
                background: Background::Color(color(t.bg.editor)),
                border: Border {
                    color: color(t.border.button),
                    width: 1.0,
                    radius: 4.0.into(),
                },
                icon: color(t.text.secondary),
                placeholder: color(t.text.muted),
                value: color(t.text.primary),
                selection: color(t.bg.selection),
            });
        let info = text(format!(
            "{} hits \u{b7} {:.1} ms",
            self.hits.len(),
            self.filter_ms
        ))
        .size(12)
        .color(color(t.text.muted));
        let mut bar = row![input, info]
            .spacing(12)
            .align_y(iced::Alignment::Center);
        for (i, name) in spike_data::LOG_SERVICES.iter().enumerate() {
            let on = self.logs.service_enabled(i);
            bar = bar.push(
                button(text(*name).size(12))
                    .padding([3, 10])
                    .on_press(Msg::Chip(i))
                    .style(move |_, _| button::Style {
                        background: on.then(|| Background::Color(color(t.bg.selection))),
                        text_color: if on {
                            color(t.log_color(i))
                        } else {
                            color(t.text.muted)
                        },
                        border: Border {
                            color: color(t.border.button),
                            width: 1.0,
                            radius: 10.0.into(),
                        },
                        ..button::Style::default()
                    }),
            );
        }
        let follow = self.follow;
        bar = bar.push(
            button(text("Follow").size(12))
                .padding([3, 10])
                .on_press(Msg::Follow)
                .style(move |_, _| button::Style {
                    background: Some(Background::Color(color(if follow {
                        t.bg.accent_button
                    } else {
                        t.bg.hover
                    }))),
                    text_color: color(t.text.on_accent),
                    border: Border {
                        radius: 4.0.into(),
                        ..Border::default()
                    },
                    ..button::Style::default()
                }),
        );
        container(bar)
            .padding([6, 10])
            .width(Length::Fill)
            .style(move |_| container::Style {
                background: Some(Background::Color(color(t.bg.panel))),
                ..container::Style::default()
            })
            .into()
    }

    // accessors for the bench
    pub fn tree_rows(&self) -> usize {
        self.tree.visible_rows().len()
    }

    pub fn tree_viewport_rows(&self) -> usize {
        (self.tree_vp.get().height / self.theme.sizes.tree_row) as usize
    }

    pub fn set_tree_offset_rows(&mut self, rows: f64) {
        self.tree_off = (rows as f32 * self.theme.sizes.tree_row).clamp(0.0, self.tree_max());
    }

    pub fn logs_rows(&self) -> usize {
        self.hits.len()
    }

    pub fn logs_viewport_rows(&self) -> usize {
        (self.logs_vp.get().height / ROW_H) as usize
    }

    pub fn set_logs_offset_rows(&mut self, rows: f64) {
        self.logs_off = (rows as f32 * ROW_H).clamp(0.0, self.logs_max());
    }

    pub fn filter_timed(&mut self, q: &str) -> f64 {
        self.query = q.to_string();
        self.run_filter()
    }

    pub fn editor_mut(&mut self) -> &mut Editor {
        &mut self.editor
    }

    pub fn follow_on(&mut self) {
        self.query.clear();
        self.run_filter();
        self.set_follow(true);
    }
}

pub fn elapsed_since_start() -> Duration {
    T0.get().map(Instant::elapsed).unwrap_or_default()
}
