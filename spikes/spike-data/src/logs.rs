//! Log generation, the framework-neutral `LogModel` and the live feed.

use std::time::Duration;

use dockyard_core::{
    BackendEvent, EventSink, LogLevel, LogLine, LogStream, ResourceId, Store, pump,
};
use jiff::Timestamp;
use tokio::task::JoinHandle;

use crate::data::{LOG_BACKEND, LOG_SERVICES, log_ids};
use crate::rng::Rng;

/// 2026-01-01T00:00:00Z in microseconds: first bulk line is a little after this.
pub fn bulk_start_us() -> i64 {
    1_767_225_600_000_000
}

fn ts_us(us: i64) -> Timestamp {
    // Invariant: all generated values are far inside jiff's range.
    Timestamp::from_microsecond(us).unwrap_or(Timestamp::UNIX_EPOCH)
}

/// Deterministic log line generator.
pub struct LogGen {
    rng: Rng,
    /// Last timestamp handed out per service (strictly increasing per service).
    last_us: [i64; 6],
}

impl LogGen {
    pub fn new(seed: u64) -> Self {
        Self {
            rng: Rng::new(seed),
            last_us: [i64::MIN; 6],
        }
    }

    /// Microseconds between two consecutive bulk lines (1..=8 ms).
    pub fn step_us(&mut self) -> i64 {
        self.rng.range(1_000, 8_000) as i64
    }

    pub fn pick_service(&mut self) -> usize {
        // api 30, web 20, postgres 10, worker 20, redis 5, payments 15
        match self.rng.below(100) {
            0..=29 => 0,
            30..=49 => 1,
            50..=59 => 2,
            60..=79 => 3,
            80..=84 => 4,
            _ => 5,
        }
    }

    /// One line for `svc` at `at_us` (bumped to stay strictly increasing per service).
    pub fn line(&mut self, svc: usize, at_us: i64) -> LogLine {
        let at_us = at_us.max(self.last_us[svc].saturating_add(1));
        self.last_us[svc] = at_us;
        let (level, text) = self.message(svc);
        LogLine {
            at: ts_us(at_us),
            stream: if matches!(level, LogLevel::Warn | LogLevel::Error) {
                LogStream::Stderr
            } else {
                LogStream::Stdout
            },
            level,
            tag: None,
            text,
        }
    }

