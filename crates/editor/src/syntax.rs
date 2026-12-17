use std::ops::Range;

use tree_sitter::{Parser, Query, QueryCursor, StreamingIterator, Tree};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    Yaml,
    Dockerfile,
    Dotenv,
}

/// Detect the syntax highlighting language for a file path.
pub fn language_for_path(path: &str) -> Language {
    let base = path.rsplit('/').next().unwrap_or(path);
    let lower = base.to_ascii_lowercase();
    if lower == ".env" || lower.starts_with(".env.") || lower.ends_with(".env") {
        Language::Dotenv
    } else if lower == "dockerfile"
        || lower.starts_with("dockerfile.")
        || lower.ends_with(".dockerfile")
    {
        Language::Dockerfile
    } else {
        Language::Yaml
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Token {
    Key,
    String,
    Number,
    Comment,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mapping {
    pub path: Vec<String>,
    pub line: usize,
    pub value: Option<Range<usize>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum YamlPart {
    Key,
    Value {
        raw: String,
        value: String,
    },
    SequenceItem {
        index: usize,
        raw: String,
        value: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct YamlLocation {
    pub path: Vec<String>,
    pub range: Range<usize>,
    pub line: usize,
    pub part: YamlPart,
}

pub struct Syntax {
    language: Language,
    parser: Option<Parser>,
    query: Option<Query>,
    tree: Option<Tree>,
}

impl Syntax {
    pub fn new(language: Language) -> Self {
        let (grammar, source) = match language {
            Language::Yaml => (
                tree_sitter_yaml::LANGUAGE,
                tree_sitter_yaml::HIGHLIGHTS_QUERY,
            ),
            Language::Dockerfile => (tree_sitter_containerfile::LANGUAGE, DOCKERFILE_QUERY),
            Language::Dotenv => {
                return Self {
                    language,
                    parser: None,
                    query: None,
                    tree: None,
                };
            }
        };
        let grammar_language = grammar.into();
        let mut parser = Parser::new();
        parser
            .set_language(&grammar_language)
            .expect("tree-sitter grammar should load");
        let query = Query::new(&grammar_language, source).expect("highlight query should compile");
        Self {
            language,
            parser: Some(parser),
            query: Some(query),
            tree: None,
        }
    }

    pub fn has_error(&self) -> bool {
        self.tree
            .as_ref()
            .is_none_or(|tree| tree.root_node().has_error())
    }

    pub fn language(&self) -> Language {
        self.language
    }

    /// Return highlighted byte ranges, grouped by source line.
    pub fn highlight(&mut self, source: &str) -> Vec<Vec<(Range<usize>, Token)>> {
        if self.language == Language::Dotenv {
            return highlight_dotenv(source);
        }
        let line_starts = line_starts(source);
        let mut lines = vec![Vec::new(); line_starts.len()];
        let (Some(parser), Some(query)) = (self.parser.as_mut(), self.query.as_ref()) else {
            return lines;
        };
        let Some(tree) = parser.parse(source, None) else {
            return lines;
        };
        self.tree = Some(tree);
        let tree = self.tree.as_ref().expect("tree was just stored");
        let names = query.capture_names();
        let mut cursor = QueryCursor::new();
        let mut captures = cursor.captures(query, tree.root_node(), source.as_bytes());
        while let Some((matched, capture_index)) = captures.next() {
            let capture = &matched.captures()[*capture_index];
            let token = match names[capture.index as usize] {
                "key" | "property" | "keyword" => Token::Key,
                "string" => Token::String,
                "number" => Token::Number,
                "comment" => Token::Comment,
                _ => continue,
            };
            let start = capture.node.start_byte();
            let end = capture.node.end_byte();
            if start >= end {
                continue;
            }
            let mut line_index = line_starts
                .partition_point(|offset| *offset <= start)
                .saturating_sub(1);
            let mut byte = start;
            while byte < end && line_index < lines.len() {
                let line_start = line_starts[line_index];
                let line_end = source[byte..end]
                    .find('\n')
                    .map_or(end, |relative| byte + relative);
                if byte < line_end {
                    lines[line_index].push((byte - line_start..line_end - line_start, token));
                }
                if line_end == end {
                    break;
                }
                byte = line_end + 1;
                line_index += 1;
            }
        }
        for line in &mut lines {
            // Prefer a key/property capture when grammar queries also call it a string.
            line.sort_by_key(|(range, token)| (token_priority(*token), range.start, range.end));
            let mut selected: Vec<(Range<usize>, Token)> = Vec::new();
            for candidate in line.drain(..) {
                if selected.iter().all(|(range, _)| {
                    candidate.0.end <= range.start || candidate.0.start >= range.end
                }) {
                    selected.push(candidate);
                }
            }
            selected.sort_by_key(|(range, _)| (range.start, range.end));
            *line = selected;
        }
        lines
    }

    /// Return the nested YAML mapping keys enclosing a zero-based line and UTF-8 byte column.
    pub fn breadcrumb(&self, source: &str, line: usize, column: usize) -> Vec<String> {
        if self.language != Language::Yaml {
            return Vec::new();
        }
        let Some(tree) = self.tree.as_ref() else {
            return Vec::new();
        };
        let point = tree_sitter::Point::new(line, column);
        let mut node = tree.root_node().descendant_for_point_range(point, point);
        let mut keys = Vec::new();
        while let Some(current) = node {
            if matches!(current.kind(), "block_mapping_pair" | "flow_pair")
                && let Some(key) = current.child_by_field_name("key")
            {
                let text = source.get(key.byte_range()).unwrap_or_default();
                let unquoted = text
                    .strip_prefix('"')
                    .and_then(|s| s.strip_suffix('"'))
                    .or_else(|| text.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
                    .unwrap_or(text);
                keys.push(unquoted.to_owned());
            }
            node = current.parent();
        }
        keys.reverse();
        keys
    }

    /// Return YAML mapping entries with their nested key paths and scalar value spans.
    pub fn mappings(&self, source: &str) -> Vec<Mapping> {
        if self.language != Language::Yaml {
            return Vec::new();
        }
        let Some(tree) = self.tree.as_ref() else {
            return Vec::new();
        };
        let mut mappings = Vec::new();
        collect_mappings(tree.root_node(), source, &mut Vec::new(), &mut mappings);
        mappings
    }

    /// Resolve the YAML key, scalar value, or sequence item at a UTF-8 byte offset.
    pub fn yaml_at(&self, source: &str, mut byte: usize) -> Option<YamlLocation> {
        if self.language != Language::Yaml || byte >= source.len() {
            return None;
        }
        while byte > 0 && !source.is_char_boundary(byte) {
            byte -= 1;
        }
        let tree = self.tree.as_ref()?;
        let leaf = tree.root_node().descendant_for_byte_range(byte, byte)?;

        // Never treat comments as hoverable YAML elements.
        let mut check = Some(leaf);
        while let Some(node) = check {
            if node.kind() == "comment" {
                return None;
            }
            check = node.parent();
        }

        // Check if cursor is on a mapping key.
        let mut cur = Some(leaf);
        while let Some(node) = cur {
            if matches!(node.kind(), "block_mapping_pair" | "flow_pair")
                && let Some(key) = node.child_by_field_name("key")
                && key.start_byte() <= byte
                && byte < key.end_byte()
            {
                let path = collect_pair_path(node, source);
                return (!path.is_empty()).then(|| YamlLocation {
                    path,
                    range: key.byte_range(),
                    line: key.start_position().row,
                    part: YamlPart::Key,
                });
            }
            cur = node.parent();
        }

        // Otherwise check if cursor is on a scalar token (value or sequence item).
        let scalar = enclosing_scalar(leaf)?;
        if !(scalar.start_byte() <= byte && byte < scalar.end_byte()) {
            return None;
        }
        let range = scalar.byte_range();
        let raw = source.get(range.clone())?.to_owned();
        let value = decode_key(&raw);
        let line = scalar.start_position().row;

        let mut seq_index = None;
        let mut walk = scalar.parent();
        let mut prev = scalar;
        while let Some(node) = walk {
            match node.kind() {
                "block_sequence_item" => {
                    if let Some(seq) = node.parent()
                        && seq.kind() == "block_sequence"
                    {
                        let mut cursor = seq.walk();
                        let idx = seq
                            .children(&mut cursor)
                            .filter(|c| c.kind() == "block_sequence_item")
                            .position(|c| c.id() == node.id())
                            .unwrap_or(0);
                        seq_index = Some(idx);
                    }
                    let path = collect_pair_path(node, source);
                    return Some(YamlLocation {
                        path,
                        range,
                        line,
                        part: YamlPart::SequenceItem {
                            index: seq_index.unwrap_or(0),
                            raw,
                            value,
                        },
                    });
                }
                "flow_sequence" => {
                    let mut cursor = node.walk();
                    let idx = node
                        .named_children(&mut cursor)
                        .filter(|c| c.kind() != "comment")
                        .position(|c| c.id() == prev.id())
                        .unwrap_or(0);
                    let path = collect_pair_path(node, source);
                    return Some(YamlLocation {
                        path,
                        range,
                        line,
                        part: YamlPart::SequenceItem {
                            index: idx,
                            raw,
                            value,
                        },
                    });
                }
                "block_mapping_pair" | "flow_pair" => {
                    let path = collect_pair_path(node, source);
                    return (!path.is_empty()).then_some(YamlLocation {
                        path,
                        range,
                        line,
                        part: YamlPart::Value { raw, value },
                    });
                }
                _ => {}
            }
            prev = node;
            walk = node.parent();
        }
        None
    }
}

fn highlight_dotenv(source: &str) -> Vec<Vec<(Range<usize>, Token)>> {
    let mut lines = Vec::new();
    for line in source.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let mut spans = Vec::new();
        let lead = line.len() - line.trim_start().len();
        let trimmed = &line[lead..];
        if trimmed.is_empty() {
            lines.push(spans);
            continue;
        }
        if trimmed.starts_with('#') {
            spans.push((lead..line.len(), Token::Comment));
            lines.push(spans);
            continue;
        }
        let mut pos = lead;
        if let Some(after) = trimmed
            .strip_prefix("export ")
            .or_else(|| trimmed.strip_prefix("export\t"))
        {
            spans.push((pos..pos + 6, Token::Key));
            let ws = after.len() - after.trim_start().len();
            pos += 7 + ws;
        }
        let rest = &line[pos..];
        if let Some(eq) = rest.find('=') {
            let key_raw = &rest[..eq];
            let key_trimmed = key_raw.trim_end();
            if !key_trimmed.is_empty() {
                spans.push((pos..pos + key_trimmed.len(), Token::Key));
            }
            let val_start = pos + eq + 1;
            let val_ws = line[val_start..].len() - line[val_start..].trim_start().len();
            let val_pos = val_start + val_ws;
            if val_pos < line.len() {
                let val_raw = &line[val_pos..];
                if val_raw.starts_with('\'') || val_raw.starts_with('"') {
                    spans.push((val_pos..line.len(), Token::String));
                } else {
                    let bytes = val_raw.as_bytes();
                    let comment_rel = bytes.iter().enumerate().find_map(|(idx, &b)| {
                        (b == b'#' && idx > 0 && bytes[idx - 1].is_ascii_whitespace())
                            .then_some(idx)
                    });
                    let code_end = val_pos + comment_rel.unwrap_or(val_raw.len());
                    let val_code = line[val_pos..code_end].trim_end();
                    if !val_code.is_empty() {
                        let tok = if val_code.parse::<f64>().is_ok() {
                            Token::Number
                        } else {
                            Token::String
                        };
                        spans.push((val_pos..val_pos + val_code.len(), tok));
                    }
                    if let Some(rel) = comment_rel {
                        spans.push((val_pos + rel..line.len(), Token::Comment));
                    }
                }
            }
        }
        lines.push(spans);
    }
    lines
}

fn collect_pair_path(start: tree_sitter::Node<'_>, source: &str) -> Vec<String> {
    let mut keys = Vec::new();
    let mut cur = Some(start);
    while let Some(node) = cur {
        if matches!(node.kind(), "block_mapping_pair" | "flow_pair")
            && let Some(key) = node.child_by_field_name("key")
        {
            let text = source.get(key.byte_range()).unwrap_or_default();
            keys.push(decode_key(text));
        }
        cur = node.parent();
    }
    keys.reverse();
    keys
}

fn enclosing_scalar<'tree>(mut node: tree_sitter::Node<'tree>) -> Option<tree_sitter::Node<'tree>> {
    loop {
        match node.kind() {
            "string_scalar"
            | "integer_scalar"
            | "float_scalar"
            | "boolean_scalar"
            | "null_scalar"
            | "timestamp_scalar"
            | "block_scalar"
            | "plain_scalar"
            | "double_quote_scalar"
            | "single_quote_scalar" => return Some(node),
            "block_mapping_pair"
            | "flow_pair"
            | "block_sequence_item"
            | "block_sequence"
            | "flow_sequence"
            | "block_mapping"
            | "flow_mapping"
            | "stream"
            | "document" => return None,
            _ => {
                node = node.parent()?;
            }
        }
    }
}

fn collect_mappings(
    node: tree_sitter::Node<'_>,
    source: &str,
    ancestors: &mut Vec<String>,
    output: &mut Vec<Mapping>,
) {
    if matches!(node.kind(), "block_mapping_pair" | "flow_pair")
        && let Some(key) = node.child_by_field_name("key")
    {
        let key_text = source.get(key.byte_range()).unwrap_or_default();
        let decoded = decode_key(key_text);
        ancestors.push(decoded);
        let value = node
            .child_by_field_name("value")
            .and_then(single_line_scalar)
            .map(|scalar| scalar.byte_range());
        output.push(Mapping {
            path: ancestors.clone(),
            line: key.start_position().row,
            value,
        });
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            collect_mappings(child, source, ancestors, output);
        }
        ancestors.pop();
        return;
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_mappings(child, source, ancestors, output);
    }
}

fn single_line_scalar<'tree>(
    mut node: tree_sitter::Node<'tree>,
) -> Option<tree_sitter::Node<'tree>> {
    loop {
        match node.kind() {
            "string_scalar"
            | "integer_scalar"
            | "float_scalar"
            | "boolean_scalar"
            | "null_scalar"
            | "double_quote_scalar"
            | "single_quote_scalar" => {
                return (node.start_position().row == node.end_position().row).then_some(node);
            }
            "block_scalar" | "block_mapping" | "block_sequence" | "flow_mapping"
            | "flow_sequence" | "comment" => return None,
            _ => {}
        }
        let mut cursor = node.walk();
        let named: Vec<_> = node.named_children(&mut cursor).collect();
        if named.len() != 1 {
            return None;
        }
        node = named[0];
    }
}

fn decode_key(text: &str) -> String {
    if let Some(inner) = text.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        return inner.replace("''", "'");
    }
    if let Some(inner) = text.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        let mut decoded = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch != '\\' {
                decoded.push(ch);
                continue;
            }
            match chars.next() {
                Some('0') => decoded.push('\0'),
                Some('a') => decoded.push('\u{0007}'),
                Some('b') => decoded.push('\u{0008}'),
                Some('n') => decoded.push('\n'),
                Some('r') => decoded.push('\r'),
                Some('t') => decoded.push('\t'),
                Some('v') => decoded.push('\u{000b}'),
                Some('f') => decoded.push('\u{000c}'),
                Some('e') => decoded.push('\u{001b}'),
                Some('"') => decoded.push('"'),
                Some('/') => decoded.push('/'),
                Some('\\') => decoded.push('\\'),
                Some('N') => decoded.push('\u{0085}'),
                Some('_') => decoded.push('\u{00a0}'),
                Some('L') => decoded.push('\u{2028}'),
                Some('P') => decoded.push('\u{2029}'),
                Some(code @ ('x' | 'u' | 'U')) => {
                    let digits = match code {
                        'x' => 2,
                        'u' => 4,
                        _ => 8,
                    };
                    let hex: String = chars.by_ref().take(digits).collect();
                    if hex.len() == digits
                        && let Ok(value) = u32::from_str_radix(&hex, 16)
                        && let Some(ch) = char::from_u32(value)
                    {
                        decoded.push(ch);
                    } else {
                        decoded.push('\\');
                        decoded.push(code);
                        decoded.push_str(&hex);
                    }
                }
                Some(escaped) => {
                    decoded.push('\\');
                    decoded.push(escaped);
                }
                None => decoded.push('\\'),
            }
        }
        return decoded;
    }
    text.to_owned()
}

