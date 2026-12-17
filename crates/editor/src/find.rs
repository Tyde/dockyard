//! Pure find and replace over document text, independent of the window toolkit.
//!
//! Every range is a byte offset into the haystack, matching how the editor indexes its source.

use regex::{Regex, RegexBuilder};
use std::ops::Range;

/// Most matches the editor collects for highlighting and navigation.
pub const MAX_MATCHES: usize = 10_000;

/// Upper bound on the compiled regex size, so a hostile pattern cannot exhaust memory.
const REGEX_SIZE_LIMIT: usize = 1 << 22;

/// What the user is searching for and how the text is matched.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Query {
    pub text: String,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
}

impl Query {
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    fn compile(&self) -> Result<Regex, String> {
        let body = if self.regex {
            self.text.clone()
        } else {
            regex::escape(&self.text)
        };
        let pattern = if self.whole_word {
            format!(r"\b(?:{body})\b")
        } else {
            body
        };
        RegexBuilder::new(&pattern)
            .case_insensitive(!self.case_sensitive)
            .size_limit(REGEX_SIZE_LIMIT)
            .build()
            .map_err(|err| describe(&err.to_string()))
    }
}

/// The first informative line of a regex error, without the multi-line pattern dump.
fn describe(message: &str) -> String {
    let line = message
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("invalid pattern");
    let line = line.trim().trim_start_matches("error:").trim();
    format!("Invalid regex: {line}")
}

/// Every non-empty match in document order, capped at [`MAX_MATCHES`].
pub fn find_all(haystack: &str, query: &Query) -> Result<Vec<Range<usize>>, String> {
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let regex = query.compile()?;
    Ok(regex
        .find_iter(haystack)
        .filter(|found| !found.is_empty())
        .take(MAX_MATCHES)
        .map(|found| found.range())
        .collect())
}

/// The match at `index` (in [`find_all`] order) and its replacement text.
///
/// Regex queries expand `$1`, `${name}` and `$$` against the captures. Plain queries insert the
/// template verbatim. Returns `Ok(None)` when `index` is past the last match.
pub fn replacement_for(
    haystack: &str,
    query: &Query,
    index: usize,
    template: &str,
) -> Result<Option<(Range<usize>, String)>, String> {
    if query.is_empty() {
        return Ok(None);
    }
    let regex = query.compile()?;
    let found = regex
        .captures_iter(haystack)
        .filter_map(|caps| {
            let range = caps.get(0)?.range();
            Some((caps, range))
        })
        .filter(|(_, range)| !range.is_empty())
        .take(MAX_MATCHES)
        .nth(index);
    let Some((caps, range)) = found else {
        return Ok(None);
    };
    let text = if query.regex {
        let mut expanded = String::new();
        caps.expand(template, &mut expanded);
        expanded
    } else {
        template.to_owned()
    };
    Ok(Some((range, text)))
}

/// Replaces every match (not capped, so nothing is silently skipped) and returns the new text
/// with the number of replacements made.
pub fn replace_all(
    haystack: &str,
    query: &Query,
    template: &str,
) -> Result<(String, usize), String> {
    if query.is_empty() {
        return Ok((haystack.to_owned(), 0));
    }
    let regex = query.compile()?;
    let mut out = String::with_capacity(haystack.len());
    let mut last = 0;
    let mut count = 0;
    for caps in regex.captures_iter(haystack) {
        let Some(whole) = caps.get(0) else {
            continue;
        };
        if whole.is_empty() {
            continue;
        }
        out.push_str(&haystack[last..whole.start()]);
        if query.regex {
            caps.expand(template, &mut out);
        } else {
            out.push_str(template);
        }
        last = whole.end();
        count += 1;
    }
    out.push_str(&haystack[last..]);
    Ok((out, count))
}

/// The match to select when the selection is `selection`: the match the selection already is,
/// otherwise the first match at or after the caret, otherwise the first match.
pub fn match_at_or_after(matches: &[Range<usize>], selection: Range<usize>) -> Option<usize> {
    if matches.is_empty() {
        return None;
    }
    matches
        .iter()
        .position(|m| *m == selection)
        .or_else(|| matches.iter().position(|m| m.start >= selection.end))
        .or(Some(0))
}