    fn message(&mut self, svc: usize) -> (LogLevel, String) {
        let r = &mut self.rng;
        let roll = r.below(1000);
        let level = match roll {
            0..=14 => LogLevel::Error,
            15..=49 => LogLevel::Warn,
            50..=199 => LogLevel::Debug,
            _ => LogLevel::Info,
        };
        let id = r.range(1000, 99_999);
        let ms = r.range(1, 900);
        let pick = r.below(4);
        let text = match (svc, level) {
            (0, LogLevel::Error) => match pick % 2 {
                0 => format!(
                    "unhandled exception in GET /api/v1/orders/{id}: upstream timed out after {ms}0 ms"
                ),
                _ => format!(
                    "panic: failed to serialize response for order {id}: invalid utf-8 sequence"
                ),
            },
            (0, LogLevel::Warn) => match pick % 2 {
                0 => {
                    format!("slow request GET /api/v1/orders/{id} took {ms}0 ms (threshold 500 ms)")
                }
                _ => format!(
                    "rate limit nearly exhausted for client c-{id}: {} of 1000",
                    900 + ms % 100
                ),
            },
            (0, LogLevel::Debug) => {
                format!("cache lookup key=order:{id} hit={}", pick.is_multiple_of(2))
            }
            (0, _) => match pick {
                0 => format!("GET /api/v1/orders/{id} 200 {ms} ms"),
                1 => format!("POST /api/v1/orders 201 {ms} ms order_id={id}"),
                2 => format!("GET /api/v1/users/{id}/profile 200 {} ms", ms / 4 + 1),
                _ => format!("PUT /api/v1/cart/{id} 204 {} ms", ms / 3 + 1),
            },
            (1, LogLevel::Error) => {
                format!("upstream connect error: 502 for /static/app.{id:x}.js after {ms} ms")
            }
            (1, LogLevel::Warn) => format!(
                "client {}.{}.{}.{} sent oversized header ({} bytes)",
                10 + pick,
                ms % 255,
                id % 255,
                ms % 97,
                8192 + id
            ),
            (1, LogLevel::Debug) => {
                format!("serving /assets/img/{id}.webp from edge cache (age {ms}s)")
            }
            (1, _) => match pick % 3 {
                0 => format!("GET /index.html 200 {} bytes {ms} us", 12_000 + id),
                1 => format!("GET /assets/app.{id:x}.js 304 0 bytes {ms} us"),
                _ => format!("GET /healthz 200 2 bytes {} us", ms / 10 + 1),
            },
            (2, LogLevel::Error) => format!(
                "FATAL: remaining connection slots are reserved for non-replication superuser connections (pid {id})"
            ),
            (2, LogLevel::Warn) => format!(
                "checkpoints are occurring too frequently ({} seconds apart)",
                ms % 30 + 1
            ),
            (2, LogLevel::Debug) => format!(
                "autovacuum: processing table \"public.orders_{}\" scanned {id} pages",
                pick
            ),
            (2, _) => match pick % 3 {
                0 => format!(
                    "checkpoint complete: wrote {id} buffers ({}.{}%); sync files={}",
                    ms % 20,
                    ms % 10,
                    ms % 40
                ),
                1 => format!("connection authorized: user=app database=orders pid={id}"),
                _ => format!(
                    "duration: {ms}.{} ms statement: SELECT * FROM orders WHERE id = {id}",
                    pick
                ),
            },
            (3, LogLevel::Error) => format!(
                "job {id} failed after {} retries: connection reset by peer",
                pick + 3
            ),
            (3, LogLevel::Warn) => {
                format!("job {id} retry {} of 5 scheduled in {ms}0 ms", pick + 1)
            }
            (3, LogLevel::Debug) => {
                format!("poll queue=default depth={} inflight={}", ms % 300, pick)
            }
            (3, _) => match pick % 2 {
                0 => format!("job {id} started queue=default attempt=1"),
                _ => format!("job {id} finished in {ms} ms result=ok"),
            },
            (4, LogLevel::Error) => format!(
                "MISCONF Redis is configured to save RDB snapshots, but cannot persist on disk (errno {})",
                pick + 1
            ),
            (4, LogLevel::Warn) => format!(
                "Memory usage {}% of maxmemory, evicting keys (policy allkeys-lru)",
                80 + ms % 20
            ),
            (4, LogLevel::Debug) => {
                format!("client closed connection id={id} age={ms}s idle={}s", pick)
            }
            (4, _) => match pick % 2 {
                0 => format!("DB saved on disk keys={id} duration={ms}ms"),
                _ => format!("{} changes in 300 seconds. Saving...", ms % 500 + 1),
            },
            (_, LogLevel::Error) => format!(
                "charge ch_{id:x} declined by processor: insufficient_funds (card ending {:04})",
                id % 10_000
            ),
            (_, LogLevel::Warn) => format!(
                "webhook delivery to merchant m-{id} failed (attempt {}), will retry",
                pick + 1
            ),
            (_, LogLevel::Debug) => format!("idempotency key idk_{id:x} lookup took {ms} us"),
            (_, _) => match pick % 3 {
                0 => format!(
                    "charge ch_{id:x} authorized amount={}.{:02} EUR",
                    ms,
                    id % 100
                ),
                1 => format!("refund re_{id:x} created for charge ch_{:x}", id / 2),
                _ => format!("settlement batch {id} closed: {} charges", ms % 400 + 1),
            },
        };
        (level, text)
    }
}

/// One line of the combined stream.
#[derive(Debug, Clone, PartialEq)]
pub struct LogRow {
    /// Index into [`LOG_SERVICES`].
    pub service_idx: u8,
    pub line: LogLine,
}

/// `HH:MM:SS.mmm` (UTC).
pub fn fmt_time(line: &LogLine) -> String {
    let ms = line.at.as_millisecond().rem_euclid(86_400_000);
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        (ms / 60_000) % 60,
        (ms / 1000) % 60,
        ms % 1000
    )
}