fn line_starts(source: &str) -> Vec<usize> {
    let mut starts = vec![0];
    starts.extend(source.match_indices('\n').map(|(index, _)| index + 1));
    starts
}

fn token_priority(token: Token) -> u8 {
    match token {
        Token::Key => 0,
        Token::Comment => 1,
        Token::String => 2,
        Token::Number => 3,
    }
}

const DOCKERFILE_QUERY: &str = r#"
[
  "FROM" "AS" "RUN" "CMD" "LABEL" "EXPOSE" "ENV" "ADD" "COPY"
  "ENTRYPOINT" "VOLUME" "USER" "WORKDIR" "ARG" "ONBUILD" "STOPSIGNAL"
  "HEALTHCHECK" "SHELL" "MAINTAINER" "CROSS_BUILD"
] @keyword
(comment) @comment
[(double_quoted_string) (single_quoted_string) (json_string) (heredoc_block)] @string
(expose_port) @number
(arg_pair name: (unquoted_string) @property)
(env_pair name: (unquoted_string) @property)
(label_pair key: (_) @property)
(param name: (_) @property)
(mount_param name: (_) @property)
(mount_param_param) @property
"#;

#[cfg(test)]
mod tests {
    use super::{Language, Syntax, Token};

    #[test]
    fn highlights_yaml_keys_values_numbers_and_comments() {
        let mut syntax = Syntax::new(Language::Yaml);
        let result = syntax.highlight("name: \"shop-platform\"\nreplicas: 3 # ready\n");
        assert!(result[0].contains(&(0..4, Token::Key)));
        assert!(result[0].contains(&(6..21, Token::String)));
        assert!(result[1].contains(&(0..8, Token::Key)));
        assert!(result[1].contains(&(10..11, Token::Number)));
        assert!(result[1].contains(&(12..19, Token::Comment)));
    }

