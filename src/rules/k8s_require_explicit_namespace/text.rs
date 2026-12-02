//! k8s-require-explicit-namespace tree-sitter backend (YAML AST).
//!
//! Namespaced resources must set `metadata.namespace` explicitly. Cluster-
//! scoped kinds (Namespace, ClusterRole, admission policies, …) are exempt.

use crate::diagnostic::{Diagnostic, Severity};
use crate::rules::yaml_k8s_helpers as y;

/// Kubernetes' cluster-scoped kinds, by API group (`""` is core).
/// From its discovery documents, releases 1.34 to 1.37.
/// A custom kind sharing a name keeps its own scope.
const CLUSTER_SCOPED: &[(&str, &str)] = &[
    ("", "ComponentStatus"),
    ("", "Namespace"),
    ("", "Node"),
    ("", "PersistentVolume"),
    ("admissionregistration.k8s.io", "MutatingAdmissionPolicy"),
    ("admissionregistration.k8s.io", "MutatingAdmissionPolicyBinding"),
    ("admissionregistration.k8s.io", "MutatingWebhookConfiguration"),
    ("admissionregistration.k8s.io", "ValidatingAdmissionPolicy"),
    ("admissionregistration.k8s.io", "ValidatingAdmissionPolicyBinding"),
    ("admissionregistration.k8s.io", "ValidatingWebhookConfiguration"),
    ("apiextensions.k8s.io", "CustomResourceDefinition"),
    ("apiregistration.k8s.io", "APIService"),
    ("authentication.k8s.io", "SelfSubjectReview"),
    ("authentication.k8s.io", "TokenReview"),
    ("authorization.k8s.io", "SelfSubjectAccessReview"),
    ("authorization.k8s.io", "SelfSubjectRulesReview"),
    ("authorization.k8s.io", "SubjectAccessReview"),
    ("certificates.k8s.io", "CertificateSigningRequest"),
    ("certificates.k8s.io", "ClusterTrustBundle"),
    ("flowcontrol.apiserver.k8s.io", "FlowSchema"),
    ("flowcontrol.apiserver.k8s.io", "PriorityLevelConfiguration"),
    ("internal.apiserver.k8s.io", "StorageVersion"),
    ("networking.k8s.io", "IPAddress"),
    ("networking.k8s.io", "IngressClass"),
    ("networking.k8s.io", "ServiceCIDR"),
    ("node.k8s.io", "RuntimeClass"),
    ("rbac.authorization.k8s.io", "ClusterRole"),
    ("rbac.authorization.k8s.io", "ClusterRoleBinding"),
    ("resource.k8s.io", "DeviceClass"),
    ("resource.k8s.io", "DeviceTaintRule"),
    ("resource.k8s.io", "ResourcePoolStatusRequest"),
    ("resource.k8s.io", "ResourceSlice"),
    ("scheduling.k8s.io", "PriorityClass"),
    ("storage.k8s.io", "CSIDriver"),
    ("storage.k8s.io", "CSINode"),
    ("storage.k8s.io", "StorageClass"),
    ("storage.k8s.io", "VolumeAttachment"),
    ("storage.k8s.io", "VolumeAttributesClass"),
    ("storagemigration.k8s.io", "StorageVersionMigration"),
];

crate::ast_check! { prefilter = ["apiVersion"] => |node, source, ctx, diagnostics|
    if !y::is_k8s_manifest_mapping(node, source) {
        return;
    }
    let Some(kind) = y::manifest_kind(node, source) else { return; };
    let api_version = y::find_pair(node, source, "apiVersion")
        .and_then(|pair| y::pair_scalar_value(pair, source));
    if is_cluster_scoped(api_version.as_deref(), &kind) {
        return;
    }
    if has_namespace(node, source) {
        return;
    }
    let anchor = y::find_pair(node, source, "kind").unwrap_or(node);
    diagnostics.push(Diagnostic::at_node(
        ctx.path,
        &anchor,
        super::META.id,
        "Namespaced resource must set metadata.namespace explicitly.".into(),
        Severity::Error,
    ));
}

/// Whether `kind` of `api_version` is a cluster-scoped kind.
/// A templated or unreadable apiVersion matches on the kind alone.
fn is_cluster_scoped(api_version: Option<&str>, kind: &str) -> bool {
    let group = api_version
        .filter(|version| !version.contains("{{"))
        .map(|version| version.split_once('/').map_or("", |(group, _)| group));
    CLUSTER_SCOPED
        .iter()
        .any(|&(scoped_group, scoped)| scoped == kind && group.is_none_or(|group| group == scoped_group))
}

