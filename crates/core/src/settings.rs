//! Persisted workspace layout and user preferences (`settings.json`).
//!
//! Every struct tolerates missing and unknown fields so older and newer Dockyard builds can
//! read the same file. Invalid values are clamped to defaults on load.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

const SCHEMA_VERSION: u32 = 1;
/// Window positions further off-screen than this are ignored on load.
const MIN_POSITION: f32 = -10_000.;
pub const DEFAULT_LOG_TAIL: u32 = 200;
pub const MAX_LOG_TAIL: u32 = 10_000;
pub const DEFAULT_EXEC_SHELL: &str = "/bin/sh";
const MIN_INDENT: u8 = 1;
const MAX_INDENT: u8 = 8;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Errors from writing `settings.json`. Loading never fails: it falls back to defaults.
#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error("creating {}: {source}", path.display())]
    CreateDir {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("serializing settings: {0}")]
    Serialize(#[from] serde_json::Error),
    #[error("writing {}: {source}", path.display())]
    Write {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("replacing {}: {source}", path.display())]
    Replace {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub version: u32,
    pub window: WindowState,
    pub layout: LayoutState,
    pub logs: LogPrefs,
    pub exec: ExecPrefs,
    pub editor: EditorPrefs,
    pub safety: SafetyPrefs,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowState {
    pub width: f32,
    pub height: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub y: Option<f32>,
    pub maximized: bool,
}

/// Panel visibility and sizes. A `None` size means "use the built-in default".
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LayoutState {
    pub left_visible: bool,
    pub left_width: Option<f32>,
    pub inspector_visible: bool,
    pub inspector_width: Option<f32>,
    pub bottom_visible: bool,
    pub bottom_height: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LogPrefs {
    pub wrap: bool,
    pub timestamps: bool,
    /// Initial number of lines requested when following a container's logs.
    pub tail: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExecPrefs {
    /// Shell command line for Exec, split on whitespace (for example `/bin/bash -l`).
    pub default_shell: String,
    pub user: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EditorPrefs {
    pub indent: u8,
    pub soft_wrap: bool,
    pub yaml_lsp: bool,
    pub registry_lookups: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SafetyPrefs {
    pub confirm_destructive: bool,
    pub typed_confirm_on_production: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: SCHEMA_VERSION,
            window: WindowState::default(),
            layout: LayoutState::default(),
            logs: LogPrefs::default(),
            exec: ExecPrefs::default(),
            editor: EditorPrefs::default(),
            safety: SafetyPrefs::default(),
        }
    }
}

impl Default for WindowState {
    fn default() -> Self {
        Self {
            width: 1440.,
            height: 900.,
            x: None,
            y: None,
            maximized: false,
        }
    }
}

impl Default for LayoutState {
    fn default() -> Self {
        Self {
            left_visible: true,
            left_width: None,
            inspector_visible: true,
            inspector_width: None,
            bottom_visible: true,
            bottom_height: None,
        }
    }
}

impl Default for LogPrefs {
    fn default() -> Self {
        Self {
            wrap: false,
            timestamps: true,
            tail: DEFAULT_LOG_TAIL,
        }
    }
}

impl Default for ExecPrefs {
    fn default() -> Self {
        Self {
            default_shell: DEFAULT_EXEC_SHELL.into(),
            user: None,
        }
    }
}

impl Default for EditorPrefs {
    fn default() -> Self {
        Self {
            indent: 2,
            soft_wrap: false,
            yaml_lsp: true,
            registry_lookups: true,
        }
    }
}

impl Default for SafetyPrefs {
    fn default() -> Self {
        Self {
            confirm_destructive: true,
            typed_confirm_on_production: true,
        }
    }
}

fn positive(value: f32) -> Option<f32> {
    (value.is_finite() && value > 0.).then_some(value)
}

impl Settings {
    /// Replaces nonsensical values with defaults or limits. Called by [`Settings::load_from`].
    pub fn clamp(&mut self) {
        let defaults = WindowState::default();
        self.version = SCHEMA_VERSION;
        self.window.width = positive(self.window.width).unwrap_or(defaults.width);
        self.window.height = positive(self.window.height).unwrap_or(defaults.height);
        self.window.x = self
            .window
            .x
            .filter(|x| x.is_finite() && *x >= MIN_POSITION);
        self.window.y = self
            .window
            .y
            .filter(|y| y.is_finite() && *y >= MIN_POSITION);
        self.layout.left_width = self.layout.left_width.and_then(positive);
        self.layout.inspector_width = self.layout.inspector_width.and_then(positive);
        self.layout.bottom_height = self.layout.bottom_height.and_then(positive);
        if self.logs.tail == 0 {
            self.logs.tail = DEFAULT_LOG_TAIL;
        }
        self.logs.tail = self.logs.tail.min(MAX_LOG_TAIL);
        let shell = self.exec.default_shell.trim();
        self.exec.default_shell = if shell.is_empty() {
            DEFAULT_EXEC_SHELL.into()
        } else {
            shell.to_owned()
        };
        self.exec.user = self
            .exec
            .user
            .take()
            .map(|u| u.trim().to_owned())
            .filter(|u| !u.is_empty());
        self.editor.indent = self.editor.indent.clamp(MIN_INDENT, MAX_INDENT);
    }

    /// Loads settings from `path`. A missing file yields defaults silently; an unreadable or
    /// corrupt file yields defaults with a warning, and the corrupt file is moved to
    /// `<path>.bad` so a later save cannot overwrite it. Values are clamped.
    pub fn load_from(path: &Path) -> Self {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                let mut defaults = Self::default();
                defaults.clamp();
                return defaults;
            }
            Err(err) => {
                tracing::warn!(path = %path.display(), %err, "cannot read settings; using defaults");
                return Self::default();
            }
        };
        let mut settings = match serde_json::from_str::<Self>(&text) {
            Ok(settings) => settings,
            Err(err) => {
                tracing::warn!(path = %path.display(), %err, "corrupt settings; using defaults");
                quarantine_corrupt(path);
                Self::default()
            }
        };
        settings.clamp();
        settings
    }

    /// Atomically writes settings to `path` through a unique temporary file and a rename.
    pub fn save_to(&self, path: &Path) -> Result<(), SettingsError> {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent).map_err(|source| SettingsError::CreateDir {
            path: parent.to_path_buf(),
            source,
        })?;
        let mut normalized = self.clone();
        normalized.clamp();
        let json = serde_json::to_string_pretty(&normalized)?;
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_path = parent.join(format!(".settings.json.tmp.{}.{seq}", std::process::id()));
        let write = (|| -> std::io::Result<()> {
            let mut file = std::fs::File::create(&tmp_path)?;
            file.write_all(json.as_bytes())?;
            file.write_all(b"\n")?;
            file.flush()?;
            file.sync_all()
        })();
        if let Err(source) = write {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(SettingsError::Write {
                path: tmp_path,
                source,
            });
        }
        if let Err(source) = std::fs::rename(&tmp_path, path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(SettingsError::Replace {
                path: path.to_path_buf(),
                source,
            });
        }
        Ok(())
    }
}

/// Moves a corrupt settings file aside to `<name>.bad` so the next save does not overwrite the
/// user's original bytes. An existing `.bad` file is replaced. Failures are logged and ignored.
fn quarantine_corrupt(path: &Path) {
    let mut bad_name = path
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_else(|| "settings.json".into());
    bad_name.push(".bad");
    let bad = path.with_file_name(bad_name);
    let _ = std::fs::remove_file(&bad);
    if let Err(err) = std::fs::rename(path, &bad) {
        tracing::warn!(path = %path.display(), %err, "cannot move corrupt settings aside");
        return;
    }
    tracing::warn!(
        path = %path.display(),
        backup = %bad.display(),
        "moved corrupt settings aside"
    );
}

/// Path to the persisted settings file (`settings.json`) in the Dockyard config directory.
pub fn default_settings_path() -> Option<PathBuf> {
    crate::connection::default_config_dir().map(|dir| dir.join("settings.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "dockyard-settings-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn roundtrips_through_atomic_save() {
        let dir = temp_dir("roundtrip");
        let path = dir.join("settings.json");
        let mut settings = Settings::default();
        settings.window.x = Some(40.);
        settings.window.y = Some(-200.);
        settings.layout.left_width = Some(333.);
        settings.layout.bottom_visible = false;
        settings.logs.tail = 500;
        settings.logs.wrap = true;
        settings.exec.default_shell = "/bin/bash -l".into();
        settings.exec.user = Some("app".into());
        settings.editor.indent = 4;
        settings.safety.confirm_destructive = false;
        settings.save_to(&path).unwrap();
        assert_eq!(Settings::load_from(&path), settings);
        let entries: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, ["settings.json"], "no temp files left behind");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn missing_file_yields_defaults() {
        let dir = temp_dir("missing");
        assert_eq!(
            Settings::load_from(&dir.join("settings.json")),
            Settings::default()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn corrupt_file_yields_defaults() {
        let dir = temp_dir("corrupt");
        let path = dir.join("settings.json");
        std::fs::write(&path, "{ not json").unwrap();
        assert_eq!(Settings::load_from(&path), Settings::default());
        let bad = dir.join("settings.json.bad");
        assert_eq!(std::fs::read(&bad).unwrap(), b"{ not json");
        assert!(!path.exists(), "corrupt original is moved aside");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn corrupt_file_replaces_older_bad_backup() {
        let dir = temp_dir("corrupt-bad");
        let path = dir.join("settings.json");
        let bad = dir.join("settings.json.bad");
        std::fs::write(&bad, "old backup").unwrap();
        std::fs::write(&path, "[broken").unwrap();
        assert_eq!(Settings::load_from(&path), Settings::default());
        assert_eq!(std::fs::read(&bad).unwrap(), b"[broken");
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn partial_json_with_unknown_fields_keeps_known_values() {
        let dir = temp_dir("partial");
        let path = dir.join("settings.json");
        std::fs::write(
            &path,
            r#"{"window":{"width":1000,"future":true},"logs":{"wrap":true},"mystery":[1,2]}"#,
        )
        .unwrap();
        let loaded = Settings::load_from(&path);
        assert_eq!(loaded.window.width, 1000.);
        assert_eq!(loaded.window.height, 900.);
        assert!(loaded.logs.wrap);
        assert!(loaded.logs.timestamps);
        assert_eq!(loaded.logs.tail, DEFAULT_LOG_TAIL);
        assert_eq!(loaded.exec.default_shell, "/bin/sh");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn clamps_nonsensical_values() {
        let mut settings = Settings::default();
        settings.window.width = -5.;
        settings.window.height = 0.;
        settings.window.x = Some(-20_000.);
        settings.window.y = Some(f32::NAN);
        settings.layout.left_width = Some(0.);
        settings.layout.inspector_width = Some(-1.);
        settings.layout.bottom_height = Some(250.);
        settings.logs.tail = 0;
        settings.exec.default_shell = "   ".into();
        settings.exec.user = Some("  ".into());
        settings.editor.indent = 0;
        settings.clamp();
        assert_eq!(settings.window.width, 1440.);
        assert_eq!(settings.window.height, 900.);
        assert_eq!(settings.window.x, None);
        assert_eq!(settings.window.y, None);
        assert_eq!(settings.layout.left_width, None);
        assert_eq!(settings.layout.inspector_width, None);
        assert_eq!(settings.layout.bottom_height, Some(250.));
        assert_eq!(settings.logs.tail, DEFAULT_LOG_TAIL);
        assert_eq!(settings.exec.default_shell, "/bin/sh");
        assert_eq!(settings.exec.user, None);
        assert_eq!(settings.editor.indent, 1);

        settings.logs.tail = 1_000_000;
        settings.editor.indent = 200;
        settings.clamp();
        assert_eq!(settings.logs.tail, MAX_LOG_TAIL);
        assert_eq!(settings.editor.indent, 8);
    }
}
