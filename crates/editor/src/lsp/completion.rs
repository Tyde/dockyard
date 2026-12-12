use super::{Completion, positions};
use serde_json::Value;

const MAX_ITEMS: usize = 40;

/// Convert an LSP completion response into safe, byte-ranged editor edits.
pub(super) fn items(source: &str, cursor: usize, result: &Value) -> Vec<Completion> {
    if cursor > source.len() || !source.is_char_boundary(cursor) {
        return Vec::new();
    }
    let prefix_start = typed_prefix_start(source, cursor);
    let prefix = &source[prefix_start..cursor];
    let entries = result
        .as_array()
        .or_else(|| result.get("items").and_then(Value::as_array));
    let Some(entries) = entries else {
        return Vec::new();
    };

    let mut output = Vec::new();
    for item in entries {
        let Some(label) = item.get("label").and_then(Value::as_str) else {
            continue;
        };
        if !label.to_lowercase().starts_with(&prefix.to_lowercase()) {
            continue;
        }
        let edit = item.get("textEdit");
        let range = if let Some(edit) = edit {
            let Some(range) = edit
                .get("replace")
                .or_else(|| edit.get("range"))
                .and_then(|r| positions::range(source, r))
            else {
                continue;
            };
            if range.start > cursor || range.end < cursor {
                continue;
            }
            range
        } else {
            prefix_start..cursor
        };
        let replacement = edit
            .and_then(|edit| edit.get("newText"))
            .or_else(|| item.get("insertText"))
            .and_then(Value::as_str)
            .unwrap_or(label);
        let snippet = item.get("insertTextFormat").and_then(Value::as_u64) == Some(2);
        output.push(Completion {
            label: label.to_owned(),
            range,
            replacement: if snippet {
                strip_snippet(replacement)
            } else {
                replacement.to_owned()
            },
        });
        if output.len() == MAX_ITEMS {
            break;
        }
    }
    output
}

fn typed_prefix_start(source: &str, cursor: usize) -> usize {
    source[..cursor]
        .char_indices()
        .rev()
        .take_while(|(_, ch)| ch.is_alphanumeric() || matches!(ch, '_' | '-'))
        .last()
        .map_or(cursor, |(start, _)| start)
}

/// Drop snippet tab stops and use default text from `${n:default}` placeholders.
fn strip_snippet(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '$' {
            output.push(ch);
            continue;
        }
        if chars.peek() == Some(&'{') {
            chars.next();
            let mut placeholder = String::new();
            for next in chars.by_ref() {
                if next == '}' {
                    break;
                }
                placeholder.push(next);
            }
            if let Some((index, default)) = placeholder.split_once(':')
                && index.chars().all(|c| c.is_ascii_digit())
            {
                output.push_str(default);
            } else if !placeholder.chars().all(|c| c.is_ascii_digit()) {
                output.push_str(&format!("${{{placeholder}}}"));
            }
        } else {
            if !chars.peek().is_some_and(|c| c.is_ascii_digit()) {
                output.push('$');
            }
            while chars.peek().is_some_and(|c| c.is_ascii_digit()) {
                chars.next();
            }
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::items;
    use serde_json::json;

    #[test]
    fn handles_list_response_and_prefix_fallback() {
        let source = "services:\n  web";
        let found = items(
            source,
            source.len(),
            &json!({"isIncomplete":false,"items":[
                {"label":"webapp","insertText":"webapp"},
                {"label":"worker","insertText":"worker"}
            ]}),
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].label, "webapp");
        assert_eq!(found[0].range, 12..15);
        assert_eq!(found[0].replacement, "webapp");
    }

    #[test]
    fn honors_utf16_text_edit_ranges() {
        let source = "é: w";
        let found = items(
            source,
            source.len(),
            &json!([{"label":"web","textEdit":{"range":{"start":{"line":0,"character":3},"end":{"line":0,"character":4}},"newText":"web"}}]),
        );
        assert_eq!(found[0].range, 4..5);
    }

    #[test]
    fn removes_snippet_placeholders_and_caps_results() {
        let source = "";
        let response = json!((0..45)
            .map(|n| json!({"label":format!("item{n}"),"insertText":"${1:value} $0","insertTextFormat":2}))
            .collect::<Vec<_>>());
        let found = items(source, 0, &response);
        assert_eq!(found.len(), 40);
        assert_eq!(found[0].replacement, "value ");
    }

    #[test]
    fn rejects_invalid_cursor_and_nonmatching_prefix() {
        assert!(items("🦀", 1, &json!([{"label":"crab"}])).is_empty());
        assert!(items("web", 3, &json!([{"label":"worker"}])).is_empty());
    }
}