/// The match to visit from `selection` in the given direction, wrapping at both ends.
pub fn next_match(
    matches: &[Range<usize>],
    selection: Range<usize>,
    forward: bool,
) -> Option<usize> {
    let len = matches.len();
    if len == 0 {
        return None;
    }
    if let Some(index) = matches.iter().position(|m| *m == selection) {
        return Some(if forward {
            (index + 1) % len
        } else {
            (index + len - 1) % len
        });
    }
    if forward {
        matches
            .iter()
            .position(|m| m.start >= selection.end)
            .or(Some(0))
    } else {
        matches
            .iter()
            .rposition(|m| m.end <= selection.start)
            .or(Some(len - 1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(text: &str) -> Query {
        Query {
            text: text.into(),
            ..Default::default()
        }
    }

    fn regex(text: &str) -> Query {
        Query {
            text: text.into(),
            regex: true,
            ..Default::default()
        }
    }

    #[test]
    fn plain_search_is_case_insensitive_unless_asked() {
        let text = "Web web WEB";
        assert_eq!(find_all(text, &plain("web")).unwrap().len(), 3);
        let strict = Query {
            case_sensitive: true,
            ..plain("web")
        };
        assert_eq!(find_all(text, &strict).unwrap(), vec![4..7]);
    }

    #[test]
    fn plain_queries_are_literal_not_patterns() {
        let text = "a.b axb a+b";
        assert_eq!(find_all(text, &plain("a.b")).unwrap(), vec![0..3]);
        assert_eq!(find_all(text, &plain("a+b")).unwrap(), vec![8..11]);
    }

    #[test]
    fn whole_word_skips_substrings() {
        let text = "cat catalog cat.";
        let query = Query {
            whole_word: true,
            ..plain("cat")
        };
        assert_eq!(find_all(text, &query).unwrap(), vec![0..3, 12..15]);
    }

    #[test]
    fn regex_matches_and_reports_byte_ranges() {
        let text = "id 12 and 345";
        assert_eq!(find_all(text, &regex(r"\d+")).unwrap(), vec![3..5, 10..13]);
    }

    #[test]
    fn multibyte_text_uses_byte_offsets_that_slice_cleanly() {
        let text = "café naïve café";
        let found = find_all(text, &plain("café")).unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(&text[found[0].clone()], "café");
        assert_eq!(&text[found[1].clone()], "café");
        let accent_found = find_all(text, &plain("é")).unwrap();
        assert_eq!(accent_found.len(), 2);
        assert!(accent_found.iter().all(|r| text.is_char_boundary(r.start)));
    }

    #[test]
    fn invalid_regex_is_an_error_not_a_panic() {
        let err = find_all("x", &regex("(unclosed")).unwrap_err();
        assert!(err.starts_with("Invalid regex"), "{err}");
        assert!(replace_all("x", &regex("["), "y").is_err());
        assert!(replacement_for("x", &regex("*"), 0, "y").is_err());
    }

    #[test]
    fn empty_query_matches_nothing() {
        assert!(find_all("text", &plain("")).unwrap().is_empty());
        assert_eq!(
            replace_all("text", &plain(""), "x").unwrap(),
            ("text".into(), 0)
        );
    }

    #[test]
    fn replace_all_expands_capture_groups_in_regex_mode() {
        let (out, count) = replace_all("a=1, b=22", &regex(r"(\w+)=(\d+)"), "$2:$1").unwrap();
        assert_eq!(out, "1:a, 22:b");
        assert_eq!(count, 2);
    }

    #[test]
    fn plain_replacement_keeps_dollar_signs_literal() {
        let (out, _) = replace_all("price", &plain("price"), "$1 $$").unwrap();
        assert_eq!(out, "$1 $$");
    }

    #[test]
    fn replacement_for_expands_only_the_requested_match() {
        let query = regex(r"(\d)");
        let first = replacement_for("1 2", &query, 0, "<$1>").unwrap();
        assert_eq!(first, Some((0..1, "<1>".into())));
        let second = replacement_for("1 2", &query, 1, "<$1>").unwrap();
        assert_eq!(second, Some((2..3, "<2>".into())));
        assert_eq!(replacement_for("1 2", &query, 2, "x").unwrap(), None);
    }

    #[test]
    fn matches_are_capped_but_replace_all_is_not() {
        let text = "a".repeat(MAX_MATCHES + 1_000);
        assert_eq!(find_all(&text, &plain("a")).unwrap().len(), MAX_MATCHES);
        let (out, count) = replace_all(&text, &plain("a"), "b").unwrap();
        assert_eq!(count, MAX_MATCHES + 1_000);
        assert!(out.bytes().all(|b| b == b'b'));
    }

    #[test]
    fn zero_width_matches_are_ignored() {
        assert!(find_all("abc", &regex("x*")).unwrap().is_empty());
    }

    #[test]
    fn navigation_wraps_and_starts_from_the_caret() {
        let matches = vec![2..3, 5..6, 9..10];
        assert_eq!(next_match(&matches, 0..0, true), Some(0));
        assert_eq!(next_match(&matches, 6..6, true), Some(2));
        assert_eq!(next_match(&matches, 9..10, true), Some(0));
        assert_eq!(next_match(&matches, 5..6, false), Some(0));
        assert_eq!(next_match(&matches, 2..3, false), Some(2));
        assert_eq!(next_match(&matches, 4..4, false), Some(0));
        assert_eq!(next_match(&[], 0..0, true), None);
    }

    #[test]
    fn selection_on_a_match_selects_that_match() {
        let matches = vec![2..3, 5..6];
        assert_eq!(match_at_or_after(&matches, 5..6), Some(1));
        assert_eq!(match_at_or_after(&matches, 4..4), Some(1));
        assert_eq!(match_at_or_after(&matches, 9..9), Some(0));
        assert_eq!(match_at_or_after(&[], 0..0), None);
    }
}
