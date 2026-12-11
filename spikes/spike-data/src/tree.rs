//! Framework-neutral flattened tree model over the `Store`.
//!
//! Structure: backend root -> store roots (compose projects / contexts directly, other
//! kinds in type folders) -> children by `parent`. Namespaces group their children into
//! type folders by `ResourceKind` (folders are UI grouping, not store nodes).

use std::collections::HashSet;
use std::sync::Arc;

use dockyard_core::{ConnState, Health, HealthClass, ResourceId, ResourceKind, Store};

/// Handle of a node in the model (index into an internal arena).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeKey(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowKind {
    Backend,
    /// Type folder, e.g. "Pods".
    Folder(ResourceKind),
    Resource(ResourceKind),
}

#[derive(Debug, Clone)]
pub struct Row {
    pub key: NodeKey,
    pub depth: usize,
    pub label: Arc<str>,
    pub status_text: Arc<str>,
    pub health_class: Option<HealthClass>,
    pub has_children: bool,
    pub expanded: bool,
    pub kind: RowKind,
}

struct Node {
    label: Arc<str>,
    status: Arc<str>,
    class: Option<HealthClass>,
    parent: Option<NodeKey>,
    children: Vec<NodeKey>,
    kind: RowKind,
    id: Option<ResourceId>,
}

/// Mockup-style status text: `healthy`, `restarting`, `exited 137`, `2/3`, `crashloop (6)`.
pub fn status_text(h: &Health) -> String {
    match h {
        Health::Running => "running".into(),
        Health::Healthy => "healthy".into(),
        Health::Starting => "starting".into(),
        Health::Restarting => "restarting".into(),
        Health::Degraded { ready, want } => format!("{ready}/{want}"),
        Health::Exited { code, oom } => {
            if *oom {
                format!("exited {code} (oom)")
            } else {
                format!("exited {code}")
            }
        }
        Health::CrashLoop { restarts } => format!("crashloop ({restarts})"),
        Health::Completed => "completed".into(),
        Health::Unknown => String::new(),
    }
}

fn folder_label(k: ResourceKind) -> &'static str {
    match k {
        ResourceKind::Container => "Containers",
        ResourceKind::ComposeProject => "Compose projects",
        ResourceKind::ComposeService => "Compose services",
        ResourceKind::Image => "Images",
        ResourceKind::Volume => "Volumes",
        ResourceKind::Network => "Networks",
        ResourceKind::Context => "Contexts",
        ResourceKind::Namespace => "Namespaces",
        ResourceKind::Deployment => "Deployments",
        ResourceKind::StatefulSet => "StatefulSets",
        ResourceKind::Pod => "Pods",
        ResourceKind::Service => "Services",
        ResourceKind::Ingress => "Ingresses",
        ResourceKind::ConfigMap => "ConfigMaps",
        ResourceKind::Secret => "Secrets",
        ResourceKind::Event => "Events",
    }
}

pub struct TreeModel {
    nodes: Vec<Node>,
    roots: Vec<NodeKey>,
    expanded: HashSet<NodeKey>,
    rows: Vec<Row>,
    selected: Option<NodeKey>,
}

impl TreeModel {
    /// Builds the node arena from the store. Backend roots start expanded.
    pub fn from_store(store: &Store) -> Self {
        let mut m = Self {
            nodes: Vec::new(),
            roots: Vec::new(),
            expanded: HashSet::new(),
            rows: Vec::new(),
            selected: None,
        };
        for b in store.backends() {
            let (status, class) = match store.connection(&b) {
                Some(ConnState::Connected { server, version }) => {
                    (format!("{server} {version}"), HealthClass::Ok)
                }
                Some(ConnState::Disconnected { reason }) => (reason, HealthClass::Error),
                Some(ConnState::Connecting) => ("connecting".into(), HealthClass::Warn),
                None => (String::new(), HealthClass::Neutral),
            };
            let root = m.push(Node {
                label: b.0.as_str().into(),
                status: status.into(),
                class: Some(class),
                parent: None,
                children: Vec::new(),
                kind: RowKind::Backend,
                id: None,
            });
            m.roots.push(root);
            m.expanded.insert(root);
            let ids = store.roots(&b);
            m.add_children(store, root, ids, |k| {
                !matches!(k, ResourceKind::ComposeProject | ResourceKind::Context)
            });
        }
        m.rebuild_visible();
        m
    }

