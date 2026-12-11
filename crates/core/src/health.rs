//! Health of a resource and its coarse classification for colouring.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Health {
    Running,
    Healthy,
    Starting,
    Restarting,
    Degraded {
        ready: u32,
        want: u32,
    },
    Exited {
        code: i64,
        oom: bool,
    },
    CrashLoop {
        restarts: u32,
    },
    /// Finished pods/jobs.
    Completed,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthClass {
    Ok,
    Warn,
    Error,
    Neutral,
}

impl Health {
    pub fn class(&self) -> HealthClass {
        match self {
            Health::Running | Health::Healthy => HealthClass::Ok,
            Health::Starting | Health::Restarting | Health::Degraded { .. } => HealthClass::Warn,
            Health::Exited { .. } | Health::CrashLoop { .. } => HealthClass::Error,
            Health::Completed | Health::Unknown => HealthClass::Neutral,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes() {
        assert_eq!(Health::Healthy.class(), HealthClass::Ok);
        assert_eq!(Health::Completed.class(), HealthClass::Neutral);
        assert_eq!(Health::Restarting.class(), HealthClass::Warn);
        assert_eq!(
            Health::Degraded { ready: 2, want: 3 }.class(),
            HealthClass::Warn
        );
        assert_eq!(
            Health::Exited {
                code: 137,
                oom: true
            }
            .class(),
            HealthClass::Error
        );
        assert_eq!(
            Health::CrashLoop { restarts: 6 }.class(),
            HealthClass::Error
        );
        assert_eq!(Health::Unknown.class(), HealthClass::Neutral);
    }
}
