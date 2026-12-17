//! Prepare narrowly scoped Compose changes for review.
use dockyard_editor::{Language, Syntax};

fn valid_yaml(source: &str) -> bool {
    let mut syntax = Syntax::new(Language::Yaml);
    syntax.highlight(source);
    !syntax.has_error()
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}
fn field(line: &str) -> Option<&str> {
    let (key, _) = line.trim_start().split_once(':')?;
    (!key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'))
    .then_some(key)
}

pub fn prepare(service: &str, original: &str, proposal: &str) -> Result<String, String> {
    if !valid_yaml(original) || !valid_yaml(proposal) {
        return Err("Invalid YAML".into());
    }
    let orig: Vec<&str> = original.lines().collect();
    let head = orig
        .iter()
        .position(|line| field(line) == Some(service))
        .ok_or("Service definition not found")?;
    let base = indent(orig[head]);
    let body_indent = orig
        .iter()
        .skip(head + 1)
        .find(|line| field(line).is_some() && indent(line) > base)
        .map(|line| indent(line))
        .unwrap_or(base + 2);
    let proposed: Vec<&str> = proposal.lines().collect();
    let service_head = proposed
        .iter()
        .position(|line| field(line) == Some(service));
    let start = service_head.map_or(0, |i| i + 1);
    let proposal_base = service_head.map(|i| indent(proposed[i]));
    let pindent = proposed
        .iter()
        .skip(start)
        .find(|line| field(line).is_some() && proposal_base.is_none_or(|n| indent(line) > n))
        .map(|line| indent(line))
        .ok_or("No proposed fields")?;
    let mut edits = Vec::new();
    let mut i = start;
    while i < proposed.len() {
        let line = proposed[i];
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            i += 1;
            continue;
        }
        if proposal_base.is_some_and(|n| indent(line) <= n) {
            break;
        }
        if indent(line) != pindent {
            return Err("Unsupported proposal structure".into());
        }
        let key = field(line).ok_or("Unsupported proposal field")?;
        let mut end = i + 1;
        while end < proposed.len()
            && (proposed[end].trim().is_empty() || indent(proposed[end]) > pindent)
        {
            end += 1;
        }
        if matches!(key, "healthcheck" | "mem_limit" | "restart") {
            let block = proposed[i..end]
                .iter()
                .map(|line| {
                    if line.trim().is_empty() {
                        String::new()
                    } else {
                        format!("{}{}", " ".repeat(body_indent), &line[pindent..])
                    }
                })
                .collect::<Vec<_>>();
            edits.push((key.to_owned(), block));
        }
        i = end;
    }
    if edits.is_empty() {
        return Err("No supported changes found".into());
    }
    let mut result: Vec<String> = orig.iter().map(|s| (*s).into()).collect();
    for (key, replacement) in edits {
        let existing = result
            .iter()
            .enumerate()
            .skip(head + 1)
            .find(|(_, line)| indent(line) == body_indent && field(line) == Some(key.as_str()))
            .map(|(i, _)| i);
        if let Some(pos) = existing {
            let mut end = pos + 1;
            while end < result.len()
                && (result[end].trim().is_empty() || indent(&result[end]) > body_indent)
            {
                end += 1;
            }
            if result[pos..end].iter().any(|line| line.contains('#')) {
                return Err("Cannot safely replace a field containing comments".into());
            }
            result.splice(pos..end, replacement);
        } else {
            result.extend(replacement);
        }
    }
    let mut output = result.join("\n");
    if original.ends_with('\n') {
        output.push('\n');
    }
    if !valid_yaml(&output) {
        return Err("Proposed change is invalid YAML".into());
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::prepare;
    #[test]
    fn preserves_unrelated_fields() {
        let before = "  redis:\n    image: redis:7\n    mem_limit: 64m\n";
        let after = prepare(
            "redis",
            before,
            "mem_limit: 256m\nrestart: unless-stopped\n",
        )
        .unwrap();
        assert!(after.contains("image: redis:7"));
        assert!(after.contains("mem_limit: 256m"));
        assert!(after.contains("restart: unless-stopped"));
    }
    #[test]
    fn refuses_to_remove_comments() {
        assert!(
            prepare(
                "redis",
                "redis:\n  mem_limit: 64m # important\n",
                "mem_limit: 256m\n"
            )
            .is_err()
        );
    }
}
