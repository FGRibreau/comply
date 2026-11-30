//! Detects missing translation keys compared to the base locale.
//!
//! Scans all locale files in the same directory, determines the base locale
//! (preferring `en.json`), and reports keys missing from other locales.

use crate::diagnostic::{Diagnostic, Severity};
use crate::project::LocaleIndex;
use crate::project::locale_index::is_locale_file;
use crate::rules::backend::{CheckCtx, TextCheck};

#[derive(Debug)]
pub struct Check;

impl TextCheck for Check {
    fn check(&self, ctx: &CheckCtx) -> Vec<Diagnostic> {
        let root = ctx.project.match_root();
        if !is_locale_file(ctx.path, root) {
            return vec![];
        }

        let Some(dir) = ctx.path.parent() else {
            return vec![];
        };

        // Build index for this directory
        let index = LocaleIndex::build_from_dir(dir, root);

        // Get missing keys for this file
        let missing = index.get_missing_keys(ctx.path);

        if missing.is_empty() {
            return vec![];
        }

        // Group into single diagnostic with all missing keys
        let keys_str = if missing.len() <= 5 {
            missing.join(", ")
        } else {
            format!(
                "{}, ... and {} more",
                missing[..5].join(", "),
                missing.len() - 5
            )
        };

        vec![Diagnostic {
            path: std::sync::Arc::clone(&ctx.path_arc),
            line: 1,
            column: 1,
            rule_id: super::META.id.into(),
            message: format!(
                "Missing {} translation key(s) from base locale: {}",
                missing.len(),
                keys_str
            ),
            severity: Severity::Error,
            span: None,
        }]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn setup_locales(files: &[(&str, &str)]) -> TempDir {
        let dir = TempDir::new().unwrap();
        let locales_dir = dir.path().join("locales");
        fs::create_dir_all(&locales_dir).unwrap();

        for (name, content) in files {
            fs::write(locales_dir.join(name), content).unwrap();
        }

        dir
    }

    fn check_file(dir: &TempDir, filename: &str) -> Vec<Diagnostic> {
        let path = dir.path().join("locales").join(filename);
        let content = fs::read_to_string(&path).unwrap();
        let ctx = crate::rules::backend::CheckCtx::for_test(&path, &content);
        crate::rules::test_helpers::run_text_check(&Check, &ctx)
    }

    #[test]
    fn detects_missing_keys() {
        let dir = setup_locales(&[
            ("en.json", r#"{"greeting": "Hello", "farewell": "Goodbye"}"#),
            ("fr.json", r#"{"greeting": "Bonjour"}"#),
        ]);

        let diags = check_file(&dir, "fr.json");
        assert_eq!(diags.len(), 1);
        assert!(diags[0].message.contains("farewell"));
        assert!(diags[0].message.contains("Missing 1"));
    }

    #[test]
    fn detects_multiple_missing_keys() {
        let dir = setup_locales(&[
            ("en.json", r#"{"a": "A", "b": "B", "c": "C", "d": "D"}"#),
            ("fr.json", r#"{"a": "A"}"#),
        ]);

        let diags = check_file(&dir, "fr.json");
        assert_eq!(diags.len(), 1);
        assert!(diags[0].message.contains("Missing 3"));
    }

    #[test]
    fn allows_complete_translation() {
        let dir = setup_locales(&[
            ("en.json", r#"{"greeting": "Hello", "farewell": "Goodbye"}"#),
            (
                "fr.json",
                r#"{"greeting": "Bonjour", "farewell": "Au revoir"}"#,
            ),
        ]);

        let diags = check_file(&dir, "fr.json");
        assert!(diags.is_empty());
    }

    #[test]
    fn base_locale_has_no_missing_keys() {
        let dir = setup_locales(&[
            ("en.json", r#"{"greeting": "Hello"}"#),
            ("fr.json", r#"{"greeting": "Bonjour", "extra": "Extra"}"#),
        ]);

        let diags = check_file(&dir, "en.json");
        assert!(diags.is_empty()); // en is base, nothing to compare against
    }

    #[test]
    fn handles_nested_keys() {
        let dir = setup_locales(&[
            (
                "en.json",
                r#"{"errors": {"notFound": "Not found", "forbidden": "Forbidden"}}"#,
            ),
            ("fr.json", r#"{"errors": {"notFound": "Non trouvé"}}"#),
        ]);

        let diags = check_file(&dir, "fr.json");
        assert_eq!(diags.len(), 1);
        assert!(diags[0].message.contains("errors.forbidden"));
    }
}
