//! Pure diagnostic rules for container snapshots.

use std::collections::HashMap;

use dockyard_core::{
    ContainerScanReport, Health, LifecycleEvent, LifecycleKind, ResourceId, ResourceKind,
    ResourceSnapshot, StatsSample,
};
use jiff::{SignedDuration, Timestamp};
use serde_json::Value;

const MIB: f64 = 1024.0 * 1024.0;
const HISTORY_CAP: usize = 32;
const HISTORY_SPAN: SignedDuration = SignedDuration::from_mins(30);
const LOOP_WINDOW: SignedDuration = SignedDuration::from_mins(10);
const PRESSURE_WINDOW: SignedDuration = SignedDuration::from_secs(30);
/// Exits older than this are downgraded one severity step.
const RECENT_EXIT: SignedDuration = SignedDuration::from_hours(24);

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

fn plural(n: i64, unit: &str) -> String {
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

/// Readable phrase for when an event happened, relative to `now`.
fn relative_phrase(prefix: &str, at: Timestamp, now: Timestamp) -> String {
    let age = now.duration_since(at);
    let secs = age.as_secs();
    if secs < 60 {
        format!("{prefix} just now")
    } else if secs < 3600 {
        format!("{prefix} {}", plural(secs / 60, "minute"))
    } else if secs < 86_400 {
        format!("{prefix} {}", plural(secs / 3600, "hour"))
    } else if secs < 30 * 86_400 {
        format!("{prefix} {}", plural(secs / 86_400, "day"))
    } else {
        let date = jiff::tz::Offset::UTC.to_datetime(at).date();
        format!(
            "{prefix} on {} {} {}",
            date.day(),
            MONTHS[date.month() as usize - 1],
            date.year()
        )
    }
}

/// Readable phrase for when a container exited, relative to `now`.
/// Returns `None` when `finished_at` is not a valid RFC 3339 timestamp.
pub fn exit_phrase(finished_at: &str, now: Timestamp) -> Option<String> {
    let at: Timestamp = finished_at.parse().ok()?;
    Some(relative_phrase("Exited", at, now))
}

/// True when the container exited more than 24 hours before `now`.
fn exited_long_ago(finished_at: Option<&str>, now: Timestamp) -> bool {
    finished_at
        .and_then(|f| f.parse::<Timestamp>().ok())
        .is_some_and(|at| now.duration_since(at) > RECENT_EXIT)
}

fn downgrade(severity: Severity, old: bool) -> Severity {
    match (severity, old) {
        (Severity::Error, true) => Severity::Warning,
        (Severity::Warning, true) => Severity::Info,
        (s, _) => s,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Severity {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FindingKind {
    OomKilled,
    KilledBySignal,
    ExitedWithError,
    RestartLoop,
    GaveUpRestarting,
    MemoryPressure,
    Unhealthy,
    StaleImage,
    Vulnerabilities,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Finding {
    pub kind: FindingKind,
    pub severity: Severity,
    /// Tree status text, about 16 characters at most.
    pub short: String,
    /// One sentence for the inspector card.
    pub title: String,
    pub evidence: Vec<String>,
    pub suggestion: Option<String>,
}

/// Restart counts observed over time, per container.
#[derive(Debug, Default)]
pub struct RestartHistory {
    seen: HashMap<ResourceId, Vec<(Timestamp, u64)>>,
}

impl RestartHistory {
    pub fn observe(&mut self, id: &ResourceId, restart_count: u64, at: Timestamp) {
        let list = self.seen.entry(id.clone()).or_default();
        if let Some(&(_, last)) = list.last() {
            if restart_count < last {
                list.clear();
            } else if restart_count == last {
                return;
            }
        }
        list.push((at, restart_count));
        let newest = list.iter().map(|(t, _)| *t).max().unwrap_or(at);
        list.retain(|(t, _)| newest.duration_since(*t) <= HISTORY_SPAN);
        if list.len() > HISTORY_CAP {
            let excess = list.len() - HISTORY_CAP;
            list.drain(..excess);
        }
    }

    pub fn restarts_within(&self, id: &ResourceId, window: SignedDuration, now: Timestamp) -> u64 {
        let Some(list) = self.seen.get(id) else {
            return 0;
        };
        let Some(&(_, latest)) = list.last() else {
            return 0;
        };
        let Some(cutoff) = now.checked_sub(window).ok() else {
            return 0;
        };
        let base = list
            .iter()
            .rev()
            .find(|(t, _)| *t <= cutoff)
            .or_else(|| list.first())
            .map(|&(_, c)| c)
            .unwrap_or(latest);
        latest.saturating_sub(base)
    }

    pub fn forget(&mut self, id: &ResourceId) {
        self.seen.remove(id);
    }
}

fn mib(bytes: u64) -> String {
    format!("{:.1} MiB", bytes as f64 / MIB)
}

fn get_u64(d: &Value, key: &str) -> Option<u64> {
    d.get(key).and_then(Value::as_u64)
}

fn get_str<'a>(d: &'a Value, key: &str) -> Option<&'a str> {
    d.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// True when the snapshot reports an OOM kill or a container `oom` lifecycle event
/// occurred at or after the container's current `started_at`.
pub fn has_recent_oom(snapshot: &ResourceSnapshot, events: &[LifecycleEvent]) -> bool {
    let snapshot_oom = matches!(snapshot.health, Health::Exited { oom: true, .. })
        || snapshot.detail.get("oom_killed").and_then(Value::as_bool) == Some(true);
    if snapshot_oom {
        return true;
    }
    let started_at =
        get_str(&snapshot.detail, "started_at").and_then(|s| s.parse::<Timestamp>().ok());
    events
        .iter()
        .any(|e| e.kind == LifecycleKind::Oom && started_at.is_none_or(|start| e.at >= start))
}

fn recent_crash_restarts(
    events: &[LifecycleEvent],
    window: SignedDuration,
    now: Timestamp,
) -> (u64, Option<i64>, bool) {
    let Ok(cutoff) = now.checked_sub(window) else {
        return (0, None, false);
    };
    let pair_window = SignedDuration::from_secs(2);
    let in_window: Vec<&LifecycleEvent> = events.iter().filter(|e| e.at >= cutoff).collect();
    let die_times: Vec<Timestamp> = in_window
        .iter()
        .filter(|e| e.kind == LifecycleKind::Die)
        .map(|e| e.at)
        .collect();
    let mut non_clean_dies = 0u64;
    let mut last_die: Option<(Timestamp, i64)> = None;
    let mut unpaired_restarts = 0u64;
    let mut latest_oom: Option<Timestamp> = None;
    for ev in in_window {
        match ev.kind {
            LifecycleKind::Die => {
                if !matches!(ev.exit_code, Some(0 | 143)) {
                    non_clean_dies += 1;
                    if let Some(code) = ev.exit_code
                        && last_die.is_none_or(|(t, _)| ev.at >= t)
                    {
                        last_die = Some((ev.at, code));
                    }
                }
            }
            LifecycleKind::Restart => {
                let paired = die_times
                    .iter()
                    .any(|&die_at| ev.at.duration_since(die_at).abs() <= pair_window);
                if !paired {
                    unpaired_restarts += 1;
                }
            }
            LifecycleKind::Oom => {
                if latest_oom.is_none_or(|t| ev.at > t) {
                    latest_oom = Some(ev.at);
                }
            }
            LifecycleKind::Unknown => {}
        }
    }
    let had_oom = latest_oom.is_some_and(|oom_at| {
        last_die.is_none_or(|(die_at, code)| {
            code == 137 && die_at.duration_since(oom_at).abs() <= pair_window || oom_at > die_at
        })
    });
    (
        non_clean_dies + unpaired_restarts,
        last_die.map(|(_, c)| c),
        had_oom,
    )
}

/// Findings for one container, most severe first, otherwise in rule order.
pub fn container_findings(
    snapshot: &ResourceSnapshot,
    stats: &[StatsSample],
    events: &[LifecycleEvent],
    history: &RestartHistory,
    now: Timestamp,
) -> Vec<Finding> {
    if snapshot.id.kind != ResourceKind::Container {
        return Vec::new();
    }
    let d = &snapshot.detail;
    let exited = match snapshot.health {
        Health::Exited { code, oom } => Some((code, oom)),
        _ => None,
    };
    let exit_code: Option<i64> = exited
        .map(|(c, _)| c)
        .or_else(|| d.get("exit_code").and_then(Value::as_i64));
    let snapshot_oom = d.get("oom_killed").and_then(Value::as_bool) == Some(true)
        || matches!(exited, Some((_, true)));
    let started_at = get_str(d, "started_at").and_then(|s| s.parse::<Timestamp>().ok());
    let oom_events: Vec<&LifecycleEvent> = events
        .iter()
        .filter(|e| e.kind == LifecycleKind::Oom && started_at.is_none_or(|start| e.at >= start))
        .collect();
    let oom = snapshot_oom || !oom_events.is_empty();
    let limit = get_u64(d, "mem_limit_bytes").filter(|l| *l > 0);
    let restart_count = get_u64(d, "restart_count");
    let policy = get_str(d, "restart");
    let finished_at = get_str(d, "finished_at");
    let old_exit = exited.is_some() && exited_long_ago(finished_at, now);
    let mut out = Vec::new();

    // 1. OOM (container exit or child-process OOM kill since container start)
    if snapshot_oom {
        let mut ev = Vec::new();
        if let Some(c) = exit_code {
            ev.push(format!("Exit code {c}"));
        }
        match limit {
            Some(l) => ev.push(format!("Memory limit {}", mib(l))),
            None => {
                ev.push("No memory limit is configured, so the host ran out of memory.".to_string())
            }
        }
        if let Some(peak) = stats.iter().map(|s| s.mem_bytes).max() {
            ev.push(format!("Peak working set {}", mib(peak)));
        }
        if oom_events.len() > 1 {
            ev.push(format!("{} OOM events recorded", oom_events.len()));
        } else if finished_at.is_none()
            && let Some(last) = oom_events.iter().map(|e| e.at).max()
        {
            ev.push(relative_phrase("OOM kill", last, now));
        }
        out.push(Finding {
            kind: FindingKind::OomKilled,
            severity: downgrade(Severity::Error, old_exit),
            short: "OOM killed".into(),
            title: "The kernel OOM killer stopped this container.".into(),
            evidence: ev,
            suggestion: Some(
                if limit.is_some() {
                    "Raise the memory limit above the observed peak."
                } else {
                    "Set a memory limit or reduce memory use on the host."
                }
                .into(),
            ),
        });
    } else if !oom_events.is_empty() {
        let last = oom_events.iter().map(|e| e.at).max().unwrap();
        let old_oom = now.duration_since(last) > RECENT_EXIT;
        let mut ev = vec![relative_phrase("Last OOM kill", last, now)];
        match limit {
            Some(l) => ev.push(format!("Memory limit {}", mib(l))),
            None => {
                ev.push("No memory limit is configured, so the host ran out of memory.".to_string())
            }
        }
        if let Some(peak) = stats.iter().map(|s| s.mem_bytes).max() {
            ev.push(format!("Peak working set {}", mib(peak)));
        }
        let count = oom_events.len();
        out.push(Finding {
            kind: FindingKind::OomKilled,
            severity: downgrade(Severity::Error, old_oom),
            short: if count > 1 {
                format!("OOM ×{count}")
            } else {
                "process OOM".into()
            },
            title: if count > 1 {
                format!("The kernel OOM killer stopped {count} processes inside this container.")
            } else {
                "The kernel OOM killer stopped a process inside this container.".into()
            },
            evidence: ev,
            suggestion: Some(
                if limit.is_some() {
                    "Raise the memory limit above the observed peak."
                } else {
                    "Set a memory limit or reduce memory use on the host."
                }
                .into(),
            ),
        });
    }

    // 5 (computed early, it suppresses the loop and the generic exit).
    let gave_up = match (exited, restart_count, get_u64(d, "restart_max_retries")) {
        (Some((code, _)), Some(count), Some(max)) => {
            code != 0 && policy == Some("on-failure") && count >= max
        }
        _ => false,
    };

    // 4. Restart loop
    let (event_restarts, event_exit_code, event_oom) =
        recent_crash_restarts(events, LOOP_WINDOW, now);
    let by_events = event_restarts >= 3;
    let windowed = history.restarts_within(&snapshot.id, LOOP_WINDOW, now);
    let by_history = windowed >= 3;
    let by_state = matches!(snapshot.health, Health::Restarting) && restart_count >= Some(3);
    let looping = (by_events || by_history || by_state) && !gave_up;
    if looping {
        let n = if by_events {
            restart_count.unwrap_or(event_restarts).max(event_restarts)
        } else {
            restart_count.unwrap_or(windowed)
        };
        let mut ev = Vec::new();
        if by_events {
            ev.push(format!("{event_restarts} restarts in the last 10 minutes"));
        } else if by_history {
            ev.push(format!("{windowed} restarts in the last 10 minutes"));
        }
        if let Some(p) = policy {
            ev.push(format!("Restart policy: {p}"));
        }
        if let Some(c) = event_exit_code.or(exit_code).filter(|c| *c != 0) {
            ev.push(format!("Last exit code: {c}"));
        }
        if snapshot_oom || event_oom {
            ev.push("Last exit was an OOM kill.".into());
        }
        out.push(Finding {
            kind: FindingKind::RestartLoop,
            severity: Severity::Error,
            short: format!("restarting ×{n}"),
            title: "The container keeps restarting.".into(),
            evidence: ev,
            suggestion: Some("Check the logs before the last exit.".into()),
        });
    }

    if gave_up {
        let n = restart_count.unwrap_or(0);
        out.push(Finding {
            kind: FindingKind::GaveUpRestarting,
            severity: Severity::Error,
            short: "gave up".into(),
            title: format!("Docker stopped retrying after {n} restarts."),
            evidence: vec![
                "Restart policy: on-failure".into(),
                format!(
                    "Maximum retries: {}",
                    get_u64(d, "restart_max_retries").unwrap_or(0)
                ),
            ],
            suggestion: Some("Check the logs before the last exit.".into()),
        });
    }

    // 2 and 3
    if let Some((code, _)) = exited.filter(|_| !oom) {
        if code == 137 {
            out.push(Finding {
                kind: FindingKind::KilledBySignal,
                severity: downgrade(Severity::Warning, old_exit),
                short: "killed (137)".into(),
                title: "The container received SIGKILL.".into(),
                evidence: vec![
                    "Docker did not report an OOM kill. A stop timeout or docker kill also exits with 137."
                        .into(),
                ],
                suggestion: None,
            });
        } else if !matches!(code, 0 | 143) && !looping && !gave_up {
            let mut ev = Vec::new();
            if let Some(e) = get_str(d, "state_error") {
                ev.push(format!("Docker reported: {e}"));
            }
            if let Some(phrase) = finished_at.and_then(|f| exit_phrase(f, now)) {
                ev.push(phrase);
            }
            out.push(Finding {
                kind: FindingKind::ExitedWithError,
                severity: downgrade(Severity::Error, old_exit),
                short: format!("exited {code}"),
                title: format!("The main process exited with code {code}."),
                evidence: ev,
                suggestion: Some("Check the logs before the last exit.".into()),
            });
        }
    }

    // 6. Memory pressure
    let running = !matches!(
        snapshot.health,
        Health::Exited { .. } | Health::Completed | Health::Unknown
    ) && d.get("running").and_then(Value::as_bool) != Some(false);
    if let (Some(limit), true) = (limit, running)
        && let Some(cutoff) = now.checked_sub(PRESSURE_WINDOW).ok()
    {
        let recent: Vec<&StatsSample> = stats.iter().filter(|s| s.at >= cutoff).collect();
        let threshold = limit as f64 * 0.9;
        if recent.len() >= 5 && recent.iter().all(|s| s.mem_bytes as f64 >= threshold) {
            let latest = recent.iter().max_by_key(|s| s.at).copied().unwrap();
            let peak = recent.iter().map(|s| s.mem_bytes).max().unwrap_or(0);
            let pct = (latest.mem_bytes as f64 / limit as f64 * 100.0).round() as u64;
            out.push(Finding {
                kind: FindingKind::MemoryPressure,
                severity: Severity::Warning,
                short: format!("memory {pct}%"),
                title: "Memory use is close to the configured limit.".into(),
                evidence: vec![
                    format!("Working set {} of {}", mib(latest.mem_bytes), mib(limit)),
                    format!("Peak {}", mib(peak)),
                ],
                suggestion: Some(
                    "Raise the limit or reduce memory use before the OOM killer stops it.".into(),
                ),
            });
        }
    }

    // 7. Unhealthy
    if get_str(d, "health_status") == Some("unhealthy") {
        let mut ev = Vec::new();
        if let Some(n) = get_u64(d, "health_failing_streak") {
            ev.push(format!("Failed {n} times in a row"));
        }
        if let Some(o) = get_str(d, "health_last_output")
            && let Some(line) = o.lines().map(str::trim).find(|l| !l.is_empty())
        {
            let line: String = line.chars().take(200).collect();
            ev.push(format!("Last output: {line}"));
        }
        out.push(Finding {
            kind: FindingKind::Unhealthy,
            severity: Severity::Warning,
            short: "unhealthy".into(),
            title: "The health check is failing.".into(),
            evidence: ev,
            suggestion: None,
        });
    }

    out.sort_by_key(|f| std::cmp::Reverse(f.severity));
    out
}

/// The most severe finding; the first one when severities tie.
pub fn worst(findings: &[Finding]) -> Option<&Finding> {
    let mut best: Option<&Finding> = None;
    for f in findings {
        if best.is_none_or(|b| f.severity > b.severity) {
            best = Some(f);
        }
    }
    best
}

/// Detect when a running container uses an older image digest than the local
/// `ResourceKind::Image` currently holding its tag.
pub fn stale_image_finding(
    container: &ResourceSnapshot,
    images: &[ResourceSnapshot],
) -> Option<Finding> {
    if container.id.kind != ResourceKind::Container || !crate::drift::is_running(container) {
        return None;
    }
    let image_ref = get_str(&container.detail, "image")?;
    if image_ref.starts_with("sha256:") || image_ref.contains('@') {
        return None;
    }
    let container_digest = get_str(&container.detail, "image_digest")?;
    if !container_digest.starts_with("sha256:") {
        return None;
    }
    let want_tag = crate::drift::normalize_image(image_ref);
    let matching: Vec<&ResourceSnapshot> = images
        .iter()
        .filter(|img| img.id.kind == ResourceKind::Image && image_holds_tag(img, &want_tag))
        .collect();
    let first = matching.first()?;
    if matching
        .iter()
        .any(|img| digests_match(&img.id.key, container_digest))
    {
        return None;
    }
    Some(Finding {
        kind: FindingKind::StaleImage,
        severity: Severity::Warning,
        short: "stale image".into(),
        title: "Running container uses an older image than the current local tag.".into(),
        evidence: vec![format!(
            "Tag {image_ref} now points to {}, while this container runs {}.",
            short_digest(&first.id.key),
            short_digest(container_digest)
        )],
        suggestion: Some("Recreate the container to pick up the updated image.".into()),
    })
}

fn image_holds_tag(image: &ResourceSnapshot, normalized_want: &str) -> bool {
    let repo_tags: Vec<&str> = image
        .detail
        .get("repo_tags")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .filter(|t| !t.is_empty() && *t != "<none>:<none>")
                .collect()
        })
        .unwrap_or_default();
    if !repo_tags.is_empty() {
        return repo_tags
            .into_iter()
            .any(|t| crate::drift::normalize_image(t) == normalized_want);
    }
    if let Some(tag) = get_str(&image.detail, "tag")
        && tag != "<none>:<none>"
        && crate::drift::normalize_image(tag) == normalized_want
    {
        return true;
    }
    !image.name.is_empty()
        && image.name != "<none>:<none>"
        && crate::drift::normalize_image(&image.name) == normalized_want
}

fn digests_match(a: &str, b: &str) -> bool {
    let Some(a) = a.strip_prefix("sha256:").map(str::to_ascii_lowercase) else {
        return false;
    };
    let Some(b) = b.strip_prefix("sha256:").map(str::to_ascii_lowercase) else {
        return false;
    };
    if a == b {
        return true;
    }
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    short.len() >= 12 && long.starts_with(&short)
}

fn short_digest(digest: &str) -> String {
    let hex = digest.strip_prefix("sha256:").unwrap_or(digest);
    let prefix: String = hex.chars().take(12).collect();
    if digest.starts_with("sha256:") {
        format!("sha256:{prefix}")
    } else {
        prefix
    }
}

/// Summarize container vulnerability scan findings as a diagnostic card/problem row.
pub fn vulnerability_finding(report: &ContainerScanReport) -> Option<Finding> {
    if report.vulnerabilities.is_empty() {
        return None;
    }
    let counts = report.counts();
    let severity = if counts.critical > 0 || counts.high > 0 {
        Severity::Error
    } else if counts.medium > 0 {
        Severity::Warning
    } else {
        Severity::Info
    };

    let short = match (counts.critical, counts.high, counts.medium, counts.low) {
        (c, h, _, _) if c > 0 && h > 0 => format!("{c} crit, {h} high"),
        (c, _, _, _) if c > 0 => format!("{c} crit CVE{}", if c == 1 { "" } else { "s" }),
        (_, h, _, _) if h > 0 => format!("{h} high CVE{}", if h == 1 { "" } else { "s" }),
        (_, _, m, _) if m > 0 => format!("{m} med CVE{}", if m == 1 { "" } else { "s" }),
        (_, _, _, l) if l > 0 => format!("{l} low CVE{}", if l == 1 { "" } else { "s" }),
        _ => format!(
            "{} CVE{}",
            counts.total(),
            if counts.total() == 1 { "" } else { "s" }
        ),
    };

    let total = counts.total();
    let fixable = report.fixable_count();
    let title = format!(
        "{total} known vulnerabilit{} found in {} ({fixable} fixable).",
        if total == 1 { "y" } else { "ies" },
        report.image_ref
    );

    let mut evidence: Vec<String> = report
        .vulnerabilities
        .iter()
        .take(3)
        .map(|v| match &v.fixed_version {
            Some(fixed) => format!(
                "{} ({} {} -> {fixed})",
                v.id, v.package, v.installed_version
            ),
            None => format!("{} ({} {})", v.id, v.package, v.installed_version),
        })
        .collect();
    evidence.push(format!("Source: {}", report.source.label()));

    let suggestion = report
        .update
        .as_ref()
        .map(|u| format!("Update image to {}.", u.suggested_ref))
        .or_else(|| {
            (fixable > 0)
                .then(|| "Update or rebuild the container image to pick up upstream fixes.".into())
        });

    Some(Finding {
        kind: FindingKind::Vulnerabilities,
        severity,
        short,
        title,
        evidence,
        suggestion,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::Backend;
    use dockyard_core::{BackendId, EventSink, FakeBackend, FakeOptions, Store, StoreConfig, pump};
    use serde_json::json;
    use std::{sync::Arc, time::Duration};
    use tokio::sync::mpsc;

    const MB: u64 = 1024 * 1024;

    fn backend() -> BackendId {
        BackendId("docker:local".into())
    }

    fn cid(key: &str) -> ResourceId {
        ResourceId::new(&backend(), ResourceKind::Container, key)
    }

    fn snap(health: Health, detail: Value) -> ResourceSnapshot {
        ResourceSnapshot {
            id: cid("c1"),
            parent: None,
            name: "c1".into(),
            health,
            labels: Default::default(),
            detail,
        }
    }

    fn t(secs: i64) -> Timestamp {
        Timestamp::from_second(1_800_000_000 + secs).unwrap()
    }

    fn sample(at: Timestamp, mem: u64) -> StatsSample {
        StatsSample {
            at,
            cpu_percent: 0.0,
            mem_bytes: mem,
            mem_limit_bytes: Some(64 * 1024 * MB),
            net_rx_bytes: 0,
            net_tx_bytes: 0,
        }
    }

    fn run(s: &ResourceSnapshot, st: &[StatsSample]) -> Vec<Finding> {
        container_findings(s, st, &[], &RestartHistory::default(), t(0))
    }

    fn kinds(f: &[Finding]) -> Vec<FindingKind> {
        f.iter().map(|f| f.kind).collect()
    }

    #[test]
    fn non_container_is_empty() {
        let mut s = snap(
            Health::Exited {
                code: 1,
                oom: false,
            },
            json!({}),
        );
        s.id.kind = ResourceKind::Image;
        assert!(run(&s, &[]).is_empty());
    }

    #[test]
    fn oom_with_limit_and_peak() {
        let s = snap(
            Health::Exited {
                code: 137,
                oom: true,
            },
            json!({"mem_limit_bytes": 64 * MB}),
        );
        let f = run(&s, &[sample(t(0), 10 * MB), sample(t(1), 212 * MB)]);
        assert_eq!(kinds(&f), vec![FindingKind::OomKilled]);
        assert_eq!(f[0].short, "OOM killed");
        assert!(f[0].evidence.contains(&"Exit code 137".to_string()));
        assert!(f[0].evidence.contains(&"Memory limit 64.0 MiB".to_string()));
        assert!(
            f[0].evidence
                .contains(&"Peak working set 212.0 MiB".to_string())
        );
        assert_eq!(
            f[0].suggestion.as_deref(),
            Some("Raise the memory limit above the observed peak.")
        );
    }

    #[test]
    fn oom_from_detail_without_limit() {
        let s = snap(Health::Running, json!({"oom_killed": true}));
        let f = run(&s, &[]);
        assert_eq!(kinds(&f), vec![FindingKind::OomKilled]);
        assert!(f[0].evidence[0].starts_with("No memory limit"));
        assert!(
            f[0].suggestion
                .as_deref()
                .unwrap()
                .starts_with("Set a memory limit")
        );
    }

    #[test]
    fn exit_137_without_oom_is_signal() {
        let s = snap(
            Health::Exited {
                code: 137,
                oom: false,
            },
            json!({}),
        );
        let f = run(&s, &[]);
        assert_eq!(kinds(&f), vec![FindingKind::KilledBySignal]);
        assert_eq!(f[0].severity, Severity::Warning);
        assert_eq!(f[0].short, "killed (137)");
    }

    #[test]
    fn exit_0_and_143_are_quiet() {
        for code in [0, 143] {
            let s = snap(Health::Exited { code, oom: false }, json!({}));
            assert!(run(&s, &[]).is_empty());
        }
    }

    #[test]
    fn exit_error() {
        let s = snap(
            Health::Exited {
                code: 2,
                oom: false,
            },
            json!({"state_error": "boom", "finished_at": "2026-12-10T23:15:54Z"}),
        );
        let f = run(&s, &[]);
        assert_eq!(kinds(&f), vec![FindingKind::ExitedWithError]);
        assert_eq!(f[0].short, "exited 2");
        assert_eq!(f[0].title, "The main process exited with code 2.");
        assert_eq!(f[0].evidence.len(), 2);
    }

    fn exited_at(code: i64, oom: bool, finished: &str) -> ResourceSnapshot {
        snap(
            Health::Exited { code, oom },
            json!({"finished_at": finished}),
        )
    }

    #[test]
    fn old_exits_are_downgraded_after_24_hours() {
        let at = |secs: i64| t(secs).to_string();
        let h = 3600;
        let err = run(&exited_at(1, false, &at(-23 * h)), &[]);
        assert_eq!(err[0].severity, Severity::Error);
        let err = run(&exited_at(1, false, &at(-25 * h)), &[]);
        assert_eq!(err[0].severity, Severity::Warning);
        let oom = run(&exited_at(137, true, &at(-25 * h)), &[]);
        assert_eq!(oom[0].severity, Severity::Warning);
        let oom = run(&exited_at(137, true, &at(-23 * h)), &[]);
        assert_eq!(oom[0].severity, Severity::Error);
        let sig = run(&exited_at(137, false, &at(-25 * h)), &[]);
        assert_eq!(sig[0].severity, Severity::Info);
        let sig = run(&exited_at(137, false, &at(-23 * h)), &[]);
        assert_eq!(sig[0].severity, Severity::Warning);
        // unknown or unparseable time: no downgrade
        let unknown = run(&exited_at(1, false, "garbage"), &[]);
        assert_eq!(unknown[0].severity, Severity::Error);
        assert_eq!(unknown[0].evidence.len(), 0);
    }

    #[test]
    fn exit_phrase_buckets() {
        let p = |secs: i64| exit_phrase(&t(-secs).to_string(), t(0)).unwrap();
        assert_eq!(p(30), "Exited just now");
        assert_eq!(p(60), "Exited 1 minute ago");
        assert_eq!(p(5 * 60), "Exited 5 minutes ago");
        assert_eq!(p(3600), "Exited 1 hour ago");
        assert_eq!(p(7 * 3600), "Exited 7 hours ago");
        assert_eq!(p(86_400), "Exited 1 day ago");
        assert_eq!(p(3 * 86_400), "Exited 3 days ago");
        assert_eq!(p(29 * 86_400), "Exited 29 days ago");
        let old = exit_phrase(
            "2026-10-29T20:02:26.184919216Z",
            Timestamp::from_second(1_800_000_000).unwrap(),
        );
        assert_eq!(old.as_deref(), Some("Exited on 29 Oct 2026"));
        assert_eq!(exit_phrase("nope", t(0)), None);
    }

    #[test]
    fn restart_loop_by_state_suppresses_exit_error() {
        let s = snap(
            Health::Restarting,
            json!({"restart_count": 6, "restart": "on-failure", "exit_code": 1}),
        );
        let f = run(&s, &[]);
        assert_eq!(kinds(&f), vec![FindingKind::RestartLoop]);
        assert_eq!(f[0].short, "restarting ×6");
        assert!(
            f[0].evidence
                .contains(&"Restart policy: on-failure".to_string())
        );
        assert!(f[0].evidence.contains(&"Last exit code: 1".to_string()));
        let few = snap(Health::Restarting, json!({"restart_count": 2}));
        assert!(run(&few, &[]).is_empty());
    }

    #[test]
    fn restart_loop_by_history_keeps_oom_drops_exit_error() {
        let s = snap(
            Health::Exited {
                code: 137,
                oom: true,
            },
            json!({"restart_count": 9, "oom_killed": true}),
        );
        let mut h = RestartHistory::default();
        h.observe(&s.id, 6, t(-300));
        h.observe(&s.id, 9, t(-10));
        let f = container_findings(&s, &[], &[], &h, t(0));
        assert_eq!(
            kinds(&f),
            vec![FindingKind::OomKilled, FindingKind::RestartLoop]
        );
        assert!(f[1].evidence[0].starts_with("3 restarts in the last 10 minutes"));
        assert!(
            f[1].evidence
                .contains(&"Last exit was an OOM kill.".to_string())
        );

        let s2 = snap(
            Health::Exited {
                code: 1,
                oom: false,
            },
            json!({"restart_count": 9}),
        );
        let mut h2 = RestartHistory::default();
        h2.observe(&s2.id, 1, t(-300));
        h2.observe(&s2.id, 9, t(-10));
        assert_eq!(
            kinds(&container_findings(&s2, &[], &[], &h2, t(0))),
            vec![FindingKind::RestartLoop]
        );
    }

    #[test]
    fn restart_loop_count_falls_back_to_window() {
        let s = snap(Health::Running, json!({}));
        let mut h = RestartHistory::default();
        h.observe(&s.id, 0, t(-200));
        h.observe(&s.id, 4, t(-5));
        let f = container_findings(&s, &[], &[], &h, t(0));
        assert_eq!(f[0].short, "restarting ×4");
    }

    #[test]
    fn gave_up() {
        let s = snap(
            Health::Exited {
                code: 1,
                oom: false,
            },
            json!({"restart": "on-failure", "restart_max_retries": 5, "restart_count": 5}),
        );
        let f = run(&s, &[]);
        assert_eq!(kinds(&f), vec![FindingKind::GaveUpRestarting]);
        assert_eq!(f[0].title, "Docker stopped retrying after 5 restarts.");
        let s = snap(
            Health::Exited {
                code: 1,
                oom: false,
            },
            json!({"restart": "on-failure", "restart_max_retries": 5, "restart_count": 4}),
        );
        assert_eq!(kinds(&run(&s, &[])), vec![FindingKind::ExitedWithError]);
    }

    fn pressure_samples(n: usize, mem: u64) -> Vec<StatsSample> {
        (0..n).map(|i| sample(t(-(i as i64) * 5), mem)).collect()
    }

    #[test]
    fn pressure_fires_and_reports_latest() {
        let s = snap(Health::Running, json!({"mem_limit_bytes": 100 * MB}));
        let f = run(&s, &pressure_samples(5, 94 * MB));
        assert_eq!(kinds(&f), vec![FindingKind::MemoryPressure]);
        assert_eq!(f[0].short, "memory 94%");
        assert_eq!(f[0].evidence[0], "Working set 94.0 MiB of 100.0 MiB");
        assert_eq!(f[0].severity, Severity::Warning);
    }

    #[test]
    fn pressure_needs_five_recent_samples_all_high() {
        let s = snap(Health::Running, json!({"mem_limit_bytes": 100 * MB}));
        assert!(run(&s, &pressure_samples(4, 95 * MB)).is_empty());
        let mut st = pressure_samples(5, 95 * MB);
        st[2].mem_bytes = 50 * MB;
        assert!(run(&s, &st).is_empty());
        // old samples do not count
        let old: Vec<_> = (0..8).map(|i| sample(t(-100 - i), 95 * MB)).collect();
        assert!(run(&s, &old).is_empty());
    }

    #[test]
    fn pressure_ignores_stats_limit_without_configured_limit() {
        let s = snap(Health::Running, json!({"mem_limit_bytes": null}));
        let mut st = pressure_samples(6, 95 * MB);
        for x in &mut st {
            x.mem_limit_bytes = Some(96 * MB);
        }
        assert!(run(&s, &st).is_empty());
    }

    #[test]
    fn pressure_needs_running() {
        let s = snap(
            Health::Exited {
                code: 0,
                oom: false,
            },
            json!({"mem_limit_bytes": 100 * MB}),
        );
        assert!(run(&s, &pressure_samples(6, 99 * MB)).is_empty());
    }

    #[test]
    fn unhealthy() {
        let s = snap(
            Health::Running,
            json!({
                "health_status": "unhealthy",
                "health_failing_streak": 4,
                "health_last_output": "\ncurl: (7) refused\nsecond line"
            }),
        );
        let f = run(&s, &[]);
        assert_eq!(kinds(&f), vec![FindingKind::Unhealthy]);
        assert_eq!(f[0].evidence[0], "Failed 4 times in a row");
        assert_eq!(f[0].evidence[1], "Last output: curl: (7) refused");
        let ok = snap(Health::Running, json!({"health_status": "healthy"}));
        assert!(run(&ok, &[]).is_empty());
        let long = snap(
            Health::Running,
            json!({"health_status": "unhealthy", "health_last_output": "x".repeat(500)}),
        );
        assert_eq!(
            run(&long, &[])[0].evidence[0].len(),
            "Last output: ".len() + 200
        );
    }

    #[test]
    fn sorted_most_severe_first_and_worst() {
        let s = snap(
            Health::Exited {
                code: 137,
                oom: true,
            },
            json!({"health_status": "unhealthy", "oom_killed": true}),
        );
        let mut h = RestartHistory::default();
        h.observe(&s.id, 0, t(-100));
        h.observe(&s.id, 5, t(-1));
        let f = container_findings(&s, &[], &[], &h, t(0));
        assert_eq!(
            kinds(&f),
            vec![
                FindingKind::OomKilled,
                FindingKind::RestartLoop,
                FindingKind::Unhealthy
            ]
        );
        assert_eq!(worst(&f).unwrap().kind, FindingKind::OomKilled);
        assert!(worst(&[]).is_none());
    }

    #[test]
    fn history_window_arithmetic() {
        let id = cid("a");
        let mut h = RestartHistory::default();
        h.observe(&id, 2, t(-1500));
        h.observe(&id, 4, t(-700));
        h.observe(&id, 5, t(-100));
        let w = SignedDuration::from_mins(10);
        // baseline: newest observation at or before now-600s is the one at -700
        assert_eq!(h.restarts_within(&id, w, t(0)), 1);
        // nothing old enough: earliest observation
        assert_eq!(
            h.restarts_within(&id, SignedDuration::from_mins(60), t(0)),
            3
        );
        assert_eq!(h.restarts_within(&cid("zz"), w, t(0)), 0);
        h.forget(&id);
        assert_eq!(h.restarts_within(&id, w, t(0)), 0);
    }

    #[test]
    fn history_recreate_resets_and_equal_skipped() {
        let id = cid("a");
        let mut h = RestartHistory::default();
        h.observe(&id, 5, t(-100));
        h.observe(&id, 5, t(-50));
        assert_eq!(h.seen[&id].len(), 1);
        h.observe(&id, 8, t(-20));
        h.observe(&id, 0, t(-10));
        assert_eq!(h.seen[&id], vec![(t(-10), 0)]);
        assert_eq!(
            h.restarts_within(&id, SignedDuration::from_mins(10), t(0)),
            0
        );
    }

    #[test]
    fn history_prunes_old_and_caps() {
        let id = cid("a");
        let mut h = RestartHistory::default();
        h.observe(&id, 1, t(0));
        h.observe(&id, 2, t(60));
        h.observe(&id, 3, t(60 + 1800));
        assert_eq!(h.seen[&id].len(), 2);
        assert_eq!(h.seen[&id][0].1, 2);

        let id2 = cid("b");
        for i in 0..50u64 {
            h.observe(&id2, i, t(i as i64));
        }
        let list = &h.seen[&id2];
        assert_eq!(list.len(), 32);
        assert_eq!(list[0].1, 18);
        assert_eq!(list[31].1, 49);
    }

    #[tokio::test(start_paused = true)]
    async fn fixture_findings() {
        let store = Store::new(StoreConfig::default());
        let (sink, rx) = EventSink::channel(4096);
        tokio::spawn(pump(store.clone(), rx));
        for b in FakeBackend::mockup(FakeOptions::default()) {
            let (tx, crx) = mpsc::channel(16);
            let sink = sink.clone();
            let b = Arc::new(b);
            tokio::spawn(async move {
                let _keep = tx;
                b.run(sink, crx).await
            });
        }
        tokio::time::sleep(Duration::from_millis(50)).await;

        let history = RestartHistory::default();
        let now = "2026-12-11T00:00:00Z".parse::<Timestamp>().unwrap();
        let mut seen = 0;
        for id in store.by_kind(&backend(), ResourceKind::Container) {
            let snap = store.get(&id).unwrap();
            let stats = store.stats(&id);
            let f = container_findings(&snap, &stats, &[], &history, now);
            let name = snap.name.as_str();
            if name.ends_with("redis-1") {
                assert_eq!(worst(&f).unwrap().kind, FindingKind::OomKilled);
            } else if name.ends_with("worker-1") {
                assert!(kinds(&f).contains(&FindingKind::RestartLoop));
            } else {
                assert!(
                    f.iter().all(|x| x.severity < Severity::Error),
                    "{name}: {f:?}"
                );
            }
            seen += 1;
        }
        assert_eq!(seen, 5);
    }

    fn lc(secs: i64, kind: LifecycleKind, exit_code: Option<i64>) -> LifecycleEvent {
        LifecycleEvent {
            at: t(secs),
            kind,
            exit_code,
            detail: None,
        }
    }

    #[test]
    fn child_process_oom_events_detect_running_oom_clear_on_restart_and_dedup() {
        let s = snap(
            Health::Running,
            json!({
                "started_at": t(-100).to_string(),
                "mem_limit_bytes": 64 * MB,
            }),
        );
        let events = [lc(-30, LifecycleKind::Oom, None)];
        let f = container_findings(
            &s,
            &[sample(t(-20), 60 * MB)],
            &events,
            &RestartHistory::default(),
            t(0),
        );
        assert_eq!(kinds(&f), vec![FindingKind::OomKilled]);
        assert_eq!(f[0].severity, Severity::Error);
        assert_eq!(f[0].short, "process OOM");
        assert!(f[0].title.contains("inside this container"));
        assert!(f[0].evidence[0].contains("Last OOM kill"));
        assert!(has_recent_oom(&s, &events));

        // Multiple child OOMs show count; older than 24h downgrades to Warning.
        let many = [
            lc(-26 * 3600, LifecycleKind::Oom, None),
            lc(-25 * 3600, LifecycleKind::Oom, None),
        ];
        let old_snap = snap(
            Health::Running,
            json!({"started_at": t(-30 * 3600).to_string()}),
        );
        let f = container_findings(&old_snap, &[], &many, &RestartHistory::default(), t(0));
        assert_eq!(f[0].short, "OOM ×2");
        assert_eq!(f[0].severity, Severity::Warning);

        // Once the container restarts after the OOM event, the old event is ignored.
        let restarted = snap(
            Health::Running,
            json!({"started_at": t(0).to_string(), "mem_limit_bytes": 64 * MB}),
        );
        assert!(
            container_findings(&restarted, &[], &events, &RestartHistory::default(), t(5))
                .is_empty()
        );
        assert!(!has_recent_oom(&restarted, &events));

        // When both State.OOMKilled and an OOM event exist, only one OomKilled finding is emitted.
        let exited = snap(
            Health::Exited {
                code: 137,
                oom: true,
            },
            json!({"oom_killed": true, "started_at": t(-100).to_string()}),
        );
        let f = container_findings(&exited, &[], &events, &RestartHistory::default(), t(0));
        assert_eq!(kinds(&f), vec![FindingKind::OomKilled]);
        assert_eq!(f[0].short, "OOM killed");
    }

    #[test]
    fn lifecycle_events_detect_immediate_restart_loop_and_ignore_clean_exits() {
        let running = snap(Health::Running, json!({"restart_count": 0}));
        let dies = [
            lc(-180, LifecycleKind::Die, Some(1)),
            lc(-120, LifecycleKind::Die, Some(2)),
            lc(-30, LifecycleKind::Die, Some(137)),
            // Paired restart within 2s of Die(-30) must not double-count.
            lc(-29, LifecycleKind::Restart, None),
        ];
        let f = container_findings(&running, &[], &dies, &RestartHistory::default(), t(0));
        assert_eq!(kinds(&f), vec![FindingKind::RestartLoop]);
        assert_eq!(f[0].short, "restarting ×3");
        assert!(
            f[0].evidence
                .contains(&"3 restarts in the last 10 minutes".to_string())
        );
        assert!(f[0].evidence.contains(&"Last exit code: 137".to_string()));

        // Clean exits (0 and 143) do not count toward RestartLoop.
        let clean = [
            lc(-180, LifecycleKind::Die, Some(0)),
            lc(-120, LifecycleKind::Die, Some(143)),
            lc(-60, LifecycleKind::Die, Some(0)),
        ];
        assert!(
            container_findings(&running, &[], &clean, &RestartHistory::default(), t(0)).is_empty()
        );

        // Three unpaired Restart events within 10 minutes also trigger RestartLoop; old ones don't.
        let restarts = [
            lc(-700, LifecycleKind::Restart, None),
            lc(-200, LifecycleKind::Restart, None),
            lc(-100, LifecycleKind::Restart, None),
            lc(-20, LifecycleKind::Restart, None),
        ];
        let f = container_findings(&running, &[], &restarts, &RestartHistory::default(), t(0));
        assert_eq!(kinds(&f), vec![FindingKind::RestartLoop]);
        assert_eq!(f[0].short, "restarting ×3");
    }

    fn img_snap(key: &str, name: &str, detail: Value) -> ResourceSnapshot {
        ResourceSnapshot {
            id: ResourceId::new(&backend(), ResourceKind::Image, key),
            parent: None,
            name: name.into(),
            health: Health::Unknown,
            labels: Default::default(),
            detail,
        }
    }

    #[test]
    fn stale_image_detects_mismatched_local_tag_and_matches_prefixes() {
        let full = "sha256:ff0d6ee13a4b095a8ede17e21800a2f74375f241aaf52da1325a8dd4e6898bd0";
        let container = snap(
            Health::Healthy,
            json!({
                "image": "shop/api:1.14.2",
                "image_digest": full,
                "running": true
            }),
        );

        // Exact full digest match.
        let same_full = img_snap(full, "shop/api:1.14.2", json!({"tag": "shop/api:1.14.2"}));
        assert_eq!(stale_image_finding(&container, &[same_full]), None);

        // 12-hex prefix match (as in mockup.json).
        let same_prefix = img_snap(
            "sha256:ff0d6ee13a4b",
            "shop/api:1.14.2",
            json!({"tag": "shop/api:1.14.2"}),
        );
        assert_eq!(stale_image_finding(&container, &[same_prefix]), None);

        // Unknown local tag -> None.
        let other_img = img_snap(
            "sha256:999999999999",
            "shop/web:1.0",
            json!({"tag": "shop/web:1.0"}),
        );
        assert_eq!(stale_image_finding(&container, &[other_img]), None);

        // Mismatched local tag digest -> Warning StaleImage.
        let newer = img_snap(
            "sha256:abcdef0123456789",
            "shop/api:1.14.2",
            json!({"repo_tags": ["other/alias:1", "docker.io/shop/api:1.14.2"]}),
        );
        let finding = stale_image_finding(&container, &[newer]).unwrap();
        assert_eq!(finding.kind, FindingKind::StaleImage);
        assert_eq!(finding.severity, Severity::Warning);
        assert_eq!(finding.short, "stale image");
        assert!(finding.evidence[0].contains("sha256:abcdef012345"));
        assert!(finding.evidence[0].contains("sha256:ff0d6ee13a4b"));

        // Stopped container is skipped.
        let mut stopped = container.clone();
        stopped.health = Health::Exited {
            code: 0,
            oom: false,
        };
        stopped.detail["running"] = Value::Bool(false);
        let newer2 = img_snap(
            "sha256:abcdef0123456789",
            "shop/api:1.14.2",
            json!({"tag": "shop/api:1.14.2"}),
        );
        assert_eq!(
            stale_image_finding(&stopped, std::slice::from_ref(&newer2)),
            None
        );

        // Digest-pinned container ref is skipped.
        let mut pinned = container;
        pinned.detail["image"] = json!("shop/api@sha256:ff0d6ee13a4b");
        assert_eq!(stale_image_finding(&pinned, &[newer2]), None);
    }

    #[test]
    fn vulnerability_finding_maps_severities_and_update_suggestion() {
        use dockyard_core::{ImageUpdateSuggestion, ScanSource, VulnSeverity, Vulnerability};

        let make_report = |severities: &[VulnSeverity], with_update: bool| ContainerScanReport {
            container_id: cid("c1"),
            container_name: "db-1".into(),
            service_name: Some("postgres".into()),
            project_name: Some("dev-stack".into()),
            image_ref: "postgres:16-alpine".into(),
            image_digest: None,
            scanned_at: t(0),
            source: ScanSource::OsvContainerPackages,
            vulnerabilities: severities
                .iter()
                .enumerate()
                .map(|(i, sev)| Vulnerability {
                    id: format!("CVE-2025-{i:04}"),
                    aliases: Vec::new(),
                    severity: *sev,
                    cvss: None,
                    package: "openssl".into(),
                    installed_version: "3.3.0-r0".into(),
                    fixed_version: Some("3.3.2-r0".into()),
                    summary: "test".into(),
                    url: None,
                })
                .collect(),
            update: with_update.then(|| ImageUpdateSuggestion {
                current_ref: "postgres:16-alpine".into(),
                current_tag: "16-alpine".into(),
                suggested_tag: "16.8-alpine".into(),
                suggested_ref: "postgres:16.8-alpine".into(),
                major_tag: None,
                reason: "fix".into(),
            }),
            note: None,
        };

        assert_eq!(vulnerability_finding(&make_report(&[], false)), None);

        let crit = vulnerability_finding(&make_report(
            &[
                VulnSeverity::Critical,
                VulnSeverity::High,
                VulnSeverity::High,
            ],
            true,
        ))
        .unwrap();
        assert_eq!(crit.kind, FindingKind::Vulnerabilities);
        assert_eq!(crit.severity, Severity::Error);
        assert_eq!(crit.short, "1 crit, 2 high");
        assert!(
            crit.suggestion
                .as_deref()
                .unwrap()
                .contains("postgres:16.8-alpine")
        );

        let med = vulnerability_finding(&make_report(&[VulnSeverity::Medium], false)).unwrap();
        assert_eq!(med.severity, Severity::Warning);
        assert_eq!(med.short, "1 med CVE");

        let low = vulnerability_finding(&make_report(&[VulnSeverity::Low], false)).unwrap();
        assert_eq!(low.severity, Severity::Info);
        assert_eq!(low.short, "1 low CVE");
    }
}