    #[test]
    fn highlights_dockerfile_and_unicode_ranges_are_utf8_bytes() {
        let mut syntax = Syntax::new(Language::Dockerfile);
        let result = syntax.highlight("# café\nENV MESSAGE=\"héllo\"\nEXPOSE 8080\n");
        assert!(result[0].contains(&(0..7, Token::Comment)));
        assert!(result[1].contains(&(0..3, Token::Key)));
        assert!(result[1].contains(&(12..20, Token::String)));
        assert!(result[2].contains(&(7..11, Token::Number)));
        for line in &result {
            for pair in line.windows(2) {
                assert!(pair[0].0.end <= pair[1].0.start);
            }
        }
    }

    #[test]
    fn breadcrumb_returns_nested_yaml_mapping_keys() {
        let source = "services:\n  api:\n    image: shop/api:1.14.2\n";
        let mut syntax = Syntax::new(Language::Yaml);
        syntax.highlight(source);
        assert_eq!(
            syntax.breadcrumb(source, 2, 10),
            ["services", "api", "image"]
        );
        assert_eq!(syntax.breadcrumb(source, 0, 0), ["services"]);
    }

    #[test]
    fn mappings_include_nested_and_flow_pairs_with_scalar_spans() {
        let source = "services:\n  \"api\\u0022v1\":\n    image: shop/api:1.14.2\n    ports: [\"8080:8080\"]\n  inline: {enabled: true, retries: 3}\n";
        let mut syntax = Syntax::new(Language::Yaml);
        syntax.highlight(source);
        let mappings = syntax.mappings(source);
        let image = mappings
            .iter()
            .find(|mapping| mapping.path.last().is_some_and(|key| key == "image"))
            .unwrap();
        assert_eq!(image.path, ["services", "api\"v1", "image"]);
        assert_eq!(image.line, 2);
        assert_eq!(
            image.value.as_ref().map(|range| &source[range.clone()]),
            Some("shop/api:1.14.2")
        );
        let enabled = mappings
            .iter()
            .find(|mapping| mapping.path.last().is_some_and(|key| key == "enabled"))
            .unwrap();
        assert_eq!(enabled.path, ["services", "inline", "enabled"]);
        assert_eq!(
            enabled.value.as_ref().map(|range| &source[range.clone()]),
            Some("true")
        );
        let retries = mappings
            .iter()
            .find(|mapping| mapping.path.last().is_some_and(|key| key == "retries"))
            .unwrap();
        assert_eq!(
            retries.value.as_ref().map(|range| &source[range.clone()]),
            Some("3")
        );
        let ports = mappings
            .iter()
            .find(|mapping| mapping.path.last().is_some_and(|key| key == "ports"))
            .unwrap();
        assert_eq!(ports.value, None);
    }

