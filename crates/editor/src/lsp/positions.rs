use std::ops::Range;

use serde_json::{Value, json};

/// Convert an absolute UTF-8 byte offset into an LSP UTF-16 position.
pub(super) fn position(source: &str, byte: usize) -> Option<Value> {
    if byte > source.len() || !source.is_char_boundary(byte) {
        return None;
    }

    for (line, span) in line_spans(source).into_iter().enumerate() {
        if byte <= span.content_end {
            let character = source.get(span.start..byte)?.encode_utf16().count();
            return Some(json!({ "line": line, "character": character }));
        }
        // The byte position between CR and LF has no LSP representation.
        if byte < span.next_start {
            return None;
        }
    }
    None
}

/// Convert an LSP range to an absolute UTF-8 byte range.
pub(super) fn range(source: &str, range: &Value) -> Option<Range<usize>> {
    let start = range.get("start")?;
    let end = range.get("end")?;
    let lines = line_spans(source);
    let start = byte_at_position(source, &lines, start)?;
    let end = byte_at_position(source, &lines, end)?;
    (start <= end).then_some(start..end)
}

#[derive(Clone, Copy)]
struct LineSpan {
    start: usize,
    content_end: usize,
    next_start: usize,
}

fn line_spans(source: &str) -> Vec<LineSpan> {
    let mut spans = Vec::new();
    let mut start = 0;
    for (newline, _) in source.match_indices('\n') {
        let content_end = if newline > start && source.as_bytes()[newline - 1] == b'\r' {
            newline - 1
        } else {
            newline
        };
        spans.push(LineSpan {
            start,
            content_end,
            next_start: newline + 1,
        });
        start = newline + 1;
    }
    spans.push(LineSpan {
        start,
        content_end: source.len(),
        next_start: source.len(),
    });
    spans
}

fn byte_at_position(source: &str, lines: &[LineSpan], position: &Value) -> Option<usize> {
    let line = usize::try_from(position.get("line")?.as_u64()?).ok()?;
    let character = usize::try_from(position.get("character")?.as_u64()?).ok()?;
    let span = *lines.get(line)?;
    let content = source.get(span.start..span.content_end)?;

    let mut utf16 = 0;
    for (byte, ch) in content.char_indices() {
        if utf16 == character {
            return Some(span.start + byte);
        }
        utf16 += ch.len_utf16();
        if utf16 > character {
            // This column bisects a UTF-16 surrogate pair.
            return None;
        }
    }
    (utf16 == character).then_some(span.content_end)
}

#[cfg(test)]
mod tests {
    use super::{position, range};
    use serde_json::json;

    #[test]
    fn converts_utf8_offsets_to_utf16_positions() {
        let source = "a🦀b\nlast";
        assert_eq!(
            position(source, 0),
            Some(json!({"line": 0, "character": 0}))
        );
        assert_eq!(
            position(source, 5),
            Some(json!({"line": 0, "character": 3}))
        );
        assert_eq!(
            position(source, 7),
            Some(json!({"line": 1, "character": 0}))
        );
        assert_eq!(
            position(source, 8),
            Some(json!({"line": 1, "character": 1}))
        );
        assert_eq!(
            position(source, source.len()),
            Some(json!({"line": 1, "character": 4}))
        );
        assert_eq!(position(source, 2), None); // Inside the crab's UTF-8 encoding.
    }

    #[test]
    fn converts_ranges_across_crlf_and_trailing_empty_lines() {
        let source = "é\r\nnext\r\n";
        assert_eq!(
            range(
                source,
                &json!({"start":{"line":0,"character":0},"end":{"line":0,"character":1}})
            ),
            Some(0..2)
        );
        assert_eq!(
            range(
                source,
                &json!({"start":{"line":0,"character":1},"end":{"line":1,"character":4}})
            ),
            Some(2..8)
        );
        assert_eq!(
            range(
                source,
                &json!({"start":{"line":2,"character":0},"end":{"line":2,"character":0}})
            ),
            Some(source.len()..source.len())
        );
        assert_eq!(position(source, 2), Some(json!({"line":0,"character":1})));
        assert_eq!(position(source, 3), None); // Between CR and LF.
        assert_eq!(position(source, 4), Some(json!({"line":1,"character":0})));
    }

    #[test]
    fn rejects_invalid_lines_columns_and_surrogate_midpoints() {
        let source = "🦀\n";
        for value in [
            json!({"start":{"line":0,"character":1},"end":{"line":0,"character":2}}),
            json!({"start":{"line":1,"character":1},"end":{"line":1,"character":0}}),
            json!({"start":{"line":2,"character":0},"end":{"line":2,"character":0}}),
        ] {
            assert_eq!(range(source, &value), None);
        }
    }
}
