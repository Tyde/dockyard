//! Docker log and stats stream adapters.
use bollard::models::ContainerStatsResponse;
use bollard::{
    Docker,
    container::LogOutput,
    query_parameters::{LogsOptionsBuilder, StatsOptionsBuilder},
};
use dockyard_core::{
    BackendEvent, EventSink, LogLevel, LogLine, LogOpts, LogStream, ResourceId, StatsSample,
};
use futures_util::StreamExt;
use std::time::Duration;

/// The daemon sends samples approximately once per second.
pub(crate) async fn stats(docker: Docker, id: ResourceId, sink: EventSink) {
    let mut stream = Box::pin(docker.stats(
        &id.key,
        Some(StatsOptionsBuilder::default().stream(true).build()),
    ));
    let mut check_closed = tokio::time::interval(Duration::from_secs(1));
    loop {
        tokio::select! {
            _ = check_closed.tick() => if sink.is_closed() { break; },
            next = stream.next() => match next {
                Some(Ok(sample)) => {
                    sink.send_lossy(BackendEvent::Stats(id.clone(), map_stats(&sample)));
                }
                Some(Err(error)) => { tracing::warn!(container = %id.key, %error, "Docker stats stream ended"); break; }
                None => break,
            }
        }
    }
}

fn map_stats(v: &ContainerStatsResponse) -> StatsSample {
    let cpu = v.cpu_stats.as_ref();
    let prev = v.precpu_stats.as_ref();
    let total = |c: Option<&bollard::models::ContainerCpuStats>| {
        c.and_then(|c| c.cpu_usage.as_ref())
            .and_then(|u| u.total_usage)
            .unwrap_or(0)
    };
    let system = cpu.and_then(|c| c.system_cpu_usage).unwrap_or(0);
    let prev_system = prev.and_then(|c| c.system_cpu_usage).unwrap_or(0);
    let cpus = cpu
        .and_then(|c| c.online_cpus)
        .filter(|n| *n > 0)
        .map(u64::from)
        .or_else(|| {
            cpu.and_then(|c| c.cpu_usage.as_ref())
                .and_then(|u| u.percpu_usage.as_ref())
                .map(|a| a.len() as u64)
                .filter(|n| *n > 0)
        })
        .unwrap_or(1);
    let delta = total(cpu).saturating_sub(total(prev));
    let system_delta = system.saturating_sub(prev_system);
    let cpu_percent = if system_delta > 0 && prev_system > 0 {
        delta as f64 / system_delta as f64 * cpus as f64 * 100.0
    } else {
        0.0
    };
    let (rx, tx) =
        v.networks
            .iter()
            .flat_map(|m| m.values())
            .fold((0u64, 0u64), |(rx, tx), net| {
                (
                    rx.saturating_add(net.rx_bytes.unwrap_or(0)),
                    tx.saturating_add(net.tx_bytes.unwrap_or(0)),
                )
            });
    StatsSample {
        at: v
            .read
            .as_ref()
            .and_then(|s| s.to_string().parse().ok())
            .unwrap_or_else(jiff::Timestamp::now),
        cpu_percent: cpu_percent as f32,
        mem_bytes: working_set(v.memory_stats.as_ref()),
        mem_limit_bytes: v
            .memory_stats
            .as_ref()
            .and_then(|m| m.limit)
            .filter(|n| *n > 0),
        net_rx_bytes: rx,
        net_tx_bytes: tx,
    }
}

/// Memory usage minus inactive file cache, as `docker stats` reports it.
fn working_set(memory: Option<&bollard::models::ContainerMemoryStats>) -> u64 {
    let usage = memory.and_then(|m| m.usage).unwrap_or(0);
    let cache = memory
        .and_then(|m| m.stats.as_ref())
        .and_then(|s| {
            s.get("inactive_file")
                .or_else(|| s.get("total_inactive_file"))
        })
        .copied()
        .filter(|cache| *cache < usage)
        .unwrap_or(0);
    usage.saturating_sub(cache)
}

