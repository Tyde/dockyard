//! Identical measurement helpers for both spikes.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Map, Value, json};

/// Records frame durations and reports percentiles (nearest-rank).
#[derive(Debug, Default, Clone)]
pub struct FrameStats {
    ms: Vec<f64>,
}

impl FrameStats {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, d: Duration) {
        self.ms.push(d.as_secs_f64() * 1000.0);
    }

    pub fn push_ms(&mut self, ms: f64) {
        self.ms.push(ms);
    }

    pub fn count(&self) -> usize {
        self.ms.len()
    }

    pub fn mean_ms(&self) -> f64 {
        if self.ms.is_empty() {
            return 0.0;
        }
        self.ms.iter().sum::<f64>() / self.ms.len() as f64
    }

    pub fn max_ms(&self) -> f64 {
        self.ms.iter().copied().fold(0.0, f64::max)
    }

    /// Nearest-rank percentile, `p` in 0..=100. 0.0 when empty.
    pub fn percentile(&self, p: f64) -> f64 {
        if self.ms.is_empty() {
            return 0.0;
        }
        let mut v = self.ms.clone();
        v.sort_by(f64::total_cmp);
        let rank = ((p / 100.0) * v.len() as f64).ceil() as usize;
        v[rank.clamp(1, v.len()) - 1]
    }

    pub fn p50(&self) -> f64 {
        self.percentile(50.0)
    }

    pub fn p95(&self) -> f64 {
        self.percentile(95.0)
    }

    pub fn p99(&self) -> f64 {
        self.percentile(99.0)
    }
}

/// Resident set size of this process in MB (macOS/Linux via `ps`). 0.0 if unavailable.
pub fn rss_mb() -> f64 {
    let pid = std::process::id().to_string();
    std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &pid])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.trim().parse::<f64>().ok())
        .map(|kb| kb / 1024.0)
        .unwrap_or(0.0)
}

#[derive(Debug, Clone)]
pub struct BenchResult {
    /// "gpui" or "iced".
    pub framework: String,
    /// "tree", "logs" or "editor".
    pub screen: String,
    pub startup_ms: f64,
    pub frame_p50_ms: f64,
    pub frame_p95_ms: f64,
    pub frame_p99_ms: f64,
    pub rss_mb: f64,
    /// Screen specific numbers: `filter_ms`, `keystroke_p95_ms`, `reparse_ms`, ...
    pub extra: Map<String, Value>,
}

impl BenchResult {
    pub fn new(framework: &str, screen: &str) -> Self {
        Self {
            framework: framework.into(),
            screen: screen.into(),
            startup_ms: 0.0,
            frame_p50_ms: 0.0,
            frame_p95_ms: 0.0,
            frame_p99_ms: 0.0,
            rss_mb: 0.0,
            extra: Map::new(),
        }
    }

    /// Fills the frame percentiles from `stats` and the RSS from the running process.
    pub fn with_stats(mut self, startup_ms: f64, stats: &FrameStats) -> Self {
        self.startup_ms = startup_ms;
        self.frame_p50_ms = stats.p50();
        self.frame_p95_ms = stats.p95();
        self.frame_p99_ms = stats.p99();
        self.rss_mb = rss_mb();
        self.extra
            .insert("frame_count".into(), json!(stats.count()));
        self.extra
            .insert("frame_mean_ms".into(), json!(stats.mean_ms()));
        self.extra
            .insert("frame_max_ms".into(), json!(stats.max_ms()));
        self
    }

    pub fn to_json(&self) -> Value {
        json!({
            "framework": self.framework,
            "screen": self.screen,
            "startup_ms": self.startup_ms,
            "frame_p50_ms": self.frame_p50_ms,
            "frame_p95_ms": self.frame_p95_ms,
            "frame_p99_ms": self.frame_p99_ms,
            "rss_mb": self.rss_mb,
            "extra": Value::Object(self.extra.clone()),
        })
    }

    /// `spikes/results/` (resolved relative to this crate).
    pub fn default_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../results")
    }

    /// Writes `<dir>/<framework>-<screen>.json` (dir defaults to `spikes/results`).
    pub fn write(&self, dir: Option<&Path>) -> std::io::Result<PathBuf> {
        let dir = dir.map(Path::to_path_buf).unwrap_or_else(Self::default_dir);
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{}-{}.json", self.framework, self.screen));
        let body = serde_json::to_string_pretty(&self.to_json()).map_err(std::io::Error::other)?;
        std::fs::write(&path, body + "\n")?;
        Ok(path)
    }
}

