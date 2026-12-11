//! Identifiers shared by all backends and the UI.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Kind of a resource in the unified tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceKind {
    Container,
    ComposeProject,
    ComposeService,
    Image,
    Volume,
    Network,
    Context,
    Namespace,
    Deployment,
    StatefulSet,
    Pod,
    Service,
    Ingress,
    ConfigMap,
    Secret,
    Event,
}

/// Identifies one backend instance, e.g. `docker:local` or `k8s:prod-eu-1`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct BackendId(pub String);

impl fmt::Display for BackendId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Globally unique resource identifier.
///
/// Key conventions: container = container id; compose project = project name;
/// compose service = `project/service`; image/volume/network = id or name;
/// context/namespace = name; namespaced k8s objects = `namespace/name`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ResourceId {
    pub backend: BackendId,
    pub kind: ResourceKind,
    pub key: String,
}

impl ResourceId {
    pub fn new(backend: &BackendId, kind: ResourceKind, key: impl Into<String>) -> Self {
        Self {
            backend: backend.clone(),
            kind,
            key: key.into(),
        }
    }
}

/// Identifies a command so its `CommandDone` can be matched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CommandId(pub u64);

/// Identifies an interactive exec session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ExecSessionId(pub u64);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_id_display() {
        assert_eq!(BackendId("docker:local".into()).to_string(), "docker:local");
    }
}
