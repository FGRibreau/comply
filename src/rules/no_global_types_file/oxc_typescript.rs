//! OxcCheck backend — forbids global `types.ts` files.

use crate::diagnostic::{Diagnostic, Severity};
use crate::rules::backend::{CheckCtx, OxcCheck};
use std::sync::Arc;

pub struct Check;

impl OxcCheck for Check {
    fn interested_kinds(&self) -> &'static [crate::rules::backend::AstType] {
        &[]
    }

    fn run_on_semantic<'a>(
        &self,
        _semantic: &'a oxc_semantic::Semantic<'a>,
        ctx: &CheckCtx,
    ) -> Vec<Diagnostic> {
        let path_str = ctx.relative_match_path().to_string_lossy();

        let is_forbidden = path_str == "types.ts"
            || path_str == "src/types.ts"
            || path_str == "src/types/index.ts"
            || path_str == "types/index.ts"
            || path_str == "src/shared/types.ts"
            || path_str == "shared/types.ts"
            || path_str.ends_with("/shared/types.ts");

        if !is_forbidden {
            return Vec::new();
        }

        vec![Diagnostic {
            path: Arc::clone(&ctx.path_arc),
            line: 1,
            column: 1,
            rule_id: super::META.id.into(),
            message: "Global types file — colocate types with the code that uses them.".into(),
            severity: Severity::Error,
            span: None,
        }]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Names read the path below the root, whatever the root.
    #[test]
    fn names_read_the_path_below_the_root() -> anyhow::Result<()> {
        let src = "export type Id = string;";
        let run = |root: &str, rel: &str| {
            crate::rules::test_helpers::run_oxc_rule_under_root(&Check, src, root, rel, "")
        };
        for root in ["/w/depot", "/w/src"] {
            assert_eq!(run(root, "src/types.ts")?.len(), 1, "{root}");
            assert!(run(root, "src/user/types.ts")?.is_empty(), "{root}");
        }
        Ok(())
    }
}
