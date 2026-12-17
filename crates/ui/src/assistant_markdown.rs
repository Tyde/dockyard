//! Compact Markdown presentation for assistant answers.
use crate::{T, color, font_code, font_ui_semibold, secondary_button_style};
use iced::widget::{button, column, container, row, text};
use iced::{Element, Fill};

pub fn view<'a, M: Clone + 'a>(
    source: &'a str,
    copy: fn(String) -> M,
    cite: fn(usize) -> M,
    review: fn(String) -> M,
) -> Element<'a, M> {
    let mut output = column![].spacing(T.sizes.unit * 2.).width(Fill);
    let mut lines = source.lines();
    while let Some(line) = lines.next() {
        if let Some(language) = line.trim_start().strip_prefix("```") {
            let mut code = String::new();
            for next in lines.by_ref() {
                if next.trim_start().starts_with("```") {
                    break;
                }
                if !code.is_empty() {
                    code.push('\n');
                }
                code.push_str(next);
            }
            let mut actions = row![
                button(text("Copy").size(T.fonts.log_size))
                    .style(secondary_button_style)
                    .on_press(copy(code.clone()))
            ]
            .spacing(T.sizes.unit);
            if matches!(language.trim(), "yaml" | "yml") {
                actions = actions.push(
                    button(text("Review change").size(T.fonts.log_size))
                        .style(secondary_button_style)
                        .on_press(review(code.clone())),
                );
            }
            let mut code_lines = column![].spacing(0);
            for code_line in code.lines() {
                let shade = if code_line.trim_start().starts_with('#') {
                    T.syntax.comment
                } else if matches!(language.trim(), "yaml" | "yml") && code_line.contains(':') {
                    T.syntax.key
                } else {
                    T.syntax.string
                };
                code_lines = code_lines.push(
                    text(code_line.to_owned())
                        .font(font_code())
                        .size(T.fonts.log_size)
                        .color(color(shade)),
                );
            }
            output = output.push(
                container(column![actions, code_lines].spacing(T.sizes.unit))
                    .padding(T.sizes.unit * 2.)
                    .width(Fill)
                    .style(|_| container::Style::default().background(color(T.bg.editor))),
            );
            continue;
        }
        if line.trim().is_empty() {
            continue;
        }
        let trimmed = line.trim_start();
        let heading =
            trimmed.starts_with("# ") || trimmed.starts_with("## ") || trimmed.starts_with("### ");
        let content = if heading {
            trimmed.trim_start_matches('#').trim_start()
        } else {
            trimmed
        };
        let content = content
            .strip_prefix("- ")
            .map(|s| format!("• {s}"))
            .unwrap_or_else(|| content.to_string());
        let spans = inline_parts(&content)
            .into_iter()
            .map(|part| {
                use iced::widget::span;
                match part {
                    Inline::Citation(index) => span(format!("[{index}]"))
                        .link(index)
                        .color(color(T.text.link_on_panel)),
                    Inline::Code(value) => {
                        span(value).font(font_code()).color(color(T.syntax.string))
                    }
                    Inline::Emphasis(value) => span(value).font(font_ui_semibold()),
                    Inline::Plain(value) if heading => span(value).font(font_ui_semibold()),
                    Inline::Plain(value) => span(value),
                }
            })
            .collect::<Vec<_>>();
        output = output.push(
            iced::widget::rich_text(spans)
                .width(Fill)
                .size(T.fonts.ui_size)
                .on_link_click(cite),
        );
    }
    output.into()
}

#[derive(Debug, PartialEq)]
enum Inline {
    Plain(String),
    Code(String),
    Emphasis(String),
    Citation(usize),
}

fn inline_parts(input: &str) -> Vec<Inline> {
    let mut result = Vec::new();
    let mut plain = String::new();
    let mut remaining = input;
    while !remaining.is_empty() {
        let mut parsed = None;
        if let Some(after) = remaining.strip_prefix('[')
            && let Some(end) = after.find(']')
            && let Ok(index) = after[..end].parse()
        {
            parsed = Some((Inline::Citation(index), end + 2));
        }
        for (marker, code) in [("`", true), ("**", false), ("*", false)] {
            if parsed.is_none()
                && let Some(after) = remaining.strip_prefix(marker)
                && let Some(end) = after.find(marker)
                && end > 0
            {
                let item = if code {
                    Inline::Code(after[..end].into())
                } else {
                    Inline::Emphasis(after[..end].into())
                };
                parsed = Some((item, marker.len() * 2 + end));
            }
        }
        if let Some((item, consumed)) = parsed {
            if !plain.is_empty() {
                result.push(Inline::Plain(std::mem::take(&mut plain)));
            }
            result.push(item);
            remaining = &remaining[consumed..];
        } else {
            let ch = remaining.chars().next().unwrap();
            plain.push(ch);
            remaining = &remaining[ch.len_utf8()..];
        }
    }
    if !plain.is_empty() {
        result.push(Inline::Plain(plain));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::{Inline, inline_parts};
    #[test]
    fn parses_inline_content_and_preserves_unmatched_delimiters() {
        assert_eq!(
            inline_parts("a **bold** `x` [12] *open"),
            vec![
                Inline::Plain("a ".into()),
                Inline::Emphasis("bold".into()),
                Inline::Plain(" ".into()),
                Inline::Code("x".into()),
                Inline::Plain(" ".into()),
                Inline::Citation(12),
                Inline::Plain(" *open".into())
            ]
        );
    }
}
