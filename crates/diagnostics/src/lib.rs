//! Small, framework independent diagnostic helpers.

pub mod container;

pub use container::{Finding, FindingKind, RestartHistory, Severity, container_findings, worst};

const MIB: u64 = 1024 * 1024;

/// Warn when a Compose memory limit is lower than the observed peak.
///
/// The returned replacement is rounded up to a power of two MiB and retains
/// single or double quotes from the input scalar.
pub fn memory_limit(value: &str, peak_bytes: u64) -> Option<(String, String)> {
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

    let limit_bytes = parse_bytes(scalar)?;
    if limit_bytes >= peak_bytes || peak_bytes == 0 {
        return None;
    }

    let mib_needed = peak_bytes.checked_add(MIB - 1)? / MIB;
    let suggested_mib = mib_needed.checked_next_power_of_two()?;
    let replacement = format!("{suggested_mib}m");
    let replacement = match quote {
        Some(q) => format!("{q}{replacement}{q}"),
        None => replacement,
    };
    let peak_mib = peak_bytes as f64 / MIB as f64;
    let limit_mib = limit_bytes as f64 / MIB as f64;
    let warning = format!(
        "Memory limit {limit_mib:.1} MiB is below the observed peak of {peak_mib:.1} MiB.",
    );
    Some((warning, replacement))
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
    use super::memory_limit;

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
}
