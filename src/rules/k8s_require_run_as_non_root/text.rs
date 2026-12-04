//! k8s-require-run-as-non-root tree-sitter backend (YAML AST).
//!
//! Accepts either a pod-level `securityContext.runAsNonRoot: true` (which
//! applies to every container in the pod) or a per-container value. Init
//! containers are also audited — they inherit the pod-level value but can
//! override it, so we check them individually when the pod-level default
//! is missing.

use crate::diagnostic::{Diagnostic, Severity};
use crate::rules::yaml_k8s_helpers as y;

crate::ast_check! { |node, source, ctx, diagnostics|
    if !y::is_k8s_manifest_mapping(node, source) {
        return;
    }
    let Some(kind) = y::manifest_kind(node, source) else { return; };
    let Some(pod_spec) = y::pod_spec_mapping(node, source, &kind) else { return; };
    if is_run_as_non_root(pod_spec, source) {
        return;
    }
    let path = ["securityContext", "runAsNonRoot"];
    let is_pod_omitted = y::is_omitted_by_patch(node, pod_spec, &path, ctx);
    for container in y::containers_of_pod_spec(pod_spec, source, true) {
        let is_omitted = is_pod_omitted && y::is_omitted_by_patch(node, container, &path, ctx);
        if !is_run_as_non_root(container, source) && !is_omitted {
            diagnostics.push(Diagnostic::at_node(
                ctx.path,
                &container,
                super::META.id,
                "Container must set securityContext.runAsNonRoot: true.".into(),
                Severity::Error,
            ));
        }
    }
}

/// Whether the `securityContext` of `holder` sets `runAsNonRoot`.
/// The holder is a pod spec or a container.
/// A template is judged once rendered.
fn is_run_as_non_root(holder: tree_sitter::Node, source: &[u8]) -> bool {
    let Some(sec) = y::descend_mapping(holder, source, &["securityContext"]) else {
        return false;
    };
    let Some(pair) = y::find_pair(sec, source, "runAsNonRoot") else {
        return false;
    };
    matches!(
        y::pair_bool_value(pair, source),
        y::FieldValue::Read(true) | y::FieldValue::Templated
    )
}


#[cfg(test)]
impl crate::rules::test_helpers::RunRule for Check {
    fn meta(&self) -> &'static crate::rules::meta::RuleMeta {
        &super::META
    }
    fn execute_with_ctx(
        &self,
        src: &str,
        path: &std::path::Path,
        project: &crate::project::ProjectCtx,
        file: &crate::rules::file_ctx::FileCtx,
    ) -> Vec<crate::diagnostic::Diagnostic> {
        crate::rules::test_helpers::run_ast_check(self, src, path, project, file)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    
    fn run(source: &str) -> Vec<Diagnostic> {
        crate::rules::test_helpers::run_rule(&Check, source, "manifest.yaml")
    }

    #[test]
    fn flags_missing_run_as_non_root() {
        let yaml = "apiVersion: apps/v1\nkind: Deployment\nspec:\n  template:\n    spec:\n      containers:\n      - name: app\n        image: nginx:1.0";
        assert_eq!(run(yaml).len(), 1);
    }

    #[test]
    fn allows_container_level_true() {
        let yaml = "apiVersion: apps/v1\nkind: Deployment\nspec:\n  template:\n    spec:\n      containers:\n      - name: app\n        image: nginx:1.0\n        securityContext:\n          runAsNonRoot: true";
        assert!(run(yaml).is_empty());
    }

    #[test]
    fn allows_pod_level_true() {
        let yaml = "apiVersion: apps/v1\nkind: Deployment\nspec:\n  template:\n    spec:\n      securityContext:\n        runAsNonRoot: true\n      containers:\n      - name: app\n        image: nginx:1.0";
        assert!(run(yaml).is_empty());
    }
}
