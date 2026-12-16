//! Compose stack helpers: recent stacks persistence, project/file validation, and starter templates.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::connection::default_config_dir;

const SCHEMA_VERSION: u32 = 1;
const MAX_RECENT_STACKS: usize = 15;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn default_schema_version() -> u32 {
    SCHEMA_VERSION
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentStack {
    pub name: String,
    pub compose_file: PathBuf,
    pub workdir: PathBuf,
    #[serde(default)]
    pub last_opened_epoch_secs: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentStacks {
    #[serde(default = "default_schema_version")]
    pub version: u32,
    #[serde(default)]
    pub stacks: Vec<RecentStack>,
}

impl Default for RecentStacks {
    fn default() -> Self {
        Self {
            version: SCHEMA_VERSION,
            stacks: Vec::new(),
        }
    }
}

/// Path to the persisted recent local stacks list (`recent_stacks.json`).
pub fn default_recent_stacks_path() -> Option<PathBuf> {
    default_config_dir().map(|dir| dir.join("recent_stacks.json"))
}

impl RecentStacks {
    /// Load recent stacks from `path`. Missing files return an empty list.
    pub fn load_from(path: &Path) -> Result<Self, String> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => return Err(format!("reading {}: {err}", path.display())),
        };
        let mut parsed: Self = serde_json::from_str(&text)
            .map_err(|err| format!("parsing {}: {err}", path.display()))?;
        parsed.version = SCHEMA_VERSION;
        parsed.stacks.truncate(MAX_RECENT_STACKS);
        Ok(parsed)
    }

    /// Atomically persist recent stacks to `path`.
    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        let mut normalized = Self {
            version: SCHEMA_VERSION,
            stacks: self
                .stacks
                .iter()
                .take(MAX_RECENT_STACKS)
                .cloned()
                .collect(),
        };
        normalized.stacks.retain(|s| !s.name.trim().is_empty());

        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent)
            .map_err(|err| format!("creating {}: {err}", parent.display()))?;
        let json = serde_json::to_string_pretty(&normalized)
            .map_err(|err| format!("serializing recent stacks: {err}"))?;
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(".recent_stacks.json.tmp.{}.{seq}", std::process::id());
        let tmp_path = parent.join(tmp_name);
        let write_result = (|| -> std::io::Result<()> {
            let mut file = std::fs::File::create(&tmp_path)?;
            file.write_all(json.as_bytes())?;
            file.write_all(b"\n")?;
            file.flush()?;
            file.sync_all()?;
            Ok(())
        })();
        if let Err(err) = write_result {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(format!("writing {}: {err}", tmp_path.display()));
        }
        if let Err(err) = std::fs::rename(&tmp_path, path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(format!("replacing {}: {err}", path.display()));
        }
        Ok(())
    }

    /// Record or promote a stack to the top of the recent list, deduplicating by `compose_file`.
    pub fn record(&mut self, entry: RecentStack) {
        self.stacks
            .retain(|existing| existing.compose_file != entry.compose_file);
        self.stacks.insert(0, entry);
        self.stacks.truncate(MAX_RECENT_STACKS);
    }

    /// Remove a recent stack entry matching `compose_file`.
    pub fn remove(&mut self, compose_file: &Path) -> bool {
        let before = self.stacks.len();
        self.stacks
            .retain(|existing| existing.compose_file != compose_file);
        self.stacks.len() != before
    }
}

/// Validate a Compose stack project name (`[a-z0-9][a-z0-9_-]*`, 1..=63 chars).
pub fn validate_stack_project_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("Project name cannot be empty".into());
    }
    if name.len() > 63 {
        return Err("Project name must be 63 characters or fewer".into());
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return Err("Project name cannot be empty".into());
    };
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return Err("Project name must start with a lowercase letter or digit".into());
    }
    if !chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_') {
        return Err("Project name may only contain lowercase letters, digits, '-' and '_'".into());
    }
    Ok(())
}

/// Primary Compose file names checked when opening a stack directory.
pub const PRIMARY_COMPOSE_FILENAMES: &[&str] = &[
    "compose.yaml",
    "compose.yml",
    "docker-compose.yaml",
    "docker-compose.yml",
];

/// Override Compose file names checked alongside a primary Compose file.
pub const OVERRIDE_COMPOSE_FILENAMES: &[&str] = &[
    "compose.override.yaml",
    "compose.override.yml",
    "docker-compose.override.yaml",
    "docker-compose.override.yml",
];

/// Detect the primary Compose file inside `dir`.
pub fn detect_compose_file_in_dir(dir: &Path) -> Option<PathBuf> {
    PRIMARY_COMPOSE_FILENAMES
        .iter()
        .map(|name| dir.join(name))
        .find(|candidate| candidate.is_file())
}

