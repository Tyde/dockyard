//! Editor extensions read a single document revision and produce presentation data.
//! All line indices are zero-based and ranges are absolute UTF-8 byte offsets.
use crate::{EnvMap, Mapping};
use dockyard_core::{BackendId, HealthClass, ResourceId, Store};
use std::ops::Range;
use std::sync::Arc;

pub struct Document<'a> {
    pub source: &'a str,
    pub mappings: &'a [Mapping],
    pub env: &'a EnvMap,
    pub store: &'a Store,
    pub backend: &'a BackendId,
}

pub trait Provider: Send + Sync {
    fn provide(&self, doc: &Document<'_>, output: &mut Decorations);

    fn hover(
        &self,
        _doc: &Document<'_>,
        _location: &crate::YamlLocation,
    ) -> Option<crate::HoverInfo> {
        None
    }

    fn image_lookup(&self) -> Option<crate::ImageLookupFn> {
        None
    }

    fn image_lookup_with_context(&self) -> Option<crate::ImageContextLookupFn> {
        self.image_lookup().map(|lookup| {
            Arc::new(move |image_ref, _local_ctx| lookup(image_ref)) as crate::ImageContextLookupFn
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageTagWatch {
    pub line: usize,
    pub service: String,
    pub image_ref: String,
    pub local_context: Option<crate::LocalImageContext>,
}

#[derive(Default)]
pub struct Decorations {
    pub gutters: Vec<Gutter>,
    pub inlays: Vec<Inlay>,
    pub diagnostics: Vec<Diagnostic>,
    pub diffs: Vec<DiffEntry>,
    pub image_watches: Vec<ImageTagWatch>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffEntry {
    pub service: String,
    pub target: Option<ResourceId>,
    pub field: String,
    pub line: usize,
    pub file: String,
    pub live: Option<String>,
    pub revert: Option<(Range<usize>, String)>,
}

pub struct Gutter {
    pub line: usize,
    /// Select this resource in Services. Never invokes a backend command.
    pub target: ResourceId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InlayKind {
    Status(HealthClass),
    VirtualValue { unresolved: bool },
}

pub struct Inlay {
    pub line: usize,
    pub text: String,
    pub kind: InlayKind,
}

#[derive(Clone, Debug)]
pub struct Diagnostic {
    pub range: Range<usize>,
    pub message: String,
    pub fix: Option<QuickFix>,
}

#[derive(Clone, Debug)]
pub struct QuickFix {
    pub title: String,
    /// Replaces the diagnostic's range in the current document.
    pub replacement: String,
}

impl Decorations {
    pub fn collect<'a>(
        doc: &Document<'_>,
        providers: impl IntoIterator<Item = &'a dyn Provider>,
    ) -> Self {
        let mut output = Self::default();
        for provider in providers {
            provider.provide(doc, &mut output);
        }
        output
            .diagnostics
            .retain(|d| doc.source.get(d.range.clone()).is_some());
        output.diagnostics.sort_by_key(|d| d.range.start);
        for entry in &mut output.diffs {
            entry.revert = entry
                .revert
                .take()
                .filter(|(range, _)| doc.source.get(range.clone()).is_some());
        }
        output
    }
}