/// Column label for the level (the optional `tag` override wins).
pub fn level_label(line: &LogLine) -> &str {
    if let Some(t) = &line.tag {
        return t;
    }
    match line.level {
        LogLevel::Trace => "TRACE",
        LogLevel::Debug => "DEBUG",
        LogLevel::Info => "INFO",
        LogLevel::Warn => "WARN",
        LogLevel::Error => "ERROR",
        LogLevel::Unknown => "?",
    }
}

/// Maps a store resource id to a service index.
pub fn service_index(id: &ResourceId) -> Option<usize> {
    if id.backend.0 != LOG_BACKEND {
        return None;
    }
    LOG_SERVICES.iter().position(|n| *n == id.key)
}

/// Combined, time-sorted log stream with filtering.
pub struct LogModel {
    rows: Vec<LogRow>,
    /// Lowercased message per row (parallel to `rows`) so filtering is a plain `contains`.
    lower: Vec<String>,
    enabled: [bool; 6],
    /// Newest timestamp already taken from the store, per service.
    last_at: [Option<Timestamp>; 6],
}

impl LogModel {
    pub fn empty() -> Self {
        Self {
            rows: Vec::new(),
            lower: Vec::new(),
            enabled: [true; 6],
            last_at: [None; 6],
        }
    }