    fn push(&mut self, n: Node) -> NodeKey {
        let key = NodeKey(self.nodes.len() as u32);
        self.nodes.push(n);
        key
    }

    /// Adds `ids` below `parent`; kinds for which `group` is true go into type folders.
    fn add_children(
        &mut self,
        store: &Store,
        parent: NodeKey,
        ids: Vec<ResourceId>,
        group: impl Fn(ResourceKind) -> bool,
    ) {
        // `ids` is sorted by (kind, name), so equal kinds are contiguous.
        let mut i = 0;
        while i < ids.len() {
            let kind = ids[i].kind;
            let mut j = i;
            while j < ids.len() && ids[j].kind == kind {
                j += 1;
            }
            let run = &ids[i..j];
            let target = if group(kind) {
                let f = self.push(Node {
                    label: folder_label(kind).into(),
                    status: run.len().to_string().into(),
                    class: None,
                    parent: Some(parent),
                    children: Vec::new(),
                    kind: RowKind::Folder(kind),
                    id: None,
                });
                self.nodes[parent.0 as usize].children.push(f);
                f
            } else {
                parent
            };
            for id in run {
                self.add_resource(store, target, id);
            }
            i = j;
        }
    }

    fn add_resource(&mut self, store: &Store, parent: NodeKey, id: &ResourceId) {
        let Some(snap) = store.get(id) else { return };
        let key = self.push(Node {
            label: snap.name.as_str().into(),
            status: status_text(&snap.health).into(),
            class: Some(snap.health.class()),
            parent: Some(parent),
            children: Vec::new(),
            kind: RowKind::Resource(id.kind),
            id: Some(id.clone()),
        });
        self.nodes[parent.0 as usize].children.push(key);
        let kids = store.children(id);
        if !kids.is_empty() {
            let by_folder = id.kind == ResourceKind::Namespace;
            self.add_children(store, key, kids, |_| by_folder);
        }
    }

    // ---- queries -------------------------------------------------------------------

    /// Total nodes (backend roots + folders + resources), expanded or not.
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    pub fn visible_rows(&self) -> &[Row] {
        &self.rows
    }

    pub fn expanded(&self) -> &HashSet<NodeKey> {
        &self.expanded
    }

    pub fn is_expanded(&self, key: NodeKey) -> bool {
        self.expanded.contains(&key)
    }

    pub fn selected(&self) -> Option<NodeKey> {
        self.selected
    }

    /// Index of the selection in `visible_rows()`.
    pub fn selected_index(&self) -> Option<usize> {
        let s = self.selected?;
        self.rows.iter().position(|r| r.key == s)
    }

    /// The store resource behind a node (`None` for backend roots and folders).
    pub fn resource_id(&self, key: NodeKey) -> Option<&ResourceId> {
        self.nodes.get(key.0 as usize)?.id.as_ref()
    }

    pub fn parent(&self, key: NodeKey) -> Option<NodeKey> {
        self.nodes.get(key.0 as usize)?.parent
    }

    // ---- mutation --------------------------------------------------------------------

    /// Rebuilds the flattened rows from the expansion state. Reuses the row buffer.
    pub fn rebuild_visible(&mut self) {
        let mut rows = std::mem::take(&mut self.rows);
        rows.clear();
        for &r in &self.roots {
            self.flatten(r, 0, &mut rows);
        }
        self.rows = rows;
    }

