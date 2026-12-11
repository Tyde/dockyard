//! Generated docker-compose YAML with exact per-service line metadata.

use dockyard_core::{Health, HealthClass};

use crate::rng::Rng;
use crate::tree::status_text;

/// Metadata for the inline hint / gutter icon of one service.
#[derive(Debug, Clone, PartialEq)]
pub struct ServiceHint {
    pub name: String,
    /// 0-based line of `  name:`.
    pub line: usize,
    pub status_text: String,
    pub health_class: HealthClass,
}

/// One wavy underline (0-based line, 0-based columns, `end_col` exclusive, in chars).
#[derive(Debug, Clone, PartialEq)]
pub struct Underline {
    pub line: usize,
    pub start_col: usize,
    pub end_col: usize,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct ComposeDoc {
    pub text: String,
    pub hints: Vec<ServiceHint>,
    pub underline: Underline,
}

impl ComposeDoc {
    pub fn line_count(&self) -> usize {
        self.text.lines().count()
    }
}

/// Default service count: ~5,000 lines.
pub const DEFAULT_SERVICES: usize = 250;

pub fn compose_yaml(services: usize) -> String {
    compose_doc(services).text
}

/// Builds the document. `services` is clamped to at least 1.
pub fn compose_doc(services: usize) -> ComposeDoc {
    let n = services.max(1);
    let mut rng = Rng::new(0xC0DE_C0DE);
    let bases = [
        "api",
        "web",
        "worker",
        "billing",
        "auth",
        "search",
        "cart",
        "mailer",
        "gateway",
        "ledger",
        "inventory",
        "reports",
    ];
    let images = [
        "nginx:1.27-alpine",
        "ghcr.io/acme/app:2.14.3",
        "ghcr.io/acme/worker:2.14.3",
        "node:22-slim",
        "python:3.13-slim",
    ];
    let mem = ["128m", "256m", "512m", "1g"];
    let underline_svc = 3.min(n - 1);

    let mut lines: Vec<String> = vec!["services:".into()];
    let mut hints = Vec::with_capacity(n);
    let mut names = Vec::with_capacity(n);
    let mut underline = None;
    for i in 0..n {
        let name = match i {
            0 => "postgres".to_string(),
            1 => "redis".to_string(),
            _ => format!("{}-{i:03}", bases[i % bases.len()]),
        };
        let health = match rng.below(100) {
            0..=69 => Health::Healthy,
            70..=84 => Health::Running,
            85..=89 => Health::Restarting,
            90..=93 => Health::Exited {
                code: 137,
                oom: false,
            },
            94..=97 => Health::Degraded { ready: 1, want: 2 },
            _ => Health::Starting,
        };
        hints.push(ServiceHint {
            name: name.clone(),
            line: lines.len(),
            status_text: status_text(&health),
            health_class: health.class(),
        });
        lines.push(format!("  {name}:"));
        lines.push(format!("    image: {}", rng.pick(&images)));
        lines.push("    ports:".into());
        lines.push(format!("      - \"{}:8080\"", 8000 + i));
        lines.push("    environment:".into());
        lines.push("      - LOG_LEVEL=info".into());
        lines.push(format!("      - SERVICE_NAME={name}"));
        lines.push(format!(
            "      - DATABASE_URL=postgres://app:secret@postgres:5432/{}",
            name.replace('-', "_")
        ));
        lines.push("    depends_on:".into());
        lines.push("      - postgres".into());
        if i % 7 == 0 && i > 1 {
            lines.push("      - redis".into());
        }
        let m = if i == underline_svc {
            "64m"
        } else {
            rng.pick(&mem)
        };
        if i == underline_svc {
            let prefix = "    mem_limit: ";
            underline = Some(Underline {
                line: lines.len(),
                start_col: prefix.chars().count(),
                end_col: prefix.chars().count() + m.len(),
                message: "mem_limit 64m is below peak 212 MB".into(),
            });
        }
        lines.push(format!("    mem_limit: {m}"));
        lines.push("    healthcheck:".into());
        lines.push(
            "      test: [\"CMD\", \"curl\", \"-f\", \"http://localhost:8080/health\"]".into(),
        );
        lines.push("      interval: 30s".into());
        lines.push("      timeout: 5s".into());
        lines.push("      retries: 3".into());
        lines.push("    volumes:".into());
        lines.push(format!("      - {name}-data:/var/lib/app"));
        lines.push(String::new());
        names.push(name);
    }
    lines.push("volumes:".into());
    for name in &names {
        lines.push(format!("  {name}-data: {{}}"));
    }
    lines.push(String::new());
    lines.push("networks:".into());
    lines.push("  default:".into());
    lines.push("    name: dockyard-spike".into());
    let mut text = lines.join("\n");
    text.push('\n');
    ComposeDoc {
        text,
        hints,
        // Invariant: set when `i == underline_svc`, which always occurs (`underline_svc < n`).
        underline: underline.unwrap_or(Underline {
            line: 0,
            start_col: 0,
            end_col: 0,
            message: String::new(),
        }),
    }
}

/// One scripted edit: delete `delete` chars at (`line`, `col`), then insert `insert` there.
/// Positions refer to the document as it is when the edit is applied (0-based, in chars).
#[derive(Debug, Clone, PartialEq)]
pub struct Edit {
    pub line: usize,
    pub col: usize,
    pub delete: usize,
    pub insert: String,
}

/// Fixed typing script for the editor bench: types five new environment entries one char
/// at a time into service #100 (right before its `depends_on:`), with a typo fixed along
/// the way. About 140 edits; apply them in order, one per frame.
pub fn typing_script(doc: &ComposeDoc) -> Vec<Edit> {
    let svc = &doc.hints[doc.hints.len().saturating_sub(1).min(100)];
    let first_line = svc.line + 8; // the `depends_on:` line
    let mut edits = Vec::new();
    for (k, entry) in [
        "      - FEATURE_FLAGS=checkout,search",
        "      - SENTRY_DSN=https://abc@o1.ingest.sentry.io/42",
        "      - CACHE_TTL_SECONDS=300",
        "      - OTEL_EXPORTER=otlp",
        "      - MAX_WORKERS=16",
    ]
    .iter()
    .enumerate()
    {
        let line = first_line + k;
        let mut col = 0;
        for ch in entry.chars() {
            edits.push(Edit {
                line,
                col,
                delete: 0,
                insert: ch.to_string(),
            });
            col += 1;
        }
        if k == 2 {
            // typo: type an extra "x", then delete it again
            edits.push(Edit {
                line,
                col,
                delete: 0,
                insert: "x".into(),
            });
            edits.push(Edit {
                line,
                col,
                delete: 1,
                insert: String::new(),
            });
        }
        edits.push(Edit {
            line,
            col,
            delete: 0,
            insert: "\n".into(),
        });
    }
    edits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_count_near_5000() {
        let d = compose_doc(DEFAULT_SERVICES);
        let n = d.line_count();
        assert!((4500..=5500).contains(&n), "{n} lines");
        assert_eq!(d.hints.len(), DEFAULT_SERVICES);
        assert_eq!(compose_yaml(DEFAULT_SERVICES), d.text);
    }

    #[test]
    fn hint_lines_are_exact() {
        let d = compose_doc(DEFAULT_SERVICES);
        let lines: Vec<&str> = d.text.split('\n').collect();
        assert_eq!(lines[0], "services:");
        for h in &d.hints {
            assert_eq!(lines[h.line], format!("  {}:", h.name), "{}", h.name);
        }
        assert!(d.hints.windows(2).all(|w| w[0].line < w[1].line));
        assert!(d.hints.iter().any(|h| h.health_class == HealthClass::Error));
    }

    #[test]
    fn underline_is_exact() {
        let d = compose_doc(DEFAULT_SERVICES);
        let u = &d.underline;
        let line: Vec<&str> = d.text.split('\n').collect();
        let l = line[u.line];
        assert_eq!(l, "    mem_limit: 64m");
        let seg: String = l
            .chars()
            .skip(u.start_col)
            .take(u.end_col - u.start_col)
            .collect();
        assert_eq!(seg, "64m");
        assert_eq!(u.message, "mem_limit 64m is below peak 212 MB");
        assert_eq!(d.text.matches("mem_limit: 64m").count(), 1);
        // tiny docs still work
        assert_eq!(compose_doc(1).hints.len(), 1);
    }

    #[test]
    fn typing_script_applies_cleanly() {
        let d = compose_doc(DEFAULT_SERVICES);
        let edits = typing_script(&d);
        assert!(edits.len() > 100);
        let mut lines: Vec<String> = d.text.split('\n').map(str::to_string).collect();
        assert_eq!(lines[edits[0].line].trim(), "depends_on:");
        for e in &edits {
            let l = &mut lines[e.line];
            let mut chars: Vec<char> = l.chars().collect();
            assert!(e.col + e.delete <= chars.len(), "{e:?}");
            chars.drain(e.col..e.col + e.delete);
            let tail: String = chars.split_off(e.col).into_iter().collect();
            let head: String = chars.into_iter().collect();
            let joined = format!("{head}{}{tail}", e.insert);
            let mut parts = joined.split('\n').map(str::to_string);
            *l = parts.next().unwrap_or_default();
            let rest: Vec<String> = parts.collect();
            let at = e.line + 1;
            for (k, r) in rest.into_iter().enumerate() {
                lines.insert(at + k, r);
            }
        }
        let first = edits[0].line;
        assert_eq!(lines[first], "      - FEATURE_FLAGS=checkout,search");
        assert_eq!(lines[first + 2], "      - CACHE_TTL_SECONDS=300");
        assert_eq!(lines[first + 5].trim(), "depends_on:");
    }
}
