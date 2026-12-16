//! Dotenv file parsing, Compose variable interpolation, and secret masking.
use std::collections::BTreeMap;
use std::ops::Range;

/// Single parsed `KEY=VALUE` assignment from an env file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvEntry {
    pub key: String,
    pub value: String,
    pub file: String,
    pub line: usize,
}

/// Merged environment variables across one or more env files, preserving per-file provenance.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EnvMap {
    resolved: BTreeMap<String, EnvEntry>,
    files: Vec<(String, Vec<EnvEntry>)>,
}

impl EnvMap {
    /// Build an [`EnvMap`] from `(path, source)` pairs in precedence order (later files override earlier ones).
    pub fn from_files(files: &[(String, String)]) -> Self {
        let mut resolved = BTreeMap::new();
        let mut parsed_files = Vec::with_capacity(files.len());
        for (path, source) in files {
            let entries = parse_dotenv(source, path);
            for entry in &entries {
                resolved.insert(entry.key.clone(), entry.clone());
            }
            parsed_files.push((path.clone(), entries));
        }
        Self {
            resolved,
            files: parsed_files,
        }
    }

    pub fn get(&self, key: &str) -> Option<&EnvEntry> {
        self.resolved.get(key)
    }

    pub fn is_empty(&self) -> bool {
        self.resolved.is_empty()
    }

    pub fn len(&self) -> usize {
        self.resolved.len()
    }

    /// Look up parsed entries for a file by exact path or matching basename.
    pub fn file_entries(&self, path_or_name: &str) -> Option<(&str, &[EnvEntry])> {
        let needle = path_or_name.trim();
        let normalized = needle.strip_prefix("./").unwrap_or(needle);
        if let Some((path, entries)) = self
            .files
            .iter()
            .find(|(p, _)| p == needle || p == normalized)
        {
            return Some((path.as_str(), entries.as_slice()));
        }
        let needle_base = normalized.rsplit('/').next().unwrap_or(normalized);
        self.files
            .iter()
            .find(|(p, _)| {
                p.rsplit('/').next().unwrap_or(p.as_str()) == needle_base
                    || p.ends_with(&format!("/{normalized}"))
            })
            .map(|(p, e)| (p.as_str(), e.as_slice()))
    }

    pub fn file_names(&self) -> Vec<&str> {
        self.files.iter().map(|(p, _)| p.as_str()).collect()
    }
}

/// A single `$VAR` or `${VAR...}` reference found during interpolation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VarRef {
    pub name: String,
    pub raw: String,
    pub range: Range<usize>,
    pub resolved: Option<String>,
    pub masked: bool,
    pub source: Option<(String, usize)>,
    pub used_default: bool,
}

/// Result of virtually interpolating Compose variable expressions against an [`EnvMap`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Interpolation {
    /// Actual unmasked interpolated value (used for live Compose analysis).
    pub value: String,
    /// Display string with sensitive values masked as `••••`.
    pub display: String,
    pub refs: Vec<VarRef>,
    pub has_unresolved: bool,
}

/// Returns `true` when an environment variable name is likely to hold a secret.
pub fn is_sensitive_env_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    const KEYWORDS: [&str; 8] = [
        "PASSWORD",
        "PASSWD",
        "SECRET",
        "TOKEN",
        "API_KEY",
        "APIKEY",
        "PRIVATE_KEY",
        "CREDENTIAL",
    ];
    KEYWORDS.iter().any(|k| upper.contains(k))
        || upper.contains("AUTH")
        || upper == "KEY"
        || upper.ends_with("_KEY")
}

/// Parse `.env` / `stack.env` key-value assignments with 0-based line numbers.
pub fn parse_dotenv(source: &str, file: &str) -> Vec<EnvEntry> {
    let mut entries = Vec::new();
    for (line_idx, raw_line) in source.lines().enumerate() {
        let trimmed = raw_line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let body = trimmed
            .strip_prefix("export ")
            .or_else(|| trimmed.strip_prefix("export\t"))
            .map(str::trim_start)
            .unwrap_or(trimmed);
        let Some((raw_key, raw_val)) = body.split_once('=') else {
            continue;
        };
        let key = raw_key.trim();
        if !is_valid_env_name(key) {
            continue;
        }
        let value = parse_dotenv_value(raw_val);
        entries.push(EnvEntry {
            key: key.to_owned(),
            value,
            file: file.to_owned(),
            line: line_idx,
        });
    }
    entries
}