/// Detect a sibling override Compose file inside `dir`, skipping `primary`.
pub fn detect_override_file_in_dir(dir: &Path, primary: &Path) -> Option<PathBuf> {
    OVERRIDE_COMPOSE_FILENAMES
        .iter()
        .map(|name| dir.join(name))
        .find(|candidate| candidate.is_file() && candidate != primary)
}

/// Whether `name` is an accepted primary Compose filename (basename only).
pub fn is_allowed_compose_filename(name: &str) -> bool {
    PRIMARY_COMPOSE_FILENAMES.contains(&name)
}

/// Whether `name` is an allowed sibling file created inside a stack directory (`.env`, override YAML, or `*.env`).
pub fn is_allowed_sibling_filename(name: &str) -> bool {
    if name == ".env" || OVERRIDE_COMPOSE_FILENAMES.contains(&name) {
        return true;
    }
    if name.len() > 64
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.chars().any(char::is_control)
    {
        return false;
    }
    let Some(stem) = name.strip_suffix(".env") else {
        return false;
    };
    !stem.is_empty()
        && stem
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StackTemplate {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub compose_yaml: &'static str,
    pub env_template: Option<&'static str>,
}

const TEMPLATES: &[StackTemplate] = &[
    StackTemplate {
        id: "blank",
        name: "Blank",
        description: "Minimal single-service stack",
        compose_yaml: "\
services:
  app:
    image: alpine:3.20
    command: [\"sleep\", \"infinity\"]
    restart: unless-stopped
",
        env_template: None,
    },
    StackTemplate {
        id: "nginx",
        name: "Nginx",
        description: "Static web server on port 8080",
        compose_yaml: "\
services:
  web:
    image: nginx:1.27-alpine
    ports:
      - \"8080:80\"
    restart: unless-stopped
    healthcheck:
      test: [\"CMD-SHELL\", \"wget -qO- http://127.0.0.1/ >/dev/null || exit 1\"]
      interval: 15s
      timeout: 3s
      retries: 3
",
        env_template: None,
    },
    StackTemplate {
        id: "postgres",
        name: "Postgres",
        description: "PostgreSQL 17 + named volume",
        compose_yaml: "\
services:
  db:
    image: postgres:17-alpine
    environment:
      POSTGRES_DB: ${POSTGRES_DB:-app}
      POSTGRES_USER: ${POSTGRES_USER:-app}
      POSTGRES_PASSWORD: ${POSTGRES_PASSWORD:-changeme}
    ports:
      - \"5432:5432\"
    volumes:
      - pgdata:/var/lib/postgresql/data
    restart: unless-stopped
    healthcheck:
      test: [\"CMD-SHELL\", \"pg_isready -U ${POSTGRES_USER:-app} -d ${POSTGRES_DB:-app}\"]
      interval: 10s
      timeout: 5s
      retries: 5

volumes:
  pgdata:
",
        env_template: Some(
            "\
POSTGRES_DB=app
POSTGRES_USER=app
POSTGRES_PASSWORD=changeme
",
        ),
    },
    StackTemplate {
        id: "redis",
        name: "Redis",
        description: "Redis 7 cache + persistence",
        compose_yaml: "\
services:
  redis:
    image: redis:7.4-alpine
    command: [\"redis-server\", \"--appendonly\", \"yes\"]
    ports:
      - \"6379:6379\"
    volumes:
      - redis_data:/data
    restart: unless-stopped
    healthcheck:
      test: [\"CMD\", \"redis-cli\", \"ping\"]
      interval: 10s
      timeout: 3s
      retries: 3

volumes:
  redis_data:
",
        env_template: None,
    },
    StackTemplate {
        id: "webapp",
        name: "Web + DB + Redis",
        description: "App + Postgres + Redis stack",
        compose_yaml: "\
services:
  api:
    image: caddy:2.8-alpine
    ports:
      - \"8080:80\"
    environment:
      DATABASE_URL: postgres://${POSTGRES_USER:-app}:${POSTGRES_PASSWORD:-changeme}@db:5432/${POSTGRES_DB:-app}
      REDIS_URL: redis://redis:6379
    depends_on:
      db:
        condition: service_healthy
      redis:
        condition: service_healthy
    restart: unless-stopped

  db:
    image: postgres:17-alpine
    environment:
      POSTGRES_DB: ${POSTGRES_DB:-app}
      POSTGRES_USER: ${POSTGRES_USER:-app}
      POSTGRES_PASSWORD: ${POSTGRES_PASSWORD:-changeme}
    volumes:
      - db_data:/var/lib/postgresql/data
    restart: unless-stopped
    healthcheck:
      test: [\"CMD-SHELL\", \"pg_isready -U ${POSTGRES_USER:-app} -d ${POSTGRES_DB:-app}\"]
      interval: 10s
      timeout: 5s
      retries: 5

  redis:
    image: redis:7.4-alpine
    volumes:
      - redis_data:/data
    restart: unless-stopped
    healthcheck:
      test: [\"CMD\", \"redis-cli\", \"ping\"]
      interval: 10s
      timeout: 3s
      retries: 3

volumes:
  db_data:
  redis_data:
",
        env_template: Some(
            "\
POSTGRES_DB=app
POSTGRES_USER=app
POSTGRES_PASSWORD=changeme
",
        ),
    },
];

/// Starter Compose templates offered by the New Stack wizard.
pub fn stack_templates() -> &'static [StackTemplate] {
    TEMPLATES
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "dockyard-stack-test-{label}-{}-{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn validates_project_names() {
        assert!(validate_stack_project_name("my-stack_1").is_ok());
        assert!(validate_stack_project_name("0demo").is_ok());
        assert!(validate_stack_project_name("").is_err());
        assert!(validate_stack_project_name("-demo").is_err());
        assert!(validate_stack_project_name("_demo").is_err());
        assert!(validate_stack_project_name("Demo").is_err());
        assert!(validate_stack_project_name("my stack").is_err());
        assert!(validate_stack_project_name(&"a".repeat(64)).is_err());
        assert!(validate_stack_project_name(&"a".repeat(63)).is_ok());
    }

    #[test]
    fn recent_stacks_roundtrips_dedups_caps_and_removes() {
        let dir = temp_dir("recent");
        let path = dir.join("recent_stacks.json");
        assert!(RecentStacks::load_from(&path).unwrap().stacks.is_empty());

        let mut recent = RecentStacks::default();
        for i in 0..20 {
            recent.record(RecentStack {
                name: format!("stack-{i}"),
                compose_file: PathBuf::from(format!("/stacks/stack-{i}/compose.yaml")),
                workdir: PathBuf::from(format!("/stacks/stack-{i}")),
                last_opened_epoch_secs: i as i64,
            });
        }
        assert_eq!(recent.stacks.len(), MAX_RECENT_STACKS);
        assert_eq!(recent.stacks[0].name, "stack-19");

        // Re-opening stack-10 promotes it without duplicating.
        recent.record(RecentStack {
            name: "stack-10".into(),
            compose_file: PathBuf::from("/stacks/stack-10/compose.yaml"),
            workdir: PathBuf::from("/stacks/stack-10"),
            last_opened_epoch_secs: 99,
        });
        assert_eq!(recent.stacks.len(), MAX_RECENT_STACKS);
        assert_eq!(recent.stacks[0].name, "stack-10");

        recent.save_to(&path).unwrap();
        let loaded = RecentStacks::load_from(&path).unwrap();
        assert_eq!(loaded, recent);

        assert!(recent.remove(Path::new("/stacks/stack-10/compose.yaml")));
        assert!(!recent.remove(Path::new("/stacks/missing/compose.yaml")));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_compose_and_override_files_and_validates_filenames() {
        let dir = temp_dir("detect");
        assert_eq!(detect_compose_file_in_dir(&dir), None);

        let dc = dir.join("docker-compose.yml");
        std::fs::write(&dc, "services:\n  app:\n    image: alpine\n").unwrap();
        assert_eq!(detect_compose_file_in_dir(&dir), Some(dc.clone()));
        assert_eq!(detect_override_file_in_dir(&dir, &dc), None);

        let primary = dir.join("compose.yaml");
        std::fs::write(&primary, "services:\n  app:\n    image: alpine\n").unwrap();
        assert_eq!(detect_compose_file_in_dir(&dir), Some(primary.clone()));

        let ov = dir.join("compose.override.yaml");
        std::fs::write(&ov, "services:\n  app:\n    ports: [\"8080:80\"]\n").unwrap();
        assert_eq!(detect_override_file_in_dir(&dir, &primary), Some(ov));

        assert!(is_allowed_compose_filename("compose.yaml"));
        assert!(!is_allowed_compose_filename("compose.override.yaml"));
        assert!(!is_allowed_compose_filename("../compose.yaml"));

        assert!(is_allowed_sibling_filename(".env"));
        assert!(is_allowed_sibling_filename("compose.override.yaml"));
        assert!(is_allowed_sibling_filename("stack.env"));
        assert!(!is_allowed_sibling_filename("../.env"));
        assert!(!is_allowed_sibling_filename("sub/.env"));
        assert!(!is_allowed_sibling_filename("compose.yaml"));
        assert!(!is_allowed_sibling_filename(".hidden.env"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn templates_have_valid_ids_and_yaml() {
        let list = stack_templates();
        assert_eq!(list.len(), 5);
        for tpl in list {
            assert!(!tpl.id.is_empty());
            assert!(!tpl.name.is_empty());
            assert!(tpl.compose_yaml.contains("services:"));
            assert!(!tpl.compose_yaml.contains(":latest"));
        }
    }
}