    fn flatten(&self, key: NodeKey, depth: usize, out: &mut Vec<Row>) {
        let n = &self.nodes[key.0 as usize];
        let has_children = !n.children.is_empty();
        let expanded = has_children && self.expanded.contains(&key);
        out.push(Row {
            key,
            depth,
            label: n.label.clone(),
            status_text: n.status.clone(),
            health_class: n.class,
            has_children,
            expanded,
            kind: n.kind,
        });
        if expanded {
            for &c in &n.children {
                self.flatten(c, depth + 1, out);
            }
        }
    }

    pub fn toggle(&mut self, key: NodeKey) {
        let Some(n) = self.nodes.get(key.0 as usize) else {
            return;
        };
        if n.children.is_empty() {
            return;
        }
        if !self.expanded.remove(&key) {
            self.expanded.insert(key);
        }
        self.after_change();
    }

    pub fn expand_all(&mut self) {
        self.expanded = (0..self.nodes.len() as u32)
            .map(NodeKey)
            .filter(|k| !self.nodes[k.0 as usize].children.is_empty())
            .collect();
        self.after_change();
    }

    /// Collapses everything, including backend roots.
    pub fn collapse_all(&mut self) {
        self.expanded.clear();
        self.after_change();
    }

    fn after_change(&mut self) {
        self.rebuild_visible();
        // A hidden selection moves to its nearest visible ancestor.
        if let Some(mut s) = self.selected {
            while !self.rows.iter().any(|r| r.key == s) {
                match self.nodes[s.0 as usize].parent {
                    Some(p) => s = p,
                    None => break,
                }
            }
            self.selected = Some(s);
        }
    }

    pub fn select(&mut self, key: NodeKey) {
        if (key.0 as usize) < self.nodes.len() {
            self.selected = Some(key);
        }
    }

    pub fn select_index(&mut self, idx: usize) {
        if let Some(r) = self.rows.get(idx) {
            self.selected = Some(r.key);
        }
    }

    /// Down arrow.
    pub fn select_next(&mut self) {
        match self.selected_index() {
            None => self.select_index(0),
            Some(i) if i + 1 < self.rows.len() => self.select_index(i + 1),
            Some(_) => {}
        }
    }

    /// Up arrow.
    pub fn select_prev(&mut self) {
        match self.selected_index() {
            None => self.select_index(0),
            Some(i) if i > 0 => self.select_index(i - 1),
            Some(_) => {}
        }
    }

    /// Left arrow: collapse if expanded, otherwise select the parent.
    pub fn select_parent(&mut self) {
        let Some(s) = self.selected else { return };
        if self.expanded.contains(&s) {
            self.toggle(s);
        } else if let Some(p) = self.nodes[s.0 as usize].parent {
            self.selected = Some(p);
        }
    }