pub(crate) async fn logs(docker: Docker, id: ResourceId, opts: LogOpts, sink: EventSink) {
    let mut builder = LogsOptionsBuilder::default()
        .follow(true)
        .stdout(true)
        .stderr(true)
        .timestamps(true);
    if let Some(tail) = opts.tail {
        builder = builder.tail(&tail.to_string());
    }
    if let Some(since) = opts.since {
        builder = builder.since(
            since
                .as_second()
                .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
        );
    }
    let mut stream = Box::pin(docker.logs(&id.key, Some(builder.build())));
    let mut check_closed = tokio::time::interval(Duration::from_secs(1));
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    loop {
        tokio::select! {
            _ = check_closed.tick() => if sink.is_closed() { break; },
            next = stream.next() => match next {
                Some(Ok(output)) => {
                    let (buffer, stream) = match &output {
                        LogOutput::StdErr { .. } => (&mut stderr, LogStream::Stderr),
                        _ => (&mut stdout, LogStream::Stdout),
                    };
                    for chunk in output.as_ref().chunks(64 * 1024) {
                        buffer.extend_from_slice(chunk);
                        emit_lines(buffer, stream, false, &id, &sink);
                        if buffer.len() >= 64 * 1024 { emit_lines(buffer, stream, true, &id, &sink); }
                    }
                }
                Some(Err(error)) => { tracing::warn!(container = %id.key, %error, "Docker log stream ended"); break; }
                None => break,
            }
        }
    }
    if !sink.is_closed() {
        emit_lines(&mut stdout, LogStream::Stdout, true, &id, &sink);
        emit_lines(&mut stderr, LogStream::Stderr, true, &id, &sink);
    }
}

fn emit_lines(
    buffer: &mut Vec<u8>,
    stream: LogStream,
    flush: bool,
    id: &ResourceId,
    sink: &EventSink,
) {
    let mut consumed = 0;
    while let Some(end) = buffer[consumed..].iter().position(|b| *b == b'\n') {
        let end = consumed + end;
        let bytes = &buffer[consumed..end];
        sink.send_lossy(BackendEvent::Log(
            id.clone(),
            parse_line(bytes.strip_suffix(b"\r").unwrap_or(bytes), stream),
        ));
        consumed = end + 1;
    }
    if flush && consumed < buffer.len() {
        sink.send_lossy(BackendEvent::Log(
            id.clone(),
            parse_line(&buffer[consumed..], stream),
        ));
        consumed = buffer.len();
    }
    buffer.drain(..consumed);
}

fn parse_line(bytes: &[u8], stream: LogStream) -> LogLine {
    let line = String::from_utf8_lossy(bytes);
    let (at, text) = line
        .split_once(' ')
        .and_then(|(stamp, text)| stamp.parse().ok().map(|at| (at, text)))
        .unwrap_or_else(|| (jiff::Timestamp::now(), line.as_ref()));
    // Programs write ordinary output to stderr, so the stream says nothing about severity.
    let (level, tag) = detect_level(text).unwrap_or((LogLevel::Info, None));
    LogLine {
        at,
        stream,
        level,
        tag: tag.map(str::to_owned),
        text: text.to_owned(),
    }
}

/// Only the start of a line is inspected: levels come before the message.
const LEVEL_WINDOW: usize = 160;

