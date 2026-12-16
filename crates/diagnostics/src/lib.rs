//! Small, framework independent diagnostic helpers.

pub mod compose;
pub mod container;
pub mod drift;

pub use container::{
    Finding, FindingKind, RestartHistory, Severity, container_findings, exit_phrase,
    has_recent_oom, stale_image_finding, vulnerability_finding, worst,
};

const MIB: u64 = 1024 * 1024;

/// Warn when a Compose memory limit is lower than the observed peak.
///
/// The returned replacement is rounded up to a power of two MiB and retains
/// single or double quotes from the input scalar.
pub fn memory_limit(value: &str, peak_bytes: u64) -> Option<(String, String)> {
    let (limit_bytes, quote) = parse_limit(value)?;
    if limit_bytes >= peak_bytes || peak_bytes == 0 {
        return None;
    }
    let replacement = format_replacement(peak_bytes.div_ceil(MIB), quote)?;
    let peak_mib = peak_bytes as f64 / MIB as f64;
    let limit_mib = limit_bytes as f64 / MIB as f64;
    let warning = format!(
        "Memory limit {limit_mib:.1} MiB is below the observed peak of {peak_mib:.1} MiB.",
    );
    Some((warning, replacement))
}

/// Explain an OOM kill and suggest at least double the limit, or the observed
/// peak when that is larger, rounded up to a power of two MiB.
pub fn memory_limit_after_oom(value: &str, peak_bytes: Option<u64>) -> Option<(String, String)> {
    let (limit_bytes, quote) = parse_limit(value)?;
    let limit_mib = limit_bytes as f64 / MIB as f64;
    let doubled = limit_bytes.checked_mul(2)?.div_ceil(MIB);
    let needed = doubled.max(peak_bytes.map_or(0, |p| p.div_ceil(MIB)));
    let replacement = format_replacement(needed, quote)?;
    let mut message =
        format!("Docker reported an OOM kill with a memory limit of {limit_mib:.1} MiB.");
    if let Some(peak) = peak_bytes {
        message.push_str(&format!(
            " The observed peak was {:.1} MiB.",
            peak as f64 / MIB as f64
        ));
    }
    Some((message, replacement))
}

/// Bytes in a Compose memory limit scalar such as `64m` or `'1g'`.
pub fn memory_limit_bytes(value: &str) -> Option<u64> {
    parse_limit(value).map(|(bytes, _)| bytes)
}

/// Parse a limit scalar, returning bytes and the surrounding quote, if any.
fn parse_limit(value: &str) -> Option<(u64, Option<char>)> {
    let trimmed = value.trim();
    let (scalar, quote) = if trimmed.len() >= 2 {
        let first = trimmed.as_bytes()[0] as char;
        let last = trimmed.as_bytes()[trimmed.len() - 1] as char;
        if (first == '\'' || first == '"') && first == last {
            (&trimmed[1..trimmed.len() - 1], Some(first))
        } else {
            (trimmed, None)
        }
    } else {
        (trimmed, None)
    };
    Some((parse_bytes(scalar)?, quote))
}

fn format_replacement(mib_needed: u64, quote: Option<char>) -> Option<String> {
    let replacement = format!("{}m", mib_needed.checked_next_power_of_two()?);
    Some(match quote {
        Some(q) => format!("{q}{replacement}{q}"),
        None => replacement,
    })
}

fn parse_bytes(value: &str) -> Option<u64> {
    let value = value.trim();
    let split = value
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(value.len());
    if split == 0 {
        return None;
    }
    let number = value[..split].parse::<u64>().ok()?;
    if number == 0 {
        return None;
    }
    let suffix = value[split..].trim().to_ascii_lowercase();
    let multiplier = match suffix.as_str() {
        "" | "b" => 1,
        "k" | "kb" => 1024,
        "m" | "mb" => MIB,
        "g" | "gb" => 1024 * MIB,
        _ => return None,
    };
    number.checked_mul(multiplier)
}

#[cfg(test)]
mod tests {
    use super::{memory_limit, memory_limit_after_oom};

    #[test]
    fn suggests_next_power_of_two_mib() {
        let (warning, replacement) = memory_limit("128m", 212 * 1024 * 1024).unwrap();
        assert_eq!(replacement, "256m");
        assert!(warning.contains("128.0 MiB"));
        assert!(warning.contains("212.0 MiB"));
    }

    #[test]
    fn supports_units_and_preserves_quote_style() {
        assert_eq!(
            memory_limit("'128MB'", 129 * 1024 * 1024).unwrap().1,
            "'256m'"
        );
        assert_eq!(
            memory_limit("\"128kb\"", 129 * 1024 * 1024).unwrap().1,
            "\"256m\""
        );
        assert_eq!(memory_limit("128", 129 * 1024 * 1024).unwrap().1, "256m");
    }

    #[test]
    fn ignores_sufficient_invalid_zero_and_overflowing_values() {
        assert_eq!(memory_limit("1g", 512 * 1024 * 1024), None);
        assert_eq!(memory_limit("0m", 1), None);
        assert_eq!(memory_limit("nope", 1), None);
        assert_eq!(memory_limit("18446744073709551615g", 1), None);
        assert_eq!(memory_limit("1m", 0), None);
    }

    #[test]
    fn oom_doubles_limit_or_uses_larger_peak() {
        let (message, replacement) =
            memory_limit_after_oom("64m", Some(212 * 1024 * 1024)).unwrap();
        assert_eq!(replacement, "256m");
        assert_eq!(
            message,
            "Docker reported an OOM kill with a memory limit of 64.0 MiB. The observed peak was 212.0 MiB."
        );
        let (message, replacement) = memory_limit_after_oom("64m", Some(70 * 1024 * 1024)).unwrap();
        assert_eq!(replacement, "128m");
        assert!(message.contains("70.0 MiB"));
        assert_eq!(memory_limit_after_oom("100m", None).unwrap().1, "256m");
        assert!(
            !memory_limit_after_oom("64m", None)
                .unwrap()
                .0
                .contains("peak")
        );
    }

    #[test]
    fn oom_preserves_quotes_and_units() {
        assert_eq!(memory_limit_after_oom("'1g'", None).unwrap().1, "'2048m'");
        assert_eq!(
            memory_limit_after_oom("\"512kb\"", None).unwrap().1,
            "\"1m\""
        );
    }

    #[test]
    fn oom_ignores_unparsable() {
        assert_eq!(memory_limit_after_oom("nope", Some(1)), None);
        assert_eq!(memory_limit_after_oom("0m", None), None);
    }
}
