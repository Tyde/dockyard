use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Local text file with a saved baseline shared between editor and command workers.
#[derive(Clone)]
pub struct TrackedFile {
    path: PathBuf,
    baseline: Arc<Mutex<String>>,
}

impl TrackedFile {
    pub fn new(path: PathBuf, initial: String) -> Self {
        Self {
            path,
            baseline: Arc::new(Mutex::new(initial)),
        }
    }

    /// Create a brand-new Compose or sibling file atomically, refusing to overwrite existing files.
    pub fn create_new(path: PathBuf, content: String) -> Result<Self, String> {
        if !path.is_absolute() {
            return Err("File path must be absolute".into());
        }
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| "File has no parent directory".to_owned())?;
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("Cannot create stack directory: {error}"))?;
        let mut file = match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err("File already exists — refusing to overwrite".into());
            }
            Err(err) => {
                return Err(format!("Cannot create file {}: {err}", path.display()));
            }
        };
        if let Err(err) = file
            .write_all(content.as_bytes())
            .and_then(|_| file.sync_all())
        {
            let _ = std::fs::remove_file(&path);
            return Err(format!("Could not write file {}: {err}", path.display()));
        }
        Ok(Self::new(path, content))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn baseline(&self) -> String {
        self.baseline
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Write `updated` atomically if the file on disk still matches our last baseline.
    pub fn save(&self, updated: &str) -> Result<(), String> {
        if !self.path.is_absolute() {
            return Err("File path must be absolute".into());
        }
        let parent = self
            .path
            .parent()
            .ok_or_else(|| "File has no parent directory".to_owned())?;
        let mut baseline = self.baseline.lock().unwrap_or_else(|e| e.into_inner());
        let disk = std::fs::read_to_string(&self.path)
            .map_err(|error| format!("Cannot read file: {error}"))?;
        if disk != *baseline {
            return Err(
                "File changed on disk since it was opened. Reopen it before saving.".into(),
            );
        }
        if updated == *baseline {
            return Ok(());
        }
        let pid = std::process::id();
        let (temp, mut file) = loop {
            let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let candidate = parent.join(format!(".dockyard-save-{pid}-{seq}.tmp"));
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate)
            {
                Ok(file) => break (candidate, file),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    return Err(format!("Cannot create temporary file: {err}"));
                }
            }
        };
        let write_result = (|| -> std::io::Result<()> {
            file.write_all(updated.as_bytes())?;
            file.sync_all()?;
            if let Ok(meta) = std::fs::metadata(&self.path) {
                let _ = file.set_permissions(meta.permissions());
            }
            drop(file);
            std::fs::rename(&temp, &self.path)?;
            Ok(())
        })();
        if let Err(error) = write_result {
            let _ = std::fs::remove_file(&temp);
            return Err(format!("Could not save file: {error}"));
        }
        *baseline = updated.to_owned();
        Ok(())
    }
}