/// Finds the severity a program wrote into its own output. Returns the level and an optional
/// display label that replaces the level name. The first match in the line wins.
fn detect_level(text: &str) -> Option<(LogLevel, Option<&'static str>)> {
    let mut end = text.len().min(LEVEL_WINDOW);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let head = &text[..end];
    let bytes = head.as_bytes();
    let mut best: Option<(usize, LogLevel, Option<&'static str>)> = None;
    let mut consider = |at: usize, level: LogLevel, tag: Option<&'static str>| {
        if best.is_none_or(|(b, ..)| at < b) {
            best = Some((at, level, tag));
        }
    };
    let lower = head.to_ascii_lowercase();
    // logfmt `level=warn` and JSON `"level":"warn"`.
    for key in ["level", "lvl", "severity"] {
        let mut from = 0;
        while let Some(found) = lower[from..].find(key) {
            let at = from + found;
            from = at + key.len();
            let after = &lower[from..];
            if key != "severity"
                && at
                    .checked_sub(1)
                    .is_none_or(|i| !bytes[i].is_ascii_alphanumeric())
                && let Some(v) = after.strip_prefix('=')
            {
                let word: String = v.chars().take_while(char::is_ascii_alphabetic).collect();
                if let Some(level) = word_level(&word) {
                    consider(at, level, None);
                    break;
                }
            } else if at > 0
                && bytes[at - 1] == b'"'
                && let Some(v) = after.strip_prefix('"')
                && let Some(v) = v.trim_start().strip_prefix(':')
            {
                let v = v.trim_start();
                if let Some(quoted) = v.strip_prefix('"') {
                    let word: String = quoted
                        .chars()
                        .take_while(char::is_ascii_alphabetic)
                        .collect();
                    if let Some(level) = word_level(&word) {
                        consider(at, level, None);
                        break;
                    }
                } else if key != "severity" {
                    let digits: String = v.chars().take_while(char::is_ascii_digit).collect();
                    let next = v.as_bytes().get(digits.len()).copied();
                    if !digits.is_empty()
                        && next.is_none_or(|b| matches!(b, b',' | b'}' | b' ' | b'\t'))
                        && let Some(level) = pino_level(&digits)
                    {
                        consider(at, level, None);
                        break;
                    }
                }
            }
        }
    }
    // Standalone words such as `[INFO]`, `ERROR:` or Postgres `LOG:`.
    let separator = |b: u8| matches!(b, b' ' | b'\t' | b'[' | b']' | b':' | b'|' | b'-');
    let mut i = 0;
    while i < bytes.len() {
        if separator(bytes[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && !separator(bytes[i]) {
            i += 1;
        }
        let word = &head[start..i];
        let bracketed = start > 0 && bytes[start - 1] == b'[' && bytes.get(i) == Some(&b']');
        let colon = bytes.get(i) == Some(&b':');
        let upper = word
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
        let found = if colon && upper {
            match word {
                "LOG" => Some((LogLevel::Info, Some("LOG"))),
                "DETAIL" | "HINT" | "STATEMENT" | "CONTEXT" => Some((LogLevel::Info, None)),
                "DEBUG1" | "DEBUG2" | "DEBUG3" | "DEBUG4" | "DEBUG5" => {
                    Some((LogLevel::Debug, None))
                }
                _ => None,
            }
        } else {
            None
        };
        let found = found.or_else(|| {
            (upper || bracketed)
                .then(|| word_level(&word.to_ascii_lowercase()))
                .flatten()
                .map(|level| (level, None))
        });
        if let Some((level, tag)) = found {
            consider(start, level, tag);
            break;
        }
    }
    best.map(|(_, level, tag)| (level, tag))
}

fn pino_level(digits: &str) -> Option<LogLevel> {
    Some(match digits {
        "10" => LogLevel::Trace,
        "20" => LogLevel::Debug,
        "30" => LogLevel::Info,
        "40" => LogLevel::Warn,
        "50" | "60" => LogLevel::Error,
        _ => return None,
    })
}

fn word_level(word: &str) -> Option<LogLevel> {
    Some(match word {
        "trace" | "trc" => LogLevel::Trace,
        "debug" | "dbg" => LogLevel::Debug,
        "info" | "inf" | "notice" => LogLevel::Info,
        "warn" | "wrn" | "warning" => LogLevel::Warn,
        "error" | "err" | "fatal" | "ftl" | "critical" | "crit" | "panic" | "pnc" => {
            LogLevel::Error
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::{BackendId, ResourceKind};

    #[test]
    fn stats_json_maps_cpu_memory_networks_and_timestamp() {
        let stats: ContainerStatsResponse =
            serde_json::from_str(include_str!("../fixtures/streams/stats.json")).unwrap();
        let result = map_stats(&stats);
        assert_eq!(result.cpu_percent, 200.0);
        assert_eq!(result.mem_bytes, 500);
        assert_eq!(result.mem_limit_bytes, Some(1000));
        assert_eq!((result.net_rx_bytes, result.net_tx_bytes), (40, 60));
        assert_eq!(result.at, "2026-01-01T00:00:00.123456789Z".parse().unwrap());
        assert_eq!(
            map_stats(&ContainerStatsResponse::default()).cpu_percent,
            0.0
        );
    }

    fn memory(usage: u64, stats: &[(&str, u64)]) -> ContainerStatsResponse {
        let stats: std::collections::HashMap<_, _> =
            stats.iter().map(|(k, v)| (k.to_string(), *v)).collect();
        serde_json::from_value(serde_json::json!({
            "memory_stats": {"usage": usage, "stats": stats}
        }))
        .unwrap()
    }

    #[test]
    fn working_set_subtracts_inactive_file_cache() {
        assert_eq!(
            map_stats(&memory(1000, &[("inactive_file", 300)])).mem_bytes,
            700
        );
        assert_eq!(
            map_stats(&memory(1000, &[("total_inactive_file", 200)])).mem_bytes,
            800
        );
        assert_eq!(
            map_stats(&memory(
                1000,
                &[("inactive_file", 300), ("total_inactive_file", 900)]
            ))
            .mem_bytes,
            700
        );
        assert_eq!(map_stats(&memory(1000, &[])).mem_bytes, 1000);
        assert_eq!(
            map_stats(&memory(1000, &[("inactive_file", 1000)])).mem_bytes,
            1000
        );
        assert_eq!(
            map_stats(&memory(1000, &[("inactive_file", 5000)])).mem_bytes,
            1000
        );
    }

    fn level(text: &str) -> (LogLevel, Option<&'static str>) {
        detect_level(text).unwrap_or((LogLevel::Info, None))
    }

    #[test]
    fn levels_are_detected_from_the_text() {
        use LogLevel::*;
        assert_eq!(
            level("2026-12-12 15:56:36.455 UTC [64] LOG:  checkpoint complete: wrote 3 buffers"),
            (Info, Some("LOG"))
        );
        assert_eq!(
            level("2026-12-12 15:56:36.455 UTC [64] ERROR:  relation \"x\" does not exist"),
            (Error, None)
        );
        assert_eq!(level("... [64] WARNING:  oops").0, Warn);
        assert_eq!(level("... [64] FATAL:  bye").0, Error);
        assert_eq!(level("... [64] DETAIL:  more").0, Info);
        assert_eq!(level("... [64] DEBUG3:  more").0, Debug);
        assert_eq!(level("level=warn msg=\"slow\"").0, Warn);
        assert_eq!(level("ts=1 lvl=ERROR msg=x").0, Error);
        assert_eq!(level("{\"level\":\"error\",\"msg\":\"x\"}").0, Error);
        assert_eq!(level("{\"severity\": \"WARNING\"}").0, Warn);
        assert_eq!(level("[INFO] started").0, Info);
        assert_eq!(level("[debug] started").0, Debug);
        assert_eq!(level("WARN something").0, Warn);
        assert_eq!(
            level("2026/12/12 10:00:00 [error] 12#12: *1 open() failed").0,
            Error
        );
        assert_eq!(level("ERRORS_TOTAL=0"), (Info, None));
        assert_eq!(level("terror in the night"), (Info, None));
        assert_eq!(level("plain text"), (Info, None));
        assert_eq!(level("[info] then ERROR later").0, Info);
        assert_eq!(detect_level("plain text"), None);
    }

    #[test]
    fn detects_zerolog_and_pino_numeric_levels() {
        use LogLevel::*;
        assert_eq!(
            level("2026-11-20T16:47:41Z INF Request address=172.20.0.3:35022").0,
            Info
        );
        assert_eq!(level("2026-11-20T16:47:41Z WRN slow query").0, Warn);
        assert_eq!(level("2026-11-20T16:47:41Z FTL crash").0, Error);
        assert_eq!(level("2026-11-20T16:47:41Z DBG detail").0, Debug);
        assert_eq!(level("2026-11-20T16:47:41Z TRC wire").0, Trace);

        assert_eq!(level(r#"{"level":10,"msg":"trc"}"#).0, Trace);
        assert_eq!(level(r#"{"level":20,"msg":"dbg"}"#).0, Debug);
        assert_eq!(level(r#"{"level":30,"msg":"ok"}"#).0, Info);
        assert_eq!(level(r#"{"level":40,"msg":"slow"}"#).0, Warn);
        assert_eq!(level(r#"{"level":50,"msg":"boom"}"#).0, Error);
        assert_eq!(level(r#"{"level":60,"msg":"fatal"}"#).0, Error);
        assert_eq!(detect_level(r#"{"level":35,"msg":"x"}"#), None);
        // Numeric level near the start wins even when severity appears past LEVEL_WINDOW.
        let long = format!(
            r#"{{"level":50,"padding":"{}","severity":"INFO"}}"#,
            "x".repeat(200)
        );
        assert_eq!(level(&long).0, Error);
    }

    #[test]
    fn stderr_lines_keep_their_stream_but_not_an_error_level() {
        let line = parse_line(
            b"2026-01-01T00:00:00Z 2026-12-12 15:56:36.455 UTC [64] LOG:  ready",
            LogStream::Stderr,
        );
        assert_eq!(line.stream, LogStream::Stderr);
        assert_eq!(
            (line.level, line.tag.as_deref()),
            (LogLevel::Info, Some("LOG"))
        );
        let line = parse_line(b"2026-01-01T00:00:00Z boom", LogStream::Stderr);
        assert_eq!(line.level, LogLevel::Info);
    }

    #[test]
    fn frames_reassemble_split_lines_and_flush_tail() {
        let id = ResourceId::new(
            &BackendId("docker:test".into()),
            ResourceKind::Container,
            "c",
        );
        let (sink, mut rx) = EventSink::channel(10);
        let mut buffer = b"2026-01-01T00:00:00Z hel".to_vec();
        emit_lines(&mut buffer, LogStream::Stdout, false, &id, &sink);
        assert!(rx.try_recv().is_err());
        buffer.extend_from_slice(b"lo\r\nplain\npartial");
        emit_lines(&mut buffer, LogStream::Stdout, false, &id, &sink);
        let BackendEvent::Log(_, first) = rx.try_recv().unwrap() else {
            panic!("expected log")
        };
        assert_eq!(first.text, "hello");
        assert_eq!(first.at, "2026-01-01T00:00:00Z".parse().unwrap());
        let BackendEvent::Log(_, second) = rx.try_recv().unwrap() else {
            panic!("expected log")
        };
        assert_eq!(second.text, "plain");
        emit_lines(&mut buffer, LogStream::Stderr, true, &id, &sink);
        let BackendEvent::Log(_, last) = rx.try_recv().unwrap() else {
            panic!("expected log")
        };
        assert_eq!(last.text, "partial");
        assert_eq!(last.stream, LogStream::Stderr);
        assert!(buffer.is_empty());
    }
}

#[test]
fn recorded_stats_response() {
    let stats = serde_json::from_str(include_str!("../fixtures/stats.json")).unwrap();
    let sample = map_stats(&stats);
    assert_eq!(sample.mem_bytes, 647168);
    assert_eq!(sample.at, "2017-12-06T00:42:03.8352972Z".parse().unwrap());
}
