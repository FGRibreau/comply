//! prisma-no-nested-include-depth backend — count the nesting depth of `include:`
//! keys inside Prisma options objects and flag depths > 3.

use crate::diagnostic::{Diagnostic, Severity};
use crate::rules::backend::{CheckCtx, TextCheck};

#[derive(Debug)]
pub struct Check;

fn is_prisma_file(source: &str) -> bool {
    crate::oxc_helpers::source_contains(source, "@prisma/client")
        || crate::oxc_helpers::source_contains(source, "PrismaClient")
        || crate::oxc_helpers::source_contains(source, "prisma.")
}

/// Pops the brace at byte `at`.
/// A violation it opened ends after it.
fn close_brace(
    stack: &mut Vec<(bool, Option<usize>)>,
    out: &mut [(usize, usize, usize)],
    at: usize,
) {
    if let Some((_, Some(index))) = stack.pop()
        && let Some(open) = out.get_mut(index)
    {
        open.1 = at.saturating_add(1);
    }
}

/// Walk `source` brace by brace, counting open `include:` keys.
/// One more `include:` past `max_depth` is a violation.
/// Each is `(start, end, depth)`: bytes of its braces.
fn find_violations(source: &str, max_depth: usize) -> Vec<(usize, usize, usize)> {
    let mut out = Vec::new();
    let bytes = source.as_bytes();
    // Stack holds `true` for braces opened immediately after `include:`.
    // Each entry also keeps the `out` index of its violation.
    let mut stack: Vec<(bool, Option<usize>)> = Vec::new();
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b'{' => {
                // Look back for "include:" preceding this `{`.
                let look_back = source[..i].trim_end();
                let is_include = look_back.ends_with("include:")
                    || look_back.ends_with("include :")
                    || look_back.ends_with("\"include\":")
                    || look_back.ends_with("'include':");
                let mut violation = None;
                if is_include {
                    let depth = stack
                        .iter()
                        .filter(|(include, _)| *include)
                        .count()
                        .saturating_add(1);
                    if depth > max_depth {
                        violation = Some(out.len());
                        out.push((i, bytes.len(), depth));
                    }
                }
                stack.push((is_include, violation));
                i += 1;
            }
            b'}' => {
                close_brace(&mut stack, &mut out, i);
                i += 1;
            }
            // Skip string literals so braces inside strings don't confuse us.
            b'"' | b'\'' => {
                let quote = b;
                i += 1;
                while i < bytes.len() && bytes[i] != quote {
                    if bytes[i] == b'\\' {
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                i = i.saturating_add(1);
            }
            b'`' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b'`' {
                    if bytes[i] == b'\\' {
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                i = i.saturating_add(1);
            }
            // Skip line comments.
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'/' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            // Skip block comments.
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = i.saturating_add(2);
            }
            _ => i += 1,
        }
    }
    out
}

fn byte_to_line_col(source: &str, byte_offset: usize) -> (usize, usize) {
    let mut line = 1usize;
    let mut col = 1usize;
    for (i, c) in source.char_indices() {
        if i >= byte_offset {
            break;
        }
        if c == '\n' {
            line += 1;
            col = 1;
        } else {
            col += 1;
        }
    }
    (line, col)
}

impl TextCheck for Check {
    fn check(&self, ctx: &CheckCtx) -> Vec<Diagnostic> {
        if !is_prisma_file(ctx.source) {
            return Vec::new();
        }
        let max_depth = ctx.config.threshold("prisma-no-nested-include-depth", "max_depth", ctx.lang);
        find_violations(ctx.source, max_depth)
            .into_iter()
            .map(|(start, end, depth)| {
                let (line, column) = byte_to_line_col(ctx.source, start);
                Diagnostic {
                    path: std::sync::Arc::clone(&ctx.path_arc),
                    line,
                    column,
                    rule_id: super::META.id.into(),
                    message: format!(
                        "`include:` is nested {depth} levels deep — keep nesting at or below {max_depth} to avoid huge join queries."
                    ),
                    severity: Severity::Error,
                    span: Some((start, end.saturating_sub(start))),
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::test_helpers::recorded;
    use std::path::Path;

    fn run(source: &str) -> Vec<Diagnostic> {
        recorded(
            source,
            Check.check(&CheckCtx::for_test(Path::new("t.ts"), source)),
        )
    }

    #[test]
    fn flags_four_levels_deep() {
        let src = r#"
import { PrismaClient } from '@prisma/client';
const prisma = new PrismaClient();
await prisma.user.findMany({
  include: {
    posts: {
      include: {
        comments: {
          include: {
            author: { include: { profile: true } }
          }
        }
      }
    }
  }
});
"#;
        assert!(!run(src).is_empty());
    }

    #[test]
    fn allows_three_levels_deep() {
        let src = r#"
import { PrismaClient } from '@prisma/client';
const prisma = new PrismaClient();
await prisma.user.findMany({
  include: {
    posts: {
      include: {
        comments: { include: { author: true } }
      }
    }
  }
});
"#;
        assert!(run(src).is_empty());
    }

    #[test]
    fn allows_single_include() {
        let src = r#"
import { PrismaClient } from '@prisma/client';
const prisma = new PrismaClient();
await prisma.user.findMany({ include: { posts: true } });
"#;
        assert!(run(src).is_empty());
    }

    #[test]
    fn ignores_non_prisma_files() {
        let src =
            "const x = { include: { a: { include: { b: { include: { c: { include: 1 } } } } } } };";
        assert!(run(src).is_empty());
    }
}