    #[test]
    fn mappings_ignore_comments_and_multiline_values_and_dockerfiles() {
        let source = "# fake: key\nnotes: |\n  text: still content\nreal: value # ignored: too\n";
        let mut syntax = Syntax::new(Language::Yaml);
        syntax.highlight(source);
        let mappings = syntax.mappings(source);
        assert_eq!(mappings.len(), 2);
        assert_eq!(mappings[0].path, ["notes"]);
        assert_eq!(mappings[0].value, None);
        assert_eq!(mappings[1].path, ["real"]);
        assert_eq!(
            mappings[1]
                .value
                .as_ref()
                .map(|range| &source[range.clone()]),
            Some("value")
        );

        let mut dockerfile = Syntax::new(Language::Dockerfile);
        dockerfile.highlight("FROM alpine\n");
        assert!(dockerfile.mappings("FROM alpine\n").is_empty());
        assert!(dockerfile.yaml_at("FROM alpine\n", 0).is_none());
    }

    #[test]
    fn yaml_at_resolves_keys_values_sequences_flow_and_ignores_comments() {
        let source = concat!(
            "# comment line\n",
            "services:\n",
            "  api:\n",
            "    image: \"shop/api:1.14.2\"\n",
            "    ports:\n",
            "      - \"8080:8080\"\n",
            "      - 9090\n",
            "    depends_on:\n",
            "      postgres: { condition: service_healthy }\n",
            "    networks: [frontend, backend]\n",
            "  db:\n",
            "    ports:\n",
            "      - target: 5432\n",
            "        published: '5432'\n",
            "    environment:\n",
            "      LABEL: \"café\"\n",
        );
        let mut syntax = Syntax::new(Language::Yaml);
        syntax.highlight(source);

        // Comment returns None
        assert_eq!(syntax.yaml_at(source, 4), None);

        // Indentation whitespace before "api:" returns None
        let api_indent = source.find("  api:").unwrap();
        assert_eq!(syntax.yaml_at(source, api_indent), None);

        // Key "api"
        let api_pos = source.find("api:").unwrap();
        let loc = syntax.yaml_at(source, api_pos + 1).unwrap();
        assert_eq!(loc.path, ["services", "api"]);
        assert_eq!(loc.part, super::YamlPart::Key);
        assert_eq!(&source[loc.range], "api");

        // Double-quoted scalar value under image
        let img_val = source.find("\"shop/api:1.14.2\"").unwrap();
        let loc = syntax.yaml_at(source, img_val + 3).unwrap();
        assert_eq!(loc.path, ["services", "api", "image"]);
        assert_eq!(
            loc.part,
            super::YamlPart::Value {
                raw: "\"shop/api:1.14.2\"".into(),
                value: "shop/api:1.14.2".into(),
            }
        );

        // Block sequence items
        let p0 = source.find("\"8080:8080\"").unwrap();
        let loc = syntax.yaml_at(source, p0 + 2).unwrap();
        assert_eq!(loc.path, ["services", "api", "ports"]);
        assert_eq!(
            loc.part,
            super::YamlPart::SequenceItem {
                index: 0,
                raw: "\"8080:8080\"".into(),
                value: "8080:8080".into(),
            }
        );

        let p1 = source.find("9090").unwrap();
        let loc = syntax.yaml_at(source, p1 + 1).unwrap();
        assert_eq!(loc.path, ["services", "api", "ports"]);
        assert_eq!(
            loc.part,
            super::YamlPart::SequenceItem {
                index: 1,
                raw: "9090".into(),
                value: "9090".into(),
            }
        );

        // Flow mapping key and value
        let cond_key = source.find("condition:").unwrap();
        let loc = syntax.yaml_at(source, cond_key + 2).unwrap();
        assert_eq!(
            loc.path,
            ["services", "api", "depends_on", "postgres", "condition"]
        );
        assert_eq!(loc.part, super::YamlPart::Key);

        let cond_val = source.find("service_healthy").unwrap();
        let loc = syntax.yaml_at(source, cond_val + 4).unwrap();
        assert_eq!(
            loc.path,
            ["services", "api", "depends_on", "postgres", "condition"]
        );
        assert_eq!(
            loc.part,
            super::YamlPart::Value {
                raw: "service_healthy".into(),
                value: "service_healthy".into(),
            }
        );

        // Flow sequence items
        let net0 = source.find("frontend").unwrap();
        let loc = syntax.yaml_at(source, net0 + 2).unwrap();
        assert_eq!(loc.path, ["services", "api", "networks"]);
        assert_eq!(
            loc.part,
            super::YamlPart::SequenceItem {
                index: 0,
                raw: "frontend".into(),
                value: "frontend".into(),
            }
        );
        let net1 = source.find("backend").unwrap();
        let loc = syntax.yaml_at(source, net1 + 2).unwrap();
        assert_eq!(
            loc.part,
            super::YamlPart::SequenceItem {
                index: 1,
                raw: "backend".into(),
                value: "backend".into(),
            }
        );

        // Mapping inside block sequence (long-syntax ports)
        let target_key = source.find("target:").unwrap();
        let loc = syntax.yaml_at(source, target_key + 1).unwrap();
        assert_eq!(loc.path, ["services", "db", "ports", "target"]);
        assert_eq!(loc.part, super::YamlPart::Key);
        let pub_val = source.find("'5432'").unwrap();
        let loc = syntax.yaml_at(source, pub_val + 2).unwrap();
        assert_eq!(loc.path, ["services", "db", "ports", "published"]);
        assert_eq!(
            loc.part,
            super::YamlPart::Value {
                raw: "'5432'".into(),
                value: "5432".into(),
            }
        );

        // Multi-byte UTF-8 boundary snapping
        let cafe = source.find("café").unwrap();
        let loc = syntax.yaml_at(source, cafe + 4).unwrap(); // mid-char inside 'é'
        assert_eq!(loc.path, ["services", "db", "environment", "LABEL"]);
        assert_eq!(
            loc.part,
            super::YamlPart::Value {
                raw: "\"café\"".into(),
                value: "café".into(),
            }
        );
    }

