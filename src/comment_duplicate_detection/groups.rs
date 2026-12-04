//! A text's comment groups, as the rule reads them.

use tree_sitter::Parser;

use super::{CommentGroup, collect_raw_comments, merge_groups, normalize_words};
use crate::files::Language;
use crate::parsing::parse_with_grammar;

/// The comment groups of `source`, read as `language`.
pub(super) fn groups_in(
    parser: &mut Parser,
    language: Language,
    source: &str,
) -> Option<Vec<CommentGroup>> {
    let tree = parse_with_grammar(parser, language, source.as_bytes())?;
    Some(merge_groups(
        &collect_raw_comments(&tree, source.as_bytes()),
        source,
    ))
}

/// The words of the comment opening at `line` of `source`.
/// They are normalised as the rule compares them.
pub(crate) fn words_at(language: Language, source: &str, line: usize) -> Option<Vec<String>> {
    let groups = groups_in(&mut Parser::new(), language, source)?;
    let group = groups.into_iter().find(|group| group.line == line)?;
    Some(normalize_words(&group.stripped))
}
