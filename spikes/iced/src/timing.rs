//! Frame-time hooks.
//!
//! iced has no public "frame submitted" callback, so the CPU frame time is the sum of the pieces
//! the application can observe: `update` + `view` (timed by the app), and the root widget's
//! `layout` + `update(RedrawRequested)` + `draw` (timed by [`Timed`]). The sum is closed at the end
//! of the root widget's `draw`. The wgpu `present` step (text prepare, render pass encode, submit)
//! runs after that inside the compositor and is NOT part of this number.

use std::cell::Cell;
use std::time::{Duration, Instant};

use iced::advanced::widget::{Operation, Tree, tree};
use iced::advanced::{self, Clipboard, Layout, Shell, Widget, layout, mouse, overlay, renderer};
use iced::{Element, Event, Length, Rectangle, Size, Vector};

/// Time of the end of the first root `draw` (before its `present`), since `main` started.
pub static FIRST_DRAW: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();

thread_local! {
    static ACC: Cell<Duration> = const { Cell::new(Duration::ZERO) };
    static LAST: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

/// Adds time to the frame being assembled.
pub fn add(d: Duration) {
    ACC.with(|a| a.set(a.get() + d));
}

/// Runs `f`, adding its duration to the current frame.
pub fn time<T>(f: impl FnOnce() -> T) -> T {
    let t = Instant::now();
    let out = f();
    add(t.elapsed());
    out
}

/// CPU time of the last completed frame (ms).
pub fn last_frame_ms() -> f64 {
    LAST.with(|l| l.get().as_secs_f64() * 1000.0)
}

fn finish_frame() {
    let total = ACC.with(|a| a.replace(Duration::ZERO));
    LAST.with(|l| l.set(total));
}

/// Root wrapper that times layout, redraw-event handling and draw of everything below it.
pub struct Timed<'a, Message, Theme, Renderer> {
    content: Element<'a, Message, Theme, Renderer>,
}

impl<'a, Message, Theme, Renderer> Timed<'a, Message, Theme, Renderer> {
    pub fn new(content: impl Into<Element<'a, Message, Theme, Renderer>>) -> Self {
        Self {
            content: content.into(),
        }
    }
}

impl<Message, Theme, Renderer> Widget<Message, Theme, Renderer>
    for Timed<'_, Message, Theme, Renderer>
where
    Renderer: advanced::Renderer,
{
    fn tag(&self) -> tree::Tag {
        self.content.as_widget().tag()
    }

    fn state(&self) -> tree::State {
        self.content.as_widget().state()
    }

    fn children(&self) -> Vec<Tree> {
        self.content.as_widget().children()
    }

    fn diff(&self, tree: &mut Tree) {
        self.content.as_widget().diff(tree);
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        time(|| self.content.as_widget_mut().layout(tree, renderer, limits))
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        operation: &mut dyn Operation,
    ) {
        self.content
            .as_widget_mut()
            .operate(tree, layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        let redraw = matches!(
            event,
            Event::Window(iced::window::Event::RedrawRequested(_))
        );
        let t = Instant::now();
        self.content.as_widget_mut().update(
            tree, event, layout, cursor, renderer, clipboard, shell, viewport,
        );
        if redraw {
            add(t.elapsed());
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        time(|| {
            self.content
                .as_widget()
                .draw(tree, renderer, theme, style, layout, cursor, viewport);
        });
        finish_frame();
        FIRST_DRAW.get_or_init(crate::elapsed_since_start);
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        self.content
            .as_widget()
            .mouse_interaction(tree, layout, cursor, viewport, renderer)
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, Theme, Renderer>> {
        self.content
            .as_widget_mut()
            .overlay(tree, layout, renderer, viewport, translation)
    }
}

impl<'a, Message, Theme, Renderer> From<Timed<'a, Message, Theme, Renderer>>
    for Element<'a, Message, Theme, Renderer>
where
    Message: 'a,
    Theme: 'a,
    Renderer: advanced::Renderer + 'a,
{
    fn from(w: Timed<'a, Message, Theme, Renderer>) -> Self {
        Element::new(w)
    }
}