fn has_namespace(manifest: tree_sitter::Node, source: &[u8]) -> bool {
    let Some(metadata) = y::descend_mapping(manifest, source, &["metadata"]) else {
        return false;
    };
    let Some(pair) = y::find_pair(metadata, source, "namespace") else {
        return false;
    };
    y::pair_scalar_value(pair, source).is_some_and(|v| !v.is_empty())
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
    fn flags_missing_namespace() {
        let yaml = "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: app\nspec: {}";
        assert_eq!(run(yaml).len(), 1);
    }

    #[test]
    fn allows_namespace_set() {
        let yaml = "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: app\n  namespace: prod\nspec: {}";
        assert!(run(yaml).is_empty());
    }

    #[test]
    fn ignores_cluster_scoped() {
        let yaml =
            "apiVersion: rbac.authorization.k8s.io/v1\nkind: ClusterRole\nmetadata:\n  name: c";
        assert!(run(yaml).is_empty());
    }

    #[test]
    fn ignores_kubeconfig() {
        assert!(run(y::KUBECONFIG_FIXTURE).is_empty());
    }

    #[test]
    fn flags_configmap_without_namespace() {
        let yaml = "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: settings\ndata: {}";
        assert_eq!(run(yaml).len(), 1);
    }

    #[test]
    fn ignores_namespace_kind() {
        let yaml = "apiVersion: v1\nkind: Namespace\nmetadata:\n  name: prod";
        assert!(run(yaml).is_empty());
    }

    /// An admission policy and its binding, as charts ships them.
    const POLICY_AND_BINDING: &str = "\
apiVersion: admissionregistration.k8s.io/v1
kind: ValidatingAdmissionPolicy
metadata:
  name: ci-deploy-pss-raise-only
  labels:
    app.kubernetes.io/name: pss-cd-guard
spec:
  failurePolicy: Fail
  matchConstraints:
    resourceRules:
      - apiGroups: [\"\"]
        apiVersions: [\"v1\"]
        operations: [\"UPDATE\"]
        resources: [\"namespaces\"]
---
apiVersion: admissionregistration.k8s.io/v1
kind: ValidatingAdmissionPolicyBinding
metadata:
  name: ci-deploy-pss-raise-only
spec:
  policyName: ci-deploy-pss-raise-only
  validationActions: [\"Deny\"]
";

    /// A manifest of `kind` in `api_version`, without a namespace.
    fn bare(api_version: &str, kind: &str) -> String {
        format!("apiVersion: {api_version}\nkind: {kind}\nmetadata:\n  name: n\n")
    }

    #[test]
    fn ignores_admission_policies_and_their_bindings() {
        assert!(run(POLICY_AND_BINDING).is_empty());
        for (version, kind) in [
            ("v1beta1", "ValidatingAdmissionPolicy"),
            ("v1beta1", "ValidatingAdmissionPolicyBinding"),
            ("v1", "MutatingAdmissionPolicy"),
            ("v1beta1", "MutatingAdmissionPolicyBinding"),
        ] {
            let api_version = format!("admissionregistration.k8s.io/{version}");
            assert!(run(&bare(&api_version, kind)).is_empty(), "{kind}");
        }
    }

    #[test]
    fn ignores_the_cluster_scoped_kinds_of_every_group() {
        for (api_version, kind) in [
            ("v1", "ComponentStatus"),
            ("networking.k8s.io/v1", "IPAddress"),
            ("networking.k8s.io/v1beta1", "ServiceCIDR"),
            ("flowcontrol.apiserver.k8s.io/v1", "FlowSchema"),
            ("flowcontrol.apiserver.k8s.io/v1", "PriorityLevelConfiguration"),
            ("resource.k8s.io/v1", "DeviceClass"),
            ("resource.k8s.io/v1", "ResourceSlice"),
            ("storagemigration.k8s.io/v1beta1", "StorageVersionMigration"),
            ("storage.k8s.io/v1", "CSIDriver"),
            ("certificates.k8s.io/v1", "CertificateSigningRequest"),
        ] {
            assert!(run(&bare(api_version, kind)).is_empty(), "{kind}");
        }
    }

    #[test]
    fn still_flags_namespaced_kinds() {
        for (api_version, kind) in [
            ("rbac.authorization.k8s.io/v1", "Role"),
            ("rbac.authorization.k8s.io/v1", "RoleBinding"),
            ("v1", "ConfigMap"),
            ("resource.k8s.io/v1", "ResourceClaim"),
        ] {
            assert_eq!(run(&bare(api_version, kind)).len(), 1, "{kind}");
        }
    }

    #[test]
    fn flags_a_custom_kind_named_like_a_cluster_scoped_one() {
        let yaml = bare("ipam.cluster.x-k8s.io/v1beta1", "IPAddress");
        assert_eq!(run(&yaml).len(), 1);
    }

    #[test]
    fn a_templated_api_version_matches_on_the_kind_alone() {
        let yaml = bare("\"{{ .Values.rbacApiVersion }}\"", "ClusterRole");
        assert!(run(&yaml).is_empty());
    }
}