pub const SCROLL_STEPS_PER_SEC: u32 = 60;
pub const SCROLL_SECONDS: u32 = 10;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollStep {
    pub index: u32,
    /// Time since the start of the script.
    pub t_ms: u32,
    /// Fractional offset of the first visible row (0 ..= total_rows - viewport_rows).
    pub offset_rows: f64,
}

impl ScrollStep {
    pub fn first_row(&self) -> usize {
        self.offset_rows.round() as usize
    }
}

/// 10 s at 60 steps/s (600 steps): constant-speed triangle wave, to the end of the list
/// during the first half and back to the top during the second half.
pub fn scroll_script(total_rows: usize, viewport_rows: usize) -> Vec<ScrollStep> {
    let total = SCROLL_STEPS_PER_SEC * SCROLL_SECONDS;
    let max = total_rows.saturating_sub(viewport_rows) as f64;
    (0..total)
        .map(|i| {
            let frac = 1.0 - (2.0 * f64::from(i) / f64::from(total - 1) - 1.0).abs();
            ScrollStep {
                index: i,
                t_ms: i * 1000 / SCROLL_STEPS_PER_SEC,
                offset_rows: max * frac,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentile_math() {
        let mut s = FrameStats::new();
        for i in 1..=100 {
            s.push_ms(f64::from(i));
        }
        assert_eq!(s.count(), 100);
        assert_eq!(s.p50(), 50.0);
        assert_eq!(s.p95(), 95.0);
        assert_eq!(s.p99(), 99.0);
        assert_eq!(s.percentile(100.0), 100.0);
        assert_eq!(s.percentile(0.0), 1.0);
        assert!((s.mean_ms() - 50.5).abs() < 1e-9);
        assert_eq!(s.max_ms(), 100.0);
        let mut one = FrameStats::new();
        one.push(Duration::from_millis(4));
        assert_eq!(one.p99(), 4.0);
        assert_eq!(FrameStats::new().p95(), 0.0);
    }

    #[test]
    fn percentile_unsorted_input() {
        let mut s = FrameStats::new();
        for v in [9.0, 1.0, 5.0, 3.0, 7.0] {
            s.push_ms(v);
        }
        assert_eq!(s.p50(), 5.0);
        assert_eq!(s.p95(), 9.0);
    }

    #[test]
    fn scroll_plan() {
        let s = scroll_script(2000, 40);
        assert_eq!(s.len(), 600);
        assert_eq!(s[0].offset_rows, 0.0);
        assert!((s[299].offset_rows - 1960.0).abs() < 5.0);
        assert!((s[299].offset_rows - s[300].offset_rows).abs() < 1e-9);
        let step = s[1].offset_rows - s[0].offset_rows;
        assert!((s[200].offset_rows - s[199].offset_rows - step).abs() < 1e-9);
        assert!((s[400].offset_rows - s[401].offset_rows - step).abs() < 1e-9);
        assert!(s[599].offset_rows.abs() < 1e-9);
        assert_eq!(s[599].t_ms, 9983);
        assert!(
            s[..300]
                .windows(2)
                .all(|w| w[1].offset_rows > w[0].offset_rows)
        );
        assert!(
            s[300..]
                .windows(2)
                .all(|w| w[1].offset_rows < w[0].offset_rows)
        );
        assert_eq!(scroll_script(10, 40)[100].offset_rows, 0.0);
    }

    #[test]
    fn result_json_and_write() {
        let mut stats = FrameStats::new();
        stats.push_ms(2.0);
        let mut r = BenchResult::new("test", "tree").with_stats(12.5, &stats);
        r.extra.insert("filter_ms".into(), json!(3.2));
        let v = r.to_json();
        assert_eq!(v["framework"], "test");
        assert_eq!(v["startup_ms"], 12.5);
        assert_eq!(v["frame_p95_ms"], 2.0);
        assert_eq!(v["extra"]["filter_ms"], 3.2);
        assert!(r.rss_mb > 0.0);
        let dir = std::env::temp_dir().join(format!("spike-data-{}", std::process::id()));
        let p = r.write(Some(&dir)).unwrap();
        assert!(p.ends_with("test-tree.json"));
        let back: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        assert_eq!(back, v);
        let _ = std::fs::remove_dir_all(dir);
    }
}
