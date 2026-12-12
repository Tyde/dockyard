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
    LogLine {
        at,
        stream,
        level: if stream == LogStream::Stderr {
            LogLevel::Error
        } else {
            LogLevel::Info
        },
        tag: None,
        text: text.to_owned(),
    }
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
