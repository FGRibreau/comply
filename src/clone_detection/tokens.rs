//! A text's tokens, as the detector reads them.

use tree_sitter::Parser;

use super::{Token, grammar_family, token_hash};
use crate::files::Language;
use crate::parsing::{is_comment_kind, parse_with_grammar};
use crate::rules::walker::walk_tree;

/// The leaf tokens of `source`, read as `language`.
/// Comments and parse errors are left out.
pub(super) fn tokens_in(
    parser: &mut Parser,
    language: Language,
    source: &[u8],
) -> Option<Vec<Token>> {
    let grammar_tag = grammar_family(language)?;
    let tree = parse_with_grammar(parser, language, source)?;
    let mut tokens = Vec::new();
    walk_tree(&tree, |node| {
        if node.child_count() == 0 && !is_comment_kind(node.kind()) {
            let kind_id = node.kind_id();
            let start_byte = node.start_byte();
            let end_byte = node.end_byte();
            let line = node.start_position().row.saturating_add(1);
            let hash = token_hash(grammar_tag, kind_id, &source[start_byte..end_byte]);
            tokens.push(Token {
                kind_id,
                start_byte,
                end_byte,
                line,
                hash,
            });
        }
    });
    Some(tokens)
}

/// The tokens of `source` from byte `column` of `line` on.
/// Each comes as its hash and its line.
pub(crate) fn tokens_at(
    language: Language,
    source: &str,
    line: usize,
    column: usize,
) -> Option<Vec<(u64, usize)>> {
    let line_start: usize = source
        .split_inclusive('\n')
        .take(line.saturating_sub(1))
        .map(str::len)
        .sum();
    let from = line_start.saturating_add(column);
    let tokens = tokens_in(&mut Parser::new(), language, source.as_bytes())?;
    Some(
        tokens
            .into_iter()
            .filter(|token| token.start_byte >= from)
            .map(|token| (token.hash, token.line))
            .collect(),
    )
}
