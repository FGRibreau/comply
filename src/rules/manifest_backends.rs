//! Backends wrapping a Kubernetes manifest check.
//! JSON manifests read through the YAML grammar too.

use std::any::Any;
use std::path::Path;

use tree_sitter::{Node, Tree};

use crate::diagnostic::Diagnostic;
use crate::files::Language;
use crate::rules::backend::{AstCheck, Backend, CheckCtx, FindingScope, TextCheck};
use crate::rules::yaml_k8s_helpers::read_json;

/// Backends judging a manifest written in YAML or in JSON.
/// `scope` names the lines that can make a finding.
#[must_use]
pub fn manifest_backends<C: AstCheck + 'static>(
    scope: FindingScope,
    check: impl Fn() -> C,
) -> Vec<(Language, Backend)> {
    backends(scope, Reads::Values, check)
}

/// Backends judging whole objects, missing fields included.
/// A patch file sets only what it changes.
/// So they skip patch files.
#[must_use]
pub fn object_backends<C: AstCheck + 'static>(
    scope: FindingScope,
    check: impl Fn() -> C,
) -> Vec<(Language, Backend)> {
    backends(scope, Reads::Objects, check)
}

/// What a manifest check reads of an object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reads {
    /// The values the object sets.
    Values,
    /// The whole object, its missing fields too.
    Objects,
}

/// Backends for YAML and JSON, reading what `reads` names.
fn backends<C: AstCheck + 'static>(
    scope: FindingScope,
    reads: Reads,
    check: impl Fn() -> C,
) -> Vec<(Language, Backend)> {
    let manifest = || Manifest {
        scope,
        reads,
        check: check(),
    };
    vec![
        (Language::Yaml, Backend::TreeSitter(Box::new(manifest()))),
        (
            Language::Json,
            Backend::Text(Box::new(JsonManifest(manifest()))),
        ),
    ]
}

/// A manifest check, with the scope of its findings.
struct Manifest<C> {
    scope: FindingScope,
    reads: Reads,
    check: C,
}

impl<C> Manifest<C> {
    /// Whether the check skips the file `ctx` judges.
    fn skips(&self, ctx: &CheckCtx) -> bool {
        self.reads == Reads::Objects && is_patch_file(ctx.path)
    }
}

/// Whether `path` is named as a patch file.
/// kubectl merges one into a live object.
/// `patch` opens or ends its name, or `patches` holds it.
fn is_patch_file(path: &Path) -> bool {
    let is_patch_word = |word: &str| word.eq_ignore_ascii_case("patch");
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default();
    let mut words = stem.split(['-', '_', '.']);
    let is_named =
        words.next().is_some_and(is_patch_word) || words.next_back().is_some_and(is_patch_word);
    let folder = path
        .parent()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str());
    let is_filed = folder.is_some_and(|name| name.eq_ignore_ascii_case("patches"));
    is_named || is_filed
}

impl<C: AstCheck> AstCheck for Manifest<C> {
    fn interested_kinds(&self) -> Option<&'static [&'static str]> {
        self.check.interested_kinds()
    }

    fn prefilter(&self) -> Option<&'static [&'static str]> {
        self.check.prefilter()
    }

    fn create_state(&self) -> Option<Box<dyn Any>> {
        self.check.create_state()
    }

    fn visit_node(
        &self,
        node: Node,
        ctx: &CheckCtx,
        state: Option<&mut dyn Any>,
        diagnostics: &mut Vec<Diagnostic>,
    ) {
        if !self.skips(ctx) {
            self.check.visit_node(node, ctx, state, diagnostics);
        }
    }

    fn finish(
        &self,
        ctx: &CheckCtx,
        state: Option<Box<dyn Any>>,
        diagnostics: &mut Vec<Diagnostic>,
    ) {
        if !self.skips(ctx) {
            self.check.finish(ctx, state, diagnostics);
        }
    }

    fn finding_scope(&self) -> Option<FindingScope> {
        Some(self.scope)
    }

    fn check(&self, ctx: &CheckCtx, tree: &Tree) -> Vec<Diagnostic> {
        if self.skips(ctx) {
            return Vec::new();
        }
        self.check.check(ctx, tree)
    }
}

/// A manifest check run on JSON through the YAML grammar.
/// No substring prefilter: one misses a key written with escapes.
struct JsonManifest<C>(C);

impl<C: AstCheck> TextCheck for JsonManifest<C> {
    fn finding_scope(&self) -> Option<FindingScope> {
        self.0.finding_scope()
    }

    fn check(&self, ctx: &CheckCtx) -> Vec<Diagnostic> {
        let tree = read_json(ctx.source).tree;
        tree.map(|tree| self.0.check(ctx, &tree))
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_patch_file_is_known_by_its_name() {
        let patches = [
            "c/deployment-patch.yaml",
            "c/patch-replicas.yml",
            "c/web.patch.yaml",
            "c/patches/web.yaml",
            "c/Patch.json",
        ];
        for path in patches {
            assert!(is_patch_file(Path::new(path)), "{path}");
        }
        let objects = [
            "c/deployment.yaml",
            "c/patched-web.yaml",
            "c/dispatch.yaml",
            "c/web-patch-notes.yaml",
        ];
        for path in objects {
            assert!(!is_patch_file(Path::new(path)), "{path}");
        }
    }
}