fn is_valid_env_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn parse_dotenv_value(raw: &str) -> String {
    let trimmed = raw.trim_start();
    if let Some(rest) = trimmed.strip_prefix('\'') {
        if let Some(end) = rest.find('\'') {
            return rest[..end].to_owned();
        }
        return rest.to_owned();
    }
    if let Some(rest) = trimmed.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = rest.chars();
        while let Some(ch) = chars.next() {
            match ch {
                '"' => break,
                '\\' => match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('$') => out.push('$'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                },
                other => out.push(other),
            }
        }
        return out;
    }
    // Unquoted value: strip trailing whitespace-preceded `# comment`.
    let bytes = trimmed.as_bytes();
    let mut end = bytes.len();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'#' && i > 0 && bytes[i - 1].is_ascii_whitespace() {
            end = i;
            break;
        }
    }
    trimmed[..end].trim_end().to_owned()
}

/// Evaluate Compose-style `$VAR`, `${VAR}`, `${VAR:-default}`, `${VAR-default}`,
/// `${VAR:+alt}`, `${VAR+alt}`, `${VAR:?err}`, `${VAR?err}`, and `$$` escapes.
pub fn interpolate(input: &str, env: &EnvMap) -> Interpolation {
    let bytes = input.as_bytes();
    let mut value = String::with_capacity(input.len());
    let mut display = String::with_capacity(input.len());
    let mut refs = Vec::new();
    let mut has_unresolved = false;
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] != b'$' {
            let next = input[i..].find('$').map_or(bytes.len(), |rel| i + rel);
            let chunk = &input[i..next];
            value.push_str(chunk);
            display.push_str(chunk);
            i = next;
            continue;
        }
        if bytes.get(i + 1) == Some(&b'$') {
            value.push('$');
            display.push('$');
            i += 2;
            continue;
        }
        if bytes.get(i + 1) == Some(&b'{') {
            if let Some(close) = find_matching_brace(bytes, i + 2) {
                let inner = &input[i + 2..close];
                let raw = &input[i..=close];
                if let Some((evaluated_val, evaluated_disp, mut var_refs, unresolved)) =
                    eval_braced(inner, raw, i..close + 1, env)
                {
                    value.push_str(&evaluated_val);
                    display.push_str(&evaluated_disp);
                    refs.append(&mut var_refs);
                    has_unresolved |= unresolved;
                    i = close + 1;
                    continue;
                }
            }
            // Malformed `${...`: keep literally.
            value.push('$');
            display.push('$');
            i += 1;
            continue;
        }
        // Unbraced `$VAR`.
        let name_start = i + 1;
        let mut name_end = name_start;
        if name_end < bytes.len()
            && (bytes[name_end].is_ascii_alphabetic() || bytes[name_end] == b'_')
        {
            name_end += 1;
            while name_end < bytes.len()
                && (bytes[name_end].is_ascii_alphanumeric() || bytes[name_end] == b'_')
            {
                name_end += 1;
            }
            let name = &input[name_start..name_end];
            let raw = &input[i..name_end];
            if let Some(entry) = env.get(name) {
                let masked = is_sensitive_env_name(name) && !entry.value.is_empty();
                let disp = if masked {
                    "••••".to_owned()
                } else {
                    entry.value.clone()
                };
                value.push_str(&entry.value);
                display.push_str(&disp);
                refs.push(VarRef {
                    name: name.to_owned(),
                    raw: raw.to_owned(),
                    range: i..name_end,
                    resolved: Some(entry.value.clone()),
                    masked,
                    source: Some((entry.file.clone(), entry.line)),
                    used_default: false,
                });
            } else {
                has_unresolved = true;
                value.push_str(raw);
                display.push_str(raw);
                refs.push(VarRef {
                    name: name.to_owned(),
                    raw: raw.to_owned(),
                    range: i..name_end,
                    resolved: None,
                    masked: false,
                    source: None,
                    used_default: false,
                });
            }
            i = name_end;
        } else {
            value.push('$');
            display.push('$');
            i += 1;
        }
    }

    Interpolation {
        value,
        display,
        refs,
        has_unresolved,
    }
}

