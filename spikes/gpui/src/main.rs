//! GPUI spike for Dockyard (docs/SPIKE.md). `cargo run --release -- [tree|logs|editor]`
//! or `-- --bench <tree|logs|editor>`.

mod bench;
mod editor;
mod logs;
mod theme;
mod tree;

use std::time::Instant;

use gpui::{
    App, AppContext, Bounds, Context, Entity, InteractiveElement, IntoElement, ParentElement,
    Render, StatefulInteractiveElement, Styled, TaskExt, TitlebarOptions, Window, WindowBounds,
    WindowOptions, div, prelude::FluentBuilder, px, size,
};
use spike_data::{DataConfig, LogModel, TreeModel, build_store, yaml::compose_doc};
use theme::{c, theme};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Screen {
    Tree,
    Logs,
    Editor,
}

impl Screen {
    fn parse(s: &str) -> Option<Screen> {
        match s {
            "tree" => Some(Screen::Tree),
            "logs" => Some(Screen::Logs),
            "editor" => Some(Screen::Editor),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Screen::Tree => "tree",
            Screen::Logs => "logs",
            Screen::Editor => "editor",
        }
    }
}

pub struct Root {
    screen: Screen,
    tree: Option<Entity<tree::TreeView>>,
    logs: Option<Entity<logs::LogsView>>,
    editor: Option<Entity<editor::EditorView>>,
    bench: Option<bench::Bench>,
}

impl Root {
    fn select(&mut self, s: Screen, window: &mut Window, cx: &mut Context<Self>) {
        self.screen = s;
        match s {
            Screen::Tree => {
                if let Some(e) = &self.tree {
                    window.focus(&e.read(cx).focus.clone(), cx);
                }
            }
            Screen::Logs => {}
            Screen::Editor => {
                if let Some(e) = &self.editor {
                    window.focus(&e.read(cx).focus.clone(), cx);
                }
            }
        }
        cx.notify();
    }
}

impl Render for Root {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme();
        let tabs = [Screen::Tree, Screen::Logs, Screen::Editor].map(|s| {
            let active = self.screen == s;
            div()
                .id(s.name())
                .h(px(28.))
                .px(px(14.))
                .flex()
                .items_center()
                .rounded(px(4.))
                .text_size(px(t.fonts.ui_size))
                .cursor_pointer()
                .when(active, |d| {
                    d.bg(c(t.bg.active)).text_color(c(t.text.primary))
                })
                .when(!active, |d| {
                    d.text_color(c(t.text.secondary))
                        .hover(|h| h.bg(c(t.bg.hover)))
                })
                .on_click(cx.listener(move |this, _, window, cx| this.select(s, window, cx)))
                .child(s.name())
        });
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(c(t.bg.editor))
            .font_family(t.fonts.ui_family)
            .text_size(px(t.fonts.ui_size))
            .text_color(c(t.text.primary))
            .child(
                div()
                    .h(px(t.sizes.toolbar))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .px(px(12.))
                    .bg(c(t.bg.panel))
                    .border_b_1()
                    .border_color(c(t.border.divider))
                    .children(tabs),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .when(self.screen == Screen::Tree, |d| {
                        d.children(self.tree.clone())
                    })
                    .when(self.screen == Screen::Logs, |d| {
                        d.children(self.logs.clone())
                    })
                    .when(self.screen == Screen::Editor, |d| {
                        d.children(self.editor.clone())
                    }),
            )
    }
}

fn main() {
    let t0 = Instant::now();
    gpui::profiler::set_trace_enabled(true);
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (bench_screen, screen) = match args.as_slice() {
        [flag, s] if flag == "--bench" => {
            let s = Screen::parse(s).unwrap_or_else(|| usage());
            (true, s)
        }
        [s] => (false, Screen::parse(s).unwrap_or_else(|| usage())),
        [] => (false, Screen::Tree),
        _ => usage(),
    };
    let default_all = args.is_empty();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime");
    let handle = rt.handle().clone();

    // Data is built after t0; its time is reported as extra.data_ms.
    let td = Instant::now();
    let cfg = match (default_all, screen) {
        (true, _) => Some(DataConfig::default()),
        (false, Screen::Tree) => Some(DataConfig::tree_only()),
        (false, Screen::Logs) => Some(DataConfig::logs_only()),
        (false, Screen::Editor) => None,
    };
    let store = cfg.as_ref().map(build_store);
    let tree_model = store
        .as_ref()
        .filter(|_| default_all || screen == Screen::Tree)
        .map(TreeModel::from_store);
    let log_model = store
        .as_ref()
        .filter(|_| default_all || screen == Screen::Logs)
        .map(LogModel::from_store);
    let doc = (default_all || screen == Screen::Editor).then(|| compose_doc(250));
    let data_ms = td.elapsed().as_secs_f64() * 1000.0;

    let bench = bench_screen.then(|| bench::Bench::new(screen, t0, data_ms));
    gpui_platform::application().run(move |cx: &mut App| {
        if std::env::var("NOFONTS").is_err()
            && let Err(e) = theme::load_fonts(cx)
        {
            tracing_free_exit(&e);
        }
        tree::bind_keys(cx);
        editor::bind_keys(cx);
        let bounds = Bounds::new(gpui::point(px(20.), px(30.)), size(px(1440.), px(900.)));
        let opened = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Dockyard spike (gpui)".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |window, cx| {
                let tree = tree_model.map(|m| cx.new(|cx| tree::TreeView::new(m, cx)));
                let logs = log_model
                    .zip(store)
                    .map(|(m, s)| cx.new(|cx| logs::LogsView::new(s, m, handle.clone(), cx)));
                let editor = doc.map(|d| cx.new(|cx| editor::EditorView::new(d, cx)));
                let root = cx.new(|_| Root {
                    screen,
                    tree,
                    logs,
                    editor,
                    bench,
                });
                root.update(cx, |r, cx| {
                    r.select(screen, window, cx);
                    if r.bench.is_some() {
                        bench::schedule(window, cx);
                    }
                });
                root
            },
        );
        opened.detach_and_log_err(cx);
        cx.activate(true);
    });
    drop(rt);
}

fn usage() -> ! {
    eprintln!("usage: spike-gpui [tree|logs|editor] | --bench <tree|logs|editor>");
    std::process::exit(2)
}

/// The spike has no logging setup; fatal startup errors go to stderr.
fn tracing_free_exit(msg: &str) -> ! {
    eprintln!("spike-gpui: {msg}");
    std::process::exit(1)
}