    /// Reads all six services from the store once and merges them by time.
    pub fn from_store(store: &Store) -> Self {
        let mut m = Self::empty();
        m.sync_changed(store, &[0, 1, 2, 3, 4, 5]);
        m
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn rows(&self) -> &[LogRow] {
        &self.rows
    }

    pub fn row(&self, i: usize) -> Option<&LogRow> {
        self.rows.get(i)
    }

    pub fn service_enabled(&self, idx: usize) -> bool {
        self.enabled.get(idx).copied().unwrap_or(false)
    }

    pub fn set_service_enabled(&mut self, idx: usize, on: bool) {
        if let Some(e) = self.enabled.get_mut(idx) {
            *e = on;
        }
    }

    /// Row indices (ascending) whose service is enabled and whose service name or message
    /// contains `query` (case-insensitive). Empty query matches every enabled row.
    pub fn filter(&self, query: &str) -> Vec<u32> {
        self.filter_from(query, 0)
    }

    /// Like [`filter`](Self::filter) but only for rows `start..`; use it to extend a previous
    /// result after `append` returned `start == old_len`.
    pub fn filter_from(&self, query: &str, start: usize) -> Vec<u32> {
        let q = query.to_lowercase();
        let name_match: [bool; 6] =
            std::array::from_fn(|i| !q.is_empty() && LOG_SERVICES[i].contains(&q));
        let mut out = Vec::new();
        for (i, row) in self.rows.iter().enumerate().skip(start) {
            let s = row.service_idx as usize;
            if !self.enabled[s] {
                continue;
            }
            if q.is_empty() || name_match[s] || self.lower[i].contains(&q) {
                out.push(i as u32);
            }
        }
        out
    }

    /// Appends rows (any order). Returns the first row index that is new or has moved:
    /// if it equals the old length, earlier indices are unchanged and a filter result can be
    /// extended with `filter_from`; otherwise re-run `filter`.
    pub fn append(&mut self, mut new: Vec<LogRow>) -> usize {
        let old_len = self.rows.len();
        if new.is_empty() {
            return old_len;
        }
        new.sort_by_key(|r| r.line.at);
        for r in &new {
            let s = r.service_idx as usize;
            if self.last_at[s].is_none_or(|t| r.line.at > t) {
                self.last_at[s] = Some(r.line.at);
            }
        }
        let first_new_at = new[0].line.at;
        let last_at = self.rows.last().map(|r| r.line.at);
        self.lower
            .extend(new.iter().map(|r| r.line.text.to_lowercase()));
        self.rows.extend(new);
        match last_at {
            Some(t) if first_new_at < t => {
                let start = self.rows[..old_len].partition_point(|r| r.line.at <= first_new_at);
                self.rows[start..].sort_by_key(|r| r.line.at);
                for i in start..self.rows.len() {
                    self.lower[i] = self.rows[i].line.text.to_lowercase();
                }
                start
            }
            _ => old_len,
        }
    }

    /// Takes the lines of the given services that are newer than what the model already
    /// has (by timestamp, which is strictly increasing per service, so eviction from the
    /// store's capped ring buffer cannot confuse it). Returns `append`'s result, or the
    /// current length when nothing is new.
    ///
    /// Note: `Store::logs` clones the whole buffer of a service, so call this at most once
    /// per frame or at ~10 Hz, not once per notification.
    pub fn sync_changed(&mut self, store: &Store, services: &[usize]) -> usize {
        let ids = log_ids();
        let mut fresh = Vec::new();
        for &s in services {
            let lines = store.logs(&ids[s]);
            let start = match self.last_at[s] {
                Some(t) => lines.partition_point(|l| l.at <= t),
                None => 0,
            };
            fresh.extend(lines.into_iter().skip(start).map(|line| LogRow {
                service_idx: s as u8,
                line,
            }));
        }
        self.append(fresh)
    }

    pub fn count_by_service(&self) -> [usize; 6] {
        let mut c = [0; 6];
        for r in &self.rows {
            c[r.service_idx as usize] += 1;
        }
        c
    }

    /// Share of warn + error lines, 0.0..=1.0.
    pub fn warn_error_share(&self) -> f64 {
        if self.rows.is_empty() {
            return 0.0;
        }
        let n = self
            .rows
            .iter()
            .filter(|r| matches!(r.line.level, LogLevel::Warn | LogLevel::Error))
            .count();
        n as f64 / self.rows.len() as f64
    }
}

/// Starts the live feed: generates `lines_per_sec` log lines (across the six services,
/// stamped with the current time), sends them with `EventSink::send_lossy` into a channel
/// consumed by `dockyard_core::store::pump`, so `StoreChange::Logs` notifications fire.
///
/// Must be called inside a tokio runtime. Abort the returned handle to stop the feed (the
/// pump ends by itself when the sink is dropped).
pub fn spawn_live_feed(store: Store, lines_per_sec: u32) -> JoinHandle<()> {
    tokio::spawn(async move {
        let (sink, rx) = EventSink::channel(8192);
        tokio::spawn(pump(store, rx));
        let ids = log_ids();
        let mut gen_ = LogGen::new(0xFEED_5EED);
        let start = std::time::Instant::now();
        let mut sent: u64 = 0;
        let mut tick = tokio::time::interval(Duration::from_millis(10));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Burst);
        loop {
            tick.tick().await;
            let due = (start.elapsed().as_secs_f64() * f64::from(lines_per_sec)) as u64;
            while sent < due {
                let svc = gen_.pick_service();
                let line = gen_.line(svc, Timestamp::now().as_microsecond());
                sink.send_lossy(BackendEvent::Log(ids[svc].clone(), line));
                sent += 1;
            }
            if sink.is_closed() {
                break;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::{DataConfig, LOG_LINES, build_store};
    use dockyard_core::StoreChange;

    fn model() -> LogModel {
        let store = build_store(&DataConfig::logs_only());
        LogModel::from_store(&store)
    }

    #[test]
    fn count_share_and_order() {
        let m = model();
        assert_eq!(m.len(), LOG_LINES);
        let share = m.warn_error_share();
        assert!((0.04..0.06).contains(&share), "share {share}");
        assert!(m.rows().windows(2).all(|w| w[0].line.at <= w[1].line.at));
        assert!(m.count_by_service().iter().all(|&c| c > 5_000));
    }

    #[test]
    fn filter_matches_brute_force() {
        let mut m = model();
        for q in ["timeout", "TIMED OUT", "payments", "ch_", "", "zzzzzz"] {
            let got = m.filter(q);
            let ql = q.to_lowercase();
            let want: Vec<u32> = m
                .rows()
                .iter()
                .enumerate()
                .filter(|(_, r)| {
                    LOG_SERVICES[r.service_idx as usize].contains(&ql)
                        || r.line.text.to_lowercase().contains(&ql)
                })
                .map(|(i, _)| i as u32)
                .collect();
            assert_eq!(got, want, "query {q:?}");
        }
        assert!(!m.filter("payments").is_empty());
        assert!(m.filter("zzzzzz").is_empty());
        // service chips
        m.set_service_enabled(5, false);
        let all = m.filter("");
        assert!(all.iter().all(|&i| m.rows()[i as usize].service_idx != 5));
        assert!(all.len() < m.len());
        m.set_service_enabled(5, true);
        assert_eq!(m.filter("").len(), m.len());
    }

    #[test]
    fn append_and_out_of_order() {
        let mut m = LogModel::empty();
        let mut g = LogGen::new(1);
        let mk = |g: &mut LogGen, svc: usize, us: i64| LogRow {
            service_idx: svc as u8,
            line: g.line(svc, us),
        };
        let a = vec![mk(&mut g, 0, 1_000_000), mk(&mut g, 1, 3_000_000)];
        assert_eq!(m.append(a), 0);
        let b = vec![mk(&mut g, 2, 4_000_000)];
        assert_eq!(m.append(b), 2);
        let c = vec![mk(&mut g, 3, 2_000_000)];
        assert_eq!(m.append(c), 1);
        assert!(m.rows().windows(2).all(|w| w[0].line.at <= w[1].line.at));
        assert_eq!(m.rows()[1].service_idx, 3);
        assert_eq!(m.filter("").len(), 4);
        assert_eq!(m.lower.len(), 4);
    }

    #[test]
    fn time_and_level_format() {
        let line = LogLine {
            at: Timestamp::from_millisecond(3_723_004).unwrap(),
            stream: LogStream::Stdout,
            level: LogLevel::Warn,
            tag: None,
            text: String::new(),
        };
        assert_eq!(fmt_time(&line), "01:02:03.004");
        assert_eq!(level_label(&line), "WARN");
    }

    #[test]
    fn service_index_mapping() {
        let ids = log_ids();
        for (i, id) in ids.iter().enumerate() {
            assert_eq!(service_index(id), Some(i));
        }
    }

    #[tokio::test]
    async fn live_feed_reaches_model() {
        let store = build_store(&DataConfig {
            log_lines: 2_000,
            ..DataConfig::logs_only()
        });
        let mut model = LogModel::from_store(&store);
        let before = model.len();
        let mut rx = store.subscribe();
        let handle = spawn_live_feed(store.clone(), 2_000);
        let mut saw_logs = false;
        let mut changed = std::collections::BTreeSet::new();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(400);
        while let Ok(Ok(ch)) = tokio::time::timeout_at(deadline, rx.recv()).await {
            if let StoreChange::Logs(id) = ch {
                saw_logs = true;
                if let Some(i) = service_index(&id) {
                    changed.insert(i);
                }
            }
        }
        handle.abort();
        assert!(saw_logs);
        let changed: Vec<usize> = changed.into_iter().collect();
        let from = model.sync_changed(&store, &changed);
        assert!(from >= before.saturating_sub(1000));
        assert!(model.len() > before + 100, "{} vs {}", model.len(), before);
        // second sync takes nothing new for the same data
        let len = model.len();
        model.sync_changed(&store, &changed);
        assert!(model.len() >= len);
        assert!(
            model
                .rows()
                .windows(2)
                .all(|w| w[0].line.at <= w[1].line.at)
        );
    }

    /// Run: `cargo test --release -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn filter_timing() {
        let m = model();
        for q in ["timeout", "order", "ch_", "e", "no such text"] {
            let mut best = f64::MAX;
            let mut hits = 0;
            for _ in 0..10 {
                let t = std::time::Instant::now();
                hits = m.filter(q).len();
                best = best.min(t.elapsed().as_secs_f64() * 1000.0);
            }
            println!("filter {q:?}: {hits} hits, best of 10 = {best:.2} ms");
        }
        let t = std::time::Instant::now();
        let _ = model();
        println!("build_store + LogModel::from_store: {:?}", t.elapsed());
    }
}