    /// Right arrow: expand if collapsed, otherwise select the first child.
    pub fn expand_or_child(&mut self) {
        let Some(s) = self.selected else { return };
        let n = &self.nodes[s.0 as usize];
        let Some(&first) = n.children.first() else {
            return;
        };
        if self.expanded.contains(&s) {
            self.selected = Some(first);
        } else {
            self.toggle(s);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::{DataConfig, build_store};

    fn model() -> TreeModel {
        TreeModel::from_store(&build_store(&DataConfig::tree_only()))
    }

    #[test]
    fn counts() {
        let mut m = model();
        assert!(m.node_count() >= 2000, "{}", m.node_count());
        // Initially only backend roots are expanded.
        let top = m.visible_rows().len();
        assert!(top < 30, "{top}");
        assert!(m.visible_rows().iter().all(|r| r.depth <= 1));
        m.expand_all();
        assert_eq!(m.visible_rows().len(), m.node_count());
        m.collapse_all();
        assert_eq!(m.visible_rows().len(), 3);
    }

    #[test]
    fn expand_collapse_and_status_text() {
        let mut m = model();
        let docker = m.visible_rows()[0].clone();
        assert_eq!(&*docker.label, "docker:local");
        assert_eq!(&*docker.status_text, "Docker Engine 27.3");
        // dev-stack compose project is directly below the backend root
        let proj = m
            .visible_rows()
            .iter()
            .find(|r| &*r.label == "dev-stack")
            .cloned()
            .unwrap();
        assert_eq!(proj.depth, 1);
        assert!(proj.has_children && !proj.expanded);
        let before = m.visible_rows().len();
        m.toggle(proj.key);
        assert_eq!(m.visible_rows().len(), before + 5);
        m.toggle(proj.key);
        assert_eq!(m.visible_rows().len(), before);
        m.expand_all();
        let texts: Vec<String> = m
            .visible_rows()
            .iter()
            .map(|r| r.status_text.to_string())
            .collect();
        for want in [
            "healthy",
            "restarting",
            "exited 137 (oom)",
            "2/3",
            "crashloop (6)",
        ] {
            assert!(texts.iter().any(|t| t == want), "missing {want}");
        }
        // pods sit in a folder under the namespace, which sits under the context
        let pod = m
            .visible_rows()
            .iter()
            .find(|r| &*r.label == "payments-7f9c-x2kq")
            .cloned()
            .unwrap();
        assert_eq!(pod.kind, RowKind::Resource(ResourceKind::Pod));
        // backend(0) > context(1) > namespace(2) > folder(3) > pod(4)
        assert_eq!(pod.depth, 4);
        let folder = m.parent(pod.key).unwrap();
        assert!(matches!(
            m.visible_rows()
                .iter()
                .find(|r| r.key == folder)
                .unwrap()
                .kind,
            RowKind::Folder(ResourceKind::Pod)
        ));
        assert!(m.resource_id(pod.key).is_some());
    }

    #[test]
    fn arrow_navigation() {
        let mut m = model();
        m.select_next();
        assert_eq!(m.selected_index(), Some(0));
        m.select_next();
        assert_eq!(m.selected_index(), Some(1));
        m.select_prev();
        m.select_prev();
        assert_eq!(m.selected_index(), Some(0));
        // right on expanded root -> first child
        m.expand_or_child();
        assert_eq!(m.selected_index(), Some(1));
        // right on collapsed node expands, again goes to first child
        let key = m.selected().unwrap();
        assert!(!m.is_expanded(key));
        m.expand_or_child();
        assert!(m.is_expanded(key));
        assert_eq!(m.selected(), Some(key));
        m.expand_or_child();
        assert_eq!(m.selected_index(), Some(2));
        // left goes to parent, left again collapses the (expanded) parent
        m.select_parent();
        assert_eq!(m.selected(), Some(key));
        m.select_parent();
        assert!(!m.is_expanded(key));
        assert_eq!(m.selected(), Some(key));
        m.select_parent();
        assert_eq!(m.selected_index(), Some(0));
        // collapsing everything keeps the selection on a visible row
        m.expand_all();
        m.select_index(500);
        m.collapse_all();
        let idx = m.selected_index().unwrap();
        assert_eq!(m.visible_rows()[idx].kind, RowKind::Backend);
        // clamped at the ends
        m.select_index(0);
        m.select_prev();
        assert_eq!(m.selected_index(), Some(0));
    }

    /// Run: `cargo test --release -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn rebuild_timing() {
        let mut m = model();
        m.expand_all();
        let n = m.visible_rows().len();
        let mut best = f64::MAX;
        let mut total = 0.0;
        for _ in 0..200 {
            let t = std::time::Instant::now();
            m.rebuild_visible();
            let d = t.elapsed().as_secs_f64() * 1000.0;
            best = best.min(d);
            total += d;
        }
        println!(
            "rebuild_visible, {n} rows all expanded: best {best:.3} ms, mean {:.3} ms",
            total / 200.0
        );
        let t = std::time::Instant::now();
        m.toggle(NodeKey(0));
        m.toggle(NodeKey(0));
        println!("2x toggle (incl. selection fix): {:?}", t.elapsed());
        let t = std::time::Instant::now();
        let _ = model();
        println!("build_store + TreeModel::from_store: {:?}", t.elapsed());
    }
}
