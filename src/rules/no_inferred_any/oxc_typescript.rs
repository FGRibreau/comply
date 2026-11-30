//! no-inferred-any OXC backend — detect patterns whose inferred type is `any`.
//!
//! Two patterns:
//!   1. `JSON.parse(...)` whose result its context leaves untyped.
//!   2. `.json()` whose result its context leaves untyped.
//!
//! Three contexts type the result:
//!   - an `as` or `satisfies` operand.
//!   - the init of an annotated declaration.
//!   - an argument of a validator method, like zod's `.parse`.
//!
//! An explicit `: any` is `ts-no-explicit-any`'s finding, not this rule's.

use crate::diagnostic::{Diagnostic, Severity};
use crate::oxc_helpers::byte_offset_to_line_col;
use crate::rules::backend::{AstKind, AstType, CheckCtx, OxcCheck};
use oxc_ast::ast::{CallExpression, Expression};
use oxc_span::{GetSpan, Span};
use std::sync::Arc;

pub struct Check;

/// zod and valibot methods that type their argument.
const VALIDATOR_METHODS: &[&str] = &["parse", "safeParse", "parseAsync", "safeParseAsync"];

fn is_ts_or_tsx(ctx: &CheckCtx) -> bool {
    let ext = ctx.path.extension().and_then(|e| e.to_str()).unwrap_or("");
    ext == "ts" || ext == "tsx"
}

fn is_json_identifier(expr: &Expression) -> bool {
    matches!(expr, Expression::Identifier(obj) if obj.name.as_str() == "JSON")
}

/// True if `child` is a validator method call's argument.
/// `JSON.parse` is no validator: it types nothing.
fn is_validator_argument(call: &CallExpression, child: Span) -> bool {
    let Expression::StaticMemberExpression(member) = &call.callee else {
        return false;
    };
    VALIDATOR_METHODS.contains(&member.property.name.as_str())
        && !is_json_identifier(&member.object)
        && call.arguments.iter().any(|arg| arg.span() == child)
}

/// True if the call's context gives its result a type.
/// Parentheses and `await` around the call are looked through.
fn is_typed_by_context(
    node_id: oxc_semantic::NodeId,
    call_span: Span,
    semantic: &oxc_semantic::Semantic<'_>,
) -> bool {
    let mut current_id = node_id;
    let mut child_span = call_span;
    loop {
        let parent_id = semantic.nodes().parent_id(current_id);
        if parent_id == current_id {
            return false;
        }
        match semantic.nodes().get_node(parent_id).kind() {
            AstKind::TSAsExpression(_) | AstKind::TSSatisfiesExpression(_) => return true,
            AstKind::VariableDeclarator(decl) => return decl.type_annotation.is_some(),
            AstKind::CallExpression(outer) => return is_validator_argument(outer, child_span),
            AstKind::ParenthesizedExpression(paren) => child_span = paren.span,
            AstKind::AwaitExpression(await_expr) => child_span = await_expr.span,
            _ => return false,
        }
        current_id = parent_id;
    }
}

impl OxcCheck for Check {
    fn interested_kinds(&self) -> &'static [AstType] {
        &[AstType::CallExpression]
    }

    fn run_on_semantic<'a>(
        &self,
        semantic: &'a oxc_semantic::Semantic<'a>,
        ctx: &CheckCtx,
    ) -> Vec<Diagnostic> {
        if !is_ts_or_tsx(ctx) {
            return Vec::new();
        }

        let mut diagnostics = Vec::new();

        for node in semantic.nodes().iter() {
            let AstKind::CallExpression(call) = node.kind() else {
                continue;
            };
            let Expression::StaticMemberExpression(member) = &call.callee else {
                continue;
            };
            let prop = member.property.name.as_str();
            let is_json_parse = prop == "parse" && is_json_identifier(&member.object);
            let is_response_json = prop == "json";

            if !is_json_parse && !is_response_json {
                continue;
            }
            if is_typed_by_context(node.id(), call.span, semantic) {
                continue;
            }

            let (line, column) = byte_offset_to_line_col(ctx.source, call.span.start as usize);
            let message = if is_json_parse {
                "`JSON.parse()` returns `any` — add a type assertion or `satisfies` clause."
            } else {
                "`.json()` returns `any` — add a type assertion or `satisfies` clause."
            };
            diagnostics.push(Diagnostic {
                path: Arc::clone(&ctx.path_arc),
                line,
                column,
                rule_id: super::META.id.into(),
                message: message.into(),
                severity: Severity::Error,
                span: None,
            });
        }

        diagnostics
    }
}

#[cfg(test)]
mod tests {
    use crate::rules::test_helpers::run_rule_by_id;

    // An explicit `any` is reported once, by ts-no-explicit-any.
    #[test]
    fn explicit_any_is_left_to_ts_no_explicit_any() {
        let src = "const x: any = 1;";
        assert!(run_rule_by_id("no-inferred-any", src, "src/x.ts").is_empty());
        assert_eq!(
            run_rule_by_id("ts-no-explicit-any", src, "src/x.ts").len(),
            1
        );
    }

    /// A source, and how many findings no-inferred-any gives on it.
    const CONTEXT_CASES: &[(&str, usize)] = &[
        ("const x = JSON.parse(s);", 1),
        ("const x: Foo = JSON.parse(s);", 0),
        ("const { a }: Foo = JSON.parse(s);", 0),
        ("const x: Foo = (JSON.parse(s));", 0),
        ("const x = await res.json();", 1),
        ("const x: Foo = await res.json();", 0),
        ("let x: Foo; x = JSON.parse(s);", 1),
        ("Schema.parse(JSON.parse(s));", 0),
        ("Schema.safeParse(await res.json());", 0),
        ("Schema.parseAsync(JSON.parse(s));", 0),
        ("Schema.safeParseAsync(JSON.parse(s));", 0),
        ("z.object({}).parse(JSON.parse(s));", 0),
        ("v.parse(schema, JSON.parse(s));", 0),
        ("f(JSON.parse(s));", 1),
        ("Schema.check(JSON.parse(s));", 1),
        ("Schema.parse(f(JSON.parse(s)));", 1),
        ("JSON.parse(JSON.parse(s));", 2),
    ];

    // Only a type from the context silences the finding.
    #[test]
    fn a_typed_context_silences_the_finding() {
        let mut mismatches = Vec::new();
        for (src, want) in CONTEXT_CASES {
            let got = run_rule_by_id("no-inferred-any", src, "src/x.ts").len();
            if got != *want {
                mismatches.push((src, want, got));
            }
        }
        assert!(mismatches.is_empty(), "(source, want, got): {mismatches:?}");
    }
}