    #[test]
    fn dotenv_language_detection_and_highlighting() {
        assert_eq!(
            super::language_for_path("/stacks/app/.env"),
            Language::Dotenv
        );
        assert_eq!(
            super::language_for_path("/stacks/app/stack.env"),
            Language::Dotenv
        );
        assert_eq!(
            super::language_for_path("/stacks/app/.env.production"),
            Language::Dotenv
        );
        assert_eq!(
            super::language_for_path("/stacks/app/compose.yaml"),
            Language::Yaml
        );
        assert_eq!(
            super::language_for_path("/stacks/app/Dockerfile"),
            Language::Dockerfile
        );

        let env_src = "# comment\nexport PORT=3010 # port\nHOST=localhost\n";
        let mut syntax = Syntax::new(Language::Dotenv);
        let lines = syntax.highlight(env_src);
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0][0].1, Token::Comment);
        assert_eq!(lines[1][0].1, Token::Key); // export
        assert_eq!(lines[1][1].1, Token::Key); // PORT
        assert_eq!(lines[1][2].1, Token::Number); // 3010
        assert_eq!(lines[1][3].1, Token::Comment); // # port
        assert_eq!(lines[2][0].1, Token::Key); // HOST
        assert_eq!(lines[2][1].1, Token::String); // localhost
        assert!(syntax.mappings(env_src).is_empty());
        assert!(syntax.breadcrumb(env_src, 1, 0).is_empty());
        assert_eq!(syntax.yaml_at(env_src, 12), None);
    }
}