fn find_matching_brace(bytes: &[u8], start: usize) -> Option<usize> {
    let mut depth = 1usize;
    let mut i = start;
    while i < bytes.len() {
        match bytes[i] {
            b'$' if bytes.get(i + 1) == Some(&b'{') => {
                depth += 1;
                i += 2;
                continue;
            }
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn eval_braced(
    inner: &str,
    raw: &str,
    range: Range<usize>,
    env: &EnvMap,
) -> Option<(String, String, Vec<VarRef>, bool)> {
    let bytes = inner.as_bytes();
    let mut name_end = 0;
    while name_end < bytes.len()
        && (if name_end == 0 {
            bytes[name_end].is_ascii_alphabetic() || bytes[name_end] == b'_'
        } else {
            bytes[name_end].is_ascii_alphanumeric() || bytes[name_end] == b'_'
        })
    {
        name_end += 1;
    }
    if name_end == 0 {
        return None;
    }
    let name = &inner[..name_end];
    let rest = &inner[name_end..];
    if rest.is_empty() {
        return Some(match env.get(name) {
            Some(entry) => {
                let masked = is_sensitive_env_name(name) && !entry.value.is_empty();
                let disp = if masked {
                    "••••".to_owned()
                } else {
                    entry.value.clone()
                };
                (
                    entry.value.clone(),
                    disp,
                    vec![VarRef {
                        name: name.to_owned(),
                        raw: raw.to_owned(),
                        range,
                        resolved: Some(entry.value.clone()),
                        masked,
                        source: Some((entry.file.clone(), entry.line)),
                        used_default: false,
                    }],
                    false,
                )
            }
            None => (
                raw.to_owned(),
                raw.to_owned(),
                vec![VarRef {
                    name: name.to_owned(),
                    raw: raw.to_owned(),
                    range,
                    resolved: None,
                    masked: false,
                    source: None,
                    used_default: false,
                }],
                true,
            ),
        });
    }

    let (op, arg) = if let Some(arg) = rest.strip_prefix(":-") {
        (":-", arg)
    } else if let Some(arg) = rest.strip_prefix('-') {
        ("-", arg)
    } else if let Some(arg) = rest.strip_prefix(":+") {
        (":+", arg)
    } else if let Some(arg) = rest.strip_prefix('+') {
        ("+", arg)
    } else if let Some(arg) = rest.strip_prefix(":?") {
        (":?", arg)
    } else {
        let arg = rest.strip_prefix('?')?;
        ("?", arg)
    };

    let entry = env.get(name);
    let is_set = entry.is_some();
    let is_nonempty = entry.is_some_and(|e| !e.value.is_empty());

    match op {
        ":-" | "-" => {
            let use_env = if op == ":-" { is_nonempty } else { is_set };
            if use_env {
                let entry = entry.expect("checked set");
                let masked = is_sensitive_env_name(name) && !entry.value.is_empty();
                let disp = if masked {
                    "••••".to_owned()
                } else {
                    entry.value.clone()
                };
                Some((
                    entry.value.clone(),
                    disp,
                    vec![VarRef {
                        name: name.to_owned(),
                        raw: raw.to_owned(),
                        range,
                        resolved: Some(entry.value.clone()),
                        masked,
                        source: Some((entry.file.clone(), entry.line)),
                        used_default: false,
                    }],
                    false,
                ))
            } else {
                let sub = interpolate(arg, env);
                let masked = is_sensitive_env_name(name) && !sub.value.is_empty();
                let disp = if masked {
                    "••••".to_owned()
                } else {
                    sub.display
                };
                let mut refs = vec![VarRef {
                    name: name.to_owned(),
                    raw: raw.to_owned(),
                    range,
                    resolved: (!sub.has_unresolved).then(|| sub.value.clone()),
                    masked,
                    source: entry.map(|e| (e.file.clone(), e.line)),
                    used_default: true,
                }];
                refs.extend(sub.refs);
                Some((sub.value, disp, refs, sub.has_unresolved))
            }
        }
        ":+" | "+" => {
            let use_alt = if op == ":+" { is_nonempty } else { is_set };
            if use_alt {
                let sub = interpolate(arg, env);
                let masked = is_sensitive_env_name(name) && !sub.value.is_empty();
                let disp = if masked {
                    "••••".to_owned()
                } else {
                    sub.display
                };
                let mut refs = vec![VarRef {
                    name: name.to_owned(),
                    raw: raw.to_owned(),
                    range,
                    resolved: (!sub.has_unresolved).then(|| sub.value.clone()),
                    masked,
                    source: entry.map(|e| (e.file.clone(), e.line)),
                    used_default: false,
                }];
                refs.extend(sub.refs);
                Some((sub.value, disp, refs, sub.has_unresolved))
            } else {
                Some((
                    String::new(),
                    String::new(),
                    vec![VarRef {
                        name: name.to_owned(),
                        raw: raw.to_owned(),
                        range,
                        resolved: Some(String::new()),
                        masked: false,
                        source: entry.map(|e| (e.file.clone(), e.line)),
                        used_default: true,
                    }],
                    false,
                ))
            }
        }
        ":?" | "?" => {
            let ok = if op == ":?" { is_nonempty } else { is_set };
            if ok {
                let entry = entry.expect("checked set");
                let masked = is_sensitive_env_name(name) && !entry.value.is_empty();
                let disp = if masked {
                    "••••".to_owned()
                } else {
                    entry.value.clone()
                };
                Some((
                    entry.value.clone(),
                    disp,
                    vec![VarRef {
                        name: name.to_owned(),
                        raw: raw.to_owned(),
                        range,
                        resolved: Some(entry.value.clone()),
                        masked,
                        source: Some((entry.file.clone(), entry.line)),
                        used_default: false,
                    }],
                    false,
                ))
            } else {
                Some((
                    raw.to_owned(),
                    raw.to_owned(),
                    vec![VarRef {
                        name: name.to_owned(),
                        raw: raw.to_owned(),
                        range,
                        resolved: None,
                        masked: false,
                        source: entry.map(|e| (e.file.clone(), e.line)),
                        used_default: false,
                    }],
                    true,
                ))
            }
        }
        _ => None,
    }
}

/// Returns `true` if any non-comment part of a YAML document contains a Compose variable reference.
pub fn has_interpolations(source: &str) -> bool {
    let empty = EnvMap::default();
    for line in source.lines() {
        let (code, _) = split_yaml_comment(line);
        if !code.trim().is_empty() && !interpolate(code, &empty).refs.is_empty() {
            return true;
        }
    }
    false
}

/// Virtually substitute env variables throughout a YAML document, masking sensitive values as `••••`.
/// Returns `(resolved_yaml, resolved_var_count, unresolved_var_count)`.
pub fn interpolate_yaml_document(source: &str, env: &EnvMap) -> (String, usize, usize) {
    let mut out = String::with_capacity(source.len());
    let mut resolved_count = 0usize;
    let mut unresolved_count = 0usize;

    for chunk in source.split_inclusive('\n') {
        let (line, ending) = if let Some(stripped) = chunk.strip_suffix("\r\n") {
            (stripped, "\r\n")
        } else if let Some(stripped) = chunk.strip_suffix('\n') {
            (stripped, "\n")
        } else {
            (chunk, "")
        };
        let (code, comment) = split_yaml_comment(line);
        let interp = interpolate(code, env);
        for var in &interp.refs {
            if var.resolved.is_some() {
                resolved_count += 1;
            } else {
                unresolved_count += 1;
            }
        }
        out.push_str(&interp.display);
        out.push_str(comment);
        out.push_str(ending);
    }

    (out, resolved_count, unresolved_count)
}

/// Split a YAML line into `(code, comment)` without crossing into quoted `#` characters.
pub fn split_yaml_comment(line: &str) -> (&str, &str) {
    if line.trim_start().starts_with('#') {
        return ("", line);
    }
    let bytes = line.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for (i, &b) in bytes.iter().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double {
            match b {
                b'\\' => escaped = true,
                b'"' => in_double = false,
                _ => {}
            }
            continue;
        }
        if in_single {
            if b == b'\'' {
                in_single = false;
            }
            continue;
        }
        match b {
            b'\'' => in_single = true,
            b'"' => in_double = true,
            b'#' if i == 0 || bytes[i - 1].is_ascii_whitespace() => {
                return (&line[..i], &line[i..]);
            }
            _ => {}
        }
    }
    (line, "")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_dotenv_handles_comments_exports_quotes_and_escapes() {
        let src = "\
# leading comment
export PORT = 3010 # inline comment
SINGLE='hello # not comment'
DOUBLE=\"line1\\nline2\\t\\$KEEP\"
URL=postgres://user:pass@db:5432/app#anchor
EMPTY=
";
        let entries = parse_dotenv(src, ".env");
        assert_eq!(entries.len(), 5);
        assert_eq!(entries[0].key, "PORT");
        assert_eq!(entries[0].value, "3010");
        assert_eq!(entries[0].line, 1);
        assert_eq!(entries[1].value, "hello # not comment");
        assert_eq!(entries[2].value, "line1\nline2\t$KEEP");
        assert_eq!(entries[3].value, "postgres://user:pass@db:5432/app#anchor");
        assert_eq!(entries[4].key, "EMPTY");
        assert_eq!(entries[4].value, "");
    }

    #[test]
    fn env_map_precedence_and_file_lookup() {
        let map = EnvMap::from_files(&[
            (
                "/stacks/app/stack.env".into(),
                "TAG=0.25.0\nONLY_STACK=yes\n".into(),
            ),
            (
                "/stacks/app/.env".into(),
                "TAG=0.25.7\nDB_PASSWORD=secret-pw\n".into(),
            ),
        ]);
        assert_eq!(map.get("TAG").unwrap().value, "0.25.7");
        assert_eq!(map.get("TAG").unwrap().file, "/stacks/app/.env");
        assert_eq!(map.get("ONLY_STACK").unwrap().value, "yes");
        assert_eq!(map.file_entries("stack.env").unwrap().1.len(), 2);
        assert_eq!(map.file_entries("./.env").unwrap().1.len(), 2);
    }

    #[test]
    fn interpolate_supports_compose_syntax_escapes_and_masking() {
        let map = EnvMap::from_files(&[(
            ".env".into(),
            "TAG=0.25.7\nEMPTY=\nDB_PASSWORD=supersecret\nAPI_TOKEN=tok123\n".into(),
        )]);

        let img = interpolate("ghcr.io/toeverything/affine:${TAG:-latest}", &map);
        assert_eq!(img.value, "ghcr.io/toeverything/affine:0.25.7");
        assert_eq!(img.display, "ghcr.io/toeverything/affine:0.25.7");
        assert!(!img.has_unresolved);

        let def_empty = interpolate("${EMPTY:-fallback}", &map);
        assert_eq!(def_empty.value, "fallback");
        assert!(def_empty.refs[0].used_default);

        let def_set = interpolate("${EMPTY-fallback}", &map);
        assert_eq!(def_set.value, "");
        assert!(!def_set.refs[0].used_default);

        let alt = interpolate("${TAG:+v$TAG}", &map);
        assert_eq!(alt.value, "v0.25.7");

        let masked = interpolate("pw=${DB_PASSWORD}&tok=$API_TOKEN&esc=$$100", &map);
        assert_eq!(masked.value, "pw=supersecret&tok=tok123&esc=$100");
        assert_eq!(masked.display, "pw=••••&tok=••••&esc=$100");
        assert!(masked.refs[0].masked);
        assert!(masked.refs[1].masked);

        let unset = interpolate("${MISSING:?must be set}", &map);
        assert!(unset.has_unresolved);
        assert_eq!(unset.value, "${MISSING:?must be set}");
    }

    #[test]
    fn interpolate_yaml_document_preserves_comments_and_masks_secrets() {
        let map = EnvMap::from_files(&[(
            ".env".into(),
            "AFFINE_REVISION=0.25.7\nDB_PASSWORD=hunter2\nPORT=3010\n".into(),
        )]);
        let yaml = "\
# comment with ${DB_PASSWORD}
services:
  affine:
    image: ghcr.io/toeverything/affine:${AFFINE_REVISION} # ${TAG}
    ports:
      - \"${PORT}:3010\"
    environment:
      PASSWORD: ${DB_PASSWORD}
      MISSING: ${NOT_SET}
";
        assert!(has_interpolations(yaml));
        assert!(!has_interpolations("# only comment ${VAR}\nkey: literal\n"));
        let (resolved, ok_count, missing_count) = interpolate_yaml_document(yaml, &map);
        assert_eq!(ok_count, 3);
        assert_eq!(missing_count, 1);
        assert!(resolved.contains("# comment with ${DB_PASSWORD}"));
        assert!(resolved.contains("image: ghcr.io/toeverything/affine:0.25.7 # ${TAG}"));
        assert!(resolved.contains("- \"3010:3010\""));
        assert!(resolved.contains("PASSWORD: ••••"));
        assert!(resolved.contains("MISSING: ${NOT_SET}"));
    }
}
